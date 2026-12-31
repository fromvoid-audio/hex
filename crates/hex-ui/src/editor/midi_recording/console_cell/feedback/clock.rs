//! Cell countdowns use tenths of a second. Loop position uses whole percent.
//! No editor timer or accumulated paint deltas enter either calculation.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cue {
    Preparing,
    Count(u8),
    Starting(u64),
    Recording,
    Queued,
    Finishing(u64),
    Playing(u8),
    Stopping,
    Joining,
    Saved,
    Fault,
}

#[derive(Clone, Copy)]
pub(super) struct Clock {
    pub frame: u64,
    pub rate: u32,
    pub beat: Option<u64>,
}

impl Clock {
    fn tenths(self, target: u64) -> u64 {
        target
            .saturating_sub(self.frame)
            .saturating_mul(10)
            .div_ceil(u64::from(self.rate.max(1)))
    }

    pub(super) fn start(self, target: Option<u64>) -> Cue {
        target.map_or(Cue::Preparing, |at| Cue::Starting(self.tenths(at)))
    }

    pub(super) fn finish(self, first: Option<(u64, u64)>, end: Option<(u64, u64)>) -> Cue {
        let Some((cut, beat)) = end else {
            return Cue::Queued;
        };
        if self.frame < cut {
            return Cue::Finishing(self.tenths(cut));
        }
        let Some((origin, start_beat)) = first else {
            return Cue::Joining;
        };
        // Clocked clips continue to follow tempo. An immediate take may
        // have only an absolute frame window, with no projected end beat.
        let (elapsed, period) = match self.beat {
            Some(now) if now >= beat && beat > start_beat => (now - beat, beat - start_beat),
            _ if cut > origin => (self.frame - cut, cut - origin),
            _ => return Cue::Joining,
        };
        Cue::Playing((u128::from(elapsed % period) * 100 / u128::from(period)) as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn countdown_and_loop_position_follow_device_time_after_a_paused_editor() {
        let clock = Clock {
            frame: 48_001,
            rate: 48_000,
            beat: None,
        };
        assert_eq!(clock.start(Some(96_000)), Cue::Starting(10));
        assert_eq!(clock.start(None), Cue::Preparing);
        assert_eq!(clock.finish(None, None), Cue::Queued);
        let first = (0, 0);
        let end = (96_000, 4_000);
        assert_eq!(clock.finish(Some(first), Some(end)), Cue::Finishing(10));
        let at = Clock {
            frame: 96_000,
            ..clock
        };
        assert_eq!(at.finish(Some(first), Some(end)), Cue::Playing(0));
        let later = Clock {
            frame: 96_000 * 121 + 24_000,
            ..clock
        };
        assert_eq!(later.finish(Some(first), Some(end)), Cue::Playing(25));
        let changed = Clock {
            beat: Some(4_000 * 143 + 2_500),
            ..later
        };
        assert_eq!(changed.finish(Some(first), Some(end)), Cue::Playing(62));
        let last = Clock {
            frame: 95_999,
            ..clock
        };
        assert_eq!(last.finish(Some(first), Some(end)), Cue::Finishing(1));
        assert_eq!(last.start(Some(95_990)), Cue::Starting(0));
    }
}
