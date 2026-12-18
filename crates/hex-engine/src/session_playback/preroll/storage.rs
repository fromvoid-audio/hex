//! Preroll page driver and runtime storage accounting for `SessionPlayback`.

use super::*;
use crate::mutable_instrument::midi_processor::MidiProcessorStage;

impl SessionPlayback {
    /// Publication retains both graphs, even while only one renders.
    pub(crate) fn resident_storage_bytes(&self) -> Option<usize> {
        self.accounted_runtime_storage_bytes()?.checked_add(
            self.live_input
                .paused_source_monitor
                .as_deref()
                .map_or(Some(0), PausedTrackMonitor::runtime_storage_bytes)?,
        )
    }

    /// One graph's independent limit, including its inputs and handoff tails.
    /// The private pause graph never participates in an Arrangement handoff.
    pub(crate) fn accounted_runtime_storage_bytes(&self) -> Option<usize> {
        RuntimeStorage {
            live_expression: self.live_input.live_expression.is_some(),
            computer_keyboard: self.live_input.computer_keyboard.as_deref(),
            native_parameter_state: self.native_input.native_parameter_state.is_some(),
            scalar_automation: self
                .native_input
                .native_parameter_state
                .as_deref()
                .is_some_and(|state| state.scalar.is_some()),
            compensation: self.compensation.as_ref(),
            main_chain: &self.main_chain,
            current_sampler_keyboards: &self.live_input.current_sampler_keyboards,
            revision: &self.revision,
            midi_admission: self.midi_admission.as_ref(),
            analytic_import: &self.analytic_state.analytic_import,
            source_effects: &self.source_effects,
            device_chains: &self.device_chains,
            return_chains: &self.return_chains,
            return_effect_tails: &self.return_effect_tails,
            mutable_instruments: &self.mutable_instruments,
            foreign_arrangement: &self.foreign_arrangement,
            tail_groups: &self.tails.groups,
            tail_mutable_instruments: &self.tails.mutable_instruments,
            routes: self.route_state.routes.capacity(),
            route_scratch: self.scratch.routes.capacity(),
            current_route_cut_scratch: self.scratch.current_route_cut.capacity(),
            return_scratch: self.scratch.returns.capacity(),
            resident_source_scratch: self.scratch.resident_sources.capacity(),
            grouped_tail_scratch: self
                .render_scratch
                .as_ref()
                .map_or(0, |s| s.grouped_tail.capacity()),
            meter_cells: self.telemetry.meter_cells.capacity(),
            mutable_events: self.analytic_state.mutable_events.capacity(),
            tail_mixes: self.tails.mixes.capacity(),
            tail_suffix_starts: self.tails.suffix_starts.capacity(),
            tail_suffix_matrices: self.tails.suffix_matrices.capacity(),
            releases: self.route_state.releases.capacity(),
            release_scratch: self.scratch.releases.capacity(),
            retained_contexts: self.analytic_state.retained_contexts.capacity(),
            context_lease_plan: self.analytic_state.context_lease_plan.capacity(),
            analytic_continuations: self.analytic_state.analytic_continuations.capacity(),
            analytic_continuation_scratch: self.scratch.analytic_continuations.capacity(),
            suppressions: self.route_state.suppressions.capacity(),
            suppression_scratch: self.scratch.suppressions.capacity(),
        }
        .bytes()?
        .checked_add(self.aux_routers.browser_audition.retained_bytes()?)?
        .checked_add(
            self.aux_routers
                .processor_midi_router
                .as_deref()
                .map_or(Some(0), processor_midi::ProcessorMidiState::storage_bytes)?,
        )?
        .checked_add(
            self.aux_routers
                .multi_output_router
                .as_deref()
                .map_or(Some(0), multi_output::MultiOutputState::storage_bytes)?,
        )
    }
}

pub(in super::super) fn render_preroll_pages(
    candidate: &mut SessionPlayback,
    output: &mut [Frame],
    cancelled: &AtomicBool,
    pages: &mut impl PreparedPrerollPages,
) -> Result<(), ArrangementPrerollError> {
    let mut offset = 0;
    while offset < output.len() {
        if cancelled.load(Ordering::Acquire) {
            return Err(ArrangementPrerollError::Cancelled);
        }
        let count = pages.prepare_chunk(candidate, output.len() - offset, cancelled)?;
        if count == 0 || count > output.len() - offset {
            return Err(ArrangementPrerollError::MediaPreparation(
                "invalid preroll page demand width",
            ));
        }
        candidate.render_with_pages(&mut output[offset..offset + count], pages)?;
        pages.complete_chunk()?;
        offset += count;
    }
    Ok(())
}

/// One borrowed formula for the assembled runtime and its preassembly locals. Capacities and
/// child backings are identical in both uses; no second owning runtime or closure return slot.
/// The existing conservative chain-header double charge and inline Main subtraction remain.
pub(in super::super) struct RuntimeStorage<'a> {
    pub(in super::super) live_expression: bool,
    pub(in super::super) computer_keyboard:
        Option<&'a crate::live_keyboard_runtime::ComputerKeyboardRuntime>,
    pub(in super::super) native_parameter_state: bool,
    pub(in super::super) scalar_automation: bool,
    pub(in super::super) compensation: Option<&'a crate::signal_graph::SignalRuntime>,
    pub(in super::super) main_chain: &'a hex_lattice::NativeRuntimeChain,
    pub(in super::super) current_sampler_keyboards:
        &'a Vec<Box<crate::live_keyboard_runtime::ComputerKeyboardRuntime>>,
    pub(in super::super) revision: &'a PreparedRevision,
    pub(in super::super) midi_admission:
        Option<&'a crate::session_inventory::PreparedSessionMidiAdmission>,
    pub(in super::super) analytic_import: &'a analytic_import::ImportPlan,
    pub(in super::super) source_effects: &'a crate::source_effect_stage::SourceEffectStages,
    pub(in super::super) device_chains: &'a Vec<hex_lattice::NativeRuntimeChain>,
    pub(in super::super) return_chains: &'a Vec<hex_lattice::NativeRuntimeChain>,
    pub(in super::super) return_effect_tails: &'a ReturnEffectTailBank,
    pub(in super::super) mutable_instruments: &'a Vec<Option<MutableInstrumentTrackRuntime>>,
    pub(in super::super) foreign_arrangement: &'a foreign_arrangement::ForeignArrangement,
    pub(in super::super) tail_groups: &'a Vec<Option<hex_lattice::NativeRuntimeChain>>,
    pub(in super::super) tail_mutable_instruments: &'a Vec<Option<MutableInstrumentTail>>,
    pub(in super::super) routes: usize,
    pub(in super::super) route_scratch: usize,
    pub(in super::super) current_route_cut_scratch: usize,
    pub(in super::super) return_scratch: usize,
    pub(in super::super) resident_source_scratch: usize,
    pub(in super::super) grouped_tail_scratch: usize,
    pub(in super::super) meter_cells: usize,
    pub(in super::super) mutable_events: usize,
    pub(in super::super) tail_mixes: usize,
    pub(in super::super) tail_suffix_starts: usize,
    pub(in super::super) tail_suffix_matrices: usize,
    pub(in super::super) releases: usize,
    pub(in super::super) release_scratch: usize,
    pub(in super::super) retained_contexts: usize,
    pub(in super::super) context_lease_plan: usize,
    pub(in super::super) analytic_continuations: usize,
    pub(in super::super) analytic_continuation_scratch: usize,
    pub(in super::super) suppressions: usize,
    pub(in super::super) suppression_scratch: usize,
}
impl RuntimeStorage<'_> {
    pub(in super::super) fn bytes(&self) -> Option<usize> {
        let mut total = std::mem::size_of::<SessionPlayback>();
        checked_add(&mut total, std::mem::size_of::<MidiSpanBuffer>())?;
        checked_add(
            &mut total,
            std::mem::size_of::<super::handoff::HandoffScratch>(),
        )?;
        checked_add(
            &mut total,
            std::mem::size_of::<super::route_transitions::RouteTransitionLog>(),
        )?;
        checked_add(&mut total, std::mem::size_of::<super::RenderScratch>())?;
        if self.scalar_automation {
            checked_add(
                &mut total,
                crate::scalar_automation::StateSet::requested_data_bytes(
                    self.revision.scalar_automation.as_deref()?,
                )?,
            )?;
        }
        if let Some(daw) = self.revision.arrangement().daw_modulation.as_deref() {
            checked_add(&mut total, daw.runtime_storage_bytes()?)?;
        }
        if self.native_parameter_state {
            checked_add(
                &mut total,
                SessionPlayback::native_parameter_input_state_bytes(),
            )?;
        }
        if let Some(admission) = self.midi_admission {
            checked_add(&mut total, admission.retained_bytes()?)?;
        }
        checked_add(
            &mut total,
            self.main_chain
                .accounted_storage_bytes()?
                .checked_sub(std::mem::size_of::<hex_lattice::NativeRuntimeChain>())?,
        )?;
        if self.live_expression {
            checked_add(
                &mut total,
                std::mem::size_of::<crate::live_expression::LiveExpressionInput>()
                    + 2 * std::mem::size_of::<usize>(),
            )?;
        }
        if let Some(keyboard) = &self.computer_keyboard {
            checked_add(&mut total, keyboard.storage_bytes()?)?;
        }
        add_capacity::<Box<crate::live_keyboard_runtime::ComputerKeyboardRuntime>>(
            &mut total,
            self.current_sampler_keyboards.capacity(),
        )?;
        for keyboard in self.current_sampler_keyboards {
            checked_add(&mut total, keyboard.storage_bytes()?)?;
        }
        if let Some(compensation) = &self.compensation {
            checked_add(&mut total, compensation.storage_bytes()?)?;
        } else if let Some(graph) = &self.revision.arrangement().signal_graph {
            checked_add(&mut total, graph.table_bytes()?)?;
        }
        checked_add(&mut total, self.analytic_import.backing_bytes()?)?;
        add_capacity::<TrackRoute>(&mut total, self.routes)?;
        add_capacity::<TrackRoute>(&mut total, self.route_scratch)?;
        add_capacity::<Option<CurrentPendingCut>>(&mut total, self.current_route_cut_scratch)?;
        checked_add(&mut total, self.source_effects.accounted_runtime_bytes()?)?;
        add_capacity::<hex_lattice::NativeRuntimeChain>(&mut total, self.device_chains.capacity())?;
        for chain in self.device_chains {
            checked_add(&mut total, chain.accounted_storage_bytes()?)?;
        }
        add_capacity::<hex_lattice::NativeRuntimeChain>(&mut total, self.return_chains.capacity())?;
        for chain in self.return_chains {
            checked_add(&mut total, chain.accounted_storage_bytes()?)?;
        }
        checked_add(
            &mut total,
            self.return_effect_tails.accounted_storage_bytes()?,
        )?;
        add_capacity::<[Frame; PREROLL_BLOCK_FRAMES]>(&mut total, self.return_scratch)?;
        add_capacity::<[Frame; PREROLL_BLOCK_FRAMES]>(&mut total, self.resident_source_scratch)?;
        add_capacity::<[Frame; PREROLL_BLOCK_FRAMES]>(&mut total, self.grouped_tail_scratch)?;
        add_capacity::<super::meter_capture::Cell>(&mut total, self.meter_cells)?;
        checked_add(&mut total, self.foreign_arrangement.storage_bytes()?)?;
        add_capacity::<Option<MutableInstrumentTrackRuntime>>(
            &mut total,
            self.mutable_instruments.capacity(),
        )?;
        for runtime in self.mutable_instruments.iter().flatten() {
            checked_add(&mut total, runtime.accounted_storage_bytes()?)?;
        }
        add_capacity::<hex_lattice::NativeInstrumentEvent>(&mut total, self.mutable_events)?;
        add_capacity::<Option<hex_lattice::NativeRuntimeChain>>(
            &mut total,
            self.tail_groups.capacity(),
        )?;
        for chain in self.tail_groups.iter().flatten() {
            checked_add(&mut total, chain.accounted_storage_bytes()?)?;
        }
        add_capacity::<Option<MutableInstrumentTail>>(
            &mut total,
            self.tail_mutable_instruments.capacity(),
        )?;
        for tail in self.tail_mutable_instruments.iter().flatten() {
            checked_add(&mut total, tail.runtime.accounted_storage_bytes()?)?;
        }
        add_capacity::<crate::PreparedTrackMix>(&mut total, self.tail_mixes)?;
        add_capacity::<usize>(&mut total, self.tail_suffix_starts)?;
        add_capacity::<Option<hex_lattice::StereoMatrix>>(&mut total, self.tail_suffix_matrices)?;
        add_capacity::<ReleaseEntry>(&mut total, self.releases)?;
        add_capacity::<ReleaseEntry>(&mut total, self.release_scratch)?;
        add_capacity::<Option<Arc<crate::shared_analytic::SharedContextOwner>>>(
            &mut total,
            self.retained_contexts,
        )?;
        add_capacity::<crate::shared_analytic::ContextLeasePlan>(
            &mut total,
            self.context_lease_plan,
        )?;
        add_capacity::<Option<hex_lattice::analytic::AnalyticContinuation>>(
            &mut total,
            self.analytic_continuations,
        )?;
        add_capacity::<Option<hex_lattice::analytic::AnalyticContinuation>>(
            &mut total,
            self.analytic_continuation_scratch,
        )?;
        add_capacity::<MidiOccurrenceSuppression>(&mut total, self.suppressions)?;
        add_capacity::<MidiOccurrenceSuppression>(&mut total, self.suppression_scratch)?;
        Some(total)
    }
}

pub(in super::super) fn arrangement_runtime_storage_preflight_bytes(
    revision: &PreparedRevision,
) -> Option<usize> {
    runtime_storage_preflight_bytes(revision, SESSION_RELEASE_CAPACITY, true)
}

pub(in super::super) fn paused_source_runtime_storage_preflight_bytes(
    revision: &PreparedRevision,
) -> Option<usize> {
    runtime_storage_preflight_bytes(revision, SESSION_RELEASE_CAPACITY, false)
}

pub(in super::super) fn linear_export_runtime_storage_preflight_bytes(
    revision: &PreparedRevision,
) -> Option<usize> {
    runtime_storage_preflight_bytes(
        revision,
        SessionPlayback::release_capacity_for(revision, true),
        true,
    )
}

fn runtime_storage_preflight_bytes(
    revision: &PreparedRevision,
    release_capacity: usize,
    owns_instrument_sources: bool,
) -> Option<usize> {
    let arrangement = revision.arrangement();
    let track_count = arrangement.tracks().len();
    let return_buses = arrangement.return_buses();
    let main_bytes =
        hex_lattice::NativeRuntimeChain::declared_storage_preflight_bytes_for_prepared(
            &arrangement.main_device_chain,
        )?
        .checked_sub(std::mem::size_of::<hex_lattice::NativeRuntimeChain>())?;
    let mut total = std::mem::size_of::<SessionPlayback>();
    checked_add(&mut total, std::mem::size_of::<MidiSpanBuffer>())?;
    checked_add(
        &mut total,
        std::mem::size_of::<super::handoff::HandoffScratch>(),
    )?;
    checked_add(
        &mut total,
        std::mem::size_of::<super::route_transitions::RouteTransitionLog>(),
    )?;
    checked_add(&mut total, std::mem::size_of::<super::RenderScratch>())?;
    if let Some(bindings) = revision.scalar_automation.as_deref() {
        checked_add(
            &mut total,
            crate::scalar_automation::StateSet::requested_data_bytes(bindings)?,
        )?;
    }
    if let Some(daw) = arrangement.daw_modulation.as_deref() {
        checked_add(&mut total, daw.runtime_storage_bytes()?)?;
    }
    if revision.native_parameter_input_target().is_some() || revision.scalar_automation.is_some() {
        checked_add(
            &mut total,
            SessionPlayback::native_parameter_input_state_bytes(),
        )?;
    }
    checked_add(&mut total, main_bytes)?;
    checked_add(
        &mut total,
        crate::source_effect_stage::SourceEffectStages::requested_runtime_bytes(
            track_count,
            &arrangement.source_effects,
        )?,
    )?;
    if owns_instrument_sources {
        checked_add(
            &mut total,
            foreign_arrangement::ForeignArrangement::preflight_bytes(revision)?,
        )?;
    }
    if let Some(graph) = &arrangement.signal_graph {
        checked_add(
            &mut total,
            if graph.needs_runtime() {
                graph.runtime_preflight_bytes()?
            } else {
                graph.table_bytes()?
            },
        )?;
    }
    checked_add(&mut total, analytic_import::ImportPlan::preflight_bytes()?)?;
    checked_add(&mut total, PREROLL_SCRATCH_BYTES)?;
    let add_vec = |total: &mut usize, count: usize, item_size: usize| -> Option<()> {
        checked_add(total, count.checked_mul(item_size)?)
    };
    // This conservative aggregate estimate charges inline chain headers in
    // the owner vectors and again in per-chain accounting.
    add_vec(&mut total, track_count, std::mem::size_of::<TrackRoute>())?;
    add_vec(&mut total, track_count, std::mem::size_of::<TrackRoute>())?;
    add_vec(
        &mut total,
        track_count,
        std::mem::size_of::<hex_lattice::NativeRuntimeChain>(),
    )?;
    for track in arrangement.tracks() {
        checked_add(&mut total, track.device_runtime_storage_preflight_bytes()?)?;
    }
    add_vec(
        &mut total,
        return_buses.len(),
        std::mem::size_of::<hex_lattice::NativeRuntimeChain>(),
    )?;
    for bus in return_buses {
        checked_add(
            &mut total,
            hex_lattice::NativeRuntimeChain::declared_storage_preflight_bytes_for_prepared(
                &bus.device_chain,
            )?,
        )?;
    }
    add_vec(
        &mut total,
        return_buses.len(),
        std::mem::size_of::<[Frame; PREROLL_BLOCK_FRAMES]>(),
    )?;
    if let Some(graph) = arrangement
        .signal_graph
        .as_ref()
        .filter(|graph| graph.needs_runtime())
    {
        add_vec(
            &mut total,
            graph.grouped_tail_windows(return_buses),
            std::mem::size_of::<[Frame; PREROLL_BLOCK_FRAMES]>(),
        )?;
    }
    if arrangement
        .signal_graph
        .as_ref()
        .is_some_and(|graph| graph.needs_runtime() && graph.needs_upstream_frame_routing())
    {
        add_vec(
            &mut total,
            track_count,
            std::mem::size_of::<[Frame; PREROLL_BLOCK_FRAMES]>(),
        )?;
    }
    add_vec(
        &mut total,
        track_count.checked_add(return_buses.len())?,
        std::mem::size_of::<super::meter_capture::Cell>(),
    )?;
    checked_add(&mut total, ReturnEffectTailBank::preflight_storage_bytes()?)?;
    add_vec(
        &mut total,
        track_count,
        std::mem::size_of::<Option<MutableInstrumentTrackRuntime>>(),
    )?;
    let source_routing = revision.source_routing();
    // The private pause route keeps the full slot vector and event scratch.
    // Actual instruments and resource leases are charged to the resident.
    for (index, track) in arrangement
        .tracks()
        .iter()
        .enumerate()
        .filter(|_| owns_instrument_sources)
    {
        let id = track.canonical_track_id()?;
        if let Some(factory) = revision.session().mutable_instrument_factory(id) {
            checked_add(
                &mut total,
                MutableInstrumentTrackRuntime::checkpoint_storage_upper_bound(
                    factory,
                    arrangement.sample_rate(),
                )?,
            )?;
            checked_add(
                &mut total,
                std::mem::size_of::<MutableInstrumentTrackRuntime>(),
            )?;
            for (_, _, bypass, modulation, prepared) in revision
                .session()
                .mutable_midi_processors(id)
                .chain(revision.session().mutable_source_midi_processors(id))
            {
                checked_add(
                    &mut total,
                    MidiProcessorStage::preflight_storage_bytes(prepared, bypass, modulation)?,
                )?;
            }
            if let Some(modulation) = revision.session().instrument_modulation(id) {
                checked_add(
                    &mut total,
                    std::mem::size_of::<hex_lattice::ModulationRuntime>()
                        .checked_add(modulation.quoted_runtime_heap_bytes()?)?,
                )?;
            }
            if !revision.requires_control_sampler_sources()
                && source_routing.receiver_index(index) == Some(index)
            {
                checked_add(
                    &mut total,
                    MutableInstrumentTrackRuntime::source_live_storage_upper_bound(),
                )?;
            }
        }
    }
    add_vec(
        &mut total,
        crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY,
        std::mem::size_of::<hex_lattice::NativeInstrumentEvent>(),
    )?;
    add_vec(
        &mut total,
        SESSION_TAIL_GROUP_CAPACITY,
        std::mem::size_of::<Option<hex_lattice::NativeRuntimeChain>>(),
    )?;
    add_vec(
        &mut total,
        SESSION_TAIL_GROUP_CAPACITY,
        std::mem::size_of::<Option<MutableInstrumentTail>>(),
    )?;
    add_vec(
        &mut total,
        SESSION_TAIL_GROUP_CAPACITY,
        std::mem::size_of::<crate::PreparedTrackMix>(),
    )?;
    add_vec(
        &mut total,
        SESSION_TAIL_GROUP_CAPACITY,
        std::mem::size_of::<usize>(),
    )?;
    add_vec(
        &mut total,
        SESSION_TAIL_GROUP_CAPACITY,
        std::mem::size_of::<Option<hex_lattice::StereoMatrix>>(),
    )?;
    for _ in 0..2 {
        add_vec(
            &mut total,
            release_capacity,
            std::mem::size_of::<ReleaseEntry>(),
        )?;
    }
    add_vec(
        &mut total,
        crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS,
        std::mem::size_of::<Option<Arc<crate::shared_analytic::SharedContextOwner>>>(),
    )?;
    add_vec(
        &mut total,
        crate::shared_analytic::MAX_RETAINED_SHARED_CONTEXTS,
        std::mem::size_of::<crate::shared_analytic::ContextLeasePlan>(),
    )?;
    // Both owner and publication scratch tables have a construction-checked
    // exact capacity; no stack-resident MAX_TRACKS transition arrays remain.
    for _ in 0..2 {
        add_vec(
            &mut total,
            MAX_TRACKS,
            std::mem::size_of::<Option<hex_lattice::analytic::AnalyticContinuation>>(),
        )?;
    }
    for _ in 0..2 {
        add_vec(
            &mut total,
            release_capacity,
            std::mem::size_of::<MidiOccurrenceSuppression>(),
        )?;
    }
    Some(total)
}

fn add_capacity<T>(total: &mut usize, capacity: usize) -> Option<()> {
    checked_add(total, capacity.checked_mul(std::mem::size_of::<T>())?)
}

fn checked_add(total: &mut usize, bytes: usize) -> Option<()> {
    *total = total.checked_add(bytes)?;
    Some(())
}
