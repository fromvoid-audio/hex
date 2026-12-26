//! Real disk lane, bounded loan pressure and existing recovery/Save As consumers.
use super::*;
use hex_project::{AutomationValue, Command, Created, Editor, Project};
use hex_storage::automation_draft::{DraftClock, DraftOutcome, DraftReadLimits, DraftReader};
use std::{
    fs,
    sync::{
        Barrier,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "hex-session-automation-draft-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fixture() -> (Project, DraftTarget, DraftProvenance) {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "original source".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    (
        editor.project().clone(),
        DraftTarget::TrackGain { track },
        DraftProvenance {
            sample_rate: 48000,
            output_identity: 9,
            project_generation: 0,
            editor_revision: 2,
            audio_revision: 7,
            transport_epoch: 1,
            gesture_serial: 1,
        },
    )
}
fn event(sequence: u64) -> AppliedEvent {
    AppliedEvent {
        sequence,
        performance_frame: sequence * 3,
        content_frame: (sequence % 97) * 3,
        loop_pass: sequence / 97,
        value: AutomationValue::new((sequence % 10) as f32 / 10.0).unwrap(),
    }
}
fn reader(path: &Path) -> DraftReader {
    DraftReader::open(
        path,
        DraftReadLimits {
            max_source_bytes: 64 * 1024,
        },
    )
    .unwrap()
}

pub(in crate::service) fn failed_outcome(
    path: PathBuf,
    acknowledged: u64,
    durable_prefix: DraftPrefixIdentity,
    events: &[AppliedEvent],
) -> DraftWorkerOutcome {
    let retained = if events.is_empty() {
        Vec::new()
    } else {
        let mut payload = [event(1); EVENTS_PER_BATCH];
        payload[..events.len()].copy_from_slice(events);
        let batch = Box::new(Batch {
            slot: 0,
            ticket: 1,
            payload: BatchPayload::Single(Box::new(payload)),
            len: events.len(),
        });
        vec![RetainedBatch(batch)]
    };
    DraftWorkerOutcome {
        path,
        admitted_events: acknowledged + events.len() as u64,
        grouped: false,
        progress: DraftProgress {
            durable_events: acknowledged,
            ..Default::default()
        },
        durable_prefix,
        requested_terminal: DraftTerminal::Interrupted,
        failure: Some("test failure".into()),
        retained,
    }
}

fn copy_test(
    outcome: &DraftWorkerOutcome,
    destination: &Path,
    limits: DraftReadLimits,
    max_events: u64,
) -> Result<(), String> {
    copy_failed_on_control(outcome, destination, limits, max_events)
}

fn wait_recovery(worker: &mut RecoveryCopyWorker) -> RecoveryCopyCompletion {
    let end = Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(completion) = worker.poll() {
            return completion;
        }
        assert!(Instant::now() < end, "recovery worker did not finish");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn recovery_worker_keeps_original_custody_while_copy_is_delayed() {
    let files = Files::new();
    let source = files.path("worker-source");
    let destination = files.path("worker-copy");
    let (project, target, stamp) = fixture();
    let mut writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    writer.append(&[event(1)]).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let original = fs::read(&source).unwrap();
    let outcome = Arc::new(failed_outcome(source.clone(), 1, identity, &[event(2)]));
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let copy_path = destination.clone();
    let limits = DraftReadLimits {
        max_source_bytes: 65536,
    };
    let mut worker = RecoveryCopyWorker::default();
    worker
        .start_with(&outcome, move |source| {
            let _ = started_tx.send(());
            release_rx.recv().map_err(|error| error.to_string())?;
            copy_failed_on_control(source, &copy_path, limits, 2)
        })
        .unwrap();
    let started = started_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .is_ok();
    let pending = worker.poll().is_none();
    let refused = worker
        .start(&outcome, files.path("second"), limits, 2)
        .is_err();
    let _ = release_tx.send(());
    assert!(started && pending && refused);
    let completion = wait_recovery(&mut worker);
    assert!(completion.result.is_ok());
    assert!(Arc::ptr_eq(&outcome, &completion.outcome));
    assert_eq!(completion.outcome.retained[0].events(), &[event(2)]);
    assert_eq!(fs::read(source).unwrap(), original);
    assert_eq!(reader(&destination).progress().durable_events, 2);
    assert!(worker.poll().is_none());
}

#[test]
fn recovery_worker_returns_custody_after_copy_error_and_panic() {
    let files = Files::new();
    let source = files.path("worker-source");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let outcome = Arc::new(failed_outcome(source, 0, identity, &[event(1)]));
    let mut worker = RecoveryCopyWorker::default();
    worker
        .start(
            &outcome,
            files.path("missing").join("output"),
            DraftReadLimits {
                max_source_bytes: 65536,
            },
            1,
        )
        .unwrap();
    let refused = wait_recovery(&mut worker);
    assert!(refused.result.is_err());
    assert!(Arc::ptr_eq(&outcome, &refused.outcome));
    worker
        .start_with(&outcome, |_| panic!("injected worker failure"))
        .unwrap();
    let failed = wait_recovery(&mut worker);
    assert!(failed.result.is_err());
    assert!(Arc::ptr_eq(&outcome, &failed.outcome));
    assert_eq!(failed.outcome.retained[0].events(), &[event(1)]);
}

#[test]
fn recovery_worker_shutdown_joins_before_releasing_its_custody() {
    let files = Files::new();
    let source = files.path("worker-source");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let outcome = Arc::new(failed_outcome(source, 0, identity, &[event(1)]));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let mut worker = RecoveryCopyWorker::default();
    worker
        .start_with(&outcome, move |_| {
            let _ = entered_tx.send(());
            release_rx.recv().map_err(|error| error.to_string())?;
            Ok(())
        })
        .unwrap();
    let entered = entered_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .is_ok();
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
    let owner = std::thread::spawn(move || {
        drop(worker);
        let _ = dropped_tx.send(());
    });
    let waited = dropped_rx
        .recv_timeout(std::time::Duration::from_millis(20))
        .is_err();
    let _ = release_tx.send(());
    let joined = dropped_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .is_ok();
    owner.join().unwrap();
    assert!(entered && waited && joined);
    assert_eq!(outcome.retained[0].events(), &[event(1)]);
}

#[test]
fn failed_copy_reconciles_partial_and_complete_overlaps() {
    for visible in 1..=3 {
        let files = Files::new();
        let source = files.path("source");
        let output = files.path("copy");
        let (project, target, stamp) = fixture();
        let mut writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
        writer.append(&[event(1)]).unwrap();
        let identity = writer.durable_prefix_identity();
        writer
            .append(&(2..=visible).map(event).collect::<Vec<_>>())
            .unwrap();
        drop(writer);
        let original = fs::read(&source).unwrap();
        let outcome = failed_outcome(source.clone(), 1, identity, &[event(2), event(3)]);
        copy_test(
            &outcome,
            &output,
            DraftReadLimits {
                max_source_bytes: 65536,
            },
            3,
        )
        .unwrap();
        let mut recovered = reader(&output);
        let mut page = [None; 4];
        assert_eq!(recovered.read_events(0, &mut page).unwrap(), 3);
        assert_eq!(
            &page[..3],
            &[Some(event(1)), Some(event(2)), Some(event(3))]
        );
        assert_eq!(recovered.outcome(), DraftOutcome::Interrupted);
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(outcome.retained[0].events(), &[event(2), event(3)]);
    }
}

/// A starting process holds an inherited draft lock for a moment. Copying waits
/// for that, and still reports a draft that stays locked.
#[test]
fn failed_copy_waits_briefly_for_a_closed_writer_lock() {
    let files = Files::new();
    let source = files.path("source");
    let (project, target, stamp) = fixture();
    let mut writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    writer.append(&[event(1)]).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let original = fs::read(&source).unwrap();
    let outcome = failed_outcome(source.clone(), 1, identity, &[event(2)]);
    let limits = DraftReadLimits {
        max_source_bytes: 65536,
    };

    let held = fs::File::open(&source).unwrap();
    held.lock().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(held);
    });
    let output = files.path("copy");
    copy_test(&outcome, &output, limits, 2).unwrap();
    release.join().unwrap();
    assert_eq!(reader(&output).progress().durable_events, 2);

    let held = fs::File::open(&source).unwrap();
    held.lock().unwrap();
    let refused = files.path("refused");
    let started = Instant::now();
    let error = copy_test(&outcome, &refused, limits, 2).unwrap_err();
    assert!(started.elapsed() >= recovery_copy::CLOSED_WRITER_WAIT);
    assert!(error.contains("automation draft is busy"), "{error}");
    assert!(!refused.exists());
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn failed_copy_refuses_inconsistent_custody_and_keeps_original() {
    let files = Files::new();
    let source = files.path("source");
    let (project, target, stamp) = fixture();
    let mut writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    writer.append(&[event(1)]).unwrap();
    let identity1 = writer.durable_prefix_identity();
    writer.append(&[event(2)]).unwrap();
    let identity2 = writer.durable_prefix_identity();
    let original = fs::read(&source).unwrap();
    writer.append(&[event(3)]).unwrap();
    let identity3 = writer.durable_prefix_identity();
    drop(writer);
    fs::write(&source, &original).unwrap();
    let limits = DraftReadLimits {
        max_source_bytes: 65536,
    };
    let mismatch = failed_outcome(source.clone(), 1, identity1, &[event(3)]);
    assert!(copy_test(&mismatch, &files.path("mismatch"), limits, 4).is_err());
    let missing = failed_outcome(source.clone(), 3, identity3, &[]);
    assert!(copy_test(&missing, &files.path("missing"), limits, 4).is_err());
    let duplicate = failed_outcome(source.clone(), 2, identity2, &[event(2)]);
    assert!(copy_test(&duplicate, &files.path("duplicate"), limits, 4).is_err());
    assert!(copy_test(&duplicate, &files.path("budget"), limits, 1).is_err());
    let collision = files.path("collision");
    fs::write(&collision, b"keep").unwrap();
    let valid = failed_outcome(source.clone(), 2, identity2, &[]);
    assert!(copy_test(&valid, &collision, limits, 4).is_err());
    assert_eq!(fs::read(&collision).unwrap(), b"keep");
    let wrong_count = failed_outcome(source.clone(), 2, identity1, &[]);
    assert!(copy_test(&wrong_count, &files.path("wrong-count"), limits, 4).is_err());
    let replacement = files.path("replacement");
    let mut other = DraftWriter::create_new(&replacement, &project, target, stamp).unwrap();
    other.append(&[event(2), event(3)]).unwrap();
    drop(other);
    fs::write(&source, fs::read(replacement).unwrap()).unwrap();
    assert!(copy_test(&valid, &files.path("replaced"), limits, 4).is_err());
    let wrong_header = files.path("wrong-header");
    let mut wrong_stamp = stamp;
    wrong_stamp.gesture_serial += 1;
    let mut other = DraftWriter::create_new(&wrong_header, &project, target, wrong_stamp).unwrap();
    other.append(&[event(1), event(2)]).unwrap();
    drop(other);
    fs::write(&source, fs::read(wrong_header).unwrap()).unwrap();
    assert!(copy_test(&valid, &files.path("replaced-header"), limits, 4).is_err());
    fs::write(&source, &original).unwrap();
    assert_eq!(fs::read(&source).unwrap(), original);
}

#[test]
fn failed_copy_retains_valid_prefix_after_damaged_tail_and_reports_output_error() {
    let files = Files::new();
    let source = files.path("source");
    let (project, target, stamp) = fixture();
    let mut writer = DraftWriter::create_new(&source, &project, target, stamp).unwrap();
    writer.append(&[event(1)]).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let mut bytes = fs::read(&source).unwrap();
    bytes.push(3);
    fs::write(&source, &bytes).unwrap();
    let outcome = failed_outcome(source.clone(), 1, identity, &[event(2)]);
    let limits = DraftReadLimits {
        max_source_bytes: 65536,
    };
    assert!(copy_test(&outcome, &files.path("missing-dir").join("copy"), limits, 2).is_err());
    let output = files.path("copy");
    copy_test(&outcome, &output, limits, 2).unwrap();
    let mut recovered = reader(&output);
    let mut page = [None; 2];
    assert_eq!(recovered.read_events(0, &mut page).unwrap(), 2);
    assert_eq!(page, [Some(event(1)), Some(event(2))]);
    assert_eq!(recovered.outcome(), DraftOutcome::Interrupted);
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn failed_copy_preserves_capture_clock_with_no_retained_events() {
    let files = Files::new();
    let source = files.path("clocked-source");
    let output = files.path("clocked-copy");
    let (project, target, stamp) = fixture();
    let clock = hex_storage::automation_draft::CaptureClock {
        sample_rate: 48000,
        loop_region: None,
    };
    let mut writer =
        DraftWriter::create_with_clock(&source, &project, target, stamp, clock).unwrap();
    writer.append(&[event(1)]).unwrap();
    let identity = writer.durable_prefix_identity();
    drop(writer);
    let outcome = failed_outcome(source, 1, identity, &[]);
    copy_test(
        &outcome,
        &output,
        DraftReadLimits {
            max_source_bytes: 65536,
        },
        1,
    )
    .unwrap();
    let recovered = reader(&output);
    assert_eq!(recovered.capture_clock(), Some(clock));
    assert_eq!(recovered.progress().durable_events, 1);
    assert_eq!(
        recovered.progress().durable_terminal,
        Some(DraftTerminal::Interrupted)
    );
}
fn send(input: &mut DraftInput, events: &[AppliedEvent]) {
    let mut batch = input.reserve_batch().unwrap().unwrap();
    for event in events {
        batch.push(*event).unwrap();
    }
    batch.submit().unwrap();
}

#[cfg(feature = "recording-fault-test-support")]
#[test]
fn per_take_injected_append_failure_retains_original_batch_without_terminal() {
    let files = Files::new();
    let path = files.path("injected-writer");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
    let original = std::fs::read(&path).unwrap();
    let (mut input, worker) = spawn_writer_on_control(writer).unwrap();
    input.inject_next_append_failure().unwrap();
    assert!(input.inject_next_append_failure().is_err());
    send(&mut input, &[event(1)]);
    input.finish(DraftTerminal::Interrupted).unwrap();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.failure.is_some());
    assert_eq!(outcome.retained.len(), 1);
    assert_eq!(outcome.retained[0].events(), &[event(1)]);
    assert_eq!(outcome.requested_terminal, DraftTerminal::Interrupted);
    assert_eq!(outcome.progress.durable_terminal, None);
    assert_eq!(std::fs::read(path).unwrap(), original);
}

pub(in crate::service) fn injected_failed_writer(
    writer: DraftWriter,
    event: AppliedEvent,
) -> DraftWorkerOutcome {
    injected_failed_writer_with_terminal(writer, event, DraftTerminal::Interrupted)
}

pub(in crate::service) fn injected_failed_writer_with_terminal(
    writer: DraftWriter,
    event: AppliedEvent,
    terminal: DraftTerminal,
) -> DraftWorkerOutcome {
    let barrier = Arc::new(Barrier::new(2));
    let held = Arc::clone(&barrier);
    let (mut input, worker) = spawn_with_start(writer, move || {
        held.wait();
    })
    .unwrap();
    send(&mut input, &[event]);
    input.finish(terminal).unwrap();
    input.shared.state().failed = true;
    barrier.wait();
    worker.join_on_control().unwrap()
}
#[test]
fn three_loan_backpressure_and_independent_terminal_preserve_fifo_and_exact_file() {
    let files = Files::new();
    let path = files.path("take.hex-automation-draft");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let held = Arc::clone(&barrier);
    let (mut input, worker) = spawn_with_start(writer, move || {
        held.wait();
    })
    .unwrap();
    for sequence in 1..=BATCH_SLOTS as u64 {
        send(&mut input, &[event(sequence)]);
    }
    assert!(
        input.reserve_batch().unwrap().is_none(),
        "leave receipts unconsumed under pressure"
    );
    assert_eq!(input.progress().accepted_events, 3);
    assert_eq!(input.progress().durable_events, 0);
    let end = DraftClock {
        performance_frame: 12,
        content_frame: 12,
        loop_pass: 0,
    };
    input.finish(DraftTerminal::Finished(end)).unwrap();
    assert!(input.reserve_batch().is_err());
    barrier.wait();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.failure.is_none());
    assert!(outcome.retained.is_empty());
    assert_eq!(outcome.admitted_events, 3);
    assert_eq!(outcome.progress.durable_events, 3);
    assert_eq!(
        outcome.progress.durable_terminal,
        Some(DraftTerminal::Finished(end))
    );
    assert!(input.progress().finished);
    let mut observed = reader(&path);
    assert_eq!(observed.outcome(), DraftOutcome::Finished(end));
    assert!(observed.source_matches(&project).unwrap());
    let mut page = [None; 5];
    assert_eq!(observed.read_events(0, &mut page).unwrap(), 3);
    assert_eq!(
        page,
        [Some(event(1)), Some(event(2)), Some(event(3)), None, None]
    );
    let mut durable = 0;
    let mut terminal = 0;
    while let Some(ack) = input.poll() {
        match ack {
            DraftWriteAck::Durable { ticket, progress } => {
                durable += 1;
                assert_eq!(ticket, durable);
                assert_eq!(
                    progress.durable_events, 3,
                    "queued points share a durable prefix"
                );
            }
            DraftWriteAck::Terminal { failure, .. } => {
                assert!(failure.is_none());
                terminal += 1;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!((durable, terminal), (3, 1));
}
#[test]
fn repeated_write_read_turnovers_reuse_the_same_three_capture_buffers() {
    const ROUNDS: usize = 3;
    let files = Files::new();
    let path = files.path("long.hex-automation-draft");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
    let (mut input, worker) = spawn_writer_on_control(writer).unwrap();
    let addresses = input
        .free
        .each_ref()
        .map(|batch| std::ptr::from_ref(batch.as_deref().unwrap()));
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    for round in 0..ROUNDS {
        let first_batch = round * BATCH_SLOTS;
        // Use every loan before reading ACKs so each round exercises all slots.
        for (slot, address) in addresses.iter().enumerate() {
            let batch_index = first_batch + slot;
            let mut batch = input.reserve_batch().unwrap().unwrap();
            assert_eq!(
                std::ptr::from_ref(batch.batch.as_deref().unwrap()),
                *address
            );
            for offset in 1..=EVENTS_PER_BATCH {
                batch
                    .push(event((batch_index * EVENTS_PER_BATCH + offset) as u64))
                    .unwrap();
            }
            assert_eq!(batch.remaining(), 0);
            assert_eq!(batch.submit().unwrap(), batch_index as u64 + 1);
        }
        assert!(input.reserve_batch().unwrap().is_none());
        for expected_ticket in first_batch + 1..=first_batch + BATCH_SLOTS {
            let ack = loop {
                if let Some(ack) = input.poll() {
                    break ack;
                }
                assert!(
                    Instant::now() < deadline,
                    "draft writer did not return a loan"
                );
                crate::test_wait::pause();
            };
            let DraftWriteAck::Durable { ticket, progress } = ack else {
                panic!("expected durable batch {expected_ticket}, got {ack:?}");
            };
            assert_eq!(ticket, expected_ticket as u64);
            assert_eq!(
                progress.durable_events,
                (expected_ticket * EVENTS_PER_BATCH) as u64
            );
        }
    }
    input.finish(DraftTerminal::Interrupted).unwrap();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.failure.is_none());
    let total = ROUNDS * BATCH_SLOTS * EVENTS_PER_BATCH;
    assert_eq!(outcome.progress.durable_events, total as u64);
    let mut observed = reader(&path);
    let mut page = [None; 13];
    let mut ordinal = 0;
    while ordinal < total {
        let count = observed.read_events(ordinal as u64, &mut page).unwrap();
        assert!(count > 0);
        for (offset, record) in page[..count].iter().enumerate() {
            assert_eq!(*record, Some(event((ordinal + offset + 1) as u64)));
        }
        ordinal += count;
    }
    assert_eq!(observed.outcome(), DraftOutcome::Interrupted);
}
#[test]
fn writer_refusal_retains_all_unsynced_batches_and_never_invents_completion() {
    for explicit_join in [false, true] {
        let files = Files::new();
        let path = files.path("refused.hex-automation-draft");
        let (project, target, stamp) = fixture();
        let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let held = Arc::clone(&barrier);
        let (mut input, worker) = spawn_with_start(writer, move || {
            held.wait();
        })
        .unwrap();
        send(&mut input, &[event(1)]);
        send(&mut input, &[event(1)]); // malformed sequence: owning storage validates before any write
        send(&mut input, &[event(3)]);
        input.finish(DraftTerminal::Interrupted).unwrap();
        barrier.wait();
        let outcome = if explicit_join {
            worker.join_on_control().unwrap()
        } else {
            drop(worker);
            input.try_take_outcome().unwrap()
        };
        assert!(input.try_take_outcome().is_none());
        assert!(outcome.failure.is_some());
        assert_eq!(outcome.admitted_events, 3);
        assert_eq!(outcome.progress.durable_events, 1);
        assert_eq!(outcome.progress.durable_terminal, None);
        assert_eq!(outcome.retained.len(), 2);
        assert_eq!(outcome.retained[0].events(), &[event(1)]);
        assert_eq!(outcome.retained[1].events(), &[event(3)]);
        assert_eq!(reader(&path).outcome(), DraftOutcome::Interrupted);
        assert!(
            reader(&path)
                .matches_prefix(outcome.durable_prefix)
                .unwrap()
        );
        assert!(input.progress().failed);
    }
}
#[test]
fn a_refused_loan_keeps_its_original_source_and_cannot_retry_into_another_writer() {
    let files = Files::new();
    let (project, target, stamp) = fixture();
    let first_path = files.path("first.hex-automation-draft");
    let writer = DraftWriter::create_new(&first_path, &project, target, stamp).unwrap();
    let (mut input, worker) = spawn_writer_on_control(writer).unwrap();
    let mut batch = input.reserve_batch().unwrap().unwrap();
    batch.push(event(1)).unwrap();
    worker.request_interruption_on_control().unwrap();
    let DraftSubmitError::Refused(refused) = batch.submit().unwrap_err() else {
        panic!("owned refusal")
    };
    let second_path = files.path("second.hex-automation-draft");
    let writer = DraftWriter::create_new(&second_path, &project, target, stamp).unwrap();
    let (mut other, other_worker) = spawn_writer_on_control(writer).unwrap();
    let refused = refused.retry(&mut other).unwrap_err();
    assert_eq!(refused.path(), first_path);
    assert_eq!(refused.events(), &[event(1)]);
    assert_eq!(other.progress().accepted_events, 0);
    assert!(worker.join_on_control().unwrap().failure.is_none());
    assert!(other_worker.join_on_control().unwrap().failure.is_none());
    assert_eq!(reader(&first_path).progress().durable_events, 0);
    assert_eq!(reader(&second_path).progress().durable_events, 0);
}
#[test]
fn recovery_reuses_source_preparation_without_saved_association_and_save_as_preserves_draft() {
    use crate::service::{ProjectSource, Request, Service};
    let files = Files::new();
    let (project, target, stamp) = fixture();
    let path = files.path("recover.hex-automation-draft");
    let session = Session::from_loaded(project.clone(), 8, 0, Vec::new()).unwrap();
    let (mut input, worker) =
        start_on_control(&session, None, path.clone(), target, stamp).unwrap();
    send(&mut input, &[event(1)]);
    input.finish(DraftTerminal::Interrupted).unwrap(); // quiescence is not a fabricated native end
    assert!(worker.join_on_control().unwrap().failure.is_none());
    let original = fs::read(&path).unwrap();
    let service = Service::with_recovery(48000, 8, 0, files.path("untitled.hex-journal")).unwrap();
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let completion = || {
        let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
        loop {
            let event = service
                .events
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            assert!(event.error.is_none(), "{:?}", event.error);
            if event.request_complete {
                return event;
            }
        }
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "later journal".into(),
            },
        )))
        .unwrap();
    completion();
    service
        .submit(Request::OpenWith {
            source: ProjectSource::AutomationDraft {
                path: path.clone(),
                limits: DraftReadLimits {
                    max_source_bytes: 64 * 1024,
                },
            },
            relinks: Default::default(),
        })
        .unwrap();
    let recovered = completion();
    assert!(recovered.project_replaced);
    assert_eq!(recovered.state.project.as_ref(), &project);
    assert!(recovered.state.document_path.is_none());
    assert!(recovered.state.unsaved);
    let saved = files.path("recovered-copy.hex");
    service.submit(Request::SaveNew(saved.clone())).unwrap();
    let saved_event = completion();
    assert!(saved_event.save_complete);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(hex_storage::load(saved).unwrap(), project);
    assert_eq!(reader(&path).outcome(), DraftOutcome::Interrupted);
}
#[test]
fn discovery_is_bounded_and_never_treats_candidate_names_as_valid_files() {
    let files = Files::new();
    fs::write(files.path("unknown.txt"), b"keep").unwrap();
    fs::write(files.path("bad.hex-automation-draft"), b"not a valid draft").unwrap();
    let discovery = discover_on_control(&files.0, 32).unwrap();
    assert!(!discovery.truncated);
    assert_eq!(
        discovery.candidates,
        vec![files.path("bad.hex-automation-draft")]
    );
    assert!(
        DraftReader::open(
            &discovery.candidates[0],
            DraftReadLimits {
                max_source_bytes: 64 * 1024
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(files.path("unknown.txt")).unwrap(), b"keep");
    assert!(discover_on_control(&files.0, 1).unwrap().truncated);
    assert!(discover_on_control(&files.0, 0).is_err());
    for index in 0..7 {
        fs::write(
            files.path(&format!("{index}.hex-automation-draft")),
            b"candidate only",
        )
        .unwrap();
    }
    let mut cursor = DraftDiscoveryCursor::open_on_control(&files.0).unwrap();
    let mut observed = std::collections::BTreeSet::new();
    loop {
        let page = cursor.next_page_on_control(1).unwrap();
        assert!(page.candidates.len() <= 1);
        observed.extend(page.candidates);
        if !page.truncated {
            break;
        }
    }
    assert_eq!(
        observed.len(),
        8,
        "paging does not discard the prefetched entry or impose a total-file ceiling"
    );
}

#[test]
fn failed_control_gate_keeps_admitted_batches_available_without_a_false_terminal() {
    let files = Files::new();
    let path = files.path("control-failure.hex-automation-draft");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let held = Arc::clone(&barrier);
    let (mut input, worker) = spawn_with_start(writer, move || {
        held.wait();
    })
    .unwrap();
    send(&mut input, &[event(1)]);
    send(&mut input, &[event(2)]);
    let shared = Arc::clone(&input.shared);
    assert!(
        std::thread::spawn(move || {
            let _guard = shared.state.lock().unwrap();
            panic!("controlled gate failure");
        })
        .join()
        .is_err()
    );
    assert!(input.progress().failed);
    barrier.wait();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.failure.is_some());
    assert_eq!(outcome.progress.durable_events, 0);
    assert_eq!(outcome.progress.durable_terminal, None);
    assert_eq!(outcome.retained.len(), 2);
    assert_eq!(outcome.retained[0].events(), &[event(1)]);
    assert_eq!(outcome.retained[1].events(), &[event(2)]);
    assert_eq!(reader(&path).outcome(), DraftOutcome::Interrupted);
}

#[test]
fn unexpected_worker_failure_is_visible_after_join_and_leaves_the_source_file() {
    let files = Files::new();
    let path = files.path("worker-failure.hex-automation-draft");
    let (project, target, stamp) = fixture();
    let writer = DraftWriter::create_new(&path, &project, target, stamp).unwrap();
    let (input, worker) =
        spawn_with_start(writer, || panic!("controlled startup failure")).unwrap();
    assert!(worker.join_on_control().is_err());
    assert!(input.progress().failed);
    assert!(input.progress().finished);
    assert_eq!(input.progress().terminal_durable, None);
    assert_eq!(reader(&path).outcome(), DraftOutcome::Interrupted);
}

#[test]
fn native_deliveries_seal_only_the_exact_target_values_and_restoration() {
    use hex_engine::{
        NativeParameterApplication, NativeTransientOperation, NativeTransientValue,
        default_native_device_state, native_parameter_input_target,
    };
    use hex_lattice_contract::{DeviceTypeId, HostGain, ParameterKind, ParameterValue};
    use hex_project::DeviceAutomationTarget;
    use hex_storage::automation_draft::{CaptureClock, CompletedAutomationTake};

    let files = Files::new();
    let mut session = Session::new(48_000, 8, 4096).unwrap();
    let state = default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let view = hex_engine::native_device_view(&state).unwrap();
    let mute = view
        .parameters
        .iter()
        .find(|p| p.descriptor.label == "mute")
        .unwrap()
        .descriptor
        .id;
    let gain = view
        .parameters
        .iter()
        .find(|p| p.descriptor.label == "gain")
        .unwrap()
        .descriptor;
    let ParameterKind::Float { max, .. } = gain.kind else {
        panic!("utility gain domain");
    };
    let Created::Device(device) = session
        .command(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("main effect");
    };
    let (_, _, stamp) = fixture();
    let clock = CaptureClock {
        sample_rate: 48_000,
        loop_region: None,
    };
    for (index, (target, value, normalized)) in [
        (
            DeviceAutomationTarget::Parameter(mute),
            NativeTransientValue::Parameter {
                id: mute,
                value: ParameterValue::Bool(true),
            },
            1.0,
        ),
        (
            DeviceAutomationTarget::Parameter(gain.id),
            NativeTransientValue::Parameter {
                id: gain.id,
                value: ParameterValue::Float(max * 0.5),
            },
            0.5,
        ),
        (
            DeviceAutomationTarget::HostOutputGain,
            NativeTransientValue::HostOutputGain(HostGain::from_normalized(0.25).unwrap()),
            0.25,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let path = files.path(&format!("native-{index}.hex-automation-draft"));
        let typed = native_parameter_input_target(session.project(), device, target).unwrap();
        let (mut input, worker) =
            DeviceDraftInput::start_on_control(&session, None, path.clone(), typed, stamp, clock)
                .unwrap();
        let application = NativeParameterApplication {
            identity: typed.identity(),
            operation: NativeTransientOperation::Set(value),
            arrangement_frame: 8,
            loop_pass: 0,
            performance_frame: 16,
            remaining_latency_frames: 4,
        };
        let stale = DraftProvenance {
            audio_revision: stamp.audio_revision + 1,
            ..stamp
        };
        assert!(
            input
                .append_delivered(typed, stale, &[(1, application)])
                .is_err()
        );
        assert!(
            input
                .append_delivered(typed, stamp, &[(1, application), (1, application)])
                .is_err()
        );
        let wrong_target = NativeParameterApplication {
            operation: NativeTransientOperation::Set(NativeTransientValue::HostInputGain(
                HostGain::ZERO,
            )),
            ..application
        };
        assert!(
            input
                .append_delivered(typed, stamp, &[(1, wrong_target)])
                .is_err()
        );
        assert_eq!(input.progress().accepted_events, 0);
        assert!(input.finish_delivered(typed, stamp, application).is_err());
        assert_eq!(
            input
                .append_delivered(typed, stamp, &[(2, application)])
                .unwrap(),
            Some(3)
        );
        let restoration = NativeParameterApplication {
            operation: NativeTransientOperation::Clear(target),
            arrangement_frame: 12,
            performance_frame: 20,
            ..application
        };
        input.finish_delivered(typed, stamp, restoration).unwrap();
        let outcome = worker.join_on_control().unwrap();
        assert_eq!(outcome.progress.durable_events, 1);
        assert!(outcome.failure.is_none());
        let mut take = CompletedAutomationTake::open_on_control(
            &path,
            DraftReadLimits {
                max_source_bytes: 64 * 1024,
            },
        )
        .unwrap();
        assert_eq!(take.target(), DraftTarget::Device { device, target });
        assert_eq!(
            take.end_clock(),
            DraftClock {
                content_frame: 12,
                performance_frame: 20,
                loop_pass: 0
            }
        );
        let mut file = reader(&path);
        let mut records = [None; 2];
        assert_eq!(file.read_events(0, &mut records).unwrap(), 1);
        assert_eq!(
            records[0],
            Some(AppliedEvent {
                sequence: 2,
                performance_frame: 16,
                content_frame: 8,
                loop_pass: 0,
                value: AutomationValue::new(normalized).unwrap(),
            })
        );
        if index == 2 {
            let prepare = super::super::automation_take::prepare_device_take_adoption_on_control;
            assert!(prepare(&session, None, &mut take, stale).is_err());
            let before = session.project().clone();
            let command = prepare(&session, None, &mut take, stamp).unwrap();
            session.command(command).unwrap();
            let lane = session
                .project()
                .device(device)
                .unwrap()
                .automation_target(target)
                .unwrap();
            let beat = |frame| session.project().tempo_map().frame_to_beat(frame).unwrap();
            // Continuous gain adopts an ordinary envelope. Outside the
            // half-open take the original 0 dB trim must still be audible.
            let base = Some(AutomationValue::new(HostGain::ZERO.normalized()).unwrap());
            let delivered = Some(AutomationValue::new(normalized).unwrap());
            assert_eq!(lane.value_at(beat(7)), base);
            assert_eq!(lane.value_at(beat(8)), delivered);
            assert_eq!(lane.value_at(beat(11)), delivered);
            assert_eq!(lane.value_at(beat(12)), base);
            assert!(prepare(&session, None, &mut take, stamp).is_err());
            let recorded = session.project().clone();
            assert!(session.undo());
            assert_eq!(session.project(), &before);
            assert!(session.redo());
            assert_eq!(session.project(), &recorded);
            assert!(path.exists(), "the sealed source remains available");
        }
    }
}

fn grouped_source() -> (Session, Vst3GroupTarget, DraftProvenance) {
    let mut session = Session::new(48_000, 16, 4096).unwrap();
    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([9; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [6; 32],
                info_sha256: [7; 32],
            },
        },
        component: Some(&[42]),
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
        panic!("expected a vst3 device");
    };
    (
        session,
        Vst3GroupTarget::new(device, [9; 16], &[0, 11]).unwrap(),
        fixture().2,
    )
}

fn group_rows() -> [GroupDraftEvent; 4] {
    let row = |ordinal: u64, parameter, sdk_gesture, application| GroupDraftEvent {
        ordinal,
        parameter,
        sdk_sequence: ordinal + 40,
        sdk_gesture,
        clock: DraftClock {
            performance_frame: ordinal,
            content_frame: ordinal + 10,
            loop_pass: 0,
        },
        application,
    };
    [
        row(1, 0, 23, GroupApplication::Value(-0.0)),
        row(2, 11, 24, GroupApplication::Value(1.0 / 3.0)),
        row(3, 0, 23, GroupApplication::Restored),
        row(4, 11, 24, GroupApplication::Restored),
    ]
}

fn send_group(input: &mut DraftInput, rows: &[GroupDraftEvent]) {
    let mut batch = input.reserve_batch().unwrap().unwrap();
    assert!(batch.push(event(1)).is_err());
    for row in rows {
        batch.push_group(*row).unwrap();
    }
    batch.submit().unwrap();
}

#[test]
fn grouped_worker_acknowledges_both_members_before_a_single_terminal() {
    let files = Files::new();
    let path = files.path("grouped-source");
    let (session, target, stamp) = grouped_source();
    let clock = hex_storage::automation_draft::CaptureClock {
        sample_rate: 48_000,
        loop_region: None,
    };
    let (mut input, worker) =
        start_group_on_control(&session, None, path.clone(), target, stamp, clock).unwrap();
    let rows = group_rows();
    send_group(&mut input, &rows[..2]);
    send_group(&mut input, &rows[2..]);
    let terminal = DraftTerminal::Finished(rows[3].clock);
    input.finish(terminal).unwrap();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.grouped);
    assert!(outcome.failure.is_none(), "{:?}", outcome.failure);
    assert_eq!(outcome.progress.durable_events, 4);
    assert_eq!(outcome.progress.durable_terminal, Some(terminal));
    let mut file = reader(&path).into_completed_group().unwrap();
    assert_eq!(file.target(), target);
    let mut found = [None; 4];
    assert_eq!(file.read_events(0, &mut found).unwrap(), 4);
    assert_eq!(found, rows.map(Some));
}

#[cfg(feature = "recording-fault-test-support")]
#[test]
fn grouped_writer_failure_keeps_exact_acknowledged_and_retained_rows() {
    let files = Files::new();
    let path = files.path("grouped-failed");
    let (session, target, stamp) = grouped_source();
    let clock = hex_storage::automation_draft::CaptureClock {
        sample_rate: 48_000,
        loop_region: None,
    };
    let (mut input, worker) =
        start_group_on_control(&session, None, path.clone(), target, stamp, clock).unwrap();
    let rows = group_rows();
    send_group(&mut input, &rows[..2]);
    let deadline = Instant::now() + crate::test_wait::HANG_BOUND;
    loop {
        if let Some(ack) = input.poll() {
            assert!(matches!(ack, DraftWriteAck::Durable { .. }), "{ack:?}");
            break;
        }
        assert!(Instant::now() < deadline);
        crate::test_wait::pause();
    }
    let bytes = fs::read(&path).unwrap();
    input.inject_next_append_failure().unwrap();
    send_group(&mut input, &rows[2..]);
    let end = DraftTerminal::Finished(rows[3].clock);
    input.finish(end).unwrap();
    let outcome = worker.join_on_control().unwrap();
    assert!(outcome.failure.is_some());
    assert_eq!(outcome.admitted_events, 4);
    assert_eq!(outcome.progress.durable_events, 2);
    assert_eq!(outcome.progress.durable_terminal, None);
    assert_eq!(outcome.retained[0].group_events().unwrap(), &rows[2..]);

    let limits = DraftReadLimits {
        max_source_bytes: 65_536,
    };
    let interrupted_path = files.path("grouped-interrupted");
    copy_failed_on_control(&outcome, &interrupted_path, limits, 4).unwrap();
    let mut copy = reader(&interrupted_path);
    assert_eq!(copy.outcome(), DraftOutcome::Interrupted);
    let mut found = [None; 4];
    assert_eq!(copy.read_group_events(0, &mut found).unwrap(), 4);
    assert_eq!(found, rows.map(Some));
    assert!(copy.into_completed_group().is_err());

    let complete_path = files.path("grouped-complete");
    let receipt = copy_group_outcome_with_tail_on_control(
        &outcome,
        &complete_path,
        limits,
        4,
        0,
        |original, previous| {
            assert_eq!(original.provenance(), stamp);
            assert_eq!(previous, Some(rows[3]));
            Ok((Vec::new(), end))
        },
    )
    .unwrap();
    let mut completed = receipt
        .open_completed_group_on_control(&complete_path, limits, 4)
        .unwrap();
    assert_eq!(completed.read_events(0, &mut found).unwrap(), 4);
    assert_eq!(found, rows.map(Some));
    assert_eq!(fs::read(path).unwrap(), bytes);
}
