//! Canonical MIDI command application, note ordering, and expression lane materialization.

use super::{
    MAX_MIDI_EXPRESSION_POINTS, MidiClip, MidiExpressionLane, MidiLanePoint, MidiNote, MidiSource,
    NoteExpressionPoint, clip_count, extended_update_source_length, find_note_source, note_count,
    validate_clip, validate_expression_lanes, validate_lane_points, validate_note,
    validate_note_expression_points, validate_source_boundary,
};
use crate::edit::{Command, MidiNoteUpdate};
use crate::{
    BeatTime, ClipId, Created, Invalid, MAX_CLIPS, MAX_NOTES, MidiSourcePlayback, NoteId, Project,
};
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
        Command::SplitMidiClip { clip, beat } => {
            let (track, clip_index) = project
                .tracks
                .iter()
                .find_map(|track| {
                    track
                        .midi_clips()
                        .iter()
                        .position(|item| item.id == clip)
                        .map(|index| (track.id, index))
                })
                .ok_or(Invalid("midi clip no longer exists"))?;
            let original = project
                .midi_clip(clip)
                .ok_or(Invalid("midi clip no longer exists"))?
                .clone();
            if original.content_view.is_some() {
                return crate::clip_reverse::split_midi(project, track, original, beat);
            }
            let end = original
                .start
                .raw()
                .checked_add(original.length.raw())
                .ok_or(Invalid("midi clip timeline end overflow"))?;
            if beat.raw() <= original.start.raw() || beat.raw() >= end {
                return Err(Invalid("split cursor must be inside the midi clip"));
            }
            if clip_count(project) >= MAX_CLIPS {
                return Err(Invalid("clip limit reached"));
            }
            let left_length = crate::BeatTime::from_raw(beat.raw() - original.start.raw());
            let right_length = crate::BeatTime::from_raw(end - beat.raw());
            validate_clip(original.start, left_length)?;
            validate_clip(beat, right_length)?;

            // Materialize the finite playback that belongs in the right
            // region. This includes a clipped occurrence already sounding at
            // the cut and every later loop onset, without repeating the carry
            // note at subsequent loop iterations.
            let playback = original.source_playback()?;
            let mut occurrence_bound = 0_usize;
            for note in original.notes() {
                let count = usize::try_from(
                    playback
                        .note_occurrences(note.start, note.duration)?
                        .count(),
                )
                .map_err(|_| Invalid("midi split occurrence count exceeds addressable range"))?;
                occurrence_bound = occurrence_bound
                    .checked_add(count)
                    .ok_or(Invalid("midi split occurrence count overflow"))?;
                if occurrence_bound > MAX_NOTES {
                    return Err(Invalid("midi split note expansion exceeds project limit"));
                }
            }

            project
                .track_mut(track)?
                .content
                .midi_clips
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve midi clip storage"))?;
            let mut notes = Vec::new();
            notes
                .try_reserve_exact(occurrence_bound)
                .map_err(|_| Invalid("could not reserve split midi notes"))?;
            for note in original.notes() {
                let occurrences = playback.note_occurrences(note.start, note.duration)?;
                for occurrence in occurrences.iter() {
                    let absolute_start = original
                        .start
                        .raw()
                        .checked_add(occurrence.timeline_start().raw())
                        .ok_or(Invalid("midi note timeline overflow"))?;
                    let absolute_end = absolute_start
                        .checked_add(occurrence.gate_duration().raw())
                        .ok_or(Invalid("midi note gate overflow"))?;
                    let kept_start = absolute_start.max(beat.raw());
                    let kept_end = absolute_end.min(end);
                    if kept_start < kept_end {
                        // Materializing a clipped carry as a new authored note
                        // loses the fact that its gate was clipped. A positive
                        // sub-frame fragment would then be rejected as an
                        // unplayable authored note. Retain the existing finite
                        // source window instead, so playback can distinguish
                        // the clipped occurrence without dropping its data.
                        let clipped = kept_end - kept_start < note.duration.raw();
                        if note.active
                            && clipped
                            && project
                                .tempo_map()
                                .beat_to_frame(BeatTime::from_raw(kept_start))?
                                == project
                                    .tempo_map()
                                    .beat_to_frame(BeatTime::from_raw(kept_end))?
                        {
                            let mut retained = original.clone();
                            let window_start = retained.playback_offset.raw();
                            let window_end = window_start
                                .checked_add(retained.length.raw())
                                .ok_or(Invalid("midi split source window overflow"))?;
                            retained.content_view =
                                Some(crate::ContentWindow::new(window_start, window_end, false)?);
                            return crate::clip_reverse::split_midi(project, track, retained, beat);
                        }
                        let lead_trim = kept_start - absolute_start;
                        let new_duration = BeatTime::from_raw(kept_end - kept_start);
                        let expression_points: Vec<NoteExpressionPoint> = note
                            .expression_points
                            .iter()
                            .filter_map(|p| {
                                let shifted = p.offset.raw().checked_sub(lead_trim)?;
                                (shifted <= new_duration.raw()).then_some(NoteExpressionPoint {
                                    offset: BeatTime::from_raw(shifted),
                                    ..*p
                                })
                            })
                            .collect();
                        notes.push(MidiNote {
                            id: NoteId(0),
                            active: note.active,
                            start: BeatTime::from_raw(kept_start - beat.raw()),
                            duration: new_duration,
                            pitch: note.pitch,
                            channel: note.channel,
                            velocity: note.velocity,
                            expression: note.expression,
                            expression_points,
                        });
                    }
                }
            }
            let final_notes = note_count(project)
                .checked_add(notes.len())
                .ok_or(Invalid("midi note count overflow"))?;
            if final_notes > MAX_NOTES {
                return Err(Invalid("midi note limit reached"));
            }
            let id_count = notes
                .len()
                .checked_add(1)
                .ok_or(Invalid("midi split id count overflow"))?;
            let (first_id, _) = project.allocate_id_range(id_count)?;
            let right_id = ClipId(first_id);
            for (index, note) in notes.iter_mut().enumerate() {
                let id = first_id
                    .checked_add(1)
                    .and_then(|base| base.checked_add(index as u64))
                    .ok_or(Invalid("project id space exhausted"))?;
                note.id = NoteId(id);
                validate_note(
                    note.start,
                    note.duration,
                    right_length,
                    note.pitch,
                    note.channel,
                    note.velocity,
                )?;
            }

            let right_volume = original.volume.materialized(
                original.source_playback()?,
                left_length,
                original.length,
            )?;
            let right_lanes = materialize_expression_lanes(
                original.expression_lanes(),
                original.source_playback()?,
                left_length,
                original.length,
            )?;
            let mut left = original;
            left.length = left_length;
            let right = MidiClip {
                content_view: None,
                active: left.active,
                playback_offset: crate::BeatTime::ZERO,
                name: left.name.clone(),
                flavor: left.flavor,
                id: right_id,
                start: beat,
                length: right_length,
                volume: right_volume,
                source: Arc::new(MidiSource {
                    content: std::sync::Arc::new(crate::MidiContent {
                        source_length: right_length,
                        notes,
                        expression_lanes: right_lanes,
                    }),
                    one_shot_boundary: crate::MidiOneShotBoundary::SourceEnd,
                    source_start: BeatTime::ZERO,
                    loop_start: BeatTime::ZERO,
                    loop_end: right_length,
                    looping: false,
                }),
            };
            let clips = &mut project.track_mut(track)?.content.midi_clips;
            clips[clip_index] = left;
            clips.insert(clip_index + 1, right);
            Ok(Created::Clip(right_id))
        }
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

fn materialize_expression_lanes(
    lanes: &[MidiExpressionLane],
    playback: MidiSourcePlayback,
    start: BeatTime,
    end: BeatTime,
) -> Result<Vec<MidiExpressionLane>, Invalid> {
    if lanes.is_empty() {
        return Ok(Vec::new());
    }
    let length = end
        .raw()
        .checked_sub(start.raw())
        .filter(|&n| n > 0)
        .ok_or(Invalid("midi split expression interval must be positive"))?;
    let right_length = BeatTime::from_raw(length);
    let Some(phase) = playback.source_phase_at_elapsed(start) else {
        return Ok(Vec::new());
    };
    let projected = MidiSourcePlayback::new_with_initial_end(
        playback.source_length(),
        phase,
        playback.loop_range(),
        right_length,
        playback.initial_end(),
    )?;
    let mut materialized = Vec::new();
    let mut total_points = 0usize;
    for lane in lanes {
        let mut points = Vec::new();
        for point in &lane.points {
            let plan = projected.note_occurrences(point.beat, BeatTime::from_raw(1))?;
            for occurrence in plan.iter() {
                let beat = occurrence.timeline_start();
                if beat < right_length {
                    total_points = total_points
                        .checked_add(1)
                        .filter(|&count| count <= MAX_MIDI_EXPRESSION_POINTS)
                        .ok_or(Invalid("midi split expression point limit reached"))?;
                    points.push(MidiLanePoint {
                        beat,
                        channel: point.channel,
                        value: point.value,
                    });
                }
            }
        }
        if !points.is_empty() {
            points.sort_by_key(|p| (p.beat.raw(), p.channel));
            points.dedup_by_key(|p| (p.beat.raw(), p.channel));
            materialized.push(MidiExpressionLane {
                kind: lane.kind,
                points,
            });
        }
    }
    validate_expression_lanes(&materialized, right_length)?;
    Ok(materialized)
}
