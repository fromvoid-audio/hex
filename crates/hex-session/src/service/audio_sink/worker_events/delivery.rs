//! Outcome capture and bounded backpressure delivery for [`WorkerEvents`].
use super::*;

impl WorkerEvents {
    /// The control poll's result (pending lanes) is not needed here: event
    /// backpressure already retries at the busy cadence.
    pub(in crate::service) fn send_with_control_poll<R>(
        &mut self,
        event: Event,
        control_poll: impl FnMut(Option<&mut dyn WorkerAudioSink>) -> R,
    ) -> bool {
        let pending = self.capture_outcome(event);
        self.send_pending_with_control_poll(pending, control_poll)
    }

    pub(in crate::service) fn capture_outcome(&mut self, mut event: Event) -> PendingOutcome {
        if let Some(source) = &event.state.canonical_audio_source {
            self.canonical_source_changed(source);
        }
        match VerifiedTrackGainSource::capture(&event, self.last_verified_gain) {
            Ok(Some(source)) => {
                if let Some(audio) = self.audio.as_mut() {
                    audio.verified_track_gain_source(Arc::new(source));
                }
            }
            Ok(None) => {}
            Err(error) => {
                event.error = Some(match event.error.take() {
                    Some(previous) => format!("{previous}; {error}"),
                    None => error.to_string(),
                })
            }
        }
        match VerifiedDeviceParameterSource::capture(&event, self.last_verified_device) {
            Ok(Some(source)) => {
                self.last_verified_device = source
                    .preview_identity()
                    .map(|identity| (identity.key, identity.sequence));
                if let Some(audio) = self.audio.as_mut() {
                    audio.verified_device_parameter_source(Arc::new(source));
                }
            }
            Ok(None) => {}
            Err(error) => {
                event.error = Some(match event.error.take() {
                    Some(previous) => format!("{previous}; {error}"),
                    None => error.to_string(),
                });
            }
        }
        self.last_verified_gain = event
            .active_device_gesture
            .filter(|active| {
                matches!(
                    active.target,
                    crate::device_gesture::GestureTarget::TrackGain { .. }
                        | crate::device_gesture::GestureTarget::TrackGains { .. }
                ) && event
                    .state
                    .canonical_audio_source
                    .as_ref()
                    .is_some_and(|source| {
                        source.audio_mode() == DocumentAudioMode::VerifiedStreaming
                            && !crate::verified_import::project_uses_ordinary_verified_playback(
                                &event.state.project,
                            )
                    })
            })
            .map(|active| (active.key, active.sequence));
        PendingOutcome {
            event,
            diagnostic: self.diagnostic.take(),
            diagnostic_started: self.diagnostic_started.take(),
            edit_phases: self.edit_phases.take(),
            recovery_timing: self.recovery_timing.take(),
        }
    }

    pub(in crate::service) fn with_wake_signals(
        mut self,
        outcome_drain_signal: Arc<super::super::WakeSignal>,
        worker_wake_signal: Arc<super::super::WakeSignal>,
    ) -> Self {
        self.outcome_drain_signal = outcome_drain_signal;
        self.worker_wake_signal = worker_wake_signal;
        self
    }

    pub(in crate::service) fn send_pending_with_control_poll<R>(
        &mut self,
        pending: PendingOutcome,
        control_poll: impl FnMut(Option<&mut dyn WorkerAudioSink>) -> R,
    ) -> bool {
        self.send_pending_with_control_poll_bounded(
            pending,
            OUTCOME_BACKPRESSURE_LIMIT,
            control_poll,
        )
    }

    pub(in crate::service) fn send_pending_with_control_poll_bounded<R>(
        &mut self,
        pending: PendingOutcome,
        max_wait: Duration,
        mut control_poll: impl FnMut(Option<&mut dyn WorkerAudioSink>) -> R,
    ) -> bool {
        let PendingOutcome {
            mut event,
            diagnostic,
            diagnostic_started,
            edit_phases,
            recovery_timing,
        } = pending;
        let worker = diagnostic_started.map(|start| start.elapsed());
        self.diagnostics.outcome(
            diagnostic,
            &event,
            false,
            worker,
            edit_phases,
            recovery_timing,
        );
        let started = std::time::Instant::now();
        let mut reported_backpressure = false;
        loop {
            let drain_seq = self.outcome_drain_signal.snapshot();
            if self.shutdown.load(Ordering::Acquire) {
                self.diagnostics.emit(
                    diagnostic,
                    super::super::diagnostics::DiagnosticStage::ShutdownAbandoned,
                    None,
                );
                return false;
            }
            if let Some(audio) = self.audio.as_mut() {
                audio.poll();
            }
            control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
            );
            match self.flush_stalled_outcome() {
                Ok(true) => {}
                Ok(false) => {
                    if !reported_backpressure {
                        self.wake_hook.wake();
                        self.diagnostics.emit(
                            diagnostic,
                            super::super::diagnostics::DiagnosticStage::OutcomeBackpressure,
                            None,
                        );
                        reported_backpressure = true;
                    }
                    let elapsed = started.elapsed();
                    if elapsed >= max_wait {
                        self.stalled_outcomes.push_back((event, diagnostic));
                        self.backpressure_stalled = self.backpressure_stalled.saturating_add(1);
                        self.wake_hook.wake();
                        return true;
                    }
                    self.outcome_drain_signal.wait_since(
                        drain_seq,
                        BUSY_POLL_INTERVAL.min(max_wait.saturating_sub(elapsed)),
                    );
                    continue;
                }
                Err(()) => return false,
            }
            match self.sender.try_send(event, diagnostic) {
                Ok(()) => {
                    self.wake_hook.wake();
                    self.diagnostics.emit(
                        diagnostic,
                        super::super::diagnostics::DiagnosticStage::OutcomeQueued,
                        None,
                    );
                    return true;
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.diagnostics.emit(
                        diagnostic,
                        super::super::diagnostics::DiagnosticStage::ConsumerClosed,
                        None,
                    );
                    return false;
                }
                Err(TrySendError::Full(returned)) => {
                    event = *returned;
                    if !reported_backpressure {
                        self.wake_hook.wake();
                        self.diagnostics.emit(
                            diagnostic,
                            super::super::diagnostics::DiagnosticStage::OutcomeBackpressure,
                            None,
                        );
                        reported_backpressure = true;
                    }
                }
            }
            let elapsed = started.elapsed();
            if elapsed >= max_wait {
                // Prolonged UI stall: park this outcome in strict FIFO order so
                // the worker stays responsive to audio polling and shutdown
                // without dropping ordered Events. Request/continuation dispatch
                // pauses until stalled outcomes flush.
                self.stalled_outcomes.push_back((event, diagnostic));
                self.backpressure_stalled = self.backpressure_stalled.saturating_add(1);
                self.wake_hook.wake();
                return true;
            }
            // Transient event backpressure wakes immediately when the consumer
            // drains an outcome or triggers shutdown, bounded by BUSY_POLL_INTERVAL.
            self.outcome_drain_signal.wait_since(
                drain_seq,
                BUSY_POLL_INTERVAL.min(max_wait.saturating_sub(elapsed)),
            );
        }
    }
}
