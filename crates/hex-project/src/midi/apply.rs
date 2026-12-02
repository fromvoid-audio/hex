//! Canonical MIDI command application and note selection.

use super::{
    MidiClip, MidiExpressionLane, MidiSource, extended_update_source_length, find_note_source,
    validate_clip, validate_expression_lanes, validate_lane_points, validate_note,
    validate_note_expression_points, validate_source_boundary,
};
use crate::edit::{Command, MidiNoteUpdate};
use crate::{BeatTime, ClipId, Created, Invalid, MAX_NOTES, NoteId, Project};
use std::sync::Arc;

fn extend_recording_clip(
    project: &mut Project,
    clip: ClipId,
    length: BeatTime,
) -> Result<(), Invalid> {
    let original = project
        .midi_clip(clip)
        .ok_or(Invalid("midi clip no longer exists"))?;
    if original.content_view().is_some() || original.looping() || !original.active() {
        return Err(Invalid(
            "extending midi recording requires an active forward non-looping clip",
        ));
    }
    validate_clip(original.start, length)?;
    if length < original.length {
        return Err(Invalid("extending midi clip cannot shrink its length"));
    }
    let original_length = original.length;
    let original_source_length = original.source().source_length();
    let needed_source = original
        .source_start()
        .raw()
        .checked_add(original.playback_offset().raw())
        .and_then(|start| start.checked_add(length.raw()))
        .map(BeatTime::from_raw)
        .ok_or(Invalid("midi clip source extent overflow"))?;
    let old_end = needed_source.raw() - (length.raw() - original_length.raw());
    if old_end > original.source().effective_end().raw() {
        return Err(Invalid("recording clip extends beyond its audible source"));
    }
    if length > original_length
        && old_end < original_source_length.raw()
        && original.notes().iter().any(|note| {
            note.start() < needed_source
                && note.start().raw().saturating_add(note.duration().raw()) > old_end
        })
    {
        return Err(Invalid(
            "extending midi recording would expose hidden source notes",
        ));
    }
    if needed_source > original.source().effective_end() {
        let source = project.midi_source_mut(clip)?;
        if needed_source > original_source_length {
            source.source_length = needed_source;
        }
        source.loop_end = needed_source;
    }
    if length > original_length {
        let mut target = project
            .midi_clip(clip)
            .ok_or(Invalid("midi clip no longer exists"))?
            .clone();
        target.length = length;
        crate::clip_group::replace_midi(project, target)?;
    }
    Ok(())
}

pub(crate) fn apply(project: &mut Project, command: Command) -> Result<Created, Invalid> {
    let grow_source = matches!(&command, Command::UpdateMidiNotesWithSourceExtent { .. });
    match command {
        Command::ResizeMidiClipView { clip, operation } => {
            crate::midi_loop_resize::apply(project, clip, operation)
        }
        Command::AddMidiTrack { name } => {
            let id = crate::edit::insert_track_before(project, name, None)?;
            Ok(Created::Track(id))
        }
        Command::PlaceMidiClipWithOverwrite {
            track,
            start,
            length,
        } => apply(
            project,
            Command::PlaceMidiClip {
                track,
                start,
                length,
            },
        ),
        Command::PlaceMidiClip {
            track,
            start,
            length,
        } => {
            validate_clip(start, length)?;
            project
                .track(track)
                .ok_or(Invalid("track no longer exists"))?;
            let incoming = MidiClip {
                content_view: None,
                active: true,
                playback_offset: crate::BeatTime::ZERO,
                name: "clip".into(),
                flavor: crate::ClipFlavor::default(),
                id: ClipId(0),
                start,
                length,
                volume: crate::MidiClipVolume::default(),
                source: Arc::new(MidiSource::defaults(length)),
            };
            crate::clip_group::place_one(
                project,
                track,
                crate::ClipGroupContent::Midi(incoming),
                true,
            )
        }
        Command::PlaceMidiClipWithNotes {
            track,
            start,
            length,
            notes,
        } => {
            if notes.is_empty() {
                return Err(Invalid("recorded midi clip requires at least one note"));
            }
            validate_clip(start, length)?;
            project
                .track(track)
                .ok_or(Invalid("track no longer exists"))?;
            let incoming = MidiClip {
                content_view: None,
                active: true,
                playback_offset: crate::BeatTime::ZERO,
                name: "clip".into(),
                flavor: crate::ClipFlavor::default(),
                id: ClipId(0),
                start,
                length,
                volume: crate::MidiClipVolume::default(),
                source: Arc::new(MidiSource::defaults(length)),
            };
            let Created::Clip(clip_id) = crate::clip_group::place_one(
                project,
                track,
                crate::ClipGroupContent::Midi(incoming),
                true,
            )?
            else {
                return Err(Invalid("midi clip placement returned no clip"));
            };
            crate::midi_batch::edit(project, clip_id, Vec::new(), notes)?;
            Ok(Created::Clip(clip_id))
        }
        Command::PlaceMidiClipWithExpressiveNotes {
            track,
            start,
            length,
            notes,
        } => {
            if notes.is_empty() {
                return Err(Invalid("recorded midi clip requires at least one note"));
            }
            for note in &notes {
                note.expression.validate()?;
                validate_note_expression_points(&note.expression_points, note.duration)?;
            }
            validate_clip(start, length)?;
            project
                .track(track)
                .ok_or(Invalid("track no longer exists"))?;
            let incoming = MidiClip {
                content_view: None,
                active: true,
                playback_offset: crate::BeatTime::ZERO,
                name: "clip".into(),
                flavor: crate::ClipFlavor::default(),
                id: ClipId(0),
                start,
                length,
                volume: crate::MidiClipVolume::default(),
                source: Arc::new(MidiSource::defaults(length)),
            };
            let Created::Clip(clip_id) = crate::clip_group::place_one(
                project,
                track,
                crate::ClipGroupContent::Midi(incoming),
                true,
            )?
            else {
                return Err(Invalid("midi clip placement returned no clip"));
            };
            crate::midi_batch::edit_expressive(project, clip_id, Vec::new(), notes)?;
            Ok(Created::Clip(clip_id))
        }
        Command::ExtendMidiClipWithNotes {
            clip,
            length,
            notes,
        } => {
            if notes.is_empty() {
                return Err(Invalid("midi note edit batch must not be empty"));
            }
            extend_recording_clip(project, clip, length)?;
            crate::midi_batch::edit(project, clip, Vec::new(), notes)
        }
        Command::ExtendMidiClipWithExpressiveNotes {
            clip,
            length,
            notes,
        } => {
            if notes.is_empty() {
                return Err(Invalid("midi note edit batch must not be empty"));
            }
            for note in &notes {
                note.expression.validate()?;
                validate_note_expression_points(&note.expression_points, note.duration)?;
            }
            extend_recording_clip(project, clip, length)?;
            crate::midi_batch::edit_expressive(project, clip, Vec::new(), notes)
        }
        Command::StretchMidiClipEdge { clip, edge, beat } => {
            crate::midi_stretch::apply(project, clip, edge, beat)
        }
        Command::TrimMidiClipEdge { clip, edge, beat } => {
            let original = project
                .midi_clip(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let preview = original.preview_edge_trim(edge, beat)?;
            if preview.start == original.start
                && preview.length == original.length
                && preview.source_start == original.source_start()
                && preview.playback_offset == original.playback_offset
            {
                return Ok(Created::None);
            }
            let mut target = original.clone();
            if preview.source_prefix != BeatTime::ZERO {
                let shifted = |value: BeatTime| {
                    value
                        .raw()
                        .checked_add(preview.source_prefix.raw())
                        .map(BeatTime::from_raw)
                        .ok_or(Invalid("midi source prefix overflow"))
                };
                // This is the existing private history/preparation candidate.
                // Detach only this source; other Arrangement/Session owners and
                // the previous history state keep their original coordinates.
                let source = Arc::make_mut(&mut target.source);
                source.source_length = shifted(source.source_length)?;
                target.volume = target
                    .volume
                    .shifted(preview.source_prefix, source.source_length)?;
                source.loop_start = shifted(source.loop_start)?;
                source.loop_end = shifted(source.loop_end)?;
                for note in &mut source.notes {
                    note.start = shifted(note.start)?;
                }
            }
            target.content_view = preview.content_view;
            target.start = preview.start;
            target.length = preview.length;
            target.playback_offset = preview.playback_offset;
            if target.source_start() != preview.source_start {
                target.source_start = preview.source_start;
            }
            crate::clip_group::replace_midi(project, target)
        }
        Command::SplitMidiClip { clip, beat } => super::split::split_clip(project, clip, beat),
        Command::SetMidiClipSource {
            clip,
            source_length,
            source_start,
            loop_start,
            loop_end,
            looping,
            length,
        } => {
            let target = project
                .midi_clip(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            validate_source_boundary(
                source_length,
                source_start,
                loop_start,
                loop_end,
                looping,
                target.one_shot_boundary(),
            )?;
            target.volume.validate_source_length(source_length)?;
            validate_expression_lanes(target.expression_lanes(), source_length)?;
            validate_clip(target.start, length)?;
            for note in &target.notes {
                validate_note(
                    note.start,
                    note.duration,
                    source_length,
                    note.pitch,
                    note.channel,
                    note.velocity,
                )?;
                validate_note_expression_points(&note.expression_points, note.duration)?;
            }
            let mut target = target.clone();
            target.content_view = target
                .content_view
                .map(|view| view.resized(0, length.raw()))
                .transpose()?;
            target.length = length;
            if target.source_length != source_length {
                target.source_length = source_length;
            }
            target.source_start = source_start;
            target.loop_start = loop_start;
            target.loop_end = loop_end;
            target.looping = looping;
            target.source_playback()?;
            crate::clip_group::replace_midi(project, target)
        }
        Command::SetMidiExpressionLane {
            clip,
            kind,
            mut points,
        } => {
            kind.validate()?;
            let target = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let source_length = target.source_length();
            // Canonically sort by (beat, channel); reject duplicate or invalid entries.
            points.sort_by_key(|p| (p.beat.raw(), p.channel));
            validate_lane_points(kind, &points, source_length)?;

            let mut next_lanes = target.expression_lanes().to_vec();
            next_lanes.retain(|lane| lane.kind != kind);
            if !points.is_empty() {
                next_lanes.push(MidiExpressionLane { kind, points });
                next_lanes.sort_by_key(|lane| lane.kind);
            }
            validate_expression_lanes(&next_lanes, source_length)?;

            let source = project.midi_source_mut(clip)?;
            source.expression_lanes = next_lanes;
            Ok(Created::None)
        }
        Command::SetMidiNoteExpression {
            clip,
            note,
            expression,
            mut points,
        } => {
            expression.validate()?;
            let target = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let note_index = target
                .notes()
                .iter()
                .position(|n| n.id == note)
                .ok_or(Invalid("midi note no longer exists in clip"))?;
            let duration = target.notes()[note_index].duration;
            points.sort_by_key(|p| p.offset.raw());
            validate_note_expression_points(&points, duration)?;

            let source = project.midi_source_mut(clip)?;
            let target_note = source
                .notes
                .iter_mut()
                .find(|n| n.id == note)
                .ok_or(Invalid("midi note no longer exists in clip"))?;
            target_note.expression = expression;
            target_note.expression_points = points;
            Ok(Created::None)
        }
        Command::AddMidiNote {
            clip,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            match crate::midi_batch::edit(
                project,
                clip,
                Vec::new(),
                vec![crate::MidiNoteInsert {
                    active: true,
                    start,
                    duration,
                    pitch,
                    channel,
                    velocity,
                }],
            )? {
                Created::Notes { first, .. } => Ok(Created::Note(first)),
                _ => Err(Invalid("single midi note authoring returned no note")),
            }
        }
        Command::AddMidiNotes { clip, notes } => {
            crate::midi_batch::edit(project, clip, Vec::new(), notes)
        }
        Command::AddMidiNotesWithExpression { clip, notes } => {
            crate::midi_batch::edit_expressive(project, clip, Vec::new(), notes)
        }
        Command::EditMidiNotesWithExpression {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit_expressive(project, clip, remove, insert),
        Command::EditMidiNotesWithSourceExtent {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit_with_source_extent(project, clip, remove, insert),
        Command::EditMidiNotes {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit(project, clip, remove, insert),
        Command::DuplicateMidiSourceRange { clip, start, end } => {
            crate::midi_source_range::duplicate(project, clip, start, end)
        }
        Command::UpdateMidiNote {
            note,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            let (clip_id, _) =
                find_note_source(project, note).ok_or(Invalid("midi note no longer exists"))?;
            apply(
                project,
                Command::UpdateMidiNotes {
                    clip: clip_id,
                    notes: vec![MidiNoteUpdate {
                        note,
                        start,
                        duration,
                        pitch,
                        channel,
                        velocity,
                    }],
                },
            )
        }
        Command::UpdateMidiNotes { clip, notes }
        | Command::UpdateMidiNotesWithSourceExtent { clip, notes } => {
            let target = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let source_length = if grow_source {
                extended_update_source_length(target.source_length(), &notes)?
            } else {
                target.source_length()
            };
            let indices = note_indices(target, notes.iter().map(|update| update.note))?;
            // Preserve input priority in indices. Exclusion only needs the
            // same source positions in ascending order, never another ID lookup.
            let mut sorted = Vec::new();
            let removed = if indices.is_sorted() {
                &indices
            } else {
                sorted
                    .try_reserve_exact(indices.len())
                    .map_err(|_| Invalid("could not reserve selected midi indices"))?;
                sorted.extend_from_slice(&indices);
                sorted.sort_unstable();
                &sorted
            };
            let authored = notes.iter().map(|update| crate::MidiNoteInsert {
                active: true,
                start: update.start,
                duration: update.duration,
                pitch: update.pitch,
                channel: update.channel,
                velocity: update.velocity,
            });
            let geometry = crate::MidiNoteOverwriteGeometry::for_source(authored, source_length)?;
            let mut plan = target.overwrite_gates(removed, geometry)?;
            for (&index, gate) in indices.iter().zip(&plan.authored) {
                let retained = plan
                    .retained
                    .get_mut(index)
                    .ok_or(Invalid("midi note no longer exists in target clip"))?;
                *retained = *gate;
            }
            let target = project.midi_source_mut(clip)?;
            target.source_length = source_length;
            for (index, update) in indices.into_iter().zip(notes) {
                let note = target
                    .notes
                    .get_mut(index)
                    .ok_or(Invalid("midi note no longer exists in target clip"))?;
                // Leave the old duration for retain_gates to compare against
                // the final overwrite gate before trimming any curve.
                note.start = update.start;
                note.pitch = update.pitch;
                note.channel = update.channel;
                note.velocity = update.velocity;
            }
            crate::midi_note_overwrite::retain_gates(target, &plan.retained)?;
            Ok(Created::None)
        }
        Command::SetMidiNotesActive {
            clip,
            notes,
            active,
        } => {
            let source = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let indices = note_indices(source, notes.iter().copied())?;
            let source = project.midi_source_mut(clip)?;
            for index in indices {
                let note = source
                    .notes
                    .get_mut(index)
                    .ok_or(Invalid("midi note no longer exists"))?;
                note.active = active;
            }
            Ok(Created::None)
        }
        Command::RemoveMidiNote(note) => {
            let (clip_id, _) =
                find_note_source(project, note).ok_or(Invalid("midi note no longer exists"))?;
            let source = project.midi_source_mut(clip_id)?;
            let index = source
                .notes
                .iter()
                .position(|n| n.id == note)
                .ok_or(Invalid("midi note no longer exists"))?;
            source.notes.remove(index);
            Ok(Created::None)
        }
        Command::RemoveMidiNotes { clip, notes } => {
            crate::midi_batch::edit(project, clip, notes, Vec::new())
        }
        Command::MoveMidiClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            let length = project
                .midi_clip(clip)
                .ok_or(Invalid("midi clip no longer exists"))?
                .length;
            validate_clip(start, length)?;
            let track = crate::edit::insert_track_before_with_gain(
                project,
                name,
                before_track,
                initial_gain,
            )?;
            apply(project, Command::MoveMidiClip { clip, track, start })?;
            Ok(Created::Track(track))
        }
        Command::MoveMidiClipWithOverwrite { clip, track, start } => {
            apply(project, Command::MoveMidiClip { clip, track, start })
        }
        Command::CopyMidiClipTo { clip, track, start } => {
            crate::clip_copy::midi_to(project, clip, track, start)
        }
        Command::MoveMidiClip { clip, track, start } => {
            let source_id = project
                .tracks
                .iter()
                .find(|t| t.midi_clips().iter().any(|c| c.id == clip))
                .map(|t| t.id)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let mut incoming = project
                .midi_clip(clip)
                .cloned()
                .ok_or(Invalid("midi clip no longer exists"))?;
            validate_clip(start, incoming.length)?;
            project
                .track(track)
                .ok_or(Invalid("destination track no longer exists"))?;
            if source_id == track && incoming.start == start {
                return Ok(Created::None);
            }
            incoming.start = start;
            crate::clip_group::place_one(
                project,
                track,
                crate::ClipGroupContent::Midi(incoming),
                false,
            )
        }
        Command::RemoveMidiClip(clip) => {
            let clips = project.midi_clips_mut(clip)?;
            let index = clips
                .iter()
                .position(|c| c.id == clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            clips.remove(index);
            Ok(Created::None)
        }
        Command::DuplicateMidiClip(clip) => {
            let source = project
                .midi_clip(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let start = source
                .start
                .raw()
                .checked_add(source.length.raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("midi clip timeline end overflow"))?;
            let track = project
                .tracks
                .iter()
                .find(|t| t.midi_clips().iter().any(|c| c.id == clip))
                .map(|t| t.id)
                .ok_or(Invalid("midi clip track missing"))?;
            crate::clip_copy::midi_to(project, clip, track, start)
        }
        _ => Err(Invalid("not a midi command")),
    }
}

pub(crate) fn note_indices(
    clip: &MidiSource,
    ids: impl Iterator<Item = NoteId> + Clone,
) -> Result<Vec<usize>, Invalid> {
    let count = ids.clone().count();
    if count == 0 {
        return Err(Invalid("midi note batch must not be empty"));
    }
    if count > MAX_NOTES {
        return Err(Invalid("midi note batch exceeds note limit"));
    }

    let ascending = ids.clone().is_sorted_by(|a, b| a < b);
    let descending = !ascending && ids.clone().is_sorted_by(|a, b| a > b);
    if !ascending && !descending {
        let mut sorted_ids = Vec::new();
        sorted_ids
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve midi note batch validation storage"))?;
        sorted_ids.extend(ids.clone());
        sorted_ids.sort_unstable();
        if sorted_ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Invalid("midi note batch contains duplicate ids"));
        }
    }
    let mut indices = Vec::new();
    indices
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve midi note batch indices"))?;
    // A freshly authored batch has consecutive IDs. Check each proposed
    // source position so gaps or reordered snapshots cannot misdirect an edit.
    if let Some(first) = clip.notes.first() {
        for id in ids.clone() {
            let Some(index) = id
                .value()
                .checked_sub(first.id.value())
                .and_then(|delta| usize::try_from(delta).ok())
                .filter(|&index| clip.notes.get(index).is_some_and(|n| n.id == id))
            else {
                break;
            };
            indices.push(index);
        }
        if indices.len() == count {
            return Ok(indices);
        }
        indices.clear();
    }
    if count <= 8 {
        for id in ids {
            let index = clip
                .notes
                .iter()
                .position(|note| note.id == id)
                .ok_or(Invalid("midi note no longer exists in target clip"))?;
            indices.push(index);
        }
        return Ok(indices);
    }

    // Deleting notes or allocating IDs elsewhere leaves gaps. A selection
    // in ascending or descending source order needs only one pass.
    if ascending || descending {
        let mut source = clip.notes.iter().enumerate();
        for id in ids.clone() {
            let found = if ascending {
                source.find(|(_, note)| note.id == id)
            } else {
                source.rfind(|(_, note)| note.id == id)
            };
            let Some((index, _)) = found else {
                break;
            };
            indices.push(index);
        }
        if indices.len() == count {
            return Ok(indices);
        }
        indices.clear();
    }

    let mut by_id = Vec::new();
    by_id
        .try_reserve_exact(clip.notes.len())
        .map_err(|_| Invalid("could not reserve midi note lookup storage"))?;
    by_id.extend(
        clip.notes
            .iter()
            .enumerate()
            .map(|(index, note)| (note.id, index)),
    );
    by_id.sort_unstable_by_key(|(id, _)| *id);
    for id in ids {
        let index = by_id
            .binary_search_by_key(&id, |(note_id, _)| *note_id)
            .map(|position| by_id[position].1)
            .map_err(|_| Invalid("midi note no longer exists in target clip"))?;
        indices.push(index);
    }
    Ok(indices)
}
