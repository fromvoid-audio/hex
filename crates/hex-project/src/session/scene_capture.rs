//! Finite Arrangement-to-Console transfers and directly editable single cells.

mod exchange;
use super::{Created, Invalid, SceneId, SessionCellContent, commands};
use crate::{ClipCommand, ClipId, Project, SectionId, TrackId};
pub(super) use exchange::exchange;

/// One edit for all populated lanes. A cell cannot encode a leading gap or
/// multiple placements, so fail the transaction instead of shifting or losing audio.
pub(super) fn copy_range(
    project: &mut Project,
    range: &crate::TimeRange,
    track: TrackId,
    scene: SceneId,
) -> Result<Created, Invalid> {
    use crate::{ClipGroupContent, time_range};
    let clipboard = project.capture_time_range(range)?;
    let rows = time_range::adjacent_rows(project, &clipboard, track, "paste")?;
    let clips = time_range::materialize_rows(project, &clipboard, &rows, range.start())?;
    if clips.is_empty() {
        return Err(Invalid("no clips in the selected time range"));
    }
    let mut populated = std::collections::BTreeSet::new();
    for placement in clips {
        let target = placement.track;
        if !populated.insert(target) {
            return Err(Invalid("console cells require one clip per track"));
        }
        match placement.content {
            ClipGroupContent::Audio(clip) => {
                if clip.start() != range.start() {
                    return Err(Invalid("console cells cannot retain leading silence"));
                }
                let end = commands::console_audio_copy_end(&clip)?;
                commands::insert_arrangement_audio_cell(project, &clip, target, scene, end)?;
            }
            ClipGroupContent::Midi(clip) => {
                if clip.start() != project.tempo_map().frame_to_beat(range.start())? {
                    return Err(Invalid("console cells cannot retain leading silence"));
                }
                commands::insert_arrangement_midi_cell(project, &clip, target, scene, false)?;
            }
        }
    }
    Ok(Created::None)
}

pub(super) fn capture_alternative(
    project: &mut Project,
    section: SectionId,
) -> Result<Created, Invalid> {
    let source = project
        .arrangement_section(section)
        .ok_or(Invalid("missing section"))?;
    if source.linked_scene().is_some() {
        return Err(Invalid("unlink this scene before storing alternatives"));
    }
    let count = project
        .scenes()
        .iter()
        .filter(|scene| scene.alternative_origin() == Some(section))
        .count();
    if count >= 8 {
        return Err(Invalid(
            "eight stored alternatives already exist for this section",
        ));
    }
    let name = format!("{} · alt {}", source.name(), count + 1);
    let name = if crate::edit::name_valid(&name).is_ok() {
        name
    } else {
        format!("alternative {}", count + 1)
    };
    let Created::Scene(id) = copy(project, section, None, false, true)? else {
        return Err(Invalid("could not capture alternative"));
    };
    let scene = project
        .session
        .scenes
        .iter_mut()
        .find(|s| s.id() == id)
        .ok_or(Invalid("missing stored scene"))?;
    scene.alternative_origin = Some(section);
    scene.name = name;
    Ok(Created::Scene(id))
}

fn placements(
    project: &Project,
    start: crate::BeatTime,
    end: crate::BeatTime,
    alternative: bool,
) -> Result<Vec<(TrackId, ClipId, bool)>, Invalid> {
    let tempo = project.tempo_map();
    let start_frame = tempo.beat_to_frame(start)?;
    let end_frame = tempo.beat_to_frame(end)?;
    let mut cells: Vec<(TrackId, ClipId, bool)> = Vec::new();
    for track in project.tracks() {
        let audio = track.clips().iter().filter(|clip| {
            clip.start() < end_frame && clip.start().saturating_add(clip.duration()) > start_frame
        });
        let midi = track.midi_clips().iter().filter(|clip| {
            clip.start() < end
                && clip.start().raw().saturating_add(clip.length().raw()) > start.raw()
        });
        let mut cell = None;
        for clip in audio {
            if cell.is_some() {
                return Err(Invalid(
                    "console scene cannot yet hold multiple clips on one track",
                ));
            }
            if clip.start() != start_frame
                || clip.start().saturating_add(clip.duration()) > end_frame
            {
                return Err(Invalid(
                    "console scene cannot yet retain offset or crossing clips",
                ));
            }
            if alternative && (clip.source_length() != clip.duration() || clip.source_phase() != 0)
            {
                return Err(Invalid(
                    "consolidate trimmed audio before storing alternatives",
                ));
            }
            commands::console_audio_copy_end(clip)?;
            cell = Some((track.id(), clip.id(), true));
        }
        for clip in midi {
            if cell.is_some() {
                return Err(Invalid(
                    "console scene cannot yet hold multiple clips on one track",
                ));
            }
            if clip.start() != start
                || clip.start().raw().saturating_add(clip.length().raw()) > end.raw()
            {
                return Err(Invalid(
                    "console scene cannot yet retain offset or crossing clips",
                ));
            }
            if alternative && clip.content_view().is_some() {
                return Err(Invalid(
                    "consolidate midi windows before storing alternatives",
                ));
            }
            cell = Some((track.id(), clip.id(), false));
        }
        if let Some(cell) = cell {
            if alternative && (track.is_frozen() || project.clip_alias(cell.1).is_some()) {
                return Err(Invalid(
                    "unfreeze tracks and unlink clips before storing alternatives",
                ));
            }
            cells
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve scene cells"))?;
            cells.push(cell);
        }
    }

    Ok(cells)
}

pub(super) fn copy(
    project: &mut Project,
    section: SectionId,
    before: Option<SceneId>,
    alias: bool,
    alternative: bool,
) -> Result<Created, Invalid> {
    if !alias && !alternative {
        return publish_timeline(project, section, before, Vec::new());
    }
    copy_cells(project, section, before, alias, alternative)
}

fn copy_cells(
    project: &mut Project,
    section: SectionId,
    before: Option<SceneId>,
    alias: bool,
    alternative: bool,
) -> Result<Created, Invalid> {
    let source = project
        .arrangement_section(section)
        .ok_or(Invalid("arrangement scene no longer exists"))?;
    if alias && source.linked_scene().is_some() {
        return Err(Invalid(
            "arrangement scene is already linked to a console scene",
        ));
    }
    let (start, end) = (source.start(), source.end());
    let name = source.name().to_owned();
    let cells = placements(project, start, end, alternative)?;
    let Created::Scene(scene) = super::apply(project, ClipCommand::InsertScene { before, name })?
    else {
        return Err(Invalid("scene copy did not create a scene"));
    };
    for (track, clip, audio) in cells {
        if audio {
            commands::copy_arrangement_audio_placement_to_session(project, clip, scene, track)?;
        } else {
            commands::copy_arrangement_midi_to_session(project, clip, scene, Some(track), alias)?;
            let original = project
                .midi_clip(clip)
                .ok_or(Invalid("source clip no longer exists"))?;
            let Some(SessionCellContent::Midi(copy)) = project.session_cell(track, scene) else {
                return Err(Invalid("scene copy did not create a midi cell"));
            };
            if crate::console_to_arrangement::arrangement_midi_duration(copy)?
                != original.length().raw()
            {
                return Err(Invalid(
                    "console scene cannot yet retain this finite midi clip length",
                ));
            }
        }
    }
    if project.console_scene_copy_end(scene, start)? != end {
        return Err(Invalid(
            "console scene cannot yet retain trailing empty time",
        ));
    }
    if alias {
        project
            .arrangement_sections
            .iter_mut()
            .find(|item| item.id() == section)
            .ok_or(Invalid("arrangement scene no longer exists"))?
            .linked_scene = Some(scene);
        project.auto_first_section = crate::AutoFirstSection::Manual;
    }
    Ok(Created::Scene(scene))
}

impl Project {
    /// Only complex scenes with audio require pre-device playback media.
    /// The original timed lanes remain the source for return placements.
    pub fn console_scene_render_target(
        &self,
        section: SectionId,
        before: Option<SceneId>,
    ) -> Result<Option<crate::BounceTarget>, Invalid> {
        let source = self
            .arrangement_section(section)
            .ok_or(Invalid("missing arrangement scene"))?;
        let start = self.tempo_map().beat_to_frame(source.start())?;
        let end = self.tempo_map().beat_to_frame(source.end())?;
        let mut tracks = Vec::new();
        for track in self.tracks() {
            let mut audio = track
                .clips()
                .iter()
                .filter(|c| c.start() < end && c.start().saturating_add(c.duration()) > start);
            let Some(first) = audio.next() else {
                continue;
            };
            if first.start() == start
                && first.duration() <= end - start
                && commands::console_audio_copy_end(first).is_ok()
                && audio.next().is_none()
                && !track.midi_clips().iter().any(|c| {
                    c.start() < source.end()
                        && c.start().raw().saturating_add(c.length().raw()) > source.start().raw()
                })
            {
                continue;
            }
            tracks.push(track.id());
        }
        if tracks.is_empty() {
            return Ok(None);
        }
        Ok(Some(crate::BounceTarget::ConsoleScene {
            section,
            before,
            range: crate::TimeRange::new(tracks, start, end)?,
        }))
    }
}

pub(crate) fn publish_timeline(
    project: &mut Project,
    section: SectionId,
    before: Option<SceneId>,
    files: Vec<crate::BounceFile>,
) -> Result<Created, Invalid> {
    let (mut candidate, scene) = project.with_captured_scene(section, before)?;
    let index = candidate
        .session
        .scenes
        .iter()
        .position(|row| row.id() == scene)
        .ok_or(Invalid("missing scene"))?;
    let timeline = candidate.session.scenes[index]
        .timeline
        .take()
        .ok_or(Invalid("missing scene content"))?;
    let mut rendered = std::collections::BTreeSet::new();
    // Import in the exact order of the prepared media bank, even on reordered tracks.
    for file in files {
        rendered.insert(file.track);
        let Created::SessionClip(id) = candidate.apply(crate::Command::from(
            ClipCommand::ImportPreparedSessionAudioClip {
                track: file.track,
                scene,
                name: candidate.session.scenes[index].name.clone(),
                path: file.path,
                source_sample_rate: candidate.sample_rate(),
                source_frames: file.frames,
                playback_frames: file.frames,
                conversion_version: crate::IDENTITY_CONVERSION,
                source_start: 0,
                source_end: file.frames,
                repeat: crate::SessionAudioRepeat::Once,
            },
        ))?
        else {
            return Err(Invalid("missing scene playback clip"));
        };
        if timeline.lane(file.track).is_some_and(|lane| {
            lane.audio_clips().iter().all(|clip| !clip.active())
                && lane.midi_clips().iter().all(|clip| !clip.active())
        }) {
            candidate.apply(
                ClipCommand::SetClipActive {
                    clip: id,
                    active: false,
                }
                .into(),
            )?;
        }
    }
    for (track, lane) in timeline.lanes() {
        if !lane.audio_clips().is_empty() {
            if !rendered.contains(&track) {
                let [clip] = lane.audio_clips() else {
                    return Err(Invalid("prepare audio before launching this scene"));
                };
                if clip.start() != 0 || !lane.midi_clips().is_empty() {
                    return Err(Invalid("prepare audio before launching this scene"));
                }
                let end = commands::console_audio_copy_end(clip)?;
                commands::insert_arrangement_audio_cell(&mut candidate, clip, track, scene, end)?;
            }
        } else {
            if let [clip] = lane.midi_clips()
                && clip.start() == crate::BeatTime::ZERO
                && clip.length() == timeline.length()
                && clip.source_length() == clip.length()
                && clip.playback_offset() == crate::BeatTime::ZERO
                && clip.content_view().is_none()
                && clip.source_start() == crate::BeatTime::ZERO
                && clip.source().effective_end() == clip.length()
            {
                commands::insert_arrangement_midi_cell(&mut candidate, clip, track, scene, false)?;
                continue;
            }
            let mut clips: Vec<_> = lane.midi_clips().iter().collect();
            clips.sort_by_key(|clip| (clip.start(), clip.id()));
            let count = clips.iter().try_fold(0usize, |sum, clip| {
                sum.checked_add(crate::midi::overwrite_occurrence_count(clip)?)
                    .filter(|n| *n <= crate::midi_note_capacity())
                    .ok_or(Invalid("scene exceeds midi note limit"))
            })?;
            let merged = crate::clip_consolidate::midi_span(clips, 0, timeline.length(), count)?;
            commands::insert_arrangement_midi_cell(&mut candidate, &merged, track, scene, false)?;
        }
    }
    candidate.session.scenes[index].timeline = Some(timeline);
    if crate::midi::clip_count(&candidate) > crate::MAX_CLIPS
        || crate::midi::note_count(&candidate) > crate::midi_note_capacity()
    {
        return Err(Invalid("captured scene exceeds project limits"));
    }
    *project = candidate;
    Ok(Created::Scene(scene))
}

#[cfg(test)]
mod tests {
    use crate::{
        BeatTime, ClipCommand, Command, Created, Editor, ElementColor, MidiCommand, Project,
        SectionCommand, TrackCommand,
    };

    #[test]
    fn range_copy_refuses_an_occupied_second_cell_without_a_partial_copy() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Scene(scene) = editor
            .execute(
                ClipCommand::AddScene {
                    name: "scene".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene")
        };
        let tracks = ["first", "second"].map(|name| {
            let Created::Track(track) = editor
                .execute(TrackCommand::AddTrack { name: name.into() }.into())
                .unwrap()
            else {
                panic!("track")
            };
            editor
                .execute(
                    MidiCommand::PlaceMidiClip {
                        track,
                        start: BeatTime::ZERO,
                        length: BeatTime::from_quarters(4).unwrap(),
                    }
                    .into(),
                )
                .unwrap();
            track
        });
        editor
            .execute(
                ClipCommand::SetSessionStopCell {
                    track: tracks[1],
                    scene,
                }
                .into(),
            )
            .unwrap();
        let before = editor.project().snapshot();
        let copy = ClipCommand::CopyTimeRangeToConsole {
            range: crate::TimeRange::new(tracks.to_vec(), 24_000, 72_000).unwrap(),
            track: tracks[0],
            scene,
        };
        assert!(editor.execute(copy.clone().into()).is_err());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.undo());
        editor.execute(copy.into()).unwrap();
        assert!(
            tracks
                .iter()
                .all(|track| editor.project().session_cell(*track, scene).is_some())
        );
        assert!(editor.undo());
        assert!(
            tracks
                .iter()
                .all(|track| editor.project().session_cell(*track, scene).is_none())
        );
    }

    #[test]
    fn copying_a_scene_with_later_clips_prepares_a_full_length_console_cell() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "test".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ArrangementSection(section) = editor
            .execute(Command::from(SectionCommand::AddArrangementSection {
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(4).unwrap(),
                color: ElementColor::Amber,
                name: "offset clip".into(),
            }))
            .unwrap()
        else {
            panic!("section");
        };
        for start in [BeatTime::ONE, BeatTime::ZERO] {
            editor
                .execute(Command::from(MidiCommand::PlaceMidiClip {
                    track,
                    start,
                    length: BeatTime::ONE,
                }))
                .unwrap();
            let before = editor.project().snapshot();
            let Created::Scene(scene) = editor
                .execute(
                    ClipCommand::CopyArrangementSceneToConsole {
                        section,
                        before: None,
                        alias: false,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!()
            };
            let Some(crate::SessionCellContent::Midi(cell)) =
                editor.project().session_cell(track, scene)
            else {
                panic!("missing playable scene")
            };
            assert_eq!(
                cell.source().source_length(),
                BeatTime::from_quarters(4).unwrap()
            );
            let id = cell.id();
            assert_eq!(editor.project().snapshot().tracks, before.tracks);
            editor
                .execute(
                    MidiCommand::AddMidiNote {
                        clip: id,
                        start: BeatTime::ONE,
                        duration: BeatTime::ONE,
                        pitch: 64,
                        channel: 0,
                        velocity: 100,
                    }
                    .into(),
                )
                .unwrap();
            let lane = editor
                .project()
                .scenes()
                .iter()
                .find(|row| row.id() == scene)
                .unwrap()
                .timeline()
                .unwrap()
                .lane(track)
                .unwrap();
            assert_eq!(lane.midi_clips()[0].notes().len(), 1);
            assert!(
                editor.project().track(track).unwrap().midi_clips()[0]
                    .notes()
                    .is_empty()
            );
            assert!(editor.undo());
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot().session, before.session);
            assert!(editor.undo());
        }
    }
    #[test]
    fn scene_copies_preserve_leading_and_trailing_silence() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "test".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::ArrangementSection(section) = editor
            .execute(Command::from(SectionCommand::AddArrangementSection {
                start: BeatTime::ZERO,
                end: BeatTime::from_quarters(4).unwrap(),
                color: ElementColor::Amber,
                name: "offset clip".into(),
            }))
            .unwrap()
        else {
            panic!("section");
        };
        for start in [BeatTime::ONE, BeatTime::ZERO] {
            editor
                .execute(Command::from(MidiCommand::PlaceMidiClip {
                    track,
                    start,
                    length: BeatTime::ONE,
                }))
                .unwrap();

            let (candidate, scene) = editor.project().with_captured_scene(section, None).unwrap();
            let mut placed = Editor::new(candidate, 8).unwrap();
            let timeline = placed
                .project()
                .scenes()
                .iter()
                .find(|s| s.id() == scene)
                .unwrap()
                .timeline()
                .unwrap();
            assert_eq!(timeline.length(), BeatTime::from_quarters(4).unwrap());
            assert_eq!(timeline.lane(track).unwrap().midi_clips()[0].start(), start);
            let at = BeatTime::from_quarters(8).unwrap();
            placed
                .execute(
                    SectionCommand::CopyConsoleSceneToArrangement {
                        scene,
                        start: at,
                        color: ElementColor::Amber,
                    }
                    .into(),
                )
                .unwrap();
            let clips = placed.project().track(track).unwrap().midi_clips();
            assert_eq!(clips.len(), 2);
            assert_eq!(clips[1].start().raw(), at.raw() + start.raw());
            assert_ne!(clips[0].id(), clips[1].id());
            assert!(placed.undo());
            assert_eq!(placed.project().track(track).unwrap().midi_clips().len(), 1);
            assert!(placed.redo());
            assert!(editor.undo());
        }
    }
}
