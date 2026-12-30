//! Short synthetic signals for the tests of [`crate::signal`] and the code
//! built on it: seeded noise and a vowel-like voiced sound, never a
//! recording.

/// A small xorshift generator, so a seed gives the same noise everywhere.
struct Noise(u64);

impl Noise {
    /// Uniform in `-1..1`.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 40) as f32 / (1u64 << 23) as f32) - 1.0
    }
}

/// `samples` scaled so their RMS is `rms`.
#[allow(clippy::cast_precision_loss)]
fn at_rms(mut samples: Vec<f32>, rms: f32) -> Vec<f32> {
    let now = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32).sqrt();
    if now > 0.0 {
        for x in &mut samples {
            *x *= rms / now;
        }
    }
    samples
}

/// `count` samples of white noise at `rms`.
#[must_use]
pub fn white_noise(count: usize, rms: f32, seed: u64) -> Vec<f32> {
    let mut noise = Noise(seed.max(1));
    at_rms((0..count).map(|_| noise.next()).collect(), rms)
}

/// `count` samples of pink noise at `rms`: white noise through Paul
/// Kellett's economy filter, about 3 dB per octave down.
#[must_use]
pub fn pink_noise(count: usize, rms: f32, seed: u64) -> Vec<f32> {
    let mut noise = Noise(seed.max(1));
    let (mut b0, mut b1, mut b2) = (0.0f32, 0.0f32, 0.0f32);
    let samples = (0..count)
        .map(|_| {
            let white = noise.next();
            b0 = 0.99765 * b0 + white * 0.099_046;
            b1 = 0.963 * b1 + white * 0.296_516_4;
            b2 = 0.57 * b2 + white * 1.052_691_3;
            b0 + b1 + b2 + white * 0.1848
        })
        .collect();
    at_rms(samples, rms)
}

/// `count` samples at `rate` of a sustained vowel at `rms`: a 120 Hz pulse
/// train through three formant resonators (700, 1200 and 2600 Hz), as a
/// source-filter model of a voice.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn vowel(count: usize, rate: f32, rms: f32) -> Vec<f32> {
    let period = (rate / 120.0) as usize;
    let mut signal: Vec<f32> = (0..count)
        .map(|n| if n % period == 0 { 1.0 } else { 0.0 })
        .collect();
    for (frequency, bandwidth) in [(700.0f32, 80.0f32), (1200.0, 90.0), (2600.0, 120.0)] {
        let radius = (-std::f32::consts::PI * bandwidth / rate).exp();
        let theta = 2.0 * std::f32::consts::PI * frequency / rate;
        let (a1, a2) = (2.0 * radius * theta.cos(), -radius * radius);
        let (mut y1, mut y2) = (0.0f32, 0.0f32);
        for x in &mut signal {
            let y = *x + a1 * y1 + a2 * y2;
            y2 = y1;
            y1 = y;
            *x = y;
        }
    }
    at_rms(signal, rms)
}
