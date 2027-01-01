use super::workflow_tests::{open, pump};
use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, point, px};

fn begin_drag(
    visual: &mut gpui::VisualTestContext,
    selector: &'static str,
) -> gpui::Point<gpui::Pixels> {
    let source = visual.debug_bounds(selector).expect("sample row").center();
    let normal = Modifiers::default();
    visual.simulate_mouse_down(source, MouseButton::Left, normal);
    visual.simulate_mouse_move(
        point(source.x + px(12.), source.y),
        MouseButton::Left,
        normal,
    );
    visual.run_until_parked();
    source
}

#[gpui::test]
fn browser_sample_becomes_a_selected_event_in_the_zoomed_editor(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    let before = editor.update(&mut visual, |view, cx| {
        view.browser.open = true;
        // No audio output here: pressing the row would otherwise report a failed
        // preview until the worker replies to the drop.
        view.browser.auto_audition = false;
        view.install_test_browser_sample(view.browser.directory.clone());
        view.audio_detail.event.grid = SnapGrid::Quarter;
        view.audio_detail.event.viewport = Some(Viewport {
            start: 12_000,
            length: 48_000,
        });
        cx.notify();
        view.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    begin_drag(&mut visual, "browser-entry-0");
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(lane.left() + lane.size.width * 0.375, lane.center().y);
    let normal = Modifiers::default();
    visual.simulate_mouse_move(at, MouseButton::Left, normal);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.browser.active_audio_drag.is_some());
        assert_eq!(v.state.as_ref().unwrap().project, before);
    });
    let preview = visual
        .debug_bounds("audio-event-sample-drop")
        .expect("event drop preview");
    assert!(
        (preview.left() - (lane.left() + lane.size.width * 0.25)).abs() <= px(1.),
        "{preview:?} {lane:?}"
    );
    assert!((preview.size.width - lane.size.width * 0.1).abs() <= px(1.));
    let wave = visual
        .debug_bounds("audio-event-drop-waveform")
        .expect("preview waveform");
    assert!(wave.size.width > px(1.) && wave.size.height > px(1.));
    visual.simulate_mouse_up(at, MouseButton::Left, normal);
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("audio-event-sample-drop"),
        Some(preview)
    );
    pump(&editor, &mut visual);
    let (id, after) = editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let events = project.clip(clip).unwrap().audio_events();
        assert_eq!(events.events.len(), 3);
        let event = &events.events[1];
        assert_eq!((event.start, event.end), (24_000, 28_800));
        assert_eq!(project.tracks().len(), before.tracks().len());
        assert_eq!(v.audio_detail.event.selected, Some(event.id));
        (event.id, project.clone())
    });
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("audio-event-waveform-{id}").into_boxed_str()
            ))
            .is_some()
    );

    assert!(visual.debug_bounds("audio-event-sample-drop").is_none());
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state.as_ref().unwrap().project.clip(clip),
            before.clip(clip)
        )
    });
    let path = files.root().join("placed.hex");
    for request in [
        Request::Redo,
        Request::SaveNew(path.clone()),
        Request::Open(path),
    ] {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(request)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project, after)
        });
    }
}

#[gpui::test]
fn project_sample_event_uses_the_mouse_up_grid_override_and_reuses_the_asset(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, cx| {
        v.browser.open = true;
        // No audio output here: pressing the row would otherwise report a failed
        // preview until the worker replies to the drop.
        v.browser.auto_audition = false;
        v.browser.section = crate::editor::browser::BrowserSection::ProjectSamples;
        v.audio_detail.event.grid = SnapGrid::Quarter;
        v.audio_detail.event.viewport = Some(Viewport {
            start: 12_000,
            length: 48_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    begin_drag(&mut visual, "browser-project-sample-0");
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(lane.left() + lane.size.width * 0.375, lane.center().y);
    let normal = Modifiers::default();
    let free = Modifiers {
        platform: true,
        ..normal
    };
    for (keys, fraction) in [(free, 0.375), (normal, 0.25)] {
        visual.simulate_mouse_move(at, MouseButton::Left, keys);
        visual.run_until_parked();
        let held = visual.debug_bounds("audio-event-sample-drop").unwrap();
        assert!((held.left() - (lane.left() + lane.size.width * fraction)).abs() <= px(1.));
    }
    visual.simulate_mouse_up(at, MouseButton::Left, free);
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let events = project.clip(clip).unwrap().audio_events();
        let placed = events.events.last().unwrap();
        assert_eq!((placed.start, placed.length()), (30_000, 96_000));
        assert_eq!(v.audio_detail.event.selected, Some(placed.id));
        assert_eq!(project.assets().count(), 1);
    });
}

#[gpui::test]
fn browser_event_preview_retires_on_exit_and_rejects_an_outdated_drag(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, _) = open(cx);
    let before = editor.update(&mut visual, |v, cx| {
        v.browser.open = true;
        v.install_test_browser_sample(v.browser.directory.clone());
        cx.notify();
        v.state.as_ref().unwrap().project.clone()
    });
    visual.run_until_parked();
    let source = begin_drag(&mut visual, "browser-entry-0");
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let normal = Modifiers::default();
    for (at, shown) in [
        (lane.center(), true),
        (source, false),
        (lane.center(), true),
    ] {
        visual.simulate_mouse_move(at, MouseButton::Left, normal);
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("audio-event-sample-drop").is_some(),
            shown
        );
    }
    editor.update(&mut visual, |v, _| {
        v.install_test_browser_sample(v.browser.directory.clone())
    });
    visual.simulate_mouse_up(lane.center(), MouseButton::Left, normal);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(v.browser.active_audio_drag.is_none());
        assert!(v.browser.pending_sample_drop.is_none());
        assert!(v.pending_requests.is_empty());
        assert_eq!(v.worker_requests_pending, 0);
        assert_eq!(v.state.as_ref().unwrap().project, before);
    });
}
