use super::*;
#[cfg(all(test, not(feature = "ui-test-support")))]
use gpui::size;
use gpui::{point, px};

#[cfg(all(test, not(feature = "ui-test-support")))]
fn context() -> ScrubContext {
    ScrubContext {
        generation: 7,
        revision: 11,
        viewport: Viewport {
            start: 100,
            length: 1_000,
        },
        bounds: Bounds {
            origin: point(px(10.0), px(20.0)),
            size: size(px(100.0), px(24.0)),
        },
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
#[test]
fn latest_target_replaces_moves_and_release_survives_an_in_flight_destination() {
    let mut gesture = ScrubGesture {
        context: context(),
        press: None,
        last_x: 10.0,
        latest: Some(100),
        last_issued: None,
        released: false,
    };
    gesture.admitted(100);
    for frame in 101..1_000 {
        gesture.target(frame, false);
    }
    gesture.target(1_100, true);
    assert_eq!(gesture.latest, Some(1_100));
    assert_eq!(gesture.last_issued, Some(100));
    assert!(gesture.released);
    gesture.admitted(1_100);
    assert_eq!(gesture.latest, None);
    gesture.target(1_100, true);
    assert_eq!(
        gesture.latest, None,
        "the final already-admitted target needs no duplicate request"
    );
}

#[cfg(feature = "ui-test-support")]
mod ui {
    use super::*;
    use crate::editor::{PendingPlaybackAction, clip_drag_ui_test};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use hex_engine::{PlaybackAction, PlaybackCommand};
    use std::sync::Arc;

    fn editor(cx: &mut TestAppContext) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>) {
        cx.update(crate::editor::bind_editor_keys);
        let (handle, editor) = clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        editor.update(cx, |view, cx| {
            // Keep a genuine transport acknowledgment gate closed while
            // testing pointer coalescing in the offline UI fixture.
            view.audio_pub.pending_seek_ticket = Some(1);
            cx.notify();
        });
        (handle, editor)
    }

    fn ruler(visual: &mut VisualTestContext) -> Bounds<Pixels> {
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        visual.debug_bounds("timeline-ruler").expect("ruler")
    }

    fn pointer(bounds: Bounds<Pixels>, fraction: f32) -> gpui::Point<Pixels> {
        point(
            bounds.origin.x + bounds.size.width * fraction,
            bounds.origin.y + bounds.size.height / 2.0,
        )
    }

    fn double_click(visual: &mut VisualTestContext, position: gpui::Point<Pixels>) {
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    }

    #[gpui::test]
    fn ruler_double_click_waits_for_the_captured_launch_grid(cx: &mut TestAppContext) {
        use crate::editor::{arrangement_seek::SeekStage, worker_ui_fixture};
        use hex_engine::LaunchQuantization;
        use std::sync::atomic::Ordering::Acquire;

        cx.update(crate::editor::bind_editor_keys);
        let mut fixture = worker_ui_fixture::open_with_section_support(
            cx,
            vec![hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "percussion".into(),
                },
            )],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let editor = &fixture.editor;
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(Viewport {
                start: 0,
                length: 96_000,
            });
            view.session_grid.quantization = LaunchQuantization::Quarter;
            cx.notify();
        });
        ruler(&mut visual);
        let top = visual.debug_bounds("arrangement-beat-row").unwrap();
        let bottom = visual.debug_bounds("bottom-beat-row").unwrap();
        let first = pointer(top, 0.25);
        let destination = pointer(bottom, 0.75);
        visual.simulate_click(first, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.test_probes.last_transport_command.is_none());
            assert_eq!(view.project_point_cursor().map(|c| c.frame), Some(24_000));
        });
        double_click(&mut visual, first);
        editor.read_with(&visual, |view, _| {
            assert!(matches!(
                view.test_probes.last_transport_command,
                Some(PlaybackCommand::PlayFromWithNoteChase { frame: 24_000, .. })
            ));
        });
        // At rest there is no running grid to wait for. Advance to 16 frames
        // before the next quarter at 48 kHz and 120 bpm.
        for block in vec![[0.0; 2]; 23_984].chunks_mut(128) {
            fixture.backend.render(block).unwrap();
        }
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 47_984);
        });
        visual.simulate_click(destination, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(!view.scrub_active());
            assert!(view.audio_pub.prepared_seek.is_none());
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 47_984);
        });
        double_click(&mut visual, destination);
        editor.update(&mut visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(
                view.audio_pub
                    .prepared_seek
                    .as_ref()
                    .unwrap()
                    .destination_frame,
                72_000
            );
            view.session_grid.quantization = LaunchQuantization::Immediate;
        });
        let deadline = crate::test_wait::hang_deadline();
        while !editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            matches!(
                view.audio_pub.prepared_seek.as_ref().map(|seek| seek.stage),
                Some(SeekStage::Published { .. })
            )
        }) {
            assert!(
                std::time::Instant::now() < deadline,
                "ruler launch publication"
            );
            std::thread::yield_now();
        }
        visual.run_until_parked();
        let pulse = visual
            .debug_bounds("ruler-launch-pulse")
            .expect("pending triangle");
        assert!((pulse.left() - destination.x).abs() <= px(1.0));
        assert!(visual.debug_bounds("bottom-ruler-launch-pulse").is_some());
        fixture.backend.render(&mut [[0.0; 2]; 15]).unwrap();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 47_999);
        });
        fixture.backend.render(&mut [[0.0; 2]; 2]).unwrap();
        editor.update(&mut visual, |view, cx| {
            // The desktop poller repaints when tick reports a visible change.
            assert!(view.tick(cx), "an applied launch must trigger a repaint");
            cx.notify();
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 72_001);
            assert!(view.audio_pub.prepared_seek.is_none());
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("ruler-launch-pulse").is_none());
        editor.update(&mut visual, |view, _| {
            view.test_probes.last_transport_command = None;
        });
        double_click(&mut visual, first);
        editor.read_with(&visual, |view, _| {
            assert!(view.audio_pub.prepared_seek.is_none());
            assert!(matches!(
                view.test_probes.last_transport_command,
                Some(PlaybackCommand::PlayFromWithNoteChase { frame: 24_000, .. })
            ));
        });
        fixture.backend.render(&mut [[0.0; 2]; 160]).unwrap();
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 24_032);
            view.session_grid.quantization = LaunchQuantization::OneBar;
        });
        let seconds = visual.debug_bounds("arrangement-elapsed-row").unwrap();
        let target = pointer(seconds, 0.5);
        visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
        editor.update(&mut visual, |view, _| {
            assert!(!view.tick_scrub(), "holding still must not start a seek");
        });
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        double_click(&mut visual, target);
        visual.run_until_parked();
        assert!(visual.debug_bounds("ruler-launch-pulse").is_some());
        editor.update(&mut visual, |view, cx| {
            assert!(view.valid_locked_play_start().is_none());
            view.stop();
            cx.notify();
        });
        fixture.backend.render(&mut [[0.0; 2]; 256]).unwrap();
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert!(!view.audio_status().unwrap().playing.load(Acquire));
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("ruler-launch-pulse").is_none());
        drop(visual);
        fixture.finish(cx);
    }

    #[gpui::test]
    fn actual_ruler_down_move_up_retains_only_final_target_until_seek_gate_opens(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor) = editor(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let bounds = ruler(&mut visual);
        visual.simulate_mouse_down(
            pointer(bounds, 0.1),
            MouseButton::Left,
            Modifiers::default(),
        );
        editor.read_with(cx, |view, _| {
            assert!(view.interaction.scrub.gesture.is_some())
        });
        for fraction in [0.2, 0.7, 0.4] {
            visual.simulate_mouse_move(
                pointer(bounds, fraction),
                MouseButton::Left,
                Modifiers::default(),
            );
        }
        visual.simulate_mouse_up(
            pointer(bounds, 0.8),
            MouseButton::Left,
            Modifiers::default(),
        );
        editor.update(cx, |view, _| {
            let gesture = view.interaction.scrub.gesture.unwrap();
            assert!(gesture.released);
            let expected = view
                .snapped_timeline_frame(
                    f32::from(pointer(bounds, 0.8).x),
                    bounds,
                    gesture.context.viewport,
                    false,
                )
                .unwrap();
            assert_eq!(gesture.latest, Some(expected));
            assert!(
                !view.tick_scrub(),
                "in-flight seek blocks the next admission"
            );
            assert!(
                !view.lose_scrub_pointer(),
                "hover after release must retain its final target"
            );
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected)
            );
            assert!(
                view.audio_pub.pending_audio_commands.is_empty(),
                "pointer moves do not enqueue commands"
            );
            assert_eq!(
                view.audio_pub.offline_cursor, 0,
                "the displayed cursor does not fake a transport acknowledgment"
            );
            view.audio_pub.pending_seek_ticket = None;
            for _ in 0..crate::editor::UI_REQUEST_CAPACITY {
                view.audio_pub
                    .pending_audio_commands
                    .push_back(PendingPlaybackAction {
                        action: PlaybackAction::Transport(PlaybackCommand::Pause),
                        generation: view.project_generation,
                        revision: None,
                        intent_token: None,
                    });
            }
            assert!(
                !view.tick_scrub(),
                "queue pressure retains the final destination"
            );
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected)
            );
            view.audio_pub.pending_audio_commands.clear();
            assert!(
                view.tick_scrub(),
                "one unsupported offline seek reports its existing error"
            );
            assert!(
                view.error
                    .as_deref()
                    .is_some_and(|error| error.contains("audio output"))
            );
            assert!(view.interaction.scrub.gesture.is_none());
            assert!(
                !view.tick_scrub(),
                "the refusal cannot repeat every timer tick"
            );
        });
    }

    #[gpui::test]
    fn stale_viewport_revision_and_geometry_cancel_future_scrub_targets(cx: &mut TestAppContext) {
        let (handle, editor) = editor(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let bounds = ruler(&mut visual);
        for change in 0..3 {
            editor.update(cx, |view, _| {
                let viewport = view.visible_viewport(view.state.as_ref().unwrap().timeline_frames);
                view.update_scrub_geometry(bounds);
                assert!(view.begin_scrub(
                    f32::from(pointer(bounds, 0.2).x),
                    viewport,
                    bounds,
                    false,
                    RulerClick::PlaceCursor,
                ));
                match change {
                    0 => {
                        view.viewport = Some(Viewport {
                            start: 1,
                            length: viewport.length / 2,
                        })
                    }
                    1 => view.project_generation += 1,
                    _ => view.update_scrub_geometry(Bounds {
                        origin: point(bounds.origin.x + px(1.0), bounds.origin.y),
                        ..bounds
                    }),
                }
                view.tick_scrub();
                assert!(view.interaction.scrub.gesture.is_none());
            });
        }
        editor.update(cx, |view, _| {
            view.update_scrub_geometry(bounds);
            let viewport = view.visible_viewport(view.state.as_ref().unwrap().timeline_frames);
            assert!(view.begin_scrub(
                f32::from(pointer(bounds, 0.3).x),
                viewport,
                bounds,
                false,
                RulerClick::PlaceCursor
            ));
            let state = view.state.as_ref().unwrap();
            view.state = Some(Arc::new(hex_session::service::ViewState {
                canonical_audio_source: None,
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
            view.tick_scrub();
            assert!(view.interaction.scrub.gesture.is_none());
        });
    }

    #[gpui::test]
    fn escape_stop_and_focus_loss_cancel_future_targets_without_clearing_admitted_seek(
        cx: &mut TestAppContext,
    ) {
        let (handle, editor) = editor(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let bounds = ruler(&mut visual);
        visual.simulate_mouse_down(
            pointer(bounds, 0.3),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_keystrokes("escape");
        editor.read_with(cx, |view, _| {
            assert!(view.interaction.scrub.gesture.is_none())
        });
        visual.simulate_mouse_up(
            pointer(bounds, 0.3),
            MouseButton::Left,
            Modifiers::default(),
        );
        editor.update(cx, |view, cx| {
            view.audio_pub.pending_seek_ticket = Some(1);
            cx.notify();
        });
        visual.simulate_mouse_down(
            pointer(bounds, 0.4),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.update(|window, cx| {
            editor.update(cx, |view, _| view.midi_editor.focus.focus(window));
        });
        // GPUI publishes focus-path changes during its next draw phase.
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert!(view.interaction.scrub.gesture.is_none());
            assert_eq!(
                view.audio_pub.pending_seek_ticket,
                Some(1),
                "focus loss preserves an admitted seek's acknowledgment"
            );
        });
        editor.update(cx, |view, _| {
            let viewport = view.visible_viewport(view.state.as_ref().unwrap().timeline_frames);
            assert!(view.begin_scrub(
                f32::from(pointer(bounds, 0.5).x),
                viewport,
                bounds,
                false,
                RulerClick::PlaceCursor
            ));
            view.stop();
            assert!(view.interaction.scrub.gesture.is_none());
            assert_eq!(
                view.audio_pub.pending_seek_ticket, None,
                "Stop owns the existing cancellation lifecycle"
            );
        });
    }

    #[gpui::test]
    fn ruler_scrub_respects_snapping_and_cmd_inversion_mid_drag(cx: &mut TestAppContext) {
        use crate::editor::musical_time::SnapGrid;
        use gpui::ModifiersChangedEvent;

        let (handle, editor) = editor(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        let bounds = ruler(&mut visual);
        let target = pointer(bounds, 0.313);
        let (expected_snapped, expected_free) = editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let viewport = view.visible_viewport(state.timeline_frames);
            let snapped = view
                .snapped_timeline_frame(f32::from(target.x), bounds, viewport, false)
                .unwrap();
            let free = view
                .snapped_timeline_frame(f32::from(target.x), bounds, viewport, true)
                .unwrap();
            assert_ne!(snapped, free, "test point must lie off the active grid");
            (snapped, free)
        });

        visual.simulate_mouse_down(
            pointer(bounds, 0.1),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected_snapped),
                "plain ruler scrub must snap to grid"
            );
        });

        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        visual.simulate_event(ModifiersChangedEvent {
            modifiers: cmd,
            ..Default::default()
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected_free),
                "holding Cmd mid-scrub must invert snap immediately"
            );
        });
        visual.simulate_mouse_up(target, MouseButton::Left, cmd);
        editor.update(&mut visual, |view, _| {
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected_free)
            );
            view.cancel_scrub();
            view.timeline_nav.snap_grid = SnapGrid::Off;
        });

        // With SnapGrid::Off, plain scrub is free and Cmd-scrub snaps.
        visual.simulate_mouse_down(
            pointer(bounds, 0.1),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.interaction.scrub.gesture.unwrap().latest,
                Some(expected_free)
            );
        });
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        editor.update(&mut visual, |view, _| {
            view.cancel_scrub();
        });
        visual.simulate_mouse_down(pointer(bounds, 0.1), MouseButton::Left, cmd);
        visual.simulate_mouse_move(target, MouseButton::Left, cmd);
        editor.read_with(&visual, |view, _| {
            let actual = view.interaction.scrub.gesture.unwrap().latest.unwrap();
            assert_ne!(
                actual, expected_free,
                "SnapGrid::Off with Cmd must invert to snapped scrub"
            );
        });
        visual.simulate_mouse_up(target, MouseButton::Left, cmd);
    }
}
