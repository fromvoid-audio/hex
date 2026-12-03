use super::*;
use crate::editor::ActiveOverlayKind;
use crate::editor_backend::DegradedDevices;
use gpui::{MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext, point};
use hex_engine::DeviceTypeId;
use hex_project::{Command, Created, Editor, Project};
use hex_ui_model::cpu_meter::CpuSample;
use std::sync::Arc;

fn click_selector(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected debug selector `{selector}`"));
    let position = point(
        bounds.origin.x + bounds.size.width / 2.0,
        bounds.origin.y + bounds.size.height / 2.0,
    );
    visual.simulate_event(MouseDownEvent {
        position,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
}

#[gpui::test]
fn cpu_meter_click_opens_profiler_and_dismiss_paths_close_it(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        Project::new(48_000).expect("project"),
        Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        None
    );

    // 1. Clicking the toolbar CPU meter opens the profiler modal and all core panels.
    click_selector(&mut visual, "editor-cpu-meter");
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        Some(ActiveOverlayKind::CpuProfiler)
    );
    for selector in [
        "cpu-profiler-modal",
        "cpu-profiler-verdict",
        "cpu-profiler-avg",
        "cpu-profiler-peak",
        "cpu-profiler-budget",
        "cpu-profiler-worst",
        "cpu-profiler-sparkline",
        "cpu-profiler-tracks",
        "cpu-profiler-devices",
        "cpu-profiler-reset",
        "cpu-profiler-close",
    ] {
        assert!(
            visual.debug_bounds(selector).is_some(),
            "missing `{selector}` in open profiler modal"
        );
    }

    // 2. Clicking the close button dismisses the modal.
    click_selector(&mut visual, "cpu-profiler-close");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    assert_eq!(
        editor.read_with(&visual, |v, _| v.active_overlay_kind()),
        None
    );

    // 3. Re-opening and pressing Escape dismisses the modal.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());

    // 4. Re-opening and clicking the outer backdrop dismisses the modal.
    click_selector(&mut visual, "editor-cpu-meter");
    let backdrop = visual
        .debug_bounds("cpu-profiler-backdrop")
        .expect("backdrop");
    let modal = visual.debug_bounds("cpu-profiler-modal").expect("modal");
    let outside = point(backdrop.origin.x + px(4.0), backdrop.origin.y + px(4.0));
    assert!(!modal.contains(&outside));
    visual.simulate_event(MouseDownEvent {
        position: outside,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
        first_mouse: false,
    });
    visual.simulate_event(MouseUpEvent {
        position: outside,
        modifiers: Default::default(),
        button: MouseButton::Left,
        click_count: 1,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
}

#[gpui::test]
fn profiler_ranks_tracks_and_devices_surfaces_degraded_vst3_and_navigates_on_click(
    cx: &mut TestAppContext,
) {
    let mut doc = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    let Created::Track(track_one) = doc
        .execute(Command::AddTrack {
            name: "synth".into(),
        })
        .expect("add synth track")
    else {
        panic!("expected Created::Track");
    };
    let Created::Track(track_two) = doc
        .execute(Command::AddTrack {
            name: "drums".into(),
        })
        .expect("add drums track")
    else {
        panic!("expected Created::Track");
    };
    let state = hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility"))
        .expect("utility state");
    let Created::Device(device) = doc
        .execute(Command::InsertDevice {
            track: track_one,
            before: None,
            state,
        })
        .expect("insert utility")
    else {
        panic!("expected Created::Device");
    };

    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, doc.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Open the profiler first so any initial wake tick settles.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_some());

    // Seed CPU history with an over-budget spike, degraded VST3 fault, and
    // ranked per-track + per-device impact samples.
    let now = Instant::now();
    editor.update(&mut visual, |view, cx| {
        let sample = CpuSample {
            elapsed: 4_200,
            budget: 100,
            peak: 12_400,
            frames: 256,
            rate: 48_000,
        };
        let window_peak = || 12_400_u32;
        view.cpu_meter
            .observe_with_window_peak(Some((1, sample, 0)), Some(&window_peak), now);
        view.cpu_meter
            .observe_with_window_peak(Some((1, sample, 1)), Some(&window_peak), now);
        view.device_panel.degraded_plugins = DegradedDevices::with_reasons(
            vec![device.value()],
            vec![(device.value(), "plugin timed out".into())],
        );
        view.cpu_profiler.playing = true;
        // ImpactTracker verifies progress across two consecutive samples.
        for seq in [1_u16, 2_u16] {
            view.cpu_profiler.tracks.observe(
                TrackOwnerKey::Track(track_one.value()),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 1_200,
                },
                now,
                0.1,
            );
            view.cpu_profiler.tracks.observe(
                TrackOwnerKey::Track(track_two.value()),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 3_500,
                },
                now,
                0.1,
            );
            view.cpu_profiler.devices.observe(
                device.value(),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 1_800,
                },
                now,
                0.1,
            );
        }
        cx.notify();
    });
    visual.run_until_parked();

    assert!(visual.debug_bounds("cpu-profiler-track-row-0").is_some());
    assert!(visual.debug_bounds("cpu-profiler-track-row-1").is_some());
    assert!(visual.debug_bounds("cpu-profiler-device-row-0").is_some());
    assert!(editor.read_with(&visual, |v, _| v.cpu_meter.warning()));

    // Clicking the highest-impact track row selects `track_two` (35%) and closes the modal.
    click_selector(&mut visual, "cpu-profiler-track-row-0");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track_two));
        assert!(view.device_panel.active);
    });

    // Re-open, re-seed device impact, and click the device row to navigate to `track_one`.
    click_selector(&mut visual, "editor-cpu-meter");
    editor.update(&mut visual, |view, cx| {
        view.cpu_profiler.playing = true;
        for seq in [1_u16, 2_u16] {
            view.cpu_profiler.devices.observe(
                device.value(),
                ImpactSample {
                    epoch: 1,
                    sequence: seq,
                    hundredths_percent: 2_100,
                },
                now,
                0.1,
            );
        }
        cx.notify();
    });
    visual.run_until_parked();
    click_selector(&mut visual, "cpu-profiler-device-row-0");
    assert!(visual.debug_bounds("cpu-profiler-modal").is_none());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track_one));
        assert!(view.device_panel.active);
    });

    // Re-open and click Reset: clears warning and peak load.
    click_selector(&mut visual, "editor-cpu-meter");
    assert!(editor.read_with(&visual, |v, _| v.cpu_meter.warning()));
    click_selector(&mut visual, "cpu-profiler-reset");
    editor.read_with(&visual, |view, _| {
        assert!(!view.cpu_meter.warning());
        assert_eq!(view.cpu_meter.peak_percent(), 0.0);
    });
}
