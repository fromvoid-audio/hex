//! Canonical source checks, parameter/editor delivery, guarded writes, and edit polling.
use super::*;

impl Status {
    pub(crate) fn canonical_source_matches(
        &self,
        (source, epoch, playing): (AppliedAudioSource, u64, bool),
        fence: Option<StoppedEditFence>,
    ) -> bool {
        if self.closing.load(Acquire) {
            return false;
        }
        match fence {
            None => self.native_parameter_source(playing) == Some((source, epoch)),
            Some(fence) => {
                !playing
                    && !self.playing.load(Acquire)
                    && self.pending_stop_marker.load(Acquire) == 0
                    && self.transport_epoch.load(Acquire) == epoch
                    && self.sampler_edit.ready_transport_epoch.load(Acquire) == epoch
                    && self.applied_revision.load(Acquire) == source.audio_revision
                    && self.sampler_edit.ordinary_native_epoch_active()
                    && self.sampler_edit.matches_source(fence, source)
            }
        }
    }
}

impl PublicationControl {
    pub(crate) fn canonical_source_matches_on_control(
        &self,
        source: (AppliedAudioSource, u64, bool),
        fence: Option<StoppedEditFence>,
    ) -> bool {
        if !self.native_custody || self.output_identity() != Some(source.0.output_identity) {
            return false;
        }
        self.status.canonical_source_matches(source, fence)
            && fence.is_none_or(|fence| {
                self.stopped_edit_fence_state(fence) == StoppedEditFenceState::Ready
            })
    }

    pub(crate) fn native_fenced_base_capture_source(
        &self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
        binding: Binding,
        canonical: &NativeDeviceState,
    ) -> Result<(u32, u64, crate::plugin_effects::BaseCaptureSource), NativeControlError> {
        let epoch = self.status.transport_epoch.load(Acquire);
        if binding.root != source.output_identity
            || !self.canonical_source_matches_on_control((source, epoch, false), Some(fence))
        {
            return Err(NativeControlError::failed(
                "native base capture requires its held ordinary restore fence",
            ));
        }
        let original = self
            .candidate_root
            .native_source_for_base_capture(binding, canonical, false)?;
        Ok((self.rate, epoch, original))
    }

    pub(crate) fn native_base_capture_source(
        &self,
        expected: AppliedAudioSource,
        binding: Binding,
        canonical: &NativeDeviceState,
        playing: bool,
    ) -> Result<(u32, u64, crate::plugin_effects::BaseCaptureSource), NativeControlError> {
        let (_, epoch) = self
            .status
            .native_parameter_source(playing)
            .filter(|(source, _)| *source == expected)
            .filter(|_| {
                self.native_custody && self.output_identity() == Some(expected.output_identity)
            })
            .filter(|_| binding.root == expected.output_identity)
            .ok_or_else(|| {
                NativeControlError::failed(
                    "native base capture requires the current ordinary processor",
                )
            })?;
        let source = self
            .candidate_root
            .native_source_for_base_capture(binding, canonical, playing)?;
        Ok((self.rate, epoch, source))
    }

    pub(crate) fn native_saved_base_capture_source(
        &self,
        binding: Binding,
        canonical: &NativeDeviceState,
    ) -> Result<(u32, crate::plugin_effects::BaseCaptureSource), NativeControlError> {
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || self.output_identity() != Some(binding.root)
        {
            return Err(NativeControlError::failed(
                "native saved base capture output differs or is closing",
            ));
        }
        // Save may follow a pending ordinary publication or stopped playback.
        // Its caller retains exact captured data and canonical source identity.
        // This private scratch never needs or claims a live callback witness.
        let source = self
            .candidate_root
            .native_source_for_base_capture(binding, canonical, false)?;
        Ok((self.rate, source))
    }

    /// Admit one actual PCM point and reserve its final Main delivery witness
    /// before the worker request becomes visible. Failed reservation admits no
    /// point. Both returned handles retain exact terminal custody through late
    /// close. Drain the witness before another observation or publication.
    /// Compensated pre-roll keeps this input queued until the accepted quantum
    /// starts on a known Arrangement origin.
    pub fn begin_native_source_parameter_change_with_delivery_on_control(
        &mut self,
        source: AppliedAudioSource,
        binding: Binding,
        id: u32,
        normalized: f64,
    ) -> Result<
        (
            crate::plugin_worker::NativeWorkerParameterChange,
            crate::foreign_parameter_delivery::Target,
        ),
        NativeControlError,
    > {
        self.require_parameter_delivery_source(source, binding)?;
        let status = &self.status;
        let delivery = self
            .foreign_parameter_delivery
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("vst3 delivery reader is retired"))?;
        self.candidate_root.native_parameter_change_with_before(
            binding,
            id,
            normalized,
            |request| {
                let (binding, operation, parameter) =
                    request.delivery_identity().ok_or_else(|| {
                        NativeControlError::failed(
                            "vst3 delivery requires a PCM parameter operation",
                        )
                    })?;
                delivery
                    .begin(status, source, binding, operation, parameter)
                    .map_err(NativeControlError::failed)
            },
        )
    }

    /// Atomically reserve final Main delivery for a held target's Begin/Change
    /// or its exclusive Release. The release receipt carries the actual origin
    /// of the first successful SDK quantum with authored delivery restored.
    /// Observed input remains queued during compensated pre-roll until that
    /// quantum starts on a known Arrangement origin. Stop and queued withdrawal
    /// retain their ordinary independent terminal paths.
    pub fn native_source_parameter_hold_with_delivery_on_control(
        &mut self,
        source: AppliedAudioSource,
        binding: Binding,
        command: crate::plugin_worker::NativeParameterHold<'_>,
    ) -> Result<
        (
            crate::plugin_worker::NativeWorkerParameterChange,
            crate::foreign_parameter_delivery::Target,
        ),
        NativeControlError,
    > {
        self.require_parameter_delivery_source(source, binding)?;
        let status = &self.status;
        let delivery = self
            .foreign_parameter_delivery
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("vst3 delivery reader is retired"))?;
        self.candidate_root
            .native_parameter_hold_with_before(binding, command, |request| {
                let (binding, operation, parameter) =
                    request.delivery_identity().ok_or_else(|| {
                        NativeControlError::failed(
                            "vst3 delivery requires a PCM parameter operation",
                        )
                    })?;
                delivery
                    .begin(status, source, binding, operation, parameter)
                    .map_err(NativeControlError::failed)
            })
    }

    fn require_parameter_delivery_source(
        &self,
        source: AppliedAudioSource,
        binding: Binding,
    ) -> Result<(), NativeControlError> {
        if self.foreign_parameter_delivery.is_none() {
            return Err(NativeControlError::failed(
                "vst3 delivery reader is retired",
            ));
        }
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || self.output_identity() != Some(source.output_identity)
            || binding.root != source.output_identity
            || self
                .candidate_root
                .try_native_source_endpoint_installed(binding)?
                != Some(true)
        {
            return Err(NativeControlError::failed(
                "vst3 delivery source differs or is closing",
            ));
        }
        Ok(())
    }

    /// Passive observation of a verified playing worker. This does not
    /// authorize a value change, retain the Root, or consume controller edits.
    pub fn arm_native_source_editor_delivery_on_control(
        &mut self,
        source: AppliedAudioSource,
        binding: Binding,
    ) -> Result<crate::foreign_parameter_delivery::editor::Target, NativeControlError> {
        self.require_parameter_delivery_source(source, binding)?;
        self.foreign_editor_delivery
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("vst3 editor delivery reader is retired"))?
            .begin(&self.status, source, binding, None, None, |scope| {
                self.candidate_root
                    .arm_native_editor_pcm(binding, scope, None)
            })
    }

    /// Arm one exclusive original SDK editor target for compensated delivery.
    /// While live, the existing native parameter input reservation excludes
    /// another host gesture from taking the same output.
    pub fn arm_native_source_editor_touch_delivery_on_control(
        &mut self,
        source: AppliedAudioSource,
        transport_epoch: u64,
        binding: Binding,
        touch: crate::foreign_parameter_delivery::editor::TouchPlan,
    ) -> Result<crate::foreign_parameter_delivery::editor::Target, NativeControlError> {
        self.require_parameter_delivery_source(source, binding)?;
        self.foreign_editor_delivery
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("vst3 editor delivery reader is retired"))?
            .begin(
                &self.status,
                source,
                binding,
                Some(transport_epoch),
                Some(Arc::clone(&self.status)),
                |scope| {
                    self.candidate_root.arm_native_editor_pcm(
                        binding,
                        scope,
                        Some(
                            crate::foreign_parameter_delivery::editor::TouchAdmission::Single(
                                touch,
                            ),
                        ),
                    )
                },
            )
    }

    /// Arm the exact prepared group on its original source. Targets must
    /// already have owned read/Base anchors, including unlaned Base values.
    pub fn arm_native_source_editor_group_delivery_on_control(
        &mut self,
        source: AppliedAudioSource,
        transport_epoch: u64,
        binding: Binding,
        targets: &[hex_plugin_host::protocol::EditorTouchTarget],
    ) -> Result<crate::foreign_parameter_delivery::editor::Target, NativeControlError> {
        self.require_parameter_delivery_source(source, binding)?;
        self.foreign_editor_delivery
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("vst3 editor delivery reader is retired"))?
            .begin(
                &self.status,
                source,
                binding,
                Some(transport_epoch),
                Some(Arc::clone(&self.status)),
                |scope| {
                    self.candidate_root.arm_native_editor_pcm(
                        binding,
                        scope,
                        Some(
                            crate::foreign_parameter_delivery::editor::TouchAdmission::Group(
                                targets,
                            ),
                        ),
                    )
                },
            )
    }

    pub fn cancel_native_source_editor_delivery_on_control(
        &mut self,
        target: crate::foreign_parameter_delivery::editor::Target,
    ) -> bool {
        self.foreign_editor_delivery
            .as_ref()
            .is_some_and(|delivery| delivery.cancel(target))
    }

    pub fn try_native_source_editor_delivery_on_control(
        &mut self,
    ) -> Option<crate::foreign_parameter_delivery::editor::Receipt> {
        self.foreign_editor_delivery.as_mut()?.try_receipt()
    }

    pub fn native_source_editor_confirmed_sequence_on_control(
        &self,
        target: crate::foreign_parameter_delivery::editor::Target,
    ) -> Option<u64> {
        self.foreign_editor_delivery
            .as_ref()?
            .confirmed_sequence(target)
    }

    /// Detach the exact editor scope's observation before output relinquish.
    /// This publication cannot admit another editor scope after transfer.
    pub fn retire_native_source_editor_delivery_on_control(
        &mut self,
    ) -> Option<crate::foreign_parameter_delivery::editor::Retired> {
        self.foreign_editor_delivery.as_ref()?.target()?;
        self.foreign_editor_delivery.take()?.retire()
    }

    pub fn cancel_native_source_parameter_delivery_on_control(
        &mut self,
        target: crate::foreign_parameter_delivery::Target,
    ) -> bool {
        self.foreign_parameter_delivery
            .as_mut()
            .is_some_and(|delivery| delivery.cancel(target))
    }

    pub fn try_native_source_parameter_delivery_on_control(
        &mut self,
    ) -> Option<crate::foreign_parameter_delivery::Receipt> {
        self.foreign_parameter_delivery
            .as_mut()?
            .try_receipt(&self.status)
    }

    /// Detach the one outstanding witness before relinquishing this output.
    /// New confirmed inputs on this publication are permanently refused. The
    /// non-Clone reader retains bounded Copy receipt channels and status only,
    /// never Root, SDK workers, PCM or a native output lease. Its poll/drop and
    /// final channel destruction belong on control, after callback activity.
    pub fn retire_native_source_parameter_delivery_on_control(
        &mut self,
    ) -> Option<crate::foreign_parameter_delivery::Retired> {
        self.foreign_parameter_delivery.as_ref()?.target()?;
        let delivery = self.foreign_parameter_delivery.take()?;
        delivery.retire(Arc::clone(&self.status))
    }

    /// Queue a live hold on the selected original worker. A begin/change
    /// requires the exact applied ordinary source and a running transport.
    /// Release stays with the original worker even if its editor revision
    /// changed or playback is paused. A release queued while paused is
    /// consumed before authored delivery in the next actual PCM quantum.
    /// A returned token keeps its ordinary progress/drain custody
    /// if the output starts closing after admission.
    pub fn native_source_parameter_hold_on_control(
        &mut self,
        expected: AppliedAudioSource,
        binding: Binding,
        command: crate::plugin_worker::NativeParameterHold<'_>,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterChange, NativeControlError> {
        use crate::plugin_worker::NativeParameterHold;
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || self.output_identity() != Some(expected.output_identity)
            || binding.root != expected.output_identity
        {
            return Err(NativeControlError::failed(
                "native parameter hold output differs or is closing",
            ));
        }
        if !matches!(command, NativeParameterHold::Release { .. }) {
            if !self.status.playing.load(Acquire) {
                return Err(NativeControlError::failed(
                    "native parameter hold requires running playback",
                ));
            }
            if self
                .status
                .live_native_parameter_source()
                .map(|(source, _)| source)
                != Some(expected)
                || self
                    .candidate_root
                    .try_native_source_endpoint_installed(binding)?
                    != Some(true)
            {
                return Err(NativeControlError::failed(
                    "native parameter hold source is not applied",
                ));
            }
        }
        self.candidate_root.native_parameter_hold(binding, command)
    }

    /// Queue one validated raw SDK parameter input on the original live source.
    /// While playing, an actual PCM quantum consumes it. While idle, the same
    /// serialized source flushes the point and acknowledges controller readback
    /// without advancing PCM. After revocation, admission observes its healthy
    /// worker join and the exact stopped-input drain performs that SDK exchange.
    /// Validate current metadata/writability at the caller. Once admitted, the
    /// caller receives the exact operation token even if output closure races
    /// admission. Retain it through its actual terminal or original worker
    /// release; a returned token does not establish continued source liveness.
    /// Processing progress below grants no canonical/state installation.
    pub fn begin_native_source_parameter_change_on_control(
        &mut self,
        binding: Binding,
        id: u32,
        normalized: f64,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterChange, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        self.candidate_root.begin_native_parameter_change(
            binding,
            id,
            normalized,
            !self.status.playing.load(Acquire),
        )
    }
    /// True only if the exact queued input was withdrawn before processing.
    /// An in-flight operation must reach its real terminal; this does not roll
    /// back third-party DSP or acknowledge canonical gesture cancellation.
    pub fn withdraw_native_source_parameter_change_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<bool, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        let result = self
            .candidate_root
            .withdraw_native_parameter_change(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        Ok(result)
    }
    /// Actual SDK input exchange progress, not controller readback, final host
    /// delivery or canonical authority. Exact source/token/context checks and
    /// captured-state validation remain required before a project/history edit.
    pub fn poll_native_source_parameter_change_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_native_parameter_change(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        Ok(result)
    }
    /// Consume an exact stopped input's real SDK terminal after the original
    /// worker joins. Pending never fabricates a result; Processed does not
    /// imply callback delivery or canonical acceptance. Root must drain before
    /// quiescing this source, and an old token cannot address a new epoch.
    pub fn drain_stopped_native_source_parameter_change_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerParameterChange,
    ) -> Result<crate::plugin_worker::NativeWorkerParameterProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        let result = self
            .candidate_root
            .drain_stopped_native_parameter_change(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        Ok(result)
    }
    /// Queue one bounded conditional write on the exact accepted source.
    /// Keep the token until its terminal or until the original worker releases.
    /// This does no native I/O on the caller and grants no project authority.
    pub fn begin_native_source_guarded_editor_write_on_control(
        &mut self,
        binding: Binding,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
    ) -> Result<crate::plugin_worker::NativeWorkerControllerQuery, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native guarded editor write output is closing",
            ));
        }
        self.candidate_root.begin_guarded_editor_write(
            binding,
            expected_editor_admission,
            points,
            None,
        )
    }

    /// Enqueue the next replay or compensating write only while the exact
    /// preceding SDK write owns host input. The helper checks its editor
    /// admission frontier before applying the new values.
    pub fn begin_native_source_guarded_editor_write_after_on_control(
        &mut self,
        binding: Binding,
        expected_editor_admission: u64,
        previous: &NativeWorkerControllerQuery,
        points: &[(u32, f64)],
    ) -> Result<NativeWorkerControllerQuery, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native guarded editor write output is closing",
            ));
        }
        self.candidate_root.begin_guarded_editor_write(
            binding,
            expected_editor_admission,
            points,
            Some(previous),
        )
    }

    /// Read the original write's SDK terminal. Source changes can suppress
    /// delivery even if the SDK processed the write. Session owns disposition.
    pub fn poll_native_source_guarded_editor_write_on_control(
        &mut self,
        binding: Binding,
        token: &crate::plugin_worker::NativeWorkerControllerQuery,
    ) -> Result<crate::plugin_worker::NativeWorkerGuardedEditorWriteProgress, NativeControlError>
    {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native guarded editor write output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_guarded_editor_write(binding, token)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native guarded editor write output is closing",
            ));
        }
        Ok(result)
    }

    /// Query actual SDK controller metadata through the original Root effect
    /// or loan worker. Busy/preparing/quiescent/closing sources refuse without
    /// replacing them. Normally stopped transport uses its joined original
    /// worker. An admitted token is returned even if close races admission;
    /// the caller retains it until its exact terminal or worker release. A
    /// token does not imply that the source remains open. Neither admission nor
    /// copied metadata grants edit authority.
    pub fn begin_native_source_controller_query_on_control(
        &mut self,
        binding: Binding,
        query: impl Into<hex_plugin_host::protocol::ControllerRequest>,
    ) -> Result<crate::plugin_worker::NativeWorkerControllerQuery, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native controller output is closing",
            ));
        }
        self.candidate_root
            .begin_native_controller_query(binding, query.into())
    }
    /// Consume only the exact source/worker query terminal. Recheck the owning
    /// document/device context before using these copied observations in UI.
    /// Source revocation wins over a late result; close suppresses delivery.
    pub fn poll_native_source_controller_query_on_control(
        &mut self,
        binding: Binding,
        request: &crate::plugin_worker::NativeWorkerControllerQuery,
    ) -> Result<crate::plugin_worker::NativeWorkerControllerProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native controller output is closing",
            ));
        }
        let result = self
            .candidate_root
            .poll_native_controller_query(binding, request)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native controller output is closing",
            ));
        }
        Ok(result)
    }
    /// Request/read ordered native controller callbacks through the actual
    /// original effect or loan control. None is pending; Some consumes at most
    /// eight receipts. Call regularly while observing an editor: bounded full
    /// queues backpressure, never coalesce gesture boundaries. Wrong/closed/
    /// revoked sources refuse admission. Once admitted, a pending read or
    /// consumed receipt is returned even if close races the call. Native
    /// receipts grant no canonical automation or future-liveness authority;
    /// source terminal cancels pending observations.
    pub fn poll_native_source_parameter_edits_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::ParameterEdits>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("native edit output is closing"));
        }
        self.candidate_root.native_source_parameter_edits(binding)
    }
    /// Observe the exact live worker's edit receipts and uncovered latency
    /// restart. Opt in only when the consumer can restore the stopped source.
    /// While the transport is idle, the same worker applies one pending batch
    /// without advancing its PCM prefix.
    pub fn poll_native_source_recovery_edits_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<Option<hex_plugin_host::protocol::RecoveryEdits>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("native edit output is closing"));
        }
        self.candidate_root
            .native_source_recovery_edits(binding, !self.status.playing.load(Acquire))
    }
    /// Recover only an earlier admitted edit read from the exact stopped
    /// worker while its original source remains accepted by this output.
    /// The returned batch belongs to the caller even if close races the read.
    pub fn poll_native_source_stopped_edits_on_control(
        &mut self,
        binding: Binding,
        recovery: bool,
    ) -> Result<crate::plugin_worker::StoppedEditProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("native edit output is closing"));
        }
        self.candidate_root
            .native_source_stopped_edits(binding, recovery)
    }
    /// Apply at most one original editor batch after the healthy worker's
    /// transport returned. The exact idle fence must still match. Once read,
    /// the receipt belongs to the caller even if that fence changes.
    pub fn poll_native_source_joined_idle_edits_on_control(
        &mut self,
        binding: Binding,
        witness: (AppliedAudioSource, u64),
    ) -> Result<hex_plugin_host::protocol::RecoveryEdits, NativeControlError> {
        if binding.root != witness.0.output_identity
            || !self.canonical_source_matches_on_control((witness.0, witness.1, false), None)
        {
            return Err(NativeControlError::failed(
                "native stopped edit source changed",
            ));
        }
        self.candidate_root.native_source_joined_idle_edits(binding)
    }
    /// Inspect latest processor parameter values through the actual original
    /// Root-held effect or its unique loan control. Wrong/closed/revoked sources
    /// refuse; busy is a read refusal, not consumption or transport cancellation.
    /// Values and their worker prefix are processing observations, not authored
    /// edits, final callback delivery or graph/canonical installation authority.
    pub fn native_source_parameter_values_on_control(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_worker::NativeParameterValues, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        let result = self
            .candidate_root
            .native_source_parameter_values(binding)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native parameter output is closing",
            ));
        }
        Ok(result)
    }
}
