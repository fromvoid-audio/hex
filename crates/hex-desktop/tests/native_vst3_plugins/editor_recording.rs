//! Actual signed SDK editor → original worker → checked Main → desktop recorder.
use super::*;
use crate::native_audio::tests::resident_preview::EditorRecordingProbe;
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationReadSelection, AutomationValue, BeatTime,
    DeviceAutomation, DeviceAutomationReplacement, DeviceAutomationTarget,
};
use hex_session::device_gesture::GestureKey;
use hex_session::service::{
    PluginEditorRecordingInput, PluginEditorRecordingTarget,
    PluginParameterObservation as Observation, Vst3EditorGroupReceipt,
    automation_draft::{GroupApplication, Vst3ApplicationValue, Vst3GroupTarget},
};

#[test]
#[ignore = "explicit source-bound signed original macOS SDK receipts required"]
fn original_instrument_editor_joins_actual_main_take_and_late_restoration() {
    const CHILD: &str = "HEX_DESKTOP_ORIGINAL_EDITOR_RECORDING_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for case in [
            "release",
            "stop",
            "session",
            "group-held",
            "group-split",
            "group-stop",
        ] {
            let files = Files::new();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--ignored",
                    "--test-threads=1",
                ])
                .env(CHILD, case)
                .env(
                    "HEX_ORIGINAL_INSTANCE_VARIANT",
                    if case.starts_with("group-") {
                        "149"
                    } else {
                        "146"
                    },
                )
                .env(
                    "HEX_ORIGINAL_GROUPED_EDITOR_PATTERN",
                    if case == "group-split" {
                        "staggered"
                    } else {
                        "held"
                    },
                )
                .env("HEX_ORIGINAL_EDITOR_TOUCH", "1")
                .env("HEX_ORIGINAL_INSTANCE_RELEASE", files.0.join("perform"))
                .env("HEX_ORIGINAL_EDITOR_END_RELEASE", files.0.join("end"))
                .env(
                    "HEX_ORIGINAL_EDITOR_SECOND_END_RELEASE",
                    files.0.join("second-end"),
                )
                .output()
                .unwrap();
            assert!(
                result.status.success()
                    && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
                "{case}: {}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return;
    }
    let _native = native_fixture();
    let case = std::env::var(CHILD).unwrap();
    let grouped = case.starts_with("group-");
    let session_recording = case == "session" || grouped;
    let files = Files::new();
    let presentation = Some(EffectPresentation {
        input_frames: 0,
        output_frames: 512,
    });
    let mut h = if session_recording {
        let root = files.0.canonicalize().unwrap();
        let mut selected = selection();
        let module = root.join("original.vst3");
        super::ui::copy_original_module(&selected.module, &module);
        selected.module = module;
        hex_ui::write_plugin_effect_test_catalog(&root, &selected, "Instrument|Synth", 0).unwrap();
        ResidentHarness::with_plugins_at_rate_and_catalog_recovery(
            if grouped {
                host().with_grouped_editor_callbacks()
            } else {
                host()
            },
            presentation,
            48_000,
            8192,
            root.join("plugin-catalog.json"),
            root.join("recording.hex-journal"),
        )
    } else {
        ResidentHarness::with_plugins(host(), presentation)
    };
    assert!(h.next().error.is_none());
    let mut applied = h.applied(0).0;
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("midi track")
    };
    applied = h.applied(applied).0;
    let length = BeatTime::from_quarters(64).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length,
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("midi clip")
    };
    applied = h.applied(applied).0;
    let note = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: length,
            pitch: 60,
            channel: 2,
            velocity: 64,
        },
    )));
    applied = h.applied(applied).0;
    h.service
        .submit(Request::InsertPluginEffect(request(
            &note.state,
            PluginEffectDestination::Instrument(track),
        )))
        .unwrap();
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let instrument = inserted
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let class = selection().cid;
    applied = h.applied(applied).0;
    let point = |value| AutomationPoint {
        beat: BeatTime::ZERO,
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Step,
    };
    let before = if grouped {
        // Install the complete starting inventory in one native publication.
        // Lane 23 is outside the take and must survive both adoption and history.
        let project = &inserted.state.project;
        let device = project.device(instrument).unwrap();
        let rows = [0, 11, 23]
            .map(|parameter| DeviceAutomation {
                read_selection: AutomationReadSelection::Authored,
                target: DeviceAutomationTarget::Vst3 { parameter },
                vst3_class: Some(class),
                points: vec![point(0.25)],
                touch: Vec::new(),
            })
            .to_vec();
        let edited = automation::edit_with_running_callback(
            &mut h,
            Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceStateWithIdentityReservation {
                    automation: Some(
                        DeviceAutomationReplacement::new(device.automation().to_vec(), rows)
                            .unwrap(),
                    ),
                    device: instrument,
                    expected_state: device.state().clone(),
                    expected_variant: device.active_variant(),
                    state: device.state().clone(),
                    expected_next_id: project.next_identity(),
                    reserved_ids: 0,
                },
            )),
        );
        assert!(edited.error.is_none(), "{:?}", edited.error);
        applied = h.applied(applied).0;
        Arc::clone(&edited.state.project)
    } else {
        let mut before = Arc::clone(&inserted.state.project);
        for (parameter, value) in [(7, 0.25), (11, 0.5)] {
            let context = h.submitted.unwrap().1.context;
            let edited = automation::edit_with_running_callback(
                &mut h,
                Request::DeviceAutomation {
                    track: None,
                    project_generation: context.project_generation,
                    revision: context.editor_revision,
                    device: instrument,
                    target: DeviceAutomationTarget::Vst3 { parameter },
                    vst3_class: Some(class),
                    points: vec![point(value)],
                },
            );
            assert!(edited.error.is_none(), "{:?}", edited.error);
            before = Arc::clone(&edited.state.project);
            applied = h.applied(applied).0;
        }
        before
    };
    let context = h.submitted.unwrap().1.context;
    let key = GestureKey {
        generation: context.project_generation,
        token: 19,
    };
    let input = PluginEditorRecordingInput {
        key,
        context,
        target: if grouped {
            PluginEditorRecordingTarget::Group(
                Vst3GroupTarget::new(instrument, class, &[0, 11]).unwrap(),
            )
        } else {
            PluginEditorRecordingTarget::Single {
                device: instrument,
                class,
                parameter: 7,
                reading: true,
            }
        },
    };
    assert!(probe(&h, |reply| EditorRecordingProbe::Prepare(input, reply)).is_err());
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    for _ in 0..4 {
        instruments::render_completed_block(&h);
    }
    let baseline = instruments::render_completed_block(&h)[0];
    assert!(baseline[0] > 0.0);
    if grouped {
        verify_group_recording(&mut h, input, before, applied, &files.0, baseline[0], &case);
        return;
    }
    if session_recording {
        verify_session_recording(&mut h, input, before, applied, &files.0, baseline[0]);
        return;
    }
    let wrong_class = PluginEditorRecordingInput {
        target: PluginEditorRecordingTarget::Single {
            device: instrument,
            class: [0; 16],
            parameter: 7,
            reading: true,
        },
        ..input
    };
    assert!(
        probe(&h, |reply| EditorRecordingProbe::Prepare(
            wrong_class,
            reply
        ))
        .is_err()
    );
    let ready = probe(&h, |reply| EditorRecordingProbe::Prepare(input, reply)).unwrap();
    let Observation::Ready {
        key: got,
        target,
        source,
        ..
    } = ready
    else {
        panic!("prepare must return exact copied provenance")
    };
    assert_eq!(
        (got, target.device, target.class, target.parameter),
        (key, instrument, class, 7)
    );
    assert!(probe(&h, EditorRecordingProbe::Take).is_none());
    let wrong_key = GestureKey {
        token: key.token + 1,
        ..key
    };
    assert!(probe(&h, |reply| EditorRecordingProbe::Start(wrong_key, reply)).is_err());
    probe(&h, |reply| EditorRecordingProbe::Start(key, reply)).unwrap();
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"perform",
    )
    .unwrap();
    let Observation::Delivered(point) = render_until_observation(&h, [3.0 * baseline[0]; 2]) else {
        panic!("expected the original editor perform")
    };
    assert_eq!(
        (point.key, point.target, point.source),
        (key, target, source)
    );
    assert_eq!(point.application.value, Vst3ApplicationValue::Value(0.75));
    assert_eq!(
        point.delivery_performance_frame - point.application.origin.performance_frame,
        512
    );
    assert!(probe(&h, EditorRecordingProbe::Take).is_none());
    if std::env::var(CHILD).as_deref() == Ok("stop") {
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Stop)
            .unwrap();
        for _ in 0..12 {
            h.render();
            if let Some(observation) = probe(&h, EditorRecordingProbe::Take) {
                assert!(matches!(observation,
                    Observation::Interrupted { key: ended, target: actual, .. }
                    if ended == key && actual == target
                ));
                assert!(probe(&h, EditorRecordingProbe::Take).is_none());
                return;
            }
        }
        panic!("Stop did not retire the exact editor take");
    }
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_EDITOR_END_RELEASE").unwrap(),
        b"end",
    )
    .unwrap();
    let Observation::Restored(end) = render_until_observation(&h, baseline) else {
        panic!("expected a distinct real restoration")
    };
    assert_eq!((end.key, end.target, end.source), (key, target, source));
    assert_eq!(end.application.value, Vst3ApplicationValue::Restored);
    assert!(end.sequence > point.sequence);
    assert!(end.application.origin.performance_frame > point.application.origin.performance_frame);
    assert_eq!(
        end.delivery_performance_frame - end.application.origin.performance_frame,
        512
    );
    assert!(probe(&h, EditorRecordingProbe::Take).is_none());
}

#[test]
#[ignore = "explicit source-bound signed original macOS SDK receipts required"]
fn active_editor_take_refuses_project_replacement_then_allows_retry() {
    let files = Files::new();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "plugins::editor_recording::original_instrument_editor_joins_actual_main_take_and_late_restoration",
            "--ignored",
            "--test-threads=1",
        ])
        .env("HEX_DESKTOP_ORIGINAL_EDITOR_RECORDING_CHILD", "session")
        .env("HEX_TEST_EDITOR_REPLACEMENT", "1")
        .env("HEX_ORIGINAL_INSTANCE_VARIANT", "146")
        .env("HEX_ORIGINAL_EDITOR_TOUCH", "1")
        .env("HEX_ORIGINAL_INSTANCE_RELEASE", files.0.join("perform"))
        .env("HEX_ORIGINAL_EDITOR_END_RELEASE", files.0.join("end"))
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn verify_session_recording(
    h: &mut ResidentHarness,
    input: PluginEditorRecordingInput,
    before: Arc<hex_project::Project>,
    mut applied: u64,
    directory: &std::path::Path,
    baseline: f32,
) {
    use crate::native_audio::tests::resident_preview::SESSION_RECORDING_OBSERVATIONS;
    use hex_session::service::DeviceAutomationTakeProgress as Progress;
    const ID: u64 = 23;
    let started = h.run(Request::StartPluginEditorRecording {
        request_id: ID,
        input,
    });
    assert_eq!(
        started.device_automation_take_complete.unwrap().progress,
        Progress::Started
    );
    let safety = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 27 });
    assert_eq!(
        safety.device_automation_take_complete.unwrap().progress,
        Progress::CloseBlocked
    );
    let perform_gate = PathBuf::from(std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap());
    let end_gate = PathBuf::from(std::env::var_os("HEX_ORIGINAL_EDITOR_END_RELEASE").unwrap());
    std::fs::write(&perform_gate, b"perform").unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    while SESSION_RECORDING_OBSERVATIONS.lock().unwrap().is_empty() {
        instruments::render_completed_block(h);
        assert!(
            Instant::now() < until,
            "actual editor value did not reach the writer"
        );
    }
    let replacement_case = std::env::var_os("HEX_TEST_EDITOR_REPLACEMENT").is_some();
    if replacement_case {
        let path = directory.join("replacement.hex");
        hex_storage::save_new(&path, &before).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let old_identity = h.audio.as_ref().unwrap().control.output_identity();
        let requests = [
            Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None,
            },
            Request::Open(path.clone()),
            Request::OpenWith {
                source: hex_session::service::ProjectSource::Saved(path.clone()),
                relinks: Default::default(),
            },
            Request::OpenWithAudioMode {
                source: hex_session::service::ProjectSource::Saved(path.clone()),
                relinks: Default::default(),
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None,
            },
        ];
        for request in requests {
            h.service.submit(request).unwrap();
            let refused = h.next();
            assert_eq!(
                refused.error.as_deref(),
                Some("finish or recover the vst3 automation take before replacing the project")
            );
            assert!(refused.open_complete && !refused.project_replaced);
            assert_eq!(refused.state.project, before);
            assert_eq!(
                h.audio.as_ref().unwrap().control.output_identity(),
                old_identity
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }
    std::fs::write(&end_gate, b"end").unwrap();
    let committed = loop {
        h.pump();
        // The Session writer can synchronously await the next publication
        // callback. Pace native PCM without waiting for a Session poll here.
        h.render_worker_step();
        if let Ok(event) = h.service.try_event()
            && let Some(completion) = event.device_automation_take_complete.as_ref()
            && completion.request_id == ID
        {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert_eq!(completion.progress, Progress::Committed);
            break event;
        }
        assert!(Instant::now() < until, "editor take did not publish");
    };
    // Save and Open may create fresh SDK workers. Only the original
    // recording worker should see the synthetic editor trigger.
    std::fs::remove_file(perform_gate).unwrap();
    std::fs::remove_file(end_gate).unwrap();
    let observations = SESSION_RECORDING_OBSERVATIONS.lock().unwrap().clone();
    let [Observation::Delivered(point), Observation::Restored(end)] = observations.as_slice()
    else {
        panic!("exact original point and restoration: {observations:?}");
    };
    let project = &committed.state.project;
    let device = project.device(input.target.device()).unwrap();
    let old = before.device(input.target.device()).unwrap();
    let PluginEditorRecordingTarget::Single { parameter, .. } = input.target else {
        panic!("expected a single target fixture");
    };
    let target = DeviceAutomationTarget::Vst3 { parameter };
    assert_eq!(old.state(), device.state());
    let lane = device.automation_target(target).unwrap();
    assert_eq!(lane.points, old.automation_target(target).unwrap().points);
    assert_eq!(lane.vst3_class, Some(input.target.class()));
    let [span] = lane.touch.as_slice() else {
        panic!("one canonical touch")
    };
    let clock =
        hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), project.sample_rate())
            .unwrap();
    assert_eq!(
        span.start,
        clock
            .frame_to_beat(point.application.origin.content_frame)
            .unwrap()
    );
    assert_eq!(
        span.end,
        clock
            .frame_to_beat(end.application.origin.content_frame)
            .unwrap()
    );
    assert_eq!(span.steps.len(), 1);
    assert_eq!(span.steps[0].value.get(), 0.75);
    if replacement_case {
        h.applied(applied);
        let safety = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 28 });
        assert_eq!(
            safety.device_automation_take_complete.unwrap().progress,
            Progress::CloseSafe
        );
        let replaced = h.run(Request::NewWithAudioMode {
            mode: hex_session::DocumentAudioMode::Resident,
            reservation: None,
        });
        assert!(replaced.open_complete && replaced.project_replaced);
        return;
    }
    applied = h.applied(applied).0;
    let undone = automation::edit_with_running_callback(h, Request::Undo);
    assert_eq!(undone.state.project, before);
    applied = h.applied(applied).0;
    let redone = automation::edit_with_running_callback(h, Request::Redo);
    assert_eq!(&redone.state.project, project);
    h.applied(applied);
    let safety = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 28 });
    assert_eq!(
        safety.device_automation_take_complete.unwrap().progress,
        Progress::CloseSafe
    );
    let path = directory.join("recorded-editor.hex");
    let saved = h.run(Request::SaveNew(path.clone()));
    assert!(saved.save_complete && saved.error.is_none());
    assert_eq!(hex_storage::load(&path).unwrap(), *saved.state.project);

    // Independent authored-Step oracle, calculated from the Main receipts
    // instead of the committed overlay. Compare actual reopened SDK audio.
    let step = |frame, value| AutomationPoint {
        beat: clock.frame_to_beat(frame).unwrap(),
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Step,
    };
    let mut reference = hex_project::Editor::new((*before).clone(), 8).unwrap();
    reference
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: input.target.device(),
                target,
                points: vec![
                    step(0, 0.25),
                    step(point.application.origin.content_frame, 0.75),
                    step(end.application.origin.content_frame, 0.25),
                ],
            },
        ))
        .unwrap();
    let reference_path = directory.join("editor-delivered-steps.hex");
    hex_storage::save_new(&reference_path, reference.project()).unwrap();
    let blocks = usize::try_from(end.application.origin.content_frame / 256 + 8).unwrap();
    assert!(blocks < 128);
    let expected =
        instruments::replay_reopened_instrument(h, &reference_path, input.target.device(), blocks);
    let actual = instruments::replay_reopened_instrument(h, &path, input.target.device(), blocks);
    assert_eq!(expected.len(), actual.len());
    assert!(actual.iter().any(|frame| frame[0] > 2.9 * baseline));
    let error = expected
        .iter()
        .flatten()
        .zip(actual.iter().flatten())
        .map(|(left, right)| (left - right).abs())
        .fold(0.0, f32::max);
    assert!(
        error < 1.0e-6,
        "reopened editor take differs from the Main receipt oracle: {error}"
    );
}

pub(super) fn probe<T>(
    h: &ResidentHarness,
    request: impl FnOnce(mpsc::SyncSender<T>) -> EditorRecordingProbe,
) -> T {
    let (reply, result) = mpsc::sync_channel(1);
    assert!(
        h.editor_recording_probe
            .lock()
            .unwrap()
            .replace(request(reply))
            .is_none()
    );
    result.recv_timeout(Duration::from_secs(2)).unwrap()
}

fn render_until_observation(h: &ResidentHarness, expected: [f32; 2]) -> Observation {
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let mut rendered = Vec::new();
    for _ in 0..40 {
        let start = status.performance_frame.load(Acquire);
        rendered.push((start, instruments::render_completed_block(h)));
        let Some(observation) = probe(h, EditorRecordingProbe::Take) else {
            continue;
        };
        let point = match observation {
            Observation::Delivered(point) | Observation::Restored(point) => point,
            _ => panic!("unexpected editor observation: {observation:?}"),
        };
        let sample = rendered
            .iter()
            .find_map(|(start, pcm)| {
                let index =
                    usize::try_from(point.delivery_performance_frame.checked_sub(*start)?).ok()?;
                pcm.get(index).copied()
            })
            .expect("witness must name one of the rendered Main samples");
        for (got, want) in sample.into_iter().zip(expected) {
            assert!(
                (got - want).abs() < 0.0001,
                "PCM at witness: {sample:?}, expected {expected:?}"
            );
        }
        return observation;
    }
    panic!("signed editor input did not reach the recording reader");
}

fn verify_group_recording(
    h: &mut ResidentHarness,
    input: PluginEditorRecordingInput,
    before: Arc<hex_project::Project>,
    mut applied: u64,
    directory: &std::path::Path,
    baseline: f32,
    case: &str,
) {
    use crate::native_audio::tests::resident_preview::SESSION_RECORDING_OBSERVATIONS as OBSERVATIONS;
    use hex_session::service::DeviceAutomationTakeProgress as Progress;
    use hex_session::service::automation_draft::GroupDraftEvent;

    let device = input.target.device();
    const ID: u64 = 23;
    let started = h.run(Request::StartPluginEditorRecording {
        request_id: ID,
        input,
    });
    assert!(started.error.is_none(), "{:?}", started.error);
    assert_eq!(
        started.device_automation_take_complete.unwrap().progress,
        Progress::Started
    );
    let close = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 27 });
    assert_eq!(
        close.device_automation_take_complete.unwrap().progress,
        Progress::CloseBlocked
    );
    let gate = |name: &str| PathBuf::from(std::env::var_os(name).unwrap());
    let perform_gate = gate("HEX_ORIGINAL_INSTANCE_RELEASE");
    let end_gate = gate("HEX_ORIGINAL_EDITOR_END_RELEASE");
    let second_gate = gate("HEX_ORIGINAL_EDITOR_SECOND_END_RELEASE");
    std::fs::write(&perform_gate, b"perform group").unwrap();
    let actual_rows = || {
        OBSERVATIONS
            .lock()
            .unwrap()
            .iter()
            .filter_map(|observation| {
                let Observation::Grouped(group) = observation else {
                    panic!("group session consumed a single-target observation");
                };
                assert_eq!((group.key, group.context), (input.key, input.context));
                match &group.receipt {
                    Vst3EditorGroupReceipt::Applied(rows) => {
                        let rows: Vec<_> = rows.rows().collect();
                        Some(rows)
                    }
                    _ => None,
                }
            })
            .flatten()
            .collect::<Vec<GroupDraftEvent>>()
    };
    let until = Instant::now() + Duration::from_secs(4);
    while actual_rows().len() < 2 {
        instruments::render_completed_block(h);
        assert!(
            Instant::now() < until,
            "paired editor values did not reach Main"
        );
    }
    let captured = actual_rows();
    assert_eq!(captured.len(), 2);
    assert_eq!(
        captured[0].clock, captured[1].clock,
        "split cohort changed its timestamp"
    );
    assert_eq!((captured[0].parameter, captured[1].parameter), (0, 11));
    assert_eq!(captured[0].application, GroupApplication::Value(0.75));
    assert_eq!(captured[1].application, GroupApplication::Value(0.5));
    let wet = instruments::render_completed_block(h);
    assert!(
        wet.iter()
            .all(|frame| (frame[0] - 6.0 * baseline).abs() < 1.0e-6)
    );

    if case == "group-stop" {
        use hex_storage::automation_draft::{DraftOutcome, DraftReadLimits, DraftReader};
        h.audio.as_mut().unwrap().control.stop();
        let retained = loop {
            h.pump();
            h.render_worker_step();
            if let Ok(event) = h.service.try_event()
                && let Some(completion) = event.device_automation_take_complete.as_ref()
                && completion.request_id == ID
            {
                let Progress::Retained(path) = &completion.progress else {
                    panic!(
                        "priority Stop must keep the original prefix: {:?} {:?}",
                        completion.progress, event.error
                    );
                };
                assert_eq!(event.state.project, before);
                break path.clone();
            }
            assert!(
                Instant::now() < until,
                "priority Stop did not seal its group prefix"
            );
        };
        std::fs::remove_file(perform_gate).unwrap();
        let mut draft = DraftReader::open(
            retained,
            DraftReadLimits {
                max_source_bytes: hex_storage::MAX_PROJECT_DOCUMENT_BYTES as u64,
            },
        )
        .unwrap();
        let mut copied = [None; 3];
        assert_eq!(draft.read_group_events(0, &mut copied).unwrap(), 2);
        assert_eq!(copied, [Some(captured[0]), Some(captured[1]), None]);
        assert_eq!(draft.outcome(), DraftOutcome::Interrupted);
        let close = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 28 });
        assert_eq!(
            close.device_automation_take_complete.unwrap().progress,
            Progress::CloseSafe
        );
        return;
    }
    let staggered = case == "group-split";
    std::fs::write(&end_gate, b"restore first group member").unwrap();
    if staggered {
        while actual_rows().len() < 3 {
            instruments::render_completed_block(h);
            assert!(
                Instant::now() < until,
                "first group release did not reach Main"
            );
        }
        let partially_held = instruments::render_completed_block(h);
        assert!(
            partially_held
                .iter()
                .all(|frame| (frame[0] - 2.0 * baseline).abs() < 1.0e-6)
        );
        std::fs::write(&second_gate, b"restore second group member").unwrap();
    }
    let committed = loop {
        h.pump();
        h.render_worker_step();
        if let Ok(event) = h.service.try_event()
            && let Some(completion) = event.device_automation_take_complete.as_ref()
            && completion.request_id == ID
        {
            assert!(event.error.is_none(), "{:?}", event.error);
            assert_eq!(completion.progress, Progress::Committed);
            break event;
        }
        assert!(
            Instant::now() < until,
            "complete grouped editor take did not publish"
        );
    };
    std::fs::remove_file(perform_gate).unwrap();
    std::fs::remove_file(end_gate).unwrap();
    if staggered {
        std::fs::remove_file(second_gate).unwrap();
    }

    let rows = actual_rows();
    let [first, second, restore_first, restore_second] = rows.as_slice() else {
        panic!("exact paired values and real restorations: {rows:?}");
    };
    assert_eq!((restore_first.parameter, restore_second.parameter), (0, 11));
    assert_eq!(restore_first.sdk_gesture, first.sdk_gesture);
    assert_eq!(restore_second.sdk_gesture, second.sdk_gesture);
    assert_eq!(restore_first.application, GroupApplication::Restored);
    assert_eq!(restore_second.application, GroupApplication::Restored);
    assert_eq!(restore_first.clock != restore_second.clock, staggered);
    let project = &committed.state.project;
    let original = before.device(device).unwrap();
    let current = project.device(device).unwrap();
    assert_eq!(original.state(), current.state());
    assert_eq!(
        original.automation_target(DeviceAutomationTarget::Vst3 { parameter: 23 }),
        current.automation_target(DeviceAutomationTarget::Vst3 { parameter: 23 }),
    );
    let clock =
        hex_engine::PreparedTempoMap::prepare(project.tempo_map().clone(), project.sample_rate())
            .unwrap();
    let step = |frame, value| AutomationPoint {
        beat: clock.frame_to_beat(frame).unwrap(),
        value: AutomationValue::new(value).unwrap(),
        outgoing: AutomationInterpolation::Step,
    };
    let mut reference = hex_project::Editor::new((*before).clone(), 8).unwrap();
    for (value, restore, normalized) in
        [(first, restore_first, 0.75), (second, restore_second, 0.5)]
    {
        let target = DeviceAutomationTarget::Vst3 {
            parameter: value.parameter,
        };
        let lane = current.automation_target(target).unwrap();
        assert_eq!(
            lane.points,
            original.automation_target(target).unwrap().points
        );
        let [span] = lane.touch.as_slice() else {
            panic!("one independent take span");
        };
        assert_eq!(span.start, step(value.clock.content_frame, normalized).beat);
        assert_eq!(span.end, step(restore.clock.content_frame, 0.25).beat);
        assert_eq!(span.steps.len(), 1);
        assert_eq!(span.steps[0].value.get(), normalized);
        reference
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target,
                    points: vec![
                        step(0, 0.25),
                        step(value.clock.content_frame, normalized),
                        step(restore.clock.content_frame, 0.25),
                    ],
                },
            ))
            .unwrap();
    }
    applied = h.applied(applied).0;
    let undone = automation::edit_with_running_callback(h, Request::Undo);
    assert_eq!(undone.state.project, before);
    applied = h.applied(applied).0;
    let redone = automation::edit_with_running_callback(h, Request::Redo);
    assert_eq!(&redone.state.project, project);
    h.applied(applied);
    let close = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 28 });
    assert_eq!(
        close.device_automation_take_complete.unwrap().progress,
        Progress::CloseSafe
    );

    let path = directory.join("recorded-editor-group.hex");
    h.service.submit(Request::SaveNew(path.clone())).unwrap();
    let saved = h.next();
    assert!(
        saved.save_complete && saved.error.is_none(),
        "grouped save: {:?}",
        saved.error
    );
    assert_eq!(hex_storage::load(&path).unwrap(), *saved.state.project);
    let oracle = directory.join("group-delivered-steps.hex");
    // The reference is a private test input. Its production-format encoding
    // and reopen matter here. The captured take above exercises durable Save.
    std::fs::write(&oracle, hex_storage::encode(reference.project()).unwrap()).unwrap();
    let last_restore = restore_first
        .clock
        .content_frame
        .max(restore_second.clock.content_frame);
    // Include the SDK bridge's two 256-frame blocks and one full audible
    // block after both restores have reached Main.
    let blocks = usize::try_from((last_restore + 512).div_ceil(256) + 1).unwrap();
    assert!(blocks < 128);
    // Capture and release have finished. Steady replay still waits on each
    // original SDK block, and there are no live editor receipts to poll.
    let expected = instruments::replay_reopened_instrument_using(
        h,
        &oracle,
        device,
        blocks,
        instruments::render_replay_block,
    );
    let actual = instruments::replay_reopened_instrument_using(
        h,
        &path,
        device,
        blocks,
        instruments::render_replay_block,
    );
    assert_eq!(expected.len(), actual.len());
    assert!(actual.iter().any(|frame| frame[0] > 5.9 * baseline));
    assert!(
        actual[actual.len() - 256..]
            .iter()
            .all(|frame| (frame[0] - baseline).abs() < 1.0e-6)
    );
    assert!(
        expected
            .iter()
            .flatten()
            .zip(actual.iter().flatten())
            .all(|(a, b)| (a - b).abs() < 1.0e-6)
    );
}
