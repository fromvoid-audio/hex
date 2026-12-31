use super::{EditorMode, clip_drag_ui_test};
use gpui::{AppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use hex_project::Command;
use hex_session::{CachedPeak, CachedWaveform, service::ViewState};
use std::{collections::BTreeMap, sync::Arc};

#[gpui::test]
fn audio_event_body_repaints_time_while_the_header_moves_the_selected_range(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let (handle, editor, _, clip) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    let tab = visual.debug_bounds("audio-events-tab").unwrap();
    let split = visual.debug_bounds("audio-event-split").unwrap();
    let zoom = visual.debug_bounds("audio-zoom-fit").unwrap();
    assert_eq!(tab.center().y, split.center().y);
    assert_eq!(tab.center().y, zoom.center().y);
    assert!(tab.right() < split.left() && split.right() < zoom.left());
    let area = visual.debug_bounds("audio-events-waveform").unwrap();
    let title = visual.debug_bounds("audio-event-1-active").unwrap();
    let at = |x, y| point(area.left() + area.size.width * x, y);
    let body = area.top() + area.size.height * 0.8;
    let below = title.bottom();
    let header = title.center().y;
    let drag = |visual: &mut VisualTestContext, from, to| {
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    drag(&mut visual, at(0.25, below), at(0.75, below));
    assert!(
        visual.debug_bounds("audio-event-time-selection").is_some(),
        "event body must paint a range without relying on the ruler"
    );
    let rail = visual.debug_bounds("audio-event-range-handle").unwrap();
    assert_eq!((rail.top(), rail.bottom()), (title.top(), title.bottom()));
    for (position, hovered) in [
        (at(0.5, body), false),
        (at(0.5, header), true),
        (at(0.5, below), false),
    ] {
        visual.simulate_mouse_move(position, None, Modifiers::default());
        visual.run_until_parked();
        let fill = visual.rendered_background("audio-event-range-handle");
        if hovered {
            assert_eq!(
                fill,
                Some(
                    gpui::Hsla::from(gpui::rgb(crate::theme::color_in(
                        &visual,
                        crate::theme::PaletteRole::Text
                    )))
                    .opacity(crate::theme::TIME_SELECTION_OPACITY)
                    .into()
                ),
                "the selected range header must light up on hover"
            );
            assert_eq!(
                visual.rendered_cursor_style(),
                Some(gpui::CursorStyle::OpenHand)
            );
        } else {
            assert!(
                fill.is_none(),
                "lower paint region must not highlight the grab handle"
            );
        }
    }
    editor.read_with(cx, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "painting a range must not move audio"
        )
    });
    visual.simulate_keystrokes("cmd-4"); // local snap off; main Arrangement grid is unchanged.
    for (from, to, y) in [(0.35, 0.55, below), (0.65, 0.4, body)] {
        drag(&mut visual, at(from, y), at(to, y));
        let selection = visual.debug_bounds("audio-event-time-selection").unwrap();
        assert!((selection.left() - at(from.min(to), y).x).abs() < px(2.0));
        assert!((selection.right() - at(from.max(to), y).x).abs() < px(2.0));
        editor.read_with(cx, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none())
        });
    }
    drag(&mut visual, at(0.5, header), at(0.6, header));
    editor.read_with(cx, |view, _| {
        assert!(
            matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    clip: id,
                    operation: hex_project::AudioEventEdit::PlaceRange { start, end, destination, .. },
                }) if id == clip && start < end && i128::from(destination) > i128::from(start)
            ),
            "the header must move the selected range right, got {:?}",
            view.test_probes.last_enqueued_edit
        );
        assert_eq!(
            view.timeline_nav.snap_grid,
            super::musical_time::SnapGrid::Adaptive
        );
    });
}

#[gpui::test]
fn audio_event_header_edges_trim_leading_and_trailing_boundaries(cx: &mut TestAppContext) {
    for leading in [true, false] {
        let (handle, editor, _, clip) = audio_detail_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        let area = visual.debug_bounds("audio-events-waveform").unwrap();
        let original = editor.read_with(cx, |view, _| {
            *view
                .state
                .as_ref()
                .unwrap()
                .project
                .clip(clip)
                .unwrap()
                .editable_audio_events()
                .unwrap()
                .events
                .first()
                .unwrap()
        });
        let y = visual.debug_bounds("audio-event-1").unwrap().top() + px(8.0);
        let down = point(
            if leading {
                area.left() + px(2.0)
            } else {
                area.right() - px(2.0)
            },
            y,
        );
        let up = point(
            area.left() + area.size.width * if leading { 0.2 } else { 0.8 },
            y,
        );
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        editor.read_with(cx, |view, _| assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(), Some(hex_project::ClipCommand::EditAudioEvents {
            clip: id, operation: hex_project::AudioEventEdit::Trim { event, start, end },
        }) if id == clip && event == original.id && if leading { start > original.start && end == original.end } else { start == original.start && end < original.end })));
    }
}

#[gpui::test]
fn midi_clip_view_toggle_preserves_selection_and_moves_focus_out_of_hidden_roll(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let (project, track, _, clip) = clip_drag_ui_test::midi_project();
    let note = project
        .midi_source(clip)
        .and_then(|source| source.notes().first())
        .expect("fixture note")
        .id();
    let (handle, editor) = clip_drag_ui_test::editor_window(cx, project, Arc::default());
    cx.update_window(handle, |_, window, window_cx| {
        editor.update(window_cx, |view, cx| {
            view.selected_track = Some(track);
            view.selected_clip = Some(clip);
            view.midi_editor.selection.set_single(note);
            view.midi_editor.marquee = Some(
                super::midi_selection::Marquee::begin(
                    super::midi_selection::MarqueeContext {
                        scene: super::midi_scene::SceneKey {
                            generation: view.project_generation,
                            revision: view.state.as_ref().unwrap().revision,
                            clip,
                            beat_start: view.midi_editor.piano_beat_start,
                            beat_span: view.midi_editor.piano_beat_span.raw(),
                            pitch: view.midi_editor.piano_pitch,
                        },
                        bounds: super::midi_stroke::CanvasBounds {
                            x: 0.0,
                            y: 0.0,
                            width: 10.0,
                            height: 10.0,
                        },
                        selection_epoch: view.midi_editor.selection.epoch(),
                    },
                    [1.0, 1.0],
                    false,
                    &view.midi_editor.selection,
                )
                .expect("valid fixture marquee"),
            );
            view.midi_editor.focus.focus(window);
            view.audio_detail.clip_view_open = true;
            cx.notify();
        });
    })
    .expect("focus midi editor");
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(900.), px(800.)));
    visual.run_until_parked();
    let inspector = visual.debug_bounds("midi-source-controls").unwrap();
    let extent = visual
        .debug_bounds("extend source extent by one midi grid step")
        .unwrap();
    let loop_end = visual
        .debug_bounds("move retained scope end later by one midi grid step")
        .unwrap();
    assert_eq!(extent.right(), loop_end.right());
    assert!(loop_end.right() <= inspector.right());
    let toolbar = visual.debug_bounds("midi-editor-toolbar").unwrap();
    let step = visual.debug_bounds("toggle step entry · enable computer keyboard with m · hold notes and press right · no notes inserts a rest").unwrap();
    assert!(toolbar.contains(&step.center()));
    for id in ["show step sequencer", "fold notes"] {
        assert!(
            toolbar.contains(&visual.debug_bounds(id).unwrap().center()),
            "{id}"
        );
    }
    visual.simulate_mouse_down(step.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(step.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(view.midi_editor.step.enabled));
    assert!(visual.debug_bounds("midi-note-roll").is_some());
    // Selection actions stay in the inspector while a narrow tool strip scrolls independently.
    let delete = "delete selected note · backspace";
    assert!(inspector.contains(&visual.debug_bounds(delete).unwrap().center()));
    visual.simulate_resize(gpui::size(px(660.), px(800.)));
    visual.run_until_parked();
    let toolbar = visual.debug_bounds("midi-editor-toolbar").unwrap();
    let octave = "raise piano roll pitch range";
    let before = visual.debug_bounds(octave).unwrap();
    assert!(before.right() > toolbar.right());
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: toolbar.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(-400.), px(0.))),
        ..Default::default()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(octave).unwrap().left() < before.left());
    assert!(
        visual
            .debug_bounds("midi-source-controls")
            .unwrap()
            .contains(&visual.debug_bounds(delete).unwrap().center())
    );
    visual.simulate_resize(gpui::size(px(900.), px(800.)));
    visual.run_until_parked();
    let open_panel = visual.debug_bounds("clip-view").expect("open detail panel");
    assert!(f32::from(open_panel.size.height) >= 213.0);

    let toggle = visual
        .debug_bounds("clip-view-toggle")
        .expect("clip view toggle");
    let toggle_point = point(toggle.center().x, toggle.center().y);
    visual.simulate_mouse_down(toggle_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(toggle_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            !view.audio_detail.clip_view_open,
            "toggle click should hide detail"
        )
    });
    let collapsed_panel = visual
        .debug_bounds("clip-view")
        .expect("collapsed detail panel");
    assert!(f32::from(collapsed_panel.size.height) < f32::from(open_panel.size.height));
    editor.read_with(cx, |view, _| {
        assert_eq!(view.selected_clip, Some(clip));
        assert_eq!(view.midi_editor.selection.primary(), Some(note));
        assert!(!view.audio_detail.clip_view_open);
        assert!(view.midi_editor.marquee.is_none());
    });
    cx.update_window(handle, |_, window, cx| {
        editor.read_with(cx, |view, _| {
            assert!(!view.midi_editor.focus.is_focused(window))
        });
    })
    .expect("read editor focus");

    visual.simulate_keystrokes("right");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.midi_editor.selection.primary(), Some(note));
        assert!(!matches!(
            (view.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_midi())
                .cloned(),
            Some(
                hex_project::MidiCommand::UpdateMidiNote { .. }
                    | hex_project::MidiCommand::UpdateMidiNotes { .. }
            )
        ));
    });

    let toggle = visual
        .debug_bounds("clip-view-toggle")
        .expect("collapsed toggle");
    let toggle_point = point(toggle.center().x, toggle.center().y);
    visual.simulate_mouse_down(toggle_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(toggle_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let reopened_panel = visual
        .debug_bounds("clip-view")
        .expect("reopened detail panel");
    assert_eq!(reopened_panel.size.height, open_panel.size.height);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.selected_clip, Some(clip));
        assert_eq!(view.midi_editor.selection.primary(), Some(note));
        assert!(view.audio_detail.clip_view_open);
    });
}

pub(super) fn audio_detail_fixture(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    gpui::Entity<super::EditorView>,
    hex_project::TrackId,
    hex_project::ClipId,
) {
    let (project, track, _, clip) = clip_drag_ui_test::audio_project();
    let asset = project.clip(clip).expect("clip").asset();
    let peaks = Arc::new(
        CachedWaveform::from_peaks(
            96_000,
            vec![
                [
                    CachedPeak {
                        min: -0.6,
                        max: 0.7
                    },
                    CachedPeak {
                        min: -0.4,
                        max: 0.5
                    },
                ];
                64
            ],
        )
        .expect("cached peaks"),
    );
    let (handle, editor) = clip_drag_ui_test::editor_window(cx, project.clone(), Arc::default());
    editor.update(cx, |view, window_cx| {
        let mut waveforms = BTreeMap::new();
        waveforms.insert(asset, peaks);
        view.state = Some(Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::new(project),
            waveforms: Arc::new(waveforms),
            source_overviews: Default::default(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Arc::new(Default::default()),
            gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
            timeline_frames: 384_000,
            can_undo: false,
            can_redo: false,
            revision: 1,
            unsaved: false,
            document_path: None,
        }));
        view.mode = EditorMode::Arrangement;
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.audio_detail.clip_view_open = true;
        window_cx.notify();
    });
    (handle, editor, track, clip)
}

#[gpui::test]
fn audio_inspector_reflows_around_the_waveform(cx: &mut TestAppContext) {
    let (handle, _, _, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (width, wide) in [(1600., true), (880., false), (1600., true)] {
        visual.simulate_resize(gpui::size(px(width), px(800.)));
        visual.run_until_parked();
        let sidebar = visual.debug_bounds("arrangement-audio-controls").unwrap();
        let title = visual.debug_bounds("audio-clip-title").unwrap();
        let toolbar = visual.debug_bounds("audio-editor-toolbar").unwrap();
        let gain = visual.debug_bounds("audio-clip-gain").unwrap();
        let position = visual.debug_bounds("audio-clip-position").unwrap();
        let end = visual.debug_bounds("audio-clip-sourceend").unwrap();
        assert!(
            end.right() <= sidebar.right() && end.bottom() <= sidebar.bottom(),
            "source out {end:?} outside {sidebar:?}"
        );
        assert!(position.size.width >= px(84.), "timing value {position:?}");
        assert_eq!(position.left(), end.left());
        assert_eq!(position.right(), end.right());
        assert!(
            visual
                .debug_bounds("audio-clip-position-bar-fill")
                .is_none()
        );
        assert_eq!(title.center().y, toolbar.center().y);
        assert!(toolbar.left() >= sidebar.right());
        if wide {
            assert!(position.left() > gain.right());
            let grid = visual.debug_bounds("audio-event-grid").unwrap();
            let fit = visual.debug_bounds("audio-zoom-fit").unwrap();
            assert!(grid.left() > toolbar.center().x && fit.right() <= toolbar.right());
            let back = visual.debug_bounds("audio-zoom-back").unwrap();
            assert!(
                back.right() <= toolbar.right(),
                "{back:?} outside {toolbar:?}"
            );
        } else {
            assert!(position.top() >= gain.bottom());
            assert!(toolbar.size.width > sidebar.size.width);
        }
    }
}

#[gpui::test]
fn selected_arrangement_audio_shows_left_controls_ruler_and_stereo_waveform(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, _) = audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        view.audio_detail.event.source_view = true;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let controls = visual
        .debug_bounds("arrangement-audio-controls")
        .expect("audio controls column");
    let waveform = visual
        .debug_bounds("arrangement-audio-waveform")
        .expect("detailed waveform panel");
    let ruler = visual
        .debug_bounds("arrangement-audio-time-ruler")
        .expect("source time ruler");
    let play_start = visual
        .debug_bounds("audio-clip-playstart-value")
        .expect("actual play-start value");
    assert!(f32::from(controls.size.width) > 0.0);
    assert!(f32::from(waveform.size.width) > 0.0);
    assert!(f32::from(waveform.size.height) > 0.0);
    assert!(f32::from(ruler.size.width) > 0.0);
    assert!(f32::from(play_start.size.width) > 0.0);
    assert!(visual.debug_bounds("source-start-marker").is_some());
    assert!(visual.debug_bounds("play-start-marker").is_some());

    // The space beside warp and loop must not issue a timing conversion.
    let warp = visual.debug_bounds("audio-clip-warp-toggle").unwrap();
    let looping = visual.debug_bounds("audio-clip-loop-toggle").unwrap();
    assert!(warp.right() < looping.left());
    let blank = point(controls.right() - px(30.0), looping.center().y);
    assert!(blank.x > looping.right());
    visual.simulate_click(blank, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn open_clip_detail_keeps_its_body_height_after_selection_is_removed(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let populated = visual
        .debug_bounds("clip-view")
        .expect("populated detail pane");

    editor.update(cx, |view, window_cx| {
        view.selected_clip = None;
        window_cx.notify();
    });
    visual.run_until_parked();

    let empty = visual.debug_bounds("clip-view").expect("empty detail pane");
    let empty_body = visual
        .debug_bounds("clip-detail-empty")
        .expect("truthful empty detail body");
    assert_eq!(empty.size.height, populated.size.height);
    assert!(f32::from(empty_body.size.height) >= 213.0);
    editor.read_with(cx, |view, _| {
        assert!(
            view.audio_detail.clip_view_open,
            "losing a selection does not close the pane"
        );
        assert!(
            !view.device_panel.active,
            "empty clip context stays truthful"
        );
    });
}

#[gpui::test]
fn clip_focus_after_a_return_routes_mute_to_the_clip_track(cx: &mut TestAppContext) {
    use clip_drag_ui_test::{pump_move, upper_rail_owned_fixture};
    let (_files, handle, editor) = upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    visual.update(|window, _| window.activate_window());
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(hex_session::service::Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: "reverb".into()
                },
            )))
        );
    });
    pump_move(&editor, &mut visual);
    let (clip, bus) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        (
            project.tracks()[0].clips()[0].id(),
            project.return_tracks()[0].id(),
        )
    });
    let click = |visual: &mut VisualTestContext, selector: String| {
        let at = visual
            .debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap()
            .center();
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual, format!("return-track-focus-{}", bus.value()));
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.session_grid.focused_return, Some(bus))
    });
    click(&mut visual, format!("clip-drag-surface-{}", clip.value()));
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_clip, Some(clip))
    });
    for (keys, muted) in [("\\", true), ("cmd-z", false)] {
        visual.simulate_keystrokes(keys);
        pump_move(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            assert!(
                !project.return_tracks()[0].muted(),
                "return must stay audible"
            );
            assert_eq!(project.tracks()[0].muted(), muted);
        });
    }
}

#[gpui::test]
fn explicit_clip_and_track_focus_switch_detail_without_changing_pane_visibility(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, clip) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let track_selector = Box::leak(format!("track-name-{}", track.value()).into_boxed_str());
    let track_name = visual
        .debug_bounds(track_selector)
        .expect("focused track name");
    let track_point = point(track_name.center().x, track_name.center().y);
    visual.simulate_mouse_down(track_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(track_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.active, "track focus selects devices");
        assert!(
            view.audio_detail.clip_view_open,
            "track focus keeps the pane open"
        );
        assert_eq!(view.selected_track, Some(track));
        assert_eq!(
            view.selected_clip, None,
            "track focus clears stale clip selection"
        );
    });
    assert!(visual.debug_bounds("device-panel").is_some());

    let clip_selector = Box::leak(format!("clip-drag-surface-{}", clip.value()).into_boxed_str());
    let clip_bounds = visual
        .debug_bounds(clip_selector)
        .expect("arrangement clip header");
    let clip_point = point(clip_bounds.center().x, clip_bounds.center().y);
    visual.simulate_mouse_down(clip_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(clip_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            !view.device_panel.active,
            "clip focus returns to clip details"
        );
        assert!(
            view.audio_detail.clip_view_open,
            "clip focus keeps the pane open"
        );
        assert_eq!(view.selected_clip, Some(clip));
    });
    assert!(visual.debug_bounds("audio-events-waveform").is_some());

    let toggle = visual
        .debug_bounds("clip-view-toggle")
        .expect("detail toggle");
    let toggle_point = point(toggle.center().x, toggle.center().y);
    visual.simulate_mouse_down(toggle_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(toggle_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(!view.audio_detail.clip_view_open));

    let track_name = visual
        .debug_bounds(track_selector)
        .expect("track name while closed");
    let track_point = point(track_name.center().x, track_name.center().y);
    visual.simulate_mouse_down(track_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(track_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.active);
        assert!(
            !view.audio_detail.clip_view_open,
            "automatic mode change does not reopen a closed pane"
        );
    });
    let toggle = visual
        .debug_bounds("clip-view-toggle")
        .expect("closed detail toggle");
    let toggle_point = point(toggle.center().x, toggle.center().y);
    visual.simulate_mouse_down(toggle_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(toggle_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(
            view.audio_detail.clip_view_open,
            "explicit reopen remains available"
        );
        assert!(
            view.device_panel.active,
            "reopen uses the most recent track focus"
        );
    });
    assert!(visual.debug_bounds("device-panel").is_some());
}

#[gpui::test]
fn command_palette_opens_the_selected_track_chain_from_a_collapsed_detail_pane(
    cx: &mut TestAppContext,
) {
    use super::device_panel::DevicePanelOwner;

    cx.update(super::bind_editor_keys);
    let (handle, editor, track, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let focus = editor.read_with(&visual, |view, _| view.focus.clone());
    visual.update(|window, _| {
        window.activate_window();
        focus.focus(window);
    });
    for mode in [EditorMode::Arrangement, EditorMode::Session] {
        editor.update(&mut visual, |view, cx| {
            view.mode = mode;
            view.device_panel.active = false;
            view.audio_detail.clip_view_open = false;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("device-panel").is_none());

        visual.simulate_keystrokes("cmd-shift-p");
        visual.simulate_input("device chain");
        visual.simulate_keystrokes("enter");
        assert!(visual.debug_bounds("device-panel").is_some());
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.device_panel.owner,
                Some(DevicePanelOwner::Track(track))
            );
            assert_eq!(view.selected_track, Some(track));
        });
    }
}

#[gpui::test]
fn backtick_toggles_record_with_editor_text_or_no_focus(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let (handle, editor, _, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let focus = editor.update(&mut visual, |view, _| {
        view.settings.playback.preferences.start_playback_on_record = false;
        view.audio_detail.clip_view_open = false;
        view.focus.clone()
    });
    visual.update(|window, _| {
        window.activate_window();
        focus.focus(window);
    });
    for mode in [EditorMode::Arrangement, EditorMode::Session] {
        editor.update(&mut visual, |view, cx| {
            view.mode = mode;
            cx.notify();
        });
        visual.run_until_parked();
        for enabled in [true, false] {
            visual.simulate_keystrokes("`");
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.recording.mode.normal_record_enabled(), enabled);
                assert!(!view.audio_detail.clip_view_open);
            });
        }
    }

    visual.simulate_keystrokes("cmd-f");
    visual.simulate_keystrokes("a ` b");
    editor.read_with(&visual, |view, cx| {
        assert!(!view.audio_detail.clip_view_open);
        assert_eq!(view.browser.search.read(cx).text(), "ab");
        assert!(view.recording.mode.normal_record_enabled());
    });
    visual.update(|window, _| window.blur());
    visual.run_until_parked();
    visual.simulate_keystrokes("`");
    editor.read_with(&visual, |view, _| {
        assert!(!view.recording.mode.normal_record_enabled());
    });
}

#[gpui::test]
fn native_device_panel_renders_registered_controls_and_routes_chain_actions(
    cx: &mut TestAppContext,
) {
    use super::device_panel::tests::{
        actor_editor_window, actor_native_effect_fixture, pump_until, receive_service_event,
    };
    let catalog = hex_engine::native_device_catalog().unwrap();
    let entry = catalog
        .iter()
        .find(|entry| entry.type_id == hex_devices::utility::UTILITY_TYPE_ID)
        .unwrap();
    let (service, _, track, device_id) = actor_native_effect_fixture(entry.type_id);
    service
        .submit(hex_session::service::Request::AddNativeDevice {
            track,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(entry.type_id),
            before: None,
        })
        .unwrap();
    let event = receive_service_event(&service);
    assert!(event.error.is_none());
    let project_track = event.state.project.track(track).unwrap();
    let instrument_id = project_track.instrument().unwrap().id();
    let second_device_id = project_track.devices()[1].id();
    let parameter_id = entry.parameters[0].id;
    let (handle, editor) = actor_editor_window(cx, service, event.state, track);
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = false;
        view.audio_detail.clip_view_open = true;
        view.mode = EditorMode::Session;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("clip-detail-tab").is_some());
    assert!(visual.debug_bounds("device-detail-tab").is_some());
    editor.read_with(cx, |view, _| assert!(!view.device_panel.active));
    let tab = visual
        .debug_bounds("device-detail-tab")
        .expect("device tab");
    let tab_point = point(tab.center().x, tab.center().y);
    visual.simulate_mouse_down(tab_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(tab_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let panel = visual.debug_bounds("device-panel").expect("device panel");
    assert_eq!(
        panel.size.height,
        px(super::device_panel::DEVICE_PANEL_HEIGHT)
    );
    assert!(visual.debug_bounds("device-panel-header").is_none());
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("device-{}-add-after-trigger", device_id.value()).into_boxed_str(),
            ))
            .is_some()
    );
    let chain = visual
        .debug_bounds("device-chain-scroll")
        .expect("device chain viewport");
    let instrument_card = visual
        .debug_bounds(Box::leak(
            format!("instrument-device-{}", instrument_id.value()).into_boxed_str(),
        ))
        .expect("instrument card");
    let effect_card = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", device_id.value()).into_boxed_str(),
        ))
        .expect("effect card");
    assert_eq!(instrument_card.size.height, chain.size.height - px(6.0));
    assert_eq!(effect_card.size.height, instrument_card.size.height);
    // Each card ends in the 11px passive stereo output meter.
    assert_eq!(
        instrument_card.size.width,
        px(286.0 + hex_widgets::DEVICE_FRAME_HEADER_WIDTH + 11.0)
    );
    assert_eq!(
        effect_card.size.width,
        px(144.0 + hex_widgets::DEVICE_FRAME_HEADER_WIDTH + 11.0)
    );
    assert!(
        instrument_card.origin.x < effect_card.origin.x,
        "instrument is first"
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("instrument-replace-{}", instrument_id.value()).into_boxed_str()
            ))
            .is_some()
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("instrument-remove-{}", instrument_id.value()).into_boxed_str()
            ))
            .is_some()
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("device-up-{}", instrument_id.value()).into_boxed_str()
            ))
            .is_none(),
        "instruments do not show serial reorder controls"
    );
    editor.read_with(cx, |view, _| {
        assert!(
            !view.device_panel.has_control_for(instrument_id),
            "the analytic sine instrument exposes no parameter controls"
        );
    });
    let parameter_selector = Box::leak(
        format!(
            "device-{}-parameter-{}",
            device_id.value(),
            parameter_id.value()
        )
        .into_boxed_str(),
    );
    assert!(
        visual.debug_bounds(parameter_selector).is_some(),
        "generic parameter control should render"
    );

    // The headphones are the last control in the panel.
    let last_control_selector =
        Box::leak(format!("utility-bass-mono-audition-{}", device_id.value()).into_boxed_str());
    let device_body = visual
        .debug_bounds(Box::leak(
            format!("device-body-{}", device_id.value()).into_boxed_str(),
        ))
        .expect("bounded device controls viewport");
    let last_control = visual
        .debug_bounds(last_control_selector)
        .expect("last utility control is rendered");
    assert!(
        last_control.origin.y >= device_body.origin.y
            && last_control.origin.y + last_control.size.height
                <= device_body.origin.y + device_body.size.height,
        "the compact Utility panel keeps its final control visible in the fixed body viewport"
    );

    // Reordering is title-drag-only after removing the header arrow buttons.
    // Perform this before the recorder fixture queues other canonical edits;
    // production drag refusal while a prior edit is pending remains enforced.
    let second_title = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", second_device_id.value()).into_boxed_str(),
        ))
        .expect("second draggable device title");
    let first_target = visual
        .debug_bounds(Box::leak(
            format!("device-drop-card-{}", device_id.value()).into_boxed_str(),
        ))
        .expect("first device insertion target");
    visual.simulate_mouse_down(
        second_title.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(
        point(second_title.center().x + px(12.0), second_title.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    let landing = point(first_target.left() + px(8.0), first_target.center().y);
    visual.simulate_mouse_move(landing, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(landing, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let request = view
            .test_probes
            .last_enqueued_native_device_drop
            .expect("title reorders the second device left");
        assert_eq!(request.project_generation, view.project_generation);
        assert_eq!(request.revision, view.state.as_ref().unwrap().revision);
        assert_eq!(request.track, track);
        assert_eq!(request.before, Some(device_id));
        assert_eq!(request.replace, None);
        assert!(
            matches!(request.source, hex_session::service::NativeDeviceDropSource::Existing {
            device, class: hex_engine::NativeDeviceClass::Effect, type_id,
        } if device == second_device_id && type_id == entry.type_id)
        );
        assert!(view.device_panel.active_native_drag.is_none());
    });

    pump_until(&editor, cx, |view| !view.edit_pending());
    visual.run_until_parked();
    let effect_before_menu = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", device_id.value()).into_boxed_str(),
        ))
        .unwrap();
    let panel_before_menu = visual.debug_bounds("device-panel").expect("device panel");
    let chain_before_menu = visual
        .debug_bounds("device-chain-scroll")
        .expect("device chain viewport");
    super::device_panel::reveal_and_click_add_after(&editor, &mut visual, device_id);
    assert!(visual.debug_bounds("device-add-menu").is_some());
    let panel_with_menu = visual.debug_bounds("device-panel").expect("device panel");
    let chain_with_menu = visual
        .debug_bounds("device-chain-scroll")
        .expect("device chain viewport");
    let instrument_with_menu = visual
        .debug_bounds(Box::leak(
            format!("instrument-device-{}", instrument_id.value()).into_boxed_str(),
        ))
        .expect("instrument frame with menu");
    let effect_with_menu = visual
        .debug_bounds(Box::leak(
            format!("effect-device-{}", device_id.value()).into_boxed_str(),
        ))
        .expect("effect frame with menu");
    assert_eq!(panel_before_menu, panel_with_menu);
    assert_eq!(chain_before_menu, chain_with_menu);
    assert_eq!(instrument_card, instrument_with_menu);
    assert_eq!(effect_before_menu, effect_with_menu);
    let add_utility_selector = Box::leak(
        format!("add-native-effect-{}", entry.type_id.as_str().unwrap()).into_boxed_str(),
    );
    let add_utility = visual
        .debug_bounds(add_utility_selector)
        .expect("registered utility add action");
    let click_point = point(add_utility.center().x, add_utility.center().y);
    visual.simulate_mouse_down(click_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.test_probes.last_enqueued_native_device_add,
            Some((track, hex_engine::NativeDeviceClass::Effect, entry.type_id)),
            "add menu dispatches the registered class and type to the selected track"
        );
    });

    pump_until(&editor, cx, |view| !view.edit_pending());
    visual.run_until_parked();
    let sine =
        hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Instrument)
            .expect("instrument catalog")
            .into_iter()
            .find(|entry| entry.type_id == hex_engine::DeviceTypeId::from_static("hex.test.sine"))
            .expect("registered sine instrument");
    let replace =
        Box::leak(format!("instrument-replace-{}", instrument_id.value()).into_boxed_str());
    let replace = visual
        .debug_bounds(replace)
        .expect("replace instrument action");
    let click_point = point(replace.center().x, replace.center().y);
    visual.simulate_mouse_down(click_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let search_type = sine.type_id.as_str().unwrap();
    visual.simulate_input(search_type);
    visual.run_until_parked();
    let add_sine = Box::leak(
        format!("add-native-instrument-{}", sine.type_id.as_str().unwrap()).into_boxed_str(),
    );
    let add_sine = visual
        .debug_bounds(add_sine)
        .expect("registered sine replace action");
    let list = visual.debug_bounds("device-picker-list").unwrap();
    assert!(
        list.contains(&add_sine.center()),
        "instrument result must be inside the visible list: {add_sine:?} in {list:?}"
    );
    let click_point = add_sine.center();
    visual.simulate_mouse_down(click_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.test_probes.last_enqueued_native_device_replace,
            Some((
                instrument_id,
                hex_engine::NativeDeviceClass::Instrument,
                sine.type_id,
            )),
            "replace action targets the stable instrument ID and its explicit class"
        );
    });

    pump_until(&editor, cx, |view| !view.edit_pending());
    visual.run_until_parked();
    let bypass_selector =
        Box::leak(format!("device-bypass-{}", device_id.value()).into_boxed_str());
    let bypass = visual.debug_bounds(bypass_selector).expect("bypass action");
    let click_point = point(bypass.center().x, bypass.center().y);
    visual.simulate_mouse_down(click_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_device()).cloned(),
            Some(hex_project::DeviceCommand::ToggleDeviceBypass { device }) if device == device_id
        ));
    });

    pump_until(&editor, cx, |view| !view.edit_pending());
    visual.run_until_parked();
    let remove_selector =
        Box::leak(format!("device-remove-{}", device_id.value()).into_boxed_str());
    let remove = visual
        .debug_bounds(remove_selector)
        .expect("remove first device");
    let click_point = point(remove.center().x, remove.center().y);
    visual.simulate_mouse_down(click_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    // The test editor only records commands. Apply the committed removal to its
    // view snapshot so the next render no longer contains this device.
    pump_until(&editor, cx, |view| {
        !view.edit_pending()
            && view
                .state
                .as_ref()
                .unwrap()
                .project
                .device(device_id)
                .is_none()
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds(remove_selector).is_none(),
        "removed device selector must not retain bounds from the previous frame"
    );
    assert!(
        visual
            .debug_bounds(Box::leak(
                format!("effect-device-{}", device_id.value()).into_boxed_str()
            ))
            .is_none(),
        "removed device frame must not remain in rendered debug bounds"
    );
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_device()).cloned(),
            Some(hex_project::DeviceCommand::RemoveDevice(device)) if device == device_id
        ));
    });

    let tab = visual.debug_bounds("clip-detail-tab").expect("clip tab");
    let tab_point = point(tab.center().x, tab.center().y);
    visual.simulate_mouse_down(tab_point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(tab_point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(!view.device_panel.active));
}

#[gpui::test]
fn status_slots_keep_layout_stable_while_edits_and_work_switch_pending(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = |visual: &mut VisualTestContext, selector| {
        visual.debug_bounds(selector).expect("status slot bounds")
    };
    assert!(
        visual.debug_bounds("editor-revision-status").is_none(),
        "internal revision telemetry stays out of the bottom status bar"
    );
    assert!(
        visual.debug_bounds("editor-audio-diagnostics").is_none(),
        "healthy audio omits internal diagnostics from the bottom status bar"
    );
    assert!(
        visual.debug_bounds("editor-activity-status").is_none(),
        "idle status bar omits empty activity slot"
    );
    let title = bounds(&mut visual, "project-title-label");
    let before = [
        bounds(&mut visual, "editor-unsaved-status"),
        bounds(&mut visual, "controller-input-menu"),
        bounds(&mut visual, "output-meter"),
    ];
    assert!(before[0].left() >= title.right());
    editor.update(cx, |view, cx| {
        view.worker_requests_pending = 1;
        view.persistence.export_pending = true;
        view.persistence.saving_project = true;
        view.error = Some("audio device is unavailable".into());
        view.audio_pub.applied_project_revision = Some(0);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("editor-activity-status").is_some(),
        "active export/save/pending work surfaces compact activity badge"
    );
    let after = [
        bounds(&mut visual, "editor-unsaved-status"),
        bounds(&mut visual, "controller-input-menu"),
        bounds(&mut visual, "output-meter"),
    ];
    for (before, after) in before.iter().zip(after.iter()) {
        assert_eq!(
            before.size, after.size,
            "status updates keep anchored control widths fixed"
        );
        assert_eq!(
            before.origin, after.origin,
            "status updates do not shift anchored neighbors"
        );
    }
    let message = bounds(&mut visual, "editor-status-message");
    assert!(
        f32::from(message.size.width) >= 100.0,
        "device errors retain visible space at the compact window width"
    );
}

#[gpui::test]
fn audio_detail_dispatches_canonical_edits_and_rejects_stale_or_pending_clicks(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let (handle, editor, track, clip) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("audio-clip-position")
        .expect("move clip control");
    let point = point(bounds.center().x, bounds.center().y);
    visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),
            Some(hex_project::ClipCommand::MoveClip { clip: actual, track: actual_track, start })
                if actual == clip && actual_track == track && start == 48
        ));
    });

    // The callback still owns the rendered revision. A newer project revision
    // must invalidate its captured control instead of overwriting that edit.
    editor.update(cx, |view, _| {
        view.test_probes.last_enqueued_edit = None;
        let old = view.state.as_ref().expect("state");
        view.state = Some(Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::clone(&old.project),
            waveforms: old.waveforms.clone(),
            source_overviews: old.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Arc::clone(&old.midi_preview),
            gain_preview: old.gain_preview.clone(),
            timeline_frames: old.timeline_frames,
            can_undo: old.can_undo,
            can_redo: old.can_redo,
            revision: old.revision + 1,
            unsaved: old.unsaved,
            document_path: old.document_path.clone(),
        }));
    });
    visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });

    editor.update(cx, |view, _| {
        let old = view.state.as_ref().expect("state");
        view.state = Some(Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::clone(&old.project),
            waveforms: old.waveforms.clone(),
            source_overviews: old.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Arc::clone(&old.midi_preview),
            gain_preview: old.gain_preview.clone(),
            timeline_frames: old.timeline_frames,
            can_undo: old.can_undo,
            can_redo: old.can_redo,
            revision: 1,
            unsaved: old.unsaved,
            document_path: old.document_path.clone(),
        }));
        view.worker_requests_pending = 1;
    });
    visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn audio_gain_dispatches_real_clip_edit_and_rejects_stale_revision(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let (handle, editor, _, clip) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("audio-clip-gain")
        .expect("gain control");
    let click = point(bounds.center().x, bounds.center().y);
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(), Some(hex_project::ClipCommand::SetAudioClipGain { clip: id, millidb: 1_000 }) if id == clip));
    });
    editor.update(cx, |view, _| {
        view.test_probes.last_enqueued_edit = None;
        let old = view.state.as_ref().expect("state");
        view.state = Some(Arc::new(ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: Arc::clone(&old.project),
            waveforms: old.waveforms.clone(),
            source_overviews: old.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: Arc::clone(&old.midi_preview),
            gain_preview: old.gain_preview.clone(),
            timeline_frames: old.timeline_frames,
            can_undo: old.can_undo,
            can_redo: old.can_redo,
            revision: old.revision + 1,
            unsaved: old.unsaved,
            document_path: old.document_path.clone(),
        }));
    });
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("up enter");
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn clip_conversion_is_absent_for_audio_and_midi_in_both_views(cx: &mut TestAppContext) {
    for midi in [false, true] {
        for session in [false, true] {
            let (project, track, _, mut clip) = if midi {
                clip_drag_ui_test::midi_project()
            } else {
                clip_drag_ui_test::audio_project()
            };
            let mut model = hex_project::Editor::new(project, 8).unwrap();
            let hex_project::Created::Scene(scene) = model
                .execute(Command::from(hex_project::ClipCommand::AddScene {
                    name: "scene".into(),
                }))
                .unwrap()
            else {
                panic!("scene")
            };
            if session {
                let command = if midi {
                    Command::from(hex_project::ClipCommand::CopyArrangementMidiToSession {
                        source: clip,
                        scene,
                    })
                } else {
                    Command::from(
                        hex_project::ClipCommand::CopyArrangementAudioClipToSession {
                            source: clip,
                            scene,
                        },
                    )
                };
                let hex_project::Created::SessionClip(cell) = model.execute(command).unwrap()
                else {
                    panic!("cell")
                };
                clip = cell;
            }
            let (handle, editor) =
                clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
            let mut visual = VisualTestContext::from_window(handle, cx);
            editor.update(&mut visual, |view, cx| {
                view.mode = if session {
                    EditorMode::Session
                } else {
                    EditorMode::Arrangement
                };
                view.selected_track = Some(track);
                view.selected_clip = Some(clip);
                view.session_grid.selected_cell = session.then_some((track, scene));
                view.audio_detail.clip_view_open = true;
                view.device_panel.active = false;
                cx.notify();
            });
            visual.run_until_parked();
            assert!(visual.debug_bounds("convert-clip").is_none());
            editor.read_with(&visual, |view, _| {
                assert!(view.test_probes.last_enqueued_clip_conversion.is_none());
                assert_eq!(view.selected_track, Some(track));
                assert_eq!(view.selected_clip, Some(clip));
            });
        }
    }
}

#[gpui::test]
fn explicit_main_focus_keeps_deselected_audio_and_midi_detail_empty(cx: &mut TestAppContext) {
    use super::clip_drag_ui_test::{pump_move as pump, upper_rail_owned_fixture};
    use hex_session::service::Request;
    for midi in [false, true] {
        for initially_open in [true, false] {
            let (_files, handle, editor) = upper_rail_owned_fixture(cx);
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
            visual.run_until_parked();
            let (audio, source) = editor.read_with(&visual, |v, _| {
                let p = &v.state.as_ref().unwrap().project;
                (p.tracks()[0].clips()[0].id(), p.tracks()[0].id())
            });
            let clip = if midi {
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(Command::from(
                        hex_project::MidiCommand::PlaceMidiClip {
                            track: source,
                            start: hex_project::BeatTime::ZERO,
                            length: hex_project::BeatTime::from_quarters(4).unwrap()
                        }
                    ))))
                });
                pump(&editor, &mut visual);
                editor.read_with(&visual, |v, _| {
                    v.state
                        .as_ref()
                        .unwrap()
                        .project
                        .track(source)
                        .unwrap()
                        .midi_clips()[0]
                        .id()
                })
            } else {
                audio
            };
            let header = visual
                .debug_bounds(Box::leak(
                    format!("clip-name-{}", clip.value()).into_boxed_str(),
                ))
                .unwrap();
            visual.simulate_click(header.center(), Modifiers::default());
            editor.update(&mut visual, |v, cx| {
                v.audio_detail.clip_view_open = initially_open;
                cx.notify();
            });
            visual.run_until_parked();
            let before =
                editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
            let lane = editor.read_with(&visual, |v, _| v.timeline_caches.drag_lanes[&source]);
            let down = point(
                px(lane.left + lane.width * 0.125),
                px(lane.top + lane.height * 0.75),
            );
            let end = point(px(lane.left + lane.width * 0.65), down.y);
            visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert!(
                    v.selected_clip.is_none(),
                    "a range press is not a clip selection"
                );
                assert_eq!(
                    v.detail_clip_id(),
                    Some(clip),
                    "the pressed clip stays the clip editor subject"
                );
            });
            let main = visual.debug_bounds("main-track-header").unwrap();
            visual.simulate_click(
                point(main.left() + px(14.0), main.center().y),
                Modifiers::default(),
            );
            visual.run_until_parked();
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.device_panel.main_selected, Some(v.project_generation));
                assert!(
                    v.selected_track.is_none()
                        && v.device_panel.active
                        && v.audio_detail.clip_view_open
                );
            });
            let tab = visual.debug_bounds("clip-detail-tab").unwrap();
            visual.simulate_click(tab.center(), Modifiers::default());
            visual.run_until_parked();
            let panel = if midi {
                "midi-source-controls"
            } else {
                "arrangement-audio-clip-view"
            };
            assert!(
                visual.debug_bounds(panel).is_none(),
                "Main focus must not revive old retained clip paint"
            );
            assert!(visual.debug_bounds("clip-detail-empty").is_some());
            editor.read_with(&visual, |v, _| {
                assert!(v.detail_clip_id().is_none());
                assert!(!v.device_panel.active && v.audio_detail.clip_view_open);
                assert!(v.selected_track.is_none() && v.selected_clip_ids().is_empty());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
                assert_eq!(v.worker_requests_pending, 0);
                assert!(v.pending_requests.is_empty());
            });
        }
    }
}

#[gpui::test]
fn outside_click_clears_selected_audio_and_midi_detail(cx: &mut TestAppContext) {
    use super::clip_drag_ui_test::{pump_move as pump, upper_rail_owned_fixture};
    use hex_session::service::Request;
    for midi in [false, true] {
        let (_files, handle, editor) = upper_rail_owned_fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
        visual.run_until_parked();
        let (audio, track) = editor.read_with(&visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            (p.tracks()[0].clips()[0].id(), p.tracks()[0].id())
        });
        let clip = if midi {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::MidiCommand::PlaceMidiClip {
                        track,
                        start: hex_project::BeatTime::ZERO,
                        length: hex_project::BeatTime::from_quarters(4).unwrap(),
                    }
                ))));
            });
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .midi_clips()[0]
                    .id()
            })
        } else {
            audio
        };
        let header_id = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
        let header = visual.debug_bounds(header_id).unwrap();
        visual.simulate_click(header.center(), Modifiers::default());
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.clip_view_open = true;
            cx.notify();
        });
        visual.run_until_parked();
        let panel = if midi {
            "midi-source-controls"
        } else {
            "arrangement-audio-clip-view"
        };
        assert!(visual.debug_bounds(panel).is_some());
        let body = visual
            .debug_bounds(if midi {
                "midi-note-roll"
            } else {
                "audio-events-waveform"
            })
            .unwrap();
        visual.simulate_click(body.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert_eq!(v.detail_clip_id(), Some(clip)));
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::RenameClip {
                    clip,
                    name: "pending rename".into(),
                }
            ))));
        });
        let lane = editor.read_with(&visual, |v, _| v.timeline_caches.drag_lanes[&track]);
        let outside = point(
            px(lane.left + lane.width * 0.9),
            px(lane.top + lane.height * 0.75),
        );
        visual.simulate_click(outside, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| assert!(v.selected_clip_ids().is_empty()));
        assert!(
            visual.debug_bounds(panel).is_none(),
            "deselection must clear old clip detail"
        );
        assert!(visual.debug_bounds("clip-detail-empty").is_some());
        pump(&editor, &mut visual);
        assert!(
            visual.debug_bounds(panel).is_none(),
            "an old reply must not restore the clip"
        );
        editor.read_with(&visual, |v, _| {
            assert!(v.selected_clip_ids().is_empty());
            let project = &v.state.as_ref().unwrap().project;
            let name = if midi {
                project.midi_clip(clip).unwrap().name()
            } else {
                project.clip(clip).unwrap().name()
            };
            assert_eq!(name, "pending rename", "the admitted edit must commit");
        });
        let header = visual.debug_bounds(header_id).unwrap();
        visual.simulate_click(header.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(panel).is_some());
    }
}

#[gpui::test]
fn audio_inspector_drag_clamps_reflows_and_restores_width(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let (handle, editor, _, _) = audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1600.), px(800.)));
    visual.run_until_parked();
    let before = editor.read_with(&visual, |view, _| view.state.clone().unwrap());
    let width = |v: &mut VisualTestContext| {
        v.debug_bounds("arrangement-audio-controls")
            .unwrap()
            .size
            .width
    };
    let drag = |v: &mut VisualTestContext, dx: f32, cancel: bool| {
        let start = v.debug_bounds("audio-inspector-resize").unwrap().center();
        let end = start + point(px(dx), px(0.));
        v.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        v.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        if cancel {
            v.simulate_keystrokes("escape");
        }
        v.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        v.run_until_parked();
    };
    let original_field = visual
        .debug_bounds("audio-clip-position")
        .unwrap()
        .size
        .width;
    drag(&mut visual, -300., false);
    assert_eq!(width(&mut visual), px(218.));
    assert!(
        visual.debug_bounds("audio-clip-position").unwrap().top()
            >= visual.debug_bounds("audio-clip-gain").unwrap().bottom()
    );
    drag(&mut visual, 222., false);
    assert_eq!(width(&mut visual), px(440.));
    assert!(
        visual.debug_bounds("audio-clip-position").unwrap().left()
            > visual.debug_bounds("audio-clip-gain").unwrap().right()
    );
    assert!(
        visual
            .debug_bounds("audio-clip-position")
            .unwrap()
            .size
            .width
            > original_field
    );
    drag(&mut visual, -160., true);
    assert_eq!(width(&mut visual), px(440.));
    visual.simulate_resize(gpui::size(px(880.), px(800.)));
    visual.run_until_parked();
    assert!(width(&mut visual) < px(440.));
    visual.simulate_resize(gpui::size(px(1600.), px(800.)));
    visual.run_until_parked();
    assert_eq!(width(&mut visual), px(440.));
    drag(&mut visual, 1800., false);
    assert!(
        visual
            .debug_bounds("audio-editor-toolbar")
            .unwrap()
            .size
            .width
            >= px(300.)
    );
    assert!(editor.read_with(&visual, |view, _| Arc::ptr_eq(
        &before,
        view.state.as_ref().unwrap()
    )));
}

#[gpui::test]
fn midi_inspector_follows_clip_note_group_and_time_without_moving_the_grid(
    cx: &mut TestAppContext,
) {
    use hex_project::{BeatTime, Editor, MidiCommand};
    cx.update(super::bind_editor_keys);
    let (project, track, _, clip) = clip_drag_ui_test::midi_project();
    let note = project.midi_source(clip).unwrap().notes()[0].id();
    let mut model = Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ONE,
            duration: BeatTime::ONE,
            pitch: 67,
            velocity: 72,
            channel: 0,
        }))
        .unwrap();
    let (handle, editor) =
        clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1500.), px(860.)));
    editor.update(&mut visual, |v, cx| {
        v.selected_track = Some(track);
        v.selected_clip = Some(clip);
        v.audio_detail.clip_view_open = true;
        v.device_panel.active = false;
        cx.notify();
    });
    visual.run_until_parked();
    let roll = visual.debug_bounds("midi-note-roll").unwrap();
    let inspector = visual.debug_bounds("midi-source-controls").unwrap();
    let grid = visual.debug_bounds("zoom piano roll in").unwrap();
    assert!(visual.debug_bounds("selected note velocity up 8").is_none());
    editor.update(&mut visual, |v, cx| {
        v.select_all_midi_notes();
        cx.notify()
    });
    visual.run_until_parked();
    let group = visual.debug_bounds("selected notes velocity up 8").unwrap();
    assert!(inspector.contains(&group.center()));
    assert_eq!(visual.debug_bounds("zoom piano roll in").unwrap(), grid);
    editor.update(&mut visual, |v, cx| {
        v.select_midi_time_range(clip, 0, BeatTime::ONE.raw())
            .unwrap();
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("selected notes velocity up 8")
            .is_none()
    );
    assert!(inspector.contains(&visual.debug_bounds("midi-time-inspector").unwrap().center()));
    editor.update(&mut visual, |v, cx| {
        v.clear_midi_time_selection();
        v.midi_editor.selection.set_single(note);
        cx.notify();
    });
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("midi-note-roll").unwrap(), roll);
    assert_eq!(visual.debug_bounds("zoom piano roll in").unwrap(), grid);
    for id in [
        "selected note up one semitone",
        "lengthen selected note one grid",
        "selected note velocity up 8",
        "delete selected note · backspace",
    ] {
        let control = visual.debug_bounds(id).unwrap();
        assert!(inspector.contains(&control.center()), "{id} {control:?}");
    }
    let up = visual
        .debug_bounds("selected note velocity up 8")
        .unwrap()
        .center();
    visual.simulate_mouse_down(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        let edit = view
            .test_probes
            .last_enqueued_edit
            .as_ref()
            .and_then(|c| c.as_midi());
        assert!(matches!(
            edit,
            Some(MidiCommand::UpdateMidiNote { note: id, velocity: 108, .. }) if *id == note
        ));
    });
}
