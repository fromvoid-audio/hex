//! Alias commands run only inside the Editor's private preparation candidate.
use super::clip_alias::Content;
use crate::{
    AliasSourceId, AudioClipEdit, ClipId, Command, Created, Invalid, Project, SceneId,
    SessionCellContent, TrackId,
};
use std::{collections::BTreeSet, sync::Arc};

fn source(project: &mut Project, clip: ClipId) -> Result<AliasSourceId, Invalid> {
    if let Some(id) = project.clip_alias(clip) {
        return Ok(id);
    }
    let content = if let Some(midi) = project.midi_source(clip) {
        Content::Midi(Arc::clone(&midi.content))
    } else if let Some(audio) = project.clip(clip).cloned() {
        let edit = audio
            .edit
            .clone()
            .unwrap_or_else(|| Arc::new(AudioClipEdit::capture(&audio)));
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
        project.clip_mut(clip)?.edit = Some(edit);
        content
    } else {
        let audio = project
            .session
            .cells
            .iter()
            .find_map(|cell| match &cell.content {
                SessionCellContent::Audio(audio) if audio.id == clip => Some(audio),
                _ => None,
            })
            .ok_or(Invalid("alias clip no longer exists"))?;
        Content::ConsoleAudio(audio.asset)
    };
    register_source(project, clip, content)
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
            source(project, original)?;
            // First admission of plain audio installs an editable source.
            if clip.edit.is_none() {
                clip.edit = project.clip(original).and_then(|clip| clip.edit.clone());
            }
        }
    }
    Ok(())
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
pub(crate) fn bind_copy(
    project: &mut Project,
    original: ClipId,
    copied: ClipId,
) -> Result<(), Invalid> {
    let id = project
        .clip_alias(original)
        .ok_or(Invalid("alias source was not captured"))?;
    let content = project
        .aliases
        .sources
        .get(&id)
        .cloned()
        .ok_or(Invalid("alias source missing"))?;
    match content {
        Content::Midi(content) => project.midi_source_mut(copied)?.content = content,
        Content::Audio { asset, content } => {
            let clip = project.clip_mut(copied)?;
            if clip.asset != asset {
                return Err(Invalid("alias copied media differs"));
            }
            let edit = clip
                .audio_edit_mut()
                .ok_or(Invalid("alias copied root missing"))?;
            Arc::make_mut(&mut edit.domain).content = content;
        }
        Content::ConsoleAudio(_) => (),
    }
    Arc::make_mut(&mut project.aliases)
        .members
        .insert(copied, id);
    Ok(())
}
pub(crate) fn prune(project: &mut Project) {
    if project.aliases.members.is_empty() {
        if !project.aliases.sources.is_empty() {
            project.aliases = Arc::default();
        }
        return;
    }
    let live: BTreeSet<_> = project
        .tracks
        .iter()
        .flat_map(|track| {
            track
                .clips()
                .iter()
                .map(|clip| clip.id)
                .chain(track.midi_clips().iter().map(|clip| clip.id))
        })
        .chain(
            project
                .session
                .cells
                .iter()
                .filter_map(|cell| match &cell.content {
                    SessionCellContent::Audio(clip) => Some(clip.id),
                    SessionCellContent::Midi(clip) => Some(clip.id),
                    SessionCellContent::Stop => None,
                }),
        )
        .collect();
    if project.aliases.members.keys().any(|id| !live.contains(id)) {
        Arc::make_mut(&mut project.aliases)
            .members
            .retain(|clip, _| live.contains(clip));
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
    let mut shared = BTreeSet::new();
    let mut remaining = crate::MAX_NOTES;
    let mut detached = 0;
    for (id, count) in arrangement.chain(session) {
        let alias = project.clip_alias(id);
        let independent = alias.is_some() && selected.contains(&id);
        if let Some(source) = alias
            && !independent
            && !shared.insert(source)
        {
            continue;
        }
        remaining = remaining
            .checked_sub(count)
            .ok_or(Invalid("make unique exceeds midi note limit"))?;
        if independent {
            detached += count;
        }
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
        for cell in &mut project.session.cells {
            if let SessionCellContent::Midi(clip) = &mut cell.content
                && let Some(content) = copies.remove(&clip.id)
            {
                Arc::make_mut(&mut clip.source).content = content;
            }
        }
        debug_assert!(copies.is_empty());
    }
    prune(project);
    Ok(Created::None)
}
pub(crate) fn duplicate_console(
    project: &mut Project,
    track: TrackId,
    scene: SceneId,
    alias: bool,
) -> Result<Created, Invalid> {
    let original = project
        .session
        .cells
        .iter()
        .find(|cell| cell.track == track && cell.scene == scene)
        .map(|cell| cell.content.clone())
        .ok_or(Invalid("console cell is empty"))?;
    let clip = match &original {
        SessionCellContent::Audio(clip) => clip.id,
        SessionCellContent::Midi(clip) => clip.id,
        SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
    };
    let index = project
        .session
        .scenes
        .iter()
        .position(|item| item.id == scene)
        .ok_or(Invalid("scene no longer exists"))?;
    let destination = project
        .session
        .scenes
        .iter()
        .skip(index + 1)
        .find(|item| project.session_cell(track, item.id).is_none())
        .map(|item| item.id);
    let destination = match destination {
        Some(scene) => scene,
        None => match project.apply(Command::AddScene {
            name: "scene".into(),
        })? {
            Created::Scene(scene) => scene,
            _ => return Err(Invalid("scene creation returned no scene")),
        },
    };
    if !alias {
        return project.apply(match original {
            SessionCellContent::Midi(_) => Command::DuplicateSessionMidiCell {
                track,
                from_scene: scene,
                to_scene: destination,
            },
            SessionCellContent::Audio(_) => Command::DuplicateSessionAudioCell {
                track,
                from_scene: scene,
                to_scene: destination,
            },
            SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
        });
    }
    source(project, clip)?;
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
    let id = ClipId(project.allocate_id()?);
    let content = match original {
        SessionCellContent::Midi(mut clip) => {
            clip.id = id;
            SessionCellContent::Midi(clip)
        }
        SessionCellContent::Audio(mut clip) => {
            clip.id = id;
            SessionCellContent::Audio(clip)
        }
        SessionCellContent::Stop => return Err(Invalid("cannot duplicate a stop cell")),
    };
    project.session.cells.push(crate::SessionCell {
        track,
        scene: destination,
        content,
    });
    bind_copy(project, clip, id)?;
    Ok(Created::SessionClip(id))
}
pub(crate) fn apply_settings(project: &mut Project, picked: ClipId) -> Result<Created, Invalid> {
    let group = project
        .clip_alias(picked)
        .ok_or(Invalid("clip is not an alias"))?;
    let members: Vec<_> = project
        .aliases
        .members
        .iter()
        .filter_map(|(clip, source)| (*source == group && *clip != picked).then_some(*clip))
        .collect();
    if let Some(original) = project.clip(picked).cloned() {
        for id in members {
            let mut replacement = original.clone();
            let target = project
                .clip(id)
                .ok_or(Invalid("alias audio member missing"))?;
            replacement.id = id;
            crate::audio_edit::move_clip(&mut replacement, target.start, project.tempo_map())?;
            *project.clip_mut(id)? = replacement;
        }
    } else if let Some(original) = project.midi_clip(picked).cloned() {
        for id in members {
            if let Some(target) = project.midi_clip(id) {
                let mut replacement = original.clone();
                replacement.id = id;
                replacement.start = target.start;
                *project
                    .midi_clips_mut(id)?
                    .iter_mut()
                    .find(|clip| clip.id == id)
                    .ok_or(Invalid("alias midi member missing"))? = replacement;
            } else {
                let target = project
                    .session
                    .cells
                    .iter_mut()
                    .find_map(|cell| match &mut cell.content {
                        SessionCellContent::Midi(clip) if clip.id == id => Some(clip),
                        _ => None,
                    })
                    .ok_or(Invalid("alias midi cell missing"))?;
                target.source = Arc::clone(&original.source);
                target.active = original.active;
                target.name.clone_from(&original.name);
                target.flavor = original.flavor;
                target.volume = original.volume.clone();
                target.playback_offset = original.playback_offset;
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
                SessionCellContent::Audio(clip) if clip.id == picked => {
                    Some(SessionCellContent::Audio(clip.clone()))
                }
                _ => None,
            })
            .ok_or(Invalid("alias cell missing"))?;
        for id in members {
            if let SessionCellContent::Midi(original) = &original
                && project.midi_clip(id).is_some()
            {
                let target = project
                    .midi_clips_mut(id)?
                    .iter_mut()
                    .find(|clip| clip.id == id)
                    .ok_or(Invalid("alias midi member missing"))?;
                target.source = Arc::clone(&original.source);
                target.active = original.active;
                target.name.clone_from(&original.name);
                target.flavor = original.flavor;
                target.volume = original.volume.clone();
                target.playback_offset = original.playback_offset;
            } else {
                let target = project
                    .session
                    .cells
                    .iter_mut()
                    .find_map(|cell| match &cell.content {
                        SessionCellContent::Midi(clip) if clip.id == id => Some(&mut cell.content),
                        SessionCellContent::Audio(clip) if clip.id == id => Some(&mut cell.content),
                        _ => None,
                    })
                    .ok_or(Invalid("alias cell missing"))?;
                *target = original.clone();
                match target {
                    SessionCellContent::Midi(clip) => clip.id = id,
                    SessionCellContent::Audio(clip) => clip.id = id,
                    SessionCellContent::Stop => {
                        return Err(Invalid("alias settings cannot be a stop cell"));
                    }
                }
            }
        }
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
            .execute(Command::AddTrack { name: "m".into() })
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(first) = editor
            .execute(Command::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            })
            .unwrap()
        else {
            panic!("clip")
        };
        let Created::Clips { first: copy, .. } = editor
            .execute(Command::DuplicateAliasClips(vec![first]))
            .unwrap()
        else {
            panic!("copies")
        };
        let shared = editor.project().clip_alias(first);
        assert!(shared.is_some());
        assert_eq!(editor.project().clip_alias(copy), shared);

        editor
            .execute(Command::MakeClipsUnique(vec![copy]))
            .unwrap();
        assert!(editor.project().clip_alias(copy).is_none());
        assert_eq!(editor.project().clip_alias(first), shared);
    }

    #[test]
    fn alias_commands_reject_empty_duplicate_and_missing_clip_ids() {
        let mut project = Project::new(48_000).unwrap();
        assert!(source(&mut project, ClipId(999)).is_err());
        assert!(unique(&mut project, Vec::new()).is_err());
        assert!(unique(&mut project, vec![ClipId(1), ClipId(1)]).is_err());
    }
}
