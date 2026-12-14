//! `MutableMidiProcessorRuntime` implementation for `midi_note_length`.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackedInputNote {
    pub(super) occurrence_id: u64,
    pub(super) pitch: u8,
    pub(super) velocity: u8,
}

pub(super) const EMPTY_INPUT_NOTE: TrackedInputNote = TrackedInputNote {
    occurrence_id: 0,
    pitch: 0,
    velocity: 1,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackedGeneratedNote {
    pub(super) occurrence_id: u64,
    pub(super) pitch: u8,
}

pub(super) const EMPTY_GENERATED_NOTE: TrackedGeneratedNote = TrackedGeneratedNote {
    occurrence_id: 0,
    pitch: 0,
};

#[derive(Clone)]
pub(super) struct NoteLengthMidiRuntime {
    pub(super) config: PreparedNoteLengthMidiProcessor,
    pub(super) queue: BoundedFutureMidiQueue,
    pub(super) next_generated_id: u64,
    pub(super) active_inputs: [TrackedInputNote; NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_inputs_len: usize,
    pub(super) active_generated: [TrackedGeneratedNote; NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_generated_len: usize,
}

const NOTE_LENGTH_SMALL_MERGED_CAP: usize = 32;

struct EmitBatch<'a> {
    small: &'a mut [NativeInstrumentEvent; NOTE_LENGTH_SMALL_MERGED_CAP],
    large: &'a mut Option<[NativeInstrumentEvent; NOTE_LENGTH_MAX_OUTPUT_EVENTS]>,
    len: &'a mut usize,
    cap: usize,
    record_events: bool,
    work_units: &'a mut usize,
}

impl EmitBatch<'_> {
    fn push(&mut self, event: NativeInstrumentEvent) -> Result<(), NativeMidiProcessorError> {
        if *self.len >= self.cap {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        if self.record_events {
            if let Some(buf) = self.large.as_mut() {
                buf[*self.len] = event;
            } else if *self.len < NOTE_LENGTH_SMALL_MERGED_CAP {
                self.small[*self.len] = event;
            } else {
                let default_event = NativeInstrumentEvent::NoteOff {
                    frame_offset: 0,
                    occurrence_id: 1,
                };
                let buf = self
                    .large
                    .insert([default_event; NOTE_LENGTH_MAX_OUTPUT_EVENTS]);
                buf[..NOTE_LENGTH_SMALL_MERGED_CAP].copy_from_slice(self.small);
                buf[*self.len] = event;
            }
        }
        *self.len += 1;
        Ok(())
    }
}

impl NoteLengthMidiRuntime {
    fn find_input(slots: &[TrackedInputNote], id: u64) -> Option<usize> {
        slots.iter().position(|entry| entry.occurrence_id == id)
    }

    fn remove_input(&mut self, idx: usize) -> TrackedInputNote {
        let removed = self.active_inputs[idx];
        self.active_inputs_len -= 1;
        self.active_inputs[idx] = self.active_inputs[self.active_inputs_len];
        removed
    }

    fn find_generated(slots: &[TrackedGeneratedNote], id: u64) -> Option<usize> {
        slots.iter().position(|entry| entry.occurrence_id == id)
    }

    fn remove_generated(&mut self, idx: usize) {
        self.active_generated_len -= 1;
        self.active_generated[idx] = self.active_generated[self.active_generated_len];
    }

    fn compute_due(
        settings: NoteLengthSettings,
        sample_rate: u32,
        frame_offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<FutureMidiTime, NativeMidiProcessorError> {
        let Some(clock_ref) = clock else {
            return Err(NativeMidiProcessorError::ClockUnavailable);
        };
        match settings.mode {
            NoteLengthMode::Sync => {
                let now = clock_ref
                    .beat_at_offset(frame_offset)
                    .ok_or(NativeMidiProcessorError::ClockUnavailable)?;
                let due = now
                    .checked_add(settings.sync_duration_beats_q32())
                    .ok_or(NativeMidiProcessorError::FutureEventHorizonExceeded)?;
                Ok(FutureMidiTime::BeatQ32(due))
            }
            NoteLengthMode::Time => {
                let now = clock_ref
                    .performance_frame_at_offset(frame_offset)
                    .ok_or(NativeMidiProcessorError::ClockUnavailable)?;
                let due = now
                    .checked_add(settings.time_duration_frames(sample_rate))
                    .ok_or(NativeMidiProcessorError::FutureEventHorizonExceeded)?;
                Ok(FutureMidiTime::PerformanceFrame(due))
            }
        }
    }

    fn trigger_generated_note(
        &mut self,
        settings: NoteLengthSettings,
        frame_offset: usize,
        pitch: u8,
        velocity: u8,
        clock: Option<&dyn NativeInstrumentClock>,
        batch: &mut EmitBatch<'_>,
    ) -> Result<(), NativeMidiProcessorError> {
        let active_cap = self.config.max_active_occurrences;
        if settings.retrigger == NoteLengthRetrigger::Cut {
            let mut idx = 0_usize;
            while idx < self.active_generated_len {
                let existing = self.active_generated[idx];
                if existing.pitch == pitch {
                    self.remove_generated(idx);
                    let _ = self.queue.cancel_occurrence(existing.occurrence_id);
                    batch.push(NativeInstrumentEvent::NoteOff {
                        frame_offset,
                        occurrence_id: existing.occurrence_id,
                    })?;
                    *batch.work_units = batch
                        .work_units
                        .checked_add(1)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                } else {
                    idx += 1;
                }
            }
        }
        let due = Self::compute_due(settings, self.config.sample_rate, frame_offset, clock)?;
        let gen_id = self.next_generated_id;
        self.next_generated_id = gen_id
            .checked_add(1)
            .ok_or(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded)?;
        if self.active_generated_len >= active_cap {
            return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
        }
        if *batch.len >= batch.cap {
            return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
        }
        // Schedule paired NoteOff BEFORE committing active_generated so capacity refusal is atomic.
        self.queue.schedule(
            due,
            ScheduledMidiKind::NoteOff {
                occurrence_id: gen_id,
            },
            clock,
        )?;
        self.active_generated[self.active_generated_len] = TrackedGeneratedNote {
            occurrence_id: gen_id,
            pitch,
        };
        self.active_generated_len += 1;
        batch.push(NativeInstrumentEvent::NoteOn {
            frame_offset,
            occurrence_id: gen_id,
            pitch,
            velocity,
        })?;
        *batch.work_units = batch
            .work_units
            .checked_add(2)
            .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
        Ok(())
    }

    fn sort_and_emit(
        merged: &mut [NativeInstrumentEvent],
        work_units: usize,
        sink: &mut MidiProcessorOutput<'_>,
    ) {
        hex_lattice::midi_processor::sort_native_midi_events(merged);
        let _ = sink.charge_work(work_units);
        for &ev in merged.iter() {
            let _ = sink.push(ev);
        }
    }

    fn drain_due_up_to(
        &mut self,
        up_to_frames: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        batch: &mut EmitBatch<'_>,
    ) -> Result<(), NativeMidiProcessorError> {
        if up_to_frames == 0 || !self.queue.has_due_in_block(up_to_frames, clock)? {
            return Ok(());
        }
        let mut due_buf = [DueMidiEvent {
            frame_offset: 0,
            sequence: 0,
            kind: ScheduledMidiKind::NoteOff { occurrence_id: 1 },
        }; FUTURE_MIDI_EVENT_QUEUE_CAPACITY];
        let due_len = self.queue.drain_due(up_to_frames, clock, &mut due_buf)?;
        for &due in &due_buf[..due_len] {
            if let ScheduledMidiKind::NoteOff { occurrence_id } = due.kind {
                let slot = Self::find_generated(
                    &self.active_generated[..self.active_generated_len],
                    occurrence_id,
                )
                .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                self.remove_generated(slot);
            }
            batch.push(due.into_native_event())?;
            *batch.work_units = batch
                .work_units
                .checked_add(1)
                .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
            if *batch.work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
        }
        Ok(())
    }

    fn run_block_in_place(
        &mut self,
        input: &[NativeInstrumentEvent],
        frame_count: usize,
        output_capacity: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        emit: Option<&mut MidiProcessorOutput<'_>>,
    ) -> Result<usize, NativeMidiProcessorError> {
        if frame_count == 0 {
            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
        }
        if input.len() > self.config.max_input_events {
            return Err(NativeMidiProcessorError::InputEventCapacityExceeded);
        }
        if input.is_empty() && !self.queue.has_due_in_block(frame_count, clock)? {
            return Ok(0);
        }

        let active_cap = self.config.max_active_occurrences;
        let out_cap = output_capacity.min(self.config.max_output_events);
        let mut work_units = 0_usize;

        let default_event = NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        };
        let mut small_merged = [default_event; NOTE_LENGTH_SMALL_MERGED_CAP];
        let mut large_merged_storage: Option<
            [NativeInstrumentEvent; NOTE_LENGTH_MAX_OUTPUT_EVENTS],
        > = None;
        let record_events = emit.is_some();
        let mut merged_len = 0_usize;

        for &event in input {
            let drain_end = event.frame_offset().saturating_add(1).min(frame_count);
            {
                let mut batch = EmitBatch {
                    small: &mut small_merged,
                    large: &mut large_merged_storage,
                    len: &mut merged_len,
                    cap: out_cap,
                    record_events,
                    work_units: &mut work_units,
                };
                self.drain_due_up_to(drain_end, clock, &mut batch)?;
            }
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
                    if Self::find_input(
                        &self.active_inputs[..self.active_inputs_len],
                        occurrence_id,
                    )
                    .is_some()
                    {
                        return Err(NativeMidiProcessorError::DuplicateOccurrence);
                    }
                    if self.active_inputs_len >= active_cap {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    self.active_inputs[self.active_inputs_len] = TrackedInputNote {
                        occurrence_id,
                        pitch,
                        velocity,
                    };
                    self.active_inputs_len += 1;
                    let settings = self.config.settings_at(automation, frame_offset);
                    if settings.trigger == NoteLengthTrigger::NoteOn {
                        let mut batch = EmitBatch {
                            small: &mut small_merged,
                            large: &mut large_merged_storage,
                            len: &mut merged_len,
                            cap: out_cap,
                            record_events,
                            work_units: &mut work_units,
                        };
                        self.trigger_generated_note(
                            settings,
                            frame_offset,
                            pitch,
                            velocity,
                            clock,
                            &mut batch,
                        )?;
                    }
                }
                NativeInstrumentEvent::NoteOff {
                    frame_offset,
                    occurrence_id,
                } => {
                    let slot = Self::find_input(
                        &self.active_inputs[..self.active_inputs_len],
                        occurrence_id,
                    )
                    .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                    let tracked = self.remove_input(slot);
                    let settings = self.config.settings_at(automation, frame_offset);
                    if settings.trigger == NoteLengthTrigger::NoteOff {
                        let mut batch = EmitBatch {
                            small: &mut small_merged,
                            large: &mut large_merged_storage,
                            len: &mut merged_len,
                            cap: out_cap,
                            record_events,
                            work_units: &mut work_units,
                        };
                        self.trigger_generated_note(
                            settings,
                            frame_offset,
                            tracked.pitch,
                            tracked.velocity,
                            clock,
                            &mut batch,
                        )?;
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_input(
                        &self.active_inputs[..self.active_inputs_len],
                        occurrence_id.get(),
                    )
                    .is_none()
                    {
                        return Err(NativeMidiProcessorError::InvalidInputEventBatch);
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    let mut batch = EmitBatch {
                        small: &mut small_merged,
                        large: &mut large_merged_storage,
                        len: &mut merged_len,
                        cap: out_cap,
                        record_events,
                        work_units: &mut work_units,
                    };
                    batch.push(event)?;
                    work_units = work_units
                        .checked_add(1)
                        .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                }
            }
            if work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
        }

        // Drain any remaining scheduled generated NoteOffs due inside [0, frame_count).
        {
            let mut batch = EmitBatch {
                small: &mut small_merged,
                large: &mut large_merged_storage,
                len: &mut merged_len,
                cap: out_cap,
                record_events,
                work_units: &mut work_units,
            };
            self.drain_due_up_to(frame_count, clock, &mut batch)?;
        }

        if let Some(sink) = emit {
            if let Some(buf) = large_merged_storage.as_mut() {
                Self::sort_and_emit(&mut buf[..merged_len], work_units, sink);
            } else {
                Self::sort_and_emit(&mut small_merged[..merged_len], work_units, sink);
            }
        }
        Ok(merged_len)
    }
}

impl MutableMidiProcessorRuntime for NoteLengthMidiRuntime {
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
        automation: Option<&dyn NativeParameterAutomation>,
    ) -> Result<usize, NativeMidiProcessorError> {
        if frame_count == 0 {
            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
        }
        if input.len() > self.config.max_input_events {
            return Err(NativeMidiProcessorError::InputEventCapacityExceeded);
        }
        if input.is_empty() && !self.queue.has_due_in_block(frame_count, clock)? {
            return Ok(0);
        }
        let mut sim = self.clone();
        sim.run_block_in_place(input, frame_count, output_capacity, clock, automation, None)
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
        automation: Option<&dyn NativeParameterAutomation>,
    ) {
        let cap = output.remaining_capacity();
        let _ = self.run_block_in_place(input, frame_count, cap, clock, automation, Some(output));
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
        let active = self.active_generated_len;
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
        let len = self.active_generated_len;
        let mut ids = [0_u64; NOTE_LENGTH_MAX_ACTIVE_OCCURRENCES];
        for (dst, entry) in ids[..len].iter_mut().zip(&self.active_generated[..len]) {
            *dst = entry.occurrence_id;
        }
        self.active_generated_len = 0;
        self.active_inputs_len = 0;
        self.queue.reset();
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
        self.active_inputs_len.max(self.active_generated_len)
    }

    fn is_quiescent(&self) -> bool {
        self.active_inputs_len == 0 && self.active_generated_len == 0 && self.queue.is_empty()
    }

    fn reset(&mut self) {
        self.active_inputs_len = 0;
        self.active_generated_len = 0;
        self.queue.reset();
        self.next_generated_id = GENERATED_OCCURRENCE_ID_BASE;
    }

    fn can_copy_history_from(&self, previous: &dyn MutableMidiProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| {
                other.config.sample_rate == self.config.sample_rate
                    && other.active_occurrence_count() <= self.config.max_active_occurrences
                    && other.queue.pending_count() <= self.queue.capacity()
            })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableMidiProcessorRuntime) {
        if !self.can_copy_history_from(previous) {
            return;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        let in_len = other.active_inputs_len;
        if in_len > 0 {
            self.active_inputs[..in_len].copy_from_slice(&other.active_inputs[..in_len]);
        }
        self.active_inputs_len = in_len;
        let gen_len = other.active_generated_len;
        if gen_len > 0 {
            self.active_generated[..gen_len].copy_from_slice(&other.active_generated[..gen_len]);
        }
        self.active_generated_len = gen_len;
        self.queue.copy_from(&other.queue);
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
