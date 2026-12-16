//! Parameter change, guarded write, controller query, and live capture operations on `Custody`.
use super::*;

impl Custody {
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
    pub(super) fn parameter_change_admission(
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
    pub(super) fn controller_query_admission(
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
    pub(super) fn sequenced_capture_admission(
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
    pub(in super::super) fn with_quiescent_native_source<T>(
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
