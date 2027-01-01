//! Existing 32-slot FIFO, with a scalar accepted-source-intent stamp. This
//! permits ordered native preparation to poll cancellation without consuming a
//! later request, adding a queue or emitting an out-of-order ordinary terminal.
//! Fresh catalog requests also retain their configured data directory at accepted
//! submission; later configuration never changes an already queued construction.
use super::*;
use std::{sync::atomic::AtomicU64, time::Instant};

pub(super) struct QueuedRequest {
    /// Submitted requests snapshot the preference, including an explicit clear.
    /// Worker continuations keep the admitted editor configuration.
    pub track_template: Option<Option<Arc<hex_project::TrackTemplate>>>,
    /// Frozen application configuration for fresh catalog creation only.
    pub native_device_defaults: Option<Arc<PathBuf>>,
    pub request: Request,
    pub recording_barrier: Option<super::recording_barrier::Completion>,
    pub(super) suppress_request_complete: bool,
    pub(super) publication_wait_failure: Option<&'static str>,
    pub(super) publication_waited: bool,
    pub document_intent: u64,
    pub(super) open_token: Option<u64>,
    pub save_correlation: Option<super::SaveCorrelation>,
    pub diagnostic: Option<super::diagnostics::DiagnosticRequest>,
    pub diagnostic_origin: super::diagnostics::DiagnosticOrigin,
    /// Held until the worker admits a submitted mute or solo.
    pub(super) _waiting_switch: Option<super::postponed_save::WaitingSwitch>,
}
impl QueuedRequest {
    pub(super) fn continuation(request: Request, intent: &AtomicU64) -> Self {
        Self {
            track_template: None,
            native_device_defaults: None,
            request,
            recording_barrier: None,
            suppress_request_complete: false,
            publication_wait_failure: None,
            publication_waited: false,
            document_intent: intent.load(Ordering::Acquire),
            open_token: None,
            save_correlation: None,
            diagnostic: None,
            diagnostic_origin: super::diagnostics::DiagnosticOrigin::Continuation,
            _waiting_switch: None,
        }
    }
}

/// Read-only cancellation of control-side preparation. This is neither a
/// canonical generation nor publication authority. Admission can win before a
/// later source intent; callers must recheck at their actual admission hook.
#[derive(Clone)]
pub struct RequestCancellation {
    shutdown: Arc<AtomicBool>,
    document_intent: Arc<AtomicU64>,
    expected_intent: u64,
    restart_capture: bool,
    publication_waited: bool,
    bounce: Option<hex_export::ExportControl>,
    audio_batch: Option<Arc<AudioBatchControl>>,
    preparation_deadline: Option<Instant>,
    preemption: Option<super::postponed_save::Preemption>,
}
impl RequestCancellation {
    pub(super) fn new(
        shutdown: Arc<AtomicBool>,
        document_intent: Arc<AtomicU64>,
        expected_intent: u64,
    ) -> Self {
        Self {
            shutdown,
            document_intent,
            expected_intent,
            restart_capture: false,
            publication_waited: false,
            bounce: None,
            audio_batch: None,
            preparation_deadline: None,
            preemption: None,
        }
    }
    pub(super) fn with_preemption(
        mut self,
        preemption: Option<super::postponed_save::Preemption>,
    ) -> Self {
        self.preemption = preemption;
        self
    }
    /// Whether a waiting mute or solo stops this save attempt. The save starts
    /// again afterwards, so stop promptly and keep nothing from the attempt.
    pub fn is_postponed(&self) -> bool {
        self.preemption
            .as_ref()
            .is_some_and(super::postponed_save::Preemption::requested)
    }
    /// Call before a save creates or replaces any file. After it succeeds,
    /// a mute or solo waits for the save to finish.
    pub(super) fn start_writing(&self) -> Result<(), String> {
        self.preemption
            .as_ref()
            .map_or(Ok(()), super::postponed_save::Preemption::start_writing)
    }
    pub(super) fn with_audio_batch(mut self, batch: &Arc<AudioBatchControl>) -> Self {
        self.audio_batch = Some(Arc::clone(batch));
        self
    }
    pub(super) fn with_bounce(mut self, control: &hex_export::ExportControl) -> Self {
        self.bounce = Some(control.clone());
        self
    }
    pub(super) fn after_publication_wait(mut self, waited: bool) -> Self {
        self.publication_waited = waited;
        self
    }
    /// Whether this request must recheck document intent at graph admission.
    pub fn requires_publication_admission_check(&self) -> bool {
        self.publication_waited
    }
    /// Shutdown alone interrupts FIFO document replacement.
    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }
    /// Limit control-side preparation using the owning attempt's deadline.
    /// A scoped copy retains the request's shutdown and document intent.
    pub fn with_preparation_deadline(mut self, deadline: Instant) -> Self {
        self.preparation_deadline = Some(
            self.preparation_deadline
                .map_or(deadline, |earlier| earlier.min(deadline)),
        );
        self
    }
    /// Whether the scoped preparation budget has elapsed.
    pub fn preparation_expired(&self) -> bool {
        self.preparation_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
    /// RestartAudio itself advances document intent immediately after enqueue.
    /// Its capture can run on either side of that store. A later replacement
    /// still cancels the capture before the old output is relinquished.
    pub fn for_audio_restart(mut self) -> Self {
        self.restart_capture = true;
        self
    }
    pub fn is_cancelled(&self) -> bool {
        let intent = self.document_intent.load(Ordering::Acquire);
        self.is_shutting_down()
            || (intent != self.expected_intent
                && !(self.restart_capture && self.expected_intent.checked_add(1) == Some(intent)))
            || self
                .bounce
                .as_ref()
                .is_some_and(hex_export::ExportControl::is_cancelled)
            || self
                .audio_batch
                .as_ref()
                .is_some_and(|batch| batch.progress().cancellation_requested)
            || self.preparation_expired()
            || self.is_postponed()
    }
}

/// Sole UI producer, like Service (which is not Sync). Only a successfully
/// queued New/Open/audio restart advances cancellation intent. Full/closed sends return the
/// original request without cancelling any admitted operation. No extra queue.
pub(super) struct Sender {
    pub(super) track_template: Option<Arc<hex_project::TrackTemplate>>,
    device_defaults_directory: Option<Arc<PathBuf>>,
    channel: SyncSender<QueuedRequest>,
    document_intent: Arc<AtomicU64>,
    open_progress: Arc<super::open_progress::ProjectOpenTracker>,
    worker_wake_signal: Arc<WakeSignal>,
    waiting_switches: super::postponed_save::WaitingSwitches,
    pending_bounces: std::cell::RefCell<Vec<hex_export::ExportControl>>,
    single_producer: std::marker::PhantomData<std::cell::Cell<()>>,
}
impl Sender {
    pub(super) fn new(channel: SyncSender<QueuedRequest>, document_intent: Arc<AtomicU64>) -> Self {
        Self {
            track_template: None,
            device_defaults_directory: None,
            channel,
            document_intent,
            open_progress: Arc::new(super::open_progress::ProjectOpenTracker::new(
                super::client::WakeHook::default(),
            )),
            worker_wake_signal: Arc::new(WakeSignal::default()),
            waiting_switches: Default::default(),
            pending_bounces: std::cell::RefCell::new(Vec::new()),
            single_producer: std::marker::PhantomData,
        }
    }
    pub(super) fn with_open_progress(
        mut self,
        open_progress: Arc<super::open_progress::ProjectOpenTracker>,
    ) -> Self {
        self.open_progress = open_progress;
        self
    }
    pub(super) fn cancel_pending_bounces(&self) {
        if let Ok(mut bounces) = self.pending_bounces.try_borrow_mut() {
            for control in bounces.drain(..) {
                control.cancel();
            }
        }
    }
    pub(super) fn with_waiting_switches(
        mut self,
        waiting: super::postponed_save::WaitingSwitches,
    ) -> Self {
        self.waiting_switches = waiting;
        self
    }
    pub(super) fn with_wake_signal(mut self, worker_wake_signal: Arc<WakeSignal>) -> Self {
        self.worker_wake_signal = worker_wake_signal;
        self
    }
    pub(super) fn set_device_defaults_directory(&mut self, root: PathBuf) {
        self.device_defaults_directory = Some(Arc::new(root));
    }
    #[cfg(test)]
    pub(super) fn submit(&self, request: Request) -> Result<(), SubmitError> {
        self.submit_traced(request, None)
    }
    pub(super) fn submit_traced(
        &self,
        request: Request,
        diagnostic: Option<super::diagnostics::DiagnosticRequest>,
    ) -> Result<(), SubmitError> {
        self.submit_traced_save(request, diagnostic, None)
    }

    pub(super) fn submit_traced_save(
        &self,
        request: Request,
        diagnostic: Option<super::diagnostics::DiagnosticRequest>,
        save_correlation: Option<super::SaveCorrelation>,
    ) -> Result<(), SubmitError> {
        let replaces_document = matches!(
            request,
            Request::NewWithAudioMode { .. }
                | Request::Open(_)
                | Request::OpenWith { .. }
                | Request::OpenWithAudioMode { .. }
                | Request::RestartAudio { .. }
        );
        let intent = self.document_intent.load(Ordering::Acquire);
        let next = if replaces_document {
            let Some(next) = intent.checked_add(1) else {
                return Err(SubmitError::busy(
                    request,
                    super::BusyReason::DocumentIntentExhausted,
                ));
            };
            Some(next)
        } else {
            None
        };
        let native_device_defaults = matches!(
            &request,
            Request::AddNativeDevice { .. }
                | Request::ReplaceNativeDevice { .. }
                | Request::InsertBrowserInstrumentTrack { .. }
                | Request::InsertEffectBusDevice { .. }
                | Request::InsertNestedCatalogDevice { .. }
                | Request::LoadTrackCatalogDevice { .. }
                | Request::DropBrowserDeviceOnArrangement { .. }
                | Request::SaveChainPreset { .. }
                | Request::SaveDeviceUnitPreset { .. }
                | Request::AppendChainPreset { .. }
                | Request::LoadPackagePreset { .. }
                | Request::LoadDevicePreset { .. }
                | Request::DropNativeDevice {
                    source: NativeDeviceDropSource::Browser { .. },
                    ..
                }
        )
        .then(|| self.device_defaults_directory.clone())
        .flatten();
        let open_token = request
            .is_project_open()
            .then(|| self.open_progress.reserve_token());
        let bounce_control = match &request {
            Request::BounceArrangement { control, .. }
            | Request::SaveLibraryItem { control, .. }
            | Request::CollectBouncedSamples { control, .. }
            | Request::PasteBounce { control, .. } => Some(control.clone()),
            _ => None,
        };
        let ticket = self.waiting_switches.ticket(&request);
        match self.channel.try_send(QueuedRequest {
            track_template: Some(self.track_template.clone()),
            native_device_defaults,
            request,
            recording_barrier: None,
            suppress_request_complete: false,
            publication_wait_failure: None,
            publication_waited: false,
            document_intent: intent,
            open_token,
            save_correlation,
            diagnostic,
            diagnostic_origin: super::diagnostics::DiagnosticOrigin::Submitted,
            _waiting_switch: ticket,
        }) {
            Ok(()) => {
                if let Some(token) = open_token {
                    self.open_progress.record_submitted(token);
                }
                if let Some(control) = bounce_control {
                    if let Ok(mut bounces) = self.pending_bounces.try_borrow_mut() {
                        bounces.retain(|existing| !existing.is_finished());
                        bounces.push(control);
                    }
                } else if self
                    .pending_bounces
                    .try_borrow()
                    .is_ok_and(|bounces| !bounces.is_empty())
                    && let Ok(mut bounces) = self.pending_bounces.try_borrow_mut()
                {
                    bounces.retain(|existing| !existing.is_finished());
                }
                if let Some(next) = next {
                    // Cancellation linearizes here, after successful queue
                    // admission and before submit returns. The worker may have
                    // already won its own admission; that remains accepted.
                    self.document_intent.store(next, Ordering::Release);
                    self.cancel_pending_bounces();
                }
                self.worker_wake_signal.notify();
                Ok(())
            }
            Err(TrySendError::Full(queued)) => Err(SubmitError::full(queued.request)),
            Err(TrySendError::Disconnected(queued)) => Err(SubmitError::closed(queued.request)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_cancel_applies_only_to_the_scoped_batch_and_preserves_document_intent() {
        let intent = Arc::new(AtomicU64::new(7));
        let request =
            RequestCancellation::new(Arc::new(AtomicBool::new(false)), Arc::clone(&intent), 7);
        let first = Arc::new(AudioBatchControl::new(1).unwrap());
        let second = Arc::new(AudioBatchControl::new(1).unwrap());
        let first_request = request.clone().with_audio_batch(&first);
        let second_request = request.clone().with_audio_batch(&second);

        first.request_cancel();
        assert!(first_request.is_cancelled());
        assert!(!request.is_cancelled());
        assert!(!second_request.is_cancelled());
        intent.store(8, Ordering::Release);
        assert!(second_request.is_cancelled());
    }

    #[test]
    fn fresh_defaults_capture_configuration_at_submission_without_leaking_to_supplied_state() {
        let (channel, receiver) = mpsc::sync_channel(4);
        let intent = Arc::new(AtomicU64::new(0));
        let mut sender = Sender::new(channel, intent);
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "fixture".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let fresh = || Request::AddNativeDevice {
            track,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(hex_lattice_contract::DeviceTypeId::from_static(
                "hex.utility",
            )),
            before: None,
        };
        sender.submit(fresh()).unwrap();
        sender.set_device_defaults_directory(PathBuf::from("/first"));
        sender.submit(fresh()).unwrap();
        sender.set_device_defaults_directory(PathBuf::from("/second"));
        sender.submit(fresh()).unwrap();
        sender
            .submit(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            )))
            .unwrap();
        assert!(receiver.recv().unwrap().native_device_defaults.is_none());
        assert_eq!(
            receiver.recv().unwrap().native_device_defaults.as_deref(),
            Some(&PathBuf::from("/first"))
        );
        assert_eq!(
            receiver.recv().unwrap().native_device_defaults.as_deref(),
            Some(&PathBuf::from("/second"))
        );
        assert!(receiver.recv().unwrap().native_device_defaults.is_none());
    }

    #[test]
    fn correlated_save_uses_existing_bounded_fifo_and_retains_identity() {
        let (channel, receiver) = mpsc::sync_channel(1);
        let intent = Arc::new(AtomicU64::new(0));
        let sender = Sender::new(channel, intent);
        let correlation = SaveCorrelation {
            request_id: 7,
            project_generation: 2,
            revision: 9,
        };
        sender
            .submit_traced_save(Request::SaveCurrent, None, Some(correlation))
            .unwrap();
        assert!(matches!(
            sender.submit_traced_save(Request::SaveCurrent, None, Some(correlation)),
            Err(SubmitError::Full(request)) if matches!(*request, Request::SaveCurrent)
        ));
        let queued = receiver.recv().unwrap();
        assert!(matches!(queued.request, Request::SaveCurrent));
        assert_eq!(queued.save_correlation, Some(correlation));
    }

    #[test]
    fn accepted_document_intent_cancels_earlier_work_without_reordering_fifo() {
        let (channel, receiver) = mpsc::sync_channel(3);
        let intent = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let sender = Sender::new(channel, Arc::clone(&intent));
        sender.submit(Request::Undo).unwrap();
        let earlier = receiver.recv().unwrap();
        let cancellation = RequestCancellation::new(
            Arc::clone(&shutdown),
            Arc::clone(&intent),
            earlier.document_intent,
        );
        assert!(!cancellation.is_cancelled());
        sender.submit(Request::Redo).unwrap();
        sender
            .submit(Request::Open(PathBuf::from("later.hex")))
            .unwrap();
        assert!(cancellation.is_cancelled());
        assert!(matches!(receiver.recv().unwrap().request, Request::Redo));
        assert!(matches!(receiver.recv().unwrap().request, Request::Open(_)));
        sender.submit(Request::Undo).unwrap();
        let next = receiver.recv().unwrap();
        let cancellation =
            RequestCancellation::new(Arc::clone(&shutdown), intent, next.document_intent);
        assert!(!cancellation.is_cancelled());
        sender
            .submit(Request::RestartAudio {
                project_generation: 0,
                request_id: 1,
            })
            .unwrap();
        assert!(cancellation.is_cancelled());
        let next = receiver.recv().unwrap();
        assert!(matches!(next.request, Request::RestartAudio { .. }));
        let restart = RequestCancellation::new(
            Arc::clone(&shutdown),
            Arc::clone(&sender.document_intent),
            next.document_intent,
        )
        .for_audio_restart();
        assert!(!restart.is_cancelled());
        sender
            .submit(Request::Open(PathBuf::from("newer.hex")))
            .unwrap();
        assert!(restart.is_cancelled());
        let cancellation = RequestCancellation::new(
            Arc::clone(&shutdown),
            Arc::clone(&sender.document_intent),
            sender.document_intent.load(Ordering::Acquire),
        );
        assert!(!cancellation.is_cancelled());
        shutdown.store(true, Ordering::Release);
        assert!(cancellation.is_cancelled());
    }

    #[test]
    fn refused_document_requests_do_not_cancel_or_consume_the_original_request() {
        let (channel, receiver) = mpsc::sync_channel(0);
        let intent = Arc::new(AtomicU64::new(0));
        let sender = Sender::new(channel, Arc::clone(&intent));
        assert!(
            matches!(sender.submit(Request::Open(PathBuf::from("full.hex"))), Err(SubmitError::Full(request)) if matches!(&*request, Request::Open(path) if path == Path::new("full.hex")))
        );
        assert_eq!(intent.load(Ordering::Acquire), 0);
        drop(receiver);
        assert!(
            matches!(sender.submit(Request::Open(PathBuf::from("closed.hex"))), Err(SubmitError::Closed(request)) if matches!(&*request, Request::Open(path) if path == Path::new("closed.hex")))
        );
        assert_eq!(intent.load(Ordering::Acquire), 0);
    }

    #[test]
    fn accepted_document_intent_notifies_worker_wake_signal() {
        let (channel, _receiver) = mpsc::sync_channel(2);
        let intent = Arc::new(AtomicU64::new(0));
        let wake = Arc::new(WakeSignal::default());
        let sender = Sender::new(channel, Arc::clone(&intent)).with_wake_signal(Arc::clone(&wake));
        let before = wake.snapshot();
        sender
            .submit(Request::Open(PathBuf::from("replacement.hex")))
            .unwrap();
        assert_eq!(intent.load(Ordering::Acquire), 1);
        assert_ne!(wake.snapshot(), before);
    }

    #[test]
    fn sender_cancels_pending_bounce_controls_on_document_replacement_and_shutdown() {
        let (channel, _receiver) = mpsc::sync_channel(8);
        let intent = Arc::new(AtomicU64::new(0));
        let sender = Sender::new(channel, Arc::clone(&intent));

        let control_open = hex_export::ExportControl::default();
        sender
            .submit(Request::BounceArrangement {
                project_generation: 0,
                revision: 0,
                target: hex_project::BounceTarget::Tracks(Vec::new()),
                in_place: false,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: control_open.clone(),
            })
            .unwrap();
        assert!(!control_open.is_cancelled());
        sender
            .submit(Request::Open(PathBuf::from("replace.hex")))
            .unwrap();
        assert!(control_open.is_cancelled());

        let control_shutdown = hex_export::ExportControl::default();
        sender
            .submit(Request::BounceArrangement {
                project_generation: 1,
                revision: 0,
                target: hex_project::BounceTarget::Tracks(Vec::new()),
                in_place: false,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: control_shutdown.clone(),
            })
            .unwrap();
        assert!(!control_shutdown.is_cancelled());
        sender.cancel_pending_bounces();
        assert!(control_shutdown.is_cancelled());

        // L2: completed (sealed) bounces are pruned from pending_bounces on subsequent submissions.
        let completed = hex_export::ExportControl::default();
        sender
            .submit(Request::BounceArrangement {
                project_generation: 2,
                revision: 0,
                target: hex_project::BounceTarget::Tracks(Vec::new()),
                in_place: false,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: completed.clone(),
            })
            .unwrap();
        assert!(!completed.is_finished());
        completed.seal_prepared_adoption().unwrap();
        assert!(!completed.is_cancelled());
        assert!(completed.is_finished());

        let next_bounce = hex_export::ExportControl::default();
        sender
            .submit(Request::BounceArrangement {
                project_generation: 2,
                revision: 1,
                target: hex_project::BounceTarget::Tracks(Vec::new()),
                in_place: false,
                adoption: hex_project::BounceAdoption::NewTracks,
                control: next_bounce.clone(),
            })
            .unwrap();
        assert_eq!(sender.pending_bounces.borrow().len(), 1);
        assert!(sender.pending_bounces.borrow()[0].same_job(&next_bounce));
        next_bounce.seal_prepared_adoption().unwrap();
        sender.submit(Request::Undo).unwrap();
        assert!(sender.pending_bounces.borrow().is_empty());
    }
}
