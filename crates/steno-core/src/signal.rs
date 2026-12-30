//! Whether a short frame of audio sounds like a voice or like broadband
//! noise, for the capture's system-lane health check (`steno-audio`) and the
//! transcriber's gate in front of the decoder (`steno-speech`). Pure, and
//! free of allocation, so the capture's processing thread can call it.
//!
//! An [`Analysis`] takes two measures of a frame of 20 to 40 ms. Spectral
//! flatness, the geometric over the arithmetic mean of the power spectrum:
//! near 0 for a clean voice, whose formants put the power in a few bands,
//! near 1 for white noise and about 0.35 for pink noise; estimated without a
//! Fourier transform, as the residual power of an order-[`ORDER`] linear
//! predictor over the frame's power (the Kolmogorov–Szegő formula).
//! Periodicity, the highest normalised autocorrelation at a pitch period of
//! 2.5 to 15 ms, taken at 8 kHz above about 100 Hz: high for voiced speech
//! also under broadband noise that flattens its spectrum, low for noise.
//! A frame is [`FrameKind::Structured`] when either says voice.
//!
//! ```
//! use steno_core::signal::{Analysis, FrameKind};
//!
//! let mut frame = Analysis::new(16_000);
//! let tone: Vec<f32> = (0..480).map(|n| 0.1 * (n as f32 * 0.07).sin()).collect();
//! frame.add(&tone);
//! assert_eq!(frame.kind(0.001), FrameKind::Structured);
//! frame.clear();
//! frame.add(&[0.0; 480]);
//! assert_eq!(frame.kind(0.001), FrameKind::Quiet);
//! ```

/// The predictor's order: enough to follow three or four formants at 16 or
/// 48 kHz, and 13 multiply-adds per sample.
pub const ORDER: usize = 12;

/// A frame flatter than this has no formant structure. A clean voiced
/// frame stays under it; frames of pink or white noise fall under it hardly
/// ever. Unvoiced speech (`s`, `f`) sits above it, as noise does.
pub const STRUCTURED: f32 = 0.05;

/// A frame at least this periodic is voiced, however flat. White and pink
/// noise stay under it; a voiced frame stays over it also with white noise
/// 10 dB below the speech.
pub const PERIODIC: f32 = 0.5;

/// The rate periodicity is measured at.
const LOW_RATE: u32 = 8_000;
/// Decimated samples kept: 40 ms at [`LOW_RATE`].
const LOW_CAPACITY: usize = 320;
/// Pitch periods searched, in samples at [`LOW_RATE`]: 2.5 to 15 ms, a voice
/// between about 66 and 400 Hz.
const PERIODS: std::ops::RangeInclusive<usize> = 20..=120;

/// What one frame sounds like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// Its RMS is under the floor the caller gave.
    Quiet,
    /// It has a voice's formants or pitch, or music's.
    Structured,
    /// Its power spreads across the band without a pitch, as broadband
    /// noise's does, or an unvoiced consonant's.
    Flat,
}

/// One frame's measures, built from one or more slices at a rate that is a
/// multiple of 8 kHz (16 and 48 kHz). Each slice's autocorrelation lags are
/// taken within it; periodicity reads the first 40 ms. No allocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Analysis {
    /// The first [`ORDER`] + 1 autocorrelation lags, and the sample count.
    lags: [f64; ORDER + 1],
    samples: usize,
    /// Input samples per decimated one, and the box filter's running sum.
    factor: usize,
    sum: f32,
    summed: usize,
    low: [f32; LOW_CAPACITY],
    low_len: usize,
}

impl Analysis {
    /// An empty frame at `rate` Hz.
    ///
    /// # Panics
    ///
    /// When `rate` is not a positive multiple of 8 kHz.
    #[must_use]
    pub const fn new(rate: u32) -> Self {
        assert!(
            rate > 0 && rate.is_multiple_of(LOW_RATE),
            "a multiple of 8 kHz"
        );
        Self {
            lags: [0.0; ORDER + 1],
            samples: 0,
            factor: (rate / LOW_RATE) as usize,
            sum: 0.0,
            summed: 0,
            low: [0.0; LOW_CAPACITY],
            low_len: 0,
        }
    }

    /// Adds `samples` to the frame.
    pub fn add(&mut self, samples: &[f32]) {
        for (lag, value) in self.lags.iter_mut().enumerate() {
            if lag < samples.len() {
                *value += samples[lag..]
                    .iter()
                    .zip(samples)
                    .map(|(a, b)| f64::from(*a) * f64::from(*b))
                    .sum::<f64>();
            }
        }
        self.samples += samples.len();
        for &x in samples {
            if self.low_len == LOW_CAPACITY {
                break;
            }
            self.sum += x;
            self.summed += 1;
            if self.summed == self.factor {
                self.low[self.low_len] = self.sum;
                self.low_len += 1;
                self.sum = 0.0;
                self.summed = 0;
            }
        }
    }

    /// Starts the next frame.
    pub fn clear(&mut self) {
        *self = Self {
            factor: self.factor,
            ..Self::new(LOW_RATE)
        };
    }

    /// The frame's RMS; 0 for nothing.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn rms(&self) -> f32 {
        if self.samples == 0 {
            return 0.0;
        }
        (self.lags[0] / self.samples as f64).sqrt() as f32
    }

    /// The spectral flatness between 0 and 1, by Levinson–Durbin on the
    /// lags; 1 for zeros or fewer samples than the predictor needs.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn flatness(&self) -> f32 {
        let power = self.lags[0];
        if self.samples <= ORDER || power <= f64::MIN_POSITIVE {
            return 1.0;
        }
        let r = &self.lags;
        // A hair of white noise keeps the recursion stable on a pure tone.
        let mut error = power * (1.0 + 1e-9);
        let mut a = [0.0f64; ORDER + 1];
        for i in 1..=ORDER {
            let reflection = (r[i] - (1..i).map(|j| a[j] * r[i - j]).sum::<f64>()) / error;
            let previous = a;
            a[i] = reflection;
            for j in 1..i {
                a[j] = previous[j] - reflection * previous[i - j];
            }
            error *= 1.0 - reflection * reflection;
            if error <= 0.0 {
                return 0.0;
            }
        }
        (error / power).clamp(0.0, 1.0) as f32
    }

    /// The highest normalised autocorrelation at a period of 2.5 to 15 ms of the
    /// decimated frame, high-passed at about 100 Hz so hum and the slow drift
    /// of pink noise do not count; 0 for a frame too short or silent.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn periodicity(&self) -> f32 {
        let len = self.low_len;
        if len < 2 * PERIODS.end() - PERIODS.start() {
            return 0.0;
        }
        let mut high = [0.0f32; LOW_CAPACITY];
        let (mut previous, mut out) = (self.low[0], 0.0f32);
        for (filtered, &sample) in high.iter_mut().zip(&self.low[..len]) {
            out = sample - previous + 0.92 * out;
            previous = sample;
            *filtered = out;
        }
        let high = &high[..len];
        let mut best = 0.0f64;
        for period in PERIODS {
            let (mut cross, mut early, mut late) = (0.0f64, 0.0f64, 0.0f64);
            for (&now, &then) in high[period..].iter().zip(&high[..len - period]) {
                let (now, then) = (f64::from(now), f64::from(then));
                cross += now * then;
                early += then * then;
                late += now * now;
            }
            if early > f64::MIN_POSITIVE && late > f64::MIN_POSITIVE {
                best = best.max(cross / (early * late).sqrt());
            }
        }
        best as f32
    }

    /// What the frame sounds like: quiet under `floor_rms`, structured by
    /// [`STRUCTURED`] or [`PERIODIC`], else flat.
    #[must_use]
    pub fn kind(&self, floor_rms: f32) -> FrameKind {
        if self.rms() < floor_rms {
            FrameKind::Quiet
        } else if self.flatness() < STRUCTURED || self.periodicity() >= PERIODIC {
            FrameKind::Structured
        } else {
            FrameKind::Flat
        }
    }
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use crate::testing::signals;

    /// The kinds of `samples`' 30 ms frames at `rate`.
    fn kinds(samples: &[f32], rate: usize) -> Vec<FrameKind> {
        samples
            .chunks_exact(rate * 3 / 100)
            .map(|chunk| {
                let mut frame = Analysis::new(rate as u32);
                frame.add(chunk);
                frame.kind(0.001)
            })
            .collect()
    }

    fn mixed(mut voice: Vec<f32>, noise: &[f32]) -> Vec<f32> {
        for (v, n) in voice.iter_mut().zip(noise) {
            *v += n;
        }
        voice
    }

    #[test]
    fn white_and_pink_noise_are_flat_at_both_rates() {
        // Ten seconds, 333 frames: pink noise passes for structured about
        // once in five thousand frames, white noise never.
        for rate in [16_000, 48_000] {
            for (name, noise, most) in [
                ("white", signals::white_noise(rate * 10, 0.05, 7), 0),
                ("pink", signals::pink_noise(rate * 10, 0.05, 7), 3),
            ] {
                let kinds = kinds(&noise, rate);
                assert!(!kinds.contains(&FrameKind::Quiet));
                let structured = kinds.iter().filter(|k| **k == FrameKind::Structured);
                assert!(structured.count() <= most, "{name} noise at {rate} Hz");
            }
        }
    }

    #[test]
    fn a_voice_is_structured_at_both_rates_also_under_noise_10_db_down() {
        for rate in [16_000, 48_000] {
            let voice = signals::vowel(rate, rate as f32, 0.05);
            let under_white = mixed(voice.clone(), &signals::white_noise(rate, 0.016, 3));
            let under_pink = mixed(voice.clone(), &signals::pink_noise(rate, 0.016, 3));
            for (name, samples) in [
                ("clean", voice),
                ("white", under_white),
                ("pink", under_pink),
            ] {
                let kinds = kinds(&samples, rate);
                assert!(
                    kinds.iter().all(|kind| *kind == FrameKind::Structured),
                    "{name} at {rate} Hz: {kinds:?}"
                );
            }
        }
    }

    #[test]
    fn a_voice_under_white_noise_is_periodic_though_flat() {
        let voice = signals::vowel(480, 16_000.0, 0.05);
        let mut frame = Analysis::new(16_000);
        frame.add(&mixed(voice, &signals::white_noise(480, 0.016, 3)));
        assert!(frame.flatness() >= STRUCTURED, "{}", frame.flatness());
        assert!(frame.periodicity() >= PERIODIC, "{}", frame.periodicity());
    }

    #[test]
    fn slices_add_up_to_one_frame() {
        let voice = signals::vowel(1440, 48_000.0, 0.05);
        let mut frame = Analysis::new(48_000);
        for slice in voice.chunks(480) {
            frame.add(slice);
        }
        assert!((frame.rms() - 0.05).abs() < 1e-3);
        assert_eq!(frame.kind(0.001), FrameKind::Structured);
        frame.clear();
        assert_eq!(frame, Analysis::new(48_000));
    }

    #[test]
    fn silence_and_a_short_frame_are_not_structured() {
        let mut frame = Analysis::new(16_000);
        assert_eq!(frame.rms(), 0.0);
        frame.add(&[0.0; 480]);
        assert_eq!(frame.kind(0.0001), FrameKind::Quiet);
        assert_eq!(frame.flatness(), 1.0);
        assert_eq!(frame.periodicity(), 0.0);
        frame.clear();
        frame.add(&[0.5; 4]);
        assert_eq!(frame.flatness(), 1.0);
        assert_eq!(frame.periodicity(), 0.0);
    }

    #[test]
    #[should_panic(expected = "a multiple of 8 kHz")]
    fn a_rate_off_8_khz_is_refused() {
        let _ = Analysis::new(44_100);
    }
}
