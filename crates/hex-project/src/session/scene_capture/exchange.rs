//! An alternative is an independent console scene, never a playback alias.
//! Transfer ownership without allocating new clip, source or note identities.
use super::{
    Created, Invalid, Project, SceneId, SectionId, SessionCellContent, commands, placements,
};
use crate::{ClipGroupContent, SessionAudioClip, SessionCell, SessionMidiClip};

pub(crate) fn exchange(
    project: &mut Project,
    section: SectionId,
    scene: SceneId,
) -> Result<Created, Invalid> {
    let marker = project
        .arrangement_section(section)
        .ok_or(Invalid("missing section"))?;
    if marker.linked_scene().is_some()
        || project.linked_sections_for_scene(scene).next().is_some()
        || !project
            .scenes()
            .iter()
            .any(|s| s.id() == scene && s.alternative_origin() == Some(section))
    {
        return Err(Invalid(
            "choose an independent alternative for this section",
        ));
    }
    let (start, end) = (marker.start(), marker.end());
    let last = project.tempo_map().beat_to_frame(end)?;
    let mut incoming = Vec::new();
    for cell in project
        .session_cells()
        .iter()
        .filter(|c| c.scene() == scene)
    {
        let track = cell.track();
        if project
            .track(track)
            .is_none_or(|t| t.is_frozen() || t.is_group())
        {
            return Err(Invalid("unfreeze the destination tracks before switching"));
        }
        let id = match cell.content() {
            SessionCellContent::Audio(a) if a.loop_range().is_none() => a.id(),
            SessionCellContent::Midi(m) => m.id(),
            _ => {
                return Err(Invalid(
                    "stop cells and looped console audio cannot switch into an arrangement section",
                ));
            }
        };
        if project.clip_alias(id).is_some() {
            return Err(Invalid("unlink alternative clips before switching"));
        }
        let item = project.preview_console_clip_in_arrangement(track, scene, id, track, start)?;
        let fits = match &item.content {
            ClipGroupContent::Audio(c) => c
                .start()
                .checked_add(c.duration())
                .is_some_and(|x| x <= last),
            ClipGroupContent::Midi(c) => c
                .start()
                .raw()
                .checked_add(c.length().raw())
                .is_some_and(|x| x <= end.raw()),
        };
        if !fits {
            return Err(Invalid("alternative exceeds the section length"));
        }
        incoming.push(item);
    }
    let current = placements(project, start, end, true)?;
    let mut outgoing = Vec::with_capacity(current.len());
    for (track, id, audio) in current {
        let content = if audio {
            let clip = project
                .clip(id)
                .ok_or(Invalid("missing arrangement audio"))?;
            SessionCellContent::Audio(SessionAudioClip {
                id,
                active: clip.active(),
                name: clip.name.clone(),
                flavor: clip.flavor(),
                asset: clip.asset(),
                source_start: clip.source_offset(),
                source_end: commands::console_audio_copy_end(clip)?,
                loop_range: None,
                gain: clip.gain(),
                follow: None,
            })
        } else {
            let clip = project
                .midi_clip(id)
                .ok_or(Invalid("missing arrangement midi"))?;
            let midi = SessionMidiClip {
                id,
                active: clip.active(),
                name: clip.name.clone(),
                flavor: clip.flavor(),
                playback_offset: clip.playback_offset(),
                volume: clip.volume().clone(),
                source: clip.source.clone(),
                follow: None,
            };
            if crate::console_to_arrangement::arrangement_midi_duration(&midi)?
                != clip.length().raw()
            {
                return Err(Invalid("consolidate midi repetitions before switching"));
            }
            SessionCellContent::Midi(midi)
        };
        outgoing.push(SessionCell {
            track,
            scene,
            content,
        });
    }
    let keep = project.session.cells.len() - incoming.len();
    if keep.saturating_add(outgoing.len()) > crate::MAX_SESSION_CELLS {
        return Err(Invalid("session cell limit reached"));
    }
    for cell in &outgoing {
        let content = &mut project.track_mut(cell.track)?.content;
        match &cell.content {
            SessionCellContent::Audio(a) => content.audio_clips.retain(|c| c.id() != a.id()),
            SessionCellContent::Midi(m) => content.midi_clips.retain(|c| c.id() != m.id()),
            SessionCellContent::Stop => return Err(Invalid("invalid arrangement stop")),
        }
    }
    project.session.cells.retain(|cell| cell.scene() != scene);
    project.session.cells.extend(outgoing);
    for item in incoming {
        let content = &mut project.track_mut(item.track)?.content;
        match item.content {
            ClipGroupContent::Audio(clip) => {
                let i = content
                    .audio_clips
                    .partition_point(|c| c.start() < clip.start());
                content.audio_clips.insert(i, clip);
            }
            ClipGroupContent::Midi(clip) => {
                let i = content
                    .midi_clips
                    .partition_point(|c| c.start() < clip.start());
                content.midi_clips.insert(i, clip);
            }
        }
    }
    project.validate_in_place()?;
    Ok(Created::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BeatTime as B, ClipCommand as C, Command, Editor, SectionCommand as S, TrackCommand as T,
    };
    #[test]
    fn swapping_twice_restores_audio_midi_and_independent_changes() {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
        let mut add = |name: &str| {
            let Created::Track(track) = editor
                .execute(T::AddTrack { name: name.into() }.into())
                .unwrap()
            else {
                panic!()
            };
            track
        };
        let audio = add("audio");
        let midi = add("midi");
        let Created::ArrangementSection(section) = editor
            .execute(
                S::AddArrangementSection {
                    name: "verse".into(),
                    start: B::ZERO,
                    end: B::ONE,
                    color: crate::ElementColor::Amber,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!()
        };
        let Created::Asset(asset) = editor
            .execute(
                C::AddAsset {
                    path: "/test/pass.wav".into(),
                    sample_rate: 48000,
                    frames: 96000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!()
        };
        let duration = editor.project().tempo_map().beat_to_frame(B::ONE).unwrap();
        let Created::Clip(id) = editor
            .execute(
                C::PlaceClip {
                    track: audio,
                    asset,
                    start: 0,
                    duration,
                    source_offset: 123,
                    source_length: duration,
                    looping: false,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!()
        };
        editor
            .execute(
                crate::MidiCommand::PlaceMidiClip {
                    track: midi,
                    start: B::ZERO,
                    length: B::ONE,
                }
                .into(),
            )
            .unwrap();
        let Created::Scene(scene) = editor
            .execute(C::CaptureSectionAlternative(section).into())
            .unwrap()
        else {
            panic!()
        };
        let original = editor.project().track(midi).unwrap().midi_clips()[0].id();
        editor
            .execute(
                C::SetClipActive {
                    clip: id,
                    active: false,
                }
                .into(),
            )
            .unwrap();
        let edited = editor.project().clone();
        let swap = || Command::from(C::ExchangeSectionAlternative { section, scene });
        editor.execute(swap()).unwrap();
        let p = editor.project();
        let playing = &p.track(audio).unwrap().clips()[0];
        assert!(playing.active());
        assert_eq!(playing.asset(), asset);
        assert_eq!(playing.source_offset(), 123);
        assert_ne!(playing.id(), id);
        assert!(p.session_midi_clip(original).is_some());
        assert!(!p.session_audio_clip(id).unwrap().active());
        assert_eq!(Project::from_snapshot(p.snapshot()).unwrap(), *p);
        assert!(editor.undo());
        assert_eq!(editor.project(), &edited);
        assert!(editor.redo());
        editor.execute(swap()).unwrap();
        assert_eq!(editor.project(), &edited);
        editor
            .execute(
                C::SetSessionStopCell {
                    track: audio,
                    scene,
                }
                .into(),
            )
            .unwrap();
        let stopped = editor.project().clone();
        assert!(editor.execute(swap()).is_err());
        assert_eq!(editor.project(), &stopped);
        assert!(editor.undo());
        editor
            .execute(S::RemoveArrangementSection(section).into())
            .unwrap();
        let before = editor.project().clone();
        assert!(editor.execute(swap()).is_err());
        assert_eq!(editor.project(), &before);
    }
}
