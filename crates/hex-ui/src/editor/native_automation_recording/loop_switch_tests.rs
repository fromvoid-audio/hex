use super::*;
use gpui::{TestAppContext, VisualTestContext};
use hex_devices::delay::{DRY_WET, FEEDBACK};
use hex_project::{Command, TrackCommand};
use std::time::Instant;

#[gpui::test]
fn touch_release_during_a_loop_switch_keeps_the_take(cx: &mut TestAppContext) {
    check_take(cx, false);
}

#[gpui::test]
fn latch_switches_controls_after_a_wrap_and_loop_toggle(cx: &mut TestAppContext) {
    check_take(cx, true);
}

fn check_take(cx: &mut TestAppContext, latch: bool) {
    cx.update(crate::editor::bind_editor_keys);
    let env = crate::editor::test_environment::Environment::new().unwrap();
    let mut fixture = crate::editor::worker_ui_fixture::open_with_setup(
        cx,
        false,
        true,
        Some(env.root().join("loop.hex-journal")),
        false,
        |edit| {
            edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID)
                        .unwrap(),
                },
            ));
            edit(
                TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 2048,
                    enabled: true,
                }
                .into(),
            );
        },
    );
    fixture
        .observe_recording_source
        .store(true, std::sync::atomic::Ordering::Release);
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |view, _| {
        if latch {
            view.recording.console_automation.latch_for_test();
        }
        view.toggle_play();
        view.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let deadline = crate::test_wait::hang_deadline();
    let backend = std::cell::RefCell::new(&mut fixture.backend);
    let render = || {
        backend
            .borrow_mut()
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
    };
    let tick = |cx: &mut TestAppContext| {
        render();
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(Instant::now() < deadline, "{}", view.status);
        });
        std::thread::yield_now();
    };
    while editor.read_with(cx, |view, _| view.current_pass_clock().is_none()) {
        tick(cx);
    }
    let gain = GestureTarget::DeviceParameter {
        device,
        parameter: DRY_WET,
    };
    let begin = editor.update(cx, |view, _| {
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
        view.begin_native_automation_touch(gain, ParameterValue::Float(0.2))
            .unwrap()
            .unwrap()
    });
    while editor.read_with(cx, |view, _| {
        view.recording
            .native_automation
            .touch
            .as_ref()
            .is_none_or(|t| t.delivered_sequence == 0 || t.in_flight.is_some())
            || view.worker_requests_pending != 0
            || !view.pending_requests.is_empty()
            || view
                .current_pass_clock()
                .is_none_or(|clock| clock.loop_pass == 0)
    }) {
        tick(cx);
    }
    editor.update(cx, |view, _| {
        assert!(!view.enqueue(Request::Edit(TrackCommand::ClearLoopRegion.into())));
        assert!(view.error.take().is_some());
        if latch {
            view.update_native_automation_touch(
                NumericEventPhase::Change,
                ParameterValue::Float(0.35),
            )
            .unwrap();
            view.tick_native_automation_recording();
        }
    });
    if latch {
        // A full tick also collects worker replies, so a fast worker could
        // finish this append before the loop switch below. Only submit it.
        render();
        editor.update(cx, |view, _| {
            view.tick_native_automation_recording();
            assert_eq!(view.worker_requests_pending, 1);
            let writing = view.recording.native_automation.touch.as_ref().unwrap();
            assert!(matches!(writing.in_flight, Some((_, Submission::Append))));
        });
    }
    let gate = fixture.publication_gate.lock().unwrap();
    VisualTestContext::from_window(fixture.handle, cx).simulate_keystrokes("secondary-l");
    editor.update(cx, |view, _| {
        assert!(view.pending_recording_loop_toggle(), "{:?}", view.error);
        view.update_native_automation_touch(NumericEventPhase::Commit, ParameterValue::Float(0.6))
            .unwrap();
    });
    for _ in 0..6 {
        tick(cx);
    }
    drop(gate);
    while editor.read_with(cx, |view, _| {
        view.pending_recording_loop_toggle() || view.audio_publication_pending()
    }) {
        tick(cx);
    }
    if latch {
        editor.update(cx, |view, _| {
            assert_eq!(
                view.begin_native_automation_touch(gain, ParameterValue::Float(0.7))
                    .unwrap(),
                Some(begin)
            );
            view.update_native_automation_touch(
                NumericEventPhase::Commit,
                ParameterValue::Float(0.7),
            )
            .unwrap();
            let next = GestureTarget::DeviceParameter {
                device,
                parameter: FEEDBACK,
            };
            view.begin_native_automation_touch(next, ParameterValue::Float(0.4))
                .unwrap()
                .unwrap();
            view.update_native_automation_touch(
                NumericEventPhase::Commit,
                ParameterValue::Float(0.4),
            )
            .unwrap();
        });
        while editor.read_with(cx, |view, _| {
            let rec = &view.recording.native_automation;
            rec.held.is_empty()
                || rec
                    .touch
                    .as_ref()
                    .is_none_or(|t| t.end_sent != Some(End::Release) || t.delivered_sequence == 0)
        }) {
            tick(cx);
        }
        editor.update(cx, |view, _| view.stop());
    }
    for undo in [false, true] {
        while editor.read_with(cx, |view, _| {
            view.recording.native_automation.has_deferred_or_busy()
                || view.worker_requests_pending != 0
                || !view.pending_requests.is_empty()
                || view.audio_publication_pending()
        }) {
            tick(cx);
        }
        editor.update(cx, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(!p.loop_region().unwrap().enabled());
            let delay = p.device(device).unwrap();
            let dry = delay.automation_target(automation_target(DRY_WET));
            if undo {
                assert!(dry.is_none());
            } else {
                let expected = if latch { 0.7 } else { 0.6 };
                let dry = dry.expect("the first knob was recorded");
                assert!(
                    dry.points
                        .iter()
                        .any(|pt| (pt.value.get() - expected).abs() < 1e-6),
                    "{:?}",
                    dry.points
                );
                if latch {
                    let fb = delay
                        .automation_target(automation_target(FEEDBACK))
                        .unwrap();
                    assert!(
                        fb.points
                            .iter()
                            .any(|pt| (pt.value.get() - 0.4 / 0.95).abs() < 1e-6)
                    );
                } else {
                    assert!(view.enqueue(Request::Undo));
                }
            }
        });
        if latch {
            break;
        }
    }
    fixture.finish(cx);
}
