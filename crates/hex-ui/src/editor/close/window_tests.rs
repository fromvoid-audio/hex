// Run with --features ui-test-support. These exercise the actual asynchronous
// prompt completion and window lifecycle without opening a user's project.

use super::*;
use gpui::{
    AnyWindowHandle, AppContext, Empty, Entity, MouseButton, MouseDownEvent, MouseUpEvent,
    TestAppContext, VisualTestContext, point,
};
use hex_session::service::{Event, Request, Service, ViewState};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn settle_close(cx: &mut TestAppContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        cx.run_until_parked();
        let mut pending = false;
        for handle in cx.windows() {
            let _ = cx.update_window(handle, |_, window, cx| {
                if let Some(editor) = super::super::window_editor_entity(window, cx) {
                    editor.update(cx, |view, cx| {
                        if matches!(
                            view.persistence.automation_close_preflight.state,
                            PreflightState::Draining { .. }
                                | PreflightState::Waiting { .. }
                                | PreflightState::Saving { .. }
                                | PreflightState::Ready { .. }
                                | PreflightState::Dispatching { .. }
                        ) {
                            pending = true;
                            view.tick(cx);
                        }
                    });
                }
            });
        }
        if !pending {
            break;
        }
        assert!(Instant::now() < deadline, "close preflight did not settle");
        std::thread::yield_now();
    }
    cx.run_until_parked();
}

fn next_service_event(service: &Service) -> Event {
    let start = Instant::now();
    loop {
        match service.try_event() {
            Ok(event) => return event,
            Err(std::sync::mpsc::TryRecvError::Empty)
                if start.elapsed() < crate::test_wait::HANG_GUARD =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("project worker event unavailable: {error}"),
        }
    }
}

fn next_editor_service_event(editor: &Entity<EditorView>, cx: &mut TestAppContext) -> Event {
    let start = Instant::now();
    loop {
        match editor.read_with(cx, |view, _| view.service.try_event()) {
            Ok(event) => return event,
            Err(std::sync::mpsc::TryRecvError::Empty)
                if start.elapsed() < crate::test_wait::HANG_GUARD =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("project worker event unavailable: {error}"),
        }
    }
}

fn dirty_replaced_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<EditorView>) {
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("disposable service");
            let _ = next_service_event(&service);
            service
                .submit(Request::Edit(hex_project::Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: "close fixture".into(),
                    },
                )))
                .unwrap();
            let dirty = next_service_event(&service);
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("test offline output".into()))
            });
            super::super::install_close_guard(window, cx, editor.downgrade());
            editor.update(cx, |view, cx| {
                view.receive(dirty);
                cx.notify();
            });
            editor
        })
        .expect("bootstrap window");
    while editor.read_with(cx, |view, _| view.worker_requests_pending > 0) {
        let event = next_editor_service_event(&editor, cx);
        editor.update(cx, |view, cx| {
            view.receive(event);
            cx.notify();
        });
    }
    (handle, editor)
}

#[gpui::test]
fn unresolved_retiring_editor_cancels_quit_and_keeps_session_open(cx: &mut TestAppContext) {
    use hex_session::service::{DeviceAutomationTakeProgress, RetiringEditorCloseBlocker};
    let (handle, editor) = dirty_replaced_window(cx);
    let request = cx
        .update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.request_quit(window, cx);
                assert!(view.tick_automation_close(cx));
                let PreflightState::Waiting {
                    request,
                    quit: true,
                    ..
                } = view.persistence.automation_close_preflight.state
                else {
                    panic!("quit did not query the Session");
                };
                request
            })
        })
        .unwrap();
    let mut event = next_editor_service_event(&editor, cx);
    let completion = event.device_automation_take_complete.as_mut().unwrap();
    assert_eq!(completion.request_id, request);
    completion.progress =
        DeviceAutomationTakeProgress::CloseRetiringEditor(RetiringEditorCloseBlocker::Unresolved);
    editor.update(cx, |view, cx| {
        view.receive(event);
        view.tick_automation_close(cx);
    });
    settle_close(cx);
    assert_eq!(cx.windows().len(), 1);
    assert!(!cx.has_pending_prompt());
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.automation_close_preflight.frozen());
        assert_eq!(
            view.error.as_deref(),
            Some("original vst3 editor changes need recovery · close cancelled")
        );
        view.service
            .submit(Request::QueryDeviceAutomationCloseSafety { request_id: 1003 })
            .unwrap();
    });
    let response = next_editor_service_event(&editor, cx);
    assert_eq!(
        response.device_automation_take_complete.unwrap().request_id,
        1003
    );
}

#[gpui::test]
fn invalidated_vst3_admission_keeps_the_window_open_after_discard(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_quit(window, cx));
    })
    .unwrap();
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    let attempt = editor.read_with(cx, |view, _| {
        let owner = view
            .persistence
            .automation_close_preflight
            .vst3
            .as_ref()
            .unwrap();
        owner.invalidate();
        Arc::downgrade(owner)
    });
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(attempt.upgrade().is_none());
    assert_eq!(cx.windows().len(), 1);
    assert!(editor.read_with(cx, |view, _| {
        view.error.as_deref() == Some("vst3 editor or project changed · close cancelled")
    }));
}

#[gpui::test]
fn automation_close_freezes_admission_until_prompt_cancellation(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            view.request_quit(window, cx);
            assert!(view.persistence.automation_close_preflight.frozen());
            let track = view.state.as_ref().unwrap().project.tracks()[0].id();
            let target = hex_session::device_gesture::GestureTarget::TrackGain { track };
            assert!(
                view.begin_device_gesture(target, hex_lattice_contract::ParameterValue::Float(0.5))
                    .is_err()
            );
            assert!(
                view.begin_native_automation_touch(
                    target,
                    hex_lattice_contract::ParameterValue::Float(0.5)
                )
                .is_err()
            );
        });
    })
    .unwrap();
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    let attempt = editor.read_with(cx, |view, _| {
        assert!(view.persistence.automation_close_preflight.frozen());
        Arc::downgrade(
            view.persistence
                .automation_close_preflight
                .vst3
                .as_ref()
                .unwrap(),
        )
    });
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.automation_close_preflight.frozen())
    });
    assert!(attempt.upgrade().is_none());
    assert_eq!(cx.windows().len(), 1);
    editor.update(cx, |view, cx| {
        let revision = view.state.as_ref().unwrap().revision;
        view.persistence.automation_close_preflight.state = PreflightState::Waiting {
            request: 1000,
            quit: false,
            generation: view.project_generation,
            revision,
            deadline: Instant::now(),
        };
        assert!(view.tick_automation_close(cx));
        assert!(!view.persistence.automation_close_preflight.frozen());
        view.persistence.automation_close_preflight.observe(
            1000,
            CloseSafety::Safe {
                admitted_edits: false,
            },
            view.project_generation,
            revision,
        );
        assert!(
            !view.persistence.automation_close_preflight.frozen(),
            "late safe response stays retired"
        );
        view.persistence.automation_close_preflight.state = PreflightState::Waiting {
            request: 1001,
            quit: false,
            generation: view.project_generation,
            revision,
            deadline: Instant::now() + Duration::from_secs(1),
        };
        view.persistence.automation_close_preflight.observe(
            1001,
            CloseSafety::AutomationBlocked,
            view.project_generation,
            revision,
        );
        view.tick_automation_close(cx);
    });
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.automation_close_preflight.frozen())
    });
    assert_eq!(cx.windows().len(), 1);
}

fn click_custom_close(visual: &mut VisualTestContext) {
    let bounds = visual
        .debug_bounds("window-control-close")
        .expect("custom close hitbox");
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
}

#[gpui::test]
fn custom_close_button_removes_a_clean_editor_window(cx: &mut TestAppContext) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let (handle, editor) = dirty_replaced_window(cx);
    mark_clean(&editor, cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click_custom_close(&mut visual);
    visual.run_until_parked();
    settle_close(cx);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn custom_close_button_keeps_cancelled_dirty_window_and_discards_on_second_close(
    cx: &mut TestAppContext,
) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let (handle, _) = dirty_replaced_window(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click_custom_close(&mut visual);
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    click_custom_close(&mut visual);
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    settle_close(cx);
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 1);

    visual.run_until_parked();
    click_custom_close(&mut visual);
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn cancel_then_discard_closes_replaced_bootstrap_window(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            assert!(!view.request_window_close(window, cx));
        });
    })
    .expect("dirty window");
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    settle_close(cx);
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert_eq!(cx.windows().len(), 1);
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.close_prompt_open);
        assert!(view.state.as_ref().is_some_and(|state| state.unsaved));
        assert_eq!(view.worker_requests_pending, 0);
    });
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            assert!(!view.request_window_close(window, cx));
            // A second close while the sheet is open must not create a second prompt.
            assert!(!view.request_window_close(window, cx));
        });
    })
    .expect("cancel preserved window");
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(cx.windows().is_empty());
    assert!(cx.update_window(handle, |_, _, _| ()).is_err());
}

#[gpui::test]
fn quit_cancel_then_discard_removes_confirmed_window(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_quit(window, cx));
    })
    .expect("dirty window");
    settle_close(cx);
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert_eq!(cx.windows().len(), 1);
    assert!(!editor.read_with(cx, |view, _| view.persistence.close_prompt_open));
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_quit(window, cx));
    })
    .expect("cancel preserved window");
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn clean_base_device_draft_is_committed_before_cancel_and_discard_prompt(cx: &mut TestAppContext) {
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let service = Service::new(48_000, 32, 8_000_000).expect("disposable service");
    let _ = next_service_event(&service);
    service
        .submit(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "device draft".into(),
            },
        )))
        .expect("add track");
    let track = next_service_event(&service).state.project.tracks()[0].id();
    let type_id = hex_session::device_gesture::DeviceTypeId::new("hex.utility").expect("type id");
    service
        .submit(Request::AddNativeDevice {
            track,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(type_id),
            before: None,
        })
        .expect("add utility");
    let device_event = next_service_event(&service);
    let device = device_event.state.project.tracks()[0].devices()[0].id();
    let path_guard = crate::test_temp::TestTempFile::new("hex-clean-device-draft", "hex");
    let path = path_guard.path().to_path_buf();
    service
        .submit(Request::SaveNew(path.clone()))
        .expect("save clean base");
    let device_event = next_service_event(&service);
    assert!(!device_event.state.unsaved);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("test offline output".into()))
            });
            super::super::install_close_guard(window, cx, editor.downgrade());
            editor.update(cx, |view, cx| {
                let state = &device_event.state;
                view.state = Some(Arc::new(ViewState {
                    canonical_audio_source: None,
                    comparison_audio: None,
                    project: Arc::clone(&state.project),
                    waveforms: state.waveforms.clone(),
                    source_overviews: state.source_overviews.clone(),
                    audio_clip_waveforms: state.audio_clip_waveforms.clone(),
                    midi_preview: Arc::clone(&state.midi_preview),
                    gain_preview: Ok(Arc::new(hex_engine::GainAutomationPreview::default())),
                    timeline_frames: state.timeline_frames,
                    can_undo: false,
                    can_redo: false,
                    revision: state.revision,
                    unsaved: false,
                    document_path: None,
                }));
                view.begin_device_gesture(
                    hex_session::device_gesture::GestureTarget::DeviceParameter {
                        device,
                        parameter: hex_session::device_gesture::ParameterId::new(1)
                            .expect("gain parameter"),
                    },
                    hex_session::device_gesture::ParameterValue::Float(1.0),
                )
                .expect("begin clean-base gesture");
                view.change_device_gesture(hex_session::device_gesture::ParameterValue::Float(2.0))
                    .expect("draft parameter change");
                cx.notify();
            });
            editor
        })
        .expect("device editor window");
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            assert!(!view.request_window_close(window, cx));
        });
    })
    .expect("close with draft");
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    settle_close(cx);
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert_eq!(cx.windows().len(), 1);
    editor.read_with(cx, |view, _| {
        assert!(view.state.as_ref().is_some_and(|state| state.unsaved));
        assert!(
            view.device_panel.gesture.snapshot().is_none(),
            "close finalized the draft"
        );
        view.service.submit(Request::Undo).unwrap();
    });
    let undone = next_editor_service_event(&editor, cx);
    assert!(undone.error.is_none());
    assert_eq!(undone.state.project, device_event.state.project);
    editor.update(cx, |view, _| {
        view.receive(undone);
        view.service.submit(Request::Redo).unwrap();
    });
    let redone = next_editor_service_event(&editor, cx);
    assert!(redone.error.is_none());
    editor.update(cx, |view, _| {
        view.receive(redone);
    });
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            assert!(!view.request_window_close(window, cx));
        });
    })
    .expect("second close");
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn failed_gesture_compile_refuses_deferred_save_and_export(cx: &mut TestAppContext) {
    let service = Service::new(48_000, 64, 8_000_000).expect("disposable service");
    let _ = next_service_event(&service);
    service
        .submit(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "compile-limited chain".into(),
            },
        )))
        .expect("add track");
    let mut state = next_service_event(&service).state;
    let track = state.project.tracks()[0].id();
    let type_id = hex_session::device_gesture::DeviceTypeId::new("hex.utility").expect("type id");
    let mut devices = Vec::new();
    for _ in 0..24 {
        service
            .submit(Request::AddNativeDevice {
                track,
                class: hex_engine::NativeDeviceClass::Effect,
                type_id: Box::new(type_id),
                before: None,
            })
            .expect("add utility");
        let event = next_service_event(&service);
        devices.push(
            event.state.project.tracks()[0]
                .devices()
                .last()
                .unwrap()
                .id(),
        );
        state = event.state;
    }
    let gain = hex_session::device_gesture::ParameterId::new(1).expect("gain parameter");
    let invalid_value = hex_session::device_gesture::ParameterValue::Float(56.234_13);
    let mut rejected_device = None;
    for device in devices {
        service
            .submit(Request::SetDeviceParameter {
                device,
                parameter: gain,
                value: invalid_value,
            })
            .expect("probe device capacity");
        let event = next_service_event(&service);
        if event.error.is_some() {
            rejected_device = Some(device);
            state = event.state;
            break;
        }
        state = event.state;
    }
    let device = rejected_device.expect("dense chain rejects one candidate");
    let save_guard = crate::test_temp::TestTempFile::new("hex-refused-gesture", "hex");
    let export_guard = crate::test_temp::TestTempFile::new("hex-refused-gesture", "wav");
    let save_path = save_guard.path().to_path_buf();
    let export_path = export_guard.path().to_path_buf();

    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("test offline output".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(Arc::clone(&state));
                view.begin_device_gesture(
                    hex_session::device_gesture::GestureTarget::DeviceParameter {
                        device,
                        parameter: gain,
                    },
                    hex_session::device_gesture::ParameterValue::Float(1.0),
                )
                .expect("begin parameter gesture");
                cx.notify();
            });
            editor
        })
        .expect("device editor window");

    editor.read_with(cx, |view, _| assert_eq!(view.worker_requests_pending, 1));
    let begin = next_editor_service_event(&editor, cx);
    let begin_ack = begin.gesture_ack.expect("begin acknowledgement");
    assert!(begin_ack.accepted);
    editor.update(cx, |view, _| {
        assert!(view.acknowledge_device_gesture(&begin_ack))
    });

    editor.update(cx, |view, _| {
        let pending_before = view.worker_requests_pending;
        view.change_device_gesture(invalid_value)
            .expect("stage invalid final value");
        assert_eq!(view.worker_requests_pending, pending_before + 1);
    });
    let preview = next_editor_service_event(&editor, cx);
    let preview_ack = preview.gesture_ack.expect("preview acknowledgement");
    assert!(!preview_ack.accepted);
    editor.update(cx, |view, _| {
        assert!(view.acknowledge_device_gesture(&preview_ack))
    });

    let export_control = hex_session::service::ExportControl::default();
    editor.update(cx, |view, _| {
        let pending_before = view.worker_requests_pending;
        assert!(view.enqueue_device_barrier(Request::SaveNew(save_path.clone())));
        let owner = hex_session::service::preset::Owner {
            project_generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
            device,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id,
        };
        assert!(view.enqueue_device_barrier(Request::SaveDevicePreset {
            owner,
            path: save_path.with_extension("hex-device-preset.json"),
        }));
        assert!(view.enqueue_device_barrier(Request::LoadDevicePreset {
            owner,
            path: save_path.with_extension("hex-device-preset.json"),
        }));
        assert!(view.enqueue_device_barrier(Request::ExportRange {
            path: export_path.clone(),
            start: 0,
            frames: Some(256),
            signal: hex_session::service::ExportSignal::Main,
            control: export_control.clone(),
            format: hex_session::service::ExportFormat::Pcm16,
            publication: hex_session::service::ExportPublication::CreateNew,
            options: hex_session::service::ExportOptions::default(),
        }));
        view.persistence.export_control = Some(export_control.clone());
        view.persistence.export_window = Some(handle);
        view.persistence.saving_project = true;
        view.persistence.export_pending = true;
        assert_eq!(view.worker_requests_pending, pending_before + 1);
    });
    let commit = next_editor_service_event(&editor, cx);
    let commit_ack = commit.gesture_ack.expect("commit acknowledgement");
    assert!(!commit_ack.accepted);
    editor.update(cx, |view, _| {
        assert!(view.acknowledge_device_gesture(&commit_ack));
        assert!(!view.persistence.saving_project);
        assert!(!view.persistence.export_pending);
        assert!(view.persistence.export_control.is_none());
        assert!(view.persistence.export_window.is_none());
        assert!(view.device_panel.gesture_barriers.is_empty());
        assert!(view.pending_requests.is_empty());
        assert!(view.error.is_some());
    });

    assert!(export_control.is_cancelled());
    assert!(
        !save_path.exists(),
        "failed gesture must not save old value"
    );
    assert!(
        !export_path.exists(),
        "failed gesture must not export old value"
    );
    assert!(matches!(
        editor.read_with(cx, |view, _| view.service.try_export_event()),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    cx.update_window(handle, |_, window, _| window.remove_window())
        .expect("remove test window");
}

fn mark_clean(editor: &Entity<EditorView>, cx: &mut TestAppContext) {
    let path_guard = crate::test_temp::TestTempFile::new("hex-close-clean", "hex");
    let path = path_guard.path().to_path_buf();
    editor.update(cx, |view, _| {
        view.service.submit(Request::SaveNew(path.clone())).unwrap()
    });
    let event = next_editor_service_event(editor, cx);
    assert!(event.error.is_none(), "{:?}", event.error);
    editor.update(cx, |view, _| {
        view.receive(event);
    });
}

#[gpui::test]
fn os_quit_with_unsaved_work_waits_on_the_prompt(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let (_, editor) = dirty_replaced_window(cx);
    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    assert!(cx.quit_request_pending());
    assert!(cx.quit_replies().is_empty(), "no answer before the prompt");
    settle_close(cx);
    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert_eq!(cx.quit_replies(), [false]);
    assert_eq!(cx.windows().len(), 1);
    assert!(!editor.read_with(cx, |view, _| view.persistence.close_prompt_open));

    assert!(cx.simulate_should_quit());
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert_eq!(cx.quit_replies(), [false, true]);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn os_quit_of_a_clean_project_terminates_at_once(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let (_, editor) = dirty_replaced_window(cx);
    mark_clean(&editor, cx);
    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.quit_replies(), [true]);
    // The project workers were joined before terminate was answered.
    assert!(editor.read_with(cx, |view, _| matches!(
        view.service.submit(Request::Undo),
        Err(hex_session::service::SubmitError::Closed(_))
    )));
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn os_quit_with_unsaved_work_prompts_through_editor_window_root(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = Service::new(48_000, 32, 8_000_000).expect("disposable service");
            let _ = next_service_event(&service);
            service
                .submit(Request::Edit(hex_project::Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: "wrapped close fixture".into(),
                    },
                )))
                .unwrap();
            let dirty = next_service_event(&service);
            let editor = cx
                .new(|cx| EditorView::new(window, cx, service, Err("test offline output".into())));
            super::super::install_close_guard(window, cx, editor.downgrade());
            let _ = window.replace_root(cx, |_, cx| {
                super::super::playback_subviews::EditorWindowRoot::new(editor.clone(), cx)
            });
            editor.update(cx, |view, cx| {
                view.receive(dirty);
                cx.notify();
            });
            editor
        })
        .expect("wrapped root window");

    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(
        cx.has_pending_prompt(),
        "OS quit on production EditorWindowRoot must open unsaved-work prompt"
    );
    assert!(cx.quit_request_pending());
    assert!(cx.quit_replies().is_empty(), "no answer before the prompt");

    cx.simulate_prompt_answer("cancel");
    settle_close(cx);
    assert_eq!(cx.quit_replies(), [false]);
    assert_eq!(cx.windows().len(), 1);
    assert!(!editor.read_with(cx, |view, _| view.persistence.close_prompt_open));

    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert_eq!(cx.quit_replies(), [false, true]);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn menu_quit_prompts_once_and_answers_its_own_terminate_request(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let (handle, editor) = dirty_replaced_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_quit(window, cx));
    })
    .expect("dirty window");
    settle_close(cx);
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(cx.windows().is_empty());
    // On macOS that confirmed cx.quit() re-enters as a termination request.
    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(
        !cx.has_pending_prompt(),
        "confirmed quit must not prompt again"
    );
    assert_eq!(cx.quit_replies(), [true]);
}

#[gpui::test]
fn close_and_quit_when_worker_stopped_before_load_close_immediately(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let bootstrap = cx.add_window(|_, _| Empty);
    let handle = *bootstrap;
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let mut service = Service::new(48_000, 32, 8_000_000).expect("disposable service");
            let _ = next_service_event(&service);
            let _ = service.shutdown(Duration::from_secs(1));
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("test offline output".into()))
            });
            super::super::install_close_guard(window, cx, editor.downgrade());
            editor
        })
        .expect("bootstrap window");

    // Tick once so the disconnected channel is observed while state is still None.
    editor.update(cx, |view, cx| {
        assert!(view.state.is_none());
        assert!(view.tick(cx));
        assert!(view.persistence.service_disconnected);
    });

    assert!(cx.simulate_should_quit());
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.quit_replies(), [true]);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn close_and_quit_after_worker_disconnect_prompt_directly_and_close(cx: &mut TestAppContext) {
    cx.update(install_quit_gate);
    let (handle, editor) = dirty_replaced_window(cx);
    editor.update(cx, |view, _| {
        let _ = view.service.shutdown(Duration::from_secs(1));
    });

    // Discover disconnect lazily via SubmitError::Closed during close preflight.
    assert!(cx.simulate_should_quit());
    settle_close(cx);
    assert!(cx.has_pending_prompt());
    assert!(cx.quit_request_pending());
    cx.simulate_prompt_answer("cancel");
    cx.run_until_parked();
    assert_eq!(cx.quit_replies(), [false]);
    assert_eq!(cx.windows().len(), 1);
    assert!(editor.read_with(cx, |view, _| {
        view.persistence.service_disconnected && !view.persistence.close_prompt_open
    }));

    // Second quit goes directly to the disconnected prompt and closes cleanly on "close".
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_quit(window, cx));
    })
    .expect("disconnected window");
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("close");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn service_disconnect_clears_in_flight_editor_state_once(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    let export_control = hex_session::service::ExportControl::default();
    let export_check = export_control.clone();

    editor.update(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.worker_requests_pending = 3;
        view.persistence.export_pending = true;
        view.persistence.export_control = Some(export_control);
        view.persistence.saving_project = true;
        view.persistence.opening_project = true;
        view.persistence.open_progress = Some(hex_session::service::ProjectOpenProgress {
            active: true,
            stage: hex_session::service::ProjectOpenStage::VerifyingMedia,
            completed_files: 1,
            total_files: 4,
            file_percent: 50,
            cancellation_requested: false,
        });
        view.queue_new_project(hex_session::DocumentAudioMode::Resident);
        view.device_panel
            .gesture
            .begin(
                view.project_generation,
                hex_session::device_gesture::GestureTarget::TrackGain { track },
                hex_lattice_contract::ParameterValue::Float(1.0),
            )
            .unwrap();
        let _ = view.service.shutdown(Duration::from_secs(1));
    });

    editor.update(cx, |view, cx| {
        assert!(view.handle_service_disconnected(cx));
        assert!(view.persistence.service_disconnected);
        assert_eq!(view.worker_requests_pending, 0);
        assert!(!view.persistence.export_pending);
        assert!(view.persistence.export_control.is_none());
        assert!(export_check.is_cancelled());
        assert!(!view.persistence.saving_project);
        assert!(!view.persistence.opening_project);
        assert!(view.persistence.open_progress.is_none());
        assert!(!view.persistence.project_open.busy());
        assert!(view.device_panel.gesture.snapshot().is_none());
        // One-shot: subsequent disconnect ticks are a no-op.
        assert!(!view.handle_service_disconnected(cx));
    });

    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
}

#[gpui::test]
fn missing_media_overlay_isolates_space_key_and_claims_focus(cx: &mut TestAppContext) {
    let (handle, editor) = dirty_replaced_window(cx);
    let space_event = gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("space").unwrap(),
        is_held: false,
    };

    // H19: missing-media-overlay blocks Space and claims focus on render.
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            let focus = cx.focus_handle();
            view.settings.missing_media = Some(super::super::missing_media::Panel::test_panel(
                view.project_generation,
                focus.clone(),
            ));
            assert!(
                !view.handle_space_key_down(&space_event, window, cx),
                "Space must not fire behind missing-media-overlay"
            );
            let _ = view.missing_media_overlay(window, cx);
            assert!(
                focus.is_focused(window),
                "missing-media-overlay must focus its tracked focus handle"
            );
            view.settings.missing_media = None;
        });
    })
    .unwrap();

    cx.update_window(handle, |_, window, _| window.remove_window())
        .unwrap();
}

#[gpui::test]
fn escape_and_window_close_cancel_in_flight_project_open(cx: &mut TestAppContext) {
    use hex_session::service::{ProjectOpenStage, Request};
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    let dir = crate::test_temp::TestTempDir::new("close-open-cancel");
    let wav_path = dir.path().join("stem.wav");
    crate::test_temp::write_silent_pcm16_wav(&wav_path, 2048);
    let project_path = dir.path().join("fixture.hex");
    {
        let mut author = Service::new(48_000, 16, 4_000_000).expect("author service");
        let _ = next_service_event(&author);
        author
            .submit(Request::Import(wav_path))
            .expect("import stem");
        let imported = next_service_event(&author);
        assert!(imported.error.is_none());
        author
            .submit(Request::SaveNew(project_path.clone()))
            .expect("save fixture");
        let saved = next_service_event(&author);
        assert!(saved.save_complete && saved.error.is_none());
        let _ = author.shutdown(Duration::from_secs(2));
    }

    let (handle, editor) = dirty_replaced_window(cx);
    let main_thread = std::thread::current().id();
    let arm_pause = Arc::new(AtomicBool::new(false));
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));

    editor.update(cx, |view, _| {
        let original_wake = view.diagnostics.poll_cadence.wake_callback();
        let arm_cb = Arc::clone(&arm_pause);
        let entered_cb = Arc::clone(&entered);
        let release_cb = Arc::clone(&release);
        view.service.set_wake_callback(Some(Arc::new(move || {
            original_wake();
            if std::thread::current().id() != main_thread && arm_cb.swap(false, Ordering::AcqRel) {
                {
                    let (lock, cvar) = &*entered_cb;
                    *lock.lock().expect("entered lock") = true;
                    cvar.notify_all();
                }
                let (lock, cvar) = &*release_cb;
                let guard = lock.lock().expect("release lock");
                let _ = cvar
                    .wait_timeout_while(guard, Duration::from_secs(2), |released| !*released)
                    .expect("release wait");
            }
        })));
    });

    // 1. Live progress polling + Escape-style cancellation clears open state cleanly.
    arm_pause.store(true, Ordering::Release);
    editor.update(cx, |view, _| {
        assert!(view.begin_open_request(Request::Open(project_path.clone())));
        assert!(view.persistence.opening_project);
    });
    {
        let (lock, cvar) = &*entered;
        let guard = lock.lock().expect("entered wait lock");
        let (guard, _) = cvar
            .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
            .expect("entered wait");
        assert!(*guard, "worker never started first open");
    }
    editor.update(cx, |view, _| {
        assert!(view.poll_project_open_progress());
        assert_eq!(
            view.persistence.open_progress.map(|p| p.stage),
            Some(ProjectOpenStage::Reading)
        );
        assert_eq!(
            view.status,
            "opening project · reading file · esc to cancel"
        );
        assert!(view.cancel_project_open());
        assert_eq!(view.status, "cancelling project open");
    });
    {
        let (lock, cvar) = &*release;
        *lock.lock().expect("release lock") = true;
        cvar.notify_all();
    }
    let cancelled = next_editor_service_event(&editor, cx);
    editor.update(cx, |view, _| {
        view.receive(cancelled);
        assert!(!view.persistence.opening_project);
        assert!(view.persistence.open_progress.is_none());
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(view.status, "project open cancelled");
    });

    // 2. Window close during an in-flight open cancels the open and completes close
    //    preflight cleanly instead of timing out after 5 seconds.
    *entered.0.lock().expect("reset entered") = false;
    *release.0.lock().expect("reset release") = false;
    arm_pause.store(true, Ordering::Release);
    editor.update(cx, |view, _| {
        assert!(view.begin_open_request(Request::Open(project_path)));
    });
    {
        let (lock, cvar) = &*entered;
        let guard = lock.lock().expect("entered wait lock");
        let (guard, _) = cvar
            .wait_timeout_while(guard, Duration::from_secs(2), |ready| !*ready)
            .expect("entered wait");
        assert!(*guard, "worker never started second open");
    }
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            view.request_window_close(window, cx);
            assert!(
                view.service.project_open_progress().cancellation_requested,
                "window close must request open cancellation immediately"
            );
        });
    })
    .unwrap();
    {
        let (lock, cvar) = &*release;
        *lock.lock().expect("release lock") = true;
        cvar.notify_all();
    }
    settle_close(cx);
    assert!(
        cx.has_pending_prompt(),
        "close preflight should reach unsaved-changes prompt without timing out"
    );
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.opening_project);
        assert_ne!(
            view.error.as_deref(),
            Some("close safety check timed out · close cancelled")
        );
    });
    cx.simulate_prompt_answer("discard");
    settle_close(cx);
    assert!(cx.windows().is_empty());
}

#[gpui::test]
fn save_on_quit_waits_for_a_successful_save_and_respects_picker_cancellation(
    cx: &mut TestAppContext,
) {
    cx.update(install_quit_gate);
    let (_handle, editor) = dirty_replaced_window(cx);
    let files = crate::test_temp::TestTempDir::new("hex-quit-save");
    for path in [
        None,
        Some(files.join("missing/project.hex")),
        Some(files.join("project.hex")),
    ] {
        assert!(cx.simulate_should_quit());
        settle_close(cx);
        cx.simulate_prompt_answer("save");
        let deadline = crate::test_wait::hang_deadline();
        while cx.pending_save_options().is_none() {
            cx.run_until_parked();
            assert!(Instant::now() < deadline, "no save picker");
        }
        assert!(cx.quit_request_pending());
        assert_eq!(cx.windows().len(), 1);
        cx.simulate_new_path_selection(|_| path);
        settle_close(cx);
        if cx.quit_replies().last() == Some(&false) {
            assert_eq!(cx.windows().len(), 1);
            assert!(editor.read_with(cx, |view, _| view.state.as_ref().unwrap().unsaved));
        }
    }
    assert_eq!(cx.quit_replies(), [false, false, true]);
    assert!(cx.windows().is_empty());
    assert_saved_tracks(&editor, cx, 1);
}

fn assert_saved_tracks(editor: &Entity<EditorView>, cx: &TestAppContext, count: usize) {
    let path = editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(!state.unsaved);
        state.document_path.clone().unwrap()
    });
    assert_eq!(hex_storage::load(path).unwrap().tracks().len(), count);
}

fn dirty_saved_window(
    cx: &mut TestAppContext,
) -> (
    AnyWindowHandle,
    Entity<EditorView>,
    crate::test_temp::TestTempDir,
) {
    let (handle, editor) = dirty_replaced_window(cx);
    let files = crate::test_temp::TestTempDir::new("hex-close-save");
    for request in [
        Request::SaveNew(files.join("project.hex")),
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "saved at close".into(),
            },
        )),
    ] {
        editor.update(cx, |view, _| view.service.submit(request).unwrap());
        let event = next_editor_service_event(&editor, cx);
        assert!(event.error.is_none(), "{:?}", event.error);
        editor.update(cx, |view, _| {
            view.receive(event);
        });
    }
    (handle, editor, files)
}

#[gpui::test]
fn save_on_window_close_writes_the_edit_without_another_prompt(cx: &mut TestAppContext) {
    let (handle, editor, _files) = dirty_saved_window(cx);
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_window_close(window, cx));
    })
    .unwrap();
    settle_close(cx);
    cx.simulate_prompt_answer("save");
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(cx.windows().is_empty());
    assert_saved_tracks(&editor, cx, 2);
}

#[gpui::test]
fn late_plugin_close_ack_cannot_discard_edits_or_prevent_save_on_retry(cx: &mut TestAppContext) {
    let (handle, editor, files) = dirty_saved_window(cx);
    let request = cx
        .update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                assert!(!view.request_window_close(window, cx));
                assert!(view.tick_automation_close(cx));
                let PreflightState::Waiting { request, .. } =
                    view.persistence.automation_close_preflight.state
                else {
                    panic!("expected plug-in close query");
                };
                request
            })
        })
        .unwrap();
    // Hold the real worker response until the close deadline has expired.
    let late = next_editor_service_event(&editor, cx);
    assert_eq!(
        late.device_automation_take_complete
            .as_ref()
            .unwrap()
            .request_id,
        request
    );
    editor.update(cx, |view, cx| {
        let PreflightState::Waiting { deadline, .. } =
            &mut view.persistence.automation_close_preflight.state
        else {
            panic!("close query should still be pending");
        };
        *deadline = Instant::now();
        // The worker response can be drained before the next timer tick.
        view.receive(late);
        assert!(view.tick_automation_close(cx));
        assert_eq!(
            view.error.as_deref(),
            Some("close safety check timed out · close cancelled")
        );
    });
    settle_close(cx);
    assert_eq!(cx.windows().len(), 1);
    assert!(!cx.has_pending_prompt());
    editor.read_with(cx, |view, _| {
        assert!(!view.persistence.automation_close_preflight.frozen());
        let state = view.state.as_ref().unwrap();
        assert!(state.unsaved);
        assert_eq!(state.project.tracks().len(), 2);
    });
    assert_eq!(
        hex_storage::load(files.join("project.hex"))
            .unwrap()
            .tracks()
            .len(),
        1
    );

    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| view.request_window_close(window, cx));
    })
    .unwrap();
    settle_close(cx);
    cx.simulate_prompt_answer("save");
    settle_close(cx);
    assert!(!cx.has_pending_prompt());
    assert!(cx.windows().is_empty());
    assert_saved_tracks(&editor, cx, 2);
}
