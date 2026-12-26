//! The loop switch in a console clip's menu.
use super::super::{
    EditorView,
    midi_source_controls::{self, SourceField, SourceValues},
};
use hex_project::{ClipCommand, ClipId, Command, Project, SessionAudioLoop};
use hex_session::service::Request;

/// Whether a console clip repeats, or `None` when `clip` is not in the console.
pub(in crate::editor) fn console_clip_loops(project: &Project, clip: ClipId) -> Option<bool> {
    let midi = project.session_midi_clip(clip);
    midi.map(|clip| clip.source().looping()).or_else(|| {
        let audio = project.session_audio_clip(clip)?;
        Some(audio.loop_range().is_some())
    })
}

fn toggle_command(project: &Project, clip: ClipId) -> Option<Result<Command, &'static str>> {
    if let Some(audio) = project.session_audio_clip(clip) {
        let loop_range = if audio.loop_range().is_some() {
            None
        } else {
            match SessionAudioLoop::new(audio.source_start(), audio.source_end()) {
                Ok(range) => Some(range),
                Err(error) => return Some(Err(error.0)),
            }
        };
        return Some(Ok(Command::from(ClipCommand::SetSessionAudioClipLoop {
            clip,
            loop_range,
        })));
    }
    project.session_midi_clip(clip)?;
    let values = SourceValues::for_clip(project, clip)?;
    midi_source_controls::adjust_clip(
        values,
        false,
        values.loop_end,
        SourceField::Looping,
        1,
        1,
        0,
    )
    .transpose()?
    .map(|changed| midi_source_controls::edit_command(project, clip, changed))
    .transpose()
}

impl EditorView {
    pub(in crate::editor) fn toggle_console_clip_loop(
        &mut self,
        clip: ClipId,
        revision: u64,
        generation: u64,
    ) {
        if !self.session_callback_current(revision, generation) {
            return;
        }
        let command = self
            .state
            .as_ref()
            .and_then(|state| toggle_command(&state.project, clip));
        match command {
            Some(Ok(command)) => {
                self.enqueue(Request::Edit(command));
            }
            Some(Err(error)) => self.error = Some(error.into()),
            None => {}
        }
    }
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;
    use hex_project::{BeatTime, Created, Editor, MidiCommand, SceneId, TrackId};

    fn console() -> (Editor, TrackId, SceneId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let add_track = MidiCommand::AddMidiTrack { name: "one".into() };
        let Created::Track(track) = editor.execute(Command::from(add_track)).unwrap() else {
            panic!("track")
        };
        let add_scene = ClipCommand::AddScene { name: "a".into() };
        let Created::Scene(scene) = editor.execute(Command::from(add_scene)).unwrap() else {
            panic!("scene")
        };
        (editor, track, scene)
    }

    fn switches_both_ways(editor: &mut Editor, clip: ClipId, first: bool) {
        assert_eq!(console_clip_loops(editor.project(), clip), Some(first));
        for expected in [!first, first] {
            let command = toggle_command(editor.project(), clip).unwrap().unwrap();
            editor.execute(command).unwrap();
            assert_eq!(console_clip_loops(editor.project(), clip), Some(expected));
        }
        editor.undo().unwrap();
        assert_eq!(console_clip_loops(editor.project(), clip), Some(!first));
    }

    #[test]
    fn a_new_midi_clip_loops_until_it_is_switched_to_play_once() {
        let (mut editor, track, scene) = console();
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: "phrase".into(),
            source_length: BeatTime::from_quarters(4).unwrap(),
        };
        let Created::SessionClip(clip) = editor.execute(Command::from(create)).unwrap() else {
            panic!("clip")
        };
        switches_both_ways(&mut editor, clip, true);
    }

    #[test]
    fn an_audio_clip_plays_once_until_its_whole_source_is_looped() {
        let (mut editor, track, scene) = console();
        let add_asset = ClipCommand::AddAsset {
            path: "memory/phrase.wav".into(),
            sample_rate: 48_000,
            frames: 1_000,
        };
        let Created::Asset(asset) = editor.execute(Command::from(add_asset)).unwrap() else {
            panic!("asset")
        };
        let create = ClipCommand::CreateSessionAudioClip {
            track,
            scene,
            name: "phrase".into(),
            asset,
            source_start: 100,
            source_end: 900,
        };
        let Created::SessionClip(clip) = editor.execute(Command::from(create)).unwrap() else {
            panic!("clip")
        };
        let command = toggle_command(editor.project(), clip).unwrap().unwrap();
        assert_eq!(
            command,
            Command::from(ClipCommand::SetSessionAudioClipLoop {
                clip,
                loop_range: Some(SessionAudioLoop::new(100, 900).unwrap()),
            })
        );
        switches_both_ways(&mut editor, clip, false);
    }
}
