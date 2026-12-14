//! `MutableMidiProcessorRuntime` implementation for `midi_chord`.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackedChordOccurrence {
    pub(super) source_id: u64,
    pub(super) generated: [u64; MAX_CHORD_VOICES],
    pub(super) generated_len: u8,
}

pub(super) const EMPTY_CHORD_OCCURRENCE: TrackedChordOccurrence = TrackedChordOccurrence {
    source_id: 0,
    generated: [0; MAX_CHORD_VOICES],
    generated_len: 0,
};

#[derive(Clone)]
pub(super) struct ChordMidiRuntime {
    pub(super) config: PreparedChordMidiProcessor,
    pub(super) active: [TrackedChordOccurrence; CHORD_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_len: usize,
    pub(super) active_voices: usize,
    pub(super) next_generated_id: u64,
}

impl ChordMidiRuntime {
    fn find_slot(slots: &[TrackedChordOccurrence], source_id: u64) -> Option<usize> {
        slots.iter().position(|entry| entry.source_id == source_id)
    }

    fn remove_slot(
        slots: &mut [TrackedChordOccurrence],
        len: &mut usize,
        idx: usize,
    ) -> TrackedChordOccurrence {
        let removed = slots[idx];
        *len -= 1;
        slots[idx] = slots[*len];
        removed
    }
}

impl MutableMidiProcessorRuntime for ChordMidiRuntime {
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
        if input.is_empty() {
            return Ok(0);
        }
        let mut simulated = [EMPTY_CHORD_OCCURRENCE; CHORD_MAX_ACTIVE_OCCURRENCES];
        let mut sim_len = self.active_len;
        if sim_len > 0 {
            simulated[..sim_len].copy_from_slice(&self.active[..sim_len]);
        }
        let mut active_voices = self.active_voices;
        let mut next_gen = self.next_generated_id;
        let mut output_count = 0_usize;
        let mut work_units = 0_usize;

        for &event in input {
            work_units = work_units
                .checked_add(1)
                .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            match event {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => {
                    if Self::find_slot(&simulated[..sim_len], occurrence_id).is_some() {
                        return Err(NativeMidiProcessorError::DuplicateOccurrence);
                    }
                    if sim_len >= CHORD_MAX_ACTIVE_OCCURRENCES {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    let (_, count) = self
                        .config
                        .settings_at(automation, frame_offset)
                        .expand_note(pitch, velocity);
                    let new_total = active_voices
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded)?;
                    if new_total > self.config.max_active_occurrences {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    next_gen = next_gen
                        .checked_add(count as u64)
                        .ok_or(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded)?;
                    simulated[sim_len] = TrackedChordOccurrence {
                        source_id: occurrence_id,
                        generated: [0; MAX_CHORD_VOICES],
                        generated_len: count as u8,
                    };
                    sim_len += 1;
                    active_voices = new_total;
                    output_count = output_count
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                    work_units = work_units
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let slot = Self::find_slot(&simulated[..sim_len], occurrence_id)
                        .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                    let entry = Self::remove_slot(&mut simulated, &mut sim_len, slot);
                    let count = usize::from(entry.generated_len);
                    active_voices = active_voices.saturating_sub(count);
                    output_count = output_count
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                    work_units = work_units
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    let slot = Self::find_slot(&simulated[..sim_len], occurrence_id.get())
                        .ok_or(NativeMidiProcessorError::InvalidInputEventBatch)?;
                    let entry = simulated[slot];
                    let count = usize::from(entry.generated_len);
                    output_count = output_count
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                    work_units = work_units
                        .checked_add(count)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    output_count = output_count
                        .checked_add(1)
                        .ok_or(NativeMidiProcessorError::OutputEventCapacityExceeded)?;
                    work_units = work_units
                        .checked_add(1)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                }
            }
            if output_count > output_capacity || output_count > self.config.max_output_events {
                return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
            }
            if work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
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
        if input.is_empty() {
            return;
        }
        for &event in input {
            let _ = output.charge_work(1);
            match event {
                NativeInstrumentEvent::NoteOn {
                    frame_offset,
                    occurrence_id,
                    pitch,
                    velocity,
                } => {
                    let (voices, count) = self
                        .config
                        .settings_at(automation, frame_offset)
                        .expand_note(pitch, velocity);
                    let mut generated = [0_u64; MAX_CHORD_VOICES];
                    for (slot, &(voice_pitch, voice_vel)) in voices[..count].iter().enumerate() {
                        let gen_id = self.next_generated_id;
                        self.next_generated_id = self.next_generated_id.saturating_add(1);
                        generated[slot] = gen_id;
                        let _ = output.charge_work(1);
                        let _ = output.push(NativeInstrumentEvent::NoteOn {
                            frame_offset,
                            occurrence_id: gen_id,
                            pitch: voice_pitch,
                            velocity: voice_vel,
                        });
                    }
                    if self.active_len < CHORD_MAX_ACTIVE_OCCURRENCES {
                        self.active[self.active_len] = TrackedChordOccurrence {
                            source_id: occurrence_id,
                            generated,
                            generated_len: count as u8,
                        };
                        self.active_len += 1;
                        self.active_voices = self.active_voices.saturating_add(count);
                    }
                }
                NativeInstrumentEvent::NoteOff {
                    frame_offset,
                    occurrence_id,
                } => {
                    if let Some(slot) =
                        Self::find_slot(&self.active[..self.active_len], occurrence_id)
                    {
                        let entry = Self::remove_slot(&mut self.active, &mut self.active_len, slot);
                        let count = usize::from(entry.generated_len);
                        self.active_voices = self.active_voices.saturating_sub(count);
                        for &gen_id in &entry.generated[..count] {
                            let _ = output.charge_work(1);
                            let _ = output.push(NativeInstrumentEvent::NoteOff {
                                frame_offset,
                                occurrence_id: gen_id,
                            });
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure {
                    frame_offset,
                    occurrence_id,
                    value,
                } => {
                    if let Some(slot) =
                        Self::find_slot(&self.active[..self.active_len], occurrence_id.get())
                    {
                        let entry = self.active[slot];
                        for &gen_id in &entry.generated[..usize::from(entry.generated_len)] {
                            if let Some(id) = NonZeroU64::new(gen_id) {
                                let _ = output.charge_work(1);
                                let _ = output.push(NativeInstrumentEvent::NotePressure {
                                    frame_offset,
                                    occurrence_id: id,
                                    value,
                                });
                            }
                        }
                    }
                }
                NativeInstrumentEvent::NotePitchBend {
                    frame_offset,
                    occurrence_id,
                    cents,
                } => {
                    if let Some(slot) =
                        Self::find_slot(&self.active[..self.active_len], occurrence_id.get())
                    {
                        let entry = self.active[slot];
                        for &gen_id in &entry.generated[..usize::from(entry.generated_len)] {
                            if let Some(id) = NonZeroU64::new(gen_id) {
                                let _ = output.charge_work(1);
                                let _ = output.push(NativeInstrumentEvent::NotePitchBend {
                                    frame_offset,
                                    occurrence_id: id,
                                    cents,
                                });
                            }
                        }
                    }
                }
                NativeInstrumentEvent::NoteTimbre {
                    frame_offset,
                    occurrence_id,
                    value,
                } => {
                    if let Some(slot) =
                        Self::find_slot(&self.active[..self.active_len], occurrence_id.get())
                    {
                        let entry = self.active[slot];
                        for &gen_id in &entry.generated[..usize::from(entry.generated_len)] {
                            if let Some(id) = NonZeroU64::new(gen_id) {
                                let _ = output.charge_work(1);
                                let _ = output.push(NativeInstrumentEvent::NoteTimbre {
                                    frame_offset,
                                    occurrence_id: id,
                                    value,
                                });
                            }
                        }
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    let _ = output.charge_work(1);
                    let _ = output.push(event);
                }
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
        let emitted = self.active_voices;
        if emitted > output_capacity || emitted > self.config.max_output_events {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        if emitted > self.config.max_work_units {
            return Err(NativeMidiProcessorError::WorkBudgetExceeded);
        }
        Ok(emitted)
    }

    fn flush_active_note_offs(
        &mut self,
        frame_offset: usize,
        output: &mut MidiProcessorOutput<'_>,
    ) {
        let mut ids = [0_u64; CHORD_MAX_ACTIVE_OCCURRENCES];
        let mut len = 0_usize;
        for entry in &self.active[..self.active_len] {
            for &gen_id in &entry.generated[..usize::from(entry.generated_len)] {
                if len < ids.len() {
                    ids[len] = gen_id;
                    len += 1;
                }
            }
        }
        self.active_len = 0;
        self.active_voices = 0;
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
        self.active_voices
    }

    fn reset(&mut self) {
        self.active_len = 0;
        self.active_voices = 0;
        self.next_generated_id = GENERATED_OCCURRENCE_BASE;
    }

    /// Already-held chords retain their exact generated downstream occurrence IDs
    /// so editing intervals or velocity scales mid-note releases every sounding
    /// voice cleanly while new notes adopt the updated chord voicing.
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
        let len = other.active_len;
        if len > 0 {
            self.active[..len].copy_from_slice(&other.active[..len]);
        }
        self.active_len = len;
        self.active_voices = other.active_voices;
        self.next_generated_id = other.next_generated_id;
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
