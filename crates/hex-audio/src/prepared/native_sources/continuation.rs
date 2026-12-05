//! Fenced quantum observations and ordinary native parameter continuation.
use super::*;

/// A copied callback observation correlated with a particular stopped fence.
/// It proves neither graph membership nor continued validity after that fence
/// changes, and grants no ownership or publication authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FencedNativeQuantum {
    source: AppliedAudioSource,
    fence: StoppedEditFence,
    quantum: crate::plugin_worker::CommittedQuantum,
}

impl FencedNativeQuantum {
    pub fn observation(&self) -> crate::plugin_worker::CommittedQuantum {
        self.quantum
    }
}

/// Exact control-side input and canonical contexts for one ordinary native
/// parameter continuation. This describes the requested transaction; it is
/// not a callback, native source, or graph publication acknowledgement.
#[derive(Clone, Copy)]
pub struct NativeParameterContinuationRequest<'a> {
    pub source: AppliedAudioSource,
    pub transport_epoch: u64,
    pub playing: bool,
    pub successor: hex_engine::AudioSourceContext,
    pub identity: ProcessorInstanceIdentity,
    pub binding: Binding,
    pub previous_state: &'a NativeDeviceState,
    pub capture: NativeParameterContinuationCapture<'a>,
}

/// Exact worker input and its captured state for an ordinary continuation.
#[derive(Clone, Copy)]
pub enum NativeParameterContinuationCapture<'a> {
    Point {
        fact: &'a NativeWorkerStateAfterParameter,
        parameter: u32,
        normalized: f64,
    },
    Guarded {
        fact: &'a NativeWorkerStateAfterGuardedWrite,
        /// The same opaque capture with canonical host metadata.
        state: &'a NativeDeviceState,
    },
}

impl<'a> NativeParameterContinuationCapture<'a> {
    pub fn state(self) -> &'a NativeDeviceState {
        match self {
            Self::Point { fact, .. } => fact.state(),
            Self::Guarded { state, .. } => state,
        }
    }

    fn matches_input(self) -> bool {
        match self {
            Self::Point {
                fact,
                parameter,
                normalized,
            } => {
                fact.parameter() == parameter
                    && fact.normalized_input().to_bits() == normalized.to_bits()
            }
            Self::Guarded { fact, state } => {
                state.shares_payload_storage_with(fact.state()) && state.processing_eq(fact.state())
            }
        }
    }
}

pub(super) fn allows_continuation_profile(
    is_instrument: bool,
    bypassed: bool,
    guarded: bool,
    stopped_idle_point: bool,
) -> bool {
    !is_instrument || (!bypassed && (guarded || stopped_idle_point))
}

pub(super) fn stopped_program_frontier(
    quantum: hex_plugin_host::transport::QuantumObservation,
    worker: hex_engine::ForeignProgramFrontier,
) -> hex_engine::ForeignProgramFrontier {
    use crate::plugin_worker::CommittedQuantumState;
    use hex_plugin_host::transport::QuantumObservation;
    let open_quantum = match quantum {
        QuantumObservation::Committed(quantum) => match quantum.state {
            CommittedQuantumState::OpenProgram(key) => Some(key),
            CommittedQuantumState::Closed | CommittedQuantumState::OpenUnprogrammed => None,
        },
        QuantumObservation::Untouched(_) => None,
    };
    hex_engine::ForeignProgramFrontier::Stopped {
        open_quantum,
        worker_empty: worker == hex_engine::ForeignProgramFrontier::Empty,
    }
}

impl PublicationControl {
    /// Reserve the exact source before retirement for an acknowledged editor
    /// receipt drain. Transfer the lease to Root cleanup if the output closes
    /// first, so the original worker stays owned until its receipts resolve.
    pub fn reserve_native_retiring_edits_on_control(
        &mut self,
        binding: Binding,
    ) -> Result<crate::RetiringEditLease, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("native edit output is closing"));
        }
        crate::RetiringEditLease::reserve(&self.candidate_root, binding)
    }

    fn stopped_native_quantum_fence_matches(
        &self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
    ) -> bool {
        self.native_custody
            && self
                .status
                .stopped_native_source_fence_matches(source, fence)
    }

    /// Read only while the exact stopped native fence remains ready. The
    /// observation may advance as the callback runs even while the graph is
    /// fenced; callers must independently prove graph membership and the
    /// lifetime of any history selected from it.
    pub fn try_fenced_native_quantum_on_control(
        &self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
        binding: Binding,
    ) -> Result<Option<FencedNativeQuantum>, NativeControlError> {
        if binding.root != source.output_identity
            || !self.stopped_native_quantum_fence_matches(source, fence)
        {
            return Err(NativeControlError::failed(
                "native quantum fence is not current",
            ));
        }
        let quantum = self.try_native_source_committed_quantum_on_control(binding)?;
        if !self.stopped_native_quantum_fence_matches(source, fence) {
            return Err(NativeControlError::failed(
                "native quantum fence is not current",
            ));
        }
        Ok(quantum.map(|quantum| FencedNativeQuantum {
            source,
            fence,
            quantum,
        }))
    }

    /// Combine the exact original callback's last coherent quantum and worker
    /// pickup while the same stopped source fence remains ready. A proven
    /// untouched pair is distinct from an absent or unavailable observation.
    /// The worker's Unknown or keyed pickup is never promoted to an empty receipt. This is a control-side
    /// observation only: callers must prove installed predecessor membership,
    /// establish which programs can still be needed, and hold the fence until
    /// the successor is installed or refused.
    /// Typed variant of [`Self::try_fenced_native_program_frontier_on_control`]
    /// returning [`NativeControlError`] so callers can retry transient lock
    /// contention exhaustively without matching error strings.
    pub fn try_fenced_native_program_frontier_typed_on_control(
        &self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
        binding: Binding,
    ) -> Result<hex_engine::ForeignProgramFrontier, NativeControlError> {
        if binding.root != source.output_identity
            || !self.stopped_native_quantum_fence_matches(source, fence)
        {
            return Err(NativeControlError::failed(
                "native quantum fence is not current",
            ));
        }
        let quantum = self
            .candidate_root
            .try_native_source_quantum_observation(binding)?
            .ok_or_else(|| NativeControlError::failed("native callback quantum is unavailable"))?;
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native source control is closing",
            ));
        }
        let worker = self
            .candidate_root
            .try_native_source_program_frontier(binding)?;
        if !self.stopped_native_quantum_fence_matches(source, fence) {
            return Err(NativeControlError::failed(
                "native quantum fence is not current",
            ));
        }
        Ok(stopped_program_frontier(quantum, worker))
    }

    pub fn try_fenced_native_program_frontier_on_control(
        &self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
        binding: Binding,
    ) -> Result<hex_engine::ForeignProgramFrontier, NativeControlError> {
        self.try_fenced_native_program_frontier_typed_on_control(source, fence, binding)
    }

    /// Recheck the correlated fence only; this does not assert the callback
    /// observation is still the most recent quantum.
    pub fn fenced_native_quantum_fence_is_ready(&self, checkpoint: FencedNativeQuantum) -> bool {
        self.stopped_native_quantum_fence_matches(checkpoint.source, checkpoint.fence)
    }

    /// Admit and enqueue one exact original-worker continuation. The candidate
    /// owns both states, and the publication owns the source observation and
    /// matching native references until returned on control. The callback still
    /// revalidates the source, endpoint and transport before preview and commit.
    /// An enabled instrument without authored input or modulation may keep its
    /// worker for a guarded editor capture or a stopped idle-flushed point
    /// capture. Running instrument point captures continue to use the separate
    /// live override protocol.
    pub fn publish_native_parameter_continuation_on_control<E>(
        &mut self,
        mut playback: Playback,
        request: NativeParameterContinuationRequest<'_>,
        admit: impl FnOnce(
            hex_engine::native_device_resources::DeviceResourceAdmission<'_>,
        ) -> Result<(), E>,
    ) -> Result<u64, AdmittedPublishError<E>> {
        let failure = |reason, playback| {
            AdmittedPublishError::Publication(PublishError {
                kind: PublishErrorKind::Other,
                reason,
                playback: Box::new(playback),
            })
        };
        if self.status.device_fault.load(Acquire)
            || self.status.render_fault.load(Acquire)
            || request.binding.root != request.source.output_identity
            || request.identity.device_id() != request.binding.instance
            || request.successor.project_generation != request.source.context.project_generation
            || request.source.context.editor_revision.checked_add(1)
                != Some(request.successor.editor_revision)
            || self.status.native_parameter_source(request.playing)
                != Some((request.source, request.transport_epoch))
            || !request.capture.matches_input()
        {
            return Err(failure(
                "native continuation source or input differs",
                playback,
            ));
        }
        let guarded = matches!(
            request.capture,
            NativeParameterContinuationCapture::Guarded { .. }
        );
        let stopped_idle_point = matches!(
            request.capture,
            NativeParameterContinuationCapture::Point { fact, .. }
                if !request.playing
                    && fact.application()
                        == crate::plugin_worker::NativeWorkerParameterApplication::IdleFlushed
        );
        let captured = request.capture.state();
        let matching = playback
            .foreign_nodes_on_control()
            .filter(|node| {
                node.owner == request.identity.owner()
                    && node.device_id == request.identity.device_id()
                    && node.configuration.as_ref().is_some_and(|state| {
                        state.shares_payload_storage_with(captured) && **state == *captured
                    })
                    && node.foreign_processor().is_some_and(|prepared| {
                        prepared.binding() == Some(request.binding)
                            && node.automation.is_empty()
                            && node.modulation.is_none()
                            && allows_continuation_profile(
                                prepared.is_instrument_profile(),
                                node.bypassed,
                                guarded,
                                stopped_idle_point,
                            )
                    })
            })
            .count();
        if matching != 1 {
            return Err(failure("native continuation candidate differs", playback));
        }
        let observed = match request.capture {
            NativeParameterContinuationCapture::Point { fact, .. } => {
                self.observe_native_sequenced_capture_input_on_control(request.binding, fact)
            }
            NativeParameterContinuationCapture::Guarded { fact, .. } => self
                .candidate_root
                .observe_guarded_capture_input(request.binding, fact),
        };
        let observation = match observed {
            Ok(Some(observation)) => observation,
            Ok(None) => {
                return Err(failure(
                    "native continuation input is no longer current",
                    playback,
                ));
            }
            Err(NativeControlError::PreparationBusy) => {
                return Err(AdmittedPublishError::Publication(PublishError {
                    kind: PublishErrorKind::GraphPreparationBusy,
                    reason: "native preparation is busy",
                    playback: Box::new(playback),
                }));
            }
            Err(NativeControlError::CaptureMailboxBusy) => {
                return Err(failure("native capture mailbox is busy", playback));
            }
            Err(_) => {
                return Err(failure(
                    "native continuation input is no longer current",
                    playback,
                ));
            }
        };
        if playback.has_foreign_continuation_states() {
            if !playback.foreign_continuation_states_match_on_control(
                request.identity,
                request.binding,
                request.previous_state,
                request.capture.state(),
            ) {
                return Err(failure(
                    "native continuation candidate states differ",
                    playback,
                ));
            }
        } else if playback
            .retain_foreign_continuation_states_on_control(
                request.identity,
                request.binding,
                request.previous_state.clone(),
                request.capture.state().clone(),
            )
            .is_err()
        {
            return Err(failure(
                "native continuation state retention refused",
                playback,
            ));
        }
        self.publish_admitted_with_source(
            playback,
            AdmittedPublishOptions {
                policy: PublicationPolicy::InheritUnderNativeParameter {
                    source: request.source,
                    transport_epoch: request.transport_epoch,
                    playing: request.playing,
                },
                control_context_generation: request.successor.project_generation,
                source_context: Some(request.successor),
                admission: None,
                native_continuation: Some(observation),
            },
            admit,
        )
    }

    /// Typed variant of [`Self::try_native_source_approves_captured_state_on_control`]
    /// returning [`NativeControlError`] so callers can retry transient lock
    /// contention exhaustively without matching error strings.
    pub fn try_native_source_approves_captured_state_typed_on_control(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Result<bool, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native captured-state output is closing",
            ));
        }
        self.candidate_root
            .try_native_source_approves_captured_state(binding, state)
    }
    /// Definite correspondence or a specific unavailable/busy observation.
    /// A control caller must not turn contention into a negative approval or
    /// use this observation as graph/native admission authority.
    pub fn try_native_source_approves_captured_state_on_control(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Result<bool, NativeControlError> {
        self.try_native_source_approves_captured_state_typed_on_control(binding, state)
    }
    /// Mark the exact original worker's completed capture as source-corresponding.
    /// This is not a processing-profile approval or graph publication permit.
    pub fn approve_native_sequenced_capture_on_control(
        &self,
        binding: Binding,
        fact: &crate::plugin_worker::NativeWorkerStateAfterParameter,
    ) -> Result<NativeDeviceState, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native captured-state output is closing",
            ));
        }
        let state = self
            .candidate_root
            .approve_native_sequenced_capture(binding, fact)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native captured-state output is closing",
            ));
        }
        Ok(state)
    }

    /// Mark the exact guarded capture as source-corresponding. Processing
    /// approval remains separate, and publication rechecks the input generation.
    pub fn approve_native_guarded_capture_on_control(
        &self,
        binding: Binding,
        fact: &NativeWorkerStateAfterGuardedWrite,
    ) -> Result<NativeDeviceState, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native captured-state output is closing",
            ));
        }
        let state = self
            .candidate_root
            .approve_native_guarded_capture(binding, fact)?;
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native captured-state output is closing",
            ));
        }
        Ok(state)
    }

    pub(crate) fn approve_native_canonical_processing_on_control(
        &self,
        facts: &crate::plugin_effects::CapturedCanonicalBases,
    ) -> Result<NativeDeviceState, NativeControlError> {
        let matches = || facts.matches_output_on_control(self);
        if !self.native_custody || !matches() {
            return Err(NativeControlError::failed(
                "native processing approval source changed",
            ));
        }
        let state = self
            .candidate_root
            .approve_native_canonical_processing(facts)?;
        if !matches() {
            return Err(NativeControlError::failed(
                "native processing approval source changed",
            ));
        }
        Ok(state)
    }

    /// Processing-profile correspondence only; native graph admission and
    /// actual parameter/Main delivery remain separate owner checks.
    pub fn native_source_approves_processing_state_on_control(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Option<bool> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .native_source_approves_processing_state(binding, state)
    }
    pub(crate) fn approve_native_manual_base_on_control(
        &self,
        captured: &crate::plugin_effects::manual_base_capture::CompletedManualBase,
    ) -> Result<NativeDeviceState, NativeControlError> {
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || !captured.matches_source(&self.status)
        {
            return Err(NativeControlError::failed(
                "native manual base source changed",
            ));
        }
        let state = self.candidate_root.approve_native_manual_base(captured)?;
        if !captured.matches_source(&self.status) || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native manual base source changed",
            ));
        }
        Ok(state)
    }

    /// Read source correspondence only. This does not admit a graph, restore
    /// SDK state, or prove that the captured parameter reached final Main.
    pub fn native_source_approves_captured_state_on_control(
        &self,
        binding: Binding,
        state: &NativeDeviceState,
    ) -> Option<bool> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root
            .native_source_approves_captured_state(binding, state)
    }
}
