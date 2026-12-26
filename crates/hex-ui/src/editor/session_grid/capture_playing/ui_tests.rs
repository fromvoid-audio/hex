//! The toolbar button against a real audio output and project worker.
use super::*;
use crate::editor::{
    device_panel::tests::eq_ui_tests::{graph_layout_tests, held_pointer_tests},
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{Modifiers, MouseButton, TestAppContext};
use std::{sync::atomic::Ordering::Acquire, time::Instant};

#[gpui::test]
fn saving_a_scene_copies_the_applied_clips_and_ignores_a_queued_launch(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, _) = fixture(cx);
    let edit = |visual: &mut gpui::VisualTestContext, command: Command| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)));
        });
        pump(&editor, visual);
    };
    // Three tracks: one plays a clip, one is stopped, one stays on the arrangement.
    for name in ["stopped", "arrangement"] {
        let name = name.to_string();
        edit(
            &mut visual,
            Command::from(hex_project::MidiCommand::AddMidiTrack { name }),
        );
    }
    for name in ["first", "second"] {
        let name = name.to_string();
        edit(
            &mut visual,
            Command::from(hex_project::ClipCommand::AddScene { name }),
        );
    }
    let (tracks, scenes) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let tracks: Vec<_> = project.tracks().iter().map(|track| track.id()).collect();
        let scenes: Vec<_> = project.scenes().iter().map(|scene| scene.id()).collect();
        (tracks, scenes)
    });
    assert_eq!((tracks.len(), scenes.len()), (3, 2));
    for scene in &scenes {
        edit(
            &mut visual,
            Command::from(hex_project::ClipCommand::CreateSessionMidiClip {
                track: tracks[0],
                scene: *scene,
                name: format!("clip {}", scene.value()),
                source_length: BeatTime::from_quarters(4).unwrap(),
            }),
        );
    }
    let project = |visual: &gpui::VisualTestContext| {
        editor.read_with(visual, |view, _| {
            view.state.as_ref().unwrap().project.clone()
        })
    };
    let before = project(&visual);
    let clip = |scene| {
        let cells = before.session_cells().iter();
        let mut cells = cells.filter(|cell| cell.scene() == scene);
        cells.next().unwrap().clip_id().unwrap()
    };
    let (playing, queued) = (clip(scenes[1]), clip(scenes[0]));
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    let (mut output, mut backend) =
        held_pointer_tests::attach_actual_output(&editor, cx, &mut visual);

    let press = |visual: &mut gpui::VisualTestContext| {
        let at = visual
            .debug_bounds("session-scene-from-playing")
            .unwrap()
            .center();
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    };
    press(&mut visual);
    editor.update(&mut visual, |view, _| {
        assert_eq!(
            view.error.take().as_deref(),
            Some("launch a console clip before saving a scene")
        );
    });

    let launch = |clip, quantization| SessionPlaybackCommand::LaunchClip { clip, quantization };
    for command in [
        launch(playing, LaunchQuantization::Immediate),
        SessionPlaybackCommand::StopTrack {
            track: tracks[1],
            quantization: LaunchQuantization::Immediate,
        },
        launch(queued, LaunchQuantization::FourQuarter),
    ] {
        let queues = matches!(
            command,
            SessionPlaybackCommand::LaunchClip { quantization, .. }
                if quantization != LaunchQuantization::Immediate
        );
        if queues {
            // A stopped transport applies launches at once.
            editor.update(&mut visual, |view, _| {
                let control = &mut view.audio.as_mut().unwrap().control;
                control.command(hex_engine::PlaybackCommand::Play).unwrap();
            });
            let deadline = crate::test_wait::hang_deadline();
            while editor.read_with(&visual, |view, _| {
                let status = view.audio_status().unwrap();
                status.performance_frame.load(Acquire) == 0
            }) {
                held_pointer_tests::pump_output(&editor, cx, &mut output, &mut backend);
                visual.run_until_parked();
                assert!(Instant::now() < deadline, "playback never started");
            }
        }
        editor.update(&mut visual, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            view.queue_session_command(command, revision);
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            held_pointer_tests::pump_output(&editor, cx, &mut output, &mut backend);
            visual.run_until_parked();
            let applied = editor.read_with(&visual, |view, _| {
                let mut entries: [_; hex_audio::prepared::SESSION_ROUTE_CAPACITY] =
                    std::array::from_fn(|_| SessionRouteEntry::default());
                let read = view.audio_status().unwrap().session_routes(&mut entries);
                let owner = |track: TrackId| {
                    entries
                        .iter()
                        .find(|entry| entry.track_id == track.value())
                        .copied()
                };
                read.is_some()
                    && match command {
                        SessionPlaybackCommand::StopTrack { track, .. } => {
                            owner(track).unwrap().owner == SessionRouteOwner::Silence
                        }
                        _ if queues => owner(tracks[0]).unwrap().pending.is_some(),
                        _ => {
                            owner(tracks[0]).unwrap().owner
                                == SessionRouteOwner::Session {
                                    clip_id: playing.value(),
                                }
                        }
                    }
            });
            if applied {
                break;
            }
            assert!(Instant::now() < deadline, "{command:?} was not applied");
        }
    }
    press(&mut visual);
    pump(&editor, &mut visual);

    let after = project(&visual);
    let scene = after.scenes().last().unwrap().id();
    assert_eq!(after.scenes().len(), 3);
    let SessionCellContent::Midi(copy) = after.session_cell(tracks[0], scene).unwrap() else {
        panic!("copied clip");
    };
    assert_eq!(copy.name(), format!("clip {}", scenes[1].value()));
    assert_ne!(copy.id(), playing);
    assert_eq!(
        after.session_cell(tracks[1], scene),
        Some(&SessionCellContent::Stop)
    );
    assert_eq!(after.session_cell(tracks[2], scene), None);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.session_grid.selected_scene, Some(scene));
        view.audio.take();
    });
    backend.close();
    drop(output);
}
