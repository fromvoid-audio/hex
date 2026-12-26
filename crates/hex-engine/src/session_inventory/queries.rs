//! Read-only inventory queries, lookups, and storage accounting visitors.

use super::*;

pub(crate) type PreparedMidiProcessorRef<'a> = (
    std::num::NonZeroU64,
    bool,
    Option<&'a hex_lattice::PreparedParameterAutomation>,
    Option<&'a hex_lattice::PreparedModulationState>,
    &'a dyn hex_lattice::midi_processor::PreparedNativeMidiProcessor,
);

impl PreparedSessionInventory {
    pub fn meter_map(&self) -> &hex_project::MeterMap {
        &self.meter_map
    }

    pub fn timing(&self) -> &PreparedTempoMap {
        &self.timing
    }

    pub(crate) fn periodic_tempo(&self) -> Option<PreparedPeriodicSessionTempo> {
        self.periodic_tempo
    }

    pub(crate) fn section_tempo(
        &self,
        region: hex_project::LoopRegion,
    ) -> Result<PreparedPeriodicSessionTempo, PreparedTempoError> {
        if let Some(tempo) = self
            .periodic_tempo
            .filter(|tempo| tempo.matches_region(region))
        {
            return Ok(tempo);
        }
        PreparedPeriodicSessionTempo::prepare(&self.timing, region)
    }

    pub(crate) fn periodic_tempo_error(&self) -> Option<PreparedTempoError> {
        self.periodic_tempo_error
    }

    pub fn sine_table(&self) -> &Arc<SineTable> {
        &self.sine_table
    }

    pub(crate) fn shared_contexts(
        &self,
    ) -> &Arc<crate::shared_analytic::SharedAnalyticContextTable> {
        &self.shared_contexts
    }

    pub fn scenes(&self) -> &[PreparedSessionScene] {
        &self.scenes
    }

    /// Finite ordinary source-program allowance for one immutable revision.
    /// Each distinct program visits one root and four vector DATA rows, even
    /// when a vector is empty. This does not widen restricted graph admission.
    pub fn instrument_automation_reservation() -> crate::AudioStorageLedgerReservation {
        instrument_automation::reservation()
    }

    pub(crate) fn instrument_automation_construction_bytes(
        project: &Project,
        native_input: Option<crate::NativeParameterInputTarget>,
    ) -> Result<usize, crate::Invalid> {
        instrument_automation::construction_bytes(project, native_input)
    }

    /// Program backing only; this does not audit the complete native graph.
    pub fn visit_instrument_automation_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        for entry in &self.mutable_instruments {
            if let Some(program) = &entry.automation {
                program.visit(ledger)?;
            }
        }
        Ok(())
    }

    /// Retained canonical source program bytes, excluding provider factories.
    pub fn instrument_automation_storage_bytes(&self) -> usize {
        self.instrument_automation_storage_bytes
    }

    pub(crate) fn instrument_modulation(
        &self,
        receiver: TrackId,
    ) -> Option<&hex_lattice::PreparedModulationState> {
        self.mutable_instruments
            .iter()
            .find(|entry| entry.track == receiver)?
            .automation
            .as_ref()?
            .modulation
            .as_ref()
    }

    /// Borrow one receiving source's program; contributors never own copies.
    pub fn instrument_automation(
        &self,
        receiver: TrackId,
        device: DeviceId,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.mutable_instruments
            .iter()
            .find(|entry| entry.track == receiver)?
            .automation
            .as_ref()
            .filter(|program| program.device == device)
            .map(|program| &program.values)
    }

    /// The receiver's prepared program is the authority for stage ownership.
    pub(crate) fn has_instrument_output_modulation_at(
        &self,
        index: usize,
        device: DeviceId,
    ) -> bool {
        self.instrument_program_at(index)
            .filter(|program| program.device == device)
            .and_then(|program| program.modulation.as_ref())
            .is_some_and(|modulation| modulation.program().host_output_gain_base().is_some())
    }

    fn instrument_program_at(&self, index: usize) -> Option<&instrument_automation::Program> {
        let slot = self
            .instrument_automation_indices
            .get(index)
            .copied()
            .flatten()?;
        let entry = self.mutable_instruments.get(usize::from(slot))?;
        if self.tracks.get(index)?.id != entry.track {
            return None;
        }
        entry.automation.as_ref()
    }

    /// Constant-time receiving-track view for per-frame compensated generation.
    /// The fixed index owns no program and is populated only on control.
    pub(crate) fn instrument_automation_at(
        &self,
        index: usize,
        device: DeviceId,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.instrument_program_at(index)
            .filter(|program| program.device == device)
            .map(|program| &program.values)
    }

    /// The exact receiving program chosen during control-side preparation.
    pub(crate) fn armed_instrument_automation(
        &self,
        target: crate::NativeParameterInputTarget,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.instrument_automation_at(self.armed_instrument_index?, target.device())
    }

    /// Look up any receiving instrument automation program by canonical device ID.
    pub(crate) fn instrument_automation_for_device(
        &self,
        device: DeviceId,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.instrument_automation_for_device_id(device.value())
    }

    /// Look up any receiving instrument automation program by raw device ID.
    pub(crate) fn instrument_automation_for_device_id(
        &self,
        device_id: u64,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.mutable_instruments
            .iter()
            .filter_map(|entry| entry.automation.as_ref())
            .find(|program| program.device.value() == device_id)
            .map(|program| &program.values)
    }

    /// Look up any track or source-prefix MIDI processor automation program by canonical device ID.
    pub(crate) fn midi_processor_automation_for_device(
        &self,
        device: DeviceId,
    ) -> Option<&hex_lattice::PreparedParameterAutomation> {
        self.mutable_instruments
            .iter()
            .flat_map(|entry| {
                entry
                    .midi_processors
                    .iter()
                    .chain(entry.source_midi_processors.iter())
            })
            .find(|proc| proc.identity.get() == device.value())
            .and_then(|proc| proc.bypass_automation.as_ref())
    }

    pub(crate) fn resource_factory_inline_bytes(&self) -> Result<usize, crate::AudioStorageError> {
        self.mutable_instruments
            .iter()
            .try_fold(0usize, |bytes, entry| {
                let Some(bound) = entry.resource_factory_inline_bound else {
                    return Ok(bytes);
                };
                let actual = crate::native_device_resources::resource_factory_storage_bytes(
                    entry.factory.as_ref(),
                    bound,
                )?;
                let proof = resource_retarget_inline_bytes(entry)?;
                bytes
                    .checked_add(actual)
                    .and_then(|bytes| bytes.checked_add(proof))
                    .ok_or(crate::AudioStorageError::Overflow)
            })
    }

    /// Resource factories are inline except for the audited drum rack pad table. The
    /// host validates the dynamic payload size against its pre-allocation definition bound.
    /// Only an audited scalar sampler or rack retarget proof is admitted alongside its
    /// factory. Other resource-factory proof/heap owners still refuse.
    pub(crate) fn visit_device_resource_factories<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
        resources: &crate::native_device_resources::PreparedDeviceResources,
    ) -> Result<(), crate::AudioStorageError> {
        self.visit_instrument_automation_storage(ledger)?;
        if !ledger.native_payload_once(self)? {
            return Ok(());
        }
        ledger.vec(&self.mutable_instruments)?;
        for factory in &self.mutable_instruments {
            let Some(bound) = resources.factory_inline_bound(factory.track) else {
                continue;
            };
            let bytes = crate::native_device_resources::resource_factory_storage_bytes(
                factory.factory.as_ref(),
                bound,
            )?;
            let proof_bytes = resource_retarget_inline_bytes(factory)?;
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(&factory.factory),
                crate::audio_storage::Location("registered-resource-factory-inline", 0),
                bytes,
            )?;
            if let Some(proof) = &factory.history_retarget_target {
                ledger.bytes(
                    crate::audio_storage::Owner::exclusive(proof),
                    crate::audio_storage::Location("registered-resource-retarget-inline", 0),
                    proof_bytes,
                )?;
            }
        }
        Ok(())
    }

    /// Actual private offline sampler factory backing, without source owners.
    pub(crate) fn visit_control_sampler_factories<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
        sources: &crate::native_device_resources::ControlSamplerSources,
    ) -> Result<(), crate::AudioStorageError> {
        self.visit_instrument_automation_storage(ledger)?;
        if !ledger.native_payload_once(self)? {
            return Ok(());
        }
        ledger.vec(&self.mutable_instruments)?;
        for factory in self
            .mutable_instruments
            .iter()
            .filter(|f| sources.has_track(f.track))
        {
            if !factory
                .factory
                .as_any()
                .is::<hex_devices::sampler::PreparedSamplerRuntime>()
            {
                return Err(crate::AudioStorageError::UnknownStorage);
            }
            ledger.bytes(
                crate::audio_storage::Owner::exclusive(&factory.factory),
                crate::audio_storage::Location("control-sampler-factory", 0),
                std::mem::size_of_val(factory.factory.as_ref()),
            )?;
            let proof_bytes = resource_retarget_inline_bytes(factory)?;
            if let Some(proof) = &factory.history_retarget_target {
                ledger.bytes(
                    crate::audio_storage::Owner::exclusive(proof),
                    crate::audio_storage::Location("control-sampler-retarget-inline", 0),
                    proof_bytes,
                )?;
            }
        }
        Ok(())
    }

    /// Sparse stored cells in canonical project order; absent keys remain empty.
    /// The track and content of one cell, copied so the callback keeps no borrow.
    pub(crate) fn cell_route(&self, index: usize) -> Option<(TrackId, PreparedSessionCellContent)> {
        self.cells.get(index).map(|cell| (cell.track, cell.content))
    }
    pub fn cells(&self) -> &[PreparedSessionCell] {
        &self.cells
    }

    /// Configured follow action for `scene`, if present in this revision.
    pub(crate) fn scene_follow_action(
        &self,
        scene: SceneId,
    ) -> Option<hex_project::SceneFollowAction> {
        self.scenes
            .iter()
            .find(|item| item.id == scene)
            .map(|item| item.follow_action)
    }

    pub(crate) fn scene_lead_in(&self, scene: SceneId) -> Option<scene_lead_in::PreparedLeadIn> {
        self.scenes.iter().find(|item| item.id == scene)?.lead_in
    }

    pub(crate) fn has_clip_follows(&self) -> bool {
        self.has_clip_follows
    }

    /// The track and scene a clip sits in.
    fn clip_place(&self, clip: ClipId) -> Option<(TrackId, SceneId)> {
        let audio = self.audio_clip(clip).map(|clip| (clip.track, clip.scene));
        audio.or_else(|| self.midi_clip(clip).map(|clip| (clip.track, clip.scene)))
    }

    pub(crate) fn clip_scene(&self, clip: ClipId) -> Option<SceneId> {
        self.clip_place(clip).map(|(_, scene)| scene)
    }

    /// The follow rule of a playing clip.
    pub(crate) fn clip_follow(&self, clip: ClipId) -> Option<&clip_follow::PreparedClipFollow> {
        let (track, scene) = self.clip_place(clip)?;
        let (start, end) = self.scene_cell_range(scene)?;
        let indices = self.scene_cell_indices.get(start..end)?;
        let mut cells = indices.iter().filter_map(|&index| self.cells.get(index));
        cells.find(|cell| cell.track == track)?.follow.as_ref()
    }

    /// Next scene in canonical grid order immediately following `scene`, or
    /// `None` if `scene` is absent or at the end of the grid.
    pub(crate) fn next_scene_after(&self, scene: SceneId) -> Option<SceneId> {
        let index = self.scenes.iter().position(|item| item.id == scene)?;
        self.scenes.get(index + 1).map(|item| item.id)
    }

    /// Copyable scene bounds for command paths that mutate playback while iterating.
    pub(crate) fn scene_cell_range(&self, scene: SceneId) -> Option<(usize, usize)> {
        let index = self
            .scene_cell_ranges
            .binary_search_by_key(&scene, |range| range.id)
            .ok()?;
        let range = self.scene_cell_ranges.get(index)?;
        Some((range.start, range.end))
    }

    pub(crate) fn scene_cell_index(&self, position: usize) -> Option<usize> {
        self.scene_cell_indices.get(position).copied()
    }

    /// The tracks inside `group` at any depth, or `None` if it does not exist.
    pub(crate) fn tracks_inside(&self, group: TrackId) -> Option<&[PreparedSessionTrack]> {
        let index = self.tracks.iter().position(|track| track.id == group)?;
        self.tracks.get(index + 1..self.tracks[index].subtree_end)
    }

    /// Track mix state remains in canonical project order.
    pub fn tracks(&self) -> &[PreparedSessionTrack] {
        &self.tracks
    }

    /// MIDI templates sorted by globally unique clip ID.
    pub(crate) fn tuning_source_facts_match(&self, other: &Self) -> bool {
        self.midi_clips.len() == other.midi_clips.len()
            && self.routed_midi_clips.len() == other.routed_midi_clips.len()
            && self
                .midi_clips
                .iter()
                .zip(&other.midi_clips)
                .chain(self.routed_midi_clips.iter().zip(&other.routed_midi_clips))
                .all(|(a, b)| {
                    a.id == b.id
                        && a.scene == b.scene
                        && a.source_content_matches(b)
                        && a.instrument_id == b.instrument_id
                        && a.instrument_state == b.instrument_state
                        && a.instrument_enabled == b.instrument_enabled
                })
    }
    pub fn midi_clips(&self) -> &[PreparedSessionMidiClip] {
        &self.midi_clips
    }
    pub(crate) fn activity_midi_clips(
        &self,
    ) -> impl Iterator<Item = &PreparedSessionMidiClip> + Clone {
        // Local clips on a routed destination are hidden. The routed table
        // already contains exactly the active source occurrences for those tracks.
        self.midi_clips
            .iter()
            .filter(|clip| {
                self.midi_source_roots
                    .binary_search_by_key(&clip.track, |&(track, _)| track)
                    .is_err()
            })
            .chain(&self.routed_midi_clips)
    }

    pub fn midi_clip(&self, id: ClipId) -> Option<&PreparedSessionMidiClip> {
        self.midi_clips
            .binary_search_by_key(&id, |clip| clip.id)
            .ok()
            .and_then(|index| self.midi_clips.get(index))
    }

    /// Resolve one source clip through the destination's selected MIDI bus.
    /// Routed templates retain source clip identity and destination occurrence ownership.
    pub(crate) fn midi_clip_for_track(
        &self,
        id: ClipId,
        destination: TrackId,
    ) -> Option<&PreparedSessionMidiClip> {
        if self
            .midi_source_roots
            .binary_search_by_key(&destination, |&(track, _)| track)
            .is_ok()
        {
            self.routed_midi_clips
                .binary_search_by_key(&(id, destination), |clip| (clip.id, clip.track))
                .ok()
                .and_then(|index| self.routed_midi_clips.get(index))
        } else {
            self.midi_clip(id).filter(|clip| clip.track == destination)
        }
    }

    /// Audio clips sorted by globally unique clip ID.
    pub fn audio_clips(&self) -> &[PreparedSessionAudioClip] {
        &self.audio_clips
    }
    pub fn audio_clip(&self, id: ClipId) -> Option<&PreparedSessionAudioClip> {
        self.audio_clips
            .binary_search_by_key(&id, |clip| clip.id)
            .ok()
            .and_then(|index| self.audio_clips.get(index))
    }

    pub fn cell(&self, track: TrackId, scene: SceneId) -> Option<PreparedSessionCellContent> {
        let (start, end) = self.scene_cell_range(scene)?;
        self.scene_cell_indices
            .get(start..end)?
            .iter()
            .filter_map(|&index| self.cells.get(index))
            .find(|cell| cell.track == track)
            .map(|cell| cell.content)
    }

    /// Componentwise sum of each project-order track's per-cell maximum.
    pub fn work(&self) -> SessionWorkEnvelope {
        self.work
    }

    /// Admit independently selectable Arrangement/Console contributors against
    /// one shared source owner. Each contributor is charged its larger voice,
    /// onset and edge envelope; note intervals include release tails. Live input
    /// and detached transition tails still require bounded runtime admission.
    /// Temporary sorted edge lists are control-only and are not retained.
    pub(crate) fn validate_shared_source_capacity(
        &self,
        canonical: &Project,
        arrangement: &crate::Project,
    ) -> Result<(), crate::Invalid> {
        for source in canonical.native_sources().iter().filter(|source| {
            source.receiver().is_some()
                && (!source.instrument().bypassed()
                    || source.instrument().has_reading_host_bypass_automation())
        }) {
            if !requires_shared_source_admission(
                source.receiver(),
                canonical
                    .source_contributors(source.id())
                    .map(|track| track.id()),
            ) {
                continue;
            }
            let limits = self
                .mutable_instruments
                .iter()
                .find(|instrument| Some(instrument.track) == source.receiver())
                .map(|instrument| {
                    crate::midi_compile::MutableInstrumentLimits::from_factory(
                        instrument.factory.as_ref(),
                    )
                })
                .transpose()?;
            let mut voices = 0usize;
            let mut onsets = 0usize;
            let mut edges = 0usize;
            for contributor in canonical.source_contributors(source.id()) {
                let track = arrangement
                    .tracks
                    .iter()
                    .find(|track| track.canonical_track_id() == Some(contributor.id()))
                    .ok_or(crate::Invalid("shared arrangement contributor is missing"))?;
                let (arrangement_voices, arrangement_onsets, arrangement_edges) =
                    arrangement_midi_envelope(track)?;
                let session = self
                    .tracks
                    .iter()
                    .find(|track| track.id == contributor.id())
                    .ok_or(crate::Invalid("shared console contributor is missing"))?;
                let clips = if self
                    .midi_source_roots
                    .binary_search_by_key(&contributor.id(), |&(track, _)| track)
                    .is_ok()
                {
                    &self.routed_midi_clips
                } else {
                    &self.midi_clips
                };
                let console_edges = clips
                    .iter()
                    .filter(|clip| clip.track == contributor.id() && clip.instrument_enabled)
                    .map(|clip| clip.source.max_query_edges())
                    .max()
                    .unwrap_or(0);
                voices = voices
                    .checked_add(arrangement_voices.max(session.work.active_voices))
                    .ok_or(crate::Invalid("shared source voice capacity overflow"))?;
                onsets = onsets
                    .checked_add(arrangement_onsets.max(session.work.query_onsets))
                    .ok_or(crate::Invalid("shared source onset capacity overflow"))?;
                edges = edges
                    .checked_add(arrangement_edges.max(console_edges))
                    .ok_or(crate::Invalid("shared source event capacity overflow"))?;
            }
            let max_voices = limits.map_or(
                crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK,
                |limits| limits.max_active_occurrences,
            );
            if voices > max_voices
                || onsets > crate::midi_compile::MAX_ONSETS_PER_WINDOW
                || limits.is_some_and(|limits| edges > limits.max_events_per_query)
            {
                return Err(crate::Invalid(
                    "shared source exceeds its combined arrangement and console capacity",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn contributor_voice_envelope(
        &self,
        id: TrackId,
        arrangement: &crate::Track,
    ) -> Result<(usize, usize), crate::Invalid> {
        let (voices, _, _) = arrangement_midi_envelope(arrangement)?;
        let session = self
            .tracks
            .iter()
            .find(|track| track.id == id)
            .ok_or(crate::Invalid("shared contributor inventory is missing"))?;
        Ok((voices, voices.max(session.work.active_voices)))
    }

    pub fn contains_streamed_sources(&self) -> bool {
        self.contains_streamed_sources
    }

    /// Accounted bytes for shared note banks and per-template Arc handles.
    pub fn midi_note_bank_storage_bytes(&self) -> usize {
        self.midi_note_bank_storage_bytes
    }

    /// Number of compact indices stored by all Session source templates.
    pub fn midi_note_bank_reference_count(&self) -> usize {
        self.midi_note_bank_reference_count
    }

    /// Reuse only across edits that preserve the source, tuning and instrument state.
    pub(crate) fn authored_instrument_limits(
        &self,
        track: TrackId,
    ) -> Option<crate::midi_compile::MutableInstrumentLimits> {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .map(|instrument| instrument.authored_limits)
    }

    pub(crate) fn mutable_instrument_factory(
        &self,
        track: TrackId,
    ) -> Option<&dyn PreparedMutableInstrumentRuntime> {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .map(|instrument| instrument.factory.as_ref())
    }

    pub(crate) fn mutable_midi_processors(
        &self,
        track: TrackId,
    ) -> impl Iterator<Item = PreparedMidiProcessorRef<'_>> + '_ {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .into_iter()
            .flat_map(|instrument| instrument.midi_processors.iter())
            .map(|proc| {
                (
                    proc.identity,
                    proc.bypassed,
                    proc.bypass_automation.as_ref(),
                    proc.modulation.as_ref(),
                    proc.factory.as_ref(),
                )
            })
    }

    pub(crate) fn mutable_source_midi_processors(
        &self,
        track: TrackId,
    ) -> impl Iterator<Item = PreparedMidiProcessorRef<'_>> + '_ {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .into_iter()
            .flat_map(|instrument| instrument.source_midi_processors.iter())
            .map(|proc| {
                (
                    proc.identity,
                    proc.bypassed,
                    proc.bypass_automation.as_ref(),
                    proc.modulation.as_ref(),
                    proc.factory.as_ref(),
                )
            })
    }

    pub(crate) fn mutable_history_retarget(
        &self,
        track: TrackId,
    ) -> Option<&dyn PreparedInstrumentHistoryRetarget> {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .and_then(|instrument| instrument.history_retarget_target.as_deref())
    }

    pub(crate) fn mutable_history_retarget_storage_bytes(&self) -> usize {
        self.mutable_history_retarget_storage_bytes
    }

    pub(crate) fn mutable_history_retarget_requires_quiescence(&self, track: TrackId) -> bool {
        self.mutable_instruments
            .iter()
            .find(|instrument| instrument.track == track)
            .is_some_and(|instrument| instrument.history_retarget_requires_quiescence)
    }

    pub(crate) fn has_mutable_instruments(&self) -> bool {
        !self.mutable_instruments.is_empty()
    }
}
