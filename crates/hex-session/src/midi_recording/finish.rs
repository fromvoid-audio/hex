//! Atomic MIDI take validation and authoring command assembly.

use super::*;

/// Build the atomic MIDI authoring command without mutating the project
/// or consuming captured notes. Existing same-pitch overwrite semantics apply:
/// later authors win, including across MIDI channels. Names/mixer changes do not
/// invalidate an otherwise identical source; native generation/revision/epoch
/// validation remains the recording admission and service request's responsibility.
/// Empty takes create no history. The final service edit can still refuse global
/// capacity or preparation, so callers retain the captured take through its ACK.
pub fn finish_take(
    project: &Project,
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    stop_frame: u64,
) -> Result<Option<Command>, &'static str> {
    finish_take_with_expression(project, binding, notes, &[], stop_frame)
}

/// Build the atomic MIDI authoring command preserving bounded per-note
/// expression (`NoteExpression` + `NoteExpressionPoint`s) index-aligned with
/// `notes` (or an empty slice when no per-note expression was recorded).
/// Refuses invalid expression values, out-of-range/unordered timestamps, and
/// mismatched slice lengths without mutating the project or consuming the take.
pub fn finish_take_with_expression(
    project: &Project,
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    stop_frame: u64,
) -> Result<Option<Command>, &'static str> {
    binding.validate(project)?;
    if notes.len() > MAX_MIDI_TAKE_NOTES || stop_frame < binding.first_frame {
        return Err("midi take exceeds its note or time bound");
    }
    if !expressions.is_empty() && expressions.len() != notes.len() {
        return Err("midi take expression count does not match recorded notes");
    }
    let mut previous_start = None;
    // Refuse malformed/unsorted capture before allocating the proposed command.
    for (idx, note) in notes.iter().enumerate() {
        if note.pitch > 127
            || note.channel > 15
            || !(1..=127).contains(&note.velocity)
            || note.start_frame < binding.first_frame
            || note.start_frame >= binding.end_frame
            || note.end_frame <= note.start_frame
            || note.end_frame > stop_frame
            || previous_start.is_some_and(|previous| note.start_frame < previous)
        {
            return Err("midi take contains invalid or unordered note spans");
        }
        if let Some(expr) = expressions.get(idx) {
            expr.initial
                .validate()
                .map_err(|_| "midi take contains invalid per-note expression")?;
            if expr.points.len() > hex_project::MAX_NOTE_EXPRESSION_POINTS {
                return Err("midi take expression curve exceeds point limit");
            }
            let mut prev_frame: Option<u64> = None;
            for point in &expr.points {
                if point.frame < note.start_frame
                    || point.frame > note.end_frame
                    || prev_frame.is_some_and(|p| point.frame <= p)
                {
                    return Err("midi take contains invalid or unordered expression timestamps");
                }
                hex_project::NoteExpression {
                    pitch_offset_cents: point.pitch_offset_cents,
                    timbre: point.timbre,
                    pressure: point.pressure,
                }
                .validate()
                .map_err(|_| "midi take contains invalid per-note expression point")?;
                prev_frame = Some(point.frame);
            }
        }
        previous_start = Some(note.start_frame);
    }
    if notes.is_empty() {
        return Ok(None);
    }
    let has_expression = expressions.iter().any(|expr| !expr.is_empty());
    if let MidiTakeTarget::ExistingSession {
        clip,
        clock_anchor,
        anchor_perf_beat,
        pass_end_perf_beat,
        anchor_source_beat,
        pass_source_end,
        overdub,
        ..
    } = &binding.target
    {
        let remove: Vec<_> = if *overdub {
            Vec::new()
        } else {
            project
                .midi_source(*clip)
                .ok_or("console midi recording source is missing")?
                .notes()
                .iter()
                .map(|n| n.id())
                .collect()
        };
        if !has_expression {
            let mut insert = Vec::new();
            insert
                .try_reserve_exact(notes.len())
                .map_err(|_| "could not reserve recorded midi notes")?;
            for note in notes {
                let (start, duration, _) = project_session_note(
                    binding,
                    *clock_anchor,
                    *anchor_perf_beat,
                    *pass_end_perf_beat,
                    *anchor_source_beat,
                    *pass_source_end,
                    note,
                )?;
                insert.push(MidiNoteInsert {
                    active: true,
                    start: BeatTime::from_raw(start),
                    duration: BeatTime::from_raw(duration),
                    pitch: note.pitch,
                    channel: note.channel,
                    velocity: note.velocity,
                });
            }
            if !remove.is_empty() {
                return Ok(Some(Command::EditMidiNotes {
                    clip: *clip,
                    remove,
                    insert,
                }));
            }
            return Ok(Some(Command::AddMidiNotes {
                clip: *clip,
                notes: insert,
            }));
        }
        let mut insert = Vec::new();
        insert
            .try_reserve_exact(notes.len())
            .map_err(|_| "could not reserve recorded midi notes")?;
        for (idx, note) in notes.iter().enumerate() {
            let (start, duration, raw_start) = project_session_note(
                binding,
                *clock_anchor,
                *anchor_perf_beat,
                *pass_end_perf_beat,
                *anchor_source_beat,
                *pass_source_end,
                note,
            )?;
            let expr = expressions.get(idx);
            let initial = expr.map(|e| e.initial).unwrap_or_default();
            let points = project_expression_points(
                expr.map(|e| e.points.as_slice()).unwrap_or(&[]),
                duration,
                |frame| {
                    let perf = anchored_frame_to_beat(&binding.tempo, *clock_anchor, frame)?;
                    let clamped = perf
                        .raw()
                        .clamp(anchor_perf_beat.raw(), pass_end_perf_beat.raw());
                    let pos = anchor_source_beat
                        .raw()
                        .checked_add(clamped - anchor_perf_beat.raw())
                        .ok_or("console midi expression position overflow")?;
                    Ok(pos.saturating_sub(raw_start))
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
        if !remove.is_empty() {
            return Ok(Some(Command::EditMidiNotesWithExpression {
                clip: *clip,
                remove,
                insert,
            }));
        }
        return Ok(Some(Command::AddMidiNotesWithExpression {
            clip: *clip,
            notes: insert,
        }));
    }
    let max_note_end = notes
        .iter()
        .map(|note| note.end_frame)
        .max()
        .unwrap_or(stop_frame);

    let (
        clip_start,
        clip_end_raw,
        effective_end_frame,
        source_start,
        playback_offset,
        audible_end_raw,
        auto_create_or_extend,
    ) = match &binding.target {
        MidiTakeTarget::ExistingClip {
            clip,
            start,
            length,
            source_start,
            playback_offset,
            audible_end,
            clip_end_frame,
            extend,
            ..
        } => {
            if !extend || max_note_end <= *clip_end_frame {
                let clip_end = start
                    .raw()
                    .checked_add(length.raw())
                    .ok_or("midi recording clip end overflow")?;
                (
                    *start,
                    clip_end,
                    *clip_end_frame,
                    *source_start,
                    *playback_offset,
                    audible_end.raw(),
                    None::<(Option<ClipId>, BeatTime)>,
                )
            } else {
                let target_end_frame = (*clip_end_frame).max(stop_frame).max(max_note_end);
                let new_end_beat = binding
                    .tempo
                    .frame_to_beat(target_end_frame)
                    .map_err(|_| "midi recording end cannot be projected")?;
                let old_end_raw = start
                    .raw()
                    .checked_add(length.raw())
                    .ok_or("midi recording clip end overflow")?;
                let clip_end_raw = new_end_beat.raw().max(old_end_raw);
                let new_length = BeatTime::from_raw(
                    clip_end_raw
                        .checked_sub(start.raw())
                        .filter(|d| *d > 0)
                        .ok_or("midi recording extended clip has invalid length")?,
                );
                let needed_source_end = source_start
                    .raw()
                    .checked_add(playback_offset.raw())
                    .and_then(|s| s.checked_add(new_length.raw()))
                    .ok_or("midi recording source extent overflow")?;
                (
                    *start,
                    clip_end_raw,
                    target_end_frame,
                    *source_start,
                    *playback_offset,
                    audible_end.raw().max(needed_source_end),
                    Some((Some(*clip), new_length)),
                )
            }
        }
        MidiTakeTarget::ExistingSession { .. } => {
            return Err("console midi take target was already handled");
        }
        MidiTakeTarget::AutoCreateClip { start, .. } => {
            let target_end_frame = stop_frame.max(max_note_end);
            if target_end_frame <= binding.first_frame {
                return Err("recorded midi clip has no positive frame extent");
            }
            let clip_end_beat = binding
                .tempo
                .frame_to_beat(target_end_frame)
                .map_err(|_| "midi recording end cannot be projected")?;
            let length = BeatTime::from_raw(
                clip_end_beat
                    .raw()
                    .checked_sub(start.raw())
                    .filter(|d| *d > 0)
                    .ok_or("recorded midi clip has no positive musical length")?,
            );
            (
                *start,
                clip_end_beat.raw(),
                target_end_frame,
                BeatTime::ZERO,
                BeatTime::ZERO,
                length.raw(),
                Some((None, length)),
            )
        }
    };

    let merge = match &binding.target {
        MidiTakeTarget::AutoCreateClip { overdub, .. } => *overdub,
        MidiTakeTarget::ExistingClip {
            clip, extend: true, ..
        } => project
            .track(binding.track)
            .ok_or("recording track no longer exists")?
            .midi_clips()
            .iter()
            .any(|other| {
                other.id() != *clip
                    && other.start().raw() < clip_end_raw
                    && other.start().raw().saturating_add(other.length().raw()) > clip_start.raw()
            }),
        _ => false,
    };
    // A replacement projects the take onto its own timeline first. The
    // shared overdub planner offsets it against existing placements once.
    let (source_start, playback_offset, audible_end_raw) = if merge {
        (
            BeatTime::ZERO,
            BeatTime::ZERO,
            clip_end_raw - clip_start.raw(),
        )
    } else {
        (source_start, playback_offset, audible_end_raw)
    };
    let merge_batch = |batch| {
        crate::midi_overdub::build_overdub_or_place_command(
            project,
            binding.track,
            clip_start,
            clip_end_raw,
            batch,
        )
        .map(Some)
    };

    if !has_expression {
        let mut insert = Vec::new();
        insert
            .try_reserve_exact(notes.len())
            .map_err(|_| "could not reserve recorded midi notes")?;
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
            let source_position = |beat: BeatTime| {
                beat.raw()
                    .clamp(clip_start.raw(), clip_end_raw)
                    .checked_sub(clip_start.raw())
                    .and_then(|elapsed| {
                        source_start
                            .raw()
                            .checked_add(playback_offset.raw())?
                            .checked_add(elapsed)
                    })
            };
            let start = source_position(first).ok_or("midi take source position overflow")?;
            let end = source_position(last)
                .ok_or("midi take source end overflow")?
                .min(audible_end_raw);
            let duration = end
                .checked_sub(start)
                .filter(|duration| *duration > 0)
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
        if merge {
            return merge_batch(hex_project::CapturedNoteBatch::Plain(insert));
        }
        return match auto_create_or_extend {
            None => {
                let MidiTakeTarget::ExistingClip { clip, .. } = binding.target else {
                    return Err("midi recording target is missing");
                };
                Ok(Some(Command::AddMidiNotes {
                    clip,
                    notes: insert,
                }))
            }
            Some((Some(clip), length)) => Ok(Some(Command::ExtendMidiClipWithNotes {
                clip,
                length,
                notes: insert,
            })),
            Some((None, length)) => Ok(Some(Command::PlaceMidiClipWithNotes {
                track: binding.track,
                start: clip_start,
                length,
                notes: insert,
            })),
        };
    }

    let mut insert = Vec::new();
    insert
        .try_reserve_exact(notes.len())
        .map_err(|_| "could not reserve recorded midi notes")?;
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
        let source_position = |beat: BeatTime| {
            beat.raw()
                .clamp(clip_start.raw(), clip_end_raw)
                .checked_sub(clip_start.raw())
                .and_then(|elapsed| {
                    source_start
                        .raw()
                        .checked_add(playback_offset.raw())?
                        .checked_add(elapsed)
                })
        };
        let start = source_position(first).ok_or("midi take source position overflow")?;
        let end = source_position(last)
            .ok_or("midi take source end overflow")?
            .min(audible_end_raw);
        let duration = end
            .checked_sub(start)
            .filter(|duration| *duration > 0)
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
    if merge {
        return merge_batch(hex_project::CapturedNoteBatch::Expressive(insert));
    }
    match auto_create_or_extend {
        None => {
            let MidiTakeTarget::ExistingClip { clip, .. } = binding.target else {
                return Err("midi recording target is missing");
            };
            Ok(Some(Command::AddMidiNotesWithExpression {
                clip,
                notes: insert,
            }))
        }
        Some((Some(clip), length)) => Ok(Some(Command::ExtendMidiClipWithExpressiveNotes {
            clip,
            length,
            notes: insert,
        })),
        Some((None, length)) => Ok(Some(Command::PlaceMidiClipWithExpressiveNotes {
            track: binding.track,
            start: clip_start,
            length,
            notes: insert,
        })),
    }
}
