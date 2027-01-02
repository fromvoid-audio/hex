//! Restore and validate Session grid scenes, follow actions, and cells.

use super::restore::RestoreCtx;
use super::*;
use crate::edit::name_valid;
use crate::{AssetId, ClipId, Invalid, MAX_CLIPS, MidiNote, NoteId, Track, TrackId};
use std::collections::BTreeMap;

pub(super) fn restore_session(
    session: SessionSnapshot,
    scene_follow_actions: Vec<crate::SceneFollowActionSnapshot>,
    clip_follow_actions: Vec<crate::ClipFollowActionSnapshot>,
    scene_lead_ins: Vec<crate::SceneLeadInSnapshot>,
    console_pads: Vec<crate::ConsolePadSnapshot>,
    tracks: &[Track],
    ctx: &mut RestoreCtx<'_>,
) -> Result<crate::SessionGrid, Invalid> {
    let ids = &mut *ctx.ids;
    let max_id = &mut *ctx.max_id;
    let total_clips = &mut *ctx.total_clips;
    let total_notes = &mut *ctx.total_notes;
    let assets = ctx.assets;
    let project = ctx.project;

    let mut scenes = Vec::with_capacity(session.scenes.len());
    let mut scene_indices = BTreeMap::new();
    for scene in session.scenes {
        insert_id(scene.id, ids, max_id)?;
        name_valid(&scene.name)?;
        scene_indices.insert(scene.id, scenes.len());
        if scene
            .alternative_origin
            .is_some_and(|id| id == 0 || id >= scene.id)
        {
            return Err(Invalid("invalid historical section identity"));
        }
        if scene.timeline.is_some() && scene.alternative_origin.is_some() {
            return Err(Invalid("alternatives cannot contain a scene timeline"));
        }
        let timeline = scene
            .timeline
            .map(|t| {
                let mut lanes = BTreeMap::new();
                for (id, input) in t.lanes {
                    let track = TrackId(id);
                    if !tracks.iter().any(|item| item.id() == track) || lanes.contains_key(&track) {
                        return Err(Invalid("invalid scene track"));
                    }
                    let content = super::restore_tracks::restore_content(
                        input,
                        ids,
                        max_id,
                        total_clips,
                        total_notes,
                        assets,
                        project,
                    )?;
                    lanes.insert(track, content);
                }
                crate::SceneTimeline::new(
                    crate::BeatTime::from_raw(t.length_raw),
                    t.frames,
                    t.color,
                    lanes,
                )
                .map(std::sync::Arc::new)
            })
            .transpose()?;
        scenes.push(crate::Scene {
            timeline,
            alternative_origin: scene.alternative_origin.map(crate::SectionId),
            id: crate::SceneId(scene.id),
            name: scene.name,
            follow_action: crate::SceneFollowAction::None,
            lead_in: None,
            recall: crate::session::scene_recall::none(),
            morph_bars: 0,
        });
    }
    if scene_follow_actions.len() > crate::MAX_SCENES {
        return Err(Invalid("scene follow action count exceeds limit"));
    }
    if scene_follow_actions
        .windows(2)
        .any(|pair| pair[0].scene >= pair[1].scene)
    {
        return Err(Invalid(
            "scene follow actions must have unique ascending scene ids",
        ));
    }
    for entry in scene_follow_actions {
        let action = crate::SceneFollowAction::NextScene {
            after_bars: entry.after_bars,
        };
        action.validate()?;
        let Some(&index) = scene_indices.get(&entry.scene) else {
            return Err(Invalid("scene follow action references unknown scene"));
        };
        scenes[index].follow_action = action;
    }
    for section in project.arrangement_sections.iter() {
        if let Some(scene_id) = section.linked_scene
            && !scene_indices.contains_key(&scene_id.value())
        {
            return Err(Invalid("arrangement section references missing scene"));
        }
    }
    // Restore has already bounded the scene count. Use its dense ordinal
    // for one occupancy bit per scene, independent of sparse global IDs.
    const WORDS: usize = crate::MAX_SCENES.div_ceil(64);
    let mut occupied = BTreeMap::new();
    if !session.cells.is_empty() {
        occupied.extend(
            tracks
                .iter()
                .map(|track| (track.id.value(), [0_u64; WORDS])),
        );
    }
    let mut cells = Vec::with_capacity(session.cells.len());
    for cell in session.cells {
        let row = occupied
            .get_mut(&cell.track)
            .ok_or(Invalid("session cell track is missing"))?;
        let &column = scene_indices
            .get(&cell.scene)
            .ok_or(Invalid("session cell scene is missing"))?;
        if scenes[column]
            .timeline()
            .is_some_and(|t| t.lane(TrackId(cell.track)).is_none())
        {
            return Err(Invalid("scene playback cell has no matching lane"));
        }
        let word = &mut row[column / 64];
        let mask = 1_u64 << (column % 64);
        if *word & mask != 0 {
            return Err(Invalid("session cell keys must be unique"));
        }
        *word |= mask;
        let cycling = matches!(
            &cell.content,
            SessionCellContentSnapshot::CyclingAudioPlacement(_)
        );
        let content = match cell.content {
            SessionCellContentSnapshot::Stop => crate::SessionCellContent::Stop,
            SessionCellContentSnapshot::Midi(clip) => {
                if clip.playback_offset_raw == u64::MAX {
                    return Err(Invalid("session midi playback window exhausted"));
                }
                insert_id(clip.id, ids, max_id)?;
                name_valid(&clip.name)?;
                *total_clips = (*total_clips)
                    .checked_add(1)
                    .ok_or(Invalid("clip count overflow"))?;
                if *total_clips > MAX_CLIPS {
                    return Err(Invalid("clip limit reached"));
                }
                let source_length = crate::BeatTime::from_raw(clip.source.source_length_raw);
                let source_start = crate::BeatTime::from_raw(clip.source.source_start_raw);
                let loop_start = crate::BeatTime::from_raw(clip.source.loop_start_raw);
                let loop_end = crate::BeatTime::from_raw(clip.source.loop_end_raw);
                if let Some(g) = &clip.source.generator {
                    g.validate(source_length)?;
                }
                crate::midi::validate_source_boundary(
                    source_length,
                    source_start,
                    loop_start,
                    loop_end,
                    clip.source.looping,
                    clip.source.one_shot_boundary,
                )?;
                let alias_content = project.aliases.midi_content(ClipId(clip.id))?;
                if let Some(content) = &alias_content
                    && (!clip.source.notes.is_empty()
                        || !clip.source.expression_lanes.is_empty()
                        || content.source_length != source_length)
                {
                    return Err(Invalid(
                        "alias midi member contains inline notes, expression lanes, or wrong extent",
                    ));
                }
                *total_notes = (*total_notes)
                    .checked_add(clip.source.notes.len())
                    .ok_or(Invalid("note count overflow"))?;
                if *total_notes > crate::midi_note_capacity() {
                    return Err(Invalid("note limit reached"));
                }
                let mut notes = Vec::with_capacity(clip.source.notes.len());
                for note in clip.source.notes {
                    insert_id(note.id, ids, max_id)?;
                    let start = crate::BeatTime::from_raw(note.start_raw);
                    let duration = crate::BeatTime::from_raw(note.duration_raw);
                    crate::midi::validate_note(
                        start,
                        duration,
                        source_length,
                        note.pitch,
                        note.channel,
                        note.velocity,
                    )?;
                    note.expression.validate()?;
                    crate::midi::validate_note_expression_points(
                        &note.expression_points,
                        duration,
                    )?;
                    notes.push(MidiNote {
                        id: NoteId(note.id),
                        active: note.active,
                        start,
                        duration,
                        pitch: note.pitch,
                        channel: note.channel,
                        velocity: note.velocity,
                        expression: note.expression,
                        expression_points: note.expression_points,
                    });
                }
                crate::midi_note_overwrite::validate_occupancy(&notes)?;
                crate::midi::validate_expression_lanes(
                    &clip.source.expression_lanes,
                    source_length,
                )?;
                clip.volume.validate_source_length(source_length)?;
                let return_length = clip.return_length_raw.map(crate::BeatTime::from_raw);
                if let Some(length) = return_length {
                    crate::midi::validate_clip(
                        crate::BeatTime::from_raw(clip.playback_offset_raw),
                        length,
                    )?;
                }
                if let Some(window) = clip.content_view
                    && Some(window.length()?) != clip.return_length_raw
                {
                    return Err(Invalid(
                        "console midi content window differs from placement",
                    ));
                }
                crate::SessionCellContent::Midi(crate::SessionMidiClip {
                    content_view: clip.content_view,
                    return_length,
                    active: clip.active,
                    playback_offset: crate::BeatTime::from_raw(clip.playback_offset_raw),
                    volume: clip.volume,
                    flavor: clip.flavor,
                    id: ClipId(clip.id),
                    name: clip.name.into(),
                    source: std::sync::Arc::new(crate::MidiSource {
                        content: alias_content.unwrap_or_else(|| {
                            std::sync::Arc::new(crate::MidiContent {
                                source_length,
                                notes,
                                expression_lanes: clip.source.expression_lanes,
                            })
                        }),
                        one_shot_boundary: clip.source.one_shot_boundary,
                        pattern_mode: clip.source.pattern_mode,
                        generator: clip.source.generator.map(std::sync::Arc::new),
                        pattern_lengths: crate::MidiSource::validated_pattern_lengths(
                            clip.source.pattern_lengths,
                        )?,
                        source_start,
                        loop_start,
                        loop_end,
                        looping: clip.source.looping,
                    }),
                    follow: None,
                })
            }
            SessionCellContentSnapshot::AudioPlacement(clip)
            | SessionCellContentSnapshot::CyclingAudioPlacement(clip) => {
                let body = super::restore_tracks::restore_audio(*clip, ids, max_id, assets)?;
                *total_clips += 1;
                if *total_clips > MAX_CLIPS {
                    return Err(Invalid("clip limit reached"));
                }
                if let Some(edit) = &body.edit {
                    edit.validate(
                        &body,
                        project.tempo_map(),
                        assets[&body.asset].playback_frames(),
                    )?;
                }
                let mut audio = crate::SessionAudioClip::from_placement(body);
                audio.launch_repeat = cycling;
                audio.placement_cycle(project.tempo_map())?;
                crate::SessionCellContent::Audio(audio)
            }
            SessionCellContentSnapshot::Audio(clip) => {
                let media = assets
                    .get(&AssetId(clip.asset))
                    .ok_or(Invalid("session audio media reference is missing"))?;
                if clip.source_start >= clip.source_end || clip.source_end > media.playback_frames()
                {
                    return Err(Invalid("session audio source interval is outside media"));
                }
                insert_id(clip.id, ids, max_id)?;
                name_valid(&clip.name)?;
                *total_clips = (*total_clips)
                    .checked_add(1)
                    .ok_or(Invalid("clip count overflow"))?;
                if *total_clips > MAX_CLIPS {
                    return Err(Invalid("clip limit reached"));
                }
                if let Some(range) = clip.loop_range {
                    range.validate_source(clip.source_start, clip.source_end)?;
                }
                crate::SessionCellContent::Audio({
                    let mut cell = crate::SessionAudioClip::window(
                        ClipId(clip.id),
                        clip.name.into(),
                        AssetId(clip.asset),
                        clip.source_start..clip.source_end,
                    )?;
                    let body = cell.body_mut();
                    body.active = clip.active;
                    body.flavor = clip.flavor;
                    body.gain = clip.gain;
                    cell.loop_range = clip.loop_range;
                    cell
                })
            }
        };
        cells.push(crate::SessionCell {
            track: TrackId(cell.track),
            scene: crate::SceneId(cell.scene),
            content,
        });
    }

    let mut grid = crate::SessionGrid {
        scenes,
        cells,
        pads: Vec::new(),
    };
    crate::session::clip_follow::restore(&mut grid, &clip_follow_actions)?;
    crate::session::scene_lead_in::restore(&mut grid, &scene_lead_ins)?;
    crate::session::console_pads::restore(&mut grid, console_pads)?;
    Ok(grid)
}

#[cfg(test)]
mod tests {
    use crate::{
        Command, Editor, Project, SceneSnapshot, SessionCellContentSnapshot, SessionCellSnapshot,
    };

    #[test]
    fn sparse_scene_ids_across_word_boundaries_have_independent_cells() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "track".into(),
            }))
            .unwrap();
        let mut snapshot = editor.project().snapshot();
        for _ in 0..crate::MAX_SCENES {
            let id = snapshot.next_id;
            snapshot.next_id += 17;
            snapshot.session.scenes.push(SceneSnapshot {
                timeline: None,
                alternative_origin: None,
                id,
                name: "scene".into(),
            });
            snapshot.session.cells.push(SessionCellSnapshot {
                track: snapshot.tracks[0].id,
                scene: id,
                content: SessionCellContentSnapshot::Stop,
            });
        }
        snapshot.session.cells.reverse();
        let restored = Project::from_snapshot(snapshot.clone()).unwrap();
        assert_eq!(restored.snapshot().session, snapshot.session);
        snapshot
            .session
            .cells
            .push(snapshot.session.cells[0].clone());
        assert!(Project::from_snapshot(snapshot).is_err());
    }
}
