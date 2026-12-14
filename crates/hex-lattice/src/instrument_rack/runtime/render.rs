//! `MutableInstrumentRuntime` implementation for [`super::InstrumentRackRuntime`].

use super::*;

impl MutableInstrumentRuntime for InstrumentRackRuntime {
    fn sample_playhead(&self) -> Option<SamplePlayhead> {
        self.branches
            .iter()
            .flatten()
            .filter_map(|branch| branch.runtime.sample_playhead())
            .min_by_key(|head| head.age)
    }

    fn sample_playheads(&self, out: &mut [SamplePlayhead]) -> (usize, u32) {
        let mut total_voices = 0_u32;
        let mut written = 0_usize;
        let mut branch_buf = [SamplePlayhead {
            frame: 0,
            age: 0,
            pad_note: None,
        }; crate::PLAYHEAD_SLOTS];
        let cap = out.len().min(branch_buf.len());
        for branch in self.branches.iter().flatten() {
            let (n, voices) = branch.runtime.sample_playheads(&mut branch_buf[..cap]);
            total_voices = total_voices.saturating_add(voices);
            for &head in &branch_buf[..n] {
                crate::insert_playhead_youngest(out, &mut written, head);
            }
        }
        (written, total_voices)
    }

    fn supports_active_occurrence_ids(&self) -> bool {
        self.supports_active_occurrence_ids
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.supports_occurrence_gain
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        if !self.supports_active_occurrence_ids {
            return Err(NativeInstrumentRuntimeError::UnsupportedActiveOccurrenceIds);
        }
        let mut buf_a = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut buf_b = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        let len_a = match &self.branches[0] {
            Some(branch) => branch.runtime.active_occurrence_ids(&mut buf_a)?,
            None => 0,
        };
        let len_b = match &self.branches[1] {
            Some(branch) => branch.runtime.active_occurrence_ids(&mut buf_b)?,
            None => 0,
        };
        let mut merged = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES * 2];
        let mut count = 0_usize;
        let mut ia = 0_usize;
        let mut ib = 0_usize;
        while ia < len_a || ib < len_b {
            let next = match (ia < len_a, ib < len_b) {
                (true, true) => {
                    if buf_a[ia] < buf_b[ib] {
                        let v = buf_a[ia];
                        ia += 1;
                        v
                    } else if buf_b[ib] < buf_a[ia] {
                        let v = buf_b[ib];
                        ib += 1;
                        v
                    } else {
                        let v = buf_a[ia];
                        ia += 1;
                        ib += 1;
                        v
                    }
                }
                (true, false) => {
                    let v = buf_a[ia];
                    ia += 1;
                    v
                }
                (false, true) => {
                    let v = buf_b[ib];
                    ib += 1;
                    v
                }
                (false, false) => break,
            };
            merged[count] = next;
            count += 1;
        }
        if count > output.len() {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        output[..count].copy_from_slice(&merged[..count]);
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn crate::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.max_events_per_block {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if events.is_empty() {
            for branch in self.branches.iter().flatten() {
                let branch_resources = BranchDeviceResources {
                    parent: resources,
                    mappings: &branch.asset_slot_map,
                };
                branch
                    .runtime
                    .preflight_events(&[], frame_count, &branch_resources)?;
            }
            return Ok(());
        }
        let run_preflight = |branch_events: &mut [NativeInstrumentEvent]|
         -> Result<(), NativeInstrumentRuntimeError> {
            for (index, slot) in self.branches.iter().enumerate() {
                if let Some(branch) = slot {
                    let mut sim_routed =
                        [RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                    let mut sim_len = branch.routed_len;
                    let mut sim_attenuated = branch.attenuated_count;
                    sim_routed[..sim_len].copy_from_slice(&branch.routed_occurrences[..sim_len]);
                    let len = self.filter_events_for_branch(
                        index,
                        &mut sim_routed,
                        &mut sim_len,
                        &mut sim_attenuated,
                        events,
                        branch_events,
                    )?;
                    let branch_resources = BranchDeviceResources {
                        parent: resources,
                        mappings: &branch.asset_slot_map,
                    };
                    branch.runtime.preflight_events(
                        &branch_events[..len],
                        frame_count,
                        &branch_resources,
                    )?;
                }
            }
            Ok(())
        };
        if events.len() <= 16 {
            let mut branch_events = [NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            }; 16];
            return run_preflight(&mut branch_events);
        }
        let mut branch_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK];
        run_preflight(&mut branch_events)
    }

    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        resources: &dyn crate::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        for branch in self.branches.iter().flatten() {
            let branch_resources = BranchDeviceResources {
                parent: resources,
                mappings: &branch.asset_slot_map,
            };
            branch
                .runtime
                .preflight_clock(clock, frames, &branch_resources)?;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if gains.is_empty() {
            return Ok(());
        }
        if !self.supports_occurrence_gain {
            return Err(NativeInstrumentRuntimeError::UnsupportedOccurrenceGain);
        }
        if gains.len() > INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        let mut branch_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK];
        let mut branch_gains = [gains[0]; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        for (index, slot) in self.branches.iter().enumerate() {
            if let Some(branch) = slot {
                let mut sim_routed =
                    [RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                let mut sim_len = branch.routed_len;
                let mut sim_attenuated = branch.attenuated_count;
                sim_routed[..sim_len].copy_from_slice(&branch.routed_occurrences[..sim_len]);
                let ev_len = self.filter_events_for_branch(
                    index,
                    &mut sim_routed,
                    &mut sim_len,
                    &mut sim_attenuated,
                    events,
                    &mut branch_events,
                )?;
                let g_len = Self::build_branch_gains(
                    &sim_routed,
                    sim_len,
                    sim_attenuated,
                    gains,
                    1,
                    &mut branch_gains,
                );
                if g_len > 0 {
                    branch.runtime.preflight_occurrence_gains(
                        &branch_events[..ev_len],
                        &branch_gains[..g_len],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn crate::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn crate::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, clock, &[], resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn crate::DeviceResources,
    ) {
        let total_frames = frames.len();
        if total_frames == 0 {
            return;
        }
        let mut chunk_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES]);

        let mut event_cursor = 0_usize;
        let mut chunk_start = 0_usize;
        while chunk_start < total_frames {
            let chunk_len = (total_frames - chunk_start).min(INSTRUMENT_RACK_CHUNK_FRAMES);
            let chunk_end = chunk_start + chunk_len;

            let active_gains: &[NativeInstrumentOccurrenceGain] =
                if let Some(storage) = chunk_gains_storage.as_mut() {
                    let gain_len = gains.len().min(storage.len());
                    for (dst, &src) in storage[..gain_len].iter_mut().zip(&gains[..gain_len]) {
                        *dst = src.advance_frames(chunk_start as u64).unwrap_or(src);
                    }
                    &storage[..gain_len]
                } else {
                    &[]
                };

            let offset_clock = clock.map(|base| OffsetClock {
                clock: base,
                offset: chunk_start,
            });
            let chunk_clock_ref: Option<&dyn NativeInstrumentClock> = offset_clock
                .as_ref()
                .map(|c| c as &dyn NativeInstrumentClock);
            let out_slice = &mut frames[chunk_start..chunk_end];

            let ctx = ChunkRenderContext {
                clock: chunk_clock_ref,
                active_gains,
                resources,
            };
            if event_cursor < events.len() && events[event_cursor].frame_offset() < chunk_end {
                self.process_chunk_with_events(
                    events,
                    &mut event_cursor,
                    chunk_start,
                    out_slice,
                    ctx,
                );
            } else {
                let supports_occurrence_gain = self.supports_occurrence_gain;
                for index in 0..INSTRUMENT_RACK_BRANCH_COUNT {
                    let Some(branch) = self.branches[index].as_mut() else {
                        continue;
                    };
                    Self::run_branch(
                        branch,
                        &[],
                        supports_occurrence_gain,
                        ctx,
                        BranchScratch {
                            buffer: &mut self.branch_scratch,
                            dirty_len: &mut self.scratch_dirty_len,
                        },
                        out_slice,
                    );
                }
            }

            chunk_start = chunk_end;
        }
    }

    fn reset(&mut self) {
        for branch in self.branches.iter_mut().flatten() {
            branch.runtime.reset();
            branch.routed_len = 0;
            branch.attenuated_count = 0;
            if let Some(delay) = &mut branch.delay {
                delay.reset();
            }
        }
        if self.scratch_dirty_len > 0 {
            self.branch_scratch[..self.scratch_dirty_len].fill([0.0; 2]);
            self.scratch_dirty_len = 0;
        }
    }

    fn is_quiescent(&self) -> bool {
        self.branches.iter().flatten().all(|branch| {
            branch.runtime.is_quiescent()
                && branch
                    .delay
                    .as_ref()
                    .is_none_or(RackCompensationDelay::is_quiet)
        })
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.overlap_policy != other.overlap_policy
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
        {
            return false;
        }
        self.branches
            .iter()
            .zip(&other.branches)
            .all(|(dst, src)| match (dst, src) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.branch_id == b.branch_id
                        && a.device_id == b.device_id
                        && a.gain.to_bits() == b.gain.to_bits()
                        && a.zone == b.zone
                        && a.compensation_delay_frames == b.compensation_delay_frames
                        && a.asset_slot_map == b.asset_slot_map
                        && a.runtime.can_copy_history_from(b.runtime.as_ref())
                }
                _ => false,
            })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        if !self.can_copy_history_from(previous) {
            return;
        }
        for (dst, src) in self.branches.iter_mut().zip(&other.branches) {
            if let (Some(a), Some(b)) = (dst.as_mut(), src.as_ref()) {
                if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                    a.runtime.copy_history_from(b.runtime.as_ref());
                } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                    let inner_proof = InstrumentRackZoneRetargetProof {
                        rack_id: inner_dst.rack_id,
                        sample_rate: inner_dst.sample_rate,
                    };
                    a.runtime
                        .retarget_history_from(b.runtime.as_ref(), &inner_proof);
                }
                a.routed_occurrences[..b.routed_len]
                    .copy_from_slice(&b.routed_occurrences[..b.routed_len]);
                a.routed_len = b.routed_len;
                a.attenuated_count = b.attenuated_count;
                if let (Some(dst_delay), Some(src_delay)) = (&mut a.delay, &b.delay) {
                    dst_delay.copy_from(src_delay);
                }
            }
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let Some(zone_proof) = proof
            .as_any()
            .downcast_ref::<InstrumentRackZoneRetargetProof>()
        else {
            return false;
        };
        if zone_proof.rack_id != self.rack_id || zone_proof.sample_rate != self.sample_rate {
            return false;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
        {
            return false;
        }
        self.branches
            .iter()
            .zip(&other.branches)
            .all(|(dst, src)| match (dst, src) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    let child_compatible = if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                        true
                    } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                        let inner_proof = InstrumentRackZoneRetargetProof {
                            rack_id: inner_dst.rack_id,
                            sample_rate: inner_dst.sample_rate,
                        };
                        a.runtime
                            .can_retarget_history_from(b.runtime.as_ref(), &inner_proof)
                    } else {
                        false
                    };
                    a.branch_id == b.branch_id
                        && a.device_id == b.device_id
                        && a.gain.to_bits() == b.gain.to_bits()
                        && a.compensation_delay_frames == b.compensation_delay_frames
                        && a.asset_slot_map == b.asset_slot_map
                        && child_compatible
                }
                _ => false,
            })
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if !self.can_retarget_history_from(previous, proof) {
            return;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        for (dst, src) in self.branches.iter_mut().zip(&other.branches) {
            if let (Some(a), Some(b)) = (dst.as_mut(), src.as_ref()) {
                if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                    a.runtime.copy_history_from(b.runtime.as_ref());
                } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                    let inner_proof = InstrumentRackZoneRetargetProof {
                        rack_id: inner_dst.rack_id,
                        sample_rate: inner_dst.sample_rate,
                    };
                    a.runtime
                        .retarget_history_from(b.runtime.as_ref(), &inner_proof);
                }
                a.routed_occurrences[..b.routed_len]
                    .copy_from_slice(&b.routed_occurrences[..b.routed_len]);
                a.routed_len = b.routed_len;
                a.attenuated_count = b.attenuated_count;
                if let (Some(dst_delay), Some(src_delay)) = (&mut a.delay, &b.delay) {
                    dst_delay.copy_from(src_delay);
                }
            }
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>();
        for branch in self.branches.iter().flatten() {
            total = total.saturating_add(branch.runtime.fixed_storage_bytes());
            total = total.saturating_add(
                branch
                    .asset_slot_map
                    .capacity()
                    .saturating_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>()),
            );
            if let Some(delay) = &branch.delay {
                total = total.saturating_add(delay.storage_bytes());
            }
        }
        total
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
