//! Real-time Drum Rack voice routing, preflight, and single-stereo block rendering.

mod render;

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
    pub(super) effects: Box<[super::effects::Effect]>,
    pub(super) delay: Option<DrumCompensationDelay>,
    pub(super) event_scratch: Vec<NativeInstrumentEvent>,
    pub(super) event_len: usize,
}

impl PadRuntime {
    fn effects_match(&self, old: &Self) -> bool {
        self.effects.len() == old.effects.len()
            && self
                .effects
                .iter()
                .zip(&old.effects)
                .all(|(a, b)| a.compatible(b))
    }
    fn inherit_effects(&mut self, old: &Self) {
        if self.effects_match(old) {
            for (dst, src) in self.effects.iter_mut().zip(&old.effects) {
                dst.inherit(src);
            }
        }
    }
}

/// Real-time Drum Rack runtime implementing both `MutableInstrumentRuntime`
/// (single stereo sum) and `MultiOutputInstrumentRuntime` (distinct `MAIN_STEREO`
/// and optional `AUX_STEREO` pad outputs without silent duplication).
pub struct DrumRackRuntime {
    pub(super) effects_available: bool,
    pub(super) signals: PadSignals,
    pub(super) rack_id: NonZeroU64,
    pub(super) gain: f32,
    pub(super) last_gain: f32,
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
    pub(super) scratch_dirty_len: usize,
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

    #[inline]
    pub(super) fn find_evictable_released_slot(
        &self,
        routed: &[RoutedPadOccurrence],
        len: usize,
    ) -> Option<usize> {
        routed[..len].iter().position(|entry| {
            entry.note_off_sent
                && self
                    .pads
                    .get(usize::from(entry.pad_index))
                    .is_some_and(|pad| !pad.runtime.supports_active_occurrence_ids())
        })
    }

    #[inline]
    pub(super) fn insert_routed_occurrence(
        &self,
        routed: &mut [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
        len: &mut usize,
        occurrence_id: u64,
        pad_index: u8,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        let entry = RoutedPadOccurrence {
            occurrence_id,
            pad_index,
            note_off_sent: false,
        };
        if let Some(existing) = Self::find_routed(routed, *len, occurrence_id) {
            routed[existing] = entry;
            Ok(())
        } else if *len < routed.len() {
            routed[*len] = entry;
            *len += 1;
            Ok(())
        } else if let Some(evict_slot) = self.find_evictable_released_slot(routed, *len) {
            routed.copy_within(evict_slot + 1..*len, evict_slot);
            routed[*len - 1] = entry;
            Ok(())
        } else {
            Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded)
        }
    }

    /// Single-pass dry-run over `events` returning the bitmask of pads that
    /// receive at least one routed event and the resulting dense routed table.
    fn simulate_touched_pads(
        &self,
        events: &[NativeInstrumentEvent],
    ) -> Result<
        (
            u128,
            [RoutedPadOccurrence; DRUM_RACK_MAX_ACTIVE_OCCURRENCES],
            usize,
        ),
        NativeInstrumentRuntimeError,
    > {
        let mut sim_routed = [RoutedPadOccurrence::EMPTY; DRUM_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.routed_len;
        sim_routed[..sim_len].copy_from_slice(&self.routed[..sim_len]);
        let mut touched_mask = 0_u128;
        let all_pads_mask = if self.pads.len() >= u128::BITS as usize {
            u128::MAX
        } else {
            (1_u128 << self.pads.len()) - 1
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
                                touched_mask |= 1_u128 << entry_pad;
                            }
                        }
                    }

                    self.insert_routed_occurrence(
                        &mut sim_routed,
                        &mut sim_len,
                        occurrence_id,
                        pad_idx_u8,
                    )?;
                    touched_mask |= 1_u128 << pad_idx;
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id) {
                        let entry = &mut sim_routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            touched_mask |= 1_u128 << usize::from(entry.pad_index);
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(&sim_routed, sim_len, occurrence_id.get())
                    {
                        touched_mask |= 1_u128 << usize::from(sim_routed[slot].pad_index);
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

                    self.insert_routed_occurrence(
                        &mut sim_routed,
                        &mut sim_len,
                        occurrence_id,
                        pad_idx_u8,
                    )?;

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
        let mut pad_mask = 0_u128;
        for entry in &self.routed[..self.routed_len] {
            pad_mask |= 1_u128 << usize::from(entry.pad_index);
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

impl DrumRackRuntime {
    pub(super) fn validate_effects(&self) -> Result<(), NativeInstrumentRuntimeError> {
        if !self.effects_available {
            return Err(NativeInstrumentRuntimeError::ResourceUnavailable);
        }
        Ok(())
    }
}
