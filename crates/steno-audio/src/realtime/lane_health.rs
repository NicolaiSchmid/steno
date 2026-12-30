//! The system lane's health check. A system tap can go on delivering a
//! steady broadband noise in place of the call (cause unknown, seen once
//! on macOS): the lane is loud and never silent, so neither the stall
//! watch nor the silent-lane check notices. [`LaneHealth`] follows the
//! lane on the processing thread, without allocating, and calls it noisy
//! once nearly all of the last [`LaneHealth::WINDOW`] was loud and flat
//! ([`steno_core::signal`]). Silence is never noise, and speech, whose
//! voiced sounds are structured, never fills the window. [`NoiseResponse`]
//! is what the session does about it: restart the capture once, then warn.

use std::time::Duration;

use steno_core::signal::{Analysis, FrameKind};

use crate::SAMPLE_RATE;

/// Samples per analysis: 30 ms at [`SAMPLE_RATE`].
const ANALYSIS: usize = SAMPLE_RATE as usize * 3 / 100;
/// Analyses per block: about one second.
const BLOCK: u16 = 33;
/// Blocks in the window.
const BLOCKS: usize = 20;

/// Follows one capture's system lane at [`SAMPLE_RATE`].
#[derive(Debug, Clone)]
pub struct LaneHealth {
    frame: Analysis,
    samples: usize,
    /// The current block's analyses, and how many were noise.
    analyses: u16,
    flat: u16,
    /// Noise analyses per block over the window, a ring from `next`.
    blocks: [u16; BLOCKS],
    next: usize,
    filled: usize,
    noisy: bool,
}

impl Default for LaneHealth {
    fn default() -> Self {
        Self::new()
    }
}

impl LaneHealth {
    /// How much of the lane is judged at once: tens of seconds, so a pause
    /// in the call over a noisy line does not count.
    pub const WINDOW: Duration = Duration::from_millis(BLOCKS as u64 * BLOCK as u64 * 30);
    /// An analysis under this RMS (-50 dBFS) is quiet, never noise: a far
    /// end that says nothing, or a call app's comfort noise.
    pub const FLOOR_RMS: f32 = 0.003_16;
    /// The share of the window's analyses that must be loud and flat.
    /// Broadband noise scores 99.9 %; speech under a hiss 10 dB below it
    /// about 90 % at most, its pauses counting as hiss.
    pub const NOISE_SHARE: f32 = 0.97;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            frame: Analysis::new(SAMPLE_RATE as u32),
            samples: 0,
            analyses: 0,
            flat: 0,
            blocks: [0; BLOCKS],
            next: 0,
            filled: 0,
            noisy: false,
        }
    }

    /// Follows one more frame of the lane; returns [`Self::is_noisy`]. No
    /// allocation, no lock.
    #[inline]
    pub fn push(&mut self, frame: &[f32]) -> bool {
        let mut rest = frame;
        while !rest.is_empty() {
            let take = rest.len().min(ANALYSIS - self.samples);
            self.frame.add(&rest[..take]);
            self.samples += take;
            rest = &rest[take..];
            if self.samples == ANALYSIS {
                self.analysed();
            }
        }
        self.noisy
    }

    /// Whether nearly all of the last [`Self::WINDOW`] was loud and flat.
    #[must_use]
    pub fn is_noisy(&self) -> bool {
        self.noisy
    }

    fn analysed(&mut self) {
        if self.frame.kind(Self::FLOOR_RMS) == FrameKind::Flat {
            self.flat += 1;
        }
        self.frame.clear();
        self.samples = 0;
        self.analyses += 1;
        if self.analyses < BLOCK {
            return;
        }
        self.blocks[self.next] = self.flat;
        self.next = (self.next + 1) % BLOCKS;
        self.filled = (self.filled + 1).min(BLOCKS);
        self.analyses = 0;
        self.flat = 0;
        let flat: u32 = self.blocks.iter().map(|&b| u32::from(b)).sum();
        let needed = (Self::NOISE_SHARE * f32::from(BLOCK) * BLOCKS as f32).ceil() as u32;
        self.noisy = self.filled == BLOCKS && flat >= needed;
    }
}

/// What the session does when the system lane is noisy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseAction {
    /// Restart the capture, once per recording.
    Restart,
    /// The lane is noisy after the restart too: tell the user, once.
    Warn,
}

/// The session's answer to a noisy system lane over one recording: the
/// first time a restart, which builds a fresh [`LaneHealth`] that needs a
/// whole window again; the next time a warning; then nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoiseResponse {
    restarted: bool,
    warned: bool,
}

impl NoiseResponse {
    /// The action for a lane judged noisy now; `None` once both were taken.
    pub fn noisy(&mut self) -> Option<NoiseAction> {
        if !self.restarted {
            self.restarted = true;
            Some(NoiseAction::Restart)
        } else if !self.warned {
            self.warned = true;
            Some(NoiseAction::Warn)
        } else {
            None
        }
    }
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use steno_core::testing::signals;

    use super::*;
    use crate::FRAME_SIZE;

    const RATE: usize = SAMPLE_RATE as usize;

    /// Feeds `samples` to `health` in processing frames; the last verdict.
    fn feed(health: &mut LaneHealth, samples: &[f32]) -> bool {
        samples
            .as_chunks::<FRAME_SIZE>()
            .0
            .iter()
            .fold(health.is_noisy(), |_, frame| health.push(frame))
    }

    /// Whether a fresh lane is noisy after `samples`.
    fn noisy_after(samples: &[f32]) -> bool {
        feed(&mut LaneHealth::new(), samples)
    }

    fn seconds(window: f32) -> usize {
        (RATE as f32 * window) as usize
    }

    #[test]
    fn the_window_is_tens_of_seconds() {
        assert_eq!(LaneHealth::WINDOW, Duration::from_millis(19_800));
    }

    #[test]
    fn white_and_pink_noise_are_noisy_once_the_window_is_full() {
        let full = seconds(LaneHealth::WINDOW.as_secs_f32() + 0.5);
        for noise in [
            signals::white_noise(full, 0.01, 3),
            signals::pink_noise(full, 0.01, 3),
        ] {
            assert!(noisy_after(&noise));
            assert!(!noisy_after(&noise[..seconds(15.0)]), "not before");
        }
    }

    #[test]
    fn silence_and_quiet_noise_are_never_noisy() {
        let long = seconds(60.0);
        assert!(!noisy_after(&vec![0.0; long]));
        // Comfort noise at -60 dBFS.
        assert!(!noisy_after(&signals::pink_noise(long, 0.001, 5)));
    }

    #[test]
    fn a_voice_is_never_noisy_even_under_noise_10_db_down() {
        let long = seconds(40.0);
        let voice = signals::vowel(long, SAMPLE_RATE as f32, 0.05);
        assert!(!noisy_after(&voice));
        for noise in [
            signals::pink_noise(long, 0.016, 9),
            signals::white_noise(long, 0.016, 9),
        ] {
            let mut under = voice.clone();
            for (v, n) in under.iter_mut().zip(noise) {
                *v += n;
            }
            assert!(!noisy_after(&under));
        }
    }

    #[test]
    fn speech_now_and_then_keeps_a_noisy_line_from_counting() {
        // Five seconds of noise, then one of voice, over and over.
        let mut lane = Vec::new();
        for seed in 0..8 {
            lane.extend(signals::pink_noise(seconds(5.0), 0.01, seed + 1));
            lane.extend(signals::vowel(seconds(1.0), SAMPLE_RATE as f32, 0.05));
        }
        assert!(!noisy_after(&lane));
    }

    #[test]
    fn the_verdict_follows_the_window() {
        let mut health = LaneHealth::new();
        assert!(feed(
            &mut health,
            &signals::white_noise(seconds(25.0), 0.01, 3)
        ));
        assert!(
            !feed(&mut health, &vec![0.0; seconds(5.0)]),
            "five quiet seconds bring the share under 97 %"
        );
    }

    #[test]
    fn a_noisy_lane_restarts_once_then_warns_once() {
        let mut response = NoiseResponse::default();
        assert_eq!(response.noisy(), Some(NoiseAction::Restart));
        assert_eq!(response.noisy(), Some(NoiseAction::Warn));
        assert_eq!(response.noisy(), None);
        assert_eq!(response.noisy(), None);
    }
}
