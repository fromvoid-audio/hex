use super::*;
use gpui::{AppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use hex_project::{AudioEventEdit, Command};

#[gpui::test]
fn clip_waveform_scale_toggle_is_independent_and_survives_view_switches(cx: &mut TestAppContext) {
    use super::super::waveform::WaveformAmplitudeScale;

    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.timeline_caches
            .waveform_geometry_cache
            .set_amplitude_scale(WaveformAmplitudeScale::Decibel);
        assert_eq!(
            view.audio_detail.waveform_geometry_cache.amplitude_scale(),
            WaveformAmplitudeScale::Linear
        );
        cx.notify();
    });
    visual.run_until_parked();
    let toggle = visual.debug_bounds("audio-waveform-scale").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.audio_detail.waveform_geometry_cache.amplitude_scale(),
            WaveformAmplitudeScale::Decibel
        );
        assert_eq!(
            view.timeline_caches
                .waveform_geometry_cache
                .amplitude_scale(),
            WaveformAmplitudeScale::Decibel
        );
    });
    let source = visual.debug_bounds("audio-source-tab").unwrap();
    visual.simulate_click(source.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_detail.event.source_view);
        assert_eq!(
            view.audio_detail.waveform_geometry_cache.amplitude_scale(),
            WaveformAmplitudeScale::Decibel
        );
    });
    let toggle = visual.debug_bounds("audio-waveform-scale").unwrap();
    visual.simulate_click(toggle.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.audio_detail.waveform_geometry_cache.amplitude_scale(),
            WaveformAmplitudeScale::Linear
        );
        assert_eq!(
            view.timeline_caches
                .waveform_geometry_cache
                .amplitude_scale(),
            WaveformAmplitudeScale::Decibel
        );
    });
}

#[gpui::test]
fn retained_source_selector_dispatches_and_acknowledges_event_activation(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::pump;
    use hex_session::service::Request;
    cx.update(super::super::bind_editor_keys);
    let (files, handle, editor) = super::super::clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    let (clip, generation) = editor.read_with(&visual, |view, _| {
        (
            view.state.as_ref().unwrap().project.tracks()[0].clips()[0].id(),
            view.project_generation,
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetActive {
                    events: vec![1],
                    active: false
                }
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(clip)
        ))))
    });
    pump(&editor, &mut visual);
    let (clips, revision) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (
            state.project.tracks()[0]
                .clips()
                .iter()
                .map(|clip| clip.id())
                .collect(),
            state.revision,
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::GroupClips {
            project_generation: generation,
            revision,
            clips
        }))
    });
    pump(&editor, &mut visual);
    let group = editor.update(&mut visual, |view, cx| {
        let group = view.state.as_ref().unwrap().project.tracks()[0].clips()[0].id();
        view.selected_clip = Some(group);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        cx.notify();
        group
    });
    visual.run_until_parked();
    let event = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(
        event.left() + event.size.width * 0.25,
        event.top() + px(2.0),
    );
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(down, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let source = visual
        .debug_bounds("audio-retained-source")
        .expect("retained source selector");
    let button = point(
        source.left() + source.size.width * 0.5,
        source.top() + source.size.height * 0.5,
    );
    visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("/");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(group)
            .unwrap()
            .audio_events();
        let root = events
            .sources
            .iter()
            .find(|root| root.id == events.events[0].source)
            .unwrap();
        assert!(root.clip.audio_events().events[0].active);
    });
    let before_gain = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let grip = visual.debug_bounds("audio-event-gain-1").unwrap();
    let from = grip.center();
    let to = point(from.x, from.y + px(20.0));
    visual.simulate_mouse_down(
        from,
        MouseButton::Left,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(group)
            .unwrap()
            .audio_events();
        let root = events
            .sources
            .iter()
            .find(|root| root.id == events.events[0].source)
            .unwrap();
        assert_eq!(root.clip.audio_events().events[0].gain.millidb(), -2000);
        assert_eq!(events.events[0].gain, hex_project::ClipGain::UNITY);
    });
    let after_gain = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(&visual, |view, _| view
            .state
            .as_ref()
            .unwrap()
            .project
            .snapshot()),
        before_gain
    );
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(&visual, |view, _| view
            .state
            .as_ref()
            .unwrap()
            .project
            .snapshot()),
        after_gain
    );
    let path = files.root().join("retained-event-gain.hex");
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Open(path)))
    });
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(&visual, |view, _| view
            .state
            .as_ref()
            .unwrap()
            .project
            .snapshot()),
        after_gain
    );
}

#[gpui::test]
fn nested_source_controls_reactivate_the_selected_inner_event(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::pump;
    use hex_session::service::Request;
    cx.update(super::super::bind_editor_keys);
    let (_files, handle, editor) = super::super::clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    let clip = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].clips()[0].id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::SetActive {
                    events: vec![1],
                    active: false
                },
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(clip)
        ))))
    });
    pump(&editor, &mut visual);
    let group = |editor: &gpui::Entity<super::super::EditorView>,
                 visual: &mut VisualTestContext| {
        let (clips, revision, generation) =
            editor.read_with(visual, |view: &super::super::EditorView, _| {
                (
                    view.state.as_ref().unwrap().project.tracks()[0]
                        .clips()
                        .iter()
                        .map(|clip| clip.id())
                        .collect(),
                    view.state.as_ref().unwrap().revision,
                    view.project_generation,
                )
            });
        editor.update(visual, |view: &mut super::super::EditorView, _| {
            assert!(view.enqueue(Request::GroupClips {
                project_generation: generation,
                revision,
                clips
            }))
        });
        pump(editor, visual);
        editor.read_with(visual, |view: &super::super::EditorView, _| {
            view.state.as_ref().unwrap().project.tracks()[0].clips()[0].id()
        })
    };
    let first = group(&editor, &mut visual);
    let end = editor.read_with(&visual, |view, _| {
        let clip = view.state.as_ref().unwrap().project.clip(first).unwrap();
        clip.start() + clip.duration() + clip.duration() / 2
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: first,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: end
                },
            }
        ))))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(first)
        ))))
    });
    pump(&editor, &mut visual);
    let outer = group(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .clip(outer)
                .unwrap()
                .audio_events()
                .sources
                .iter()
                .any(|root| root.clip.has_retained_audio_roots())
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.selected_clip = Some(outer);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        cx.notify();
    });
    visual.run_until_parked();
    let waveform = visual.debug_bounds("audio-event-1").unwrap();
    let event = point(
        waveform.left() + waveform.size.width * 0.25,
        waveform.top() + px(2.0),
    );
    visual.simulate_mouse_down(event, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(event, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.audio_detail.event.selected.is_some(),
            "selection={:?}, bounds={:?}, events={:?}, error={:?}",
            view.audio_detail.event.selected,
            view.audio_detail.event.frame_bounds,
            view.state
                .as_ref()
                .unwrap()
                .project
                .clip(outer)
                .unwrap()
                .audio_events()
                .events,
            view.error
        );
    });
    for selector in ["audio-retained-source", "audio-retained-down"] {
        let bounds = visual.debug_bounds(selector).expect(selector);
        let button = point(
            bounds.left() + bounds.size.width * 0.5,
            bounds.top() + bounds.size.height * 0.5,
        );
        visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    visual.simulate_keystrokes("/");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let outer = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(outer)
            .unwrap()
            .audio_events();
        let inner = outer
            .sources
            .iter()
            .find(|root| root.clip.has_retained_audio_roots())
            .unwrap()
            .clip
            .audio_events();
        let leaf = inner
            .sources
            .iter()
            .find(|root| root.id == inner.events[0].source)
            .unwrap();
        assert!(leaf.clip.audio_events().events[0].active);
    });
    let bounds = visual.debug_bounds("audio-retained-up").unwrap();
    let up = point(
        bounds.left() + bounds.size.width * 0.5,
        bounds.top() + bounds.size.height * 0.5,
    );
    visual.simulate_mouse_down(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let (path, event) = view.audio_detail.event.retained_selection.as_ref().unwrap();
        assert_eq!(path.len(), 1);
        assert_eq!(*event, 1);
    });
}

#[gpui::test]
fn slash_toggles_the_focused_selected_audio_event_and_paints_it_inactive(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let point = point(
        bounds.origin.x + bounds.size.width * 0.125,
        bounds.top() + px(26.0),
    );
    visual.simulate_mouse_down(point, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(point, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("/");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(matches!(view.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_clip()), Some(hex_project::ClipCommand::EditAudioEvents { clip: id, operation: AudioEventEdit::SetActive { events, active: false } }) if *id == clip && events == &[1]));
    });
    assert!(visual.debug_bounds("audio-event-1-inactive").is_some());
}

#[gpui::test]
fn slash_mutes_and_unmutes_selected_time_range_and_preserves_selection(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (_files, handle, editor) = super::super::clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    let clip = editor.update(&mut visual, |view, cx| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let clip = track.clips()[0].id();
        view.selected_track = Some(track.id());
        view.selected_clip = Some(clip);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        cx.notify();
        clip
    });
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("audio-events-waveform")
        .expect("event canvas");
    let down = point(
        bounds.origin.x + bounds.size.width * 0.25,
        bounds.origin.y + px(10.0),
    );
    let up = point(bounds.origin.x + bounds.size.width * 0.75, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let range = editor.read_with(&visual, |view, _| {
        view.audio_detail.event.range.expect("time selection")
    });
    assert!(range.0 < range.1);

    // First `/` mutes the selected time range and keeps the selection intact.
    visual.simulate_keystrokes("/");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            matches!(view.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_clip()),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    clip: id,
                    operation: AudioEventEdit::SetRangeActive {
                        start,
                        end,
                        active: false,
                    },
                }) if *id == clip && (*start, *end) == range
            )
        );
        assert_eq!(view.audio_detail.event.range, Some(range));
    });
    super::workflow_tests::pump(&editor, &mut visual);
    let muted_id = editor.read_with(&visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let middle = events
            .events
            .iter()
            .find(|e| (e.start, e.end) == range)
            .expect("split muted event");
        assert!(!middle.active);
        assert_eq!(
            events.range_has_active_events(range.0, range.1),
            Some(false)
        );
        assert_eq!(view.audio_detail.event.range, Some(range));
        middle.id
    });
    assert_eq!(muted_id, 2);
    assert!(visual.debug_bounds("audio-event-2-inactive").is_some());

    // Pressing `/` again on the same time selection unmutes it.
    visual.simulate_keystrokes("/");
    super::workflow_tests::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let middle = events
            .events
            .iter()
            .find(|e| (e.start, e.end) == range)
            .expect("unmuted event");
        assert!(middle.active);
        assert_eq!(events.range_has_active_events(range.0, range.1), Some(true));
    });
    assert!(visual.debug_bounds("audio-event-2-inactive").is_none());
}

#[gpui::test]
fn play_start_marker_follows_clip_phase_and_viewport_without_editing(cx: &mut TestAppContext) {
    use crate::theme;
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let marker = visual
        .debug_bounds("audio-play-start-marker")
        .expect("plain audio play start");
    assert!((marker.left() - body.left()).abs() < px(1.0));
    editor.update(&mut visual, |v, cx| {
        let prior = v.state.as_ref().unwrap();
        let mut model = hex_project::Editor::new(prior.project.as_ref().clone(), 8).unwrap();
        model
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::CycleRange {
                        start: 24_000,
                        end: 48_000,
                        looping: true,
                    },
                },
            ))
            .unwrap();
        model
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: hex_project::TrimEdge::Left,
                frame: 6_000,
            }))
            .unwrap();
        v.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
            project: std::sync::Arc::new(model.project().clone()),
            canonical_audio_source: prior.canonical_audio_source.clone(),
            comparison_audio: prior.comparison_audio.clone(),
            waveforms: prior.waveforms.clone(),
            source_overviews: prior.source_overviews.clone(),
            audio_clip_waveforms: prior.audio_clip_waveforms.clone(),
            midi_preview: prior.midi_preview.clone(),
            gain_preview: prior.gain_preview.clone(),
            timeline_frames: prior.timeline_frames,
            can_undo: prior.can_undo,
            can_redo: prior.can_redo,
            revision: prior.revision + 1,
            unsaved: prior.unsaved,
            document_path: prior.document_path.clone(),
        }));
        cx.notify();
    });
    visual.run_until_parked();
    let original = editor.read_with(&visual, |v, _| {
        (v.state.as_ref().unwrap().project.clone(), v.selected_clip)
    });
    for (index, (viewport, expected)) in [
        (None, Some(30_000.0 / 96_000.0)),
        (
            Some(Viewport {
                start: 24_000,
                length: 24_000,
            }),
            Some(0.25),
        ),
        (
            Some(Viewport {
                start: 48_000,
                length: 24_000,
            }),
            None,
        ),
        (None, Some(30_000.0 / 96_000.0)),
    ]
    .into_iter()
    .enumerate()
    {
        visual.update(|_, cx| {
            theme::apply_preferences_in(
                cx,
                if index % 2 == 0 {
                    hex_preferences::ThemePreferences::default()
                } else {
                    hex_preferences::ThemePreferences {
                        background: hex_preferences::RgbColor::new(240, 240, 240),
                        text: hex_preferences::RgbColor::new(16, 16, 16),
                        primary: hex_preferences::RgbColor::new(166, 65, 47),
                        secondary: hex_preferences::RgbColor::new(40, 88, 170),
                        ..hex_preferences::ThemePreferences::default()
                    }
                },
            );
        });
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.cursor = 40_000;
            v.audio_detail.event.viewport = viewport;
            cx.notify();
        });
        visual.run_until_parked();
        let marker = visual.debug_bounds("audio-play-start-marker");
        if let Some(fraction) = expected {
            let body = visual.debug_bounds("audio-events-waveform").unwrap();
            let marker = marker.expect("visible playback-source cursor");
            assert!((marker.left() - (body.left() + body.size.width * fraction)).abs() < px(1.0));
            assert_eq!(
                visual.rendered_background("audio-play-start-marker"),
                Some(
                    gpui::Hsla::from(gpui::rgb(theme::color_in(
                        &visual,
                        theme::PaletteRole::Text,
                    )))
                    .into(),
                )
            );
            assert_eq!(marker.size.width, px(1.0));
            assert_eq!(marker.size.height, body.size.height);
            assert!(
                !visual
                    .rendered_quad_paint_layers("audio-play-start-marker", false)
                    .is_empty()
            );
        } else {
            assert!(marker.is_none());
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(*v.state.as_ref().unwrap().project, *original.0);
            assert_eq!(v.selected_clip, original.1);
            assert!(v.test_probes.last_enqueued_edit.is_none());
        });
    }
}

#[gpui::test]
fn event_grid_paints_over_opaque_audio_at_full_and_zoomed_extents(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for viewport in [
        None,
        Some(Viewport {
            start: 12_000,
            length: 48_000,
        }),
    ] {
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = SnapGrid::Quarter;
            v.audio_detail.event.viewport = viewport;
            cx.notify();
        });
        visual.run_until_parked();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        let grid = visual
            .debug_bounds("audio-event-musical-grid")
            .expect("visible event grid");
        assert!(grid.top() >= body.top() + px(22.0));
        let frame = editor.read_with(&visual, |v, _| {
            let root = v.event_context().unwrap().1;
            let viewport = v
                .event_project_window(&root)
                .unwrap()
                .visible_unsigned()
                .unwrap();
            super::super::musical_time::grid_lines(
                &v.state.as_ref().unwrap().project,
                viewport,
                f32::from(body.size.width),
                SnapGrid::Quarter,
            )
            .into_iter()
            .find(|l| l.frame > viewport.start && l.frame < viewport.end().unwrap())
            .unwrap()
            .frame
        });
        let selector = Box::leak(format!("clip-grid-line-{frame}").into_boxed_str());
        let line = visual.debug_bounds(selector).unwrap();
        assert!(line.top() >= grid.top() && line.bottom() <= grid.bottom());
        let lines = visual.rendered_quad_paint_layers(selector, false);
        let events = visual.rendered_quad_paint_layers("audio-event-1", false);
        assert!(!lines.is_empty() && !events.is_empty());
        assert!(
            lines.iter().map(|x| x.0).min().unwrap() > events.iter().map(|x| x.0).max().unwrap(),
            "grid must remain visible over the opaque event fill"
        );
    }
}

#[gpui::test]
fn event_pointer_matches_arrangement_and_retains_move_and_trim_targets(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let gain = visual.debug_bounds("audio-event-gain-1").unwrap();
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    for (position, modifiers, expected) in [
        (
            point(b.center().x, b.bottom() - px(15.0)),
            Modifiers::default(),
            gpui::CursorStyle::Arrow,
        ),
        (
            point(b.center().x, b.top() + px(26.0)),
            Modifiers::default(),
            gpui::CursorStyle::OpenHand,
        ),
        (
            point(b.center().x, b.top() + px(26.0)),
            option,
            gpui::CursorStyle::ResizeUpDown,
        ),
        (
            point(gain.center().x, gain.bottom() - px(0.5)),
            option,
            gpui::CursorStyle::ResizeUpDown,
        ),
        (
            point(b.center().x, gain.bottom() + px(8.0)),
            Modifiers::default(),
            gpui::CursorStyle::OpenHand,
        ),
        (
            point(b.center().x, gain.bottom() + px(8.0)),
            option,
            gpui::CursorStyle::DragCopy,
        ),
        (
            point(b.left() + px(2.0), b.center().y),
            Modifiers::default(),
            gpui::CursorStyle::Arrow,
        ),
        (
            point(b.left() + px(2.0), b.top() + px(40.0)),
            Modifiers::default(),
            gpui::CursorStyle::ResizeLeftBracket,
        ),
        (
            point(b.right() - px(2.0), b.center().y),
            Modifiers::default(),
            gpui::CursorStyle::Arrow,
        ),
        (
            point(b.right() - px(2.0), b.top() + px(40.0)),
            Modifiers::default(),
            gpui::CursorStyle::ResizeRightBracket,
        ),
    ] {
        visual.simulate_modifiers_change(modifiers);
        visual.simulate_mouse_move(position, None, modifiers);
        visual.run_until_parked();
        assert_eq!(visual.rendered_cursor_style(), Some(expected));
    }
    for height in [160., 360.] {
        editor.update(&mut visual, |view, cx| {
            view.audio_detail.detail_body_height = height;
            cx.notify();
        });
        visual.run_until_parked();
        let title = visual.debug_bounds("audio-event-1-active").unwrap();
        for (modifiers, grab) in [
            (Modifiers::default(), gpui::CursorStyle::OpenHand),
            (option, gpui::CursorStyle::DragCopy),
        ] {
            visual.simulate_modifiers_change(modifiers);
            for (y, expected) in [
                (title.bottom() - px(1.), grab),
                (title.bottom(), gpui::CursorStyle::Arrow),
            ] {
                visual.simulate_mouse_move(point(title.center().x, y), None, modifiers);
                visual.run_until_parked();
                assert_eq!(
                    visual.rendered_cursor_style(),
                    Some(expected),
                    "height {height}, y {y:?}"
                );
            }
        }
    }
}

#[gpui::test]
fn x_deletes_the_focused_audio_event_range(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = point(
        bounds.origin.x + bounds.size.width * 0.25,
        bounds.origin.y + px(10.0),
    );
    let up = point(bounds.origin.x + bounds.size.width * 0.75, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    let range = editor.read_with(&visual, |view, _| view.audio_detail.event.range.unwrap());
    editor.update(&mut visual, |view, _| {
        view.persistence.close_prompt_open = true
    });
    visual.simulate_keystrokes("x");
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
    editor.update(&mut visual, |view, _| {
        view.persistence.close_prompt_open = false
    });
    visual.simulate_keystrokes("x");
    editor.read_with(&visual, |view, _| assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(), Some(hex_project::ClipCommand::EditAudioEvents { clip: id, operation: AudioEventEdit::Delete { start, end } }) if id == clip && (start, end) == range)));
}

#[gpui::test]
fn event_ruler_selection_grid_and_shortcuts_stay_inside_clip_editor(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("audio-events-waveform")
        .expect("event canvas");
    assert!(bounds.size.width > px(100.0) && bounds.size.height > px(40.0));
    let down = point(
        bounds.origin.x + bounds.size.width * 0.25,
        bounds.origin.y + px(10.0),
    );
    let up = point(bounds.origin.x + bounds.size.width * 0.75, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-time-selection").is_some());
    let cursor = editor.read_with(cx, |view, _| {
        let range = view.audio_detail.event.range.expect("selected time");
        assert!(range.0 < range.1);
        assert_eq!(view.audio_detail.event.grid, SnapGrid::Adaptive);
        view.audio_detail.event.cursor
    });
    visual.simulate_keystrokes("cmd-4");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.audio_detail.event.grid, SnapGrid::Off);
        assert_eq!(view.timeline_nav.snap_grid, SnapGrid::Adaptive);
    });
    visual.simulate_keystrokes("e");
    editor.read_with(cx,|view,_|assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),Some(hex_project::ClipCommand::EditAudioEvents{clip:id,operation:AudioEventEdit::SplitRange{start:_,end}}) if id==clip && end==cursor)));
}

#[gpui::test]
fn g_consolidates_selected_audio_events_into_one_event(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (_files, handle, editor) = super::super::clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    let clip = editor.update(&mut visual, |view, cx| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let clip = track.clips()[0].id();
        view.selected_track = Some(track.id());
        view.selected_clip = Some(clip);
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        cx.notify();
        clip
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-events-waveform").is_some());
    for operation in [
        AudioEventEdit::Split { at: 48_000 },
        AudioEventEdit::Delete {
            start: 40_000,
            end: 56_000,
        },
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(hex_session::service::Request::Edit(Command::from(
                    hex_project::ClipCommand::EditAudioEvents { clip, operation },
                )))
            );
        });
        super::super::drag::group_drag_ui_test::pump(&editor, &mut visual);
    }
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("audio-events-waveform")
        .expect("event canvas");
    let down = point(
        bounds.origin.x + bounds.size.width * 0.2,
        bounds.origin.y + px(10.0),
    );
    let up = point(
        bounds.origin.x + bounds.size.width * 0.8,
        bounds.origin.y + px(10.0),
    );
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let (range, before) = visual.update(|window, cx| {
        editor.read_with(cx, |view, _| {
            assert!(view.audio_detail.focus.is_focused(window));
            let range = view.audio_detail.event.range.expect("event range");
            assert!(range.0 > 0 && range.1 < 96_000);
            (range, view.state.as_ref().unwrap().project.snapshot())
        })
    });
    visual.simulate_keystrokes("g");
    super::super::drag::group_drag_ui_test::pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.tracks()[0].clips().len(), 1);
        assert_eq!(view.selected_clip, Some(clip));
        let item = project.clip(clip).expect("original clip stays intact");
        assert_eq!((item.start(), item.duration()), (0, 96_000));
        let events = item.editable_audio_events().unwrap();
        let grouped: Vec<_> = events
            .events
            .iter()
            .filter(|event| event.start < range.1 && range.0 < event.end)
            .collect();
        assert_eq!(
            grouped.len(),
            1,
            "selected span consolidates into 1 audio event"
        );
        assert_eq!((grouped[0].start, grouped[0].end), range);
        assert_eq!(view.audio_detail.event.selected, Some(grouped[0].id));
        assert!(view.audio_detail.event.range.is_none());
        project.snapshot()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Undo));
    });
    super::super::drag::group_drag_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let restored = view.state.as_ref().unwrap().project.snapshot();
        let mut expected = before;
        expected.next_id = restored.next_id;
        assert_eq!(restored, expected);
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Redo));
    });
    super::super::drag::group_drag_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after);
    });
    // Pressing `d` on the newly consolidated single event duplicates it cleanly.
    let grouped_id = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        project
            .clip(clip)
            .unwrap()
            .editable_audio_events()
            .unwrap()
            .events
            .iter()
            .find(|event| event.start == range.0 && event.end == range.1)
            .unwrap()
            .id
    });
    editor.update(&mut visual, |view, _| {
        view.audio_detail.event.selected = Some(grouped_id);
        view.audio_detail.event.range = None;
    });
    visual.simulate_keystrokes("d");
    super::super::drag::group_drag_ui_test::pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_events();
        let span = range.1 - range.0;
        assert!(
            events
                .events
                .iter()
                .any(|event| event.start == range.1 && event.end == range.1 + span)
        );
    });
}

#[gpui::test]
fn grouped_audio_hides_anchor_but_edits_automation_across_sources(cx: &mut TestAppContext) {
    use super::super::clip_drag_ui_test::upper_rail_owned_fixture;
    use super::super::drag::group_drag_ui_test::pump;
    use hex_session::service::Request;

    cx.update(super::super::bind_editor_keys);
    let (_files, handle, editor) = upper_rail_owned_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    visual.run_until_parked();

    let (clip, generation) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        (
            state.project.tracks()[0].clips()[0].id(),
            view.project_generation,
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::DuplicateClip(clip)
        ))));
    });
    pump(&editor, &mut visual);
    let clips = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .iter()
            .map(|clip| clip.id())
            .collect::<Vec<_>>()
    });
    let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::GroupClips {
            project_generation: generation,
            revision,
            clips,
        }));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let grouped = state.project.clip(view.selected_clip.unwrap()).unwrap();
        assert!(!grouped.audio_events().sources.is_empty());
        assert!(state.waveforms.contains_key(&grouped.asset()));
        view.audio_detail.event.source_view = true;
        // Exercise the no-prepared-composite case while retaining the original
        // anchor waveform that used to be incorrectly shown for every event.
        let mut audio_clip_waveforms = (*state.audio_clip_waveforms).clone();
        audio_clip_waveforms.remove(&grouped.id());
        let changed = hex_session::service::ViewState {
            canonical_audio_source: state.canonical_audio_source.clone(),
            comparison_audio: state.comparison_audio.clone(),
            project: std::sync::Arc::clone(&state.project),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: std::sync::Arc::new(audio_clip_waveforms),
            midi_preview: std::sync::Arc::clone(&state.midi_preview),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: state.can_undo,
            can_redo: state.can_redo,
            revision: state.revision,
            unsaved: state.unsaved,
            document_path: state.document_path.clone(),
        };
        view.state = Some(std::sync::Arc::new(changed));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("audio-source-tab-unavailable")
            .is_some()
    );
    assert!(visual.debug_bounds("audio-events-waveform").is_some());
    assert!(visual.debug_bounds("audio-event-waveform-1").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(!view.audio_detail.event.source_view)
    });
    assert!(visual.debug_bounds("audio-clip-loop-toggle").is_some());
    assert!(visual.debug_bounds("audio-source-gain-toggle").is_some());
    let button = visual
        .debug_bounds("clip-automation-open")
        .expect("group automation");
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
    let graph = visual.debug_bounds("clip-automation-graph").unwrap();
    let at = point(graph.left() + graph.size.width * 0.75, graph.center().y);
    visual.simulate_click(at, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let clip = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(view.selected_clip.unwrap())
            .unwrap();
        let domain = &clip.audio_edit().unwrap().domain;
        assert_eq!(domain.source_gain.len(), 1);
        assert!(domain.source_gain[0].frame > domain.clock.length() / 2);
        assert_eq!(clip.audio_events().sources.len(), 2);
    });
}

#[gpui::test]
fn event_drag_preview_cancel_and_revision_change_never_edit_outer_clip(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = point(
        bounds.origin.x + bounds.size.width * 0.3,
        bounds.top() + px(26.0),
    );
    let moved = point(down.x + bounds.size.width * 0.2, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.audio_detail.event.gesture.is_some())
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let changed = hex_session::service::ViewState {
            canonical_audio_source: state.canonical_audio_source.clone(),
            comparison_audio: None,
            project: state.project.clone(),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: state.audio_clip_waveforms.clone(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: state.can_undo,
            can_redo: state.can_redo,
            revision: state.revision + 1,
            unsaved: state.unsaved,
            document_path: state.document_path.clone(),
        };
        view.state = Some(std::sync::Arc::new(changed));
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
}

#[gpui::test]
fn event_move_preview_and_release_use_snapped_inner_coordinates(cx: &mut TestAppContext) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let mut canonical = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24000 },
            }))
            .unwrap();
        let next = hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: std::sync::Arc::new(canonical.project().clone()),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: true,
            can_redo: false,
            revision: 2,
            unsaved: true,
            document_path: None,
        };
        // TestPlatform has no worker/audio output; real input still goes through
        // the mounted editor and its normal command queue boundary.
        view.state = Some(std::sync::Arc::new(next));
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let original = visual.debug_bounds("audio-event-1").unwrap();
    let down = point(
        bounds.origin.x + bounds.size.width * 0.125,
        bounds.top() + px(31.0),
    );
    let up = point(bounds.origin.x + bounds.size.width * 0.5, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let preview = visual.debug_bounds("audio-event-1").unwrap();
    assert!(preview.origin.x > original.origin.x + px(20.0));
    editor.read_with(cx, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "motion is a local preview"
        )
    });
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),
            Some(hex_project::ClipCommand::EditAudioEvents { clip: id, operation: AudioEventEdit::Place { event: 1, start: 36000 } }) if id == clip));
    });
}

#[gpui::test]
fn selecting_an_off_grid_event_without_dragging_never_moves_audio(cx: &mut TestAppContext) {
    let (handle, editor, track, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let mut canonical = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24000 },
            }))
            .unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::MoveClip {
                clip,
                track,
                start: 17000,
            }))
            .unwrap();
        view.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: std::sync::Arc::new(canonical.project().clone()),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: true,
            can_redo: false,
            revision: 2,
            unsaved: true,
            document_path: None,
        }));
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let click = point(
        bounds.origin.x + bounds.size.width * 0.125,
        bounds.top() + px(26.0),
    );
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "selection alone must not snap the event's off-grid start"
        )
    });
}

#[gpui::test]
fn copying_after_an_outer_cut_uses_only_the_visible_inner_event(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let mut canonical = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24000 },
            }))
            .unwrap();
        let hex_project::Created::Clip(right) = canonical
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: 48000,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        view.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: std::sync::Arc::new(canonical.project().clone()),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: true,
            can_redo: false,
            revision: 2,
            unsaved: true,
            document_path: None,
        }));
        view.selected_clip = Some(right);
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let click = point(
        bounds.origin.x + bounds.size.width * 0.25,
        bounds.top() + px(26.0),
    );
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-c");
    editor.read_with(cx, |view, _| {
        let clipboard = view.audio_detail.event.clipboard.as_ref().unwrap();
        assert_eq!(clipboard.length, 48000);
        assert_eq!(clipboard.events[0].source_start, 48000);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn closing_events_releases_focus_and_gesture(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let click = point(body.center().x, body.center().y + px(12.0));
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    let toggle = visual.debug_bounds("clip-view-toggle").unwrap().center();
    visual.simulate_mouse_down(toggle, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(toggle, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        editor.read_with(cx, |view, _| {
            assert!(!view.audio_detail.clip_view_open);
            assert!(
                !view.audio_detail.focus.is_focused(window),
                "closed events cannot retain shortcut focus"
            );
            assert!(view.focus.is_focused(window));
            assert!(view.audio_detail.event.gesture.is_none());
        })
    })
    .unwrap();
}

#[gpui::test]
fn cropped_legacy_range_moves_stay_bounded_and_free_event_nudge_uses_canonical_placement(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let mut canonical = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 48000 },
            }))
            .unwrap();
        let hex_project::Created::Clip(middle) = canonical
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: 24000,
            }))
            .unwrap()
        else {
            panic!("split")
        };
        canonical
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip: middle,
                frame: 72000,
            }))
            .unwrap();
        view.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: std::sync::Arc::new(canonical.project().clone()),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: true,
            can_redo: false,
            revision: 2,
            unsaved: true,
            document_path: None,
        }));
        view.selected_clip = Some(middle);
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    editor.update(cx, |view, _| {
        view.audio_detail.event.grid = SnapGrid::Off;
        let (_, root, _) = view.event_context().unwrap();
        let events = view
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(view.selected_clip.unwrap())
            .unwrap()
            .editable_audio_events()
            .unwrap();
        let first = *events
            .events
            .iter()
            .find(|e| e.start == root.view_start)
            .unwrap();
        let last = *events
            .events
            .iter()
            .find(|e| e.end == root.view_end)
            .unwrap();
        let left = f32::from(bounds.origin.x);
        let width = f32::from(bounds.size.width);
        for (kind, anchor, origin, x) in [
            (
                Kind::Move {
                    event: first,
                    limits: None,
                    duplicate: false,
                },
                30000,
                left + width * 0.125,
                left,
            ),
            (
                Kind::Move {
                    event: last,
                    limits: None,
                    duplicate: false,
                },
                60000,
                left + width * 0.75,
                left + width,
            ),
            (
                Kind::RangeMove {
                    start: root.view_start,
                    end: root.view_end,
                },
                48000,
                left + width * 0.5,
                left,
            ),
        ] {
            view.audio_detail.event.gesture = Some(Gesture {
                anchor,
                pointer_x: origin,
                origin_x: origin,
                moved: false,
                kind,
                placement: None,
                operation: None,
            });
            view.event_update_pointer(x, gpui::Modifiers::default());
            let operation = view
                .audio_detail
                .event
                .gesture
                .as_ref()
                .unwrap()
                .operation
                .as_ref()
                .unwrap();
            let (start, span) = match operation {
                AudioEventEdit::Move { event, start } => (
                    *start,
                    events
                        .events
                        .iter()
                        .find(|e| e.id == *event)
                        .unwrap()
                        .length(),
                ),
                AudioEventEdit::MoveRange {
                    start,
                    end,
                    destination,
                    ..
                } => (*destination, end - start),
                _ => panic!("move"),
            };
            assert!(
                start >= root.view_start && start + span <= root.view_end,
                "move escaped visible crop: {operation:?}"
            );
        }
        view.audio_detail.event.gesture = None;
        view.audio_detail.event.selected = Some(last.id);
        view.event_nudge(true, false, false);
        assert!(
            matches!(
                (view.test_probes.last_enqueued_edit)
                    .as_ref()
                    .and_then(|c| c.as_clip())
                    .cloned(),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    operation: AudioEventEdit::Place { start: 48001, .. },
                    ..
                })
            ),
            "a proved fixed-frame nudge may move beyond the cropped clip window: {:?}",
            view.test_probes.last_enqueued_edit
        );
    });
}

#[test]
fn pasted_group_waveform_reads_the_copied_child_when_source_offsets_coincide() {
    use hex_project::{Created, Editor, Project};
    use std::{collections::BTreeMap, sync::Arc};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, track } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
        .unwrap();
    let second = editor.project().track(track).unwrap().clips()[1].id();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipGain {
            clip: second,
            millidb: -12000,
        }))
        .unwrap();
    let Created::Clip(group) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            clip, second,
        ])))
        .unwrap()
    else {
        panic!("group");
    };
    let clip = editor.project().clip(group).unwrap();
    let events = clip.audio_events();
    assert_eq!(events.events.len(), 2);
    let source = events.events[1];
    let span = 8;
    let preview = events
        .edited(
            AudioEventEdit::Paste {
                at: 16,
                length: span,
                events: events.copy_range(source.start, source.start + span),
            },
            clip.duration(),
        )
        .unwrap();
    let pasted = *preview.events.iter().find(|e| e.start == 16).unwrap();
    let original = view::original_waveform_event(&events.events, 0, pasted).unwrap();
    let sidecar_frame = view::prepared_waveform_position(pasted, *original, pasted.start).unwrap();
    let media = BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48000, vec![[0.8; 2]; 128]).unwrap(),
    )]);
    let prepared = hex_engine::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &media,
        Arc::new(hex_devices::SineTable::new()),
        None,
        &Default::default(),
    )
    .unwrap();
    let pcm = prepared.arrangement().audio_clip_views()[0].audio.frames();
    assert_ne!(pcm[0], pcm[source.start as usize]);
    assert_eq!(
        pcm[sidecar_frame as usize], pcm[source.start as usize],
        "preview waveform used a different retained child"
    );
}

#[test]
fn copied_event_waveform_skips_muted_and_partial_reads() {
    use hex_project::{Created, Editor, Project};
    use std::{collections::BTreeMap, sync::Arc};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "source.wav".into(),
            sample_rate: 48000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    let copy = editor
        .project()
        .clip(clip)
        .unwrap()
        .audio_events()
        .copy_range(0, 32);
    for operation in [
        AudioEventEdit::Split { at: 32 },
        AudioEventEdit::Paste {
            at: 64,
            length: 32,
            events: copy.clone(),
        },
        AudioEventEdit::SetActive {
            events: vec![1],
            active: false,
        },
        AudioEventEdit::Paste {
            at: 32,
            length: 8,
            events: editor
                .project()
                .clip(clip)
                .unwrap()
                .audio_events()
                .copy_range(0, 8),
        },
        AudioEventEdit::Paste {
            at: 96,
            length: 32,
            events: copy,
        },
    ] {
        editor
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation,
            }))
            .unwrap();
    }
    let canonical = editor.project().clip(clip).unwrap().audio_events();
    let preview = canonical
        .edited(
            AudioEventEdit::MoveRange {
                start: 96,
                end: 116,
                destination: 4,
                fade_ms: None,
            },
            128,
        )
        .unwrap();
    let event = *preview.events.iter().find(|e| e.start == 4).unwrap();
    let original = *view::original_waveform_event(&canonical.events, 0, event).unwrap();
    let media = BTreeMap::from([(
        asset,
        hex_engine::Audio::new(
            48000,
            (0..128).map(|i| [(i + 1) as f32 / 128.0; 2]).collect(),
        )
        .unwrap(),
    )]);
    let prepared = hex_engine::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &media,
        Arc::new(hex_devices::SineTable::new()),
        None,
        &Default::default(),
    )
    .unwrap();
    let pcm = prepared.arrangement().audio_clip_views()[0].audio.frames();
    for offset in 0..event.length() {
        let frame = view::prepared_waveform_position(event, original, event.start + offset).unwrap()
            as usize;
        assert_eq!(
            pcm[frame],
            pcm[(96 + offset) as usize],
            "waveform did not read an audible complete copy"
        );
    }
}
#[test]
fn moved_and_pasted_waveform_positions_read_event_composed_pcm() {
    use std::{collections::BTreeMap, sync::Arc};
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "wave".into(),
            path: "wave.wav".into(),
            sample_rate: 48000,
            frames: 100,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 20 },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Move {
                event: 1,
                start: 40,
            },
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Paste {
                at: 0,
                length: 10,
                events: vec![AudioEvent {
                    active: true,
                    gain: hex_project::ClipGain::UNITY,
                    source: 0,
                    id: 0,
                    start: 0,
                    end: 10,
                    source_start: 70,
                    fade: None,
                }],
            },
        }))
        .unwrap();
    let frames: Vec<_> = (0..100).map(|i| [i as f32 / 100.0; 2]).collect();
    let media = BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48000, frames.clone()).unwrap(),
    )]);
    let prepared = hex_engine::PreparedRevision::prepare_with_audio_transforms(
        editor.project(),
        &media,
        Arc::new(hex_devices::SineTable::new()),
        None,
        &hex_engine::audio_transform::AudioTransformPreparation::default(),
    )
    .unwrap();
    let pcm = prepared.arrangement().audio_clip_views()[0].audio.frames();
    let events = editor.project().clip(clip).unwrap().audio_events();
    for event in &events.events {
        let position = view::prepared_waveform_position(*event, *event, event.start).unwrap();
        assert_eq!(pcm[position as usize], frames[event.source_start as usize]);
    }
    let original = *events.events.iter().find(|e| e.id == 1).unwrap();
    let preview = AudioEvent {
        start: 60,
        end: 80,
        ..original
    };
    let position = view::prepared_waveform_position(preview, original, preview.start).unwrap();
    assert_eq!(position, 40);
    assert_eq!(pcm[position as usize], frames[0]);
    assert_ne!(
        pcm[original.source_start as usize], frames[0],
        "reading raw source_start in composed PCM paints pasted content instead"
    );
}

fn replace_event_project(view: &mut EditorView, project: hex_project::Project, revision: u64) {
    let state = view.state.as_ref().unwrap();
    view.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
        canonical_audio_source: None,
        comparison_audio: None,
        project: std::sync::Arc::new(project),
        waveforms: state.waveforms.clone(),
        source_overviews: state.source_overviews.clone(),
        audio_clip_waveforms: Default::default(),
        midi_preview: state.midi_preview.clone(),
        gain_preview: state.gain_preview.clone(),
        timeline_frames: state.timeline_frames,
        can_undo: true,
        can_redo: false,
        revision,
        unsaved: true,
        document_path: None,
    }));
}

#[gpui::test]
fn outer_trim_clamps_stale_cursor_range_and_hidden_selection(cx: &mut TestAppContext) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let mut canonical =
            hex_project::Editor::new((*view.state.as_ref().unwrap().project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24000 },
            }))
            .unwrap();
        replace_event_project(view, canonical.project().clone(), 2);
        cx.notify();
    });
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(cx, |view, cx| {
        view.audio_detail.event.range = Some((0, 24000));
        view.audio_detail.event.cursor = 0;
        view.audio_detail.event.selected = Some(1);
        view.event_copy(false);
        let mut canonical =
            hex_project::Editor::new((*view.state.as_ref().unwrap().project).clone(), 8).unwrap();
        let frame = canonical.project().clip(clip).unwrap().start() + 48000;
        canonical
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: hex_project::TrimEdge::Left,
                frame,
            }))
            .unwrap();
        replace_event_project(view, canonical.project().clone(), 3);
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(cx, |view, _| {
        let (_, root, _) = view.event_context().unwrap();
        assert_eq!(root.view_start, 48000);
        assert_eq!(
            view.audio_detail.event.cursor, root.view_start,
            "cursor must follow crop bounds"
        );
        assert!(
            view.audio_detail.event.range.is_none(),
            "hidden time range must be cleared"
        );
        assert!(
            view.audio_detail.event.selected.is_none(),
            "hidden event must be deselected"
        );
        view.event_delete();
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "delete must not edit an old hidden selection"
        );
        view.event_paste(false);
        assert!(
            matches!(
                (view.test_probes.last_enqueued_edit)
                    .as_ref()
                    .and_then(|c| c.as_clip())
                    .cloned(),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    operation: AudioEventEdit::Paste { at: 48000, .. },
                    ..
                })
            ),
            "paste must use visible cursor"
        );
    });
}

#[gpui::test]
fn duplicate_and_clipboard_paste_refuse_beyond_visible_child(cx: &mut TestAppContext) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let mut canonical =
            hex_project::Editor::new((*view.state.as_ref().unwrap().project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24000 },
            }))
            .unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Delete {
                    start: 60000,
                    end: 96000,
                },
            }))
            .unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::SplitClip {
                clip,
                frame: 48000,
            }))
            .unwrap();
        replace_event_project(view, canonical.project().clone(), 2);
        cx.notify();
    });
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(cx, |view, _| {
        view.audio_detail.event.range = Some((24000, 48000));
        view.event_copy(false);
        view.event_duplicate();
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "duplicate at crop end must not overwrite hidden audio"
        );
        assert!(view.error.is_some(), "refusal must be visible");
        view.audio_detail.event.cursor = 48000;
        for insert in [false, true] {
            view.error = None;
            view.event_paste(insert);
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "clipboard cannot write past crop"
            );
            assert!(view.error.is_some());
        }
        view.audio_detail.event.cursor = 0;
        view.error = None;
        view.event_paste(true);
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "insert must not shift a tail into hidden root space"
        );
        assert!(view.error.is_some());
        view.audio_detail.event.cursor = 24000;
        view.event_paste(false);
        assert!(
            matches!(
                (view.test_probes.last_enqueued_edit)
                    .as_ref()
                    .and_then(|c| c.as_clip())
                    .cloned(),
                Some(hex_project::ClipCommand::EditAudioEvents {
                    operation: AudioEventEdit::Paste {
                        at: 24000,
                        length: 24000,
                        ..
                    },
                    ..
                })
            ),
            "a fitting visible paste must still work"
        );
    });
}

#[gpui::test]
fn audio_fit_selection_and_back_use_local_waveform_bounds_without_model_history(
    cx: &mut TestAppContext,
) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = |f| point(b.origin.x + b.size.width * f, b.origin.y + px(10.0));
    visual.simulate_mouse_down(at(0.75), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(at(0.25), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at(0.25), MouseButton::Left, Modifiers::default());
    let (before, expected, prior) = editor.update(&mut visual, |v, cx| {
        let (_, root, _) = v.event_context().unwrap();
        let state = v.state.as_ref().unwrap();
        let first = root
            .root_frame_at(root.view_start, state.project.tempo_map())
            .unwrap();
        let (a, b) = v.audio_detail.event.range.unwrap();
        let a = root
            .root_frame_at(a.min(b), state.project.tempo_map())
            .unwrap();
        let b = root
            .root_frame_at(
                v.audio_detail
                    .event
                    .range
                    .unwrap()
                    .0
                    .max(v.audio_detail.event.range.unwrap().1),
                state.project.tempo_map(),
            )
            .unwrap();
        let expected = Viewport {
            start: a - first,
            length: b - a,
        };
        let prior = Viewport {
            start: 1_000,
            length: 12_000,
        };
        v.audio_detail.event.viewport = Some(prior);
        cx.notify();
        (
            (
                state.project.snapshot(),
                state.can_undo,
                state.can_redo,
                v.audio_pub.offline_cursor,
            ),
            expected,
            prior,
        )
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("z");
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.viewport, Some(expected))
    });
    let fit = visual.debug_bounds("audio-zoom-fit").unwrap();
    visual.simulate_click(fit.center(), Modifiers::default());
    let back = visual.debug_bounds("audio-zoom-back").unwrap();
    visual.simulate_click(back.center(), Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.viewport, Some(prior))
    });
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.range = None;
        cx.notify();
    });
    visual.run_until_parked();
    let fit = visual.debug_bounds("audio-zoom-fit").unwrap();
    visual.simulate_click(fit.center(), Modifiers::default());
    editor.read_with(&visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        assert_eq!(v.event_viewport(&root).start, 0);
        let s = v.state.as_ref().unwrap();
        assert_eq!(
            (
                s.project.snapshot(),
                s.can_undo,
                s.can_redo,
                v.audio_pub.offline_cursor
            ),
            before
        );
    });
    visual.simulate_keystrokes("z");
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_detail.event.viewport, Some(prior))
    });
    visual.simulate_click(fit.center(), Modifiers::default());
    editor.update(&mut visual, |v, cx| {
        v.project_generation += 1;
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_click(back.center(), Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.fit_back.is_none())
    });
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.viewport = None;
        v.audio_detail.event.range = Some((12_000, 36_000));
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("z z");
    editor.read_with(&visual, |v, _| {
        assert!(
            v.audio_detail.event.viewport.is_none(),
            "back preserves automatic full-view mode"
        )
    });
}

#[gpui::test]
fn loop_brace_matches_retained_source_coordinates_during_zoom_and_pan(cx: &mut TestAppContext) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |v, cx| {
        let mut model =
            hex_project::Editor::new(v.state.as_ref().unwrap().project.as_ref().clone(), 1)
                .unwrap();
        model
            .execute(Command::from(
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::CycleRange {
                        start: 24000,
                        end: 48000,
                        looping: true,
                    },
                },
            ))
            .unwrap();
        let prior = v.state.as_ref().unwrap();
        v.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
            project: std::sync::Arc::new(model.project().clone()),
            canonical_audio_source: prior.canonical_audio_source.clone(),
            comparison_audio: prior.comparison_audio.clone(),
            waveforms: prior.waveforms.clone(),
            source_overviews: prior.source_overviews.clone(),
            audio_clip_waveforms: prior.audio_clip_waveforms.clone(),
            midi_preview: prior.midi_preview.clone(),
            gain_preview: prior.gain_preview.clone(),
            timeline_frames: prior.timeline_frames,
            can_undo: prior.can_undo,
            can_redo: prior.can_redo,
            revision: prior.revision,
            unsaved: prior.unsaved,
            document_path: prior.document_path.clone(),
        }));
        cx.notify();
    });
    for (viewport, first, last) in [
        // Opening the clip shows just one cycle. Explicit navigation
        // can still reveal retained material for moving the brace.
        (None, 0.0, 1.0),
        (
            Some(Viewport {
                start: 0,
                length: 48000,
            }),
            0.5,
            1.0,
        ),
        (
            Some(Viewport {
                start: 24000,
                length: 48000,
            }),
            0.0,
            0.5,
        ),
    ] {
        editor.update(&mut visual, |v, cx| {
            if viewport.is_none() {
                v.audio_detail.event.owner = None;
            } else {
                v.audio_detail.event.viewport = viewport;
            }
            cx.notify();
        });
        visual.run_until_parked();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        let bar = visual.debug_bounds("audio-loop-ruler").unwrap();
        assert_eq!((body.left(), body.size.width), (bar.left(), bar.size.width));
        let a = visual.debug_bounds("audio-loop-start-marker").unwrap();
        let b = visual.debug_bounds("audio-loop-end-marker").unwrap();
        // Layout rounds the independently positioned edges to physical pixels.
        let pixel = 1.0 / visual.update(|window, _| window.scale_factor());
        assert!(
            (f32::from(a.left() - bar.left()) - f32::from(bar.size.width) * first).abs() <= pixel,
            "bar={bar:?} a={a:?} first={first}"
        );
        assert!(
            (f32::from(b.right() - bar.left()) - f32::from(bar.size.width) * last).abs() <= pixel,
            "bar={bar:?} b={b:?} last={last}"
        );
    }
}

#[gpui::test]
fn navigation_reveals_blank_space_and_fit_back_preserves_extended_view(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-1").is_some());
    editor.update(&mut visual, |v, cx| {
        let before = v.state.as_ref().unwrap().project.snapshot();
        let (_, root, _) = v.event_context().unwrap();
        let fitted = v.event_viewport(&root);
        v.event_zoom(false);
        assert!(
            v.event_viewport(&root).length > fitted.length,
            "zoom out must reveal blank time"
        );
        v.audio_detail.event.viewport = None;
        for _ in 0..6 {
            v.event_pan(true);
        }
        let extended = v.event_viewport(&root);
        assert!(extended.start >= fitted.length, "pan must reach blank time");
        assert!(v.event_fit_selection(false));
        assert_eq!(v.event_viewport(&root), fitted);
        assert!(v.event_fit_selection(true));
        assert_eq!(v.event_viewport(&root), extended);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(v.test_probes.last_enqueued_edit.is_none());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-1").is_none());
}

#[gpui::test]
fn wheel_navigation_anchors_pointer_and_keeps_tabs_independent(cx: &mut TestAppContext) {
    use gpui::{ScrollDelta, ScrollWheelEvent};
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let at = point(b.left() + b.size.width * 0.75, b.center().y);
    visual.simulate_event(ScrollWheelEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.0), px(80.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    let events = editor.read_with(&visual, |v, _| {
        let (_, root, _) = v.event_context().unwrap();
        let vp = v.event_viewport(&root);
        assert_eq!(vp.length, 76_800);
        assert!((vp.start as f64 + 0.75 * vp.length as f64 - 72_000.0).abs() <= 1.0);
        vp
    });
    let tab = visual.debug_bounds("audio-source-tab").unwrap();
    visual.simulate_click(tab.center(), Modifiers::default());
    visual.run_until_parked();
    let b = visual.debug_bounds("arrangement-audio-waveform").unwrap();
    visual.simulate_event(ScrollWheelEvent {
        position: b.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-80.0))),
        ..Default::default()
    });
    visual.run_until_parked();
    let body = visual.debug_bounds("arrangement-audio-waveform").unwrap();
    let marker = visual.debug_bounds("source-end-marker").unwrap();
    let painted = visual
        .debug_bounds("audio-source-visible-waveform")
        .unwrap();
    assert!((marker.left() - (body.left() + body.size.width * 0.9)).abs() < px(2.0));
    assert!((painted.left() - (body.left() + body.size.width * 0.1)).abs() < px(2.0));
    // Percentage widths resolve inside the source canvas's one-pixel borders.
    let content_width = body.size.width - px(2.0);
    assert!(
        (painted.size.width - content_width * 0.8).abs() <= px(1.0),
        "{painted:?} in {body:?}"
    );
    editor.update(&mut visual, |v, cx| {
        assert_eq!(v.audio_source_viewport().length, 120_000);
        assert_eq!(v.audio_source_viewport().start, -12_000);
        assert_eq!(v.audio_detail.event.viewport, Some(events));
        v.event_pan(false);
        v.event_pan(false);
        assert_eq!(v.audio_source_viewport().start, -132_000);
        assert!(v.event_fit_selection(false));
        assert!(v.event_fit_selection(true));
        assert_eq!(v.audio_source_viewport().start, -132_000);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("audio-source-visible-waveform")
            .is_none()
    );
    assert!(visual.debug_bounds("source-start-marker").is_none());
    editor.update(&mut visual, |v, cx| {
        for _ in 0..12 {
            v.event_pan(true);
        }
        assert!(v.audio_source_viewport().start > 96_000 * 4);
        assert!(v.event_fit_selection(false));
        assert!(v.event_fit_selection(true));
        assert!(v.audio_source_viewport().start > 96_000 * 4);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert!(v.test_probes.last_enqueued_edit.is_none());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("source-start-marker").is_none());
    assert!(visual.debug_bounds("source-end-marker").is_none());
    assert!(visual.debug_bounds("play-start-marker").is_none());
}

#[gpui::test]
fn navigation_rejects_bad_wheel_and_held_input_and_resets_on_source_replacement(
    cx: &mut TestAppContext,
) {
    use gpui::{ScrollDelta, ScrollWheelEvent};
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let b = visual.debug_bounds("audio-events-waveform").unwrap();
    let at = point(b.left() + b.size.width * 0.75, b.top() + px(4.0));
    for delta in [f32::NAN, f32::INFINITY] {
        visual.simulate_event(ScrollWheelEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(0.0), px(delta))),
            ..Default::default()
        });
    }
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.viewport.is_none())
    });
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    assert!(editor.read_with(&visual, |v, _| v.audio_detail.event.gesture.is_some()));
    visual.simulate_event(ScrollWheelEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.0), px(80.0))),
        ..Default::default()
    });
    editor.update(&mut visual, |v, _| {
        v.event_zoom(true);
        v.event_pan(true);
        assert!(!v.event_fit_selection(false));
        assert!(v.audio_detail.event.viewport.is_none());
        assert!(v.audio_detail.event.gesture.is_some());
    });
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    editor.update(&mut visual, |v, cx| {
        for _ in 0..20 {
            v.event_zoom(true);
        }
        let (_, root, _) = v.event_context().unwrap();
        assert_eq!(v.event_viewport(&root).length, 1);
        v.audio_detail.event.source_view = true;
        v.event_pan(true);
        assert!(v.audio_source_viewport().start > 0);
        v.project_generation += 1;
        v.sync_audio_navigation();
        assert!(v.audio_detail.event.source_view);
        assert_eq!(v.audio_source_viewport(), Viewport::fit(96_000).into());
        assert!(v.audio_detail.event.viewport.is_none());
        assert!(v.audio_detail.event.source_fit_back.is_none());
        assert!(v.test_probes.last_enqueued_edit.is_none());
        cx.notify();
    });
    visual.run_until_parked();
}

#[gpui::test]
fn plain_event_top_edge_drag_moves_the_event_without_changing_gain(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        view.audio_detail.event.grid = SnapGrid::Off;
    });
    let down = visual.debug_bounds("audio-event-gain-1").unwrap().center();
    let up = point(down.x + px(80.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.audio_detail
                .event
                .gesture
                .as_ref()
                .map(|gesture| gesture.kind),
            Some(Kind::Move {
                duplicate: false,
                ..
            })
        ));
    });
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        let pending = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("event move");
        assert!(
            matches!(
                pending.operation,
                AudioEventEdit::Place { event: 1, start } if start > 0
            ) || matches!(
                pending.operation,
                AudioEventEdit::Move { event: 1, start } if start > 0
            )
        );
        assert_eq!(pending.preview.events[0].gain, hex_project::ClipGain::UNITY);
    });
}

#[gpui::test]
fn option_drag_horizontally_from_event_top_edge_duplicates_without_changing_gain(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, clip) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    editor.update(cx, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let mut canonical = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        canonical
            .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: AudioEventEdit::Split { at: 24_000 },
            }))
            .unwrap();
        let next = hex_session::service::ViewState {
            canonical_audio_source: None,
            comparison_audio: None,
            project: std::sync::Arc::new(canonical.project().clone()),
            waveforms: state.waveforms.clone(),
            source_overviews: state.source_overviews.clone(),
            audio_clip_waveforms: Default::default(),
            midi_preview: state.midi_preview.clone(),
            gain_preview: state.gain_preview.clone(),
            timeline_frames: state.timeline_frames,
            can_undo: true,
            can_redo: false,
            revision: 2,
            unsaved: true,
            document_path: None,
        };
        view.state = Some(std::sync::Arc::new(next));
        view.audio_detail.event.grid = SnapGrid::Off;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let lane = visual.debug_bounds("audio-events-waveform").unwrap();
    let gain_strip = visual
        .debug_bounds("audio-event-gain-1")
        .expect("event gain handle");
    let down = gain_strip.center();
    // Small initial horizontal travel with slight vertical wobble must promote
    // cleanly to duplicate-drag rather than locking into event gain.
    let wobble = point(down.x + px(4.0), down.y + px(1.5));
    let up = point(lane.left() + lane.size.width * 0.625, down.y + px(2.0));
    visual.simulate_mouse_down(down, MouseButton::Left, option);
    visual.simulate_mouse_move(wobble, MouseButton::Left, option);
    visual.simulate_mouse_move(up, MouseButton::Left, option);
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::DragCopy)
    );
    assert!(visual.debug_bounds("audio-event-gain-value-1").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.audio_detail
                .event
                .gesture
                .as_ref()
                .map(|gesture| gesture.kind),
            Some(Kind::Move {
                duplicate: true,
                ..
            })
        ));
    });
    visual.simulate_mouse_up(up, MouseButton::Left, option);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("pending horizontal duplicate from top edge");
        assert!(matches!(
            pending.operation,
            AudioEventEdit::Duplicate { event: 1, start } if start >= 24_000
        ));
        assert!(
            pending
                .preview
                .events
                .iter()
                .all(|event| event.gain == hex_project::ClipGain::UNITY)
        );
    });
}

#[gpui::test]
fn option_drag_vertically_from_gain_strip_bottom_edge_stays_locked_under_horizontal_drift(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let gain_strip = visual
        .debug_bounds("audio-event-gain-1")
        .expect("event gain handle");
    // The bottom pixel of the painted gain bar must hit event gain, not fall
    // through to duplicate-drag.
    let down = point(gain_strip.center().x, gain_strip.bottom() - px(0.5));
    let engaged = point(down.x + px(1.0), down.y + px(20.0));
    let drifted = point(down.x + px(80.0), down.y + px(25.0));
    visual.simulate_mouse_down(down, MouseButton::Left, option);
    visual.simulate_mouse_move(engaged, MouseButton::Left, option);
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-event-gain-value-1").is_some());
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::ResizeUpDown)
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.precision_text().as_deref(), Some("-2.000 db"))
    });
    // Subsequent horizontal pointer drift must not switch an active gain drag
    // into a duplicate-drag.
    visual.simulate_mouse_move(drifted, MouseButton::Left, option);
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::ResizeUpDown)
    );
    assert!(visual.debug_bounds("audio-event-2").is_none());
    visual.simulate_mouse_up(drifted, MouseButton::Left, option);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("pending event gain");
        assert!(matches!(
            pending.operation,
            AudioEventEdit::SetGain { event: 1, gain } if gain.millidb() == -2500
        ));
        assert_eq!(pending.preview.events.len(), 1);
        assert_eq!(pending.preview.events[0].start, 0);
        assert_eq!(pending.preview.events[0].gain.millidb(), -2500);
    });
}

#[gpui::test]
fn fine_event_gain_can_start_with_shift_already_held(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let fine = Modifiers {
        alt: true,
        shift: true,
        ..Modifiers::default()
    };
    let down = visual.debug_bounds("audio-event-gain-1").unwrap().center();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let shift = Modifiers { alt: false, ..fine };
    for (from, modifiers) in [
        (down, shift),
        (point(bounds.left() + px(2.0), down.y), fine),
    ] {
        let to = point(from.x + px(100.0), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(to, MouseButton::Left, modifiers);
        visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.audio_loop_time_selection().is_some_and(|(a, b)| a < b));
            assert!(view.audio_detail.event.pending.is_none());
        });
    }
    let up = point(down.x, down.y + px(20.0));
    visual.simulate_mouse_down(down, MouseButton::Left, fine);
    visual.simulate_mouse_move(up, MouseButton::Left, fine);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.precision_text().as_deref(), Some("-0.200 db"));
    });
    visual.simulate_mouse_up(up, MouseButton::Left, fine);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = view
            .audio_detail
            .event
            .pending
            .as_ref()
            .expect("pending gain");
        assert!(matches!(
            pending.operation,
            AudioEventEdit::SetGain { event: 1, gain } if gain.millidb() == -200
        ));
    });
}

#[gpui::test]
fn event_gain_drag_keeps_preview_until_receipt(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let painted_span = |visual: &mut VisualTestContext| {
        let bounds = visual.debug_bounds("audio-event-waveform-1").unwrap();
        editor.read_with(visual, |view, _| {
            let cache = view.audio_detail.waveform_geometry_cache.borrow();
            let paint = cache
                .painted_waveforms()
                .iter()
                .rev()
                .find(|paint| paint.bounds == bounds)
                .expect("completed event waveform paint");
            let (top, bottom) = paint.ordinates[0];
            bottom - top
        })
    };
    let original_span = painted_span(&mut visual);
    let handle = visual
        .debug_bounds("audio-event-gain-1")
        .expect("event gain handle");
    let down = handle.center();
    let up = point(down.x, down.y + px(20.0));
    visual.simulate_mouse_down(
        down,
        MouseButton::Left,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    let fine = point(down.x, up.y + px(10.0));
    visual.simulate_mouse_move(
        fine,
        MouseButton::Left,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    let held_span = painted_span(&mut visual);
    assert!(held_span > 0.0 && held_span < original_span * 0.9);
    editor.read_with(cx, |view, _| {
        assert!(matches!(view.audio_detail.event.gesture.as_ref().and_then(|g| g.operation.as_ref()), Some(AudioEventEdit::SetGain { event: 1, gain }) if gain.millidb() == -2100));
    });
    visual.simulate_mouse_up(
        fine,
        MouseButton::Left,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
    visual.run_until_parked();
    assert!((painted_span(&mut visual) - held_span).abs() < 0.01);
    editor.read_with(cx, |view, _| {
        let pending = view.audio_detail.event.pending.as_ref().expect("pending event gain");
        assert!(matches!(pending.operation, AudioEventEdit::SetGain { event: 1, gain } if gain.millidb() == -2100));
        assert_eq!(pending.preview.events[0].gain.millidb(), -2100);
    });
}

#[gpui::test]
fn event_gain_escape_discards_held_edit(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let down = visual.debug_bounds("audio-event-gain-1").unwrap().center();
    let up = point(down.x, down.y + px(20.0));
    visual.simulate_mouse_down(
        down,
        MouseButton::Left,
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.audio_detail.event.gesture.is_none());
        assert!(view.audio_detail.event.pending.is_none());
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
}

#[gpui::test]
fn middle_drag_pans_audio_waveform_without_editing(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let bounds = visual.debug_bounds("audio-events-waveform").unwrap();
    let start = bounds.center();
    let end = point(bounds.left() - px(20.0), start.y);
    let (before, viewport) = editor.read_with(&visual, |view, _| {
        (
            view.state.as_ref().unwrap().project.snapshot(),
            view.event_frame_window(&view.event_context().unwrap().1),
        )
    });
    visual.simulate_mouse_down(start, MouseButton::Middle, Modifiers::default());
    assert!(editor.read_with(&visual, |view, _| view.audio_detail.event.pan.is_some()));
    visual.simulate_mouse_move(end, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(end, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_detail.event.pan.is_none());
        assert!(
            view.event_frame_window(&view.event_context().unwrap().1)
                .start
                > viewport.start
        );
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(!view.edit_pending());
    });
}

#[gpui::test]
fn middle_drag_pans_source_and_releases_on_view_change(cx: &mut TestAppContext) {
    let (handle, editor, _, _) = super::super::clip_view_ui_test::audio_detail_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    visual.run_until_parked();
    let source_tab = visual.debug_bounds("audio-source-tab").unwrap().center();
    visual.simulate_click(source_tab, Modifiers::default());
    visual.run_until_parked();
    let bounds = visual.debug_bounds("arrangement-audio-waveform").unwrap();
    let start = bounds.center();
    let end = point(start.x - px(80.0), start.y);
    let before = editor.read_with(&visual, |view, _| {
        (
            view.audio_source_viewport(),
            view.state.as_ref().unwrap().project.snapshot(),
        )
    });
    visual.simulate_mouse_down(start, MouseButton::Middle, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_detail.event.pan.is_some());
        assert!(view.audio_source_viewport().start > before.0.start);
    });
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = false;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.audio_detail.event.pan.is_none());
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before.1);
    });
}

#[gpui::test]
fn event_fade_shading_survives_idle_selection_and_viewport_repaints(cx: &mut TestAppContext) {
    let (project, track, _, clip) = super::super::clip_drag_ui_test::audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetFade {
                event: 1,
                fade: Some(
                    hex_project::AudioEventFade::new(
                        0,
                        hex_project::ClipFade::new(96_000, 0, 48_000, 24_000).unwrap(),
                    )
                    .unwrap(),
                ),
            },
        }))
        .unwrap();
    let (window, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        model.project().clone(),
        std::sync::Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_resize(gpui::size(px(1280.0), px(800.0)));
    let shade: gpui::Background = gpui::rgba(crate::theme::CLIP_FADE_SHADE).into();
    for start in [0, 12_000] {
        for selected in [true, false] {
            editor.update(&mut visual, |v, cx| {
                v.selected_track = Some(track);
                v.selected_clip = Some(clip);
                v.audio_detail.clip_view_open = true;
                v.device_panel.active = false;
                v.audio_detail.event.source_view = false;
                v.sync_audio_navigation();
                v.audio_detail.event.selected = selected.then_some(1);
                v.audio_detail.event.fade_hover = None;
                v.audio_detail.event.fade_key_held = false;
                v.audio_detail.event.viewport = Some(Viewport {
                    start,
                    length: 48_000,
                });
                cx.notify();
            });
            visual.run_until_parked();
            let paths = visual.rendered_path_triangles("audio-event-fade-shade-1");
            editor.read_with(&visual, |view, _| {
                let (_, root, _) = view.event_context().unwrap();
                assert_eq!(view.event_frame_window(&root).start, i128::from(start));
            });
            assert!(
                visual.debug_bounds("audio-event-fade-shade-1").is_some(),
                "missing event fade shade at start={start}, selected={selected}"
            );
            assert!(
                start != 0 || paths.iter().any(|path| path.color == shade),
                "event fade shade missing at start={start}, selected={selected}"
            );
        }
    }
}
