use super::*;
use hex_devices::delay::{DRY_WET, FEEDBACK};
use std::time::{Duration, Instant};

#[gpui::test]
fn delay_latch_resumes_and_switches_parameters(cx: &mut gpui::TestAppContext) {
    check_delay_latch(cx, false);
}

#[gpui::test]
fn delay_latch_and_bypass_survive_stop(cx: &mut gpui::TestAppContext) {
    check_delay_latch(cx, true);
}

fn check_delay_latch(cx: &mut gpui::TestAppContext, with_bypass: bool) {
    let env = super::super::test_environment::Environment::new().unwrap();
    use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime};
    let mut fixture = super::super::worker_ui_fixture::open_with_setup(
        cx,
        false,
        true,
        Some(env.root().join("delay.hex-journal")),
        false,
        |edit| {
            let project = edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID)
                        .unwrap(),
                },
            ));
            edit(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomation {
                    device: project.main_devices()[0].id(),
                    parameter: DRY_WET,
                    points: [BeatTime::ZERO, BeatTime::ONE]
                        .into_iter()
                        .map(|beat| AutomationPoint {
                            beat,
                            value: AutomationValue::new(0.1).unwrap(),
                            outgoing: AutomationInterpolation::Linear,
                        })
                        .collect(),
                },
            ));
        },
    );
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |view, _| {
        view.recording.console_automation.latch_for_test();
        view.toggle_play();
        view.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let mut step: usize = 0;
    let mut first = None;
    let mut paused_at = None;
    let mut feedback_frame = None;
    let mut bypass_frame = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "step {step}: {:?}", view.error);
            if step == 0 {
                if !view.audio_status().unwrap().playing.load(Acquire) {
                    return false;
                }
                view.recording.mode.set_normal_record(true);
                view.recording.mode.set_automation_record(true);
            } else if step == 5 {
                if view.recording.native_automation.has_deferred_or_busy()
                    || view.worker_requests_pending > 0
                    || !view.pending_requests.is_empty()
                {
                    return false;
                }
                let project = &view.state.as_ref().unwrap().project;
                let beat = project
                    .tempo_map()
                    .frame_to_beat(feedback_frame.unwrap())
                    .unwrap();
                if let Some(frame) = bypass_frame {
                    let bypass = project
                        .device(device)
                        .unwrap()
                        .automation_target(DeviceAutomationTarget::HostBypass)
                        .expect("recorded bypass");
                    let click = project.tempo_map().frame_to_beat(frame).unwrap();
                    assert_eq!(bypass.value_at(click).unwrap().get(), 1.0);
                }
                let dry = project
                    .device(device)
                    .unwrap()
                    .automation_target(automation_target(DRY_WET))
                    .unwrap();
                assert!(
                    (dry.value_at(beat).unwrap().get() - 0.6).abs() < 1e-6,
                    "{:?}",
                    dry.points
                );
                assert_eq!(dry.value_at(BeatTime::ONE).unwrap().get(), 0.1);
                for (parameter, expected) in
                    [(DRY_WET, 0.6), (DRY_WET, 0.8), (FEEDBACK, 0.4 / 0.95)]
                {
                    let lane = project
                        .device(device)
                        .unwrap()
                        .automation_target(automation_target(parameter))
                        .expect("recorded lane");
                    assert!(
                        lane.points
                            .iter()
                            .any(|p| (p.value.get() - expected).abs() < 1e-6),
                        "missing {expected} in {:?}",
                        lane.points
                    );
                }
                return true;
            } else {
                let rec = &view.recording.native_automation;
                let Some(touch) = rec.touch.as_ref() else {
                    assert!(
                        rec.next.is_some(),
                        "latched input ended before switching at step {step}: {}",
                        view.status
                    );
                    return false;
                };
                if touch.end_sent != Some(End::Release) || touch.key() != first.unwrap() {
                    return false;
                }
                if step == 1 {
                    let clock = view.current_pass_clock().unwrap();
                    let start = *paused_at.get_or_insert(clock.content_frame);
                    if clock.content_frame < start + 512 {
                        return false;
                    }
                    let state = view.state.as_ref().unwrap();
                    let lane = crate::editor::device_automation::Entry::read(
                        &state.project,
                        view.project_generation,
                        crate::editor::device_panel::DevicePanelOwner::Main,
                        device,
                        automation_target(DRY_WET),
                    )
                    .unwrap();
                    let mut spans = Vec::new();
                    let tip = view.visit_native_automation_preview(
                        &lane,
                        state.revision,
                        &state.project,
                        |a, b| spans.push((a, b)),
                    );
                    assert_eq!(tip, Some((clock.content_frame, 0.2)));
                    assert!(
                        spans
                            .iter()
                            .any(|&(a, b)| a.0 <= start && b == tip.unwrap() && a.1 == b.1)
                    );
                    let binding = hex_lattice_contract::ForeignProcessorBinding {
                        root: view
                            .audio
                            .as_ref()
                            .unwrap()
                            .control
                            .output_identity()
                            .unwrap(),
                        graph: 1,
                        instance: 1,
                        epoch: 1,
                    };
                    view.map_plugin_knob(device, 7, Some(binding));
                    assert!(
                        !view.recording.native_automation.switching_latch(),
                        "mapping a VST3 knob must not flush the delay"
                    );
                }
                if step == 3 {
                    let frame = view.current_pass_clock().unwrap().content_frame;
                    if frame < *feedback_frame.get_or_insert(frame) + 512 {
                        return false;
                    }
                    assert_eq!(
                        view.audio
                            .as_ref()
                            .unwrap()
                            .control
                            .native_parameter_active_count(),
                        2
                    );
                    if with_bypass {
                        bypass_frame = Some(frame);
                        view.toggle_device_bypass(device);
                        assert!(view.recording.console_automation.has_latched());
                    }
                    let dry = GestureTarget::DeviceParameter {
                        device,
                        parameter: DRY_WET,
                    };
                    assert_eq!(
                        view.recording.native_automation.value(dry),
                        Some(ParameterValue::Float(0.6))
                    );
                }
                if step == 4 {
                    if with_bypass {
                        view.stop();
                    } else {
                        view.finish_automation_pass_before_stop();
                    }
                    step += 1;
                    return false;
                }
            }
            let (parameter, v) = [
                (DRY_WET, 0.2),
                (DRY_WET, 0.6),
                (FEEDBACK, 0.4),
                (DRY_WET, 0.8),
            ][step];
            let gesture = GestureTarget::DeviceParameter { device, parameter };
            let value = ParameterValue::Float(v);
            let key = view
                .begin_native_automation_touch(gesture, value)
                .unwrap()
                .unwrap();
            if step == 1 {
                assert_eq!(Some(key), first);
            }
            first = Some(key);
            assert!(view.recording.native_automation.owns(gesture, Some(key)));
            view.update_native_automation_touch(NumericEventPhase::Change, value)
                .unwrap();
            view.update_native_automation_touch(NumericEventPhase::Commit, value)
                .unwrap();
            assert_eq!(view.recording.native_automation.value(gesture), Some(value));
            step += 1;
            false
        });
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "timed out at step {step}");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn latch_across_device_edits(cx: &mut gpui::TestAppContext) {
    exercise_device_edits(cx, false);
}

#[gpui::test]
fn cancel_device_insert_during_latch_flush(cx: &mut gpui::TestAppContext) {
    exercise_device_edits(cx, true);
}

fn exercise_device_edits(cx: &mut gpui::TestAppContext, cancel: bool) {
    use hex_project::DeviceCommand;
    let env = super::super::test_environment::Environment::new().unwrap();
    let insert = || {
        Command::from(DeviceCommand::InsertMainDevice {
            before: None,
            state: hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID).unwrap(),
        })
    };
    let mut fixture = super::super::worker_ui_fixture::open_with_section_and_recovery(
        cx,
        vec![insert()],
        false,
        true,
        Some(env.root().join("devices.hex-journal")),
    );
    let editor = fixture.editor.clone();
    let original = editor.update(cx, |view, _| {
        view.recording.console_automation.latch_for_test();
        view.toggle_play();
        view.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let mut step: usize = 0;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        fixture
            .backend
            .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
            .unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "step {step}: {:?}", view.error);
            let audio = view.audio_status().unwrap();
            if !audio.playing.load(Acquire) {
                assert_eq!(step, 0, "playback stopped");
                return false;
            }
            let state = view.state.as_ref().unwrap();
            if audio
                .recording_source()
                .is_none_or(|s| s.context.editor_revision != state.revision)
            {
                return false;
            }
            if step == 0 {
                view.recording.mode.set_normal_record(true);
                view.recording.mode.set_automation_record(true);
            }
            assert!(view.automation_record_armed());
            let devices = state.project.main_devices();
            let device = devices.last().unwrap().id();
            if step == 2 && cancel {
                if view.recording.native_automation.busy()
                    || view.device_panel.pending_plugin_effect.is_some()
                {
                    return false;
                }
                assert_eq!(devices.len(), 1);
                assert!(
                    devices[0]
                        .automation_target(automation_target(DRY_WET))
                        .is_some()
                );
                return true;
            }
            if step.is_multiple_of(2) {
                if view.recording.native_automation.busy()
                    || devices.len() != if step == 2 { 2 } else { 1 }
                {
                    return false;
                }
                if step == 6 {
                    assert_eq!(device, original);
                    let lane = devices[0]
                        .automation_target(automation_target(DRY_WET))
                        .unwrap();
                    for value in [0.2, 0.8] {
                        assert!(
                            lane.points
                                .iter()
                                .any(|p| (p.value.get() - value).abs() < 1e-6)
                        );
                    }
                    return true;
                }
                let gesture = GestureTarget::DeviceParameter {
                    device,
                    parameter: DRY_WET,
                };
                let value = ParameterValue::Float([0.2, 0.5, 0.8][step / 2]);
                view.begin_native_automation_touch(gesture, value)
                    .unwrap()
                    .unwrap();
                view.update_native_automation_touch(NumericEventPhase::Commit, value)
                    .unwrap();
            } else {
                if !view
                    .recording
                    .native_automation
                    .touch
                    .as_ref()
                    .is_some_and(|t| t.end_sent == Some(End::Release))
                {
                    return false;
                }
                if view.recording.native_automation.next.is_some() {
                    return false;
                }
                if step == 1 && view.recording.native_automation.held.is_empty() {
                    let feedback = GestureTarget::DeviceParameter {
                        device,
                        parameter: FEEDBACK,
                    };
                    let value = ParameterValue::Float(0.35);
                    view.begin_native_automation_touch(feedback, value)
                        .unwrap()
                        .unwrap();
                    view.update_native_automation_touch(NumericEventPhase::Commit, value)
                        .unwrap();
                    return false;
                }
                if step == 5 {
                    view.finish_automation_pass_before_stop();
                } else {
                    let admitted = if step == 1 {
                        view.enqueue_catalog_device(Request::InsertEffectBusDevice {
                            project_generation: view.project_generation,
                            revision: state.revision,
                            destination: hex_session::service::EffectBusDestination::Main,
                            class: hex_engine::NativeDeviceClass::Effect,
                            type_id: hex_devices::delay::TYPE_ID,
                            before: None,
                            control: None,
                        })
                    } else {
                        view.enqueue_device_barrier(Request::Edit(Command::from(
                            DeviceCommand::RemoveDevice(device),
                        )))
                    };
                    assert!(admitted, "{:?}", view.error);
                    if cancel {
                        view.cancel_plugin_effect();
                    }
                }
            }
            step += 1;
            false
        });
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "timed out at step {step}");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn delay_switches_retouch_and_change_lanes_during_latch(cx: &mut gpui::TestAppContext) {
    use hex_devices::delay::{FREEZE, PING_PONG};
    let env = super::super::test_environment::Environment::new().unwrap();
    let original = hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID).unwrap();
    let mut fixture = super::super::worker_ui_fixture::open_with_section_and_recovery(
        cx,
        vec![Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: original.clone(),
            },
        )],
        false,
        true,
        Some(env.root().join("switch.hex-journal")),
    );
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |view, _| {
        view.recording.console_automation.latch_for_test();
        view.toggle_play();
        view.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let mut settle = |cx: &mut gpui::TestAppContext, ready: fn(&EditorView) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            fixture
                .backend
                .render_direct(&mut [[0.; 2]; 64], &mut [0.; 128])
                .unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                ready(view)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    settle(cx, |view| view.current_pass_clock().is_some());
    editor.update(cx, |view, _| {
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
    });
    for (parameter, on) in [(PING_PONG, true), (PING_PONG, false), (FREEZE, true)] {
        let gesture = GestureTarget::DeviceParameter { device, parameter };
        editor.update(cx, |view, _| {
            assert!(
                view.begin_native_automation_step(gesture, ParameterValue::Bool(on))
                    .unwrap()
            );
        });
        settle(cx, |view| {
            let rec = &view.recording.native_automation;
            rec.next.is_none()
                && rec
                    .touch
                    .as_ref()
                    .is_some_and(|t| t.end_sent == Some(End::Release))
        });
        editor.read_with(cx, |view, _| {
            assert_eq!(
                view.recording.native_automation.value(gesture),
                Some(ParameterValue::Bool(on))
            );
        });
    }
    editor.update(cx, |view, _| view.stop());
    settle(cx, |view| {
        !view.recording.native_automation.has_deferred_or_busy() && !view.edit_pending()
    });
    editor.read_with(cx, |view, _| {
        let effect = view.state.as_ref().unwrap().project.device(device).unwrap();
        assert_eq!(effect.state(), &original);
        let lane = |parameter| {
            effect
                .automation_target(automation_target(parameter))
                .unwrap()
        };
        let ping = lane(PING_PONG);
        let [on, off] = ping.touch[0].steps.as_slice() else {
            panic!("expected two recorded ping pong changes: {ping:?}");
        };
        assert!(on.beat < off.beat);
        assert_eq!(ping.value_at(on.beat).unwrap().get(), 1.0);
        assert_eq!(ping.value_at(off.beat).unwrap().get(), 0.0);
        let freeze = lane(FREEZE);
        assert_eq!(freeze.value_at(freeze.touch[0].start).unwrap().get(), 1.0);
    });
    fixture.finish(cx);
}
