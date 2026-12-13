//! Drum Rack multi-output port routing and `MultiOutputInstrumentRuntime` implementation.

use super::definition::PadDeviceResources;
use super::delay::DrumCompensationDelay;
use super::runtime::{DrumRackRuntime, RoutedPadOccurrence, shift_event_offset};
use super::*;

impl DrumRackRuntime {
    pub(super) fn route_single_event(&mut self, event: NativeInstrumentEvent) {
        match event {
            NativeInstrumentEvent::NoteOn {
                frame_offset,
                occurrence_id,
                pitch,
                velocity,
            } => {
                let Some(pad_idx_u8) = self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                else {
                    return;
                };
                let pad_idx = usize::from(pad_idx_u8);
                let Some((choke_group, play_note)) = self
                    .pads
                    .get(pad_idx)
                    .map(|pad| (pad.choke_group, pad.play_note))
                else {
                    return;
                };
                if let Some(group) = choke_group {
                    for entry in &mut self.routed[..self.routed_len] {
                        let entry_pad = usize::from(entry.pad_index);
                        if entry_pad != pad_idx
                            && !entry.note_off_sent
                            && let Some(other_pad) = self.pads.get_mut(entry_pad)
                            && other_pad.choke_group == Some(group)
                        {
                            entry.note_off_sent = true;
                            if other_pad.event_len < other_pad.event_scratch.len() {
                                other_pad.event_scratch[other_pad.event_len] =
                                    NativeInstrumentEvent::NoteOff {
                                        frame_offset,
                                        occurrence_id: entry.occurrence_id,
                                    };
                                other_pad.event_len += 1;
                            }
                        }
                    }
                }

                let entry = RoutedPadOccurrence {
                    occurrence_id,
                    pad_index: pad_idx_u8,
                    note_off_sent: false,
                };
                if let Some(existing) =
                    Self::find_routed(&self.routed, self.routed_len, occurrence_id)
                {
                    self.routed[existing] = entry;
                } else if self.routed_len < self.routed.len() {
                    self.routed[self.routed_len] = entry;
                    self.routed_len += 1;
                } else if let Some(evict_slot) =
                    self.find_evictable_released_slot(&self.routed, self.routed_len)
                {
                    self.routed
                        .copy_within(evict_slot + 1..self.routed_len, evict_slot);
                    self.routed[self.routed_len - 1] = entry;
                } else {
                    return;
                }

                if let Some(pad) = self.pads.get_mut(pad_idx)
                    && pad.event_len < pad.event_scratch.len()
                {
                    pad.event_scratch[pad.event_len] = NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch: play_note,
                        velocity,
                    };
                    pad.event_len += 1;
                }
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                if let Some(slot) = Self::find_routed(&self.routed, self.routed_len, occurrence_id)
                {
                    let entry = &mut self.routed[slot];
                    if !entry.note_off_sent {
                        entry.note_off_sent = true;
                        if let Some(pad) = self.pads.get_mut(usize::from(entry.pad_index))
                            && pad.event_len < pad.event_scratch.len()
                        {
                            pad.event_scratch[pad.event_len] = event;
                            pad.event_len += 1;
                        }
                    }
                }
            }
            NativeInstrumentEvent::NotePressure { occurrence_id, .. }
            | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
            | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                if let Some(slot) =
                    Self::find_routed(&self.routed, self.routed_len, occurrence_id.get())
                    && let Some(pad) = self.pads.get_mut(usize::from(self.routed[slot].pad_index))
                    && pad.event_len < pad.event_scratch.len()
                {
                    pad.event_scratch[pad.event_len] = event;
                    pad.event_len += 1;
                }
            }
            NativeInstrumentEvent::Expression { .. }
            | NativeInstrumentEvent::ControlChange { .. }
            | NativeInstrumentEvent::PitchBend { .. } => {
                for pad in &mut self.pads {
                    if pad.event_len < pad.event_scratch.len() {
                        pad.event_scratch[pad.event_len] = event;
                        pad.event_len += 1;
                    }
                }
            }
        }
    }
}

impl MultiOutputInstrumentRuntime for DrumRackRuntime {
    fn output_port_descriptors(&self) -> &[NativeOutputPortDescriptor] {
        &self.port_descriptors[..self.port_count]
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        MutableInstrumentRuntime::preflight_events(self, events, frame_count, resources)
    }

    fn process_block_multi_output(
        &mut self,
        events: &[NativeInstrumentEvent],
        outputs: &mut [&mut [StereoFrame]],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if outputs.len() != self.port_count {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        let total_frames = outputs[0].len();
        if outputs.iter().any(|buf| buf.len() != total_frames) {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        for out in outputs.iter_mut() {
            out.fill([0.0; 2]);
        }
        if total_frames == 0 || self.pads.is_empty() {
            return Ok(());
        }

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

            let offset_clock = clock.map(|base| OffsetClock {
                clock: base,
                offset: chunk_start,
            });
            let chunk_clock_ref: Option<&dyn NativeInstrumentClock> = offset_clock
                .as_ref()
                .map(|c| c as &dyn NativeInstrumentClock);
            let rack_gain = self.gain;

            for pad in &mut self.pads {
                let pad_event_len = pad.event_len;
                let zero_event_quiescent = pad_event_len == 0 && pad.runtime.is_quiescent();
                let delay_quiet = pad
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);

                if zero_event_quiescent && delay_quiet && pad.effects.is_empty() {
                    if self.scratch_dirty_len > 0 {
                        self.pad_scratch[..self.scratch_dirty_len].fill([0.0; 2]);
                        self.scratch_dirty_len = 0;
                    }
                    let scratch = &mut self.pad_scratch[..chunk_len];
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
                    continue;
                }

                let clear_len = self.scratch_dirty_len.min(chunk_len);
                if clear_len > 0 {
                    self.pad_scratch[..clear_len].fill([0.0; 2]);
                }
                self.scratch_dirty_len = self.scratch_dirty_len.max(chunk_len);
                let scratch = &mut self.pad_scratch[..chunk_len];
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                pad.runtime.process_block_with_clock_and_occurrence_gains(
                    &pad.event_scratch[..pad_event_len],
                    scratch,
                    chunk_clock_ref,
                    &[],
                    &pad_resources,
                );
                pad.event_len = 0;
                self.signals
                    .process(pad.receive_note, &mut pad.effects, scratch, chunk_clock_ref);
                if let Some(delay) = &mut pad.delay {
                    delay.process(scratch);
                }
                let combined_gain = pad.gain * rack_gain;
                if combined_gain != 0.0
                    && let Some(port_out) = outputs.get_mut(pad.port_index)
                {
                    let out_slice = &mut port_out[chunk_start..chunk_end];
                    for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                        dst[0] += src[0] * combined_gain;
                        dst[1] += src[1] * combined_gain;
                    }
                }
            }

            self.prune_finished_routed();
            chunk_start = chunk_end;
        }
        Ok(())
    }

    fn reset(&mut self) {
        MutableInstrumentRuntime::reset(self);
    }

    fn is_quiescent(&self) -> bool {
        MutableInstrumentRuntime::is_quiescent(self)
    }

    fn fixed_storage_bytes(&self) -> usize {
        MutableInstrumentRuntime::fixed_storage_bytes(self)
    }
}
