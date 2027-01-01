//! Source positions for repeated overdubs. Allocate on control. On capture
//! only a compact index moves, never notes, voices or expression storage.
mod coverage;

use super::*;

pub const MAX_PASSES: usize = 128;

/// The first pass may include a nonrepeating introduction or start inside
/// the loop. All subsequent passes use the full source loop.
#[derive(Clone, Copy)]
pub struct OverdubLoop {
    pub performance: BeatTime,
    pub source: BeatTime,
    pub loop_start: BeatTime,
    pub loop_end: BeatTime,
    pub passes: usize,
}

#[derive(Clone, Copy)]
struct Pass {
    start: u64,
    source: u64,
    end: u64,
    frame: u64,
    audible_end: u64,
    last: u64,
}

impl Pass {
    fn source_at(self, raw: u64) -> u64 {
        self.source + (raw.clamp(self.start, self.end) - self.start)
    }
    fn performance_at(self, source: u64) -> u64 {
        self.start + (source - self.source)
    }
}

pub(super) struct Index {
    start: u64,
    end: u64,
    passes: Vec<Pass>,
    pub order: Vec<u16>,
    pub(super) coverage: coverage::Coverage,
}

impl Replay {
    /// Attach the original loop geometry before accepting the first event.
    pub fn with_overdub(mut self, span: OverdubLoop) -> Result<Self, Invalid> {
        if self.previous.is_some()
            || self.overdub.is_some()
            || span.source >= span.loop_end
            || span.loop_start >= span.loop_end
            || !(1..=MAX_PASSES).contains(&span.passes)
        {
            return Err(CLOCK);
        }
        let mut passes = Vec::new();
        passes
            .try_reserve_exact(span.passes)
            .map_err(|_| CAPACITY)?;
        let mut start = span.performance.raw();
        let mut source = span.source.raw();
        let mut first = self.frame(start)?;
        for _ in 0..span.passes {
            let end = start
                .checked_add(span.loop_end.raw() - source)
                .ok_or(CLOCK)?;
            let frame = self.frame(end)?;
            if frame <= first {
                return Err(CLOCK);
            }
            let last = source
                + self
                    .beat(frame - 1)?
                    .clamp(start, end - 1)
                    .saturating_sub(start);
            passes.push(Pass {
                start,
                source,
                end,
                frame,
                audible_end: self.beat(frame)?.clamp(start, end),
                last,
            });
            start = end;
            source = span.loop_start.raw();
            first = frame;
        }
        const _: () = assert!(MAX_GATES <= u16::MAX as usize);
        let mut order = Vec::new();
        order.try_reserve_exact(MAX_GATES).map_err(|_| CAPACITY)?;
        self.overdub = Some(Index {
            start: span.loop_start.raw(),
            end: span.loop_end.raw(),
            passes,
            order,
            coverage: coverage::Coverage::prepare()?,
        });
        Ok(self)
    }

    /// Retain the immutable first wrap for the whole recording, including
    /// silent passes. Deadlines are based on absolute beats at every wrap.
    pub fn overdub_schedule(&self, serial: u64, stop_frame: u64) -> Option<Scheduled<'_>> {
        let first = self.overdub.as_ref()?.passes.first()?;
        Some(Scheduled {
            serial,
            replay: self,
            start_beat: first.start,
            launch_frame: first.frame,
            launch_beat: first.end,
            stop_frame,
        })
    }
}

impl Index {
    fn pass(&self, frame: u64) -> Option<Pass> {
        self.passes
            .get(self.passes.partition_point(|p| p.frame <= frame))
            .copied()
    }

    pub fn insert(&mut self, notes: &[Note], snapped: u64) {
        let at = self
            .order
            .partition_point(|&i| notes[usize::from(i)].snapped <= snapped);
        self.order.insert(at, notes.len() as u16);
    }

    pub fn onset(&self, replay: &Replay, frame: u64, raw: u64) -> Result<(u64, u64), Invalid> {
        let pass = self.pass(frame).ok_or(CLOCK)?;
        let raw = raw.clamp(pass.start, pass.end);
        let pos = pass.source_at(raw);
        let snapped = if replay.grid.is_off() {
            pos
        } else {
            replay
                .grid
                .snap_beat(&replay.tempo, BeatTime::from_raw(pos))
                .map_err(|_| CLOCK)?
                .raw()
                .clamp(pass.source, pass.last)
        };
        Ok((raw, snapped))
    }

    pub fn projection(
        &self,
        replay: &Replay,
        note: &Note,
        duration: Option<u64>,
    ) -> Result<(u64, u64), Invalid> {
        let pass = self.pass(note.frame).ok_or(CLOCK)?;
        let remaining = pass.audible_end.saturating_sub(note.raw);
        let duration = duration.unwrap_or(remaining).min(remaining);
        if duration == 0 {
            return Ok((0, pass.frame));
        }
        let mut end = note.snapped.saturating_add(duration).min(self.end);
        if !replay.grid.is_off() {
            let first = replay.frame(pass.performance_at(note.snapped))?;
            if replay.frame(pass.performance_at(end))? <= first {
                end = pass.source_at(replay.beat(first.checked_add(1).ok_or(CLOCK)?)?);
            }
        }
        Ok((end, pass.frame))
    }

    pub fn gate<'a>(
        &self,
        replay: &'a Replay,
        index: usize,
        edge: u64,
        shadow: &mut u16,
    ) -> Option<Gate<'a>> {
        let note = replay.notes.get(index)?;
        let start = note.snapped.checked_sub(self.start)?;
        let end = self
            .coverage
            .recorded_end(note.pitch, index, edge, shadow)?;
        replay.gate_span(index, start, end.checked_sub(self.start)?)
    }
}

impl Window<'_> {
    /// Apply completed recorded edits to an original gate, in absolute
    /// source beats. An erased onset never resumes after the new gate.
    pub fn original_end(&self, pitch: u8, start: BeatTime, end: BeatTime) -> Option<BeatTime> {
        let Some(index) = &self.replay.overdub else {
            return Some(end);
        };
        index
            .coverage
            .cut(pitch, 0, self.edge, start.raw(), end.raw(), &mut 0)
            .map(BeatTime::from_raw)
    }
}

impl<'a> Scheduled<'a> {
    pub(crate) fn period(self) -> Result<u64, Invalid> {
        if let Some(index) = &self.replay.overdub {
            return Ok(index.end - index.start);
        }
        self.launch_beat
            .checked_sub(self.start_beat)
            .filter(|p| *p > 0)
            .ok_or(CLOCK)
    }

    pub(crate) fn window_at(self, edge: u64) -> Result<Window<'a>, Invalid> {
        if let Some(index) = &self.replay.overdub {
            let first = index.passes.first().ok_or(CLOCK)?;
            if self.launch_frame != first.frame
                || self.launch_beat != first.end
                || edge < first.frame
            {
                return Err(CLOCK);
            }
            return Ok(Window {
                replay: self.replay,
                first_gate: 0,
                past_last_gate: self.replay.notes.len(),
                start: index.start,
                last: index.end - 1,
                end: index.end,
                edge,
            });
        }
        self.replay.window(
            BeatTime::from_raw(self.start_beat),
            BeatTime::from_raw(self.launch_beat),
            self.launch_frame,
        )
    }
}

// Apply only the layers that were already sealed at this occurrence's
// original onset. A release tail from an earlier pass keeps its gate law.
impl Scheduled<'_> {
    pub(crate) fn original_gate<T: crate::MidiTiming + ?Sized>(
        self,
        timing: &T,
        pitch: u8,
        onset: BeatTime,
        gate: BeatTime,
    ) -> Result<Option<BeatTime>, Invalid> {
        let Some(index) = &self.replay.overdub else {
            return Ok(Some(gate));
        };
        let Some(elapsed) = onset.raw().checked_sub(self.launch_beat) else {
            return Ok(Some(gate));
        };
        let offset = elapsed % (index.end - index.start);
        let edge = timing
            .beat_to_frame(BeatTime::from_raw(onset.raw() - offset))
            .map_err(|_| CLOCK)?;
        if edge >= self.stop_frame {
            return Ok(Some(gate));
        }
        let source = index.start + offset;
        let length = gate.raw().checked_sub(onset.raw()).ok_or(CLOCK)?;
        let end = source.checked_add(length).ok_or(CLOCK)?;
        let Some(clipped) = self.window_at(edge)?.original_end(
            pitch,
            BeatTime::from_raw(source),
            BeatTime::from_raw(end),
        ) else {
            return Ok(None);
        };
        Ok(Some(BeatTime::from_raw(
            onset.raw() + (clipped.raw() - source),
        )))
    }
}

impl Replay {
    /// Seal physically held notes at the same compensated cursor used by
    /// the editor. Older passes keep their earlier, independent ends.
    pub fn finish_overdub(&mut self, frame: u64) -> Result<(), Invalid> {
        let raw = self.beat(frame)?;
        while let Some(held) = self.held.pop() {
            let note = &self.notes[held.index];
            let duration = Some(raw.saturating_sub(note.raw));
            let (end, _) = self
                .overdub
                .as_ref()
                .ok_or(CLOCK)?
                .projection(self, note, duration)?;
            self.overdub
                .as_mut()
                .ok_or(CLOCK)?
                .coverage
                .close(note.pitch, held.index, end);
            self.notes[held.index].duration = duration;
        }
        Ok(())
    }
}
