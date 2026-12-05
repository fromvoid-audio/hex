//! One requested edit-receipt read in the original completion allocation.
//! No callback lock, shared allocation, native owner or socket reader is added.
use super::*;
use hex_plugin_host::{
    Error,
    protocol::{ParameterEdits, RecoveryEdits},
};
use std::sync::TryLockError;

/// Result of recovering an already-admitted read on the joined original worker.
/// Strictly control-side; never constructed or dropped on the audio callback.
pub enum StoppedEditProgress {
    Pending,
    Completed(Box<RecoveryEdits>),
}

#[derive(Default)]
pub(super) struct Work {
    result: Option<RecoveryEdits>,
}
impl Work {
    pub(super) fn has_result(&self) -> bool {
        self.result.is_some()
    }
}

pub(super) struct EditRead {
    recovery: bool,
    pub(super) flush_idle: bool,
}

impl State {
    pub(super) fn pending_edit_read(&self, signal: &Signal) -> Result<Option<EditRead>, Error> {
        let slot = match signal.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => {
                return Err(Error::Protocol("native edit mailbox failed"));
            }
        };
        if !slot.edits_pending {
            return Err(Error::Protocol("native edit request changed"));
        }
        Ok(Some(EditRead {
            recovery: slot.recovery_edits,
            flush_idle: slot.flush_idle_edits,
        }))
    }

    pub(super) fn advance_parameter_edits(&mut self, signal: &Signal) -> Result<(), Error> {
        self.advance_parameter_edits_selected(signal, None)
    }

    pub(super) fn advance_parameter_edits_selected(
        &mut self,
        signal: &Signal,
        read: Option<EditRead>,
    ) -> Result<(), Error> {
        if !signal.edits_requested.load(Acquire) {
            return Ok(());
        }
        if self.edits.result.is_none() {
            let read = match read {
                Some(read) => Some(read),
                None => self.pending_edit_read(signal)?,
            };
            let Some(EditRead {
                recovery,
                flush_idle,
            }) = read
            else {
                return Ok(());
            };
            let Some(Processor::Native(instance)) = self.processor.as_mut() else {
                return Err(Error::Protocol("native edit source missing"));
            };
            self.edits.result = Some(if flush_idle {
                instance.service_idle_editor_edits_on_worker()?
            } else if recovery {
                instance.poll_recovery_edits_on_worker()?
            } else {
                RecoveryEdits {
                    edits: instance.poll_parameter_edits_on_worker()?,
                    pending_latency_restart: None,
                }
            });
        }
        let mut slot = match signal.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => {
                return Err(Error::Protocol("native edit mailbox failed"));
            }
        };
        if !slot.edits_pending || slot.edits_result.is_some() {
            return Err(Error::Protocol("native edit result changed"));
        }
        slot.edits_result = self.edits.result.take();
        slot.edits_pending = false;
        signal.edits_requested.store(false, Release);
        Ok(())
    }
}
impl NativeWorker {
    pub(crate) fn edit_read_mode_on_control(
        &self,
    ) -> Result<Option<bool>, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let slot = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => NativeControlError::EditObservationBusy,
                TryLockError::Poisoned(_) => {
                    NativeControlError::failed("native edit mailbox failed")
                }
            })?;
        Ok((slot.edits_pending || slot.edits_result.is_some()).then_some(slot.recovery_edits))
    }
    /// Read one additional bounded batch only after this stopped original
    /// worker has observed its producer's seal. Earlier admitted reads must
    /// be consumed first; a failure remains attached to the worker.
    pub fn poll_sealed_edits_on_control(
        &mut self,
    ) -> Result<RecoveryEdits, crate::prepared::NativeControlError> {
        if self.retirement_requested
            || self.transport_is_live_on_control()
            || !self.retains_original_source_on_control()
            || !self.editor_edits_sealed
        {
            return Err(crate::prepared::NativeControlError::failed(
                "native editor source is not sealed",
            ));
        }
        self.read_joined_idle_edits()
    }

    /// Apply one batch on the still-owned SDK instance after its Rust
    /// transport has returned. The caller owns the exact idle project fence.
    pub(crate) fn poll_joined_idle_edits_on_control(
        &mut self,
    ) -> Result<RecoveryEdits, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        if self.retirement_requested
            || self.transport_is_live_on_control()
            || !self.retains_original_source_on_control()
            || self.editor_edits_sealed
        {
            return Err(NativeControlError::failed(
                "native stopped edit source differs",
            ));
        }
        if self
            .reaper
            .join
            .as_ref()
            .is_some_and(|join| !join.is_finished())
        {
            return Err(NativeControlError::PreparationBusy);
        }
        self.reaper
            .join_on_control()
            .map_err(|_| NativeControlError::failed("native stopped edit worker failed"))?;
        self.restore_control_client_into_joined_state();
        self.read_joined_idle_edits()
    }

    fn read_joined_idle_edits(
        &mut self,
    ) -> Result<RecoveryEdits, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let slot = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => NativeControlError::EditObservationBusy,
                TryLockError::Poisoned(_) => {
                    NativeControlError::failed("native edit mailbox failed")
                }
            })?;
        if slot.edits_pending || slot.edits_result.is_some() {
            return Err(NativeControlError::failed("native prior edit read remains"));
        }
        if self.reaper.completed.capture_requested.load(Acquire)
            || self.reaper.completed.controller_requested.load(Acquire)
            || self
                .reaper
                .completed
                .parameter_change_requested
                .load(Acquire)
        {
            return Err(NativeControlError::StoppedControlBusy);
        }
        drop(slot);
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native stopped edit owner missing"))?;
        if state.native_error.is_some() || state.edits.result.is_some() {
            return Err(NativeControlError::failed(
                "native stopped edit source failed",
            ));
        }
        let Some(Processor::Native(instance)) = state.processor.as_mut() else {
            return Err(NativeControlError::failed(
                "native stopped edit source failed",
            ));
        };
        if state.capture.is_in_flight()
            || state.controller.is_in_flight()
            || instance.has_pending_control_capture_on_control()
            || instance.has_pending_control_controller_on_control()
        {
            return Err(NativeControlError::StoppedControlBusy);
        }
        match instance.service_idle_editor_edits_on_worker() {
            Ok(result) => Ok(result),
            Err(error) => {
                state.native_error = Some(error);
                Err(NativeControlError::failed(
                    "native stopped edit read failed",
                ))
            }
        }
    }

    /// Recover one previously admitted edit read after transport revocation.
    /// This never starts a fresh read, revives playback, or transfers source
    /// custody. A completed receipt takes precedence over a later worker fault.
    pub fn poll_stopped_edits_on_control(
        &mut self,
        recovery: bool,
    ) -> Result<StoppedEditProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        if self.retirement_requested
            || self.transport_is_live_on_control()
            || !self.retains_original_source_on_control()
        {
            return Err(NativeControlError::failed(
                "native stopped edit source differs",
            ));
        }
        {
            let slot = self
                .reaper
                .completed
                .capture
                .try_lock()
                .map_err(|error| match error {
                    TryLockError::WouldBlock => NativeControlError::EditObservationBusy,
                    TryLockError::Poisoned(_) => {
                        NativeControlError::failed("native edit mailbox failed")
                    }
                })?;
            if (slot.edits_pending || slot.edits_result.is_some())
                && slot.recovery_edits != recovery
            {
                return Err(NativeControlError::failed(
                    "native edit observation mode differs",
                ));
            }
        }
        if self
            .reaper
            .join
            .as_ref()
            .is_some_and(|join| !join.is_finished())
        {
            return Err(NativeControlError::PreparationBusy);
        }
        let joined = self.reaper.join_on_control();
        self.restore_control_client_into_joined_state();
        let mut slot = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => NativeControlError::EditObservationBusy,
                TryLockError::Poisoned(_) => {
                    NativeControlError::failed("native edit mailbox failed")
                }
            })?;
        if (slot.edits_pending || slot.edits_result.is_some()) && slot.recovery_edits != recovery {
            return Err(NativeControlError::failed(
                "native edit observation mode differs",
            ));
        }
        if let Some(result) = slot.edits_result.take() {
            return Ok(StoppedEditProgress::Completed(Box::new(result)));
        }
        if let Some(state) = self.reaper.worker.as_mut()
            && state.edits.result.is_some()
        {
            if !slot.edits_pending || !self.reaper.completed.edits_requested.load(Acquire) {
                return Err(NativeControlError::failed(
                    "native edit result custody differs",
                ));
            }
            if let Some(result) = state.edits.result.take() {
                slot.edits_pending = false;
                self.reaper.completed.edits_requested.store(false, Release);
                return Ok(StoppedEditProgress::Completed(Box::new(result)));
            }
        }
        if !slot.edits_pending {
            return Err(NativeControlError::failed(
                "native stopped edit read was not admitted",
            ));
        }
        let failed = joined.is_err()
            || self.reaper.worker.as_ref().is_none_or(|state| {
                state.native_error.is_some()
                    || !matches!(state.processor, Some(Processor::Native(_)))
            });
        if failed {
            slot.edits_pending = false;
            self.reaper.completed.edits_requested.store(false, Release);
            return Err(NativeControlError::failed(
                "native stopped edit worker failed",
            ));
        }
        drop(slot);
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native stopped edit owner missing"))?;
        if let Err(error) = state.advance_parameter_edits(&self.reaper.completed) {
            state.native_error = Some(error);
            let mut slot =
                self.reaper
                    .completed
                    .capture
                    .try_lock()
                    .map_err(|error| match error {
                        TryLockError::WouldBlock => NativeControlError::EditObservationBusy,
                        TryLockError::Poisoned(_) => {
                            NativeControlError::failed("native edit mailbox failed")
                        }
                    })?;
            if slot.edits_result.is_some() || state.edits.result.is_some() {
                return Err(NativeControlError::EditObservationBusy);
            }
            if !slot.edits_pending || !self.reaper.completed.edits_requested.load(Acquire) {
                return Err(NativeControlError::failed(
                    "native edit result custody differs",
                ));
            }
            slot.edits_pending = false;
            self.reaper.completed.edits_requested.store(false, Release);
            return Err(NativeControlError::failed(
                "native stopped edit read failed",
            ));
        }
        let mut slot = match self.reaper.completed.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(StoppedEditProgress::Pending),
            Err(TryLockError::Poisoned(_)) => {
                return Err(NativeControlError::failed("native edit mailbox failed"));
            }
        };
        Ok(match slot.edits_result.take() {
            Some(result) => StoppedEditProgress::Completed(Box::new(result)),
            None => StoppedEditProgress::Pending,
        })
    }

    /// Request/read one bounded ordered callback batch through this exact
    /// original worker. None is pending, Some consumes the batch once. Busy
    /// leaves both source and prior request intact. Receipts are native facts,
    /// not canonical edits; Source revocation/close cancels pending observation.
    pub fn poll_parameter_edits_on_control(
        &mut self,
    ) -> Result<Option<ParameterEdits>, crate::prepared::NativeControlError> {
        Ok(self
            .poll_edits_on_control(false, false)?
            .map(|result| result.edits))
    }
    pub(crate) fn poll_recovery_edits_on_control(
        &mut self,
        flush_idle: bool,
    ) -> Result<Option<RecoveryEdits>, crate::prepared::NativeControlError> {
        self.poll_edits_on_control(true, flush_idle)
    }

    fn poll_edits_on_control(
        &mut self,
        recovery: bool,
        flush_idle: bool,
    ) -> Result<Option<RecoveryEdits>, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        if !self.transport_is_live_on_control() || !self.retains_original_source_on_control() {
            return Err(NativeControlError::failed("native edit source is not live"));
        }
        if !flush_idle && self.control_client.is_some() {
            {
                let mut slot = self
                    .reaper
                    .completed
                    .capture
                    .try_lock()
                    .map_err(|_| NativeControlError::EditObservationBusy)?;
                if (slot.edits_pending || slot.edits_result.is_some())
                    && slot.recovery_edits != recovery
                {
                    return Err(NativeControlError::failed(
                        "native edit observation mode differs",
                    ));
                }
                if let Some(result) = slot.edits_result.take() {
                    return Ok(Some(result));
                }
                if slot.edits_pending {
                    return Ok(None);
                }
            }
            let result = if let Some(client) = self.control_client.as_mut() {
                if recovery {
                    client.poll_recovery_edits_on_control()
                } else {
                    client
                        .poll_parameter_edits_on_control()
                        .map(|edits| RecoveryEdits {
                            edits,
                            pending_latency_restart: None,
                        })
                }
            } else {
                return Err(NativeControlError::failed("native edit source is not live"));
            };
            return match result {
                Ok(edits) => Ok(Some(edits)),
                Err(error) => {
                    self.record_control_failure("edits", error);
                    Err(NativeControlError::failed("native edit source is not live"))
                }
            };
        }
        let mut slot = self
            .reaper
            .completed
            .capture
            .try_lock()
            .map_err(|_| NativeControlError::EditObservationBusy)?;
        if (slot.edits_pending || slot.edits_result.is_some()) && slot.recovery_edits != recovery {
            return Err(NativeControlError::failed(
                "native edit observation mode differs",
            ));
        }
        if let Some(result) = slot.edits_result.take() {
            return Ok(Some(result));
        }
        if !slot.edits_pending {
            slot.edits_pending = true;
            slot.recovery_edits = recovery;
            slot.flush_idle_edits = flush_idle;
            self.reaper.completed.edits_requested.store(true, Release);
            drop(slot);
            self.reaper.wake_worker();
        }
        Ok(None)
    }
}

crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    impl NativeWorker {
        pub(crate) fn pending_edit_result_nonempty_for_test(&self) -> Option<bool> {
            let slot = self.reaper.completed.capture.try_lock().ok()?;
            slot.edits_result
                .as_ref()
                .map(|batch| !batch.edits.as_slice().is_empty())
        }
    }
}
