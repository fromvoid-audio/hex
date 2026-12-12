//! Project Console audio and MIDI cells into finite Arrangement placements.

use crate::{
    AudioClipEdit, AudioDomainClock, AudioViewMode, AudioViewPlacement, BeatTime, Clip, ClipFade,
    ClipGroupContent, ClipGroupPreview, ClipId, Invalid, MidiClip, Project, SceneId,
    SessionAudioClip, SessionCellContent, SessionMidiClip, TrackId,
};
use std::sync::Arc;

impl Project {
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

fn arrangement_audio(
    audio: &SessionAudioClip,
    start: u64,
    project: &Project,
) -> Result<Clip, Invalid> {
    let source_offset = audio.loop_range().map_or(audio.source_start(), |range| {
        range.start().min(audio.source_start())
    });
    let source_length = audio.source_end() - source_offset;
    let mut clip = Clip {
        active: audio.active(),
        name: Arc::clone(&audio.name),
        flavor: audio.flavor(),
        id: audio.id(),
        asset: audio.asset(),
        start,
        duration: source_length,
        source_offset,
        source_length,
        looping: false,
        source_phase: 0,
        fade: ClipFade::neutral(source_length)?,
        gain: audio.gain(),
        edit: None,
    };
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
    let source = midi.source();
    let pass = source.effective_end().raw() - source.source_start().raw();
    let offset = midi.playback_offset().raw();
    let length = pass
        .checked_sub(offset)
        .filter(|length| *length > 0)
        .or_else(|| {
            source
                .looping()
                .then(|| source.loop_end().raw() - source.loop_start().raw())
        })
        .ok_or(Invalid("console midi clip has no remaining playback"))?;
    let end = start
        .raw()
        .checked_add(length)
        .ok_or(Invalid("clip exceeds timeline"))?;
    project.tempo_map().beat_to_frame(BeatTime::from_raw(end))?;
    Ok(MidiClip {
        content_view: None,
        active: midi.active(),
        playback_offset: midi.playback_offset(),
        name: Arc::clone(&midi.name),
        flavor: midi.flavor(),
        id: midi.id(),
        start,
        length: BeatTime::from_raw(length),
        volume: midi.volume().clone(),
        source: Arc::clone(&midi.source),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClipCommand, Created, Editor, SessionAudioLoop, TrackCommand};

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
