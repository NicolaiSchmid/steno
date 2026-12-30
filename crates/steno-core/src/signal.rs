//! How loud a short frame of audio is and how flat its spectrum, for the
//! capture's system-lane health check (`steno-audio`). Pure, and free of
//! allocation, so the capture's processing thread can call it.
//!
//! An [`Analysis`] measures a frame of 20 to 40 ms. Its RMS, and its
//! spectral flatness: the geometric over the arithmetic mean of the power
//! spectrum, near 0 when the power sits in a few bands (a voice's formants,
//! or a call codec's output, which holds nothing above its band), near 1 for
//! white noise. Flatness is estimated without a Fourier transform, as the
//! residual power of an order-[`ORDER`] linear predictor over the frame's
//! power (the Kolmogorov–Szegő formula).
//!
//! ```
//! use steno_core::signal::Analysis;
//!
//! let mut frame = Analysis::new();
//! let tone: Vec<f32> = (0..1440).map(|n| 0.1 * (n as f32 * 0.07).sin()).collect();
//! frame.add(&tone);
//! assert!(frame.flatness() < 0.001);
//! frame.clear();
//! frame.add(&[0.0; 1440]);
//! assert_eq!(frame.rms(), 0.0);
//! ```

/// The predictor's order: enough to follow three or four formants, and 13
/// multiply-adds per sample.
pub const ORDER: usize = 12;

/// One frame's measures, built from one or more slices: a frame cut into
/// slices measures the same as the frame whole. No allocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Analysis {
    /// The first [`ORDER`] + 1 autocorrelation lags, and the sample count.
    lags: [f64; ORDER + 1],
    samples: usize,
    /// The frame's last [`ORDER`] samples, the latest first, for the lags
    /// that reach back into an earlier slice.
    history: [f32; ORDER],
}

impl Default for Analysis {
    fn default() -> Self {
        Self::new()
    }
}

impl Analysis {
    /// An empty frame.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            lags: [0.0; ORDER + 1],
            samples: 0,
            history: [0.0; ORDER],
        }
    }

    /// Adds `samples` to the frame.
    pub fn add(&mut self, samples: &[f32]) {
        for &x in samples {
            let wide = f64::from(x);
            self.lags[0] += wide * wide;
            for (value, &earlier) in self.lags[1..].iter_mut().zip(&self.history) {
                *value += wide * f64::from(earlier);
            }
            self.history.copy_within(..ORDER - 1, 1);
            self.history[0] = x;
        }
        self.samples += samples.len();
    }

    /// Starts the next frame.
    pub const fn clear(&mut self) {
        *self = Self::new();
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
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use super::*;
    use crate::testing::signals;

    /// The flatness of each 30 ms frame of `samples` at 48 kHz.
    fn flatness(samples: &[f32]) -> Vec<f32> {
        samples
            .as_chunks::<1440>()
            .0
            .iter()
            .map(|chunk| {
                let mut frame = Analysis::new();
                frame.add(chunk);
                frame.flatness()
            })
            .collect()
    }

    #[test]
    fn noise_is_flat_and_a_voice_is_not() {
        let second = 48_000;
        let white = flatness(&signals::white_noise(second, 0.05, 7));
        let pink = flatness(&signals::pink_noise(second, 0.05, 7));
        let voice = flatness(&signals::vowel(second, 48_000.0, 0.05));
        assert!(white.iter().all(|f| *f > 0.5), "{white:?}");
        assert!(pink.iter().all(|f| *f > 0.05), "{pink:?}");
        assert!(voice.iter().all(|f| *f < 0.005), "{voice:?}");
    }

    #[test]
    fn slices_add_up_to_one_frame() {
        let voice = signals::vowel(1440, 48_000.0, 0.05);
        let mut whole = Analysis::new();
        whole.add(&voice);
        let mut frame = Analysis::new();
        for slice in voice.chunks(480) {
            frame.add(slice);
        }
        assert!((frame.rms() - 0.05).abs() < 1e-3);
        assert!((frame.flatness() - whole.flatness()).abs() <= 1e-6 * whole.flatness());
        frame.clear();
        assert_eq!(frame, Analysis::new());
    }

    #[test]
    fn silence_and_a_short_frame_are_flat_and_quiet() {
        let mut frame = Analysis::new();
        assert_eq!(frame.rms(), 0.0);
        frame.add(&[0.0; 480]);
        assert_eq!(frame.rms(), 0.0);
        assert_eq!(frame.flatness(), 1.0);
        frame.clear();
        frame.add(&[0.5; 4]);
        assert_eq!(frame.flatness(), 1.0);
    }
}
