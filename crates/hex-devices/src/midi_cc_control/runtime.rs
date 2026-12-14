//! `MutableMidiProcessorRuntime` implementation for `midi_cc_control`.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EmittedLaneState {
    pub(super) cc: u8,
    pub(super) value: u8,
}

#[derive(Clone)]
pub(super) struct CcControlMidiRuntime {
    pub(super) config: PreparedCcControlMidiProcessor,
    pub(super) last_emitted: [Option<EmittedLaneState>; CC_SLOT_COUNT],
    pub(super) active: [u64; CC_CONTROL_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_len: usize,
}

impl CcControlMidiRuntime {
    fn find_slot(slots: &[u64], occurrence_id: u64) -> Option<usize> {
        slots.iter().position(|&slot| slot == occurrence_id)
    }

    fn remove_slot(slots: &mut [u64], len: &mut usize, idx: usize) {
        *len -= 1;
        slots[idx] = slots[*len];
    }

    /// Compute the next CC value to emit for `lane_index`, if any, applying the
    /// explicit per-block `slew` step ceiling.
    fn next_lane_emission(
        &self,
        settings: CcControlSettings,
        lane_index: usize,
    ) -> Option<(u8, u8)> {
        if settings.conflict == CcConflictPolicy::Block {
            return None;
        }
        let lane = settings.lanes[lane_index];
        if !lane.enabled {
            return None;
        }
        let target = lane.target_value();
        let slew = settings.slew;
        match self.last_emitted[lane_index] {
            Some(prev) if prev.cc == lane.cc && prev.value == target => None,
            Some(prev) if prev.cc == lane.cc && slew > 0 => {
                let next = if target > prev.value {
                    prev.value.saturating_add(slew).min(target)
                } else {
                    prev.value.saturating_sub(slew).max(target)
                };
                Some((lane.cc, next))
            }
            _ => Some((lane.cc, target)),
        }
    }
}

impl MutableMidiProcessorRuntime for CcControlMidiRuntime {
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
        _clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
    ) -> Result<usize, NativeMidiProcessorError> {
        if frame_count == 0 {
            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
        }
        if input.len() > self.config.max_input_events {
            return Err(NativeMidiProcessorError::InputEventCapacityExceeded);
        }
        let mut output_count = 0_usize;
        let mut work_units = 0_usize;
        let block_start_settings = self.config.settings_at(automation, 0);

        for lane_index in 0..CC_SLOT_COUNT {
            work_units = work_units
                .checked_add(1)
                .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            if self
                .next_lane_emission(block_start_settings, lane_index)
                .is_some()
            {
                output_count = output_count
                    .checked_add(1)
                    .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                work_units = work_units
                    .checked_add(1)
                    .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            }
        }

        if input.is_empty() {
            if output_count > output_capacity || output_count > self.config.max_output_events {
                return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
            }
            if work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
            return Ok(output_count);
        }

        let active_cap = self.config.max_active_occurrences;
        let mut simulated = [0_u64; CC_CONTROL_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.active_len;
        if sim_len > 0 {
            simulated[..sim_len].copy_from_slice(&self.active[..sim_len]);
        }

        for &event in input {
            work_units = work_units
                .checked_add(1)
                .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            let emit = match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                    if Self::find_slot(&simulated[..sim_len], occurrence_id).is_some() {
                        return Err(NativeMidiProcessorError::DuplicateOccurrence);
                    }
                    if sim_len >= active_cap {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    simulated[sim_len] = occurrence_id;
                    sim_len += 1;
                    true
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let slot = Self::find_slot(&simulated[..sim_len], occurrence_id)
                        .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                    Self::remove_slot(&mut simulated, &mut sim_len, slot);
                    true
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_slot(&simulated[..sim_len], occurrence_id.get()).is_none() {
                        return Err(NativeMidiProcessorError::InvalidInputEventBatch);
                    }
                    true
                }
                NativeInstrumentEvent::ControlChange {
                    frame_offset,
                    cc,
                    value,
                } => {
                    if cc > MAX_MIDI_VALUE || value > MAX_MIDI_VALUE {
                        return Err(NativeMidiProcessorError::InvalidEventPayload);
                    }
                    !self
                        .config
                        .settings_at(automation, frame_offset)
                        .suppresses_incoming_cc(cc)
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::PitchBend { .. } => true,
            };
            if emit {
                output_count = output_count
                    .checked_add(1)
                    .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                work_units = work_units
                    .checked_add(1)
                    .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            }
            if output_count > output_capacity || output_count > self.config.max_output_events {
                return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
            }
            if work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
        }
        if output_count > output_capacity || output_count > self.config.max_output_events {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        if work_units > self.config.max_work_units {
            return Err(NativeMidiProcessorError::WorkBudgetExceeded);
        }
        Ok(output_count)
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
        _frame_count: usize,
        output: &mut MidiProcessorOutput<'_>,
        _clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
    ) {
        let block_start_settings = self.config.settings_at(automation, 0);
        // Emit any lane CC updates at frame_offset 0 ahead of same-offset NoteOn events.
        for lane_index in 0..CC_SLOT_COUNT {
            let _ = output.charge_work(1);
            if let Some((cc, value)) = self.next_lane_emission(block_start_settings, lane_index) {
                self.last_emitted[lane_index] = Some(EmittedLaneState { cc, value });
                let _ = output.charge_work(1);
                let _ = output.push(NativeInstrumentEvent::ControlChange {
                    frame_offset: 0,
                    cc,
                    value,
                });
            }
        }
        if input.is_empty() {
            return;
        }

        let active_cap = self.config.max_active_occurrences;
        for &event in input {
            let _ = output.charge_work(1);
            let emit = match event {
                NativeInstrumentEvent::NoteOn { occurrence_id, .. } => {
                    if self.active_len < active_cap {
                        self.active[self.active_len] = occurrence_id;
                        self.active_len += 1;
                    }
                    true
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) =
                        Self::find_slot(&self.active[..self.active_len], occurrence_id)
                    {
                        Self::remove_slot(&mut self.active, &mut self.active_len, slot);
                    }
                    true
                }
                NativeInstrumentEvent::ControlChange {
                    frame_offset, cc, ..
                } => !self
                    .config
                    .settings_at(automation, frame_offset)
                    .suppresses_incoming_cc(cc),
                _ => true,
            };
            if emit {
                let _ = output.charge_work(1);
                let _ = output.push(event);
            }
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
        let active = self.active_len;
        if active > output_capacity || active > self.config.max_output_events {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        if active > self.config.max_work_units {
            return Err(NativeMidiProcessorError::WorkBudgetExceeded);
        }
        Ok(active)
    }

    fn flush_active_note_offs(
        &mut self,
        frame_offset: usize,
        output: &mut MidiProcessorOutput<'_>,
    ) {
        let len = self.active_len;
        let mut ids = [0_u64; CC_CONTROL_MAX_ACTIVE_OCCURRENCES];
        if len > 0 {
            ids[..len].copy_from_slice(&self.active[..len]);
        }
        self.active_len = 0;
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
        self.active_len
    }

    fn has_pending_empty_input_work(&self) -> bool {
        (0..CC_SLOT_COUNT).any(|lane_index| {
            self.next_lane_emission(self.config.settings, lane_index)
                .is_some()
        })
    }

    fn reset(&mut self) {
        self.active_len = 0;
        self.last_emitted = [None; CC_SLOT_COUNT];
    }

    fn can_copy_history_from(&self, previous: &dyn MutableMidiProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| {
                other.active_occurrence_count() <= self.config.max_active_occurrences
            })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableMidiProcessorRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        let len = other.active_len.min(self.config.max_active_occurrences);
        if len > 0 {
            self.active[..len].copy_from_slice(&other.active[..len]);
        }
        self.active_len = len;
        self.last_emitted = other.last_emitted;
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn narrow_active_occurrence_ceiling(&mut self, max_active: usize) -> bool {
        if max_active == 0 {
            return false;
        }
        self.config.max_active_occurrences = self.config.max_active_occurrences.min(max_active);
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
