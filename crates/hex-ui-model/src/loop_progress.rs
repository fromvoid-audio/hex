//! Loop phase and completed repeats of a launched Console clip.

/// One launched source on a single clock: frames for audio, raw beats for MIDI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchedSource {
    /// Length from the source start to the loop end, or to the end of a one-shot.
    pub first_pass: u64,
    /// Length of the repeated part, or `None` for a one-shot.
    pub cycle: Option<u64>,
    /// Where in the playback the launch begins.
    pub offset: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopProgress {
    /// Position inside the current pass, from 0 up to 1.
    pub fraction: f32,
    /// Passes finished since the launch.
    pub repeats: u64,
}

impl LaunchedSource {
    /// `None` after a one-shot ends and for sources without a length.
    pub fn progress(self, elapsed: u64) -> Option<LoopProgress> {
        let raw = u128::from(self.offset) + u128::from(elapsed);
        let (pass, phase, length) = self.pass_at(raw)?;
        let (launch_pass, ..) = self.pass_at(u128::from(self.offset))?;
        Some(LoopProgress {
            fraction: (phase as f64 / length as f64) as f32,
            repeats: u64::try_from(pass - launch_pass).unwrap_or(u64::MAX),
        })
    }

    /// Finished passes, the position in the current pass and its length.
    fn pass_at(self, raw: u128) -> Option<(u128, u128, u64)> {
        let first = u128::from(self.first_pass);
        if raw < first {
            return Some((0, raw, self.first_pass));
        }
        let cycle = self.cycle.filter(|cycle| *cycle > 0)?;
        let (passes, phase) = (
            (raw - first) / u128::from(cycle),
            (raw - first) % u128::from(cycle),
        );
        Some((passes + 1, phase, cycle))
    }
}

impl LaunchedSource {
    /// Length of the part that repeats, or of the whole one-shot.
    pub fn pass_length(self) -> u64 {
        self.cycle.unwrap_or(self.first_pass)
    }
}

/// Tenths of a beat, rounded, so that a readout only changes when it looks different.
pub fn beat_tenths(raw: u64) -> u64 {
    let one = u128::from(hex_project::BeatTime::ONE.raw());
    u64::try_from((u128::from(raw) * 10 + one / 2) / one).unwrap_or(u64::MAX)
}

/// Tenths of a beat that `frames` last at `micro_bpm`. `None` without a sample rate.
pub fn frame_tenths(frames: u64, sample_rate: u32, micro_bpm: u64) -> Option<u64> {
    let divisor = u128::from(sample_rate) * 6_000_000;
    let scaled = u128::from(frames).checked_mul(u128::from(micro_bpm))?;
    u64::try_from((scaled + divisor / 2).checked_div(divisor)?).ok()
}

/// `16`, or `2.5` where the length is not a whole number of beats.
pub fn tenths_label(tenths: u64) -> String {
    match tenths % 10 {
        0 => (tenths / 10).to_string(),
        part => format!("{}.{part}", tenths / 10),
    }
}

/// Whole beats left until a queued launch, rounded up.
pub fn beats_until(now_raw: u64, due_raw: u64) -> u64 {
    due_raw
        .saturating_sub(now_raw)
        .div_ceil(hex_project::BeatTime::ONE.raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_lengths_read_in_beats_for_midi_and_audio() {
        let one = hex_project::BeatTime::ONE.raw();
        let label = |raw| tenths_label(beat_tenths(raw));
        assert_eq!(label(one * 16), "16");
        assert_eq!(label(one * 5 / 2), "2.5");
        assert_eq!(label(0), "0");
        // Two seconds at 120 bpm are four beats, at 90 bpm three.
        let audio = |bpm| frame_tenths(96_000, 48_000, bpm).map(tenths_label);
        assert_eq!(audio(120_000_000).as_deref(), Some("4"));
        assert_eq!(audio(90_000_000).as_deref(), Some("3"));
        assert_eq!(frame_tenths(96_000, 0, 120_000_000), None);
    }

    #[test]
    fn a_loop_with_an_intro_counts_passes_and_restarts_its_phase() {
        let source = LaunchedSource {
            first_pass: 6,
            cycle: Some(4),
            offset: 0,
        };
        let at = |elapsed| {
            let progress = source.progress(elapsed).unwrap();
            (progress.fraction, progress.repeats)
        };
        assert_eq!(at(0), (0.0, 0));
        assert_eq!(at(3), (0.5, 0));
        assert_eq!(at(6), (0.0, 1));
        assert_eq!(at(8), (0.5, 1));
        assert_eq!(at(14), (0.0, 3));
        assert!(at(u64::MAX).0 < 1.0);
    }

    #[test]
    fn repeats_count_from_the_launch_when_playback_starts_late() {
        let source = LaunchedSource {
            first_pass: 4,
            cycle: Some(4),
            offset: 9,
        };
        assert_eq!(source.progress(0).unwrap().repeats, 0);
        assert_eq!(source.progress(0).unwrap().fraction, 0.25);
        assert_eq!(source.progress(3).unwrap().repeats, 1);
    }

    #[test]
    fn a_one_shot_ends_and_an_empty_source_has_no_progress() {
        let source = LaunchedSource {
            first_pass: 4,
            cycle: None,
            offset: 0,
        };
        assert_eq!(source.progress(3).unwrap().fraction, 0.75);
        assert_eq!(source.progress(4), None);
        let empty = LaunchedSource {
            first_pass: 0,
            cycle: Some(0),
            offset: 0,
        };
        assert_eq!(empty.progress(0), None);
    }

    #[test]
    fn a_queued_launch_counts_down_in_started_beats() {
        let one = hex_project::BeatTime::ONE.raw();
        assert_eq!(beats_until(0, 4 * one), 4);
        assert_eq!(beats_until(1, 4 * one), 4);
        assert_eq!(beats_until(3 * one, 4 * one), 1);
        assert_eq!(beats_until(5 * one, 4 * one), 0);
    }
}
