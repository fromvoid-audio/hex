use super::*;
use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, size};
use hex_project::{Command, Created, Editor, ElementColor, Project};
use hex_session::service::ViewState;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn publish(view: &mut EditorView, project: Project) {
    let old = view.state.as_ref().unwrap();
    view.state = Some(Arc::new(ViewState {
        canonical_audio_source: None,
        comparison_audio: None,
        project: Arc::new(project),
        waveforms: old.waveforms.clone(),
        source_overviews: old.source_overviews.clone(),
        audio_clip_waveforms: old.audio_clip_waveforms.clone(),
        midi_preview: Arc::clone(&old.midi_preview),
        gain_preview: old.gain_preview.clone(),
        timeline_frames: old.timeline_frames,
        can_undo: old.can_undo,
        can_redo: old.can_redo,
        revision: old.revision + 1,
        unsaved: old.unsaved,
        document_path: old.document_path.clone(),
    }));
}
fn result(view: &EditorView, now: Instant) -> PublishedProjectSpectrum {
    let ids = view.project_spectrum_ids();
    let mut selection =
        hex_audio::spectrum_worker::ProjectSelection::new(&ids, view.project_generation, 1, 48_000)
            .unwrap();
    selection.token = 2;
    PublishedProjectSpectrum {
        reference_frame: None,
        reference_insight: None,
        reference_lufs: None,
        selection,
        applied_revision: 1,
        captured_at: now,
        processed_at: now,
        frames: (0..hex_audio::spectrum_worker::MAX_PROJECT_LAYERS)
            .map(|i| hex_audio::spectrum::SpectrumFrame {
                sample_rate_hz: 48_000,
                bins_dbfs: [-6.0 - i as f32 * 0.25; hex_audio::spectrum::SPECTRUM_BANDS],
                peak_dbfs: [-6.0 - i as f32 * 0.25; hex_audio::spectrum::SPECTRUM_BANDS],
            })
            .collect(),
        main_insight: Arc::default(),
    }
}
#[gpui::test]
fn project_spectrum_layers_preserve_all_members_colors_and_clear_replaced_context(
    cx: &mut TestAppContext,
) {
    for count in [0, 1, 2, 256] {
        let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        for i in 0..count {
            assert!(matches!(
                model
                    .execute(Command::from(hex_project::TrackCommand::AddTrack {
                        name: format!("track {i}")
                    }))
                    .unwrap(),
                Created::Track(_)
            ));
        }
        if let Some(track) = model.project().tracks().first().map(|track| track.id()) {
            model
                .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                    track,
                    color: ElementColor::Orange,
                }))
                .unwrap();
        }
        let project = model.project().clone();
        let (handle, editor) = editor_window(cx, project.clone(), Arc::default());
        let _visual = VisualTestContext::from_window(handle, cx);
        editor.update(cx, |view, cx| {
            let ids: Vec<_> = project.tracks().iter().map(|t| t.id()).collect();
            if let Some(first) = ids.first() {
                view.tracks.selection.select(&project, *first, false, false);
            }
            if let Some(last) = ids.last() {
                view.tracks.selection.select(&project, *last, true, false);
            }
            let now = Instant::now();
            if count == 256 {
                let all = view.display_spectrum_ids();
                assert_eq!(all.len(), count);
                view.tracks.selection.replace(&ids[..1]);
                let single = view.display_spectrum_ids();
                assert_eq!(&*single, &[ids[0].value()]);
                assert!(Rc::ptr_eq(&single, &view.display_spectrum_ids()));
                view.tracks.selection.replace(&ids);
                let mut comparison = result(view, now);
                comparison.reference_frame = Some(Arc::new(comparison.frames[0].clone()));
                comparison.reference_insight = Some(Arc::default());
                view.device_panel.project_spectrum.result = Some(comparison);
                view.device_panel
                    .project_spectrum
                    .set_compare_reference(true);
                let layers = view.project_spectrum_layers(now, &*cx);
                assert_eq!(layers.len(), count + 2);
                assert!(layers[count..].iter().all(|layer| layer.trace.is_some()));
                view.device_panel
                    .project_spectrum
                    .set_compare_reference(false);
            }
            view.device_panel.project_spectrum.result = Some(result(view, now));
            let layers = view.project_spectrum_layers(now, &*cx);
            assert_eq!(
                layers.len(),
                count + 1,
                "no selection cap or selected-track sum"
            );
            let repeated = view.project_spectrum_layers(now, &*cx);
            assert!(
                std::ptr::eq(layers.as_ptr(), repeated.as_ptr()),
                "steady repaint shares every layer and point allocation"
            );
            view.device_panel
                .project_spectrum
                .result
                .as_mut()
                .unwrap()
                .processed_at += Duration::from_nanos(1);
            let updated = view.project_spectrum_layers(now, &*cx);
            assert!(
                !std::ptr::eq(layers.as_ptr(), updated.as_ptr()),
                "a new result invalidates shared render data"
            );
            let layers = updated;
            publish(view, project.clone());
            let unrelated = view.project_spectrum_layers(now, &*cx);
            assert!(
                std::ptr::eq(layers.as_ptr(), unrelated.as_ptr()),
                "unchanged colors preserve points across canonical revisions"
            );
            let (min_db, max_db) = view
                .device_panel
                .project_spectrum
                .options
                .range
                .bounds_dbfs();
            let span_db = max_db - min_db;
            for (index, track) in project.tracks().iter().enumerate() {
                assert_eq!(
                    layers[index].color,
                    theme::element_colors(&*cx, track.color()).accent
                );
                let expected =
                    ((-6.0 - (index + 1) as f32 * 0.25 - min_db) / span_db).clamp(0.0, 1.0);
                assert!((layers[index].points[0][1] - expected).abs() < 1e-6);
            }
            assert!(
                (layers.last().unwrap().points[0][1] - ((-6.0 - min_db) / span_db).clamp(0.0, 1.0))
                    .abs()
                    < 1e-6,
                "master paints last"
            );
            if let Some(track) = ids.first() {
                let mut changed = Editor::new(project.clone(), 8).unwrap();
                changed
                    .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                        track: *track,
                        color: ElementColor::Orange,
                    }))
                    .unwrap();
                assert_eq!(changed.project().tracks()[0].color(), ElementColor::Orange);
                publish(view, changed.project().clone());
                let unchanged = view.project_spectrum_layers(now, &*cx);
                assert!(
                    std::ptr::eq(layers.as_ptr(), unchanged.as_ptr()),
                    "setting the authored color again preserves cached layers"
                );
                let mut previous = unchanged;
                for color in [ElementColor::Blue, ElementColor::Orange] {
                    assert_ne!(changed.project().tracks()[0].color(), color);
                    changed
                        .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
                            track: *track,
                            color,
                        }))
                        .unwrap();
                    assert_eq!(changed.project().tracks()[0].color(), color);
                    publish(view, changed.project().clone());
                    let recolored = view.project_spectrum_layers(now, &*cx);
                    assert_eq!(recolored.len(), count + 1);
                    assert!(
                        !std::ptr::eq(previous.as_ptr(), recolored.as_ptr()),
                        "color change invalidates cache"
                    );
                    assert_eq!(
                        recolored[0].color,
                        theme::element_colors(&*cx, color).accent
                    );
                    assert_eq!(
                        recolored[0].points, layers[0].points,
                        "color change does not reset or change signal data"
                    );
                    previous = recolored;
                }
                changed
                    .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
                        *track,
                    )))
                    .unwrap();
                publish(view, changed.project().clone());
                assert!(
                    view.project_spectrum_layers(now, &*cx).is_empty(),
                    "removed IDs clear synchronously"
                );
            }
            view.device_panel.project_spectrum.result = Some(result(view, now));
            assert!(
                view.project_spectrum_layers(
                    now + view
                        .device_panel
                        .project_spectrum
                        .result
                        .as_ref()
                        .unwrap()
                        .selection
                        .stale_after()
                        + Duration::from_millis(1),
                    &*cx,
                )
                .is_empty()
            );
            view.device_panel.project_spectrum.output_identity = Some(123);
            assert!(
                view.project_spectrum_layers(now, &*cx).is_empty(),
                "closed/replaced output clears even with reused project IDs"
            );
            view.device_panel.project_spectrum.output_identity = None;
            view.project_generation += 1;
            assert!(
                view.project_spectrum_layers(now, &*cx).is_empty(),
                "project replacement clears reused IDs"
            );
        });
    }
}

#[gpui::test]
fn project_spectrum_cancel_narrow_resize_restores_wide_preferred_height(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    editor.update(cx, |view, cx| {
        view.device_panel.project_spectrum.height = 140.0;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1920.0), px(540.0)));
    visual.run_until_parked();
    let original = visual.debug_bounds("project-spectrum").unwrap().size.height;
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("project-spectrum").unwrap().size.height < original);
    let grip = visual
        .debug_bounds("project-spectrum-resize")
        .unwrap()
        .center();
    visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(grip.x, grip.y - px(10.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_keystrokes("escape");
    visual.simulate_resize(size(px(1920.0), px(540.0)));
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("project-spectrum").unwrap().size.height,
        original
    );
}

#[gpui::test]
fn toolbar_hides_entire_spectrum_pane_and_restores_its_height(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    editor.update(cx, |view, cx| {
        view.device_panel.project_spectrum.height = 156.0;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (width, mode) in [
        (880.0, crate::editor::EditorMode::Arrangement),
        (1500.0, crate::editor::EditorMode::Session),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.set_mode(mode);
            cx.notify();
        });
        visual.simulate_resize(size(px(width), px(750.0)));
        visual.run_until_parked();
        let toolbar = visual.debug_bounds("editor-toolbar").unwrap();
        let toggle = visual.debug_bounds("project-spectrum-pane-toggle").unwrap();
        assert!(toggle.left() >= toolbar.left() + px(theme::TITLEBAR_LEADING_INSET));
        assert!(toggle.right() <= toolbar.right() && toggle.bottom() <= toolbar.bottom());
        let pane = visual.debug_bounds("project-spectrum").unwrap();
        assert!(visual.debug_bounds("project-insight-waveform").is_some());

        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        for selector in [
            "project-spectrum",
            "project-insight-waveform",
            "project-spectrum-resize",
        ] {
            assert!(visual.debug_bounds(selector).is_none());
        }

        let toggle = visual.debug_bounds("project-spectrum-pane-toggle").unwrap();
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("project-spectrum"), Some(pane));
        assert!(visual.debug_bounds("project-insight-waveform").is_some());
        assert!(visual.debug_bounds("project-spectrum-resize").is_some());
    }
}

#[gpui::test]
fn project_spectrum_collapse_resize_and_cancel_preserve_layout_and_history(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    for (width, height) in [
        (880.0, 540.0),
        (999.0, 540.0),
        (1000.0, 540.0),
        (super::super::header::WIDE_TOOLBAR_MIN_WIDTH - 1.0, 540.0),
        (super::super::header::WIDE_TOOLBAR_MIN_WIDTH, 540.0),
        (1500.0, 650.0),
    ] {
        visual.simulate_resize(size(px(width), px(height)));
        visual.run_until_parked();
        let toolbar = visual.debug_bounds("editor-toolbar").unwrap();
        let panel = visual.debug_bounds("project-spectrum").unwrap();
        assert!(panel.origin.y >= toolbar.bottom());
        assert!(
            panel.size.height >= px(72.0)
                && panel.size.height <= px(bounded_height(5000.0, size(px(width), px(height))))
        );
        let content = visual.debug_bounds("arrangement-content").unwrap();
        assert!(content.origin.y >= panel.bottom());
        assert!(
            content.size.height >= px(60.0),
            "workspace remains usable: {content:?}"
        );
        let before = editor.read_with(cx, |view, _| view.state.as_ref().unwrap().revision);
        let grip = visual
            .debug_bounds("project-spectrum-resize")
            .unwrap()
            .center();
        visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(grip.x, grip.y - px(5000.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            point(px(-20.0), grip.y - px(5000.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("project-spectrum").unwrap().size.height,
            px(72.0)
        );
        editor.read_with(cx, |view, _| {
            assert!(view.device_panel.project_spectrum.resize.is_none())
        });
        let grip = visual
            .debug_bounds("project-spectrum-resize")
            .unwrap()
            .center();
        visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(grip.x, grip.y + px(5000.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("project-spectrum").unwrap().size.height,
            px(72.0),
            "escape restores prior view height"
        );
        let grip = visual
            .debug_bounds("project-spectrum-resize")
            .unwrap()
            .center();
        visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(grip.x, grip.y + px(5000.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            point(px(-20.0), grip.y + px(5000.0)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("project-spectrum").unwrap().size.height,
            px(bounded_height(5000.0, size(px(width), px(height))))
        );
        let toggle = visual
            .debug_bounds("project-spectrum-toggle")
            .unwrap()
            .center();
        visual.simulate_click(toggle, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("project-spectrum").unwrap().size.height,
            px(30.0)
        );
        assert!(visual.debug_bounds("project-spectrum-plot").is_none());
        let collapsed = visual.debug_bounds("project-spectrum").unwrap();
        let controls = visual.debug_bounds("project-spectrum-controls").unwrap();
        assert_eq!(controls.size.height, px(22.0));
        assert!(controls.top() >= collapsed.top() + px(4.0));
        assert!(controls.bottom() <= collapsed.bottom() - px(4.0));
        let toggle = visual
            .debug_bounds("project-spectrum-toggle")
            .unwrap()
            .center();
        visual.simulate_click(toggle, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().revision, before)
        });
    }
}

#[gpui::test]
fn project_spectrum_keeps_workspace_with_populated_details_and_returns(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let mut canonical = Editor::new(project, 8).unwrap();
    for index in 0..4 {
        canonical
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: format!("return {index}"),
            }))
            .unwrap();
    }
    let (handle, editor) = editor_window(cx, canonical.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(540.0)));
    editor.update(cx, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        cx.notify();
    });
    visual.run_until_parked();
    let viewport = visual.debug_bounds("clip-detail-viewport").unwrap();
    let content = visual.debug_bounds("arrangement-content").unwrap();
    assert!(viewport.size.height >= px(48.0));
    assert!(
        viewport.size.height < px(213.0),
        "real device details remain in a scroll viewport"
    );
    assert!(
        content.size.height >= px(44.0),
        "timeline survives populated detail and routing chrome: {content:?}"
    );
}

#[gpui::test]
fn framed_workspace_keeps_compact_spectrum_and_complete_devices_at_minimum_size(
    cx: &mut TestAppContext,
) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(cx, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        cx.notify();
    });
    visual.simulate_resize(size(px(880.0), px(540.0)));
    visual.run_until_parked();
    let spectrum = visual.debug_bounds("project-spectrum").unwrap();
    assert!(
        spectrum.size.height >= px(72.0),
        "removing device chain chrome leaves room for full spectrum at 880x540: {spectrum:?}"
    );
    assert!(
        visual.debug_bounds("clip-detail-viewport").is_none(),
        "full device controls fit without clipping"
    );
    assert!(
        visual
            .debug_bounds("arrangement-content")
            .unwrap()
            .size
            .height
            >= px(44.0)
    );
    visual.simulate_resize(size(px(880.0), px(480.0)));
    visual.run_until_parked();
    let compact_spectrum = visual.debug_bounds("project-spectrum").unwrap();
    assert_eq!(compact_spectrum.size.height, px(30.0));
    assert!(
        visual.debug_bounds("project-spectrum-plot").is_some(),
        "compact mode retains live master and every selected layer"
    );
    assert!(
        visual.debug_bounds("clip-detail-viewport").is_none(),
        "full device controls fit without clipping in compact mode"
    );
    assert!(
        visual
            .debug_bounds("arrangement-content")
            .unwrap()
            .size
            .height
            >= px(44.0)
    );
    visual.simulate_resize(size(px(1500.0), px(800.0)));
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("project-spectrum").unwrap().size.height,
        px(120.0)
    );
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.project_spectrum.expanded)
    });
}

#[gpui::test]
fn workspace_three_returns_spectrum_resize_preserves_capture(cx: &mut TestAppContext) {
    for cancel in [false, true] {
        let cx = &mut cx.new_app();
        cx.update(crate::editor::bind_editor_keys);
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        let grip = visual
            .debug_bounds("project-spectrum-resize")
            .unwrap()
            .center();
        let original = editor.read_with(&visual, |v, _| v.device_panel.project_spectrum.height);
        let end = grip + point(px(0.0), px(12.0));
        visual.simulate_mouse_down(grip, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        let (before, height) = editor.read_with(&visual, |v, _| {
            assert!(v.device_panel.project_spectrum.resize.is_some());
            assert_ne!(v.device_panel.project_spectrum.height, original);
            (
                v.state.as_ref().unwrap().clone(),
                v.device_panel.project_spectrum.height,
            )
        });
        visual.simulate_keystrokes("tab");
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.mode, crate::editor::EditorMode::Arrangement);
            assert!(v.device_panel.project_spectrum.resize.is_some());
            assert_eq!(v.device_panel.project_spectrum.height, height);
            assert_eq!(v.state.as_ref().unwrap().project, before.project);
            assert_eq!(v.state.as_ref().unwrap().revision, before.revision);
            assert_eq!(v.worker_requests_pending, 0);
            assert!(v.pending_requests.is_empty());
        });
        if cancel {
            visual.simulate_keystrokes("escape");
        }
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |v, _| {
            assert!(v.device_panel.project_spectrum.resize.is_none());
            assert_eq!(
                v.device_panel.project_spectrum.height,
                if cancel { original } else { height }
            );
        });
        visual.simulate_keystrokes("tab");
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.mode, crate::editor::EditorMode::Session)
        });
    }
}

#[gpui::test]
fn browser_and_spectrum_share_columns_in_both_workspaces(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    let before = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().clone());
    for mode in [
        crate::editor::EditorMode::Arrangement,
        crate::editor::EditorMode::Session,
    ] {
        for (width, height) in [(880.0, 540.0), (1440.0, 800.0)] {
            visual.simulate_resize(size(px(width), px(height)));
            editor.update(&mut visual, |view, cx| {
                view.set_mode(mode);
                view.browser.open = true;
                cx.notify();
            });
            visual.run_until_parked();
            let toolbar = visual.debug_bounds("editor-toolbar").unwrap();
            let browser = visual.debug_bounds("resize-browser-hit-region").unwrap();
            let reported_browser_width =
                visual.update(|window, cx| editor.read(cx).browser_content_width(window));
            assert_eq!(browser.size.width, px(reported_browser_width));
            let spectrum = visual.debug_bounds("project-spectrum").unwrap();
            let waveform = visual.debug_bounds("project-insight-waveform").unwrap();
            let plot = visual.debug_bounds("project-spectrum-plot").unwrap();
            let stereo = visual.debug_bounds("project-insight-stereo").unwrap();
            assert_eq!(
                waveform.top(),
                spectrum.top() + px(4.0),
                "only the structural inset"
            );
            assert_eq!(waveform.left(), spectrum.left() + px(4.0));
            assert_eq!(plot.top(), spectrum.top() + px(4.0));
            let split = visual.debug_bounds("project-waveform-resize").unwrap();
            assert_eq!(split.left(), waveform.right());
            assert_eq!(plot.left(), split.right());
            assert_eq!(stereo.top(), spectrum.top() + px(4.0));
            assert_eq!(stereo.left(), plot.right() + px(1.0));
            assert_eq!(stereo.right(), spectrum.right() - px(4.0));
            assert!(waveform.size.width > px(100.0));
            assert!(plot.size.width > waveform.size.width);
            assert!(stereo.size.width >= px(104.0));
            let scale = visual.update(|window, _| window.scale_factor());
            let (corners, _) = visual
                .rendered_surface_geometry("project-spectrum")
                .unwrap();
            assert_eq!(corners.top_left, px(4.0).scale(scale));
            assert_eq!(corners.bottom_right, px(4.0).scale(scale));
            let controls = visual.debug_bounds("project-spectrum-controls").unwrap();
            assert_eq!(controls.top(), plot.top());
            assert_eq!(controls.right(), plot.right());
            assert!(controls.size.width < plot.size.width);
            for selector in [
                "project-spectrum-toggle",
                "show-spectrogram",
                "show-terrain",
                "sample-recorder-mode",
            ] {
                let control = visual.debug_bounds(selector).unwrap();
                assert!(spectrum.contains(&control.center()));
                assert!(control.left() >= plot.left() && control.right() <= plot.right());
            }
            let status = visual.debug_bounds("editor-status-bar").unwrap();
            // Full-width top insight strip sits directly under the toolbar and spans above the browser.
            assert_eq!(spectrum.top(), toolbar.bottom());
            assert_eq!(spectrum.left(), toolbar.left());
            assert_eq!(spectrum.right(), status.right());
            assert_eq!(browser.top(), spectrum.bottom() + px(3.0));
            assert_eq!(browser.left(), spectrum.left());
            assert_eq!(browser.bottom(), status.top());
            let main = visual.debug_bounds("workspace-main-panel").unwrap();
            assert_eq!(main.top(), spectrum.bottom() + px(3.0));
            assert_eq!(main.left(), browser.right() + px(3.0));
            assert_eq!(main.right(), spectrum.right());
            let body_width =
                visual.update(|window, cx| editor.read(cx).workspace_body_width(window));
            assert_eq!(main.size.width, px(body_width + 8.0));
            let (corners, _) = visual
                .rendered_surface_geometry("workspace-main-panel")
                .unwrap();
            assert_eq!(corners.top_left, px(4.0).scale(scale));
            assert_eq!(corners.bottom_right, px(4.0).scale(scale));
            let toggle = visual
                .debug_bounds("toggle browser · cmd+alt+b")
                .unwrap()
                .center();
            visual.simulate_click(toggle, Modifiers::default());
            assert_eq!(
                visual
                    .debug_bounds("resize-browser-hit-region")
                    .unwrap()
                    .size
                    .width,
                px(36.0),
                "collapsed rail includes its rounded surround"
            );
            // Collapsing the browser widens the main workspace below while the full-width top insight strip stays unchanged.
            let after_collapse_spectrum = visual.debug_bounds("project-spectrum").unwrap();
            assert_eq!(after_collapse_spectrum, spectrum);
            let after_collapse_main = visual.debug_bounds("workspace-main-panel").unwrap();
            assert!(after_collapse_main.size.width > main.size.width);
            visual.simulate_click(toggle, Modifiers::default());
            assert_eq!(visual.debug_bounds("project-spectrum").unwrap(), spectrum);
            assert_eq!(visual.debug_bounds("workspace-main-panel").unwrap(), main);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project, before.project);
                assert_eq!(view.state.as_ref().unwrap().revision, before.revision);
                assert!(view.pending_requests.is_empty());
                assert!(view.test_probes.last_enqueued_edit.is_none());
            });
        }
    }
}

#[gpui::test]
fn project_spectrum_display_controls_freeze_max_hold_and_crosshair_work_without_project_edits(
    cx: &mut TestAppContext,
) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();

    let now = Instant::now();
    let revision_before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().revision);

    // Seed a master spectrum frame at -12 dBFS across all bands and verify
    // slope, smoothing, range, max-hold peak, and freeze behavior.
    editor.update(&mut visual, |view, cx| {
        let mut published = result(view, now);
        let mut frame = hex_audio::spectrum::SpectrumFrame::silent(48_000);
        frame.bins_dbfs = [-12.0; hex_audio::spectrum::SPECTRUM_BANDS];
        frame.peak_dbfs = [-10.0; hex_audio::spectrum::SPECTRUM_BANDS];
        // Keep band 0 at silence floor to verify positive tilt never lifts silence.
        frame.bins_dbfs[0] = hex_audio::spectrum::FLOOR_DBFS;
        frame.peak_dbfs[0] = hex_audio::spectrum::FLOOR_DBFS;
        // An isolated 24 dB dip near the top of the spectrum must remain visible.
        let treble = frame.bins_dbfs.len() - 12;
        frame.bins_dbfs[treble] = -36.0;
        published.frames = Arc::from([frame]);
        published.selection = hex_audio::spectrum_worker::ProjectSelection::new(
            &[],
            view.project_generation,
            1,
            48_000,
        )
        .unwrap();
        view.tracks.selection = Default::default();
        view.device_panel.project_spectrum.result = Some(published);
        view.sync_project_spectrum_canvas(now, cx);

        // The fine preset preserves the published bands without additional blur.
        assert_eq!(
            view.device_panel.project_spectrum.options.smoothing,
            SmoothingPreset::Fine
        );
        let base = view.project_spectrum_layers(now, &*cx);
        assert_eq!(base.len(), 1);
        assert!((base[0].points[96][1] - 60.0 / 78.0).abs() < 1e-5);
        let points = &base[0].points;
        let depth_db = (points[treble - 1][1] - points[treble][1]) * 78.0;
        assert!(
            (depth_db - 24.0).abs() < 0.01,
            "treble dip lost: {depth_db} dB"
        );

        // Switching to Wide96 (-96..0) maps -12 dB to 84/96.
        view.cycle_project_spectrum_range(cx);
        assert_eq!(
            view.device_panel.project_spectrum.options.range,
            RangePreset::Wide96
        );
        let wide = view.project_spectrum_layers(now, &*cx);
        assert!((wide[0].points[96][1] - 84.0 / 96.0).abs() < 1e-5);

        // Cycling slope to Steep (6 dB/oct) lifts high frequencies relative to 1 kHz.
        let balanced_hi = wide[0].points.last().unwrap()[1];
        view.cycle_project_spectrum_slope(cx);
        assert_eq!(
            view.device_panel.project_spectrum.options.slope,
            SlopePreset::Steep
        );
        let steep = view.project_spectrum_layers(now, &*cx);
        assert!(steep[0].points.last().unwrap()[1] > balanced_hi);

        // Cycling through all smoothing widths and back to Fine stays
        // finite & bounded, and Fine keeps band 0 floor at 0 even under Steep slope.
        for expected in [
            SmoothingPreset::Twelfth,
            SmoothingPreset::Sixth,
            SmoothingPreset::Third,
            SmoothingPreset::Human,
            SmoothingPreset::Fine,
        ] {
            view.cycle_project_spectrum_smoothing(cx);
            assert_eq!(
                view.device_panel.project_spectrum.options.smoothing,
                expected
            );
            let smoothed = view.project_spectrum_layers(now, &*cx);
            if expected == SmoothingPreset::Fine {
                assert_eq!(
                    smoothed[0].points[0][1], 0.0,
                    "slope never lifts silence floor"
                );
            }
            assert!(
                smoothed[0]
                    .points
                    .iter()
                    .all(|[x, y]| x.is_finite() && y.is_finite() && (0.0..=1.0).contains(y))
            );
        }

        // Gaussian ERB smoothing rounds an isolated spike into a smooth bell
        // with strictly decreasing flanks (no flat-topped boxcar plateau).
        let mut spike = [hex_audio::spectrum::FLOOR_DBFS; hex_audio::spectrum::SPECTRUM_BANDS];
        spike.fill(-48.0);
        spike[96] = -12.0;
        let bell = process_display_bands(
            &spike,
            48_000,
            SlopePreset::Balanced,
            SmoothingPreset::Human,
        );
        assert!(bell[96] > bell[95] && bell[95] > bell[94] && bell[94] > bell[93]);
        assert!(bell[96] > bell[97] && bell[97] > bell[98] && bell[98] > bell[99]);
        // All-silent frame stays exact silence floor under ERB + Steep slope.
        let silent = [hex_audio::spectrum::FLOOR_DBFS; hex_audio::spectrum::SPECTRUM_BANDS];
        let silent_out =
            process_display_bands(&silent, 48_000, SlopePreset::Steep, SmoothingPreset::Human);
        assert!(
            silent_out
                .iter()
                .all(|&v| v == hex_audio::spectrum::FLOOR_DBFS)
        );

        // Peak hold mode retains high peaks across quieter frames and resets cleanly.
        view.cycle_project_spectrum_peak_mode(cx);
        assert_eq!(
            view.device_panel.project_spectrum.options.peak_mode,
            PeakMode::Hold
        );
        let held_peak_y = view.project_spectrum_layers(now, &*cx)[0]
            .peak
            .as_ref()
            .unwrap()[96][1];
        let mut quieter = hex_audio::spectrum::SpectrumFrame::silent(48_000);
        quieter.bins_dbfs = [-48.0; hex_audio::spectrum::SPECTRUM_BANDS];
        quieter.peak_dbfs = [-48.0; hex_audio::spectrum::SPECTRUM_BANDS];
        view.update_max_peak_from(&quieter);
        if let Some(res) = view.device_panel.project_spectrum.result.as_mut() {
            res.frames = Arc::from([quieter]);
            res.processed_at += Duration::from_millis(1);
        }
        view.device_panel.project_spectrum.plot_cache = None;
        let still_held_y = view.project_spectrum_layers(now, &*cx)[0]
            .peak
            .as_ref()
            .unwrap()[96][1];
        assert!(
            (still_held_y - held_peak_y).abs() < 1e-5,
            "max-hold peak survives quieter frames"
        );
        view.reset_project_spectrum_peaks(cx);
        let reset_y = view.project_spectrum_layers(now, &*cx)[0]
            .peak
            .as_ref()
            .unwrap()[96][1];
        assert!(
            reset_y < still_held_y,
            "reset clears retained max-hold peak"
        );

        // Peak Off removes peak curve cleanly.
        view.cycle_project_spectrum_peak_mode(cx);
        assert_eq!(
            view.device_panel.project_spectrum.options.peak_mode,
            PeakMode::Off
        );
        assert!(view.project_spectrum_layers(now, &*cx)[0].peak.is_none());

        // Freeze preserves snapshot past stale_after().
        view.toggle_project_spectrum_freeze(cx);
        assert!(view.device_panel.project_spectrum.options.frozen);
        let stale_time = now + Duration::from_secs(5);
        assert!(
            !view.project_spectrum_layers(stale_time, &*cx).is_empty(),
            "frozen snapshot stays visible after live freshness window expires"
        );
        view.toggle_project_spectrum_freeze(cx);
        assert!(view.project_spectrum_layers(stale_time, &*cx).is_empty());
    });

    // Hovering inside the plot paints a live crosshair readout on the isolated canvas.
    visual.run_until_parked();
    let plot_bounds = visual.debug_bounds("project-spectrum-plot").unwrap();
    visual.simulate_mouse_move(plot_bounds.center(), None, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let canvas = view
            .device_panel
            .project_spectrum
            .canvas
            .as_ref()
            .unwrap()
            .read(cx);
        let crosshair = canvas
            .build_crosshair()
            .expect("hover inside plot builds crosshair");
        assert!(crosshair.primary_label.contains("hz"));
        assert!(crosshair.secondary_label.as_ref().unwrap().contains("db"));
        assert_eq!(view.state.as_ref().unwrap().revision, revision_before);
        assert!(view.pending_requests.is_empty());
    });
}

#[gpui::test]
fn project_spectrum_control_clicks_do_not_bleed_into_plot_and_freeze_toggles_cleanly(
    cx: &mut TestAppContext,
) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();

    for expected in ["harmonics", "sub", "spectrum"] {
        let pos = visual
            .debug_bounds("project-spectrum-view")
            .expect("analyzer view selector")
            .center();
        visual.simulate_click(pos, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            editor.read_with(&visual, |view, _| view
                .device_panel
                .project_spectrum
                .options
                .view
                .label()),
            expected
        );
        if expected != "spectrum" {
            assert!(visual.debug_bounds(expected).is_some());
        }
        assert_eq!(
            visual.debug_bounds("project-spectrum-slope").is_some(),
            expected == "spectrum"
        );
        editor.read_with(&visual, |view, _| {
            assert!(!view.device_panel.project_spectrum.options.frozen)
        });
    }

    // Clicking smoothing, slope, range, and peak pills must change only their
    // own setting and never bleed through to the plot's freeze handler.
    let smooth_pos = visual
        .debug_bounds("project-spectrum-smoothing")
        .unwrap()
        .center();
    visual.simulate_click(smooth_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.device_panel.project_spectrum.options.smoothing,
            SmoothingPreset::Twelfth
        );
        assert!(
            !view.device_panel.project_spectrum.options.frozen,
            "clicking smoothing pill must not toggle freeze"
        );
    });

    for (selector, check) in [
        (
            "project-spectrum-slope",
            Box::new(|o: DisplayOptions| o.slope == SlopePreset::Steep)
                as Box<dyn Fn(DisplayOptions) -> bool>,
        ),
        (
            "project-spectrum-range",
            Box::new(|o: DisplayOptions| o.range == RangePreset::Wide96),
        ),
        (
            "project-spectrum-peak",
            Box::new(|o: DisplayOptions| o.peak_mode == PeakMode::Hold),
        ),
    ] {
        let pos = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(pos, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(
                check(view.device_panel.project_spectrum.options),
                "{selector} updated"
            );
            assert!(
                !view.device_panel.project_spectrum.options.frozen,
                "clicking {selector} must not toggle freeze"
            );
        });
    }

    // Clicking the freeze pill toggles freeze on and off cleanly in one click each.
    let freeze_pos = visual
        .debug_bounds("project-spectrum-freeze")
        .unwrap()
        .center();
    visual.simulate_click(freeze_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.project_spectrum.options.frozen,
            "first freeze pill click freezes"
        );
    });
    visual.simulate_click(freeze_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.device_panel.project_spectrum.options.frozen,
            "second freeze pill click unfreezes cleanly"
        );
    });

    // Consecutive clicks on the plot canvas itself toggle freeze on and off
    // reliably even within the OS double-click interval.
    let plot_pos = visual
        .debug_bounds("project-spectrum-plot")
        .unwrap()
        .center();
    visual.simulate_click(plot_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.project_spectrum.options.frozen,
            "plot click freezes"
        );
    });
    visual.simulate_click(plot_pos, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.device_panel.project_spectrum.options.frozen,
            "immediate second plot click unfreezes cleanly"
        );
    });
}

#[gpui::test]
fn project_insight_waveform_and_stereo_canvases_sync_and_clear_with_freshness(
    cx: &mut TestAppContext,
) {
    let (project, source, target, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();

    assert!(visual.debug_bounds("project-insight-waveform").is_some());
    assert!(visual.debug_bounds("project-spectrum-plot").is_some());
    assert!(visual.debug_bounds("project-insight-stereo").is_some());

    let lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", target.value()).into_boxed_str(),
        ))
        .unwrap();
    let x = f32::from(lane.left());
    let width = f32::from(lane.size.width);
    let y = f32::from(lane.center().y);
    let now = Instant::now();
    editor.update(&mut visual, |view, cx| {
        let project = Arc::clone(&view.state.as_ref().unwrap().project);
        view.tracks.selection.select(&project, source, false, false);
        view.selected_track = Some(source);
        let mut published = result(view, now);
        let mut insight = hex_audio::spectrum_worker::MainInsight::default();
        insight.waveform[0] = hex_audio::spectrum_worker::MainWaveformColumn {
            peak_l: 0.75,
            peak_r: 0.5,
            rms: 0.4,
            low: 0.3,
            mid: 0.1,
            high: 0.05,
            selected_peak_l: 0.42,
            selected_peak_r: 0.31,
            selected_rms: 0.25,
        };
        insight.waveform_len = 1;
        insight.scope_points[0] = [0.5, 0.5];
        insight.scope_points[1] = [-0.5, -0.5];
        insight.scope_len = 2;
        insight.correlation = 0.92;
        insight.peak_l = 0.75;
        insight.peak_r = 0.5;
        published.main_insight = Arc::new(insight);
        view.device_panel.project_spectrum.result = Some(published);
        view.sync_project_spectrum_canvas(now, cx);
        let (wf, _) = view.project_insight_data(now);
        assert_eq!(wf.columns[0].peak_l, 0.75);
        assert_eq!(
            wf.columns[0].selected_peak_l, 0.0,
            "no selection highlight by default"
        );
    });
    let toggle = |visual: &mut VisualTestContext| {
        let at = visual
            .debug_bounds("waveform-highlight-selected")
            .expect("highlight switch")
            .center();
        visual.simulate_click(at, gpui::Modifiers::default());
        visual.run_until_parked();
    };
    for expected in [0.42, 0.0, 0.42] {
        toggle(&mut visual);
        editor.update(&mut visual, |view, _| {
            assert_eq!(view.selected_track, Some(source));
            let (wf, _) = view.project_insight_data(now);
            assert_eq!(wf.columns[0].peak_l, 0.75);
            assert_eq!(wf.columns[0].selected_peak_l, expected);
        });
    }
    editor.update(&mut visual, |view, cx| {
        let project = Arc::clone(&view.state.as_ref().unwrap().project);
        let (wf, st) = view.project_insight_data(now);
        assert_eq!(wf.columns.len(), 1);
        assert_eq!(wf.columns[0].peak_l, 0.75);
        assert_eq!(wf.columns[0].selected_peak_l, 0.42);
        assert_eq!(wf.columns[0].selected_peak_r, 0.31);
        assert_eq!(wf.columns[0].selected_rms, 0.25);
        assert_eq!(wf.threshold_dbfs, Some(-6.0));
        assert_eq!(st.scope_points.len(), 2);
        assert!((st.correlation - 0.92).abs() < 1e-6);

        assert!(view.begin_time_selection_gesture(x + width * 0.25, y, true, false));
        assert!(view.update_time_selection_gesture(x + width * 0.75, y, true));
        assert_eq!(view.selected_track, Some(target));
        // Subsequent frames from the existing capture remain valid and live.
        let later = now + Duration::from_millis(16);
        let frame = view.device_panel.project_spectrum.result.as_mut().unwrap();
        frame.captured_at = later;
        frame.processed_at = later;
        let mut insight = (*frame.main_insight).clone();
        insight.waveform[0].peak_l = 0.25;
        insight.correlation = 0.5;
        frame.main_insight = Arc::new(insight);
        view.sync_project_spectrum_canvas(later, cx);
        let (waveform, stereo) = view.project_insight_data(later);
        assert_eq!(waveform.columns[0].peak_l, 0.25);
        assert_eq!(stereo.correlation, 0.5);

        let (layers, original) = view.project_spectrum_layers_and_legend(later, &*cx);
        assert_eq!(layers.len(), 2);
        assert!(view.finish_time_selection_gesture());
        assert_eq!(view.project_spectrum_ids(), [source.value()]);
        let released = view.project_spectrum_layers(later, &*cx);
        assert_eq!(released.len(), layers.len());
        assert_eq!(released.as_ptr(), layers.as_ptr());
        view.sync_project_spectrum_canvas(later, cx);
        let (waveform, stereo) = view.project_insight_data(later);
        assert_eq!(waveform.columns[0].peak_l, 0.25);
        assert_eq!(stereo.correlation, 0.5);

        // Stale snapshot clears both waveform and stereo insight cleanly,
        // while keeping the configured threshold line visible.
        let stale = now + Duration::from_secs(5);
        let (wf_stale, st_stale) = view.project_insight_data(stale);
        assert!(wf_stale.columns.is_empty());
        assert_eq!(wf_stale.threshold_dbfs, Some(-6.0));
        assert!(st_stale.scope_points.is_empty());
        assert_eq!(st_stale.correlation, 0.0);
        assert!(view.begin_time_selection_gesture(x + width * 0.1, y, true, false));
        assert_eq!(view.project_spectrum_ids(), [source.value()]);
        assert!(view.cancel_time_selection_gesture());
        assert_eq!(view.project_spectrum_ids(), [target.value()]);

        // The new track has no samples yet. Keep the fresh main signal,
        // without ever painting the former track under the new selection.
        view.sync_project_spectrum_canvas(later, cx);
        let (waveform, stereo) = view.project_insight_data(later);
        assert_eq!(waveform.columns.len(), 1);
        assert_eq!(waveform.columns[0].peak_l, 0.25);
        assert_eq!(waveform.columns[0].selected_peak_l, 0.0);
        assert_eq!(waveform.columns[0].selected_rms, 0.0);
        assert_eq!(stereo.correlation, 0.5);
        let (layers, pending) = view.project_spectrum_layers_and_legend(later, &*cx);
        assert_eq!(layers.len(), 1);
        assert_eq!(
            pending
                .iter()
                .map(|item| item.label.as_ref())
                .collect::<Vec<&str>>(),
            ["master", "target"]
        );
        assert!(view.project_spectrum_layers(stale, &*cx).is_empty());
        assert!(view.project_insight_data(stale).0.columns.is_empty());

        // A rapid return to the same IDs still awaits a new selection token.
        view.tracks.selection.select(&project, source, false, false);
        view.selected_track = Some(source);
        view.device_panel.project_spectrum.awaiting_selection = true;
        let (layers, returning) = view.project_spectrum_layers_and_legend(later, &*cx);
        assert_eq!(layers.len(), 1);
        assert_eq!(returning, original);
        let (waveform, _) = view.project_insight_data(later);
        assert_eq!(waveform.columns[0].peak_l, 0.25);
        assert_eq!(waveform.columns[0].selected_peak_l, 0.0);
        view.device_panel.project_spectrum.awaiting_selection = false;
        view.tracks.selection.select(&project, target, false, false);
        view.selected_track = Some(target);
        view.device_panel.project_spectrum.result = Some(result(view, later));
        let (layers, ready) = view.project_spectrum_layers_and_legend(later, &*cx);
        assert_eq!(layers.len(), 2);
        assert_eq!(ready, pending);
    });
    visual.run_until_parked();
}

#[gpui::test]
fn selected_solo_waveform_uses_final_stereo_output_only_for_the_complete_solo_set(
    cx: &mut TestAppContext,
) {
    use hex_project::TrackCommand;
    let mut model = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let [kick, other] = ["kick", "bass"].map(|name| {
        let Created::Track(id) = model
            .execute(Command::from(TrackCommand::AddTrack { name: name.into() }))
            .unwrap()
        else {
            panic!("track")
        };
        id
    });
    model
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[kick, other]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap();
    let (handle, editor) = editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        view.device_panel.project_spectrum.highlight_selected = true;
        let mut check = |project: &Project, selected: &[hex_project::TrackId], applied, full| {
            publish(view, project.clone());
            view.tracks.selection = Default::default();
            for (i, &id) in selected.iter().enumerate() {
                view.tracks.selection.select(project, id, false, i != 0);
            }
            assert_eq!(
                view.project_spectrum_ids(),
                selected.iter().map(|id| id.value()).collect::<Vec<_>>()
            );
            let revision = crate::editor::audio_admission::ProjectRevision {
                generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
            };
            view.audio_pub.audio_admission.canonical_revision(revision);
            view.audio_pub.audio_admission.applied(revision, 7);
            let now = Instant::now();
            let mut published = result(view, now);
            published.applied_revision = applied;
            let insight = Arc::make_mut(&mut published.main_insight);
            // The final transient is delayed relative to the direct track tap.
            insight.waveform_len = 2;
            insight.waveform[0].selected_peak_l = 0.6;
            insight.waveform[1].peak_l = 0.9;
            insight.waveform[1].peak_r = 0.7;
            insight.waveform[1].rms = 0.5;
            view.device_panel.project_spectrum.result = Some(published);
            view.device_panel.project_spectrum.insight_cache = None;
            let (wf, _) = view.project_insight_data(now);
            let hit = &wf.columns[1];
            assert_eq!(wf.columns[0].selected_peak_l, if full { 0. } else { 0.6 });
            assert_eq!(
                (hit.selected_peak_l, hit.selected_peak_r, hit.selected_rms),
                if full { (0.9, 0.7, 0.5) } else { (0., 0., 0.) }
            );
        };
        check(model.project(), &[kick], 7, false);
        let mut all: Vec<_> = model.project().tracks().iter().map(|t| t.id()).collect();
        all.sort_by_key(|t| t.value());
        check(model.project(), &all, 7, true);
        model
            .execute(Command::from(TrackCommand::ToggleSolo {
                track: kick,
                exclusive: true,
            }))
            .unwrap();
        check(model.project(), &[kick], 6, false);
        check(model.project(), &[kick], 7, true);
        model
            .execute(Command::from(TrackCommand::ToggleSoloLock { track: other }))
            .unwrap();
        check(model.project(), &[kick], 7, false);
        check(model.project(), &[kick, other], 7, true);

        // A commit can reach the editor before the next analyzed block.
        // Another fresh frame from the same output must keep its proven
        // main overlay instead of flashing the direct taps for one paint.
        model
            .execute(Command::from(TrackCommand::Gain {
                track: kick,
                gain: 0.5,
            }))
            .unwrap();
        publish(view, model.project().clone());
        let next = crate::editor::audio_admission::ProjectRevision {
            generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
        };
        view.audio_pub.audio_admission.canonical_revision(next);
        view.audio_pub.audio_admission.applied(next, 8);
        let spectrum = &mut view.device_panel.project_spectrum;
        let old = spectrum.result.as_mut().unwrap();
        old.main_insight = Arc::new((*old.main_insight).clone());
        spectrum.insight_cache = None;
        let (wf, _) = view.project_insight_data(Instant::now());
        assert_eq!(wf.columns[1].selected_peak_l, 0.9);
        assert_eq!(wf.columns[0].selected_peak_l, 0.0);

        let spectrum = &mut view.device_panel.project_spectrum;
        spectrum.result.as_mut().unwrap().selection.token += 1;
        spectrum.insight_cache = None;
        let (wf, _) = view.project_insight_data(Instant::now());
        assert_eq!(wf.columns[0].selected_peak_l, 0.6);
    });
}

#[gpui::test]
fn spectrum_listening_controls_toggle_without_freezing_and_reset_on_close(cx: &mut TestAppContext) {
    use hex_audio::reference_player::MonitorBand;
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    for (selector, expected) in [
        ("project-spectrum-listen-low", MonitorBand::Low),
        ("project-spectrum-listen-low", MonitorBand::Full),
        ("project-spectrum-listen-sub", MonitorBand::Sub),
        ("project-spectrum-listen-low", MonitorBand::Low),
        ("project-spectrum-listen-full", MonitorBand::Full),
        ("project-spectrum-listen-mid", MonitorBand::Mid),
        ("project-spectrum-listen-full", MonitorBand::Full),
        ("project-spectrum-listen-presence", MonitorBand::Presence),
        ("project-spectrum-listen-full", MonitorBand::Full),
        ("project-spectrum-listen-high", MonitorBand::High),
        ("project-spectrum-toggle", MonitorBand::Full),
    ] {
        let pos = visual.debug_bounds(selector).expect(selector).center();
        visual.simulate_click(pos, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual
                .debug_bounds("project-spectrum-listening-range")
                .is_some(),
            expected != MonitorBand::Full,
            "{selector} must visibly identify the active frequency range"
        );
        if expected == MonitorBand::Mid {
            let freeze = visual
                .debug_bounds("project-spectrum-freeze")
                .unwrap()
                .center();
            visual.simulate_click(freeze, Modifiers::default());
            visual.run_until_parked();
            fixture.editor.update(&mut visual, |view, _| {
                let config = view.project_spectrum_config(Vec::new());
                assert_eq!(config.badge, Some(SharedString::from("frozen")));
                let response = config.response.unwrap();
                let hz = |x: f32| config.min_hz * (config.max_hz / config.min_hz).powf(x);
                let [low, high] = response.passbands[0].map(hz);
                assert!((low - 250.0).abs() < 0.1 && (high - 2000.0).abs() < 0.1);
                for edge in response.passbands[0] {
                    assert!(
                        (sample_normalized_curve(&response.curve_db, edge) + 3.01).abs() < 0.05
                    );
                }
            });
            visual.simulate_click(freeze, Modifiers::default());
            visual.run_until_parked();
        }
        if selector != "project-spectrum-toggle" {
            let plot = visual.debug_bounds("project-spectrum-plot").unwrap();
            visual.simulate_mouse_move(
                point(plot.left() + px(25.0), plot.bottom() - px(26.0)),
                None,
                Modifiers::default(),
            );
            visual.run_until_parked();
            fixture.editor.read_with(&visual, |view, cx| {
                let canvas = view
                    .device_panel
                    .project_spectrum
                    .canvas
                    .as_ref()
                    .unwrap()
                    .read(cx);
                let label = canvas.build_crosshair().unwrap().secondary_label.unwrap();
                assert_eq!(
                    label.contains("filter"),
                    expected != MonitorBand::Full,
                    "{selector}: {label}"
                );
            });
        }
        fixture.editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .reference_snapshot()
                    .unwrap()
                    .monitor
                    .band(),
                expected,
                "{selector}"
            );
            assert!(!view.device_panel.project_spectrum.options.frozen);
        });
    }
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn spectrum_listening_edges_drag_and_reset_before_bypass(cx: &mut TestAppContext) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let low = visual
        .debug_bounds("project-spectrum-listen-low")
        .unwrap()
        .center();
    visual.simulate_click(low, Modifiers::default());
    visual.run_until_parked();
    let plot = spectrum_plot_bounds(visual.debug_bounds("project-spectrum-plot").unwrap(), true);
    let at = |hz: f32| {
        point(
            plot.left() + plot.size.width * ((hz / 20.0).log10() / 3.0),
            plot.center().y,
        )
    };
    for (from, to) in [(250., 900.), (60., 150.)] {
        visual.simulate_mouse_down(at(from), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(at(to), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at(to), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    for (expected, modified) in [([150., 900.], true), ([60., 250.], false)] {
        fixture.editor.update(&mut visual, |view, _| {
            let config = view.project_spectrum_config(Vec::new());
            assert_eq!(view.spectrum_monitor_band().unwrap().modified(), modified);
            let actual = config.response.unwrap().passbands[0].map(|x| 20.0 * 1000_f32.powf(x));
            for (hz, target) in actual.into_iter().zip(expected) {
                assert!((hz - target).abs() < 1.0, "expected {target} hz, got {hz}");
            }
            assert_ne!(config.badge, Some(SharedString::from("frozen")));
        });
        let button = visual
            .debug_bounds("project-spectrum-listen-low")
            .unwrap()
            .center();
        visual.simulate_click(button, Modifiers::default());
        visual.run_until_parked();
    }
    assert!(
        visual
            .debug_bounds("project-spectrum-listening-range")
            .is_none()
    );
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn spectrum_combines_adjacent_and_separated_listening_bands(cx: &mut TestAppContext) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    for (selector, probes) in [
        (
            "project-spectrum-listen-presence",
            [false, false, true, false],
        ),
        ("project-spectrum-listen-high", [false, false, true, true]),
        ("project-spectrum-listen-low", [true, false, true, true]),
        (
            "project-spectrum-listen-presence",
            [true, false, false, true],
        ),
    ] {
        let button = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(
            button,
            Modifiers {
                platform: true,
                ..Default::default()
            },
        );
        visual.run_until_parked();
        fixture.editor.update(&mut visual, |view, _| {
            let response = view.project_spectrum_config(Vec::new()).response.unwrap();
            assert_eq!(response.passbands.len(), if probes[0] { 2 } else { 1 });
            for (hz, passes) in [120_f32, 800., 3000., 12000.].into_iter().zip(probes) {
                let db = sample_normalized_curve(&response.curve_db, (hz / 20.).log10() / 3.);
                assert!(
                    if passes { db > -1. } else { db < -18. },
                    "{selector}: {hz} Hz, {db} dB"
                );
            }
        });
    }
    // A plain click on one of several selected bands isolates it.
    let low = visual
        .debug_bounds("project-spectrum-listen-low")
        .unwrap()
        .center();
    visual.simulate_click(low, Modifiers::default());
    visual.run_until_parked();
    let reference = visual.debug_bounds("reference-player-mode").unwrap();
    visual.simulate_click(reference.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("reference-player").is_some());
    fixture.editor.read_with(&visual, |view, _| {
        assert_eq!(view.spectrum_monitor_band(), Some(MonitorBand::Low.into()));
    });
    let full = visual
        .debug_bounds("project-spectrum-listen-full")
        .unwrap()
        .center();
    visual.simulate_click(full, Modifiers::default());
    visual.run_until_parked();
    fixture.editor.update(&mut visual, |view, _| {
        assert!(view.project_spectrum_config(Vec::new()).response.is_none())
    });
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn waveform_threshold_badge_clears_the_reference_button(cx: &mut TestAppContext) {
    let (handle, editor) = editor_window(cx, Project::new(48_000).unwrap(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(880.0), px(800.0)));
    for height in [120.0, 72.0, 300.0] {
        editor.update(&mut visual, |view, cx| {
            view.device_panel.project_spectrum.height = height;
            cx.notify();
        });
        visual.run_until_parked();
        let scale = visual.update(|window, _| window.scale_factor());
        let button = visual
            .debug_bounds("reference-player-mode")
            .unwrap()
            .scale(scale);
        let toggle = visual
            .debug_bounds("waveform-highlight-selected")
            .unwrap()
            .scale(scale);
        assert!(toggle.right() <= button.left());
        assert!(
            toggle.left()
                >= visual
                    .debug_bounds("project-insight-waveform")
                    .unwrap()
                    .scale(scale)
                    .left()
        );
        // The two waveform badges are canvas paint, with the dB readout on the right.
        let badge = visual
            .rendered_filled_quads("project-insight-waveform")
            .into_iter()
            .map(|(bounds, _)| bounds)
            .filter(|bounds| bounds.size.height == px(14.0).scale(scale))
            .find(|bounds| bounds.left() > button.left() && bounds.right() < button.right())
            .expect("visible threshold badge");
        assert!(
            !button.intersects(&badge),
            "height {height}: {button:?} overlaps {badge:?}"
        );
    }
}

#[gpui::test]
fn terrain_switch_has_equal_panes_and_restores_the_original_plot(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let revision = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().revision);
    for id in [
        "show-terrain",
        "terrain-freeze",
        "terrain-mono",
        "show-spectrum",
    ] {
        let button = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        if id != "show-spectrum" {
            let a = visual.debug_bounds("terrain-reference").unwrap();
            let b = visual.debug_bounds("terrain-mix").unwrap();
            assert!((f32::from(a.size.width - b.size.width)).abs() <= 1.0);
            assert!(a.right() <= b.left());
            assert!(visual.debug_bounds("terrain-empty").is_some());
        }
    }
    assert!(visual.debug_bounds("project-spectrum-plot").is_some());
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.project_spectrum.options.frozen);
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(view.pending_requests.is_empty());
    });
}

#[cfg(target_os = "macos")]
#[test]
fn replacing_a_terrain_image_preserves_in_flight_textures() {
    TestAppContext::verify_image_retirement().expect("offscreen image retirement");
}

#[gpui::test]
fn spectrogram_moves_between_insight_and_one_resizable_window(cx: &mut TestAppContext) {
    fn click(visual: &mut VisualTestContext, id: &'static str) {
        let bounds = visual
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }

    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut main = VisualTestContext::from_window(handle, cx);
    main.simulate_resize(size(px(1280.), px(800.)));
    main.run_until_parked();
    let original = main.debug_bounds("project-spectrum-plot").unwrap();
    let revision = editor.read_with(&main, |v, _| v.state.as_ref().unwrap().revision);

    click(&mut main, "show-spectrogram");
    assert!(main.debug_bounds("spectrogram-plot").is_some());
    assert!(main.debug_bounds("project-spectrum-plot").is_none());
    click(&mut main, "spectrogram-pop-out");
    assert_eq!(main.debug_bounds("project-spectrum-plot"), Some(original));
    assert!(main.debug_bounds("spectrogram-plot").is_none());
    let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
    let mut detached = VisualTestContext::from_window(other, cx);
    detached.simulate_resize(size(px(520.), px(180.)));
    detached.run_until_parked();
    let small = detached.debug_bounds("spectrogram-plot").unwrap();
    detached.simulate_resize(size(px(1000.), px(500.)));
    detached.run_until_parked();
    let large = detached.debug_bounds("spectrogram-plot").unwrap();
    assert!(large.size.width > small.size.width && large.size.height > small.size.height);
    click(&mut main, "show-spectrogram");
    assert_eq!(cx.windows().len(), 2);
    click(&mut main, "project-spectrum-pane-toggle");
    assert!(main.debug_bounds("project-spectrum").is_none());
    assert!(detached.debug_bounds("spectrogram-message").is_some());
    editor.update(&mut main, |view, cx| {
        let live = view
            .active_spectrogram(false, cx)
            .expect("detached capture");
        let mix = result(view, Instant::now());
        live.update(cx, |plot, cx| {
            plot.observe(view.project_generation, None, Some(&mix), cx)
        });
    });
    detached.run_until_parked();
    assert!(detached.debug_bounds("spectrogram-message").is_none());
    click(&mut detached, "spectrogram-dock");
    assert_eq!(cx.windows().len(), 1);
    assert!(main.debug_bounds("spectrogram-plot").is_some());
    assert!(
        main.debug_bounds("spectrogram-message").is_none(),
        "dock preserves history"
    );
    editor.update(&mut main, |view, cx| {
        assert!(view.active_spectrogram(false, cx).is_none());
        let live = view.active_spectrogram(true, cx).unwrap();
        live.update(cx, |plot, cx| {
            plot.observe(view.project_generation + 1, None, None, cx)
        });
    });
    main.run_until_parked();
    assert!(
        main.debug_bounds("spectrogram-message").is_some(),
        "clear old project audio"
    );
    click(&mut main, "show-spectrum");
    assert_eq!(main.debug_bounds("project-spectrum-plot"), Some(original));

    for close_owner in [false, true] {
        click(&mut main, "show-spectrogram");
        click(&mut main, "spectrogram-pop-out");
        assert_eq!(cx.windows().len(), 2);
        if close_owner {
            main.update(|window, _| window.remove_window());
            cx.run_until_parked();
            assert!(cx.windows().is_empty());
        } else {
            let other = cx.windows().into_iter().find(|h| *h != handle).unwrap();
            VisualTestContext::from_window(other, cx).update(|window, _| window.remove_window());
            main.run_until_parked();
            assert_eq!(main.debug_bounds("project-spectrum-plot"), Some(original));
            assert_eq!(cx.windows().len(), 1);
            assert!(editor.read_with(&main, |v, cx| v.active_spectrogram(true, cx).is_none()));
        }
    }
    editor.read_with(cx, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().revision, revision);
        assert!(v.pending_requests.is_empty());
    });
}

#[gpui::test]
fn spectrum_listening_handle_sweeps_without_resizing_and_resets(cx: &mut TestAppContext) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();
    let button = "project-spectrum-listen-low";
    let click = |visual: &mut VisualTestContext| {
        let at = visual.debug_bounds(button).unwrap().center();
        visual.simulate_click(at, Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual);
    let preset = visual.rendered_background(button).unwrap();
    let plot = spectrum_plot_bounds(visual.debug_bounds("project-spectrum-plot").unwrap(), true);
    let x = |hz: f32| plot.left() + plot.size.width * ((hz / 20.).log10() / 3.);
    let start = point(x((60_f32 * 250.).sqrt()) + px(2.), plot.bottom() - px(7.));
    let octave = plot.size.width * (2_f32.log10() / 3.);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    for (shift, low, high) in [
        (1., 120, 500),
        (2., 240, 1000),
        (-8., 20, 83),
        (1., 120, 500),
    ] {
        let at = point(start.x + octave * shift, start.y);
        visual.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        fixture.editor.read_with(&visual, |view, _| {
            let actual = view.spectrum_monitor_band().unwrap();
            assert_eq!(actual.cutoffs_hz(), ((low > 20).then_some(low), Some(high)));
            assert!(actual.modified() && actual.contains(MonitorBand::Low));
            assert!(!view.device_panel.project_spectrum.options.frozen);
        });
    }
    visual.simulate_mouse_up(
        point(start.x + octave, start.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert_ne!(visual.rendered_background(button).unwrap(), preset);
    click(&mut visual);
    assert_eq!(visual.rendered_background(button), Some(preset));
    fixture.editor.read_with(&visual, |view, _| {
        assert_eq!(view.spectrum_monitor_band(), Some(MonitorBand::Low.into()))
    });
    click(&mut visual);
    fixture.editor.read_with(&visual, |view, _| {
        assert_eq!(view.spectrum_monitor_band(), Some(MonitorBand::Full.into()))
    });
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn spectrum_listening_compact_handle_moves_open_ends_and_restores_them(cx: &mut TestAppContext) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    fixture.editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        cx.notify();
    });
    visual.simulate_resize(size(px(1280.), px(420.)));
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("project-spectrum").unwrap().size.height,
        px(30.)
    );
    for (selector, band, center, shift, expected) in [
        (
            "project-spectrum-listen-sub",
            MonitorBand::Sub,
            (20_f32 * 60.).sqrt(),
            1.,
            (Some(40), Some(120)),
        ),
        (
            "project-spectrum-listen-high",
            MonitorBand::High,
            (6000_f32 * 20000.).sqrt(),
            -1.,
            (Some(3000), Some(10000)),
        ),
    ] {
        let button = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(button, Modifiers::default());
        visual.run_until_parked();
        let plot =
            spectrum_plot_bounds(visual.debug_bounds("project-spectrum-plot").unwrap(), false);
        let start = point(
            plot.left() + plot.size.width * ((center / 20.).log10() / 3.),
            plot.bottom() - px(2.),
        );
        let end = point(
            start.x + plot.size.width * (shift * 2_f32.log10() / 3.),
            start.y,
        );
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        fixture.editor.read_with(&visual, |view, _| {
            assert_eq!(view.spectrum_monitor_band().unwrap().cutoffs_hz(), expected)
        });
        visual.simulate_mouse_move(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        fixture.editor.read_with(&visual, |view, _| {
            assert_eq!(view.spectrum_monitor_band(), Some(band.into()))
        });
    }
    drop(visual);
    fixture.finish(cx);
}

#[gpui::test]
fn spectrum_listening_sweeps_and_resets_joined_presets_but_leaves_gaps_alone(
    cx: &mut TestAppContext,
) {
    let fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();
    let click = |visual: &mut VisualTestContext, selector, combine| {
        let at = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(
            at,
            Modifiers {
                platform: combine,
                ..Default::default()
            },
        );
        visual.run_until_parked();
    };
    let low = "project-spectrum-listen-low";
    click(&mut visual, low, false);
    click(&mut visual, "project-spectrum-listen-mid", true);
    let joined = MonitorSelection::from(MonitorBand::Low).toggle(MonitorBand::Mid);
    let plot = spectrum_plot_bounds(visual.debug_bounds("project-spectrum-plot").unwrap(), true);
    let grip = |upper: f32| {
        point(
            plot.left() + plot.size.width * (((60. * upper).sqrt() / 20.).log10() / 3.),
            plot.bottom() - px(7.),
        )
    };
    let start = grip(2000.);
    let end = point(start.x + plot.size.width * (2_f32.log10() / 3.), start.y);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    fixture.editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.spectrum_monitor_band().unwrap(),
            joined.with_cutoffs(Some(120), Some(4000)).unwrap()
        );
    });
    click(&mut visual, low, false);
    fixture.editor.read_with(&visual, |view, _| {
        assert_eq!(view.spectrum_monitor_band(), Some(joined))
    });
    click(&mut visual, "project-spectrum-listen-high", true);
    visual.simulate_mouse_move(grip(20000.), None, Modifiers::default());
    visual.run_until_parked();
    assert_ne!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::OpenHand)
    );
    drop(visual);
    fixture.finish(cx);
}
