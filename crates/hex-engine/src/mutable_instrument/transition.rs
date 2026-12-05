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
            sample_rate: _,
            frozen_parameters,
            modulation,
            midi_processor,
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
            || midi_processor.is_some()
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
        let ledger_bytes = MAX_MUTABLE_OCCURRENCE_PROOFS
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
        let max_tail_frames =
            max_mutable_tail_frames(sample_rate).ok_or(MutableInstrumentRuntimeError::Budget)?;
        frozen_parameters::FrozenParameters::quote(
            prepared.parameter_automation_descriptors().len(),
        )
        .ok_or(MutableInstrumentRuntimeError::Budget)?;
        let pair = NativeInstrumentRuntimePair::new(
            prepared,
            NativeInstrumentRuntimeLimits {
                max_pair_bytes: MAX_STATEFUL_RUNTIME_PAIR_BYTES,
                max_events_per_block: MAX_MUTABLE_EVENTS_PER_QUERY,
                max_active_occurrences: MAX_SIMULTANEOUS_VOICES_PER_TRACK,
                max_tail_frames,
            },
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
        let mut primary = Vec::new();
        primary
            .try_reserve_exact(MAX_MUTABLE_OCCURRENCE_PROOFS)
            .map_err(|_| MutableInstrumentRuntimeError::Allocation)?;
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(MAX_MUTABLE_OCCURRENCE_PROOFS)
            .map_err(|_| MutableInstrumentRuntimeError::Allocation)?;
        if primary.capacity() > MAX_MUTABLE_OCCURRENCE_PROOFS
            || scratch.capacity() > MAX_MUTABLE_OCCURRENCE_PROOFS
        {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        Ok(Self {
            pair,
            sample_rate,
            frozen_parameters,
            modulation: None,
            midi_processor: None,
            output_trim: None,
            bypass_state: super::InstrumentBypassState::new(),
            resources: None,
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
        if !self.committed_is_quiescent() || !self.committed_state_available() {
            return Err(MutableInstrumentRuntimeError::Budget);
        }
        midi_processor::MidiProcessorStage::new_with_bypass_and_automation(
            identity,
            prepared,
            bypassed,
            bypass_automation,
        )
    }

    pub(crate) fn install_prepared_midi_processor(
        &mut self,
        stage: midi_processor::MidiProcessorStage,
    ) {
        self.midi_processor = Some(Box::new(stage));
    }

    pub(crate) fn midi_processor_storage_bytes(&self) -> Option<usize> {
        self.midi_processor
            .as_ref()
            .map_or(Some(0), |stage| stage.storage_bytes())
    }

    pub(crate) fn midi_processor_declared_bytes(&self) -> Option<usize> {
        self.midi_processor
            .as_ref()
            .map(|stage| stage.declared_pair_bytes())
    }

    pub(crate) fn has_midi_processor(&self) -> bool {
        self.midi_processor.is_some()
    }

    pub(crate) fn midi_processor_matches(&self, previous: &Self) -> bool {
        match (&self.midi_processor, &previous.midi_processor) {
            (None, None) => true,
            (Some(current), Some(old)) => current.can_inherit_from(old),
            _ => false,
        }
    }

    pub(crate) fn committed_is_quiescent(&self) -> bool {
        self.primary.is_empty()
            && !self.has_committed_live_occurrences()
            && self.pair.committed_is_quiescent()
            && self
                .midi_processor
                .as_ref()
                .is_none_or(|stage| stage.committed_is_quiescent())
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
        if let Some((next, old)) = self
            .midi_processor
            .as_mut()
            .zip(previous.midi_processor.as_ref())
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

    /// Runtime history may carry only the same physical original-source bindings.
    fn resource_history_matches(&self, previous: &Self) -> bool {
        match (&self.resources, &previous.resources) {
            (None, None) => true,
            (Some(current), Some(previous)) => current.compatible(previous),
            _ => false,
        }
    }
    /// Read-only preflight for a prepared instrument-state retarget. The
    /// candidate inventory owns `proof` until control retires this graph.
    ///
    /// # Retained note deadline reconciliation contract
    ///
    /// When a prepared target runtime changes `max_release_tail_frames()`,
    /// retargeting reconciles every carried authored proof and live occurrence
    /// deadline against the target's validated tail bound without changing
    /// occurrence IDs, gate/note-off timing, gain custody, or source-owner age:
    /// - Authored proofs (`primary`): `quiet_deadline_frame = gate_end_frame + target_tail`
    ///   and, for released shared-source proofs, `quiet_deadline_age = release_origin.quiet_age(target_tail)`.
    /// - Live voices (`live.primary`): held voices keep `quiet_age = None` and
    ///   take `target_tail` on future release; released voices recompute
    ///   `quiet_age = release_origin.quiet_age(target_tail)`.
    /// - Capacity, voice/event density (`max_active_occurrences`,
    ///   `steals_releasing_voices`, `max_events_per_block`, `MAX_MUTABLE_OCCURRENCE_PROOFS`),
    ///   matching `sample_rate`, target tail bound (`<= max_mutable_tail_frames(sample_rate)`),
    ///   and checked `u64` deadline arithmetic are all verified before any
    ///   mutation so invalid, overflowing, or over-capacity retargets refuse
    ///   atomically with zero callback allocation or free.
    ///
    /// # Provider prerequisites before exposing Release automation
    ///
    /// Reconciling engine ledgers is necessary but not sufficient for a
    /// provider to expose live Release automation:
    /// 1. The provider must declare an honest finite `max_release_tail_frames()`
    ///    within `max_mutable_tail_frames(sample_rate)` that upper-bounds every
    ///    carried and newly released voice tail.
    /// 2. Its `PreparedInstrumentHistoryRetarget` / `can_retarget_from` /
    ///    `retarget_from` implementation must continue held and released voices
    ///    through the new terminal without stuck notes, voice leaks, or clicks,
    ///    and refuse incompatible rate/tuning/state/capacity atomically.
    /// 3. Control admission must re-validate compiled MIDI source density
    ///    against the candidate's new `max_release_tail_frames()`.
    /// 4. Unsupported combinations remain explicitly refused or quiescence-gated:
    ///    simultaneous tempo-map remaps + retarget, standalone non-source
    ///    keyboard release-length changes, and providers that have not opted in
    ///    (for example FM4 `#6829`, which retains its safe monotonic release
    ///    ceiling until provider integration is separately qualified).
    pub(crate) fn can_retarget_from(
        &self,
        previous: &Self,
        proof: &dyn hex_lattice::PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let target_tail = self.max_release_tail_frames();
        let previous_tail = previous.max_release_tail_frames();
        if self.sample_rate != previous.sample_rate
            || max_mutable_tail_frames(self.sample_rate).is_none_or(|limit| target_tail > limit)
            || !self.resource_history_matches(previous)
            || !self.midi_processor_matches(previous)
            || self.primary.capacity() < previous.primary.len()
            || self.scratch.capacity() < previous.primary.len()
            || (previous.live.is_some() && self.live.is_none())
        {
            return false;
        }
        let total_authored = previous.primary.len();
        let held_authored = previous.primary.iter().filter(|p| !p.note_off_sent).count();
        let live_total = previous.transition_live_count(false);
        let live_held = previous.live.as_ref().map_or(0, |live| {
            live.primary
                .iter()
                .flatten()
                .filter(|voice| voice.quiet_age.is_none())
                .count()
        });
        let max_active = self
            .max_active_occurrences()
            .min(MAX_MUTABLE_OCCURRENCE_PROOFS);
        let occupied = if self.steals_releasing_voices() {
            held_authored.checked_add(live_held)
        } else {
            total_authored.checked_add(live_total)
        };
        let total_proofs = total_authored.checked_add(live_total);
        let held_total = held_authored.checked_add(live_held);
        if total_proofs.is_none_or(|n| n > MAX_MUTABLE_OCCURRENCE_PROOFS)
            || occupied.is_none_or(|n| n > max_active)
            || held_total.is_none_or(|n| n > self.max_events_per_block())
        {
            return false;
        }
        if !previous.primary.iter().all(|&occurrence| {
            reconcile_occurrence_deadline(occurrence, previous_tail, target_tail).is_some()
        }) {
            return false;
        }
        if previous.live.as_ref().is_some_and(|live| {
            !live.primary.iter().flatten().all(|&voice| {
                live::reconcile_live_deadline(voice, previous_tail, target_tail).is_some()
            })
        }) {
            return false;
        }
        self.pair.can_retarget_from(&previous.pair, proof)
    }

    /// Apply a retarget only after every affected runtime, deadline
    /// reconciliation, and both lattice twins have passed preflight.
    pub(crate) fn retarget_from(
        &mut self,
        previous: &Self,
        proof: &dyn hex_lattice::PreparedInstrumentHistoryRetarget,
    ) -> Result<(), MutableInstrumentRuntimeError> {
        if !self.can_retarget_from(previous, proof) {
            return Err(MutableInstrumentRuntimeError::Runtime(
                NativeInstrumentRuntimeError::IncompatibleHistory,
            ));
        }
        let previous_tail = previous.max_release_tail_frames();
        let target_tail = self.max_release_tail_frames();
        self.pair
            .retarget_from(&previous.pair, proof)
            .map_err(map_runtime_error)?;
        if let Some((next, old)) = self
            .midi_processor
            .as_mut()
            .zip(previous.midi_processor.as_ref())
        {
            next.inherit_from(old)?;
        }
        self.inherit_modulation(previous);
        self.bypass_state.inherit_from(&previous.bypass_state);
        self.primary.clear();
        for &occurrence in &previous.primary {
            let reconciled = reconcile_occurrence_deadline(occurrence, previous_tail, target_tail)
                .ok_or(MutableInstrumentRuntimeError::Arithmetic)?;
            self.primary.push(reconciled);
        }
        self.scratch.clear();
        self.scratch.extend_from_slice(&self.primary);
        self.expression = previous
            .expression
            .filter(|_| self.supports_live_expression());
        self.next_id = previous.next_id;
        self.next_id_scratch = previous.next_id;
        if let Some((next, old)) = self.live.as_mut().zip(previous.live.as_ref()) {
            for (dst, src) in next.primary.iter_mut().zip(old.primary.iter()) {
                *dst = match *src {
                    Some(voice) => Some(
                        live::reconcile_live_deadline(voice, previous_tail, target_tail)
                            .ok_or(MutableInstrumentRuntimeError::Arithmetic)?,
                    ),
                    None => None,
                };
            }
            next.scratch = next.primary;
            next.age = old.age;
            next.scratch_age = old.age;
            next.monitor_anchor = old.monitor_anchor;
            next.scratch_monitor_anchor = old.monitor_anchor;
            next.pending_len = 0;
        }
        Ok(())
    }

    fn inherit_modulation(&mut self, previous: &Self) {
        if self.expression_identity.is_some()
            && self.expression_identity == previous.expression_identity
            && let (Some(current), Some(old)) = (&mut self.modulation, &previous.modulation)
        {
            current.inherit_graph_committed(old);
            if let (Some(trim), Some(old)) = (&mut self.output_trim, previous.output_trim) {
                trim.committed = old.committed;
                trim.scratch = old.committed;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn ledger_capacity_bytes(&self) -> Option<usize> {
        self.primary
            .capacity()
            .checked_add(self.scratch.capacity())?
            .checked_mul(std::mem::size_of::<MutableOccurrence>())
    }

    #[cfg(test)]
    pub(crate) fn runtime_pair_storage_bytes(&self) -> Option<usize> {
        self.pair.fixed_storage_pair_bytes()
    }

    #[cfg(test)]
    pub(crate) fn proof_auxiliary_storage_bytes(&self) -> Option<(usize, usize)> {
        Some((
            self.frozen_parameters.storage_bytes()?,
            self.modulation_bytes()?,
        ))
    }

    pub(crate) fn speculative_is_quiescent(&self) -> bool {
        // Logical live origins still owe scoped terminal processing even when
        // a one-shot provider has already become acoustically quiet.
        self.live.as_ref().is_none_or(|ledger| {
            ledger.pending_len == 0 && ledger.scratch.iter().all(Option::is_none)
        }) && self.pair.speculative_is_quiescent()
            && self
                .midi_processor
                .as_ref()
                .is_none_or(|stage| stage.speculative_is_quiescent())
    }

    pub(crate) fn declared_pair_bytes(&self) -> usize {
        self.pair
            .declared_pair_bytes()
            .saturating_add(self.modulation_bytes().unwrap_or(usize::MAX))
            .saturating_add(self.midi_processor_declared_bytes().unwrap_or(0))
    }

    fn modulation_bytes(&self) -> Option<usize> {
        self.modulation
            .as_ref()
            .map_or(Some(0), |runtime| runtime.storage_bytes())
    }

    /// Account this control-owned runtime and both reserved occurrence ledgers.
    /// Dynamic processor state is charged by the processor's fixed-storage
    /// contract; allocator bookkeeping is excluded.
    pub(crate) fn accounted_storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(
                self.primary
                    .capacity()
                    .checked_add(self.scratch.capacity())?
                    .checked_mul(std::mem::size_of::<MutableOccurrence>())?,
            )?
            .checked_add(self.pair.fixed_storage_pair_bytes()?)?
            .checked_add(self.frozen_parameters.storage_bytes()?)?
            .checked_add(self.modulation_bytes()?)?
            .checked_add(self.midi_processor_storage_bytes()?)?
            .checked_add(
                self.live
                    .as_ref()
                    .map_or(0, |_| std::mem::size_of::<live::LiveLedger>()),
            )
    }

    pub(crate) fn transition_proofs(&self, speculative: bool) -> &[MutableOccurrence] {
        if speculative {
            &self.scratch
        } else {
            &self.primary
        }
    }
    pub(crate) fn transition_proof_capacity(&self) -> usize {
        self.primary.capacity().min(self.scratch.capacity())
    }
    pub(crate) fn max_events_per_block(&self) -> usize {
        self.pair.max_events_per_block()
    }
    pub(crate) fn cut_speculative_gate_deadlines_at(&mut self, performance_frame: u64) {
        for occurrence in &mut self.scratch {
            occurrence.gain_frozen = true;
        }
        let tail = self.max_release_tail_frames();
        for occurrence in &mut self.scratch {
            if !occurrence.note_off_sent && occurrence.gate_end_frame > performance_frame {
                occurrence.gate_end_frame = performance_frame;
                occurrence.quiet_deadline_frame = performance_frame.saturating_add(tail);
            }
        }
    }
    /// Release one contributor in the existing source kernel. Other tracks'
    /// occurrences and feedback state remain owned by this same runtime.
    pub(crate) fn cut_contributor_speculative_at(&mut self, track: TrackId, frame: u64) {
        let tail = self.max_release_tail_frames();
        for occurrence in &mut self.scratch {
            if occurrence.signature.key().track == track {
                occurrence.gain_frozen = true;
                if !occurrence.note_off_sent && occurrence.gate_end_frame > frame {
                    occurrence.gate_end_frame = frame;
                    occurrence.quiet_deadline_frame = frame.saturating_add(tail);
                }
            }
        }
    }

    pub(crate) fn cut_contributor_at(&mut self, track: TrackId, frame: u64) {
        for occurrence in &mut self.primary {
            if occurrence.signature.key().track == track {
                occurrence.gain_frozen = true;
            }
        }
        self.reconcile_gate_deadlines_at(frame, |signature| {
            (signature.key().track == track).then_some(frame)
        });
    }

    pub(crate) fn can_admit_contributor_chase(&self) -> bool {
        self.can_admit_contributor_chases(1)
    }

    pub(crate) fn can_admit_contributor_chases(&self, additional: usize) -> bool {
        self.is_source_owner()
            && self.pair.supports_occurrence_gain()
            && self
                .primary
                .len()
                .checked_add(self.transition_live_count(false))
                .and_then(|used| used.checked_add(additional))
                .is_some_and(|needed| {
                    needed
                        <= self
                            .max_active_occurrences()
                            .min(MAX_MUTABLE_OCCURRENCE_PROOFS)
                })
    }

    pub(crate) fn max_active_occurrences(&self) -> usize {
        self.pair.max_active_occurrences()
    }

    /// The pair's admission-time `steals_releasing_voices` declaration.
    pub(crate) const fn steals_releasing_voices(&self) -> bool {
        self.pair.steals_releasing_voices()
    }

    pub(crate) fn max_release_tail_frames(&self) -> u64 {
        self.pair.max_release_tail_frames()
    }

    pub(crate) fn proofs(&self) -> impl Iterator<Item = MutableOccurrence> + '_ {
        self.primary.iter().copied()
    }

    /// Apply already validated deadlines to both inherited ledger twins.
    /// The caller proves these exact held IDs belong to the candidate stream;
    /// no arithmetic or fallible work remains once runtime inheritance starts.
    pub(crate) fn retime_held_gates(
        &mut self,
        retime: impl Fn(&MutableOccurrence) -> Option<(u64, u64)>,
    ) {
        for proof in self.primary.iter_mut().chain(self.scratch.iter_mut()) {
            if !proof.note_off_sent
                && let Some((gate, quiet)) = retime(proof)
            {
                proof.gate_end_frame = gate;
                proof.quiet_deadline_frame = quiet;
            }
        }
    }

    /// Retarget held authored occurrences without creating a second source.
    /// The source-owned age advances even while stopped monitoring renders.
    pub(crate) fn retarget_authored_contributor(
        &mut self,
        track: TrackId,
        muted: bool,
        sample_rate: u32,
    ) -> bool {
        let Some(age) = self.live.as_ref().map(|live| live.age) else {
            return false;
        };
        if !self.pair.supports_occurrence_gain() || sample_rate == 0 {
            return false;
        }
        let frames = u64::from(sample_rate.div_ceil(200).max(1));
        for occurrence in &mut self.primary {
            if occurrence.signature.key().track != track || (!muted && occurrence.note_off_sent) {
                continue;
            }
            let current = occurrence
                .contributor_fade
                .map_or(1.0, |fade| fade.value(age));
            occurrence.contributor_fade = Some(ContributorFade {
                start_age: age,
                frames,
                start_bits: current.to_bits(),
                muted,
            });
            if !muted {
                occurrence.gain_frozen = false;
            }
        }
        true
    }

    /// Retain held live IDs through the same source-age contributor ramp.
    pub(crate) fn retarget_live_contributor(
        &mut self,
        track: TrackId,
        muted: bool,
        sample_rate: u32,
    ) -> bool {
        if !self.pair.supports_occurrence_gain() || sample_rate == 0 {
            return false;
        }
        let Some(live) = &mut self.live else {
            return false;
        };
        let frames = u64::from(sample_rate.div_ceil(200).max(1));
        for voice in live.primary.iter_mut().flatten() {
            if voice.input.track != track || voice.quiet_age.is_some() || voice.release_requested {
                continue;
            }
            let current = voice
                .contributor_fade
                .map_or(1.0, |fade| fade.value(live.age));
            voice.contributor_fade = Some(ContributorFade {
                start_age: live.age,
                frames,
                start_bits: current.to_bits(),
                muted,
            });
        }
        true
    }

    /// Cut still-gated occurrences at a publication boundary when the
    /// candidate has no enabled instrument. The runtime receives the matching
    /// frame-zero NoteOff in its next segment; feedback and release state stay
    /// owned and are not reset.
    pub(crate) fn cut_gate_deadlines_at(&mut self, performance_frame: u64) {
        for occurrence in &mut self.primary {
            occurrence.gain_frozen = true;
        }
        self.reconcile_gate_deadlines_at(performance_frame, |_| Some(performance_frame));
    }

    /// Apply admitted per-occurrence gate cuts without resetting voices or
    /// changing their dispatch identity. The existing event path emits the
    /// NoteOff at the exact future offset, or zero at a publication cutoff.
    pub(crate) fn reconcile_gate_deadlines_at(
        &mut self,
        performance_frame: u64,
        mut cutoff: impl FnMut(MutableOccurrenceSignature) -> Option<u64>,
    ) {
        let release_tail_frames = self.max_release_tail_frames();
        for occurrence in &mut self.primary {
            if !occurrence.note_off_sent
                && occurrence.gate_end_frame > performance_frame
                && let Some(deadline) = cutoff(occurrence.signature)
                    .map(|deadline| deadline.max(performance_frame))
                    .filter(|deadline| *deadline < occurrence.gate_end_frame)
            {
                occurrence.gate_end_frame = deadline;
                occurrence.quiet_deadline_frame = deadline.saturating_add(release_tail_frames);
            }
        }
    }
}
