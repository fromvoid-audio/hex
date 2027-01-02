//! Canonical MIDI command application and note selection.

use super::{
    MidiClip, MidiExpressionLane, MidiSource, extended_update_source_length, find_note_source,
    validate_clip, validate_expression_lanes, validate_lane_points, validate_note,
    validate_note_expression_points, validate_source_boundary,
};
use crate::edit::{MidiCommand, MidiNoteUpdate};
use crate::{BeatTime, ClipId, Created, Invalid, NoteId, Project, midi_note_capacity};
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

pub(crate) fn apply(project: &mut Project, command: MidiCommand) -> Result<Created, Invalid> {
    let grow_source = matches!(command, MidiCommand::UpdateMidiNotesWithSourceExtent { .. });
    match command {
        MidiCommand::ResizeMidiClipView { clip, operation } => {
            crate::midi_loop_resize::apply(project, clip, operation)
        }
        MidiCommand::AddMidiTrack { name } => {
            let id = crate::edit::insert_track_before(project, name, None)?;
            Ok(Created::Track(id))
        }
        MidiCommand::PlaceMidiClipWithOverwrite {
            track,
            start,
            length,
        } => {
            crate::clip_length::require_drawn_length(length)?;
            apply(
                project,
                MidiCommand::PlaceMidiClip {
                    track,
                    start,
                    length,
                },
            )
        }
        MidiCommand::PlaceMidiClip {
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
        MidiCommand::PlaceMidiClipWithNotes {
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
        MidiCommand::PlaceMidiClipWithExpressiveNotes {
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
        MidiCommand::PlaceMidiClipWithSourceWindow {
            track,
            start,
            length,
            source_length,
            source_start,
            notes,
        } => {
            match &notes {
                crate::CapturedNoteBatch::Plain(batch) => {
                    if batch.is_empty() {
                        return Err(Invalid("recorded midi clip requires at least one note"));
                    }
                }
                crate::CapturedNoteBatch::Expressive(batch) => {
                    if batch.is_empty() {
                        return Err(Invalid("recorded midi clip requires at least one note"));
                    }
                    for note in batch {
                        note.expression.validate()?;
                        validate_note_expression_points(&note.expression_points, note.duration)?;
                    }
                }
            }
            validate_clip(start, length)?;
            validate_source_boundary(
                source_length,
                source_start,
                source_start,
                source_length,
                false,
                super::MidiOneShotBoundary::SourceEnd,
            )?;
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
                source: Arc::new(MidiSource::with_window(source_length, source_start)),
            };
            incoming.source_playback()?;
            let Created::Clip(clip_id) = crate::clip_group::place_one(
                project,
                track,
                crate::ClipGroupContent::Midi(incoming),
                true,
            )?
            else {
                return Err(Invalid("midi clip placement returned no clip"));
            };
            match notes {
                crate::CapturedNoteBatch::Plain(batch) => {
                    crate::midi_batch::edit(project, clip_id, Vec::new(), batch)?;
                }
                crate::CapturedNoteBatch::Expressive(batch) => {
                    crate::midi_batch::edit_expressive(project, clip_id, Vec::new(), batch)?;
                }
            }
            Ok(Created::Clip(clip_id))
        }
        MidiCommand::ExtendMidiClipWithNotes {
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
        MidiCommand::ExtendMidiClipWithExpressiveNotes {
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
        MidiCommand::StretchMidiClipEdge { clip, edge, beat } => {
            crate::midi_stretch::apply(project, clip, edge, beat)
        }
        MidiCommand::TrimMidiClipEdge { clip, edge, beat } => {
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
            target.apply_edge_trim(preview)?;
            crate::clip_group::replace_midi(project, target)
        }
        MidiCommand::SplitMidiClip { clip, beat } => super::split::split_clip(project, clip, beat),
        MidiCommand::SetMidiClipSource {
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
        MidiCommand::SetMidiExpressionLane {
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
        MidiCommand::SetMidiNoteExpression {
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
        MidiCommand::AddMidiNote {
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
        MidiCommand::AddMidiNotes { clip, notes } => {
            crate::midi_batch::edit(project, clip, Vec::new(), notes)
        }
        MidiCommand::AddMidiNotesWithExpression { clip, notes } => {
            crate::midi_batch::edit_expressive(project, clip, Vec::new(), notes)
        }
        MidiCommand::EditMidiNotesWithExpression {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit_expressive(project, clip, remove, insert),
        MidiCommand::EditMidiNotesWithSourceExtent {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit_with_source_extent(project, clip, remove, insert),
        MidiCommand::SetMidiGenerator { clip, generator } => {
            let source = project.midi_source_mut(clip)?;
            if let Some(g) = &generator {
                g.validate(source.source_length())?;
            }
            source.generator = generator.map(Arc::new);
            Ok(Created::None)
        }
        MidiCommand::BakeMidiGenerator { clip } => {
            if project.clip_alias(clip).is_some() {
                return Err(Invalid("make the clip unique before baking midi"));
            }
            let source = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            let notes = source.generated_notes()?;
            if notes.is_empty() {
                return Err(Invalid("the generator has no notes to bake"));
            }
            let created = crate::midi_batch::edit(project, clip, Vec::new(), notes)?;
            project.midi_source_mut(clip)?.generator = None;
            Ok(created)
        }
        MidiCommand::SetMidiPatternMode { clip, enabled } => {
            project.midi_source_mut(clip)?.pattern_mode = enabled;
            Ok(Created::None)
        }
        MidiCommand::SetMidiPatternLength {
            clip,
            pitch,
            trigs,
            remove,
            insert,
        } => {
            MidiSource::validate_pattern_length(pitch, trigs)?;
            let source = project
                .midi_source(clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            if insert.iter().any(|note| note.pitch != pitch)
                || source
                    .sorted_removals(&remove)?
                    .iter()
                    .any(|&i| source.notes()[i].pitch() != pitch)
            {
                return Err(Invalid("pattern edits must target one pad"));
            }
            let created = if remove.is_empty() && insert.is_empty() {
                Created::None
            } else {
                crate::midi_batch::edit(project, clip, remove, insert)?
            };
            let lengths = &mut project.midi_source_mut(clip)?.pattern_lengths;
            match lengths.binary_search_by_key(&pitch, |row| row.0) {
                Ok(index) => lengths[index].1 = trigs,
                Err(index) => lengths.insert(index, (pitch, trigs)),
            }
            Ok(created)
        }
        MidiCommand::EditMidiNotes {
            clip,
            remove,
            insert,
        } => crate::midi_batch::edit(project, clip, remove, insert),
        MidiCommand::DuplicateMidiSourceRange { clip, start, end } => {
            crate::midi_source_range::duplicate(project, clip, start, end)
        }
        MidiCommand::UpdateMidiNote {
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
                MidiCommand::UpdateMidiNotes {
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
        MidiCommand::UpdateMidiNotes { clip, notes }
        | MidiCommand::UpdateMidiNotesWithSourceExtent { clip, notes } => {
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
        MidiCommand::SetMidiNotesActive {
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
        MidiCommand::RemoveMidiNote(note) => {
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
        MidiCommand::RemoveMidiNotes { clip, notes } => {
            crate::midi_batch::edit(project, clip, notes, Vec::new())
        }
        MidiCommand::MoveMidiClipToNewTrack {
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
            apply(project, MidiCommand::MoveMidiClip { clip, track, start })?;
            Ok(Created::Track(track))
        }
        MidiCommand::MoveMidiClipWithOverwrite { clip, track, start } => {
            apply(project, MidiCommand::MoveMidiClip { clip, track, start })
        }
        MidiCommand::CopyMidiClipTo { clip, track, start } => {
            crate::clip_copy::midi_to(project, clip, track, start)
        }
        MidiCommand::MoveMidiClip { clip, track, start } => {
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
        MidiCommand::RemoveMidiClip(clip) => {
            let clips = project.midi_clips_mut(clip)?;
            let index = clips
                .iter()
                .position(|c| c.id == clip)
                .ok_or(Invalid("midi clip no longer exists"))?;
            clips.remove(index);
            Ok(Created::None)
        }
        MidiCommand::DuplicateMidiClip(clip) => {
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
    if count > midi_note_capacity() {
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

#[cfg(test)]
mod source_window_tests {
    use crate::{
        BeatTime, CapturedNoteBatch, Command, Created, Editor, MidiCommand,
        MidiExpressiveNoteInsert, MidiNoteInsert, NoteExpression, Project, TrackCommand, TrimEdge,
    };

    fn q(beats: u64) -> BeatTime {
        BeatTime::from_quarters(beats).unwrap()
    }

    fn note(start: u64, pitch: u8) -> MidiNoteInsert {
        MidiNoteInsert {
            active: true,
            start: q(start),
            duration: BeatTime::ONE,
            pitch,
            channel: 0,
            velocity: 100,
        }
    }

    #[test]
    fn place_midi_clip_with_source_window_preserves_hidden_history_for_left_extension_and_undo() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "keys".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let baseline = editor.project().snapshot();
        let Created::Clip(clip_id) = editor
            .execute(Command::from(TrackCommand::RetrospectiveCapture {
                commands: vec![Command::from(MidiCommand::PlaceMidiClipWithSourceWindow {
                    track,
                    start: q(8),
                    length: q(4),
                    source_length: q(12),
                    source_start: q(8),
                    notes: CapturedNoteBatch::Plain(vec![note(0, 60), note(4, 64), note(8, 67)]),
                })],
                session_notes: None,
            }))
            .unwrap()
        else {
            panic!("clip");
        };

        let clip = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!(clip.start(), q(8));
        assert_eq!(clip.length(), q(4));
        assert_eq!(clip.source_start(), q(8));
        assert_eq!(clip.source_length(), q(12));
        assert_eq!(clip.loop_start(), q(8));
        assert_eq!(clip.loop_end(), q(12));
        assert!(!clip.looping());
        assert_eq!(clip.notes().len(), 3);

        // Only the visible bar [8..12) plays initially.
        let playback = clip.source_playback().unwrap();
        assert_eq!(
            playback
                .note_occurrences(q(0), BeatTime::ONE)
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            playback
                .note_occurrences(q(4), BeatTime::ONE)
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            playback
                .note_occurrences(q(8), BeatTime::ONE)
                .unwrap()
                .count(),
            1
        );

        // Extending left by 1 bar reveals note at source beat 4 on timeline beat 4.
        editor
            .execute(Command::from(MidiCommand::TrimMidiClipEdge {
                clip: clip_id,
                edge: TrimEdge::Left,
                beat: q(4),
            }))
            .unwrap();
        let clip = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!(
            (clip.start(), clip.length(), clip.source_start()),
            (q(4), q(8), q(4))
        );
        let playback = clip.source_playback().unwrap();
        assert_eq!(
            playback
                .note_occurrences(q(0), BeatTime::ONE)
                .unwrap()
                .count(),
            0
        );
        assert_eq!(
            playback
                .note_occurrences(q(4), BeatTime::ONE)
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            playback
                .note_occurrences(q(8), BeatTime::ONE)
                .unwrap()
                .count(),
            1
        );

        // Extending left to bar 1 exhausts the retained source history (source_start == 0).
        editor
            .execute(Command::from(MidiCommand::TrimMidiClipEdge {
                clip: clip_id,
                edge: TrimEdge::Left,
                beat: BeatTime::ZERO,
            }))
            .unwrap();
        let clip = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!(
            (clip.start(), clip.length(), clip.source_start()),
            (q(0), q(12), q(0))
        );
        let playback = clip.source_playback().unwrap();
        assert_eq!(
            playback
                .note_occurrences(q(0), BeatTime::ONE)
                .unwrap()
                .count(),
            1
        );

        // Undo through both trims and placement restores the baseline project.
        assert!(editor.undo());
        assert!(editor.undo());
        assert!(editor.undo());
        let mut restored = editor.project().snapshot();
        restored.next_id = baseline.next_id;
        assert_eq!(restored, baseline);
    }

    #[test]
    fn place_midi_clip_with_source_window_rejects_malformed_inputs_and_supports_expressive() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(MidiCommand::AddMidiTrack {
                name: "keys".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let invalid_cases = [
            MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start: q(4),
                length: q(4),
                source_length: q(8),
                source_start: q(4),
                notes: CapturedNoteBatch::Plain(Vec::new()),
            },
            MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start: q(4),
                length: BeatTime::ZERO,
                source_length: q(8),
                source_start: q(4),
                notes: CapturedNoteBatch::Plain(vec![note(4, 60)]),
            },
            MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start: q(4),
                length: q(4),
                source_length: q(8),
                source_start: q(8),
                notes: CapturedNoteBatch::Plain(vec![note(4, 60)]),
            },
            MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start: q(4),
                length: q(4),
                source_length: q(8),
                source_start: q(4),
                notes: CapturedNoteBatch::Plain(vec![note(8, 60)]),
            },
        ];
        for bad in invalid_cases {
            assert!(editor.execute(Command::from(bad)).is_err());
        }
        assert!(
            editor
                .project()
                .track(track)
                .unwrap()
                .midi_clips()
                .is_empty()
        );

        let Created::Clip(id) = editor
            .execute(Command::from(MidiCommand::PlaceMidiClipWithSourceWindow {
                track,
                start: q(4),
                length: q(4),
                source_length: q(8),
                source_start: q(4),
                notes: CapturedNoteBatch::Expressive(vec![MidiExpressiveNoteInsert {
                    active: true,
                    start: q(5),
                    duration: BeatTime::ONE,
                    pitch: 64,
                    channel: 1,
                    velocity: 95,
                    expression: NoteExpression {
                        pitch_offset_cents: 50,
                        timbre: 64,
                        pressure: 80,
                    },
                    expression_points: Vec::new(),
                }]),
            }))
            .unwrap()
        else {
            panic!("expressive clip");
        };
        let clip = editor.project().midi_clip(id).unwrap();
        assert_eq!(clip.notes()[0].expression().pitch_offset_cents, 50);
    }
}
