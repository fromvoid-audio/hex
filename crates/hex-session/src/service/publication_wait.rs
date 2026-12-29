//! Bounded worker-side ordering behind an already-admitted graph publication.
//! The worker polls the control owner without involving the callback. A parked
//! request keeps its FIFO place, and later requests stay in the existing bounded
//! channel. No graph or audio resource is held here.
use super::{QueuedRequest, ResidentPublicationReadiness, ResidentRuntimeLoop};
use std::time::{Duration, Instant};

pub(super) const DEADLINE: Duration = Duration::from_millis(500);
pub(super) const POLL: Duration = Duration::from_millis(2);

/// The switch and its early display have already committed. A held device preview can
/// rebase only after the exact canonical publication releases the output slot.
/// The session worker polls the audio control owner; the callback never waits.
pub(super) fn wait_for_switch_rebase(
    audio: &mut dyn super::WorkerAudioSink,
    expected: super::ResidentGraphSubmission,
    wake: &super::WakeSignal,
    cancelled: impl Fn() -> bool,
) -> Result<(), super::SessionError> {
    wait_for_switch_rebase_with_cadence(audio, expected, wake, DEADLINE, POLL, cancelled)
}

fn wait_for_switch_rebase_with_cadence(
    audio: &mut dyn super::WorkerAudioSink,
    expected: super::ResidentGraphSubmission,
    wake: &super::WakeSignal,
    deadline: Duration,
    poll_interval: Duration,
    cancelled: impl Fn() -> bool,
) -> Result<(), super::SessionError> {
    let deadline = Instant::now() + deadline;
    loop {
        let seq = wake.snapshot();
        if cancelled() {
            return Err(super::SessionError::Invalid(
                "paired preview cancelled · source changed",
            ));
        }
        let readiness = audio.resident_publication_readiness();
        if expected.matches_applied(readiness) {
            return Ok(());
        }
        match readiness {
            ResidentPublicationReadiness::Pending { submission, .. }
            | ResidentPublicationReadiness::Applied { submission, .. }
                if expected.matches_runtime_loop(submission) => {}
            ResidentPublicationReadiness::Refused { submission, .. }
                if expected.matches_runtime_loop(submission) =>
            {
                return Err(super::SessionError::Invalid(
                    "paired preview cancelled · track switch publication refused",
                ));
            }
            _ => {
                return Err(super::SessionError::Invalid(
                    "paired preview cancelled · audio output changed",
                ));
            }
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(super::SessionError::Invalid(
                "paired preview cancelled · audio publication timed out",
            ));
        };
        if remaining.is_zero() {
            return Err(super::SessionError::Invalid(
                "paired preview cancelled · audio publication timed out",
            ));
        }
        audio.poll();
        wake.wait_since(seq, remaining.min(poll_interval));
    }
}

pub(super) enum Step {
    Ready(QueuedRequest),
    Waiting(Wait),
}

pub(super) struct Wait {
    request: QueuedRequest,
    output: u64,
    submission: Option<ResidentRuntimeLoop>,
    started: Instant,
}
impl Wait {
    pub(super) fn begin(
        mut request: QueuedRequest,
        readiness: ResidentPublicationReadiness,
        observation_busy: bool,
    ) -> Step {
        let (output, submission, busy) = match readiness {
            ResidentPublicationReadiness::NoOutput => return Step::Ready(request),
            ResidentPublicationReadiness::Idle {
                output_identity,
                publication_in_flight,
                ..
            } => (output_identity, None, publication_in_flight),
            ResidentPublicationReadiness::Pending { submission, .. } => {
                (submission.output_identity, Some(submission), true)
            }
            ResidentPublicationReadiness::Applied {
                submission,
                publication_in_flight,
            }
            | ResidentPublicationReadiness::Refused {
                submission,
                publication_in_flight,
                ..
            } => (submission.output_identity, None, publication_in_flight),
        };
        let waited = request.publication_waited && dispatches_after_failed_wait(&request);
        if waited || !(busy || observation_busy) {
            return Step::Ready(request);
        }
        request.publication_waited = true;
        Step::Waiting(Self {
            request,
            output,
            submission,
            started: Instant::now(),
        })
    }

    pub(super) fn request(&self) -> &super::Request {
        &self.request.request
    }

    pub(super) fn poll(
        mut self,
        readiness: ResidentPublicationReadiness,
        document_intent: u64,
        observation_busy: bool,
    ) -> Step {
        let failure = if self.request.document_intent != document_intent {
            Some("edit cancelled · project changed")
        } else if self.started.elapsed() >= DEADLINE {
            Some("edit cancelled · audio publication timed out")
        } else {
            match readiness {
                ResidentPublicationReadiness::NoOutput => {
                    Some("edit cancelled · audio output changed")
                }
                ResidentPublicationReadiness::Idle {
                    output_identity,
                    publication_in_flight,
                    ..
                } if output_identity == self.output && self.submission.is_none() => {
                    if publication_in_flight || observation_busy {
                        return Step::Waiting(self);
                    }
                    None
                }
                ResidentPublicationReadiness::Pending { submission, .. }
                    if submission.output_identity == self.output
                        && self.submission.is_none_or(|tag| tag == submission) =>
                {
                    return Step::Waiting(self);
                }
                ResidentPublicationReadiness::Applied {
                    submission,
                    publication_in_flight,
                } if submission.output_identity == self.output
                    && self.submission.is_none_or(|tag| tag == submission) =>
                {
                    if publication_in_flight || observation_busy {
                        return Step::Waiting(self);
                    }
                    None
                }
                ResidentPublicationReadiness::Refused {
                    submission,
                    publication_in_flight,
                    ..
                } if submission.output_identity == self.output
                    && (self.submission.is_none()
                        // The structural edit will fence the exact installed source
                        // and confirm recovery before committing the project.
                        || (self.submission == Some(submission)
                            && matches!(&self.request.request,
                                super::Request::EditArrangementSection { command, .. }
                                    if command.requires_section_publication()))) =>
                {
                    if publication_in_flight || observation_busy {
                        return Step::Waiting(self);
                    }
                    None
                }
                ResidentPublicationReadiness::Refused { submission, .. }
                    if self.submission == Some(submission) =>
                {
                    Some("edit cancelled · previous audio publication was refused")
                }
                _ => Some("edit cancelled · audio output changed"),
            }
        };
        self.request.publication_wait_failure =
            failure.filter(|_| !dispatches_after_failed_wait(&self.request));
        Step::Ready(self.request)
    }
}

/// Recorded automation cannot be played again, so it still runs when its wait
/// fails. Its handler checks the source, and for a take answers the editor and
/// names the file that holds it.
fn dispatches_after_failed_wait(request: &QueuedRequest) -> bool {
    matches!(
        request.request,
        super::Request::CommitAutomationPass { .. } | super::Request::DeviceAutomationTake { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Request;
    use std::sync::atomic::AtomicU64;

    fn tag() -> ResidentRuntimeLoop {
        ResidentRuntimeLoop {
            output_identity: 3,
            audio_revision: 4,
            source_context: None,
            source_origin: crate::service::ResidentSourceOrigin::Unknown,
            section_loop: None,
        }
    }
    fn pending() -> ResidentPublicationReadiness {
        ResidentPublicationReadiness::Pending {
            submission: tag(),
            applied_revision: 2,
            publication_in_flight: true,
        }
    }
    #[test]
    fn structural_delete_waits_for_cancelled_seek_before_recovering() {
        let request = Request::EditArrangementSection {
            project_generation: 1,
            revision: 3,
            command: hex_project::Command::from(
                hex_project::SectionCommand::DeleteArrangementTime {
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(4).unwrap(),
                },
            ),
        };
        assert!(crate::service::worker::defers_behind_resident_publication(
            &request
        ));
        let queued = QueuedRequest::continuation(request, &AtomicU64::new(9));
        let Step::Waiting(wait) = Wait::begin(queued, pending(), false) else {
            panic!("busy")
        };
        let refused = |publication_in_flight| ResidentPublicationReadiness::Refused {
            submission: tag(),
            applied_revision: 2,
            publication_in_flight,
        };
        let Step::Waiting(wait) = wait.poll(refused(true), 9, false) else {
            panic!("still busy")
        };
        let Step::Ready(request) = wait.poll(refused(false), 9, false) else {
            panic!("terminal")
        };
        assert_eq!(request.publication_wait_failure, None);
    }
    fn wait() -> Wait {
        let request = QueuedRequest::continuation(Request::Undo, &AtomicU64::new(9));
        match Wait::begin(request, pending(), false) {
            Step::Waiting(wait) => wait,
            Step::Ready(_) => panic!("pending publication must park"),
        }
    }
    #[test]
    fn waits_for_the_exact_application_and_reservation_release() {
        let wait = match wait().poll(pending(), 9, false) {
            Step::Waiting(wait) => wait,
            Step::Ready(_) => panic!("still pending"),
        };
        let wait = match wait.poll(
            ResidentPublicationReadiness::Applied {
                submission: tag(),
                publication_in_flight: true,
            },
            9,
            false,
        ) {
            Step::Waiting(wait) => wait,
            Step::Ready(_) => panic!("reservation still held"),
        };
        let request = match wait.poll(
            ResidentPublicationReadiness::Applied {
                submission: tag(),
                publication_in_flight: false,
            },
            9,
            false,
        ) {
            Step::Ready(request) => request,
            Step::Waiting(_) => panic!("ready"),
        };
        assert!(request.publication_wait_failure.is_none());
    }
    #[test]
    fn refuses_on_rejection_output_replacement_document_change_and_timeout() {
        let refused = ResidentPublicationReadiness::Refused {
            submission: tag(),
            applied_revision: 2,
            publication_in_flight: false,
        };
        let cases = [
            (wait(), refused, 9),
            (wait(), ResidentPublicationReadiness::NoOutput, 9),
            (wait(), pending(), 10),
        ];
        for (wait, readiness, intent) in cases {
            let request = match wait.poll(readiness, intent, false) {
                Step::Ready(request) => request,
                Step::Waiting(_) => panic!("must refuse"),
            };
            assert!(request.publication_wait_failure.is_some());
        }
        let mut expired = wait();
        expired.started = Instant::now() - DEADLINE;
        let request = match expired.poll(pending(), 9, false) {
            Step::Ready(request) => request,
            Step::Waiting(_) => panic!("deadline"),
        };
        assert!(
            request
                .publication_wait_failure
                .unwrap()
                .contains("timed out")
        );
    }

    #[test]
    fn retained_observations_cannot_extend_the_wait_or_mask_a_replaced_output() {
        use crate::device_gesture::{GestureKey, GestureRequest};
        let applied = ResidentPublicationReadiness::Applied {
            submission: tag(),
            publication_in_flight: false,
        };
        let park = || {
            let request = Request::device_gesture(GestureRequest::Cancel {
                key: GestureKey {
                    generation: 0,
                    token: 1,
                },
            });
            let queued = QueuedRequest::continuation(request, &AtomicU64::new(9));
            let Step::Waiting(wait) = Wait::begin(queued, applied, true) else {
                panic!("editor still holds the previous views");
            };
            wait
        };
        let mut expired = park();
        expired.started = Instant::now() - DEADLINE;
        for result in [
            expired.poll(applied, 9, true),
            park().poll(ResidentPublicationReadiness::NoOutput, 9, true),
            park().poll(applied, 10, true),
        ] {
            let Step::Ready(request) = result else {
                panic!("wait must end")
            };
            assert!(request.publication_wait_failure.is_some());
        }
    }

    #[test]
    fn recorded_automation_waits_and_still_runs_when_the_wait_fails() {
        use crate::service::DeviceAutomationTakeAction as Action;
        let (_files, _session, scope, _) =
            crate::service::native_automation_recording::tests::fixture();
        let take = |action| Request::DeviceAutomationTake {
            request_id: 1,
            scope,
            action,
        };
        for records in [Action::PollDeferred, Action::Interrupt] {
            assert!(!crate::service::worker::defers_behind_resident_publication(
                &take(records)
            ));
        }
        let pass = Request::CommitAutomationPass {
            project_generation: 0,
            revision: 0,
            pass: crate::automation_pass::AutomationPassCommit {
                automation_commands: Vec::new(),
                mode_downgrade: None,
            },
        };
        for commits in [take(Action::Poll), take(Action::CommitDeferred), pass] {
            assert!(crate::service::worker::defers_behind_resident_publication(
                &commits
            ));
            let queued = QueuedRequest::continuation(commits, &AtomicU64::new(9));
            let Step::Waiting(mut wait) = Wait::begin(queued, pending(), false) else {
                panic!("busy")
            };
            wait.started = Instant::now() - DEADLINE;
            let Step::Ready(request) = wait.poll(pending(), 9, false) else {
                panic!("deadline")
            };
            assert_eq!(request.publication_wait_failure, None);
            // It waits once, so a stalled callback cannot hold up later requests.
            assert!(matches!(
                Wait::begin(request, pending(), false),
                Step::Ready(_)
            ));
        }
    }

    struct NotifiedPublicationSink {
        submission: ResidentRuntimeLoop,
        applied: std::sync::Arc<std::sync::atomic::AtomicBool>,
        polled: Option<std::sync::mpsc::SyncSender<()>>,
    }
    impl super::super::WorkerAudioSink for NotifiedPublicationSink {
        fn initialize(&mut self, _: &std::sync::atomic::AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(
            &mut self,
            _: std::sync::Arc<super::super::CanonicalAudioSourceSnapshot>,
        ) {
        }
        fn poll(&mut self) {
            if let Some(polled) = self.polled.take() {
                let _ = polled.send(());
            }
        }
        fn close(&mut self) {}
        fn resident_publication_readiness(&mut self) -> ResidentPublicationReadiness {
            if self.applied.load(std::sync::atomic::Ordering::Acquire) {
                ResidentPublicationReadiness::Applied {
                    submission: self.submission,
                    publication_in_flight: false,
                }
            } else {
                ResidentPublicationReadiness::Pending {
                    submission: self.submission,
                    applied_revision: 2,
                    publication_in_flight: true,
                }
            }
        }
    }

    #[test]
    fn wait_for_switch_rebase_wakes_immediately_on_cancellation_and_readiness() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let context = hex_engine::AudioSourceContext {
            project_generation: 2,
            editor_revision: 7,
        };
        let submission = ResidentRuntimeLoop {
            source_context: Some(context),
            ..tag()
        };
        let expected = super::super::ResidentGraphSubmission {
            output_identity: submission.output_identity,
            audio_revision: submission.audio_revision,
            context,
        };

        // Cancellation + wake.notify() exits immediately instead of sleeping out a 2s poll cap.
        let cancelled = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(super::super::WakeSignal::default());
        let (polled_tx, polled_rx) = std::sync::mpsc::sync_channel(1);
        let mut sink = NotifiedPublicationSink {
            submission,
            applied: Arc::new(AtomicBool::new(false)),
            polled: Some(polled_tx),
        };
        let notifier = {
            let cancelled = Arc::clone(&cancelled);
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                polled_rx.recv().unwrap();
                cancelled.store(true, Ordering::Release);
                wake.notify();
            })
        };
        let started = Instant::now();
        let error = wait_for_switch_rebase_with_cadence(
            &mut sink,
            expected,
            &wake,
            Duration::from_secs(3),
            Duration::from_secs(2),
            || cancelled.load(Ordering::Acquire),
        )
        .expect_err("cancellation must abort wait");
        let elapsed = started.elapsed();
        notifier.join().unwrap();
        assert!(error.to_string().contains("source changed"), "{error}");
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate wake on cancellation, took {elapsed:?}"
        );

        // Readiness + wake.notify() completes immediately instead of sleeping out a 2s poll cap.
        let applied = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(super::super::WakeSignal::default());
        let (polled_tx, polled_rx) = std::sync::mpsc::sync_channel(1);
        let mut sink = NotifiedPublicationSink {
            submission,
            applied: Arc::clone(&applied),
            polled: Some(polled_tx),
        };
        let notifier = {
            let applied = Arc::clone(&applied);
            let wake = Arc::clone(&wake);
            std::thread::spawn(move || {
                polled_rx.recv().unwrap();
                applied.store(true, Ordering::Release);
                wake.notify();
            })
        };
        let started = Instant::now();
        wait_for_switch_rebase_with_cadence(
            &mut sink,
            expected,
            &wake,
            Duration::from_secs(3),
            Duration::from_secs(2),
            || false,
        )
        .expect("applied publication must complete");
        let elapsed = started.elapsed();
        notifier.join().unwrap();
        assert!(
            elapsed < Duration::from_millis(100),
            "expected immediate wake on readiness, took {elapsed:?}"
        );
    }
}
