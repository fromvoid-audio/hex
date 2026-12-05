//! Actual Root admission and late close around original worker result delivery.
use super::super::tests::{dispose, root, source_reservation, start};
use super::*;
use crate::prepared::NativeControlError;
use std::time::{Duration, Instant};

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn admitted_sequenced_capture_survives_close_during_admission() {
    use super::super::endpoints::NativeEndpointBank;
    use crate::plugin_worker::NativeWorkerParameterProgress;
    use hex_lattice::{foreign::ForeignProcessorNode, foreign::ForeignProcessors};

    if std::env::var_os("HEX_SEQUENCED_CLOSE_DRIVER").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("HEX_SEQUENCED_CLOSE_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "92")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    let (identity, prepared, configuration) = {
        let work = lock(&root.work);
        let Some(Owner::Effect(owner)) = work.sources.cells[0].owner.as_ref() else {
            panic!("actual effect")
        };
        (
            owner.identity(),
            owner.prepared(),
            owner.configuration().clone(),
        )
    };
    let loan = root.loan_native_endpoint(binding).unwrap();
    let mut bank = NativeEndpointBank::new().unwrap();
    assert!(bank.install(binding.root, loan).is_ok());
    let input = root
        .begin_native_parameter_change(binding, 0, 0.5, false)
        .unwrap();
    let node = ForeignProcessorNode {
        owner: identity.owner(),
        device_id: identity.device_id(),
        device_type: configuration.type_id(),
        sample_rate: 48_000,
        configuration: &configuration,
        prepared,
        automation: None,
        bypassed: false,
        input_gain: 1.0,
        output_gain: 1.0,
    };
    bank.begin_rendering(8).unwrap();
    bank.process_segment(node, 0, &mut [[0.5, -0.25]; 8], None)
        .unwrap();
    bank.finish_rendering(true).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match root.poll_native_parameter_change(binding, &input) {
            Ok(NativeWorkerParameterProgress::Processed(_)) => break,
            Ok(NativeWorkerParameterProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => {}
            other => panic!("parameter terminal: {other:?}"),
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(1));
    }
    let request = root
        .sequenced_capture_admission(binding, &input, || root.close())
        .unwrap();
    assert!(!request.original_worker_released_on_control());
    assert!(
        root.poll_capture_after_parameter(binding, &request)
            .is_err()
    );
    bank.request_epoch_return();
    assert!(
        root.ingest_native_endpoint(bank.take_requested(0).unwrap())
            .is_ok()
    );
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(returned.cleanup_error.is_none());
    assert!(matches!(returned.disposal, PreparationDisposal::Reaped(_)));
    assert!(request.original_worker_released_on_control());
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn admitted_parameter_hold_survives_close_during_admission() {
    parameter_close_admission(true);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn admitted_parameter_point_survives_close_during_admission() {
    parameter_close_admission(false);
}

fn parameter_close_admission(hold: bool) {
    if std::env::var_os("HEX_HOLD_CLOSE_ADMISSION_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_HOLD_CLOSE_ADMISSION_DRIVER", "1")
            .env(
                "HEX_ORIGINAL_INSTANCE_VARIANT",
                if hold { "144" } else { "92" },
            )
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let token = loop {
        let result = if hold {
            root.parameter_hold_admission(
                binding,
                NativeParameterHold::Begin {
                    id: 7,
                    normalized: 0.75,
                },
                || root.close(),
            )
        } else {
            root.parameter_change_admission(binding, 0, 0.75, false, || root.close())
        };
        match result {
            Ok(token) => break token,
            Err(NativeControlError::PreparationBusy | NativeControlError::ParameterMailboxBusy) => {
            }
            Err(reason) => panic!("admitted parameter token was lost: {reason}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    let (source, operation, parameter) = token.delivery_identity().unwrap();
    assert_eq!(source, binding);
    assert_ne!(operation, 0);
    assert_eq!(parameter, if hold { 7 } else { 0 });
    assert!(!token.original_worker_released_on_control());
    assert!(
        root.begin_native_parameter_change(binding, parameter, 0.25, false)
            .is_err()
    );
    assert!(root.poll_native_parameter_change(binding, &token).is_err());
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(returned.cleanup_error.is_none());
    assert!(matches!(returned.disposal, PreparationDisposal::Reaped(_)));
    assert!(token.original_worker_released_on_control());
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn admitted_controller_query_survives_close_during_admission() {
    use hex_plugin_host::protocol::ParameterPageQuery;
    if std::env::var_os("HEX_CLOSE_ADMISSION_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_CLOSE_ADMISSION_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "91")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    let until = Instant::now() + Duration::from_secs(3);
    let request = loop {
        match root
            .controller_query_admission(binding, ParameterPageQuery::default(), || root.close())
        {
            Ok(request) => break request,
            Err(
                NativeControlError::PreparationBusy | NativeControlError::ControllerMailboxBusy,
            ) => {}
            Err(reason) => panic!("admitted controller token was lost: {reason}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    assert!(!request.original_worker_released_on_control());
    assert!(
        root.poll_native_controller_query(binding, &request)
            .is_err()
    );
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(
        matches!(
            returned.error,
            None | Some(hex_plugin_host::Error::Cancelled)
        ),
        "unexpected retirement error: {:?}",
        returned.error
    );
    assert!(returned.cleanup_error.is_none());
    assert!(matches!(returned.disposal, PreparationDisposal::Reaped(_)));
    assert!(request.original_worker_released_on_control());
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_root_controller_query_requires_original_worker_and_suppresses_late_close() {
    use crate::plugin_worker::NativeWorkerControllerProgress;
    use hex_plugin_host::protocol::ParameterPageQuery;
    if std::env::var_os("HEX_ROOT_CONTROLLER_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_ROOT_CONTROLLER_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "91")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    assert!(
        root.begin_native_controller_query(binding, ParameterPageQuery::default())
            .is_err()
    );
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    assert!(
        root.begin_native_controller_query(binding, ParameterPageQuery::default())
            .is_err()
    );
    root.start_native_effect(binding).unwrap();
    assert!(
        root.begin_native_controller_query(
            Binding {
                epoch: binding.epoch + 1,
                ..binding
            },
            ParameterPageQuery::default()
        )
        .is_err()
    );
    {
        let _work = root.work.try_lock().unwrap();
        assert!(matches!(
            root.begin_native_controller_query(binding, ParameterPageQuery::default()),
            Err(NativeControlError::PreparationBusy)
        ));
    }
    let request = root
        .begin_native_controller_query(binding, ParameterPageQuery::default())
        .unwrap();
    assert!(
        root.begin_native_controller_query(binding, ParameterPageQuery::default())
            .is_err()
    );
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        let result = root.with_live_capture(binding, |owner| {
            let Owner::Effect(owner) = owner else {
                panic!("original unsplit worker");
            };
            let result = owner.poll_controller_query(&request)?;
            if let NativeWorkerControllerProgress::Page(page) = &result {
                assert_eq!(page.as_slice()[0].id, 7);
                assert_eq!(page.as_slice()[0].normalized, 0.25);
                root.close();
            }
            Ok(result)
        });
        match result {
            Err(NativeControlError::Failed(ref reason))
                if reason == "native capture source is closing" =>
            {
                break;
            }
            Ok(NativeWorkerControllerProgress::Pending) => {}
            _ => panic!("close must suppress actual controller data"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    assert!(
        root.poll_native_controller_query(binding, &request)
            .is_err()
    );
    drop(request);
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(returned.error.is_none() && returned.cleanup_error.is_none());
    assert!(
        matches!(returned.disposal, PreparationDisposal::Reaped(retired) if retired.status.success())
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_root_live_capture_refuses_pending_stale_and_close_after_result() {
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    assert!(root.begin_live_native_capture(binding).is_err());
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    assert!(
        root.begin_live_native_capture(binding).is_err(),
        "Prepared has no joining worker"
    );
    root.start_native_effect(binding).unwrap();
    assert!(
        root.begin_live_native_capture(Binding {
            epoch: binding.epoch + 1,
            ..binding
        })
        .is_err()
    );
    {
        let _work = root.work.try_lock().unwrap();
        assert!(matches!(
            root.begin_live_native_capture(binding),
            Err(NativeControlError::PreparationBusy)
        ));
    }
    let request = root.begin_live_native_capture(binding).unwrap();
    assert!(root.begin_live_native_capture(binding).is_err());
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        let result = root.with_live_capture(binding, |owner| {
            let Owner::Effect(owner) = owner else {
                panic!("original unsplit effect");
            };
            let result = owner.poll_state_capture(&request)?;
            if matches!(result, NativeWorkerCaptureProgress::Captured(_)) {
                root.close();
            }
            Ok(result)
        });
        match result {
            Err(NativeControlError::Failed(ref reason))
                if reason == "native capture source is closing" =>
            {
                break;
            }
            Ok(NativeWorkerCaptureProgress::Pending) => {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            _ => panic!("close must suppress the actual completed result"),
        }
    }
    assert!(root.poll_live_native_capture(binding, &request).is_err());
    drop(request);
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(returned.error.is_none() && returned.cleanup_error.is_none());
    assert!(
        matches!(returned.disposal, PreparationDisposal::Reaped(retired) if retired.status.success())
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_root_live_capture_sdk_refusal_retains_confirmed_state_and_disposal() {
    if std::env::var_os("HEX_ROOT_CAPTURE_REFUSAL_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env("HEX_ROOT_CAPTURE_REFUSAL_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "69")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    let confirmed = root.native_source_prepared_state(binding).unwrap();
    let request = root.begin_live_native_capture(binding).unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match root.poll_live_native_capture(binding, &request) {
            Ok(NativeWorkerCaptureProgress::Failed) => break,
            Ok(NativeWorkerCaptureProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            _ => panic!("SDK refusal must not provide captured state"),
        }
    }
    assert_eq!(root.native_source_prepared_state(binding), Some(confirmed));
    drop(request);
    assert!(root.retire_native_source(binding));
    dispose(&root, binding);
    let returned = root.recover_native_source(binding).unwrap();
    assert!(matches!(
        returned.error,
        Some(hex_plugin_host::Error::Worker(6))
    ));
    assert!(
        matches!(returned.disposal, PreparationDisposal::Reaped(retired) if !retired.status.success() && retired.terminal.is_none())
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn live_recovery_receipt_survives_close_after_consumption() {
    use hex_plugin_host::protocol::ParameterEditKind;
    use std::cell::Cell;
    if std::env::var_os("HEX_LIVE_RECOVERY_CLOSE_DRIVER").is_none() {
        let temp_dir = crate::test_temp::TestTempDir::new("hex-live-recovery-close");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("HEX_LIVE_RECOVERY_CLOSE_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "116")
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", temp_dir.join("release"))
            .env("HEX_ORIGINAL_INSTANCE_TRACE", temp_dir.join("trace"))
            .output()
            .unwrap();
        drop(temp_dir);
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"emit",
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let mut receipts = Vec::new();
    loop {
        let closed = Cell::new(false);
        let result = root.recovery_edits_admission(binding, true, |batch| {
            if batch.as_ref().is_some_and(|batch| {
                batch
                    .edits
                    .as_slice()
                    .iter()
                    .any(|edit| edit.kind == ParameterEditKind::End)
            }) {
                closed.set(true);
                root.close();
            }
        });
        match result {
            Ok(Some(batch)) => {
                if closed.get() {
                    assert!(!batch.edits.as_slice().is_empty());
                }
                receipts.extend_from_slice(batch.edits.as_slice());
                if closed.get() {
                    break;
                }
            }
            Ok(None)
            | Err(NativeControlError::PreparationBusy | NativeControlError::EditObservationBusy) => {
            }
            Err(reason) => panic!("live recovery receipt was lost: {reason}"),
        }
        assert!(Instant::now() < until, "original edit receipts must arrive");
        std::thread::yield_now();
    }
    assert_eq!(receipts.len(), 14);
    for (index, edit) in receipts.iter().enumerate() {
        let expected = match index {
            0 => (ParameterEditKind::Begin, 0.0),
            13 => (ParameterEditKind::End, 0.0),
            _ => (ParameterEditKind::Perform, 0.75),
        };
        assert_eq!(
            (edit.sequence, edit.gesture, edit.id),
            (index as u64 + 1, 1, 7)
        );
        assert_eq!((edit.kind, edit.normalized), expected);
    }
    dispose(&root, binding);
    let retired = root.recover_native_source(binding).unwrap();
    assert!(retired.cleanup_error.is_none());
    assert!(matches!(retired.disposal, PreparationDisposal::Reaped(_)));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn live_parameter_receipt_survives_close_after_consumption() {
    use hex_plugin_host::protocol::ParameterEditKind;
    use std::cell::Cell;
    if std::env::var_os("HEX_LIVE_PARAMETER_CLOSE_DRIVER").is_none() {
        let temp_dir = crate::test_temp::TestTempDir::new("hex-live-parameter-close");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("HEX_LIVE_PARAMETER_CLOSE_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "116")
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", temp_dir.join("release"))
            .env("HEX_ORIGINAL_INSTANCE_TRACE", temp_dir.join("trace"))
            .output()
            .unwrap();
        drop(temp_dir);
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"emit",
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    let batch = loop {
        let closed = Cell::new(false);
        let result = root.parameter_edits_admission(binding, |batch| {
            if batch
                .as_ref()
                .is_some_and(|batch| !batch.as_slice().is_empty())
            {
                closed.set(true);
                root.close();
            }
        });
        match result {
            Ok(Some(batch)) if closed.get() => break batch,
            Ok(_)
            | Err(NativeControlError::PreparationBusy | NativeControlError::EditObservationBusy) => {
            }
            Err(reason) => panic!("live parameter receipt was lost: {reason}"),
        }
        assert!(Instant::now() < until, "original edit receipt must arrive");
        std::thread::yield_now();
    };
    let first = &batch.as_slice()[0];
    assert_eq!(
        (first.sequence, first.gesture, first.id, first.kind),
        (1, 1, 7, ParameterEditKind::Begin)
    );
    dispose(&root, binding);
    let retired = root.recover_native_source(binding).unwrap();
    assert!(retired.cleanup_error.is_none());
    assert!(matches!(retired.disposal, PreparationDisposal::Reaped(_)));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn admitted_stopped_edit_survives_source_revocation_and_racing_close() {
    use super::super::endpoints::NativeEndpointBank;
    use crate::plugin_worker::StoppedEditProgress;
    use hex_plugin_host::protocol::ParameterEditKind;
    if std::env::var_os("HEX_STOPPED_EDIT_ROOT_CHILD").is_none() {
        let temp_dir = crate::test_temp::TestTempDir::new("hex-stopped-edit-root");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env("HEX_STOPPED_EDIT_ROOT_CHILD", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "116")
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", temp_dir.join("release"))
            .env("HEX_ORIGINAL_INSTANCE_TRACE", temp_dir.join("trace"))
            .output()
            .unwrap();
        drop(temp_dir);
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let root = root();
    root.configure_native_sources(1, source_reservation())
        .unwrap();
    let binding = start(&root);
    root.complete_native_source(
        binding,
        Some(hex_plugin_host::protocol::PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        }),
    )
    .unwrap();
    root.start_native_effect(binding).unwrap();
    let endpoint = root.loan_native_endpoint(binding).unwrap();
    let mut bank = NativeEndpointBank::new().unwrap();
    assert!(bank.install(binding.root, endpoint).is_ok());
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"emit",
    )
    .unwrap();
    let until = Instant::now() + Duration::from_secs(2);
    while std::fs::read(std::env::var_os("HEX_ORIGINAL_INSTANCE_TRACE").unwrap())
        .ok()
        .is_none_or(|trace| trace.get(..4) != Some(&25_i32.to_le_bytes()))
    {
        assert!(Instant::now() < until, "SDK burst did not complete");
        std::thread::yield_now();
    }
    assert!(root.native_recovery_edits(binding, true).unwrap().is_none());
    loop {
        let ready = root.with_live_capture(binding, |owner| {
            Ok(match owner {
                Owner::Effect(owner) => owner.pending_edit_result_nonempty_for_test(),
                Owner::Loaned(owner) => owner.pending_edit_result_nonempty_for_test(),
                _ => None,
            })
        });
        match ready {
            Ok(Some(true)) => break,
            Ok(Some(false)) => {
                assert!(
                    root.native_recovery_edits(binding, true)
                        .unwrap()
                        .unwrap()
                        .edits
                        .as_slice()
                        .is_empty()
                );
                assert!(root.native_recovery_edits(binding, true).unwrap().is_none());
            }
            Ok(None) | Err(NativeControlError::PreparationBusy) => {}
            Err(reason) => panic!("receipt observation failed: {reason}"),
        }
        assert!(
            Instant::now() < until,
            "actual SDK receipt did not complete"
        );
        std::thread::yield_now();
    }
    bank.reject_rendering();
    assert!(root.native_stopped_edits(binding, false).is_err());
    let batch = loop {
        match root.stopped_edits_admission(binding, true, |progress| {
            if matches!(progress, StoppedEditProgress::Completed(_)) {
                root.close();
            }
        }) {
            Ok(StoppedEditProgress::Completed(batch)) => break *batch,
            Ok(StoppedEditProgress::Pending)
            | Err(NativeControlError::PreparationBusy | NativeControlError::EditObservationBusy) => {
            }
            Err(reason) => panic!("stopped edit read failed: {reason}"),
        }
        assert!(Instant::now() < until, "stopped read did not finish");
        std::thread::yield_now();
    };
    let first = &batch.edits.as_slice()[0];
    assert_eq!(
        (first.sequence, first.gesture, first.id, first.kind),
        (1, 1, 7, ParameterEditKind::Begin)
    );
    assert!(root.native_stopped_edits(binding, true).is_err());
    bank.request_epoch_return();
    assert!(
        root.ingest_native_endpoint(bank.take_requested(0).unwrap())
            .is_ok()
    );
    dispose(&root, binding);
    assert!(
        root.recover_native_source(binding)
            .unwrap()
            .cleanup_error
            .is_none()
    );
}
