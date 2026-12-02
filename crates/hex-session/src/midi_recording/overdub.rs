//! Arrangement overdub clip merging and Session/expression projection helpers.

use super::*;

/// When Overdub is active and an Arrangement take overlaps one or more existing
/// MIDI clips on the same track (either because recording started outside an
/// existing clip or because extending an existing clip reached another clip),
/// merge all audible notes (and per-note expression) from the overlapping
/// existing clips with the newly recorded notes into a single unified clip
/// spanning their union.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_overdub_merged_clip_command(
    project: &Project,
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    has_recorded_expression: bool,
    clip_start: BeatTime,
    clip_end_raw: u64,
    effective_end_frame: u64,
) -> Result<Option<Command>, &'static str> {
    let existing_only_clip = match &binding.target {
        MidiTakeTarget::AutoCreateClip { overdub: true, .. } => None,
        MidiTakeTarget::ExistingClip {
            clip, extend: true, ..
        } => Some(*clip),
        _ => return Ok(None),
    };
    let track = project
        .track(binding.track)
        .ok_or("recording track no longer exists")?;
    let mut overlapping: Vec<&hex_project::MidiClip> = Vec::new();
    for candidate in track.midi_clips() {
        let Some(c_end) = candidate
            .start()
            .raw()
            .checked_add(candidate.length().raw())
        else {
            continue;
        };
        if candidate.start().raw() < clip_end_raw && c_end > clip_start.raw() {
            overlapping.push(candidate);
        }
    }
    let needs_merge = match existing_only_clip {
        None => !overlapping.is_empty(),
        Some(target_clip) => overlapping.iter().any(|c| c.id() != target_clip),
    };
    if !needs_merge {
        return Ok(None);
    }

    overlapping.sort_by_key(|c| c.start());
    let mut merged_start_raw = clip_start.raw();
    let mut merged_end_raw = clip_end_raw;
    for clip in &overlapping {
        let c_start = clip.start().raw();
        let c_end = c_start
            .checked_add(clip.length().raw())
            .ok_or("overdub merged clip end overflow")?;
        merged_start_raw = merged_start_raw.min(c_start);
        merged_end_raw = merged_end_raw.max(c_end);
    }
    let merged_length_raw = merged_end_raw
        .checked_sub(merged_start_raw)
        .filter(|d| *d > 0)
        .ok_or("overdub merged clip has invalid length")?;

    let mut any_expression = has_recorded_expression;
    let mut existing_notes: Vec<hex_project::MidiExpressiveNoteInsert> = Vec::new();
    for clip in &overlapping {
        let playback = clip
            .source_playback()
            .map_err(|_| "overlapping midi clip cannot be projected for overdub")?;
        let clip_offset = clip
            .start()
            .raw()
            .checked_sub(merged_start_raw)
            .ok_or("overdub clip offset underflow")?;
        for note in clip.notes() {
            let note_expr = note.expression();
            let note_pts = note.expression_points();
            if note_expr != hex_project::NoteExpression::default() || !note_pts.is_empty() {
                any_expression = true;
            }
            let occurrences = playback
                .note_occurrences(note.start(), note.duration())
                .map_err(|_| "overlapping midi note cannot be projected for overdub")?;
            for occ in occurrences.iter() {
                if existing_notes.len().saturating_add(notes.len()) >= hex_project::MAX_NOTES {
                    return Err("overdub merged clip exceeds maximum note count");
                }
                let start_raw = clip_offset
                    .checked_add(occ.timeline_start().raw())
                    .ok_or("overdub existing note start overflow")?;
                let dur = occ.gate_duration();
                if dur.raw() == 0 || start_raw >= merged_length_raw {
                    continue;
                }
                let clamped_dur = BeatTime::from_raw(dur.raw().min(merged_length_raw - start_raw));
                let pts: Vec<hex_project::NoteExpressionPoint> = note_pts
                    .iter()
                    .copied()
                    .filter(|p| p.offset <= clamped_dur)
                    .collect();
                existing_notes.push(hex_project::MidiExpressiveNoteInsert {
                    active: note.active() && clip.active(),
                    start: BeatTime::from_raw(start_raw),
                    duration: clamped_dur,
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                    expression: note_expr,
                    expression_points: pts,
                });
            }
        }
    }

    let total_notes = existing_notes
        .len()
        .checked_add(notes.len())
        .filter(|n| *n <= hex_project::MAX_NOTES)
        .ok_or("overdub merged clip exceeds maximum note count")?;

    if !any_expression {
        let mut insert = Vec::new();
        insert
            .try_reserve_exact(total_notes)
            .map_err(|_| "could not reserve overdub merged midi notes")?;
        for note in existing_notes {
            insert.push(MidiNoteInsert {
                active: note.active,
                start: note.start,
                duration: note.duration,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            });
        }
        for note in notes {
            let first = binding
                .tempo
                .frame_to_beat(note.start_frame)
                .map_err(|_| "midi take start cannot be projected")?;
            let last = binding
                .tempo
                .frame_to_beat(note.end_frame.min(effective_end_frame))
                .map_err(|_| "midi take end cannot be projected")?;
            let (first, last) = binding.quantize_span(
                first,
                last,
                clip_start,
                clip_end_raw,
                effective_end_frame,
            )?;
            let start = first
                .raw()
                .clamp(merged_start_raw, merged_end_raw)
                .checked_sub(merged_start_raw)
                .ok_or("overdub recorded note start underflow")?;
            let end = last
                .raw()
                .clamp(merged_start_raw, merged_end_raw)
                .checked_sub(merged_start_raw)
                .ok_or("overdub recorded note end underflow")?;
            let duration = end
                .checked_sub(start)
                .filter(|d| *d > 0)
                .ok_or("recorded midi note has no positive audible duration")?;
            insert.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(start),
                duration: BeatTime::from_raw(duration),
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            });
        }
        return Ok(Some(Command::PlaceMidiClipWithNotes {
            track: binding.track,
            start: BeatTime::from_raw(merged_start_raw),
            length: BeatTime::from_raw(merged_length_raw),
            notes: insert,
        }));
    }

    let mut insert = Vec::new();
    insert
        .try_reserve_exact(total_notes)
        .map_err(|_| "could not reserve overdub merged midi notes")?;
    insert.extend(existing_notes);
    for (idx, note) in notes.iter().enumerate() {
        let raw_first = binding
            .tempo
            .frame_to_beat(note.start_frame)
            .map_err(|_| "midi take start cannot be projected")?;
        let raw_last = binding
            .tempo
            .frame_to_beat(note.end_frame.min(effective_end_frame))
            .map_err(|_| "midi take end cannot be projected")?;
        let (first, last) = binding.quantize_span(
            raw_first,
            raw_last,
            clip_start,
            clip_end_raw,
            effective_end_frame,
        )?;
        let start = first
            .raw()
            .clamp(merged_start_raw, merged_end_raw)
            .checked_sub(merged_start_raw)
            .ok_or("overdub recorded note start underflow")?;
        let end = last
            .raw()
            .clamp(merged_start_raw, merged_end_raw)
            .checked_sub(merged_start_raw)
            .ok_or("overdub recorded note end underflow")?;
        let duration = end
            .checked_sub(start)
            .filter(|d| *d > 0)
            .ok_or("recorded midi note has no positive audible duration")?;
        let expr = expressions.get(idx);
        let initial = expr.map(|e| e.initial).unwrap_or_default();
        let points = project_expression_points(
            expr.map(|e| e.points.as_slice()).unwrap_or(&[]),
            duration,
            |frame| {
                let beat = binding
                    .tempo
                    .frame_to_beat(frame.min(effective_end_frame))
                    .map_err(|_| "midi expression timestamp cannot be projected")?;
                Ok(beat.raw().saturating_sub(raw_first.raw()))
            },
        )?;
        insert.push(hex_project::MidiExpressiveNoteInsert {
            active: true,
            start: BeatTime::from_raw(start),
            duration: BeatTime::from_raw(duration),
            pitch: note.pitch,
            channel: note.channel,
            velocity: note.velocity,
            expression: initial,
            expression_points: points,
        });
    }
    Ok(Some(Command::PlaceMidiClipWithExpressiveNotes {
        track: binding.track,
        start: BeatTime::from_raw(merged_start_raw),
        length: BeatTime::from_raw(merged_length_raw),
        notes: insert,
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_session_note(
    binding: &MidiTakeBinding,
    clock_anchor: Option<hex_engine::SessionClockAnchor>,
    anchor_perf_beat: BeatTime,
    pass_end_perf_beat: BeatTime,
    anchor_source_beat: BeatTime,
    pass_source_end: BeatTime,
    note: &RecordedMidiNote,
) -> Result<(u64, u64, u64), &'static str> {
    let perf_first = anchored_frame_to_beat(&binding.tempo, clock_anchor, note.start_frame)?;
    let perf_last = anchored_frame_to_beat(
        &binding.tempo,
        clock_anchor,
        note.end_frame.min(binding.end_frame),
    )?;
    let to_source = |perf: BeatTime| -> Result<u64, &'static str> {
        let clamped = perf
            .raw()
            .clamp(anchor_perf_beat.raw(), pass_end_perf_beat.raw());
        let elapsed = clamped - anchor_perf_beat.raw();
        anchor_source_beat
            .raw()
            .checked_add(elapsed)
            .map(|pos| pos.min(pass_source_end.raw()))
            .ok_or("console midi take source position overflow")
    };
    let raw_start = to_source(perf_first)?;
    let raw_end = to_source(perf_last)?;
    let raw_duration = raw_end
        .checked_sub(raw_start)
        .filter(|d| *d > 0)
        .ok_or("recorded console midi note has no positive audible duration")?;
    let (start, end) = if binding.input_grid.is_off() {
        (raw_start, raw_end)
    } else {
        let snapped = binding
            .input_grid
            .snap_beat(&binding.tempo, BeatTime::from_raw(raw_start))
            .map_err(|_| "midi input grid cannot project this note")?;
        let latest = pass_source_end
            .raw()
            .checked_sub(1)
            .ok_or("console midi clip has no valid quantized range")?;
        let q_start = snapped.raw().clamp(anchor_source_beat.raw(), latest);
        let q_end = q_start
            .checked_add(raw_duration)
            .map_or(pass_source_end.raw(), |e| e.min(pass_source_end.raw()));
        if q_end <= q_start {
            return Err("quantized console midi note has no positive duration");
        }
        (q_start, q_end)
    };
    Ok((start, end - start, raw_start))
}

pub(super) fn project_expression_points(
    samples: &[RecordedExpressionSample],
    duration_raw: u64,
    mut offset_raw: impl FnMut(u64) -> Result<u64, &'static str>,
) -> Result<Vec<hex_project::NoteExpressionPoint>, &'static str> {
    let mut out: Vec<hex_project::NoteExpressionPoint> = Vec::with_capacity(samples.len());
    for sample in samples {
        let off = offset_raw(sample.frame)?.min(duration_raw);
        let point = hex_project::NoteExpressionPoint {
            offset: BeatTime::from_raw(off),
            pitch_offset_cents: sample.pitch_offset_cents,
            timbre: sample.timbre,
            pressure: sample.pressure,
        };
        if let Some(last) = out.last_mut() {
            if off == last.offset.raw() {
                *last = point;
                continue;
            }
            if off < last.offset.raw() {
                return Err("midi expression beat offsets are not ascending");
            }
        }
        out.push(point);
    }
    Ok(out)
}
