//! Joining native plugin worker handle and process retirement custody.
use super::*;

/// Joining native processor/endpoint custody. This is not graph admission.
/// The caller must retain this control owner until the matching callback has
/// returned through its actual terminal guard. Never join/drop it on callback.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct NativeWorker {
    pub(super) reaper: Reaper,
    pub(super) binding: Binding,
    pub(super) quantum: u16,
    pub(super) retirement_requested: bool,
    pub(super) editor_edits_sealed: bool,
    pub(super) grouped_editor_callbacks: bool,
    pub(super) source_storage: Option<hex_plugin_host::native::PreparedStorage>,
    pub(super) control_client: Option<Box<hex_plugin_host::native::ControlClient>>,
    pub(super) control_error: Option<hex_plugin_host::Error>,
}
/// Actual native process retirement after joining its transport worker. A
/// processing/stop failure remains explicit even when cancellation reaps the
/// child. This is not callback-carrier return or Root/publication disposal.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Debug)]
pub struct NativeWorkerRetirement {
    pub native: hex_plugin_host::native::Retirement,
    pub failure: Option<hex_plugin_host::Error>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl NativeWorker {
    /// Construct exact paired queues from the consumed actual native lease.
    /// No caller-supplied identity/prefix is treated as source authority.
    pub fn start_on_control(
        instance: hex_plugin_host::native::Prepared,
    ) -> Result<(Self, Callback), hex_plugin_host::Error> {
        Self::start_retained_on_control(instance)
            .map_err(NativeWorkerStartFailure::finish_on_control)
    }
    pub fn binding(&self) -> Binding {
        self.binding
    }

    pub(super) fn record_control_failure(
        &mut self,
        _exchange: &str,
        error: hex_plugin_host::Error,
    ) {
        let bundle = self
            .control_client
            .as_deref()
            .and_then(|client| std::path::Path::new(client.bundle_path()).file_name())
            .unwrap_or_default()
            .to_os_string();
        if let Some(client) = self.control_client.as_mut() {
            client.cancel_native();
        }
        let message = format!(
            "vst3 worker failed: exchange=control bundle={bundle:?} binding={:?} cause={error}",
            self.binding
        );
        if self.reaper.completed.failure_diagnostics.is_empty() {
            self.reaper.completed.push_failure_diagnostic(message);
        }
        if self.control_error.is_none() {
            self.control_error = Some(error);
        }
        self.reaper.revoke();
    }

    pub(super) fn restore_control_client_into_joined_state(&mut self) {
        if let Some(state) = self.reaper.worker.as_mut() {
            if let Some(client) = self.control_client.take()
                && let Some(Processor::Native(instance)) = state.processor.as_mut()
            {
                instance.restore_control_client_on_control(client);
            }
            if state.native_error.is_none()
                && let Some(error) = self.control_error.take()
            {
                state.native_error = Some(error);
            }
        }
    }

    /// Enable exact editor observations on this original native worker's next
    /// physical quantum. The paired endpoint only reports accepted PCM.
    pub fn arm_editor_pcm_on_control(
        &mut self,
        scope: std::num::NonZeroU64,
    ) -> Result<hex_plugin_host::transport::EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        self.reaper.control.arm_editor_pcm(scope)
    }

    pub fn arm_editor_touch_on_control(
        &mut self,
        plan: hex_plugin_host::protocol::EditorTouchPlan,
    ) -> Result<hex_plugin_host::transport::EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        if plan.parameter > i32::MAX as u32 || !(0.0..=1.0).contains(&plan.base) {
            return Err(Fault::InvalidParameters);
        }
        let signal = &self.reaper.completed.editor_plan;
        self.reaper
            .control
            .arm_editor_pcm_after(plan.scope, || signal.publish(EditorPlan::single(plan)))
    }
    pub(crate) fn arm_editor_group_touch_on_control(
        &mut self,
        plan: hex_plugin_host::protocol::EditorTouchPlanSet,
    ) -> Result<EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        if !self.grouped_editor_callbacks {
            return Err(Fault::InvalidParameters);
        }
        let signal = &self.reaper.completed.editor_plan;
        self.reaper
            .control
            .arm_editor_pcm_after(plan.scope(), || signal.publish(EditorPlan::group(plan)))
    }
    /// The unique loan control retains this worker while its paired callback
    /// is elsewhere. Source handoff clears the original constructor receipt.
    /// This observation alone is not callback pairing or publication authority.
    pub(crate) fn retains_original_source_on_control(&self) -> bool {
        self.source_storage.is_some() && self.reaper.storage.is_some()
    }
    pub fn quantum_frames(&self) -> u16 {
        self.quantum
    }
    /// Actual constructor pairing; scalar equality alone is insufficient.
    pub fn owns_callback(&self, callback: &Callback) -> bool {
        callback.matches_control(&self.reaper.control)
    }
    /// Actual copied-channel payload only, retained through worker/native
    /// retirement until callback/control destruction. Native instance, worker
    /// terminal and thread resources require their own constructor accounting.
    pub fn transport_storage_on_control(&self, callback: &Callback) -> Option<ConstructorStorage> {
        callback.constructor_storage_on_control(&self.reaper.control)
    }
    /// Original native instance's immutable backing, inspected before transfer
    /// into this worker's actual State. Requires the constructor-paired callback
    /// and a still-retained source; quiescent handoff clears the receipt. This
    /// excludes the source Box, worker/terminal, diagnostics and temporaries and
    /// cannot establish complete resource/publication admission.
    pub fn retained_source_storage_on_control(
        &self,
        callback: &Callback,
    ) -> Option<hex_plugin_host::native::PreparedStorage> {
        self.owns_callback(callback).then_some(())?;
        self.source_storage
    }
    pub(crate) fn dense_effect_transport_storage_on_control(
        &self,
        callback: &DenseEffectCallback,
    ) -> Option<ConstructorStorage> {
        callback.constructor_storage_on_control(&self.reaper.control)
    }

    pub(crate) fn retained_dense_effect_source_storage_on_control(
        &self,
        callback: &DenseEffectCallback,
    ) -> Option<hex_plugin_host::native::PreparedStorage> {
        self.owns_dense_effect_callback(callback).then_some(())?;
        self.source_storage
    }

    pub(crate) fn owns_dense_effect_callback(&self, callback: &DenseEffectCallback) -> bool {
        callback.matches_control(&self.reaper.control)
    }

    pub fn revoke_on_control(&self) {
        self.reaper.revoke();
    }
    /// Same paired transport's actual revocation state. This grants no source
    /// custody or native ACK; graph admission also validates the retained pair.
    pub(crate) fn transport_is_live_on_control(&self) -> bool {
        !self.retirement_requested && !self.reaper.control.is_revoked()
    }

    pub(crate) fn revoked_for_stop_on_control(&self) -> bool {
        !self.retirement_requested
            && self.reaper.control.was_revoked_for_stop()
            && !self.reaper.completed.has_failure_diagnostic()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn take_slow_exchange_on_control(&self) -> Option<SlowPluginExchange> {
        self.reaper.completed.take_slow_exchange()
    }

    pub(crate) fn take_concealed_output_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::ConcealedOutput> {
        self.reaper.control.take_concealed_output()
    }

    pub(crate) fn take_failure_diagnostic_on_control(&self) -> Option<String> {
        if let Some(diagnostic) = self.reaper.completed.take_failure_diagnostic() {
            return Some(diagnostic);
        }
        self.reaper.control.take_callback_fault().map(|fault| {
            let deadline = self.reaper.control.deadline_miss().map_or_else(
                String::new,
                |miss| format!(
                    " reply_sequence={} worker_phase={:?} quantum={} last_received_sequence={:?} last_processed_sequence={:?}",
                    miss.miss.reply_sequence, miss.miss.worker_phase, self.quantum,
                    miss.last_received_sequence, miss.last_processed_sequence
                ),
            );
            format!(
                "vst3 callback transport failed: binding={:?} completed_blocks={} fault={fault:?} cause={}{}",
                self.binding,
                self.reaper.completed_blocks(),
                fault.message(),
                deadline,
            )
        })
    }
    /// Actual original request pickup, distinct from successful processing.
    /// The copied observation grants no graph, canonical or final-output ACK.
    pub fn received_program_on_control(&self) -> Option<ReceivedProgram> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.received_program())
            .flatten()
    }

    pub(crate) fn program_frontier_on_control(&self) -> hex_engine::ForeignProgramFrontier {
        use hex_engine::ForeignProgramFrontier;
        if let Some(received) = self.received_program_on_control() {
            received.program.map_or(
                ForeignProgramFrontier::Empty,
                ForeignProgramFrontier::Program,
            )
        } else if self.transport_is_live_on_control() && self.reaper.control.has_no_pcm_pickup() {
            ForeignProgramFrontier::Empty
        } else {
            ForeignProgramFrontier::Unknown
        }
    }

    /// Copied untouched-or-committed observation on the original live pair.
    /// This is not a source, installation, or quiescence witness.
    pub fn quantum_observation_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::QuantumObservation> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.quantum_observation())
            .flatten()
    }

    /// Last accepted callback quantum on this original pair. This is not an
    /// installed-graph, quiescence, worker-receipt or reclamation witness.
    pub fn committed_quantum_on_control(&self) -> Option<CommittedQuantum> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.committed_quantum())
            .flatten()
    }

    /// Latest pickup only when its matching reply was successfully published
    /// by this native joining worker. Final Main delivery remains separate.
    pub fn processed_program_on_control(&self) -> Option<ReceivedProgram> {
        let received = self.received_program_on_control()?;
        (self.reaper.completed_blocks() > received.sequence).then_some(received)
    }

    /// Diagnostic publication progress only; never native/root/graph readiness.
    pub fn published_blocks_on_control(&self) -> u64 {
        self.reaper.completed_blocks()
    }
    pub(crate) fn wake_offline_on_control(&self) {
        self.reaper.wake_offline();
    }

    pub(crate) fn wait_for_offline_blocks_on_control(
        &self,
        target: u64,
        timeout: Duration,
    ) -> Result<(), Fault> {
        self.reaper.wait_for_blocks(target, timeout)
    }
    /// Join, retain the exact old ring endpoints, and consume the returned
    /// native processor into its actual quiescent protocol. An admitted capture
    /// first drains through its existing bounded terminal. Unwind/refusal is
    /// terminal and cannot become a retry. A pending editor seal or a sealed
    /// editor refuses this reusable transition without taking the source; the
    /// sealed worker remains available for receipt draining and retirement.
    /// Old callback custody stays separate.
    pub fn quiesce_on_control(
        &mut self,
    ) -> Result<hex_plugin_host::native::Quiescent, hex_plugin_host::Error> {
        if self.retirement_requested {
            return Err(hex_plugin_host::Error::Protocol(
                "native worker retirement is terminal",
            ));
        }
        if self.editor_edits_sealed {
            return Err(hex_plugin_host::Error::Protocol(
                "sealed editor source cannot resume",
            ));
        }
        if self
            .editor_seal_query_pending_on_control()
            .map_err(|error| hex_plugin_host::Error::Source(error.to_string()))?
        {
            return Err(hex_plugin_host::Error::Protocol(
                "native editor seal query is pending",
            ));
        }
        if self
            .parameter_change_pending_on_control()
            .map_err(|error| hex_plugin_host::Error::Source(error.to_string()))?
        {
            return Err(hex_plugin_host::Error::Protocol(
                "native parameter input terminal is pending",
            ));
        }
        let joined = self.reaper.join_on_control();
        self.restore_control_client_into_joined_state();
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or(hex_plugin_host::Error::Protocol(
                "native worker terminal missing",
            ))?;
        if joined.is_ok()
            && state.native_error.is_none()
            && let Err(error) = state.drain_capture_before_quiescence(&self.reaper.completed)
        {
            state.native_error = Some(error);
        }
        let failure = state.native_error.take().or_else(|| {
            joined
                .err()
                .map(|fault| hex_plugin_host::Error::Protocol(fault.message()))
        });
        if let Some(error) = failure {
            if let Some(Processor::Native(instance)) = state.processor.as_mut()
                && let Err(custody) = instance.cancel_and_reap_on_control()
            {
                return Err(hex_plugin_host::Error::Preparation {
                    cause: Box::new(error),
                    exit: None,
                    custody_error: Some(Box::new(custody)),
                });
            }
            return Err(error);
        }
        match state.processor.take() {
            Some(Processor::Native(instance)) => {
                self.source_storage = None;
                (*instance).quiesce_on_control()
            }
            other => {
                state.processor = other;
                Err(hex_plugin_host::Error::Protocol(
                    "native worker already returned its source",
                ))
            }
        }
    }

    /// Join and retire this exact native source without returning a reusable
    /// lease. Normal completion requires the SDK terminal; processing/stop
    /// failure cancels and observes this same child's actual reap. A refusal
    /// must remain retained as failed custody, never retried or relabelled.
    /// The caller still retains this worker/rings until its matching callback
    /// carrier actually returns; this result alone cannot release a Root slot.
    pub fn retire_on_control(&mut self) -> Result<NativeWorkerRetirement, hex_plugin_host::Error> {
        use hex_plugin_host::Error;
        if self.retirement_requested {
            return Err(Error::Protocol(
                "native worker retirement already requested",
            ));
        }
        self.retirement_requested = true;
        let joined = self.reaper.join_on_control();
        self.restore_control_client_into_joined_state();
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or(Error::Protocol("native worker terminal missing"))?;
        let mut failure = state
            .native_error
            .take()
            .or_else(|| joined.err().map(|fault| Error::Protocol(fault.message())));
        let Some(Processor::Native(instance)) = state.processor.as_mut() else {
            return Err(Error::Protocol("native worker already returned its source"));
        };
        if failure.is_none()
            && (state.capture.is_in_flight()
                || state.controller.is_in_flight()
                || instance.has_pending_control_capture_on_control()
                || instance.has_pending_control_controller_on_control())
        {
            // Retirement explicitly cancels the outstanding original request;
            // never send normal SDK Stop while the main lane owns it.
            failure = Some(Error::Cancelled);
        }
        if failure.is_none() {
            match instance.stop_and_reap_on_control() {
                Ok(native) => return Ok(NativeWorkerRetirement { native, failure }),
                Err(error) => failure = Some(error),
            }
        }
        match instance.cancel_and_reap_on_control() {
            Ok(native) => Ok(NativeWorkerRetirement { native, failure }),
            Err(custody) => match failure {
                Some(cause) => Err(Error::Preparation {
                    cause: Box::new(cause),
                    exit: None,
                    custody_error: Some(Box::new(custody)),
                }),
                None => Err(custody),
            },
        }
    }
}
