//! Overdub clip merge command construction for overlapping Arrangement MIDI clips.

use hex_project::CapturedNoteBatch;
use hex_project::{
    BeatTime, Command, MidiExpressiveNoteInsert, MidiNoteInsert, NoteExpression, Project, TrackId,
    midi_note_capacity,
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

    // Replacing a linked placement silently severs the shared source. An
    // overdub must neither detach it nor edit the other placements implicitly.
    if overlapping
        .iter()
        .any(|clip| project.clip_alias(clip.id()).is_some())
    {
        return Err("capture overdub overlaps a linked clip · make it unique and retry");
    }
    if overlapping.iter().any(|clip| !clip.active()) {
        return Err("capture overdub overlaps an inactive clip · enable it and retry");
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
        && !clip.looping()
        && clip.content_view().is_none()
        && clip.source_start() == BeatTime::ZERO
        && clip.playback_offset() == BeatTime::ZERO
        && clip.source_length() == clip.length()
        && clip.source().effective_end() == clip.length()
    {
        return Ok(extend_clip_command(
            clip.id(),
            BeatTime::from_raw(merged_len_raw),
            batch,
        ));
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
    // Each finite occurrence plan knows its size without expanding loops.
    // Check the entire result before copying any per-note expression data.
    if incoming_len > midi_note_capacity() {
        return Err("capture overdub clip exceeds maximum note count");
    }
    let mut total = incoming_len as u64;
    for clip in &overlapping {
        let playback = clip
            .source_playback()
            .map_err(|_| "overlapping midi clip cannot be projected for capture overdub")?;
        for note in clip.notes() {
            let count = playback
                .note_occurrences(note.start(), note.duration())
                .map_err(|_| "overlapping midi note cannot be projected for capture overdub")?
                .count();
            if count == 0 {
                return Err("capture overdub would discard hidden source notes");
            }
            total = total.saturating_add(count);
            if total > midi_note_capacity() as u64 {
                return Err("capture overdub clip exceeds maximum note count");
            }
            any_expr |= note.expression() != NoteExpression::default()
                || !note.expression_points().is_empty();
        }
    }
    let mut plain = Vec::new();
    let mut expressive = Vec::new();
    if any_expr {
        expressive.try_reserve_exact(total as usize)
    } else {
        plain.try_reserve_exact(total as usize)
    }
    .map_err(|_| "could not reserve capture overdub notes")?;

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
            let occurrences = playback
                .note_occurrences(note.start(), note.duration())
                .map_err(|_| "overlapping midi note cannot be projected for capture overdub")?;
            let mut keeps_full_note = false;
            for occ in occurrences.iter() {
                // A plain note has an authored attack. It cannot represent a
                // leading tail whose playback depends on Note Chase.
                if occ.starts_inside_gate() {
                    return Err(
                        "capture overdub would retrigger a trimmed note · move the clip edge and retry",
                    );
                }
                let start_raw = offset
                    .checked_add(occ.timeline_start().raw())
                    .ok_or("capture overdub note start overflow")?;
                let dur = occ.gate_duration();
                if dur.raw() == 0 || start_raw >= merged_len_raw {
                    continue;
                }
                let clamped_dur = BeatTime::from_raw(dur.raw().min(merged_len_raw - start_raw));
                keeps_full_note |= clamped_dur == note.duration();
                let insert = MidiNoteInsert {
                    active: note.active(),
                    start: BeatTime::from_raw(start_raw),
                    duration: clamped_dur,
                    pitch: note.pitch(),
                    channel: note.channel(),
                    velocity: note.velocity(),
                };
                if any_expr {
                    let mut projected = with_default_expression(insert);
                    projected.expression = note.expression();
                    let mut points = note.expression_points();
                    if clamped_dur < note.duration() {
                        points = &points[..points.partition_point(|p| p.offset <= clamped_dur)];
                    }
                    projected
                        .expression_points
                        .try_reserve_exact(points.len())
                        .map_err(|_| "could not reserve capture overdub expression")?;
                    projected.expression_points.extend_from_slice(points);
                    expressive.push(projected);
                } else {
                    plain.push(insert);
                }
            }
            if !keeps_full_note {
                return Err("capture overdub would truncate hidden source notes");
            }
        }
    }

    let merged = match batch {
        CapturedNoteBatch::Plain(notes) if !any_expr => {
            plain.extend(notes);
            CapturedNoteBatch::Plain(plain)
        }
        CapturedNoteBatch::Plain(notes) => {
            expressive.extend(notes.into_iter().map(with_default_expression));
            CapturedNoteBatch::Expressive(expressive)
        }
        CapturedNoteBatch::Expressive(notes) => {
            expressive.extend(notes);
            CapturedNoteBatch::Expressive(expressive)
        }
    };
    Ok(place_clip_command(
        track_id,
        BeatTime::from_raw(merged_start_raw),
        BeatTime::from_raw(merged_len_raw),
        merged,
    ))
}

fn with_default_expression(n: MidiNoteInsert) -> MidiExpressiveNoteInsert {
    MidiExpressiveNoteInsert {
        active: n.active,
        start: n.start,
        duration: n.duration,
        pitch: n.pitch,
        channel: n.channel,
        velocity: n.velocity,
        expression: NoteExpression::default(),
        expression_points: Vec::new(),
    }
}

pub(super) fn place_clip_command(
    track: TrackId,
    start: BeatTime,
    length: BeatTime,
    batch: CapturedNoteBatch,
) -> Command {
    match batch {
        CapturedNoteBatch::Plain(notes) => {
            Command::from(hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start,
                length,
                notes,
            })
        }
        CapturedNoteBatch::Expressive(notes) => {
            Command::from(hex_project::MidiCommand::PlaceMidiClipWithExpressiveNotes {
                track,
                start,
                length,
                notes,
            })
        }
    }
}

pub(super) fn place_clip_with_source_window_command(
    track: TrackId,
    start: BeatTime,
    length: BeatTime,
    source_length: BeatTime,
    source_start: BeatTime,
    notes: CapturedNoteBatch,
) -> Command {
    Command::from(hex_project::MidiCommand::PlaceMidiClipWithSourceWindow {
        track,
        start,
        length,
        source_length,
        source_start,
        notes,
    })
}

pub(super) fn extend_clip_command(
    clip: hex_project::ClipId,
    length: BeatTime,
    batch: CapturedNoteBatch,
) -> Command {
    match batch {
        CapturedNoteBatch::Plain(notes) => {
            Command::from(hex_project::MidiCommand::ExtendMidiClipWithNotes {
                clip,
                length,
                notes,
            })
        }
        CapturedNoteBatch::Expressive(notes) => Command::from(
            hex_project::MidiCommand::ExtendMidiClipWithExpressiveNotes {
                clip,
                length,
                notes,
            },
        ),
    }
}

pub(super) fn reserve_notes(
    len: usize,
    expressive: bool,
) -> Result<CapturedNoteBatch, &'static str> {
    let mut batch = if expressive {
        CapturedNoteBatch::Expressive(Vec::new())
    } else {
        CapturedNoteBatch::Plain(Vec::new())
    };
    match &mut batch {
        CapturedNoteBatch::Plain(notes) => notes.try_reserve_exact(len),
        CapturedNoteBatch::Expressive(notes) => notes.try_reserve_exact(len),
    }
    .map_err(|_| "could not reserve captured midi notes")?;
    Ok(batch)
}
