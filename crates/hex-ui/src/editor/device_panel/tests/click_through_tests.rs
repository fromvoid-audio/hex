//! Clicking over the bottom device chain panel must never hit Arrangement
//! tracks, clips, or inline automation lanes whose scrolled `list` layout
//! bounds extend past `arrangement_bounds` underneath the panel.
use super::*;
use crate::editor::EditorMode;
use gpui::{MouseMoveEvent, ScrollDelta, ScrollWheelEvent};
use hex_project::{BeatTime, DeviceAutomationTarget};

struct ClickThroughFixture {
    visual: VisualTestContext,
    editor: gpui::Entity<EditorView>,
    track1: TrackId,
    track1_device: DeviceId,
    track2: TrackId,
    track2_device: DeviceId,
    track2_param: hex_lattice_contract::ParameterId,
}

fn select_only_track(view: &mut EditorView, track: TrackId) {
    let project = view.state.as_ref().expect("state").project.clone();
    view.selected_track = Some(track);
    view.tracks.selection.select(&project, track, false, false);
}

fn open_straddling_arrangement_fixture(cx: &mut TestAppContext) -> ClickThroughFixture {
    cx.update(crate::editor::bind_editor_keys);
    let (service, _state, track1, track1_device, track2_param, _) = actor_utility_fixture();

    // Add one spacer track so the target lower track starts near the bottom of
    // `arrangement_bounds` and, once expanded, extends deep underneath `#device-panel`.
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "spacer".into(),
            },
        )))
        .expect("add spacer track");
    let _ = receive_service_event(&service);

    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "lower track".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        )))
        .expect("add second track");
    let Created::Track(track2) = receive_service_event(&service)
        .created
        .expect("created second track")
    else {
        panic!("expected TrackId for second track");
    };
    service
        .submit(Request::AddNativeDevice {
            track: track2,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(hex_devices::utility::UTILITY_TYPE_ID),
            before: None,
        })
        .expect("add utility on second track");
    let state = receive_service_event(&service).state;
    let track2_device = state.project.track(track2).expect("track2").devices()[0].id();

    // Place a MIDI clip across the start of track 2 so clip hit-tests are also live.
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: track2,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).expect("clip length"),
            },
        )))
        .expect("add midi clip on track 2");
    let state = receive_service_event(&service).state;

    let (handle, editor) = actor_editor_window(cx, service, state, track1);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(960.0), px(640.0)));
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Arrangement;
        view.browser.open = false;
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        select_only_track(view, track1);
        cx.notify();
    });
    visual.run_until_parked();

    // Grow track 2 tall enough via the real Option+wheel resize path so its
    // scrolled row straddles the bottom of `arrangement_bounds` and extends
    // beneath `#device-panel`.
    let track2_bounds = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", track2.value()).into_boxed_str(),
        ))
        .expect("track2 lane bounds");
    let track2_visible_pos = point(track2_bounds.center().x, track2_bounds.top() + px(8.0));
    for _ in 0..6 {
        visual.simulate_event(ScrollWheelEvent {
            position: track2_visible_pos,
            delta: ScrollDelta::Lines(point(0.0, 2.0)),
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        visual.run_until_parked();
    }

    ClickThroughFixture {
        visual,
        editor,
        track1,
        track1_device,
        track2,
        track2_device,
        track2_param,
    }
}

#[gpui::test]
fn clicking_device_panel_never_hits_overflowing_arrangement_track(cx: &mut TestAppContext) {
    let ClickThroughFixture {
        mut visual,
        editor,
        track1,
        track1_device,
        track2,
        ..
    } = open_straddling_arrangement_fixture(cx);

    let device_panel = visual
        .debug_bounds("device-panel")
        .expect("device-panel bounds");
    let card_selector: &'static str =
        Box::leak(format!("effect-device-{}", track1_device.value()).into_boxed_str());
    let device_card = visual
        .debug_bounds(card_selector)
        .expect("utility device card bounds");

    let (arrangement, track2_lane) = editor.read_with(&visual, |view, _| {
        (
            view.timeline_caches
                .arrangement_bounds
                .expect("arrangement bounds"),
            view.timeline_caches.drag_lanes[&track2],
        )
    });
    assert!(
        track2_lane.top < arrangement.top + arrangement.height
            && track2_lane.top + track2_lane.height > f32::from(device_panel.top()) + 16.0,
        "precondition: track 2's unclipped lane ({:?}) must straddle arrangement bottom ({}) and overlap device-panel top ({})",
        track2_lane,
        arrangement.top + arrangement.height,
        f32::from(device_panel.top()),
    );

    // Choose a point inside `#device-panel` that lies directly inside track 2's
    // unclipped `drag_lanes` rectangle.
    let overlap_y = f32::from(device_panel.top()) + 10.0;
    let overlap_x = (track2_lane.left + track2_lane.width * 0.45)
        .max(f32::from(device_card.right()) + 24.0)
        .min(track2_lane.left + track2_lane.width - 12.0);
    let overlap_point = point(px(overlap_x), px(overlap_y));
    assert!(device_panel.contains(&overlap_point));
    assert!(overlap_y >= track2_lane.top && overlap_y < track2_lane.top + track2_lane.height);

    // Arrangement hit-test queries must reject points clipped outside `arrangement_bounds`.
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.visible_lane_at(overlap_x, overlap_y), None);
        assert_eq!(view.hovered_drag_target(overlap_x, overlap_y), None);
        assert_eq!(view.hovered_track_drop_target(overlap_x, overlap_y), None);
    });

    // Left-click, double-click, left-drag, right-click, and middle-drag over `#device-panel`.
    visual.simulate_click(overlap_point, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_mouse_down(overlap_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(overlap_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_down(overlap_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(overlap_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let drag_end = point(px(overlap_x + 48.0), px(overlap_y));
    visual.simulate_mouse_down(overlap_point, MouseButton::Left, Modifiers::default());
    visual.simulate_event(MouseMoveEvent {
        position: drag_end,
        pressed_button: Some(MouseButton::Left),
        ..Default::default()
    });
    visual.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_mouse_down(overlap_point, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(overlap_point, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_mouse_down(overlap_point, MouseButton::Middle, Modifiers::default());
    visual.simulate_event(MouseMoveEvent {
        position: drag_end,
        pressed_button: Some(MouseButton::Middle),
        ..Default::default()
    });
    visual.simulate_mouse_up(drag_end, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.selected_track,
            Some(track1),
            "clicking device panel must not select track 2 underneath"
        );
        assert_eq!(view.selected_clip, None);
        assert!(view.interaction.edit_cursor.is_none());
        assert!(view.interaction.time_selection.is_none());
        assert!(view.interaction.clip_paint_gesture.is_none());
        assert!(view.interaction.context_menu.is_none());
        assert!(view.interaction.arrangement_pan.is_none());
        assert!(view.device_panel.active);
        assert_eq!(
            view.device_panel.owner,
            Some(DevicePanelOwner::Track(track1))
        );
    });

    // Clicking the device card inside the overlapping vertical band must still select the device.
    let card_click = point(device_card.center().x, px(overlap_y));
    assert!(device_card.contains(&card_click));
    visual.simulate_click(card_click, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track1));
        assert!(view.device_panel.is_selected(track1_device));
        assert!(view.interaction.edit_cursor.is_none());
    });

    // Clicking the genuinely visible upper slice of track 2 inside `arrangement_bounds`
    // must still select track 2 and place the edit cursor normally.
    let visible_bottom = arrangement.top + arrangement.height;
    let visible_track2_y = (track2_lane.top + visible_bottom) * 0.5;
    assert!(visible_track2_y > track2_lane.top && visible_track2_y < visible_bottom);
    let visible_track2_point = point(px(overlap_x), px(visible_track2_y));
    visual.simulate_click(visible_track2_point, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track2));
        assert_eq!(
            view.interaction.edit_cursor.and_then(|cursor| cursor.track),
            Some(track2),
        );
    });
}

#[gpui::test]
fn clicking_device_panel_never_hits_overflowing_inline_automation_lanes(cx: &mut TestAppContext) {
    let ClickThroughFixture {
        mut visual,
        editor,
        track1,
        track1_device,
        track2,
        track2_device,
        track2_param,
    } = open_straddling_arrangement_fixture(cx);

    // 1. Test overflowing inline gain automation lane (`gain_lane/paint_plot.rs`).
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = true;
        view.tracks.gain_lane.track = Some(track2);
        select_only_track(view, track1);
        cx.notify();
    });
    visual.run_until_parked();

    let device_panel = visual
        .debug_bounds("device-panel")
        .expect("device-panel bounds");
    let card_selector: &'static str =
        Box::leak(format!("effect-device-{}", track1_device.value()).into_boxed_str());
    let device_card = visual
        .debug_bounds(card_selector)
        .expect("utility device card bounds");
    let gain_selector: &'static str =
        Box::leak(format!("arrangement-automation-plot-{}", track2.value()).into_boxed_str());
    let gain_plot = visual
        .debug_bounds(gain_selector)
        .expect("inline gain automation plot bounds");
    assert!(
        f32::from(gain_plot.bottom()) > f32::from(device_panel.top()) + 12.0,
        "precondition: track 2's inline gain plot ({:?}) must extend beneath device-panel ({:?})",
        gain_plot,
        device_panel,
    );

    let empty_chain_x =
        (f32::from(device_card.right()) + 24.0).min(f32::from(gain_plot.right()) - 12.0);
    let gain_overlap = point(px(empty_chain_x), device_panel.top() + px(10.0));
    assert!(device_panel.contains(&gain_overlap));
    assert!(gain_plot.contains(&gain_overlap));

    visual.simulate_mouse_down(gain_overlap, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(gain_overlap, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track1));
        assert!(!view.tracks.gain_lane.pointer_is_active());
        assert!(view.interaction.edit_cursor.is_none());
        assert_eq!(view.worker_requests_pending, 0);
    });

    // 2. Test overflowing inline device automation lane (`device_automation/paint/plot.rs`).
    // Open via the real parameter automation context menu on track 2, then switch back to track 1.
    visual.update(|_, cx| {
        editor.update(cx, |view, cx| {
            select_only_track(view, track2);
            cx.notify();
        });
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            assert!(view.open_parameter_automation_menu(
                point(px(120.0), px(120.0)),
                track2_device,
                DeviceAutomationTarget::Parameter(track2_param),
                window,
                cx,
            ));
            cx.notify();
        });
    });
    visual.run_until_parked();
    let menu_panel = visual
        .debug_bounds("context-menu-panel")
        .expect("automation context menu panel");
    let show_item = point(
        menu_panel.origin.x + px(15.0),
        menu_panel.origin.y + px(14.0),
    );
    visual.simulate_mouse_down(show_item, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(show_item, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        select_only_track(view, track1);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        cx.notify();
    });
    visual.run_until_parked();

    let plot_selector: &'static str = Box::leak(
        format!(
            "automation-plot-{}-{}-true",
            track2_device.value(),
            track2_param.value()
        )
        .into_boxed_str(),
    );
    let plot_bounds = visual
        .debug_bounds(plot_selector)
        .expect("inline device automation plot bounds");
    assert!(
        f32::from(plot_bounds.bottom()) > f32::from(device_panel.top()) + 12.0,
        "precondition: track 2's inline device automation plot ({:?}) must extend beneath device-panel ({:?})",
        plot_bounds,
        device_panel,
    );

    let overlap_point = point(px(empty_chain_x), device_panel.top() + px(10.0));
    assert!(device_panel.contains(&overlap_point));
    assert!(plot_bounds.contains(&overlap_point));

    // Left-click and right-click over `#device-panel` in the overlapping automation
    // region must neither create an automation draft/cursor nor open lane options.
    visual.simulate_mouse_down(overlap_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(overlap_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_mouse_down(overlap_point, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(overlap_point, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track1));
        assert!(!view.tracks.automation_view.devices.pointer_active());
        assert!(view.interaction.context_menu.is_none());
        assert!(view.interaction.edit_cursor.is_none());
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[test]
fn clip_timeline_hit_bounds_clips_vertical_overflow_and_keeps_leading_buffer() {
    let bounds = gpui::Bounds::new(point(px(100.0), px(150.0)), size(px(400.0), px(200.0)));
    let mask = gpui::Bounds::new(point(px(100.0), px(160.0)), size(px(380.0), px(100.0)));
    let clipped = crate::editor::arrangement::clip_timeline_hit_bounds(bounds, mask);

    assert_eq!(f32::from(clipped.left()), 100.0);
    assert_eq!(f32::from(clipped.top()), 160.0);
    assert_eq!(f32::from(clipped.right()), 480.0);
    assert_eq!(f32::from(clipped.bottom()), 260.0);

    // Leading buffer to the left of `bounds.left()` stays interactive for visible rows.
    assert!(
        crate::editor::arrangement::bounds_or_leading_buffer_contains(
            clipped,
            point(
                px(100.0 - crate::editor::arrangement::LEADING_BUFFER_WIDTH * 0.5),
                px(200.0),
            ),
        )
    );
    // Anything clipped below the viewport mask (e.g. over `#device-panel`) is rejected.
    assert!(
        !crate::editor::arrangement::bounds_or_leading_buffer_contains(
            clipped,
            point(px(200.0), px(261.0)),
        )
    );
    // Anything clipped above the viewport mask is also rejected.
    assert!(
        !crate::editor::arrangement::bounds_or_leading_buffer_contains(
            clipped,
            point(px(200.0), px(155.0)),
        )
    );

    // Completely offscreen bounds collapse to zero height and reject all points.
    let offscreen = gpui::Bounds::new(point(px(100.0), px(300.0)), size(px(400.0), px(80.0)));
    let empty = crate::editor::arrangement::clip_timeline_hit_bounds(offscreen, mask);
    assert_eq!(f32::from(empty.size.height), 0.0);
    assert!(
        !crate::editor::arrangement::bounds_or_leading_buffer_contains(
            empty,
            point(px(200.0), px(310.0)),
        )
    );
}
