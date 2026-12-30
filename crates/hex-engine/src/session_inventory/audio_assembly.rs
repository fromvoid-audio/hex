//! Sealed control-only final Session targets. No public inventory/clip reference,
//! Arc, Deref, raw adoption or mutable graph escape is provided by this package.
use super::*;
use crate::{
    AudioStorageError,
    audio_only_inputs::{OwnedAudioInputs, OwnedAudioSource, SourceKind},
    owned_shared::{OwnedShared, SharedDeclaration},
    session_audio_preparation::SessionSourceConstruction,
    session_shared_preparation::SessionSharedConstruction,
    session_structure_preparation::SessionStructureConstruction,
    session_tempo_preparation::SessionTempoConstruction,
};
use std::mem;
mod cleanup;
pub(crate) mod current_midi;
mod current_sampler;

mod inspection;
pub use inspection::SessionInventoryMetadata;
use inspection::meter_error;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SessionAssemblyCapacity {
    pub scene_bytes: usize,
    pub track_bytes: usize,
    pub cell_bytes: usize,
    pub index_bytes: usize,
    pub range_bytes: usize,
    pub audio_bytes: usize,
    pub pair_bytes: usize,
    pub previous_growth_backing_bytes: usize,
    pub meter_copy_bytes: usize,
    pub meter_bytes: usize,
    pub meter_owned_allocations: usize,
    pub sampler_factory_bytes: usize,
    pub sampler_midi_bytes: usize,
}
impl SessionAssemblyCapacity {
    pub(crate) fn bytes(self) -> Result<usize, AudioStorageError> {
        [
            self.scene_bytes,
            self.track_bytes,
            self.cell_bytes,
            self.index_bytes,
            self.range_bytes,
            self.audio_bytes,
            self.pair_bytes,
            self.meter_copy_bytes,
            self.meter_bytes,
            self.sampler_factory_bytes,
            self.sampler_midi_bytes,
        ]
        .into_iter()
        .try_fold(0_usize, |n, b| {
            n.checked_add(b).ok_or(AudioStorageError::Overflow)
        })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClipPlan {
    pub(crate) active: bool,
    pub(crate) source_row: usize,
    pub(crate) bank_source: usize,
    pub(crate) handle: u64,
    pub(crate) clip: ClipId,
    pub(crate) track: TrackId,
    pub(crate) scene: SceneId,
    pub(crate) asset: AssetId,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) loop_range: Option<hex_project::SessionAudioLoop>,
    pub(crate) gain: hex_project::ClipGain,
}
pub(crate) struct SceneRangePlan {
    pub(crate) id: SceneId,
    pub(crate) start: usize,
    pub(crate) end: usize,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Unstarted,
    Pending,
    Complete,
}
/// Whole final-order row: binding and declaration cannot be independently sorted.
/// Constructor declaration is non-Clone and owns no extra Arc/Weak handle.
pub(crate) struct AudioTarget {
    plan: ClipPlan,
    clip: Option<PreparedSessionAudioClip>,
    declaration: Option<SharedDeclaration>,
    actual_handle: Option<u64>,
    source_disposal: Step,
    name_disposal: Step,
}
impl AudioTarget {
    pub(crate) fn vacant(&self) -> bool {
        self.clip.is_none() && self.actual_handle.is_none() && self.declaration.is_none()
    }
    pub(crate) fn commit(&mut self, owner: OwnedAudioSource, name: String) {
        let OwnedAudioSource { kind, handle } = owner;
        let source = match kind {
            SourceKind::Resident(audio) => PreparedAudioSource::Resident(audio),
            SourceKind::Streamed(metadata) => {
                let (arc, declaration) = metadata.into_paired_parts_on_control();
                self.declaration = Some(declaration);
                PreparedAudioSource::Streamed(arc)
            }
        };
        // No fallible call/destructor between source split and persistent install.
        self.clip = Some(PreparedSessionAudioClip {
            placement: None,
            active: self.plan.active,
            id: self.plan.clip,
            track: self.plan.track,
            scene: self.plan.scene,
            name,
            asset: self.plan.asset,
            source_start: self.plan.start,
            source_end: self.plan.end,
            loop_range: self.plan.loop_range,
            gain: self.plan.gain.linear(),
            source,
        });
        self.actual_handle = Some(handle);
    }
    fn matches(
        &self,
        clip: &PreparedSessionAudioClip,
        bank: &OwnedAudioInputs,
    ) -> Result<(), AudioStorageError> {
        let (asset, source) = bank
            .sources
            .get(self.plan.bank_source)
            .ok_or(AudioStorageError::SourceMismatch)?;
        if clip.placement.is_some()
            || self.actual_handle != Some(self.plan.handle)
            || *asset != self.plan.asset
            || clip.active != self.plan.active
            || clip.id != self.plan.clip
            || clip.track != self.plan.track
            || clip.scene != self.plan.scene
            || clip.asset != self.plan.asset
            || clip.source_start != self.plan.start
            || clip.source_end != self.plan.end
            || clip.loop_range != self.plan.loop_range
            || clip.gain != self.plan.gain.linear()
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        let same = match (&clip.source, &source.kind) {
            (PreparedAudioSource::Resident(a), SourceKind::Resident(b)) => {
                self.declaration.is_none() && a.shares_pcm_with(b)
            }
            (PreparedAudioSource::Streamed(a), SourceKind::Streamed(b)) => {
                Arc::ptr_eq(a, b.arc())
                    && self.declaration.as_ref().and_then(|d| d.parts(a)) == b.parts()
                    && b.parts().is_some()
            }
            _ => false,
        };
        if !same {
            return Err(AudioStorageError::SourceMismatch);
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AssemblyPhase {
    #[default]
    Vacant,
    Reserved,
    Partial,
    Installed,
    Cleaning,
    Complete,
}
#[derive(Default)]
pub(crate) struct SessionAssembly {
    scenes: Vec<PreparedSessionScene>,
    tracks: Vec<PreparedSessionTrack>,
    cells: Vec<PreparedSessionCell>,
    indices: Vec<usize>,
    ranges: Vec<PreparedSessionSceneCellRange>,
    audio: Vec<PreparedSessionAudioClip>,
    pairs: Vec<AudioTarget>,
    inventory: Option<PreparedSessionInventory>,
    timing: Option<PreparedTempoMap>,
    meter_copy: hex_project::MeterMapCopyCustody,
    meter: Option<hex_project::MeterMap>,
    sine: Option<Arc<SineTable>>,
    sine_declaration: Option<SharedDeclaration>,
    contexts: Option<OwnedShared<crate::shared_analytic::SharedAnalyticContextTable>>,
    metadata_handles: [u64; 3],
    phase: AssemblyPhase,
    growth: usize,
    unused_midi: Vec<PreparedSessionMidiClip>,
    unused_mutable: Vec<PreparedMutableTrackInstrument>,
    sampler_factories: Vec<current_sampler::FactoryBinding>,
    sampler_midi: Vec<current_midi::MidiTarget>,
    sampler_midi_scope: Option<u64>,
    sampler_context_address: Option<usize>,
    name_pending: bool,
    scene_cursor: usize,
    track_cursor: usize,
    pending_source: Option<PreparedAudioSource>,
    pending_name: Option<String>,
    pending_pair: Option<usize>,
    sine_disposal: Step,
    context_disposal: Step,
    #[cfg(test)]
    pub(crate) fail_after_move: Option<usize>,
    #[cfg(test)]
    pub(crate) wrong_handle: bool,
    #[cfg(test)]
    pub(crate) occupy_name: bool,
    #[cfg(test)]
    pub(crate) panic_after_move: Option<usize>,
    #[cfg(test)]
    pub(crate) disposal_probe: Option<crate::audio_preparation::DropProbe>,
}
fn bytes<T>(v: &Vec<T>) -> Result<usize, AudioStorageError> {
    v.capacity()
        .checked_mul(mem::size_of::<T>())
        .ok_or(AudioStorageError::Overflow)
}
fn reserve<T>(v: &mut Vec<T>, n: usize, growth: &mut usize) -> Result<(), AudioStorageError> {
    if n > v.capacity() {
        *growth = growth
            .checked_add(bytes(v)?)
            .ok_or(AudioStorageError::Overflow)?;
    }
    v.try_reserve_exact(n.saturating_sub(v.len()))
        .map_err(|_| AudioStorageError::Allocation)
}
impl SessionAssembly {
    pub(crate) fn shared_storage(
        &self,
    ) -> Result<crate::session_shared_preparation::InventorySharedView<'_>, AudioStorageError> {
        self.shared_storage_at(None)
    }
    pub(crate) fn capacity(
        &self,
        growth: bool,
    ) -> Result<SessionAssemblyCapacity, AudioStorageError> {
        self.capacity_at(growth, None)
    }
    pub(crate) fn can_transfer_revision(&self) -> bool {
        self.phase == AssemblyPhase::Installed && self.inventory.is_some()
    }
    pub(crate) fn can_restore_revision(&self) -> bool {
        self.phase == AssemblyPhase::Installed
            && self.inventory.is_none()
            && self.scenes.capacity() == 0
            && self.tracks.capacity() == 0
            && self.cells.capacity() == 0
            && self.indices.capacity() == 0
            && self.ranges.capacity() == 0
            && self.audio.capacity() == 0
            && self.timing.is_none()
            && self.sine.is_none()
            && self.contexts.is_none()
            && self.unused_midi.capacity() == 0
            && self.unused_mutable.capacity() == 0
            && self.pending_source.is_none()
            && self.pending_name.is_none()
            && self.pending_pair.is_none()
            && !self.name_pending
            && self.scene_cursor == 0
            && self.track_cursor == 0
            && self.sine_disposal == Step::Unstarted
            && self.context_disposal == Step::Unstarted
    }
    pub(crate) fn transfer_revision(&mut self, target: &mut Option<PreparedSessionInventory>) {
        *target = self.inventory.take();
    }
    pub(crate) fn restore_revision(&mut self, source: &mut Option<PreparedSessionInventory>) {
        self.inventory = source.take();
    }
    pub(crate) fn shared_storage_at<'a>(
        &'a self,
        external: Option<&'a PreparedSessionInventory>,
    ) -> Result<crate::session_shared_preparation::InventorySharedView<'a>, AudioStorageError> {
        if self.inventory.is_some() && external.is_some() {
            return Err(AudioStorageError::SourceMismatch);
        }
        let (sine, contexts) = if let Some(i) = self.inventory.as_ref().or(external) {
            if self.sine.is_some() || self.contexts.is_some() {
                return Err(AudioStorageError::SourceMismatch);
            }
            (Some(&i.sine_table), Some(&i.shared_contexts))
        } else {
            (self.sine.as_ref(), self.contexts.as_ref())
        };
        let sine = match (sine, self.sine_declaration.as_ref()) {
            (Some(a), Some(d)) => Some((a, d)),
            (None, None) => None,
            _ => return Err(AudioStorageError::SourceMismatch),
        };
        Ok(crate::session_shared_preparation::InventorySharedView { sine, contexts })
    }
    pub(crate) fn capacity_at(
        &self,
        include_growth: bool,
        external: Option<&PreparedSessionInventory>,
    ) -> Result<SessionAssemblyCapacity, AudioStorageError> {
        // Exhaustive ownership inventory: seven charged Vec backings; names,
        // referenced source allocations, tempo and fixed shared data stay in
        // their parent charge groups while their exact paired owning locations
        // move. Optional inventory contains those SAME vectors, never duplicates.
        // Pending name/source and timing/shared destinations are persistent.
        if self.inventory.is_some() && external.is_some() {
            return Err(AudioStorageError::SourceMismatch);
        }
        if let Some(i) = self.inventory.as_ref().or(external)
            && (self.scenes.capacity() != 0
                || self.tracks.capacity() != 0
                || self.cells.capacity() != 0
                || self.indices.capacity() != 0
                || self.ranges.capacity() != 0
                || self.audio.capacity() != 0
                || self.timing.is_some()
                || self.sine.is_some()
                || self.contexts.is_some()
                || self.pending_source.is_some()
                || self.pending_name.is_some()
                || self.pending_pair.is_some()
                || self.name_pending
                || self.meter.is_some()
                || i.routed_midi_clips.capacity() != 0
                || i.midi_source_roots.capacity() != 0
                || i.mutable_history_retarget_storage_bytes != 0
                || i.instrument_automation_storage_bytes != 0
                || i.instrument_automation_indices.iter().any(Option::is_some)
                || i.armed_instrument_index.is_some())
        {
            return Err(AudioStorageError::UnknownStorage);
        }
        let sampler_midi_bytes = self.current_sampler_midi_bytes(external)?;
        if let Some(i) = self.inventory.as_ref().or(external) {
            let (work, bank, refs) = self.current_sampler_midi_facts(external)?;
            if i.work != work
                || i.midi_note_bank_storage_bytes != bank
                || i.midi_note_bank_reference_count != refs
            {
                return Err(AudioStorageError::SourceMismatch);
            }
        }
        let sampler_factory_bytes = self.current_sampler_bytes(external)?;
        let copy_meter = self.meter_copy.capacity();
        let meter_copy_bytes = copy_meter
            .layout
            .checked_backing_bytes()
            .ok_or(AudioStorageError::Overflow)?;
        let actual_meter = self
            .inventory
            .as_ref()
            .or(external)
            .map(|i| &i.meter_map)
            .or(self.meter.as_ref());
        let meter_bytes = actual_meter
            .map(|meter| meter.owned_allocation_layout().checked_backing_bytes())
            .unwrap_or(Some(0))
            .ok_or(AudioStorageError::Overflow)?;
        let meter_owned_allocations = usize::from(copy_meter.layout.point_capacity() != 0)
            + usize::from(copy_meter.layout.prefix_capacity() != 0)
            + actual_meter.map_or(0, |meter| {
                let layout = meter.owned_allocation_layout();
                usize::from(layout.point_capacity() != 0)
                    + usize::from(layout.prefix_capacity() != 0)
            });
        // Installed vectors have moved to inventory; count actual backings there.
        let (scenes, tracks, cells, indices, ranges, audio) =
            if let Some(i) = self.inventory.as_ref().or(external) {
                (
                    &i.scenes,
                    &i.tracks,
                    &i.cells,
                    &i.scene_cell_indices,
                    &i.scene_cell_ranges,
                    &i.audio_clips,
                )
            } else {
                (
                    &self.scenes,
                    &self.tracks,
                    &self.cells,
                    &self.indices,
                    &self.ranges,
                    &self.audio,
                )
            };
        let report = SessionAssemblyCapacity {
            sampler_factory_bytes,
            sampler_midi_bytes,
            meter_copy_bytes,
            meter_bytes,
            meter_owned_allocations,
            scene_bytes: bytes(scenes)?,
            track_bytes: bytes(tracks)?,
            cell_bytes: bytes(cells)?,
            index_bytes: bytes(indices)?,
            range_bytes: bytes(ranges)?,
            audio_bytes: bytes(audio)?,
            pair_bytes: bytes(&self.pairs)?,
            previous_growth_backing_bytes: if include_growth {
                self.growth
                    .checked_add(copy_meter.previous_growth_backing_bytes)
                    .ok_or(AudioStorageError::Overflow)?
            } else {
                0
            },
        };
        report.bytes()?;
        Ok(report)
    }
    pub(crate) fn reserve(
        &mut self,
        project: &hex_project::Project,
        structure: &SessionStructureConstruction,
        sources: &SessionSourceConstruction,
        handles: [u64; 3],
    ) -> Result<(), AudioStorageError> {
        if self.phase != AssemblyPhase::Vacant
            || self.inventory.is_some()
            || !self.pairs.is_empty()
            || !self.scenes.is_empty()
            || !self.tracks.is_empty()
            || !self.cells.is_empty()
            || !self.audio.is_empty()
            || !self.indices.is_empty()
            || !self.ranges.is_empty()
            || self.pending_pair.is_some()
            || self.pending_name.is_some()
            || self.pending_source.is_some()
            || self.scene_cursor != 0
            || self.track_cursor != 0
            || self.name_pending
            || self.unused_midi.capacity() != 0
            || self.unused_mutable.capacity() != 0
            || self.sine_declaration.is_some()
            || self.sine.is_some()
            || self.contexts.is_some()
            || self.timing.is_some()
        {
            return Err(AudioStorageError::Capacity);
        }
        self.phase = AssemblyPhase::Reserved;
        self.meter_copy
            .prepare_from(project.meter_map())
            .map_err(meter_error)?;
        self.growth = 0;
        let (scenes, tracks, cells) = structure.counts();
        let audio = sources.assembly_plans().count();
        reserve(&mut self.scenes, scenes, &mut self.growth)?;
        reserve(&mut self.tracks, tracks, &mut self.growth)?;
        reserve(&mut self.cells, cells, &mut self.growth)?;
        reserve(&mut self.indices, cells, &mut self.growth)?;
        reserve(&mut self.ranges, scenes, &mut self.growth)?;
        reserve(&mut self.audio, audio, &mut self.growth)?;
        reserve(&mut self.pairs, audio, &mut self.growth)?;
        self.scenes.extend(structure.assembly_scene_targets());
        self.tracks.extend(structure.assembly_track_targets());
        self.cells.extend(structure.assembly_cells(sources)?);
        self.indices.extend_from_slice(structure.assembly_indices());
        self.ranges.extend(
            structure
                .assembly_ranges()
                .map(|r| PreparedSessionSceneCellRange {
                    id: r.id,
                    start: r.start,
                    end: r.end,
                }),
        );
        self.pairs
            .extend(sources.assembly_plans().map(|plan| AudioTarget {
                plan,
                clip: None,
                declaration: None,
                actual_handle: None,
                source_disposal: Step::Unstarted,
                name_disposal: Step::Unstarted,
            }));
        self.pairs.sort_unstable_by_key(|r| r.plan.clip);
        if self
            .pairs
            .windows(2)
            .any(|w| w[0].plan.clip >= w[1].plan.clip)
            || handles.contains(&0)
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        #[cfg(test)]
        {
            if self.wrong_handle
                && let Some(row) = self.pairs.first_mut()
            {
                row.plan.handle = row
                    .plan
                    .handle
                    .checked_add(1)
                    .ok_or(AudioStorageError::Overflow)?;
            }
            if self.occupy_name
                && let Some(scene) = self.scenes.first_mut()
            {
                scene.name = "occupied negative owner".into();
            }
        }
        self.metadata_handles = handles;
        Ok(())
    }
    pub(crate) fn construct(
        &mut self,
        sources: &mut SessionSourceConstruction,
        structure: &mut SessionStructureConstruction,
        tempo: &mut SessionTempoConstruction,
        shared: &mut SessionSharedConstruction,
        bank: &OwnedAudioInputs,
    ) -> Result<(), AudioStorageError> {
        if self.phase != AssemblyPhase::Reserved
            || self.inventory.is_some()
            || !self.audio.is_empty()
            || self.audio.capacity() < self.pairs.len()
            || self.timing.is_some()
            || self.sine.is_some()
            || self.sine_declaration.is_some()
            || self.contexts.is_some()
        {
            return Err(AudioStorageError::Capacity);
        }
        structure.validate(sources, true)?;
        structure.preflight_final_names(&self.scenes, &self.tracks)?;
        for row in &self.pairs {
            if !row.vacant() {
                return Err(AudioStorageError::Capacity);
            }
            sources.validate_assembly_row(&row.plan, bank)?;
        }
        shared.preflight_inventory_transfer(self.metadata_handles)?;
        tempo.preflight_inventory_transfer()?;
        if self.meter.is_some()
            || self.meter_copy.phase() != hex_project::MeterMapCopyPhase::Validated
        {
            return Err(AudioStorageError::Capacity);
        }
        self.meter_copy
            .transfer_into(&mut self.meter)
            .map_err(meter_error)?;
        self.phase = AssemblyPhase::Partial;
        #[cfg(test)]
        let mut moved = 0;
        for index in 0..self.scenes.len() {
            if !structure.commit_scene(index, &mut self.scenes) {
                return Err(AudioStorageError::SourceMismatch);
            }
            #[cfg(test)]
            {
                self.fault(moved)?;
                moved += 1;
            }
        }
        for index in 0..self.tracks.len() {
            if !structure.commit_track(index, &mut self.tracks) {
                return Err(AudioStorageError::SourceMismatch);
            }
            #[cfg(test)]
            {
                self.fault(moved)?;
                moved += 1;
            }
        }
        for index in 0..self.pairs.len() {
            let row = &mut self.pairs[index];
            let plan = row.plan;
            if !sources.commit_assembly_row(&plan, row) {
                return Err(AudioStorageError::SourceMismatch);
            }
            #[cfg(test)]
            {
                self.fault(moved)?;
                moved += 1;
            }
        }
        // Fixed moves from already paired persistent rows to final sorted vector.
        for row in &mut self.pairs {
            if let Some(clip) = row.clip.take() {
                self.audio.push(clip);
            } else {
                return Err(AudioStorageError::SourceMismatch);
            }
        }
        if !tempo.commit_inventory_transfer(&mut self.timing)
            || !shared.commit_inventory_transfer(
                &mut self.sine,
                &mut self.sine_declaration,
                &mut self.contexts,
            )
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        #[cfg(test)]
        {
            self.fault(moved)?;
        }
        // Test audit observes the actual installed tuple/allocation identity.
        // Normal commit already borrowed-preflighted every source/target; no
        // new fallible provider/allocator work occurs after those fixed moves.
        #[cfg(test)]
        self.validate_pairs(bank)?;
        let contains_streamed_sources = self
            .audio
            .iter()
            .any(|c| matches!(c.source, PreparedAudioSource::Streamed(_)));
        if self.timing.is_none()
            || self.sine.is_none()
            || self.contexts.is_none()
            || self.meter.is_none()
        {
            return Err(AudioStorageError::UnknownStorage);
        }
        let (midi_work, midi_bank_bytes, midi_bank_refs) = self.current_sampler_midi_facts(None)?;
        for track in &mut self.tracks {
            track.work = self
                .unused_midi
                .iter()
                .filter(|c| c.track == track.id)
                .fold(SessionWorkEnvelope::default(), |n, c| {
                    n.component_max(c.work)
                });
        }
        // No allocation/fallible helper after taking the first final owner.
        if let (Some(timing), Some(sine_table), Some(shared_contexts), Some(meter_map)) = (
            self.timing.take(),
            self.sine.take(),
            self.contexts.take(),
            self.meter.take(),
        ) {
            self.inventory = Some(PreparedSessionInventory {
                meter_map,
                routed_midi_clips: Vec::new(),
                midi_source_roots: Vec::new(),
                timing,
                periodic_tempo: tempo.periodic,
                periodic_tempo_error: tempo.periodic_error,
                source_admission_max_micro_bpm: tempo.source_admission_max_micro_bpm,
                sine_table,
                scenes: mem::take(&mut self.scenes),
                has_clip_follows: self.cells.iter().any(|cell| cell.follow.is_some()),
                cells: mem::take(&mut self.cells),
                scene_cell_indices: mem::take(&mut self.indices),
                scene_cell_ranges: mem::take(&mut self.ranges),
                tracks: mem::take(&mut self.tracks),
                midi_clips: mem::take(&mut self.unused_midi),
                mutable_instruments: mem::take(&mut self.unused_mutable),
                mutable_history_retarget_storage_bytes: 0,
                instrument_automation_storage_bytes: 0,
                instrument_automation_indices: [None; hex_project::MAX_TRACKS],
                armed_instrument_index: None,
                audio_clips: mem::take(&mut self.audio),
                work: midi_work,
                contains_streamed_sources,
                midi_note_bank_storage_bytes: midi_bank_bytes,
                midi_note_bank_reference_count: midi_bank_refs,
                shared_contexts,
            });
            self.phase = AssemblyPhase::Installed;
            #[cfg(test)]
            self.fault(moved + 1)?;
            Ok(())
        } else {
            Err(AudioStorageError::UnknownStorage)
        }
    }
}
