//! A recorded source can keep a pickup before the first full beat cycle.
//! Rendering and page prediction share the same split and phase calculation.
use super::AudioCycle;
use crate::{Frame, Invalid, MidiTiming, PreparedSessionAudioClip};
use hex_project::BeatTime;
use std::ops::Range;

const INVALID: Invalid = Invalid("console source clock is out of range");

#[derive(Clone, Copy)]
pub(crate) struct RecordedWindow {
    launch: u64,
    first: u64,
    period: BeatTime,
    source: u64,
    start: u64,
    end: u64,
}

impl PreparedSessionAudioClip {
    pub(crate) fn recorded_window(&self, launch: u64) -> Option<RecordedWindow> {
        let range = self.loop_range?;
        let period = range.period()?;
        // A start within the cycle plays its suffix once, as in a frame loop.
        let pickup = if self.source_start <= range.start() {
            range.start() - self.source_start
        } else {
            range.end() - self.source_start
        };
        Some(RecordedWindow {
            launch,
            first: launch.saturating_add(pickup),
            period,
            source: self.source_start,
            start: range.start(),
            end: range.end(),
        })
    }
}

impl RecordedWindow {
    fn cycle(self, timing: &dyn MidiTiming, at: u64) -> Result<AudioCycle, Invalid> {
        let anchor = timing.frame_to_beat(self.first).map_err(|_| INVALID)?;
        AudioCycle::at(timing, anchor, self.period, self.start..self.end, at)
    }

    pub(crate) fn render(
        self,
        timing: &dyn MidiTiming,
        frame: u64,
        output: &mut [Frame],
        mut read: impl FnMut(u64, Option<AudioCycle>, u64) -> Option<Frame>,
        mut add: impl FnMut(&mut Frame, Frame),
    ) -> Result<(), Invalid> {
        let mut cycle = None;
        for (i, dest) in output.iter_mut().enumerate() {
            let at = frame.checked_add(i as u64).ok_or(INVALID)?;
            if at < self.launch {
                continue;
            }
            if at >= self.first && cycle.is_none_or(|c: AudioCycle| at >= c.end()) {
                cycle = Some(self.cycle(timing, at)?);
            }
            let source = match cycle {
                None => self.source + (at - self.launch),
                Some(c) => c.source_frame(at).ok_or(INVALID)?,
            };
            if let Some(value) = read(at, cycle, source) {
                add(dest, value);
            }
        }
        Ok(())
    }

    pub(crate) fn visit(
        self,
        timing: &dyn MidiTiming,
        request: Range<u64>,
        mut visit: impl FnMut(Range<u64>) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let mut at = request.start.max(self.launch);
        let end = request.end;
        if at < self.first.min(end) {
            let to = self.first.min(end);
            visit(self.source + (at - self.launch)..self.source + (to - self.launch))?;
            at = to;
        }
        // Only a suffix and a prefix matter. A further pass implies the
        // second pass covers the complete source, regardless of tempo.
        for pass in 0..2 {
            if at >= end {
                break;
            }
            let cycle = self.cycle(timing, at)?;
            if pass == 1 && end > cycle.end() {
                return visit(self.start..self.end);
            }
            for range in cycle.source_ranges(at..end).into_iter().flatten() {
                visit(range)?;
            }
            at = cycle.end();
        }
        Ok(())
    }
}
