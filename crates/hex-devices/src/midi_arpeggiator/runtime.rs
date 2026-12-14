//! `MutableMidiProcessorRuntime` implementation for `midi_arpeggiator`.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct HeldArpNote {
    pub(super) occurrence_id: u64,
    pub(super) pitch: u8,
    pub(super) velocity: u8,
    pub(super) order_seq: u64,
}

pub(super) const EMPTY_HELD_ARP_NOTE: HeldArpNote = HeldArpNote {
    occurrence_id: 0,
    pitch: 0,
    velocity: 1,
    order_seq: 0,
};

#[derive(Clone)]
pub(super) struct ArpeggiatorMidiRuntime {
    pub(super) config: PreparedArpeggiatorMidiProcessor,
    pub(super) queue: BoundedFutureMidiQueue,
    pub(super) next_generated_id: u64,
    pub(super) next_order_seq: u64,
    pub(super) next_step_beat: Option<u64>,
    pub(super) step_index: u32,
    pub(super) held: [HeldArpNote; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES],
    pub(super) held_len: usize,
    pub(super) active_generated: [u64; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES],
    pub(super) active_generated_len: usize,
}

impl ArpeggiatorMidiRuntime {
    fn find_held(slots: &[HeldArpNote], id: u64) -> Option<usize> {
        slots.iter().position(|entry| entry.occurrence_id == id)
    }

    fn remove_held(&mut self, idx: usize) {
        self.held_len -= 1;
        self.held[idx] = self.held[self.held_len];
    }

    fn find_generated(slots: &[u64], id: u64) -> Option<usize> {
        slots.iter().position(|&slot| slot == id)
    }

    fn remove_generated(&mut self, idx: usize) {
        self.active_generated_len -= 1;
        self.active_generated[idx] = self.active_generated[self.active_generated_len];
    }

    /// Select the `(pitch, velocity)` for `self.step_index` from currently held
    /// notes under `settings`, without heap allocation.
    fn pick_step_note(&self, settings: ArpeggiatorSettings) -> Option<(u8, u8)> {
        let base_len = self.held_len;
        if base_len == 0 {
            return None;
        }
        let mut base = [EMPTY_HELD_ARP_NOTE; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES];
        base[..base_len].copy_from_slice(&self.held[..base_len]);
        match settings.style {
            ArpeggiatorStyle::Up | ArpeggiatorStyle::UpDown => {
                base[..base_len].sort_unstable_by_key(|n| (n.pitch, n.order_seq));
            }
            ArpeggiatorStyle::Down | ArpeggiatorStyle::DownUp => {
                base[..base_len].sort_unstable_by_key(|n| (u8::MAX - n.pitch, n.order_seq));
            }
            ArpeggiatorStyle::Order => {
                base[..base_len].sort_unstable_by_key(|n| n.order_seq);
            }
        }

        // Expand across `steps` repeats with `distance` semitones per repeat.
        let mut expanded = [(0_u8, 1_u8); MAX_PATTERN_CANDIDATES];
        let mut exp_len = 0_usize;
        for repeat in 0..usize::from(settings.steps) {
            let shift = (repeat as i16) * i16::from(settings.distance);
            for note in &base[..base_len] {
                let p = i16::from(note.pitch) + shift;
                if (0..=i16::from(MAX_MIDI_NOTE)).contains(&p) && exp_len < MAX_PATTERN_CANDIDATES {
                    expanded[exp_len] = (p as u8, note.velocity);
                    exp_len += 1;
                }
            }
        }
        if exp_len == 0 {
            return None;
        }

        let idx = match settings.style {
            ArpeggiatorStyle::UpDown | ArpeggiatorStyle::DownUp if exp_len >= 3 => {
                let period = 2 * (exp_len - 1);
                let pos = (self.step_index as usize) % period;
                if pos < exp_len { pos } else { period - pos }
            }
            _ => (self.step_index as usize) % exp_len,
        };
        Some(expanded[idx])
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
        if input.is_empty() {
            let step_due = if self.held_len > 0
                && let Some(step_beat) = self.next_step_beat
            {
                resolve_future_time_in_block(
                    FutureMidiTime::BeatQ32(step_beat),
                    frame_count,
                    clock,
                )?
                .is_some()
            } else {
                false
            };
            if !step_due && !self.queue.has_due_in_block(frame_count, clock)? {
                return Ok(0);
            }
        }

        let active_cap = self.config.max_active_occurrences;
        let out_cap = output_capacity.min(self.config.max_output_events);
        let mut work_units = 0_usize;

        let default_event = NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        };
        const SMALL_MERGED_CAP: usize = 32;
        let mut small_merged = [default_event; SMALL_MERGED_CAP];
        let mut large_merged_storage: Option<
            [NativeInstrumentEvent; ARPEGGIATOR_MAX_OUTPUT_EVENTS],
        > = None;
        let record_events = emit.is_some();
        let mut merged_len = 0_usize;

        let push_merged =
            |ev: NativeInstrumentEvent,
             len: &mut usize,
             small: &mut [NativeInstrumentEvent; SMALL_MERGED_CAP],
             large: &mut Option<[NativeInstrumentEvent; ARPEGGIATOR_MAX_OUTPUT_EVENTS]>|
             -> Result<(), NativeMidiProcessorError> {
                if *len >= out_cap {
                    return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
                }
                if record_events {
                    if let Some(buf) = large.as_mut() {
                        buf[*len] = ev;
                    } else if *len < SMALL_MERGED_CAP {
                        small[*len] = ev;
                    } else {
                        let buf = large.insert([default_event; ARPEGGIATOR_MAX_OUTPUT_EVENTS]);
                        buf[..SMALL_MERGED_CAP].copy_from_slice(small);
                        buf[*len] = ev;
                    }
                }
                *len += 1;
                Ok(())
            };

        let drain_due_up_to = |this: &mut Self,
                               up_to_frames: usize,
                               merged_len: &mut usize,
                               small_merged: &mut [NativeInstrumentEvent; SMALL_MERGED_CAP],
                               large_merged_storage: &mut Option<
            [NativeInstrumentEvent; ARPEGGIATOR_MAX_OUTPUT_EVENTS],
        >,
                               work_units: &mut usize|
         -> Result<(), NativeMidiProcessorError> {
            if up_to_frames == 0 || !this.queue.has_due_in_block(up_to_frames, clock)? {
                return Ok(());
            }
            let mut due_buf = [DueMidiEvent {
                frame_offset: 0,
                sequence: 0,
                kind: ScheduledMidiKind::NoteOff { occurrence_id: 1 },
            }; FUTURE_MIDI_EVENT_QUEUE_CAPACITY];
            let due_len = this.queue.drain_due(up_to_frames, clock, &mut due_buf)?;
            for &due in &due_buf[..due_len] {
                if let ScheduledMidiKind::NoteOff { occurrence_id } = due.kind {
                    let slot = Self::find_generated(
                        &this.active_generated[..this.active_generated_len],
                        occurrence_id,
                    )
                    .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                    this.remove_generated(slot);
                }
                push_merged(
                    due.into_native_event(),
                    merged_len,
                    small_merged,
                    large_merged_storage,
                )?;
                *work_units = work_units
                    .checked_add(1)
                    .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                if *work_units > this.config.max_work_units {
                    return Err(NativeMidiProcessorError::WorkBudgetExceeded);
                }
            }
            Ok(())
        };

        let mut in_idx = 0_usize;
        let mut steps_emitted = 0_usize;
        let mut min_step_offset = 0_usize;

        loop {
            let next_in_off = input.get(in_idx).map(|e| e.frame_offset());
            let next_step_off = if self.held_len > 0
                && let Some(step_beat) = self.next_step_beat
            {
                resolve_future_time_in_block(
                    FutureMidiTime::BeatQ32(step_beat),
                    frame_count,
                    clock,
                )?
                .map(|off| off.max(min_step_offset))
            } else {
                None
            };

            let consume_input = match (next_in_off, next_step_off) {
                (Some(io), Some(so)) => io <= so,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };

            if consume_input {
                let event = input[in_idx];
                in_idx += 1;
                min_step_offset = min_step_offset.max(event.frame_offset());
                let drain_end = event.frame_offset().saturating_add(1).min(frame_count);
                drain_due_up_to(
                    self,
                    drain_end,
                    &mut merged_len,
                    &mut small_merged,
                    &mut large_merged_storage,
                    &mut work_units,
                )?;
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
                        if Self::find_held(&self.held[..self.held_len], occurrence_id).is_some() {
                            return Err(NativeMidiProcessorError::DuplicateOccurrence);
                        }
                        if self.held_len >= active_cap {
                            return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                        }
                        let was_empty = self.held_len == 0;
                        let order_seq = self.next_order_seq;
                        self.next_order_seq = order_seq.wrapping_add(1);
                        self.held[self.held_len] = HeldArpNote {
                            occurrence_id,
                            pitch,
                            velocity,
                            order_seq,
                        };
                        self.held_len += 1;
                        if was_empty {
                            let settings = self.config.settings_at(automation, frame_offset);
                            if settings.retrigger == ArpeggiatorRetrigger::Note {
                                self.step_index = 0;
                            }
                            let Some(clock_ref) = clock else {
                                return Err(NativeMidiProcessorError::ClockUnavailable);
                            };
                            let now_beat = clock_ref
                                .beat_at_offset(frame_offset)
                                .ok_or(NativeMidiProcessorError::ClockUnavailable)?;
                            self.next_step_beat = Some(now_beat);
                        }
                    }
                    NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                        let slot = Self::find_held(&self.held[..self.held_len], occurrence_id)
                            .ok_or(NativeMidiProcessorError::OrphanedNoteOff)?;
                        self.remove_held(slot);
                        if self.held_len == 0 {
                            self.next_step_beat = None;
                        }
                    }
                    NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                    | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                    | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                        if Self::find_held(&self.held[..self.held_len], occurrence_id.get())
                            .is_none()
                        {
                            return Err(NativeMidiProcessorError::InvalidInputEventBatch);
                        }
                    }
                    NativeInstrumentEvent::Expression { .. }
                    | NativeInstrumentEvent::ControlChange { .. }
                    | NativeInstrumentEvent::PitchBend { .. } => {
                        push_merged(
                            event,
                            &mut merged_len,
                            &mut small_merged,
                            &mut large_merged_storage,
                        )?;
                        work_units = work_units
                            .checked_add(1)
                            .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                    }
                }
            } else if let (Some(step_off), Some(step_beat)) = (next_step_off, self.next_step_beat) {
                min_step_offset = min_step_offset.max(step_off);
                let drain_end = step_off.saturating_add(1).min(frame_count);
                drain_due_up_to(
                    self,
                    drain_end,
                    &mut merged_len,
                    &mut small_merged,
                    &mut large_merged_storage,
                    &mut work_units,
                )?;
                if steps_emitted >= MAX_GENERATED_STEPS_PER_BLOCK {
                    return Err(NativeMidiProcessorError::WorkBudgetExceeded);
                }
                steps_emitted += 1;
                work_units = work_units
                    .checked_add(2)
                    .ok_or(NativeMidiProcessorError::WorkBudgetExceeded)?;
                let settings = self.config.settings_at(automation, step_off);
                if let Some((pitch, velocity)) = self.pick_step_note(settings) {
                    let gate_due = step_beat
                        .checked_add(settings.gate_beats_q32())
                        .ok_or(NativeMidiProcessorError::FutureEventHorizonExceeded)?;
                    let gen_id = self.next_generated_id;
                    self.next_generated_id = gen_id
                        .checked_add(1)
                        .ok_or(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded)?;
                    if self.active_generated_len >= active_cap {
                        return Err(NativeMidiProcessorError::ActiveOccurrenceCapacityExceeded);
                    }
                    if merged_len >= out_cap {
                        return Err(NativeMidiProcessorError::OutputEventCapacityExceeded);
                    }
                    self.queue.schedule(
                        FutureMidiTime::BeatQ32(gate_due),
                        ScheduledMidiKind::NoteOff {
                            occurrence_id: gen_id,
                        },
                        clock,
                    )?;
                    self.active_generated[self.active_generated_len] = gen_id;
                    self.active_generated_len += 1;
                    push_merged(
                        NativeInstrumentEvent::NoteOn {
                            frame_offset: step_off,
                            occurrence_id: gen_id,
                            pitch,
                            velocity,
                        },
                        &mut merged_len,
                        &mut small_merged,
                        &mut large_merged_storage,
                    )?;
                }
                self.step_index = self.step_index.wrapping_add(1);
                let next_beat = step_beat
                    .checked_add(settings.step_beats_q32())
                    .ok_or(NativeMidiProcessorError::FutureEventHorizonExceeded)?;
                self.next_step_beat = Some(next_beat);
            }

            if work_units > self.config.max_work_units {
                return Err(NativeMidiProcessorError::WorkBudgetExceeded);
            }
        }

        // Drain any remaining scheduled generated NoteOffs due inside `[0, frame_count)`.
        drain_due_up_to(
            self,
            frame_count,
            &mut merged_len,
            &mut small_merged,
            &mut large_merged_storage,
            &mut work_units,
        )?;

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

impl MutableMidiProcessorRuntime for ArpeggiatorMidiRuntime {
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
        if input.is_empty() {
            let step_due = if self.held_len > 0
                && let Some(step_beat) = self.next_step_beat
            {
                resolve_future_time_in_block(
                    FutureMidiTime::BeatQ32(step_beat),
                    frame_count,
                    clock,
                )?
                .is_some()
            } else {
                false
            };
            if !step_due && !self.queue.has_due_in_block(frame_count, clock)? {
                return Ok(0);
            }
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
        let mut ids = [0_u64; ARPEGGIATOR_MAX_ACTIVE_OCCURRENCES];
        if len > 0 {
            ids[..len].copy_from_slice(&self.active_generated[..len]);
        }
        self.active_generated_len = 0;
        self.held_len = 0;
        self.next_step_beat = None;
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
        self.held_len.max(self.active_generated_len)
    }

    fn is_quiescent(&self) -> bool {
        self.held_len == 0 && self.active_generated_len == 0 && self.queue.is_empty()
    }

    fn reset(&mut self) {
        self.held_len = 0;
        self.active_generated_len = 0;
        self.queue.reset();
        self.next_step_beat = None;
        self.step_index = 0;
        self.next_order_seq = 1;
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
        let held_len = other.held_len;
        if held_len > 0 {
            self.held[..held_len].copy_from_slice(&other.held[..held_len]);
        }
        self.held_len = held_len;
        let gen_len = other.active_generated_len;
        if gen_len > 0 {
            self.active_generated[..gen_len].copy_from_slice(&other.active_generated[..gen_len]);
        }
        self.active_generated_len = gen_len;
        self.queue.copy_from(&other.queue);
        self.next_step_beat = other.next_step_beat;
        self.step_index = other.step_index;
        self.next_order_seq = other.next_order_seq;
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
