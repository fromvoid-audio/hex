//! Shared coordinator proof; canonical-only foreign fixture grants no SDK authority.
use super::*;
use crate::service::automation_draft::{
    Vst3ApplicationValue, Vst3CaptureTarget, Vst3ParameterApplication,
};
use hex_project::{Command, Created};
use hex_storage::automation_draft::{DraftClock, DraftOutcome, DraftReader};
use std::time::{Duration, Instant};
pub(in crate::service) struct Files(pub(in crate::service) PathBuf);
impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(in crate::service) fn fixture() -> (
    Files,
    Session,
    DeviceAutomationTakeScope,
    DeviceAutomationSource,
) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let files = Files(std::env::temp_dir().join(format!(
        "hex-device-take-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )));
    std::fs::create_dir(&files.0).unwrap();
    let mut session = Session::new(48_000, 8, 4096).unwrap();
    session
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            },
        ))
        .unwrap();
    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([9; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [6; 32],
                info_sha256: [7; 32],
            },
        },
        component: Some(&[42; 12]),
        controller: Some(&[]),
    })
    .unwrap();
    let Created::Device(device) = session
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    let target = DeviceCaptureTarget::Vst3(Vst3CaptureTarget {
        device,
        class: [9; 16],
        parameter: 0,
        binding: hex_lattice_contract::ForeignProcessorBinding {
            root: 9,
            instance: 2,
            graph: 3,
            epoch: 4,
        },
    });
    let scope = DeviceAutomationTakeScope {
        target,
        stamp: DraftProvenance {
            sample_rate: 48_000,
            output_identity: 9,
            project_generation: 0,
            editor_revision: 2,
            audio_revision: 7,
            transport_epoch: 1,
            gesture_serial: 1,
        },
    };
    let source = DeviceAutomationSource {
        target,
        sample_rate: 48_000,
        output_identity: 9,
        audio_revision: 7,
        transport_epoch: 1,
        section_loop: None,
    };
    (files, session, scope, source)
}
pub(in crate::service) fn application(
    scope: DeviceAutomationTakeScope,
    frame: u64,
    value: Vst3ApplicationValue,
) -> Vst3ParameterApplication {
    let DeviceCaptureTarget::Vst3(target) = scope.target else {
        panic!("foreign")
    };
    Vst3ParameterApplication {
        binding: target.binding,
        parameter: target.parameter,
        origin: DraftClock {
            performance_frame: frame + 8,
            content_frame: frame,
            loop_pass: 0,
        },
        value,
    }
}

pub(in crate::service) fn failed_lane_for_test(
    session: &Session,
    scope: DeviceAutomationTakeScope,
    source: DeviceAutomationSource,
    path: &Path,
    terminal: DraftTerminal,
) -> Lane {
    use crate::service::automation_draft::{
        AppliedEvent, tests::injected_failed_writer_with_terminal,
    };
    let DeviceCaptureTarget::Vst3(target) = scope.target else {
        panic!("foreign")
    };
    let writer = hex_storage::automation_draft::DraftWriter::create_with_clock(
        path,
        session.project(),
        hex_storage::automation_draft::DraftTarget::Device {
            device: target.device,
            target: hex_project::DeviceAutomationTarget::Vst3 {
                parameter: target.parameter,
            },
        },
        scope.stamp,
        source.capture_clock(session.project()),
    )
    .unwrap();
    let event = AppliedEvent {
        sequence: 1,
        performance_frame: 8,
        content_frame: 0,
        loop_pass: 0,
        value: hex_project::AutomationValue::new(0.25).unwrap(),
    };
    let outcome = injected_failed_writer_with_terminal(writer, event, terminal);
    let mut lane = Lane::default();
    assert!(
        lane.resolve(
            session,
            None,
            scope.context(),
            SealedGesture {
                scope,
                source,
                bound_context: scope.context(),
                curve: Default::default(),
                defer: false
            },
            outcome
        )
        .is_err()
    );
    lane
}
pub(super) fn poll(
    lane: &mut Lane,
    session: &Session,
    scope: DeviceAutomationTakeScope,
    current: AudioSourceContext,
) -> Step {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let step = lane
            .receive(
                session,
                None,
                current,
                scope,
                &DeviceAutomationTakeAction::Poll,
            )
            .unwrap();
        if !matches!(step, Step::Progress(DeviceAutomationTakeProgress::Pending)) {
            return step;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn failed_lane_retains_original_custody_through_copy_refusal_and_retry() {
    use crate::service::automation_draft::{AppliedEvent, tests::injected_failed_writer};
    let (files, session, scope, mut source) = fixture();
    source.section_loop = Some(hex_project::LoopRegion::new(0, 48000, true).unwrap());
    let DeviceCaptureTarget::Vst3(target) = scope.target else {
        panic!("vst3 target")
    };
    let path = files.0.join("failed.hex-automation-draft");
    let writer = hex_storage::automation_draft::DraftWriter::create_with_clock(
        &path,
        session.project(),
        hex_storage::automation_draft::DraftTarget::Device {
            device: target.device,
            target: hex_project::DeviceAutomationTarget::Vst3 {
                parameter: target.parameter,
            },
        },
        scope.stamp,
        CaptureClock {
            sample_rate: 48000,
            loop_region: source.section_loop,
        },
    )
    .unwrap();
    let event = AppliedEvent {
        sequence: 1,
        performance_frame: 8,
        content_frame: 0,
        loop_pass: 0,
        value: hex_project::AutomationValue::new(0.5).unwrap(),
    };
    let outcome = injected_failed_writer(writer, event);
    assert!(outcome.failure.is_some());
    let original = std::fs::read(&path).unwrap();
    let mut lane = Lane::default();
    assert!(
        lane.resolve(
            &session,
            None,
            scope.context(),
            SealedGesture {
                scope,
                source,
                bound_context: scope.context(),
                curve: Default::default(),
                defer: false
            },
            outcome
        )
        .is_err()
    );
    let retained_source = lane.failed.as_ref().unwrap().source;
    assert!(retained_source.matches(scope));
    assert_eq!(retained_source.section_loop, source.section_loop);
    let current = scope.context();
    assert!(
        lane.receive(
            &session,
            None,
            current,
            scope,
            &DeviceAutomationTakeAction::PollFailedCopy
        )
        .is_err()
    );
    let mut wrong_scope = scope;
    wrong_scope.stamp.gesture_serial += 1;
    let destination = files.0.join("copy.hex-automation-draft");
    std::fs::write(&destination, b"existing").unwrap();
    let start = DeviceAutomationTakeAction::CopyFailed {
        destination: destination.clone(),
        max_events: 1,
    };
    assert!(
        lane.receive(&session, None, current, wrong_scope, &start)
            .is_err()
    );
    lane.failed.as_mut().unwrap().source.transport_epoch += 1;
    assert!(
        lane.receive(&session, None, current, scope, &start)
            .is_err()
    );
    lane.failed.as_mut().unwrap().source = source;
    assert!(
        lane.receive(
            &session,
            None,
            current,
            scope,
            &DeviceAutomationTakeAction::CopyFailed {
                destination: destination.clone(),
                max_events: hex_project::MAX_DEVICE_AUTOMATION_POINTS as u64 + 1
            }
        )
        .is_err()
    );
    assert!(matches!(
        lane.receive(&session, None, current, scope, &start)
            .unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::Pending)
    ));
    assert!(
        lane.receive(&session, None, current, scope, &start)
            .is_err()
    );
    let wait = |lane: &mut Lane| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let result = lane.receive(
                &session,
                None,
                current,
                scope,
                &DeviceAutomationTakeAction::PollFailedCopy,
            );
            if !matches!(
                result,
                Ok(Step::Progress(DeviceAutomationTakeProgress::Pending))
            ) {
                break result;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert!(wait(&mut lane).is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
    let retry = files.0.join("retry.hex-automation-draft");
    let start = DeviceAutomationTakeAction::CopyFailed {
        destination: retry.clone(),
        max_events: 1,
    };
    lane.receive(&session, None, current, scope, &start)
        .unwrap();
    assert!(
        matches!(wait(&mut lane).unwrap(), Step::Progress(DeviceAutomationTakeProgress::Retained(path)) if path == retry)
    );
    assert!(
        lane.receive(
            &session,
            None,
            current,
            scope,
            &DeviceAutomationTakeAction::PollFailedCopy
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        lane.failed.as_ref().unwrap().outcome.retained[0].events(),
        &[event]
    );
    assert!(lane.begin(&session, None, scope, source, &files.0).is_err());
    let reader = DraftReader::open(
        &retry,
        DraftReadLimits {
            max_source_bytes: 64 * 1024,
        },
    )
    .unwrap();
    assert_eq!(reader.outcome(), DraftOutcome::Interrupted);
    assert_eq!(reader.progress().durable_events, 1);

    let key = crate::device_gesture::GestureKey {
        generation: scope.stamp.project_generation,
        token: scope.stamp.gesture_serial,
    };
    let delivered = crate::service::PluginParameterDelivery {
        key,
        context: scope.context(),
        target,
        source,
        sequence: 2,
        application: application(scope, 16, Vst3ApplicationValue::Value(0.75)),
        delivery_performance_frame: 124,
    };
    let mut restored = delivered;
    restored.application = application(scope, 24, Vst3ApplicationValue::Restored);
    let observations = vec![
        crate::service::PluginParameterObservation::Delivered(delivered),
        crate::service::PluginParameterObservation::Restored(restored),
    ];
    assert!(matches!(
        lane.copy_failed_plugin(scope, &destination, 2, observations.clone())
            .unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::Pending)
    ));
    assert!(wait(&mut lane).is_err());
    assert_eq!(std::fs::read(&destination).unwrap(), b"existing");
    let plugin_copy = files.0.join("plugin-retry.hex-automation-draft");
    lane.copy_failed_plugin(scope, &plugin_copy, 2, observations.clone())
        .unwrap();
    let Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy {
        path: copy_path,
        receipt,
    }) = wait(&mut lane).unwrap()
    else {
        panic!("expected verified VST3 copy");
    };
    assert_eq!(copy_path, plugin_copy);
    assert!(
        matches!(lane.inspect_failed_plugin_copy(scope, &observations).unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy { path, receipt: retained }) if path == plugin_copy && retained == receipt)
    );
    lane.copy_failed_plugin(scope, &destination, 2, observations.clone())
        .unwrap();
    assert!(wait(&mut lane).is_err());
    assert!(
        matches!(lane.inspect_failed_plugin_copy(scope, &observations).unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::VerifiedCopy { path, receipt: retained }) if path == plugin_copy && retained == receipt)
    );
    let copied = DraftReader::open(
        &plugin_copy,
        DraftReadLimits {
            max_source_bytes: 65536,
        },
    )
    .unwrap();
    assert_eq!(copied.progress().durable_events, 2);
    assert_eq!(
        copied.outcome(),
        DraftOutcome::Finished(restored.application.origin)
    );
    drop(copied);
    let limits = DraftReadLimits {
        max_source_bytes: 65536,
    };
    receipt.verify_on_control(&plugin_copy, limits, 2).unwrap();
    let mut damaged = std::fs::read(&plugin_copy).unwrap();
    damaged.push(0);
    std::fs::write(&plugin_copy, damaged).unwrap();
    assert!(receipt.verify_on_control(&plugin_copy, limits, 2).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        lane.failed.as_ref().unwrap().outcome.retained[0].events(),
        &[event]
    );
}
#[test]
fn foreign_take_uses_one_worker_and_prepares_one_class_bound_history_edit() {
    let (files, mut session, scope, source) = fixture();
    let mut lane = Lane::default();
    assert!(
        lane.begin(
            &session,
            None,
            scope,
            DeviceAutomationSource {
                transport_epoch: 2,
                ..source
            },
            &files.0
        )
        .is_err()
    );
    assert!(std::fs::read_dir(&files.0).unwrap().next().is_none());
    assert!(matches!(
        lane.begin(&session, None, scope, source, &files.0).unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::Started)
    ));
    assert!(lane.begin(&session, None, scope, source, &files.0).is_err());
    let native = hex_engine::native_parameter_input_target(
        session.project(),
        session.project().main_devices()[0].id(),
        hex_project::DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    let native_scope = DeviceAutomationTakeScope {
        target: native.into(),
        ..scope
    };
    assert!(
        lane.begin(
            &session,
            None,
            native_scope,
            DeviceAutomationSource {
                target: native.into(),
                ..source
            },
            &files.0
        )
        .is_err()
    );
    let foreign = application(scope, 8, Vst3ApplicationValue::Value(0.25));
    let batch = Arc::from([(1, foreign)]);
    let stale = DeviceAutomationTakeScope {
        stamp: DraftProvenance {
            gesture_serial: 2,
            ..scope.stamp
        },
        ..scope
    };
    assert!(
        lane.receive(
            &session,
            None,
            scope.context(),
            stale,
            &DeviceAutomationTakeAction::AppendVst3(Arc::clone(&batch))
        )
        .is_err()
    );
    assert!(
        lane.receive(
            &session,
            None,
            scope.context(),
            scope,
            &DeviceAutomationTakeAction::Append(Arc::from([]))
        )
        .is_err()
    );
    assert!(matches!(
        lane.receive(
            &session,
            None,
            scope.context(),
            scope,
            &DeviceAutomationTakeAction::AppendVst3(batch)
        )
        .unwrap(),
        Step::Progress(DeviceAutomationTakeProgress::Appended)
    ));
    lane.receive(
        &session,
        None,
        scope.context(),
        scope,
        &DeviceAutomationTakeAction::FinishVst3(application(
            scope,
            16,
            Vst3ApplicationValue::Restored,
        )),
    )
    .unwrap();
    let Step::Commit(command, path) = poll(&mut lane, &session, scope, scope.context()) else {
        panic!("commit")
    };
    assert!(!lane.busy());
    let DeviceCaptureTarget::Vst3(target) = scope.target else {
        panic!("target")
    };
    assert!(
        matches!((command.as_ref()).as_automation(), Some(hex_project::AutomationCommand::SpliceDeviceAutomationTouch {device,vst3_class:Some(class),..}) if *device==target.device && *class==target.class)
    );
    let before = session.project().clone();
    session.editor.execute(*command).unwrap();
    let after = session.project().clone();
    assert_ne!(before, after);
    assert!(session.editor.undo());
    assert_eq!(session.project(), &before);
    assert!(session.editor.redo());
    assert_eq!(session.project(), &after);
    let reopened = hex_storage::decode(&hex_storage::encode(session.project()).unwrap()).unwrap();
    assert_eq!(&reopened, session.project());
    assert!(path.exists());
}
#[test]
fn interrupted_or_replaced_foreign_source_retains_its_original_draft() {
    for interrupt in [false, true] {
        let (files, session, scope, source) = fixture();
        let mut lane = Lane::default();
        lane.begin(&session, None, scope, source, &files.0).unwrap();
        lane.receive(
            &session,
            None,
            scope.context(),
            scope,
            &DeviceAutomationTakeAction::AppendVst3(Arc::from([(
                1,
                application(scope, 8, Vst3ApplicationValue::Value(0.5)),
            )])),
        )
        .unwrap();
        let current = AudioSourceContext {
            editor_revision: 3,
            ..scope.context()
        };
        if interrupt {
            let _ = lane.interrupt_if_source_changed(current);
        } else {
            lane.receive(
                &session,
                None,
                scope.context(),
                scope,
                &DeviceAutomationTakeAction::FinishVst3(application(
                    scope,
                    16,
                    Vst3ApplicationValue::Restored,
                )),
            )
            .unwrap();
        }
        let Step::Progress(DeviceAutomationTakeProgress::Retained(path)) =
            poll(&mut lane, &session, scope, current)
        else {
            panic!("retained")
        };
        let reader = DraftReader::open(
            &path,
            DraftReadLimits {
                max_source_bytes: 64 * 1024,
            },
        )
        .unwrap();
        assert_eq!(reader.provenance(), scope.stamp);
        assert_eq!(reader.source(), session.project());
        if !interrupt {
            assert!(matches!(reader.outcome(), DraftOutcome::Finished(_)));
        }
        assert!(!lane.busy());
    }
}

#[test]
fn group_delivery_seals_through_the_same_lane_and_never_offers_half_an_edit() {
    use crate::service::automation_draft::{GroupApplication, Vst3GroupTarget};
    use DeviceAutomationTakeAction as Action;
    use DeviceAutomationTakeProgress as Progress;
    let (files, mut session, mut scope, mut source) = fixture();
    let DeviceCaptureTarget::Vst3(original) = scope.target else {
        panic!("vst3");
    };
    let draft = Vst3GroupTarget::new(original.device, original.class, &[0, 11]).unwrap();
    let group = Vst3GroupCaptureTarget {
        draft,
        binding: original.binding,
    };
    scope.target = DeviceCaptureTarget::Vst3Group(group);
    source.target = scope.target;
    let current = scope.context();
    let row = |ordinal: u64, parameter, sdk_gesture, application| GroupDraftEvent {
        ordinal,
        parameter,
        sdk_sequence: 30 + ordinal,
        sdk_gesture,
        clock: DraftClock {
            performance_frame: ordinal + 24,
            content_frame: ordinal,
            loop_pass: 0,
        },
        application,
    };
    let rows = [
        row(1, 0, 10, GroupApplication::Value(0.25)),
        row(2, 11, 11, GroupApplication::Value(0.75)),
        row(3, 0, 10, GroupApplication::Restored),
        row(4, 11, 11, GroupApplication::Restored),
    ];
    let original_state = session.project().clone();
    let mut lane = Lane::default();
    let mut wrong = scope;
    let mut wrong_group = group;
    wrong_group.binding.root += 1;
    wrong.target = DeviceCaptureTarget::Vst3Group(wrong_group);
    let wrong_source = DeviceAutomationSource {
        target: wrong.target,
        ..source
    };
    assert!(
        lane.begin(&session, None, wrong, wrong_source, &files.0)
            .is_err()
    );
    assert!(lane.close_safe());

    for complete in [false, true] {
        assert!(matches!(
            lane.begin(&session, None, scope, source, &files.0).unwrap(),
            Step::Progress(Progress::Started)
        ));
        assert!(!lane.close_safe());
        let count = if complete { 4 } else { 3 };
        let receive =
            |lane: &mut Lane, action: &Action| lane.receive(&session, None, current, scope, action);
        let path = lane.path().unwrap().to_owned();
        assert!(matches!(
            receive(
                &mut lane,
                &Action::AppendVst3Group(Arc::from(&rows[..count]))
            )
            .unwrap(),
            Step::Progress(Progress::Appended)
        ));
        assert!(receive(&mut lane, &Action::FinishVst3Group(rows[0].clock)).is_err());
        let terminal = if complete {
            Action::FinishVst3Group(rows[3].clock)
        } else {
            Action::Interrupt
        };
        assert!(matches!(
            receive(&mut lane, &terminal).unwrap(),
            Step::Progress(Progress::Sealing)
        ));
        assert!(!lane.close_safe());
        let step = poll(&mut lane, &session, scope, current);
        assert!(lane.close_safe());
        if complete {
            let Step::Commit(command, committed_path) = step else {
                panic!("both restorations must commit");
            };
            assert_eq!(path, committed_path);
            assert!(
                matches!((command.as_ref()).as_automation(), Some(hex_project::AutomationCommand::SpliceVst3AutomationTouchGroup {lanes, ..}) if lanes.iter().map(|(id, _)| *id).eq([0, 11]))
            );
            session.editor.execute(*command).unwrap();
            assert_ne!(session.project(), &original_state);
            assert!(session.editor.undo());
            assert_eq!(session.project(), &original_state);
        } else {
            assert!(
                matches!(step, Step::Progress(Progress::Retained(retained)) if retained == path)
            );
            let mut read = DraftReader::open(
                path,
                DraftReadLimits {
                    max_source_bytes: 65_536,
                },
            )
            .unwrap();
            let mut recovered = [None; 4];
            assert_eq!(read.read_group_events(0, &mut recovered).unwrap(), 3);
            assert_eq!(
                &recovered[..3],
                &[Some(rows[0]), Some(rows[1]), Some(rows[2])]
            );
            assert_eq!(read.outcome(), DraftOutcome::Interrupted);
            assert!(read.into_completed_group().is_err());
            assert_eq!(session.project(), &original_state);
        }
    }

    // A caller cannot claim a complete group using just one actual release.
    // The shared writer still owns every admitted row and blocks close after
    // the false terminal is refused.
    lane.begin(&session, None, scope, source, &files.0).unwrap();
    let path = lane.path().unwrap().to_owned();
    let receive =
        |lane: &mut Lane, action: &Action| lane.receive(&session, None, current, scope, action);
    assert!(matches!(
        receive(&mut lane, &Action::AppendVst3Group(Arc::from(&rows[..3]))).unwrap(),
        Step::Progress(Progress::Appended)
    ));
    assert!(matches!(
        receive(&mut lane, &Action::FinishVst3Group(rows[2].clock)).unwrap(),
        Step::Progress(Progress::Sealing)
    ));
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match receive(&mut lane, &Action::Poll) {
            Ok(Step::Progress(Progress::Pending)) => {
                assert!(Instant::now() < deadline);
                crate::test_wait::pause();
            }
            Err(reason) => {
                assert!(reason.contains("incomplete"));
                break;
            }
            _ => panic!("an incomplete group cannot reach publication"),
        }
    }
    assert!(!lane.close_safe());
    let failed = lane.failed_outcome(scope).unwrap();
    assert_eq!(failed.progress.durable_events, 3);
    assert_eq!(failed.progress.durable_terminal, None);
    assert_eq!(failed.path, path);
    assert_eq!(session.project(), &original_state);
}

#[test]
fn deferred_poll_queues_multiple_native_touches_and_commits_in_order() {
    check_deferred_touches(None);
}

#[test]
fn repeated_deferred_touches_preserve_earlier_automation() {
    check_deferred_touches(Some(48_000));
    check_deferred_touches(Some(12_000));
}

fn check_deferred_touches(repeat_at: Option<u64>) {
    use hex_engine::{NativeParameterApplication, NativeTransientOperation, NativeTransientValue};
    use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, HostGain};
    use hex_project::Command;

    let files = Files(std::env::temp_dir().join(format!(
        "hex-deferred-native-touches-{repeat_at:?}-{}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&files.0);
    std::fs::create_dir(&files.0).unwrap();
    let mut session = Session::new(48_000, 16, 4096).unwrap();
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let hex_project::Created::Device(device) = session
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("utility device");
    };
    let original_project = session.project().clone();
    let input_gain = hex_engine::native_parameter_input_target(
        session.project(),
        device,
        DeviceAutomationTarget::HostInputGain,
    )
    .unwrap();
    let output_gain = hex_engine::native_parameter_input_target(
        session.project(),
        device,
        DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    let base_context = AudioSourceContext {
        project_generation: 1,
        editor_revision: 1,
    };
    let make_scope = |target, serial| DeviceAutomationTakeScope {
        target: DeviceCaptureTarget::Native(target),
        stamp: DraftProvenance {
            sample_rate: 48_000,
            output_identity: 1,
            project_generation: base_context.project_generation,
            editor_revision: base_context.editor_revision,
            audio_revision: 2,
            transport_epoch: 1,
            gesture_serial: serial,
        },
    };
    let make_source = |scope: DeviceAutomationTakeScope| DeviceAutomationSource {
        sample_rate: 48_000,
        output_identity: 1,
        audio_revision: 2,
        transport_epoch: 1,
        target: scope.target,
        section_loop: None,
    };

    let second = if repeat_at.is_some() {
        input_gain
    } else {
        output_gain
    };
    let scopes = [make_scope(input_gain, 1), make_scope(second, 2)];
    let mut lane = Lane::default();
    let later = HostGain::from_db(-3.0).unwrap();
    let start2 = repeat_at.unwrap_or(24_000);
    for (scope, target, start, value) in [
        (
            scopes[0],
            input_gain,
            0,
            NativeTransientValue::HostInputGain(HostGain::from_db(-6.0).unwrap()),
        ),
        (
            scopes[1],
            second,
            start2,
            if repeat_at.is_some() {
                NativeTransientValue::HostInputGain(later)
            } else {
                NativeTransientValue::HostOutputGain(later)
            },
        ),
    ] {
        lane.begin(&session, None, scope, make_source(scope), &files.0)
            .unwrap();
        let app = NativeParameterApplication {
            identity: target.identity(),
            operation: NativeTransientOperation::Set(value),
            arrangement_frame: start,
            performance_frame: start,
            loop_pass: 0,
            remaining_latency_frames: 0,
        };
        let end = NativeParameterApplication {
            identity: target.identity(),
            operation: NativeTransientOperation::Clear(target.target()),
            arrangement_frame: start + 24_000,
            performance_frame: start + 24_000,
            loop_pass: 0,
            remaining_latency_frames: 0,
        };
        lane.receive(
            &session,
            None,
            base_context,
            scope,
            &DeviceAutomationTakeAction::Append(Arc::from([(1, app)])),
        )
        .unwrap();
        lane.receive(
            &session,
            None,
            base_context,
            scope,
            &DeviceAutomationTakeAction::Finish(end),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match lane
                .receive(
                    &session,
                    None,
                    base_context,
                    scope,
                    &DeviceAutomationTakeAction::PollDeferred,
                )
                .unwrap()
            {
                Step::Progress(DeviceAutomationTakeProgress::Pending) => {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                Step::Progress(DeviceAutomationTakeProgress::Deferred) => break,
                _ => panic!("expected Deferred progress"),
            }
        }

        assert!(!lane.busy(), "deferred touch must free the active slot");
        assert!(!lane.close_safe(), "pending drafts must block close");
        assert_eq!(session.project(), &original_project);
    }
    let mut first = None;
    let map = original_project.tempo_map();
    for (i, scope) in scopes.into_iter().enumerate() {
        let context = AudioSourceContext {
            editor_revision: base_context.editor_revision + i as u64,
            ..base_context
        };
        let Step::Commit(cmd, _) = lane
            .receive(
                &session,
                None,
                context,
                scope,
                &DeviceAutomationTakeAction::CommitDeferred,
            )
            .unwrap()
        else {
            panic!("expected deferred commit")
        };
        session.editor.execute(*cmd).unwrap();
        let authored = session
            .project()
            .device(device)
            .unwrap()
            .automation_target(DeviceAutomationTarget::HostInputGain)
            .unwrap();
        let at = |frame| {
            authored
                .value_at(map.frame_to_beat(frame).unwrap())
                .unwrap()
        };
        if let Some(early) = first {
            assert_eq!(
                early,
                at(6_000),
                "a later touch must preserve earlier movement"
            );
            if let Some(start) = repeat_at {
                assert_ne!(early, at(start + 3_000));
                assert_eq!(at(start + 3_000), at(start + 21_000));
                assert_ne!(at(start + 3_000), at(start + 30_000));
                if start > 24_000 {
                    assert_eq!(at(36_000), at(start + 30_000));
                    assert_ne!(early, at(36_000));
                }
            }
        } else {
            first = Some(at(6_000));
        }
    }
    assert!(lane.close_safe());
    let committed = session.project().clone();
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(&committed).unwrap()).unwrap(),
        committed
    );
    assert!(session.editor.undo());
    assert!(session.editor.undo());
    assert_eq!(session.project(), &original_project);
    assert!(session.editor.redo());
    assert!(session.editor.redo());
    assert_eq!(session.project(), &committed);
}

#[test]
fn interrupt_if_source_changed_clears_stale_failed_and_reports_retained_deferred_takes() {
    let (files, session, scope, source) = fixture();
    let mut lane = failed_lane_for_test(
        &session,
        scope,
        source,
        &files.0.join("failed-take.draft"),
        DraftTerminal::Interrupted,
    );
    let path = files.0.join("deferred-take.draft");
    lane.deferred.push_back(DeferredCommit {
        scope,
        edit: TakeEdit::Splice(Box::new(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "deferred".into(),
            },
        ))),
        path: path.clone(),
    });
    assert!(!lane.close_safe());

    // Same project generation keeps both failed and deferred entries intact.
    let same_gen = AudioSourceContext {
        project_generation: scope.stamp.project_generation,
        editor_revision: scope.stamp.editor_revision + 1,
    };
    assert!(lane.interrupt_if_source_changed(same_gen).is_empty());
    assert!(!lane.close_safe());

    // New project generation clears stale failed state and reports Retained(path) for deferred.
    let next_gen = AudioSourceContext {
        project_generation: scope.stamp.project_generation + 1,
        editor_revision: 0,
    };
    let retained = lane.interrupt_if_source_changed(next_gen);
    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0].progress,
        DeviceAutomationTakeProgress::Retained(path)
    );
    assert!(lane.close_safe());
}
#[test]
fn mixed_latch_writers_keep_independent_delivery_and_seal_before_publish() {
    use DeviceAutomationTakeAction as Action;
    use DeviceAutomationTakeProgress as Progress;
    let (files, session, plugin, source) = fixture();
    let device = session.project().main_devices()[0].id();
    let target = hex_engine::native_parameter_input_target(
        session.project(),
        device,
        hex_project::DeviceAutomationTarget::HostOutputGain,
    )
    .unwrap();
    let native = DeviceAutomationTakeScope {
        target: target.into(),
        stamp: DraftProvenance {
            gesture_serial: 2,
            ..plugin.stamp
        },
    };
    let mut lane = Lane::default();
    lane.begin_latch(&session, None, plugin, source, &files.0)
        .unwrap();
    let native_source = DeviceAutomationSource {
        target: native.target,
        ..source
    };
    lane.begin_latch(&session, None, native, native_source, &files.0)
        .unwrap();
    assert!(
        lane.begin_latch(&session, None, plugin, source, &files.0)
            .is_err()
    );
    let mut send = |scope, action| {
        lane.receive(&session, None, plugin.context(), scope, &action)
            .unwrap()
    };
    assert!(matches!(
        send(
            plugin,
            Action::AppendVst3(Arc::from([(
                1,
                application(plugin, 128, Vst3ApplicationValue::Value(0.75))
            )]))
        ),
        Step::Progress(Progress::Appended)
    ));
    assert!(matches!(
        send(
            plugin,
            Action::FinishVst3(application(plugin, 256, Vst3ApplicationValue::Restored))
        ),
        Step::Progress(Progress::Sealing)
    ));
    let deadline = Instant::now() + Duration::from_secs(1);
    while !matches!(
        send(plugin, Action::Poll),
        Step::Progress(Progress::Deferred)
    ) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(matches!(
        send(native, Action::Abort(DraftAbortReason::Cancelled)),
        Step::Progress(Progress::Sealing)
    ));
    while !matches!(
        send(native, Action::Poll),
        Step::Progress(Progress::Retained(_))
    ) {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(matches!(
        send(plugin, Action::CommitDeferred),
        Step::Commit(_, _)
    ));
    assert!(lane.close_safe());
}
