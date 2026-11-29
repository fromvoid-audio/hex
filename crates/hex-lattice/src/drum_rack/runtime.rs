//! Real-time Drum Rack voice routing, preflight, and single-stereo block rendering.

use super::definition::{DrumRackRetargetProof, PadDeviceResources};
use super::delay::DrumCompensationDelay;
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RoutedPadOccurrence {
    pub(super) occurrence_id: u64,
    pub(super) pad_index: u8,
    pub(super) note_off_sent: bool,
}

impl RoutedPadOccurrence {
    pub(super) const EMPTY: Self = Self {
        occurrence_id: 0,
        pad_index: 0,
        note_off_sent: false,
    };
}

pub(super) struct PadRuntime {
    pub(super) pad_id: NonZeroU64,
    pub(super) device_id: NonZeroU64,
    pub(super) receive_note: u8,
    pub(super) play_note: u8,
    pub(super) choke_group: Option<NonZeroU8>,
    pub(super) gain: f32,
    pub(super) output_port: NativeOutputPortId,
    pub(super) port_index: usize,
    pub(super) compensation_delay_frames: u32,
    pub(super) asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    pub(super) runtime: Box<dyn MutableInstrumentRuntime>,
    pub(super) delay: Option<DrumCompensationDelay>,
    pub(super) event_scratch: Vec<NativeInstrumentEvent>,
    pub(super) event_len: usize,
}

/// Real-time Drum Rack runtime implementing both `MutableInstrumentRuntime`
/// (single stereo sum) and `MultiOutputInstrumentRuntime` (distinct `MAIN_STEREO`
/// and optional `AUX_STEREO` pad outputs without silent duplication).
pub struct DrumRackRuntime {
    pub(super) rack_id: NonZeroU64,
    pub(super) gain: f32,
    pub(super) sample_rate: u32,
    pub(super) port_descriptors: [NativeOutputPortDescriptor; MAX_NATIVE_OUTPUT_PORTS],
    pub(super) port_count: usize,
    pub(super) max_events_per_block: usize,
    pub(super) supports_occurrence_gain: bool,
    pub(super) supports_active_occurrence_ids: bool,
    pub(super) pads: Vec<PadRuntime>,
    pub(super) note_to_pad: [Option<u8>; 128],
    pub(super) routed: [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
    pub(super) routed_len: usize,
    pub(super) chunk_events: Vec<NativeInstrumentEvent>,
    pub(super) pad_scratch: [StereoFrame; DRUM_RACK_CHUNK_FRAMES],
    pub(super) scratch_dirty: bool,
}

impl DrumRackRuntime {
    #[inline]
    pub(super) fn find_routed(
        routed: &[RoutedPadOccurrence],
        len: usize,
        occurrence_id: u64,
    ) -> Option<usize> {
        routed[..len]
            .iter()
            .position(|entry| entry.occurrence_id == occurrence_id)
    }

    /// Single-pass dry-run over `events` returning the bitmask of pads that
    /// receive at least one routed event and the resulting dense routed table.
    fn simulate_touched_pads(
        &self,
        events: &[NativeInstrumentEvent],
    ) -> Result<
        (
            u16,
            [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            usize,
        ),
        NativeInstrumentRuntimeError,
    > {
        let mut sim_routed = [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.routed_len;
        sim_routed[..sim_len].copy_from_slice(&self.routed[..sim_len]);
        let mut touched_mask = 0_u16;
        let all_pads_mask = if self.pads.len() >= 16 {
            u16::MAX
        } else {
            (1_u16 << self.pads.len()) - 1
        };

        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    ..
                } => {
                    let Some(pad_idx_u8) =
                        self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                    else {
                        continue;
                    };
                    let pad_idx = usize::from(pad_idx_u8);
                    let Some(matched_pad) = self.pads.get(pad_idx) else {
                        continue;
                    };
                    if let Some(group) = matched_pad.choke_group {
                        for entry in &mut sim_routed[..sim_len] {
                            let entry_pad = usize::from(entry.pad_index);
                            if entry_pad != pad_idx
                                && !entry.note_off_sent
                                && self
                                    .pads
                                    .get(entry_pad)
                                    .is_some_and(|other| other.choke_group == Some(group))
                            {
                                entry.note_off_sent = true;
                                touched_mask |= 1_u16 << entry_pad;
                            }
                        }
                    }

                    if let Some(existing) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        sim_routed[existing] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                    } else if sim_len < sim_routed.len() {
                        sim_routed[sim_len] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                        sim_len += 1;
                    } else {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }
                    touched_mask |= 1_u16 << pad_idx;
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        let entry = &mut sim_routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            touched_mask |= 1_u16 << usize::from(entry.pad_index);
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id.get())
                    {
                        touched_mask |= 1_u16 << usize::from(sim_routed[slot].pad_index);
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    touched_mask |= all_pads_mask;
                }
            }
        }
        Ok((touched_mask, sim_routed, sim_len))
    }

    /// Extract all events destined for `target_pad` while simulating shared
    /// choke-group state across all pads in exact chronological order.
    fn simulate_events_for_pad(
        &self,
        target_pad: usize,
        events: &[NativeInstrumentEvent],
        out: &mut [NativeInstrumentEvent],
    ) -> Result<
        (
            usize,
            [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            usize,
        ),
        NativeInstrumentRuntimeError,
    > {
        let mut sim_routed = [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.routed_len;
        sim_routed[..sim_len].copy_from_slice(&self.routed[..sim_len]);
        let mut len = 0_usize;
        let cap = self.max_events_per_block.min(out.len());

        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => {
                    let Some(pad_idx_u8) =
                        self.note_to_pad.get(usize::from(pitch)).copied().flatten()
                    else {
                        continue;
                    };
                    let pad_idx = usize::from(pad_idx_u8);
                    let Some(matched_pad) = self.pads.get(pad_idx) else {
                        continue;
                    };
                    if let Some(group) = matched_pad.choke_group {
                        for entry in &mut sim_routed[..sim_len] {
                            let entry_pad = usize::from(entry.pad_index);
                            if entry_pad != pad_idx
                                && !entry.note_off_sent
                                && self
                                    .pads
                                    .get(entry_pad)
                                    .is_some_and(|other| other.choke_group == Some(group))
                            {
                                entry.note_off_sent = true;
                                if entry_pad == target_pad {
                                    if len >= cap {
                                        return Err(
                                            NativeInstrumentRuntimeError::EventCapacityExceeded,
                                        );
                                    }
                                    out[len] = NativeInstrumentEvent::NoteOff {
                                        frame_offset,
                                        occurrence_id: entry.occurrence_id,
                                    };
                                    len += 1;
                                }
                            }
                        }
                    }

                    if let Some(existing) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        sim_routed[existing] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                    } else if sim_len < sim_routed.len() {
                        sim_routed[sim_len] = RoutedPadOccurrence {
                            occurrence_id,
                            pad_index: pad_idx_u8,
                            note_off_sent: false,
                        };
                        sim_len += 1;
                    } else {
                        return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
                    }

                    if pad_idx == target_pad {
                        if len >= cap {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = NativeInstrumentEvent::NoteOn {
                            frame_offset,
                            occurrence_id,
                            pitch: matched_pad.play_note,
                            velocity,
                        };
                        len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        let entry = &mut sim_routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            if usize::from(entry.pad_index) == target_pad {
                                if len >= cap {
                                    return Err(
                                        NativeInstrumentRuntimeError::EventCapacityExceeded,
                                    );
                                }
                                out[len] = event;
                                len += 1;
                            }
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id.get())
                        && usize::from(sim_routed[slot].pad_index) == target_pad
                    {
                        if len >= cap {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    if len >= cap {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    }
                    out[len] = event;
                    len += 1;
                }
            }
        }
        Ok((len, sim_routed, sim_len))
    }

    pub(super) fn filter_gains_for_pad(
        routed: &[RoutedPadOccurrence],
        routed_len: usize,
        pad_index: usize,
        caller_gains: &[NativeInstrumentOccurrenceGain],
        out: &mut [NativeInstrumentOccurrenceGain; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
    ) -> usize {
        let mut len = 0_usize;
        for &gain in caller_gains {
            if let Some(slot) = Self::find_routed(routed, routed_len, gain.occurrence_id())
                && usize::from(routed[slot].pad_index) == pad_index
                && len < out.len()
            {
                out[len] = gain;
                len += 1;
            }
        }
        len
    }

    pub(super) fn prune_finished_routed(&mut self) {
        if self.routed_len == 0 {
            return;
        }
        let mut pad_mask = 0_u16;
        for entry in &self.routed[..self.routed_len] {
            pad_mask |= 1_u16 << usize::from(entry.pad_index);
        }
        let mut active_buf = [0_u64; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        while pad_mask != 0 {
            let pad_idx = pad_mask.trailing_zeros() as usize;
            pad_mask &= pad_mask - 1;
            let Some(pad) = self.pads.get(pad_idx) else {
                continue;
            };
            if pad.runtime.is_quiescent() {
                let mut i = 0;
                while i < self.routed_len {
                    if usize::from(self.routed[i].pad_index) == pad_idx {
                        self.routed_len -= 1;
                        self.routed[i] = self.routed[self.routed_len];
                    } else {
                        i += 1;
                    }
                }
            } else if pad.runtime.supports_active_occurrence_ids()
                && let Ok(n) = pad.runtime.active_occurrence_ids(&mut active_buf)
            {
                let active = &active_buf[..n];
                let mut i = 0;
                while i < self.routed_len {
                    let entry = self.routed[i];
                    if usize::from(entry.pad_index) == pad_idx
                        && entry.note_off_sent
                        && !active.contains(&entry.occurrence_id)
                    {
                        self.routed_len -= 1;
                        self.routed[i] = self.routed[self.routed_len];
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }
}

pub(super) fn shift_event_offset(
    event: NativeInstrumentEvent,
    local_offset: usize,
) -> NativeInstrumentEvent {
    match event {
        NativeInstrumentEvent::Expression { expression, .. } => NativeInstrumentEvent::Expression {
            frame_offset: local_offset,
            expression,
        },
        NativeInstrumentEvent::ControlChange { cc, value, .. } => {
            NativeInstrumentEvent::ControlChange {
                frame_offset: local_offset,
                cc,
                value,
            }
        }
        NativeInstrumentEvent::PitchBend { value, .. } => NativeInstrumentEvent::PitchBend {
            frame_offset: local_offset,
            value,
        },
        NativeInstrumentEvent::NotePressure {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NotePressure {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NotePitchBend {
            occurrence_id,
            cents,
            ..
        } => NativeInstrumentEvent::NotePitchBend {
            frame_offset: local_offset,
            occurrence_id,
            cents,
        },
        NativeInstrumentEvent::NoteTimbre {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NoteTimbre {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NoteOn {
            occurrence_id,
            pitch,
            velocity,
            ..
        } => NativeInstrumentEvent::NoteOn {
            frame_offset: local_offset,
            occurrence_id,
            pitch,
            velocity,
        },
        NativeInstrumentEvent::NoteOff { occurrence_id, .. } => NativeInstrumentEvent::NoteOff {
            frame_offset: local_offset,
            occurrence_id,
        },
    }
}

impl MutableInstrumentRuntime for DrumRackRuntime {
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
        if events.len() + self.routed_len <= 16 {
            let mut pad_events = [NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            }; 16];
            for (pad_idx, pad) in self.pads.iter().enumerate() {
                let pad_resources = PadDeviceResources {
                    parent: resources,
                    mappings: &pad.asset_slot_map,
                };
                if (touched_mask & (1_u16 << pad_idx)) == 0 {
                    pad.runtime
                        .preflight_events(&[], frame_count, &pad_resources)?;
                } else {
                    let (len, _, _) =
                        self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?;
                    pad.runtime.preflight_events(
                        &pad_events[..len],
                        frame_count,
                        &pad_resources,
                    )?;
                }
            }
            return Ok(());
        }
        let mut pad_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; DRUM_RACK_MAX_EVENTS_PER_BLOCK];
        for (pad_idx, pad) in self.pads.iter().enumerate() {
            let pad_resources = PadDeviceResources {
                parent: resources,
                mappings: &pad.asset_slot_map,
            };
            if (touched_mask & (1_u16 << pad_idx)) == 0 {
                pad.runtime
                    .preflight_events(&[], frame_count, &pad_resources)?;
            } else {
                let (len, _, _) = self.simulate_events_for_pad(pad_idx, events, &mut pad_events)?;
                pad.runtime
                    .preflight_events(&pad_events[..len], frame_count, &pad_resources)?;
            }
        }
        Ok(())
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
                let ev_len = if (touched_mask & (1_u16 << pad_idx)) == 0 {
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
        let total_frames = frames.len();
        if total_frames == 0 || self.pads.is_empty() {
            return;
        }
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
            let rack_gain = self.gain;

            for pad_idx in 0..self.pads.len() {
                let pad_event_len = self.pads[pad_idx].event_len;
                let zero_event_quiescent =
                    pad_event_len == 0 && self.pads[pad_idx].runtime.is_quiescent();
                let delay_quiet = self.pads[pad_idx]
                    .delay
                    .as_ref()
                    .is_none_or(DrumCompensationDelay::is_quiet);

                if zero_event_quiescent && delay_quiet {
                    if self.scratch_dirty {
                        self.pad_scratch[..chunk_len].fill([0.0; 2]);
                        self.scratch_dirty = false;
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
                let scratch = &mut self.pad_scratch[..chunk_len];
                if self.scratch_dirty {
                    scratch.fill([0.0; 2]);
                }
                self.scratch_dirty = true;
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
                if let Some(delay) = &mut pad.delay {
                    delay.process(scratch);
                }
                let combined_gain = pad.gain * rack_gain;
                if combined_gain != 0.0 {
                    for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                        dst[0] += src[0] * combined_gain;
                        dst[1] += src[1] * combined_gain;
                    }
                }
            }

            self.prune_finished_routed();
            chunk_start = chunk_end;
        }
    }

    fn reset(&mut self) {
        for pad in &mut self.pads {
            pad.runtime.reset();
            pad.event_len = 0;
            if let Some(delay) = &mut pad.delay {
                delay.reset();
            }
        }
        self.routed_len = 0;
        self.scratch_dirty = true;
    }

    fn is_quiescent(&self) -> bool {
        self.pads.iter().all(|pad| {
            pad.runtime.is_quiescent()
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
            if let (Some(dst_delay), Some(src_delay)) = (&mut dst.delay, &src.delay) {
                dst_delay.copy_from(src_delay);
            }
        }
        self.routed[..other.routed_len].copy_from_slice(&other.routed[..other.routed_len]);
        self.routed_len = other.routed_len;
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
