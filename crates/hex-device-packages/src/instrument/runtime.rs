//! Real-time installed instrument runtime: zero-allocation block processing,
//! parameter automation, RT-safe reset, and history transfer without state I/O.

use crate::shared::*;
use crate::*;
use hex_lattice_contract::package_abi::{
    AbiDenseNotes, AbiGainBatch, AbiNoteIdentities, CAP_DENSE_NOTES, CAP_OCCURRENCE_GAINS,
    CAP_VOICE_IDENTITIES, MAX_VOICE_IDENTITIES,
};
use hex_lattice_contract::package_abi::{AbiInstrumentClock, CAP_INSTRUMENT_CLOCK};

#[inline(never)]
fn instrument_clock(
    clock: Option<&dyn NativeInstrumentClock>,
    start: usize,
    frames: usize,
) -> AbiInstrumentClock {
    let mut timing = AbiInstrumentClock {
        frames: frames as u32,
        transport: 0,
        beats: [u64::MAX; PACKAGE_ABI_MAX_FRAMES as usize + 1],
    };
    if let Some(clock) = clock {
        timing.transport = clock
            .transport_is_running()
            .map_or(0, |running| 1 + u32::from(running));
        for (i, beat) in timing.beats.iter_mut().take(frames + 1).enumerate() {
            *beat = clock.beat_at_offset(start + i).unwrap_or(u64::MAX);
        }
    }
    timing
}

fn send_voice_context(
    instance: &mut PackageInstance,
    note_count: usize,
    ids: &AbiNoteIdentities,
    gains: Option<&AbiGainBatch>,
    dense: Option<&mut AbiDenseNotes>,
    start: usize,
) {
    if let Some(batch) = gains {
        instance.occurrence_gains(batch, start as u64);
    }
    if note_count != 0 {
        instance.note_identities(ids);
    }
    if let Some(extra) = dense {
        extra.id_count = note_count.saturating_sub(ids.len()) as u32;
        instance.dense_notes(extra);
    }
}

// Keep the clock buffer off the ordinary package processing stack.
#[inline(never)]
fn send_instrument_clock(
    instance: &mut PackageInstance,
    clock: Option<&dyn NativeInstrumentClock>,
    start: usize,
    frames: usize,
) {
    instance.instrument_clock(&instrument_clock(clock, start, frames));
}

pub(super) struct InstalledInstrumentRuntime<const N: usize, const R: usize> {
    pub(super) instance: Option<PackageInstance>,
    pub(super) capabilities: u64,
    pub(super) pressure_enabled: bool,
    pub(super) voice_limit: usize,
    pub(super) supports_borrowed_resources: bool,
    pub(super) bindings: super::Bindings<R>,
    pub(super) max_release_tail_frames: u64,
    pub(super) tail_frames_remaining: u64,
    pub(super) param_count: usize,
    pub(super) param_descriptors: [ParameterDescriptor; N],
    pub(super) modulation: [Option<hex_lattice_contract::ParameterSemantics>; N],
    pub(super) base_values: [f32; N],
    pub(super) current_values: [f32; N],
    /// Parameter values last delivered to the live C instance via RT parameter events.
    pub(super) applied_values: [f32; N],
    pub(super) note_detune_cents: [f32; 128],
    dense: Option<Box<AbiDenseNotes>>,
    gain_batch: Option<Box<AbiGainBatch>>,
    reset_pending: bool,
    pub(super) active_occurrences: [Option<(u64, u8)>; MAX_VOICE_IDENTITIES],
    pub(super) pending_reset_notes: [Option<u8>; MAX_PACKAGE_VOICES],
    pub(super) pending_reset_all_notes_off: bool,
    pub(super) param_scratch: [AbiParamEvent; N],
    pub(super) note_scratch: Box<[AbiNoteEvent]>,
    pub(super) silence_in: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    pub(super) audio_scratch: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    pub(super) faulted: bool,
}

pub(super) struct InstrumentRuntimeInit<const N: usize, const R: usize> {
    pub(super) instance: Option<PackageInstance>,
    pub(super) faulted: bool,
    pub(super) capabilities: u64,
    pub(super) pressure_enabled: bool,
    pub(super) event_limit: usize,
    pub(super) voice_limit: usize,
    pub(super) max_release_tail_frames: u64,
    pub(super) bindings: super::Bindings<R>,
    pub(super) param_count: usize,
    pub(super) param_descriptors: [ParameterDescriptor; N],
    pub(super) modulation: [Option<hex_lattice_contract::ParameterSemantics>; N],
    pub(super) base_values: [f32; N],
    pub(super) note_detune_cents: [f32; 128],
}

impl<const N: usize, const R: usize> InstalledInstrumentRuntime<N, R> {
    pub(super) fn storage_bytes(capabilities: u64, event_limit: usize) -> usize {
        std::mem::size_of::<Self>()
            + event_limit * std::mem::size_of::<AbiNoteEvent>()
            + if capabilities & CAP_DENSE_NOTES != 0 {
                std::mem::size_of::<AbiDenseNotes>()
            } else {
                0
            }
            + if capabilities & CAP_OCCURRENCE_GAINS != 0 {
                std::mem::size_of::<AbiGainBatch>()
            } else {
                0
            }
    }

    pub(super) fn new(init: InstrumentRuntimeInit<N, R>) -> Self {
        Self {
            instance: init.instance,
            capabilities: init.capabilities,
            pressure_enabled: init.pressure_enabled,
            supports_borrowed_resources: (init.capabilities & CAP_BORROWED_RESOURCES) != 0,
            bindings: init.bindings,
            max_release_tail_frames: init.max_release_tail_frames,
            tail_frames_remaining: 0,
            param_count: init.param_count,
            param_descriptors: init.param_descriptors,
            modulation: init.modulation,
            base_values: init.base_values,
            current_values: init.base_values,
            // Sentinel NaN forces initial base_values synchronization via AbiParamEvent on the
            // first rendered block (covering packages without CAP_STATE_PERSISTENCE too).
            applied_values: [f32::NAN; N],
            note_detune_cents: init.note_detune_cents,
            voice_limit: init.voice_limit,
            dense: (init.capabilities & CAP_DENSE_NOTES != 0).then(Box::default),
            gain_batch: (init.capabilities & CAP_OCCURRENCE_GAINS != 0).then(Box::default),
            reset_pending: false,
            active_occurrences: [None; MAX_VOICE_IDENTITIES],
            pending_reset_notes: [None; MAX_PACKAGE_VOICES],
            pending_reset_all_notes_off: false,
            param_scratch: [AbiParamEvent {
                sample_offset: 0,
                parameter_id: 0,
                value: 0.0,
                reserved: 0,
            }; N],
            note_scratch: vec![
                AbiNoteEvent {
                    sample_offset: 0,
                    kind: 0,
                    note: 0,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                };
                init.event_limit
            ]
            .into_boxed_slice(),
            silence_in: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            audio_scratch: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            faulted: init.faulted,
        }
    }

    pub(super) fn supports_param_events(&self) -> bool {
        (self.capabilities & CAP_PARAMETER_EVENTS) != 0 && self.param_count > 0
    }

    pub(super) fn supports_note_expression(&self) -> bool {
        self.pressure_enabled || (self.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    pub(super) fn supports_channel_expression(&self) -> bool {
        (self.capabilities & CAP_CHANNEL_EXPRESSION) != 0
    }

    pub(super) fn deferred_reset_event_count(&self) -> usize {
        if self.pending_reset_all_notes_off {
            1
        } else {
            self.pending_reset_notes
                .iter()
                .filter(|slot| slot.is_some())
                .count()
        }
    }

    fn param_index(&self, id: ParameterId) -> Option<usize> {
        self.param_descriptors[..self.param_count]
            .iter()
            .position(|desc| desc.id == id)
    }

    fn enter_faulted(&mut self) {
        self.faulted = true;
        self.active_occurrences.fill(None);
        self.tail_frames_remaining = 0;
    }

    fn process_with_optional_automation(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        values: Option<&dyn NativeParameterAutomation>,
        gains: &[NativeInstrumentOccurrenceGain],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        if self.faulted
            || frames.is_empty()
            || self.instance.is_none()
            || !self.bindings.matches(resources)
        {
            return;
        }
        if let Some(batch) = self.gain_batch.as_mut() {
            let split = gains.len().min(batch.gains.len());
            let (gains, extra) = gains.split_at(split);
            if let Some(dense) = self.dense.as_mut() {
                if extra.len() > dense.gains.len() {
                    self.enter_faulted();
                    return;
                }
                dense.gain_count = extra.len() as u32;
                for (dst, &g) in dense.gains.iter_mut().zip(extra) {
                    *dst = g.into();
                }
            } else if !extra.is_empty() {
                self.enter_faulted();
                return;
            }
            batch.automated = u32::from(values.is_some());
            batch.count = gains.len() as u32;
            for (dst, &g) in batch.gains.iter_mut().zip(gains) {
                *dst = g.into();
            }
        }
        self.reset_pending = false;
        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        let mut seg_start = 0usize;
        let mut ev_cursor = 0usize;
        let mut param_count = 0usize;
        let mut note_count = 0usize;
        let mut identities: AbiNoteIdentities = [0; PACKAGE_ABI_MAX_NOTE_EVENTS as usize];
        let mut tail_start_offset_in_seg = 0usize;

        // Flush any deferred reset note-offs/all-notes-off for borrowed-resource
        // instruments now that real caller resources are available at sample 0.
        if self.pending_reset_all_notes_off {
            self.pending_reset_all_notes_off = false;
            self.pending_reset_notes.fill(None);
            if note_count < self.note_scratch.len() {
                self.note_scratch[note_count] = AbiNoteEvent {
                    sample_offset: 0,
                    kind: NOTE_EVENT_ALL_NOTES_OFF,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                };
                note_count += 1;
            }
        } else {
            for pending in &mut self.pending_reset_notes {
                if let Some(pitch) = pending.take()
                    && note_count < self.note_scratch.len()
                {
                    self.note_scratch[note_count] = AbiNoteEvent {
                        sample_offset: 0,
                        kind: NOTE_EVENT_OFF,
                        note: pitch,
                        channel: 0,
                        reserved0: 0,
                        velocity: 0.0,
                        detune_cents: 0.0,
                        reserved1: 0,
                    };
                    note_count += 1;
                }
            }
        }

        let supports_params = self.supports_param_events();
        let mut modulation = hex_lattice_contract::package_abi::AbiInstrumentModulation::default();
        let send_modulation =
            self.capabilities & hex_lattice_contract::package_abi::CAP_INSTRUMENT_MODULATION != 0;
        let mut active_slots = [0usize; N];
        let mut active_count = 0usize;
        if supports_params {
            let mut lane_present = [false; N];
            if let Some(auto) = values {
                for &id in auto.parameter_ids() {
                    if let Some(slot) = self.param_index(id)
                        && !lane_present[slot]
                    {
                        if send_modulation && auto.has_sample_rate_modulation(id) {
                            modulation[slot / 64] |= 1_u64 << (slot % 64);
                        }
                        lane_present[slot] = true;
                        active_slots[active_count] = slot;
                        active_count += 1;
                    }
                }
            }
            if send_modulation && let Some(instance) = self.instance.as_mut() {
                instance.instrument_modulation(&modulation);
            }
            // Restore any unautomated parameter whose applied value drifted from
            // base_values (including initial NaN sync) once at sample 0.
            for (slot, &is_automated) in lane_present.iter().enumerate().take(self.param_count) {
                if !is_automated {
                    let target = self.base_values[slot];
                    self.current_values[slot] = target;
                    if target.to_bits() != self.applied_values[slot].to_bits()
                        && param_count < self.param_scratch.len()
                    {
                        self.applied_values[slot] = target;
                        self.param_scratch[param_count] = AbiParamEvent {
                            sample_offset: 0,
                            parameter_id: self.param_descriptors[slot].id.value(),
                            value: target,
                            reserved: 0,
                        };
                        param_count += 1;
                    }
                }
            }
        }

        // Single pass per sample over only active automated slots (no double inner loop).
        let mut sample_changes = [(0usize, 0.0f32); N];
        for sample_offset in 0..frames.len() {
            let mut param_changes = 0usize;
            if let Some(auto) = values
                && supports_params
            {
                for &slot in &active_slots[..active_count] {
                    let desc = self.param_descriptors[slot];
                    let target = auto
                        .value_at(desc.id, sample_offset)
                        .and_then(|v| param_value_to_f32(desc, v).ok())
                        .unwrap_or(self.base_values[slot]);
                    self.current_values[slot] = target;
                    if target.to_bits() != self.applied_values[slot].to_bits() {
                        sample_changes[param_changes] = (slot, target);
                        param_changes += 1;
                    }
                }
            }
            let mut midi_at_sample = 0usize;
            while ev_cursor + midi_at_sample < events.len()
                && events[ev_cursor + midi_at_sample].frame_offset() == sample_offset
            {
                midi_at_sample += 1;
            }

            let chunk_len = sample_offset - seg_start;
            if chunk_len > 0
                && (chunk_len >= max_chunk
                    || param_count + param_changes > self.param_scratch.len()
                    || note_count + midi_at_sample > self.note_scratch.len())
            {
                let Some(inst) = self.instance.as_mut() else {
                    return;
                };
                send_voice_context(
                    inst,
                    note_count,
                    &identities,
                    self.gain_batch.as_deref(),
                    self.dense.as_deref_mut(),
                    seg_start,
                );
                if self.capabilities & CAP_INSTRUMENT_CLOCK != 0 {
                    send_instrument_clock(inst, clock, seg_start, chunk_len);
                }
                if call_process_with_borrowed_resources(
                    inst,
                    None,
                    &self.silence_in[..chunk_len],
                    &mut self.audio_scratch[..chunk_len],
                    &self.param_scratch[..param_count],
                    &self.note_scratch[..note_count],
                    self.supports_borrowed_resources.then_some(resources),
                )
                .is_err()
                {
                    self.enter_faulted();
                    return;
                }
                for i in 0..chunk_len {
                    frames[seg_start + i][0] += self.audio_scratch[i][0];
                    frames[seg_start + i][1] += self.audio_scratch[i][1];
                }
                if self.active_occurrences.iter().all(Option::is_none) {
                    let tail_frames = chunk_len.saturating_sub(tail_start_offset_in_seg) as u64;
                    self.tail_frames_remaining =
                        self.tail_frames_remaining.saturating_sub(tail_frames);
                }
                seg_start = sample_offset;
                param_count = 0;
                note_count = 0;
                tail_start_offset_in_seg = 0;
            }

            let local_offset = (sample_offset - seg_start) as u32;
            // Parameter values apply BEFORE MIDI events at the same sample offset.
            for &(slot, target) in &sample_changes[..param_changes] {
                if param_count < self.param_scratch.len() {
                    self.applied_values[slot] = target;
                    self.param_scratch[param_count] = AbiParamEvent {
                        sample_offset: local_offset,
                        parameter_id: self.param_descriptors[slot].id.value(),
                        value: target,
                        reserved: 0,
                    };
                    param_count += 1;
                }
            }
            let batch_end = ev_cursor + midi_at_sample;
            let mut remaining_note_offs = events[ev_cursor..batch_end]
                .iter()
                .filter(|ev| matches!(ev, NativeInstrumentEvent::NoteOff { .. }))
                .count();
            for _ in 0..midi_at_sample {
                let ev = events[ev_cursor];
                ev_cursor += 1;
                let is_note_off = matches!(ev, NativeInstrumentEvent::NoteOff { .. });
                if is_note_off {
                    remaining_note_offs = remaining_note_offs.saturating_sub(1);
                }
                let has_capacity = if is_note_off {
                    note_count < self.note_scratch.len()
                } else {
                    note_count.saturating_add(remaining_note_offs) < self.note_scratch.len()
                };
                if !has_capacity {
                    continue;
                }
                if let Some(abi_ev) = self.translate_event(ev, local_offset) {
                    if is_note_off {
                        tail_start_offset_in_seg = local_offset as usize;
                    }
                    let id = ev.occurrence_id().unwrap_or(0);
                    if let Some(dst) = identities.get_mut(note_count) {
                        *dst = id;
                    } else if let Some(dense) = self.dense.as_mut() {
                        dense.ids[note_count - identities.len()] = id;
                    }
                    self.note_scratch[note_count] = abi_ev;
                    note_count += 1;
                }
            }
        }

        if seg_start < frames.len() {
            let chunk_len = frames.len() - seg_start;
            let Some(inst) = self.instance.as_mut() else {
                return;
            };
            send_voice_context(
                inst,
                note_count,
                &identities,
                self.gain_batch.as_deref(),
                self.dense.as_deref_mut(),
                seg_start,
            );
            if self.capabilities & CAP_INSTRUMENT_CLOCK != 0 {
                send_instrument_clock(inst, clock, seg_start, chunk_len);
            }
            if call_process_with_borrowed_resources(
                inst,
                None,
                &self.silence_in[..chunk_len],
                &mut self.audio_scratch[..chunk_len],
                &self.param_scratch[..param_count],
                &self.note_scratch[..note_count],
                self.supports_borrowed_resources.then_some(resources),
            )
            .is_err()
            {
                self.enter_faulted();
                return;
            }
            for i in 0..chunk_len {
                frames[seg_start + i][0] += self.audio_scratch[i][0];
                frames[seg_start + i][1] += self.audio_scratch[i][1];
            }
            if self.active_occurrences.iter().all(Option::is_none) {
                let tail_frames = chunk_len.saturating_sub(tail_start_offset_in_seg) as u64;
                self.tail_frames_remaining = self.tail_frames_remaining.saturating_sub(tail_frames);
            }
        }
    }
}

impl<const N: usize, const R: usize> InstrumentParameterRuntime
    for InstalledInstrumentRuntime<N, R>
{
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &self.param_descriptors[..self.param_count]
    }

    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.modulation[self.param_index(parameter)?]
    }

    fn copy_targets(
        &self,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if !self.supports_param_events() {
            return Err(NativeInstrumentRuntimeError::UnsupportedParameterAutomation);
        }
        if output.len() != self.param_count {
            return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
        }
        for (idx, slot) in output.iter_mut().enumerate() {
            *slot = Some(param_value_from_f32(
                self.param_descriptors[idx],
                self.current_values[idx],
            ));
        }
        Ok(())
    }

    fn preflight(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if !self.supports_param_events() {
            return Err(NativeInstrumentRuntimeError::UnsupportedParameterAutomation);
        }
        self.preflight_events(events, frame_count, resources)?;
        self.preflight_occurrence_gains(events, gains)?;
        let mut active_slots = [0usize; N];
        let mut active_count = 0usize;
        let mut lane_present = [false; N];
        for &id in values.parameter_ids() {
            let Some(slot) = self.param_index(id) else {
                return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
            };
            if !lane_present[slot] {
                lane_present[slot] = true;
                active_slots[active_count] = slot;
                active_count += 1;
            }
        }
        for sample_offset in 0..frame_count {
            for &slot in &active_slots[..active_count] {
                let desc = self.param_descriptors[slot];
                if let Some(val) = values.value_at(desc.id, sample_offset)
                    && desc.validate(val).is_err()
                {
                    return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
                }
            }
        }
        Ok(())
    }

    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) {
        self.process_with_optional_automation(
            events,
            frames,
            Some(values),
            gains,
            clock,
            resources,
        );
    }
}

impl<const N: usize, const R: usize> MutableInstrumentRuntime for InstalledInstrumentRuntime<N, R> {
    fn parameter_automation(&mut self) -> Option<&mut dyn InstrumentParameterRuntime> {
        self.supports_param_events()
            .then_some(self as &mut dyn InstrumentParameterRuntime)
    }

    fn parameter_automation_readonly(&self) -> Option<&dyn InstrumentParameterRuntime> {
        self.supports_param_events()
            .then_some(self as &dyn InstrumentParameterRuntime)
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.gain_batch.is_some()
    }
    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        use NativeInstrumentRuntimeError as Error;
        if gains.is_empty() {
            return Ok(());
        }
        if !self.supports_occurrence_gain() {
            return Err(Error::UnsupportedOccurrenceGain);
        }
        if gains.len() > MAX_VOICE_IDENTITIES + self.note_scratch.len()
            || events.len() > self.note_scratch.len()
        {
            return Err(Error::EventCapacityExceeded);
        }
        let mut active = [0; MAX_VOICE_IDENTITIES];
        let count = self.active_occurrence_ids(&mut active)?;
        let mut previous = 0;
        for g in gains {
            let id = g.occurrence_id();
            if id<=previous || (active[..count].binary_search(&id).is_err() && !events.iter().any(|e|matches!(e,NativeInstrumentEvent::NoteOn{occurrence_id,..} if *occurrence_id==id))){
                return Err(Error::InvalidOccurrenceGain);
            }
            previous = id;
        }
        Ok(())
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn DeviceResources,
    ) {
        self.process_with_optional_automation(events, frames, None, gains, clock, resources);
    }
    fn supports_active_occurrence_ids(&self) -> bool {
        self.capabilities & CAP_VOICE_IDENTITIES != 0
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        use NativeInstrumentRuntimeError as Error;
        if !self.supports_active_occurrence_ids() {
            return Err(Error::UnsupportedActiveOccurrenceIds);
        }
        if self.reset_pending || self.faulted {
            return Ok(0);
        }
        let status = self
            .instance
            .as_ref()
            .ok_or(Error::InvalidActiveOccurrenceIds)?
            .voice_status()
            .map_err(|_| Error::InvalidActiveOccurrenceIds)?;
        if status.capacity as usize != self.voice_limit {
            return Err(Error::InvalidActiveOccurrenceIds);
        }
        let ids = status
            .active()
            .map_err(|_| Error::InvalidActiveOccurrenceIds)?;
        output
            .get_mut(..ids.len())
            .ok_or(Error::ActiveOccurrenceCapacityExceeded)?
            .copy_from_slice(ids);
        Ok(ids.len())
    }

    fn supports_note_pressure(&self) -> bool {
        self.supports_note_expression()
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        self.preflight_event_slice(events, frame_count, resources)
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_with_optional_automation(events, frames, None, &[], None, resources);
    }

    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        _: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if self.capabilities & CAP_INSTRUMENT_CLOCK == 0 {
            return Ok(());
        }
        let instance = self
            .instance
            .as_ref()
            .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
        let limit = PACKAGE_ABI_MAX_FRAMES as usize;
        for start in (0..frames).step_by(limit) {
            if !instance.check_clock(&instrument_clock(clock, start, (frames - start).min(limit))) {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
        }
        Ok(())
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.process_with_optional_automation(events, frames, None, &[], clock, resources);
    }

    fn reset(&mut self) {
        if self.faulted || self.instance.is_none() {
            self.enter_faulted();
            return;
        }
        self.tail_frames_remaining = 0;
        self.current_values = self.base_values;

        if self.capabilities & hex_lattice_contract::package_abi::CAP_INSTRUMENT_RESET != 0 {
            self.active_occurrences.fill(None);
            self.reset_pending = true;
            self.applied_values.fill(f32::NAN);
            if let Some(instance) = self.instance.as_mut() {
                instance.request_reset();
            }
            return;
        }

        // Instruments requiring borrowed PCM resources cannot be invoked during
        // resource-less `reset()`: leave `applied_values` untouched so drifted
        // parameters resync at sample 0 of the next block, and defer note-offs
        // until real resources are provided.
        if self.supports_borrowed_resources && self.bindings.len > 0 {
            if self.supports_channel_expression() {
                self.active_occurrences.fill(None);
                self.pending_reset_notes.fill(None);
                self.pending_reset_all_notes_off = true;
            } else {
                for slot in &mut self.active_occurrences {
                    if let Some((_, pitch)) = slot.take()
                        && let Some(dst) = self.pending_reset_notes.iter_mut().find(|s| s.is_none())
                    {
                        *dst = Some(pitch);
                    }
                }
            }
            return;
        }

        // Restore drifted parameters via RT parameter events (never control-side `set_state`).
        let mut param_count = 0usize;
        if self.supports_param_events() {
            for slot in 0..self.param_count {
                let target = self.base_values[slot];
                if self.applied_values[slot].to_bits() != target.to_bits()
                    && param_count < self.param_scratch.len()
                {
                    self.applied_values[slot] = target;
                    self.param_scratch[param_count] = AbiParamEvent {
                        sample_offset: 0,
                        parameter_id: self.param_descriptors[slot].id.value(),
                        value: target,
                        reserved: 0,
                    };
                    param_count += 1;
                }
            }
        }

        // Emit all-notes-off (preferred when supported) or per-voice note-offs
        // so the C module clears sounding voices without redundant scratch churn.
        let mut note_count = 0usize;
        if self.supports_channel_expression() {
            self.active_occurrences.fill(None);
            if note_count < self.note_scratch.len() {
                self.note_scratch[note_count] = AbiNoteEvent {
                    sample_offset: 0,
                    kind: NOTE_EVENT_ALL_NOTES_OFF,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                };
                note_count += 1;
            }
        } else {
            for slot in &mut self.active_occurrences {
                if let Some((_, pitch)) = slot.take()
                    && note_count < self.note_scratch.len()
                {
                    self.note_scratch[note_count] = AbiNoteEvent {
                        sample_offset: 0,
                        kind: NOTE_EVENT_OFF,
                        note: pitch,
                        channel: 0,
                        reserved0: 0,
                        velocity: 0.0,
                        detune_cents: 0.0,
                        reserved1: 0,
                    };
                    note_count += 1;
                }
            }
        }
        if let Some(inst) = self.instance.as_mut()
            && (param_count > 0 || note_count > 0)
        {
            let status = if self.supports_borrowed_resources {
                inst.process_with_resources(
                    &self.silence_in[..1],
                    &mut self.audio_scratch[..1],
                    &self.param_scratch[..param_count],
                    &self.note_scratch[..note_count],
                    &[],
                )
            } else {
                inst.process(
                    &self.silence_in[..1],
                    &mut self.audio_scratch[..1],
                    &self.param_scratch[..param_count],
                    &self.note_scratch[..note_count],
                )
            };
            if status.is_err() {
                self.enter_faulted();
            }
        }
    }

    fn is_quiescent(&self) -> bool {
        self.faulted
            || (self.active_occurrences.iter().all(Option::is_none)
                && self.tail_frames_remaining == 0)
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        let Some(old) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        self.supports_speculative_clone()
            && self.voice_limit == old.voice_limit
            && self.note_scratch.len() == old.note_scratch.len()
            && self.bindings.len == old.bindings.len
            && self.bindings.entries[..self.bindings.len]
                == old.bindings.entries[..old.bindings.len]
            && self
                .instance
                .as_ref()
                .zip(old.instance.as_ref())
                .is_some_and(|(next, prior)| next.can_copy_history(prior))
    }

    fn supports_speculative_clone(&self) -> bool {
        self.capabilities & hex_lattice_contract::package_abi::CAP_INSTRUMENT_HISTORY != 0
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        let Some(old) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|old| self.can_copy_history_from(*old))
        else {
            return;
        };
        if let Some((next, prior)) = self.instance.as_mut().zip(old.instance.as_ref()) {
            next.copy_history(prior);
            self.current_values = old.current_values;
            self.applied_values = old.applied_values;
            self.reset_pending = old.reset_pending;
            self.active_occurrences = old.active_occurrences;
            self.pending_reset_notes = old.pending_reset_notes;
            self.pending_reset_all_notes_off = old.pending_reset_all_notes_off;
            self.tail_frames_remaining = old.tail_frames_remaining;
            self.faulted = old.faulted;
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        Self::storage_bytes(self.capabilities, self.note_scratch.len())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_targets_preserves_bool_choice_and_float_parameter_kinds() {
        const CHOICES: &[&str] = &["sine", "saw", "square"];
        let mut descriptors = [ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: ParameterLabel::from_static("unused"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        }; PACKAGE_ABI_MAX_PARAMS as usize];
        descriptors[0] = ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: None,
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Linear,
        };
        descriptors[1] = ParameterDescriptor {
            id: ParameterId::from_static(2),
            label: ParameterLabel::from_static("mute"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        };
        descriptors[2] = ParameterDescriptor {
            id: ParameterId::from_static(3),
            label: ParameterLabel::from_static("wave"),
            kind: ParameterKind::Choice { labels: CHOICES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        };
        let mut base_values = [0.0f32; PACKAGE_ABI_MAX_PARAMS as usize];
        base_values[0] = 1.25;
        base_values[1] = 1.0;
        base_values[2] = 2.0;

        let mut rt = InstalledInstrumentRuntime::new(InstrumentRuntimeInit {
            instance: None,
            faulted: false,
            capabilities: hex_lattice_contract::package_abi::CAP_INSTRUMENT | CAP_PARAMETER_EVENTS,
            max_release_tail_frames: 0,
            bindings: super::super::Bindings {
                entries: [],
                len: 0,
            },
            param_count: 3,
            pressure_enabled: false,
            event_limit: PACKAGE_ABI_MAX_NOTE_EVENTS as usize,
            voice_limit: MAX_PACKAGE_VOICES,
            param_descriptors: descriptors,
            modulation: [None; PACKAGE_ABI_MAX_PARAMS as usize],
            base_values,
            note_detune_cents: [0.0; 128],
        });

        let mut out = [None; 3];
        rt.copy_targets(&mut out).unwrap();
        assert_eq!(
            out,
            [
                Some(ParameterValue::Float(1.25)),
                Some(ParameterValue::Bool(true)),
                Some(ParameterValue::Choice(2)),
            ]
        );

        // Edge cases: Bool(false) and Choice clamped to valid range.
        rt.current_values[1] = 0.0;
        rt.current_values[2] = 99.0;
        rt.copy_targets(&mut out).unwrap();
        assert_eq!(out[1], Some(ParameterValue::Bool(false)));
        assert_eq!(out[2], Some(ParameterValue::Choice(2)));
    }
}
