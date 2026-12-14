//! Bounded two-branch MIDI Rack audio-callback runtime and occurrence mapping.

use super::{
    MIDI_RACK_BRANCH_COUNT, MIDI_RACK_MAX_ACTIVE_OCCURRENCES,
    MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES, MIDI_RACK_MAX_INPUT_EVENTS,
    MIDI_RACK_MAX_OUTPUT_EVENTS, PARAM_MIDI_RACK_BRANCH_1_BYPASS, PARAM_MIDI_RACK_BRANCH_2_BYPASS,
};
use crate::{
    NativeInstrumentClock, NativeInstrumentEvent, midi_processor::GENERATED_OCCURRENCE_ID_BASE,
    midi_processor::MidiProcessorOutput, midi_processor::MutableMidiProcessorRuntime,
    midi_processor::NativeMidiProcessorError,
};
use hex_lattice_contract::ParameterValue;
use std::{any::Any, num::NonZeroU64};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BranchOccurrenceMapping {
    branch_id: u64,
    rack_id: u64,
}

pub(super) const EMPTY_BRANCH_MAP: BranchOccurrenceMapping = BranchOccurrenceMapping {
    branch_id: 0,
    rack_id: 0,
};

pub(super) struct MidiRackRuntime {
    pub(super) rack_id: NonZeroU64,
    pub(super) branch_ids: [NonZeroU64; MIDI_RACK_BRANCH_COUNT],
    pub(super) branch_bypassed: [bool; MIDI_RACK_BRANCH_COUNT],
    pub(super) max_input_events: usize,
    pub(super) max_output_events: usize,
    pub(super) max_active_occurrences: usize,
    pub(super) max_branch_active: usize,
    pub(super) max_work_units: usize,
    pub(super) branch_runtimes:
        [Option<Box<dyn MutableMidiProcessorRuntime>>; MIDI_RACK_BRANCH_COUNT],
    pub(super) branch_enforces_active_cap: [bool; MIDI_RACK_BRANCH_COUNT],
    pub(super) active_inputs: [u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_input_len: usize,
    pub(super) branch_routed_inputs:
        [[u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES]; MIDI_RACK_BRANCH_COUNT],
    pub(super) branch_routed_len: [usize; MIDI_RACK_BRANCH_COUNT],
    pub(super) branch_out_map: [[BranchOccurrenceMapping; MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES];
        MIDI_RACK_BRANCH_COUNT],
    pub(super) branch_out_len: [usize; MIDI_RACK_BRANCH_COUNT],
    pub(super) next_rack_id: u64,
    pub(super) branch_in_scratch: [NativeInstrumentEvent; MIDI_RACK_MAX_INPUT_EVENTS],
    pub(super) branch_out_scratch: [NativeInstrumentEvent; MIDI_RACK_MAX_OUTPUT_EVENTS],
    pub(super) merged_scratch: [NativeInstrumentEvent; MIDI_RACK_MAX_OUTPUT_EVENTS],
}

impl MidiRackRuntime {
    fn find_u64(slots: &[u64], id: u64) -> Option<usize> {
        slots.iter().position(|&slot| slot == id)
    }

    fn remove_u64(slots: &mut [u64], len: &mut usize, idx: usize) {
        *len -= 1;
        slots[idx] = slots[*len];
    }

    fn find_map(slots: &[BranchOccurrenceMapping], branch_id: u64) -> Option<usize> {
        slots.iter().position(|m| m.branch_id == branch_id)
    }

    fn remove_map(
        slots: &mut [BranchOccurrenceMapping],
        len: &mut usize,
        idx: usize,
    ) -> BranchOccurrenceMapping {
        let removed = slots[idx];
        *len -= 1;
        slots[idx] = slots[*len];
        removed
    }

    #[inline]
    fn branch_bypassed_at(
        &self,
        branch: usize,
        offset: usize,
        automation: Option<&dyn crate::NativeParameterAutomation>,
    ) -> bool {
        let param = if branch == 0 {
            PARAM_MIDI_RACK_BRANCH_1_BYPASS
        } else {
            PARAM_MIDI_RACK_BRANCH_2_BYPASS
        };
        automation
            .and_then(|values| values.value_at(param, offset))
            .and_then(|value| match value {
                ParameterValue::Bool(b) => Some(b),
                _ => None,
            })
            .unwrap_or(self.branch_bypassed[branch])
    }

    /// Build the filtered input batch for branch `b` into `dst`, updating
    /// `routed_in[..*routed_len]` in place.
    fn build_branch_input_in_place(
        bypassed_at: impl Fn(usize) -> bool,
        routed_in: &mut [u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES],
        routed_len: &mut usize,
        input_cap: usize,
        input: &[NativeInstrumentEvent],
        dst: &mut [NativeInstrumentEvent],
    ) -> Result<usize, NativeMidiProcessorError> {
        let mut len = 0_usize;
        for &event in input {
            let bypassed = bypassed_at(event.frame_offset());
            match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                    if !bypassed {
                        if *routed_len >= input_cap {
                            return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                        }
                        routed_in[*routed_len] = occurrence_id;
                        *routed_len += 1;
                        dst[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_u64(&routed_in[..*routed_len], occurrence_id) {
                        Self::remove_u64(routed_in, routed_len, slot);
                        dst[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_u64(&routed_in[..*routed_len], occurrence_id.get()).is_some() {
                        dst[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    if !bypassed {
                        dst[len] = event;
                        len += 1;
                    }
                }
            }
        }
        Ok(len)
    }

    fn sort_merged(events: &mut [NativeInstrumentEvent]) {
        crate::midi_processor::sort_native_midi_events(events);
    }

    fn verify_unbounded_branch_headroom(
        &self,
        branch: usize,
        branch_input: &[NativeInstrumentEvent],
        predicted: usize,
    ) -> Result<(), NativeMidiProcessorError> {
        if self.branch_enforces_active_cap[branch] || predicted == 0 {
            return Ok(());
        }
        let all_note_offs = !branch_input.is_empty()
            && branch_input
                .iter()
                .all(|ev| matches!(ev, NativeInstrumentEvent::NoteOff { .. }));
        if all_note_offs && predicted <= self.branch_out_len[branch] {
            return Ok(());
        }
        if self.branch_out_len[branch].saturating_add(predicted) > self.max_branch_active {
            return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
        }
        Ok(())
    }
}

impl MutableMidiProcessorRuntime for MidiRackRuntime {
    fn preflight_block(
        &self,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output_capacity: usize,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<usize, NativeMidiProcessorError> {
        self.preflight_block_with_automation(input, frame_count, output_capacity, clock, None)
    }

    fn preflight_block_with_automation(
        &self,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output_capacity: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn crate::NativeParameterAutomation>,
    ) -> Result<usize, NativeMidiProcessorError> {
        if frame_count == 0 {
            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
        }
        if input.len() > self.max_input_events {
            return Err(NativeMidiProcessorError::InputEventCapacityExceeded);
        }

        let effective_cap = output_capacity.min(self.max_output_events);
        if input.is_empty() {
            let mut total_predicted = 0_usize;
            let mut work_units = 0_usize;
            for b in 0..MIDI_RACK_BRANCH_COUNT {
                let Some(runtime) = self.branch_runtimes[b].as_deref() else {
                    continue;
                };
                let pending_empty_work = !self.branch_bypassed_at(b, 0, automation)
                    && runtime.has_pending_empty_input_work();
                if runtime.is_quiescent() && !pending_empty_work {
                    continue;
                }
                let remaining_cap = effective_cap.saturating_sub(total_predicted);
                let predicted = runtime.preflight_block(&[], frame_count, remaining_cap, clock)?;
                self.verify_unbounded_branch_headroom(b, &[], predicted)?;
                total_predicted = total_predicted
                    .checked_add(predicted)
                    .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                work_units = work_units
                    .checked_add(predicted)
                    .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                if total_predicted > effective_cap {
                    return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
                }
                if work_units > self.max_work_units {
                    return Err(NativeMidiProcessorError::WorkBudgetExceeded);
                }
            }
            return Ok(total_predicted);
        }

        let in_cap = self.max_active_occurrences;
        let mut sim_inputs = [0_u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut sim_input_len = self.active_input_len;
        if sim_input_len > 0 {
            sim_inputs[..sim_input_len].copy_from_slice(&self.active_inputs[..sim_input_len]);
        }
        for &event in input {
            match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                    if Self::find_u64(&sim_inputs[..sim_input_len], occurrence_id).is_some() {
                        return Err(NativeMidiProcessorError::DuplicateOccurrence);
                    }
                    if sim_input_len >= in_cap {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    sim_inputs[sim_input_len] = occurrence_id;
                    sim_input_len += 1;
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let slot = Self::find_u64(&sim_inputs[..sim_input_len], occurrence_id)
                        .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                    Self::remove_u64(&mut sim_inputs, &mut sim_input_len, slot);
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_u64(&sim_inputs[..sim_input_len], occurrence_id.get()).is_none() {
                        return Err(NativeMidiProcessorError::InvalidInputEventBatch);
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {}
            }
        }

        let mut total_predicted = 0_usize;
        let mut work_units = input.len();
        let default_event = NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        };
        const SMALL_BRANCH_BATCH: usize = 16;
        let mut small_branch_in = [default_event; SMALL_BRANCH_BATCH];
        let mut large_branch_in_storage = None;
        let branch_in: &mut [NativeInstrumentEvent] = if input.len() <= SMALL_BRANCH_BATCH {
            &mut small_branch_in[..input.len()]
        } else {
            large_branch_in_storage.insert([default_event; MIDI_RACK_MAX_INPUT_EVENTS])
        };
        let mut sim_routed = [0_u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES];

        for b in 0..MIDI_RACK_BRANCH_COUNT {
            let mut sim_routed_len = self.branch_routed_len[b];
            if sim_routed_len > 0 {
                sim_routed[..sim_routed_len]
                    .copy_from_slice(&self.branch_routed_inputs[b][..sim_routed_len]);
            }
            let b_len = Self::build_branch_input_in_place(
                |offset| self.branch_bypassed_at(b, offset, automation),
                &mut sim_routed,
                &mut sim_routed_len,
                self.max_branch_active,
                input,
                branch_in,
            )?;
            let remaining_cap = effective_cap.saturating_sub(total_predicted);
            let predicted = if let Some(runtime) = self.branch_runtimes[b].as_deref() {
                let pending_empty_work =
                    !self.branch_bypassed[b] && runtime.has_pending_empty_input_work();
                if b_len > 0 || !runtime.is_quiescent() || pending_empty_work {
                    let count = runtime.preflight_block(
                        &branch_in[..b_len],
                        frame_count,
                        remaining_cap,
                        clock,
                    )?;
                    self.verify_unbounded_branch_headroom(b, &branch_in[..b_len], count)?;
                    count
                } else {
                    0
                }
            } else if b_len == 0 {
                0
            } else {
                // Dry pass-through branch emits exactly its filtered input events;
                // verify active downstream occurrence count stays within per-branch cap.
                let mut sim_map = [EMPTY_BRANCH_MAP; MIDI_RACK_MAX_BRANCH_ACTIVE_OCCURRENCES];
                let mut sim_map_len = self.branch_out_len[b];
                if sim_map_len > 0 {
                    sim_map[..sim_map_len].copy_from_slice(&self.branch_out_map[b][..sim_map_len]);
                }
                for &ev in &branch_in[..b_len] {
                    match ev {
                        NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                            if sim_map_len >= self.max_branch_active {
                                return Err(
                                    NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded,
                                );
                            }
                            sim_map[sim_map_len] = BranchOccurrenceMapping {
                                branch_id: occurrence_id,
                                rack_id: 1,
                            };
                            sim_map_len += 1;
                        }
                        NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                            let slot = Self::find_map(&sim_map[..sim_map_len], occurrence_id)
                                .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                            let _ = Self::remove_map(&mut sim_map, &mut sim_map_len, slot);
                        }
                        _ => {}
                    }
                }
                b_len
            };
            total_predicted = total_predicted
                .checked_add(predicted)
                .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
            work_units = work_units
                .checked_add(b_len)
                .and_then(|w| w.checked_add(predicted))
                .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            if total_predicted > effective_cap {
                return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
            }
            if work_units > self.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
        }
        Ok(total_predicted)
    }

    fn process_block(
        &mut self,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output: &mut MidiProcessorOutput<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        self.process_block_with_automation(input, frame_count, output, clock, None);
    }

    fn process_block_with_automation(
        &mut self,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output: &mut MidiProcessorOutput<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn crate::NativeParameterAutomation>,
    ) {
        let in_cap = self.max_active_occurrences;
        if !input.is_empty() {
            let _ = output.charge_work(input.len());
            for &event in input {
                match event {
                    NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                        if self.active_input_len < in_cap {
                            self.active_inputs[self.active_input_len] = occurrence_id;
                            self.active_input_len += 1;
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        if let Some(slot) = Self::find_u64(
                            &self.active_inputs[..self.active_input_len],
                            occurrence_id,
                        ) {
                            Self::remove_u64(
                                &mut self.active_inputs,
                                &mut self.active_input_len,
                                slot,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        let out_cap = output.remaining_capacity().min(self.max_output_events);
        let mut merged_len = 0_usize;

        for b in 0..MIDI_RACK_BRANCH_COUNT {
            let base_bypassed = self.branch_bypassed[b];
            let branch_param = if b == 0 {
                PARAM_MIDI_RACK_BRANCH_1_BYPASS
            } else {
                PARAM_MIDI_RACK_BRANCH_2_BYPASS
            };
            let bypassed_at = |offset: usize| -> bool {
                automation
                    .and_then(|values| values.value_at(branch_param, offset))
                    .and_then(|value| match value {
                        ParameterValue::Bool(val) => Some(val),
                        _ => None,
                    })
                    .unwrap_or(base_bypassed)
            };
            let b_len = if input.is_empty() {
                0
            } else {
                let Ok(len) = Self::build_branch_input_in_place(
                    bypassed_at,
                    &mut self.branch_routed_inputs[b],
                    &mut self.branch_routed_len[b],
                    self.max_branch_active,
                    input,
                    &mut self.branch_in_scratch,
                ) else {
                    return;
                };
                if len > 0 {
                    let _ = output.charge_work(len);
                }
                len
            };

            let remaining = out_cap.saturating_sub(merged_len);
            let b_out_len = if let Some(runtime) = self.branch_runtimes[b].as_deref_mut() {
                let pending_empty_work = !bypassed_at(0) && runtime.has_pending_empty_input_work();
                if b_len > 0 || !runtime.is_quiescent() || pending_empty_work {
                    let mut sink = MidiProcessorOutput::new(
                        &mut self.branch_out_scratch[..remaining],
                        remaining,
                        self.max_work_units,
                    );
                    runtime.process_block(
                        &self.branch_in_scratch[..b_len],
                        frame_count,
                        &mut sink,
                        clock,
                    );
                    sink.len()
                } else {
                    0
                }
            } else if b_len == 0 {
                0
            } else {
                let n = b_len.min(remaining);
                self.branch_out_scratch[..n].copy_from_slice(&self.branch_in_scratch[..n]);
                n
            };

            if b_out_len == 0 {
                continue;
            }

            // Translate branch-local occurrence IDs into disjoint rack-owned IDs.
            let b_cap = self.max_branch_active;
            for idx in 0..b_out_len {
                let raw = self.branch_out_scratch[idx];
                let translated = match raw {
                    NativeInstrumentEvent::NoteOn {
                        frame_offset,
                        occurrence_id,
                        pitch,
                        velocity,
                    } => {
                        if self.branch_out_len[b] < b_cap {
                            let rack_id = self.next_rack_id;
                            self.next_rack_id =
                                rack_id.wrapping_add(1).max(GENERATED_OCCURRENCE_ID_BASE);
                            self.branch_out_map[b][self.branch_out_len[b]] =
                                BranchOccurrenceMapping {
                                    branch_id: occurrence_id,
                                    rack_id,
                                };
                            self.branch_out_len[b] += 1;
                            Some(NativeInstrumentEvent::NoteOn {
                                frame_offset,
                                occurrence_id: rack_id,
                                pitch,
                                velocity,
                            })
                        } else {
                            None
                        }
                    }
                    NativeInstrumentEvent::NoteOff {
                        frame_offset,
                        occurrence_id,
                    } => Self::find_map(
                        &self.branch_out_map[b][..self.branch_out_len[b]],
                        occurrence_id,
                    )
                    .map(|slot| {
                        let m = Self::remove_map(
                            &mut self.branch_out_map[b],
                            &mut self.branch_out_len[b],
                            slot,
                        );
                        NativeInstrumentEvent::NoteOff {
                            frame_offset,
                            occurrence_id: m.rack_id,
                        }
                    }),
                    NativeInstrumentEvent::NotePressure {
                        frame_offset,
                        occurrence_id,
                        value,
                    } => Self::find_map(
                        &self.branch_out_map[b][..self.branch_out_len[b]],
                        occurrence_id.get(),
                    )
                    .and_then(|slot| NonZeroU64::new(self.branch_out_map[b][slot].rack_id))
                    .map(|rack_id| NativeInstrumentEvent::NotePressure {
                        frame_offset,
                        occurrence_id: rack_id,
                        value,
                    }),
                    NativeInstrumentEvent::NotePitchBend {
                        frame_offset,
                        occurrence_id,
                        cents,
                    } => Self::find_map(
                        &self.branch_out_map[b][..self.branch_out_len[b]],
                        occurrence_id.get(),
                    )
                    .and_then(|slot| NonZeroU64::new(self.branch_out_map[b][slot].rack_id))
                    .map(|rack_id| NativeInstrumentEvent::NotePitchBend {
                        frame_offset,
                        occurrence_id: rack_id,
                        cents,
                    }),
                    NativeInstrumentEvent::NoteTimbre {
                        frame_offset,
                        occurrence_id,
                        value,
                    } => Self::find_map(
                        &self.branch_out_map[b][..self.branch_out_len[b]],
                        occurrence_id.get(),
                    )
                    .and_then(|slot| NonZeroU64::new(self.branch_out_map[b][slot].rack_id))
                    .map(|rack_id| NativeInstrumentEvent::NoteTimbre {
                        frame_offset,
                        occurrence_id: rack_id,
                        value,
                    }),
                    other => Some(other),
                };
                if let Some(ev) = translated
                    && merged_len < out_cap
                {
                    self.merged_scratch[merged_len] = ev;
                    merged_len += 1;
                }
            }
        }

        if merged_len == 0 {
            return;
        }
        Self::sort_merged(&mut self.merged_scratch[..merged_len]);
        let _ = output.charge_work(merged_len);
        for idx in 0..merged_len {
            let _ = output.push(self.merged_scratch[idx]);
        }
    }

    fn preflight_flush_active_note_offs(
        &self,
        frame_offset: usize,
        frame_count: usize,
        output_capacity: usize,
    ) -> Result<usize, NativeMidiProcessorError> {
        if frame_count == 0 || frame_offset >= frame_count {
            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
        }
        let active: usize = self.branch_out_len.iter().sum();
        if active > output_capacity || active > self.max_output_events {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        if active > self.max_work_units {
            return Err(NativeMidiProcessorError::WorkBudgetExceeded);
        }
        Ok(active)
    }

    fn flush_active_note_offs(
        &mut self,
        frame_offset: usize,
        output: &mut MidiProcessorOutput<'_>,
    ) {
        let mut ids = [0_u64; MIDI_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut len = 0_usize;
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            for idx in 0..self.branch_out_len[b] {
                if len < ids.len() {
                    ids[len] = self.branch_out_map[b][idx].rack_id;
                    len += 1;
                }
            }
            self.branch_out_len[b] = 0;
            self.branch_routed_len[b] = 0;
            if let Some(runtime) = self.branch_runtimes[b].as_deref_mut() {
                runtime.reset();
            }
        }
        self.active_input_len = 0;
        ids[..len].sort_unstable();
        for &occurrence_id in &ids[..len] {
            let _ = output.charge_work(1);
            let _ = output.push(NativeInstrumentEvent::NoteOff {
                frame_offset,
                occurrence_id,
            });
        }
    }

    fn active_occurrence_count(&self) -> usize {
        let downstream: usize = self.branch_out_len.iter().sum();
        downstream.max(self.active_input_len)
    }

    fn is_quiescent(&self) -> bool {
        self.active_occurrence_count() == 0
            && self
                .branch_runtimes
                .iter()
                .flatten()
                .all(|runtime| runtime.is_quiescent())
    }

    fn has_pending_empty_input_work(&self) -> bool {
        self.branch_runtimes.iter().enumerate().any(|(b, slot)| {
            !self.branch_bypassed[b]
                && slot
                    .as_deref()
                    .is_some_and(|runtime| runtime.has_pending_empty_input_work())
        })
    }

    fn reset(&mut self) {
        self.active_input_len = 0;
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            self.branch_routed_len[b] = 0;
            self.branch_out_len[b] = 0;
            if let Some(runtime) = self.branch_runtimes[b].as_deref_mut() {
                runtime.reset();
            }
        }
        self.next_rack_id = GENERATED_OCCURRENCE_ID_BASE;
    }

    fn can_copy_history_from(&self, previous: &dyn MutableMidiProcessorRuntime) -> bool {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id || self.branch_ids != other.branch_ids {
            return false;
        }
        if other.active_occurrence_count() > self.max_active_occurrences {
            return false;
        }
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            if other.branch_routed_len[b] > self.max_branch_active
                || other.branch_out_len[b] > self.max_branch_active
            {
                return false;
            }
            match (&self.branch_runtimes[b], &other.branch_runtimes[b]) {
                (Some(dst), Some(src)) => {
                    if !dst.can_copy_history_from(src.as_ref()) {
                        return false;
                    }
                }
                (None, None) => {}
                _ => return false,
            }
        }
        true
    }

    fn copy_history_from(&mut self, previous: &dyn MutableMidiProcessorRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        let in_len = other.active_input_len;
        if in_len > 0 {
            self.active_inputs[..in_len].copy_from_slice(&other.active_inputs[..in_len]);
        }
        self.active_input_len = in_len;
        self.next_rack_id = other.next_rack_id;
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            let r_len = other.branch_routed_len[b];
            if r_len > 0 {
                self.branch_routed_inputs[b][..r_len]
                    .copy_from_slice(&other.branch_routed_inputs[b][..r_len]);
            }
            self.branch_routed_len[b] = r_len;
            let o_len = other.branch_out_len[b];
            if o_len > 0 {
                self.branch_out_map[b][..o_len].copy_from_slice(&other.branch_out_map[b][..o_len]);
            }
            self.branch_out_len[b] = o_len;
            if let (Some(dst), Some(src)) = (
                self.branch_runtimes[b].as_deref_mut(),
                other.branch_runtimes[b].as_deref(),
            ) {
                dst.copy_history_from(src);
            }
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>();
        for runtime in self.branch_runtimes.iter().flatten() {
            total = total.saturating_add(runtime.fixed_storage_bytes());
        }
        total
    }

    fn narrow_active_occurrence_ceiling(&mut self, max_active: usize) -> bool {
        if max_active < MIDI_RACK_BRANCH_COUNT {
            return false;
        }
        self.max_active_occurrences = self.max_active_occurrences.min(max_active);
        self.max_branch_active = self.max_active_occurrences / MIDI_RACK_BRANCH_COUNT;
        for b in 0..MIDI_RACK_BRANCH_COUNT {
            if let Some(rt) = self.branch_runtimes[b].as_deref_mut() {
                self.branch_enforces_active_cap[b] =
                    rt.narrow_active_occurrence_ceiling(self.max_branch_active);
            }
        }
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
