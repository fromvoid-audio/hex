//! Atomic MIDI take validation and authoring command assembly.

use super::*;
use crate::midi_overdub::{
    build_overdub_or_place_command, extend_clip_command, place_clip_command, reserve_notes,
};
use hex_project::CapturedNoteBatch;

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
    finish_ordered_take(project, binding, notes, expressions, None, stop_frame)
}

/// A worker admission keeps the original request and receipt together even
/// when several passes accumulated before the editor could submit them.
pub(crate) enum MidiTakeEdit {
    Single(Command),
    Batch(MidiRecordingBatch),
}

pub(crate) enum MidiRecordingBatch {
    Cells {
        track: TrackId,
        cells: Vec<hex_project::CapturedMidiCell>,
    },
    Overdub {
        clip: ClipId,
        passes: Vec<CapturedNoteBatch>,
    },
}

impl MidiRecordingBatch {
    pub(crate) fn execute<T, E: From<hex_project::Invalid>>(
        self,
        editor: &mut hex_project::Editor,
        prepare: impl FnOnce(&Project, &Project) -> Result<T, E>,
    ) -> Result<(hex_project::Created, T), E> {
        match self {
            Self::Cells { track, cells } => {
                editor.execute_midi_cells_prepared(track, cells, prepare)
            }
            Self::Overdub { clip, passes } => {
                editor.execute_midi_overdub_prepared(clip, passes, prepare)
            }
        }
    }
}

pub(crate) fn finish_worker_take(
    project: &Project,
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    author_order: Option<&MidiAuthorOrder>,
    stop_frame: u64,
) -> Result<Option<MidiTakeEdit>, &'static str> {
    if let MidiTakeTarget::NewSession {
        scene,
        start,
        cuts,
        scheduled_end,
        ..
    } = &binding.target
        && !cuts.is_empty()
    {
        if author_order.is_some() {
            return Err("consecutive console clips require performance order");
        }
        binding.validate(project)?;
        let spans = segments::ranges(
            binding.first_frame,
            stop_frame,
            notes,
            expressions,
            cuts.iter().map(|cut| cut.frame),
        )?;
        let mut cells = Vec::new();
        cells
            .try_reserve_exact(spans.len())
            .map_err(|_| "could not reserve recorded midi cells")?;
        let mut destination = (*scene, *start);
        for (index, (end, range)) in spans.into_iter().enumerate() {
            let following = cuts.get(index);
            if !range.is_empty() {
                cells.push(new_session_clip(
                    binding,
                    destination.0,
                    destination.1,
                    following.map(|cut| cut.beat).or(*scheduled_end),
                    &notes[range.clone()],
                    expressions.get(range).unwrap_or_default(),
                    end,
                )?);
            }
            if let Some(cut) = following {
                destination = (cut.scene, cut.beat);
            }
        }
        return Ok(
            (!cells.is_empty()).then_some(MidiTakeEdit::Batch(MidiRecordingBatch::Cells {
                track: binding.track,
                cells,
            })),
        );
    }
    if stop_frame > binding.end_frame()
        && let Some(overdub) = binding.overdub(hex_project::Editor::MAX_OVERDUB_PASSES)?
    {
        if author_order.is_some() {
            return Err("console overdub requires performance order");
        }
        let passes = overdub.layers(project, notes, expressions, stop_frame)?;
        return Ok((!passes.is_empty()).then_some(MidiTakeEdit::Batch(
            MidiRecordingBatch::Overdub {
                clip: overdub.clip(),
                passes,
            },
        )));
    }
    finish_ordered_take(
        project,
        binding,
        notes,
        expressions,
        author_order,
        stop_frame,
    )
    .map(|edit| edit.map(MidiTakeEdit::Single))
}

pub(crate) fn finish_ordered_take(
    project: &Project,
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    author_order: Option<&MidiAuthorOrder>,
    stop_frame: u64,
) -> Result<Option<Command>, &'static str> {
    binding.validate(project)?;
    if matches!(&binding.target, MidiTakeTarget::NewSession { cuts, .. } if !cuts.is_empty()) {
        return Err("a run of console cells requires a recording batch");
    }
    if author_order
        .is_some_and(|order| order.0.len() != notes.len() || binding.loop_region.is_none())
    {
        return Err("midi loop author order does not match the take");
    }
    // The pinned loop can be switched on after punch-in. Bound the edit
    // to the original clip unless this is an open-ended track recording.
    let first_frame = if binding.is_open_ended() {
        binding.loop_region.map_or(binding.first_frame, |region| {
            binding.first_frame.min(region.start())
        })
    } else {
        binding.first_frame
    };
    validate_notes(
        notes,
        expressions,
        first_frame,
        binding.end_frame,
        stop_frame,
    )?;
    if notes.is_empty() {
        return Ok(None);
    }
    if let MidiTakeTarget::ExistingSession { clip, overdub, .. } = &binding.target {
        let batch = session_notes(binding, notes, expressions)?;
        let mut remove = Vec::new();
        if !*overdub {
            let source = project
                .midi_source(*clip)
                .ok_or("console midi recording source is missing")?;
            remove
                .try_reserve_exact(source.notes().len())
                .map_err(|_| "could not reserve console midi note replacements")?;
            remove.extend(source.notes().iter().map(|note| note.id()));
        }
        return Ok(Some(edit_clip_notes(*clip, remove, batch)));
    }
    if let MidiTakeTarget::NewSession {
        scene,
        start,
        scheduled_end,
        ..
    } = &binding.target
    {
        return new_session_clip(
            binding,
            *scene,
            *start,
            *scheduled_end,
            notes,
            expressions,
            stop_frame,
        )
        .map(|cell| Some(cell.into_command(binding.track)));
    }
    // The recording window can start before the selected placement after
    // a loop wrap. Only widen the edit when a note actually landed there.
    let wider;
    let placement = match &binding.target {
        MidiTakeTarget::ExistingClip {
            start,
            extend: true,
            ..
        } => Some((*start, true)),
        MidiTakeTarget::AutoCreateClip { start, overdub } => Some((*start, *overdub)),
        _ => None,
    };
    let target = if let Some((start, overdub)) = placement
        && binding.loop_region.is_some()
        && notes[0].start_frame < binding.tempo.beat_to_frame(start).map_err(|e| e.0)?
    {
        wider = MidiTakeTarget::AutoCreateClip {
            start: binding.tempo.frame_to_beat(first_frame).map_err(|e| e.0)?,
            overdub,
        };
        &wider
    } else {
        &binding.target
    };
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
    ) = match target {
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
        MidiTakeTarget::ExistingSession { .. } | MidiTakeTarget::NewSession { .. } => {
            return Err("console midi take target was already handled");
        }
        MidiTakeTarget::AutoCreateClip { start, .. } => {
            let target_end_frame = stop_frame.max(max_note_end);
            if target_end_frame <= first_frame {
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

    let merge = match target {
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
    let latest = binding.latest_grid_onset(clip_start, clip_end_raw, effective_end_frame)?;
    let batch = project_notes(
        notes,
        expressions,
        author_order,
        u64::MAX,
        |note| {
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
                latest,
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
            Ok((start, duration, raw_first.raw()))
        },
        |frame| {
            binding
                .tempo
                .frame_to_beat(frame.min(effective_end_frame))
                .map(|beat| beat.raw())
                .map_err(|_| "midi expression timestamp cannot be projected")
        },
    )?;
    if merge {
        return build_overdub_or_place_command(
            project,
            binding.track,
            clip_start,
            clip_end_raw,
            batch,
        )
        .map(Some);
    }
    let command = match auto_create_or_extend {
        None => {
            let MidiTakeTarget::ExistingClip { clip, .. } = binding.target else {
                return Err("midi recording target is missing");
            };
            edit_clip_notes(clip, Vec::new(), batch)
        }
        Some((Some(clip), length)) => extend_clip_command(clip, length, batch),
        Some((None, length)) => place_clip_command(binding.track, clip_start, length, batch),
    };
    Ok(Some(command))
}

pub(super) fn validate_notes(
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    first_frame: u64,
    end_frame: u64,
    stop_frame: u64,
) -> Result<(), &'static str> {
    if notes.len() > MAX_MIDI_TAKE_NOTES || stop_frame < first_frame {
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
            || note.start_frame < first_frame
            || note.start_frame >= end_frame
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
                point
                    .expression()
                    .validate()
                    .map_err(|_| "midi take contains invalid per-note expression point")?;
                prev_frame = Some(point.frame);
            }
        }
        previous_start = Some(note.start_frame);
    }
    Ok(())
}

pub(super) fn session_notes(
    binding: &MidiTakeBinding,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
) -> Result<CapturedNoteBatch, &'static str> {
    let MidiTakeTarget::ExistingSession {
        anchor_source_beat,
        pass_source_end,
        ..
    } = &binding.target
    else {
        return Err("midi take has no console pass");
    };
    let latest = binding.latest_grid_onset(
        *anchor_source_beat,
        pass_source_end.raw(),
        binding.end_frame,
    )?;
    project_notes(
        notes,
        expressions,
        None,
        u64::MAX,
        |note| {
            let raw_start = binding.grid_beat(note.start_frame)?;
            let raw_end = binding.grid_beat(note.end_frame.min(binding.end_frame))?;
            if raw_end <= raw_start {
                return Err("recorded console midi note has no positive audible duration");
            }
            let (first, last) = binding.quantize_span(
                raw_start,
                raw_end,
                *anchor_source_beat,
                pass_source_end.raw(),
                binding.end_frame,
                latest,
            )?;
            Ok((first.raw(), last.raw() - first.raw(), raw_start.raw()))
        },
        |frame| binding.grid_beat(frame).map(BeatTime::raw),
    )
}

/// Create the clip and its notes in one history step. Both clip edges lie on
/// beat lines. Ending within half a beat after a line trims back to it, so a
/// slightly late press does not add a silent beat to every repeat.
fn new_session_clip(
    binding: &MidiTakeBinding,
    scene: SceneId,
    start: BeatTime,
    scheduled_end: Option<BeatTime>,
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    stop_frame: u64,
) -> Result<hex_project::CapturedMidiCell, &'static str> {
    const TOO_LONG: &str = "recorded console clip is too long";
    let one = BeatTime::ONE.raw();
    let first_note = binding.grid_beat(notes[0].start_frame)?.raw();
    let stop = binding.grid_beat(stop_frame)?.raw();
    let beats = |raw: u64| start.raw().checked_add(raw.max(1).checked_mul(one)?);
    let elapsed = stop.saturating_sub(start.raw());
    let end = if let Some(end) = scheduled_end {
        end.raw()
    } else {
        let rounded = beats(elapsed.checked_add(one / 2).ok_or(TOO_LONG)? / one).ok_or(TOO_LONG)?;
        if first_note >= rounded {
            // An unscheduled Stop must not trim away the whole take.
            beats(elapsed.div_ceil(one)).ok_or(TOO_LONG)?
        } else {
            rounded
        }
    };
    let mut kept = 0;
    for note in notes {
        if binding.grid_beat(note.start_frame)?.raw() >= end {
            break;
        }
        kept += 1;
    }
    let end_frame = binding.grid_frame(BeatTime::from_raw(end))?;
    let minimum =
        hex_engine::midi_template::minimum_recorded_gate(&binding.tempo).map_err(|e| e.0)?;
    let latest_onset = end
        .checked_sub(minimum)
        .filter(|last| *last >= start.raw())
        .ok_or("recorded console clip is shorter than one playable midi gate")?;
    let latest = binding
        .latest_grid_onset(start, end, end_frame)?
        .map(|last| last.min(latest_onset));
    let batch = project_notes(
        &notes[..kept],
        expressions.get(..kept).unwrap_or_default(),
        None,
        stop_frame,
        |note| {
            let raw_first = binding.grid_beat(note.start_frame)?;
            let raw_last = binding
                .grid_beat(note.end_frame.min(stop_frame))?
                .raw()
                .min(end);
            let (first, last) = binding.quantize_span(
                raw_first,
                BeatTime::from_raw(raw_last),
                start,
                end,
                end_frame,
                latest,
            )?;
            let first = first.raw().clamp(start.raw(), latest_onset);
            let duration = last
                .raw()
                .checked_sub(first)
                .filter(|duration| *duration > 0)
                .ok_or("recorded midi note has no positive audible duration")?
                .max(minimum);
            Ok((first - start.raw(), duration, raw_first.raw()))
        },
        |frame| binding.grid_beat(frame).map(BeatTime::raw),
    )?;
    Ok(hex_project::CapturedMidiCell {
        scene,
        source_length: BeatTime::from_raw(end - start.raw()),
        notes: batch,
    })
}

fn edit_clip_notes(
    clip: ClipId,
    remove: Vec<hex_project::NoteId>,
    batch: CapturedNoteBatch,
) -> Command {
    match batch {
        CapturedNoteBatch::Plain(notes) if remove.is_empty() => {
            Command::from(hex_project::MidiCommand::AddMidiNotes { clip, notes })
        }
        CapturedNoteBatch::Expressive(notes) if remove.is_empty() => {
            Command::from(hex_project::MidiCommand::AddMidiNotesWithExpression { clip, notes })
        }
        CapturedNoteBatch::Plain(insert) => {
            Command::from(hex_project::MidiCommand::EditMidiNotes {
                clip,
                remove,
                insert,
            })
        }
        CapturedNoteBatch::Expressive(insert) => {
            Command::from(hex_project::MidiCommand::EditMidiNotesWithExpression {
                clip,
                remove,
                insert,
            })
        }
    }
}

// Quantization moves the onset. Expression stays relative to the original
// onset and is clipped to the projected gate duration.
fn project_notes(
    notes: &[RecordedMidiNote],
    expressions: &[RecordedNoteExpression],
    author_order: Option<&MidiAuthorOrder>,
    curve_end: u64,
    span: impl Fn(&RecordedMidiNote) -> Result<(u64, u64, u64), &'static str>,
    position: impl Fn(u64) -> Result<u64, &'static str>,
) -> Result<CapturedNoteBatch, &'static str> {
    let mut batch = reserve_notes(notes.len(), expressions.iter().any(|e| !e.is_empty()))?;
    for author in 0..notes.len() {
        let i = author_order.map_or(author, |order| usize::from(order.0[author]));
        let note = &notes[i];
        let (start, duration, raw_start) = span(note)?;
        match &mut batch {
            CapturedNoteBatch::Plain(insert) => insert.push(MidiNoteInsert {
                active: true,
                start: BeatTime::from_raw(start),
                duration: BeatTime::from_raw(duration),
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
            }),
            CapturedNoteBatch::Expressive(insert) => {
                // Nonempty expression slices have been validated as index-aligned.
                let expr = &expressions[i];
                // Never fold pressure from the next cell onto a held release.
                let kept = expr
                    .points
                    .partition_point(|point| point.frame <= curve_end);
                let samples = expr.points[..kept].iter().map(|sample| {
                    let offset = position(sample.frame)?.saturating_sub(raw_start);
                    Ok((offset, sample.expression()))
                });
                let points = crate::capture_history::expression_points(duration, samples)?;
                insert.push(hex_project::MidiExpressiveNoteInsert {
                    active: true,
                    start: BeatTime::from_raw(start),
                    duration: BeatTime::from_raw(duration),
                    pitch: note.pitch,
                    channel: note.channel,
                    velocity: note.velocity,
                    expression: expr.initial,
                    expression_points: points,
                });
            }
        }
    }
    Ok(batch)
}
