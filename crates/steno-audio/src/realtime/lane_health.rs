//! A system tap can keep delivering audio with periodic gaps or bursts of
//! broadband noise. Neither trips the stall or silent-lane checks. On the
//! processing thread, [`LaneHealth`] looks for repeated exact zeros at the
//! same positions and for a flat spectrum over a longer window. Both feed
//! the same [`NoiseResponse`] for the recording.

use std::time::Duration;

use steno_core::signal::Analysis;

use crate::SAMPLE_RATE;

/// Samples per analysis: 30 ms at [`SAMPLE_RATE`].
const ANALYSIS: usize = SAMPLE_RATE as usize * 3 / 100;
/// Analyses per block: about one second.
const BLOCK: u16 = 33;
/// Blocks in the window.
const BLOCKS: usize = 20;
/// Analyses in the window.
const WINDOW_ANALYSES: u32 = BLOCK as u32 * BLOCKS as u32;

/// A partially filled tap can leave exactly the same positions empty
/// every 512 samples. Keep phase across processing and analysis boundaries
/// so the starting offset of the tap buffer does not matter.
const PERIOD: usize = 512;
type Positions = [u64; PERIOD / 64];

#[derive(Debug, Clone)]
struct PeriodicGaps {
    phase: usize,
    occupied: Positions,
    previous: Positions,
    energy: f32,
    matching: u8,
    loud_history: u64,
    detected: bool,
}

impl PeriodicGaps {
    const fn new() -> Self {
        Self {
            phase: 0,
            occupied: [0; PERIOD / 64],
            previous: [0; PERIOD / 64],
            energy: 0.0,
            matching: 0,
            loud_history: 0,
            detected: false,
        }
    }

    fn add(&mut self, samples: &[f32]) {
        // A processing backlog can drain an entire burst between watch
        // ticks. Keep the verdict until the restart builds a fresh check.
        if self.detected {
            return;
        }
        for &sample in samples {
            if sample != 0.0 {
                self.occupied[self.phase / 64] |= 1 << (self.phase % 64);
                self.energy += sample * sample;
            }
            self.phase += 1;
            if self.phase == PERIOD {
                self.finish_period();
                if self.detected {
                    return;
                }
            }
        }
    }

    #[allow(clippy::cast_precision_loss)]
    fn finish_period(&mut self) {
        self.phase = 0;
        let positions = std::mem::take(&mut self.occupied);
        let energy = std::mem::take(&mut self.energy);
        if positions != self.previous {
            self.previous = positions;
            self.matching = 0;
            self.loud_history = 0;
        }
        let loud = energy >= PERIOD as f32 * LaneHealth::FLOOR_RMS * LaneHealth::FLOOR_RMS;
        self.matching = self.matching.saturating_add(1);
        self.loud_history = (self.loud_history << 1) | u64::from(loud);
        // 64 identical periods (683 ms), at least eight loud (85 ms).
        // A burst can fade while the same gaps persist.
        if self.matching < 64 || self.loud_history.count_ones() < 8 {
            return;
        }
        // Signal in one eighth to three eighths of the period. Exclude
        // isolated impulses as well as ordinary zero crossings.
        let count: u32 = positions.iter().map(|word| word.count_ones()).sum();
        self.detected = (64..=192).contains(&count);
    }
}

/// Follows one capture's system lane at [`SAMPLE_RATE`].
#[derive(Debug, Clone)]
pub struct LaneHealth {
    frame: Analysis,
    gaps: PeriodicGaps,
    samples: usize,
    /// The current block's analyses, how many were loud, and how many of
    /// those were flat.
    analyses: u16,
    loud: u16,
    flat: u16,
    /// Loud and flat analyses per block over the window, rings from `next`.
    loud_blocks: [u16; BLOCKS],
    flat_blocks: [u16; BLOCKS],
    next: usize,
    filled: usize,
    broadband_noise: bool,
}

impl Default for LaneHealth {
    fn default() -> Self {
        Self::new()
    }
}

impl LaneHealth {
    /// Window for broadband noise. Tens of seconds, so a pause
    /// in the call or a burst of noise does not decide it.
    pub const WINDOW: Duration = Duration::from_millis(BLOCKS as u64 * BLOCK as u64 * 30);
    /// An analysis under this RMS (-55 dBFS) is quiet and never counts: a far
    /// end that says nothing, or a call app's comfort noise.
    pub const FLOOR_RMS: f32 = 0.001_778_279_4;
    /// A loud analysis flatter than this is noise. Measured at 48 kHz over
    /// real calls (`.plans/2026-12-30-system-lane-health.md`): the median
    /// of a healthy far end's loud analyses is 0.002 to 0.004, the broken
    /// tap's 0.04.
    pub const FLAT: f32 = 0.01;
    /// The share of the window's analyses that must be loud, 2 s of 20, so a
    /// lane that is all but silent is not judged on a click or a cough.
    pub const LOUD_SHARE: f32 = 0.1;
    /// The share of the loud analyses that must be flat. Healthy calls
    /// reach 0.41 at most; the broken tap stays at 0.93 or more.
    pub const NOISE_SHARE: f32 = 0.7;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            frame: Analysis::new(),
            gaps: PeriodicGaps::new(),
            samples: 0,
            analyses: 0,
            loud: 0,
            flat: 0,
            loud_blocks: [0; BLOCKS],
            flat_blocks: [0; BLOCKS],
            next: 0,
            filled: 0,
            broadband_noise: false,
        }
    }

    /// Reports periodic gaps or sustained broadband noise in the system
    /// lane. Confirmed gaps stay set until restart. No allocation or lock.
    #[inline]
    pub fn push(&mut self, frame: &[f32]) -> bool {
        let mut rest = frame;
        while !rest.is_empty() {
            let take = rest.len().min(ANALYSIS - self.samples);
            self.frame.add(&rest[..take]);
            self.gaps.add(&rest[..take]);
            self.samples += take;
            rest = &rest[take..];
            if self.samples == ANALYSIS {
                self.analysed();
            }
        }
        self.gaps.detected || self.broadband_noise
    }

    #[allow(clippy::cast_precision_loss)]
    fn analysed(&mut self) {
        if self.frame.rms() >= Self::FLOOR_RMS {
            self.loud += 1;
            if self.frame.flatness() > Self::FLAT {
                self.flat += 1;
            }
        }
        self.frame.clear();
        self.samples = 0;
        self.analyses += 1;
        if self.analyses < BLOCK {
            return;
        }
        self.loud_blocks[self.next] = self.loud;
        self.flat_blocks[self.next] = self.flat;
        self.next = (self.next + 1) % BLOCKS;
        self.filled = (self.filled + 1).min(BLOCKS);
        self.analyses = 0;
        self.loud = 0;
        self.flat = 0;
        let loud: u32 = self.loud_blocks.iter().map(|&b| u32::from(b)).sum();
        let flat: u32 = self.flat_blocks.iter().map(|&b| u32::from(b)).sum();
        self.broadband_noise = self.filled == BLOCKS
            && loud as f32 >= Self::LOUD_SHARE * WINDOW_ANALYSES as f32
            && flat as f32 >= Self::NOISE_SHARE * loud as f32;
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

/// The session restarts with a fresh [`LaneHealth`] and warns once if
/// either check trips again during the recording.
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
            .fold(false, |_, frame| health.push(frame))
    }

    /// Whether a fresh lane is noisy after `samples`.
    fn noisy_after(samples: &[f32]) -> bool {
        feed(&mut LaneHealth::new(), samples)
    }

    fn seconds(window: f32) -> usize {
        (RATE as f32 * window) as usize
    }

    /// `seconds` of `burst` then `gap` over and over, each part made by
    /// `make(samples, seed)`, the gap silent.
    fn bursts(
        seconds_total: f32,
        burst: f32,
        gap: f32,
        make: impl Fn(usize, u64) -> Vec<f32>,
    ) -> Vec<f32> {
        let mut lane = Vec::new();
        let mut seed = 1;
        while lane.len() < seconds(seconds_total) {
            lane.extend(make(seconds(burst), seed));
            lane.extend(vec![0.0; seconds(gap)]);
            seed += 1;
        }
        lane.truncate(seconds(seconds_total));
        lane
    }

    /// dBFS as an RMS.
    fn rms(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    /// Signal in part of each period, fading below the floor after a burst.
    fn gapped(offset: usize, loud_samples: usize) -> Vec<f32> {
        (0..2 * RATE)
            .map(|i| {
                if (i + offset) % PERIOD >= 142 {
                    0.0
                } else if i < loud_samples {
                    0.05
                } else {
                    0.0001
                }
            })
            .collect()
    }

    #[test]
    fn repeating_gaps_trip_on_a_short_burst_even_across_frame_boundaries() {
        for offset in [0, 37, 197, 490] {
            let lane = gapped(offset, 5 * ANALYSIS);
            let mut health = LaneHealth::new();
            let mut frames = lane.as_chunks::<FRAME_SIZE>().0.iter();
            assert_eq!(frames.position(|frame| health.push(frame)), Some(68));
            // An entire burst and the return to healthy audio can drain
            // between watch ticks. Only a fresh capture clears the fault.
            let voice = signals::vowel(RATE, SAMPLE_RATE as f32, 0.05);
            assert!(feed(&mut health, &voice));
            assert!(!noisy_after(&voice));
        }
    }

    #[test]
    fn quiet_gaps_and_brief_or_moving_patterns_do_not_trip() {
        let mut moving = gapped(0, 2 * RATE);
        for period in moving.as_chunks_mut::<PERIOD>().0.iter_mut().step_by(2) {
            period.rotate_right(40);
        }
        for lane in [gapped(0, 0), gapped(0, 2 * ANALYSIS), moving] {
            let mut health = LaneHealth::new();
            assert!(!lane.chunks(137).any(|chunk| health.push(chunk)));
        }
    }

    #[test]
    fn a_staccato_chord_with_long_silent_gaps_does_not_trip() {
        let chord = bursts(22.0, 0.1, 0.3, |n, _| {
            (0..n)
                .map(|i| {
                    let t = std::f32::consts::TAU * i as f32 / RATE as f32;
                    0.1 * ((220.0 * t).sin() + (277.0 * t).sin() + (330.0 * t).sin())
                })
                .collect()
        });
        let mut health = LaneHealth::new();
        assert!(!chord.chunks(FRAME_SIZE).any(|frame| health.push(frame)));
    }

    #[test]
    fn the_window_is_tens_of_seconds() {
        assert_eq!(LaneHealth::WINDOW, Duration::from_millis(19_800));
    }

    #[test]
    fn steady_white_and_pink_noise_are_noisy_once_the_window_is_full() {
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
    fn bursts_of_noise_with_quiet_gaps_are_noisy() {
        // The broken tap's shape: bursts of about 0.3 s at about -40 dBFS,
        // a quarter of the time, silent between.
        let lane = bursts(21.0, 0.3, 0.9, |n, seed| {
            signals::pink_noise(n, rms(-40.0), seed)
        });
        assert!(noisy_after(&lane));
        assert!(!noisy_after(&lane[..seconds(15.0)]), "not before");
        // As quiet as its quieter bursts, -50 dBFS, still.
        let quiet = bursts(21.0, 0.3, 0.9, |n, seed| {
            signals::white_noise(n, rms(-50.0), seed)
        });
        assert!(noisy_after(&quiet));
    }

    #[test]
    fn silence_and_quiet_noise_are_never_noisy() {
        let long = seconds(60.0);
        assert!(!noisy_after(&vec![0.0; long]));
        // Comfort noise at -60 dBFS, steady and in bursts.
        assert!(!noisy_after(&signals::pink_noise(long, rms(-60.0), 5)));
        let comfort = bursts(60.0, 0.3, 0.9, |n, seed| {
            signals::white_noise(n, rms(-60.0), seed)
        });
        assert!(!noisy_after(&comfort));
    }

    #[test]
    fn a_click_in_a_silent_lane_is_not_judged() {
        // One second of noise in twenty: under the loud share.
        let mut lane = vec![0.0; seconds(19.0)];
        lane.extend(signals::white_noise(seconds(1.0), 0.01, 7));
        lane.extend(vec![0.0; seconds(5.0)]);
        assert!(!noisy_after(&lane));
    }

    #[test]
    fn a_voice_is_never_noisy() {
        let long = seconds(40.0);
        assert!(!noisy_after(&signals::vowel(
            long,
            SAMPLE_RATE as f32,
            0.05
        )));
        // Talk spurts of 1.5 s with pauses of 2 s, at -26 dBFS.
        let spurts = bursts(40.0, 1.5, 2.0, |n, _| {
            signals::vowel(n, SAMPLE_RATE as f32, rms(-26.0))
        });
        assert!(!noisy_after(&spurts));
    }

    #[test]
    fn some_noise_between_speech_does_not_count() {
        // Two seconds of voice, then one of noise, over and over: a third
        // of the loud part is flat.
        let mut lane = Vec::new();
        for seed in 0..12 {
            lane.extend(signals::vowel(seconds(2.0), SAMPLE_RATE as f32, 0.05));
            lane.extend(signals::pink_noise(seconds(1.0), 0.01, seed + 1));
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
            !feed(
                &mut health,
                &signals::vowel(seconds(10.0), SAMPLE_RATE as f32, 0.05)
            ),
            "ten seconds of voice bring the flat share under 70 %"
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
