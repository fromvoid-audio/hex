//! Same loaded child across an acknowledged, serialized processing discontinuity.
//! This does not move an Audio Root, callback endpoint or old queue. The audio
//! owner must quiesce/return those actual carriers before constructing successors.
use super::*;

/// Actual configured child with processing stopped and its completed PCM prefix
/// acknowledged. No PCM exchange API is exposed until a matching resume ACK.
/// Original startup capture is historical. Explicit capture returns fresh bytes;
/// resume itself never recaptures or restores state. Component/controller/source
/// custody stays in the same lease.
pub struct Quiescent {
    pub(super) instance: Prepared,
    facts: Facts,
    capture_sequence: u64,
    flush_sequence: u64,
    reactivate_sequence: u64,
    restore_sequence: u64,
}
impl Prepared {
    /// Check the actual child and cancellation state before transferring this
    /// unique lease to a worker. This is not graph admission or a future-liveness
    /// guarantee; subsequent exchange failures remain terminal.
    pub fn validate_worker_transfer_on_control(&mut self) -> Result<()> {
        self.require_live_epoch()
    }
    pub(super) fn require_live_epoch(&mut self) -> Result<()> {
        if self.faulted || self.retired.is_some() {
            return Err(Error::Protocol("instance lease is retired or faulted"));
        }
        self.lease.cancellation.check()?;
        if self.lease.child.observe()?.is_some() {
            return Err(Error::Custody("native epoch owner already exited".into()));
        }
        Ok(())
    }
    /// Apply host input on the original enabled SDK processor while the
    /// transport is idle. Controller readback is acknowledged at the same
    /// completed PCM prefix. Only the serialized instance worker calls this.
    pub fn flush_idle_parameters_on_worker(
        &mut self,
        parameters: &crate::transport::Parameters,
    ) -> Result<protocol::FlushedParameters> {
        self.flush_idle_parameters(parameters, None)
    }

    /// Conditionally apply a nonempty parameter batch at this original
    /// worker's current PCM prefix. Newer editor admission or pending input
    /// returns a healthy conflict terminal, leaving the worker usable.
    pub fn flush_editor_parameters_on_worker(
        &mut self,
        parameters: &crate::transport::Parameters,
        expected_editor_admission: u64,
    ) -> Result<protocol::FlushedParameters> {
        if !protocol::valid_editor_flush_extent(parameters)
            || parameters.as_slice().iter().any(|point| point.frame != 0)
        {
            return Err(Error::Protocol("invalid guarded editor parameter flush"));
        }
        self.flush_idle_parameters(parameters, Some(expected_editor_admission))
    }

    fn flush_idle_parameters(
        &mut self,
        parameters: &crate::transport::Parameters,
        expected_editor_admission: Option<u64>,
    ) -> Result<protocol::FlushedParameters> {
        let result = (|| {
            let operation = self
                .idle_flush_sequence
                .checked_add(1)
                .ok_or(Error::Protocol("idle flush operation exhausted"))?;
            let values = self.exchange_parameter_flush(
                operation,
                parameters,
                expected_editor_admission,
                self.limits.exchange,
                || false,
            )?;
            self.idle_flush_sequence = operation;
            Ok(values)
        })();
        if result.is_err() {
            self.faulted = true;
            self.lease.cancel_native();
        }
        result
    }

    fn exchange_parameter_flush(
        &mut self,
        operation: u64,
        parameters: &crate::transport::Parameters,
        expected_editor_admission: Option<u64>,
        timeout: std::time::Duration,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> Result<protocol::FlushedParameters> {
        self.require_live_epoch()?;
        let request = match expected_editor_admission {
            Some(expected) => protocol::guarded_flush_request(
                &self.config,
                self.sequence,
                operation,
                parameters,
                expected,
            )?,
            None => protocol::flush_request(&self.config, self.sequence, operation, parameters)?,
        };
        let until = end_after(timeout)?;
        let token = self.lease.cancellation.clone();
        let mut check = || {
            token.check()?;
            if is_cancelled() {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        self.lease.channel.send(&request, until, &mut check)?;
        self.lease
            .channel
            .read(&mut self.packet, until, &mut check)?;
        if self.packet.magic() == b"HXVIER01" {
            return Err(Error::Worker(protocol::error(
                self.packet.body()?,
                self.config.binding,
            )?));
        }
        if self.packet.magic() != b"HXVIFL01" {
            return Err(Error::Protocol("missing parameter flush acknowledgement"));
        }
        let decode = if expected_editor_admission.is_some() {
            protocol::guarded_flushed_parameters
        } else {
            protocol::flushed_parameters
        };
        let values = decode(
            self.packet.body()?,
            &self.config,
            self.sequence,
            operation,
            parameters,
        )?;
        self.require_live_epoch()?;
        check()?;
        Ok(values)
    }

    pub(super) fn refuse_epoch_retained(self, cause: Error) -> PreparationFailure {
        PreparationFailure::native(cause, self.lease, self.limits.retirement)
    }
    /// Consume the unique serialized owner after its last completed exchange.
    /// Neither this I/O nor actual child retirement may run on callback.
    pub fn quiesce_on_control(self) -> Result<Quiescent> {
        self.quiesce_retained_on_control()
            .map_err(PreparationFailure::finish_on_control)
    }
    /// Failed discontinuity keeps the exact cancelled lease in existing failure
    /// custody. The caller must observe disposal independently before destroying
    /// that owner; neither the error nor Drop acknowledges Root/callback return.
    pub fn quiesce_retained_on_control(self) -> std::result::Result<Quiescent, PreparationFailure> {
        self.quiesce_retained(protocol::quiesce)
    }

    /// After the graph and callback return for stopped renewal, release any
    /// notes the isolated instance accepted before it quiesces.
    pub fn quiesce_for_stopped_restore_on_control(
        self,
    ) -> std::result::Result<Quiescent, PreparationFailure> {
        self.quiesce_retained(protocol::quiesce_for_stopped_restore)
    }

    fn quiesce_retained(
        mut self,
        encode: impl FnOnce(&Configuration, u64) -> Result<[u8; 64]>,
    ) -> std::result::Result<Quiescent, PreparationFailure> {
        let result = (|| {
            self.require_live_epoch()?;
            if self.live_capture.is_some()
                || self
                    .control
                    .as_deref()
                    .is_some_and(ControlClient::has_pending_live_capture)
            {
                return Err(Error::Protocol("native capture is still pending"));
            }
            if self.parameter_page.is_some()
                || self
                    .control
                    .as_deref()
                    .is_some_and(ControlClient::has_pending_controller_request)
            {
                return Err(Error::Protocol("controller page is still pending"));
            }
            let until = end_after(self.limits.startup)?;
            let token = self.lease.cancellation.clone();
            let request = encode(&self.config, self.sequence)?;
            self.lease
                .channel
                .send(&request, until, &mut || token.check())?;
            self.lease
                .channel
                .read(&mut self.packet, until, &mut || token.check())?;
            if self.packet.magic() == b"HXVIER01" {
                return Err(Error::Worker(protocol::error(
                    self.packet.body()?,
                    self.config.binding,
                )?));
            }
            if self.packet.magic() != b"HXVIQF04" {
                return Err(Error::Protocol("missing actual quiescent acknowledgement"));
            }
            let facts =
                protocol::quiescent_facts(self.packet.body()?, &self.config, self.sequence)?;
            self.packet.shrink_to_pcm();
            self.require_live_epoch()?;
            Ok(facts)
        })();
        match result {
            Ok(facts) => Ok(Quiescent {
                instance: self,
                facts,
                capture_sequence: 0,
                flush_sequence: 0,
                reactivate_sequence: 0,
                restore_sequence: 0,
            }),
            Err(cause) => Err(self.refuse_epoch_retained(cause)),
        }
    }
}
impl Quiescent {
    /// Negotiated discrete auxiliary stereo output layout preserved across epochs.
    pub fn discrete_aux_outputs_config(&self) -> Option<protocol::DiscreteAuxOutputConfig> {
        self.instance.discrete_aux_outputs_config()
    }

    /// Settle the opted-in latency request before the owner computes its next
    /// compensation layout. Bound repeated SDK invalidations on control.
    pub fn settle_latency_retained_on_control(
        mut self,
    ) -> std::result::Result<Self, PreparationFailure> {
        for _ in 0..2 {
            match self.poll_recovery_edits_on_control() {
                Ok(batch) if batch.pending_latency_restart.is_none() => return Ok(self),
                Ok(_) => self = self.reactivate_retained_on_control()?,
                Err(error) => return Err(self.instance.refuse_epoch_retained(error)),
            }
        }
        let error = match self.poll_recovery_edits_on_control() {
            Ok(batch) if batch.pending_latency_restart.is_none() => return Ok(self),
            Ok(_) => Error::Protocol("native latency keeps changing during reactivation"),
            Err(error) => error,
        };
        Err(self.instance.refuse_epoch_retained(error))
    }

    /// Deactivate/reactivate the same stopped component on its main lane, then
    /// refresh raw facts. This intentionally permits DSP history/tail reset;
    /// ordinary quiescence never does so. The caller must plan compensation
    /// from these new facts before resume/publication. No state is restored or
    /// captured, no buses/setup repeat, and processing remains stopped.
    /// Failure retains the exact original cancelled lease for disposal.
    pub fn reactivate_retained_on_control(
        mut self,
    ) -> std::result::Result<Self, PreparationFailure> {
        let result = (|| {
            self.instance.require_live_epoch()?;
            let operation = self
                .reactivate_sequence
                .checked_add(1)
                .ok_or(Error::Protocol("reactivation operation exhausted"))?;
            let request =
                protocol::reactivate(&self.instance.config, self.instance.sequence, operation)?;
            let until = end_after(self.instance.limits.startup)?;
            let token = self.instance.lease.cancellation.clone();
            self.instance
                .lease
                .channel
                .send(&request, until, &mut || token.check())?;
            self.instance
                .lease
                .channel
                .read(&mut self.instance.packet, until, &mut || token.check())?;
            if self.instance.packet.magic() == b"HXVIER01" {
                return Err(Error::Worker(protocol::error(
                    self.instance.packet.body()?,
                    self.instance.config.binding,
                )?));
            }
            if self.instance.packet.magic() != b"HXVIAR03" {
                return Err(Error::Protocol(
                    "missing component reactivation acknowledgement",
                ));
            }
            let facts = protocol::reactivated_facts(
                self.instance.packet.body()?,
                &self.instance.config,
                self.instance.sequence,
                operation,
            )?;
            self.instance.packet.shrink_to_pcm();
            self.instance.require_live_epoch()?;
            self.facts = facts;
            self.reactivate_sequence = operation;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(self),
            Err(cause) => Err(self.instance.refuse_epoch_retained(cause)),
        }
    }
    /// Capture component/controller on the helper control lane while the same
    /// actual processor is quiescent. A successful reply grants neither resume
    /// nor publication; startup/canonical envelopes are not replaced. Failure
    /// retains the cancelled original lease for independent disposal, so callers
    /// must keep their last confirmed state and never substitute defaults.
    /// Flush admitted parameter edits first. An edit admitted during this SDK
    /// read refuses its staged snapshot through that same failure custody;
    /// capture never invents a processing/flush call to accept changed state.
    pub fn capture_state_retained_on_control(
        self,
    ) -> std::result::Result<(Self, NativeDeviceState), PreparationFailure> {
        self.capture_state_retained_while_on_control(|| false)
    }

    /// Same exact capture with caller intent cancellation checked in the
    /// existing bounded socket loop. Cancellation retires this original lease;
    /// the predicate owns no helper/endpoint and starts no second waiter.
    /// A capture refusal is terminal here, as for every failure;
    /// callers that keep the plugin running use the refusal-aware capture.
    pub fn capture_state_retained_while_on_control(
        self,
        is_cancelled: impl FnMut() -> bool,
    ) -> std::result::Result<(Self, NativeDeviceState), PreparationFailure> {
        match self.capture_state_or_refusal_retained_while_on_control(is_cancelled)? {
            (stopped, Ok(state)) => Ok((stopped, state)),
            (stopped, Err(refusal)) => Err(stopped
                .instance
                .refuse_epoch_retained(Error::CaptureRefused(refusal))),
        }
    }

    /// Same exact capture, except that a valid helper refusal (state exceeds
    /// the saved profile, or edits kept arriving) is returned with this same
    /// quiescent epoch: nothing was captured, and the caller may capture again,
    /// flush or resume. A malformed or mismatched refusal and every other
    /// failure keep the terminal retained-failure custody described above.
    pub fn capture_state_or_refusal_retained_while_on_control(
        mut self,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> std::result::Result<
        (
            Self,
            std::result::Result<NativeDeviceState, protocol::StateCaptureRefusal>,
        ),
        PreparationFailure,
    > {
        let result = (|| {
            self.instance.require_live_epoch()?;
            let operation = self
                .capture_sequence
                .checked_add(1)
                .ok_or(Error::Protocol("capture operation exhausted"))?;
            let request = protocol::capture_request(
                &self.instance.config,
                self.instance.sequence,
                operation,
            )?;
            let until = end_after(self.instance.limits.startup)?;
            let token = self.instance.lease.cancellation.clone();
            let mut check = || {
                token.check()?;
                if is_cancelled() {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            };
            self.instance
                .lease
                .channel
                .send(&request, until, &mut check)?;
            self.instance
                .lease
                .channel
                .read(&mut self.instance.packet, until, &mut check)?;
            if self.instance.packet.magic() == b"HXVIER01" {
                return Err(Error::Worker(protocol::error(
                    self.instance.packet.body()?,
                    self.instance.config.binding,
                )?));
            }
            let state = if self.instance.packet.magic() == protocol::CAPTURE_REFUSAL_MAGIC {
                Err(protocol::capture_refusal(
                    self.instance.packet.body()?,
                    &self.instance.config,
                    self.instance.sequence,
                    operation,
                )?)
            } else if self.instance.packet.magic() == b"HXVICS02" {
                Ok(protocol::captured_state(
                    self.instance.packet.body()?,
                    &self.instance.config,
                    self.instance.sequence,
                    operation,
                )?)
            } else {
                self.instance.packet.shrink_to_pcm();
                return Err(Error::Protocol("missing actual capture acknowledgement"));
            };
            self.instance.packet.shrink_to_pcm();
            self.instance.require_live_epoch()?;
            check()?;
            self.capture_sequence = operation;
            Ok(state)
        })();
        match result {
            Ok(state) => Ok((self, state)),
            Err(cause) => Err(self.instance.refuse_epoch_retained(cause)),
        }
    }
    /// Flush zero-frame parameter changes on the original stopped SDK worker,
    /// then acknowledge actual controller readback on its main lane. No audio
    /// buffers, callback reentry, PCM prefix advance or canonical mutation occurs.
    /// Any refusal keeps the cancelled original lease in existing failure custody.
    pub fn flush_parameters_retained_on_control(
        self,
        parameters: &crate::transport::Parameters,
    ) -> std::result::Result<(Self, protocol::FlushedParameters), PreparationFailure> {
        self.flush_parameters_retained_while_on_control(parameters, || false)
    }
    /// Caller intent cancellation uses the same bounded channel loop. A late
    /// cancellation retires this actual source; it does not pretend to undo DSP.
    pub fn flush_parameters_retained_while_on_control(
        mut self,
        parameters: &crate::transport::Parameters,
        is_cancelled: impl FnMut() -> bool,
    ) -> std::result::Result<(Self, protocol::FlushedParameters), PreparationFailure> {
        let result = (|| {
            let operation = self
                .flush_sequence
                .checked_add(1)
                .ok_or(Error::Protocol("flush operation exhausted"))?;
            let values = self.instance.exchange_parameter_flush(
                operation,
                parameters,
                None,
                self.instance.limits.startup,
                is_cancelled,
            )?;
            self.flush_sequence = operation;
            Ok(values)
        })();
        match result {
            Ok(values) => Ok((self, values)),
            Err(cause) => Err(self.instance.refuse_epoch_retained(cause)),
        }
    }
    pub fn facts(&self) -> Facts {
        self.facts
    }
    pub fn event_input_channels(&self) -> u8 {
        self.instance.ready.event_input_channels
    }
    pub fn configuration(&self) -> &Configuration {
        &self.instance.config
    }
    /// Restore a validated canonical state envelope on this stopped scratch
    /// helper without restarting the child process. Refusal or cancellation
    /// retains the cancelled lease in `PreparationFailure` for disposal.
    pub fn restore_state_retained_while_on_control(
        mut self,
        state: NativeDeviceState,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> std::result::Result<Self, PreparationFailure> {
        let result = (|| {
            if is_cancelled() {
                return Err(Error::Cancelled);
            }
            self.instance.require_live_epoch()?;
            if self.instance.parameter_page.is_some()
                || self.instance.has_pending_control_controller_on_control()
            {
                return Err(Error::Protocol("controller page is still pending"));
            }
            let operation = self
                .restore_sequence
                .checked_add(1)
                .ok_or(Error::Protocol("restore operation exhausted"))?;
            let request = protocol::restore_state_request(
                &self.instance.config,
                self.instance.sequence,
                operation,
                &state,
            )?;
            let mut next_config = self.instance.config.clone();
            next_config.restore = Some(state);
            let until = end_after(self.instance.limits.startup)?;
            let token = self.instance.lease.cancellation.clone();
            let mut check = || {
                token.check()?;
                if is_cancelled() {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            };
            self.instance
                .lease
                .channel
                .send(&request, until, &mut check)?;
            self.instance
                .lease
                .channel
                .read(&mut self.instance.packet, until, &mut check)?;
            if self.instance.packet.magic() == b"HXVIER01" {
                return Err(Error::Worker(protocol::error(
                    self.instance.packet.body()?,
                    self.instance.config.binding,
                )?));
            }
            if self.instance.packet.magic() != b"HXVIWR01" {
                self.instance.packet.shrink_to_pcm();
                return Err(Error::Protocol("missing quiescent restore acknowledgement"));
            }
            let facts = protocol::restored_facts(
                self.instance.packet.body()?,
                &next_config,
                self.instance.sequence,
                operation,
            )?;
            self.instance.packet.shrink_to_pcm();
            self.instance.require_live_epoch()?;
            check()?;
            Ok((next_config, facts, operation))
        })();
        match result {
            Ok((next_config, facts, operation)) => {
                self.instance.config = next_config;
                self.instance.authored_parameter_metadata = None;
                self.instance.ready.algorithmic_latency_frames = facts.algorithmic_latency_frames;
                self.instance.ready.tail_frames = facts.tail_frames;
                self.instance.ready.restored = facts.restored;
                self.facts = facts;
                self.restore_sequence = operation;
                Ok(self)
            }
            Err(cause) => Err(self.instance.refuse_epoch_retained(cause)),
        }
    }
    /// Same retained native backing while processing is quiescent. Old copied
    /// callback/worker queues belong to their separate joining control owner.
    pub fn retained_storage_on_control(&self) -> Option<PreparedStorage> {
        self.instance.retained_storage_on_control()
    }
    /// Preserve this exact cancelled lease for independent disposal observation.
    /// This is not return of any callback or graph that previously referenced it.
    pub fn cancel_retained_on_control(self) -> PreparationFailure {
        self.instance.cancel_retained_on_control()
    }
    /// Cumulative actual completed blocks, not a graph or callback acceptance.
    pub fn completed_blocks(&self) -> u64 {
        self.instance.sequence
    }
    pub fn cancellation_on_control(&self) -> Cancellation {
        self.instance.cancellation_on_control()
    }
    pub fn child_id_on_control(&self) -> Option<u32> {
        self.instance.child_id_on_control()
    }
    /// Normal final retirement can also consume the stopped instance directly.
    pub fn retire_on_control(mut self) -> Result<Retirement> {
        self.instance.stop_and_reap_on_control()
    }
    pub fn cancel_and_reap_on_control(mut self) -> Result<Retirement> {
        self.instance.cancel_and_reap_on_control()
    }
    /// New binding is only a request. Actual same-thread restart and the exact
    /// native ACK must succeed before the returned owner may exchange PCM.
    /// Source/rate/buses/quantum and cumulative sequence remain unchanged.
    pub fn resume_on_control(
        self,
        next: Binding,
        presentation: Option<PresentationLatency>,
    ) -> Result<Prepared> {
        self.resume_retained_on_control(next, presentation)
            .map_err(PreparationFailure::finish_on_control)
    }
    /// Same actual resumed ACK as the joined form. Every refusal retains the
    /// original cancelled lease in PreparationFailure for control-side polling;
    /// it cannot yield another Quiescent or a reusable Prepared instance.
    pub fn resume_retained_on_control(
        self,
        next: Binding,
        presentation: impl Into<protocol::PresentationPlan>,
    ) -> std::result::Result<Prepared, PreparationFailure> {
        self.resume_retained_while_on_control(next, presentation.into(), || false)
    }
    /// Joined completion that also checks the private export's cancellation
    /// during existing bounded I/O waits. Refusal retains the same native lease.
    pub fn resume_with_plan_while_on_control(
        self,
        next: Binding,
        presentation: protocol::PresentationPlan,
        is_cancelled: impl FnMut() -> bool,
    ) -> Result<Prepared> {
        self.resume_retained_while_on_control(next, presentation, is_cancelled)
            .map_err(PreparationFailure::finish_on_control)
    }
    fn resume_retained_while_on_control(
        mut self,
        next: Binding,
        presentation: protocol::PresentationPlan,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> std::result::Result<Prepared, PreparationFailure> {
        let result = (|| {
            if is_cancelled() {
                return Err(Error::Cancelled);
            }
            self.instance.require_live_epoch()?;
            if self.instance.parameter_page.is_some()
                || self.instance.has_pending_control_controller_on_control()
            {
                return Err(Error::Protocol("controller page is still pending"));
            }
            presentation.expected(self.facts.presentation_available)?;
            let request = protocol::resume_request(&self.instance.config, next, presentation)?;
            let mut config = self.instance.config.clone();
            config.binding = next;
            let until = end_after(self.instance.limits.startup)?;
            let token = self.instance.lease.cancellation.clone();
            let mut check = || {
                token.check()?;
                if is_cancelled() {
                    Err(Error::Cancelled)
                } else {
                    Ok(())
                }
            };
            self.instance
                .lease
                .channel
                .send(&request, until, &mut check)?;
            self.instance
                .lease
                .channel
                .read(&mut self.instance.packet, until, &mut check)?;
            if self.instance.packet.magic() == b"HXVIER01" {
                // A refusal can precede binding installation or follow restart.
                // Either actual stamped error is terminal, never resume proof.
                let body = self.instance.packet.body()?;
                let code = protocol::error(body, config.binding)
                    .or_else(|_| protocol::error(body, self.instance.config.binding))?;
                return Err(Error::Worker(code));
            }
            if self.instance.packet.magic() != b"HXVIRR04" {
                return Err(Error::Protocol("missing actual resumed acknowledgement"));
            }
            let applied = protocol::resumed(
                self.instance.packet.body()?,
                &config,
                self.instance.sequence,
                self.facts,
                presentation,
            )?;
            self.instance.packet.shrink_to_pcm();
            self.instance.require_live_epoch()?;
            Ok((config, applied))
        })();
        match result {
            Ok((config, applied)) => {
                if let Some(control) = self.instance.control.as_mut() {
                    control.sync_after_resume(config.binding, self.instance.sequence);
                }
                self.instance.config = config;
                self.instance.ready.algorithmic_latency_frames =
                    self.facts.algorithmic_latency_frames;
                self.instance.ready.tail_frames = self.facts.tail_frames;
                self.instance.ready.presentation = applied;
                Ok(self.instance)
            }
            Err(cause) => Err(self.instance.refuse_epoch_retained(cause)),
        }
    }
}
