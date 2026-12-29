//! An interior pass has a constant beat stride. Keep clipped endpoints and
//! tempo-crossing gates separate. Project from the original tempo prefix so
//! a fractional period never accumulates a rounded-frame error.
use super::*;

const ONE: u128 = 1 << 32;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Run {
    pub(super) count: u64,
    pub(super) period: u64,
    pub(super) reverse: bool,
    pub(super) origin: u64,
    prefix: u128,
    factor: u64,
    bpm: u32,
}

impl Run {
    pub(super) fn frame(self, beat: u64) -> u64 {
        let local = u128::from(beat - self.origin) * u128::from(self.factor) / u128::from(self.bpm);
        ((self.prefix + local + ONE / 2) >> 32) as u64
    }

    /// First ordinal whose rounded frame reaches the requested boundary.
    pub(super) fn lower(self, first: u64, frame: u64) -> u64 {
        let delta = (u128::from(frame) * ONE).saturating_sub(ONE / 2 + self.prefix);
        let raw = (delta * u128::from(self.bpm)).div_ceil(u128::from(self.factor));
        raw.saturating_sub(u128::from(first - self.origin))
            .div_ceil(u128::from(self.period))
            .min(u128::from(self.count)) as u64
    }
    pub(super) fn ticks(self, frames: u64) -> u128 {
        (u128::from(frames) * ONE * u128::from(self.bpm)).div_ceil(u128::from(self.factor))
    }
}

impl CompiledNoteSpan {
    pub(crate) fn has_onset(&self, start: u64, end: u64) -> bool {
        self.repeat
            .map_or(self.start >= start && self.start < end, |r| {
                r.lower(self.onset_beat.raw(), start) < r.lower(self.onset_beat.raw(), end)
            })
    }
    pub(crate) fn at_iteration(&self, iteration: u64) -> Self {
        let Some(run) = self.repeat else {
            return *self;
        };
        let i = self.iteration.abs_diff(iteration);
        let shift = i * run.period;
        let onset_beat = BeatTime::from_raw(self.onset_beat.raw() + shift);
        let gate_end_beat = BeatTime::from_raw(self.gate_end_beat.raw() + shift);
        let start = run.frame(onset_beat.raw());
        let gate_end = run.frame(gate_end_beat.raw());
        Self {
            repeat: None,
            onset_beat,
            gate_end_beat,
            start,
            gate_end,
            end: gate_end + (self.end - self.gate_end),
            iteration,
            ..*self
        }
    }
    pub(crate) fn last_gate_end(&self) -> u64 {
        self.repeat.map_or(self.gate_end, |run| {
            run.frame(self.gate_end_beat.raw() + (run.count - 1) * run.period)
        })
    }
    pub(crate) fn last_end(&self) -> u64 {
        self.last_gate_end() + (self.end - self.gate_end)
    }
    pub(crate) fn visit_window(
        &self,
        start: u64,
        end: u64,
        query: SpanQuery,
        mut visit: impl FnMut(&Self),
    ) {
        let (extent, floor) = match query {
            SpanQuery::Gates => (self.gate_end, None),
            SpanQuery::Sounding {
                minimum_start_exclusive,
            } => (self.end, minimum_start_exclusive),
        };
        let Some(run) = self.repeat else {
            if self.start < end && extent > start && floor.is_none_or(|f| self.start > f) {
                visit(self);
            }
            return;
        };
        let tail = extent - self.gate_end;
        let from = if start < tail {
            0
        } else {
            run.lower(self.gate_end_beat.raw(), (start - tail).saturating_add(1))
        };
        let until = run.lower(self.onset_beat.raw(), end);
        for i in from..until {
            let span = self.at_iteration(if run.reverse {
                self.iteration - i
            } else {
                self.iteration + i
            });
            if span.start < span.gate_end && floor.is_none_or(|f| span.start > f) {
                visit(&span);
            }
        }
    }
}

/// The first and last hits may be cropped or belong to an unrepeated intro.
/// Every interior gate has the same source identity, duration and stride.
pub(super) fn groups(
    tempo: &hex_project::TempoMap,
    clip: &MidiClip,
    plan: hex_project::MidiNoteOccurrencePlan,
    mut emit: impl FnMut(hex_project::MidiNoteOccurrence, Option<Run>) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    let count = plan.count();
    let at = |i: u64| {
        plan.iter()
            .nth(i as usize)
            .ok_or(Invalid("missing midi occurrence"))
    };
    let Some((left, right)) = clip
        .source_playback()
        .map_err(|e| Invalid(e.0))?
        .loop_range()
        .filter(|_| count > 1)
    else {
        for hit in plan.iter() {
            emit(hit, None)?;
        }
        return Ok(());
    };
    let period = right.raw() - left.raw();
    let aligned = |i| -> Result<bool, Invalid> {
        let a = at(i)?;
        let b = at(i + 1)?;
        Ok(
            b.timeline_start().raw() - a.timeline_start().raw() == period
                && a.gate_duration() == b.gate_duration()
                && a.starts_inside_gate() == b.starts_inside_gate()
                && a.iteration().abs_diff(b.iteration()) == 1,
        )
    };
    let mut i = u64::from(!aligned(0)?);
    let limit = count - u64::from(!aligned(count - 2)?);
    if i == 1 {
        emit(at(0)?, None)?;
    }
    while i < limit {
        let hit = at(i)?;
        let start = clip
            .start()
            .raw()
            .checked_add(hit.timeline_start().raw())
            .ok_or(Invalid("midi onset overflow"))?;
        let end = start
            .checked_add(hit.gate_duration().raw())
            .ok_or(Invalid("midi gate overflow"))?;
        let points = tempo.points();
        let hi = points.partition_point(|p| p.beat().raw() <= start);
        let point = points[hi - 1];
        let n = points
            .get(hi)
            .map_or(limit - i, |p| {
                if p.beat().raw() < end {
                    1
                } else {
                    1 + (p.beat().raw() - end) / period
                }
            })
            .min(limit - i);
        if n < 2 {
            emit(hit, None)?;
        } else {
            let next = at(i + 1)?;
            let run = Run {
                count: n,
                period,
                reverse: next.iteration() < hit.iteration(),
                origin: point.beat().raw(),
                prefix: tempo
                    .beat_to_frame_q32(point.beat())
                    .map_err(|e| Invalid(e.0))?,
                factor: u64::from(tempo.sample_rate()) * 60_000_000,
                bpm: point.tempo().micro_bpm(),
            };
            emit(hit, Some(run))?;
        }
        i += n;
    }
    if limit < count {
        emit(at(limit)?, None)?;
    }
    Ok(())
}

pub(crate) fn stored_count(
    tempo: &hex_project::TempoMap,
    clip: &MidiClip,
    note: &MidiNote,
) -> Result<usize, Invalid> {
    let plan = clip
        .source_playback()
        .map_err(|e| Invalid(e.0))?
        .note_occurrences(note.start(), note.duration())
        .map_err(|e| Invalid(e.0))?;
    let mut count = 0;
    groups(tempo, clip, plan, |_, _| {
        count += 1;
        Ok(())
    })?;
    Ok(count)
}
