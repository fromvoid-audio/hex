use super::*;
use crate::editor::clip_drag_ui_test::{audio_project, midi_project};
use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, ClipCommand, Editor, MidiCommand, SOURCE_GAIN_UNITY};

#[test]
fn ramp_crosses_split_audio_in_one_undo_and_preserves_surrounding_frames() {
    let (project, track, _, id) = audio_project();
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(
            ClipCommand::SplitClip {
                clip: id,
                frame: 48000,
            }
            .into(),
        )
        .unwrap();
    let before = editor.project().snapshot();
    let path = [
        Sample {
            frame: 24000,
            level: 0.,
        },
        Sample {
            frame: 72000,
            level: 1.,
        },
    ];
    let command = paint::command(editor.project(), track, &path)
        .unwrap()
        .unwrap();
    editor.execute(command.into()).unwrap();
    let clips = editor.project().track(track).unwrap().clips();
    let a = &clips[0].audio_edit().unwrap().domain.source_gain;
    let b = &clips[1].audio_edit().unwrap().domain.source_gain;
    assert_eq!((a[0].frame, a[0].gain_q16), (23999, SOURCE_GAIN_UNITY));
    assert_eq!((a[1].frame, a[1].gain_q16), (24000, 0));
    assert_eq!((b[1].frame, b[1].gain_q16), (48000, SOURCE_GAIN_UNITY));
    assert_eq!((b[2].frame, b[2].gain_q16), (72000, SOURCE_GAIN_UNITY * 2));
    assert_eq!((b[3].frame, b[3].gain_q16), (72001, SOURCE_GAIN_UNITY));
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
}

#[test]
fn midi_roll_uses_note_attacks_and_preserves_unpainted_notes() {
    let (project, track, _, clip) = midi_project();
    let mut editor = Editor::new(project, 8).unwrap();
    for i in 1..4 {
        editor
            .execute(
                MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::from_quarters(i).unwrap(),
                    duration: BeatTime::ONE,
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                }
                .into(),
            )
            .unwrap();
    }
    let before = editor.project().snapshot();
    let frame = |i| {
        editor
            .project()
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(i).unwrap())
            .unwrap()
    };
    let path = [
        Sample {
            frame: frame(2),
            level: 0.,
        },
        Sample {
            frame: frame(4),
            level: 1.,
        },
    ];
    let command = paint::command(editor.project(), track, &path)
        .unwrap()
        .unwrap();
    editor.execute(command.into()).unwrap();
    let notes = editor.project().midi_clip(clip).unwrap().notes();
    assert_eq!(
        notes.iter().map(|n| n.velocity()).collect::<Vec<_>>(),
        [100, 1, 64, 127]
    );
    assert!(editor.undo());
    assert_eq!(editor.project().snapshot(), before);
}

#[gpui::test]
fn keys_preview_cancel_and_release_to_rendered_audio(cx: &mut TestAppContext) {
    use crate::editor::{
        clip_drag_ui_test::upper_rail_owned_fixture,
        clip_gain_ui_tests::{pump, render},
    };
    let (_files, window, editor) = upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let (clip, lane, span, before) = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let track = &state.project.tracks()[0];
        let id = track.clips()[0].id();
        (
            id,
            v.timeline_caches.drag_lanes[&track.id()],
            v.visible_viewport(state.timeline_frames).length,
            render(v, id),
        )
    });
    let pos = |frame: f32, level: f32| {
        point(
            px(lane.left + lane.width * frame / span as f32),
            px(lane.top + lane.height * (1. - level)),
        )
    };
    let down = pos(12000., 0.25);
    let mid = pos(48000., 0.9);
    let up = pos(84000., 0.5);
    for (key, cancel) in [("4", true), ("3", false), ("4", false)] {
        let keystroke = Keystroke::parse(key).unwrap();
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
        });
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(CursorStyle::Crosshair));
        let (down, up) = if key == "3" { (up, down) } else { (down, up) };
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(mid, MouseButton::Left, Modifiers::default());
        visual.simulate_event(KeyUpEvent { keystroke });
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.interaction.gain_brush.drag.is_some());
            assert!(v.interaction.gain_brush.armed.is_none());
            assert_eq!(v.worker_requests_pending, 0);
        });
        if cancel {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let audio = render(v, clip);
            if cancel {
                assert_eq!(audio, before);
                return;
            }
            assert_eq!(audio[5000], before[5000]);
            let ratio = audio[48000][0] / before[48000][0];
            let expected = if key == "3" { 0.75 } else { 1.8 };
            assert!((ratio - expected).abs() < 0.01, "{ratio}");
            assert_eq!(audio[90000], before[90000]);
        });
        if !cancel {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| assert_eq!(render(v, clip), before));
        }
    }
}

#[test]
fn painting_across_a_loop_seam_preserves_the_unpainted_middle() {
    let (project, _, track, original) = audio_project();
    let asset = project.clip(original).unwrap().asset();
    let mut editor = Editor::new(project, 8).unwrap();
    let hex_project::Created::Clip(id) = editor
        .execute(
            ClipCommand::PlaceClip {
                track,
                asset,
                start: 1000,
                duration: 2000,
                source_offset: 8000,
                source_length: 1000,
                looping: true,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("loop placement")
    };
    let path = [
        Sample {
            frame: 1900,
            level: 0.,
        },
        Sample {
            frame: 2100,
            level: 1.,
        },
    ];
    let command = paint::command(editor.project(), track, &path)
        .unwrap()
        .unwrap();
    editor.execute(command.into()).unwrap();
    let points = &editor
        .project()
        .clip(id)
        .unwrap()
        .audio_edit()
        .unwrap()
        .domain
        .source_gain;
    let value = |frame| points.iter().find(|p| p.frame == frame).unwrap().gain_q16;
    assert_eq!(value(8900), 0);
    assert_eq!(value(8000), SOURCE_GAIN_UNITY);
    assert_eq!(value(8100), SOURCE_GAIN_UNITY * 2);
    assert_eq!(value(8101), SOURCE_GAIN_UNITY);
    assert_eq!(value(8899), SOURCE_GAIN_UNITY);
}
