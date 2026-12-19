use super::*;

// Page zero is playing and page one may already be verified by prefetch.
// A changed-source test requires a fresh read from the worker.
const COLD_SEEK_FRAME: u64 = 2 * hex_engine::STREAM_PAGE_FRAMES as u64;

fn zero(measured: allocation_counter::AllocationInfo) {
    assert_eq!(
        (
            measured.count_total,
            measured.bytes_total,
            measured.count_current,
            measured.bytes_current
        ),
        (0, 0, 0, 0)
    );
}
#[test]
fn split_client_streams_and_retires_its_domain_after_quiescence() {
    split_client_stream_case(StreamCase::Legacy);
}
#[test]
fn split_client_staged_stream_commit_reports_exact_ticket() {
    split_client_stream_case(StreamCase::Staged);
}
#[test]
fn split_client_receives_busy_then_older_cancelled_seek() {
    split_client_stream_case(StreamCase::BusyCancel);
}
#[test]
fn split_client_stop_survives_full_outcome_capacity_and_retry() {
    split_client_stream_case(StreamCase::Pressure);
}
#[test]
fn split_client_shutdown_without_another_callback_interrupts_pending_tickets() {
    split_client_stream_case(StreamCase::Shutdown);
}
#[test]
fn split_client_reports_schedule_once_before_activation_and_cancel() {
    split_client_stream_case(StreamCase::Schedule);
}
#[test]
fn split_client_replacement_cancels_pending_stream_action() {
    split_client_stream_case(StreamCase::Replacement);
}
#[test]
fn split_client_device_fault_finishes_pending_and_queued_actions() {
    split_client_stream_case(StreamCase::Fault);
}
#[test]
fn split_client_receipt_waits_for_stream_status_publication() {
    split_client_stream_case(StreamCase::StatusVisibility);
}
#[test]
fn split_client_reports_changed_source_for_pending_seek() {
    split_client_stream_case(StreamCase::SourceChanged);
}
#[test]
fn split_client_rejects_second_play_while_first_waits_for_stream() {
    split_client_stream_case(StreamCase::DoublePlay);
}
#[test]
fn streamed_terminal_precedes_resident_consumption_in_same_block() {
    split_client_stream_case(StreamCase::CrossMode);
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamCase {
    Legacy,
    Staged,
    BusyCancel,
    Pressure,
    Shutdown,
    Schedule,
    Replacement,
    Fault,
    StatusVisibility,
    SourceChanged,
    DoublePlay,
    CrossMode,
}
fn split_client_stream_case(case: StreamCase) {
    let outcomes = case != StreamCase::Legacy;
    let busy_cancel = case == StreamCase::BusyCancel;
    let pressure = case == StreamCase::Pressure;
    let shutdown = case == StreamCase::Shutdown;
    let schedule = case == StreamCase::Schedule;
    let replacement = case == StreamCase::Replacement;
    let fault = case == StreamCase::Fault;
    let visibility = case == StreamCase::StatusVisibility;
    let source_changed = case == StreamCase::SourceChanged;
    let double_play = case == StreamCase::DoublePlay;
    let cross_mode = case == StreamCase::CrossMode;
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let mut project = readiness::project_with_frames(12_288);
    if schedule {
        let mut snapshot = project.snapshot();
        snapshot.loop_region = Some(hex_project::LoopRegion::new(0, 11487, true).unwrap());
        let scene = snapshot.next_id;
        let clip = scene + 1;
        snapshot.next_id += 2;
        snapshot.session.scenes.push(hex_project::SceneSnapshot {
            timeline: None,
            alternative_origin: None,
            id: scene,
            name: "launch".into(),
        });
        snapshot
            .session
            .cells
            .push(hex_project::SessionCellSnapshot {
                track: snapshot.tracks[0].id,
                scene,
                content: hex_project::SessionCellContentSnapshot::Audio(
                    hex_project::SessionAudioClipSnapshot {
                        loop_range: None,
                        active: true,
                        flavor: hex_project::ClipFlavor::default(),
                        gain: hex_project::ClipGain::UNITY,
                        id: clip,
                        name: "future".into(),
                        asset: snapshot.assets[0].id,
                        source_start: 8192,
                        source_end: 12288,
                    },
                ),
            });
        project = hex_project::Project::from_snapshot(snapshot).unwrap();
    }
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(12_288);
    let definition = wav.definition(asset, 11);
    let source_path = definition.path.clone();
    let replacement_metadata = definition.metadata.clone();
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 25,
        }),
    );
    let identity = owner.identity();
    let limits = reservation(&mut owner);
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut reader = if outcomes {
        let reader = control
            .enable_action_outcomes_on_control(&mut callback)
            .unwrap();
        Some(reader)
    } else {
        None
    };
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement =
        crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
    let control = publication.control().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    client.activate();
    let play = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let second_play =
        double_play.then(|| client.command_with_ticket(PlaybackCommand::Play).unwrap());
    let mut output = [[0.0; 2]; 8];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while client.status().unwrap().applied_revision.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(output, [[0.25; 2]; 8]);
    if cross_mode {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let seek = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        data.owner_mut().unwrap().run(|c, _| c.begin_block());
        let pause = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.cancel_active_stream_action();
                c.consume_commands_through(command_cut(pause, 0));
            })
        }));
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: seek,
                outcome: ActionOutcome::Rejected(PlaybackActionRejection::StreamActionCancelled)
            })
        );
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: pause,
                outcome: ActionOutcome::Applied
            })
        );
        assert_eq!(reader.failure(), None);
    }
    if let Some(second) = second_play {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: second,
                outcome: ActionOutcome::Rejected(PlaybackActionRejection::StreamActionBusy)
            })
        );
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        assert_eq!(reader.failure(), None);
    }
    if source_changed {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        std::fs::write(source_path, b"changed source bytes").unwrap();
        let seek = client
            .command_with_ticket(PlaybackCommand::Seek(COLD_SEEK_FRAME))
            .unwrap();
        let receipt = loop {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut output).unwrap();
                })
            }));
            if let Some(receipt) = reader.try_take() {
                break receipt;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert_eq!(
            receipt,
            ActionOutcomeReceipt {
                ticket: seek,
                outcome: ActionOutcome::Rejected(PlaybackActionRejection::StreamSourceChanged)
            }
        );
        assert_eq!(reader.failure(), None);
    }
    if visibility {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let pause = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(2));
        data.owner_mut().unwrap().run(|callback, _| {
            callback.test_hooks.test_before_action_outcome_status = Some(Arc::clone(&barrier))
        });
        std::thread::scope(|scope| {
            let audio = scope.spawn(|| data.owner_mut().unwrap().run(|c, _| c.begin_block()));
            barrier.wait();
            assert_eq!(reader.try_take(), None);
            barrier.wait();
            audio.join().unwrap();
        });
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: pause,
                outcome: ActionOutcome::Applied
            })
        );
        // A streamed Pause is Applied at once but plays through its fade (#4151).
        assert!(client.status().unwrap().playing.load(Acquire));
        assert_eq!(
            client.status().unwrap().consumed_command.load(Acquire),
            pause
        );
    }
    if fault {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let seek = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let queued = client
            .command_with_ticket(PlaybackCommand::PlayFrom(0))
            .unwrap();
        client.status().unwrap().device_fault.store(true, Release);
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.fence_device_fault())
        }));
        for ticket in [seek, queued] {
            assert_eq!(
                reader.try_take(),
                Some(ActionOutcomeReceipt {
                    ticket,
                    outcome: ActionOutcome::Rejected(PlaybackActionRejection::OutputFailed)
                })
            );
        }
        assert_eq!(reader.failure(), None);
    }
    if replacement {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let seek = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let next = stream_fixture::owner_with_context(
            &project,
            replacement_metadata,
            Some(hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 26,
            }),
        );
        let _next_ticket = publication
            .control()
            .unwrap()
            .stage_eligible_audio_candidate(
                next,
                vec![domain],
                PublicationPolicy::InheritRuntime,
                0,
            )
            .ok()
            .unwrap();
        let receipt = loop {
            if let Some(receipt) = reader.try_take() {
                break receipt;
            }
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut output).unwrap();
                })
            }));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert_eq!(
            receipt,
            ActionOutcomeReceipt {
                ticket: seek,
                outcome: ActionOutcome::Rejected(PlaybackActionRejection::StreamActionCancelled)
            }
        );
        assert_eq!(reader.try_take(), None);
        assert_eq!(reader.failure(), None);
        while client.status().unwrap().applied_revision.load(Acquire) < 2 {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut output).unwrap();
                })
            }));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(reader.try_take(), None);
    }
    if schedule {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let launched = client
            .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchScene {
                scene: project.scenes()[0].id(),
                quantization: hex_engine::LaunchQuantization::FourQuarter,
            })
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        assert_eq!(
            client
                .status()
                .unwrap()
                .stream_scheduled_command
                .load(Acquire),
            launched
        );
        assert_eq!(
            client
                .status()
                .unwrap()
                .stream_activated_command
                .load(Acquire),
            0
        );
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: launched,
                outcome: ActionOutcome::Applied
            })
        );
        let cancel = client
            .session_command_with_ticket(hex_engine::SessionPlaybackCommand::CancelPending {
                track: Some(project.tracks()[0].id()),
            })
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: cancel,
                outcome: ActionOutcome::Applied
            })
        );
        assert_eq!(reader.try_take(), None);
        assert_eq!(reader.failure(), None);
        let later = client
            .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchScene {
                scene: project.scenes()[0].id(),
                quantization: hex_engine::LaunchQuantization::FourQuarter,
            })
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: later,
                outcome: ActionOutcome::Applied
            })
        );
        let mut long_output = [[0.0; 2]; 1024];
        while client
            .status()
            .unwrap()
            .stream_activated_command
            .load(Acquire)
            != later
        {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut long_output).unwrap();
                })
            }));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(reader.try_take(), None);
        assert_eq!(reader.failure(), None);
    }
    if shutdown {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let pending = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let queued = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
        let mut backend = Some(());
        let mut dispose_pending = false;
        let mut disposed = false;
        crate::lifecycle::test_dispose_backend(
            &mut backend,
            &mut dispose_pending,
            &mut disposed,
            &mut retirement,
            |_| Ok(()),
        )
        .unwrap();
        drop(data);
        drop(errors);
        drop(client);
        drop(publication);
        finish(&mut retirement);
        let mut got = [reader.try_take().unwrap(), reader.try_take().unwrap()];
        got.sort_by_key(|receipt| receipt.ticket);
        assert_eq!(
            got,
            [
                ActionOutcomeReceipt {
                    ticket: pending,
                    outcome: ActionOutcome::Interrupted
                },
                ActionOutcomeReceipt {
                    ticket: queued,
                    outcome: ActionOutcome::Interrupted
                },
            ]
        );
        assert_eq!(reader.failure(), None);
        return;
    }
    if busy_cancel {
        let seek = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        // Playing streamed seek fades out the old position over F = 128 frames
        // before switching to the target pages (#7533).
        let expected_fade: [[f32; 2]; 8] = std::array::from_fn(|i| {
            let gain = (128 - (i as u32 + 1)) as f32 / 128.0;
            [0.25 * gain; 2]
        });
        assert_eq!(output, expected_fade);
        let busy = client
            .command_with_ticket(PlaybackCommand::PlayFrom(0))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let pause = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let reader = reader.as_mut().unwrap();
        for (ticket, outcome) in [
            (play, ActionOutcome::Applied),
            (
                busy,
                ActionOutcome::Rejected(PlaybackActionRejection::StreamActionBusy),
            ),
            (
                seek,
                ActionOutcome::Rejected(PlaybackActionRejection::StreamActionCancelled),
            ),
            (pause, ActionOutcome::Applied),
        ] {
            assert_eq!(
                reader.try_take(),
                Some(ActionOutcomeReceipt { ticket, outcome })
            );
        }
    }
    if pressure {
        let reader = reader.as_mut().unwrap();
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied
            })
        );
        let pending = client
            .command_with_ticket(PlaybackCommand::Seek(4096))
            .unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        let mut tickets = vec![pending];
        for _ in 1..ACTION_OUTCOME_CAPACITY {
            tickets.push(client.command_with_ticket(PlaybackCommand::Pause).unwrap());
        }
        assert!(client.command_with_ticket(PlaybackCommand::Pause).is_err());
        client.stop();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        assert!(!client.status().unwrap().playing.load(Acquire));
        assert_eq!(client.status().unwrap().position.load(Acquire), 0);
        for ticket in tickets {
            assert_eq!(
                reader.try_take(),
                Some(ActionOutcomeReceipt {
                    ticket,
                    outcome: ActionOutcome::Superseded
                })
            );
        }
        let retry = client.command_with_ticket(PlaybackCommand::Pause).unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| c.begin_block())
        }));
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: retry,
                outcome: ActionOutcome::Applied
            })
        );
        assert_eq!(reader.failure(), None);
    }
    if let Some(reader) = reader.as_mut().filter(|_| {
        !busy_cancel
            && !pressure
            && !schedule
            && !replacement
            && !fault
            && !visibility
            && !source_changed
            && !double_play
            && !cross_mode
    }) {
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: play,
                outcome: ActionOutcome::Applied,
            })
        );
        let from = client
            .command_with_ticket(PlaybackCommand::PlayFrom(4096))
            .unwrap();
        while client.status().unwrap().position.load(Acquire) != 4104 {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut output).unwrap();
                })
            }));
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(
            reader.try_take(),
            Some(ActionOutcomeReceipt {
                ticket: from,
                outcome: ActionOutcome::Applied,
            })
        );
    }
    client.stop();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    if outcomes {
        drop(client);
        drop(publication);
        finish(&mut retirement);
        while !root.test_eligible_complete() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        return;
    }
    retirement.advance().unwrap();
    let control = publication.control().unwrap();
    let ready = loop {
        control.reclaim();
        if let Some(ready) = control.recover_audio_candidate(&ticket) {
            break ready;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
    assert_eq!(ready.disposed.identity(), identity);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 4);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(ready);
    drop(client);
    drop(publication);
    finish(&mut retirement);
}
#[test]
fn changed_source_rejects_streamed_seek_with_recovery_guidance() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let project = readiness::project_with_frames(12_288);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_frames(12_288);
    let definition = wav.definition(asset, 11);
    let source_path = definition.path.clone();
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 25,
        }),
    );
    let limits = reservation(&mut owner);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 8];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while control.status.applied_revision.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(output, [[0.25; 2]; 8]);
    std::fs::write(source_path, b"changed source bytes").unwrap();
    let seek = control
        .command_with_ticket(PlaybackCommand::Seek(COLD_SEEK_FRAME))
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    let expected_fade: [[f32; 2]; 8] = std::array::from_fn(|i| {
        let gain = (128 - (i as u32 + 1)) as f32 / 128.0;
        [0.25 * gain; 2]
    });
    assert_eq!(output, expected_fade);
    assert_eq!(control.status.position.load(Acquire), 16);
    let rejection = loop {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        assert!(
            output
                .iter()
                .flatten()
                .all(|&sample| (-1e-6..=0.25 + 1e-6).contains(&sample))
        );
        if let Some((observed, reason)) = control.status.rejected_action()
            && observed == seek
        {
            break reason;
        }
        assert!(std::time::Instant::now() < deadline, "seek must be refused");
        std::thread::yield_now();
    };
    assert!(control.status.position.load(Acquire) < 4096);
    control.stop();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    assert_eq!(control.status.position.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    retirement.advance().unwrap();
    let returned = recover(&mut control, &ticket);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(returned);
    drop(control);
    finish(&mut retirement);
    assert_eq!(
        rejection.message(),
        "original media changed · reopen or relink it"
    );
}

#[test]
fn real_seek_waits_without_commit_busy_and_pause_cancel_then_playfrom_reads_exact_page() {
    seek_pause_stop_case(false);
}
#[test]
fn grouped_stream_seek_pause_and_priority_stop_preserve_pages_and_clocks() {
    seek_pause_stop_case(true);
}
fn seek_pause_stop_case(grouped: bool) {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let project = readiness::project_with_frames(12288);
    let project = if grouped {
        let mut editor = hex_project::Editor::new(project, 8).unwrap();
        let track = editor.project().tracks()[0].id();
        let hex_project::Created::Track(group) = editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                    name: "group".into(),
                },
            ))
            .unwrap()
        else {
            panic!("group")
        };
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::Gain {
                    track: group,
                    gain: 0.5,
                },
            ))
            .unwrap();
        editor.project().clone()
    } else {
        project
    };
    let asset = project.assets().next().unwrap().id();
    let wav =
        stream_fixture::Wav::with_samples(12288, |frame| if frame < 4096 { 8192 } else { 16384 });
    let definition = wav.definition(asset, 11);
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 25,
        }),
    );
    let id = owner.identity();
    let limits = reservation(&mut owner);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    let play = control.command_with_ticket(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 8];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while control.status.applied_revision.load(Acquire) == 0 {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        });
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(output, [[if grouped { 0.125 } else { 0.25 }; 2]; 8]);
    let seek = control
        .command_with_ticket(PlaybackCommand::Seek(4096))
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    let base = if grouped { 0.125 } else { 0.25 };
    let expected_fade: [[f32; 2]; 8] = std::array::from_fn(|i| {
        let gain = (128 - (i as u32 + 1)) as f32 / 128.0;
        [base * gain; 2]
    });
    assert_eq!(output, expected_fade);
    assert_eq!(control.status.position.load(Acquire), 16);
    assert_eq!(control.status.performance_frame.load(Acquire), 16);
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        play
    );
    assert_eq!(control.status.consumed_command.load(Acquire), seek);
    let busy = control
        .command_with_ticket(PlaybackCommand::PlayFrom(0))
        .unwrap();
    // Begin consumes the conflicting command before any ready seek can commit.
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| c.begin_block())
    }));
    assert_eq!(
        control.status.rejected_action(),
        Some((busy, PlaybackActionRejection::StreamActionBusy))
    );
    let pause = control.command_with_ticket(PlaybackCommand::Pause).unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    assert_eq!(
        control.status.rejected_action(),
        Some((seek, PlaybackActionRejection::StreamActionCancelled))
    );
    // Pause cancelled the playing seek fade-out and started its own declicked
    // Pause fade, advancing one 8-frame block from 16 to 24.
    assert_eq!(control.status.position.load(Acquire), 24);
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        pause
    );
    let from = control
        .command_with_ticket(PlaybackCommand::PlayFrom(4096))
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while control.status.position.load(Acquire) != 4104 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // PlayFrom settled the in-flight Pause fade before starting at 4096, so
    // the first 8 target frames ramp in linearly from silence over 48 frames.
    let target_base = if grouped { 0.25 } else { 0.5 };
    let expected_ramp_in: [[f32; 2]; 8] = std::array::from_fn(|i| {
        let gain = (i + 1) as f32 * (1.0 / 48.0);
        [target_base * gain; 2]
    });
    assert_eq!(output, expected_ramp_in);
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        from
    );
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    control.command(PlaybackCommand::Seek(8192)).unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    // Playing seek fades out 8 frames at the old position without jumping yet.
    assert_eq!(control.status.position.load(Acquire), 4112);
    for _ in 0..COMMANDS {
        control.command(PlaybackCommand::Seek(1)).unwrap();
    }
    control.stop();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    assert_eq!(control.status.position.load(Acquire), 0);
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    let _ = retirement.advance().unwrap();
    let ready = recover(&mut control, &ticket);
    assert_eq!(ready.disposed.identity(), id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 4);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(ready);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn real_immediate_scene_waits_before_route_and_play_then_restarts_actual_clip() {
    real_immediate_scene(false, false, false, false, false, false);
}

#[test]
fn main_latency_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, false, false, false, false, false);
}

#[test]
fn upstream_latency_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, false, false, false, false);
}

#[test]
fn grouped_latency_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, true, false, false, false);
}

#[test]
fn fed_track_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, false, true, false, false);
}

#[test]
fn grouped_fed_track_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, true, true, false, false);
}

#[test]
fn return_feed_session_scene_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, false, false, true, false);
}
#[test]
fn grouped_return_feed_session_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, true, false, true, false);
}

#[test]
fn return_send_session_waits_for_pages_and_renders_without_allocations() {
    real_immediate_scene(true, true, false, false, false, true);
}

fn real_immediate_scene(
    with_latency: bool,
    upstream: bool,
    grouped: bool,
    feed: bool,
    return_feed: bool,
    return_send: bool,
) {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let mut snapshot = readiness::project_with_frames(8192).snapshot();
    snapshot.assets[0].source_sample_rate = 24_000;
    snapshot.assets[0].source_frames = 4096;
    snapshot.assets[0].conversion_version = hex_project::SINC_CONVERSION_V1;
    let scene = snapshot.next_id;
    let clip = scene + 1;
    snapshot.next_id += 2;
    snapshot.session.scenes.push(hex_project::SceneSnapshot {
        timeline: None,
        alternative_origin: None,
        id: scene,
        name: "scene".into(),
    });
    snapshot
        .session
        .cells
        .push(hex_project::SessionCellSnapshot {
            track: snapshot.tracks[0].id,
            scene,
            content: hex_project::SessionCellContentSnapshot::Audio(
                hex_project::SessionAudioClipSnapshot {
                    loop_range: None,
                    active: true,
                    flavor: hex_project::ClipFlavor::default(),
                    gain: hex_project::ClipGain::UNITY,
                    id: clip,
                    name: "launch".into(),
                    asset: snapshot.assets[0].id,
                    source_start: 4608,
                    source_end: 8192,
                },
            ),
        });
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let project = if with_latency {
        let mut editor = hex_project::Editor::new(project, 8).unwrap();
        let source_track = editor.project().tracks()[0].id();
        let destination = if grouped {
            let hex_project::Created::Track(group) = editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::GroupTracks {
                        tracks: hex_project::TrackSelectionIds::new(&[source_track]).unwrap(),
                        name: "group".into(),
                    },
                ))
                .unwrap()
            else {
                panic!("group")
            };
            group
        } else {
            source_track
        };
        let state = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
            if upstream {
                "hex.limiter"
            } else {
                "hex.saturator"
            },
        ))
        .unwrap();
        let command = if upstream {
            hex_project::Command::from(hex_project::DeviceCommand::InsertDevice {
                track: destination,
                before: None,
                state,
            })
        } else {
            hex_project::Command::from(hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            })
        };
        editor.execute(command).unwrap();
        if feed {
            let hex_project::Created::Track(receiver) = editor
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::InsertTrackWithDevice {
                        name: "receiver".into(),
                        before_track: None,
                        slot: hex_project::TrackDeviceSlot::Instrument,
                        state: hex_project::default_instrument_state().unwrap(),
                    },
                ))
                .unwrap()
            else {
                panic!("receiver")
            };
            editor
                .execute(hex_project::Command::from(
                    hex_project::DeviceCommand::RemoveInstrument { track: receiver },
                ))
                .unwrap();
            editor
                .execute(hex_project::Command::from(
                    hex_project::RoutingCommand::SetAudioFeed {
                        source: hex_project::RoutingOwner::Track(source_track),
                        destination: receiver,
                        gain: 0.5,
                    },
                ))
                .unwrap();
        }
        editor.project().clone()
    } else {
        project
    };
    let project = if return_feed || return_send {
        stream_fixture::project_with_return_feed(project, return_feed)
    } else {
        project
    };
    let asset = project.assets().next().unwrap().id();
    let scene = project.scenes()[0].id();
    let hex_project::SessionCellContent::Audio(audio) = project.session_cells()[0].content() else {
        panic!("audio fixture")
    };
    let clip = audio.id();
    let track_index = project
        .tracks()
        .iter()
        .position(|track| track.id() == project.session_cells()[0].track())
        .unwrap();
    let wav = stream_fixture::Wav::with_rate_and_samples(4096, 24_000, |f| {
        if f < 2048 { 8192 } else { 16384 }
    });
    let definition = wav.definition(asset, 11);
    let make_owner = if with_latency {
        stream_fixture::owner_with_effects
    } else {
        stream_fixture::owner_with_context
    };
    let mut owner = make_owner(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 26,
        }),
    );
    let id = owner.identity();
    let limits = reservation(&mut owner);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    let mut output = [[1.0; 2]; 8];
    data.owner_mut().unwrap().run(|c, _| {
        c.begin_block();
        c.render(&mut output).unwrap();
    });
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    let launch = control
        .launch_and_play_with_ticket(hex_engine::SessionPlaybackCommand::LaunchScene {
            scene,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    assert_eq!(output, [[0.0; 2]; 8]);
    assert_eq!(control.status.performance_frame.load(Acquire), 0);
    assert!(!control.status.playing.load(Acquire));
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        0
    );
    data.owner_mut().unwrap().run(|c, _| {
        assert_eq!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(track_index)
                .unwrap()
                .owner,
            hex_engine::SessionPlaybackOwner::Arrangement
        )
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while control.status.performance_frame.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    if !with_latency {
        assert_eq!(output, [[0.5; 2]; 8]);
    }
    assert_eq!(control.status.performance_frame.load(Acquire), 8);
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        launch
    );
    data.owner_mut().unwrap().run(|c, _| {
        assert_eq!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(track_index)
                .unwrap()
                .owner,
            hex_engine::SessionPlaybackOwner::Session { clip }
        )
    });
    if with_latency {
        while output.iter().all(|frame| frame[0] == 0.0) {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut output).unwrap();
                })
            }));
            assert!(control.status.performance_frame.load(Acquire) < 1024);
        }
    }
    let restart = control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::Immediate,
        })
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output).unwrap();
        })
    }));
    // The restarted clip starts at full level while its previous instance
    // fades out over the shared 128-frame declick.
    let restarted: Vec<_> = (0..8)
        .map(|frame| [0.5 + 0.5 * (128 - frame) as f32 / 128.0; 2])
        .collect();
    if with_latency {
        assert!(output.iter().flatten().any(|sample| *sample != 0.0));
    } else {
        assert_eq!(output.as_slice(), restarted.as_slice());
    }
    assert_eq!(
        control.status.stream_applied_command_prefix.load(Acquire),
        restart
    );
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    let _ = retirement.advance().unwrap();
    let ready = recover(&mut control, &ticket);
    assert_eq!(ready.disposed.identity(), id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 4);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(ready);
    drop(control);
    finish(&mut retirement);
}

#[test]
fn original_quantized_due_survives_pause_cancel_and_revocable_prewarm_pool_pressure() {
    prewarm_pool_pressure(false);
}

#[test]
fn abandoned_publication_restores_pending_launch_prewarm() {
    prewarm_pool_pressure(true);
}

fn prewarm_pool_pressure(abandon: bool) {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    let mut snapshot = readiness::project_with_frames(12288).snapshot();
    snapshot.loop_region = Some(hex_project::LoopRegion::new(0, 11487, true).unwrap());
    let scene = snapshot.next_id;
    let clip = scene + 1;
    let empty = scene + 2;
    snapshot.next_id += 3;
    snapshot.session.scenes.extend([
        hex_project::SceneSnapshot {
            timeline: None,
            alternative_origin: None,
            id: scene,
            name: "launch".into(),
        },
        hex_project::SceneSnapshot {
            timeline: None,
            alternative_origin: None,
            id: empty,
            name: "empty".into(),
        },
    ]);
    snapshot
        .session
        .cells
        .push(hex_project::SessionCellSnapshot {
            track: snapshot.tracks[0].id,
            scene,
            content: hex_project::SessionCellContentSnapshot::Audio(
                hex_project::SessionAudioClipSnapshot {
                    loop_range: None,
                    active: true,
                    flavor: hex_project::ClipFlavor::default(),
                    gain: hex_project::ClipGain::UNITY,
                    id: clip,
                    name: "future".into(),
                    asset: snapshot.assets[0].id,
                    source_start: 8192,
                    source_end: 12288,
                },
            ),
        });
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let scene = project.scenes()[0].id();
    let empty = project.scenes()[1].id();
    let track = project.tracks()[0].id();
    let hex_project::SessionCellContent::Audio(clip) = project.session_cells()[0].content() else {
        panic!("audio fixture")
    };
    let clip = clip.id();
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_samples(12288, |f| {
        if f < 4096 {
            8192
        } else if f < 8192 {
            16384
        } else {
            24576
        }
    });
    let definition = wav.definition(asset, 11);
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 27,
        }),
    );
    let id = owner.identity();
    let limits = reservation(&mut owner);
    let (mut control, mut data, errors, mut retirement) = anchored();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(2).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair_with_pool(vec![definition], 3),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 2,
            },
        )
        .unwrap_or_else(|refused| panic!("{}", refused.reason));
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    let mut output = [[0.0; 2]; 1024];
    data.owner_mut().unwrap().run(|c, _| {
        c.begin_block();
        c.render(&mut output[..8]).unwrap();
    });
    control.command(PlaybackCommand::Seek(4000)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while control.status.performance_frame.load(Acquire) != 4008 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output[..8]).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    // Empty scene is a genuine no-op, not a permanently occupied launch slot.
    control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchScene {
            scene: empty,
            quantization: hex_engine::LaunchQuantization::FourQuarter,
        })
        .unwrap();
    let first = control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchScene {
            scene,
            quantization: hex_engine::LaunchQuantization::FourQuarter,
        })
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| c.begin_block())
    }));
    assert_eq!(control.status.stream_scheduled_command.load(Acquire), first);
    assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
    let mut due = 0;
    data.owner_mut().unwrap().run(|c, _| {
        due = c
            .custody
            .active()
            .unwrap()
            .current()
            .unwrap()
            .playback
            .session_route_status(0)
            .unwrap()
            .pending
            .unwrap()
            .performance_frame;
    });
    assert_eq!(due, 96000);
    control.command(PlaybackCommand::Pause).unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output[..8]).unwrap();
        })
    }));
    // The streamed Pause keeps the clock running through its fade (#4151).
    assert_eq!(control.status.performance_frame.load(Acquire), 4016);
    data.owner_mut().unwrap().run(|c, _| {
        assert_eq!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(0)
                .unwrap()
                .pending
                .unwrap()
                .performance_frame,
            due
        )
    });
    control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::CancelPending {
            track: Some(track),
        })
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| c.begin_block())
    }));
    data.owner_mut().unwrap().run(|c, _| {
        assert!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(0)
                .unwrap()
                .pending
                .is_none()
        )
    });
    assert_eq!(
        control.status.stream_invalidated_schedule.load(Acquire),
        first
    );
    control.command(PlaybackCommand::Play).unwrap();
    data.owner_mut().unwrap().run(|c, _| {
        c.begin_block();
        c.render(&mut output[..1]).unwrap();
    });
    let launch = control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: hex_engine::LaunchQuantization::FourQuarter,
        })
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| c.begin_block())
    }));
    assert_eq!(
        control.status.stream_scheduled_command.load(Acquire),
        launch
    );
    // Let the real worker install the early page, while the old page is Active.
    loop {
        let mut pinned = false;
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                let (active_slot, domain_pages, _, stream_prefix) =
                    c.custody.stream_render_parts_mut();
                if let Some(ActivePublication::Eligible(active)) = active_slot {
                    pinned = active.test_launch_prewarm_protected(domain_pages, stream_prefix);
                }
            })
        }));
        if pinned {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    if abandon {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                let (active_slot, domain_pages) = c.custody.active_and_domain_pages_mut();
                if let Some(ActivePublication::Eligible(active)) = active_slot {
                    active.publication_replaces_prewarm(domain_pages);
                    active.publication_abandoned();
                }
            })
        }));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let mut pinned = false;
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    let (active_slot, domain_pages, _, stream_prefix) =
                        c.custody.stream_render_parts_mut();
                    if let Some(ActivePublication::Eligible(active)) = active_slot {
                        pinned = active.test_launch_prewarm_protected(domain_pages, stream_prefix);
                    }
                })
            }));
            if pinned {
                break;
            }
            assert!(
                std::time::Instant::now() < until,
                "abandoned publication stranded the pending launch prewarm"
            );
            std::thread::yield_now();
        }
    }
    assert!(control.status.performance_frame.load(Acquire) < 4096);
    let mut crossed = false;
    let mut pressure_observed = false;
    let mut previous = [0.0; 2];
    while control.status.performance_frame.load(Acquire) < due {
        let before = control.status.performance_frame.load(Acquire);
        let count = usize::try_from((due - before).min(1024)).unwrap();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output[..count]).unwrap();
            })
        }));
        previous = output[count - 1];
        if control.status.stream_buffering.load(Acquire)
            && control.status.performance_frame.load(Acquire) < due
        {
            // Actual current decode is pending after future pins revoked.
            // The same production service cannot reissue speculative work
            // before a real old-runtime chunk has committed.
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    let (active_slot, domain_pages, _, stream_prefix) =
                        c.custody.stream_render_parts_mut();
                    if let Some(ActivePublication::Eligible(active)) = active_slot {
                        assert!(!active.test_service_launch_prewarm(domain_pages, stream_prefix));
                    }
                })
            }));
            pressure_observed = true;
        }
        crossed |= control.status.performance_frame.load(Acquire) > 4096;
        assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(crossed && pressure_observed);
    assert_eq!(control.status.performance_frame.load(Acquire), due);
    // The final old chunk crossed page0→1 eight frames before due:
    // 96000 % 11487 == 4104. Page1 evicted speculative page2; blocked
    // prewarm could not reissue it. The actual due request must hold here.
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut output[..8]).unwrap();
        })
    }));
    assert_eq!(control.status.performance_frame.load(Acquire), due);
    assert_eq!(control.status.stream_activated_command.load(Acquire), 0);
    assert_page_fade(&output[..8], previous, [0.0; 2], 0);
    let mut held_frames = 8;
    loop {
        let held_endpoint = output[7];
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output[..8]).unwrap();
            })
        }));
        if control.status.stream_activated_command.load(Acquire) == launch {
            assert_page_fade(&output[..8], held_endpoint, [0.75; 2], 0);
            break;
        }
        assert_eq!(control.status.performance_frame.load(Acquire), due);
        assert_page_fade(&output[..8], previous, [0.0; 2], held_frames);
        held_frames += 8;
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(control.status.performance_frame.load(Acquire), due + 8);
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    data.owner_mut().unwrap().run(|c, _| {
        assert_eq!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(0)
                .unwrap()
                .owner,
            hex_engine::SessionPlaybackOwner::Session { clip }
        )
    });
    // A real shared-domain successor invalidates old-owner prewarm correlation,
    // even while the musical PendingRoute may inherit under existing semantics.
    let obsolete = control
        .session_command_with_ticket(hex_engine::SessionPlaybackCommand::BackToArrangement {
            quantization: hex_engine::LaunchQuantization::FourQuarter,
        })
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    loop {
        let mut pinned = false;
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                let (active_slot, domain_pages, _, stream_prefix) =
                    c.custody.stream_render_parts_mut();
                if let Some(ActivePublication::Eligible(active)) = active_slot {
                    pinned = active.test_launch_prewarm_protected(domain_pages, stream_prefix);
                }
            })
        }));
        if pinned {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let successor = stream_fixture::owner_with_context(
        &project,
        wav.definition(asset, 11).metadata,
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 28,
        }),
    );
    let successor_id = successor.identity();
    // Actual device-rate mismatch refuses before queue/split, preserving owner.
    control.rate = 44_100;
    let refused = control
        .stage_eligible_audio_candidate(
            successor,
            vec![domain],
            PublicationPolicy::InheritRuntime,
            0,
        )
        .err()
        .unwrap();
    assert_eq!(refused.owner.identity(), successor_id);
    assert_eq!(control.status.applied_revision.load(Acquire), 1);
    control.rate = 48_000;
    // The caller cannot relabel the captured document generation either.
    let refused = control
        .stage_eligible_audio_candidate(
            refused.owner,
            refused.domains,
            PublicationPolicy::InheritRuntime,
            1,
        )
        .err()
        .unwrap();
    assert_eq!(refused.owner.identity(), successor_id);
    let successor_ticket = control
        .stage_eligible_audio_candidate(
            refused.owner,
            refused.domains,
            PublicationPolicy::InheritRuntime,
            0,
        )
        .ok()
        .unwrap();
    while control.status.applied_revision.load(Acquire) != 2 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output[..8]).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        control.status.stream_activated_command.load(Acquire),
        launch
    );
    assert_ne!(
        control.status.stream_activated_command.load(Acquire),
        obsolete
    );
    assert_ne!(
        control.status.stream_invalidated_schedule.load(Acquire),
        obsolete
    );
    let mut successor_due = 0;
    data.owner_mut().unwrap().run(|c, _| {
        successor_due = c
            .custody
            .active()
            .unwrap()
            .current()
            .unwrap()
            .playback
            .session_route_status(0)
            .unwrap()
            .pending
            .unwrap()
            .performance_frame
    });
    assert_eq!(successor_due, 192000);
    while control.status.performance_frame.load(Acquire) <= successor_due {
        let before = control.status.performance_frame.load(Acquire);
        let count = if before == successor_due {
            8
        } else {
            usize::try_from((successor_due - before).min(1024)).unwrap()
        };
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut output[..count]).unwrap();
            })
        }));
        if control.status.performance_frame.load(Acquire) <= successor_due {
            assert_ne!(
                control.status.stream_activated_command.load(Acquire),
                obsolete
            );
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        control.status.stream_activated_command.load(Acquire),
        obsolete
    );
    data.owner_mut().unwrap().run(|c, _| {
        assert_eq!(
            c.custody
                .active()
                .unwrap()
                .current()
                .unwrap()
                .playback
                .session_route_status(0)
                .unwrap()
                .owner,
            hex_engine::SessionPlaybackOwner::Arrangement
        )
    });
    let old = recover(&mut control, &ticket);
    assert_eq!(old.disposed.identity(), id);
    drop(old);
    let ticket = successor_ticket;
    let id = successor_id;
    let mut backend = Some(());
    let mut pending = false;
    let mut disposed = false;
    let _ = crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    let _ = retirement.advance().unwrap();
    let ready = recover(&mut control, &ticket);
    assert_eq!(ready.disposed.identity(), id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        control.reclaim();
        if let Some(report) = control.recover_audio_candidate_domain(domain) {
            assert!(report.worker_joined && report.accounting_complete);
            assert_eq!(report.page_buffers, 3);
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    drop(ready);
    drop(control);
    finish(&mut retirement);
}

fn max_adjacent_step(samples: &[hex_engine::Frame]) -> f32 {
    samples
        .windows(2)
        .flat_map(|pair| [0, 1].map(|ch| (pair[1][ch] - pair[0][ch]).abs()))
        .fold(0.0_f32, f32::max)
}

#[test]
fn streamed_playing_seeks_declick_across_block_sizes_and_actions() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    const F: f32 = 128.0;
    let project = readiness::project_with_frames(12_288);
    let asset = project.assets().next().unwrap().id();
    // Opposite full-scale polarity across the 4096-frame page boundary so any
    // un-faded jump produces a 2.0 step instead of <= 1/F.
    let wav =
        stream_fixture::Wav::with_samples(
            12_288,
            |frame| {
                if frame < 4096 { 32_767 } else { -32_768 }
            },
        );
    let actions = [
        PlaybackAction::Transport(PlaybackCommand::Seek(4096)),
        PlaybackAction::Transport(PlaybackCommand::PlayFrom(4096)),
        PlaybackAction::Session(hex_engine::SessionPlaybackCommand::Seek(4096)),
    ];
    for block in [1usize, 64, 100, 512] {
        for action in actions {
            let definition = wav.definition(asset, 11);
            let mut owner = stream_fixture::owner_with_context(
                &project,
                definition.metadata.clone(),
                Some(hex_engine::AudioSourceContext {
                    project_generation: 0,
                    editor_revision: 1,
                }),
            );
            let limits = reservation(&mut owner);
            let (mut control, mut callback) = channel(48_000).unwrap();
            let mut reader = control
                .enable_action_outcomes_on_control(&mut callback)
                .unwrap();
            let root = control.native_candidate_root();
            let (mut data, errors, terminals, mut client, mut publication) =
                crate::native_callback_owner::reserve_native_worker(control, callback, None);
            let mut retirement =
                crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
            let control = publication.control().unwrap();
            control.enable_native_custody().unwrap();
            control
                .configure_audio_candidate_publication(limits)
                .unwrap();
            control.configure_audio_candidate_streaming(3).unwrap();
            let domain = control
                .register_audio_candidate_domain_with_readiness(
                    stream_fixture::pair(definition),
                    hex_stream::StreamReadinessReservation {
                        extents_per_role: 3,
                    },
                )
                .ok()
                .unwrap();
            data.owner_mut().unwrap().run(|c, _| c.begin_block());
            let _ticket = control
                .stage_eligible_audio_candidate(
                    owner,
                    vec![domain],
                    PublicationPolicy::InheritRuntime,
                    0,
                )
                .ok()
                .unwrap();
            client.activate();
            let play = client.command_with_ticket(PlaybackCommand::Play).unwrap();
            let mut chunk = vec![[0.0; 2]; block];
            let mut history = Vec::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while client.status().unwrap().applied_revision.load(Acquire) == 0 {
                zero(allocation_counter::measure(|| {
                    data.owner_mut().unwrap().run(|c, _| {
                        c.begin_block();
                        c.render(&mut chunk).unwrap();
                    })
                }));
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            history.extend_from_slice(&chunk);
            assert_eq!(
                reader.try_take(),
                Some(ActionOutcomeReceipt {
                    ticket: play,
                    outcome: ActionOutcome::Applied,
                })
            );
            // Render a short steady-state prefix at +1.0 before seeking across
            // the page boundary to -1.0.
            let mut prefix_frames = history.len();
            while prefix_frames < 32 {
                zero(allocation_counter::measure(|| {
                    data.owner_mut().unwrap().run(|c, _| {
                        c.begin_block();
                        c.render(&mut chunk).unwrap();
                    })
                }));
                history.extend_from_slice(&chunk);
                prefix_frames += block;
            }
            assert!(
                (history.last().unwrap()[0] - 1.0).abs() < 1e-3,
                "expected steady +1.0 before seek (block={block})"
            );
            let seek_ticket = match action {
                PlaybackAction::Transport(cmd) => client.command_with_ticket(cmd).unwrap(),
                PlaybackAction::Session(cmd) => client.session_command_with_ticket(cmd).unwrap(),
                _ => unreachable!(),
            };
            let mut applied = false;
            let mut post_apply_frames = 0usize;
            while !applied || post_apply_frames < 256 {
                zero(allocation_counter::measure(|| {
                    data.owner_mut().unwrap().run(|c, _| {
                        c.begin_block();
                        c.render(&mut chunk).unwrap();
                    })
                }));
                history.extend_from_slice(&chunk);
                if !applied {
                    if let Some(receipt) = reader.try_take() {
                        assert_eq!(
                            receipt,
                            ActionOutcomeReceipt {
                                ticket: seek_ticket,
                                outcome: ActionOutcome::Applied,
                            }
                        );
                        applied = true;
                    }
                } else {
                    post_apply_frames += block;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(
                client.status().unwrap().position.load(Acquire) >= 4096 + 128,
                "seek must advance into target page (block={block})"
            );
            assert!(
                (history.last().unwrap()[0] + 1.0).abs() < 1e-3,
                "expected settled -1.0 after ramp-in (block={block})"
            );
            let step = max_adjacent_step(&history);
            assert!(
                step <= 1.0 / F + 1e-4,
                "streamed seek step {step} exceeded 1/F ({}) for block={block}, action={action:?}",
                1.0 / F
            );
            assert_eq!(
                client
                    .status()
                    .unwrap()
                    .stream_starved_callbacks
                    .load(Acquire),
                0
            );
            client.stop();
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut chunk).unwrap();
                })
            }));
            let mut backend = Some(());
            let mut dispose_pending = false;
            let mut disposed = false;
            crate::lifecycle::test_dispose_backend(
                &mut backend,
                &mut dispose_pending,
                &mut disposed,
                &mut retirement,
                |_| Ok(()),
            )
            .unwrap();
            drop(data);
            drop(errors);
            drop(client);
            drop(publication);
            finish(&mut retirement);
            while !root.test_eligible_complete() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
        }
    }
}

#[test]
fn streamed_seek_refusal_and_priority_stop_preserve_smooth_recovery_and_custody() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    const F: f32 = 128.0;
    let project = readiness::project_with_frames(12_288);
    let asset = project.assets().next().unwrap().id();
    let wav = stream_fixture::Wav::with_samples(12_288, |_| 32_767);
    let definition = wav.definition(asset, 11);
    let source_path = definition.path.clone();
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 1,
        }),
    );
    let limits = reservation(&mut owner);
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut reader = control
        .enable_action_outcomes_on_control(&mut callback)
        .unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement =
        crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
    let control = publication.control().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let _ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    client.activate();
    let play = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let mut chunk = [[0.0; 2]; 32];
    let mut history = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while client.status().unwrap().applied_revision.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    history.extend_from_slice(&chunk);
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: play,
            outcome: ActionOutcome::Applied,
        })
    );
    // Corrupt source on disk so the uncached target page fails with
    // StreamSourceChanged after the F-frame fade-out; resumed old playback
    // must ramp back in with step <= 1/F.
    std::fs::write(&source_path, b"corrupted").unwrap();
    let seek = client
        .command_with_ticket(PlaybackCommand::Seek(COLD_SEEK_FRAME))
        .unwrap();
    let mut rejected = false;
    let mut recovery_frames = 0usize;
    while !rejected || recovery_frames < 192 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        history.extend_from_slice(&chunk);
        if !rejected {
            if let Some(receipt) = reader.try_take() {
                assert_eq!(
                    receipt,
                    ActionOutcomeReceipt {
                        ticket: seek,
                        outcome: ActionOutcome::Rejected(
                            PlaybackActionRejection::StreamSourceChanged,
                        ),
                    }
                );
                rejected = true;
            }
        } else {
            recovery_frames += chunk.len();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let step = max_adjacent_step(&history);
    assert!(
        step <= 1.0 / F + 1e-4,
        "resumed playback after refused streamed seek stepped {step} > 1/F"
    );
    assert!((history.last().unwrap()[0] - 1.0).abs() < 1e-3);

    // Issue another seek, render one partial fade-out block, then assert
    // Priority Stop supersedes it immediately without waiting for fade end.
    let seek2 = client
        .command_with_ticket(PlaybackCommand::Seek(2048))
        .unwrap();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut chunk).unwrap();
        })
    }));
    assert_eq!(reader.try_take(), None);
    client.stop();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut chunk).unwrap();
        })
    }));
    assert!(!client.status().unwrap().playing.load(Acquire));
    assert_eq!(client.status().unwrap().position.load(Acquire), 0);
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: seek2,
            outcome: ActionOutcome::Superseded,
        })
    );
    let mut backend = Some(());
    let mut dispose_pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut dispose_pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    drop(client);
    drop(publication);
    finish(&mut retirement);
    while !root.test_eligible_complete() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn streamed_to_resident_and_resident_to_streamed_seeks_declick() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    const F: f32 = 128.0;
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "mixed".into(),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let hex_project::Created::Asset(resident_asset) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: "resident.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            },
        ))
        .unwrap()
    else {
        panic!("resident asset")
    };
    let hex_project::Created::Asset(streamed_asset) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: "streamed.wav".into(),
                sample_rate: 48_000,
                frames: 8192,
            },
        ))
        .unwrap()
    else {
        panic!("streamed asset")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::PlaceClip {
                track,
                asset: resident_asset,
                start: 0,
                duration: 4096,
                source_offset: 0,
                source_length: 4096,
                looping: false,
            },
        ))
        .unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::PlaceClip {
                track,
                asset: streamed_asset,
                start: 4096,
                duration: 8192,
                source_offset: 0,
                source_length: 8192,
                looping: false,
            },
        ))
        .unwrap();
    let project = editor.project().clone();
    let wav = stream_fixture::Wav::with_samples(8192, |_| -32_768);
    let definition = wav.definition(streamed_asset, 79);
    let sources = vec![
        (
            resident_asset,
            hex_engine::OwnedAudioSource::try_resident(48_000, vec![[1.0, 1.0]; 4096])
                .ok()
                .unwrap(),
        ),
        (
            streamed_asset,
            hex_engine::OwnedAudioSource::try_streamed(definition.metadata.clone())
                .ok()
                .unwrap(),
        ),
    ];
    let bank = hex_engine::OwnedAudioInputs::try_new(
        sources,
        hex_engine::AudioStorageReservation {
            allocation_items: 64,
            handle_obligations: 256,
            max_prepared_data_bytes: 96 * 1024 * 1024,
            max_construction_data_bytes: 96 * 1024 * 1024,
            caller_retained_bytes: 0,
            caller_construction_bytes: 0,
        },
    )
    .ok()
    .unwrap();
    let mut custody = hex_engine::AudioPreparationCustody::try_new_on_control().unwrap();
    let input = hex_engine::AudioArrangementInput::new(&project, 79, bank)
        .with_audio_prepared_revision()
        .with_source_context(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 1,
        });
    let prep_token = custody.begin_input_on_control(input).ok().unwrap();
    let mut owner = hex_engine::AudioCandidateOwner::try_new_on_control(custody, prep_token)
        .ok()
        .unwrap();
    let limits = reservation(&mut owner);
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut reader = control
        .enable_action_outcomes_on_control(&mut callback)
        .unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement =
        crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
    let control = publication.control().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let _ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    client.activate();
    let play = client.command_with_ticket(PlaybackCommand::Play).unwrap();
    let mut chunk = [[0.0; 2]; 100];
    let mut history = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while client.status().unwrap().applied_revision.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    history.extend_from_slice(&chunk);
    assert_eq!(
        reader.try_take(),
        Some(ActionOutcomeReceipt {
            ticket: play,
            outcome: ActionOutcome::Applied,
        })
    );
    assert!((history.last().unwrap()[0] - 1.0).abs() < 1e-3);

    // 1. Resident (+1.0) -> Streamed (-1.0)
    let to_streamed = client
        .command_with_ticket(PlaybackCommand::Seek(4096))
        .unwrap();
    let mut applied = false;
    let mut post = 0usize;
    while !applied || post < 256 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        history.extend_from_slice(&chunk);
        if !applied {
            if let Some(receipt) = reader.try_take() {
                assert_eq!(
                    receipt,
                    ActionOutcomeReceipt {
                        ticket: to_streamed,
                        outcome: ActionOutcome::Applied,
                    }
                );
                applied = true;
            }
        } else {
            post += chunk.len();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!((history.last().unwrap()[0] + 1.0).abs() < 1e-3);

    // 2. Streamed (-1.0) -> Resident (+1.0)
    let to_resident = client
        .command_with_ticket(PlaybackCommand::PlayFrom(0))
        .unwrap();
    let mut applied = false;
    let mut post = 0usize;
    while !applied || post < 256 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        history.extend_from_slice(&chunk);
        if !applied {
            if let Some(receipt) = reader.try_take() {
                assert_eq!(
                    receipt,
                    ActionOutcomeReceipt {
                        ticket: to_resident,
                        outcome: ActionOutcome::Applied,
                    }
                );
                applied = true;
            }
        } else {
            post += chunk.len();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!((history.last().unwrap()[0] - 1.0).abs() < 1e-3);
    let step = max_adjacent_step(&history);
    assert!(
        step <= 1.0 / F + 1e-4,
        "resident<->streamed seek step {step} exceeded 1/F"
    );

    client.stop();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut chunk).unwrap();
        })
    }));
    let mut backend = Some(());
    let mut dispose_pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut dispose_pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    drop(client);
    drop(publication);
    finish(&mut retirement);
    while !root.test_eligible_complete() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn streamed_stopped_play_from_inside_audio_ramps_in_and_bridges_priority_stop() {
    let _serial = serial();
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return;
    }
    const F: f32 = 48.0;
    let project = readiness::project_with_frames(12_288);
    let asset = project.assets().next().unwrap().id();
    let wav =
        stream_fixture::Wav::with_samples(
            12_288,
            |frame| {
                if frame < 4096 { 32_767 } else { -32_768 }
            },
        );
    let definition = wav.definition(asset, 11);
    let mut owner = stream_fixture::owner_with_context(
        &project,
        definition.metadata.clone(),
        Some(hex_engine::AudioSourceContext {
            project_generation: 0,
            editor_revision: 1,
        }),
    );
    let limits = reservation(&mut owner);
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut reader = control
        .enable_action_outcomes_on_control(&mut callback)
        .unwrap();
    let root = control.native_candidate_root();
    let (mut data, errors, terminals, mut client, mut publication) =
        crate::native_callback_owner::reserve_native_worker(control, callback, None);
    let mut retirement =
        crate::native_callback_owner::NativeRetirement::new(terminals, root.clone());
    let control = publication.control().unwrap();
    control.enable_native_custody().unwrap();
    control
        .configure_audio_candidate_publication(limits)
        .unwrap();
    control.configure_audio_candidate_streaming(3).unwrap();
    let domain = control
        .register_audio_candidate_domain_with_readiness(
            stream_fixture::pair(definition),
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .ok()
        .unwrap();
    data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let _ticket = control
        .stage_eligible_audio_candidate(owner, vec![domain], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap();
    client.activate();
    let mut chunk = [[0.0; 2]; 64];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while client.status().unwrap().applied_revision.load(Acquire) == 0 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }

    // 1. Stopped PlayFrom(4096) on a streamed page ramps in smoothly from silence.
    let from_mid = client
        .command_with_ticket(PlaybackCommand::PlayFrom(4096))
        .unwrap();
    let mut history = vec![[0.0; 2]];
    let mut applied = false;
    let mut post = 0usize;
    while !applied || post < 256 {
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
        history.extend_from_slice(&chunk);
        if !applied {
            if let Some(receipt) = reader.try_take() {
                assert_eq!(
                    receipt,
                    ActionOutcomeReceipt {
                        ticket: from_mid,
                        outcome: ActionOutcome::Applied,
                    }
                );
                applied = true;
            }
        } else {
            post += chunk.len();
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!((history.last().unwrap()[0] + 1.0).abs() < 1e-3);
    let step = max_adjacent_step(&history);
    assert!(
        step <= 1.0 / F + 1e-4,
        "stopped streamed PlayFrom(4096) step {step} exceeded 1/F"
    );

    // 2. Stop resets the transport while the last PCM ramps out.
    client.stop_with_declick();
    zero(allocation_counter::measure(|| {
        data.owner_mut().unwrap().run(|c, _| {
            c.begin_block();
            c.render(&mut chunk).unwrap();
        })
    }));
    let mut stop_output = vec![[-1.0; 2]];
    stop_output.extend_from_slice(&chunk);
    assert!(max_adjacent_step(&stop_output) <= 1.0 / F + 1e-4);
    assert_eq!(chunk[F as usize - 1], [0.0; 2]);
    assert!(!client.status().unwrap().playing.load(Acquire));
    assert_eq!(client.status().unwrap().position.load(Acquire), 0);

    // Project and explicit section starts both keep their first sample.
    for (command, expected) in [
        (PlaybackCommand::PlayFrom(0), 1.0),
        (
            PlaybackCommand::PlayFromWithNoteChase {
                frame: 4096,
                note_chase: hex_engine::NoteChase::On,
                fade: hex_engine::PlaybackStartFade::PreserveOnset,
            },
            -1.0,
        ),
    ] {
        let start = client.command_with_ticket(command).unwrap();
        let first = loop {
            zero(allocation_counter::measure(|| {
                data.owner_mut().unwrap().run(|c, _| {
                    c.begin_block();
                    c.render(&mut chunk).unwrap();
                })
            }));
            if let Some(receipt) = reader.try_take() {
                assert_eq!(
                    receipt,
                    ActionOutcomeReceipt {
                        ticket: start,
                        outcome: ActionOutcome::Applied,
                    }
                );
                break chunk[0][0];
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert!((first - expected).abs() < 1e-3, "{command:?}: got {first}");

        client.stop();
        zero(allocation_counter::measure(|| {
            data.owner_mut().unwrap().run(|c, _| {
                c.begin_block();
                c.render(&mut chunk).unwrap();
            })
        }));
    }
    let mut backend = Some(());
    let mut dispose_pending = false;
    let mut disposed = false;
    crate::lifecycle::test_dispose_backend(
        &mut backend,
        &mut dispose_pending,
        &mut disposed,
        &mut retirement,
        |_| Ok(()),
    )
    .unwrap();
    drop(data);
    drop(errors);
    drop(client);
    drop(publication);
    finish(&mut retirement);
    while !root.test_eligible_complete() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}
