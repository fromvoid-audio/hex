//! Overdub clip merge command construction for overlapping Arrangement MIDI clips.

use super::{CapturedNoteBatch, planner::place_clip_command};
use hex_project::{
    BeatTime, Command, MAX_NOTES, MidiExpressiveNoteInsert, MidiNoteInsert, NoteExpression,
    NoteExpressionPoint, Project, TrackId,
};

pub(super) fn build_overdub_or_place_command(
    project: &Project,
    track_id: TrackId,
    clip_start: BeatTime,
    clip_end_raw: u64,
    mut batch: CapturedNoteBatch,
) -> Result<Command, &'static str> {
    let clip_len = BeatTime::from_raw(clip_end_raw.saturating_sub(clip_start.raw()).max(1));
    let Some(track) = project.track(track_id) else {
        return Err("capture midi track no longer exists");
    };
    let mut overlapping: Vec<&hex_project::MidiClip> = track
        .midi_clips()
        .iter()
        .filter(|c| {
            c.start()
                .raw()
                .checked_add(c.length().raw())
                .is_some_and(|c_end| c.start().raw() < clip_end_raw && c_end > clip_start.raw())
        })
        .collect();
    if overlapping.is_empty() {
        return Ok(place_clip_command(track_id, clip_start, clip_len, batch));
    }

    overlapping.sort_by_key(|c| c.start());
    let mut merged_start_raw = clip_start.raw();
    let mut merged_end_raw = clip_end_raw;
    for c in &overlapping {
        let c_start = c.start().raw();
        let c_end = c_start
            .checked_add(c.length().raw())
            .ok_or("captured overdub clip end overflow")?;
        merged_start_raw = merged_start_raw.min(c_start);
        merged_end_raw = merged_end_raw.max(c_end);
    }
    let merged_len_raw = merged_end_raw
        .checked_sub(merged_start_raw)
        .filter(|d| *d > 0)
        .ok_or("captured overdub clip has invalid length")?;

    let shift = clip_start
        .raw()
        .checked_sub(merged_start_raw)
        .ok_or("capture overdub shift underflow")?;
    let shift_start = |start: &mut BeatTime| -> Result<(), &'static str> {
        *start = BeatTime::from_raw(
            start
                .raw()
                .checked_add(shift)
                .ok_or("capture overdub note start overflow")?,
        );
        Ok(())
    };
    match &mut batch {
        CapturedNoteBatch::Plain(notes) => notes
            .iter_mut()
            .try_for_each(|n| shift_start(&mut n.start))?,
        CapturedNoteBatch::Expressive(notes) => notes
            .iter_mut()
            .try_for_each(|n| shift_start(&mut n.start))?,
    }

    // Keep original IDs and controller lanes when source and timeline
    // coordinates agree and extending cannot expose hidden source material.
    if let [clip] = overlapping.as_slice()
        && clip.start().raw() == merged_start_raw
        && clip.active()
        && !clip.looping()
        && clip.content_view().is_none()
        && clip.source_start() == BeatTime::ZERO
        && clip.playback_offset() == BeatTime::ZERO
        && clip.source_length() == clip.length()
        && project.clip_alias(clip.id()).is_none()
    {
        let clip = clip.id();
        let length = BeatTime::from_raw(merged_len_raw);
        return Ok(match batch {
            CapturedNoteBatch::Plain(notes) => Command::ExtendMidiClipWithNotes {
                clip,
                length,
                notes,
            },
            CapturedNoteBatch::Expressive(notes) => Command::ExtendMidiClipWithExpressiveNotes {
                clip,
                length,
                notes,
            },
        });
    }
    if overlapping.iter().any(|clip| !clip.volume().is_unity()) {
        return Err("capture overdub cannot preserve clip volume across these clip boundaries");
    }
    if overlapping
        .iter()
        .any(|clip| !clip.expression_lanes().is_empty())
    {
        return Err(
            "capture overdub cannot preserve controller lanes across these clip boundaries",
        );
    }

    let mut any_expr = matches!(batch, CapturedNoteBatch::Expressive(_));
    let incoming_len = match &batch {
        CapturedNoteBatch::Plain(v) => v.len(),
        CapturedNoteBatch::Expressive(v) => v.len(),
    };
    let mut existing: Vec<MidiExpressiveNoteInsert> = Vec::new();
    for c in &overlapping {
        let playback = c
            .source_playback()
            .map_err(|_| "overlapping midi clip cannot be projected for capture overdub")?;
        let offset = c
            .start()
            .raw()
            .checked_sub(merged_start_raw)
            .ok_or("capture overdub clip offset underflow")?;
        for note in c.notes() {
            let expr = note.expression();
            let pts = note.expression_points();
            if expr != NoteExpression::default() || !pts.is_empty() {
                any_expr = true;
            }
            let occurrences = playback
                .note_occurrences(note.start(), note.duration())
                .map_err(|_| "overlapping midi note cannot be projected for capture overdub")?;
            for occ in occurrences.iter() {
                if existing.len().saturating_add(incoming_len) >= MAX_NOTES {
                    return Err("capture overdub clip exceeds maximum note count");
                }
                let start_raw = offset
                    .checked_add(occ.timeline_start().raw())
                    .ok_or("capture overdub note start overflow")?;
                let dur = occ.gate_duration();
                if dur.raw() == 0 || start_raw >= merged_len_raw {
                    continue;
                }
                let clamped_dur = BeatTime::from_raw(dur.raw().min(merged_len_raw - start_raw));
                let clamped_pts: Vec<NoteExpressionPoint> = pts
                    .iter()
                    .copied()
                    .filter(|p| p.offset <= clamped_dur)
                    .collect();
                existing.push(MidiExpressiveNoteInsert {
                    active: note.active() && c.active(),
                    start: BeatTime::from_raw(start_raw),
                    duration: clamped_dur,
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                    expression: expr,
                    expression_points: clamped_pts,
                });
            }
        }
    }

    let total = existing
        .len()
        .checked_add(incoming_len)
        .filter(|n| *n <= MAX_NOTES)
        .ok_or("capture overdub clip exceeds maximum note count")?;

    if !any_expr {
        let mut out = Vec::new();
        out.try_reserve_exact(total)
            .map_err(|_| "could not reserve capture overdub notes")?;
        for n in existing {
            out.push(MidiNoteInsert {
                active: n.active,
                start: n.start,
                duration: n.duration,
                pitch: n.pitch,
                channel: n.channel,
                velocity: n.velocity,
            });
        }
        if let CapturedNoteBatch::Plain(new_notes) = batch {
            out.extend(new_notes);
        }
        return Ok(Command::PlaceMidiClipWithNotes {
            track: track_id,
            start: BeatTime::from_raw(merged_start_raw),
            length: BeatTime::from_raw(merged_len_raw),
            notes: out,
        });
    }

    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|_| "could not reserve capture overdub notes")?;
    out.extend(existing);
    match batch {
        CapturedNoteBatch::Plain(new_notes) => {
            for n in new_notes {
                out.push(MidiExpressiveNoteInsert {
                    active: n.active,
                    start: n.start,
                    duration: n.duration,
                    pitch: n.pitch,
                    channel: n.channel,
                    velocity: n.velocity,
                    expression: NoteExpression::default(),
                    expression_points: Vec::new(),
                });
            }
        }
        CapturedNoteBatch::Expressive(new_notes) => {
            out.extend(new_notes);
        }
    }
    Ok(Command::PlaceMidiClipWithExpressiveNotes {
        track: track_id,
        start: BeatTime::from_raw(merged_start_raw),
        length: BeatTime::from_raw(merged_len_raw),
        notes: out,
    })
}
