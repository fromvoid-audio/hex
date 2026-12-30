//! Control-side construction, modulation/MIDI processor admission,
//! inheritance, retargeting, deadline reconciliation, and storage accounting
//! for [`MutableInstrumentTrackRuntime`].

use super::{
    ContributorFade, MAX_MUTABLE_EVENTS_PER_QUERY, MAX_MUTABLE_OCCURRENCE_PROOFS,
    MAX_STATEFUL_RUNTIME_PAIR_BYTES, MutableInstrumentRuntimeError, MutableInstrumentTrackRuntime,
    MutableOccurrence, MutableOccurrenceSignature, frozen_parameters, live, map_runtime_error,
    max_mutable_tail_frames, midi_processor, output_trim, reconcile_occurrence_deadline,
};
use crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK;
use hex_lattice::{
    NativeInstrumentRuntimeError, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    PreparedMutableInstrumentRuntime,
};
use hex_project::TrackId;

mod retarget;

impl MutableInstrumentTrackRuntime {
    pub(crate) fn is_concrete_current_sampler(&self) -> bool {
        self.resources.is_none()
            && self.expression.is_none()
            && self.frozen_parameters.empty()
            && self.modulation.is_none()
            && self.output_trim.is_none()
            && self
                .pair
                .inline_storage_for_type::<hex_devices::sampler::SamplerRuntime>()
                .is_some()
    }
    pub(crate) fn visit_current_sampler_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        let Self {
            pair,
            render_work: _,
            sample_rate: _,
            frozen_parameters,
            modulation,
            midi_processors,
            source_midi_processors,
            output_trim,
            bypass_state: _,
            resources,
            expression_identity: _,
            expression,
            primary,
            scratch,
            next_id: _,
            next_id_scratch: _,
            retained_at_latency_cut: _,
            live,
        } = self;
        if live.is_some() {
            return Err(crate::AudioStorageError::UnsupportedGraph);
        }
        if expression.is_some()
            || resources.is_some()
            || modulation.is_some()
            || !midi_processors.is_empty()
            || !source_midi_processors.is_empty()
            || output_trim.is_some()
        {
            return Err(crate::AudioStorageError::UnsupportedGraph);
        }
        let (first, second) = pair
            .inline_storage_for_type::<hex_devices::sampler::SamplerRuntime>()
            .ok_or(crate::AudioStorageError::UnsupportedGraph)?;
        frozen_parameters.visit_empty(ledger)?;
        ledger.vec(primary)?;
        ledger.vec(scratch)?;
        ledger.bytes(
            crate::audio_storage::Owner::exclusive(pair),
            crate::audio_storage::Location("current-sampler-primary", 0),
            first,
        )?;
        ledger.bytes(
            crate::audio_storage::Owner::exclusive(pair),
            crate::audio_storage::Location("current-sampler-scratch", 0),
            second,
        )
    }
    /// Conservative checkpoint charge derived from the prepared declaration
    /// and both fixed occurrence-ledger buffers. Call before `new` so a store
    /// can reject count/aggregate overages before invoking the runtime factory.
    pub(crate) fn checkpoint_storage_upper_bound(
        prepared: &dyn PreparedMutableInstrumentRuntime,
        sample_rate: u32,
    ) -> Option<usize> {
        let max_tail_frames = max_mutable_tail_frames(sample_rate)?;
        let pair_bytes = prepared.declared_twin_bytes().checked_mul(2)?;
        if prepared.runtime_version() == 0
            || prepared.declared_twin_bytes() == 0
            || pair_bytes > MAX_STATEFUL_RUNTIME_PAIR_BYTES
            || prepared.max_events_per_block() == 0
            || prepared.max_events_per_block() > MAX_MUTABLE_EVENTS_PER_QUERY
            || prepared.max_active_occurrences() == 0
            || prepared.max_active_occurrences() > MAX_SIMULTANEOUS_VOICES_PER_TRACK
            || prepared.max_release_tail_frames() > max_tail_frames
        {
            return None;
        }
        let ledger_bytes = super::authored_proof_capacity(prepared.steals_releasing_voices())
            .checked_mul(std::mem::size_of::<MutableOccurrence>())?
            .checked_mul(2)?;
        pair_bytes.checked_add(ledger_bytes)?.checked_add(
            frozen_parameters::FrozenParameters::quote(
                prepared.parameter_automation_descriptors().len(),
            )?,
        )
    }

    pub(crate) fn new(
        prepared: &dyn PreparedMutableInstrumentRuntime,
        sample_rate: u32,
    ) -> Result<Self, MutableInstrumentRuntimeError> {
        Self::new_with_lease(prepared, sample_rate, None)
    }

    pub(crate) fn new_with_lease(
        prepared: &dyn PreparedMutableInstrumentRuntime,
        sample_rate: u32,
        resources: Option<crate::native_device_resources::PreparedDeviceResourceLease>,
    ) -> Result<Self, MutableInstrumentRuntimeError> {
        let max_tail_frames =
            max_mutable_tail_frames(sample_rate).ok_or(MutableInstrumentRuntimeError::Budget)?;
        frozen_parameters::FrozenParameters::quote(
            prepared.parameter_automation_descriptors().len(),
        )
        .ok_or(MutableInstrumentRuntimeError::Budget)?;
        let pair = NativeInstrumentRuntimePair::new_with_resources(
            prepared,
            NativeInstrumentRuntimeLimits {
                max_pair_bytes: MAX_STATEFUL_RUNTIME_PAIR_BYTES,
                max_events_per_block: MAX_MUTABLE_EVENTS_PER_QUERY,
                max_active_occurrences: MAX_SIMULTANEOUS_VOICES_PER_TRACK,
                max_tail_frames,
            },
            resources.as_ref().map_or(
                &hex_lattice::EMPTY_DEVICE_RESOURCES as &dyn hex_lattice::DeviceResources,
                crate::native_device_resources::PreparedDeviceResourceLease::resources,
            ),
        )
        .map_err(map_runtime_error)?;
        let pair_bytes = pair
            .fixed_storage_pair_bytes()
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
        if pair_bytes > pair.declared_pair_bytes() {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        let frozen_parameters =
            frozen_parameters::FrozenParameters::new(prepared.parameter_automation_descriptors())?;
        let capacity = super::authored_proof_capacity(prepared.steals_releasing_voices());
        let mut primary = Vec::new();
        primary
            .try_reserve_exact(capacity)
            .map_err(|_| MutableInstrumentRuntimeError::Allocation)?;
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(capacity)
            .map_err(|_| MutableInstrumentRuntimeError::Allocation)?;
        if primary.capacity() > capacity || scratch.capacity() > capacity {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        Ok(Self {
            pair,
            render_work: Default::default(),
            sample_rate,
            frozen_parameters,
            modulation: None,
            midi_processors: Vec::new(),
            source_midi_processors: Vec::new(),
            output_trim: None,
            bypass_state: super::InstrumentBypassState::new(),
            resources,
            expression_identity: None,
            expression: None,
            primary,
            scratch,
            next_id: 0,
            next_id_scratch: 0,
            retained_at_latency_cut: None,
            live: None,
        })
    }

    pub(crate) fn supports_live_expression(&self) -> bool {
        let resources = self.resources.as_ref().map_or(
            &hex_lattice::EMPTY_DEVICE_RESOURCES as &dyn hex_lattice::DeviceResources,
            crate::native_device_resources::PreparedDeviceResourceLease::resources,
        );
        self.pair.max_events_per_block() >= MAX_MUTABLE_EVENTS_PER_QUERY
            && self
                .pair
                .preflight_event_batch(
                    &crate::live_expression::Snapshot::default().events(),
                    1,
                    resources,
                )
                .is_ok()
    }

    pub(crate) fn install_modulation(
        &mut self,
        declaration: &hex_lattice::PreparedModulationState,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        let quote = declaration
            .quoted_runtime_heap_bytes()
            .ok_or(MutableInstrumentRuntimeError::Budget)?;
        let runtime = declaration
            .prepare()
            .map_err(|_| MutableInstrumentRuntimeError::Budget)?;
        if runtime
            .heap_storage_bytes()
            .is_none_or(|actual| actual > quote)
        {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        self.output_trim = declaration
            .program()
            .host_output_gain_base()
            .map(output_trim::OutputTrim::new);
        self.modulation = Some(Box::new(runtime));
        Ok(())
    }

    /// Prepare the processor pair on control before the graph admits its storage.
    pub(crate) fn prepare_midi_processor(
        &self,
        identity: std::num::NonZeroU64,
        prepared: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
    ) -> Result<midi_processor::MidiProcessorStage, MutableInstrumentRuntimeError> {
        self.prepare_midi_processor_with_bypass(identity, prepared, false)
    }

    /// Prepare the processor pair with host bypass state on control before the
    /// graph admits its storage.
    pub(crate) fn prepare_midi_processor_with_bypass(
        &self,
        identity: std::num::NonZeroU64,
        prepared: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
        bypassed: bool,
    ) -> Result<midi_processor::MidiProcessorStage, MutableInstrumentRuntimeError> {
        self.prepare_midi_processor_with_bypass_and_automation(identity, prepared, bypassed, None)
    }

    /// Prepare the processor pair with host bypass state and optional `HostBypass`
    /// automation on control before the graph admits its storage.
    pub(crate) fn prepare_midi_processor_with_bypass_and_automation(
        &self,
        identity: std::num::NonZeroU64,
        prepared: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
        bypassed: bool,
        bypass_automation: Option<hex_lattice::PreparedParameterAutomation>,
    ) -> Result<midi_processor::MidiProcessorStage, MutableInstrumentRuntimeError> {
        self.prepare_midi_processor_with_bypass_automation_and_modulation(
            identity,
            prepared,
            bypassed,
            bypass_automation,
            None,
        )
    }

    pub(crate) fn prepare_midi_processor_with_bypass_automation_and_modulation(
        &self,
        identity: std::num::NonZeroU64,
        prepared: &dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
        bypassed: bool,
        bypass_automation: Option<hex_lattice::PreparedParameterAutomation>,
        modulation: Option<&hex_lattice::PreparedModulationState>,
    ) -> Result<midi_processor::MidiProcessorStage, MutableInstrumentRuntimeError> {
        if !self.committed_is_quiescent() || !self.committed_state_available() {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        midi_processor::MidiProcessorStage::new_with_bypass_automation_and_modulation(
            identity,
            prepared,
            bypassed,
            bypass_automation,
            modulation,
        )
    }

    pub(crate) fn install_prepared_midi_processor(
        &mut self,
        stage: midi_processor::MidiProcessorStage,
    ) {
        self.midi_processors.clear();
        self.midi_processors.push(stage);
    }

    pub(crate) fn install_prepared_midi_processors(
        &mut self,
        stages: Vec<midi_processor::MidiProcessorStage>,
    ) {
        self.midi_processors = stages;
    }

    pub(crate) fn install_prepared_source_midi_processors(
        &mut self,
        stages: Vec<midi_processor::MidiProcessorStage>,
    ) {
        self.source_midi_processors = stages;
    }

    pub(crate) fn midi_processor_storage_bytes(&self) -> Option<usize> {
        let mut total = 0_usize;
        for stage in &self.midi_processors {
            total = total.checked_add(stage.storage_bytes()?)?;
        }
        for stage in &self.source_midi_processors {
            total = total.checked_add(stage.storage_bytes()?)?;
        }
        Some(total)
    }

    pub(crate) fn midi_processor_declared_bytes(&self) -> Option<usize> {
        let mut total = 0_usize;
        for stage in &self.midi_processors {
            total = total.checked_add(stage.declared_pair_bytes())?;
        }
        for stage in &self.source_midi_processors {
            total = total.checked_add(stage.declared_pair_bytes())?;
        }
        Some(total)
    }

    pub(crate) fn has_midi_processor(&self) -> bool {
        self.midi_processor_count() > 0
    }

    pub(crate) fn midi_processor_count(&self) -> usize {
        self.midi_processors.len() + self.source_midi_processors.len()
    }

    pub(crate) fn midi_processor_identities(
        &self,
    ) -> impl Iterator<Item = std::num::NonZeroU64> + '_ {
        self.midi_processors.iter().map(|stage| stage.identity())
    }

    pub(crate) fn set_midi_processor_transient(
        &mut self,
        identity: std::num::NonZeroU64,
        value: Option<hex_lattice::NativeTransientValue>,
    ) -> bool {
        if let Some(stage) = self
            .midi_processors
            .iter_mut()
            .find(|stage| stage.identity() == identity)
        {
            stage.set_pending_transient(value);
            true
        } else {
            false
        }
    }

    pub(crate) fn source_midi_processor_identities(
        &self,
    ) -> impl Iterator<Item = std::num::NonZeroU64> + '_ {
        self.source_midi_processors
            .iter()
            .map(|stage| stage.identity())
    }

    pub(crate) fn set_source_midi_processor_transient(
        &mut self,
        identity: std::num::NonZeroU64,
        value: Option<hex_lattice::NativeTransientValue>,
    ) -> bool {
        if let Some(stage) = self
            .source_midi_processors
            .iter_mut()
            .find(|stage| stage.identity() == identity)
        {
            stage.set_pending_transient(value);
            true
        } else {
            false
        }
    }

    pub(crate) fn midi_processor_matches(&self, previous: &Self) -> bool {
        self.midi_processors.len() == previous.midi_processors.len()
            && self
                .midi_processors
                .iter()
                .zip(previous.midi_processors.iter())
                .all(|(current, old)| current.can_inherit_from(old))
            && self.source_midi_processors.len() == previous.source_midi_processors.len()
            && self
                .source_midi_processors
                .iter()
                .zip(previous.source_midi_processors.iter())
                .all(|(current, old)| current.can_inherit_from(old))
    }

    pub(crate) fn committed_is_quiescent(&self) -> bool {
        self.primary.is_empty()
            && !self.has_committed_live_occurrences()
            && self.pair.committed_is_quiescent()
            && self
                .midi_processors
                .iter()
                .all(|stage| stage.committed_is_quiescent())
            && self
                .source_midi_processors
                .iter()
                .all(|stage| stage.committed_is_quiescent())
    }

    pub(crate) fn committed_state_available(&self) -> bool {
        self.pair.committed_state_available()
    }

    #[cfg(test)]
    pub(crate) fn committed_ledger_is_empty(&self) -> bool {
        self.primary.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn committed_feedback_tail_is_active(&self) -> bool {
        !self.pair.committed_is_quiescent()
    }

    #[cfg(test)]
    pub(crate) fn next_occurrence_id(&self) -> u64 {
        self.next_id
    }

    #[cfg(test)]
    pub(crate) fn set_next_occurrence_id_for_test(&mut self, next_id: u64) {
        self.next_id = next_id;
    }

    #[cfg(test)]
    pub(crate) fn begin_uncommitted_test_block(&mut self) {
        self.pair.begin_block();
    }

    #[cfg(test)]
    pub(crate) fn occurrence_proofs(&self) -> &[MutableOccurrence] {
        &self.primary
    }

    pub(crate) fn can_import_analytic(
        &self,
        seeds: &[hex_lattice::NativeInstrumentAnalyticSeed],
    ) -> bool {
        self.primary.is_empty()
            && self.scratch.is_empty()
            && self.primary.capacity() >= seeds.len()
            && self.scratch.capacity() >= seeds.len()
            && self.pair.can_import_analytic(seeds)
    }
    pub(crate) fn import_analytic(
        &mut self,
        seeds: &[hex_lattice::NativeInstrumentAnalyticSeed],
        proofs: &[Option<MutableOccurrence>],
    ) -> Result<(), MutableInstrumentRuntimeError> {
        if seeds.len() != proofs.len()
            || !self.can_import_analytic(seeds)
            || proofs.iter().any(Option::is_none)
        {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        self.pair
            .import_analytic(seeds)
            .map_err(map_runtime_error)?;
        self.primary.extend(proofs.iter().flatten().copied());
        self.scratch.extend_from_slice(&self.primary);
        self.next_id = seeds.len() as u64;
        self.next_id_scratch = self.next_id;
        Ok(())
    }

    /// Check whether this freshly prepared owner can take the exact committed
    /// mutable history from `previous` without allocating or changing either
    /// owner. The canonical revision descriptor and route checks remain the
    /// caller's responsibility.
    pub(crate) fn can_inherit_from(&self, previous: &Self) -> bool {
        self.resource_history_matches(previous)
            && self.midi_processor_matches(previous)
            && self.primary.capacity() >= previous.primary.len()
            && self.scratch.capacity() >= previous.primary.len()
            && (previous.live.is_none() || self.live.is_some())
            && self.pair.can_inherit_from(&previous.pair)
    }

    /// Copy a preflighted committed history into both candidate twins and
    /// both occurrence ledgers. Keeping the old owner intact until graph
    /// retirement makes handoff rollback and callback ownership safe.
    pub(crate) fn inherit_from(
        &mut self,
        previous: &Self,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        if !self.resource_history_matches(previous)
            || !self.midi_processor_matches(previous)
            || self.primary.capacity() < previous.primary.len()
            || self.scratch.capacity() < previous.primary.len()
            || (previous.live.is_some() && self.live.is_none())
        {
            return Err(MutableInstrumentRuntimeError::Runtime(
                NativeInstrumentRuntimeError::IncompatibleHistory,
            ));
        }
        // The pair validates both twins before it copies either history.
        self.pair
            .inherit_from(&previous.pair)
            .map_err(map_runtime_error)?;
        for (next, old) in self
            .midi_processors
            .iter_mut()
            .zip(previous.midi_processors.iter())
        {
            next.inherit_from(old)?;
        }
        for (next, old) in self
            .source_midi_processors
            .iter_mut()
            .zip(previous.source_midi_processors.iter())
        {
            next.inherit_from(old)?;
        }
        self.inherit_modulation(previous);
        self.bypass_state.inherit_from(&previous.bypass_state);
        self.primary.clear();
        self.primary.extend_from_slice(&previous.primary);
        self.scratch.clear();
        self.scratch.extend_from_slice(&previous.primary);
        self.expression = previous
            .expression
            .filter(|_| self.supports_live_expression());
        self.retained_at_latency_cut = previous.retained_at_latency_cut;
        self.next_id = previous.next_id;
        self.next_id_scratch = previous.next_id;
        if let Some((next, old)) = self.live.as_mut().zip(previous.live.as_ref()) {
            next.primary = old.primary;
            next.scratch = old.primary;
            next.age = old.age;
            next.scratch_age = old.age;
            next.monitor_anchor = old.monitor_anchor;
            next.scratch_monitor_anchor = old.monitor_anchor;
            next.pending_len = 0;
        }
        Ok(())
    }

    /// Copy a continuously clocked generator, including its gate deadlines.
    /// It has already processed the prefix that a fresh runtime would chase.
    pub(crate) fn inherit_at_latency_cut(
        &mut self,
        previous: &Self,
        frame: u64,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        self.inherit_from(previous)?;
        self.retained_at_latency_cut = Some(frame);
        Ok(())
    }

    pub(crate) fn retained_at_latency_cut(&self, frame: u64) -> bool {
        self.retained_at_latency_cut == Some(frame)
    }

    /// Different auditions can reserve the same asset number before either
    /// is committed. A fresh, fully bound original is a replacement even
    /// when the serialized device states are equal. Missing leases still
    /// fail the normal inheritance check.
    pub(crate) fn replaces_sampler_original(&self, previous: &Self) -> bool {
        let (Some(current), Some(old)) = (&self.resources, &previous.resources) else {
            return false;
        };
        let sampler = |runtime: &Self| {
            runtime
                .pair
                .inline_storage_for_type::<hex_devices::sampler::SamplerRuntime>()
                .is_some()
        };
        !current.compatible(old) && sampler(self) && sampler(previous)
    }

    /// Runtime history may carry only the same physical original-source bindings.
    fn resource_history_matches(&self, previous: &Self) -> bool {
        match (&self.resources, &previous.resources) {
            (None, None) => true,
            (Some(current), Some(previous)) => current.compatible(previous),
            _ => false,
        }
    }
}
