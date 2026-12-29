//! Disposal, validation, root-move/restore, metadata, and storage accounting for `TrackAssembly`.

use super::*;

impl TrackAssembly {
    pub(in super::super) fn has_next(&self) -> bool {
        !matches!(self.phase, Phase::Vacant | Phase::Complete)
    }
    pub(in super::super) fn dispose_next(
        &mut self,
        pairs: &mut [Pair],
    ) -> Result<(), AudioStorageError> {
        self.phase = Phase::Cleaning;
        if self.cursor == self.active {
            self.phase = Phase::Complete;
            return Ok(());
        }
        let r = &mut self.rows[self.cursor];
        if let Some(t) = r.track.as_mut()
            && r.sampler.present()
        {
            r.sampler.restore(t)?;
        }
        if let Some(t) = &r.track {
            if r.installed_ordinal != Some(r.ordinal)
                || r.clips.capacity() != 0
                || r.clip_index.capacity() != 0
                || r.sends.capacity() != 0
                || r.prepared_gain.is_some()
                || r.bare_meter.is_some()
                || r.bare_chain.is_some()
                || t.instrument.is_some()
                || t.instrument_state.is_some()
                || t.instrument_id.is_some()
                || t.mutable_instrument
                || t.mutable_looping_source
                || t.ordered_prefix.is_some()
                || t.ordered_suffix.is_some()
                || t.instrument_position != 0
                || t.instrument_bypassed
                || t.instrument_bypass_lane.is_some()
                || t.instrument_output_gain != 1.0
                || t.track_id != r.id
                || t.clips.len() != r.pairs.len()
            {
                return Err(AudioStorageError::UnknownStorage);
            }
            for plan in &r.pairs {
                let p = pairs
                    .get(plan.source)
                    .ok_or(AudioStorageError::SourceMismatch)?;
                let b = plan
                    .owner
                    .as_ref()
                    .ok_or(AudioStorageError::SourceMismatch)?;
                if !p.transferred
                    || p.binding != plan.origin
                    || p.clip.is_some()
                    || p.metadata.is_some()
                    || p.stream.is_some()
                    || p.installed_handle.is_some()
                    || p.installed_slot.is_some()
                    || p.declaration.is_some()
                    || b.binding != plan.origin
                    || b.handle != Some(plan.origin.handle)
                    || b.slot != Some(plan.origin.slot)
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
            }
            if let Some(Track {
                track_id: _,
                source_id: _,
                source_receiver_index: _,
                source_audio_receiver: _,
                source_input_enabled: _,
                audio_content_enabled: _,
                solo_muted_key_source: _,
                input_monitoring: _,
                clips,
                clip_index,
                has_streamed_clips: _,
                mix: _,
                source_mix: _,
                static_gain: _,
                static_balance: _,
                gain_envelope,
                balance_envelope: _,
                mute_envelope: _,
                send_envelopes: _,
                instrument: _,
                foreign_instrument: _,
                instrument_position: _,
                ordered_prefix: _,
                ordered_suffix: _,
                device_chain,
                sends,
                instrument_id: _,
                instrument_state: _,
                tuning_identity: _,
                instrument_bypassed: _,
                instrument_bypass_lane: _,
                instrument_input_gain: _,
                instrument_output_gain: _,
                instrument_latency: _,
                instrument_runtime_latency: _,
                midi_source_index: _,
                midi_destination_kind: _,
                instrument_meter,
                mutable_instrument: _,
                mutable_looping_source: _,
            }) = r.track.take()
            {
                r.clips = clips;
                r.clip_index = clip_index;
                r.prepared_gain = gain_envelope;
                r.bare_chain = Some(device_chain);
                r.sends = sends;
                r.bare_meter = Some(instrument_meter);
            }
            // Return exact pair+clip together, no storage free/owner destruction.
            for plan in r.pairs.iter_mut().rev() {
                let p = &mut pairs[plan.source];
                p.clip = r.clips.pop();
                if let Some(b) = plan.owner.take() {
                    p.declaration = b.declaration;
                    p.installed_handle = b.handle;
                    p.installed_slot = b.slot;
                }
                p.transferred = false;
            }
            return Ok(());
        }
        if r.meter_disposal == Disposal::Unstarted {
            r.meter_disposal = Disposal::Pending;
            drop(r.meter.take());
            drop(r.bare_meter.take());
            #[cfg(test)]
            drop(self.probe.take());
            r.meter_disposal = Disposal::Complete;
            return Ok(());
        }
        if r.meter_disposal != Disposal::Complete {
            return Err(AudioStorageError::UnknownStorage);
        }
        if r.chain_disposal == Disposal::Unstarted {
            r.chain_disposal = Disposal::Pending;
            drop(r.chain.take());
            drop(r.bare_chain.take());
            #[cfg(test)]
            drop(self.chain_probe.take());
            r.effects.clear();
            r.chain_disposal = Disposal::Complete;
            return Ok(());
        }
        if r.chain_disposal != Disposal::Complete {
            return Err(AudioStorageError::UnknownStorage);
        }
        r.gain.restore(&mut r.prepared_gain).map_err(gain_error)?;
        r.gain.clear_on_control();
        r.sampler.dispose();
        r.sends.clear();
        r.clip_index.clear();
        r.pairs.clear();
        r.id = None;
        r.mix = None;
        r.source_mix = None;
        r.handles = [0; 2];
        r.installed_ordinal = None;
        r.meter_declaration = None;
        r.chain_declaration = None;
        self.cursor += 1;
        Ok(())
    }
    pub(in super::super) fn clear_disposed(&mut self) -> Result<(), AudioStorageError> {
        if self.phase == Phase::Vacant {
            return Ok(());
        }
        if self.phase != Phase::Complete
            || self.rows.iter().any(|r| {
                r.track.is_some()
                    || r.id.is_some()
                    || !r.clips.is_empty()
                    || !r.clip_index.is_empty()
                    || !r.pairs.is_empty()
                    || r.meter.is_some()
                    || r.chain.is_some()
                    || r.bare_meter.is_some()
                    || r.bare_chain.is_some()
                    || r.prepared_gain.is_some()
                    || r.sampler.present()
            })
        {
            return Err(AudioStorageError::Capacity);
        }
        self.destinations.clear();
        self.cursor = 0;
        self.active = 0;
        self.phase = Phase::Vacant;
        Ok(())
    }
    pub(in super::super) fn validate_root_sources(
        &self,
        root: &[Track],
        slots: &[SourceSlot],
        bank: &OwnedAudioInputs,
    ) -> Result<(), AudioStorageError> {
        for row in &self.rows[..self.active] {
            let Some(track) = row.actual(root)? else {
                continue;
            };
            if row.pairs.len() != track.clips.len() {
                return Err(AudioStorageError::SourceMismatch);
            }
            for (pair, clip) in row.pairs.iter().zip(&track.clips) {
                let binding = pair
                    .owner
                    .as_ref()
                    .ok_or(AudioStorageError::SourceMismatch)?;
                if binding.binding != pair.origin
                    || binding.handle != Some(pair.origin.handle)
                    || binding.slot != Some(pair.origin.slot)
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                let slot = slots
                    .get(pair.origin.slot)
                    .ok_or(AudioStorageError::SourceMismatch)?;
                if slot.track != pair.origin.track
                    || slot.clip != pair.origin.clip
                    || slot.source != pair.origin.source
                    || slot.handle != pair.origin.handle
                    || slot.disposal != Disposal::Transferred
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                let source = slot.source_owner(bank)?;
                let matches = match (&source.kind, &clip.audio, clip.metadata.as_deref()) {
                    (SourceKind::Resident(original), Some(actual), _) => {
                        original.shares_pcm_with(actual) && binding.declaration.is_none()
                    }
                    (SourceKind::Streamed(original), None, Some(metadata)) => {
                        metadata.streamed.as_ref().is_some_and(|actual| {
                            Arc::ptr_eq(original.arc(), actual)
                                && binding.declaration.as_ref().and_then(|d| d.parts(actual))
                                    == original.parts()
                        })
                    }
                    _ => false,
                };
                let packed = clip
                    .metadata
                    .as_deref()
                    .and_then(|m| m.sparse.as_ref())
                    .map(|map| map.packed_len());
                if !matches || packed != slot.sparse_frames {
                    return Err(AudioStorageError::SourceMismatch);
                }
            }
        }
        Ok(())
    }
    pub(in super::super) fn root_count(&self) -> usize {
        self.active
    }
    pub(in super::super) fn preflight_root_move(&self) -> Result<(), AudioStorageError> {
        if self.phase != Phase::Installed
            || self.rows[..self.active].iter().enumerate().any(|(i, r)| {
                r.root_index.is_some()
                    || r.installed_ordinal != Some(i)
                    || r.track.as_ref().is_none_or(|t| t.track_id != r.id)
            })
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        Ok(())
    }
    pub(in super::super) fn move_root_row(&mut self, index: usize, target: &mut Vec<Track>) {
        if let Some(track) = self.rows[index].track.take() {
            target.push(track);
            self.rows[index].root_index = Some(index);
        }
    }
    pub(in super::super) fn preflight_root_restore(
        &self,
        root: &[Track],
    ) -> Result<(), AudioStorageError> {
        for (index, track) in root.iter().enumerate() {
            let row = self
                .rows
                .get(index)
                .ok_or(AudioStorageError::SourceMismatch)?;
            if row.root_index != Some(index) || row.track.is_some() || track.track_id != row.id {
                return Err(AudioStorageError::SourceMismatch);
            }
        }
        if self.rows.iter().filter(|r| r.root_index.is_some()).count() != root.len() {
            return Err(AudioStorageError::SourceMismatch);
        }
        Ok(())
    }
    pub(in super::super) fn restore_root_rows(&mut self, root: &mut Vec<Track>) {
        while let Some(track) = root.pop() {
            let row = &mut self.rows[root.len()];
            row.track = Some(track);
            row.root_index = None;
        }
    }
    pub(in super::super) fn metadata<'a>(
        &'a self,
        index: usize,
        root: &'a [Track],
    ) -> Option<ArrangementTrackMetadata<'a>> {
        if self.phase != Phase::Installed {
            return None;
        }
        {
            let r = self.rows.get(index)?;
            if r.installed_ordinal != Some(index) {
                return None;
            }
            Some(ArrangementTrackMetadata {
                track: r.actual(root).ok()??,
            })
        }
    }
}
/// Restricted metadata; never a legacy Track or owning/cloneable child.
/// ```compile_fail
/// fn escape(v: hex_engine::ArrangementTrackMetadata<'_>) { let _ = v.device_meter(); }
/// ```
/// ```compile_fail
/// fn escape(v: hex_engine::ArrangementTrackMetadata<'_>) { let _ = v.clips(); }
/// ```
/// ```compile_fail
/// fn escape(v: hex_engine::ArrangementTrackMetadata<'_>) -> hex_engine::Track { v.clone() }
/// ```
pub struct ArrangementTrackMetadata<'a> {
    track: &'a Track,
}
impl ArrangementTrackMetadata<'_> {
    pub fn id(&self) -> Option<hex_project::TrackId> {
        self.track.track_id
    }
    pub fn mix(&self) -> PreparedTrackMix {
        self.track.mix
    }
    pub fn knots(&self) -> &[crate::GainEnvelopeKnot] {
        self.track.gain_envelope_knots()
    }
    pub fn gain_at(&self, frame: u64) -> Option<f32> {
        self.track.prepared_gain_at(frame)
    }
    pub fn sends(&self) -> impl Iterator<Item = (usize, f32)> + '_ {
        self.track.sends.iter().map(|s| (s.return_index, s.gain))
    }
}

impl TrackAssembly {
    pub(in super::super) fn visit_audio_storage<'a>(
        &'a self,
        l: &mut crate::AudioRootStorageLedger<'a>,
        root: &'a [Track],
    ) -> Result<(), AudioStorageError> {
        use crate::audio_storage::Owner;
        self.capacity_at(false, root)?;
        let Self {
            rows,
            destinations,
            active: _,
            phase: _,
            growth,
            cursor: _,
            #[cfg(test)]
                fail_after: _,
            #[cfg(test)]
                mismatch: _,
            #[cfg(test)]
                panic_after: _,
            #[cfg(test)]
                probe: _,
            #[cfg(test)]
                chain_probe: _,
        } = self;
        l.vec(rows)?;
        l.vec(destinations)?;
        l.growth(*growth)?;
        for r in rows {
            let Row {
                source_id: _,
                source_receiver_index: _,
                source_audio_receiver: _,
                source_input_enabled: _,
                audio_content_enabled: _,
                solo_muted_key_source: _,
                ordinal: _,
                installed_ordinal: _,
                id: _,
                mix: _,
                source_mix: _,
                clips,
                clip_index,
                pairs,
                sends,
                gain,
                prepared_gain,
                meter,
                chain,
                effects,
                sampler,
                bare_meter,
                bare_chain,
                meter_declaration,
                chain_declaration,
                handles,
                track: _,
                root_index: _,
                meter_disposal: _,
                chain_disposal: _,
            } = r;
            effects.visit_metadata(l)?;
            l.vec(clips)?;
            l.vec(clip_index)?;
            l.vec(pairs)?;
            l.vec(sends)?;
            gain.visit_audio_storage(l)?;
            if let Some(gain) = prepared_gain {
                gain.visit_audio_storage(l)?;
            }
            let actual = r.actual(root)?;
            sampler.visit(l, actual)?;
            let actual_clips = if let Some(t) = actual {
                let Track {
                    track_id: _,
                    source_id: _,
                    source_receiver_index: _,
                    source_audio_receiver: _,
                    source_input_enabled: _,
                    audio_content_enabled: _,
                    solo_muted_key_source: _,
                    input_monitoring: _,
                    clips,
                    clip_index,
                    has_streamed_clips: _,
                    mix: _,
                    source_mix: _,
                    static_gain: _,
                    static_balance: _,
                    gain_envelope,
                    balance_envelope,
                    mute_envelope,
                    send_envelopes,
                    instrument,
                    foreign_instrument,
                    instrument_position: _,
                    ordered_prefix: _,
                    ordered_suffix: _,
                    device_chain,
                    sends,
                    instrument_id: _,
                    instrument_state,
                    tuning_identity: _,
                    instrument_bypassed: _,
                    instrument_bypass_lane,
                    instrument_input_gain: _,
                    instrument_output_gain: _,
                    instrument_latency: _,
                    instrument_runtime_latency: _,
                    instrument_meter,
                    mutable_instrument,
                    mutable_looping_source,
                    midi_source_index,
                    midi_destination_kind: _,
                } = t;
                if (!sampler.present() && (instrument.is_some() || *mutable_instrument))
                    || instrument_state.is_some()
                    || foreign_instrument.is_some()
                    || instrument_bypass_lane.is_some()
                    || (!sampler.present() && *mutable_looping_source)
                    || midi_source_index.is_some()
                    || balance_envelope.is_some()
                    || mute_envelope.is_some()
                    || !send_envelopes.is_empty()
                {
                    return Err(AudioStorageError::UnknownStorage);
                }
                l.vec(clips)?;
                l.vec(clip_index)?;
                l.vec(sends)?;
                if let Some(gain) = gain_envelope {
                    gain.visit_audio_storage(l)?;
                }
                l.shared(
                    instrument_meter,
                    meter_declaration
                        .as_ref()
                        .and_then(|d| d.parts(instrument_meter)),
                    Owner::exclusive(instrument_meter),
                    handles[0],
                    None,
                )?;
                l.shared(
                    device_chain,
                    chain_declaration
                        .as_ref()
                        .and_then(|d| d.parts(device_chain)),
                    Owner::exclusive(device_chain),
                    handles[1],
                    None,
                )?;
                effects.visit(device_chain, l)?;
                clips
            } else {
                if let Some(owner) = meter {
                    l.shared(
                        owner.arc(),
                        owner.parts(),
                        Owner::exclusive(owner),
                        handles[0],
                        None,
                    )?;
                }
                if let Some(owner) = chain {
                    effects.visit(owner.arc(), l)?;
                    l.shared(
                        owner.arc(),
                        owner.parts(),
                        Owner::exclusive(owner),
                        handles[1],
                        None,
                    )?;
                }
                if let Some(owner) = bare_meter {
                    l.shared(
                        owner,
                        meter_declaration.as_ref().and_then(|d| d.parts(owner)),
                        Owner::exclusive(owner),
                        handles[0],
                        None,
                    )?;
                }
                if let Some(owner) = bare_chain {
                    effects.visit(owner, l)?;
                    l.shared(
                        owner,
                        chain_declaration.as_ref().and_then(|d| d.parts(owner)),
                        Owner::exclusive(owner),
                        handles[1],
                        None,
                    )?;
                }
                clips
            };
            if actual_clips.len() > pairs.len() {
                return Err(AudioStorageError::SourceMismatch);
            }
            for (clip, plan) in actual_clips.iter().zip(pairs) {
                let owner = plan
                    .owner
                    .as_ref()
                    .ok_or(AudioStorageError::SourceMismatch)?;
                if owner.binding != plan.origin
                    || owner.handle != Some(plan.origin.handle)
                    || owner.slot != Some(plan.origin.slot)
                {
                    return Err(AudioStorageError::SourceMismatch);
                }
                l.clip(
                    clip,
                    owner.declaration.as_ref(),
                    owner.handle.ok_or(AudioStorageError::SourceMismatch)?,
                )?;
            }
        }
        Ok(())
    }
}
