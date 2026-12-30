//! Alias commands run only inside the Editor's private preparation candidate.
use super::clip_alias::Content;
use crate::{
    AliasSourceId, AudioClipEdit, ClipId, Command, Created, Invalid, Project, SceneId,
    SessionCellContent, TrackId,
};
use std::{collections::BTreeSet, sync::Arc};

fn capture_audio(project: &mut Project, id: ClipId) -> Result<Arc<AudioClipEdit>, Invalid> {
    let audio = project.clip_mut(id)?;
    let edit = audio
        .edit
        .clone()
        .unwrap_or_else(|| Arc::new(AudioClipEdit::capture(audio)));
    if matches!(edit.domain.clock, crate::AudioDomainClock::Frames(length)
        if length > crate::MAX_AUDIO_DOMAIN_FRAMES)
    {
        return Err(Invalid(
            "linked audio exceeds the supported frame event extent",
        ));
    }
    let content = Content::Audio {
        asset: audio.asset,
        content: Arc::clone(&edit.domain.content),
    };
    audio.edit = Some(Arc::clone(&edit));
    register_source(project, id, content)?;
    Ok(edit)
}

pub(crate) fn prepare_link(
    project: &mut Project,
    member: &mut crate::ClipGroupPreview,
) -> Result<(), Invalid> {
    let original = member.id();
    if project.clip_alias(original).is_some() {
        return Ok(());
    }
    match &mut member.content {
        crate::ClipGroupContent::Midi(clip) => {
            register_source(
                project,
                original,
                Content::Midi(Arc::clone(&clip.source.content)),
            )?;
        }
        crate::ClipGroupContent::Audio(clip) => {
            let edit = capture_audio(project, original)?;
            // First admission of plain audio installs an editable source.
            if clip.edit.is_none() {
                clip.edit = Some(edit);
            }
        }
    }
    Ok(())
}

pub(crate) fn alias_midi_source(
    project: &mut Project,
    original: &crate::MidiClip,
) -> Result<ClipId, Invalid> {
    let source = match project.clip_alias(original.id()) {
        Some(source) => source,
        None => register_source(
            project,
            original.id(),
            Content::Midi(Arc::clone(&original.source.content)),
        )?,
    };
    let id = ClipId(project.allocate_id()?);
    Arc::make_mut(&mut project.aliases)
        .members
        .insert(id, source);
    Ok(id)
}

fn register_source(
    project: &mut Project,
    clip: ClipId,
    content: Content,
) -> Result<AliasSourceId, Invalid> {
    let id = AliasSourceId(project.allocate_id()?);
    let aliases = Arc::make_mut(&mut project.aliases);
    aliases.sources.insert(id, content);
    aliases.members.insert(clip, id);
    Ok(id)
}

pub(crate) fn prune(project: &mut Project) {
    if project.aliases.members.is_empty() {
        if !project.aliases.sources.is_empty() {
            project.aliases = Arc::default();
        }
        return;
    }
    // Only registered members can become stale. Unlinked placements
    // need no scratch entry, even when a song contains thousands.
    let mut missing: BTreeSet<_> = project.aliases.members.keys().copied().collect();
    for (id, _) in crate::clip_alias::placements(project) {
        missing.remove(&id);
        if missing.is_empty() {
            break;
        }
    }
    if !missing.is_empty() {
        let members = &mut Arc::make_mut(&mut project.aliases).members;
        for id in missing {
            members.remove(&id);
        }
    }
    prune_sources(project);
}

/// Called after membership has been reconciled. A single referenced source
/// cannot have an orphaned peer, regardless of the placement count.
pub(crate) fn prune_sources(project: &mut Project) {
    if project.aliases.sources.len() == 1
        && project
            .aliases
            .members
            .values()
            .next()
            .is_some_and(|id| project.aliases.sources.contains_key(id))
    {
        return;
    }
    let used: BTreeSet<_> = project.aliases.members.values().copied().collect();
    if project
        .aliases
        .sources
        .keys()
        .any(|source| !used.contains(source))
    {
        Arc::make_mut(&mut project.aliases)
            .sources
            .retain(|id, _| used.contains(id));
    }
}
/// Count the actual replacement payloads, including edits that staging
/// detached because their content no longer matches the old shared source.
fn detached_note_count(project: &Project, selected: &BTreeSet<ClipId>) -> Result<usize, Invalid> {
    let arrangement = project
        .tracks
        .iter()
        .flat_map(|track| track.midi_clips())
        .map(|clip| (clip.id(), clip.notes().len()));
    let session = project
        .session
        .cells
        .iter()
        .filter_map(|cell| match &cell.content {
            SessionCellContent::Midi(clip) => Some((clip.id, clip.source.notes.len())),
            _ => None,
        });
    let mut budget = crate::midi::NoteBudget::new(project);
    let mut detached = 0;
    for (id, count) in arrangement.chain(session) {
        let charged = if selected.contains(&id) && project.clip_alias(id).is_some() {
            detached += count;
            budget.add(count)
        } else {
            budget.retain(id, count)
        };
        charged.map_err(|_| Invalid("make unique exceeds midi note limit"))?;
    }
    Ok(detached)
}

pub(crate) fn unique(project: &mut Project, clips: Vec<ClipId>) -> Result<Created, Invalid> {
    if clips.is_empty() || clips.len() > crate::MAX_CLIPS {
        return Err(Invalid("invalid make unique selection"));
    }
    let selected: BTreeSet<_> = clips.iter().copied().collect();
    if selected.len() != clips.len() {
        return Err(Invalid("invalid make unique selection"));
    }
    let count = detached_note_count(project, &selected)?;
    // Prepare every independent payload before reserving IDs. The live
    // traversal is in song order; identity assignment stays in caller order.
    let mut copies = std::collections::BTreeMap::new();
    let mut found = 0;
    for (id, placement) in super::clip_alias::placements(project) {
        if !selected.contains(&id) {
            continue;
        }
        found += 1;
        if project.clip_alias(id).is_some()
            && let super::clip_alias::Placement::Midi { source, .. } = placement
        {
            copies.insert(id, source.private_copy()?.content);
        }
    }
    if found != selected.len() {
        return Err(Invalid("selected clip no longer exists"));
    }
    let mut next = if count == 0 {
        project.next_id
    } else {
        project.allocate_id_range(count)?.0
    };
    for id in clips {
        if let Some(content) = copies.get_mut(&id) {
            for note in &mut Arc::make_mut(content).notes {
                note.id = crate::NoteId(next);
                next += 1;
            }
        }
        if project.aliases.members.contains_key(&id) {
            Arc::make_mut(&mut project.aliases).members.remove(&id);
        }
    }
    debug_assert_eq!(next, project.next_id);
    if !copies.is_empty() {
        for row in &mut project.tracks {
            for index in 0..row.midi_clips().len() {
                if let Some(content) = copies.remove(&row.midi_clips()[index].id()) {
                    Arc::make_mut(&mut row.content.midi_clips[index].source).content = content;
                }
            }
        }
        if !copies.is_empty() {
            for cell in &mut project.session.cells {
                if let SessionCellContent::Midi(clip) = &mut cell.content
                    && let Some(content) = copies.remove(&clip.id)
                {
                    Arc::make_mut(&mut clip.source).content = content;
                }
            }
        }
        debug_assert!(copies.is_empty());
    }
    prune_sources(project);
    Ok(Created::None)
}
pub(crate) fn duplicate_console(
    project: &mut Project,
    track: TrackId,
    scene: SceneId,
    alias: bool,
) -> Result<Created, Invalid> {
    match project.session_cell(track, scene) {
        Some(SessionCellContent::Stop) => return Err(Invalid("cannot duplicate a stop cell")),
        Some(_) => {}
        None => return Err(Invalid("console cell is empty")),
    }
    let index = project
        .session
        .scenes
        .iter()
        .position(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    let later = &project.session.scenes[index + 1..];
    let destination = if later.is_empty() {
        None
    } else {
        // Scene order is editable. Scan this track's occupied slots once, then
        // choose the first vacancy in display order, including past stop cells.
        let occupied: BTreeSet<_> = project
            .session
            .cells
            .iter()
            .filter(|cell| cell.track == track)
            .map(|cell| cell.scene)
            .collect();
        later
            .iter()
            .find(|scene| !occupied.contains(&scene.id))
            .map(|scene| scene.id)
    };
    let destination = match destination {
        Some(scene) => scene,
        None => match project.apply(Command::from(crate::ClipCommand::AddScene {
            name: "scene".into(),
        }))? {
            Created::Scene(scene) => scene,
            _ => return Err(Invalid("scene creation returned no scene")),
        },
    };
    copy_console_clip(project, track, scene, destination, alias)
}
/// Copy one Console clip to a known empty cell of the same track.
pub(crate) fn copy_console_clip(
    project: &mut Project,
    track: TrackId,
    scene: SceneId,
    destination: SceneId,
    alias: bool,
) -> Result<Created, Invalid> {
    let original = project
        .session_cell(track, scene)
        .cloned()
        .ok_or(Invalid("console cell is empty"))?;
    let clip = match &original {
        SessionCellContent::Audio(clip) => clip.id(),
        SessionCellContent::Midi(clip) => clip.id,
        SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
    };
    if !alias {
        return project.apply(match original {
            SessionCellContent::Midi(_) => {
                Command::from(crate::ClipCommand::DuplicateSessionMidiCell {
                    track,
                    from_scene: scene,
                    to_scene: destination,
                })
            }
            SessionCellContent::Audio(_) => {
                Command::from(crate::ClipCommand::DuplicateSessionAudioCell {
                    track,
                    from_scene: scene,
                    to_scene: destination,
                })
            }
            SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
        });
    }
    if crate::midi::clip_count(project) >= crate::MAX_CLIPS
        || project.session.cells.len() >= crate::MAX_SESSION_CELLS
    {
        return Err(Invalid("console clip limit reached"));
    }
    project
        .session
        .cells
        .try_reserve(1)
        .map_err(|_| Invalid("could not reserve alias cell"))?;
    let source = match project.clip_alias(clip) {
        Some(source) => source,
        None => {
            let content = match &original {
                SessionCellContent::Midi(midi) => Content::Midi(Arc::clone(&midi.source.content)),
                SessionCellContent::Audio(audio) => Content::ConsoleAudio(audio.asset()),
                SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
            };
            register_source(project, clip, content)?
        }
    };
    let id = ClipId(project.allocate_id()?);
    let content = match original {
        SessionCellContent::Midi(mut clip) => {
            clip.id = id;
            SessionCellContent::Midi(clip)
        }
        SessionCellContent::Audio(mut clip) => {
            clip.body_mut().id = id;
            SessionCellContent::Audio(clip)
        }
        SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
    };
    project.session.cells.push(crate::SessionCell {
        track,
        scene: destination,
        content,
    });
    Arc::make_mut(&mut project.aliases)
        .members
        .insert(id, source);
    Ok(Created::SessionClip(id))
}
pub(crate) fn apply_settings(project: &mut Project, picked: ClipId) -> Result<Created, Invalid> {
    let group = project
        .clip_alias(picked)
        .ok_or(Invalid("clip is not an alias"))?;
    let mut members: BTreeSet<_> = project
        .aliases
        .members
        .iter()
        .filter_map(|(clip, source)| (*source == group && *clip != picked).then_some(*clip))
        .collect();
    if let Some(original) = project.clip(picked).cloned() {
        for track in &mut project.tracks {
            for index in 0..track.clips().len() {
                if members.remove(&track.clips()[index].id) {
                    let target = &mut track.content.audio_clips[index];
                    let mut replacement = original.clone();
                    replacement.id = target.id;
                    crate::audio_edit::move_clip(
                        &mut replacement,
                        target.start,
                        &project.tempo_map,
                    )?;
                    *target = replacement;
                }
            }
        }
    } else if let Some(original) = project.midi_clip(picked).cloned() {
        for track in &mut project.tracks {
            for index in 0..track.midi_clips().len() {
                if members.remove(&track.midi_clips()[index].id) {
                    let target = &mut track.content.midi_clips[index];
                    *target = crate::MidiClip {
                        id: target.id,
                        start: target.start,
                        ..original.clone()
                    };
                }
            }
        }
        if !members.is_empty() {
            for cell in &mut project.session.cells {
                if let SessionCellContent::Midi(target) = &mut cell.content
                    && members.remove(&target.id)
                {
                    target.source = Arc::clone(&original.source);
                    target.active = original.active;
                    target.name.clone_from(&original.name);
                    target.flavor = original.flavor;
                    target.volume = original.volume.clone();
                    target.playback_offset = original.playback_offset;
                }
            }
        }
    } else {
        let original = project
            .session
            .cells
            .iter()
            .find_map(|cell| match &cell.content {
                SessionCellContent::Midi(clip) if clip.id == picked => {
                    Some(SessionCellContent::Midi(clip.clone()))
                }
                SessionCellContent::Audio(clip) if clip.id() == picked => {
                    Some(SessionCellContent::Audio(clip.clone()))
                }
                _ => None,
            })
            .ok_or(Invalid("alias cell missing"))?;
        if let SessionCellContent::Midi(original) = &original {
            for track in &mut project.tracks {
                for index in 0..track.midi_clips().len() {
                    if !members.remove(&track.midi_clips()[index].id) {
                        continue;
                    }
                    let target = &mut track.content.midi_clips[index];
                    target.source = Arc::clone(&original.source);
                    target.active = original.active;
                    target.name.clone_from(&original.name);
                    target.flavor = original.flavor;
                    target.volume = original.volume.clone();
                    target.playback_offset = original.playback_offset;
                }
            }
        }
        if !members.is_empty() {
            for cell in &mut project.session.cells {
                match (&original, &mut cell.content) {
                    (SessionCellContent::Midi(source), SessionCellContent::Midi(target))
                        if members.remove(&target.id) =>
                    {
                        *target = crate::SessionMidiClip {
                            id: target.id,
                            follow: target.follow,
                            ..source.clone()
                        };
                    }
                    (SessionCellContent::Audio(source), SessionCellContent::Audio(target))
                        if members.remove(&target.id()) =>
                    {
                        let id = target.id();
                        target.body = source.body.clone();
                        target.body_mut().id = id;
                        target.complete = source.complete;
                        target.loop_range = source.loop_range;
                    }
                    _ => {}
                }
            }
        }
    }
    if !members.is_empty() {
        return Err(Invalid("alias member missing or incompatible"));
    }
    Ok(Created::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BeatTime, Editor};

    #[test]
    fn alias_duplicate_links_members_and_make_unique_detaches() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(first) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let Created::Clips { first: copy, .. } = editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                vec![first],
            )))
            .unwrap()
        else {
            panic!("copies")
        };
        let shared = editor.project().clip_alias(first);
        assert!(shared.is_some());
        assert_eq!(editor.project().clip_alias(copy), shared);

        editor
            .execute(Command::from(crate::ClipCommand::MakeClipsUnique(vec![
                copy,
            ])))
            .unwrap();
        assert!(editor.project().clip_alias(copy).is_none());
        assert_eq!(editor.project().clip_alias(first), shared);
    }

    #[test]
    fn alias_commands_reject_empty_duplicate_and_missing_clip_ids() {
        let mut project = Project::new(48_000).unwrap();
        assert!(capture_audio(&mut project, ClipId(999)).is_err());
        assert!(unique(&mut project, Vec::new()).is_err());
        assert!(unique(&mut project, vec![ClipId(1), ClipId(1)]).is_err());
    }
}
