//! Control-side candidate construction helpers, storage inspection, resource leases, and live expression attachment.
use super::*;

impl SessionPlayback {
    pub(crate) fn source_voice_envelope(&self, index: usize) -> usize {
        self.route_state
            .source_voice_envelopes
            .get(index)
            .copied()
            .map_or(0, usize::from)
    }

    pub(crate) fn visit_foreign_runtime_bindings(
        &self,
        visit: &mut impl FnMut(Option<hex_lattice_contract::ForeignProcessorBinding>),
    ) {
        self.foreign_runtime_bindings().for_each(visit);
    }

    pub(super) fn foreign_runtime_bindings(
        &self,
    ) -> impl Iterator<Item = Option<hex_lattice_contract::ForeignProcessorBinding>> + '_ {
        self.foreign_runtime_bindings_except_instrument(None)
    }

    pub(super) fn foreign_runtime_bindings_except_instrument(
        &self,
        retired: Option<hex_project::TrackId>,
    ) -> impl Iterator<Item = Option<hex_lattice_contract::ForeignProcessorBinding>> + '_ {
        let instruments = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .filter(move |track| retired.is_none_or(|id| track.canonical_track_id() != Some(id)))
            .filter_map(|track| track.foreign_instrument.as_ref())
            .filter(|node| !node.bypassed)
            .filter_map(|node| match node.definition {
                Some(hex_lattice::PreparedProcessorFactory::Foreign(facts)) => {
                    Some(facts.binding())
                }
                _ => None,
            });
        let chains = self
            .device_chains
            .iter()
            .chain(self.return_chains.iter())
            .chain(std::iter::once(&self.main_chain))
            .chain(
                self.tails
                    .groups
                    .iter()
                    .enumerate()
                    .filter_map(|(index, chain)| {
                        self.tails
                            .output_active
                            .get(index)
                            .copied()
                            .unwrap_or(false)
                            .then_some(chain.as_ref())
                            .flatten()
                    }),
            )
            .chain(
                self.return_effect_tails
                    .slots()
                    .iter()
                    .flatten()
                    .filter(|tail| tail.output_active)
                    .map(|tail| &tail.chain),
            );
        instruments.chain(chains.flat_map(hex_lattice::NativeRuntimeChain::foreign_bindings))
    }
    pub(crate) fn device_resource_lease_on_control(
        &self,
        track: TrackId,
    ) -> Result<Option<crate::native_device_resources::PreparedDeviceResourceLease>, crate::Invalid>
    {
        let index = self
            .route_state
            .routes
            .iter()
            .position(|route| route.id == track)
            .ok_or(crate::Invalid("device resource track is unavailable"))?;
        self.mutable_instruments
            .get(index)
            .and_then(Option::as_ref)
            .and_then(|runtime| runtime.resources.as_ref())
            .map(|lease| {
                lease
                    .capture_on_control()
                    .map_err(|_| crate::Invalid("device resource lease capture refused"))
            })
            .transpose()
    }
    pub(crate) fn device_resource_leases(
        &self,
    ) -> impl Iterator<Item = &crate::native_device_resources::PreparedDeviceResourceLease> {
        self.mutable_instruments
            .iter()
            .flatten()
            .filter_map(|runtime| runtime.resources.as_ref())
            .chain(
                self.tails
                    .mutable_instruments
                    .iter()
                    .flatten()
                    .filter_map(|tail| tail.runtime.resources.as_ref()),
            )
            .chain(
                self.live_input
                    .computer_keyboard
                    .iter()
                    .filter_map(|keyboard| keyboard.resources.as_ref()),
            )
    }
    // Box at the construction boundary so callers never need additional
    // stack-sized copies of the complete runtime while propagating errors.
    pub(crate) fn new_audio_candidate(
        revision: Arc<PreparedRevision>,
    ) -> Result<Box<Self>, crate::AudioStorageError> {
        let bytes = preroll::arrangement_runtime_storage_preflight_bytes(&revision)
            .ok_or(crate::AudioStorageError::UnknownStorage)?;
        if bytes > crate::runtime_storage_limit_bytes() {
            return Err(crate::AudioStorageError::ReservationExceeded);
        }
        Self::new(revision)
            .map(Box::new)
            .map_err(|_| crate::AudioStorageError::UnsupportedGraph)
    }
    pub(crate) fn new_current_sampler_candidate(
        revision: Arc<PreparedRevision>,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
    ) -> Result<Box<Self>, crate::AudioStorageError> {
        use crate::{
            AudioStorageError as Error, live_keyboard_runtime::ComputerKeyboardRuntime as Keyboard,
        };
        let allowance = Self::current_sampler_runtime_preflight(&revision, sources)?;
        let runtime_limit = crate::runtime_storage_limit_bytes();
        #[cfg(test)]
        let runtime_limit =
            CURRENT_SAMPLER_RUNTIME_TEST_LIMIT.with(|limit| limit.get().min(runtime_limit));
        if allowance > runtime_limit {
            return Err(Error::ReservationExceeded);
        }
        let mut playback = Self::new_with_policy_scoped(revision, false, None)
            .map(Box::new)
            .map_err(|_| Error::UnsupportedGraph)?;
        playback
            .live_input
            .current_sampler_keyboards
            .try_reserve_exact(sources.metadata.configurations().len())
            .map_err(|_| Error::Allocation)?;
        for config in sources.metadata.configurations() {
            let resources = sources
                .resources(config.track)
                .map_err(|_| Error::SourceMismatch)?;
            let keyboard = Keyboard::prepare_current_sampler(
                config.track,
                config.device,
                &config.prepared,
                playback.revision.arrangement().sample_rate(),
                &resources,
            )
            .map_err(|_| Error::UnsupportedGraph)?;
            playback.live_input.current_sampler_keyboards.push(keyboard);
        }
        if playback
            .accounted_runtime_storage_bytes()
            .is_none_or(|n| n > allowance)
        {
            return Err(Error::ReservationExceeded);
        }
        playback
            .scratch
            .current_route_cut
            .try_reserve_exact(playback.route_state.routes.len())
            .map_err(|_| Error::Allocation)?;
        playback
            .scratch
            .current_route_cut
            .resize(playback.route_state.routes.len(), None);
        if playback
            .accounted_runtime_storage_bytes()
            .is_none_or(|n| n > allowance)
        {
            return Err(Error::ReservationExceeded);
        }
        playback.handoff_policy.current_sampler_console = true;
        Ok(playback)
    }
    pub(crate) fn current_sampler_console_available(&self) -> bool {
        self.handoff_policy.current_sampler_console
    }
    pub(crate) fn current_sampler_runtime_preflight(
        revision: &PreparedRevision,
        sources: &crate::native_device_resources::current_sampler::CurrentSamplerSources,
    ) -> Result<usize, crate::AudioStorageError> {
        use crate::{
            AudioStorageError as Error, live_keyboard_runtime::ComputerKeyboardRuntime as Keyboard,
        };
        if revision.resource_scope != Some(sources.metadata.id) {
            return Err(Error::SourceMismatch);
        }
        let keyboard_bytes = sources
            .metadata
            .configurations()
            .len()
            .checked_mul(
                Keyboard::current_sampler_preflight_bytes()
                    .and_then(|n| n.checked_add(std::mem::size_of::<Box<Keyboard>>()))
                    .ok_or(Error::Overflow)?,
            )
            .ok_or(Error::Overflow)?;
        let allowance = Self::interactive_runtime_allowance(revision)
            .map_err(|_| Error::ReservationExceeded)?
            .checked_add(keyboard_bytes)
            .and_then(|n| {
                n.checked_add(
                    revision
                        .arrangement()
                        .tracks()
                        .len()
                        .checked_mul(std::mem::size_of::<Option<CurrentPendingCut>>())?,
                )
            })
            .ok_or(Error::Overflow)?;
        if allowance > crate::runtime_storage_limit_bytes() {
            return Err(Error::ReservationExceeded);
        }
        Ok(allowance)
    }
    pub(crate) fn validate_candidate_runtime_storage(
        &self,
        metadata: usize,
    ) -> Result<(), crate::AudioStorageError> {
        let bytes = self
            .accounted_runtime_storage_bytes()
            .and_then(|n| n.checked_add(metadata))
            .ok_or(crate::AudioStorageError::UnknownStorage)?;
        if bytes > crate::runtime_storage_limit_bytes() {
            return Err(crate::AudioStorageError::ReservationExceeded);
        }
        Ok(())
    }
    /// Observation for headless profiling only. The first value is the existing
    /// runtime ledger charge; the second is the charge for detached track-tail
    /// chains already included in that total. Shared revision and source owners,
    /// native resources, allocator overhead and process memory are not included.
    #[cfg(feature = "instrument-test-support")]
    pub fn profile_runtime_storage_bytes(&self) -> Option<(usize, usize)> {
        let total = self.resident_storage_bytes()?;
        let tails = self
            .tails
            .groups
            .iter()
            .flatten()
            .try_fold(0_usize, |sum, chain| {
                sum.checked_add(chain.accounted_storage_bytes()?)
            })?;
        Some((total, tails))
    }

    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_track_boxes(
        &self,
        track: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let index = self.route_state.routes.iter().position(|r| r.id == track)?;
        self.device_chains
            .get(index)?
            .storage_view()
            .entries()
            .next()
            .map(|entry| {
                let (a, b) = entry.runtime_box_identities();
                if a > b { (b, a) } else { (a, b) }
            })
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_tail_boxes(
        &self,
        track: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let index = self
            .tails
            .track_ids
            .iter()
            .position(|id| *id == Some(track))?;
        self.tails
            .groups
            .get(index)?
            .as_ref()?
            .storage_view()
            .entries()
            .next()
            .map(|entry| {
                let (a, b) = entry.runtime_box_identities();
                if a > b { (b, a) } else { (a, b) }
            })
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn test_tail_activity(&self, track: hex_project::TrackId) -> Option<(bool, bool)> {
        let slot = self
            .tails
            .track_ids
            .iter()
            .position(|id| *id == Some(track))?;
        let chain = self.tails.groups.get(slot)?.as_ref()?;
        Some((
            !chain.committed_range_is_quiescent(0..chain.len()),
            self.tails.output_active[slot],
        ))
    }
    #[cfg(test)]
    pub(crate) fn test_populate_unsupported_tail(&mut self) {
        self.tails.groups[0] = Some(hex_lattice::NativeRuntimeChain::empty());
        self.refresh_detached_tail_group_limit();
    }
    /// Constructor-bound inventory of independently movable runtime owner
    /// locations, adapted from original177 owner_groups.rs. No callback visitor
    /// or byte/handle completeness claim. The closed constructor class permits
    /// Utility Track/Tail transfers; other owning locations remain classified.
    pub(crate) fn visit_candidate_groups(
        &self,
        visit: &mut impl FnMut(u8, usize, bool) -> Result<(), crate::AudioStorageError>,
    ) -> Result<(), crate::AudioStorageError> {
        // Exhaustive owning-field match: other buffers belong to the Session
        // container group, not independent transferable device/context groups.
        let Self {
            live_input:
                LiveInputState {
                    live_expression,
                    computer_keyboard,
                    paused_source_monitor: _,
                    defer_paused_source_monitor: _,
                    current_sampler_keyboards: _,
                    current_sampler_keyboard_epoch: _,
                    current_sampler_keyboard_revoked: _,
                },
            capture_gain: _,
            native_input: _,
            compensation,
            telemetry: _,
            revision: _,
            aux_routers:
                AuxRoutingState {
                    processor_midi_router,
                    multi_output_router,
                    browser_audition: _,
                    stream_miss_fades: _,
                },
            midi_admission: _,
            clocks: _,
            route_state: _,
            scratch: _,
            source_effects: _, // retained by the Session container, not separately transferred
            device_chains,
            return_chains,
            main_chain,
            render_scratch: _,
            daw_modulation: _,
            return_effect_tails,
            mutable_instruments,
            foreign_arrangement,
            tails:
                DetachedTailBank {
                    groups: tail_groups,
                    mutable_instruments: tail_mutable_instruments,
                    track_ids: _,
                    route_sends: _,
                    has_route_sends: _,
                    proven_grouped: _,
                    receiver_power_off_slots: _,
                    mixes: _,
                    suffix_starts: _,
                    suffix_matrices: _,
                    output_active: _,
                    output_scratch: _,
                    group_limit: _,
                },
            analytic_state:
                AnalyticContinuationState {
                    mutable_onsets: _,
                    mutable_events: _,
                    retained_contexts,
                    context_lease_plan: _,
                    analytic_continuations: _,
                    analytic_import: _,
                },
            spans: _,
            handoff_policy:
                HandoffPolicyState {
                    handoff_scratch: _,
                    transient_loop: _,
                    recording_loop_source: _,
                    recording_effect_insert: _,
                    monitor_source_releases: _,
                    ringing_effects: _,
                    stopped_input: _,
                    linear_arrangement_export: _,
                    current_sampler_console: _,
                    candidate_admission_open: _,
                    restart_diagnostic: _,
                    require_continuous_insert: _,
                    hosted_move: _,
                    foreign_continuation,
                    live_restart: _,
                },
            device_transitions: _,
        } = self;
        // Fresh Main metadata must match before any location is emitted.
        // A real owning transfer can later leave an allocation-free empty
        // Main field; its now-vacant group is checked against the origin book.
        let prepared_main = &self.revision.arrangement().main_device_chain;
        let main_matches = main_chain.len() == prepared_main.len()
            && main_chain
                .storage_view()
                .entries()
                .zip(prepared_main.iter())
                .all(|(actual, prepared)| actual.matches_prepared_runtime_storage(prepared));
        let main_present = main_chain.storage_view().entry_capacity_bytes() != Some(0);
        let moved_empty_main =
            !self.handoff_policy.candidate_admission_open && main_chain.is_empty() && !main_present;
        if (!main_matches && !moved_empty_main)
            || foreign_continuation.is_some()
            || !foreign_arrangement.is_empty()
            || processor_midi_router.is_some()
            || multi_output_router.is_some()
            || live_expression.is_some()
            || computer_keyboard.is_some()
        {
            return Err(crate::AudioStorageError::UnsupportedGraph);
        }
        for index in 0..device_chains.len() {
            visit(0, index, true)?;
        }
        for (index, owner) in tail_groups.iter().enumerate() {
            visit(1, index, owner.is_some())?;
        }
        for (index, owner) in mutable_instruments.iter().enumerate() {
            if let Some(owner) = owner
                && (self.revision.resource_scope.is_none()
                    || !owner.is_concrete_current_sampler()
                    || self
                        .revision
                        .arrangement()
                        .tracks()
                        .get(index)
                        .is_none_or(|t| t.instrument_id != owner.expression_identity))
            {
                return Err(crate::AudioStorageError::UnsupportedGraph);
            }
            visit(2, index, owner.is_some())?;
        }
        for (index, owner) in tail_mutable_instruments.iter().enumerate() {
            visit(3, index, owner.is_some())?;
        }
        for index in 0..return_chains.len() {
            visit(4, index, true)?;
        }
        for (index, owner) in return_effect_tails.slots().iter().enumerate() {
            visit(5, index, owner.is_some())?;
        }
        for (index, owner) in retained_contexts.iter().enumerate() {
            visit(6, index, owner.is_some())?;
        }
        visit(7, 0, true)?; // this exact Session revision handle
        visit(8, 0, compensation.is_some())?;
        visit(14, 0, main_present)?; // actual Main backing; moved-out fields are vacant
        Ok(())
    }
    pub(crate) fn set_device_metering(&mut self, enabled: bool) {
        self.telemetry.device_metering = enabled;
        for chain in self
            .device_chains
            .iter_mut()
            .chain(self.source_effects.chains_mut())
            .chain(self.return_chains.iter_mut())
            .chain(std::iter::once(&mut self.main_chain))
        {
            chain.set_metering(enabled);
        }
    }

    /// Opt this offline export runtime's native effect chains into single-pass
    /// direct-commit mode, skipping per-block transactional shadow-twin copies.
    /// Intended exclusively for single-pass offline exports where any render
    /// error aborts and drops the playback runtime rather than rolling back.
    pub fn enable_offline_direct_commit(&mut self) {
        for chain in self
            .device_chains
            .iter_mut()
            .chain(self.source_effects.chains_mut())
            .chain(self.return_chains.iter_mut())
            .chain(std::iter::once(&mut self.main_chain))
        {
            chain.set_direct_commit(true);
        }
        if let Some(compensation) = self.compensation.as_mut() {
            compensation.delays.set_direct_commit(true);
        }
    }

    /// Maximum number of independent native device chains eligible to execute
    /// together in a single topological wave for this runtime (capped at
    /// `MAX_WAVE_TASKS`).
    pub fn max_parallel_wave_tasks(&self) -> usize {
        if let Some(compensation) = self.compensation.as_ref() {
            let mut max_tasks = 0usize;
            for wave in compensation.graph.owner_waves() {
                let mut count = 0usize;
                for &owner in &compensation.graph.owner_order[wave.start..wave.end] {
                    let has_native_chain = match owner {
                        crate::signal_graph::Owner::Track(idx) => {
                            !compensation.graph.tracks[idx].devices.is_empty()
                                && self.device_chains[idx].foreign_bindings().next().is_none()
                        }
                        crate::signal_graph::Owner::Return(idx) => {
                            !compensation.graph.returns[idx].devices.is_empty()
                                && self.return_chains[idx].foreign_bindings().next().is_none()
                        }
                    };
                    if has_native_chain {
                        count += 1;
                    }
                }
                max_tasks = max_tasks.max(count);
            }
            max_tasks.min(crate::wave_executor::MAX_WAVE_TASKS)
        } else {
            let tracks = self
                .device_chains
                .iter()
                .filter(|c| !c.is_empty() && c.foreign_bindings().next().is_none())
                .count();
            let returns = self
                .return_chains
                .iter()
                .filter(|c| !c.is_empty() && c.foreign_bindings().next().is_none())
                .count();
            tracks
                .max(returns)
                .min(crate::wave_executor::MAX_WAVE_TASKS)
        }
    }

    /// Maximum number of native device chains that can execute simultaneously
    /// in a cross-block software-pipelined wave (Tracks of block `b`, Returns of
    /// block `b - 1`, and Main of block `b - 2`), capped at `MAX_WAVE_TASKS`.
    pub fn max_pipelined_wave_tasks(&self) -> usize {
        let base = self.max_parallel_wave_tasks();
        let Some(compensation) = self.compensation.as_ref() else {
            return base;
        };
        let tracks = compensation
            .graph
            .tracks
            .iter()
            .enumerate()
            .filter(|(idx, track)| {
                !track.devices.is_empty()
                    && self.device_chains[*idx].foreign_bindings().next().is_none()
            })
            .count();
        let returns = compensation
            .graph
            .returns
            .iter()
            .enumerate()
            .filter(|(idx, ret)| {
                !ret.devices.is_empty()
                    && self.return_chains[*idx].foreign_bindings().next().is_none()
            })
            .count();
        let main = usize::from(
            !compensation.graph.main_devices.is_empty()
                && self.main_chain.foreign_bindings().next().is_none(),
        );
        tracks
            .saturating_add(returns)
            .saturating_add(main)
            .max(base)
            .min(crate::wave_executor::MAX_WAVE_TASKS)
    }

    /// Retain the canonical bucket even at frame zero: a source-window gate
    /// clipped there differs from an authored onset in the same frame.
    pub(super) fn interactive_note_onset_floor(
        &self,
    ) -> Option<crate::midi_compile::InteractiveOnsetFloor> {
        (self.clocks.arrangement_loop_pass == 0)
            .then_some(self.clocks.interactive_onset_floor)
            .flatten()
    }

    pub(super) fn historical_floor_for(&self, route_index: usize) -> Option<BeatTime> {
        self.clocks
            .historical_floor
            .into_iter()
            .chain(
                self.clocks
                    .route_historical_floors
                    .get(route_index)
                    .copied()
                    .flatten(),
            )
            .max()
    }

    pub(super) fn advance_route_state_generation(&mut self) {
        self.route_state.generation = self.route_state.generation.wrapping_add(1);
    }

    pub(crate) fn attach_live_expression(
        &mut self,
        input: Arc<crate::live_expression::LiveExpressionInput>,
    ) -> Result<(), crate::Invalid> {
        let index = self
            .revision
            .arrangement()
            .tracks()
            .iter()
            .position(|track| track.canonical_track_id() == Some(input.track))
            .ok_or(crate::Invalid("controller input track unavailable"))?;
        if !self
            .mutable_instruments
            .get(index)
            .and_then(Option::as_ref)
            .is_some_and(
                crate::mutable_instrument::MutableInstrumentTrackRuntime::supports_live_expression,
            )
        {
            return Err(crate::Invalid(
                "this instrument mode does not support controller input",
            ));
        }
        let previous = self.live_input.live_expression.replace(input);
        if self.validate_candidate_runtime_storage(0).is_err() {
            self.live_input.live_expression = previous;
            return Err(crate::Invalid(
                "controller input exceeds graph storage budget",
            ));
        }
        Ok(())
    }
    pub(crate) fn live_expression_supported_on_control(&self, track: TrackId) -> bool {
        self.revision
            .arrangement()
            .tracks()
            .iter()
            .position(|candidate| candidate.canonical_track_id() == Some(track))
            .and_then(|index| self.mutable_instruments.get(index))
            .and_then(Option::as_ref)
            .is_some_and(
                crate::mutable_instrument::MutableInstrumentTrackRuntime::supports_live_expression,
            )
    }
}
