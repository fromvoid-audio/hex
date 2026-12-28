use super::{
    EditorView,
    clip_drag_ui_test::editor_window,
    tracks::{TRACK_HEADER_WIDTH, TRACK_ROW_HEIGHT},
};
use gpui::{
    Bounds, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseMoveEvent, Pixels,
    TestAppContext, VisualTestContext, point, px, size,
};
use hex_project::{Command, Created, Editor, Project, TrackId};
use std::sync::Arc;

fn fixture(
    cx: &mut TestAppContext,
    count: usize,
) -> (VisualTestContext, gpui::Entity<EditorView>, Vec<TrackId>) {
    let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let tracks = (0..count)
        .map(|index| {
            let Created::Track(id) = model
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: format!("track {index}"),
                }))
                .unwrap()
            else {
                panic!("track");
            };
            id
        })
        .collect();
    let (visual, editor) = project_window(cx, model.project().clone());
    (visual, editor, tracks)
}

pub(super) fn project_window(
    cx: &mut TestAppContext,
    project: Project,
) -> (VisualTestContext, gpui::Entity<EditorView>) {
    cx.update(super::bind_editor_keys);
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1_280.0), px(800.0)));
    visual.run_until_parked();
    (visual, editor)
}

fn bounds(visual: &mut VisualTestContext, prefix: &str, track: TrackId) -> Bounds<Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("{prefix}-{}", track.value()).into_boxed_str(),
        ))
        .unwrap_or_else(|| panic!("missing {prefix}"))
}

#[gpui::test]
fn waveform_detail_starts_at_the_partially_scrolled_track(cx: &mut TestAppContext) {
    let mut model = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let mut clips = Vec::new();
    for index in 0..48 {
        let Created::Imported { clip, .. } = model
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("track {index}"),
                path: format!("sample-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 4_096,
            }))
            .unwrap()
        else {
            panic!("expected imported clip")
        };
        clips.push(clip);
    }
    let (mut visual, editor) = project_window(cx, model.project().clone());
    for first in [24, 0] {
        editor.update(&mut visual, |view, cx| {
            view.tracks.scroll.list.scroll_to(gpui::ListOffset {
                item_ix: first,
                offset_in_item: px(7.0),
            });
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let top = view.tracks.scroll.list.logical_scroll_top();
            assert_eq!(top.item_ix, first);
            let first_height = view.arrangement_list_row_height(first).unwrap();
            let second_height = view.arrangement_list_row_height(first + 1).unwrap();
            let height = first_height - f32::from(top.offset_in_item) + second_height * 0.5;
            let selected: Vec<_> = view
                .arrangement_detail_clip_spans(state, 32..64, height)
                .map(|(clip, span)| (clip.id(), span))
                .collect();
            assert_eq!(
                selected,
                [(clips[first], 32..64), (clips[first + 1], 32..64)],
                "waveform work must follow the partial top and bottom rows"
            );
        });
    }
}

#[gpui::test]
fn track_meter_uses_own_peak_and_stays_inside_compact_header(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    visual.update(|_, cx| {
        editor.update(cx, |view, cx| {
            view.tracks.meters.set_test_level(tracks[0], [0.5, 0.125]);
            cx.notify();
        })
    });
    visual.run_until_parked();
    let header = bounds(&mut visual, "arrangement-track-header", tracks[0]);
    let meter = bounds(&mut visual, "track-output-meter", tracks[0]);
    let first_fill = visual
        .debug_bounds(Box::leak(
            format!("track-output-meter-{}-left-fill", tracks[0].value()).into_boxed_str(),
        ))
        .unwrap();
    let other_fill = visual
        .debug_bounds(Box::leak(
            format!("track-output-meter-{}-left-fill", tracks[1].value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(meter.left() >= header.left() && meter.right() <= header.right());
    assert!(meter.top() >= header.top() && meter.bottom() <= header.bottom());
    assert!(first_fill.size.height > other_fill.size.height);
    for width in [176.0, 364.0, TRACK_HEADER_WIDTH] {
        let header = bounds(&mut visual, "arrangement-track-header", tracks[0]);
        let handle = bounds(&mut visual, "track-width-resize", tracks[0]).center();
        drag(
            &mut visual,
            handle,
            point(handle.x + px(width) - header.size.width, handle.y),
        );
        let header = bounds(&mut visual, "arrangement-track-header", tracks[0]);
        let meter = bounds(&mut visual, "track-output-meter", tracks[0]);
        assert!(meter.left() >= header.left() && meter.right() <= header.right());
        for prefix in [
            "track-volume",
            "track-pan",
            "track-mute",
            "track-return-sends",
            "track-processing-bypass",
            "track-solo",
            "track-audio-arm",
        ] {
            let control = bounds(&mut visual, prefix, tracks[0]);
            assert!(
                control.right() <= meter.left(),
                "{prefix} {control:?} overlaps {meter:?}"
            );
        }
        let arm = bounds(&mut visual, "track-audio-arm", tracks[0]);
        let pan = bounds(&mut visual, "track-pan", tracks[0]);
        assert_eq!(arm.right(), pan.right());
    }
}

fn drag(visual: &mut VisualTestContext, from: gpui::Point<Pixels>, to: gpui::Point<Pixels>) {
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn header_width_edges_align_every_timeline_layer_and_preserve_frame_coordinates(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    let track = tracks[0];
    let original = bounds(&mut visual, "arrangement-track-header", track);
    let original_lane = bounds(&mut visual, "arrangement-lane", track);
    let viewport = editor.read_with(&visual, |view, _| {
        view.visible_viewport(view.state.as_ref().unwrap().timeline_frames)
    });
    let handle = bounds(&mut visual, "track-width-resize", track).center();
    drag(&mut visual, handle, point(handle.x - px(64.0), handle.y));
    let header = bounds(&mut visual, "arrangement-track-header", track);
    let lane = bounds(&mut visual, "arrangement-lane", track);
    assert_eq!(header.size.width, original.size.width + px(64.0));
    assert_eq!(lane.size.width, original_lane.size.width - px(64.0));
    assert_eq!(lane.origin.x, original_lane.origin.x);
    assert_eq!(lane.origin.x + lane.size.width, header.origin.x);
    for selector in [
        "arrangement-grid",
        "main-arrangement-map",
        "timeline-ruler",
        "main-track-lane",
    ] {
        let layer = visual.debug_bounds(selector).expect(selector);
        assert!(
            (layer.size.width - lane.size.width).abs() <= px(1.0),
            "{selector}: {layer:?} != {lane:?}"
        );
    }
    assert_eq!(
        visual.debug_bounds("main-track-header").unwrap().size.width,
        header.size.width
    );
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", tracks[1])
            .size
            .width,
        header.size.width
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.visible_viewport(view.state.as_ref().unwrap().timeline_frames),
            viewport
        );
        assert!(
            (view.timeline_caches.drag_lanes[&track].width - f32::from(lane.size.width)).abs()
                <= 1.0
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
        assert!(!view.state.as_ref().unwrap().unsaved);
        assert!(!view.track_resize_active());
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let painted = view.timeline_caches.drag_lanes[&track];
            view.place_edit_cursor(track, painted.left + painted.width / 2.0, true, window, cx)
        })
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.interaction.edit_cursor.unwrap().frame,
            viewport.start + viewport.length / 2
        )
    });
    // Both extremes use the existing workspace budget and retain minimum controls.
    let handle = bounds(&mut visual, "track-width-resize", track).center();
    drag(&mut visual, handle, point(px(0.0), handle.y));
    let body = visual.debug_bounds("arrangement-content").unwrap();
    let maximum = (f32::from(body.size.width)
        - (super::browser::MIN_WORKSPACE_WIDTH - TRACK_HEADER_WIDTH))
        .clamp(TRACK_HEADER_WIDTH, super::browser::DEFAULT_WIDTH);
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", track)
            .size
            .width,
        px(maximum)
    );
    let handle = bounds(&mut visual, "track-width-resize", track).center();
    drag(&mut visual, handle, point(px(2_000.0), handle.y));
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", track)
            .size
            .width,
        px(TRACK_HEADER_WIDTH)
    );
}

#[gpui::test]
fn tall_track_header_keeps_controls_at_default_offset_and_extends_plate_and_meter(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    let track = tracks[0];
    let header = bounds(&mut visual, "arrangement-track-header", track);
    let controls = bounds(&mut visual, "track-controls", track);
    let top_offset = controls.top() - header.top();
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, handle, point(handle.x, handle.y + px(88.0)));
    let tall = bounds(&mut visual, "arrangement-track-header", track);
    let tall_controls = bounds(&mut visual, "track-controls", track);
    assert_eq!(tall.size.height, header.size.height + px(88.0));
    assert_eq!(tall_controls.top() - tall.top(), top_offset);
    let header_selector: &'static str =
        Box::leak(format!("arrangement-track-header-{}", track.value()).into_boxed_str());
    let plate = bounds(&mut visual, "track-name-plate", track);
    let meter = bounds(&mut visual, "track-output-meter", track);
    assert_eq!(plate.top(), tall.top() + px(1.0));
    assert_eq!(plate.bottom(), tall.bottom() - px(1.0));
    assert!(meter.left() >= tall_controls.right());
    assert_eq!(meter.size.height, tall.size.height - px(6.0));
    assert!(
        [
            super::super::theme::PaletteRole::Surface,
            super::super::theme::PaletteRole::Raised,
            super::super::theme::PaletteRole::Hover
        ]
        .iter()
        .any(|role| visual.rendered_background(header_selector)
            == Some(gpui::rgb(super::super::theme::color_in(&visual, *role)).into()))
    );
    let other_name = bounds(&mut visual, "track-name", tracks[1]).center();
    visual.simulate_click(other_name, Modifiers::default());
    visual.run_until_parked();
    let blank = point(tall.left() + px(24.0), tall.bottom() - px(12.0));
    visual.simulate_click(blank, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(track))
    });
    assert!(
        [
            super::super::theme::PaletteRole::Surface,
            super::super::theme::PaletteRole::Raised,
            super::super::theme::PaletteRole::Hover
        ]
        .iter()
        .any(|role| visual.rendered_background(header_selector)
            == Some(gpui::rgb(super::super::theme::color_in(&visual, *role)).into()))
    );
    // A narrow header must still leave a readable label beside the mixer.
    let width_handle = bounds(&mut visual, "track-width-resize", track).center();
    drag(
        &mut visual,
        width_handle,
        point(px(2_000.0), width_handle.y),
    );
    let label = bounds(&mut visual, "track-name-area", track);
    let meter = bounds(&mut visual, "track-output-meter", track);
    let header = bounds(&mut visual, "arrangement-track-header", track);
    assert!(label.size.width >= px(110.0), "label too narrow: {label:?}");
    assert!(meter.right() <= header.right());
}

#[gpui::test]
fn bottom_edge_resizes_only_its_row_with_controls_and_lane_aligned(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    let track = tracks[0];
    let before = bounds(&mut visual, "arrangement-track-header", track);
    let main = visual.debug_bounds("pinned-main-track").unwrap();
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    for (delta, height) in [(10.0, 44.0), (12.0, 66.0), (32.0, 66.0), (34.0, 88.0)] {
        visual.simulate_mouse_move(
            point(handle.x, handle.y + px(delta)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_heights(&mut visual, &tracks, &[height, 44.0]);
    }
    visual.simulate_mouse_up(
        point(handle.x, handle.y + px(80.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let header = bounds(&mut visual, "arrangement-track-header", track);
    let lane = bounds(&mut visual, "arrangement-lane", track);
    let next = bounds(&mut visual, "arrangement-track-header", tracks[1]);
    assert_eq!(header.size.height, before.size.height + px(88.0));
    assert_eq!(lane.origin.y, header.origin.y);
    assert_eq!(lane.size.height, header.size.height);
    assert_eq!(next.origin.y, header.origin.y + header.size.height);
    assert_eq!(next.size.height, px(TRACK_ROW_HEIGHT));
    assert_eq!(visual.debug_bounds("pinned-main-track").unwrap(), main);
    let controls = bounds(&mut visual, "track-controls", track);
    let handle = bounds(&mut visual, "track-height-resize", track);
    assert!(
        controls.origin.y + controls.size.height <= handle.origin.y,
        "resize edge must not cover controls: {controls:?} {handle:?}"
    );
    // The original menu control stays clickable and tracks the taller row.
    let sends = bounds(&mut visual, "track-return-sends", track);
    visual.simulate_click(sends.center(), Modifiers::default());
    visual.run_until_parked();
    let menu = bounds(&mut visual, "return-send-menu", track);
    assert!(menu.size.height > px(0.0));
    editor.update(&mut visual, |view, cx| {
        view.session_grid.send_menu_track = None;
        cx.notify();
    });
    visual.run_until_parked();
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, handle, point(handle.x, px(0.0)));
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", track)
            .size
            .height,
        px(super::track_layout::HEADER_ONLY_HEIGHT)
    );
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, handle, point(handle.x, px(2_000.0)));
    let body = visual.debug_bounds("arrangement-content").unwrap();
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", track)
            .size
            .height,
        px((f32::from(body.size.height) / 22.0).floor() * 22.0)
    );
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn resize_capture_cancels_on_escape_lost_button_window_change_and_stale_revision(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    let track = tracks[0];
    for mode in 0..5 {
        let before = bounds(&mut visual, "arrangement-track-header", track);
        let handle = bounds(&mut visual, "track-height-resize", track).center();
        let to = point(handle.x - px(100.0), handle.y + px(60.0));
        visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            bounds(&mut visual, "arrangement-track-header", track)
                .size
                .height,
            before.size.height + px(66.0)
        );
        match mode {
            0 => visual.simulate_keystrokes("escape"),
            1 => visual.simulate_event(MouseMoveEvent {
                position: to,
                pressed_button: None,
                modifiers: Modifiers::default(),
            }),
            2 => visual.simulate_resize(size(px(1_200.0), px(800.0))),
            3 => visual
                .update(|window, cx| editor.update(cx, |view, cx| view.search_browser(window, cx))),
            _ => {
                editor.update(&mut visual, |view, _| {
                    let state = view.state.as_ref().unwrap();
                    view.state = Some(Arc::new(hex_session::service::ViewState {
                        canonical_audio_source: state.canonical_audio_source.clone(),
                        comparison_audio: None,
                        project: Arc::clone(&state.project),
                        waveforms: state.waveforms.clone(),
                        source_overviews: state.source_overviews.clone(),
                        audio_clip_waveforms: state.audio_clip_waveforms.clone(),
                        midi_preview: Arc::clone(&state.midi_preview),
                        gain_preview: state.gain_preview.clone(),
                        timeline_frames: state.timeline_frames,
                        can_undo: state.can_undo,
                        can_redo: state.can_redo,
                        revision: state.revision + 1,
                        unsaved: state.unsaved,
                        document_path: state.document_path.clone(),
                    }));
                });
                visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            }
        }
        visual.run_until_parked();
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            bounds(&mut visual, "arrangement-track-header", track)
                .size
                .height,
            before.size.height,
            "cancel mode {mode}"
        );
        editor.read_with(&visual, |view, _| {
            assert!(!view.track_resize_active());
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });
    }
    // A no-op round trip and Escape during width preview preserve the prior width.
    let before = bounds(&mut visual, "arrangement-track-header", track)
        .size
        .width;
    let handle = bounds(&mut visual, "track-width-resize", track).center();
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(handle.x - px(40.0), handle.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", track)
            .size
            .width,
        before
    );
}

#[gpui::test]
fn variable_rows_keep_scroll_anchor_and_reset_measurements_for_reused_project_ids(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 40);
    let track = tracks[0];
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, handle, point(handle.x, handle.y + px(80.0)));
    editor.update(&mut visual, |view, cx| {
        view.tracks
            .scroll
            .scroll_to_item(12, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    let anchor = bounds(&mut visual, "arrangement-track-header", tracks[12]);
    let anchor_offset =
        anchor.origin.y - visual.debug_bounds("arrangement-content").unwrap().origin.y;
    let handle = bounds(&mut visual, "track-height-resize", tracks[12]).center();
    drag(&mut visual, handle, point(handle.x, handle.y + px(60.0)));
    let resized = bounds(&mut visual, "arrangement-track-header", tracks[12]);
    assert_eq!(resized.origin.y, anchor.origin.y);
    assert_eq!(resized.size.height, anchor.size.height + px(66.0));
    assert_eq!(
        bounds(&mut visual, "arrangement-lane", tracks[12])
            .size
            .height,
        resized.size.height
    );
    let next = bounds(&mut visual, "arrangement-track-header", tracks[13]);
    assert_eq!(next.origin.y, resized.origin.y + resized.size.height);
    visual.simulate_resize(size(px(1_200.0), px(800.0)));
    visual.run_until_parked();
    let resized_window = bounds(&mut visual, "arrangement-track-header", tracks[12]);
    // The toolbar wraps at this width and moves the entire Arrangement.
    let viewport = visual.debug_bounds("arrangement-content").unwrap();
    assert_eq!(resized_window.origin.y - viewport.origin.y, anchor_offset);
    editor.read_with(&visual, |view, _| {
        let total = tracks.iter().map(|id| view.track_height(*id)).sum::<f32>();
        let height = view.timeline_caches.arrangement_bounds.unwrap().height;
        assert!(
            (f32::from(view.tracks.scroll.max_offset().height)
                - (total + height * 0.2 - height).max(0.0))
            .abs()
                <= 1.0,
            "viewport width changes must retain measured nonuniform scroll extent"
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.project_generation += 1;
        cx.notify();
    });
    visual.run_until_parked();
    let reset = bounds(&mut visual, "arrangement-track-header", track);
    assert_eq!(reset.size.height, px(TRACK_ROW_HEIGHT));
    assert_eq!(
        bounds(&mut visual, "arrangement-track-header", tracks[1])
            .origin
            .y,
        reset.origin.y + reset.size.height
    );
}

#[gpui::test]
fn empty_project_main_header_width_handle_uses_current_window_limit(cx: &mut TestAppContext) {
    let (mut visual, editor, _) = fixture(cx, 0);
    let original_width = visual.debug_bounds("main-track-header").unwrap().size.width;
    let from = visual
        .debug_bounds("main-track-width-resize")
        .unwrap()
        .center();
    drag(&mut visual, from, point(from.x - px(64.0), from.y));
    assert_eq!(
        visual.debug_bounds("main-track-header").unwrap().size.width,
        original_width + px(64.0)
    );
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    let main = visual.debug_bounds("main-track-header").unwrap();
    let ruler = visual.debug_bounds("timeline-ruler").unwrap();
    let lane = visual.debug_bounds("main-track-lane").unwrap();
    assert_eq!(ruler.size.width, lane.size.width);
    assert!(
        lane.size.width >= px(super::browser::MIN_WORKSPACE_WIDTH - TRACK_HEADER_WIDTH),
        "lane={lane:?}, main={main:?}, ruler={ruler:?}, content={:?}",
        visual.debug_bounds("arrangement-content")
    );
    assert!(main.size.width >= px(TRACK_HEADER_WIDTH));
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
    let browser_width = visual
        .debug_bounds("resize-browser-hit-region")
        .unwrap()
        .size
        .width;
    editor.update(&mut visual, |view, cx| {
        view.mode = super::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(
        visual
            .debug_bounds("resize-browser-hit-region")
            .unwrap()
            .size
            .width,
        browser_width + px(super::arrangement::LEADING_BUFFER_WIDTH),
        "Session retains the browser space used by the Arrangement gutter"
    );
}

#[gpui::test]
fn selected_lane_paint_tracks_virtualized_scrolling_and_compact_window(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 40);
    let first = bounds(&mut visual, "track-name", tracks[0]).center();
    visual.simulate_click(first, Modifiers::default());
    visual.run_until_parked();
    let tint = |track: TrackId| {
        Box::leak(format!("selected-track-lane-{}", track.value()).into_boxed_str()) as &'static str
    };
    assert!(!visual.rendered_filled_quads(tint(tracks[0])).is_empty());
    editor.update(&mut visual, |v, cx| {
        v.tracks
            .scroll
            .scroll_to_item(20, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.rendered_filled_quads(tint(tracks[0])).is_empty());
    let next = bounds(&mut visual, "track-name", tracks[20]).center();
    visual.simulate_click(next, Modifiers::default());
    visual.run_until_parked();
    assert!(!visual.rendered_filled_quads(tint(tracks[20])).is_empty());
    visual.simulate_resize(size(px(880.0), px(620.0)));
    visual.run_until_parked();
    assert!(!visual.rendered_filled_quads(tint(tracks[20])).is_empty());
    editor.update(&mut visual, |v, cx| {
        v.tracks.scroll.scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.rendered_filled_quads(tint(tracks[0])).is_empty());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_track_ids(), [tracks[20]])
    });
}

#[gpui::test]
fn option_resize_equalizes_all_ordinary_rows_and_escape_restores_each_height(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 3);
    // Main participates too; keep all three enlarged rows visible for geometry assertions.
    visual.simulate_resize(size(px(1280.), px(1000.)));
    visual.run_until_parked();
    for (track, delta) in [(tracks[0], 40.0), (tracks[1], 80.0)] {
        let handle = bounds(&mut visual, "track-height-resize", track).center();
        drag(&mut visual, handle, point(handle.x, handle.y + px(delta)));
    }
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let old: Vec<_> = tracks
        .iter()
        .map(|track| {
            bounds(&mut visual, "arrangement-track-header", *track)
                .size
                .height
        })
        .collect();
    let main = visual.debug_bounds("pinned-main-track").unwrap();
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    for cancel in [true, false] {
        let handle = bounds(&mut visual, "track-height-resize", tracks[0]).center();
        let to = point(handle.x, handle.y + px(20.0));
        visual.simulate_mouse_down(handle, MouseButton::Left, alt);
        visual.simulate_mouse_move(to, MouseButton::Left, alt);
        visual.run_until_parked();
        let expected = old[0] + px(22.0);
        let mut previous_bottom = None;
        for track in &tracks {
            let header = bounds(&mut visual, "arrangement-track-header", *track);
            let lane = bounds(&mut visual, "arrangement-lane", *track);
            assert_eq!(header.size.height, expected);
            assert_eq!(lane.size.height, expected);
            assert_eq!(lane.top(), header.top());
            if let Some(bottom) = previous_bottom {
                assert_eq!(header.top(), bottom);
            }
            previous_bottom = Some(header.bottom());
        }
        if cancel {
            visual.simulate_keystrokes("escape");
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            for (track, height) in tracks.iter().zip(old.iter().copied()) {
                assert_eq!(
                    bounds(&mut visual, "arrangement-track-header", *track)
                        .size
                        .height,
                    height
                );
            }
        } else {
            visual.simulate_mouse_up(to, MouseButton::Left, alt);
            visual.run_until_parked();
            for track in &tracks {
                assert_eq!(
                    bounds(&mut visual, "arrangement-track-header", *track)
                        .size
                        .height,
                    expected
                );
            }
        }
        let resized_main = visual.debug_bounds("pinned-main-track").unwrap();
        assert_eq!(resized_main.bottom(), main.bottom());
        assert_eq!(
            resized_main.size.height,
            if cancel { main.size.height } else { expected }
        );
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, original);
            assert_eq!(view.worker_requests_pending, 0);
        });
    }
}

#[gpui::test]
fn minimum_track_height_fits_compact_controls_and_resize_hit(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 1);
    let track = tracks[0];
    let handle = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, handle, point(handle.x, px(0.0)));
    let header = bounds(&mut visual, "arrangement-track-header", track);
    let title = bounds(&mut visual, "track-name", track);
    let resize = bounds(&mut visual, "track-height-resize", track);
    assert_eq!(header.size.height, px(22.0));
    assert_eq!(title.size.height, px(18.0));
    let meter = bounds(&mut visual, "track-output-meter", track);
    assert!(
        title.right() <= meter.left(),
        "compact title must leave the meter visible"
    );
    assert!(title.top() >= header.top() && title.bottom() <= resize.top());
    let mut left = title.right();
    for prefix in [
        "track-mute",
        "track-return-sends",
        "track-processing-bypass",
        "track-solo",
        "track-audio-arm",
    ] {
        let control = bounds(&mut visual, prefix, track);
        assert!(
            control.left() >= left && control.right() <= meter.left(),
            "{prefix} {control:?} should fit between {left:?} and {meter:?}"
        );
        assert!(control.top() >= header.top() && control.bottom() <= resize.top());
        left = control.right();
    }
    assert_eq!(
        bounds(&mut visual, "track-mute", track).size.width,
        px(34.0)
    );
    for prefix in ["track-volume", "track-pan"] {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("{prefix}-{}", track.value()).into_boxed_str()
                ))
                .is_none(),
            "compact row must not retain hidden {prefix} hits"
        );
    }
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0)
    });
}

fn focus_workspace(visual: &mut VisualTestContext, editor: &gpui::Entity<EditorView>) {
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| view.focus.focus(window));
    });
}

fn assert_heights(visual: &mut VisualTestContext, tracks: &[TrackId], heights: &[f32]) {
    visual.run_until_parked();
    assert_eq!(tracks.len(), heights.len());
    for (&track, &height) in tracks.iter().zip(heights) {
        let header = bounds(visual, "arrangement-track-header", track);
        let lane = bounds(visual, "arrangement-lane", track);
        assert_eq!(
            header.size.height,
            px(height),
            "track {track:?}: {header:?}"
        );
        assert_eq!(lane.size.height, header.size.height);
        assert_eq!(lane.top(), header.top());
    }
}

fn install_layout_project(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    project: &Project,
) {
    editor.update(&mut *visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        view.state = Some(Arc::new(hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::new(project.clone()),
            waveforms: old.waveforms.clone(),
            source_overviews: old.source_overviews.clone(),
            audio_clip_waveforms: old.audio_clip_waveforms.clone(),
            midi_preview: Arc::clone(&old.midi_preview),
            gain_preview: old.gain_preview.clone(),
            timeline_frames: old.timeline_frames,
            can_undo: false,
            can_redo: false,
            revision: old.revision + 1,
            unsaved: false,
            document_path: None,
        }));
        cx.notify();
    });
    visual.run_until_parked();
}

#[gpui::test]
fn command_h_overview_roundtrip_preserves_distinct_heights_and_pinned_return_main_rows(
    cx: &mut TestAppContext,
) {
    let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    for name in ["first", "second"] {
        model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: name.into(),
            }))
            .unwrap();
    }
    model
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }))
        .unwrap();
    let tracks: Vec<_> = model.project().tracks().iter().map(|t| t.id()).collect();
    let return_track = model.project().return_tracks()[0].id();
    let original = model.project().snapshot();
    let (mut visual, editor) = project_window(cx, model.project().clone());
    for (track, delta) in [(tracks[0], 40.0), (tracks[1], 80.0)] {
        let edge = bounds(&mut visual, "track-height-resize", track).center();
        drag(&mut visual, edge, point(edge.x, edge.y + px(delta)));
    }
    assert_heights(&mut visual, &tracks, &[88.0, 132.0]);
    let knob = format!(
        "return-send-{}-{}-knob",
        tracks[0].value(),
        return_track.value()
    )
    .leak();
    let header = bounds(&mut visual, "arrangement-track-header", tracks[0]);
    let dial = visual
        .debug_bounds(knob)
        .expect("expanded header send knob");
    assert!(header.contains(&dial.center()));
    assert!(dial.top() >= bounds(&mut visual, "track-controls", tracks[0]).bottom());
    focus_workspace(&mut visual, &editor);
    for key in ["ctrl-h", "alt-h", "shift-h"] {
        visual.simulate_keystrokes(key);
        assert_heights(&mut visual, &tracks, &[88.0, 132.0]);
    }
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("cmd-h").unwrap(),
        is_held: true,
    });
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("cmd-h").unwrap(),
    });
    assert_heights(&mut visual, &tracks, &[88.0, 132.0]);
    // The header is a real nested focus owner, not a global shortcut context.
    let name = bounds(&mut visual, "track-name", tracks[0]).center();
    visual.simulate_click(name, Modifiers::default());
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| assert!(view.track_header_focused(window)));
    });
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[22.0, 22.0]);
    assert!(visual.debug_bounds(knob).is_none());
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("cmd-h").unwrap(),
        is_held: true,
    });
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("cmd-h").unwrap(),
    });
    assert_heights(&mut visual, &tracks, &[22.0, 22.0]);
    assert_eq!(
        visual
            .debug_bounds(Box::leak(
                format!("return-track-header-{}", return_track.value()).into_boxed_str(),
            ))
            .expect("return header")
            .size
            .height,
        px(44.0)
    );
    assert_eq!(
        visual
            .debug_bounds("pinned-main-track")
            .unwrap()
            .size
            .height,
        px(22.0)
    );
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[88.0, 132.0]);
    visual.simulate_keystrokes("tab cmd-h");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.mode, super::EditorMode::Session)
    });
    visual.simulate_keystrokes("tab");
    assert_heights(&mut visual, &tracks, &[88.0, 132.0]);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
        assert_eq!(view.worker_requests_pending, 0);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn h_resets_track_heights_and_exits_overview(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    for (track, delta) in [(tracks[0], 40.0), (tracks[1], 80.0)] {
        let edge = bounds(&mut visual, "track-height-resize", track).center();
        drag(&mut visual, edge, point(edge.x, edge.y + px(delta)));
    }
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("h");
    assert_heights(&mut visual, &tracks, &[44.0, 44.0]);
    let edge = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(40.0)));
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h h");
    assert_heights(&mut visual, &tracks, &[44.0, 44.0]);
    visual.simulate_keystrokes("cmd-h cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0, 44.0]);
    let edge = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    let to = point(edge.x, edge.y + px(40.0));
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(edge, MouseButton::Left, alt);
    visual.simulate_mouse_move(to, MouseButton::Left, alt);
    visual.simulate_mouse_up(to, MouseButton::Left, alt);
    assert_heights(&mut visual, &tracks, &[88.0, 88.0]);
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("h");
    assert_heights(&mut visual, &tracks, &[44.0, 44.0]);
    let edge = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(40.0)));
    let name = bounds(&mut visual, "track-name", tracks[0]).center();
    visual.simulate_click(name, Modifiers::default());
    visual.simulate_keystrokes("cmd-r h");
    assert_heights(&mut visual, &tracks, &[88.0, 44.0]);
    visual.simulate_keystrokes("escape");
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("tab h tab");
    assert_heights(&mut visual, &tracks, &[88.0, 44.0]);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn command_h_overview_single_and_option_resizes_are_temporary_and_reentry_starts_compact(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 3);
    // Keep all three enlarged headers mounted above the detail editor and Main.
    visual.simulate_resize(size(px(1280.0), px(1000.0)));
    visual.run_until_parked();
    for (track, delta) in [(tracks[0], 40.0), (tracks[1], 80.0)] {
        let edge = bounds(&mut visual, "track-height-resize", track).center();
        drag(&mut visual, edge, point(edge.x, edge.y + px(delta)));
    }
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[22.0; 3]);
    let edge = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(30.0)));
    assert_heights(&mut visual, &tracks, &[44.0, 22.0, 22.0]);
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let edge = bounds(&mut visual, "track-height-resize", tracks[1]).center();
    let to = point(edge.x, edge.y + px(40.0));
    visual.simulate_mouse_down(edge, MouseButton::Left, alt);
    visual.simulate_mouse_move(to, MouseButton::Left, alt);
    assert_heights(&mut visual, &tracks, &[66.0; 3]);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(to, MouseButton::Left, alt);
    assert_heights(&mut visual, &tracks, &[44.0, 22.0, 22.0]);
    let edge = bounds(&mut visual, "track-height-resize", tracks[1]).center();
    let to = point(edge.x, edge.y + px(40.0));
    visual.simulate_mouse_down(edge, MouseButton::Left, alt);
    visual.simulate_mouse_move(to, MouseButton::Left, alt);
    visual.simulate_mouse_up(to, MouseButton::Left, alt);
    assert_heights(&mut visual, &tracks, &[66.0; 3]);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[88.0, 132.0, 44.0]);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[22.0; 3]);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[88.0, 132.0, 44.0]);
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn command_h_overview_defers_to_text_numeric_modal_nested_focus_and_resize_capture(
    cx: &mut TestAppContext,
) {
    cx.update(hex_widgets::bind_numeric_control_keys);
    let (mut visual, editor, tracks) = fixture(cx, 1);
    let track = tracks[0];
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-f cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0]);
    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| {
            assert!(
                view.browser
                    .search
                    .read(cx)
                    .focus_handle()
                    .is_focused(window)
            );
        });
    });
    let name = bounds(&mut visual, "track-name", track).center();
    visual.simulate_click(name, Modifiers::default());
    visual.simulate_keystrokes("cmd-r cmd-h");
    editor.read_with(&visual, |view, _| assert!(view.tracks.name.is_editing()));
    assert_heights(&mut visual, &tracks, &[44.0]);
    visual.simulate_keystrokes("escape");
    super::tempo_input_ui_test::begin(&mut visual);
    visual.simulate_keystrokes("cmd-h");
    editor.update(&mut visual, |view, cx| {
        assert!(view.project_tempo_editing(cx))
    });
    assert_heights(&mut visual, &tracks, &[44.0]);
    visual.simulate_keystrokes("escape");
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| view.midi_editor.focus.focus(window));
    });
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0]);
    focus_workspace(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.persistence.close_prompt_open = true;
        cx.notify();
    });
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0]);
    editor.update(&mut visual, |view, cx| {
        view.persistence.close_prompt_open = false;
        cx.notify();
    });
    focus_workspace(&mut visual, &editor);
    let edge = bounds(&mut visual, "track-height-resize", track).center();
    let to = point(edge.x, edge.y + px(30.0));
    visual.simulate_mouse_down(edge, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[66.0]);
    editor.read_with(&visual, |view, _| assert!(view.track_resize_active()));
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[22.0]);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[66.0]);
}

#[gpui::test]
fn h_enabled_keyboard_owns_note_69_and_release_while_pending_edits_block_overview(
    cx: &mut TestAppContext,
) {
    use super::midi_canvas::creation_tests::{fixture as midi_fixture, pump};
    use hex_session::service::Request;
    let (mut visual, editor, _environment, _) = midi_fixture(cx);
    let track = editor.read_with(&visual, |view, _| view.selected_track.unwrap());
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let edge = bounds(&mut visual, "track-height-resize", track).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(40.0)));
    assert_heights(&mut visual, &[track], &[88.0]);
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("m");
    let before = editor.read_with(&visual, |view, _| view.worker_requests_pending);
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("t").unwrap(),
        is_held: false,
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.worker_requests_pending, before,
            "MIDI note must not add a track"
        );
        let notes: Vec<_> = view.recording.computer_keyboard.physical_notes().collect();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].pitch, 66);
    });
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("t").unwrap(),
    });
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("h").unwrap(),
        is_held: false,
    });
    let input = editor.read_with(&visual, |view, _| {
        assert!(view.recording.computer_keyboard.enabled);
        let notes: Vec<_> = view.recording.computer_keyboard.physical_notes().collect();
        assert_eq!(notes.len(), 1);
        assert_eq!((notes[0].pitch, notes[0].velocity), (69, 100));
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        assert_eq!((input.key_word(9).unwrap() & 255) - 1, 69);
        Arc::clone(input)
    });
    assert_heights(&mut visual, &[track], &[88.0]);
    let original_word = input.key_word(9);
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("h").unwrap(),
        is_held: true,
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.recording.computer_keyboard.physical_notes().count(), 1)
    });
    assert_eq!(
        input.key_word(9),
        original_word,
        "held H must not retrigger"
    );
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("shift-h").unwrap(),
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.recording.computer_keyboard.physical_notes().count(), 0)
    });
    assert_eq!(input.key_word(9), Some(0));
    visual.simulate_keystrokes("m");
    editor.update(&mut visual, |view, _| {
        assert!(!view.recording.computer_keyboard.enabled);
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "pending".into()
            }
        ))));
        assert!(view.edit_pending());
    });
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &[track], &[88.0]);
    pump(&editor, &mut visual);
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &[track], &[22.0]);
    visual.simulate_keystrokes("h");
    assert_heights(&mut visual, &[track], &[44.0]);
}

#[gpui::test]
fn command_h_overview_topology_prunes_both_height_maps_and_generation_restarts_normal_layout(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 2);
    for (track, delta) in [(tracks[0], 40.0), (tracks[1], 80.0)] {
        let edge = bounds(&mut visual, "track-height-resize", track).center();
        drag(&mut visual, edge, point(edge.x, edge.y + px(delta)));
    }
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    let edge = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(17.0)));
    assert_heights(&mut visual, &tracks, &[44.0, 22.0]);
    let project = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.as_ref().clone()
    });
    let mut model = Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            tracks[0],
        )))
        .unwrap();
    install_layout_project(&mut visual, &editor, model.project());
    assert_heights(&mut visual, &[tracks[1]], &[22.0]);
    assert!(model.undo());
    install_layout_project(&mut visual, &editor, model.project());
    // Reappearing stable IDs must not recover either removed height entry.
    assert_heights(&mut visual, &tracks, &[22.0, 22.0]);
    let Created::Track(new) = model
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "new".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    install_layout_project(&mut visual, &editor, model.project());
    let tracks = [tracks[0], tracks[1], new];
    assert_heights(&mut visual, &tracks, &[22.0; 3]);
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0, 132.0, 44.0]);
    visual.simulate_keystrokes("cmd-h");
    let edge = bounds(&mut visual, "track-height-resize", tracks[1]).center();
    drag(&mut visual, edge, point(edge.x, edge.y + px(37.0)));
    assert_heights(&mut visual, &tracks, &[22.0, 66.0, 22.0]);
    editor.update(&mut visual, |view, cx| {
        view.project_generation += 1;
        cx.notify();
    });
    assert_heights(&mut visual, &tracks, &[44.0; 3]);
    focus_workspace(&mut visual, &editor);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[22.0; 3]);
    visual.simulate_keystrokes("cmd-h");
    assert_heights(&mut visual, &tracks, &[44.0; 3]);
}

#[path = "track_layout/capture_tests.rs"]
mod capture_tests;

#[path = "main_track_size_ui_tests.rs"]
mod main_size_tests;

#[gpui::test]
fn arrangement_z_fits_selected_track_span_and_v_restores_both_axes(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = fixture(cx, 12);
    editor.update(&mut visual, |view, cx| {
        view.tracks
            .scroll
            .scroll_to_item(6, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    let resize = bounds(&mut visual, "track-height-resize", tracks[6]).center();
    drag(&mut visual, resize, point(resize.x, resize.y + px(40.0)));
    let before = editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(tracks[7]);
        view.tracks.selection.replace(&tracks[6..8]);
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(tracks[6]),
            end_track: Some(tracks[7]),
            anchor_frame: 48_000,
            end_frame: 96_000,
        });
        view.viewport = Some(super::Viewport {
            start: 24_000,
            length: 192_000,
        });
        view.tracks.scroll.list.scroll_to(gpui::ListOffset {
            item_ix: 2,
            offset_in_item: px(7.0),
        });
        cx.notify();
        (
            view.track_body_height(tracks[6]),
            view.track_body_height(tracks[7]),
            view.main_track_height(),
            view.viewport,
            view.state.as_ref().unwrap().project.snapshot(),
        )
    });
    visual.run_until_parked();
    let scroll = editor.read_with(&visual, |view, _| {
        view.tracks.scroll.list.logical_scroll_top()
    });
    visual.update(|window, cx| editor.update(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let available = view.timeline_caches.arrangement_bounds.unwrap().height;
        let fitted = view.track_height(tracks[6]) + view.track_height(tracks[7]);
        assert!(
            (fitted - available).abs() <= 2.0,
            "selected rows fill the vertical viewport: {fitted} != {available}"
        );
        assert_eq!(view.main_track_height(), before.2);
        assert_eq!(
            view.viewport,
            Some(super::Viewport {
                start: 48_000,
                length: 48_000
            })
        );
        assert_eq!(view.selected_track_ids(), tracks[6..8]);
    });
    let first = bounds(&mut visual, "arrangement-track-header", tracks[6]);
    let last = bounds(&mut visual, "arrangement-track-header", tracks[7]);
    let area = editor.read_with(&visual, |view, _| {
        view.timeline_caches.arrangement_bounds.unwrap()
    });
    assert!((f32::from(first.top()) - area.top).abs() <= 2.0);
    assert!(f32::from(last.bottom()) <= area.top + area.height + 2.0);
    let fit = visual.debug_bounds("arrange-zoom-fit").unwrap();
    visual.simulate_click(fit.center(), Modifiers::default());
    visual.run_until_parked();
    // Resize while fitted, leaving enough room to restore the full 88 px row.
    visual.simulate_resize(size(px(1200.0), px(760.0)));
    visual.run_until_parked();
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.track_body_height(tracks[6]), before.0);
        assert_eq!(view.track_body_height(tracks[7]), before.1);
        assert_eq!(view.main_track_height(), before.2);
        assert_eq!(view.viewport, before.3);
        let restored = view.tracks.scroll.list.logical_scroll_top();
        assert_eq!(
            (restored.item_ix, restored.offset_in_item),
            (scroll.item_ix, scroll.offset_in_item)
        );
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before.4);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    }); // Vertical fitting remains available when time already fits exactly.
    editor.update(&mut visual, |view, cx| {
        view.viewport = Some(super::Viewport {
            start: 48_000,
            length: 48_000,
        });
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            (view.track_height(tracks[6]) + view.track_height(tracks[7])
                - view.timeline_caches.arrangement_bounds.unwrap().height)
                .abs()
                <= 2.0
        );
    });
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.track_body_height(tracks[6]), before.0);
        assert_eq!(view.track_body_height(tracks[7]), before.1);
    });

    // A shorter window must clamp oversized rows while preserving smaller rows.
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    visual.simulate_resize(size(px(1200.0), px(680.0)));
    visual.run_until_parked();
    visual.simulate_keystrokes("z");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let available = view.timeline_caches.arrangement_bounds.unwrap().height;
        assert!(before.1 < available && available < before.0);
        assert_eq!(view.track_body_height(tracks[6]), available);
        assert_eq!(view.track_body_height(tracks[7]), before.1);
        assert_eq!(view.main_track_height(), before.2);
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before.4);
    });
}

#[path = "track_wheel_ui_tests.rs"]
mod wheel_tests;

#[gpui::test]
fn bottom_scroll_keeps_empty_track_space_without_synthetic_tracks(cx: &mut TestAppContext) {
    for count in [2, 30] {
        let (mut visual, editor, tracks) = fixture(cx, count);
        let original = editor.read_with(&visual, |view, _| {
            view.state.as_ref().unwrap().project.snapshot()
        });
        for compact in [false, true] {
            if compact {
                focus_workspace(&mut visual, &editor);
                visual.simulate_keystrokes("cmd-h");
            }
            for (width, height) in [(1200., 800.), (800., 480.)] {
                visual.simulate_resize(size(px(width), px(height)));
                visual.run_until_parked();
                editor.update(&mut visual, |view, cx| {
                    let maximum = view.tracks.scroll.max_offset();
                    view.tracks
                        .scroll
                        .set_offset(point(px(0.), -maximum.height));
                    cx.notify();
                });
                visual.run_until_parked();
                let last = bounds(
                    &mut visual,
                    "arrangement-track-header",
                    *tracks.last().unwrap(),
                );
                editor.read_with(&visual, |view, _| {
                    let viewport = view.tracks.scroll.list.viewport_bounds();
                    let gap = f32::from(viewport.bottom() - last.bottom());
                    let reserve = f32::from(viewport.size.height) * 0.2;
                    assert!(
                        gap >= reserve - 1.,
                        "bottom gap {gap} must retain at least {reserve} pixels"
                    );
                    if view.tracks.scroll.max_offset().height > px(0.) {
                        assert!(
                            (gap - reserve).abs() <= 1.,
                            "scrollable bottom gap must match viewport reserve: {gap} vs {reserve}"
                        );
                    }
                    assert_eq!(view.tracks.scroll.list.item_count(), tracks.len());
                    assert_eq!(view.state.as_ref().unwrap().project.snapshot(), original);
                });
            }
        }
    }
}

#[gpui::test]
fn playback_meter_ticks_update_bars_with_zero_track_header_rebuilds(cx: &mut TestAppContext) {
    use std::collections::BTreeMap;
    use std::sync::atomic::Ordering::Acquire;
    use std::time::{Duration, Instant};

    let (mut visual, editor, tracks) = fixture(cx, 4);
    let project = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let observation =
        Arc::new(hex_engine::PreparedPlaybackObservation::prepare_on_control(&prepared).unwrap());
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let applied = client.status().unwrap().applied_revision.load(Acquire);
    let now = Instant::now();

    editor.update(&mut visual, |view, cx| {
        view.audio = Some(crate::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "meter cache fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audible_playback = Some(super::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: Some(Arc::clone(&observation)),
            audio_revision: applied,
            project_generation: view.project_generation,
            state: Arc::clone(view.state.as_ref().unwrap()),
            prepared_revision: Some(prepared),
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        // Prime initial visible meter slots so subsequent ticks observe live peaks.
        view.tick_track_meters(now);
        cx.notify();
    });
    visual.run_until_parked();

    let baseline_counts: Vec<usize> = editor.read_with(&visual, |view, cx| {
        tracks
            .iter()
            .map(|&id| view.track_header_render_count(id, cx))
            .collect()
    });
    let baseline_epochs: Vec<Option<u64>> = editor.read_with(&visual, |view, cx| {
        tracks
            .iter()
            .map(|&id| view.track_header_epoch(id, cx))
            .collect()
    });
    assert!(
        baseline_counts.iter().all(|&count| count >= 1),
        "all visible track headers must have painted initially: {baseline_counts:?}"
    );

    let fill_selector = |track: TrackId| -> &'static str {
        Box::leak(format!("track-output-meter-{}-left-fill", track.value()).into_boxed_str())
    };
    let hold_selector = |track: TrackId| -> &'static str {
        Box::leak(format!("track-output-meter-{}-left-peak-hold", track.value()).into_boxed_str())
    };
    let clip_selector = |track: TrackId| -> &'static str {
        Box::leak(format!("track-output-meter-{}-left-above", track.value()).into_boxed_str())
    };

    let mut saw_peak_height = px(0.0);
    let mut saw_decayed_height = false;
    let mut saw_clip_cap = false;
    let mut saw_peak_hold = false;

    for tick in 1_u64..=60 {
        let sample = match tick {
            1..=10 => 0.1 + 0.08 * tick as f32,
            11 => 1.5,      // clipping transient
            12..=35 => 0.0, // smooth decay + peak hold
            36..=45 => 0.25 + 0.04 * (tick - 35) as f32,
            _ => 0.0,
        };
        if sample > 0.0 {
            observation
                .track_output_meter(tracks[0])
                .unwrap()
                .observe_track_output(&[[sample, sample * 0.5]]);
            observation
                .track_output_meter(tracks[1])
                .unwrap()
                .observe_track_output(&[[sample * 0.6, sample * 0.3]]);
        }
        let at = now + Duration::from_millis(16 * tick);
        editor.update(&mut visual, |view, cx| {
            view.tick_track_meters(at);
            cx.notify();
        });
        visual.run_until_parked();

        let height = visual
            .debug_bounds(fill_selector(tracks[0]))
            .unwrap()
            .size
            .height;
        if height > saw_peak_height {
            saw_peak_height = height;
        }
        if tick == 35 && height < saw_peak_height {
            saw_decayed_height = true;
        }
        if visual.debug_bounds(clip_selector(tracks[0])).is_some() {
            saw_clip_cap = true;
        }
        if visual.debug_bounds(hold_selector(tracks[0])).is_some() {
            saw_peak_hold = true;
        }
    }

    assert!(
        saw_peak_height > px(10.0),
        "meter fill must visibly rise during playback"
    );
    assert!(
        saw_decayed_height,
        "meter fill must visibly decay on quiet ticks"
    );
    assert!(saw_clip_cap, "clipping peak must light the clip cap");
    assert!(
        saw_peak_hold,
        "active peak must render the peak-hold hairline"
    );

    let after_counts: Vec<usize> = editor.read_with(&visual, |view, cx| {
        tracks
            .iter()
            .map(|&id| view.track_header_render_count(id, cx))
            .collect()
    });
    let after_epochs: Vec<Option<u64>> = editor.read_with(&visual, |view, cx| {
        tracks
            .iter()
            .map(|&id| view.track_header_epoch(id, cx))
            .collect()
    });
    assert_eq!(
        after_counts, baseline_counts,
        "TrackHeaderView must incur 0 rebuilds across 60 consecutive playback meter ticks"
    );
    assert_eq!(
        after_epochs, baseline_epochs,
        "TrackHeaderView epochs must stay unchanged across 60 consecutive playback meter ticks"
    );

    editor.update(&mut visual, |view, _| {
        view.audio.take().unwrap().control.close();
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn per_track_resize_draft_and_rename_do_not_invalidate_unrelated_track_headers(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, tracks) = fixture(cx, 3);
    let counts = |visual: &VisualTestContext| -> Vec<usize> {
        editor.read_with(visual, |view, cx| {
            tracks
                .iter()
                .map(|&id| view.track_header_render_count(id, cx))
                .collect()
        })
    };
    let epochs = |visual: &VisualTestContext| -> Vec<Option<u64>> {
        editor.read_with(visual, |view, cx| {
            tracks
                .iter()
                .map(|&id| view.track_header_epoch(id, cx))
                .collect()
        })
    };

    // 1. Single-row height resize on Track 0 only invalidates Track 0's cache epoch
    // (Tracks 1..2 shift vertically in ListState, but TrackHeaderCache does not bust them).
    let before_resize_epochs = epochs(&visual);
    let handle = bounds(&mut visual, "track-height-resize", tracks[0]).center();
    visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(handle.x, handle.y + px(44.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let during_resize_epochs = epochs(&visual);
    assert!(
        during_resize_epochs[0] > before_resize_epochs[0],
        "resized track header must bump its cache epoch"
    );
    assert_eq!(
        during_resize_epochs[1..],
        before_resize_epochs[1..],
        "unrelated track headers must not have their cache epoch invalidated during single-row height resize"
    );
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(handle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // 2. Track 0 inline rename must not invalidate or rebuild Tracks 1..2.
    let name_center = bounds(&mut visual, "track-name", tracks[0]).center();
    visual.simulate_click(name_center, Modifiers::default());
    visual.run_until_parked();
    let before_rename_epochs = epochs(&visual);
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(
        editor.read_with(&visual, |view, _| view.tracks.name.is_editing()),
        "cmd-r on focused track header must enter inline rename mode"
    );
    let after_open_rename_counts = counts(&visual);
    for key in ["a", "b", "c"] {
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
    }
    let during_rename = counts(&visual);
    let during_rename_epochs = epochs(&visual);
    assert!(
        during_rename[0] > after_open_rename_counts[0],
        "track being renamed must rebuild while typing"
    );
    assert_eq!(
        during_rename_epochs[1..],
        before_rename_epochs[1..],
        "unrelated track header epochs must stay unchanged while renaming Track 0"
    );
    assert_eq!(
        during_rename[1..],
        after_open_rename_counts[1..],
        "unrelated track headers must incur 0 rebuilds while typing Track 0's new name"
    );
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();

    // 3. Track 0 gain drag (active pending draft) must not invalidate or rebuild Tracks 1..2.
    let before_gain_epochs = epochs(&visual);
    let volume = bounds(&mut visual, "track-volume", tracks[0]).center();
    visual.simulate_mouse_down(volume, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let after_down_counts = counts(&visual);
    for step in 1..=5 {
        visual.simulate_mouse_move(
            point(volume.x, volume.y - px(4.0 * step as f32)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
    }
    let during_gain_counts = counts(&visual);
    let during_gain_epochs = epochs(&visual);
    assert!(
        during_gain_epochs[0] > before_gain_epochs[0],
        "track with active volume draft must bypass cache"
    );
    assert!(
        during_gain_counts[0] > after_down_counts[0],
        "track with active volume draft must rebuild across drag ticks"
    );
    assert_eq!(
        during_gain_epochs[1..],
        before_gain_epochs[1..],
        "unrelated track header epochs must stay unchanged during Track 0 volume drag"
    );
    assert_eq!(
        during_gain_counts[1..],
        after_down_counts[1..],
        "unrelated track headers must incur 0 rebuilds across Track 0 volume drag ticks"
    );
    visual.simulate_mouse_up(volume, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
}
