//! Headless GPUI regression tests for paused software input monitoring.
use super::*;
use crate::editor::worker_ui_fixture;
use gpui::TestAppContext;
use hex_audio::input_capture::MonitorStream;
use std::{
    sync::atomic::Ordering::Acquire,
    time::{Duration, Instant},
};

fn arm_monitor_fixture(
    cx: &mut TestAppContext,
    with_latency: bool,
) -> worker_ui_fixture::WorkerUiFixture {
    let mut commands = vec![hex_project::Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        },
    )];
    if with_latency {
        commands.push(hex_project::Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Effect,
                    hex_lattice_contract::DeviceTypeId::from_static("hex.limiter"),
                )
                .unwrap(),
            },
        ));
    }
    let fixture = worker_ui_fixture::open_for_paused_monitor(cx, commands);
    start_fixture_monitor(cx, fixture)
}

fn start_fixture_monitor(
    cx: &mut TestAppContext,
    mut fixture: worker_ui_fixture::WorkerUiFixture,
) -> worker_ui_fixture::WorkerUiFixture {
    let (capture, feed, input) = hex_audio::worker_fixture::monitor_only_input().unwrap();
    let stream = Box::new(MonitorStream::new_on_control(feed, 48_000).ok().unwrap());
    let (send, receive) = mpsc::sync_channel(1);
    send.try_send(Ok(PreparedInput { capture, stream }))
        .ok()
        .unwrap();
    fixture.editor.update(cx, |view, _| {
        view.recording.audio.paused_input.fixture_input = Some(receive);
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.toggle_audio_arm(track, view.project_generation);
        view.toggle_software_monitor();
        assert!(view.recording.audio.software_monitor);
    });
    let mut block = [[0.0; 2]; 64];
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
        });
        fixture.backend.render(&mut block).unwrap();
        if block.iter().all(|frame| frame[0] > 0.0 && frame[1] > 0.0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "armed monitor never became audible"
        );
        std::thread::yield_now();
    }
    assert!(input.started());
    fixture
}

fn monitor_after_equivalent_comparison(
    cx: &mut TestAppContext,
) -> worker_ui_fixture::WorkerUiFixture {
    use hex_project::{Command, DeviceComparisonAction, DeviceVariant, TrackDeviceSlot};

    let mut fixture = worker_ui_fixture::open_for_paused_monitor(
        cx,
        vec![
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "input".into(),
            }),
            Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
                name: "instrument".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }),
        ],
    );
    let previous = fixture.editor.update(cx, |view, _| {
        let state = view.state.clone().unwrap();
        let device = state.project.tracks().last().unwrap().instrument().unwrap();
        assert!(view.enqueue(Request::CompareDevice {
            owner: hex_session::service::preset::Owner {
                project_generation: view.project_generation,
                revision: state.revision,
                device: device.id(),
                class: hex_engine::NativeDeviceClass::Instrument,
                type_id: device.state().type_id(),
            },
            expected: DeviceVariant::A,
            action: DeviceComparisonAction::Switch,
        }));
        state
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let changed = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            let state = view.state.as_ref().unwrap();
            state
                .comparison_audio
                .as_ref()
                .is_some_and(|binding| binding.follows(&previous, state, view.project_generation))
        });
        if changed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "comparison did not reach the editor"
        );
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        std::thread::yield_now();
    }
    start_fixture_monitor(cx, fixture)
}

#[gpui::test]
fn record_admits_the_current_armed_track_after_an_equivalent_comparison(cx: &mut TestAppContext) {
    let mut fixture = monitor_after_equivalent_comparison(cx);
    fixture.editor.update(cx, |view, _| {
        view.audio
            .as_mut()
            .unwrap()
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let (current, source, admitted) = fixture.editor.update(cx, |view, _| {
        let current = view.state.clone().unwrap();
        let source = view
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap();
        // Exercise immediate admission against the audio-equivalent comparison source.
        view.settings
            .playback
            .preferences
            .automation_record_with_record = false;
        view.toggle_normal_record();
        let admitted = view.recording.audio.record_after_monitor;
        view.toggle_normal_record();
        assert!(view.recording.audio.record_after_monitor.is_none());
        assert!(!view.recording.mode.normal_record_enabled());
        (current, source, admitted)
    });
    let admitted = admitted.expect("Record should admit the armed track and wait for its monitor");
    assert_ne!(source.context.editor_revision, current.revision);
    assert_eq!(admitted.track, current.project.tracks()[0].id());
    assert_eq!(admitted.context.revision, current.revision);
    assert_eq!(admitted.source, source);
    let generation = source.context.project_generation;
    for stale_context in [
        hex_engine::AudioSourceContext {
            project_generation: generation + 1,
            ..source.context
        },
        hex_engine::AudioSourceContext {
            editor_revision: current.revision + 1,
            ..source.context
        },
    ] {
        assert!(!crate::editor::record_mode::recording_source_is_current(
            &current,
            generation,
            stale_context
        ));
    }
}

#[gpui::test]
fn rolling_punch_during_monitor_retirement_never_starts_a_late_take(cx: &mut TestAppContext) {
    let mut f = arm_monitor_fixture(cx, false);
    f.editor.update(cx, |view, _| {
        view.audio
            .as_mut()
            .unwrap()
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
    });
    let mut block = [[0.0; 2]; 64];
    f.backend.render(&mut block).unwrap();
    f.editor.update(cx, |view, _| {
        view.toggle_normal_record();
        assert!(view.recording.audio.record_after_monitor.is_some());
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        f.backend.render(&mut block).unwrap();
        let finished = f.editor.update(cx, |view, _| {
            view.tick_audio_recording();
            if view.recording.audio.record_after_monitor.is_some() {
                return false;
            }
            assert!(!view.recording.audio.blocks_edits());
            assert!(!view.recording.mode.normal_record_enabled());
            assert!(
                view.error
                    .as_ref()
                    .is_some_and(|e| e.contains("not ready at the punch")),
                "{:?}",
                view.error
            );
            assert!(view.audio_status().unwrap().playing.load(Acquire));
            true
        });
        if finished {
            break;
        }
        assert!(Instant::now() < deadline, "monitor did not retire");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn stopped_input_monitor_opens_after_an_equivalent_device_comparison(cx: &mut TestAppContext) {
    let fixture = monitor_after_equivalent_comparison(cx);
    let refused = fixture.editor.update(cx, |view, _| {
        let mut request = view.paused_input_target().unwrap().request;
        request.source.context.editor_revision += 10;
        let (reply, receive) = mpsc::sync_channel(1);
        view.service
            .submit(Request::PreparePausedInputMonitor { request, reply })
            .unwrap();
        receive
    });
    assert!(
        matches!(refused.recv_timeout(Duration::from_secs(1)), Ok(Err(reason)) if reason == "paused input monitor source changed")
    );
}

#[gpui::test]
fn stopped_software_monitor_reaches_the_armed_track_and_holds_record_until_retired(
    cx: &mut TestAppContext,
) {
    let mut fixture = arm_monitor_fixture(cx, false);
    fixture.editor.update(cx, |view, _| {
        let audio = view.audio.as_mut().unwrap();
        assert_eq!(audio.status().unwrap().position.load(Acquire), 0);
        audio
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
    });
    let mut block = [[0.0; 2]; 64];
    fixture.backend.render(&mut block).unwrap();
    assert_eq!(
        block, [[0.0; 2]; 64],
        "playing audio includes the retired input"
    );
    fixture.editor.update(cx, |view, _| {
        view.toggle_audio_recording();
        assert!(view.recording.audio.record_after_monitor.is_some());
        assert_eq!(
            view.recording.audio.label(),
            "cancel audio recording preparation"
        );
        view.tick_audio_recording();
        assert!(view.recording.audio.record_after_monitor.is_some());
        assert!(view.recording.audio.paused_input.pending());
        // Cancel before authorizing the real physical recording path.
        view.toggle_audio_recording();
        assert!(view.recording.audio.record_after_monitor.is_none());
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut block).unwrap();
        let finished = fixture.editor.update(cx, |view, _| {
            view.tick_audio_recording();
            !view.recording.audio.needs_poll()
        });
        if finished {
            break;
        }
        assert!(Instant::now() < deadline, "old monitor did not retire");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn stopped_monitor_off_drains_buffered_main_effect_audio(cx: &mut TestAppContext) {
    let mut fixture = arm_monitor_fixture(cx, true);
    fixture.editor.update(cx, |view, _| {
        view.toggle_software_monitor();
        view.tick_audio_recording();
    });
    let mut block = [[0.0; 2]; 64];
    fixture.backend.render(&mut block).unwrap();
    assert!(block.iter().any(|frame| frame[0] > 0.0));
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut block).unwrap();
        let finished = fixture.editor.update(cx, |view, _| {
            let status = view.audio.as_ref().unwrap().status().unwrap();
            assert_eq!(status.position.load(Acquire), 0);
            view.tick_audio_recording();
            !view.recording.audio.needs_poll()
        });
        if finished {
            assert_eq!(block, [[0.0; 2]; 64]);
            break;
        }
        assert!(Instant::now() < deadline, "monitor tail did not retire");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn stopped_monitor_keeps_its_tail_during_an_inheriting_edit(cx: &mut TestAppContext) {
    let mut fixture = arm_monitor_fixture(cx, true);
    let expected = fixture.editor.update(cx, |view, _| {
        let before = view
            .audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
            .context;
        assert!(view.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "second track".into(),
            }
        ))));
        assert!(view.edit_pending());
        view.tick_audio_recording();
        assert!(matches!(
            view.recording.audio.paused_input.phase,
            Phase::Installed { .. }
        ));
        hex_engine::AudioSourceContext {
            editor_revision: before.editor_revision + 1,
            ..before
        }
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut block = [[0.0; 2]; 64];
    loop {
        let pending = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            view.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .publication_in_flight()
        });
        if pending {
            fixture.backend.render(&mut block).unwrap();
            let installed = fixture.editor.read_with(cx, |view, _| {
                view.audio
                    .as_ref()
                    .unwrap()
                    .status()
                    .unwrap()
                    .recording_source()
                    .is_some_and(|source| source.context == expected)
            });
            if installed {
                break;
            }
        }
        assert!(Instant::now() < deadline, "edited graph was not installed");
        std::thread::yield_now();
    }
    assert!(block.iter().any(|frame| frame[0] > 0.0));
    fixture.editor.update(cx, |view, cx| {
        view.tick(cx);
        let audio = view.audio.as_mut().unwrap();
        let status = audio.status().unwrap();
        assert_eq!(status.recording_source().unwrap().context, expected);
        assert_eq!(status.position.load(Acquire), 0);
        assert_eq!(
            audio.control.input_monitor().unwrap().status(),
            MonitorStatus::DrainingGraph
        );
        assert!(matches!(
            view.recording.audio.paused_input.phase,
            Phase::Installed { .. }
        ));
        view.toggle_software_monitor();
    });
}

#[gpui::test]
fn failed_stopped_monitor_stays_closed_after_returning_its_endpoints(cx: &mut TestAppContext) {
    let mut fixture = arm_monitor_fixture(cx, false);
    let (send, receive) = mpsc::sync_channel(1);
    send.try_send(Err("unexpected input reopen".into()))
        .ok()
        .unwrap();
    fixture.editor.update(cx, |view, _| {
        view.recording.audio.paused_input.fixture_input = Some(receive);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let finished = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            !view.recording.audio.needs_poll()
        });
        if finished {
            break;
        }
        assert!(Instant::now() < deadline, "failed input did not retire");
        std::thread::yield_now();
    }
    fixture.editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(!view.recording.audio.needs_poll());
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("input monitor underrun"))
        );
        assert!(view.recording.audio.paused_input.fixture_input.is_some());
    });
}
