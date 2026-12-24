//! `MutableInstrumentRuntime` implementation for [`super::DrumRackRuntime`].

use super::*;

impl DrumRackRuntime {
    fn process_block_inner(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: Option<&dyn crate::NativeParameterAutomation>,
        resources: &dyn DeviceResources,
    ) {
        let total_frames = frames.len();
        if total_frames == 0 {
            return;
        }
        let has_gain_lane =
            values.is_some_and(|v| v.parameter_ids().contains(&PARAM_DRUM_RACK_GAIN));
        if let Some(v) = values.filter(|_| has_gain_lane) {
            self.last_gain = match v.value_at(PARAM_DRUM_RACK_GAIN, total_frames - 1) {
                Some(ParameterValue::Float(g)) if g.is_finite() => g,
                _ => self.gain,
            };
        } else {
            self.last_gain = self.gain;
        }
        if self.pads.is_empty() {
            return;
        }
        let fixed =
            has_gain_lane && values.is_some_and(|v| v.has_constant_values::<1>(total_frames));
        let base_rack_gain = if fixed { self.last_gain } else { self.gain };
        let gain_values = values.filter(|_| has_gain_lane && !fixed);
        let mut chunk_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; DRUM_RACK_MAX_ACTIVE_OCCURRENCES]);
        let mut pad_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; DRUM_RACK_MAX_ACTIVE_OCCURRENCES]);

        let mut event_cursor = 0_usize;
        let mut chunk_start = 0_usize;
        while chunk_start < total_frames {
            let chunk_len = (total_frames - chunk_start).min(DRUM_RACK_CHUNK_FRAMES);
            let chunk_end = chunk_start + chunk_len;

            let mut chunk_event_len = 0_usize;
            if event_cursor < events.len() {
                while event_cursor < events.len() && events[event_cursor].frame_offset() < chunk_end
                {
                    if chunk_event_len < self.chunk_events.len() {
                        let local_offset = events[event_cursor]
                            .frame_offset()
                            .saturating_sub(chunk_start);
                        self.chunk_events[chunk_event_len] =
                            shift_event_offset(events[event_cursor], local_offset);
                        chunk_event_len += 1;
                    }
                    event_cursor += 1;
                }
                for idx in 0..chunk_event_len {
                    let ev = self.chunk_events[idx];
                    self.route_single_event(ev);
                }
            }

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

            for pad_idx in 0..self.pads.len() {
                let pad_event_len = self.pads[pad_idx].event_len;
                let zero_event_quiescent =
                    pad_event_len == 0 && self.pads[pad_idx].runtime.is_quiescent();
                let delay_quiet = self.pads[pad_idx]
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);

                if zero_event_quiescent && delay_quiet && self.pads[pad_idx].effects.is_empty() {
                    if self.scratch_dirty_len > 0 {
                        self.pad_scratch[..self.scratch_dirty_len].fill([0.0; 2]);
                        self.scratch_dirty_len = 0;
                    }
                    let scratch = &mut self.pad_scratch[..chunk_len];
                    let pad = &mut self.pads[pad_idx];
                    let pad_resources = PadDeviceResources {
                        parent: resources,
                        mappings: &pad.asset_slot_map,
                    };
                    pad.runtime.process_block_with_clock_and_occurrence_gains(
                        &[],
                        scratch,
                        chunk_clock_ref,
                        &[],
                        &pad_resources,
                    );
                    self.scratch_dirty_len = chunk_len;
                    if !pad.runtime.is_quiescent() {
                        if let Some(delay) = &mut pad.delay {
                            delay.process(scratch);
                        }
                        Self::mix_pad_scratch(
                            out_slice,
                            scratch,
                            pad.gain,
                            base_rack_gain,
                            chunk_start,
                            gain_values,
                        );
                    }
                    continue;
                }

                let g_slice: &[NativeInstrumentOccurrenceGain] =
                    if self.supports_occurrence_gain && !active_gains.is_empty() {
                        if let Some(buf) = pad_gains_storage.as_mut() {
                            let g_len = Self::filter_gains_for_pad(
                                &self.routed,
                                self.routed_len,
                                pad_idx,
                                active_gains,
                                buf,
                            );
                            &buf[..g_len]
                        } else {
                            &[]
                        }
                    } else {
                        &[]
                    };
                let clear_len = self.scratch_dirty_len.min(chunk_len);
                if clear_len > 0 {
                    self.pad_scratch[..clear_len].fill([0.0; 2]);
                }
                self.scratch_dirty_len = self.scratch_dirty_len.max(chunk_len);
                let scratch = &mut self.pad_scratch[..chunk_len];
                let pad = &mut self.pads[pad_idx];
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime.process_block_with_clock_and_occurrence_gains(
                    &pad.event_scratch[..pad_event_len],
                    scratch,
                    chunk_clock_ref,
                    g_slice,
                    &pad_resources,
                );
                pad.event_len = 0;
                self.signals
                    .process(pad.receive_note, &mut pad.effects, scratch, chunk_clock_ref);
                if let Some(delay) = &mut pad.delay {
                    delay.process(scratch);
                }
                Self::mix_pad_scratch(
                    out_slice,
                    scratch,
                    pad.gain,
                    base_rack_gain,
                    chunk_start,
                    gain_values,
                );
            }

            self.prune_finished_routed();
            chunk_start = chunk_end;
        }
    }

    #[inline]
    fn mix_pad_scratch(
        out_slice: &mut [StereoFrame],
        scratch: &[StereoFrame],
        pad_gain: f32,
        base_rack_gain: f32,
        chunk_start: usize,
        gain_values: Option<&dyn crate::NativeParameterAutomation>,
    ) {
        if let Some(values) = gain_values {
            for (i, (dst, &src)) in out_slice.iter_mut().zip(scratch.iter()).enumerate() {
                let rack_gain = match values.value_at(PARAM_DRUM_RACK_GAIN, chunk_start + i) {
                    Some(ParameterValue::Float(g)) if g.is_finite() => g,
                    _ => base_rack_gain,
                };
                let combined_gain = pad_gain * rack_gain;
                if combined_gain != 0.0 {
                    dst[0] += src[0] * combined_gain;
                    dst[1] += src[1] * combined_gain;
                }
            }
        } else {
            let combined_gain = pad_gain * base_rack_gain;
            if combined_gain != 0.0 {
                for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                    dst[0] += src[0] * combined_gain;
                    dst[1] += src[1] * combined_gain;
                }
            }
        }
    }
}

impl MutableInstrumentRuntime for DrumRackRuntime {
    fn parameter_automation(&mut self) -> Option<&mut dyn crate::InstrumentParameterRuntime> {
        Some(self)
    }

    fn parameter_automation_readonly(&self) -> Option<&dyn crate::InstrumentParameterRuntime> {
        Some(self)
    }

    fn pad_signals(&mut self) -> Option<&mut PadSignals> {
        Some(&mut self.signals)
    }

    fn sample_playhead(&self) -> Option<crate::SamplePlayhead> {
        self.pads
            .iter()
            .filter_map(|pad| {
                let mut head = pad.runtime.sample_playhead()?;
                head.pad_note = Some(pad.receive_note);
                Some(head)
            })
            .min_by_key(|head| head.age)
    }

    fn sample_playheads(&self, out: &mut [crate::SamplePlayhead]) -> (usize, u32) {
        let mut total_voices = 0_u32;
        let mut written = 0_usize;
        let mut pad_buf = [crate::SamplePlayhead {
            frame: 0,
            age: 0,
            pad_note: None,
        }; 1];
        for pad in &self.pads {
            let (n, voices) = pad.runtime.sample_playheads(&mut pad_buf);
            total_voices = total_voices.saturating_add(voices);
            if n == 0 || out.is_empty() {
                continue;
            }
            let mut head = pad_buf[0];
            head.pad_note = Some(pad.receive_note);
            crate::insert_playhead_youngest(out, &mut written, head);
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
        let mut merged = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut count = 0_usize;
        let mut pad_buf = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        for pad in &self.pads {
            let n = pad.runtime.active_occurrence_ids(&mut pad_buf)?;
            for &id in &pad_buf[..n] {
                if !merged[..count].contains(&id) {
                    if count >= merged.len() {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }
                    merged[count] = id;
                    count += 1;
                }
            }
        }
        merged[..count].sort_unstable();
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
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        self.validate_effects()?;
        if events.len() > self.max_events_per_block {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if events.is_empty() {
            for pad in &self.pads {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            }
            return Ok(());
        }
        let (touched_mask, _, _) = self.simulate_touched_pads(events)?;
        if touched_mask == 0 {
            for pad in &self.pads {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            }
            return Ok(());
        }
        let run_preflight =
            |pad_events: &mut [NativeInstrumentEvent]| -> Result<(), NativeInstrumentRuntimeError> {
                for (pad_idx, pad) in self.pads.iter().enumerate() {
                    let pad_resources = PadDeviceResources {
                        parent: resources,
                        mappings: &pad.asset_slot_map,
                    };
                    if (touched_mask & (1_u128 << pad_idx)) == 0 {
                        pad.runtime
                            .preflight_events(&[], frame_count, &pad_resources)?;
                    } else {
                        let (len, _, _) =
                            self.simulate_events_for_pad(pad_idx, events, pad_events)?;
                        pad.runtime.preflight_events(
                            &pad_events[..len],
                            frame_count,
                            &pad_resources,
                        )?;
                    }
                }
                Ok(())
            };
        if events
            .len()
            .saturating_mul(2)
            .saturating_add(self.routed_len)
            <= 16
        {
            let mut pad_events = [NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            }; 16];
            return run_preflight(&mut pad_events);
        }
        let mut pad_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DRUM_RACK_MAX_EVENTS_PER_BLOCK];
        run_preflight(&mut pad_events)
    }

    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        for pad in &self.pads {
            let pad_resources = PadDeviceResources {
                parent: resources,
                mappings: &pad.asset_slot_map,
            };
            pad.runtime.preflight_clock(clock, frames, &pad_resources)?;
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
        if gains.len() > DRUM_RACK_MAX_ACTIVE_OCCURRENCES {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        let (touched_mask, sim_routed, sim_len) = self.simulate_touched_pads(events)?;
        let mut pad_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DRUM_RACK_MAX_EVENTS_PER_BLOCK];
        let mut pad_gains = [gains[0]; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        for (pad_idx, pad) in self.pads.iter().enumerate() {
            let g_len =
                Self::filter_gains_for_pad(&sim_routed, sim_len, pad_idx, gains, &mut pad_gains);
            if g_len > 0 {
                let ev_len = if (touched_mask & (1_u128 << pad_idx)) == 0 {
                    0
                } else {
                    self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?
                        .0
                };
                pad.runtime
                    .preflight_occurrence_gains(&pad_events[..ev_len], &pad_gains[..g_len])?;
            }
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, clock, &[], resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        self.process_block_inner(events, frames, clock, gains, None, resources);
    }

    fn reset(&mut self) {
        self.last_gain = self.gain;
        for pad in &mut self.pads {
            pad.runtime.reset();
            for fx in &mut pad.effects {
                fx.reset();
            }
            pad.event_len = 0;
            if let Some(delay) = &mut pad.delay {
                delay.reset();
            }
        }
        self.routed_len = 0;
        if self.scratch_dirty_len > 0 {
            self.pad_scratch[..self.scratch_dirty_len].fill([0.0; 2]);
            self.scratch_dirty_len = 0;
        }
    }

    fn is_quiescent(&self) -> bool {
        self.pads.iter().all(|pad| {
            pad.runtime.is_quiescent()
                && pad.effects.iter().all(|fx| fx.quiet())
                && pad
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet)
        })
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.gain.to_bits() != other.gain.to_bits()
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
            || self.pads.len() != other.pads.len()
        {
            return false;
        }
        self.pads.iter().zip(&other.pads).all(|(a, b)| {
            a.pad_id == b.pad_id
                && a.device_id == b.device_id
                && a.receive_note == b.receive_note
                && a.play_note == b.play_note
                && a.choke_group == b.choke_group
                && a.gain.to_bits() == b.gain.to_bits()
                && a.output_port == b.output_port
                && a.compensation_delay_frames == b.compensation_delay_frames
                && a.asset_slot_map == b.asset_slot_map
                && a.effects_match(b)
                && a.runtime.can_copy_history_from(b.runtime.as_ref())
        })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        if !self.can_copy_history_from(previous) {
            return;
        }
        for (dst, src) in self.pads.iter_mut().zip(&other.pads) {
            dst.runtime.copy_history_from(src.runtime.as_ref());
            dst.inherit_effects(src);
            if let (Some(dst_delay), Some(src_delay)) = (&mut dst.delay, &src.delay) {
                dst_delay.copy_from(src_delay);
            }
        }
        self.routed[..other.routed_len].copy_from_slice(&other.routed[..other.routed_len]);
        self.routed_len = other.routed_len;
        self.last_gain = other.last_gain;
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let Some(retarget_proof) = proof.as_any().downcast_ref::<DrumRackRetargetProof>() else {
            return false;
        };
        if retarget_proof.rack_id != self.rack_id || retarget_proof.sample_rate != self.sample_rate
        {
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
        // Every non-quiescent pad in `other` must exist in `self` with compatible
        // identity, latency compensation, asset slot mapping, and child runtime.
        for src in &other.pads {
            let src_quiescent = src.runtime.is_quiescent()
                && src.effects.iter().all(|fx| fx.quiet())
                && src
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);
            match self.pads.iter().find(|dst| dst.pad_id == src.pad_id) {
                Some(dst) => {
                    if !src_quiescent
                        && (dst.device_id != src.device_id
                            || dst.output_port != src.output_port
                            || dst.compensation_delay_frames != src.compensation_delay_frames
                            || dst.asset_slot_map != src.asset_slot_map
                            || !dst.runtime.can_copy_history_from(src.runtime.as_ref()))
                    {
                        return false;
                    }
                }
                None => {
                    if !src_quiescent {
                        return false;
                    }
                }
            }
        }
        true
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
        self.routed_len = 0;
        let mut dst_routed_cursor = 0_usize;

        for (src_idx, src) in other.pads.iter().enumerate() {
            let Some(dst_idx) = self.pads.iter().position(|dst| dst.pad_id == src.pad_id) else {
                continue;
            };
            let dst = &mut self.pads[dst_idx];
            if dst.device_id == src.device_id
                && dst.compensation_delay_frames == src.compensation_delay_frames
                && dst.asset_slot_map == src.asset_slot_map
                && dst.runtime.can_copy_history_from(src.runtime.as_ref())
            {
                dst.runtime.copy_history_from(src.runtime.as_ref());
                dst.inherit_effects(src);
                if let (Some(dst_delay), Some(src_delay)) = (&mut dst.delay, &src.delay) {
                    dst_delay.copy_from(src_delay);
                }
                for entry in &other.routed[..other.routed_len] {
                    if usize::from(entry.pad_index) == src_idx
                        && dst_routed_cursor < self.routed.len()
                    {
                        self.routed[dst_routed_cursor] = RoutedPadOccurrence {
                            occurrence_id: entry.occurrence_id,
                            pad_index: dst_idx as u8,
                            note_off_sent: entry.note_off_sent,
                        };
                        dst_routed_cursor += 1;
                    }
                }
            }
        }
        self.routed_len = dst_routed_cursor;
    }

    fn fixed_storage_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(self.signals.storage())
            .saturating_add(
                self.pads
                    .capacity()
                    .saturating_mul(std::mem::size_of::<PadRuntime>()),
            )
            .saturating_add(
                self.chunk_events
                    .capacity()
                    .saturating_mul(std::mem::size_of::<NativeInstrumentEvent>()),
            );
        for pad in &self.pads {
            for fx in &pad.effects {
                total = total.saturating_add(fx.bytes);
            }
            total = total
                .saturating_add(pad.runtime.fixed_storage_bytes())
                .saturating_add(
                    pad.event_scratch
                        .capacity()
                        .saturating_mul(std::mem::size_of::<NativeInstrumentEvent>()),
                )
                .saturating_add(
                    pad.asset_slot_map
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(DeviceAssetSlot, DeviceAssetSlot)>()),
                );
            if let Some(delay) = &pad.delay {
                total = total.saturating_add(delay.storage_bytes());
            }
        }
        total
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl crate::InstrumentParameterRuntime for DrumRackRuntime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &DESCRIPTORS
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: hex_lattice_contract::ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        (parameter == PARAM_DRUM_RACK_GAIN)
            .then_some(super::super::definition::DRUM_RACK_GAIN_SEMANTICS)
    }

    fn copy_targets(
        &self,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if output.len() != DESCRIPTORS.len() {
            return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
        }
        output[0] = Some(ParameterValue::Float(self.last_gain));
        Ok(())
    }

    fn preflight(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        _values: &dyn crate::NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        MutableInstrumentRuntime::preflight_events(self, events, frame_count, resources)?;
        MutableInstrumentRuntime::preflight_clock(self, clock, frame_count, resources)?;
        MutableInstrumentRuntime::preflight_occurrence_gains(self, events, gains)
    }

    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn crate::NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) {
        self.process_block_inner(events, frames, clock, gains, Some(values), resources);
    }
}
