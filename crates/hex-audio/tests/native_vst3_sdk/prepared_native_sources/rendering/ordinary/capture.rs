//! Public live capture through actual ordinary graph and installed endpoint.
use super::*;
use crate::plugin_worker::{NativeWorkerCapture, NativeWorkerCaptureProgress};

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn fenced_quantum_requires_its_current_uninterrupted_graph_fence() {
    let _serial = serial();
    let mut f = fixture_with_quantum("processing", 0, 256);
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    f.control.command(PlaybackCommand::Play).unwrap();
    physical_block::<256>(&mut f);
    replacement::wait_for_blocks(&f.control.native_candidate_root(), f.binding, 1);
    f.control.command(PlaybackCommand::Pause).unwrap();
    physical_block::<256>(&mut f);
    let mut committed = None;
    f.data.owner_mut().unwrap().run(|callback, _| {
        committed = callback
            .plugins
            .native_sources()
            .test_committed_frames(f.binding);
    });
    replacement::wait_for_blocks(
        &f.control.native_candidate_root(),
        f.binding,
        committed.unwrap() / 256,
    );
    let source = f.control.status.native_effect_source().unwrap();
    let fence = f.control.request_native_epoch_fence(source).unwrap();
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(source, fence, f.binding)
            .is_err()
    );
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(source, fence, f.binding)
            .is_err()
    );
    allocation_free(|| {
        f.data
            .owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block())
    });
    assert_eq!(
        f.control.stopped_edit_fence_state(fence),
        StoppedEditFenceState::Ready
    );
    let frontier = f
        .control
        .try_fenced_native_program_frontier_on_control(source, fence, f.binding)
        .unwrap();
    let observed = f
        .control
        .try_fenced_native_quantum_on_control(source, fence, f.binding)
        .unwrap()
        .unwrap()
        .observation();
    let expected_key = match observed.state {
        crate::plugin_worker::CommittedQuantumState::OpenProgram(key) => Some(key),
        crate::plugin_worker::CommittedQuantumState::Closed
        | crate::plugin_worker::CommittedQuantumState::OpenUnprogrammed => None,
    };
    let worker = f
        .control
        .try_native_source_program_frontier_on_control(f.binding)
        .unwrap();
    assert_eq!(
        frontier,
        hex_engine::ForeignProgramFrontier::Stopped {
            open_quantum: expected_key,
            worker_empty: worker == hex_engine::ForeignProgramFrontier::Empty,
        }
    );
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(
                AppliedAudioSource {
                    audio_revision: source.audio_revision + 1,
                    ..source
                },
                fence,
                f.binding
            )
            .is_err()
    );
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(
                source,
                fence,
                Binding {
                    epoch: f.binding.epoch + 1,
                    ..f.binding
                }
            )
            .is_err()
    );
    let checkpoint = f
        .control
        .try_fenced_native_quantum_on_control(source, fence, f.binding)
        .unwrap()
        .unwrap();
    assert_eq!(checkpoint.observation().binding, f.binding);
    assert!(f.control.fenced_native_quantum_fence_is_ready(checkpoint));
    #[cfg(feature = "allocation-probe")]
    f.control
        .native_candidate_root()
        .with_native_source_work_held_on_control(|| {
            assert_eq!(
                f.control
                    .try_fenced_native_quantum_on_control(source, fence, f.binding),
                Err(crate::prepared::NativeControlError::PreparationBusy)
            );
            assert_eq!(
                f.control
                    .try_fenced_native_program_frontier_on_control(source, fence, f.binding),
                Err(crate::prepared::NativeControlError::PreparationBusy)
            );
        })
        .unwrap();
    f.control.status.closing.store(true, Release);
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(source, fence, f.binding)
            .is_err()
    );
    assert!(!f.control.fenced_native_quantum_fence_is_ready(checkpoint));
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(source, fence, f.binding)
            .is_err()
    );
    f.control.status.closing.store(false, Release);
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(
                source,
                fence,
                Binding {
                    epoch: f.binding.epoch + 1,
                    ..f.binding
                }
            )
            .is_err()
    );
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(
                AppliedAudioSource {
                    audio_revision: source.audio_revision + 1,
                    ..source
                },
                fence,
                f.binding
            )
            .is_err()
    );
    allocation_free(|| {
        f.data
            .owner_mut()
            .unwrap()
            .run(|callback, _| callback.revoke_native_effects())
    });
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(source, fence, f.binding)
            .is_err()
    );
    assert!(f.control.fenced_native_quantum_fence_is_ready(checkpoint));
    f.control.stop();
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(source, fence, f.binding)
            .is_err()
    );
    assert!(!f.control.fenced_native_quantum_fence_is_ready(checkpoint));
    assert!(
        f.control
            .try_fenced_native_quantum_on_control(source, fence, f.binding)
            .is_err()
    );
    f.control.release_stopped_edit_fence(fence);
    assert!(!f.control.fenced_native_quantum_fence_is_ready(checkpoint));
    assert!(
        f.control
            .try_fenced_native_program_frontier_on_control(source, fence, f.binding)
            .is_err()
    );
    let returned = dispose(f);
    assert!(
        matches!(returned.disposal, native::PreparationDisposal::Reaped(retired)
        if retired.status.success() && retired.terminal.is_some())
    );
}

// The default SDK component does not mark parameter 7 as automatable
// for these tests. Select variant 144 only inside the exact test process.
fn run_authored_fixture_child() -> bool {
    if std::env::var_os("HEX_ORDINARY_HOLD_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_ORDINARY_HOLD_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "144")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return true;
    }
    false
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn stopped_frontier_observes_the_untouched_original_callback() {
    if run_authored_fixture_child() {
        return;
    }
    let _serial = serial();
    let mut f = fixture_with_authored("processing", 0, 256, &[7]);
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    physical_block::<8>(&mut f);
    let source = f.control.status.native_effect_source().unwrap();
    let fence = f.control.request_native_epoch_fence(source).unwrap();
    allocation_free(|| {
        f.data
            .owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block())
    });
    assert_eq!(
        f.control.stopped_edit_fence_state(fence),
        StoppedEditFenceState::Ready
    );
    assert_eq!(
        f.control
            .try_fenced_native_quantum_on_control(source, fence, f.binding),
        Ok(None),
        "the existing API must still report no committed observation"
    );
    assert!(matches!(
        f.control
            .try_fenced_native_program_frontier_on_control(source, fence, f.binding),
        Ok(hex_engine::ForeignProgramFrontier::Stopped {
            open_quantum: None,
            ..
        })
    ));
    f.control.release_stopped_edit_fence(fence);
    dispose(f);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn stopped_frontier_keeps_a_real_partial_programmed_quantum() {
    if run_authored_fixture_child() {
        return;
    }
    let _serial = serial();
    let mut f = fixture_with_authored("processing", 0, 256, &[7]);
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    f.control.command(PlaybackCommand::Play).unwrap();
    physical_block::<64>(&mut f);
    f.control.command(PlaybackCommand::Pause).unwrap();
    for _ in 0..32 {
        physical_block::<8>(&mut f);
        if !f.control.status.playing.load(Acquire) {
            break;
        }
    }
    assert!(!f.control.status.playing.load(Acquire));
    let source = f.control.status.native_effect_source().unwrap();
    let fence = f.control.request_native_epoch_fence(source).unwrap();
    allocation_free(|| {
        f.data
            .owner_mut()
            .unwrap()
            .run(|callback, _| callback.begin_block())
    });
    assert_eq!(
        f.control.stopped_edit_fence_state(fence),
        StoppedEditFenceState::Ready
    );
    let checkpoint = f
        .control
        .try_fenced_native_quantum_on_control(source, fence, f.binding)
        .unwrap()
        .unwrap();
    let crate::plugin_worker::CommittedQuantumState::OpenProgram(key) =
        checkpoint.observation().state
    else {
        panic!(
            "expected a real partially staged programmed quantum: {:?}",
            checkpoint.observation()
        );
    };
    assert!(
        matches!(f.control.try_fenced_native_program_frontier_on_control(source, fence, f.binding),
        Ok(hex_engine::ForeignProgramFrontier::Stopped { open_quantum: Some(actual), .. }) if actual == key)
    );
    f.control.release_stopped_edit_fence(fence);
    dispose(f);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn stopped_input_terminal_keeps_original_root_binding_until_drained() {
    use crate::plugin_worker::NativeWorkerParameterProgress;
    let _serial = serial();
    for location in 0..3 {
        let mut f = fixture_at("processing", location);
        let canonical = f.editor.project().clone();
        let root = f.control.native_candidate_root();
        let playback = compile(&f, true);
        publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
        f.control.command(PlaybackCommand::Play).unwrap();
        block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, 1);
        let until = Instant::now() + Duration::from_secs(3);
        let request = loop {
            match f
                .control
                .begin_native_source_parameter_change_on_control(f.binding, 7, 0.75)
            {
                Ok(request) => break request,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ParameterMailboxBusy,
                ) => {}
                Err(error) => panic!("input admission: {error}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        let source = f.control.status.native_effect_source().unwrap();
        f.control.stop();
        let fence = f.control.request_native_epoch_fence(source).unwrap();
        allocation_free(|| {
            f.data
                .owner_mut()
                .unwrap()
                .run(|callback, _| callback.begin_block())
        });
        assert_eq!(
            f.control.stopped_edit_fence_state(fence),
            StoppedEditFenceState::Ready
        );
        f.control
            .return_stopped_ordinary_native_epoch_runtime(source, fence)
            .unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            f.control.reclaim();
            if f.control.native_source_endpoint_status(f.binding) == Some((false, false)) {
                break;
            }
            assert!(Instant::now() < until, "original endpoint did not return");
            allocation_free(|| {
                f.data
                    .owner_mut()
                    .unwrap()
                    .run(|callback, _| callback.begin_block())
            });
        }
        let old = f.binding;
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match f.control.quiesce_native_source_preparation(old, old.graph) {
                Err(crate::prepared::NativeControlError::EpochRequiresParameterInputTerminal) => {
                    break;
                }
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ParameterMailboxBusy,
                ) => {}
                other => panic!("pending input must block rebinding: {other:?}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert!(
            f.control
                .drain_stopped_native_source_parameter_change_on_control(
                    Binding {
                        epoch: old.epoch + 1,
                        ..old
                    },
                    &request
                )
                .is_err()
        );
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match f
                .control
                .drain_stopped_native_source_parameter_change_on_control(old, &request)
            {
                Ok(NativeWorkerParameterProgress::Withdrawn) => break,
                Ok(NativeWorkerParameterProgress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                other => panic!("queued input must be withdrawn after actual stop: {other:?}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert!(
            f.control
                .drain_stopped_native_source_parameter_change_on_control(old, &request)
                .is_err()
        );
        assert_eq!(f.editor.project(), &canonical);
        renew_cohort(&mut f);
        assert!(f.binding.epoch > old.epoch);
        assert!(
            f.control
                .drain_stopped_native_source_parameter_change_on_control(f.binding, &request)
                .is_err()
        );
        f.control.release_stopped_edit_fence(fence);
        let returned = dispose(f);
        assert!(
            matches!(returned.disposal, native::PreparationDisposal::Reaped(retired)
            if retired.status.success() && retired.terminal.is_some())
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_ordinary_track_return_main_host_input_changes_pcm_without_claiming_canonical_commit() {
    use crate::plugin_worker::NativeWorkerParameterProgress;
    if std::env::var_os("HEX_ORDINARY_HOST_INPUT_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_ORDINARY_HOST_INPUT_DRIVER", "1")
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
    let _serial = serial();
    for location in 0..3 {
        let mut f = fixture_at("processing", location);
        let canonical = f.editor.project().clone();
        let initial = f.control.native_source_prepared_state(f.binding).unwrap();
        let root = f.control.native_candidate_root();
        let playback = compile(&f, true);
        publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
        f.control.command(PlaybackCommand::Play).unwrap();
        block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, 1);
        let until = Instant::now() + Duration::from_secs(3);
        let request = loop {
            match f
                .control
                .begin_native_source_parameter_change_on_control(f.binding, 7, 0.75)
            {
                Ok(request) => break request,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ParameterMailboxBusy,
                ) => {}
                Err(error) => panic!("original source host-input admission: {error}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert!(
            f.control
                .poll_native_source_parameter_change_on_control(
                    Binding {
                        epoch: f.binding.epoch + 1,
                        ..f.binding
                    },
                    &request
                )
                .is_err()
        );
        for n in 1..5_u64 {
            let output = block(&mut f);
            replacement::wait_for_blocks(&root, f.binding, n + 1);
            let input_gain = if n < 3 { 1.0 } else { 3.0 };
            let gain = input_gain * (0.5 + n.saturating_sub(2) as f32 * 0.125)
                + if location == 1 { 1.0 } else { 0.0 };
            assert_eq!(
                output,
                if n < 2 {
                    [[0.0; 2]; 8]
                } else {
                    [[0.25 * gain, -0.5 * gain]; 8]
                }
            );
        }
        let until = Instant::now() + Duration::from_secs(3);
        let processed = loop {
            match f
                .control
                .poll_native_source_parameter_change_on_control(f.binding, &request)
            {
                Ok(NativeWorkerParameterProgress::Processed(value)) => break value,
                Ok(NativeWorkerParameterProgress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                other => panic!("original source host-input terminal: {other:?}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert_eq!(
            (
                processed.point.id,
                processed.point.normalized,
                processed.sequence,
                processed.first_frame
            ),
            (7, 0.75, 1, 8)
        );
        let capture = begin(&mut f);
        let actual = captured(&mut f, &capture);
        assert_eq!(
            &hex_plugin_state::decode(&actual)
                .unwrap()
                .component
                .unwrap()[8..12],
            &3.0_f32.to_le_bytes()
        );
        assert_eq!(
            f.editor.project(),
            &canonical,
            "input/capture is not canonical commit authority"
        );
        assert_eq!(
            f.control.native_source_prepared_state(f.binding),
            Some(initial)
        );
        assert_eq!(
            f.control.native_source_endpoint_status(f.binding),
            Some((true, true))
        );
        dispose(f);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_ordinary_hold_requires_the_matching_applied_output_and_restores_read() {
    use crate::plugin_worker::{
        NativeParameterHold as Hold, NativeWorkerParameterProgress as Progress,
    };
    if run_authored_fixture_child() {
        return;
    }
    let _serial = serial();
    let mut f = fixture_with_authored("processing", 2, 8, &[7]);
    let canonical = f.editor.project().clone();
    let root = f.control.native_candidate_root();
    let playback = compile(&f, true);
    let revision = publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    let source = AppliedAudioSource {
        context: context(),
        audio_revision: revision,
        output_identity: f.control.output_identity().unwrap(),
    };
    let begin = Hold::Begin {
        id: 7,
        normalized: 0.75,
    };
    assert!(
        f.control
            .native_source_parameter_hold_on_control(source, f.binding, begin)
            .is_err()
    );
    f.control.command(PlaybackCommand::Play).unwrap();
    assert_eq!(block(&mut f), [[0.0; 2]; 8]);
    replacement::wait_for_blocks(&root, f.binding, 1);
    assert_eq!(f.control.status.native_effect_source(), Some(source));
    let stale = AppliedAudioSource {
        audio_revision: revision + 1,
        ..source
    };
    #[cfg(feature = "allocation-probe")]
    crate::candidate_custody::native_source_test_fixture::with_source_bank_held_for_test(
        &root,
        || {
            assert!(matches!(
                f.control
                    .native_source_parameter_hold_on_control(source, f.binding, begin),
                Err(crate::prepared::NativeControlError::PreparationBusy)
            ));
            assert!(matches!(
                f.control
                    .native_source_parameter_hold_with_delivery_on_control(
                        source, f.binding, begin
                    ),
                Err(crate::prepared::NativeControlError::PreparationBusy)
            ));
            assert!(matches!(
                f.control
                    .native_source_parameter_hold_on_control(stale, f.binding, begin),
                Err(crate::prepared::NativeControlError::Failed(ref reason))
                    if reason == "native parameter hold source is not applied"
            ));
        },
    );
    assert!(
        f.control
            .native_source_parameter_hold_on_control(stale, f.binding, begin)
            .is_err()
    );
    let foreign = Binding {
        epoch: f.binding.epoch + 1,
        ..f.binding
    };
    assert!(
        f.control
            .native_source_parameter_hold_on_control(source, foreign, begin)
            .is_err()
    );

    let send = |f: &mut OrdinaryFixture, command| {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match f
                .control
                .native_source_parameter_hold_on_control(source, f.binding, command)
            {
                Ok(token) => break token,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ParameterMailboxBusy,
                ) => {}
                Err(reason) => panic!("hold refused: {reason}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
    };
    let receive = |f: &mut OrdinaryFixture, token| {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match f
                .control
                .poll_native_source_parameter_change_on_control(f.binding, token)
            {
                Ok(Progress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                Ok(terminal) => break terminal,
                Err(reason) => panic!("hold terminal: {reason}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
    };
    let hold = send(&mut f, begin);
    assert_eq!(block(&mut f), [[0.0; 2]; 8]);
    replacement::wait_for_blocks(&root, f.binding, 2);
    assert!(
        matches!(receive(&mut f, &hold), Progress::Processed(value) if value.sequence == 1 && value.point.id == 7)
    );
    assert_eq!(block(&mut f), [[0.25, -0.5]; 8]);
    replacement::wait_for_blocks(&root, f.binding, 3);
    let release = send(&mut f, Hold::Release { hold: &hold });
    for (index, expected) in [(3, [0.75, -1.5]), (4, [0.75, -1.5]), (5, [0.25, -0.5])] {
        assert_eq!(block(&mut f), [expected; 8]);
        replacement::wait_for_blocks(&root, f.binding, index + 1);
    }
    assert_eq!(
        receive(&mut f, &release),
        Progress::Released {
            sequence: 3,
            first_frame: 24
        }
    );
    assert_eq!(f.editor.project(), &canonical);
    dispose(f);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_ordinary_track_return_main_controller_queries_preserve_installed_pcm_and_project() {
    use crate::plugin_worker::NativeWorkerControllerProgress;
    use hex_plugin_host::protocol::ParameterPageQuery;
    if std::env::var_os("HEX_ORDINARY_CONTROLLER_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_ORDINARY_CONTROLLER_DRIVER", "1")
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
    let _serial = serial();
    for location in 0..3 {
        let mut f = fixture_at("processing", location);
        let canonical = f.editor.project().clone();
        let initial = f.control.native_source_prepared_state(f.binding).unwrap();
        let root = f.control.native_candidate_root();
        let playback = compile(&f, true);
        publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
        f.control.command(PlaybackCommand::Play).unwrap();
        block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, 1);
        let until = Instant::now() + Duration::from_secs(3);
        let query = loop {
            match f.control.begin_native_source_controller_query_on_control(
                f.binding,
                ParameterPageQuery::default(),
            ) {
                Ok(query) => break query,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ControllerMailboxBusy,
                ) => {}
                Err(error) => panic!("ordinary controller admission: {error}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert!(
            f.control
                .poll_native_source_controller_query_on_control(
                    Binding {
                        epoch: f.binding.epoch + 1,
                        ..f.binding
                    },
                    &query
                )
                .is_err()
        );
        for n in 1..4_u64 {
            let output = block(&mut f);
            replacement::wait_for_blocks(&root, f.binding, n + 1);
            let gain =
                0.5 + n.saturating_sub(2) as f32 * 0.125 + if location == 1 { 1.0 } else { 0.0 };
            assert_eq!(
                output,
                if n < 2 {
                    [[0.0; 2]; 8]
                } else {
                    [[0.25 * gain, -0.5 * gain]; 8]
                }
            );
        }
        let until = Instant::now() + Duration::from_secs(3);
        let page = loop {
            match f
                .control
                .poll_native_source_controller_query_on_control(f.binding, &query)
            {
                Ok(NativeWorkerControllerProgress::Page(page)) => break page,
                Ok(NativeWorkerControllerProgress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                other => panic!("ordinary controller completion: {other:?}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert_eq!(
            (
                page.total,
                page.as_slice()[0].id,
                page.as_slice()[0].normalized
            ),
            (1, 7, 0.25)
        );
        assert_eq!(
            page.as_slice()[0].plain,
            hex_plugin_host::protocol::ParameterPlainValue::Finite(1.0)
        );
        let until = Instant::now() + Duration::from_secs(3);
        let conversion = loop {
            match f.control.begin_native_source_controller_query_on_control(
                f.binding,
                ParameterPageQuery {
                    conversion: Some(hex_plugin_host::protocol::ParameterConversion::Parse {
                        id: 7,
                        text: hex_plugin_host::protocol::ParameterText::from_text("double")
                            .unwrap(),
                    }),
                    ..ParameterPageQuery::default()
                },
            ) {
                Ok(query) => break query,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ControllerMailboxBusy,
                ) => {}
                Err(error) => panic!("ordinary SDK parse admission: {error}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match f
                .control
                .poll_native_source_controller_query_on_control(f.binding, &conversion)
            {
                Ok(NativeWorkerControllerProgress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                Ok(NativeWorkerControllerProgress::Conversion(value)) => {
                    assert_eq!(
                        (value.id, value.normalized, value.plain),
                        (
                            7,
                            Some(0.5),
                            hex_plugin_host::protocol::ParameterPlainValue::Finite(2.0)
                        )
                    );
                    break;
                }
                other => panic!("ordinary SDK parse completion: {other:?}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert_eq!(
            f.control.native_source_prepared_state(f.binding),
            Some(initial)
        );
        assert_eq!(f.editor.project(), &canonical);
        assert_eq!(
            f.control.native_source_endpoint_status(f.binding),
            Some((true, true))
        );
        dispose(f);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn guarded_editor_write_on_installed_source_preserves_conflicts_and_captures_applied_value() {
    use crate::plugin_worker::{
        NativeWorkerGuardedCaptureProgress as Capture,
        NativeWorkerGuardedEditorWriteProgress as Progress,
    };

    if std::env::var_os("HEX_ORDINARY_GUARDED_WRITE_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--test-threads=1"])
            .env("HEX_ORDINARY_GUARDED_WRITE_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "147")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}
{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let _serial = serial();
    let mut f = fixture_at("processing", 0);
    let initial = f.control.native_source_prepared_state(f.binding).unwrap();
    let canonical = f.editor.project().clone();
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);

    let before = begin(&mut f);
    assert!(
        f.control
            .begin_native_source_guarded_editor_write_on_control(f.binding, 0, &[(7, 0.75)],)
            .is_err()
    );
    let initial_live = captured(&mut f, &before);
    assert!(
        f.control
            .begin_native_source_guarded_editor_write_on_control(
                f.binding,
                0,
                &[(7, 0.5), (7, 0.75)],
            )
            .is_err()
    );
    assert!(
        f.control
            .begin_native_source_guarded_editor_write_on_control(f.binding, 0, &[(7, f64::NAN)],)
            .is_err()
    );
    assert!(
        f.control
            .begin_native_source_guarded_editor_write_on_control(f.binding, 0, &[(7, 0.5); 65],)
            .is_err()
    );

    let mut applied = None;
    for (expected, terminal) in [(1, Progress::Conflict), (0, Progress::Applied)] {
        let until = Instant::now() + Duration::from_secs(2);
        let token = loop {
            match f
                .control
                .begin_native_source_guarded_editor_write_on_control(
                    f.binding,
                    expected,
                    &[(7, 0.75)],
                ) {
                Ok(token) => break token,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::ControllerMailboxBusy,
                ) => {}
                Err(reason) => panic!("guarded write admission: {reason}"),
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert!(
            f.control
                .poll_native_source_controller_query_on_control(f.binding, &token)
                .is_err()
        );
        assert!(
            f.control
                .poll_native_source_guarded_editor_write_on_control(
                    Binding {
                        epoch: f.binding.epoch + 1,
                        ..f.binding
                    },
                    &token,
                )
                .is_err()
        );
        assert!(
            f.control
                .begin_native_source_parameter_change_on_control(f.binding, 7, 0.5)
                .is_err()
        );
        assert!(
            f.control
                .begin_native_source_state_capture_on_control(f.binding)
                .is_err()
        );

        loop {
            match f
                .control
                .poll_native_source_guarded_editor_write_on_control(f.binding, &token)
            {
                Ok(Progress::Pending)
                | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                result => {
                    assert_eq!(result, Ok(terminal));
                    break;
                }
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        assert!(
            f.control
                .poll_native_source_guarded_editor_write_on_control(f.binding, &token)
                .is_err()
        );
        let capture = loop {
            match f
                .control
                .begin_native_capture_after_guarded_write_on_control(f.binding, &token)
            {
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::CaptureMailboxBusy,
                ) => {}
                result => break result,
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        if terminal == Progress::Conflict {
            assert!(capture.is_err());
            let read = begin(&mut f);
            assert_eq!(captured(&mut f, &read), initial_live);
        } else {
            let capture = capture.expect("capture after applied write");
            assert!(
                f.control
                    .poll_native_source_state_capture_on_control(f.binding, &capture)
                    .is_err()
            );
            let fact = loop {
                match f
                    .control
                    .poll_native_capture_after_guarded_write_on_control(f.binding, &capture)
                {
                    Ok(Capture::Captured(fact)) => break fact,
                    Ok(Capture::Pending)
                    | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
                    _ => panic!("exact guarded capture terminal"),
                }
                assert!(Instant::now() < until);
                std::thread::yield_now();
            };
            assert_ne!(fact.state(), &initial_live);
            let component = hex_plugin_state::decode(fact.state())
                .unwrap()
                .component
                .unwrap();
            assert_eq!(
                f32::from_le_bytes(component[8..12].try_into().unwrap()),
                3.0
            );
            applied = Some(fact);
        }
    }

    assert_eq!(f.control.native_source_completed_blocks(f.binding), Some(0));
    assert_eq!(
        f.control.native_source_prepared_state(f.binding),
        Some(initial.clone())
    );
    assert_eq!(f.editor.project(), &canonical);
    f.control.command(PlaybackCommand::Play).unwrap();
    block(&mut f);
    replacement::wait_for_blocks(&f.control.native_candidate_root(), f.binding, 1);
    assert_eq!(
        f.control.native_source_endpoint_status(f.binding),
        Some((true, true))
    );
    super::parameter_publication::assert_guarded_continuation(
        &mut f,
        &initial,
        &applied.expect("applied guarded capture"),
    );
    dispose(f);
}

fn begin(f: &mut OrdinaryFixture) -> NativeWorkerCapture {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match f
            .control
            .begin_native_source_state_capture_on_control(f.binding)
        {
            Ok(request) => return request,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::CaptureMailboxBusy,
            ) => {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            Err(reason) => panic!("live capture admission: {reason}"),
        }
    }
}
fn captured(f: &mut OrdinaryFixture, request: &NativeWorkerCapture) -> NativeDeviceState {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match f
            .control
            .poll_native_source_state_capture_on_control(f.binding, request)
        {
            Ok(NativeWorkerCaptureProgress::Captured(state)) => return state,
            Ok(NativeWorkerCaptureProgress::Pending)
            | Err(crate::prepared::NativeControlError::PreparationBusy) => {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
            other => panic!("live capture terminal: {other:?}"),
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_ordinary_track_return_main_live_capture_keeps_graph_pcm_and_canonical_state() {
    let _serial = serial();
    for location in 0..3 {
        let mut f = fixture_at("processing", location);
        let canonical = f.editor.project().clone();
        let initial = f.control.native_source_prepared_state(f.binding).unwrap();
        let root = f.control.native_candidate_root();
        let playback = compile(&f, true);
        publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
        f.control.command(PlaybackCommand::Play).unwrap();
        block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, 1);
        assert_eq!(
            f.control.native_source_endpoint_status(f.binding),
            Some((true, true))
        );
        let request = begin(&mut f);
        for n in 1..4_u64 {
            let output = block(&mut f);
            replacement::wait_for_blocks(&root, f.binding, n + 1);
            let gain =
                0.5 + n.saturating_sub(2) as f32 * 0.125 + if location == 1 { 1.0 } else { 0.0 };
            assert_eq!(
                output,
                if n < 2 {
                    [[0.0; 2]; 8]
                } else {
                    [[0.25 * gain, -0.5 * gain]; 8]
                }
            );
        }
        let current = captured(&mut f, &request);
        assert_ne!(current, initial);
        assert_eq!(
            f.control.native_source_prepared_state(f.binding),
            Some(initial)
        );
        assert_eq!(f.editor.project(), &canonical);
        assert_eq!(
            f.control.native_source_endpoint_status(f.binding),
            Some((true, true))
        );
        drop(request);
        dispose(f);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_ordinary_live_capture_held_sdk_keeps_installed_source_and_pcm() {
    if std::env::var_os("HEX_ROOT_LIVE_CAPTURE_DRIVER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let temp_dir = crate::test_temp::TestTempDir::new("hex-root-live-capture");
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env("HEX_ROOT_LIVE_CAPTURE_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "71")
            .env("HEX_ORIGINAL_INSTANCE_TRACE", temp_dir.join("trace"))
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", temp_dir.join("release"))
            .output()
            .unwrap();
        drop(temp_dir);
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _serial = serial();
    let mut f = fixture("processing");
    let canonical = f.editor.project().clone();
    let root = f.control.native_candidate_root();
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    f.control.command(PlaybackCommand::Play).unwrap();
    block(&mut f);
    replacement::wait_for_blocks(&root, f.binding, 1);
    let applied = f.control.status.native_effect_source().unwrap();
    let request = begin(&mut f);
    let until = Instant::now() + Duration::from_secs(2);
    let trace = std::env::var_os("HEX_ORIGINAL_INSTANCE_TRACE").unwrap();
    while std::fs::read(&trace)
        .ok()
        .is_none_or(|data| data.get(..4) != Some(&22_i32.to_ne_bytes()))
    {
        assert!(Instant::now() < until, "actual SDK capture hold");
        std::thread::yield_now();
    }
    for n in 1..4_u64 {
        assert!(matches!(
            f.control
                .poll_native_source_state_capture_on_control(f.binding, &request)
                .unwrap(),
            NativeWorkerCaptureProgress::Pending
        ));
        let output = block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, n + 1);
        let gain = 0.5 + n.saturating_sub(2) as f32 * 0.125;
        assert_eq!(
            output,
            if n < 2 {
                [[0.0; 2]; 8]
            } else {
                [[0.25 * gain, -0.5 * gain]; 8]
            }
        );
        assert_eq!(f.control.status.native_effect_source(), Some(applied));
    }
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"release",
    )
    .unwrap();
    captured(&mut f, &request);
    assert_eq!(f.editor.project(), &canonical);
    assert_eq!(
        f.control.native_source_endpoint_status(f.binding),
        Some((true, true))
    );
    drop(request);
    dispose(f);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn sequenced_capture_reserves_only_the_installed_original_endpoint() {
    use crate::plugin_worker::{
        NativeWorkerParameterProgress, NativeWorkerSequencedCaptureProgress,
    };
    if std::env::var_os("HEX_SEQUENCED_ENDPOINT_DRIVER").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
            ])
            .env("HEX_SEQUENCED_ENDPOINT_DRIVER", "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "91")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let _serial = serial();
    let mut f = fixture_at("processing", 0);
    let root = f.control.native_candidate_root();
    let playback = compile(&f, true);
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    f.control.command(PlaybackCommand::Play).unwrap();
    block(&mut f);
    replacement::wait_for_blocks(&root, f.binding, 1);
    let until = Instant::now() + Duration::from_secs(3);
    let request = loop {
        match f
            .control
            .begin_native_source_parameter_change_on_control(f.binding, 7, 0.75)
        {
            Ok(request) => break request,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::ParameterMailboxBusy,
            ) => {}
            Err(error) => panic!("input admission: {error}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    for n in 1..5_u64 {
        block(&mut f);
        replacement::wait_for_blocks(&root, f.binding, n + 1);
    }
    loop {
        match f
            .control
            .poll_native_source_parameter_change_on_control(f.binding, &request)
        {
            Ok(NativeWorkerParameterProgress::Processed(_)) => break,
            Ok(NativeWorkerParameterProgress::Pending)
            | Err(crate::prepared::NativeControlError::PreparationBusy) => {}
            other => panic!("input terminal: {other:?}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    let capture = loop {
        match f
            .control
            .begin_native_capture_after_parameter_on_control(f.binding, &request)
        {
            Ok(capture) => break capture,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::CaptureMailboxBusy,
            ) => {}
            Err(error) => panic!("capture admission: {error}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    let fact = loop {
        match f
            .control
            .poll_native_capture_after_parameter_on_control(f.binding, &capture)
        {
            Ok(NativeWorkerSequencedCaptureProgress::Captured(fact)) => break fact,
            Ok(NativeWorkerSequencedCaptureProgress::Pending)
            | Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::CaptureMailboxBusy,
            ) => {}
            _ => panic!("capture terminal"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    let approved = loop {
        match f
            .control
            .approve_native_sequenced_capture_on_control(f.binding, &fact)
        {
            Ok(state) => break state,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::SourceBusy
                | crate::prepared::NativeControlError::CaptureMailboxBusy,
            ) => {}
            Err(error) => panic!("sequenced capture provenance: {error}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    assert!(approved.processing_eq(fact.state()));
    assert_eq!(
        f.control
            .native_source_approves_processing_state_on_control(f.binding, &approved),
        Some(false),
        "capture correspondence alone must not approve processing"
    );
    assert!(
        f.control
            .approve_native_sequenced_capture_on_control(
                Binding {
                    epoch: f.binding.epoch + 1,
                    ..f.binding
                },
                &fact,
            )
            .is_err()
    );
    let identity = crate::plugin_effects::Hosting::saved_identity_on_control(&approved).unwrap();
    let selection =
        crate::plugin_effects::AuthoredSelection::for_no_parameters(identity.class.bytes())
            .unwrap();
    let (build, _, preparation) = crate::candidate_custody::native_source_test_fixture::input_for(
        "processing",
        [
            0x48, 0x45, 0x58, 0x50, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
        ],
    );
    let host = crate::plugin_effects::Hosting::from_test_build(build, preparation.limits);
    let applied = f.control.status.native_parameter_source(true).unwrap().0;
    let wrong_class =
        crate::plugin_effects::AuthoredSelection::for_no_parameters([33; 16]).unwrap();
    assert_eq!(
        host.begin_canonical_bases_capture_on_control(
            &mut f.control,
            applied,
            f.binding,
            &approved,
            &wrong_class,
            true
        )
        .err(),
        Some(crate::prepared::NativeControlError::failed(
            "native canonical base class differs"
        )),
    );
    let stale = AppliedAudioSource {
        audio_revision: applied.audio_revision + 1,
        ..applied
    };
    assert_eq!(
        host.begin_canonical_bases_capture_on_control(
            &mut f.control,
            stale,
            f.binding,
            &approved,
            &selection,
            true
        )
        .err(),
        Some(crate::prepared::NativeControlError::failed(
            "native base capture requires the current ordinary processor"
        )),
    );
    let mut query = loop {
        match host.begin_canonical_bases_capture_on_control(
            &mut f.control,
            applied,
            f.binding,
            &approved,
            &selection,
            true,
        ) {
            Ok(query) => break query,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::SourceBusy,
            ) => {}
            Err(error) => panic!("empty canonical profile admission: {error}"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    let facts = loop {
        if let Some(result) = query.poll_on_control(&mut f.control, &mut || false) {
            break result.expect("empty canonical profile must be restorable");
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    assert_eq!(facts.binding(), f.binding);
    assert!(facts.canonical_state().processing_eq(&approved));
    assert_eq!(facts.parameters().count(), 0);
    assert_eq!(
        f.control
            .native_source_approves_processing_state_on_control(f.binding, facts.canonical_state()),
        Some(true),
        "the private empty-selection preparation must approve the exact state"
    );
    let source = loop {
        match f
            .control
            .observe_native_sequenced_capture_input_on_control(f.binding, &fact)
        {
            Ok(Some(source)) => break source,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::SourceBusy
                | crate::prepared::NativeControlError::CaptureMailboxBusy,
            ) => {}
            _ => panic!("source observation"),
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    };
    allocation_free(|| {
        f.data.owner_mut().unwrap().run(|callback, _| {
            let wrong = Binding {
                epoch: f.binding.epoch + 1,
                ..f.binding
            };
            assert!(
                callback
                    .reserve_native_parameter_input_observation(wrong, &source)
                    .is_none()
            );
            let mut fence = callback
                .reserve_native_parameter_input_observation(f.binding, &source)
                .unwrap();
            assert!(fence.is_live());
            assert!(fence.try_order_before_revocation());
            assert!(
                callback
                    .reserve_native_parameter_input_observation(f.binding, &source)
                    .is_none()
            );
        })
    });
    allocation_free(|| {
        f.data.owner_mut().unwrap().run(|callback, _| {
            let mut fence = callback
                .reserve_native_parameter_input_observation(f.binding, &source)
                .unwrap();
            f.control.status.closing.store(true, Release);
            assert!(!fence.is_live());
            assert!(!fence.try_order_before_revocation());
        })
    });
    f.control.status.closing.store(false, Release);
    allocation_free(|| {
        f.data.owner_mut().unwrap().run(|callback, _| {
            callback.revoke_native_effects();
            assert!(
                callback
                    .reserve_native_parameter_input_observation(f.binding, &source)
                    .is_none()
            );
        })
    });
    drop(source);
    let returned = dispose(f);
    assert!(
        matches!(returned.disposal, native::PreparationDisposal::Reaped(retired) if retired.status.success() && retired.terminal.is_some())
    );
}
