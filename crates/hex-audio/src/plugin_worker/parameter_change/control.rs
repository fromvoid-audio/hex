//! Control-side `NativeWorker` parameter-change admission, polling, and withdrawal.
use super::*;

impl NativeWorker {
    /// Drain the exact admitted input after its original worker has stopped.
    /// A queued idle operation is flushed by joining control on the healthy
    /// original source. Other queued live operations remain withdrawn. No
    /// callback, PCM prefix or transport is restarted by this control I/O.
    /// This reports SDK processing only, not delivery or canonical acceptance.
    pub fn drain_stopped_parameter_change_on_control(
        &mut self,
        request: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerParameterProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_parameter_change_source(request)
            .map_err(NativeControlError::failed)?;
        if self.retirement_requested
            || self.transport_is_live_on_control()
            || !self.retains_original_source_on_control()
        {
            return Err(NativeControlError::failed(
                "native stopped parameter source differs",
            ));
        }
        {
            let mailbox = match self.reaper.completed.capture.try_lock() {
                Ok(mailbox) => mailbox,
                Err(TryLockError::WouldBlock) => return Ok(NativeWorkerParameterProgress::Pending),
                Err(TryLockError::Poisoned(_)) => {
                    return Err(NativeControlError::failed(
                        "native parameter mailbox failed",
                    ));
                }
            };
            if !mailbox.parameter_change.matches(request) {
                return Err(NativeControlError::failed(
                    "native parameter input operation differs",
                ));
            }
        }
        if self
            .reaper
            .join
            .as_ref()
            .is_some_and(|join| !join.is_finished())
        {
            return Ok(NativeWorkerParameterProgress::Pending);
        }
        let joined = self.reaper.join_on_control();
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native parameter owner missing"))?;
        if joined.is_ok()
            && state.native_error.is_none()
            && let Err(error) = state.advance_idle_parameter_change(&self.reaper.completed)
        {
            state.native_error = Some(error);
        }
        let healthy = joined.is_ok()
            && state.native_error.is_none()
            && matches!(state.processor, Some(Processor::Native(_)));
        let mut mailbox = match self.reaper.completed.capture.try_lock() {
            Ok(mailbox) => mailbox,
            Err(TryLockError::WouldBlock) => return Ok(NativeWorkerParameterProgress::Pending),
            Err(TryLockError::Poisoned(_)) => {
                return Err(NativeControlError::failed(
                    "native parameter mailbox failed",
                ));
            }
        };
        let slot = &mut mailbox.parameter_change;
        if !slot.matches(request) {
            return Err(NativeControlError::failed(
                "native parameter input operation differs",
            ));
        }
        let terminal = if !healthy {
            None
        } else {
            match slot.phase {
                Phase::Queued if slot.intent == Intent::Idle => {
                    return Ok(NativeWorkerParameterProgress::Pending);
                }
                Phase::Queued => Some(Terminal::Withdrawn),
                Phase::Complete => slot.result,
                Phase::InFlight if state.parameter_change.ordinal == Some(request.ordinal) => {
                    state.parameter_change.result
                }
                _ => None,
            }
        };
        if healthy && terminal.is_none() {
            // An unexplained missing receipt is not a terminal. Keep the
            // original owner and fence intact for explicit fault recovery.
            return Err(NativeControlError::failed(
                "native parameter input terminal missing",
            ));
        }
        slot.last_processed = None;
        slot.last_idle_flush = None;
        slot.phase = Phase::Idle;
        slot.result = None;
        if state.parameter_change.ordinal == Some(request.ordinal) {
            state.parameter_change = Work::default();
        }
        self.reaper
            .completed
            .parameter_change_requested
            .store(false, Release);
        self.reaper
            .completed
            .idle_parameter_change_requested
            .store(false, Release);
        Ok(match terminal {
            Some(Terminal::Processed(value)) => NativeWorkerParameterProgress::Processed(value),
            Some(Terminal::Flushed) => NativeWorkerParameterProgress::Flushed,
            Some(Terminal::Released {
                sequence,
                first_frame,
            }) => NativeWorkerParameterProgress::Released {
                sequence,
                first_frame,
            },
            Some(Terminal::Refused) => NativeWorkerParameterProgress::Refused,
            Some(Terminal::Withdrawn) => NativeWorkerParameterProgress::Withdrawn,
            None => NativeWorkerParameterProgress::Failed,
        })
    }

    pub(crate) fn parameter_change_pending_on_control(
        &self,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mailbox = match self.reaper.completed.capture.try_lock() {
            Ok(mailbox) => mailbox,
            Err(TryLockError::WouldBlock) => return Err(NativeControlError::ParameterMailboxBusy),
            Err(TryLockError::Poisoned(_)) => {
                return Err(NativeControlError::failed(
                    "native parameter mailbox failed",
                ));
            }
        };
        Ok(mailbox.parameter_change.phase != Phase::Idle)
    }
    /// Queue one point at offset zero of the next actual accepted PCM quantum.
    /// Admission does no SDK/socket I/O; invalid/full/busy refusal preserves the
    /// prior request and source. The caller must first validate current SDK
    /// metadata/writability. Native SDK validation remains authoritative.
    /// Stopped owners use the existing actual quiescent flush contract instead;
    /// this operation never manufactures PCM or revives a stopped transport.
    pub fn begin_parameter_change_on_control(
        &mut self,
        id: u32,
        normalized: f64,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.begin_parameter_change(id, normalized, false)
    }

    pub(crate) fn begin_parameter_change(
        &mut self,
        id: u32,
        normalized: f64,
        idle: bool,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        if idle && !self.transport_is_live_on_control() {
            self.prepare_stopped_capture()?;
        }
        self.queue_parameter_change(
            id,
            normalized,
            if idle { Intent::Idle } else { Intent::Point },
        )
    }

    /// Begin one live manual hold on a target in this worker's authored program.
    /// Keep this operation token after observing its successful terminal. It
    /// also names the hold for all updates and for the explicit release. A
    /// caller must release a successful hold or retire its original source.
    pub fn hold_parameter_on_control(
        &mut self,
        id: u32,
        normalized: f64,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.parameter_hold_on_control(NativeParameterHold::Begin { id, normalized })
    }

    pub fn update_held_parameter_on_control(
        &mut self,
        hold: &NativeWorkerParameterChange,
        normalized: f64,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.parameter_hold_on_control(NativeParameterHold::Change { hold, normalized })
    }

    pub fn release_held_parameter_on_control(
        &mut self,
        hold: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.parameter_hold_on_control(NativeParameterHold::Release { hold })
    }

    pub(crate) fn parameter_hold_on_control(
        &mut self,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.parameter_hold_with_before(command, false, |_| Ok(()))
            .map(|(request, ())| request)
    }

    pub(crate) fn parameter_hold_with_before<T>(
        &mut self,
        command: NativeParameterHold<'_>,
        require_arrangement_origin: bool,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let (id, normalized, intent) = match command {
            NativeParameterHold::Begin { id, normalized } => (id, normalized, Intent::Hold),
            NativeParameterHold::Change { hold, normalized } => {
                self.require_parameter_change_source(hold)
                    .map_err(NativeControlError::failed)?;
                let id = hold.hold_id.ok_or_else(|| {
                    NativeControlError::failed("native parameter token does not own a hold")
                })?;
                (id, normalized, Intent::Update(hold.ordinal))
            }
            NativeParameterHold::Release { hold } => {
                self.require_parameter_change_source(hold)
                    .map_err(NativeControlError::failed)?;
                let id = hold.hold_id.ok_or_else(|| {
                    NativeControlError::failed("native parameter token does not own a hold")
                })?;
                (id, 0.0, Intent::Release(hold.ordinal))
            }
            NativeParameterHold::RestoreAndRelease { hold, normalized } => {
                self.require_parameter_change_source(hold)
                    .map_err(NativeControlError::failed)?;
                let id = hold.hold_id.ok_or_else(|| {
                    NativeControlError::failed("native parameter token does not own a hold")
                })?;
                (id, normalized, Intent::RestoreAndRelease(hold.ordinal))
            }
        };
        self.queue_parameter_change_with_before(
            id,
            normalized,
            intent,
            require_arrangement_origin,
            before_publish,
        )
    }

    pub(crate) fn parameter_change_with_before<T>(
        &mut self,
        id: u32,
        normalized: f64,
        require_arrangement_origin: bool,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.queue_parameter_change_with_before(
            id,
            normalized,
            Intent::Point,
            require_arrangement_origin,
            before_publish,
        )
    }

    fn queue_parameter_change(
        &mut self,
        id: u32,
        normalized: f64,
        intent: Intent,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.queue_parameter_change_with_before(id, normalized, intent, false, |_| Ok(()))
            .map(|(request, ())| request)
    }

    /// Reserve copied control data while the exact request is still private.
    /// Refusal leaves the slot/ordinal intact. After this hook succeeds, queue
    /// publication cannot fail and carries both handles through late close.
    /// Origin-required input retains the queued slot until an accepted PCM
    /// request has a real compensated Arrangement origin.
    fn queue_parameter_change_with_before<T>(
        &mut self,
        id: u32,
        normalized: f64,
        intent: Intent,
        require_arrangement_origin: bool,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let point = ParameterPoint {
            frame: 0,
            id,
            normalized,
        };
        Parameters::default()
            .push(point)
            .map_err(|_| NativeControlError::failed("invalid native parameter input"))?;
        if self.retirement_requested
            || !self.retains_original_source_on_control()
            || (!self.transport_is_live_on_control()
                && (intent != Intent::Idle
                    || self.reaper.join.is_some()
                    || self.reaper.worker.is_none()))
        {
            return Err(NativeControlError::failed(
                "native parameter source is not live",
            ));
        }
        let mut mailbox = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|_| NativeControlError::ParameterMailboxBusy)?;
        if mailbox.controller.guarded_write_pending() {
            return Err(NativeControlError::failed(
                "native guarded editor write is pending",
            ));
        }
        let slot = &mut mailbox.parameter_change;
        if slot.pending() {
            return Err(NativeControlError::failed(
                "native parameter input is already pending",
            ));
        }
        let ordinal_key = slot.next_ordinal().map_err(NativeControlError::failed)?;
        let ordinal = ordinal_key.get();
        // A stopped idle flush retains the quiescent source after revocation;
        // its revoked endpoint cannot take part in a callback handoff.
        let admission = if intent == Intent::Idle && !self.transport_is_live_on_control() {
            None
        } else {
            Some(
                self.reaper
                    .control
                    .reserve_parameter_input_on_control(ordinal_key)
                    .map_err(|fault| match fault {
                        Fault::Saturated => NativeControlError::ParameterMailboxBusy,
                        Fault::Revoked => {
                            NativeControlError::failed("native parameter source is not live")
                        }
                        Fault::Exhausted => {
                            NativeControlError::failed("native parameter input ordinal exhausted")
                        }
                        _ => {
                            NativeControlError::failed("native parameter input generation differs")
                        }
                    })?,
            )
        };
        let request = NativeWorkerParameterChange {
            source: Arc::downgrade(&self.reaper.completed),
            binding: self.binding,
            ordinal,
            parameter: id,
            pcm_delivery: matches!(
                intent,
                Intent::Point
                    | Intent::Hold
                    | Intent::Update(_)
                    | Intent::Release(_)
                    | Intent::RestoreAndRelease(_)
            ),
            hold_id: (intent == Intent::Hold).then_some(id),
        };
        let reserved = before_publish(&request)?;
        slot.ordinal = ordinal;
        slot.point = point;
        slot.intent = intent;
        slot.require_arrangement_origin = require_arrangement_origin;
        slot.phase = Phase::Queued;
        slot.result = None;
        if let Some(admission) = admission {
            admission.publish();
        }
        self.reaper
            .completed
            .parameter_change_requested
            .store(true, Release);
        if intent == Intent::Idle {
            self.reaper
                .completed
                .idle_parameter_change_requested
                .store(true, Release);
            self.reaper.wake_worker();
        }
        Ok((request, reserved))
    }

    /// Withdraw only an exact queued operation. False means it already crossed
    /// into processing or has a terminal to consume; callers must observe that
    /// actual result, not pretend an admitted mutation was cancelled.
    pub fn withdraw_parameter_change_on_control(
        &mut self,
        request: &NativeWorkerParameterChange,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_parameter_change_source(request)
            .map_err(NativeControlError::failed)?;
        let mut mailbox = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|_| NativeControlError::ParameterMailboxBusy)?;
        let slot = &mut mailbox.parameter_change;
        if !slot.matches(request) {
            return Err(NativeControlError::failed(
                "native parameter input operation differs",
            ));
        }
        if !self.transport_is_live_on_control() && slot.intent != Intent::Idle {
            return Ok(false);
        }
        if slot.phase != Phase::Queued {
            return Ok(false);
        }
        slot.phase = Phase::Complete;
        slot.result = Some(Terminal::Withdrawn);
        self.reaper
            .completed
            .parameter_change_requested
            .store(false, Release);
        self.reaper
            .completed
            .idle_parameter_change_requested
            .store(false, Release);
        Ok(true)
    }
    /// Consume the exact result once. Revocation returns Failed without consuming
    /// the token; its owner must then drain the stopped input before quiescence.
    /// Foreign/old tokens cannot consume another request's result.
    pub fn poll_parameter_change_on_control(
        &mut self,
        request: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerParameterProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        self.require_parameter_change_source(request)
            .map_err(NativeControlError::failed)?;
        let mut mailbox = match self.reaper.completed.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(NativeWorkerParameterProgress::Pending),
            Err(TryLockError::Poisoned(_)) => {
                return Err(NativeControlError::failed(
                    "native parameter mailbox failed",
                ));
            }
        };
        let slot = &mut mailbox.parameter_change;
        if !slot.matches(request) {
            return Err(NativeControlError::failed(
                "native parameter input operation differs",
            ));
        }
        if !self.transport_is_live_on_control() {
            return Ok(NativeWorkerParameterProgress::Failed);
        }
        if slot.phase != Phase::Complete {
            return Ok(NativeWorkerParameterProgress::Pending);
        }
        let result = slot
            .result
            .ok_or_else(|| NativeControlError::failed("native parameter input terminal missing"))?;
        slot.last_processed = matches!(result, Terminal::Processed(_)).then_some(request.ordinal);
        slot.last_idle_flush = matches!(result, Terminal::Flushed).then_some(request.ordinal);
        slot.phase = Phase::Idle;
        slot.result = None;
        Ok(match result {
            Terminal::Processed(value) => NativeWorkerParameterProgress::Processed(value),
            Terminal::Flushed => NativeWorkerParameterProgress::Flushed,
            Terminal::Released {
                sequence,
                first_frame,
            } => NativeWorkerParameterProgress::Released {
                sequence,
                first_frame,
            },
            Terminal::Refused => NativeWorkerParameterProgress::Refused,
            Terminal::Withdrawn => NativeWorkerParameterProgress::Withdrawn,
        })
    }
    pub(in crate::plugin_worker) fn require_parameter_change_source(
        &self,
        request: &NativeWorkerParameterChange,
    ) -> Result<(), &'static str> {
        if request.binding != self.binding
            || request.source.as_ptr() != Arc::as_ptr(&self.reaper.completed)
        {
            return Err("native parameter input source differs");
        }
        Ok(())
    }
}
