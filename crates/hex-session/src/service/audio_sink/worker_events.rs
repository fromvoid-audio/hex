//! Worker event channel, control-poll scheduler, and stopped-fence queue
//! coordinator (`WorkerEvents`) for the canonical Session worker.
use super::*;
use std::time::Duration;

mod delivery;
mod polling;

/// The existing FIFO payload, optionally annotated. The plain form is retained
/// only for focused preexisting WorkerEvents unit fixtures; production always
/// exercises the annotated form through Service's unique EventReceiver.
pub(super) enum DiagnosticEventSender {
    Observed(SyncSender<Box<super::diagnostics::ObservedEvent>>),
    #[cfg(test)]
    Plain(SyncSender<Event>),
}
impl DiagnosticEventSender {
    fn try_send(
        &self,
        event: Event,
        request: Option<super::diagnostics::DiagnosticRequest>,
    ) -> Result<(), TrySendError<Box<Event>>> {
        match self {
            Self::Observed(sender) => sender
                .try_send(Box::new(super::diagnostics::ObservedEvent {
                    event,
                    request,
                }))
                .map_err(|error| match error {
                    TrySendError::Full(observed) => TrySendError::Full(Box::new(observed.event)),
                    TrySendError::Disconnected(observed) => {
                        TrySendError::Disconnected(Box::new(observed.event))
                    }
                }),
            #[cfg(test)]
            Self::Plain(sender) => sender.try_send(event).map_err(|error| match error {
                TrySendError::Full(event) => TrySendError::Full(Box::new(event)),
                TrySendError::Disconnected(event) => TrySendError::Disconnected(Box::new(event)),
            }),
        }
    }
}
/// Borrowed worker/continuation state polled while awaiting the next request.
pub(in crate::service) struct ControlPollContext<'a> {
    pub(in crate::service) requests: &'a Receiver<QueuedRequest>,
    pub(in crate::service) document_intent: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::service) recording_barrier: &'a mut super::recording_barrier::State,
    pub(in crate::service) bounded: bool,
    pub(in crate::service) plugin_effect: Option<&'a plugin_effect::Pending>,
    pub(in crate::service) device_gesture_active: bool,
    pub(in crate::service) tuning_gesture_active: bool,
    pub(in crate::service) device_insert: Option<&'a super::resident_audio::device_insert::Pending>,
    pub(in crate::service) stopped_restore: Option<hex_engine::AudioSourceContext>,
    pub(in crate::service) context: hex_engine::AudioSourceContext,
}

/// Request-wait cadence while the sink or worker has pending native work.
/// The callback never wakes this thread, so this bounds native progress latency.
pub const BUSY_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Request-wait cadence once the sink and worker are idle (#4574). Requests
/// still end the wait immediately through the channel's blocking receive.
pub const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Consecutive idle iterations (about 50 ms at the busy cadence) before the
/// idle interval applies, so returns that follow the last busy poll (graph
/// retirement, observation release) are still collected at the busy cadence.
pub(in crate::service) const IDLE_GRACE_POLLS: u32 = 10;
/// Maximum time the Session worker will block on a full UI event channel before
/// parking the undelivered outcome in FIFO order and returning to service
/// native audio polling and shutdown (#13526, #15280). No further requests or
/// continuations are dispatched until stalled outcomes flush to the channel.
pub(in crate::service) const OUTCOME_BACKPRESSURE_LIMIT: Duration = Duration::from_secs(5);
/// The wait after `idle_polls` consecutive idle iterations.
pub(in crate::service) fn poll_interval(idle_polls: u32) -> Duration {
    if idle_polls > IDLE_GRACE_POLLS {
        IDLE_POLL_INTERVAL
    } else {
        BUSY_POLL_INTERVAL
    }
}
pub(in crate::service) struct WorkerEvents {
    sender: DiagnosticEventSender,
    diagnostics: Arc<super::diagnostics::Hooks>,
    diagnostic: Option<super::diagnostics::DiagnosticRequest>,
    // Observed-request timing only; absent without an installed observer.
    diagnostic_started: Option<std::time::Instant>,
    edit_phases: Option<(
        super::diagnostics::TimedEdit,
        super::diagnostics::SectionPhases,
    )>,
    recovery_timing: Option<(&'static str, Duration)>,
    shutdown: Arc<AtomicBool>,
    events_closed: Arc<AtomicBool>,
    outcome_drain_signal: Arc<super::WakeSignal>,
    worker_wake_signal: Arc<super::WakeSignal>,
    wake_hook: super::client::WakeHook,
    audio: Option<Box<dyn WorkerAudioSink>>,
    last_context: Option<hex_engine::AudioSourceContext>,
    // Last delivered actor observation, not another editable gesture model.
    // It proves ownership when a terminal (including a retired refusal) arrives.
    last_verified_gain: Option<(crate::device_gesture::GestureKey, u64)>,
    last_verified_device: Option<(crate::device_gesture::GestureKey, u64)>,
    startup_error: Option<String>,
    // At most one request parked on the stopped Arrangement lease (#4544).
    stopped_fence: super::stopped_arrangement::Fence,
    publication_wait: Option<super::publication_wait::Wait>,
    // Park only the FIFO head while the callback owns a staged edit.
    device_insert_deferred: Option<QueuedRequest>,
    postponed_save: super::postponed_save::PostponedSave,
    // Ordered outcomes retained when the UI event channel stayed full past
    // OUTCOME_BACKPRESSURE_LIMIT; flushed strictly in FIFO order before any
    // further request or continuation is dequeued so no ordered Event is lost.
    stalled_outcomes:
        std::collections::VecDeque<(Event, Option<super::diagnostics::DiagnosticRequest>)>,
    backpressure_stalled: u64,
    // Consecutive request-wait iterations with no pending work (#4574).
    idle_polls: u32,
}
/// One request's unsent event and diagnostic identity stay together if the
/// control worker has to retain an outcome before delivering it.
pub(in crate::service) struct PendingOutcome {
    pub(in crate::service) event: Event,
    diagnostic: Option<super::diagnostics::DiagnosticRequest>,
    diagnostic_started: Option<std::time::Instant>,
    edit_phases: Option<(
        super::diagnostics::TimedEdit,
        super::diagnostics::SectionPhases,
    )>,
    recovery_timing: Option<(&'static str, Duration)>,
}
/// One bounded control poll may make a previously admitted gesture ready.
/// The queued user FIFO retains priority over this copied continuation.
#[derive(Default)]
pub(in crate::service) struct ControlPoll {
    pub pending: bool,
    pub gesture: Option<(GestureRequest, bool)>,
    pub editor_take: Option<u64>,
    pub recovery_ready: bool,
    pub editor_replay_ready: bool,
}

impl WorkerEvents {
    pub(in crate::service) fn diagnostics(&self) -> Arc<super::diagnostics::Hooks> {
        Arc::clone(&self.diagnostics)
    }
    pub(in crate::service) fn legacy_reader_limit(&self) -> usize {
        self.diagnostics.legacy_reader_limit()
    }
    pub(in crate::service) fn begin_diagnostics(
        &mut self,
        queued: &QueuedRequest,
        generation: u64,
        revision: u64,
    ) {
        let request = queued.diagnostic.or_else(|| {
            self.diagnostics
                .begin_at_worker(&queued.request, queued.diagnostic_origin)
        });
        self.diagnostic = request;
        self.diagnostic_started = request.map(|_| std::time::Instant::now());
        self.edit_phases = None;
        self.recovery_timing = None;
        self.diagnostics.emit(
            request,
            super::diagnostics::DiagnosticStage::WorkerBegin {
                generation,
                revision,
            },
            None,
        );
    }
    /// Attach section phases to this request's OutcomeReady observation.
    pub(in crate::service) fn record_section_phases(
        &mut self,
        phases: super::diagnostics::SectionPhases,
    ) {
        if self.diagnostic.is_some() {
            self.edit_phases = Some((super::diagnostics::TimedEdit::Section, phases));
        }
    }
    pub(in crate::service) fn observing_request(&self) -> bool {
        self.diagnostic.is_some()
    }

    pub(in crate::service) fn record_insert_phases(
        &mut self,
        submission: super::ResidentGraphSubmission,
        prepare: std::time::Duration,
        publish: std::time::Duration,
    ) {
        self.edit_phases = Some((
            super::diagnostics::TimedEdit::DeviceInsert(submission),
            super::diagnostics::SectionPhases {
                prepare,
                publish,
                ..Default::default()
            },
        ));
    }

    pub(in crate::service) fn record_paste_phases(
        &mut self,
        phases: super::diagnostics::SectionPhases,
    ) {
        self.edit_phases = Some((super::diagnostics::TimedEdit::Paste, phases));
    }

    pub(in crate::service) fn record_command_phases(
        &mut self,
        kind: super::diagnostics::TimedEdit,
        phases: super::diagnostics::SectionPhases,
    ) {
        self.edit_phases = Some((kind, phases));
    }
    /// Time the request's post-transition view construction only when
    /// its diagnostic phase record exists. The work remains on the worker.
    pub(in crate::service) fn measure_edit_view<T>(&mut self, build: impl FnOnce() -> T) -> T {
        let started = self.edit_phases.as_ref().map(|_| std::time::Instant::now());
        let result = build();
        if let (Some((_, phases)), Some(started)) = (&mut self.edit_phases, started) {
            phases.view += started.elapsed();
        }
        result
    }
    /// Time recovery maintenance only for observed requests with a named phase.
    pub(in crate::service) fn measure_recovery<T>(
        &mut self,
        field: &'static str,
        maintain: impl FnOnce() -> T,
    ) -> T {
        let Some(_) = self.diagnostic else {
            return maintain();
        };
        let started = std::time::Instant::now();
        let result = maintain();
        self.recovery_timing = Some((field, started.elapsed()));
        result
    }
    pub(in crate::service) fn begin_request(
        &mut self,
        document_intent: &Arc<std::sync::atomic::AtomicU64>,
        expected_intent: u64,
        publication_waited: bool,
    ) {
        if let Some(audio) = self.audio.as_mut() {
            audio.begin_request(
                RequestCancellation::new(
                    Arc::clone(&self.shutdown),
                    Arc::clone(document_intent),
                    expected_intent,
                )
                .after_publication_wait(publication_waited),
            );
        }
    }
    pub(in crate::service) fn default_project_sample_rate(&self) -> Option<u32> {
        self.audio
            .as_ref()
            .and_then(|audio| audio.default_project_sample_rate())
            .filter(|rate| hex_lattice_contract::is_supported_device_sample_rate(*rate))
    }

    pub(in crate::service) fn ordinary_source_reservation(
        &self,
    ) -> Option<crate::SourcePlanReservation> {
        self.audio
            .as_ref()
            .and_then(|audio| audio.ordinary_source_reservation())
    }

    #[cfg(test)]
    pub(in crate::service) fn new(
        sender: SyncSender<Event>,
        shutdown: Arc<AtomicBool>,
        audio: Option<Box<dyn WorkerAudioSink>>,
    ) -> Self {
        Self::with_sender(
            DiagnosticEventSender::Plain(sender),
            shutdown,
            audio,
            Arc::new(super::diagnostics::Hooks::default()),
        )
    }
    pub(in crate::service) fn new_with_diagnostics(
        sender: SyncSender<Box<super::diagnostics::ObservedEvent>>,
        shutdown: Arc<AtomicBool>,
        audio: Option<Box<dyn WorkerAudioSink>>,
        diagnostics: Arc<super::diagnostics::Hooks>,
    ) -> Self {
        Self::with_sender(
            DiagnosticEventSender::Observed(sender),
            shutdown,
            audio,
            diagnostics,
        )
    }
    fn with_sender(
        sender: DiagnosticEventSender,
        shutdown: Arc<AtomicBool>,
        audio: Option<Box<dyn WorkerAudioSink>>,
        diagnostics: Arc<super::diagnostics::Hooks>,
    ) -> Self {
        Self {
            sender,
            diagnostics,
            diagnostic: None,
            diagnostic_started: None,
            edit_phases: None,
            recovery_timing: None,
            shutdown,
            events_closed: Arc::new(AtomicBool::new(false)),
            outcome_drain_signal: Arc::new(super::WakeSignal::default()),
            worker_wake_signal: Arc::new(super::WakeSignal::default()),
            wake_hook: super::client::WakeHook::default(),
            audio,
            last_context: None,
            last_verified_gain: None,
            last_verified_device: None,
            startup_error: None,
            stopped_fence: Default::default(),
            publication_wait: None,
            device_insert_deferred: None,
            postponed_save: Default::default(),
            stalled_outcomes: std::collections::VecDeque::new(),
            backpressure_stalled: 0,
            idle_polls: 0,
        }
    }
    pub(in crate::service) fn with_events_closed(mut self, events_closed: Arc<AtomicBool>) -> Self {
        self.events_closed = events_closed;
        self
    }
    pub(in crate::service) fn with_waiting_switches(
        mut self,
        waiting: super::postponed_save::WaitingSwitches,
    ) -> Self {
        self.postponed_save.waiting = waiting;
        self
    }
    pub(in crate::service) fn save_preemption(&self) -> Option<super::postponed_save::Preemption> {
        self.postponed_save.preemption()
    }
    /// Run this save again after the switches that interrupted it. It keeps
    /// the diagnostic identity of the original request.
    pub(in crate::service) fn postpone_save(&mut self, mut save: QueuedRequest) {
        save.diagnostic = self.diagnostic.take();
        self.postponed_save.hold(save);
    }
    pub(in crate::service) fn take_owed_completions(&mut self) -> usize {
        self.postponed_save.take_owed()
    }
    pub(in crate::service) fn with_wake_hook(mut self, wake_hook: super::client::WakeHook) -> Self {
        self.wake_hook = wake_hook;
        self
    }
    pub(in crate::service) fn wake_hook_clone(&self) -> super::client::WakeHook {
        self.wake_hook.clone()
    }
    pub(in crate::service) fn wake_ui(&self) {
        self.wake_hook.wake();
    }
    pub(in crate::service) fn initialize(&mut self) -> Result<u32, String> {
        let rate = self
            .audio
            .as_mut()
            .ok_or("audio adapter unavailable")?
            .initialize(&self.shutdown)?;
        if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
            if let Some(audio) = self.audio.as_mut() {
                audio.close();
            }
            return Err("unsupported negotiated audio rate".into());
        }
        Ok(rate)
    }
    pub(in crate::service) fn prepare_sampler_keyboard(
        &mut self,
        context: hex_engine::AudioSourceContext,
        output: u64,
        epoch: u64,
        track: hex_project::TrackId,
        device: hex_project::DeviceId,
    ) -> Result<(), String> {
        self.audio
            .as_mut()
            .ok_or("sampler keyboard requires native audio")?
            .prepare_sampler_keyboard(context, output, epoch, track.value(), device.value())
    }
    pub(in crate::service) fn canonical_source_changed(
        &mut self,
        source: &Arc<CanonicalAudioSourceSnapshot>,
    ) {
        if self.last_context != Some(source.context()) {
            if let Some(audio) = self.audio.as_mut() {
                audio.canonical_changed(Arc::clone(source));
            }
            self.last_context = Some(source.context());
        }
    }
    pub(in crate::service) fn streamed_exporter(&self) -> Option<super::StreamedExporter> {
        self.audio
            .as_ref()
            .and_then(|audio| audio.streamed_exporter())
    }
    pub(in crate::service) fn streamed_bouncer(&self) -> Option<crate::StreamedBouncer> {
        self.audio
            .as_ref()
            .and_then(|audio| audio.streamed_bouncer())
    }
    pub(in crate::service) fn resident_publication_enabled(&self) -> bool {
        self.audio
            .as_ref()
            .is_some_and(|audio| audio.resident_publication_enabled())
    }
    pub(in crate::service) fn resident_audio(
        &mut self,
    ) -> Option<&mut (dyn WorkerAudioSink + 'static)> {
        self.audio
            .as_mut()
            .filter(|audio| audio.resident_publication_enabled())
            .map(Box::as_mut)
    }
    pub(in crate::service) fn native_audio_requested(&self) -> bool {
        self.audio.is_some()
    }
    pub(in crate::service) fn sampler_edit_audio(
        &mut self,
    ) -> Option<&mut (dyn WorkerAudioSink + 'static)> {
        self.audio.as_deref_mut()
    }
    pub(in crate::service) fn startup_failed(&mut self, error: String) {
        self.startup_error = Some(format!("audio unavailable: {error}"));
    }
    pub(in crate::service) fn take_startup_error(&mut self) -> Option<String> {
        self.startup_error.take()
    }
    pub(in crate::service) fn restart_audio(
        &mut self,
        project_generation: u64,
        request_id: u64,
    ) -> Result<(), String> {
        self.audio
            .as_mut()
            .ok_or_else(|| "audio adapter unavailable".to_owned())?
            .restart_audio(project_generation, request_id)
    }
    pub(in crate::service) fn poll(&mut self) {
        if let Some(audio) = self.audio.as_mut() {
            audio.poll();
        }
        let _ = self.flush_stalled_outcome();
    }

    #[cfg(test)]
    pub(in crate::service) fn backpressure_stalled(&self) -> u64 {
        self.backpressure_stalled
    }

    #[cfg(test)]
    pub(in crate::service) fn has_stalled_outcome(&self) -> bool {
        !self.stalled_outcomes.is_empty()
    }

    fn flush_stalled_outcome(&mut self) -> Result<bool, ()> {
        while let Some((event, diagnostic)) = self.stalled_outcomes.pop_front() {
            match self.sender.try_send(event, diagnostic) {
                Ok(()) => {
                    self.wake_hook.wake();
                    self.diagnostics.emit(
                        diagnostic,
                        super::diagnostics::DiagnosticStage::OutcomeQueued,
                        None,
                    );
                }
                Err(TrySendError::Full(returned)) => {
                    self.stalled_outcomes.push_front((*returned, diagnostic));
                    return Ok(false);
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.stalled_outcomes.clear();
                    self.diagnostics.emit(
                        diagnostic,
                        super::diagnostics::DiagnosticStage::ConsumerClosed,
                        None,
                    );
                    return Err(());
                }
            }
        }
        Ok(true)
    }
}
impl Drop for WorkerEvents {
    fn drop(&mut self) {
        self.stopped_fence.close(
            self.audio
                .as_mut()
                .map(|audio| audio.as_mut() as &mut dyn WorkerAudioSink),
        );
        if let Some(audio) = self.audio.as_mut() {
            audio.close();
        }
    }
}
