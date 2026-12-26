use super::*;
use crate::editor::ActiveOverlayKind;
use crate::editor::ViewState;
use crate::editor::playback_subviews::EditorWindowRoot;
use crate::editor::viewport::Viewport;
use gpui::{
    AnyWindowHandle, AppContext, Empty, Entity, Modifiers, MouseButton, Point, TestAppContext,
    VisualTestContext, size,
};
use hex_project::{BeatTime, Command, Created, Editor as ProjectEditor, Project};
use hex_session::service::{Event as ServiceEvent, Service};
use std::sync::Arc;
use std::time::Instant;

const TIMELINE_FRAMES: u64 = 384_000;

fn view_state(project: Project, revision: u64) -> Arc<ViewState> {
    Arc::new(ViewState {
        canonical_audio_source: None,
        comparison_audio: None,
        project: Arc::new(project),
        waveforms: Default::default(),
        source_overviews: Default::default(),
        audio_clip_waveforms: Default::default(),
        midi_preview: Default::default(),
        gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
        timeline_frames: TIMELINE_FRAMES,
        can_undo: false,
        can_redo: false,
        revision,
        unsaved: false,
        document_path: None,
    })
}

fn completed_edit_event(project: Project, revision: u64) -> ServiceEvent {
    let state = view_state(project, revision.saturating_sub(1));
    crate::editor::arrangement_main_track_ui_test::completed_event(&state)
}

fn mount_hosted_window(
    cx: &mut TestAppContext,
    project: Project,
) -> (AnyWindowHandle, Entity<EditorView>) {
    cx.update(crate::editor::bind_editor_keys);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle: AnyWindowHandle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("test service");
            let root = window.replace_root(cx, |window, cx| {
                let editor = cx.new(|cx| {
                    let mut view =
                        EditorView::new(window, cx, service, Err("focal points ui test".into()));
                    crate::test_wait::discard_initial_event(&view.service);
                    view.viewport = Some(Viewport::fit(TIMELINE_FRAMES));
                    view.state = Some(view_state(project, 1));
                    view
                });
                EditorWindowRoot::new(editor, cx)
            });
            root.read(cx).editor()
        })
        .expect("hosted root window");
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.settings.playback.loading) {
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "playback settings did not load");
    }
    (handle, editor)
}

fn beat_x_in_lane(
    lane: gpui::Bounds<gpui::Pixels>,
    tempo: &hex_project::TempoMap,
    quarters: u64,
) -> gpui::Pixels {
    let frame = tempo
        .beat_to_frame(BeatTime::from_quarters(quarters).unwrap())
        .unwrap();
    let frac = frame as f32 / TIMELINE_FRAMES as f32;
    lane.origin.x + px(f32::from(lane.size.width) * frac)
}

#[gpui::test]
fn quote_tap_toggles_brush_mode_without_flashing_picker_and_escape_exits(cx: &mut TestAppContext) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap();

    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();

    assert!(editor.read_with(&visual, |view, _| !view.is_mark_brush_mode()));
    assert!(visual.debug_bounds("track-marks-brush-pill").is_none());

    // Quick tap `'` -> turns brush mode ON without ever opening the hold picker.
    let quote = gpui::Keystroke::parse("'").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("focal-mark-menu").is_none(),
        "quick press of ' must not flash the brush picker before hold delay"
    );
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: quote.clone(),
    });
    visual.run_until_parked();

    assert!(editor.read_with(&visual, |view, _| view.is_mark_brush_mode()));
    assert!(visual.debug_bounds("track-marks-brush-pill").is_some());
    assert!(editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.is_none()
    }));

    // Quick tap `'` again -> turns brush mode OFF.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: quote.clone(),
    });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| !view.is_mark_brush_mode()));
    assert!(visual.debug_bounds("track-marks-brush-pill").is_none());

    // Hide marks, then tap `'` -> automatically reveals marks and turns brush mode ON.
    editor.update(&mut visual, |view, cx| {
        view.set_track_marks_visible(false, cx);
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| view.interaction.focal_delete.show_marks));
    assert!(editor.read_with(&visual, |view, _| view.is_mark_brush_mode()));

    // Pressing Escape exits brush mode.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| !view.is_mark_brush_mode()));
}

#[gpui::test]
fn hold_quote_opens_brush_picker_without_crud_and_selects_brush_on_release(
    cx: &mut TestAppContext,
) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap();

    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();

    // Hold `'` past HOLD_PICKER_DELAY -> brush picker opens without CRUD controls.
    let quote = gpui::Keystroke::parse("'").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.executor().advance_clock(HOLD_PICKER_DELAY);
    visual.run_until_parked();

    assert!(
        visual.debug_bounds("focal-mark-menu").is_some(),
        "holding ' past delay must open brush picker"
    );
    assert!(visual.debug_bounds("mark-type-row-active-0").is_some());
    assert!(
        visual.debug_bounds("mark-type-add-button").is_none(),
        "hold picker must not show CRUD add button"
    );
    assert!(
        visual.debug_bounds("mark-type-edit-0").is_none(),
        "hold picker must not show CRUD edit button"
    );
    assert!(
        visual.debug_bounds("mark-type-delete-0").is_none(),
        "hold picker must not show CRUD delete button"
    );

    // Arrow down twice (0 -> 1 -> 2 = "motion") and release `'`.
    let down = gpui::Keystroke::parse("down").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: down.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: down,
        is_held: false,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-row-active-2").is_some());

    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: quote.clone(),
    });
    visual.run_until_parked();

    assert!(visual.debug_bounds("focal-mark-menu").is_none());
    assert!(
        editor.read_with(&visual, |view, _| view.is_mark_brush_mode()),
        "selecting a brush by holding ' must leave brush mode active"
    );
    assert_eq!(
        editor.read_with(&visual, |view, _| view.default_focal_mark_target()),
        FocalMarkTarget::Starter(2)
    );
    assert!(
        editor.read_with(&visual, |view, _| view
            .test_probes
            .last_enqueued_edit
            .is_none()),
        "selecting a brush must not immediately mutate project state"
    );

    // Holding `'` again while already in brush mode and releasing keeps brush mode ON.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: true,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("focal-mark-menu").is_some());

    // Pressing Escape cancels the picker without changing brush or exiting brush mode.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
    visual.run_until_parked();
    assert!(visual.debug_bounds("focal-mark-menu").is_none());
    assert!(editor.read_with(&visual, |view, _| view.is_mark_brush_mode()));
    assert_eq!(
        editor.read_with(&visual, |view, _| view.default_focal_mark_target()),
        FocalMarkTarget::Starter(2)
    );
}

#[gpui::test]
fn brush_mode_drag_paints_with_delayed_ack_no_flicker_and_click_erases_or_repaints(
    cx: &mut TestAppContext,
) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(synth) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("synth track");
    };
    let Created::Track(drums) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "drums".into(),
        }))
        .unwrap()
    else {
        panic!("drums track");
    };

    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();

    // Enter brush mode via quick tap of `'`.
    let quote = gpui::Keystroke::parse("'").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyUpEvent {
        keystroke: quote.clone(),
    });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| view.is_mark_brush_mode()));

    let synth_lane_sel: &'static str =
        Box::leak(format!("arrangement-lane-{}", synth.value()).into_boxed_str());
    let drums_lane_sel: &'static str =
        Box::leak(format!("arrangement-lane-{}", drums.value()).into_boxed_str());
    let synth_preview_sel: &'static str =
        Box::leak(format!("focal-brush-preview-{}", synth.value()).into_boxed_str());
    let drums_preview_sel: &'static str =
        Box::leak(format!("focal-brush-preview-{}", drums.value()).into_boxed_str());
    let synth_range_sel: &'static str =
        Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
    let synth_label_sel: &'static str =
        Box::leak(format!("focal-range-label-{}-0", synth.value()).into_boxed_str());
    let drums_range_sel: &'static str =
        Box::leak(format!("focal-range-{}-0", drums.value()).into_boxed_str());
    let synth_header_sel: &'static str =
        Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());
    let drums_header_sel: &'static str =
        Box::leak(format!("focal-track-header-{}", drums.value()).into_boxed_str());

    let synth_lane = visual
        .debug_bounds(synth_lane_sel)
        .expect("synth lane bounds");
    let drums_lane = visual
        .debug_bounds(drums_lane_sel)
        .expect("drums lane bounds");
    let tempo = model.project().tempo_map().clone();
    let x4 = beat_x_in_lane(synth_lane, &tempo, 4);
    let x8 = beat_x_in_lane(synth_lane, &tempo, 8);
    let start_pt = Point::new(x4, synth_lane.center().y);
    let end_pt = Point::new(x8, drums_lane.center().y);

    // Drag across synth + drums from beat 4 to beat 8.
    visual.simulate_mouse_down(start_pt, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end_pt, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(synth_preview_sel).is_some(),
        "live brush preview must appear on synth while dragging"
    );
    assert!(
        visual.debug_bounds(drums_preview_sel).is_some(),
        "live brush preview must appear on drums while dragging vertically across tracks"
    );

    // Release mouse: command enqueued, edit cursor untouched, and frozen preview persists
    // across repaints while the worker ACK is still pending (no release flicker).
    visual.simulate_mouse_up(end_pt, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let enqueued = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    let Some(command) = enqueued else {
        panic!("expected ToggleTrackFocalRange for brush drag, got None");
    };
    let Some(hex_project::TrackCommand::ToggleTrackFocalRange {
        tracks,
        start,
        end,
        mark_type: FocalMarkTarget::Starter(0),
    }) = command.as_track()
    else {
        panic!("expected ToggleTrackFocalRange for brush drag, got {command:?}");
    };
    assert_eq!(tracks, &[synth, drums]);
    assert_eq!(*start, BeatTime::from_quarters(4).unwrap());
    assert_eq!(*end, BeatTime::from_quarters(8).unwrap());
    let command = command.clone();
    assert!(
        editor.read_with(&visual, |view, _| view.interaction.edit_cursor.is_none()),
        "brush stroke must not place edit cursor"
    );
    assert!(
        visual.debug_bounds(synth_preview_sel).is_some(),
        "frozen brush preview must remain visible under receipt custody until ACK arrives"
    );
    assert!(visual.debug_bounds(drums_preview_sel).is_some());

    // Apply edit to model and deliver worker ACK in one receive -> preview retires,
    // canonical overlay + label appear seamlessly.
    model.execute(command).unwrap();
    let foundation = model.project().mark_types()[0].id();
    let identity = model.project().mark_types()[1].id();
    editor.update(&mut visual, |view, cx| {
        while view.service.try_event().is_ok() {}
        view.receive(completed_edit_event(model.project().clone(), 2));
        cx.notify();
    });
    visual.run_until_parked();

    assert!(
        visual.debug_bounds(synth_preview_sel).is_none(),
        "brush preview must retire once worker ACK installs canonical state"
    );
    assert!(visual.debug_bounds(synth_range_sel).is_some());
    assert!(visual.debug_bounds(synth_label_sel).is_some());
    assert!(visual.debug_bounds(drums_range_sel).is_some());

    // Verify live header spotlight updates via sibling FocalHeadersView without EditorView rebuild.
    let beat2 = tempo
        .beat_to_frame(BeatTime::from_quarters(2).unwrap())
        .unwrap();
    let beat5 = tempo
        .beat_to_frame(BeatTime::from_quarters(5).unwrap())
        .unwrap();
    let beat10 = tempo
        .beat_to_frame(BeatTime::from_quarters(10).unwrap())
        .unwrap();
    editor.update(&mut visual, |view, cx| {
        view.interaction.edit_cursor = None;
        view.audio_pub.offline_cursor = beat2;
        view.sync_playhead_and_position_subviews(cx, true);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(synth_header_sel).is_none());

    let editor_renders_before = editor.read_with(&visual, |view, _| view.render_count);
    let focal_renders_before = editor.read_with(&visual, |view, cx| {
        view.audio_pub
            .playback_subviews
            .subview_render_counts(cx)
            .focal_headers
    });
    editor.update(&mut visual, |view, cx| {
        view.audio_pub.offline_cursor = beat5;
        assert!(view.sync_playhead_and_position_subviews(cx, true));
    });
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(&visual, |view, _| view.render_count),
        editor_renders_before,
        "entering a focal range must not rebuild EditorView"
    );
    assert!(
        editor.read_with(&visual, |view, cx| {
            view.audio_pub
                .playback_subviews
                .subview_render_counts(cx)
                .focal_headers
        }) > focal_renders_before
    );
    assert!(visual.debug_bounds(synth_header_sel).is_some());
    assert!(visual.debug_bounds(drums_header_sel).is_some());
    editor.update(&mut visual, |view, cx| {
        view.audio_pub.offline_cursor = beat10;
        assert!(view.sync_playhead_and_position_subviews(cx, true));
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(synth_header_sel).is_none());

    // Hovering and clicking an existing mark of the SAME brush erases it,
    // hiding the stale overlay immediately under delayed ACK without flicker.
    let synth_range_bounds = visual
        .debug_bounds(synth_range_sel)
        .expect("synth range bounds");
    let synth_hover_sel: &'static str =
        Box::leak(format!("focal-range-hover-{}-0", synth.value()).into_boxed_str());
    visual.simulate_mouse_move(synth_range_bounds.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(synth_hover_sel).is_some(),
        "hovering an existing mark in brush mode should light it up"
    );

    editor.update(&mut visual, |view, _| {
        view.test_probes.last_enqueued_edit = None;
    });
    visual.simulate_click(synth_range_bounds.center(), Modifiers::default());
    visual.run_until_parked();

    let erased = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    let Some(erase_cmd) = erased else {
        panic!("clicking same-type mark in brush mode must enqueue removal, got None");
    };
    let Some(hex_project::TrackCommand::RemoveTrackFocalRange { track, start, end }) =
        erase_cmd.as_track()
    else {
        panic!("clicking same-type mark in brush mode must enqueue removal, got {erase_cmd:?}");
    };
    let (track, start, end) = (*track, *start, *end);
    assert_eq!(track, synth);
    assert_eq!(start, BeatTime::from_quarters(4).unwrap());
    assert_eq!(end, BeatTime::from_quarters(8).unwrap());
    assert!(
        visual.debug_bounds(synth_range_sel).is_none(),
        "pending erase receipt must hide erased mark immediately before ACK arrives"
    );

    model.execute(erase_cmd).unwrap();
    editor.update(&mut visual, |view, cx| {
        while view.service.try_event().is_ok() {}
        view.receive(completed_edit_event(model.project().clone(), 3));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(synth_range_sel).is_none());
    assert_eq!(
        model.project().track(drums).unwrap().focal_ranges()[0].mark_type(),
        foundation
    );

    // Hold `'` (via key repeat) to switch brush to row 1 (identity), then click the drums mark -> repaints it.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: true,
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("down").unwrap(),
        is_held: false,
    });
    visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
    visual.run_until_parked();

    let drums_range_bounds = visual
        .debug_bounds(drums_range_sel)
        .expect("drums range bounds");
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_enqueued_edit = None;
    });
    visual.simulate_click(drums_range_bounds.center(), Modifiers::default());
    visual.run_until_parked();

    let repainted = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((repainted).as_ref().and_then(|c| c.as_track()).cloned(),
            Some(hex_project::TrackCommand::ToggleTrackFocalRange {
                ref tracks,
                start,
                end,
                mark_type: FocalMarkTarget::Existing(mt),
            }) if tracks == &[drums]
                && start == BeatTime::from_quarters(4).unwrap()
                && end == BeatTime::from_quarters(8).unwrap()
                && mt == identity
        ),
        "clicking mark with a different active brush must repaint it, got {repainted:?}"
    );
    editor.update(&mut visual, |view, cx| {
        view.receive(completed_edit_event(model.project().clone(), 4));
        cx.notify();
    });
    visual.run_until_parked();

    // Alt-clicking a mark of a different brush erases it instead of repainting.
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_enqueued_edit = None;
    });
    visual.simulate_click(
        drums_range_bounds.center(),
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    let alt_erased = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((alt_erased).as_ref().and_then(|c| c.as_track()).cloned(),
            Some(hex_project::TrackCommand::RemoveTrackFocalRange { track, start, end })
                if track == drums
                    && start == BeatTime::from_quarters(4).unwrap()
                    && end == BeatTime::from_quarters(8).unwrap()
        ),
        "alt-clicking any mark in brush mode must erase it, got {alt_erased:?}"
    );
    editor.update(&mut visual, |view, cx| {
        view.receive(completed_edit_event(model.project().clone(), 5));
        cx.notify();
    });
    visual.run_until_parked();

    // Clicking empty lane space paints a single snapped grid cell with the active brush.
    let empty_pt = Point::new(
        beat_x_in_lane(synth_lane, &tempo, 10),
        synth_lane.center().y,
    );
    editor.update(&mut visual, |view, _| {
        view.test_probes.last_enqueued_edit = None;
    });
    visual.simulate_click(empty_pt, Modifiers::default());
    visual.run_until_parked();
    let single_cell = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((single_cell).as_ref().and_then(|c| c.as_track()).cloned(),
            Some(hex_project::TrackCommand::ToggleTrackFocalRange {
                ref tracks,
                start,
                end,
                mark_type: FocalMarkTarget::Existing(mt),
            }) if tracks == &[synth] && start < end && mt == identity
        ),
        "clicking empty lane space in brush mode must paint one grid cell, got {single_cell:?}"
    );
}

#[gpui::test]
fn mute_brush_and_track_clear_are_distinct_from_deleting_a_type(cx: &mut TestAppContext) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bass".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    model
        .execute(Command::from(hex_project::TrackCommand::AddMarkType {
            name: "mute".into(),
            color: ElementColor::Cyan,
        }))
        .unwrap();
    model
        .execute(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![track],
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
                mark_type: FocalMarkTarget::Existing(MarkTypeId::MUTE),
            },
        ))
        .unwrap();
    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.selected_track = Some(track);
            v.open_mark_type_editor(window, cx);
        })
    });
    visual.run_until_parked();
    let row = visual.debug_bounds("mark-type-editor-row-1").unwrap();
    assert!(visual.debug_bounds("mark-type-delete-1").is_none());
    visual.simulate_click(row.center(), Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(&visual, |v, _| v.default_focal_mark_target()),
        FocalMarkTarget::Existing(MarkTypeId::MUTE)
    );
    assert!(visual.debug_bounds("mark-clear-track-1").is_some());
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    let quote = gpui::Keystroke::parse("'").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: quote.clone(),
        is_held: false,
    });
    visual.executor().advance_clock(HOLD_PICKER_DELAY);
    visual.run_until_parked();
    let clear = visual.debug_bounds("mark-clear-track-1").unwrap();
    visual.simulate_click(clear.center(), Modifiers::default());
    visual.simulate_event(gpui::KeyUpEvent { keystroke: quote });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(!v.is_mark_brush_mode());
        let edit = v
            .test_probes
            .last_enqueued_edit
            .as_ref()
            .and_then(|cmd| cmd.as_track());
        assert!(
            matches!(edit, Some(hex_project::TrackCommand::ClearTrackMarks {
            track: id, mark_type: MarkTypeId::MUTE
        }) if *id == track)
        );
    });
}

#[gpui::test]
fn right_click_toolbar_toggle_opens_mark_type_editor_modal_for_add_rename_recolor_and_delete(
    cx: &mut TestAppContext,
) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bass".into(),
        }))
        .unwrap();
    let Created::MarkType(first_id) = model
        .execute(Command::from(hex_project::TrackCommand::AddMarkType {
            name: "foundation".into(),
            color: ElementColor::Orange,
        }))
        .unwrap()
    else {
        panic!("mark type");
    };

    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();

    // Right-click the toolbar `'` toggle -> opens centered editor modal without hiding marks.
    let toggle = visual
        .debug_bounds("track-marks-control")
        .expect("track marks toolbar toggle");
    visual.simulate_mouse_down(toggle.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(toggle.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();

    assert!(
        visual.debug_bounds("mark-type-editor-modal").is_some(),
        "right-clicking toolbar toggle must open the mark-type editor modal"
    );
    assert_eq!(
        editor.read_with(&visual, |view, _| view.active_overlay_kind()),
        Some(ActiveOverlayKind::MarkTypeEditor)
    );
    assert!(
        editor.read_with(&visual, |view, _| view.interaction.focal_delete.show_marks),
        "right-clicking toolbar toggle must not toggle mark visibility"
    );

    // Click `+ add`, pick cyan swatch, enter "groove", click save -> AddMarkType enqueued.
    let add_btn = visual
        .debug_bounds("mark-type-add-button")
        .expect("add mark type button");
    visual.simulate_click(add_btn.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-inline-editor").is_some());

    let cyan = visual
        .debug_bounds("mark-type-swatch-cyan")
        .expect("cyan swatch");
    visual.simulate_click(cyan.center(), Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        if let Some(modal) = &view.interaction.focal_delete.editor_modal
            && let Some(MarkTypeInlineEdit::Add { input, .. }) = &modal.editing
        {
            input.update(cx, |input, cx| input.set_text("groove", cx));
        }
        cx.notify();
    });
    visual.run_until_parked();

    let save_btn = visual
        .debug_bounds("mark-type-edit-save")
        .expect("save button");
    visual.simulate_click(save_btn.center(), Modifiers::default());
    visual.run_until_parked();

    let added = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((added).as_ref().and_then(|c| c.as_track()).cloned(),
            Some(hex_project::TrackCommand::AddMarkType {
                ref name,
                color: ElementColor::Cyan,
            }) if name == "groove"
        ),
        "expected AddMarkType(groove, Cyan), got {added:?}"
    );

    // Click edit on row 0, rename to "sub" + Rose, press Enter -> UpdateMarkType enqueued.
    let edit_btn = visual
        .debug_bounds("mark-type-edit-0")
        .expect("edit row 0 button");
    visual.simulate_click(edit_btn.center(), Modifiers::default());
    visual.run_until_parked();

    let rose = visual
        .debug_bounds("mark-type-swatch-rose")
        .expect("rose swatch");
    visual.simulate_click(rose.center(), Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        if let Some(modal) = &view.interaction.focal_delete.editor_modal
            && let Some(MarkTypeInlineEdit::Rename { input, .. }) = &modal.editing
        {
            input.update(cx, |input, cx| input.set_text("sub", cx));
        }
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();

    let updated = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((updated).as_ref().and_then(|c| c.as_track()).cloned(),
            Some(hex_project::TrackCommand::UpdateMarkType {
                mark_type,
                ref name,
                color: ElementColor::Rose,
            }) if mark_type == first_id && name == "sub"
        ),
        "expected UpdateMarkType(first_id, sub, Rose), got {updated:?}"
    );

    // Click delete on row 0 -> RemoveMarkType enqueued.
    let delete_btn = visual
        .debug_bounds("mark-type-delete-0")
        .expect("delete row 0 button");
    visual.simulate_click(delete_btn.center(), Modifiers::default());
    visual.run_until_parked();
    let removed = editor.read_with(&visual, |view, _| {
        view.test_probes.last_enqueued_edit.clone()
    });
    assert!(
        matches!((removed).as_ref().and_then(|c| c.as_track()).cloned(), Some(hex_project::TrackCommand::RemoveMarkType(id)) if id == first_id),
        "expected RemoveMarkType(first_id), got {removed:?}"
    );

    // Pressing Escape closes the editor modal.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-editor-modal").is_none());
    assert_eq!(
        editor.read_with(&visual, |view, _| view.active_overlay_kind()),
        None
    );
}

#[gpui::test]
fn toolbar_toggle_hides_and_shows_lane_overlays_header_spotlights_and_exits_brush(
    cx: &mut TestAppContext,
) {
    let mut model = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(synth) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("synth track");
    };
    let q4 = BeatTime::from_quarters(4).unwrap();
    let q8 = BeatTime::from_quarters(8).unwrap();
    model
        .execute(Command::from(
            hex_project::TrackCommand::ToggleTrackFocalRange {
                tracks: vec![synth],
                start: q4,
                end: q8,
                mark_type: FocalMarkTarget::Starter(0),
            },
        ))
        .unwrap();
    let beat5 = model
        .project()
        .tempo_map()
        .beat_to_frame(BeatTime::from_quarters(5).unwrap())
        .unwrap();

    let (handle, editor) = mount_hosted_window(cx, model.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        view.audio_pub.offline_cursor = beat5;
        view.sync_playhead_and_position_subviews(cx, true);
        view.set_mark_brush_active(true, cx);
        cx.notify();
    });
    visual.run_until_parked();

    let synth_range_sel: &'static str =
        Box::leak(format!("focal-range-{}-0", synth.value()).into_boxed_str());
    let synth_header_sel: &'static str =
        Box::leak(format!("focal-track-header-{}", synth.value()).into_boxed_str());

    assert!(visual.debug_bounds(synth_range_sel).is_some());
    assert!(visual.debug_bounds(synth_header_sel).is_some());
    assert!(editor.read_with(&visual, |view, _| view.is_mark_brush_mode()));

    // Left-click toolbar toggle -> hides visual marks and exits brush mode without mutating project.
    let toggle = visual
        .debug_bounds("track-marks-control")
        .expect("track marks toolbar toggle");
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();

    assert!(visual.debug_bounds(synth_range_sel).is_none());
    assert!(visual.debug_bounds(synth_header_sel).is_none());
    assert!(editor.read_with(&visual, |view, _| !view.is_mark_brush_mode()));
    assert!(
        editor.read_with(&visual, |view, _| view
            .test_probes
            .last_enqueued_edit
            .is_none()),
        "hiding marks must not mutate project state"
    );

    // Click again -> restores visual marks.
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();

    assert!(visual.debug_bounds(synth_range_sel).is_some());
    assert!(visual.debug_bounds(synth_header_sel).is_some());
}

#[gpui::test]
fn mark_type_editor_modal_isolates_focus_raw_shortcuts_and_backdrop_mouse(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, track, _, clip) = crate::editor::rendered_test_fixture::audio_project();
    let (handle, editor) =
        crate::editor::rendered_test_fixture::editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    let editor_focus = editor.read_with(&visual, |view, _| view.focus.clone());
    editor.update_in(&mut visual, |view, window, cx| {
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.focus.focus(window);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.update(|window, _| editor_focus.is_focused(window)));

    // Open the mark-type editor modal; it must own a dedicated focus handle rather than self.focus.
    editor.update_in(&mut visual, |view, window, cx| {
        view.open_mark_type_editor(window, cx);
        view.test_probes.last_enqueued_edit = None;
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-editor-modal").is_some());
    assert!(
        !visual.update(|window, _| editor_focus.is_focused(window)),
        "opening mark-type editor modal must move focus off root self.focus"
    );
    let modal_focus = editor.read_with(&visual, |view, _| {
        view.interaction
            .focal_delete
            .editor_modal
            .as_ref()
            .expect("modal open")
            .focus
            .clone()
    });
    assert!(
        visual.update(|window, _| modal_focus.is_focused(window)),
        "mark-type editor modal must focus its own FocusHandle"
    );

    // Raw root shortcuts (`r`, `c`, `/`, `m`, `2`, `f`) must not mutate the project or editor modes.
    for key in ["r", "c", "/", "m", "2", "f"] {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
        });
        visual.run_until_parked();
    }
    editor.read_with(&visual, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "raw shortcuts behind mark-type editor must not enqueue edits"
        );
        assert!(!view.recording.computer_keyboard.enabled);
        assert!(!view.interaction.time_selection_key_held);
        assert!(!view.interaction.fade_key_held);
    });

    // Inline add -> Escape cancels back to modal_focus (not root self.focus).
    editor.update_in(&mut visual, |view, window, cx| {
        view.begin_add_mark_type(window, cx);
    });
    visual.run_until_parked();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-editor-modal").is_some());
    assert!(
        visual.update(|window, _| modal_focus.is_focused(window)),
        "cancelling inline mark edit must restore modal focus, not root self.focus"
    );
    assert!(!visual.update(|window, _| editor_focus.is_focused(window)));

    // Backdrop isolates scroll-wheel timeline zoom and capture-phase middle-click pan.
    let backdrop = visual.debug_bounds("mark-type-editor-backdrop").unwrap();
    let edge = gpui::point(backdrop.left() + px(8.0), backdrop.top() + px(8.0));
    let initial_viewport = editor.read_with(&visual, |view, _| view.viewport);
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: edge,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(80.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(&visual, |view, _| view.viewport),
        initial_viewport,
        "scrolling over mark-type editor backdrop must not zoom timeline"
    );

    // Escape closes the modal and restores root self.focus.
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("escape").unwrap(),
        is_held: false,
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("mark-type-editor-modal").is_none());
    assert!(visual.update(|window, _| editor_focus.is_focused(window)));
}

#[gpui::test]
fn focal_brush_drag_skips_hidden_tracks_inside_collapsed_group(cx: &mut TestAppContext) {
    let mut doc = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(top) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "top".into(),
        }))
        .unwrap()
    else {
        panic!("expected top track");
    };
    let Created::Track(child) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "hidden child".into(),
        }))
        .unwrap()
    else {
        panic!("expected child track");
    };
    let Created::Track(bottom) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "bottom".into(),
        }))
        .unwrap()
    else {
        panic!("expected bottom track");
    };
    let Created::Track(group) = doc
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[child]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("expected group track");
    };

    let (handle, editor) = mount_hosted_window(cx, doc.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // Fold the group so `child` is hidden while `top`, `group`, and `bottom` remain visible.
    editor.update(&mut visual, |view, cx| {
        view.timeline_nav
            .arrangement_focus
            .projection
            .toggle_fold(group);
        view.set_mark_brush_active(true, cx);
        cx.notify();
    });
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(view.arrangement_track_visible(top));
        assert!(view.arrangement_track_visible(group));
        assert!(!view.arrangement_track_visible(child));
        assert!(view.arrangement_track_visible(bottom));
    });

    // Drag a brush stroke from `top` across the collapsed `group` down to `bottom`.
    editor.update(&mut visual, |view, cx| {
        let top_lane = *view
            .timeline_caches
            .drag_lanes
            .get(&top)
            .expect("top lane visible");
        let bottom_lane = *view
            .timeline_caches
            .drag_lanes
            .get(&bottom)
            .expect("bottom lane visible");
        let start_x = top_lane.left + top_lane.width * 0.1;
        let start_y = top_lane.top + top_lane.height * 0.5;
        let end_x = bottom_lane.left + bottom_lane.width * 0.35;
        let end_y = bottom_lane.top + bottom_lane.height * 0.5;
        let active_theme = theme::ActiveTheme::get(cx);
        assert!(view.begin_focal_brush(start_x, start_y, Modifiers::default(), active_theme));
        assert!(view.update_focal_brush(end_x, end_y, Modifiers::default()));
        assert!(view.finish_focal_brush(end_x, end_y, Modifiers::default()));
    });

    editor.read_with(&visual, |view, _| {
        let Some(cmd) = view.test_probes.last_enqueued_edit.as_ref() else {
            panic!("expected ToggleTrackFocalRange edit");
        };
        let Some(hex_project::TrackCommand::ToggleTrackFocalRange { tracks, .. }) = cmd.as_track()
        else {
            panic!("expected ToggleTrackFocalRange track command");
        };
        assert!(tracks.contains(&top), "visible top track must be painted");
        assert!(
            tracks.contains(&group),
            "visible collapsed group header track must be painted"
        );
        assert!(
            tracks.contains(&bottom),
            "visible bottom track must be painted"
        );
        assert!(
            !tracks.contains(&child),
            "hidden track inside collapsed group must NOT be painted by brush drag"
        );
    });
}

#[gpui::test]
fn send_menu_hold_picker_toggle_browser_and_modal_openers_respect_overlay_lifecycle(
    cx: &mut TestAppContext,
) {
    let mut doc = ProjectEditor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = doc
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };

    let (handle, editor) = mount_hosted_window(cx, doc.project().clone());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1200.0), px(720.0)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // H13 + M16: Open SendMenu in Arrangement; ToggleBrowser is blocked while it is open.
    editor.update_in(&mut visual, |view, window, cx| {
        view.browser.open = false;
        view.session_grid.send_menu_track = Some(track);
        assert_eq!(
            view.active_overlay_kind(),
            Some(ActiveOverlayKind::SendMenu)
        );
        view.toggle_browser(window, cx);
        assert!(
            !view.browser.open,
            "ToggleBrowser must be blocked while a non-strict overlay (SendMenu) is open"
        );
        // Switching to Console mode clears send_menu_track so it cannot ghost-block Console.
        view.set_mode(EditorMode::Session);
        assert!(view.session_grid.send_menu_track.is_none());
        assert_eq!(view.active_overlay_kind(), None);
        // Back to Arrangement: Escape (CancelDragOrStop) dismisses an open send menu.
        view.set_mode(EditorMode::Arrangement);
        view.session_grid.send_menu_track = Some(track);
        view.focus.focus(window);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.session_grid.send_menu_track.is_none(),
            "Escape must dismiss an open Arrangement send menu"
        );
    });

    // M17: Hold-`'` brush picker participates in active_overlay_kind and close_non_strict_overlays.
    editor.update_in(&mut visual, |view, window, cx| {
        view.interaction.focal_delete.key_hold = Some(FocalKeyHold {
            anchor: Point::default(),
            picker_open: true,
            highlighted: 0,
            committed: false,
            generation: 1,
            _hold_task: None,
        });
        assert_eq!(
            view.active_overlay_kind(),
            Some(ActiveOverlayKind::FocalBrushPicker)
        );
        assert!(view.has_blocking_overlay());
        // Opening MarkTypeEditor closes sibling non-strict overlays (including hold picker & send menu).
        view.session_grid.send_menu_track = Some(track);
        view.open_mark_type_editor(window, cx);
        assert!(!view.interaction.focal_delete.is_picker_open());
        assert!(view.session_grid.send_menu_track.is_none());
        assert_eq!(
            view.active_overlay_kind(),
            Some(ActiveOverlayKind::MarkTypeEditor)
        );
        // Opening controller input menu closes MarkTypeEditor first.
        view.open_controller_input_menu(window, cx);
        assert!(!view.is_focal_mark_editor_open());
        assert_eq!(
            view.active_overlay_kind(),
            Some(ActiveOverlayKind::ControllerInput)
        );
        // Strict blocking modal prevents opening controller input menu, device picker,
        // audio input menu, or letting focal_delete_key_down consume Escape/Enter.
        view.close_controller_input_menu(window, cx);
        view.open_mark_type_editor(window, cx);
        assert!(view.is_focal_mark_editor_open());
        view.persistence.close_prompt_open = true;
        view.open_controller_input_menu(window, cx);
        assert!(!view.controller_input_is_open());
        crate::editor::device_panel::open_picker(view, window, cx);
        assert!(!crate::editor::device_panel::picker_is_open(view));
        let escape_event = gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("escape").unwrap(),
            is_held: false,
        };
        assert!(
            !view.focal_delete_key_down(&escape_event, window, cx),
            "strict blocking modal must prevent focal_delete_key_down from consuming Escape"
        );
        assert!(
            view.is_focal_mark_editor_open(),
            "background mark type editor must remain untouched behind strict modal"
        );
        view.persistence.close_prompt_open = false;
        view.close_mark_type_editor(window, cx);
    });
}
