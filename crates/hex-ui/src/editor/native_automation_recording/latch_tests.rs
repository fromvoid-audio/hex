use super::*;
use hex_devices::delay::{DRY_WET, FEEDBACK};
use std::time::{Duration, Instant};

#[gpui::test]
fn delay_latch_resumes_and_switches_parameters(cx: &mut gpui::TestAppContext) {
    let env = super::super::test_environment::Environment::new().unwrap();
    let mut fixture = super::super::worker_ui_fixture::open_with_section_and_recovery(
        cx,
        vec![Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(hex_devices::delay::TYPE_ID)
                    .unwrap(),
            },
        )],
        false,
        true,
        Some(env.root().join("delay.hex-journal")),
    );
    let editor = fixture.editor.clone();
    let device = editor.update(cx, |view, _| {
        view.recording.console_automation.latch_for_test();
        view.toggle_play();
        view.state.as_ref().unwrap().project.main_devices()[0].id()
    });
    let mut step = 0;
    let mut first = None;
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
                if view.recording.native_automation.busy() {
                    return false;
                }
                let project = &view.state.as_ref().unwrap().project;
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
                if step == 4 {
                    view.finish_automation_pass_before_stop();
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
