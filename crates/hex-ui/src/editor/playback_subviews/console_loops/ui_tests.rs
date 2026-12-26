//! Loop displays against a real audio output and project worker.
use super::*;
use crate::editor::{
    EditorMode,
    device_panel::tests::eq_ui_tests::{graph_layout_tests, held_pointer_tests},
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{TestAppContext, VisualTestContext};
use hex_engine::{LaunchQuantization, SessionPlaybackCommand};
use hex_project::{ClipCommand, Command, MidiCommand};
use hex_session::service::Request;
use std::time::Instant;

#[gpui::test]
fn clips_show_their_own_loops_and_a_queued_launch_until_it_is_cancelled(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, _) = fixture(cx);
    let edit = |visual: &mut VisualTestContext, command: Command| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)));
        });
        pump(&editor, visual);
    };
    let add_track = MidiCommand::AddMidiTrack { name: "two".into() };
    edit(&mut visual, Command::from(add_track));
    for name in ["first", "second"] {
        let name = name.to_string();
        edit(&mut visual, Command::from(ClipCommand::AddScene { name }));
    }
    let (tracks, scenes) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let tracks: Vec<_> = project.tracks().iter().map(|track| track.id()).collect();
        let scenes: Vec<_> = project.scenes().iter().map(|scene| scene.id()).collect();
        (tracks, scenes)
    });
    let mut clips = Vec::new();
    for (track, scene, beats) in [
        (tracks[0], scenes[0], 1),
        (tracks[1], scenes[0], 3),
        (tracks[0], scenes[1], 4),
    ] {
        let create = ClipCommand::CreateSessionMidiClip {
            track,
            scene,
            name: format!("{beats} beats"),
            source_length: BeatTime::from_quarters(beats).unwrap(),
        };
        edit(&mut visual, Command::from(create));
        clips.push(editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            match project.session_cell(track, scene).unwrap() {
                SessionCellContent::Midi(clip) => clip.id(),
                _ => panic!("midi cell"),
            }
        }));
        let length = BeatTime::from_quarters(beats).unwrap();
        let repeat = ClipCommand::SetSessionMidiClipSource {
            clip: *clips.last().unwrap(),
            source_length: length,
            source_start: BeatTime::ZERO,
            loop_start: BeatTime::ZERO,
            loop_end: length,
            looping: true,
        };
        edit(&mut visual, Command::from(repeat));
    }
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    let (mut output, mut backend) =
        held_pointer_tests::attach_actual_output(&editor, cx, &mut visual);
    let shown = |visual: &VisualTestContext, cell: usize| {
        let (track, scene) = [
            (tracks[0], scenes[0]),
            (tracks[1], scenes[0]),
            (tracks[0], scenes[1]),
        ][cell];
        editor.read_with(visual, |view, _| {
            let slot = ConsoleLoopSlot {
                track,
                scene,
                color: 0,
                label_right: 0.0,
            };
            view.performance_position()
                .map(|position| view.console_loop_state(slot, 60.0, position))
                .unwrap_or_default()
        })
    };
    let send = |visual: &mut VisualTestContext, command| {
        editor.update(visual, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            view.queue_session_command(command, revision);
        });
    };
    let mut wait = |visual: &mut VisualTestContext,
                    cx: &mut TestAppContext,
                    what: &str,
                    blocks: usize,
                    done: &dyn Fn(&VisualTestContext) -> bool| {
        let deadline = crate::test_wait::hang_deadline();
        while !done(visual) {
            assert!(Instant::now() < deadline, "{what} never happened");
            // Play on between window refreshes, so whole beats pass quickly.
            for _ in 1..blocks {
                backend.render(&mut [[0.0; 2]; 64]).unwrap();
            }
            held_pointer_tests::pump_output(&editor, cx, &mut output, &mut backend);
            visual.run_until_parked();
        }
    };

    assert_eq!(shown(&visual, 0), ConsoleLoopState::default());
    for clip in &clips[..2] {
        let quantization = LaunchQuantization::Immediate;
        let clip = *clip;
        send(
            &mut visual,
            SessionPlaybackCommand::LaunchClip { clip, quantization },
        );
    }
    wait(&mut visual, cx, "both launches", 1, &|visual| {
        (0..2).all(|cell| shown(visual, cell).bar.is_some())
    });
    editor.update(&mut visual, |view, _| {
        let control = &mut view.audio.as_mut().unwrap().control;
        control.command(hex_engine::PlaybackCommand::Play).unwrap();
    });
    wait(
        &mut visual,
        cx,
        "a repeat of the long loop",
        32,
        &|visual| shown(visual, 1).repeats == 1,
    );
    // Three one-beat passes fit in one three-beat pass, however far the
    // callback has moved past the wrap.
    let (short, long) = (shown(&visual, 0), shown(&visual, 1));
    let beats = |state: ConsoleLoopState, length: f64| {
        (state.repeats as f64 + f64::from(state.bar.unwrap()) / 60.0) * length
    };
    assert!((beats(short, 1.0) - beats(long, 3.0)).abs() < 0.1);
    let bar: &'static str = Box::leak(
        format!(
            "console-loop-bar-{}-{}",
            tracks[0].value(),
            scenes[0].value()
        )
        .into_boxed_str(),
    );
    assert!(visual.debug_bounds(bar).is_some());

    send(
        &mut visual,
        SessionPlaybackCommand::LaunchClip {
            clip: clips[2],
            quantization: LaunchQuantization::FourQuarter,
        },
    );
    wait(&mut visual, cx, "the queued launch", 1, &|visual| {
        shown(visual, 2).launch_in.is_some()
    });
    let queued = shown(&visual, 2);
    assert!((1..=4).contains(&queued.launch_in.unwrap()) && queued.bar.is_none());
    assert!(shown(&visual, 0).bar.is_some(), "the old clip still plays");
    send(
        &mut visual,
        SessionPlaybackCommand::CancelPending {
            track: Some(tracks[0]),
        },
    );
    wait(&mut visual, cx, "the cancel", 1, &|visual| {
        shown(visual, 2) == ConsoleLoopState::default()
    });
    assert!(shown(&visual, 0).bar.is_some(), "the old clip still plays");
    editor.update(&mut visual, |view, _| {
        view.audio.take();
    });
    drop(wait);
    backend.close();
    drop(output);
}
