//! Actual pointer, keyboard and canonical worker diagnostics; no native-output claim.
use super::*;
use crate::editor::test_environment::Environment;

type Fixture = (
    gpui::AnyWindowHandle,
    gpui::Entity<EditorView>,
    Arc<Environment>,
    DeviceId,
);

fn held_node_window(cx: &mut TestAppContext) -> Fixture {
    cx.update(crate::editor::bind_editor_keys);
    let environment = Environment::new().unwrap();
    std::fs::create_dir_all(environment.root().join("samples")).unwrap();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    pump_until(&editor, cx, |view| view.state.is_some() && settled(view));
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "held eq".into()
            }
        ))))
    });
    pump_until(&editor, cx, |view| {
        settled(view) && view.state.as_ref().unwrap().project.tracks().len() == 1
    });
    let track = editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(EQ_TYPE_ID),
            before: None,
        }))
    });
    pump_until(&editor, cx, |view| {
        settled(view)
            && !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .is_empty()
    });
    let device = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .id()
    });
    editor.update(cx, |view, cx| {
        assert!(Arc::ptr_eq(&environment, &view.test_environment));
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = false;
        view.mode = crate::editor::EditorMode::Arrangement;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(800.0)));
    visual.run_until_parked();
    let toggle = visual
        .debug_bounds("device-panel-bottom-toggle")
        .expect("actual detail-pane toggle");
    visual.simulate_click(toggle.center(), Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.audio_detail.clip_view_open && view.device_panel.active)
    });
    let start = plot(&mut visual, device, 0.5, 0.5);
    eq_double_click(&mut visual, start);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    (handle, editor, environment, device)
}

fn graph(
    editor: &gpui::Entity<EditorView>,
    cx: &TestAppContext,
    device: DeviceId,
) -> gpui::Entity<hex_widgets::ResponseGraph> {
    editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device))
}

#[gpui::test]
fn eq_held_node_position_survives_real_preview_ack_and_repeated_completed_frames(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| read(view, device));
    let node = before.nodes[0].id;
    let graph = graph(&editor, cx, device);
    let start = plot(&mut visual, device, 0.5, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    for (x, y) in [(0.62, 0.72), (0.7, 0.6), (0.58, 0.8), (0.65, 0.67)] {
        let pointer = plot(&mut visual, device, x, y);
        visual.simulate_mouse_move(pointer, Some(MouseButton::Left), Modifiers::default());
        for frame in 0..12 {
            editor.update(cx, |view, cx| {
                view.tick(cx);
                cx.notify();
            });
            visual.run_until_parked();
            graph.read_with(cx, |graph, _| {
                assert!(graph.is_dragging(), "owner lost at held frame {frame}");
                let actual = graph.node_position(node.value()).unwrap();
                assert!(
                    (actual[0] - x).abs() < 0.0001 && (actual[1] - y).abs() < 0.0001,
                    "held rendered model reverted at frame {frame}: {actual:?}, expected {x},{y}"
                );
            });
            editor.read_with(cx, |view, _| {
                assert_eq!(
                    read(view, device),
                    before,
                    "preview cannot commit canonical state"
                )
            });
        }
    }
    let end = plot(&mut visual, device, 0.65, 0.67);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    // Release capture separately from display custody. Advance the real keyed
    // worker stream, but hold its exact Commit reply across completed frames.
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        let terminal = editor.update(&mut visual, |view, cx| {
            view.pump_device_gesture();
            let terminal = if let Ok(event) = view.service.try_event() {
                if event.gesture_ack.as_ref().is_some_and(|ack| {
                    ack.phase == hex_session::device_gesture::GesturePhase::Commit
                }) {
                    Some(event)
                } else {
                    view.receive(event);
                    None
                }
            } else {
                None
            };
            cx.notify();
            terminal
        });
        visual.run_until_parked();
        graph.read_with(&visual, |graph, _| {
            assert!(!graph.is_dragging());
            let actual = graph.node_position(node.value()).unwrap();
            assert!(
                (actual[0] - 0.65).abs() < 0.0001 && (actual[1] - 0.67).abs() < 0.0001,
                "released node reverted before its exact Commit: {actual:?}"
            );
        });
        if let Some(terminal) = terminal {
            break terminal;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "eq_held_node_position_survives_real_preview_ack_and_repeated_completed_frames: hang guard expired"
        );
        std::thread::yield_now();
    };
    assert!(terminal.error.is_none());
    for _ in 0..4 {
        editor.update(&mut visual, |view, cx| {
            assert_eq!(read(view, device), before);
            cx.notify();
        });
        visual.run_until_parked();
        graph.read_with(&visual, |graph, _| {
            let actual = graph.node_position(node.value()).unwrap();
            assert!((actual[0] - 0.65).abs() < 0.0001 && (actual[1] - 0.67).abs() < 0.0001);
        });
    }
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        cx.notify();
    });
    for _ in 0..4 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        graph.read_with(&visual, |graph, _| {
            let actual = graph.node_position(node.value()).unwrap();
            assert!((actual[0] - 0.65).abs() < 0.0001 && (actual[1] - 0.67).abs() < 0.0001);
        });
    }
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) != before
    });
    let after = editor.read_with(cx, |view, _| read(view, device));
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == after
    });
}

#[gpui::test]
fn eq_held_node_space_key_routes_transport_without_retiring_pointer_or_edit(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let graph = graph(&editor, cx, device);
    for moving in [false, true] {
        let start = plot(&mut visual, device, 0.5, 0.5);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        let end = if moving {
            plot(&mut visual, device, 0.62, 0.7)
        } else {
            start
        };
        if moving {
            visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        }
        let key = editor.read_with(cx, |view, _| {
            assert!(view.test_probes.last_transport_command.is_none());
            view.device_panel
                .gesture
                .snapshot()
                .map(|snapshot| snapshot.key)
        });
        visual.simulate_keystrokes("space");
        editor.read_with(cx, |view, _| {
            assert!(
                view.test_probes.last_transport_command.is_some(),
                "actual Space binding did not reach transport while moving={moving}"
            );
            assert_eq!(
                view.device_panel
                    .gesture
                    .snapshot()
                    .map(|snapshot| snapshot.key),
                key
            );
            assert!(
                view.audio.is_none(),
                "routing diagnostic only, no audible/native result"
            );
        });
        graph.read_with(cx, |graph, _| assert_eq!(graph.is_dragging(), moving));
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        pump_until(&editor, cx, settled);
        editor.update(cx, |view, _| view.test_probes.last_transport_command = None);
    }
}

pub(in crate::editor) fn pump_output(
    editor: &gpui::Entity<EditorView>,
    cx: &mut TestAppContext,
    output: &mut hex_audio::WorkerPreparedOutput,
    backend: &mut hex_audio::worker_fixture::HeadlessBackend,
) {
    editor.update(cx, |view, cx| {
        if view.tick(cx) {
            cx.notify();
        }
    });
    let control = output
        .publication
        .control()
        .expect("actual worker publication owner");
    control.reclaim();
    control.poll_resident_publication();
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(cx, |view, cx| {
        if view.tick(cx) {
            cx.notify();
        }
    });
    std::thread::yield_now();
}

pub(in crate::editor) fn attach_actual_output(
    editor: &gpui::Entity<EditorView>,
    cx: &mut TestAppContext,
    visual: &mut VisualTestContext,
) -> (
    hex_audio::WorkerPreparedOutput,
    hex_audio::worker_fixture::HeadlessBackend,
) {
    let (mut output, mut backend) = graph_layout_tests::headless_status_output();
    let client = output.take_client().unwrap();
    editor.update(cx, |view, cx| {
        view.audio = Some(crate::editor_backend::EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "actual guarded headless fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        cx.notify();
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        pump_output(editor, cx, &mut output, &mut backend);
        visual.run_until_parked();
        if editor.read_with(cx, |view, _| {
            view.audio_pub.audible_playback.is_some()
                && view.applied_project_revision() == Some(view.state.as_ref().unwrap().revision)
                && view.audio_pub.pending_playback.is_none()
                && view.audio_pub.pending_resident_publication.is_none()
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture never installed actual canonical output"
        );
    }
    (output, backend)
}

#[gpui::test]
fn eq_held_node_space_starts_applied_preview_without_seek_worker_or_release(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::Acquire;
    cx.update(crate::editor::bind_editor_keys);
    let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "held EQ".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: EqState::default().encode().unwrap(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |view, cx| {
        assert!(
            view.normal_start_source().is_some(),
            "canonical callback source"
        );
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let device = track.devices()[0].id();
        view.selected_track = Some(track.id());
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.mode = crate::editor::EditorMode::Arrangement;
        cx.notify();
        device
    });
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(800.0)));
    visual.run_until_parked();
    let start = plot(&mut visual, device, 0.5, 0.5);
    eq_double_click(&mut visual, start);
    let deadline = crate::test_wait::hang_deadline();
    while !editor.read_with(cx, |view, _| {
        settled(view)
            && read(view, device).nodes.len() == 1
            && view.normal_start_source().is_some()
            && view.applied_project_revision() == Some(view.state.as_ref().unwrap().revision)
    }) {
        pump_device_playback(&mut fixture, cx);
        visual.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "authored EQ node did not apply"
        );
    }
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.current_seek_requires_preroll(),
            Some(true),
            "actual EQ path must use stateful seek"
        )
    });
    let graph = graph(&editor, cx, device);
    for moving in [false, true] {
        assert!(!fixture.backend.status().unwrap().playing.load(Acquire));
        let start = plot(&mut visual, device, 0.5, 0.5);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        let end = if moving {
            plot(&mut visual, device, 0.62, 0.7)
        } else {
            start
        };
        if moving {
            visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        }
        // Admit the real preview before asking for transport, keeping the mouse held.
        let deadline = crate::test_wait::hang_deadline();
        pump_device_playback(&mut fixture, cx);
        visual.run_until_parked();
        while editor.read_with(cx, |view, _| {
            let current_preview_applied = !moving
                || view
                    .audio_pub
                    .audible_playback
                    .as_ref()
                    .is_some_and(|audible| {
                        audible.device_preview_identity.is_some_and(|identity| {
                            view.device_panel
                                .gesture
                                .snapshot()
                                .is_some_and(|snapshot| {
                                    identity.key == snapshot.key
                                        && identity.sequence == snapshot.sequence
                                })
                                && audible.audio_revision
                                    == view
                                        .audio
                                        .as_ref()
                                        .unwrap()
                                        .control
                                        .status()
                                        .unwrap()
                                        .applied_revision
                                        .load(Acquire)
                        })
                    });
            !current_preview_applied
                || view.worker_requests_pending != 0
                || !view.pending_requests.is_empty()
                || view.audio_pub.pending_playback.is_some()
                || view.audio_pub.pending_resident_publication.is_some()
                || !view.audio_pub.playback_candidates.is_empty()
        }) {
            pump_device_playback(&mut fixture, cx);
            visual.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "actual preview did not apply"
            );
        }
        let expected_source = editor.read_with(cx, |view, _| {
            EqState::decode(
                view.audio_pub
                    .audible_playback
                    .as_ref()
                    .unwrap()
                    .state
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
            )
            .unwrap()
        });
        let key = editor.read_with(cx, |view, _| {
            view.device_panel
                .gesture
                .snapshot()
                .map(|snapshot| snapshot.key)
        });
        visual.simulate_keystrokes("space");
        editor.read_with(cx, |view, _| {
            assert!(
                view.audio_pub.prepared_seek.is_none()
                    && view.audio_pub.latched_seek_intent.is_none(),
                "Space must start the applied preview without a prepared seek worker"
            );
        });
        let deadline = crate::test_wait::hang_deadline();
        while !fixture.backend.status().unwrap().playing.load(Acquire) {
            pump_device_playback(&mut fixture, cx);
            visual.run_until_parked();
            if std::time::Instant::now() >= deadline {
                let detail = editor.read_with(cx, |view, _| {
                    format!(
                        "error={:?} prepared={} latched={} key={:?}",
                        view.error,
                        view.audio_pub.prepared_seek.is_some(),
                        view.audio_pub.latched_seek_intent.is_some(),
                        view.device_panel
                            .gesture
                            .snapshot()
                            .map(|snapshot| snapshot.key)
                    )
                });
                panic!("actual Space did not start callback while moving={moving}: {detail}");
            }
        }
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.device_panel
                    .gesture
                    .snapshot()
                    .map(|snapshot| snapshot.key),
                key
            )
        });
        editor.read_with(cx, |view, _| {
            let audible = view.audio_pub.audible_playback.as_ref().unwrap();
            assert_eq!(
                EqState::decode(audible.state.project.device(device).unwrap().state()).unwrap(),
                expected_source,
                "seek must retain the actual preview source, not canonical parameter metadata"
            );
            assert_eq!(audible.device_preview_identity.is_some(), moving);
        });
        graph.read_with(cx, |graph, _| assert_eq!(graph.is_dragging(), moving));
        visual.simulate_keystrokes("space");
        let deadline = crate::test_wait::hang_deadline();
        while fixture.backend.status().unwrap().playing.load(Acquire) {
            pump_device_playback(&mut fixture, cx);
            visual.run_until_parked();
            assert!(
                std::time::Instant::now() < deadline,
                "actual held Space did not pause"
            );
        }
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            pump_device_playback(&mut fixture, cx);
            visual.run_until_parked();
            if editor.read_with(cx, |view, _| settled(view)) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "eq_held_node_space_starts_applied_preview_without_seek_worker_or_release: hang guard expired"
            );
        }
    }
    fixture.finish(cx);
}

fn preview_is_applied(view: &EditorView) -> bool {
    use std::sync::atomic::Ordering::Acquire;
    let Some(snapshot) = view.device_panel.gesture.snapshot() else {
        return false;
    };
    view.worker_requests_pending == 0
        && view.pending_requests.is_empty()
        && view.audio_pub.pending_playback.is_none()
        && view.audio_pub.pending_resident_publication.is_none()
        && view.audio_pub.playback_candidates.is_empty()
        && view
            .audio_pub
            .audible_playback
            .as_ref()
            .is_some_and(|audible| {
                audible.device_preview_identity.is_some_and(|identity| {
                    identity.key == snapshot.key && identity.sequence == snapshot.sequence
                }) && view
                    .audio
                    .as_ref()
                    .unwrap()
                    .control
                    .status()
                    .unwrap()
                    .applied_revision
                    .load(Acquire)
                    == audible.audio_revision
            })
}

fn pump_actual_until(
    editor: &gpui::Entity<EditorView>,
    cx: &mut TestAppContext,
    visual: &mut VisualTestContext,
    output: &mut hex_audio::WorkerPreparedOutput,
    backend: &mut hex_audio::worker_fixture::HeadlessBackend,
    ready: impl Fn(&EditorView) -> bool,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        pump_output(editor, cx, output, backend);
        visual.run_until_parked();
        if editor.read_with(cx, |view, _| ready(view)) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual output/worker did not settle: {}",
            editor.read_with(cx, |view, _| format!("error={:?} generation={} requests={} deferred={} gesture={:?} seek={:?} latched={} pending_playback={} publication={} candidates={} audio={} tracks={}", view.error, view.project_generation, view.worker_requests_pending, view.pending_requests.len(), view.device_panel.gesture.snapshot().map(|s|s.key), view.audio_pub.prepared_seek.as_ref().map(|s|(s.stage,s.cancelled)), view.audio_pub.latched_seek_intent.is_some(), view.audio_pub.pending_playback.is_some(), view.audio_pub.pending_resident_publication.is_some(), view.audio_pub.playback_candidates.len(), view.audio.is_some(), view.state.as_ref().map_or(0,|s|s.project.tracks().len())))
        );
    }
}

#[gpui::test]
fn eq_held_node_seek_sequence_terminal_and_project_races_preserve_actual_callback_custody(
    cx: &mut TestAppContext,
) {
    use crate::editor::arrangement_seek::SeekStage;
    use std::sync::atomic::Ordering::Acquire;
    let _output_guard = graph_layout_tests::status_fixture_guard();
    for published in [false, true] {
        for action in ["sequence", "cancel", "commit", "project", "device", "pause"] {
            eprintln!("ACTUAL_HELD_SEEK_RACE published={published} action={action}");
            let (handle, editor, _environment, device) = held_node_window(cx);
            let mut visual = VisualTestContext::from_window(handle, cx);
            let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
            let before = editor.read_with(cx, |view, _| read(view, device));
            let before_project = editor.read_with(cx, |view, _| {
                format!("{:?}", view.state.as_ref().unwrap().project)
            });
            let start = plot(&mut visual, device, 0.5, 0.5);
            let first = plot(&mut visual, device, 0.62, 0.7);
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
            pump_actual_until(
                &editor,
                cx,
                &mut visual,
                &mut output,
                &mut backend,
                preview_is_applied,
            );
            request_worker_seek(&editor, cx);
            let (request_id, identity) = editor.read_with(cx, |view, _| {
                let pending = view
                    .audio_pub
                    .prepared_seek
                    .as_ref()
                    .expect("actual seek admitted");
                assert_eq!(pending.stage, SeekStage::Preparing);
                (
                    pending.request_id,
                    pending.device_preview_identity.expect("preview retained"),
                )
            });
            if published {
                // Run the real preparation/publication workers but deliberately
                // withhold callback blocks until the exact revision is queued.
                let deadline = crate::test_wait::hang_deadline();
                loop {
                    editor.update(cx, |view, cx| {
                        if view.tick(cx) {
                            cx.notify();
                        }
                    });
                    let control = output.publication.control().unwrap();
                    control.reclaim();
                    control.poll_resident_publication();
                    if editor.read_with(cx, |view, _| {
                        view.audio_pub
                            .prepared_seek
                            .as_ref()
                            .is_some_and(|seek| matches!(seek.stage, SeekStage::Published { .. }))
                    }) {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "actual seek publication did not complete"
                    );
                    std::thread::yield_now();
                }
                editor.read_with(cx, |view, _| {
                    let candidate = view
                        .audio_pub
                        .playback_candidates
                        .iter()
                        .find(|candidate| candidate.seek_request_id == Some(request_id))
                        .unwrap();
                    assert_eq!(candidate.device_preview_identity, Some(identity));
                });
            }
            let generation = editor.read_with(cx, |view, _| view.project_generation);
            let held_output = editor.read_with(cx, |view, _| {
                view.audio
                    .as_ref()
                    .and_then(|a| a.control.output_identity())
            });
            match action {
                "sequence" => {
                    let next = plot(&mut visual, device, 0.71, 0.6);
                    visual.simulate_mouse_move(next, Some(MouseButton::Left), Modifiers::default());
                    editor.read_with(cx, |view, _| {
                        let snapshot = view.device_panel.gesture.snapshot().unwrap();
                        assert_eq!(snapshot.key, identity.key);
                        assert!(snapshot.sequence > identity.sequence);
                    });
                }
                "cancel" => visual.simulate_keystrokes("escape"),
                "commit" => {
                    visual.simulate_mouse_up(first, MouseButton::Left, Modifiers::default())
                }
                "project" => editor.update(cx, |view, _| {
                    assert!(view.enqueue(Request::NewWithAudioMode {
                        mode: hex_session::DocumentAudioMode::Resident,
                        reservation: None
                    }));
                }),
                "device" => editor.update(cx, |view, _| {
                    assert!(view.enqueue(Request::Edit(Command::from(
                        hex_project::DeviceCommand::RemoveDevice(device)
                    ))));
                }),
                "pause" => visual.simulate_keystrokes("space"),
                _ => unreachable!(),
            }
            if action == "sequence" {
                pump_actual_until(
                    &editor,
                    cx,
                    &mut visual,
                    &mut output,
                    &mut backend,
                    |view| {
                        view.audio
                            .as_ref()
                            .unwrap()
                            .control
                            .status()
                            .unwrap()
                            .playing
                            .load(Acquire)
                            && view.audio_pub.prepared_seek.is_none()
                            && view.audio_pub.latched_seek_intent.is_none()
                    },
                );
                editor.read_with(cx, |view, _| {
                    let audible = view.audio_pub.audible_playback.as_ref().unwrap();
                    let current = audible
                        .device_preview_identity
                        .expect("seek remains a preview");
                    let snapshot = view.device_panel.gesture.snapshot().unwrap();
                    assert_eq!(
                        (current.key, current.sequence),
                        (snapshot.key, snapshot.sequence)
                    );
                    assert_ne!(current.sequence, identity.sequence);
                    assert_ne!(
                        EqState::decode(audible.state.project.device(device).unwrap().state())
                            .unwrap(),
                        before,
                        "preview source metadata must not become canonical"
                    );
                    assert_eq!(read(view, device), before, "no held edit committed by seek");
                });
                visual.simulate_keystrokes("space");
                editor.read_with(cx, |view, _| {
                    assert_eq!(
                        view.test_probes.last_transport_command,
                        Some(hex_engine::playback::PlaybackCommand::Pause)
                    );
                });
                visual.simulate_keystrokes("escape");
                // At this fixture's 48 kHz, Pause takes effect at the audible
                // end of its 128-frame fade. UI gesture settlement can arrive first.
                for _ in 0..2 {
                    pump_output(&editor, cx, &mut output, &mut backend);
                }
                assert!(!backend.status().unwrap().playing.load(Acquire));
            }
            pump_actual_until(
                &editor,
                cx,
                &mut visual,
                &mut output,
                &mut backend,
                |view| {
                    (settled(view) || (action == "pause"
                        && view.worker_requests_pending == 0 && view.pending_requests.is_empty()))
                        && view.audio_pub.prepared_seek.is_none()
                        && view.audio_pub.latched_seek_intent.is_none()
                        // Replacement deliberately closes the old output. The
                        // new canonical graph may wait for a NEW output; it is
                        // not an old seek and must not be discarded by this test.
                        && (action == "project" || view.audio_pub.pending_playback.is_none())
                        && view.audio_pub.pending_resident_publication.is_none()
                        && view.audio_pub.playback_candidates.is_empty()
                        && (action != "project" || view.project_generation > generation)
                },
            );
            assert!(
                !backend.status().unwrap().playing.load(Acquire),
                "stale seek must not start after {action}"
            );
            editor.read_with(cx, |view, _| {
                assert!(
                    !view
                        .audio_pub
                        .playback_candidates
                        .iter()
                        .any(|candidate| candidate.seek_request_id == Some(request_id))
                );
                assert!(
                    view.audio_pub
                        .audible_playback
                        .as_ref()
                        .is_none_or(|audible| audible.seek_request_id != Some(request_id)),
                    "old seek must not become current"
                );
                if action == "commit" {
                    assert_ne!(read(view, device), before);
                } else if action == "project" {
                    // This fixture worker never reports OutputReleased, so the
                    // Resident endpoint stays held across the replacement.
                    assert_eq!(
                        view.audio
                            .as_ref()
                            .and_then(|a| a.control.output_identity()),
                        held_output
                    );
                    assert!(view.state.as_ref().unwrap().project.tracks().is_empty());
                    if let Some(pending) = view.audio_pub.pending_playback.as_ref() {
                        assert_eq!(pending.project_generation, view.project_generation);
                        assert!(pending.seek_request_id.is_none());
                        assert!(pending.device_preview_identity.is_none());
                    }
                } else if action == "device" {
                    assert!(
                        view.state
                            .as_ref()
                            .unwrap()
                            .project
                            .device(device)
                            .is_none()
                    );
                } else if action == "pause" {
                    assert_eq!(
                        view.device_panel.gesture.snapshot().unwrap().key,
                        identity.key
                    );
                    assert_eq!(read(view, device), before);
                } else {
                    assert_eq!(
                        format!("{:?}", view.state.as_ref().unwrap().project),
                        before_project
                    );
                }
            });
            if action == "commit" {
                editor.update(cx, |view, _| {
                    assert!(view.enqueue(Request::Undo));
                });
                pump_actual_until(&editor, cx, &mut visual, &mut output, &mut backend, settled);
                editor.read_with(cx, |view, _| assert_eq!(read(view, device), before));
            }
            if action == "pause" {
                visual.simulate_keystrokes("escape");
                pump_actual_until(&editor, cx, &mut visual, &mut output, &mut backend, settled);
            }
            editor.update(cx, |view, _| {
                let _ = view.audio.take();
            });
            backend.close();
            drop(output);
        }
    }
}

#[gpui::test]
fn eq_held_node_busy_seek_returns_exact_candidate_before_new_preview_replaces_it(
    cx: &mut TestAppContext,
) {
    use crate::editor::arrangement_seek::{LAST_SEEK_RETIREMENT, SeekStage};
    use hex_audio::prepared::PublicationPolicy;
    let _output_guard = graph_layout_tests::status_fixture_guard();
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
    let start = plot(&mut visual, device, 0.5, 0.5);
    let first = plot(&mut visual, device, 0.62, 0.7);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        preview_is_applied,
    );
    request_worker_seek(&editor, cx);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(cx, |view, _| {
            view.tick_prepared_arrangement_seek();
            view.audio_pub
                .prepared_seek
                .as_ref()
                .is_some_and(|seek| seek.stage == SeekStage::CandidateReady)
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "eq_held_node_busy_seek_returns_exact_candidate_before_new_preview_replaces_it: hang guard expired"
        );
        std::thread::yield_now();
    }
    let (id, root, previous_identity, blocker) = editor.update(cx, |view, cx| {
        let pending = view.audio_pub.pending_playback.as_ref().unwrap();
        let seek = view.audio_pub.prepared_seek.as_ref().unwrap();
        let id = seek.request_id;
        let root = Arc::as_ptr(seek.prepared_revision.as_ref().unwrap()) as usize;
        let identity = seek.device_preview_identity.unwrap();
        assert_eq!(pending.seek_request_id, Some(id));
        // Occupy the REAL forwarding cell, without polling its worker. A second
        // publication must return the exact seek Playback with actual Busy.
        let blocker = hex_engine::playback::Playback::from_prepared(Arc::clone(
            seek.prepared_revision.as_ref().unwrap(),
        ));
        let token = view
            .audio
            .as_mut()
            .unwrap()
            .control
            .forward_resident_publication(
                blocker,
                PublicationPolicy::InheritRuntime,
                view.project_generation,
            )
            .unwrap();
        view.tick(cx);
        assert_eq!(
            view.audio_pub.prepared_seek.as_ref().unwrap().stage,
            SeekStage::CandidateReady
        );
        assert_eq!(
            view.audio_pub
                .pending_playback
                .as_ref()
                .unwrap()
                .seek_request_id,
            Some(id)
        );
        assert!(view.audio_pub.pending_resident_publication.is_none());
        (id, root, identity, token)
    });
    LAST_SEEK_RETIREMENT.set(None);
    let next = plot(&mut visual, device, 0.71, 0.6);
    visual.simulate_mouse_move(next, Some(MouseButton::Left), Modifiers::default());
    editor.update(cx, |view, _| {
        view.pump_device_gesture();
    });
    // Consume the ACTUAL Session preview event directly to observe receive's
    // replacement cutpoint before the later timer invalidation can mask it.
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let replaced = editor.update(cx, |view, _| {
            let Ok(event) = view.service.try_event() else {
                return false;
            };
            let replacement = event.device_preview.as_ref().is_some_and(|preview| {
                preview.identity.key == previous_identity.key
                    && preview.identity.sequence > previous_identity.sequence
            }) && event.playback.is_some();
            view.receive(event);
            replacement
        });
        if replaced {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual newer preview event missing"
        );
        std::thread::yield_now();
    }
    assert_eq!(
        LAST_SEEK_RETIREMENT.get(),
        Some((id, root, true)),
        "exact CandidateReady must cross actual seek-worker retirement BEFORE preview replacement"
    );
    editor.read_with(cx, |view, _| {
        assert!(view.audio_pub.prepared_seek.is_none());
        let pending = view.audio_pub.pending_playback.as_ref().unwrap();
        assert!(pending.seek_request_id.is_none());
        let current = pending.device_preview_identity.unwrap();
        assert_eq!(current.key, previous_identity.key);
        assert!(current.sequence > previous_identity.sequence);
        assert!(view.audio_pub.latched_seek_intent.is_some());
    });
    // Finish the deliberately occupied real publication before pumping normal
    // input/callback reconciliation; no fabricated ACK/status or owner drop.
    output
        .publication
        .control()
        .unwrap()
        .poll_resident_publication();
    editor.update(cx, |view, _| {
        let response = view
            .audio
            .as_mut()
            .unwrap()
            .control
            .try_resident_publication_response()
            .unwrap();
        assert_eq!(response.token, blocker);
        assert!(response.result.is_ok());
    });
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            view.audio_pub.prepared_seek.is_none()
                && view.audio_pub.latched_seek_intent.is_none()
                && view
                    .audio
                    .as_ref()
                    .unwrap()
                    .control
                    .status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
        },
    );
    visual.simulate_keystrokes("space");
    visual.simulate_keystrokes("escape");
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            settled(view)
                && view.audio_pub.prepared_seek.is_none()
                && view.audio_pub.latched_seek_intent.is_none()
        },
    );
    editor.update(cx, |view, _| {
        view.audio.take();
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn eq_held_node_retirement_fallback_blocks_admission_and_retries_exact_runtime(
    cx: &mut TestAppContext,
) {
    use crate::editor::arrangement_seek::{LAST_SEEK_RETIREMENT, SeekStage};
    let _output_guard = graph_layout_tests::status_fixture_guard();
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
    let start = plot(&mut visual, device, 0.5, 0.5);
    let first = plot(&mut visual, device, 0.62, 0.7);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        preview_is_applied,
    );
    request_worker_seek(&editor, cx);
    let deadline = crate::test_wait::hang_deadline();
    while !editor.update(cx, |view, _| {
        view.tick_prepared_arrangement_seek();
        view.audio_pub
            .prepared_seek
            .as_ref()
            .is_some_and(|seek| seek.stage == SeekStage::CandidateReady)
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "eq_held_node_retirement_fallback_blocks_admission_and_retries_exact_runtime: hang guard expired"
        );
        std::thread::yield_now();
    }
    // Seed the existing UI fallback with the REAL completed runtime. This is
    // a component test of fallback ownership/admission, not fabricated worker
    // contention. Actual worker-full/shutdown/drop-thread tests live in Session.
    let (id, root) = editor.update(cx, |view, _| {
        let seek = view.audio_pub.prepared_seek.take().unwrap();
        let playback = view.audio_pub.pending_playback.take().unwrap();
        assert_eq!(playback.seek_request_id, Some(seek.request_id));
        let id = seek.request_id;
        let root = Arc::as_ptr(seek.prepared_revision.as_ref().unwrap()) as usize;
        view.audio_pub.retired_seek_result =
            Some(hex_session::arrangement_seek::ArrangementSeekResult {
                note_chase: seek.note_chase,
                request_id: id,
                mode: seek.kind.mode(),
                generation: seek.project_generation,
                revision: seek.project_revision,
                prepared_revision: seek.prepared_revision.unwrap(),
                destination_frame: seek.destination_frame,
                work_budget_frames: seek.work_budget_frames,
                start_playing: seek.start_playing,
                result: Ok(playback.playback),
            });
        for destination in [16, 32, 64] {
            view.request_prepared_seek(destination, false);
            assert!(
                view.audio_pub.prepared_seek.is_none(),
                "fallback must block a second runtime owner"
            );
            let retained = view.audio_pub.retired_seek_result.as_ref().unwrap();
            assert_eq!(retained.request_id, id);
            assert_eq!(Arc::as_ptr(&retained.prepared_revision) as usize, root);
            assert!(retained.result.is_ok());
            assert_eq!(
                view.audio_pub
                    .latched_seek_intent
                    .as_ref()
                    .unwrap()
                    .destination_frame,
                destination
            );
        }
        (id, root)
    });
    LAST_SEEK_RETIREMENT.set(None);
    editor.update(cx, |view, _| {
        view.tick_prepared_arrangement_seek();
    });
    assert_eq!(
        LAST_SEEK_RETIREMENT.get(),
        Some((id, root, true)),
        "fallback retry must transfer the exact runtime to the actual worker"
    );
    visual.simulate_keystrokes("escape");
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            settled(view)
                && view.audio_pub.prepared_seek.is_none()
                && view.audio_pub.latched_seek_intent.is_none()
                && view.audio_pub.retired_seek_result.is_none()
        },
    );
    editor.update(cx, |view, _| {
        view.audio.take();
    });
    backend.close();
    drop(output);
}

// These tests deliberately hold the legacy graph-return worker at individual
// handoff stages. Start at seek admission with its actual applied preview.
// The worker-owned Space test above exercises the normal transport source gate.
fn request_worker_seek(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext) {
    use crate::editor::arrangement_seek::{SeekIntent, SeekKind};
    editor.update(cx, |view, _| {
        let (prepared_revision, audio_revision, project_revision) =
            view.current_preroll_source().expect("applied stateful EQ");
        let audible = view.audio_pub.audible_playback.as_ref().unwrap();
        let preview = audible.device_preview_identity.expect("applied EQ preview");
        let gesture = view
            .device_panel
            .gesture
            .snapshot()
            .expect("held EQ gesture");
        assert_eq!(
            (preview.key, preview.sequence),
            (gesture.key, gesture.sequence)
        );
        assert_eq!(
            audio_revision,
            view.audio_status()
                .unwrap()
                .applied_revision
                .load(std::sync::atomic::Ordering::Acquire),
        );
        view.submit_prepared_seek_intent(
            SeekIntent {
                note_chase: hex_engine::NoteChase::On,
                kind: SeekKind::Fresh,
                recovery_generation: None,
                destination_frame: 0,
                start_playing: true,
                project_generation: view.project_generation,
                project_revision,
                prepared_revision,
                device_preview_identity: Some(preview),
            },
            audio_revision,
        );
        assert!(
            view.audio_pub.prepared_seek.is_some(),
            "worker seek admission: {:?}",
            view.error
        );
    });
}

// Advance the real preparation worker without pumping a callback or the
// resident-publication worker. This preserves the otherwise short race window.
fn review_wait_seek_candidate(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext) {
    use crate::editor::arrangement_seek::SeekStage;
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(cx, |view, _| {
            view.tick_prepared_arrangement_seek();
            view.audio_pub
                .prepared_seek
                .as_ref()
                .is_some_and(|s| s.stage == SeekStage::CandidateReady)
        }) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual seek worker did not complete"
        );
        std::thread::yield_now();
    }
}

fn review_receive_preview(
    editor: &gpui::Entity<EditorView>,
    cx: &mut TestAppContext,
    sequence: u64,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(cx, |view, _| {
            let Ok(event) = view.service.try_event() else {
                return false;
            };
            let found = event
                .device_preview
                .as_ref()
                .is_some_and(|p| p.identity.sequence == sequence)
                && event.playback.is_some();
            view.receive(event);
            found
        }) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual preview {sequence} missing"
        );
        std::thread::yield_now();
    }
}

#[gpui::test]
fn eq_review_overtaken_preview_preserves_held_seek_intent(cx: &mut TestAppContext) {
    let _guard = graph_layout_tests::status_fixture_guard();
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
    let start = plot(&mut visual, device, 0.5, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    let first = plot(&mut visual, device, 0.62, 0.7);
    visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        preview_is_applied,
    );
    request_worker_seek(&editor, cx);
    review_wait_seek_candidate(&editor, cx);
    let second = plot(&mut visual, device, 0.68, 0.65);
    visual.simulate_mouse_move(second, Some(MouseButton::Left), Modifiers::default());
    let submitted = editor.update(cx, |view, _| {
        view.pump_device_gesture();
        view.device_panel.gesture.snapshot().unwrap().sequence
    });
    let third = plot(&mut visual, device, 0.73, 0.6);
    visual.simulate_mouse_move(third, Some(MouseButton::Left), Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.gesture.snapshot().unwrap().sequence > submitted)
    });
    review_receive_preview(&editor, cx, submitted);
    editor.read_with(cx, |view, _| {
        assert!(view.audio_pub.prepared_seek.is_none());
        assert!(
            view.audio_pub
                .latched_seek_intent
                .as_ref()
                .is_some_and(|i| i.start_playing),
            "intermediate same-owner preview must not erase the held seek"
        );
    });
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            view.audio_pub.prepared_seek.is_none()
                && view.audio_pub.latched_seek_intent.is_none()
                && view
                    .audio
                    .as_ref()
                    .unwrap()
                    .control
                    .status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
        },
    );
    visual.simulate_keystrokes("space");
    visual.simulate_keystrokes("escape");
    pump_actual_until(&editor, cx, &mut visual, &mut output, &mut backend, settled);
    editor.update(cx, |view, _| {
        view.audio.take();
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn eq_review_publication_retirement_preserves_newer_held_seek_intent(cx: &mut TestAppContext) {
    use crate::editor::arrangement_seek::SeekStage;
    let _guard = graph_layout_tests::status_fixture_guard();
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
    let start = plot(&mut visual, device, 0.5, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    let first = plot(&mut visual, device, 0.62, 0.7);
    visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        preview_is_applied,
    );
    request_worker_seek(&editor, cx);
    review_wait_seek_candidate(&editor, cx);
    editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(view.audio_pub.pending_resident_publication.is_some());
        assert_eq!(
            view.audio_pub.prepared_seek.as_ref().unwrap().stage,
            SeekStage::CandidateReady
        );
    });
    let next = plot(&mut visual, device, 0.71, 0.6);
    visual.simulate_mouse_move(next, Some(MouseButton::Left), Modifiers::default());
    editor.update(cx, |view, _| {
        view.tick_prepared_arrangement_seek();
        assert!(view.audio_pub.prepared_seek.as_ref().unwrap().cancelled);
        assert!(view.audio_pub.latched_seek_intent.is_some());
    });
    let control = output.publication.control().unwrap();
    control.poll_resident_publication();
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            matches!(
                view.audio_pub.prepared_seek.as_ref().map(|s| s.stage),
                Some(SeekStage::Published { .. })
            )
        }) {
            break;
        }
        control.poll_resident_publication();
        assert!(
            std::time::Instant::now() < deadline,
            "eq_review_publication_retirement_preserves_newer_held_seek_intent: hang guard expired"
        );
        std::thread::yield_now();
    }
    editor.read_with(cx, |view, _| {
        assert!(
            view.audio_pub
                .latched_seek_intent
                .as_ref()
                .is_some_and(|i| i.start_playing),
            "publication response must preserve the newer held intent during cancellation"
        )
    });
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            view.audio_pub.prepared_seek.is_none()
                && view.audio_pub.latched_seek_intent.is_none()
                && view
                    .audio
                    .as_ref()
                    .unwrap()
                    .control
                    .status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
        },
    );
    visual.simulate_keystrokes("space");
    visual.simulate_keystrokes("escape");
    pump_actual_until(&editor, cx, &mut visual, &mut output, &mut backend, settled);
    editor.update(cx, |view, _| {
        view.audio.take();
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn eq_review_completed_seek_cancel_reconciles_actual_callback_revision(cx: &mut TestAppContext) {
    use crate::editor::arrangement_seek::SeekStage;
    use std::sync::atomic::Ordering::Acquire;
    let _guard = graph_layout_tests::status_fixture_guard();
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let (mut output, mut backend) = attach_actual_output(&editor, cx, &mut visual);
    let start = plot(&mut visual, device, 0.5, 0.5);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    let first = plot(&mut visual, device, 0.62, 0.7);
    visual.simulate_mouse_move(first, Some(MouseButton::Left), Modifiers::default());
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        preview_is_applied,
    );
    request_worker_seek(&editor, cx);
    review_wait_seek_candidate(&editor, cx);
    let deadline = crate::test_wait::hang_deadline();
    let revision = loop {
        editor.update(cx, |view, cx| {
            view.tick(cx);
        });
        output
            .publication
            .control()
            .unwrap()
            .poll_resident_publication();
        if let Some(revision) = editor.read_with(cx, |view, _| {
            match view.audio_pub.prepared_seek.as_ref().unwrap().stage {
                SeekStage::Published { audio_revision } => Some(audio_revision),
                _ => None,
            }
        }) {
            break revision;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "eq_review_completed_seek_cancel_reconciles_actual_callback_revision: hang guard expired"
        );
        std::thread::yield_now();
    };
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    assert_eq!(
        backend.status().unwrap().applied_revision.load(Acquire),
        revision
    );
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.audio
                .as_ref()
                .unwrap()
                .control
                .cancel_fresh_runtime_publication(revision),
            hex_audio::prepared::FreshRuntimeCancellationResult::Complete
        );
    });
    // Callback won, but UI has not consumed its applied ACK. Pause is a real
    // action and must not make the now-installed source disappear from metadata.
    visual.simulate_keystrokes("space");
    editor.update(cx, |view, cx| {
        view.tick(cx);
    });
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.audio_pub
                .audible_playback
                .as_ref()
                .unwrap()
                .audio_revision,
            revision,
            "late cancellation cannot discard the installed seek metadata"
        );
        assert!(view.audio_pub.prepared_seek.is_none());
    });
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            !view
                .audio
                .as_ref()
                .unwrap()
                .control
                .status()
                .unwrap()
                .playing
                .load(Acquire)
        },
    );
    // The compatibility publication has an applied revision but carries no
    // recording source. Ordinary Play must still respect that transport fence.
    visual.simulate_keystrokes("space");
    pump_output(&editor, cx, &mut output, &mut backend);
    editor.read_with(cx, |view, _| {
        assert!(view.normal_start_source().is_none());
        assert!(!backend.status().unwrap().playing.load(Acquire));
    });
    request_worker_seek(&editor, cx);
    pump_actual_until(
        &editor,
        cx,
        &mut visual,
        &mut output,
        &mut backend,
        |view| {
            view.audio_pub.prepared_seek.is_none()
                && view
                    .audio
                    .as_ref()
                    .unwrap()
                    .control
                    .status()
                    .unwrap()
                    .playing
                    .load(Acquire)
        },
    );
    visual.simulate_keystrokes("space");
    visual.simulate_keystrokes("escape");
    pump_actual_until(&editor, cx, &mut visual, &mut output, &mut backend, settled);
    editor.update(cx, |view, _| {
        view.audio.take();
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn eq_command_drag_retains_released_node_through_exact_worker_terminal(cx: &mut TestAppContext) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let graph = graph(&editor, cx, device);
    let before = editor.read_with(&visual, |view, _| read(view, device));
    let id = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .next_identity()
            .max(u64::from(before.next_node_id)) as u32
    });
    let start = plot(&mut visual, device, 0.8, 0.8);
    let end = plot(&mut visual, device, 0.72, 0.75);
    let command = Modifiers::command();
    visual.simulate_mouse_down(start, MouseButton::Left, command);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), command);
    visual.run_until_parked();
    let held = graph.read_with(&visual, |graph, _| {
        graph.node_position(id).expect("new held node")
    });
    visual.simulate_mouse_up(end, MouseButton::Left, command);
    // Advance the real keyed stream and hold only its exact Commit reply.
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        let terminal = editor.update(&mut visual, |view, cx| {
            view.pump_device_gesture();
            let terminal = if let Ok(event) = view.service.try_event() {
                if event.gesture_ack.as_ref().is_some_and(|ack| {
                    ack.phase == hex_session::device_gesture::GesturePhase::Commit
                }) {
                    Some(event)
                } else {
                    view.receive(event);
                    None
                }
            } else {
                None
            };
            cx.notify();
            terminal
        });
        visual.run_until_parked();
        assert_eq!(
            graph.read_with(&visual, |graph, _| graph.node_position(id)),
            Some(held)
        );
        if let Some(event) = terminal {
            break event;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "eq_command_drag_retains_released_node_through_exact_worker_terminal: hang guard expired"
        );
        std::thread::yield_now();
    };
    assert!(terminal.gesture_ack.as_ref().unwrap().accepted);
    for _ in 0..4 {
        editor.update(&mut visual, |view, cx| {
            assert_eq!(read(view, device), before);
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(
            graph.read_with(&visual, |graph, _| graph.node_position(id)),
            Some(held),
            "released creation must not vanish before its exact keyed terminal"
        );
    }
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        cx.notify();
    });
    for _ in 0..4 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert_eq!(
            graph.read_with(&visual, |graph, _| graph.node_position(id)),
            Some(held)
        );
    }
    let after = editor.read_with(&visual, |view, _| read(view, device));
    assert_eq!(after.nodes.len(), before.nodes.len() + 1);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Redo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == after
    });
}

#[gpui::test]
fn eq_command_drag_previews_while_held_and_escape_cancels(cx: &mut TestAppContext) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let start = plot(&mut visual, device, 0.78, 0.8);
    let end = plot(&mut visual, device, 0.66, 0.75);
    let command = Modifiers::command();
    visual.simulate_mouse_down(start, MouseButton::Left, command);
    visual.simulate_mouse_move(end, Some(MouseButton::Left), command);
    pump_until(&editor, cx, |view| {
        view.device_panel
            .resident_preview
            .as_ref()
            .is_some_and(|preview| {
                EqState::decode(preview.state.project.device(device).unwrap().state())
                    .is_ok_and(|state| state.nodes.len() == 2)
            })
    });
    for _ in 0..3 {
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
            assert!(view.device_panel.resident_preview.is_some());
        });
    }
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(end, MouseButton::Left, command);
    pump_until(&editor, cx, settled);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn active_eq_node_drag_promotes_superseded_preview_for_live_meters_and_keeps_status_steady(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::{Acquire, Release};

    cx.update(crate::editor::bind_editor_keys);
    let mut fixture = crate::editor::worker_ui_fixture::open_with_section_support(
        cx,
        vec![Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "held EQ".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Effect,
                state: EqState::default().encode().unwrap(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let (track, device) = editor.update(cx, |view, cx| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let track_id = track.id();
        let device_id = track.devices()[0].id();
        view.selected_track = Some(track_id);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.mode = crate::editor::EditorMode::Arrangement;
        cx.notify();
        (track_id, device_id)
    });
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(800.0)));
    visual.run_until_parked();

    let start = plot(&mut visual, device, 0.5, 0.5);
    eq_double_click(&mut visual, start);
    let deadline = crate::test_wait::hang_deadline();
    while !editor.read_with(cx, |view, _| {
        settled(view)
            && read(view, device).nodes.len() == 1
            && view.applied_project_revision() == Some(view.state.as_ref().unwrap().revision)
    }) {
        pump_device_playback(&mut fixture, cx);
        visual.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "authored EQ node did not apply"
        );
    }

    // Mark playback active and establish steady "audio ready" status before dragging.
    fixture
        .backend
        .status()
        .unwrap()
        .playing
        .store(true, Release);
    let initial_rev = fixture
        .backend
        .status()
        .unwrap()
        .applied_revision
        .load(Acquire);
    editor.update(&mut visual, |view, _| {
        view.status = "audio ready".into();
    });

    let start = plot(&mut visual, device, 0.5, 0.5);
    let mid = plot(&mut visual, device, 0.58, 0.62);
    let later = plot(&mut visual, device, 0.66, 0.72);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(mid, Some(MouseButton::Left), Modifiers::default());

    // Wait until the first preview candidate is submitted to the audio control
    // queue, without letting the audio callback install it yet.
    let deadline = crate::test_wait::hang_deadline();
    let submitted_rev = loop {
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(
                !view.status.contains("preparing audio")
                    && !view.status.contains("submitted · waiting for playback")
                    && !view.status.contains("audio publication queued"),
                "live EQ preview must not flicker status bar text: {:?}",
                view.status
            );
        });
        if let Some(rev) = editor.read_with(cx, |view, _| {
            view.audio_pub
                .playback_candidates
                .iter()
                .find(|candidate| {
                    candidate.audio_revision > initial_rev
                        && candidate.device_preview_identity.is_some()
                })
                .map(|candidate| candidate.audio_revision)
        }) {
            break rev;
        }
        visual.run_until_parked();
        std::thread::yield_now();
        assert!(
            std::time::Instant::now() < deadline,
            "first EQ preview candidate was not submitted"
        );
    };

    // Advance the drag pointer so the local gesture sequence is strictly ahead
    // of the queued preview revision, then let the audio callback install the
    // earlier preview revision — reproducing continuous pointer motion mid-drag.
    visual.simulate_mouse_move(later, Some(MouseButton::Left), Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    while fixture
        .backend
        .status()
        .unwrap()
        .applied_revision
        .load(Acquire)
        < submitted_rev
    {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(
            std::time::Instant::now() < deadline,
            "audio callback did not install submitted EQ preview revision"
        );
    }

    // Reconciling must promote the superseded-but-audible preview observation so
    // track/device meters stay live instead of freezing behind applied_revision.
    editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(
            !view.status.contains("preparing audio")
                && !view.status.contains("submitted · waiting for playback")
                && !view.status.contains("audio publication queued"),
            "live EQ preview must not flicker status bar text: {:?}",
            view.status
        );
        let active_seq = view
            .device_panel
            .gesture
            .snapshot()
            .expect("active EQ gesture")
            .sequence;
        let audible = view
            .audio_pub
            .audible_playback
            .as_ref()
            .expect("audible playback");
        assert_eq!(
            audible.audio_revision, submitted_rev,
            "audible playback must follow the callback's applied preview revision"
        );
        let preview_identity = audible
            .device_preview_identity
            .expect("audible preview identity");
        assert!(
            preview_identity.sequence < active_seq,
            "expected superseded sequence {} < active sequence {}",
            preview_identity.sequence,
            active_seq
        );
        let obs = audible
            .observation
            .as_ref()
            .expect("promoted preview must retain live observation");
        let track_meter = obs
            .track_output_meter(track)
            .expect("track output meter on promoted observation");
        track_meter.observe_track_output(&[[0.4, 0.3]]);
        let _ = view.tick_track_meters(std::time::Instant::now());
        assert!(
            view.tracks.meters.reading(track).level[0] >= 0.35,
            "track meter must read live peaks from promoted preview observation"
        );
    });

    visual.simulate_mouse_up(later, MouseButton::Left, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        pump_device_playback(&mut fixture, cx);
        visual.run_until_parked();
        if editor.read_with(cx, |view, _| settled(view)) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "drag did not settle");
    }
    fixture.finish(cx);
}

#[gpui::test]
fn eq_double_click_removes_only_the_hit_node_and_undo_restores_it(cx: &mut TestAppContext) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let first = plot(&mut visual, device, 0.5, 0.5);
    let second = plot(&mut visual, device, 0.72, 0.62);
    eq_double_click(&mut visual, second);
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let original = editor.read_with(cx, |view, _| read(view, device));
    assert_eq!(original.nodes.len(), 2);

    eq_double_click_down(&mut visual, first);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(first, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, settled);
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), original);

    eq_double_click(&mut visual, first);
    pump_until(&editor, cx, settled);
    let remaining = editor.read_with(cx, |view, _| read(view, device));
    assert_eq!(remaining.nodes.as_slice(), &original.nodes[1..]);

    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, settled);
    assert_eq!(editor.read_with(cx, |view, _| read(view, device)), original);

    // Dragging on the second press moves the band instead of removing it.
    visual.run_until_parked();
    let moved = plot(&mut visual, device, 0.4, 0.6);
    eq_double_click_down(&mut visual, first);
    visual.simulate_mouse_move(moved, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, settled);
    let dragged = editor.read_with(cx, |view, _| read(view, device));
    assert_eq!(dragged.nodes.len(), 2);
    assert!(
        dragged.node(original.nodes[0].id).unwrap().frequency_hz < original.nodes[0].frequency_hz
    );
}

#[gpui::test]
fn eq_command_click_deletes_only_the_clicked_node_and_preserves_drag_escape_and_undo(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let command = Modifiers::command();
    let graph = graph(&editor, cx, device);

    // Add a second node so we can verify targeted deletion and multi-selection behavior.
    let first_pos = plot(&mut visual, device, 0.5, 0.5);
    let second_pos = plot(&mut visual, device, 0.72, 0.62);
    eq_double_click(&mut visual, second_pos);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 2
    });
    visual.run_until_parked();
    let initial = editor.read_with(cx, |view, _| read(view, device));
    let first_id = initial.nodes[0].id;
    let second_id = initial.nodes[1].id;

    // Shift+Command+click on an existing node must not delete it.
    let shift_cmd = Modifiers {
        shift: true,
        platform: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(first_pos, MouseButton::Left, shift_cmd);
    visual.simulate_mouse_up(first_pos, MouseButton::Left, shift_cmd);
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device).nodes.len(), 2);
    });

    // Command+press followed by Escape cancels without deleting.
    visual.simulate_mouse_down(first_pos, MouseButton::Left, command);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(first_pos, MouseButton::Left, command);
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device).nodes.len(), 2);
    });

    // Command+press followed by releasing outside the graph cancels without deleting.
    let outside = visual
        .debug_bounds(selector("eq-response", device))
        .map(|bounds| point(bounds.origin.x, (bounds.origin.y - px(24.0)).max(px(2.0))))
        .expect("rendered eq graph");
    visual.simulate_mouse_down(first_pos, MouseButton::Left, command);
    visual.simulate_mouse_up(outside, MouseButton::Left, command);
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device).nodes.len(), 2);
    });

    // Command+drag on a grouped node moves the group without deleting.
    let drag_target = plot(&mut visual, device, 0.42, 0.58);
    visual.simulate_mouse_down(first_pos, MouseButton::Left, command);
    visual.simulate_mouse_move(drag_target, Some(MouseButton::Left), command);
    visual.simulate_mouse_up(drag_target, MouseButton::Left, command);
    pump_until(&editor, cx, |view| {
        settled(view)
            && read(view, device)
                .node(first_id)
                .is_ok_and(|n| (n.frequency_hz - initial.nodes[0].frequency_hz).abs() > 1.0)
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device).nodes.len(), 2);
    });

    // Select both nodes (Shift+click), then Command+click only the second node:
    // only the clicked node is deleted.
    let first_norm = graph
        .read_with(cx, |graph, _| graph.node_position(first_id.value()))
        .expect("moved first node position");
    let second_norm = graph
        .read_with(cx, |graph, _| graph.node_position(second_id.value()))
        .expect("second node position");
    let first_moved_pos = plot(&mut visual, device, first_norm[0], first_norm[1]);
    let second_node_pos = plot(&mut visual, device, second_norm[0], second_norm[1]);
    visual.simulate_mouse_down(first_moved_pos, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(first_moved_pos, MouseButton::Left, Modifiers::default());
    let sel_after_first =
        editor.read_with(cx, |view, _| eq_panel::selection_for_test(view, device));
    visual.simulate_mouse_down(second_node_pos, MouseButton::Left, Modifiers::shift());
    visual.simulate_mouse_up(second_node_pos, MouseButton::Left, Modifiers::shift());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let sel_after_shift = eq_panel::selection_for_test(view, device);
        assert_eq!(
            sel_after_shift.1.len(),
            2,
            "both nodes must be grouped before targeted Command+click; first={first_id:?}@{first_norm:?} second={second_id:?}@{second_norm:?} after_first={sel_after_first:?} after_shift={sel_after_shift:?}"
        );
    });
    visual.simulate_mouse_down(second_node_pos, MouseButton::Left, command);
    visual.simulate_mouse_up(second_node_pos, MouseButton::Left, command);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let state = read(view, device);
        assert_eq!(state.nodes.len(), 1);
        assert_eq!(state.nodes[0].id, first_id);
        assert!(state.node(second_id).is_err());
    });

    // One Undo restores the deleted node.
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 2
    });
    editor.read_with(cx, |view, _| {
        let state = read(view, device);
        assert!(state.node(first_id).is_ok());
        assert!(state.node(second_id).is_ok());
    });
}

#[gpui::test]
fn eq_zero_swap_live_preview_drag_retires_held_visual_preview_on_delayed_commit_ack_without_flicker(
    cx: &mut TestAppContext,
) {
    use hex_engine::native_device_resources::DeviceResourceAdmission;
    use hex_session::device_gesture::GestureKey;
    use hex_session::service::{
        CanonicalAudioSourceSnapshot, ResidentPublicationAcceptance, ResidentPublicationRefusal,
        ResidentPublicationRequest, WorkerAudioSink,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};

    struct GatedZeroSwapSink {
        publications: Arc<AtomicUsize>,
        live_sets: Arc<AtomicUsize>,
        active_live: Option<GestureKey>,
        next_revision: u64,
        gate_next_commit: Arc<AtomicBool>,
        commit_gate: Arc<(Mutex<bool>, Condvar)>,
        commit_entered: Arc<(Mutex<bool>, Condvar)>,
    }

    impl WorkerAudioSink for GatedZeroSwapSink {
        fn resident_publication_enabled(&self) -> bool {
            true
        }
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn set_live_parameter_preview(
            &mut self,
            _context: hex_engine::AudioSourceContext,
            key: GestureKey,
            _batch: hex_engine::NativeTransientBatch,
        ) -> bool {
            self.active_live = Some(key);
            self.live_sets.fetch_add(1, Ordering::AcqRel);
            true
        }
        fn clear_live_parameter_preview(
            &mut self,
            _context: hex_engine::AudioSourceContext,
            key: GestureKey,
        ) -> bool {
            if self.active_live == Some(key) {
                self.active_live = None;
                true
            } else {
                false
            }
        }
        fn has_live_parameter_preview(&self, key: GestureKey) -> bool {
            self.active_live == Some(key)
        }
        fn publish_resident(
            &mut self,
            _request: ResidentPublicationRequest<'_>,
            _admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
        ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
            if self.gate_next_commit.swap(false, Ordering::AcqRel) {
                {
                    let (lock, cv) = &*self.commit_entered;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                let (lock, cv) = &*self.commit_gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
            }
            self.publications.fetch_add(1, Ordering::AcqRel);
            self.next_revision += 1;
            self.active_live = None;
            Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: 1,
                audio_revision: self.next_revision,
            })
        }
    }

    cx.update(crate::editor::bind_editor_keys);
    let environment = Environment::new().unwrap();
    std::fs::create_dir_all(environment.root().join("samples")).unwrap();
    let publications = Arc::new(AtomicUsize::new(0));
    let live_sets = Arc::new(AtomicUsize::new(0));
    let gate_next_commit = Arc::new(AtomicBool::new(false));
    let commit_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let commit_entered = Arc::new((Mutex::new(false), Condvar::new()));
    let sink = Box::new(GatedZeroSwapSink {
        publications: Arc::clone(&publications),
        live_sets: Arc::clone(&live_sets),
        active_live: None,
        next_revision: 0,
        gate_next_commit: Arc::clone(&gate_next_commit),
        commit_gate: Arc::clone(&commit_gate),
        commit_entered: Arc::clone(&commit_entered),
    });
    let capacity = 3 * hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let service = Service::with_audio_sink_and_native_reservation(
        32,
        1024,
        None,
        sink,
        hex_session::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: capacity,
                max_construction_peak_bytes: capacity,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    service,
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    pump_until(&editor, cx, |view| view.state.is_some() && settled(view));
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "zero swap eq".into(),
            }
        ))))
    });
    pump_until(&editor, cx, |view| {
        settled(view) && view.state.as_ref().unwrap().project.tracks().len() == 1
    });
    let track = editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(EQ_TYPE_ID),
            before: None,
        }))
    });
    pump_until(&editor, cx, |view| {
        settled(view)
            && !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .is_empty()
    });
    let device = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .devices()[0]
            .id()
    });
    editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = false;
        view.mode = crate::editor::EditorMode::Arrangement;
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.simulate_resize(size(px(1500.0), px(800.0)));
    visual.run_until_parked();
    let toggle = visual
        .debug_bounds("device-panel-bottom-toggle")
        .expect("detail-pane toggle");
    visual.simulate_click(toggle.center(), Modifiers::default());
    let start = plot(&mut visual, device, 0.5, 0.5);
    eq_double_click(&mut visual, start);
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device).nodes.len() == 1
    });
    visual.run_until_parked();

    let before = editor.read_with(cx, |view, _| read(view, device));
    let node_id = before.nodes[0].id.value();
    let graph = editor.read_with(cx, |view, _| eq_panel::graph_for_test(view, device));
    let initial_pos = graph
        .read_with(&visual, |g, _| g.node_position(node_id))
        .expect("initial node pos");

    // Reset publication counter right before drag begins.
    let pubs_before_drag = publications.load(Ordering::Acquire);
    let mid = plot(&mut visual, device, 0.62, 0.68);
    let end = plot(&mut visual, device, 0.72, 0.78);

    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(mid, Some(MouseButton::Left), Modifiers::default());
    pump_until(&editor, cx, |view| {
        live_sets.load(Ordering::Acquire) >= 1 && view.worker_requests_pending == 0
    });
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    pump_until(&editor, cx, |view| {
        live_sets.load(Ordering::Acquire) >= 2 && view.worker_requests_pending == 0
    });
    visual.run_until_parked();

    // Zero graph swaps during continuous pointer moves!
    assert_eq!(
        publications.load(Ordering::Acquire),
        pubs_before_drag,
        "continuous EQ node drag must publish 0 replacement graphs"
    );
    let dragged_pos = graph
        .read_with(&visual, |g, _| g.node_position(node_id))
        .expect("dragged node pos");
    assert!(
        (dragged_pos[0] - initial_pos[0]).abs() > 0.1
            && (dragged_pos[1] - initial_pos[1]).abs() > 0.1,
        "visual EQ node must track dragged position during zero-swap live preview"
    );

    // Arm the delayed-ACK gate on Commit, then release pointer!
    gate_next_commit.store(true, Ordering::Release);
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    {
        let (lock, cv) = &*commit_entered;
        let mut entered = lock.lock().unwrap();
        while !*entered {
            entered = cv.wait(entered).unwrap();
        }
    }

    // Complete 3 full repaints while Commit ACK is deliberately delayed:
    // the node MUST stay frozen at the released position with ZERO flicker back to initial_pos!
    for _ in 0..3 {
        editor.update(cx, |_, cx| cx.notify());
        visual.run_until_parked();
        let held_pos = graph
            .read_with(&visual, |g, _| g.node_position(node_id))
            .expect("held node pos during delayed Commit ACK");
        assert!(
            (held_pos[0] - dragged_pos[0]).abs() < 1e-3
                && (held_pos[1] - dragged_pos[1]).abs() < 1e-3,
            "delayed Commit ACK must not flicker back to old canonical position (initial={initial_pos:?}, dragged={dragged_pos:?}, held={held_pos:?})"
        );
    }

    // Release Commit gate so canonical commit + GestureAck install in one receive.
    {
        let (lock, cv) = &*commit_gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) != before
    });
    visual.run_until_parked();

    // Exactly 1 graph published for the entire drag + release!
    assert_eq!(
        publications.load(Ordering::Acquire),
        pubs_before_drag + 1,
        "drag + release must publish exactly 1 replacement graph"
    );
    let committed_pos = graph
        .read_with(&visual, |g, _| g.node_position(node_id))
        .expect("committed node pos");
    assert!(
        (committed_pos[0] - dragged_pos[0]).abs() < 1e-2
            && (committed_pos[1] - dragged_pos[1]).abs() < 1e-2,
        "committed visual position must match released preview smoothly"
    );
    editor.read_with(cx, |view, _| {
        assert!(view.device_panel.pending_values.is_empty());
    });

    // Single Undo restores original canonical state.
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, |view| {
        settled(view) && read(view, device) == before
    });
}

#[gpui::test]
fn solo_keeps_new_eq_node_under_the_held_pointer(cx: &mut TestAppContext) {
    let (handle, editor, _environment, device) = held_node_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let graph = graph(&editor, cx, device);
    let before = editor.read_with(cx, |view, _| read(view, device));
    let soloed = |view: &EditorView| view.state.as_ref().unwrap().project.tracks()[0].soloed();
    let start = plot(&mut visual, device, 0.8, 0.8);
    let middle = plot(&mut visual, device, 0.72, 0.75);
    let end = plot(&mut visual, device, 0.64, 0.3);
    eq_double_click_down(&mut visual, start);
    visual.simulate_mouse_move(middle, Some(MouseButton::Left), Modifiers::default());
    visual.run_until_parked();
    assert!(graph.read_with(cx, |graph, _| graph.is_dragging()));
    visual.simulate_keystrokes("s");
    pump_until(&editor, cx, |view| soloed(view) || settled(view));
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(soloed(view), "solo must apply before mouse up");
        assert_eq!(read(view, device), before, "creation is still a preview");
        assert!(view.device_panel.gesture.snapshot().is_some());
    });
    assert!(graph.read_with(cx, |graph, _| graph.is_dragging()));
    visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump_until(&editor, cx, settled);
    visual.run_until_parked();
    let after = editor.read_with(cx, |view, _| read(view, device));
    assert_eq!(after.nodes.len(), before.nodes.len() + 1);
    let id = after.nodes.last().unwrap().id.value();
    let position = graph.read_with(cx, |graph, _| graph.node_position(id).unwrap());
    assert!((position[0] - 0.64).abs() < 0.001 && (position[1] - 0.3).abs() < 0.001);
    editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
    pump_until(&editor, cx, settled);
    editor.read_with(cx, |view, _| {
        assert_eq!(read(view, device), before);
        assert!(soloed(view));
    });
}
