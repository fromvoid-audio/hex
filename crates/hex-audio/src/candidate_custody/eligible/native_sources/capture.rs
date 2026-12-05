//! Current state follows original quiescent or active Root/worker custody.
//! A copied envelope grants no resume, endpoint or graph publication authority.
use super::*;
use crate::plugin_worker::{
    NativeParameterHold, NativeWorkerCapture, NativeWorkerCaptureProgress,
    NativeWorkerControllerProgress, NativeWorkerControllerQuery,
    NativeWorkerGuardedCaptureProgress, NativeWorkerGuardedEditorWriteProgress,
    NativeWorkerParameterChange, NativeWorkerStateAfterGuardedWrite,
};
crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    #[path = "../../../../tests/native_vst3_sdk/candidate_capture.rs"]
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
    pub(in crate::candidate_custody) fn begin_native_parameter_change(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        idle: bool,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterChange,
        crate::prepared::NativeControlError,
    > {
        self.parameter_change_admission(binding, id, normalized, idle, || {})
    }
    fn parameter_change_admission(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        idle: bool,
        after_admission: impl FnOnce(),
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_parameter_change(id, normalized, idle),
                Owner::Loaned(owner) => owner.begin_parameter_change(id, normalized, idle),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native parameter input owner differs",
                )),
            },
            after_admission,
            "native parameter point was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn withdraw_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.withdraw_parameter_change(request),
            Owner::Loaned(owner) => owner.withdraw_parameter_change(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native parameter input owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn poll_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.poll_parameter_change(request),
            Owner::Loaned(owner) => owner.poll_parameter_change(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native parameter input owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn drain_stopped_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.drain_stopped_parameter_change(request),
            Owner::Loaned(owner) => owner.drain_stopped_parameter_change(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native parameter input owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn begin_guarded_editor_write(
        &self,
        binding: Binding,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => {
                    owner.begin_guarded_editor_write(expected_editor_admission, points, after)
                }
                Owner::Loaned(owner) => {
                    owner.begin_guarded_editor_write(expected_editor_admission, points, after)
                }
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded editor write owner differs",
                )),
            },
            || {},
            "native guarded editor write was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn poll_guarded_editor_write(
        &self,
        binding: Binding,
        token: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, crate::prepared::NativeControlError> {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.poll_guarded_editor_write(token),
            Owner::Loaned(owner) => owner.poll_guarded_editor_write(token),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native guarded editor write owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn begin_native_controller_query(
        &self,
        binding: Binding,
        query: impl Into<hex_plugin_host::protocol::ControllerRequest>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.controller_query_admission(binding, query, || {})
    }
    fn controller_query_admission(
        &self,
        binding: Binding,
        query: impl Into<hex_plugin_host::protocol::ControllerRequest>,
        after_admission: impl FnOnce(),
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        let query = query.into();
        self.admit_live_operation_guarded(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_controller_query(query),
                Owner::Loaned(owner) => owner.begin_controller_query(query),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native controller owner differs",
                )),
            },
            after_admission,
            "native controller query was not admitted",
            allows_retiring_controller_query(query),
        )
    }
    pub(in crate::candidate_custody) fn poll_native_controller_query(
        &self,
        binding: Binding,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerControllerProgress, crate::prepared::NativeControlError> {
        self.with_live_capture_guarded(binding, true, |owner| match owner {
            Owner::Effect(owner) => owner.poll_controller_query(request),
            Owner::Loaned(owner) => owner.poll_controller_query(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native controller owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn begin_live_native_capture(
        &self,
        binding: Binding,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.begin_state_capture(),
            Owner::Loaned(owner) => owner.begin_state_capture(),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native capture owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn poll_live_native_capture(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerCaptureProgress, crate::prepared::NativeControlError> {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.poll_state_capture(request),
            Owner::Loaned(owner) => owner.poll_state_capture(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native capture owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn begin_capture_after_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.sequenced_capture_admission(binding, input, || {})
    }
    pub(in crate::candidate_custody) fn begin_capture_after_idle_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_capture_after_idle_parameter(input),
                Owner::Loaned(owner) => owner.begin_capture_after_idle_parameter(input),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native capture owner differs",
                )),
            },
            || {},
            "native idle sequenced capture was not admitted",
        )
    }
    fn sequenced_capture_admission(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
        after_admission: impl FnOnce(),
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_capture_after_parameter(input),
                Owner::Loaned(owner) => owner.begin_capture_after_parameter(input),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native capture owner differs",
                )),
            },
            after_admission,
            "native sequenced capture was not admitted",
        )
    }
    pub(in crate::candidate_custody) fn poll_capture_after_parameter(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<
        crate::plugin_worker::NativeWorkerSequencedCaptureProgress,
        crate::prepared::NativeControlError,
    > {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.poll_capture_after_parameter(request),
            Owner::Loaned(owner) => owner.poll_capture_after_parameter(request),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native capture owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn sequenced_capture_is_current(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.sequenced_capture_is_current(fact),
            Owner::Loaned(owner) => owner.sequenced_capture_is_current(fact),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native capture owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn observe_sequenced_capture_input(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<
        Option<hex_plugin_host::transport::ParameterInputSource>,
        crate::prepared::NativeControlError,
    > {
        self.with_live_capture(binding, |owner| match owner {
            Owner::Effect(owner) => owner.observe_sequenced_capture_input(fact),
            Owner::Loaned(owner) => owner.observe_sequenced_capture_input(fact),
            _ => Err(crate::prepared::NativeControlError::failed(
                "native capture owner differs",
            )),
        })
    }
    pub(in crate::candidate_custody) fn capture_native_source(
        &self,
        binding: Binding,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<NativeDeviceState>, crate::prepared::NativeControlError> {
        self.with_quiescent_native_source(binding, |owner| {
            owner.capture_state_retained_while_on_control(is_cancelled)
        })
    }
    pub(in crate::candidate_custody) fn flush_native_parameters(
        &self,
        binding: Binding,
        parameters: &hex_plugin_host::transport::Parameters,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<
        Option<hex_plugin_host::protocol::FlushedParameters>,
        crate::prepared::NativeControlError,
    > {
        self.with_quiescent_native_source(binding, |owner| {
            owner.flush_parameters_retained_while_on_control(parameters, is_cancelled)
        })
    }
    pub(in crate::candidate_custody) fn reactivate_native_source(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.with_quiescent_native_source(binding, |owner| {
            let owner = owner.reactivate_retained_on_control()?;
            let facts = owner.facts();
            Ok((owner, facts))
        })
    }
    pub(in crate::candidate_custody) fn settle_native_latency(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.with_quiescent_native_source(binding, |owner| {
            let owner = owner.settle_latency_retained_on_control()?;
            let facts = owner.facts();
            Ok((owner, facts))
        })
    }
    // Capture, parameter flush and reactivation use the same quiescent-owner
    // admission/terminal path. Only Work spans SDK I/O; close keeps its existing
    // exact cancellation token, and neither operation grants resume/publication.
    pub(super) fn with_quiescent_native_source<T>(
        &self,
        binding: Binding,
        run: impl FnOnce(
            native::Quiescent,
        ) -> Result<(native::Quiescent, T), native::PreparationFailure>,
    ) -> Result<Option<T>, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let mut work = self
            .work
            .try_lock()
            .map_err(|_| NativeControlError::PreparationBusy)?;
        let index = {
            let mut bank = lock(&self.bank);
            if !self.enabled() || bank.closing {
                return Err(NativeControlError::failed("native capture is closing"));
            }
            let index = bank
                .sources
                .index(binding)
                .ok_or_else(|| NativeControlError::failed("native source differs"))?;
            let slot = &bank.sources.slots[index];
            let cell = &work.sources.cells[index];
            if slot.phase != Phase::Accepted
                || slot.retiring
                || slot.starting
                || slot.endpoint_loaned
                || slot.endpoint_return.is_some()
                || slot.cancellation_requested
                || slot.cancellation.is_none()
                || slot.processor.is_some()
                || slot.presentation.is_some()
                || bank.publication.references_native_source(index)
                || cell.pending
                || cell.first_panic.is_some()
                || cell.cause().is_some()
                || cell.cleanup_error.is_some()
                || cell.disposal.is_some()
            {
                return Err(NativeControlError::failed(
                    "native capture requires original quiescent source custody",
                ));
            }
            let Some(Owner::Quiescent(owner)) = cell.owner.as_ref() else {
                return Err(NativeControlError::failed(
                    "native capture owner is not quiescent",
                ));
            };
            let previous = owner.configuration().binding;
            if previous.root != binding.root
                || previous.instance != binding.instance
                || previous.graph > binding.graph
                || previous.epoch >= binding.epoch
                || slot
                    .identity
                    .is_none_or(|identity| identity.device_id() != binding.instance)
                || slot.facts != Some(owner.facts())
                || owner.retained_storage_on_control().is_none()
            {
                return Err(NativeControlError::failed(
                    "native capture source reservation differs",
                ));
            }
            bank.sources.slots[index].starting = true;
            index
        };
        let cell = &mut work.sources.cells[index];
        cell.pending = true;
        // Only Work spans native control I/O. The ordinary bank is free so
        // close may cancel this exact source through its original token.
        let mut captured = None;
        let result = catch_unwind(AssertUnwindSafe(|| match cell.owner.take() {
            Some(Owner::Quiescent(owner)) => match run(owner) {
                Ok((owner, state)) => {
                    cell.owner = Some(Owner::Quiescent(owner));
                    captured = Some(state);
                }
                Err(owner) => {
                    cell.constructor_refused = true;
                    cell.owner = Some(Owner::Refused(owner));
                }
            },
            other => cell.owner = other,
        }));
        if let Err(payload) = result {
            cell.first_panic = Some(payload);
            self.fail_native_source(index);
            return Ok(None);
        }
        cell.pending = false;
        let mut bank = lock(&self.bank);
        let closing = bank.closing;
        let slot = &mut bank.sources.slots[index];
        slot.starting = false;
        slot.retiring |= closing || captured.is_none();
        if let Some(Owner::Quiescent(owner)) = cell.owner.as_ref() {
            // Reactivation can change facts. Install them with the retained
            // owner before completion is allowed to resume this reservation.
            slot.facts = Some(owner.facts());
        } else {
            slot.phase = Phase::Cleaning;
        }
        drop(bank);
        if closing {
            captured = None;
        }
        Ok(captured)
    }
}

impl CandidateRoot {
    pub(crate) fn drain_stopped_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .drain_stopped_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn reactivate_native_source(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.reactivate_native_source(binding);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }

    pub(crate) fn settle_native_latency(
        &self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.settle_native_latency(binding);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }
    pub(crate) fn native_source_parameter_edits(
        &self,
        binding: Binding,
    ) -> Result<
        Option<hex_plugin_host::protocol::ParameterEdits>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        // Admission owns the pending read or consumed receipt even if close races.
        self.0.eligible.native_parameter_edits(binding)
    }
    pub(crate) fn arm_native_editor_pcm(
        &self,
        binding: Binding,
        scope: std::num::NonZeroU64,
        touch: Option<crate::foreign_parameter_delivery::editor::TouchAdmission<'_>>,
    ) -> Result<(hex_plugin_host::transport::EditorScope, u16), crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        let armed = self.0.eligible.arm_editor_pcm(binding, scope, touch)?;
        self.require_native_source_control_open()?;
        Ok(armed)
    }

    pub(crate) fn native_source_recovery_edits(
        &self,
        binding: Binding,
        flush_idle: bool,
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        self.0.eligible.native_recovery_edits(binding, flush_idle)
    }
    pub(crate) fn native_source_stopped_edits(
        &self,
        binding: Binding,
        recovery: bool,
    ) -> Result<crate::plugin_worker::StoppedEditProgress, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        self.0.eligible.native_stopped_edits(binding, recovery)
    }
    pub(crate) fn native_source_joined_idle_edits(
        &self,
        binding: Binding,
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.native_joined_idle_edits(binding)
    }
    pub(crate) fn native_source_parameter_values(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_worker::NativeParameterValues, crate::prepared::NativeControlError>
    {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.native_parameter_values(binding)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn native_parameter_hold(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
    ) -> Result<NativeWorkerParameterChange, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.native_parameter_hold(binding, command)
    }

    pub(crate) fn native_parameter_hold_with_before<T>(
        &self,
        binding: Binding,
        command: NativeParameterHold<'_>,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .native_parameter_hold_with_before(binding, command, before_publish)
    }
    pub(crate) fn native_parameter_change_with_before<T>(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        before_publish: impl FnOnce(
            &NativeWorkerParameterChange,
        ) -> Result<T, crate::prepared::NativeControlError>,
    ) -> Result<(NativeWorkerParameterChange, T), crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .native_parameter_change_with_before(binding, id, normalized, before_publish)
    }
    pub(crate) fn begin_native_parameter_change(
        &self,
        binding: Binding,
        id: u32,
        normalized: f64,
        idle: bool,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterChange,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_native_parameter_change(binding, id, normalized, idle)
    }
    pub(crate) fn withdraw_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .withdraw_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn poll_native_parameter_change(
        &self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<
        crate::plugin_worker::NativeWorkerParameterProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_native_parameter_change(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_guarded_editor_write(
        &self,
        binding: Binding,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.begin_guarded_editor_write(
            binding,
            expected_editor_admission,
            points,
            after,
        )
    }
    pub(crate) fn poll_guarded_editor_write(
        &self,
        binding: Binding,
        token: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.poll_guarded_editor_write(binding, token)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_native_controller_query(
        &self,
        binding: Binding,
        query: impl Into<hex_plugin_host::protocol::ControllerRequest>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_native_controller_query(binding, query)
    }
    pub(crate) fn poll_native_controller_query(
        &self,
        binding: Binding,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerControllerProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_native_controller_query(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_live_native_capture(
        &self,
        binding: Binding,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.begin_live_native_capture(binding)
    }
    pub(crate) fn begin_capture_after_guarded_write(
        &self,
        binding: Binding,
        input: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0.eligible.admit_live_operation(
            binding,
            |owner| match owner {
                Owner::Effect(owner) => owner.begin_capture_after_guarded_write(input),
                Owner::Loaned(owner) => owner.begin_capture_after_guarded_write(input),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            },
            || {},
            "native guarded capture was not admitted",
        )
    }
    pub(crate) fn poll_capture_after_guarded_write(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerGuardedCaptureProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(owner) => owner.poll_capture_after_guarded_write(request),
                Owner::Loaned(owner) => owner.poll_capture_after_guarded_write(request),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn observe_guarded_capture_input(
        &self,
        binding: Binding,
        fact: &NativeWorkerStateAfterGuardedWrite,
    ) -> Result<
        Option<hex_plugin_host::transport::ParameterInputSource>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .with_live_capture(binding, |owner| match owner {
                Owner::Effect(owner) => Ok(owner.observe_guarded_capture_input(fact)),
                Owner::Loaned(owner) => Ok(owner.observe_guarded_capture_input(fact)),
                _ => Err(crate::prepared::NativeControlError::failed(
                    "native guarded capture owner differs",
                )),
            })?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn poll_live_native_capture(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerCaptureProgress, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.poll_live_native_capture(binding, request)?;
        // Constructor close precedes eligible-bank close. Recheck this outer
        // gate too; copied result destruction occurs after its lock is gone.
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn begin_capture_after_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_capture_after_parameter(binding, input)
    }
    pub(crate) fn begin_capture_after_idle_parameter(
        &self,
        binding: Binding,
        input: &NativeWorkerParameterChange,
    ) -> Result<NativeWorkerCapture, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        self.0
            .eligible
            .begin_capture_after_idle_parameter(binding, input)
    }
    pub(crate) fn poll_capture_after_parameter(
        &self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<
        crate::plugin_worker::NativeWorkerSequencedCaptureProgress,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .poll_capture_after_parameter(binding, request)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn sequenced_capture_is_current(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<bool, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .sequenced_capture_is_current(binding, fact)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn observe_sequenced_capture_input(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<
        Option<hex_plugin_host::transport::ParameterInputSource>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .observe_sequenced_capture_input(binding, fact)?;
        self.require_native_source_control_open()?;
        Ok(result)
    }
    pub(crate) fn flush_native_source_parameters(
        &self,
        binding: Binding,
        parameters: &hex_plugin_host::transport::Parameters,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<
        Option<hex_plugin_host::protocol::FlushedParameters>,
        crate::prepared::NativeControlError,
    > {
        self.require_native_source_control_open()?;
        let result = self
            .0
            .eligible
            .flush_native_parameters(binding, parameters, is_cancelled);
        crate::lifecycle::request_candidate_cleanup(self);
        self.require_native_source_control_open()?;
        result
    }
    pub(crate) fn capture_native_source_state(
        &self,
        binding: Binding,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<NativeDeviceState>, crate::prepared::NativeControlError> {
        self.require_native_source_control_open()?;
        let result = self.0.eligible.capture_native_source(binding, is_cancelled);
        crate::lifecycle::request_candidate_cleanup(self);
        result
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
