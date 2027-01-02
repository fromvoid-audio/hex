//! Musical boundaries for a new Console take. Both media paths use performance
//! frames, including across Arrangement loops. Planning never changes a route.
use super::{LaunchQuantization as Grid, SessionPlayback, SessionPlaybackError as Error};
use hex_project::BeatTime;

mod audio;
mod window;
pub use audio::AudioCycle;

/// Quantize at or after this performance frame, even across a song loop.
/// A rolling count-in can therefore be armed before the last click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    pub grid: Grid,
    pub earliest: u64,
}

impl From<Grid> for Start {
    fn from(grid: Grid) -> Self {
        Self { grid, earliest: 0 }
    }
}

/// One exact projection of a grid line. A new transport epoch invalidates it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Boundary {
    pub frame: u64,
    pub beat: BeatTime,
    pub epoch: u64,
    pub grid: Grid,
    earliest: u64,
}

/// Preparation can span a scheduled cut. The replacement target must be
/// acknowledged before the previous source can be released.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Punch {
    Ready(Boundary),
    Missed { requested: Boundary, next: Boundary },
}

/// The start is included and the end belongs to the first replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TakeWindow {
    pub start: Boundary,
    pub end: Boundary,
}

impl SessionPlayback {
    /// `earliest` is the earliest permitted frame, including a count-in when
    /// requested. From stopped, preparation precedes transport and the first
    /// eligible sample is the punch. While rolling the launch grid applies.
    pub fn recording_start(
        &self,
        grid: Grid,
        epoch: u64,
        earliest: u64,
    ) -> Result<Boundary, Error> {
        let eligible = self.performance_frame().max(earliest);
        let (frame, beat) = self.scheduled_from(grid, eligible)?;
        Ok(Boundary {
            frame,
            beat,
            epoch,
            grid,
            earliest,
        })
    }

    /// Check the prepared graph and epoch before transferring the track.
    /// A valid future punch remains scheduled for its original sample.
    pub fn confirm_recording_start(&self, requested: Boundary, epoch: u64) -> Result<Punch, Error> {
        if requested.epoch != epoch {
            return Err(Error::InvalidCommand);
        }
        // Recompute for tempo, meter and anchor changes as well as late
        // delivery. Keep the requested count-in floor across retargeting.
        let next = self.recording_start(requested.grid, epoch, requested.earliest)?;
        if next == requested {
            return Ok(Punch::Ready(requested));
        }
        Ok(Punch::Missed { requested, next })
    }

    /// A finish already requested at punch-in still records a positive loop.
    /// Project the next line from the absolute clock, including for triplets.
    pub fn recording_window(
        &self,
        start: Boundary,
        grid: Grid,
        epoch: u64,
    ) -> Result<TakeWindow, Error> {
        if start.epoch != epoch || !self.playing() {
            return Err(Error::InvalidCommand);
        }
        let earliest = start
            .frame
            .checked_add(1)
            .ok_or(Error::ArithmeticOverflow)?;
        let end = self.recording_start(grid, epoch, earliest)?;
        if end.frame <= start.frame || end.beat <= start.beat {
            return Err(Error::TempoConversion);
        }
        Ok(TakeWindow { start, end })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionPlaybackCommand;
    use crate::{PreparedRevision, SineTable};
    use hex_project::{LoopRegion, Meter, MeterPoint, Project, Snapshot, Tempo, TempoPoint};
    use std::{collections::BTreeMap, sync::Arc};

    fn session(setup: impl FnOnce(&mut Snapshot)) -> SessionPlayback {
        let mut snapshot = Project::new(8_000).unwrap().snapshot();
        setup(&mut snapshot);
        let project = Project::from_snapshot(snapshot).unwrap();
        let revision =
            PreparedRevision::prepare(&project, &BTreeMap::new(), Arc::new(SineTable::new()), None)
                .unwrap();
        SessionPlayback::new(Arc::new(revision)).unwrap()
    }

    fn roll(runtime: &mut SessionPlayback, at: u64) {
        runtime.apply(SessionPlaybackCommand::Seek(at)).unwrap();
        runtime.apply(SessionPlaybackCommand::Play).unwrap();
        assert_eq!(runtime.performance_frame(), at);
    }

    #[test]
    fn both_capture_sources_get_the_same_half_open_window_and_free_start() {
        let mut runtime = session(|_| {});
        roll(&mut runtime, 9_000);
        let bar = runtime.recording_start(Grid::OneBar, 7, 0).unwrap();
        let quarter = runtime.recording_start(Grid::Quarter, 7, 0).unwrap();
        let free = runtime.recording_start(Grid::Immediate, 7, 0).unwrap();
        assert_eq!(
            (bar.frame, quarter.frame, free.frame),
            (16_000, 12_000, 9_000)
        );
        runtime.render(&mut vec![[0.0; 2]; 4_317]).unwrap();
        for (start, grid, frames) in [(quarter, Grid::Quarter, 4_000), (free, Grid::OneBar, 7_000)]
        {
            let window = runtime.recording_window(start, grid, 7).unwrap();
            assert_eq!(window.end.frame, 16_000);
            assert_eq!(window.end.beat, BeatTime::from_quarters(4).unwrap());
            assert_eq!(window.end.frame - window.start.frame, frames);
        }
        let first = runtime.recording_window(bar, Grid::OneBar, 7).unwrap();
        assert_eq!(first.end.frame, 32_000);
        assert!(runtime.recording_window(free, Grid::OneBar, 8).is_err());
    }

    #[test]
    fn a_missed_punch_requires_a_new_target_and_a_stopped_count_has_no_backdating() {
        let mut runtime = session(|_| {});
        let stopped = runtime.recording_start(Grid::OneBar, 7, 1_703).unwrap();
        assert_eq!(stopped.frame, 1_703);
        assert!(
            runtime
                .recording_window(stopped, Grid::Immediate, 7)
                .is_err()
        );
        assert!(!runtime.playing());
        assert_eq!(
            runtime.confirm_recording_start(stopped, 7).unwrap(),
            Punch::Ready(stopped)
        );
        roll(&mut runtime, 8_989);
        let requested = runtime.recording_start(Grid::Quarter, 7, 0).unwrap();
        assert_eq!(
            runtime.confirm_recording_start(requested, 7).unwrap(),
            Punch::Ready(requested)
        );
        runtime.render(&mut vec![[0.0; 2]; 3_012]).unwrap();
        assert!(runtime.confirm_recording_start(requested, 8).is_err());
        let next = runtime.recording_start(Grid::Quarter, 7, 0).unwrap();
        assert_eq!(next.frame, 16_000);
        assert_eq!(
            runtime.confirm_recording_start(requested, 7).unwrap(),
            Punch::Missed { requested, next }
        );
        assert_eq!(runtime.performance_frame(), 12_001);
    }

    #[test]
    fn every_grid_is_exact_before_on_and_after_a_line_for_odd_partitions() {
        let mut runtime = session(|_| {});
        for grid in Grid::GLOBAL_CHOICES {
            let mut output = [[0.0; 2]; 128];
            // 32 quarters is common to every global division, including triplets.
            for (at, quantum) in [(127_999, 37), (128_000, 64), (128_001, 128)] {
                roll(&mut runtime, at - 257);
                let mut left = 257;
                while left > 0 {
                    let n = left.min(quantum);
                    runtime.render(&mut output[..n]).unwrap();
                    left -= n;
                }
                let requested = runtime.recording_start(grid, 42, 0).unwrap();
                let expected = runtime.scheduled_at(grid).unwrap();
                assert_eq!(
                    (requested.frame, requested.beat),
                    expected,
                    "{grid:?} at {at}"
                );
                assert!(requested.frame >= at);
                let window = runtime.recording_window(requested, grid, 42).unwrap();
                let next = runtime.scheduled_from(grid, requested.frame + 1).unwrap();
                assert_eq!((window.end.frame, window.end.beat), next);
                assert!(window.end.frame > requested.frame && window.end.beat > requested.beat);
                if grid == Grid::Immediate {
                    assert_eq!((requested.frame, window.end.frame), (at, at + 1));
                } else if at <= 128_000 {
                    assert_eq!(requested.frame, 128_000);
                } else {
                    assert!(requested.frame > 128_001);
                }
            }
        }
    }

    #[test]
    fn performance_time_continues_across_an_arrangement_wrap_and_a_tempo_change() {
        let mut runtime = session(|s| {
            s.meter_points = vec![MeterPoint::new(BeatTime::ZERO, Meter::new(7, 8).unwrap())];
            s.tempo_points.push(TempoPoint::new(
                BeatTime::ONE,
                Tempo::new(60_000_000).unwrap(),
            ));
            s.loop_region = Some(LoopRegion::new(0, 12_000, true).unwrap());
        });
        roll(&mut runtime, 11_991);
        let before = runtime.recording_start(Grid::OneBar, 7, 0).unwrap();
        runtime.render(&mut [[0.0; 2]; 37]).unwrap();
        assert_eq!(
            (runtime.arrangement_frame(), runtime.performance_frame()),
            (28, 12_028)
        );
        let after = runtime.recording_start(Grid::OneBar, 7, 0).unwrap();
        assert_eq!(after, before);
        assert_eq!(before.beat.raw(), BeatTime::ONE.raw() * 7 / 2);
        // Two beats per pass, 4,000 + 8,000 frames. A further beat
        // and a half in the next pass costs 4,000 + 4,000.
        assert_eq!(before.frame, 20_000);
        let end = runtime
            .recording_window(before, Grid::OneBar, 7)
            .unwrap()
            .end;
        assert_eq!(end.beat, BeatTime::from_quarters(7).unwrap());
        assert_eq!(end.frame, 40_000);
    }
}
