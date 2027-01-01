//! Native source state capture, telemetry/diagnostics, epoch fences, quiesce, and flushes.
use super::*;

pub(in super::super) enum NativeEpochRuntimeTarget {
    Constructor(crate::candidate_custody::NativeEpochTarget),
    Ordinary(AppliedAudioSource),
}

impl PublicationControl {
    /// Admit one capture through the original Root-held effect/control,
    /// including an active callback loan or normally ended transport. Stopped
    /// capture requires the original worker's joined healthy terminal and leaves
    /// transport revoked. No graph/endpoint is returned or
    /// replaced. The caller owns/accounting for its correlation token and must
    /// retire it on the exact terminal, including source close/refusal.
    pub fn begin_native_source_state_capture_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<crate::plugin_worker::NativeWorkerCapture, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root.begin_live_native_capture(binding)
    }
    /// Current state is copied data only, never canonical/source installation.
    /// Root binding/token checks do not prove the latest document/editor or
    /// applied graph context when a source is reused. Recheck that owning
    /// context before using data in a save; preserve confirmed state on error.
    pub fn poll_native_source_state_capture_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerCapture,
    ) -> Result<crate::plugin_worker::NativeWorkerCaptureProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_live_native_capture(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        Ok(result)
    }
    /// Admit a capture ordered after the exact original worker's processed
    /// parameter input. This fact does not grant graph or canonical authority.
    pub fn begin_native_capture_after_parameter_on_control(
        &mut self,
        binding: Binding,
        input: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerCapture, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root
            .begin_capture_after_parameter(binding, input)
    }
    /// Capture on the exact installed worker after its guarded write completed.
    pub fn begin_native_capture_after_guarded_write_on_control(
        &mut self,
        binding: Binding,
        input: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerCapture, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root
            .begin_capture_after_guarded_write(binding, input)
    }

    /// Read the exact guarded capture terminal while its binding remains live.
    pub fn poll_native_capture_after_guarded_write_on_control(
        &mut self,
        binding: Binding,
        request: &NativeWorkerCapture,
    ) -> Result<NativeWorkerGuardedCaptureProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_capture_after_guarded_write(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        Ok(result)
    }
    /// Admit capture after an idle flush on the exact live worker. This does
    /// not assert PCM processing, output delivery, or publication authority.
    pub fn begin_native_capture_after_idle_parameter_on_control(
        &mut self,
        binding: Binding,
        input: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerCapture, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root
            .begin_capture_after_idle_parameter(binding, input)
    }
    pub fn poll_native_capture_after_parameter_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerCapture,
    ) -> Result<crate::plugin_worker::NativeWorkerSequencedCaptureProgress, NativeControlError>
    {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_capture_after_parameter(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        Ok(result)
    }
    pub fn native_sequenced_capture_is_current_on_control(
        &mut self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<bool, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        let result = self
            .candidate_root
            .sequenced_capture_is_current(binding, fact)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        Ok(result)
    }
    /// Observe the original endpoint of an exact processed input and capture.
    /// This weak control-owned observation can become stale immediately; it
    /// does not admit a candidate, identify its state, or authorize a handoff.
    /// Return and destroy it on control, outside the audio callback.
    pub fn observe_native_sequenced_capture_input_on_control(
        &mut self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<Option<hex_plugin_host::transport::ParameterInputSource>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        let result = self
            .candidate_root
            .observe_sequenced_capture_input(binding, fact)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        Ok(result)
    }
    /// Nondefault deterministic fixture control: original worker's observed
    /// completion prefix. Neither queueing, readiness nor custody authority.
    #[cfg(feature = "allocation-probe")]
    pub fn native_source_completed_blocks(&self, binding: Binding) -> Option<u64> {
        self.candidate_root.native_source_completed_blocks(binding)
    }
    /// Nonblocking actual source-pair observation: (endpoint loan outstanding,
    /// transport live). A queued loan stays outstanding until actual control
    /// ingestion; a returned/revoked pair is not made live by querying it.
    /// None includes contention/stale/retiring/closed sources. This is not
    /// endpoint installation, graph admission, or callback readiness authority.
    pub fn native_source_endpoint_status(&self, binding: Binding) -> Option<(bool, bool)> {
        self.try_native_source_endpoint_status(binding).ok()
    }

    /// Like [`Self::native_source_endpoint_status`], but distinguishes temporary
    /// contention from a missing endpoint for owners of pending control work.
    pub fn try_native_source_endpoint_status(
        &self,
        binding: Binding,
    ) -> Result<(bool, bool), NativeControlError> {
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::ParameterOutputClosing);
        }
        self.candidate_root
            .try_native_source_endpoint_status(binding)
    }

    /// Whether this loaned native source was cleanly revoked by PriorityStop
    /// (not by a callback or worker fault) and is awaiting stopped-epoch renewal.
    pub fn native_source_revoked_for_stop(&self, binding: Binding) -> bool {
        !self.status.closing.load(Acquire)
            && self.candidate_root.native_source_revoked_for_stop(binding)
    }
    /// Consume at most one editor shortcut press from the exact accepted helper.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn take_native_source_editor_shortcut(
        &self,
        binding: Binding,
    ) -> Option<hex_plugin_host::EditorShortcut> {
        if self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .take_native_source_editor_shortcut(binding)
    }
    /// Drain one best-effort sample from this exact active native source.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn take_native_source_slow_exchange(
        &self,
        binding: Binding,
    ) -> Option<crate::plugin_worker::SlowPluginExchange> {
        if self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .take_native_source_slow_exchange(binding)
    }
    /// Drain an accepted concealed quantum for the exact active source.
    pub fn take_native_source_concealed_output(
        &self,
        binding: Binding,
    ) -> Option<hex_plugin_host::transport::ConcealedOutput> {
        if self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .take_native_source_concealed_output(binding)
    }
    /// Read the exact accepted endpoint's terminal diagnostic once, without
    /// joining its worker or exposing any callback state. Contention can defer it.
    pub fn take_native_source_failure_diagnostic(&self, binding: Binding) -> Option<String> {
        if self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .take_native_source_failure_diagnostic(binding)
    }
    /// Nonblocking observation of this original endpoint's actual callback
    /// installation, independent of queue admission. None includes a stale,
    /// retiring/closed source or control contention. True grants neither graph
    /// application nor transport readiness: normal publication still validates
    /// the actual source/pair, including any later Stop or refusal.
    pub fn native_source_endpoint_installed(&self, binding: Binding) -> Option<bool> {
        if self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .try_native_source_endpoint_installed(binding)
            .ok()
            .flatten()
    }
    /// Exclude transport/publication while the callback acknowledges the exact
    /// current native runtime after the admitted command prefix. This witness
    /// grants no source ownership and does not acknowledge graph/endpoint return.
    pub fn request_native_epoch_fence(
        &self,
        expected: AppliedAudioSource,
    ) -> Result<StoppedEditFence, &'static str> {
        self.request_native_epoch_source_fence(expected, false)
    }
    /// Fence the exact current ordinary graph while renewing original loaded
    /// sources, including sources removed by Undo whose tail has already ended.
    /// Stop may remove the last foreign runtime before acknowledgement; the
    /// callback must still match the installed graph or the exact source it
    /// returned before a revoked successor. Constructor/sampler and
    /// verified-streaming paths retain their existing fences. Readiness grants
    /// no return or renewal: original graph and endpoint ingestion remain required.
    pub fn request_ordinary_native_epoch_fence(
        &self,
        expected: AppliedAudioSource,
    ) -> Result<StoppedEditFence, &'static str> {
        self.request_native_epoch_source_fence(expected, true)
    }
    fn request_native_epoch_source_fence(
        &self,
        expected: AppliedAudioSource,
        ordinary: bool,
    ) -> Result<StoppedEditFence, &'static str> {
        self.status.retire_stopped_edit_on_control();
        // Compensated stream windows currently reject the native bridge's
        // positive latency. Do not admit renewal in a mode that cannot install
        // its compensated successor; that window contract must be extended first.
        if self.status.verified_streaming_mode.load(Acquire) {
            return Err("native epoch renewal requires resident playback");
        }
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || self.status.publication_pending.recording_active()
            || if ordinary {
                self.status.applied_audio_source().is_some()
                    || !self.candidate_root.ordinary_streams_configured()
                    || self.status.ordinary_native_restore_source() != Some(expected)
            } else {
                self.status.native_effect_source() != Some(expected)
            }
        {
            return Err("native epoch output is not current or publication is pending");
        }
        if !self.status.publication_pending.reserve_native_epoch() {
            return Err("native epoch publication or recording is pending");
        }
        let result = if ordinary {
            self.status.sampler_edit.begin_ordinary_native_epoch_source(
                expected,
                self.status.admitted_ticket.load(Acquire),
            )
        } else {
            self.status.sampler_edit.begin_source(
                expected,
                self.status.admitted_ticket.load(Acquire),
                false,
                false,
                true,
            )
        };
        match result {
            Ok(token) => Ok(token),
            Err(reason) => {
                self.status.publication_pending.release_native_epoch();
                Err(reason)
            }
        }
    }

    /// Queue return of exactly this stopped runtime and its original native
    /// endpoints through the existing carriers. Keep the stopped fence held
    /// through renewal/successor installation. Enqueue success is not return:
    /// source renewal still requires control ingestion and all graph refs gone.
    pub fn return_stopped_native_epoch_runtime(
        &mut self,
        ticket: &crate::AudioCandidateTicket,
        fence: StoppedEditFence,
    ) -> Result<(), NativeControlError> {
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || self
                .status
                .sampler_edit
                .native_epoch_context(fence)
                .is_none()
            || self.stopped_edit_fence_state(fence) != StoppedEditFenceState::Ready
        {
            return Err(NativeControlError::failed(
                "native epoch requires an observed stopped source fence",
            ));
        }
        let target = ticket
            .native_epoch_target(self.candidate_root.root_id())
            .ok_or_else(|| {
                NativeControlError::failed("native epoch runtime belongs to another output")
            })?;
        let chunk = self
            .publications
            .write_chunk_uninit(1)
            .map_err(|_| NativeControlError::EpochPublicationBusy)?;
        chunk.fill_from_iter(std::iter::once(QueuedPublication::NativeEpoch {
            target: NativeEpochRuntimeTarget::Constructor(target),
            fence,
        }));
        Ok(())
    }
    /// Return exactly the callback-observed ordinary native graph under its
    /// ready fence. Success queues only a scalar request; Root still requires
    /// actual graph destruction and original endpoint ingestion before renewal.
    pub fn return_stopped_ordinary_native_epoch_runtime(
        &mut self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
    ) -> Result<(), NativeControlError> {
        // The same still-held operation may need another fresh epoch when Stop
        // revokes a newly prepared cohort before successor installation. There
        // is no current graph in that case, but actual endpoint return is still
        // required; the callback independently proves this vacant frontier.
        let vacant = self.status.native_effect_source().is_none()
            && self.status.recording_source().is_none()
            && self.status.applied_revision.load(Acquire) == source.audio_revision;
        if !self.native_custody
            || !self.candidate_root.ordinary_streams_configured()
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || (self.status.native_effect_source() != Some(source)
                && !(self.status.sampler_edit.ordinary_native_epoch_active()
                    && self.status.applied_audio_source().is_none()
                    && self.status.recording_source() == Some(source))
                && !vacant)
            || source.output_identity != self.candidate_root.root_id()
            || self.status.sampler_edit.native_epoch_context(fence) != Some(source.context)
        {
            return Err(NativeControlError::failed(
                "ordinary native epoch requires its observed stopped source",
            ));
        }
        let chunk = self
            .publications
            .write_chunk_uninit(1)
            .map_err(|_| NativeControlError::EpochPublicationBusy)?;
        chunk.fill_from_iter(std::iter::once(QueuedPublication::NativeEpoch {
            target: NativeEpochRuntimeTarget::Ordinary(source),
            fence,
        }));
        Ok(())
    }
    /// Renew custody of this exact loaded source after its original callback
    /// endpoint and every old graph reference returned. CLAP renews immediately. The VST3 binding is a
    /// pending operation: query facts, complete with actual presentation, then
    /// construct/loan fresh paired endpoints before proposing a successor graph.
    pub fn quiesce_native_source_preparation(
        &mut self,
        previous: Binding,
        graph: u64,
    ) -> Result<Binding, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::EpochOutputClosing);
        }
        self.candidate_root
            .quiesce_native_source_preparation(previous, graph, None)
    }

    /// Renew the exact SDK child and move its unclaimed editor receipt
    /// reservation to the resulting binding. The caller retains the same
    /// unique lease on refusal. Reserving the new binding does not acknowledge
    /// any accepted edit, nor does it install the successor graph.
    pub fn quiesce_native_source_with_editor_reservation(
        &mut self,
        previous: Binding,
        graph: u64,
        lease: &mut crate::RetiringEditLease,
    ) -> Result<Binding, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::EpochOutputClosing);
        }
        self.candidate_root
            .quiesce_native_source_preparation(previous, graph, Some(lease))
    }
    /// Reactivate this exact renewed reservation's stopped component and
    /// replace its facts before planning presentation and completing the epoch.
    /// May reset effect history. Some returns fresh facts, None retains a
    /// failed native owner for disposal, and Err refuses admission or close.
    /// The caller must rebuild compensation before publishing the successor.
    /// This operation runs only on control after actual graph and endpoint return.
    pub fn reactivate_native_source_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::ReactivationOutputClosing);
        }
        let result = self.candidate_root.reactivate_native_source(binding)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::ReactivationOutputClosing);
        }
        Ok(result)
    }
    /// Settle latency restarts on this exact stopped source reservation
    /// before completing its new epoch and preparing compensation.
    pub fn settle_native_latency_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::Facts>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::ReactivationOutputClosing);
        }
        self.candidate_root.settle_native_latency(binding)
    }
    /// Capture the original quiescent owner after actual graph/endpoint return.
    /// `binding` names Root's renewed reservation; the helper still acknowledges
    /// its old physical binding until the normal completion/resume transaction.
    /// Some is fresh bounded data only; None means native failure/close retained
    /// for normal progress/error/disposal recovery. Err is synchronous refusal.
    /// Keep last confirmed state on either refusal. Caller owns/accounting for
    /// the copied envelope; this does not install it or grant publication.
    pub fn capture_native_source_state_on_control(
        &mut self,
        binding: Binding,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<NativeDeviceState>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root
            .capture_native_source_state(binding, is_cancelled)
    }
    /// Apply parameter-only changes to Root's actual quiescent source after
    /// graph and endpoint return. Binding names the renewed reservation; the
    /// helper still validates its old physical epoch until normal resume.
    /// Some is stopped DSP/controller readback, not a canonical edit or resume.
    /// None is native failure/close retained for ordinary disposal; Err refuses
    /// admission. Keep confirmed state on either refusal and recheck document
    /// context before consuming the result. Never call on the audio callback.
    pub fn flush_native_source_parameters_on_control(
        &mut self,
        binding: Binding,
        parameters: &hex_plugin_host::transport::Parameters,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<hex_plugin_host::protocol::FlushedParameters>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        let result = self.candidate_root.flush_native_source_parameters(
            binding,
            parameters,
            is_cancelled,
        )?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        Ok(result)
    }

    pub(crate) fn acquire_warm_scratch_native_source_on_control(
        &mut self,
        key: crate::candidate_custody::WarmScratchKey,
        expected_state: Option<&NativeDeviceState>,
    ) -> Option<crate::candidate_custody::WarmScratchAcquisition> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .acquire_warm_scratch_native_source(key, expected_state)
    }

    pub(crate) fn park_warm_scratch_native_source_on_control(
        &mut self,
        scratch: Binding,
        key: crate::candidate_custody::WarmScratchKey,
        clean_restored: bool,
    ) -> bool {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return false;
        }
        self.candidate_root
            .park_warm_scratch_native_source(scratch, key, clean_restored)
    }

    pub(crate) fn disable_warm_scratch_native_source_on_control(&mut self, original: Binding) {
        if self.native_custody {
            self.candidate_root
                .disable_warm_scratch_native_source(original);
        }
    }

    pub(crate) fn restore_native_source_state_on_control(
        &mut self,
        binding: Binding,
        state: NativeDeviceState,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<(hex_plugin_host::protocol::Facts, u16, u8)>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native restore output is closing",
            ));
        }
        let result =
            self.candidate_root
                .restore_native_source_state(binding, state, is_cancelled)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native restore output is closing",
            ));
        }
        Ok(result)
    }

    pub(crate) fn read_quiescent_authored_metadata_on_control(
        &mut self,
        binding: Binding,
        class: hex_plugin_state::ClassId,
        ids: &[u32],
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<hex_plugin_host::native::AuthoredParameterMetadata>, NativeControlError>
    {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native metadata output is closing",
            ));
        }
        let result = self.candidate_root.read_quiescent_authored_metadata(
            binding,
            class,
            ids,
            is_cancelled,
        )?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native metadata output is closing",
            ));
        }
        Ok(result)
    }
}
