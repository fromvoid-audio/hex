//! Compact Arrangement controller runs. Query a half-open audio block using
//! absolute beat-to-frame rounding, retaining played order for same-frame ties.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ExpressionRun {
    pub(crate) first: CompiledExpressionEvent,
    beat: u64,
    repeat: Option<runs::Run>,
    last_frame: u64,
    prefix_last: u64,
}

fn visit_runs(
    tempo: &hex_project::TempoMap,
    track: &Track,
    mut emit: impl FnMut(ExpressionRun) -> Result<(), Invalid>,
) -> Result<(), Invalid> {
    for clip in track
        .midi_clips()
        .iter()
        .filter(|clip| clip.active() && !clip.expression_lanes().is_empty())
    {
        let playback = clip.source_playback().map_err(|e| Invalid(e.0))?;
        let start = clip.start().raw();
        let end = tempo
            .beat_to_frame(BeatTime::from_raw(
                start
                    .checked_add(clip.length().raw())
                    .ok_or(Invalid("midi expression clip end overflow"))?,
            ))
            .map_err(|e| Invalid(e.0))?;
        if tempo
            .beat_to_frame(clip.start())
            .map_err(|e| Invalid(e.0))?
            >= end
        {
            continue;
        }
        for lane in clip.expression_lanes() {
            for point in &lane.points {
                let kind = match lane.kind {
                    hex_project::MidiLaneKind::ControlChange(cc) => {
                        CompiledExpressionKind::ControlChange {
                            cc,
                            value: point.value.clamp(0, 127) as u8,
                        }
                    }
                    hex_project::MidiLaneKind::PitchBend => CompiledExpressionKind::PitchBend {
                        value: point.value.clamp(-8192, 8191),
                    },
                };
                let plan = playback
                    .note_occurrences(point.beat, BeatTime::from_raw(1))
                    .map_err(|e| Invalid(e.0))?;
                runs::groups(tempo, clip, plan, |hit, repeat| {
                    let beat = start
                        .checked_add(hit.timeline_start().raw())
                        .ok_or(Invalid("midi expression beat overflow"))?;
                    let frame = tempo
                        .beat_to_frame(BeatTime::from_raw(beat))
                        .map_err(|e| Invalid(e.0))?
                        .min(end - 1);
                    let last_frame = repeat.map_or(frame, |r| {
                        r.frame(beat + (r.count - 1) * r.period).min(end - 1)
                    });
                    emit(ExpressionRun {
                        first: CompiledExpressionEvent {
                            frame,
                            channel: point.channel.min(15),
                            kind,
                        },
                        beat,
                        repeat,
                        last_frame,
                        prefix_last: 0,
                    })
                })?;
            }
        }
    }
    Ok(())
}

pub(crate) fn expression_count(
    tempo: &hex_project::TempoMap,
    track: &Track,
) -> Result<usize, Invalid> {
    let mut count = 0;
    visit_runs(tempo, track, |_| {
        if count >= MAX_MIDI_EXPRESSION_EVENTS_PER_TRACK {
            return Err(Invalid("midi expression event limit reached"));
        }
        count += 1;
        Ok(())
    })?;
    Ok(count)
}

pub(super) fn compile_track_expression_events(
    project: &Project,
    track: &Track,
) -> Result<Vec<ExpressionRun>, Invalid> {
    let tempo = project.tempo_map();
    let mut events = Vec::new();
    events
        .try_reserve_exact(expression_count(tempo, track)?)
        .map_err(|_| Invalid("could not reserve midi expression events"))?;
    visit_runs(tempo, track, |event| {
        events.push(event);
        Ok(())
    })?;
    events.sort_unstable_by_key(|r| (r.first.frame, r.lane_order(), r.beat));
    let mut last = 0;
    for run in &mut events {
        last = last.max(run.last_frame);
        run.prefix_last = last;
    }
    Ok(events)
}

type Key = (u64, u8, u8, u8, u64, usize);
impl ExpressionRun {
    fn lane_order(&self) -> (u8, u8, u8) {
        match self.first.kind {
            CompiledExpressionKind::PitchBend { .. } => (0, 0, self.first.channel),
            CompiledExpressionKind::ControlChange { cc, .. } => (1, cc, self.first.channel),
        }
    }

    fn next_event(
        &self,
        index: usize,
        start: u64,
        previous: Option<Key>,
    ) -> Option<(Key, CompiledExpressionEvent)> {
        let frame = previous.map_or(start, |key| key.0);
        if self.last_frame < frame {
            return None;
        }
        let (rank, id, channel) = self.lane_order();
        let mut beat = self.beat;
        let mut event = self.first;
        if let Some(run) = self.repeat {
            let mut ordinal = run.lower(self.beat, frame);
            if let Some((_, pr, pi, pc, pb, prior)) = previous {
                match (rank, id, channel).cmp(&(pr, pi, pc)) {
                    std::cmp::Ordering::Less => {
                        ordinal = run.lower(self.beat, frame.checked_add(1)?)
                    }
                    std::cmp::Ordering::Equal if pb >= self.beat => {
                        let delta = pb - self.beat;
                        let next = if index <= prior {
                            (delta / run.period).saturating_add(1)
                        } else {
                            delta.div_ceil(run.period)
                        };
                        ordinal = ordinal.max(next);
                    }
                    _ => {}
                }
            }
            if ordinal >= run.count {
                return None;
            }
            beat += ordinal * run.period;
            event.frame = run.frame(beat).min(self.last_frame);
        }
        let key = (event.frame, rank, id, channel, beat, index);
        previous.is_none_or(|p| key > p).then_some((key, event))
    }
}

/// Merge only intersecting runs. Consumers stop at their fixed query capacity.
/// No cursor is retained between calls, including seeks and transport wraps.
pub(crate) fn expression_window(
    events: &[ExpressionRun],
    start: u64,
    end: u64,
) -> impl Iterator<Item = CompiledExpressionEvent> + '_ {
    let hi = events.partition_point(|r| r.first.frame < end);
    let lo = events[..hi].partition_point(|r| r.prefix_last < start);
    let runs = &events[lo..hi];
    let mut direct = runs.iter().all(|r| r.repeat.is_none()).then(|| runs.iter());
    let mut previous = None;
    std::iter::from_fn(move || {
        if let Some(iter) = &mut direct {
            return iter.next().map(|r| r.first);
        }
        let (key, event) = runs
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.next_event(i, start, previous))
            .min_by_key(|(key, _)| *key)?;
        if event.frame >= end {
            return None;
        }
        previous = Some(key);
        Some(event)
    })
}
