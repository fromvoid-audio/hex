//! Pair validation, metadata views, and audio storage accounting for `SessionAssembly`.

use super::*;

impl SessionAssembly {
    #[cfg(test)]
    pub(crate) fn validate_pairs(&self, bank: &OwnedAudioInputs) -> Result<(), AudioStorageError> {
        self.validate_pairs_at(bank, None)
    }
    pub(crate) fn validate_pairs_at(
        &self,
        bank: &OwnedAudioInputs,
        external: Option<&PreparedSessionInventory>,
    ) -> Result<(), AudioStorageError> {
        if self.inventory.is_some() && external.is_some() {
            return Err(AudioStorageError::SourceMismatch);
        }
        let clips = self
            .inventory
            .as_ref()
            .or(external)
            .map_or(self.audio.as_slice(), |i| i.audio_clips.as_slice());
        if clips.len() != self.pairs.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        for (row, clip) in self.pairs.iter().zip(clips) {
            row.matches(clip, bank)?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn fault(&self, index: usize) -> Result<(), AudioStorageError> {
        assert_ne!(
            self.panic_after_move,
            Some(index),
            "persistent final Session assembly panic"
        );
        if self.fail_after_move == Some(index) {
            return Err(AudioStorageError::Allocation);
        }
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn installed_clip_handles(&self) -> usize {
        self.installed_clip_handles_at(None)
    }
    pub(crate) fn installed_clip_handles_at(
        &self,
        external: Option<&PreparedSessionInventory>,
    ) -> usize {
        self.inventory
            .as_ref()
            .or(external)
            .map_or(self.audio.len(), |i| i.audio_clips.len())
            + self.pairs.iter().filter(|p| p.clip.is_some()).count()
            + usize::from(self.pending_source.is_some())
    }
    #[cfg(test)]
    pub(crate) fn cell_order(&self) -> Vec<(TrackId, SceneId, PreparedSessionCellContent)> {
        self.inventory.as_ref().map_or_else(Vec::new, |i| {
            i.cells
                .iter()
                .map(|c| (c.track, c.scene, c.content))
                .collect()
        })
    }
    #[cfg(test)]
    pub(crate) fn actual_clip_handles(&self) -> Vec<u64> {
        self.pairs.iter().filter_map(|r| r.actual_handle).collect()
    }
    #[cfg(test)]
    pub(crate) fn final_names_bytes(&self) -> usize {
        let (scenes, tracks, audio) = if let Some(i) = &self.inventory {
            (&i.scenes, &i.tracks, &i.audio_clips)
        } else {
            (&self.scenes, &self.tracks, &self.audio)
        };
        scenes.iter().map(|r| r.name.capacity()).sum::<usize>()
            + tracks.iter().map(|r| r.name.capacity()).sum::<usize>()
            + audio.iter().map(|r| r.name.capacity()).sum::<usize>()
            + self
                .pairs
                .iter()
                .filter_map(|r| r.clip.as_ref())
                .map(|r| r.name.capacity())
                .sum::<usize>()
            + self.pending_name.as_ref().map_or(0, |n| n.capacity())
    }
    #[cfg(test)]
    pub(crate) fn clip_data_alias(&self) -> bool {
        let Some(i) = &self.inventory else {
            return false;
        };
        let [first, second, ..] = i.audio_clips.as_slice() else {
            return false;
        };
        match (&first.source, &second.source) {
            (PreparedAudioSource::Resident(a), PreparedAudioSource::Resident(b)) => {
                a.shares_pcm_with(b)
            }
            (PreparedAudioSource::Streamed(a), PreparedAudioSource::Streamed(b)) => {
                Arc::ptr_eq(a, b)
            }
            _ => false,
        }
    }
    #[cfg(test)]
    pub(crate) fn original_clip_handles(&self) -> Vec<u64> {
        self.pairs.iter().map(|r| r.plan.handle).collect()
    }
    #[cfg(test)]
    pub(crate) fn sort_changed(&self) -> bool {
        self.pairs
            .iter()
            .enumerate()
            .any(|(index, r)| r.plan.source_row != index)
    }
    #[cfg(test)]
    pub(crate) fn retained_after_disposal_panic(&self) -> bool {
        self.pending_name.is_some()
            && self.pending_source.is_none()
            && self.pending_pair.is_some()
            && self.sine.is_some()
            && self.contexts.is_some()
    }
    pub(crate) fn metadata_at<'a>(
        &'a self,
        external: Option<&'a PreparedSessionInventory>,
    ) -> Option<SessionInventoryMetadata<'a>> {
        if self.phase != AssemblyPhase::Installed {
            return None;
        }
        if self.inventory.is_some() && external.is_some() {
            return None;
        }
        let inventory = self.inventory.as_ref().or(external)?;
        self.sine_declaration
            .as_ref()?
            .parts(&inventory.sine_table)?;
        Some(SessionInventoryMetadata { inventory })
    }
}
/// Restricted leaf metadata. No Clone/Deref/AsRef or legacy child reference.
/// ```compile_fail
/// fn leak(view: hex_engine::SessionInventoryMetadata<'_>) { let _ = view.sine_table(); }
/// ```
/// ```compile_fail
/// fn leak(view: hex_engine::SessionInventoryMetadata<'_>) { let _ = view.audio_clips(); }
/// ```
pub struct SessionInventoryMetadata<'a> {
    inventory: &'a PreparedSessionInventory,
}
impl<'a> SessionInventoryMetadata<'a> {
    pub fn scene_names(&self) -> impl Iterator<Item = (SceneId, &'a str)> + '_ {
        self.inventory
            .scenes
            .iter()
            .map(|s| (s.id, s.name.as_str()))
    }
    pub fn track_ids(&self) -> impl Iterator<Item = TrackId> + '_ {
        self.inventory.tracks.iter().map(|t| t.id)
    }
    pub fn audio_clip_ids(&self) -> impl Iterator<Item = ClipId> + '_ {
        self.inventory.audio_clips.iter().map(|c| c.id)
    }
    pub fn cell(&self, track: TrackId, scene: SceneId) -> Option<PreparedSessionCellContent> {
        self.inventory.cell(track, scene)
    }
    pub fn contains_streamed_sources(&self) -> bool {
        self.inventory.contains_streamed_sources
    }
    pub fn streamed_source(&self, clip: ClipId) -> Option<&'a crate::StreamedSourceMetadata> {
        match &self.inventory.audio_clip(clip)?.source {
            PreparedAudioSource::Streamed(meta) => Some(meta.as_ref()),
            _ => None,
        }
    }
}

pub(super) fn meter_error(error: hex_project::MeterMapCopyError) -> AudioStorageError {
    match error {
        hex_project::MeterMapCopyError::Occupied => AudioStorageError::Capacity,
        hex_project::MeterMapCopyError::Allocation => AudioStorageError::Allocation,
        hex_project::MeterMapCopyError::Overflow => AudioStorageError::Overflow,
        hex_project::MeterMapCopyError::Incomplete => AudioStorageError::UnknownStorage,
    }
}

impl SessionAssembly {
    pub(crate) fn visit_audio_storage<'a>(
        &'a self,
        l: &mut crate::AudioRootStorageLedger<'a>,
        external: Option<&'a PreparedSessionInventory>,
    ) -> Result<(), AudioStorageError> {
        use crate::audio_storage::{Location, Owner};
        self.capacity_at(false, external)?;
        let Self {
            scenes,
            tracks,
            cells,
            indices,
            ranges,
            audio,
            pairs,
            inventory,
            timing,
            meter_copy,
            meter,
            sine: _,
            sine_declaration: _,
            contexts: _,
            metadata_handles: _,
            phase: _,
            growth,
            unused_midi,
            unused_mutable,
            sampler_factories,
            sampler_midi: _,
            sampler_midi_scope: _,
            sampler_context_address: _,
            name_pending: _,
            scene_cursor: _,
            track_cursor: _,
            pending_source,
            pending_name,
            pending_pair: _,
            sine_disposal: _,
            context_disposal: _,
            #[cfg(test)]
                fail_after_move: _,
            #[cfg(test)]
                wrong_handle: _,
            #[cfg(test)]
                occupy_name: _,
            #[cfg(test)]
                panic_after_move: _,
            #[cfg(test)]
                disposal_probe: _,
        } = self;
        l.vec(scenes)?;
        l.vec(tracks)?;
        l.vec(cells)?;
        l.vec(indices)?;
        l.vec(ranges)?;
        l.vec(audio)?;
        l.vec(pairs)?;
        l.vec(unused_midi)?;
        l.vec(unused_mutable)?;
        l.vec(sampler_factories)?;
        self.visit_current_sampler_factories(l, external)?;
        self.visit_current_sampler_midi(l, external)?;
        for scene in scenes {
            l.string(&scene.name)?;
        }
        for track in tracks {
            l.string(&track.name)?;
        }
        let c = meter_copy.capacity();
        l.allocation(
            Owner::exclusive(meter_copy),
            Location("meter-copy-points", 0),
            c.layout.point_capacity(),
            c.layout.point_element_bytes(),
        )?;
        l.allocation(
            Owner::exclusive(meter_copy),
            Location("meter-copy-prefix", 0),
            c.layout.prefix_capacity(),
            c.layout.prefix_element_bytes(),
        )?;
        l.growth(c.previous_growth_backing_bytes)?;
        l.growth(*growth)?;
        if meter_copy.phase() == hex_project::MeterMapCopyPhase::Incomplete {
            l.unknown()?;
        }
        if let Some(meter) = meter {
            l.meter(meter)?;
        }
        if let Some(timing) = timing {
            timing.visit_audio_storage(l)?;
        }
        if let Some(name) = pending_name {
            l.string(name)?;
        }
        if pending_source.is_some() {
            l.unknown()?;
        }
        let actual = inventory.as_ref().or(external);
        let clips = if let Some(i) = actual {
            let PreparedSessionInventory {
                meter_map,
                timing,
                periodic_tempo: _,
                periodic_tempo_error: _,
                source_admission_max_micro_bpm: _,
                sine_table: _,
                scenes,
                cells,
                has_clip_follows: _,
                scene_cell_indices,
                scene_cell_ranges,
                tracks,
                midi_clips,
                routed_midi_clips,
                midi_source_roots,
                mutable_instruments,
                mutable_history_retarget_storage_bytes: _,
                instrument_automation_storage_bytes: _,
                instrument_automation_indices: _,
                armed_instrument_index: _,
                audio_clips,
                work: _,
                contains_streamed_sources: _,
                midi_note_bank_storage_bytes: _,
                midi_note_bank_reference_count: _,
                shared_contexts: _,
            } = i;
            l.meter(meter_map)?;
            timing.visit_audio_storage(l)?;
            l.vec(scenes)?;
            l.vec(cells)?;
            l.vec(scene_cell_indices)?;
            l.vec(scene_cell_ranges)?;
            l.vec(tracks)?;
            l.vec(midi_clips)?;
            l.vec(routed_midi_clips)?;
            l.vec(midi_source_roots)?;
            l.vec(mutable_instruments)?;
            l.vec(audio_clips)?;
            for scene in scenes {
                l.string(&scene.name)?;
            }
            for track in tracks {
                l.string(&track.name)?;
            }
            audio_clips
        } else {
            audio
        };
        if clips.len() > pairs.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        for (index, row) in pairs.iter().enumerate() {
            let AudioTarget {
                plan,
                clip,
                declaration,
                actual_handle,
                source_disposal: _,
                name_disposal: _,
            } = row;
            if clip.is_some() && clips.get(index).is_some() {
                return Err(AudioStorageError::SourceMismatch);
            }
            if let Some(clip) = clip.as_ref().or_else(|| clips.get(index)) {
                let PreparedSessionAudioClip {
                    placement,
                    active,
                    id,
                    track,
                    scene,
                    name,
                    asset,
                    source_start,
                    source_end,
                    loop_range,
                    gain,
                    source,
                } = clip;
                if placement.is_some()
                    || *active != plan.active
                    || *id != plan.clip
                    || *track != plan.track
                    || *scene != plan.scene
                    || *asset != plan.asset
                    || *source_start != plan.start
                    || *source_end != plan.end
                    || *loop_range != plan.loop_range
                    || *gain != plan.gain.linear()
                    || *actual_handle != Some(plan.handle)
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                l.string(name)?;
                match source {
                    PreparedAudioSource::Resident(audio) => {
                        l.resident(audio, Owner::exclusive(source), plan.handle)?
                    }
                    PreparedAudioSource::Streamed(owner) => l.shared(
                        owner,
                        declaration.as_ref().and_then(|d| d.parts(owner)),
                        Owner::exclusive(source),
                        plan.handle,
                        Some(owner.as_ref()),
                    )?,
                }
            }
        }
        Ok(())
    }
}
