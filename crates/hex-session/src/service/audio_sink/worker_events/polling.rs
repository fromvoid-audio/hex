//! Publication-wait deferral, stopped-arrangement fencing, and request/control polling for [`WorkerEvents`].
use super::*;

impl WorkerEvents {
    fn edit_readiness(&mut self, request: &Request) -> (ResidentPublicationReadiness, bool) {
        use crate::device_gesture::GesturePhase;
        let Some(audio) = self.audio.as_mut() else {
            return (ResidentPublicationReadiness::NoOutput, false);
        };
        // Repeated switches, or a switch and its rebased preview, may reach the
        // callback before the editor releases its previous view. Park the edit
        // until a view is free instead of refusing it.
        let needs_observation = match request {
            Request::DeviceGesture(gesture) => {
                matches!(gesture.phase(), GesturePhase::Commit | GesturePhase::Cancel)
            }
            Request::Edit(command) => crate::service::worker::is_track_switch(command),
            _ => false,
        };
        let observation_busy = needs_observation && !audio.resident_observation_available();
        (audio.resident_publication_readiness(), observation_busy)
    }
    /// Park one edit ahead of the FIFO while the current publication settles.
    pub(in crate::service) fn defer_publication(
        &mut self,
        queued: QueuedRequest,
    ) -> Option<QueuedRequest> {
        // A request that just completed its wait must dispatch without re-parking.
        if queued.publication_wait_failure.is_some() {
            return Some(queued);
        }
        let (readiness, observation_busy) = self.edit_readiness(&queued.request);
        match super::super::publication_wait::Wait::begin(queued, readiness, observation_busy) {
            super::super::publication_wait::Step::Waiting(wait) => {
                self.publication_wait = Some(wait);
                None
            }
            super::super::publication_wait::Step::Ready(queued) => Some(queued),
        }
    }

    /// Begin the stopped Arrangement lease for a request that fences first;
    /// `None` parks it until the callback answers (see `stopped_arrangement`).
    pub(in crate::service) fn defer_stopped_fence(
        &mut self,
        queued: QueuedRequest,
        source: hex_engine::AudioSourceContext,
        recover: bool,
    ) -> Option<QueuedRequest> {
        let sink = self
            .audio
            .as_mut()
            .filter(|audio| audio.resident_publication_enabled())
            .map(|audio| audio.as_mut() as &mut dyn WorkerAudioSink);
        self.stopped_fence.defer(sink, queued, source, recover)
    }

    /// The lease outcome resolved before dispatch for `source`, if any.
    pub(in crate::service) fn take_stopped_fence(
        &mut self,
        source: hex_engine::AudioSourceContext,
    ) -> Option<super::super::stopped_arrangement::Prefence> {
        self.stopped_fence.take(source)
    }

    /// Release a resolved lease the finished request did not consume.
    pub(in crate::service) fn finish_stopped_fence(&mut self) {
        let sink = self
            .audio
            .as_mut()
            .map(|audio| audio.as_mut() as &mut dyn WorkerAudioSink);
        self.stopped_fence.finish_request(sink);
    }

    /// While a request is parked on the lease, only the fence is polled: no
    /// control poll or publication runs, unrelated requests are served and the
    /// first other request is held. Bounded by the fence deadline; the callback
    /// never wakes this thread. `None` resumes the ordinary loop.
    fn next_request_while_fenced(
        &mut self,
        requests: &Receiver<QueuedRequest>,
        document_intent: &Arc<std::sync::atomic::AtomicU64>,
        gesture_active: bool,
    ) -> Option<QueuedRequest> {
        loop {
            let wake_seq = self.worker_wake_signal.snapshot();
            let shutdown = self.shutdown.load(Ordering::Acquire);
            let intent = document_intent.load(Ordering::Acquire);
            let sink = self
                .audio
                .as_mut()
                .map(|audio| audio.as_mut() as &mut dyn WorkerAudioSink);
            if let Some(request) = self.stopped_fence.next(
                sink,
                shutdown,
                gesture_active,
                |parked| parked.document_intent != intent,
                || requests.try_recv().ok(),
            ) {
                return Some(request);
            }
            if !self.stopped_fence.active() {
                return None; // Resume the ordinary request loop.
            }
            self.worker_wake_signal
                .wait_since(wake_seq, super::super::stopped_arrangement::FENCE_POLL);
        }
    }

    /// Requests that observe or save the committed predecessor without mutating
    /// project, history, transport or graph state, and without cancelling a
    /// pending device-insert confirmation. Window-close preflights stay out of
    /// this set so closing cancels an unanswered confirmation. When a parameter
    /// or tuning gesture is active, gesture-finalizing requests (`Save*`) must
    /// defer behind `pending_device_insert` so they never mutate canonical
    /// history underneath the staged graph edit.
    pub(in crate::service) fn served_during_device_insert(
        request: &Request,
        gesture_active: bool,
    ) -> bool {
        if gesture_active && request.finalizes_parameter_gesture() {
            return false;
        }
        matches!(
            request,
            Request::SaveNew(_)
                | Request::CollectSamples(_)
                | Request::SaveVersion(_)
                | Request::SaveProjectAs { .. }
                | Request::SaveCurrent
                | Request::SaveCurrentWithFormatUpgrade { .. }
                | Request::SaveDefaultTemplate
                | Request::QueryPluginParameters(_)
                | Request::ContinuePluginParameters
                | Request::QueryPluginParameterConversion(_)
                | Request::ContinuePluginParameterConversion
                | Request::QueryFailedPluginAutomation { .. }
                | Request::InspectSealedAutomationRecovery { .. }
                | Request::PreparePausedInputMonitor { .. }
        )
    }

    pub(in crate::service) fn next_request_with_control_poll(
        &mut self,
        poll: ControlPollContext<'_>,
        mut control_poll: impl FnMut(Option<&mut dyn WorkerAudioSink>, bool) -> ControlPoll,
    ) -> Option<QueuedRequest> {
        let ControlPollContext {
            requests,
            document_intent,
            recording_barrier,
            bounded,
            plugin_effect,
            device_gesture_active,
            tuning_gesture_active,
            device_insert,
            stopped_restore,
            context,
        } = poll;
        // Never dequeue new user requests or spawn continuations while an
        // ordered outcome is stalled on a full UI event channel; keep polling
        // native audio and control lanes and exit immediately on shutdown.
        while !self.stalled_outcomes.is_empty() {
            let drain_seq = self.outcome_drain_signal.snapshot();
            if self.shutdown.load(Ordering::Acquire) || self.events_closed.load(Ordering::Acquire) {
                return None;
            }
            if let Some(audio) = self.audio.as_mut() {
                audio.poll();
            }
            control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                false,
            );
            match self.flush_stalled_outcome() {
                Ok(true) => break,
                Ok(false) => {
                    self.idle_polls = 0;
                    self.outcome_drain_signal
                        .wait_since(drain_seq, BUSY_POLL_INTERVAL);
                }
                Err(()) => return None,
            }
        }
        if let Some(pending) = device_insert {
            let gesture_active = device_gesture_active || tuning_gesture_active;
            loop {
                let wake_seq = self.worker_wake_signal.snapshot();
                let shutdown = self.shutdown.load(Ordering::Acquire)
                    || self.events_closed.load(Ordering::Acquire);
                let cancel =
                    shutdown || pending.document_intent != document_intent.load(Ordering::Acquire);
                if shutdown || self.device_insert_deferred.is_some() {
                    pending.cancel_confirmation();
                }
                if pending.poll(cancel).is_some() {
                    if shutdown {
                        return None;
                    }
                    return Some(QueuedRequest::continuation(
                        Request::ContinueDeviceInsert,
                        document_intent,
                    ));
                }
                if shutdown {
                    return None;
                }
                self.poll();
                if cancel || self.device_insert_deferred.is_some() {
                    self.worker_wake_signal
                        .wait_since(wake_seq, BUSY_POLL_INTERVAL);
                    continue;
                }
                if self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.plugin_parameters_ready())
                {
                    return Some(QueuedRequest::continuation(
                        Request::ContinuePluginParameters,
                        document_intent,
                    ));
                }
                if self
                    .audio
                    .as_ref()
                    .is_some_and(|audio| audio.plugin_parameter_conversion_ready())
                {
                    return Some(QueuedRequest::continuation(
                        Request::ContinuePluginParameterConversion,
                        document_intent,
                    ));
                }
                match requests.recv_timeout(BUSY_POLL_INTERVAL) {
                    Ok(queued)
                        if Self::served_during_device_insert(&queued.request, gesture_active) =>
                    {
                        return Some(queued);
                    }
                    Ok(queued) => {
                        if pending.awaiting_confirmation() {
                            pending.cancel_confirmation();
                        }
                        self.device_insert_deferred = Some(queued);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                }
            }
        }
        if let Some(queued) = self.device_insert_deferred.take() {
            return Some(queued);
        }
        // The original barrier retains its FIFO place. Continue polling SDK/disk
        // work without consuming a later request; accepted New/Open intent and
        // shutdown are observable independently of the bounded channel.
        while recording_barrier.active() {
            let wake_seq = self.worker_wake_signal.snapshot();
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            self.poll();
            let control = control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                false,
            );
            if let Some(request) =
                recording_barrier.poll(context, document_intent.load(Ordering::Acquire))
            {
                return Some(request);
            }
            if let Some((gesture, _)) = control.gesture
                && let Some(request) = recording_barrier.continuation(gesture)
            {
                return Some(request);
            }
            self.worker_wake_signal
                .wait_since(wake_seq, super::super::recording_barrier::POLL);
        }
        if self.stopped_fence.active()
            && let Some(request) = self.next_request_while_fenced(
                requests,
                document_intent,
                device_gesture_active || tuning_gesture_active,
            )
        {
            return Some(request);
        }
        while let Some(wait) = self.publication_wait.take() {
            let wake_seq = self.worker_wake_signal.snapshot();
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            self.poll();
            control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                false,
            );
            let (readiness, observation_busy) = self.edit_readiness(wait.request());
            match wait.poll(
                readiness,
                document_intent.load(Ordering::Acquire),
                observation_busy,
            ) {
                super::super::publication_wait::Step::Ready(request) => return Some(request),
                super::super::publication_wait::Step::Waiting(wait) => {
                    self.publication_wait = Some(wait)
                }
            }
            self.worker_wake_signal
                .wait_since(wake_seq, super::super::publication_wait::POLL);
        }
        if let Some(queued) = self.postponed_save.next(|| requests.try_recv().ok()) {
            return Some(queued);
        }
        control_poll(
            self.audio
                .as_mut()
                .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
            false,
        );
        if self.audio.is_none() && !bounded {
            let result = requests.recv().ok();
            control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                false,
            );
            return result;
        }
        loop {
            if self.shutdown.load(Ordering::Acquire) || self.events_closed.load(Ordering::Acquire) {
                return None;
            }
            self.diagnostics.record_worker_wake();
            self.poll();
            let control_pending = control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                false,
            );
            // Preserve queued New/Open/edit ordering before a callback-ready
            // continuation. No worker wait can strand project replacement.
            match requests.try_recv() {
                Ok(request) => return Some(request),
                Err(mpsc::TryRecvError::Disconnected) => return None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            if control_pending.recovery_ready {
                return Some(QueuedRequest::continuation(
                    Request::ContinueRecovery,
                    document_intent,
                ));
            }
            if let Some(request_id) = control_pending.editor_take {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginEditorRecording { request_id },
                    document_intent,
                ));
            }
            if let Some((gesture, synthesized)) = control_pending.gesture {
                let mut queued =
                    QueuedRequest::continuation(Request::device_gesture(gesture), document_intent);
                queued.suppress_request_complete = synthesized;
                return Some(queued);
            }
            if self
                .audio
                .as_mut()
                .is_some_and(|a| a.sampler_edit_ready().is_some())
            {
                return Some(QueuedRequest::continuation(
                    Request::ContinueSamplerEdit,
                    document_intent,
                ));
            }
            if self
                .audio
                .as_ref()
                .and_then(|audio| audio.plugin_state_restore_ready())
                .is_some_and(|restore_context| {
                    !(device_gesture_active || tuning_gesture_active)
                        || restore_context.project_generation != context.project_generation
                })
            {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginStateRestore,
                    document_intent,
                ));
            }
            if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_editor_ready())
            {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginEditor,
                    document_intent,
                ));
            }
            if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_parameters_ready())
            {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginParameters,
                    document_intent,
                ));
            }
            if control_pending.editor_replay_ready {
                return Some(QueuedRequest::continuation(
                    Request::ContinueRetiringEditorReplay,
                    document_intent,
                ));
            }
            if self
                .audio
                .as_ref()
                .is_some_and(|audio| audio.plugin_parameter_conversion_ready())
            {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginParameterConversion,
                    document_intent,
                ));
            }
            if plugin_effect.is_some_and(|pending| {
                !pending.matches_context(context)
                    || pending.insertion.control.is_cancelled()
                    || (!device_gesture_active
                        && self.audio.as_mut().is_some_and(|audio| {
                            match pending.rebased_predecessor_ready(audio.as_mut()) {
                                Ok(ready) => ready && audio.plugin_effect_ready(),
                                Err(_) => true,
                            }
                        }))
            }) {
                return Some(QueuedRequest::continuation(
                    Request::ContinuePluginEffect,
                    document_intent,
                ));
            }
            if stopped_restore.is_some_and(|captured| {
                captured != context
                    || self
                        .audio
                        .as_ref()
                        .is_some_and(|audio| audio.stopped_playback_restore_ready())
            }) {
                return Some(QueuedRequest::continuation(
                    Request::ContinueStoppedPlaybackRestore,
                    document_intent,
                ));
            }
            // Idle only when no worker continuation, control lane or sink work
            // is pending; any of them restores the busy cadence at once.
            let audition = control_poll(
                self.audio
                    .as_mut()
                    .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                true,
            );
            let idle = !control_pending.pending
                && !audition.pending
                && plugin_effect.is_none()
                && stopped_restore.is_none()
                && !self.stopped_fence.active()
                && self.stalled_outcomes.is_empty()
                && self.audio.as_mut().is_none_or(|audio| audio.worker_idle());
            self.idle_polls = if idle {
                self.idle_polls.saturating_add(1)
            } else {
                0
            };
            let wait = poll_interval(self.idle_polls);
            #[cfg(test)]
            let wait = self
                .audio
                .as_mut()
                .map_or(wait, |audio| audio.test_poll_wait(wait));
            match requests.recv_timeout(wait) {
                Ok(request) => {
                    self.idle_polls = 0;
                    control_poll(
                        self.audio
                            .as_mut()
                            .map(|a| a.as_mut() as &mut dyn WorkerAudioSink),
                        false,
                    );
                    return Some(request);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn audio_none_bounded_backs_off_idle_polls() {
        let (event_tx, _event_rx) = mpsc::sync_channel(4);
        let (req_tx, req_rx) = mpsc::sync_channel(4);
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut events = WorkerEvents::new(event_tx, Arc::clone(&shutdown), None);
        let document_intent = Arc::new(AtomicU64::new(0));
        let mut recording_barrier = super::super::recording_barrier::State::default();
        let context = hex_engine::AudioSourceContext {
            project_generation: 1,
            editor_revision: 0,
        };

        // Disconnect the request sender after a short delay so `next_request`
        // completes at least two idle timeouts with `audio: None, bounded: true`.
        let dropper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(18));
            drop(req_tx);
        });
        let received = events.next_request_with_control_poll(
            ControlPollContext {
                requests: &req_rx,
                document_intent: &document_intent,
                recording_barrier: &mut recording_barrier,
                bounded: true,
                plugin_effect: None,
                device_gesture_active: false,
                tuning_gesture_active: false,
                device_insert: None,
                stopped_restore: None,
                context,
            },
            |_, _| ControlPoll::default(),
        );
        dropper.join().unwrap();
        assert!(received.is_none());
        assert!(
            events.idle_polls >= 1,
            "audio: None with bounded: true must increment idle_polls instead of spinning at 200 Hz, got {}",
            events.idle_polls
        );
    }
}
