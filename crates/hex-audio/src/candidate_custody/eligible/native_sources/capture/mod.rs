//! Current state follows original quiescent or active Root/worker custody.
//! A copied envelope grants no resume, endpoint or graph publication authority.
use super::*;
mod custody_ops;
mod root;
use crate::plugin_worker::{
    NativeParameterHold, NativeWorkerCapture, NativeWorkerCaptureProgress,
    NativeWorkerControllerProgress, NativeWorkerControllerQuery,
    NativeWorkerGuardedCaptureProgress, NativeWorkerGuardedEditorWriteProgress,
    NativeWorkerParameterChange, NativeWorkerStateAfterGuardedWrite,
};
crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../../../../../tests/native_vst3_sdk/candidate_capture.rs"]
    mod tests;
}

fn allows_retiring_controller_query(query: hex_plugin_host::protocol::ControllerRequest) -> bool {
    matches!(
        query,
        hex_plugin_host::protocol::ControllerRequest::DetachEditorWhenIdle
            | hex_plugin_host::protocol::ControllerRequest::CloseEditor
    )
}

fn slot_flags_admit_live_capture(
    phase: Phase,
    retiring: bool,
    starting: bool,
    cancellation_requested: bool,
    has_live_metadata: bool,
    cell: &Execution,
    allow_guarded_controller: bool,
) -> bool {
    phase == Phase::Accepted
        && (!retiring || allow_guarded_controller)
        && !starting
        && !cancellation_requested
        && has_live_metadata
        && !cell.pending
        && cell.first_panic.is_none()
        && cell.cause().is_none()
        && cell.cleanup_error.is_none()
        && cell.disposal.is_none()
        && (cell.retiring_edits.is_none()
            || (allow_guarded_controller
                && cell
                    .retiring_edits
                    .as_ref()
                    .is_some_and(|drain| matches!(drain.stage, retiring_edits::Stage::Live(_)))))
}

fn slot_admits_live_capture(slot: &Slot, cell: &Execution, allow_guarded_controller: bool) -> bool {
    slot_flags_admit_live_capture(
        slot.phase,
        slot.retiring,
        slot.starting,
        slot.cancellation_requested,
        slot.cancellation.is_some() && slot.facts.is_some() && slot.presentation.is_some(),
        cell,
        allow_guarded_controller,
    )
}

impl Custody {
    // Work excludes source replacement/return; bank is held only for admission
    // and terminal context checks, never copied-state allocation or worker I/O.
    pub(super) fn with_live_capture<R>(
        &self,
        binding: Binding,
        run: impl FnOnce(&mut Owner) -> Result<R, crate::prepared::NativeControlError>,
    ) -> Result<R, crate::prepared::NativeControlError> {
        self.with_live_capture_guarded(binding, false, run)
    }

    // Only detach/close requests and existing controller terminals may reach a
    // retiring slot or share the worker with the uniquely claimed retiring edit reader.
    fn with_live_capture_guarded<R>(
        &self,
        binding: Binding,
        allow_guarded_controller: bool,
        run: impl FnOnce(&mut Owner) -> Result<R, crate::prepared::NativeControlError>,
    ) -> Result<R, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let index = {
            let bank = lock(&self.bank);
            if !self.enabled() || bank.closing {
                return Err(NativeControlError::failed("native capture is closing"));
            }
            let index = bank
                .sources
                .index(binding)
                .ok_or_else(|| NativeControlError::failed("native source differs"))?;
            let slot = &bank.sources.slots[index];
            let cell = &work.sources.cells[index];
            if !slot_admits_live_capture(slot, cell, allow_guarded_controller) {
                return Err(NativeControlError::failed(
                    "native capture source is not active",
                ));
            }
            let matches = match cell.owner.as_ref() {
                Some(Owner::Effect(owner)) => {
                    owner.binding() == binding
                        && slot.identity == Some(owner.identity())
                        && slot.processor == Some(owner.prepared())
                        && !slot.endpoint_loaned
                        && slot.endpoint_return.is_none()
                        && owner.constructor_storage_on_control().is_some()
                }
                Some(Owner::Loaned(owner)) => {
                    owner.binding() == binding
                        && slot.identity == Some(owner.identity())
                        && slot.processor == Some(owner.prepared())
                        && slot.endpoint_loaned
                        && slot.endpoint_return.is_some()
                        && owner.constructor_storage_on_control().is_some()
                }
                _ => false,
            };
            if !matches {
                return Err(NativeControlError::failed(
                    "native capture requires original active effect custody",
                ));
            }
            index
        };
        let owner = work.sources.cells[index]
            .owner
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("native capture owner missing"))?;
        let result = run(owner)?;
        let current = {
            let bank = lock(&self.bank);
            let slot = &bank.sources.slots[index];
            !bank.closing
                && slot.binding == Some(binding)
                && slot.phase == Phase::Accepted
                && !slot.retiring
                && !slot.starting
                && !slot.cancellation_requested
        };
        if !current {
            drop(result); // Copied payload/token destruction outside bank.
            return Err(NativeControlError::failed(
                "native capture source is closing",
            ));
        }
        Ok(result)
    }
    // Once an input is admitted, return its token even if the bank closes
    // during the final live-source check. The caller owns the exact terminal.
    pub(super) fn admit_live_operation<R>(
        &self,
        binding: Binding,
        run: impl FnOnce(&mut Owner) -> Result<R, crate::prepared::NativeControlError>,
        after_admission: impl FnOnce(),
        refused: &'static str,
    ) -> Result<R, crate::prepared::NativeControlError> {
        self.admit_live_operation_guarded(binding, run, after_admission, refused, false)
    }

    fn admit_live_operation_guarded<R>(
        &self,
        binding: Binding,
        run: impl FnOnce(&mut Owner) -> Result<R, crate::prepared::NativeControlError>,
        after_admission: impl FnOnce(),
        refused: &'static str,
        allow_guarded_controller: bool,
    ) -> Result<R, crate::prepared::NativeControlError> {
        let mut admitted = None;
        let result = self.with_live_capture_guarded(binding, allow_guarded_controller, |owner| {
            admitted = Some(run(owner)?);
            after_admission();
            Ok(())
        });
        match admitted {
            Some(token) => Ok(token),
            None => result.and(Err(crate::prepared::NativeControlError::failed(refused))),
        }
    }

    pub(in crate::candidate_custody) fn native_parameter_hold(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.parameter_hold_admission(binding, command, || {})
    }

    fn parameter_hold_admission(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
        after_admission: impl FnOnce(),
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.parameter_hold(command),
                Owner::Loaned(owner) => owner.parameter_hold(command),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native parameter input owner differs",
                )),
            },
            after_admission,
            "native parameter hold was not admitted",
        )
    }

    pub(in crate::candidate_custody) fn native_parameter_hold_with_before<T>(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.parameter_hold_with_before(command, before_publish),
                Owner::Loaned(owner) => owner.parameter_hold_with_before(command, before_publish),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native parameter input owner differs",
                )),
            },
            || {},
            "native parameter hold was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn native_parameter_change_with_before<T>(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => {
                    owner.parameter_change_with_before(id, normalized, before_publish)
                }
                Owner::Loaned(owner) => {
                    owner.parameter_change_with_before(id, normalized, before_publish)
                }
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native parameter input owner differs",
                )),
            },
            || {},
            "native parameter point was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn arm_editor_pcm(
        &self,
        binding: Binding,
        scope: std::num::NonZeroU64,
        touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
    ) -> Result<(hex_plugin_host::transport::EditorScope, u16), crate::prepared::NativeControlError>
    {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.arm_editor_pcm(scope, touch),
            Owner::Loaned(owner) => owner.arm_editor_pcm(scope, touch),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native editor source differs",
            )),
        })
    }

    pub(in crate::candidate_custody) fn native_parameter_edits(
        &self,
        binding: Binding,
    ) -> Result<
        Option<hex_plugin_host::protocol::ParameterEdits>,
        crate::prepared::NativeControlError,
    > {
        self.parameter_edits_admission(binding, |_| {})
    }
    fn parameter_edits_admission(
        &self,
        binding: Binding,
        after_read: impl FnOnce(&Option<hex_plugin_host::protocol::ParameterEdits>),
    ) -> Result<
        Option<hex_plugin_host::protocol::ParameterEdits>,
        crate::prepared::NativeControlError,
    > {
        self.admit_live_operation(
            binding,
            |owner| {
                let result = match owner {
                    Owner::Effect(owner) => owner.poll_parameter_edits(),
                    Owner::Loaned(owner) => owner.poll_parameter_edits(),
                    _ => Err(crate::prepared::NativeControlError::failed(
                        "native edit owner differs",
                    )),
                }?;
                after_read(&result);
                Ok(result)
            },
            || {},
            "native edit read was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn native_recovery_edits(
        &self,
        binding: Binding,
        flush_idle: bool,
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, crate::prepared::NativeControlError>
    {
        self.recovery_edits_admission(binding, flush_idle, |_| {})
    }
    fn recovery_edits_admission(
        &self,
        binding: Binding,
        flush_idle: bool,
        after_read: impl FnOnce(&Option<hex_plugin_host::protocol::RecoveryEdits>),
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, crate::prepared::NativeControlError>
    {
        self.admit_live_operation(
            binding,
            |owner| {
                let result = match owner {
                    Owner::Effect(owner) => owner.poll_recovery_edits(flush_idle),
                    Owner::Loaned(owner) => owner.poll_recovery_edits(flush_idle),
                    _ => Err(crate::prepared::NativeControlError::failed(
                        "native edit owner differs",
                    )),
                }?;
                after_read(&result);
                Ok(result)
            },
            || {},
            "native recovery edit read was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn native_stopped_edits(
        &self,
        binding: Binding,
        recovery: bool,
    ) -> Result<crate::plugin_worker::StoppedEditProgress, crate::prepared::NativeControlError>
    {
        self.stopped_edits_admission(binding, recovery, |_| {})
    }
    pub(in crate::candidate_custody) fn native_joined_idle_edits(
        &self,
        binding: Binding,
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.poll_joined_idle_edits(),
                Owner::Loaned(owner) => owner.poll_joined_idle_edits(),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native stopped edit owner differs",
                )),
            },
            || {},
            "native stopped editor read was not admitted",
        )
    }
    fn stopped_edits_admission(
        &self,
        binding: Binding,
        recovery: bool,
        after_read: impl FnOnce(&crate::plugin_worker::StoppedEditProgress),
    ) -> Result<crate::plugin_worker::StoppedEditProgress, crate::prepared::NativeControlError>
    {
        self.admit_live_operation(
            binding,
            |owner| {
                let result = match owner {
                    Owner::Effect(owner) => owner.poll_stopped_edits(recovery),
                    Owner::Loaned(owner) => owner.poll_stopped_edits(recovery),
                    _ => Err(crate::prepared::NativeControlError::failed(
                        "native edit owner differs",
                    )),
                }?;
                after_read(&result);
                Ok(result)
            },
            || {},
            "native stopped edit read was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn native_parameter_values(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_worker::NativeParameterValues, crate::prepared::NativeControlError>
    {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.parameter_values(),
            Owner::Loaned(owner) => owner.parameter_values(),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native parameter owner differs",
            )),
        })
    }
}

#[cfg(test)]
mod retiring_controller_unit_tests {
    use super::*;
    use hex_plugin_host::protocol::{ControllerRequest, ParameterPageQuery};

    #[test]
    fn retiring_controller_query_allows_close_and_detach_only() {
        assert!(allows_retiring_controller_query(
            ControllerRequest::DetachEditorWhenIdle
        ));
        assert!(allows_retiring_controller_query(
            ControllerRequest::CloseEditor
        ));
        assert!(!allows_retiring_controller_query(
            ControllerRequest::ReopenEditor(None)
        ));
        assert!(!allows_retiring_controller_query(
            ControllerRequest::ToggleEditor
        ));
        assert!(!allows_retiring_controller_query(
            ControllerRequest::EditorVisibility
        ));
        assert!(!allows_retiring_controller_query(ControllerRequest::from(
            ParameterPageQuery::default()
        )));
    }

    #[test]
    fn retiring_accepted_slot_admits_only_guarded_controller_until_disposal_or_cancellation() {
        let cell = Execution::default();

        // Active accepted slot admits both ordinary and guarded operations.
        assert!(slot_flags_admit_live_capture(
            Phase::Accepted,
            false,
            false,
            false,
            true,
            &cell,
            false
        ));
        assert!(slot_flags_admit_live_capture(
            Phase::Accepted,
            false,
            false,
            false,
            true,
            &cell,
            true
        ));

        // Retiring accepted draining slot admits guarded CloseEditor/DetachEditorWhenIdle
        // while refusing ordinary captures and non-guarded controller queries.
        assert!(!slot_flags_admit_live_capture(
            Phase::Accepted,
            true,
            false,
            false,
            true,
            &cell,
            false
        ));
        assert!(slot_flags_admit_live_capture(
            Phase::Accepted,
            true,
            false,
            false,
            true,
            &cell,
            true
        ));

        // Once cancellation is requested, guarded controller admission is also refused.
        assert!(!slot_flags_admit_live_capture(
            Phase::Accepted,
            true,
            false,
            true,
            true,
            &cell,
            true
        ));
    }
}
