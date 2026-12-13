use super::*;
use crate::editor::{
    clip_view_ui_test::audio_detail_fixture,
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point};
use hex_project::{BeatTime, Editor};

fn press(visual: &mut VisualTestContext, key: &'static str) {
    visual.run_until_parked();
    let at = visual
        .debug_bounds(key)
        .unwrap_or_else(|| panic!("missing {key}"))
        .center();
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn audio_drag_cancel_commit_and_undo_use_source_frames(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _, id) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|w, _| w.activate_window());
    press(&mut visual, "clip-automation-open");
    assert!(visual.debug_bounds("audio-events-waveform").is_none());
    let area = visual.debug_bounds("clip-automation-graph").unwrap();
    let pos = point(area.center().x, area.bottom() - area.size.height * 0.25);
    for cancel in [true, false] {
        visual.simulate_mouse_down(area.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert!(v.audio_detail.automation.as_ref().unwrap().drag.is_some());
            assert!(v.test_probes.last_enqueued_edit.is_none());
        });
        if cancel {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        if cancel {
            editor.read_with(&visual, |v, _| {
                assert!(v.test_probes.last_enqueued_edit.is_none())
            });
        }
    }
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let mut model = Editor::new((**project).clone(), 8).unwrap();
        model
            .execute(v.test_probes.last_enqueued_edit.clone().unwrap())
            .unwrap();
        let domain = Domain::resolve(project, id).unwrap();
        assert_eq!(
            domain.knots(model.project()),
            [Knot::linear(domain.length / 2, 1.)]
        );
        assert!(model.undo());
        assert_eq!(model.project().clip(id), project.clip(id));
    });
}

#[gpui::test]
fn midi_snap_delete_ramps_reset_and_history_edit_the_selected_clip(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, id) = fixture(cx);
    press(&mut visual, "clip-automation-open");
    press(&mut visual, "clip-automation-snap");
    let area = visual.debug_bounds("clip-automation-graph").unwrap();
    visual.simulate_click(
        point(area.left() + area.size.width * 0.26, area.center().y),
        Modifiers::default(),
    );
    pump(&editor, &mut visual);
    let read = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            Domain::resolve(project, id).unwrap().knots(project)
        })
    };
    let beat = BeatTime::ONE.raw();
    assert_eq!(read(&visual), [Knot::linear(beat, 2.)]);
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    assert!(read(&visual).is_empty());
    for (key, a, b) in [
        ("clip-automation-in", 0., 1.),
        ("clip-automation-out", 1., 0.),
    ] {
        press(&mut visual, key);
        pump(&editor, &mut visual);
        assert_eq!(
            read(&visual),
            [Knot::linear(0, a), Knot::linear(beat * 4, b)]
        );
    }
    visual.simulate_keystrokes("right down");
    pump(&editor, &mut visual);
    let lowered = read(&visual);
    assert!((lowered[0].gain - 10_f64.powf(-0.05)).abs() < 1e-8);
    assert_eq!(lowered[1], Knot::linear(beat * 4, 0.));
    press(&mut visual, "clip-automation-reset");
    pump(&editor, &mut visual);
    assert!(read(&visual).is_empty());
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    assert_eq!(read(&visual).len(), 2);
    press(&mut visual, "clip-automation-back");
    assert!(visual.debug_bounds("midi-editor-toolbar").is_some());
}

#[test]
fn moved_points_preserve_seam_and_cannot_cross_neighbours() {
    let mut knots = [
        Knot::linear(0, 0.),
        Knot {
            time: 5,
            before: 0.25,
            gain: 0.5,
        },
        Knot::linear(10, 1.),
    ];
    curve::move_knot(&mut knots, 1, Knot::linear(14, 2.));
    assert_eq!(
        knots[1],
        Knot {
            time: 9,
            before: 0.25,
            gain: 2.
        }
    );
}
