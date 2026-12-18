use super::super::midi_canvas::creation_tests::pump;
use super::super::test_environment::Environment;
use super::*;
use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
use hex_lattice_contract::{DeviceTypeId, ParameterId};
use hex_project::BeatTime;
use hex_project::RelativeTrackGains;
use hex_session::capture_automation::normalize_device_parameter_value;
use hex_session::capture_midi::CaptureTransportClock;
use hex_session::device_gesture::{GestureAck, GestureRequest, GestureTarget};
use hex_session::service::Service;
use std::sync::Arc;

fn next_service_event(service: &Service) -> hex_session::service::Event {
    let event = next_worker_receipt(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

fn next_worker_receipt(service: &Service) -> hex_session::service::Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            return event;
        }
        assert!(
            std::time::Instant::now() < until,
            "capture_automation test service event hang guard expired"
        );
        std::thread::yield_now();
    }
}

fn live_utility_window(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    gpui::Entity<EditorView>,
    Arc<Environment>,
    TrackId,
    DeviceId,
) {
    cx.update(super::super::bind_editor_keys);
    let environment = Environment::new().unwrap();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    let _ = next_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "synth".into(),
            },
        )))
        .unwrap();
    let ev = next_service_event(&service);
    let track = ev.state.project.tracks()[0].id();
    let utility = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility,
            },
        )))
        .unwrap();
    let ev = next_service_event(&service);
    let device = ev.state.project.tracks()[0].devices()[0].id();

    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.activate_window();
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    service,
                    Arc::clone(&environment),
                )
            });
            editor.update(cx, |v, cx| {
                v.receive(ev);
                v.selected_track = Some(track);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    (visual, editor, environment, track, device)
}

#[gpui::test]
fn cancel_retires_only_its_own_movements(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track, _device) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        let key = GestureKey {
            generation: view.project_generation,
            token: 10,
        };
        let stale = GestureKey { token: 9, ..key };
        view.record_capture_automation_gesture(&GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        });
        view.record_capture_automation_gesture(&GestureRequest::Cancel { key: stale });
        view.record_capture_automation_gesture(&GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(0.5),
        });
        assert!(view.has_capturable_automation());
        view.record_capture_automation_request(&Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )));
        view.record_capture_automation_gesture(&GestureRequest::Cancel { key });
        let phrase = view
            .recording
            .capture_automation
            .buffer
            .extract_latest_phrase(
                view.project_generation,
                &view.state.as_ref().unwrap().project,
            )
            .unwrap();
        assert_eq!(phrase.lanes.len(), 1);
        assert_eq!(
            phrase.lanes[0].target,
            CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Mute
            }
        );
    });
}

#[gpui::test]
fn rejected_capture_can_retry_a_dense_phrase(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track, _device) = live_utility_window(cx);
    editor.update(&mut visual, |view, cx| {
        for i in 0..600 {
            view.recording
                .capture_automation
                .buffer
                .push(CaptureAutomationEvent {
                    generation: view.project_generation,
                    target: CaptureAutomationTarget::TrackGain { track },
                    timestamp_ns: i * 1_000_000,
                    transport: CaptureTransportClock {
                        playing: true,
                        arrangement_frame: i * 48,
                        sample_rate: 48000,
                    },
                    value: i as f32 / 600.0,
                    discrete: false,
                });
        }
        let state = view.state.as_ref().unwrap();
        let phrase = view
            .recording
            .capture_automation
            .buffer
            .extract_latest_phrase(view.project_generation, &state.project)
            .unwrap();
        let mut plan = build_capture_automation(&state.project, &phrase, 0).unwrap();
        // A forbidden second edit must roll back the preceding valid lane.
        plan.commands
            .push(Command::from(hex_project::TrackCommand::ToggleMute(track)));
        view.submit_automation_capture(Ok(plan), phrase.latest_event_ns, cx);
        assert!(view.has_capturable_automation());
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        assert!(view.error.is_some());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .gain_envelope()
                .is_empty()
        );
        assert!(view.has_capturable_automation());
        view.capture_automation(cx);
    });
    visual.run_until_parked();
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(!view.has_capturable_automation());
        assert!(
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .gain_envelope()
                .is_empty()
        );
    });
}

#[gpui::test]
fn button_next_to_capture_midi_captures_jammed_device_and_mixer_automation(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, track, device) = live_utility_window(cx);

    let midi_bounds = visual
        .debug_bounds("capture-midi-toggle")
        .expect("capture midi button visible");
    let auto_bounds = visual
        .debug_bounds("capture-automation-toggle")
        .expect("capture automation button visible");
    assert!(
        auto_bounds.origin.x > midi_bounds.origin.x,
        "capture automation button must sit right next to capture midi"
    );

    let param = ParameterId::new(1).unwrap();
    let (before, norm_a, norm_b) = editor.update(&mut visual, |view, _| {
        assert!(!view.automation_record_enabled());
        assert!(!view.has_capturable_automation());
        let generation = view.project_generation;
        let (norm_a, _) = normalize_device_parameter_value(
            &view.state.as_ref().unwrap().project,
            device,
            DeviceAutomationTarget::Parameter(param),
            ParameterValue::Float(0.5),
        )
        .unwrap();
        let (norm_b, _) = normalize_device_parameter_value(
            &view.state.as_ref().unwrap().project,
            device,
            DeviceAutomationTarget::Parameter(param),
            ParameterValue::Float(1.5),
        )
        .unwrap();
        for (idx, (frame, norm, pan)) in [
            (0_u64, norm_a, -0.5_f32),
            (24_000, norm_b, 0.25),
            (48_000, norm_a, 0.75),
        ]
        .into_iter()
        .enumerate()
        {
            let ts = (idx as u64 + 1) * 100_000_000;
            let clock = CaptureTransportClock {
                playing: true,
                arrangement_frame: frame,
                sample_rate: 48_000,
            };
            view.recording
                .capture_automation
                .buffer
                .push(CaptureAutomationEvent {
                    generation,
                    target: CaptureAutomationTarget::Device {
                        device,
                        target: DeviceAutomationTarget::Parameter(param),
                    },
                    timestamp_ns: ts,
                    transport: clock,
                    value: norm,
                    discrete: false,
                });
            view.recording
                .capture_automation
                .buffer
                .push(CaptureAutomationEvent {
                    generation,
                    target: CaptureAutomationTarget::TrackMixer {
                        track,
                        target: MixerLaneTarget::Balance,
                    },
                    timestamp_ns: ts + 10_000_000,
                    transport: clock,
                    value: pan,
                    discrete: false,
                });
        }
        assert!(view.has_capturable_automation());
        (
            view.state.as_ref().unwrap().project.snapshot(),
            norm_a,
            norm_b,
        )
    });

    let auto_btn = auto_bounds.center();
    visual.simulate_click(auto_btn, Modifiers::default());
    let deadline = crate::test_wait::hang_deadline();
    loop {
        pump(&editor, &mut visual);
        if !editor.read_with(&visual, |view, _| {
            view.recording.capture_automation.needs_poll()
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "capture receipt and reveal stalled"
        );
    }

    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let dev_lane = state
            .project
            .device(device)
            .unwrap()
            .automation_target(DeviceAutomationTarget::Parameter(param))
            .expect("device automation lane captured");
        assert!(dev_lane.is_reading());
        assert_eq!(dev_lane.points.first().unwrap().beat, BeatTime::ZERO);
        assert_eq!(
            dev_lane.points.last().unwrap().beat,
            BeatTime::from_quarters(2).unwrap()
        );
        assert_eq!(state.project.device(device).unwrap().automation().len(), 1);
        let owner = state.project.track(track).unwrap();
        assert!(owner.gain_envelope().is_empty());
        assert!(owner.mute_lane().is_empty());
        assert!(owner.send_lanes().is_empty());

        // Continuous samples can share a fitted arc. Read both lanes at the
        // performed beats, including the device peak and the curved pan midpoint.
        for (quarter, normalized, balance) in
            [(0, norm_a, -0.5), (1, norm_b, 0.25), (2, norm_a, 0.75)]
        {
            let beat = BeatTime::from_quarters(quarter).unwrap();
            assert_eq!(dev_lane.value_at(beat).unwrap().get(), normalized);
            let actual = owner.balance_lane().value_at(beat).unwrap();
            let tolerance = if quarter == 1 { 0.005 } else { 1e-5 };
            assert!(
                (actual - balance).abs() <= tolerance,
                "beat {quarter}: {actual}"
            );
        }

        assert!(
            view.tracks.automation_view.enabled,
            "capture automation should reveal Arrangement automation lanes"
        );
        assert!(
            !view.has_capturable_automation(),
            "captured automation must be marked consumed"
        );
        assert!(
            view.status.starts_with("captured 2 automation lanes"),
            "unexpected status: {}",
            view.status
        );
    });

    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn live_device_gesture_and_mute_toggle_feed_capture_automation_while_recording_off(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, track, device) = live_utility_window(cx);
    let param = ParameterId::new(1).unwrap();

    editor.update(&mut visual, |view, _| {
        assert!(!view.automation_record_enabled());
        assert!(!view.has_capturable_automation());

        // Live device parameter gesture feeds buffer.
        view.begin_device_gesture(
            GestureTarget::DeviceParameter {
                device,
                parameter: param,
            },
            ParameterValue::Float(1.0),
        )
        .unwrap();
        view.change_device_gesture(ParameterValue::Float(1.5))
            .unwrap();
        view.finish_device_gesture(ParameterValue::Float(0.5))
            .unwrap();
    });
    for _ in 0..4 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }

    editor.update(&mut visual, |view, cx| {
        assert!(
            view.has_capturable_automation(),
            "finished device gesture should populate capture automation buffer"
        );
        // Direct mute toggle also feeds buffer.
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track)
        ))));
        let _ = cx;
    });
    for _ in 0..4 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }

    editor.update(&mut visual, |view, cx| {
        view.capture_automation(cx);
    });
    for _ in 0..8 {
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
        });
        visual.run_until_parked();
    }

    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert!(
            state
                .project
                .device(device)
                .unwrap()
                .automation_target(DeviceAutomationTarget::Parameter(param))
                .is_some(),
            "captured live device gesture should create automation lane"
        );
        assert!(
            !state.project.track(track).unwrap().mute_lane().is_empty(),
            "captured mute toggle should create mute automation lane"
        );
        assert!(!view.has_capturable_automation());
    });
}

#[gpui::test]
fn grouped_gain_samples_share_one_clock_per_step(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track, _device) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        let mut project =
            hex_project::Editor::new((*view.state.as_ref().unwrap().project).clone(), 4).unwrap();
        let hex_project::Created::Track(second) = project
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "second".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let group =
            RelativeTrackGains::capture(project.project(), track, &[track, second]).unwrap();
        let key = GestureKey {
            generation: view.project_generation,
            token: 7,
        };
        view.record_capture_automation_gesture(&GestureRequest::BeginTrackGains {
            key,
            group: Box::new(group),
        });
        view.record_capture_automation_gesture(&GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(0.75),
        });
        view.record_capture_automation_gesture(&GestureRequest::Commit {
            key,
            sequence: 2,
            manual_edit: true,
            value: ParameterValue::Float(0.5),
        });
        let command = Command::from(hex_project::TrackCommand::SetTrackGains {
            gains: vec![(track, 0.9), (second, 0.8)],
        });
        let capture = view
            .prepare_direct_capture(&Request::Edit(command.clone()))
            .unwrap();
        project.execute(command).unwrap();
        view.apply_direct_capture(capture, &std::sync::Arc::new(project.project().clone()));
        let phrase = view
            .recording
            .capture_automation
            .buffer
            .extract_latest_phrase(view.project_generation, project.project())
            .unwrap();
        assert_eq!(phrase.lanes.len(), 2);
        let clocks = |index: usize| {
            phrase.lanes[index]
                .events
                .iter()
                .map(|e| (e.timestamp_ns, e.transport))
                .collect::<Vec<_>>()
        };
        assert_eq!(clocks(0).len(), 4);
        assert_eq!(clocks(0), clocks(1));
    });
}

#[gpui::test]
fn mixed_group_mute_capture_matches_applied_state_on_both_tracks(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, first, _device) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        view.service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "second".into(),
                },
            )))
            .unwrap();
        let added = next_service_event(&view.service);
        let second = added.state.project.tracks()[1].id();
        let tracks = hex_project::TrackSelectionIds::new(&[first, second]).unwrap();
        // Before receiving the new track, a stale selection cannot be partially captured.
        view.record_capture_automation_request(&Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleTracksMute(tracks.clone()),
        )));
        assert!(!view.has_capturable_automation());
        view.receive(added);
        view.service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleMute(first),
            )))
            .unwrap();
        let muted = next_service_event(&view.service);
        view.receive(muted);
        for expected in [true, false] {
            let request = Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleTracksMute(tracks.clone()),
            ));
            assert!(view.enqueue(request));
            let event = next_service_event(&view.service);
            assert!(event.error.is_none());
            let applied = event.state.project.clone();
            view.receive(event);
            let phrase = view
                .recording
                .capture_automation
                .buffer
                .extract_latest_phrase(view.project_generation, &applied)
                .unwrap();
            assert_eq!(phrase.lanes.len(), 2);
            for lane in &phrase.lanes {
                let CaptureAutomationTarget::TrackMixer {
                    track,
                    target: MixerLaneTarget::Mute,
                } = lane.target
                else {
                    panic!("mute")
                };
                let actual = applied.track(track).unwrap().muted();
                assert_eq!(actual, expected);
                let sample = lane.events.last().unwrap();
                assert_eq!(sample.value, if actual { 1.0 } else { 0.0 });
                assert_eq!(sample.timestamp_ns, phrase.latest_event_ns);
                assert!(sample.discrete);
            }
        }
    });
}

#[gpui::test]
fn paired_and_sparse_snapshot_capture_share_time_and_values(cx: &mut TestAppContext) {
    use hex_session::device_gesture::{DeviceParameterSnapshot, GestureClient, ParameterPairValue};
    let (mut visual, editor, _env, _track, device) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        let [first, untouched, second] = [1, 2, 3].map(ParameterId::from_static);
        let key = GestureKey {
            generation: view.project_generation,
            token: 31,
        };
        let sample = |view: &EditorView| {
            let phrase = view
                .recording
                .capture_automation
                .buffer
                .extract_latest_phrase(
                    view.project_generation,
                    &view.state.as_ref().unwrap().project,
                )
                .unwrap();
            assert_eq!(phrase.lanes.len(), 2);
            assert_eq!(phrase.earliest_event_ns, phrase.latest_event_ns);
            phrase
                .lanes
                .iter()
                .map(|l| (l.target, l.events[0].value, l.discrete))
                .collect::<Vec<_>>()
        };
        view.record_capture_automation_gesture(&GestureRequest::Begin {
            key,
            target: GestureTarget::DeviceParameterPair {
                device,
                first,
                second,
            },
        });
        view.record_capture_automation_gesture(&GestureRequest::ChangePair {
            key,
            sequence: 1,
            value: ParameterPairValue {
                first: ParameterValue::Float(0.5),
                second: ParameterValue::Float(0.75),
            },
        });
        let pair = sample(view);
        view.record_capture_automation_gesture(&GestureRequest::Cancel { key });
        assert!(!view.has_capturable_automation());
        let snapshot = |gain, width| {
            DeviceParameterSnapshot::new(&[
                (first, ParameterValue::Float(gain)),
                (untouched, ParameterValue::Float(0.0)),
                (second, ParameterValue::Float(width)),
            ])
            .unwrap()
        };
        let mut client = GestureClient::default();
        let initial = snapshot(1.0, 1.0);
        let key = client
            .begin_snapshot(view.project_generation, device, initial)
            .unwrap();
        let changed = snapshot(0.5, 0.75);
        let sequence = client.change_snapshot(changed).unwrap();
        view.record_capture_automation_gesture(&GestureRequest::BeginSnapshot {
            key,
            device,
            snapshot: initial,
        });
        view.record_capture_automation_gesture(&GestureRequest::ChangeSnapshot {
            key,
            sequence,
            snapshot: changed,
            touched_parameters: client.snapshot().unwrap().touched_parameters,
        });
        assert_eq!(sample(view), pair);
    });
}

fn accepted(request: &GestureRequest) -> GestureAck {
    GestureAck {
        key: request.key(),
        phase: request.phase(),
        sequence: request.sequence(),
        accepted: true,
        preview_retained: false,
        source_lost: false,
        reason: None,
    }
}

impl EditorView {
    fn record_capture_automation_gesture(&mut self, request: &GestureRequest) {
        self.stage_capture_gesture(request);
        self.settle_capture_gesture(&accepted(request));
    }
}

#[gpui::test]
fn refused_updates_keep_only_accepted_movements_at_the_submission_clock(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track, _) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        let key = GestureKey {
            generation: view.project_generation,
            token: 1,
        };
        let begin = GestureRequest::Begin {
            key,
            target: GestureTarget::TrackGain { track },
        };
        let change = GestureRequest::Change {
            key,
            sequence: 1,
            value: ParameterValue::Float(0.5),
        };
        let commit = GestureRequest::Commit {
            manual_edit: true,
            key,
            sequence: 2,
            value: ParameterValue::Float(1.5),
        };
        view.record_capture_automation_gesture(&begin);
        view.stage_capture_gesture(&change);
        assert!(!view.has_capturable_automation());
        view.settle_capture_gesture(&GestureAck {
            accepted: false,
            ..accepted(&change)
        });
        assert!(!view.has_capturable_automation());
        view.stage_capture_gesture(&change);
        let first = view.recording.capture_automation.submitted[0];
        view.settle_capture_gesture(&accepted(&change));
        view.stage_capture_gesture(&commit);
        view.settle_capture_gesture(&GestureAck {
            accepted: false,
            preview_retained: true,
            ..accepted(&commit)
        });
        let phrase = |v: &EditorView| {
            v.recording
                .capture_automation
                .buffer
                .extract_latest_phrase(key.generation, &v.state.as_ref().unwrap().project)
                .unwrap()
        };
        assert_eq!(phrase(view).lanes[0].events, [first]);
        view.record_capture_automation_gesture(&commit);
        assert_eq!(phrase(view).lanes[0].events.len(), 2);
        view.recording.capture_automation.reset();
        view.record_capture_automation_gesture(&begin);
        view.record_capture_automation_gesture(&change);
        view.record_capture_automation_request(&Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track),
        )));
        view.stage_capture_gesture(&commit);
        view.settle_capture_gesture(&GestureAck {
            accepted: false,
            source_lost: true,
            ..accepted(&commit)
        });
        assert_eq!(phrase(view).lanes.len(), 1);
        assert!(matches!(
            phrase(view).lanes[0].target,
            CaptureAutomationTarget::TrackMixer { .. }
        ));
    });
}

#[gpui::test]
fn scalar_and_plugin_staging_preserves_targets_and_suppresses_recording(cx: &mut TestAppContext) {
    let (mut visual, editor, _env, track, device) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        let key = GestureKey {
            generation: view.project_generation,
            token: 1,
        };
        let mut project =
            hex_project::Editor::new((*view.state.as_ref().unwrap().project).clone(), 4).unwrap();
        let hex_project::Created::ReturnTrack(bus) = project
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("return")
        };
        for (target, lane) in [
            (
                GestureTarget::TrackBalance { track },
                MixerLaneTarget::Balance,
            ),
            (
                GestureTarget::ReturnSend {
                    track,
                    return_track: bus,
                },
                MixerLaneTarget::Send(bus),
            ),
        ] {
            view.record_capture_automation_gesture(&GestureRequest::Begin { key, target });
            view.stage_capture_gesture(&GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(0.25),
            });
            let event = view.recording.capture_automation.submitted[0];
            assert_eq!(
                event.target,
                CaptureAutomationTarget::TrackMixer {
                    track,
                    target: lane
                }
            );
            assert_eq!(event.value, 0.25);
            view.discard_capture_gesture(key);
        }
        let origin = hex_session::device_gesture::PluginParameterOrigin {
            context: hex_engine::AudioSourceContext {
                project_generation: key.generation,
                editor_revision: 1,
            },
            device,
            parameter: 7,
            page_first: 0,
            metadata_revision: 1,
            initial: PluginParameterValue::new(0.0).unwrap(),
        };
        for recording in [false, true] {
            view.record_capture_automation_gesture(&GestureRequest::BeginPlugin {
                key,
                origin,
                recording,
            });
            view.stage_capture_gesture(&GestureRequest::ChangePlugin {
                key,
                sequence: 1,
                value: PluginParameterValue::new(0.5).unwrap(),
            });
            assert_eq!(
                view.recording.capture_automation.submitted.is_empty(),
                recording
            );
            if !recording {
                assert_eq!(
                    view.recording.capture_automation.submitted[0].target,
                    CaptureAutomationTarget::Device {
                        device,
                        target: DeviceAutomationTarget::Vst3 { parameter: 7 }
                    }
                );
            }
            view.discard_capture_gesture(key);
        }
    });
}

impl EditorView {
    fn record_capture_automation_request(&mut self, request: &Request) {
        let Request::Edit(command) = request else {
            panic!("test mixer command")
        };
        let mut editor =
            hex_project::Editor::new((*self.state.as_ref().unwrap().project).clone(), 1).unwrap();
        if let Some(capture) = self.prepare_direct_capture(request)
            && editor.execute(command.clone()).is_ok()
        {
            self.apply_direct_capture(capture, &std::sync::Arc::new(editor.project().clone()));
        }
    }
}

#[gpui::test]
fn queued_toggles_capture_worker_values_and_refused_batches_leave_no_samples(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _env, track, _) = live_utility_window(cx);
    editor.update(&mut visual, |view, _| {
        for command in [
            Command::from(hex_project::TrackCommand::ToggleMute(track)),
            Command::from(hex_project::TrackCommand::RenameTrack {
                track,
                name: "renamed".into(),
            }),
            Command::from(hex_project::TrackCommand::SetTrackGains {
                gains: vec![(track, 0.25), (track, 1.5)],
            }),
            Command::from(hex_project::TrackCommand::ToggleMute(track)),
            Command::from(hex_project::TrackCommand::BalanceBy {
                track,
                amount: 0.25,
            }),
            Command::from(hex_project::TrackCommand::BalanceBy {
                track,
                amount: 0.25,
            }),
        ] {
            assert!(view.enqueue(Request::Edit(command)));
        }
        let submitted = view.recording.capture_automation.now_ns();
        assert!(!view.has_capturable_automation());
        for i in 0..6 {
            let event = next_worker_receipt(&view.service);
            assert_eq!(event.error.is_some(), i == 2);
            view.receive(event);
        }
        let phrase = view
            .recording
            .capture_automation
            .buffer
            .extract_latest_phrase(
                view.project_generation,
                &view.state.as_ref().unwrap().project,
            )
            .unwrap();
        assert_eq!(phrase.lanes.len(), 2);
        assert!(phrase.latest_event_ns <= submitted);
        for lane in phrase.lanes {
            let values: Vec<_> = lane.events.iter().map(|e| e.value).collect();
            if lane.discrete {
                assert_eq!(values, [1.0, 0.0]);
            } else {
                assert_eq!(values, [0.25, 0.5]);
            }
        }
    });
}
