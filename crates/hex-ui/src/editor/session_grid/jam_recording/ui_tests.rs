//! The record button against a real audio output and project worker.
use super::*;
use crate::editor::{
    device_panel::tests::eq_ui_tests::{graph_layout_tests, held_pointer_tests},
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_audio::{WorkerPreparedOutput, worker_fixture::HeadlessBackend};
use hex_engine::{LaunchQuantization, PlaybackCommand, SessionPlaybackCommand};
use hex_project::{ClipCommand, ClipId, Command, MidiCommand};
use std::time::Instant;

const BEAT: u64 = 24_000;

struct Jam {
    visual: VisualTestContext,
    editor: gpui::Entity<EditorView>,
    cx: TestAppContext,
    output: WorkerPreparedOutput,
    backend: HeadlessBackend,
    /// The first track has an arrangement clip at its start, the second is empty.
    tracks: [TrackId; 2],
    clips: [ClipId; 2],
}

impl Jam {
    fn new(cx: &mut TestAppContext) -> Self {
        let (mut visual, editor, _environment, _) = fixture(cx);
        let edit = |visual: &mut VisualTestContext, command: Command| {
            editor.update(visual, |view, _| {
                assert!(view.enqueue(Request::Edit(command)))
            });
            pump(&editor, visual);
        };
        edit(
            &mut visual,
            MidiCommand::AddMidiTrack {
                name: "empty".into(),
            }
            .into(),
        );
        edit(
            &mut visual,
            ClipCommand::AddScene {
                name: "scene".into(),
            }
            .into(),
        );
        let project = project(&editor, &visual);
        let scene = project.scenes()[0].id();
        let tracks = [project.tracks()[0].id(), project.tracks()[1].id()];
        for track in tracks {
            let create = ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "riff".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            };
            edit(&mut visual, create.into());
        }
        let project = self::project(&editor, &visual);
        let clips = tracks.map(|track| {
            let cell = project.session_cell(track, scene).unwrap();
            cell.clip_id().unwrap()
        });
        editor.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        let (output, backend) = held_pointer_tests::attach_actual_output(&editor, cx, &mut visual);
        Self {
            visual,
            editor,
            cx: cx.clone(),
            output,
            backend,
            tracks,
            clips,
        }
    }

    fn project(&self) -> Arc<Project> {
        project(&self.editor, &self.visual)
    }

    fn press(&mut self, button: &'static str) {
        self.visual.run_until_parked();
        let bounds = self.visual.debug_bounds(button);
        let at = bounds
            .unwrap_or_else(|| panic!("{button} is not shown"))
            .center();
        let none = Modifiers::default();
        self.visual.simulate_mouse_down(at, MouseButton::Left, none);
        self.visual.simulate_mouse_up(at, MouseButton::Left, none);
        pump(&self.editor, &mut self.visual);
    }

    fn command(&mut self, command: PlaybackCommand) {
        self.editor.update(&mut self.visual, |view, _| {
            let control = &mut view.audio.as_mut().unwrap().control;
            control.command(command).unwrap();
        });
    }

    fn launch(&mut self, clip: ClipId) {
        self.editor.update(&mut self.visual, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            let command = SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Quarter,
            };
            view.queue_session_command(command, revision);
        });
    }

    /// Render until the transport satisfies `done`.
    fn run_until(&mut self, what: &str, done: impl Fn(&TransportObservation) -> bool) {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            held_pointer_tests::pump_output(
                &self.editor,
                &mut self.cx,
                &mut self.output,
                &mut self.backend,
            );
            self.visual.run_until_parked();
            let seen = self.editor.read_with(&self.visual, |view, _| {
                view.audio_status().unwrap().transport_observation()
            });
            if seen.as_ref().is_some_and(&done) {
                return;
            }
            assert!(Instant::now() < deadline, "transport never reached {what}");
        }
    }

    fn status(&self) -> String {
        self.editor.read_with(&self.visual, |view, _| {
            assert_eq!(view.error, None);
            view.status.to_string()
        })
    }

    fn close(mut self) {
        self.editor.update(&mut self.visual, |view, _| {
            view.audio.take();
        });
        self.backend.close();
        drop(self.output);
    }
}

fn project(editor: &gpui::Entity<EditorView>, visual: &VisualTestContext) -> Arc<Project> {
    editor.read_with(visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    })
}

#[gpui::test]
fn a_jam_armed_before_play_lands_where_it_was_heard(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    jam.press("session-jam-record");
    jam.run_until("the armed stop", |seen| !seen.playing);
    jam.command(PlaybackCommand::Play);
    jam.run_until("the first beat", |seen| seen.performance_frame > 100);
    // Launched during beat 0, so it is heard from beat 1.
    jam.launch(jam.clips[1]);
    jam.run_until("beat 2", |seen| seen.performance_frame > 2 * BEAT);
    assert_eq!(jam.project(), before, "nothing is written while recording");
    jam.press("session-jam-record");

    let after = jam.project();
    let [clip] = after.track(jam.tracks[1]).unwrap().midi_clips() else {
        panic!("one recorded clip");
    };
    assert_eq!((clip.name(), clip.start()), ("riff", BeatTime::ONE));
    assert_eq!(clip.playback_offset(), BeatTime::ZERO);
    assert!(clip.length() >= BeatTime::ONE && clip.length() < BeatTime::from_quarters(2).unwrap());
    // The other track played the arrangement and keeps it.
    assert_eq!(
        after.track(jam.tracks[0]).unwrap().midi_clips(),
        before.track(jam.tracks[0]).unwrap().midi_clips()
    );
    assert_eq!(after.session_cells(), before.session_cells());
    jam.editor.update(&mut jam.visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&jam.editor, &mut jam.visual);
    let undone = jam.project();
    assert!(undone.track(jam.tracks[1]).unwrap().midi_clips().is_empty());
    jam.close();
}

#[gpui::test]
fn a_jam_over_arrangement_clips_waits_for_a_choice(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    for (button, written) in [
        ("session-jam-discard", false),
        ("session-jam-replace", true),
    ] {
        jam.press("session-jam-record");
        jam.command(PlaybackCommand::Play);
        jam.launch(jam.clips[0]);
        jam.run_until("beat 1", |seen| {
            seen.playing && seen.performance_frame > BEAT + BEAT / 2
        });
        jam.command(PlaybackCommand::Stop);
        jam.run_until("the stop", |seen| !seen.playing);
        assert_eq!(jam.project(), before);
        assert_eq!(
            jam.status(),
            "jam covers bar 1 · replaces 1 clip · click ✓ to write it or × to discard"
        );
        assert!(jam.visual.debug_bounds("session-jam-record").is_none());
        jam.press(button);
        let clips = jam.project();
        let clips = clips.track(jam.tracks[0]).unwrap().midi_clips();
        assert_eq!(clips.iter().any(|clip| clip.name() == "riff"), written);
        assert!(jam.visual.debug_bounds("session-jam-record").is_some());
    }
    jam.close();
}

#[gpui::test]
fn a_canceled_jam_changes_nothing(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let mut jam = Jam::new(cx);
    let before = jam.project();
    jam.press("session-jam-record");
    jam.command(PlaybackCommand::Play);
    jam.launch(jam.clips[1]);
    jam.run_until("beat 1", |seen| {
        seen.playing && seen.performance_frame > BEAT + BEAT / 2
    });
    jam.press("session-jam-discard");
    assert_eq!(jam.status(), "jam recording discarded");
    jam.command(PlaybackCommand::Stop);
    jam.run_until("the stop", |seen| !seen.playing);
    assert_eq!(jam.project(), before);
    assert!(jam.visual.debug_bounds("session-jam-discard").is_none());
    jam.close();
}
