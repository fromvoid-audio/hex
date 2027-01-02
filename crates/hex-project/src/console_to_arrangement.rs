//! Project Console audio and MIDI cells into finite Arrangement placements.

use crate::{
    AudioClipEdit, AudioDomainClock, AudioViewMode, AudioViewPlacement, BeatTime, Clip, ClipFade,
    ClipGroupContent, ClipGroupPreview, ClipId, Invalid, MidiClip, Project, SceneId,
    SessionAudioClip, SessionCellContent, SessionMidiClip, TrackId,
};
use std::sync::Arc;

/// One source cell and its beat position on an existing or newly inserted lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsolePlacement {
    pub source_track: TrackId,
    pub scene: SceneId,
    pub clip: ClipId,
    /// For insertions use the source column. The edit assigns fresh track IDs.
    pub track: TrackId,
    pub start: BeatTime,
}

impl Project {
    /// A Console edit replaces just its projected lane. Untouched lanes retain
    /// individual source placements, and undo retains the previous timeline.
    pub(crate) fn sync_edited_scene_cells(&mut self, before: &Self) -> Result<(), Invalid> {
        if self.session.ptr_eq(&before.session)
            || !before.scenes().iter().any(|row| row.timeline().is_some())
        {
            return Ok(());
        }
        let mut old = std::collections::BTreeMap::new();
        for row in before
            .scenes()
            .iter()
            .filter(|row| row.timeline().is_some())
        {
            old.insert(row.id(), std::collections::BTreeMap::new());
        }
        for cell in before.session_cells() {
            if let Some(cells) = old.get_mut(&cell.scene()) {
                cells.insert(cell.track(), cell.content());
            }
        }
        let mut changed = Vec::new();
        for cell in self.session_cells() {
            if let Some(cells) = old.get_mut(&cell.scene())
                && cells.remove(&cell.track()) != Some(cell.content())
            {
                changed.push((cell.scene(), cell.track(), cell.content().clone()));
            }
        }
        for (scene, cells) in old {
            for track in cells.into_keys() {
                changed.push((scene, track, SessionCellContent::Stop));
            }
        }
        let edited = !changed.is_empty();
        for (scene, track, cell) in changed {
            let Some(index) = self
                .scenes()
                .iter()
                .position(|row| row.id() == scene && row.timeline().is_some())
            else {
                continue;
            };
            let mut lane = crate::TrackContent::default();
            match cell {
                SessionCellContent::Audio(audio) => {
                    let mut clip = arrangement_audio(&audio, 0, self)?;
                    clip.id = ClipId(self.allocate_id()?);
                    lane.audio_clips.push(clip);
                }
                SessionCellContent::Midi(midi) => {
                    let mut clip = arrangement_midi(&midi, BeatTime::ZERO, self)?;
                    (clip.id, clip.source) = self.copy_midi_source(&clip.source)?;
                    lane.midi_clips.push(clip);
                }
                SessionCellContent::Stop => {}
            }
            if let Some(timeline) = self.session.scenes[index].timeline.as_mut() {
                Arc::make_mut(timeline).replace_lane(track, lane)?;
            }
        }
        if edited
            && (crate::midi::clip_count(self) > crate::MAX_CLIPS
                || crate::midi::note_count(self) > crate::midi_note_capacity())
        {
            return Err(Invalid("edited scene exceeds project limits"));
        }
        Ok(())
    }

    /// Resolve the end of one finite pass of every clip in a Console scene.
    /// Frame windows keep their duration in samples. Musical recordings
    /// and MIDI keep their beat length. The preview allocates no project IDs.
    pub fn console_scene_copy_end(
        &self,
        scene: SceneId,
        start: BeatTime,
    ) -> Result<BeatTime, Invalid> {
        let definition = self
            .scenes()
            .iter()
            .find(|item| item.id() == scene)
            .ok_or(Invalid("console scene no longer exists"))?;
        if let Some(timeline) = definition.timeline() {
            return start
                .raw()
                .checked_add(timeline.length().raw())
                .map(BeatTime::from_raw)
                .ok_or(Invalid("scene exceeds timeline"));
        }
        let tempo = self.tempo_map();
        let start_frame = tempo.beat_to_frame(start)?;
        let mut end = start;
        for cell in self
            .session_cells()
            .iter()
            .filter(|cell| cell.scene() == scene)
        {
            let item_end = match cell.content() {
                SessionCellContent::Audio(audio) => {
                    let clip = arrangement_audio(audio, start_frame, self)?;
                    if let Some(range) = audio.loop_range()
                        && range.period().is_some()
                        && let Some(placement) = clip.audio_edit().and_then(|edit| edit.placement)
                        && let AudioDomainClock::Beats(length) = placement.outer_length
                    {
                        checked_beat_end(start, length.raw())?
                    } else {
                        tempo.frame_to_beat(
                            start_frame
                                .checked_add(clip.duration())
                                .ok_or(Invalid("scene exceeds timeline"))?,
                        )?
                    }
                }
                SessionCellContent::Midi(midi) => {
                    checked_beat_end(start, arrangement_midi_duration(midi)?)?
                }
                SessionCellContent::Stop => continue,
            };
            end = end.max(item_end);
        }
        if end == start {
            end = checked_beat_end(start, BeatTime::from_quarters(16)?.raw())?;
        }
        tempo.beat_to_frame(end)?;
        Ok(end)
    }

    /// Copy the scene's finite concerted launch onto its original tracks.
    /// The caller owns the arrangement marker and the atomic history step.
    pub(crate) fn place_console_scene_clips(
        &mut self,
        scene: SceneId,
        start: BeatTime,
    ) -> Result<(), Invalid> {
        let start_frame = self.tempo_map().beat_to_frame(start)?;
        let mut placements = Vec::new();
        if let Some(timeline) = self
            .scenes()
            .iter()
            .find(|s| s.id() == scene)
            .and_then(|s| s.timeline())
        {
            let end = self.console_scene_copy_end(scene, start)?;
            let end_frame = self.tempo_map().beat_to_frame(end)?;
            for (id, lane) in timeline.lanes() {
                let track = self
                    .track(id)
                    .filter(|t| !t.is_group() && !t.is_frozen())
                    .ok_or(Invalid("console scene track is unavailable"))?;
                if track.clips().iter().any(|c| {
                    c.start() < end_frame && c.start().saturating_add(c.duration()) > start_frame
                }) || track.midi_clips().iter().any(|c| {
                    c.start() < end
                        && c.start().raw().saturating_add(c.length().raw()) > start.raw()
                }) {
                    return Err(Invalid("scene drop would overwrite arrangement clips"));
                }
                placements
                    .try_reserve(lane.audio_clips().len() + lane.midi_clips().len())
                    .map_err(|_| Invalid("could not reserve scene placements"))?;
                for clip in lane.audio_clips() {
                    let at = start_frame
                        .checked_add(clip.start())
                        .ok_or(Invalid("scene start overflow"))?;
                    let copy = clip.moved_to(at, self.tempo_map())?;
                    if copy
                        .start()
                        .checked_add(copy.duration())
                        .is_none_or(|last| last > end_frame)
                    {
                        return Err(Invalid("scene audio exceeds the destination tempo window"));
                    }
                    placements.push(ClipGroupPreview {
                        track: id,
                        content: ClipGroupContent::Audio(copy),
                    });
                }
                for clip in lane.midi_clips() {
                    let mut copy = clip.clone();
                    copy.start = checked_beat_end(start, clip.start().raw())?;
                    placements.push(ClipGroupPreview {
                        track: id,
                        content: ClipGroupContent::Midi(copy),
                    });
                }
            }
        } else {
            // Only legacy scenes use their playback cells as arrangement sources.
            for cell in self
                .session_cells()
                .iter()
                .filter(|cell| cell.scene() == scene)
            {
                let track = self
                    .track(cell.track())
                    .filter(|track| !track.is_group())
                    .ok_or(Invalid("console scene track is unavailable"))?;
                let (content, end_frame) = match cell.content() {
                    SessionCellContent::Audio(audio) => {
                        let clip = arrangement_audio(audio, start_frame, self)?;
                        let end = clip
                            .start()
                            .checked_add(clip.duration())
                            .ok_or(Invalid("scene exceeds timeline"))?;
                        (ClipGroupContent::Audio(clip), end)
                    }
                    SessionCellContent::Midi(midi) => {
                        let clip = arrangement_midi(midi, start, self)?;
                        let end = self
                            .tempo_map()
                            .beat_to_frame(checked_beat_end(start, clip.length().raw())?)?;
                        (ClipGroupContent::Midi(clip), end)
                    }
                    SessionCellContent::Stop => continue,
                };
                if track.clips().iter().any(|clip| {
                    clip.start() < end_frame
                        && clip.start().saturating_add(clip.duration()) > start_frame
                }) {
                    return Err(Invalid("scene drop would overwrite arrangement clips"));
                }
                for clip in track.midi_clips() {
                    let clip_start = self.tempo_map().beat_to_frame(clip.start())?;
                    let clip_end = self
                        .tempo_map()
                        .beat_to_frame(checked_beat_end(clip.start(), clip.length().raw())?)?;
                    if clip_start < end_frame && clip_end > start_frame {
                        return Err(Invalid("scene drop would overwrite arrangement clips"));
                    }
                }
                placements
                    .try_reserve(1)
                    .map_err(|_| Invalid("could not reserve scene clips"))?;
                placements.push(ClipGroupPreview {
                    track: cell.track(),
                    content,
                });
            }
        }
        if !placements.is_empty() {
            crate::clip_group::place_batch(self, placements, &[])?;
            crate::clip_group::validate_replacement(self)?;
        }
        Ok(())
    }

    /// Resolve a current Console clip and a normal destination track. The
    /// projection retains its source identity and allocates no project IDs.
    /// The editor assigns a fresh placement on commit.
    pub fn preview_console_clip_in_arrangement(
        &self,
        source_track: TrackId,
        scene: SceneId,
        clip: ClipId,
        track: TrackId,
        start: BeatTime,
    ) -> Result<ClipGroupPreview, Invalid> {
        if self.track(track).is_none_or(|track| track.is_group()) {
            return Err(Invalid("drop the console clip onto an arrangement track"));
        }
        let content = match self.session_cell(source_track, scene) {
            Some(SessionCellContent::Audio(audio)) if audio.id() == clip => {
                let frame = self.tempo_map().beat_to_frame(start)?;
                ClipGroupContent::Audio(arrangement_audio(audio, frame, self)?)
            }
            Some(SessionCellContent::Midi(midi)) if midi.id() == clip => {
                ClipGroupContent::Midi(arrangement_midi(midi, start, self)?)
            }
            _ => return Err(Invalid("console clip no longer exists in that cell")),
        };
        Ok(ClipGroupPreview { track, content })
    }
}

/// A plain placement of part of a Console clip's file, with the clip's settings.
pub(crate) fn audio_placement(
    audio: &SessionAudioClip,
    start: u64,
    source_offset: u64,
    source_length: u64,
    duration: u64,
) -> Result<Clip, Invalid> {
    Ok(Clip {
        active: audio.active(),
        name: Arc::clone(&audio.body.name),
        flavor: audio.flavor(),
        id: audio.id(),
        asset: audio.asset(),
        start,
        duration,
        source_offset,
        source_length,
        looping: false,
        source_phase: 0,
        fade: ClipFade::neutral(duration)?,
        gain: audio.gain(),
        edit: None,
    })
}

/// Keep a beat-clock root and a separate beat-clock placement. The sample
/// extent comes directly from the take. The destination can change tempo.
/// A pickup gets its own warp segment and is heard once on a full clip copy.
pub(crate) fn recorded_audio(
    audio: &SessionAudioClip,
    start: u64,
    project: &Project,
    range: crate::SessionAudioLoop,
    period: BeatTime,
    excerpt: Option<(BeatTime, BeatTime)>,
) -> Result<Clip, Invalid> {
    let tempo = project.tempo_map();
    let at = crate::grid_beat_at_frame(tempo, start)?;
    let source = if excerpt.is_some() {
        range.start()
    } else {
        audio.source_start().min(range.start())
    };
    let length = range.end() - source;
    let mut clip = audio_placement(audio, start, source, length, length)?;
    let mut edit = AudioClipEdit::capture(&clip);
    edit.anchor(start, tempo)?;
    let pickup = range.start() - source;
    let lead = if pickup == 0 {
        0
    } else {
        let after = start
            .checked_add(pickup)
            .ok_or(Invalid("audio pickup exceeds timeline"))?;
        crate::grid_beat_at_frame(tempo, after)?
            .raw()
            .checked_sub(at.raw())
            .filter(|n| *n > 0)
            .ok_or(Invalid("audio pickup is too short"))?
    };
    let extent = checked_beat_end(BeatTime::from_raw(lead), period.raw())?;
    let domain = Arc::make_mut(&mut edit.domain);
    domain.clock = AudioDomainClock::Beats(extent);
    let mut markers = vec![crate::WarpMarker {
        source_frame: source,
        beat: BeatTime::ZERO,
    }];
    if pickup != 0 {
        markers.push(crate::WarpMarker {
            source_frame: range.start(),
            beat: BeatTime::from_raw(lead),
        });
    }
    markers.push(crate::WarpMarker {
        source_frame: range.end(),
        beat: extent,
    });
    domain.warp = Some(crate::WarpSettings {
        mode: crate::WarpMode::RePitch,
        markers,
    });
    domain.warp_enabled = true;
    edit.timing = crate::AudioClipTiming::Musical(at);
    edit.view_start = lead;
    edit.view_end = extent.raw();
    edit.repeat_lead_in = (lead != 0).then_some(lead);
    let (phase, outer) = if let Some((elapsed, duration)) = excerpt {
        (elapsed.raw() % period.raw(), duration)
    } else {
        let offset = audio.source_start().saturating_sub(range.start());
        let phase = (u128::from(offset) * u128::from(period.raw())
            / u128::from(range.end() - range.start())) as u64;
        (phase, BeatTime::from_raw(extent.raw() - phase))
    };
    edit.placement = Some(AudioViewPlacement {
        mode: AudioViewMode::Repeat,
        outer_length: AudioDomainClock::Beats(outer),
        cycle_phase: phase,
    });
    clip.edit = Some(Arc::new(edit));
    crate::audio_edit::project_clip(&mut clip, tempo)?;
    crate::audio_edit::validate_clip(project, &clip)?;
    Ok(clip)
}

pub(crate) fn arrangement_audio(
    audio: &SessionAudioClip,
    start: u64,
    project: &Project,
) -> Result<Clip, Invalid> {
    if let Some(clip) = audio.placement() {
        return clip.moved_to(start, project.tempo_map());
    }
    if let Some(range) = audio.loop_range()
        && let Some(period) = range.period()
    {
        return recorded_audio(audio, start, project, range, period, None);
    }
    let source_offset = audio.loop_range().map_or(audio.source_start(), |range| {
        range.start().min(audio.source_start())
    });
    let source_length = audio.source_end() - source_offset;
    let mut clip = audio_placement(audio, start, source_offset, source_length, source_length)?;
    if let Some(range) = audio.loop_range() {
        let view_start = range.start() - source_offset;
        let cycle_phase = audio.source_start().saturating_sub(range.start());
        let view_end = range.end() - source_offset;
        let mut edit = AudioClipEdit::capture(&clip);
        edit.view_start = view_start;
        edit.view_end = view_end;
        edit.repeat_lead_in = (view_start != 0).then_some(view_start);
        edit.placement = Some(AudioViewPlacement {
            mode: AudioViewMode::Repeat,
            outer_length: AudioDomainClock::Frames(range.end() - audio.source_start()),
            cycle_phase,
        });
        clip.edit = Some(Arc::new(edit));
        crate::audio_edit::project_clip(&mut clip, project.tempo_map())?;
    }
    crate::audio_edit::validate_clip(project, &clip)?;
    Ok(clip)
}

fn arrangement_midi(
    midi: &SessionMidiClip,
    start: BeatTime,
    project: &Project,
) -> Result<MidiClip, Invalid> {
    let length = arrangement_midi_duration(midi)?;
    project
        .tempo_map()
        .beat_to_frame(checked_beat_end(start, length)?)?;
    Ok(midi_placement(midi, start, BeatTime::from_raw(length)))
}

fn midi_placement(midi: &SessionMidiClip, start: BeatTime, length: BeatTime) -> MidiClip {
    MidiClip {
        content_view: midi.content_view(),
        active: midi.active(),
        playback_offset: midi.playback_offset(),
        name: Arc::clone(&midi.name),
        flavor: midi.flavor(),
        id: midi.id(),
        start,
        length,
        volume: midi.volume().clone(),
        source: Arc::clone(&midi.source),
    }
}

impl SessionMidiClip {
    fn launch_placement(&self, length: BeatTime) -> Result<MidiClip, Invalid> {
        let mut placement = midi_placement(self, BeatTime::ZERO, length);
        if self.source.generator().is_some() {
            Arc::make_mut(&mut placement.source).materialize_generator()?;
        }
        Ok(placement)
    }

    /// Number of gates the launch template needs, before expansion or routing.
    pub fn launch_note_count(&self) -> Result<usize, Invalid> {
        let Some(window) = self.content_view() else {
            return Ok(self.source().playback_notes()?.len());
        };
        let placement = self.launch_placement(BeatTime::from_raw(window.length()?))?;
        Self::directed_launch_count(&placement)
    }

    fn directed_launch_count(placement: &MidiClip) -> Result<usize, Invalid> {
        let count = crate::midi::overwrite_occurrence_count(placement)?;
        if count > crate::midi_note_capacity() {
            return Err(Invalid("directed midi launch exceeds note capacity"));
        }
        Ok(count)
    }

    /// Control-side scheduling input. An ongoing launch has no right edge to
    /// reflect around, so repeat the finite directed read when looping. Keep
    /// the authored notes, hidden material and window intact on the cell.
    pub fn launch_projection(&self) -> Result<std::borrow::Cow<'_, Self>, Invalid> {
        use std::borrow::Cow;
        let Some(window) = self.content_view() else {
            return Ok(Cow::Borrowed(self));
        };
        let length = BeatTime::from_raw(window.length()?);
        let placement = self.launch_placement(length)?;
        let count = Self::directed_launch_count(&placement)?;
        let mut rendered = crate::clip_consolidate::midi_span(vec![&placement], 0, length, count)?;
        let source = Arc::make_mut(&mut rendered.source);
        source.looping = self.source().looping();
        // These are template-local occurrence keys. A note in the original
        // source can sound more than once in one reflected window.
        for (index, note) in source.notes.iter_mut().enumerate() {
            note.id = crate::NoteId(index as u64 + 1);
        }
        Ok(Cow::Owned(Self {
            content_view: None,
            return_length: None,
            playback_offset: BeatTime::ZERO,
            volume: rendered.volume,
            source: rendered.source,
            ..self.clone()
        }))
    }
}

pub(crate) fn arrangement_midi_duration(midi: &SessionMidiClip) -> Result<u64, Invalid> {
    if let Some(length) = midi.return_length() {
        return Ok(length.raw());
    }
    let source = midi.source();
    let pass = source.effective_end().raw() - source.source_start().raw();
    let offset = midi.playback_offset().raw();
    pass.checked_sub(offset)
        .filter(|length| *length > 0)
        .or_else(|| {
            source
                .looping()
                .then(|| source.loop_end().raw() - source.loop_start().raw())
        })
        .ok_or(Invalid("console midi clip has no remaining playback"))
}

fn checked_beat_end(start: BeatTime, length: u64) -> Result<BeatTime, Invalid> {
    start
        .raw()
        .checked_add(length)
        .map(BeatTime::from_raw)
        .ok_or(Invalid("scene exceeds timeline"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Created, Editor, SessionAudioLoop, TrackCommand};

    #[test]
    fn console_scene_copy_keeps_audio_frames_midi_beats_and_source_identity() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let mut add_track = |name: &str| {
            let Created::Track(track) = editor
                .execute(TrackCommand::AddTrack { name: name.into() }.into())
                .unwrap()
            else {
                panic!("track");
            };
            track
        };
        let audio_track = add_track("audio");
        let midi_track = add_track("midi");
        let Created::Scene(scene) = editor
            .execute(
                ClipCommand::AddScene {
                    name: "original".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::Asset(asset) = editor
            .execute(
                ClipCommand::AddAsset {
                    path: "/test/scene.wav".into(),
                    sample_rate: 48_000,
                    frames: 96_000,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("asset");
        };
        let start = BeatTime::from_quarters(8).unwrap();
        for command in [
            crate::Command::from(TrackCommand::SetTempoPoint {
                beat: start,
                tempo: crate::Tempo::new(60_000_000).unwrap(),
            }),
            ClipCommand::CreateSessionAudioClip {
                track: audio_track,
                scene,
                name: "audio".into(),
                asset,
                source_start: 0,
                source_end: 96_000,
            }
            .into(),
            ClipCommand::CreateSessionMidiClip {
                track: midi_track,
                scene,
                name: "midi".into(),
                source_length: BeatTime::ONE,
            }
            .into(),
        ] {
            editor.execute(command).unwrap();
        }
        let source_cells = editor.project().session_cells().to_vec();
        let start_frame = editor.project().tempo_map().beat_to_frame(start).unwrap();
        let command = crate::Command::from(crate::SectionCommand::CopyConsoleSceneToArrangement {
            scene,
            start,
            color: crate::ElementColor::Blue,
        });
        let Created::ArrangementSection(placed) = editor.execute(command.clone()).unwrap() else {
            panic!("arrangement scene");
        };
        let project = editor.project();
        let marker = project.arrangement_section(placed).unwrap();
        assert_eq!(marker.name(), "original");
        assert_eq!(marker.linked_scene(), None);
        assert_eq!(marker.end(), BeatTime::from_quarters(10).unwrap());
        let audio = &project.track(audio_track).unwrap().clips()[0];
        let midi = &project.track(midi_track).unwrap().midi_clips()[0];
        assert_eq!(
            (audio.asset(), audio.start(), audio.duration()),
            (asset, start_frame, 96_000)
        );
        assert_eq!((midi.start(), midi.length()), (start, BeatTime::ONE));
        assert_eq!(project.session_cells(), source_cells);
        let after = project.snapshot();
        assert!(editor.execute(command).is_err());
        assert_eq!(editor.project().snapshot(), after);
        assert!(editor.undo());
        assert!(editor.project().arrangement_section(placed).is_none());
        assert!(
            editor
                .project()
                .track(audio_track)
                .unwrap()
                .clips()
                .is_empty()
        );
        assert!(
            editor
                .project()
                .track(midi_track)
                .unwrap()
                .midi_clips()
                .is_empty()
        );
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }

    #[test]
    fn console_audio_copy_retains_intro_cycle_and_original_media() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(
                TrackCommand::AddTrack {
                    name: "test".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Scene(scene) = editor
            .execute(
                ClipCommand::AddScene {
                    name: "first".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::Asset(asset) = editor
            .execute(
                ClipCommand::AddAsset {
                    path: "/test/console.wav".into(),
                    sample_rate: 48_000,
                    frames: 512,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("asset");
        };
        let Created::SessionClip(source) = editor
            .execute(
                ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "loop".into(),
                    asset,
                    source_start: 64,
                    source_end: 512,
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("console clip");
        };

        for cycle in [None, Some((96, 192)), Some((32, 192))] {
            editor
                .execute(
                    ClipCommand::SetSessionAudioClipLoop {
                        clip: source,
                        loop_range: cycle
                            .map(|(start, end)| SessionAudioLoop::new(start, end).unwrap()),
                    }
                    .into(),
                )
                .unwrap();
            let mut original = editor.project().snapshot();
            let start = BeatTime::from_quarters(2).unwrap();
            let Created::Clip(placed) = editor
                .execute(
                    ClipCommand::CopyConsoleClipToArrangement {
                        source_track: track,
                        scene,
                        clip: source,
                        track,
                        start,
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("arrangement clip");
            };
            let project = editor.project();
            let clip = project.clip(placed).unwrap();
            assert_ne!(source, placed);
            assert_eq!(clip.asset(), asset);
            assert_eq!(clip.name(), "loop");
            assert_eq!(
                clip.start(),
                project.tempo_map().beat_to_frame(start).unwrap()
            );
            assert_eq!(clip.duration(), cycle.map_or(448, |_| 128));
            assert_eq!(clip.repeats(), cycle.is_some());
            if let Some((loop_start, loop_end)) = cycle {
                let edit = clip.audio_edit().unwrap();
                let retained_start = loop_start.min(64);
                assert_eq!(edit.view_start, loop_start - retained_start);
                assert_eq!(edit.view_end, loop_end - retained_start);
                assert_eq!(edit.repeat_lead_in, loop_start.checked_sub(64));
                assert_eq!(
                    edit.placement.unwrap().cycle_phase,
                    64_u64.saturating_sub(loop_start)
                );
            }
            assert!(editor.undo());
            let restored = editor.project().snapshot();
            assert!(restored.next_id > original.next_id);
            original.next_id = restored.next_id;
            assert_eq!(restored, original);
        }
    }
}
