//! MIDI expression compilation, onset/event density validation, and interval tree construction.

use super::*;

pub(super) fn compile_track_expression_events(
    project: &Project,
    track: &Track,
) -> Result<Vec<CompiledExpressionEvent>, Invalid> {
    let mut events = Vec::new();
    for clip in track.midi_clips().iter().filter(|clip| clip.active()) {
        let lanes = clip.expression_lanes();
        if lanes.is_empty() {
            continue;
        }
        let playback = clip.source_playback().map_err(|error| Invalid(error.0))?;
        let clip_start_raw = clip.start().raw();
        let clip_end = clip_start_raw
            .checked_add(clip.length().raw())
            .ok_or(Invalid("midi expression clip end overflow"))?;
        let to_frame = |beat| {
            project
                .tempo_map()
                .beat_to_frame(BeatTime::from_raw(beat))
                .map_err(|_| Invalid("midi expression exceeds frame range"))
        };
        let end = to_frame(clip_end)?;
        if to_frame(clip_start_raw)? >= end {
            continue;
        }

        for lane in lanes {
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
                let channel = point.channel.min(15);
                // A point occupies one source tick, just as in MIDI split
                // materialization. The plan handles offsets, loops and reversal.
                let occurrences = playback
                    .note_occurrences(point.beat, BeatTime::from_raw(1))
                    .map_err(|error| Invalid(error.0))?;
                let count = occurrences.count();
                if count > (MAX_MIDI_EXPRESSION_EVENTS_PER_TRACK - events.len()) as u64 {
                    return Err(Invalid("midi expression event limit reached"));
                }
                events
                    .try_reserve(count as usize)
                    .map_err(|_| Invalid("could not reserve midi expression events"))?;
                for occurrence in occurrences.iter() {
                    let beat = clip_start_raw
                        .checked_add(occurrence.timeline_start().raw())
                        .ok_or(Invalid("midi expression beat overflow"))?;
                    // A reversed first tick can round to the exclusive end.
                    let frame = to_frame(beat)?.min(end - 1);
                    events.push((
                        CompiledExpressionEvent {
                            frame,
                            channel,
                            kind,
                        },
                        beat,
                    ));
                }
            }
        }
    }
    events.sort_unstable_by_key(|(event, beat)| {
        let (rank, id) = match event.kind {
            CompiledExpressionKind::PitchBend { .. } => (0_u8, 0_u8),
            CompiledExpressionKind::ControlChange { cc, .. } => (1_u8, cc),
        };
        (event.frame, rank, id, event.channel, *beat)
    });
    Ok(events.into_iter().map(|(event, _)| event).collect())
}

pub(super) trait DensitySpan {
    fn start(&self) -> u64;
    fn gate_end(&self) -> u64;
    fn end(&self) -> u64;
}

/// Canonical beat bucket captured by one interactive start action. Bounds are
/// retained across tempo changes, including the beat-domain sentinel; rounding
/// them back into a candidate's frames would lose onset/gate-end identity.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InteractiveOnsetFloor {
    pub(crate) note_chase: crate::NoteChase,
    pub(crate) onset_raw: u128,
    pub(crate) after_start_frame_raw: u128,
}

impl CompiledNoteSpan {
    /// One explicit interactive start never reconstructs release tails from
    /// notes whose gate ended at or before the destination. With note chase off
    /// it also excludes historical onsets and a gate synthetically clipped
    /// exactly to that destination. Later clip onsets and later loop
    /// occurrences retain their existing playback law.
    pub(crate) fn admitted_at_interactive_start(
        &self,
        floor: Option<InteractiveOnsetFloor>,
    ) -> bool {
        floor.is_none_or(|floor| match floor.note_chase {
            crate::NoteChase::On => {
                u128::from(self.gate_end_beat.raw()) >= floor.after_start_frame_raw
            }
            crate::NoteChase::Off => {
                let onset = u128::from(self.onset_beat.raw());
                onset >= floor.onset_raw
                    && (!self.starts_inside_gate || onset >= floor.after_start_frame_raw)
            }
        })
    }
}

impl DensitySpan for CompiledNoteSpan {
    fn start(&self) -> u64 {
        self.start
    }
    fn gate_end(&self) -> u64 {
        self.gate_end
    }
    fn end(&self) -> u64 {
        self.end
    }
}

pub(super) fn validate_density<S: DensitySpan>(
    spans: &[S],
    mutable_limits: Option<MutableInstrumentLimits>,
) -> Result<(), Invalid> {
    let onset_frames = spans.iter().map(DensitySpan::start).collect::<Vec<_>>();
    validate_onset_density(&onset_frames)?;

    let max_voices = mutable_limits.map_or(MAX_SIMULTANEOUS_VOICES_PER_TRACK, |limits| {
        limits
            .max_active_occurrences
            .min(MAX_SIMULTANEOUS_VOICES_PER_TRACK)
    });
    let message = if mutable_limits.is_some() {
        "midi voice density exceeds the instrument capacity per track"
    } else {
        "midi voice density exceeds 64 simultaneous voices per track"
    };
    if mutable_limits.is_some_and(|limits| limits.steals_releasing_voices) {
        // Stolen releases leave the instrument's slots but keep their proofs:
        // slots bound held density, the per-track ledger bounds releases.
        if maximum_overlap(spans, DensitySpan::gate_end) > max_voices {
            return Err(Invalid(message));
        }
        if maximum_overlap(spans, DensitySpan::end) > crate::mutable_instrument::MAX_AUTHORED_PROOFS
        {
            return Err(Invalid(
                "midi release history exceeds 128 occurrences per track",
            ));
        }
    } else if maximum_overlap(spans, DensitySpan::end) > max_voices {
        return Err(Invalid(message));
    }
    if let Some(limits) = mutable_limits {
        validate_event_density(
            spans,
            limits
                .max_events_per_query
                .min(crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY),
        )?;
    }
    Ok(())
}

/// Greatest number of half-open `[start, end)` spans sounding together; an
/// end at a frame precedes a start at the same frame.
pub(super) fn maximum_overlap<S: DensitySpan>(spans: &[S], end: fn(&S) -> u64) -> usize {
    let mut edges = Vec::with_capacity(spans.len() * 2);
    for span in spans {
        edges.push((span.start(), true));
        edges.push((end(span), false));
    }
    edges.sort_unstable_by_key(|(frame, is_start)| (*frame, *is_start));
    let mut active = 0_usize;
    let mut maximum = 0_usize;
    for (_, is_start) in edges {
        if is_start {
            active += 1;
            maximum = maximum.max(active);
        } else {
            active = active.saturating_sub(1);
        }
    }
    maximum
}

pub(super) fn validate_event_density<S: DensitySpan>(
    spans: &[S],
    max_events: usize,
) -> Result<(), Invalid> {
    let mut edges = Vec::new();
    let edge_count = spans
        .len()
        .checked_mul(2)
        .ok_or(Invalid("mutable midi event edge count overflow"))?;
    edges
        .try_reserve_exact(edge_count)
        .map_err(|_| Invalid("could not reserve mutable midi edge density"))?;
    for span in spans {
        edges.push((span.start(), true));
        edges.push((span.gate_end(), false));
    }
    edges.sort_unstable_by_key(|(frame, is_on)| (*frame, *is_on));
    for (start_index, (start, _)) in edges.iter().copied().enumerate() {
        let window_end = start
            .checked_add(RENDER_QUERY_FRAMES)
            .ok_or(Invalid("mutable midi event window exceeds frame range"))?;
        let end_index = edges.partition_point(|(frame, _)| *frame < window_end);
        if end_index - start_index > max_events {
            return Err(Invalid(
                "mutable midi event density exceeds the instrument capacity per query",
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_onset_density(starts: &[u64]) -> Result<(), Invalid> {
    for onset_end in 0..starts.len() {
        let window_end = starts[onset_end]
            .checked_add(RENDER_QUERY_FRAMES)
            .ok_or(Invalid("midi onset window exceeds frame range"))?;
        let mut count = 0;
        for start in &starts[onset_end..] {
            if *start >= window_end {
                break;
            }
            count += 1;
            if count > MAX_ONSETS_PER_WINDOW {
                return Err(Invalid("midi onset density exceeds 128 per 256 frames"));
            }
        }
    }
    Ok(())
}

pub(super) fn build_interval_tree(
    spans: &[CompiledNoteSpan],
    start: usize,
    end: usize,
    nodes: &mut Vec<SpanNode>,
) -> Option<usize> {
    if start == end {
        return None;
    }
    let middle = start + (end - start) / 2;
    let index = nodes.len();
    nodes.push(SpanNode {
        has_repeats: spans[middle].repeat.is_some(),
        span_index: middle,
        span_start: spans[middle].start,
        max_end: spans[middle].last_end(),
        left: None,
        right: None,
    });
    let left = build_interval_tree(spans, start, middle, nodes);
    let right = build_interval_tree(spans, middle + 1, end, nodes);
    let max_end = [
        Some(spans[middle].last_end()),
        left.map(|child| nodes[child].max_end),
        right.map(|child| nodes[child].max_end),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(spans[middle].last_end());
    nodes[index].has_repeats |=
        left.is_some_and(|i| nodes[i].has_repeats) || right.is_some_and(|i| nodes[i].has_repeats);
    nodes[index].left = left;
    nodes[index].right = right;
    nodes[index].max_end = max_end;
    Some(index)
}
