//! Native source preparation lifecycle, effect startup, metadata queries, and endpoint publication.
use super::*;

impl PublicationControl {
    /// Control worker only. Wait for one bounded reply without suspending the graph.
    pub fn capture_clap_on_control(
        &self,
        binding: Binding,
    ) -> Result<NativeDeviceState, NativeControlError> {
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native capture output is closing",
            ));
        }
        self.candidate_root.capture_clap_on_control(binding)
    }

    /// Queue a visibility change, or pass None to poll the same live helper.
    pub fn clap_editor_on_control(
        &self,
        binding: Binding,
        visible: Option<bool>,
    ) -> Result<crate::plugin_worker::ClapEditorStatus, NativeControlError> {
        if self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("clap output closing"));
        }
        self.candidate_root.clap_editor_on_control(binding, visible)
    }

    /// Start an installed stereo effect on the control worker. Queue admission
    /// and callback installation still require the normal endpoint handshake.
    pub fn prepare_clap_source(
        &mut self,
        identity: ProcessorInstanceIdentity,
        graph: u64,
        source: crate::plugin_effects::InstalledClapSource<'_>,
        restore: Option<crate::plugin_effects::ClapRestore<'_>>,
    ) -> Result<(Binding, NativeDeviceState), NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed("clap output is closing"));
        }
        let quantum = self
            .plugin_callback_quantum
            .ok_or_else(|| NativeControlError::failed("clap callback unavailable"))?;
        self.candidate_root
            .prepare_clap_source(identity, graph, source, self.rate, quantum, restore)
    }

    /// Reserve fixed cells and per-cell variable DATA allowances before exposing
    /// the output. The whole pool's allowances remain charged, including vacant
    /// cells, so other admissions cannot spend that capacity. This is not actual
    /// producer/resource sealing and cannot grant graph/publication eligibility.
    pub fn configure_native_source_preparation(
        &mut self,
        capacity: usize,
        limits: NativeSourceDataReservation,
    ) -> Result<(), NativeControlError> {
        if !self.native_custody
            || self.revision != 0
            || self.status.client_exposed.load(Acquire)
            || self.status.closing.load(Acquire)
        {
            return Err(NativeControlError::failed(
                "native preparation requires a vacant native output",
            ));
        }
        if self.device_resources.is_some() {
            let graphs = self
                .publications
                .buffer()
                .capacity()
                .checked_add(RETIRED)
                .and_then(|n| n.checked_add(5))
                .ok_or_else(|| {
                    NativeControlError::failed("ordinary native graph capacity overflow")
                })?;
            self.candidate_root
                .configure_ordinary_native_references(graphs)
                .map_err(NativeControlError::failed)?;
        }
        self.candidate_root
            .configure_native_source_preparation(capacity, limits)
    }
    /// Check the existing native source reservation on control before staging
    /// a bounded cohort. Unavailable or contended custody refuses this check.
    /// Subsequent preparation must still pass each original admission.
    pub fn has_vacant_native_source_slots_on_control(&self, needed: usize) -> bool {
        self.native_custody
            && !self.status.closing.load(Acquire)
            && self.candidate_root.has_vacant_native_source_slots(needed)
    }
    /// Run source preparation on the existing control worker, never UI/audio.
    /// Success parks the actual owner in Root even after refusal/close. The
    /// initial binding and cancellation pair are created by Root before spawn.
    /// Callers cancel by exact binding; no descriptor-owning token escapes.
    pub fn begin_native_source_preparation(
        &mut self,
        request: crate::candidate_custody::NativeSourcePreparationRequest<'_>,
    ) -> Result<Binding, NativeControlError> {
        self.begin_native_source_preparation_with_canonical(request, None)
    }
    /// Variant of [`Self::begin_native_source_preparation`] for a fresh worker
    /// that restores live captured runtime bytes while keeping an unchanged
    /// canonical project state for configuration and host matching.
    pub fn begin_native_source_preparation_with_canonical(
        &mut self,
        request: crate::candidate_custody::NativeSourcePreparationRequest<'_>,
        canonical_state: Option<NativeDeviceState>,
    ) -> Result<Binding, NativeControlError> {
        let request = self.checked_source_request(request)?;
        self.candidate_root
            .begin_native_source_preparation_with_canonical(request, canonical_state)
    }

    pub(crate) fn begin_paused_source(
        &mut self,
        request: crate::candidate_custody::NativeSourcePreparationRequest<'_>,
    ) -> Result<Binding, NativeControlError> {
        let request = self.checked_source_request(request)?;
        self.candidate_root.begin_paused_source(request, || {})
    }

    pub(crate) fn begin_native_source_pair(
        &mut self,
        [first, second]: [crate::candidate_custody::NativeSourcePreparationRequest<'_>; 2],
    ) -> Result<[Binding; 2], NativeControlError> {
        self.candidate_root.begin_native_source_pair([
            self.checked_source_request(first)?,
            self.checked_source_request(second)?,
        ])
    }

    fn checked_source_request<'a>(
        &self,
        request: crate::candidate_custody::NativeSourcePreparationRequest<'a>,
    ) -> Result<crate::candidate_custody::NativeSourcePreparationRequest<'a>, NativeControlError>
    {
        if !self.native_custody
            || self.status.closing.load(Acquire)
            || request.preparation.sample_rate != f64::from(self.rate)
            || self.plugin_callback_quantum != Some(request.preparation.quantum)
        {
            return Err(NativeControlError::failed(
                "native preparation output profile differs or is closing",
            ));
        }
        let source = request.source.with_live_audio_deadline(
            self.plugin_output_fence_on_control().is_some()
                && std::env::var_os("HEX_VST3_DISABLE_WORKER_DEADLINE").is_none(),
        );
        Ok(crate::candidate_custody::NativeSourcePreparationRequest { source, ..request })
    }
    /// Supply the presentation plan. The exact Pending becomes a Root-held Prepared or retained
    /// refusal. Ok acknowledges custody only; inspect progress/error separately.
    /// Run on the existing control worker. This does not publish a graph.
    pub fn complete_native_source_preparation(
        &mut self,
        binding: Binding,
        presentation: impl Into<hex_plugin_host::protocol::PresentationPlan>,
    ) -> Result<(), NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native preparation output is closing",
            ));
        }
        self.candidate_root
            .complete_native_source_preparation(binding, presentation)
    }
    /// Construct the actual copied-transport worker/callback pair inside Root.
    /// Ok acknowledges retained custody, including constructor refusal. Neither
    /// the pair nor its facts grant graph/publication admission yet.
    pub fn start_native_effect(&mut self, binding: Binding) -> Result<(), NativeControlError> {
        self.start_native_effect_with_authored_selection(binding, None)
    }

    /// Arm the saved targets on the actual source before transferring the
    /// prepared lease to its original worker. Existing Root refusal custody
    /// applies to both SDK metadata validation and worker construction.
    pub fn start_native_effect_with_authored_selection(
        &mut self,
        binding: Binding,
        authored: Option<&crate::plugin_effects::AuthoredSelection>,
    ) -> Result<(), NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native preparation output is closing",
            ));
        }
        self.candidate_root
            .start_native_effect_with_authored_selection(binding, authored)
    }
    /// Typed variant of [`Self::with_native_effect_definition`] returning
    /// [`NativeControlError`] so callers can match transient lock contention
    /// exhaustively without string matching.
    pub fn with_native_effect_definition_typed<R>(
        &self,
        bindings: &[Binding],
        prepare: impl FnOnce(&crate::plugin_effects::NativeEffectDefinition<'_>) -> Result<R, String>,
    ) -> Result<R, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native effect output is closing",
            ));
        }
        self.candidate_root
            .with_native_effect_definition(bindings, prepare)
    }

    /// Run pure graph compilation with definitions borrowed from these exact
    /// Root-owned effect pairs. This does not transfer endpoints or authorize
    /// publication. The visitor runs on the existing control worker.
    pub fn with_native_effect_definition<R>(
        &self,
        bindings: &[Binding],
        prepare: impl FnOnce(&crate::plugin_effects::NativeEffectDefinition<'_>) -> Result<R, String>,
    ) -> Result<R, NativeControlError> {
        self.with_native_effect_definition_typed(bindings, prepare)
    }

    /// Lend a single physical effect to one logical receiver for compilation.
    /// The caller supplies the original graph node and exact applied source.
    /// This view conveys no runtime ownership or permission to publish a cut.
    pub fn with_retained_track_effect_definition<R>(
        &self,
        predecessor: AppliedAudioSource,
        original: &hex_lattice::PreparedRuntimeInstance,
        receiver: ProcessorInstanceIdentity,
        prepare: impl FnOnce(&crate::plugin_effects::NativeEffectDefinition<'_>) -> Result<R, String>,
    ) -> Result<R, NativeControlError> {
        let check_predecessor = || {
            if predecessor.audio_revision == 0
                || self.status.recording_source() != Some(predecessor)
            {
                Err("original vst3 effect move source is no longer installed".to_owned())
            } else {
                Ok(())
            }
        };
        check_predecessor().map_err(NativeControlError::failed)?;
        let binding = original
            .foreign_processor()
            .and_then(|facts| facts.binding())
            .filter(|binding| binding.root == predecessor.output_identity)
            .ok_or_else(|| NativeControlError::failed("original vst3 effect binding differs"))?;
        self.with_native_effect_definition(&[binding], |definition| {
            check_predecessor()?;
            let retained = definition
                .including_retained_track_effect(predecessor, receiver, original)
                .map_err(|error| error.to_string())?;
            let compiled = prepare(&retained)?;
            check_predecessor()?;
            Ok(compiled)
        })
    }

    /// Borrow selected actual Root source definitions while preparing inside
    /// this same Root's reserved cell, alongside the built-in effect registry.
    /// One Work guard covers both the source borrow and candidate preparation.
    pub fn prepare_audio_candidate_with_native_sources_on_control(
        &mut self,
        token: crate::AudioCandidatePreparationToken,
        bindings: &[Binding],
        prepare: impl FnOnce(
            &mut hex_engine::AudioCandidatePreparation,
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<(), hex_engine::AudioStorageError>,
    ) -> Result<crate::AudioCandidatePreparationProgress, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native effect output is closing",
            ));
        }
        self.candidate_root
            .with_native_runtime_preparation(token, bindings, prepare)
    }
    /// Copy the original restored envelope, or actual initial capture for a
    /// fresh source. Read-only state is never Root/graph admission authority.
    pub fn native_source_prepared_state(&self, binding: Binding) -> Option<NativeDeviceState> {
        self.candidate_root.native_source_prepared_state(binding)
    }
    /// Typed variant of [`Self::native_source_metadata`] returning
    /// [`NativeControlError`] so callers can retry transient lock contention
    /// exhaustively without matching error strings.
    pub fn native_source_metadata_typed(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_effects::EffectSourceMetadata, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native source control is closing",
            ));
        }
        self.candidate_root.native_source_metadata(binding)
    }
    /// Copy bounded original source metadata on control. This borrows the exact
    /// constructed worker owner even while its endpoint is loaned; no native
    /// resource, state capture or permission is returned. New preparation still
    /// revalidates files and constructs an independent source through this Root.
    pub fn native_source_metadata(
        &self,
        binding: Binding,
    ) -> Result<crate::plugin_effects::EffectSourceMetadata, NativeControlError> {
        self.native_source_metadata_typed(binding)
    }
    /// Reserve a fresh graph-program key on the actual original source. This
    /// does not alter DSP, grant a new endpoint or authorize canonical state.
    /// Unused or concurrently cancelled reservations may leave monotonic gaps.
    pub fn reserve_native_source_program_revision_on_control(
        &self,
        binding: Binding,
    ) -> Result<std::num::NonZeroU64, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native source control is closing",
            ));
        }
        self.candidate_root.reserve_native_program_revision(binding)
    }
    /// Exact original worker pickup, not successful SDK processing or final
    /// Main delivery. A busy, revoked or replaced source has no observation.
    pub fn native_source_received_program_on_control(
        &self,
        binding: Binding,
    ) -> Option<crate::plugin_worker::ReceivedProgram> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root.native_source_received_program(binding)
    }
    /// Retryable observation on the exact original worker. An empty frontier
    /// requires either an unprogrammed pickup or an observed zero pickup
    /// prefix on the live pair. Unknown grants no graph or pruning authority.
    pub fn try_native_source_program_frontier_on_control(
        &self,
        binding: Binding,
    ) -> Result<hex_engine::ForeignProgramFrontier, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native automation output is closing",
            ));
        }
        self.candidate_root
            .try_native_source_program_frontier(binding)
    }
    /// Observe the last accepted quantum of the exact live loaned endpoint.
    /// None means no coherent callback observation; busy, stale, retired and
    /// closing sources are errors. This grants no graph or pruning authority.
    pub fn try_native_source_committed_quantum_on_control(
        &self,
        binding: Binding,
    ) -> Result<Option<crate::plugin_worker::CommittedQuantum>, NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native automation output is closing",
            ));
        }
        self.candidate_root
            .try_native_source_committed_quantum(binding)
    }
    /// Exact worker reply publication, still distinct from final Main delivery.
    pub fn native_source_processed_program_on_control(
        &self,
        binding: Binding,
    ) -> Option<crate::plugin_worker::ReceivedProgram> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return None;
        }
        self.candidate_root.native_source_processed_program(binding)
    }
    pub fn native_source_preparation_progress(
        &self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationProgress> {
        self.candidate_root
            .native_source_preparation_progress(binding)
    }
    /// Record retirement of this exact source. Original graph references defer
    /// endpoint return and worker disposal; a true result needs no retry.
    /// False records no request: inspect progress and retry a still-live source
    /// when the control executor is busy. Unknown or terminal bindings refuse.
    pub fn retire_native_source_preparation(&mut self, binding: Binding) -> bool {
        self.candidate_root
            .retire_native_source_preparation(binding)
    }
    /// Observe the original construction/cleanup failure without taking its
    /// owner or treating an unresolved child as a recoverable return.
    pub fn native_source_preparation_error(&self, binding: Binding) -> Option<String> {
        self.candidate_root.native_source_preparation_error(binding)
    }
    /// Observe the same original diagnostic without confusing control contention
    /// with a successfully observed absence of error. Busy is nondestructive;
    /// stale bindings refuse. This read grants no source/terminal custody.
    pub fn try_native_source_preparation_error(
        &self,
        binding: Binding,
    ) -> Result<Option<String>, NativeControlError> {
        self.candidate_root
            .try_native_source_preparation_error(binding)
    }
    pub fn recover_native_source_preparation(
        &mut self,
        binding: Binding,
    ) -> Option<NativeSourcePreparationReturn> {
        self.candidate_root
            .recover_native_source_preparation(binding)
    }
}

impl PublicationControl {
    /// Queue the unique actual endpoint; the existing Root keeps its worker.
    /// Queue acceptance grants no graph, canonical edit or disposal authority.
    /// A full queue refuses before extracting the original constructor pair.
    pub fn publish_native_source_endpoint(
        &mut self,
        binding: Binding,
    ) -> Result<(), NativeControlError> {
        self.publish_native_source_endpoint_with_paused_source(binding, None)
    }

    /// Loan a separate worker to the paused monitor bank. The original Root
    /// still owns admission and retirement. The callback revalidates the
    /// exact source when installing and again before it borrows the bank.
    pub fn publish_paused_monitor_native_source_endpoint(
        &mut self,
        binding: Binding,
        source: AppliedAudioSource,
        transport_epoch: u64,
    ) -> Result<(), NativeControlError> {
        let scope = (source, transport_epoch);
        if self.status.paused_input_source() != Some(scope) {
            return Err(NativeControlError::failed(
                "paused native monitor source changed",
            ));
        }
        self.publish_native_source_endpoint_with_paused_source(binding, Some(scope))
    }

    fn publish_native_source_endpoint_with_paused_source(
        &mut self,
        binding: Binding,
        paused_source: Option<(AppliedAudioSource, u64)>,
    ) -> Result<(), NativeControlError> {
        if !self.native_custody || self.status.closing.load(Acquire) {
            return Err(NativeControlError::failed(
                "native preparation output is closing",
            ));
        }
        let chunk = self
            .native_endpoint_loans
            .write_chunk_uninit(1)
            .map_err(|_| NativeControlError::EndpointPublicationBusy)?;
        let mut endpoint = self.candidate_root.loan_native_endpoint(binding)?;
        if let Some(source) = paused_source {
            endpoint.bind_paused_monitor(source);
        }
        chunk.fill_from_iter(std::iter::once(endpoint));
        Ok(())
    }
}
