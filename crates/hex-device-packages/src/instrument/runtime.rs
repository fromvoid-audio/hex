//! Real-time installed instrument runtime: zero-allocation block processing,
//! parameter automation, RT-safe reset, and history transfer without state I/O.

use crate::shared::*;
use crate::*;

pub(super) struct InstalledInstrumentRuntime {
    pub(super) instance: Option<PackageInstance>,
    pub(super) capabilities: u64,
    pub(super) supports_borrowed_resources: bool,
    pub(super) required_resource_count: usize,
    pub(super) max_release_tail_frames: u64,
    pub(super) tail_frames_remaining: u64,
    pub(super) param_count: usize,
    pub(super) param_descriptors: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    pub(super) base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    pub(super) current_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    /// Parameter values last delivered to the live C instance via RT parameter events.
    pub(super) applied_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    pub(super) note_detune_cents: [f32; 128],
    pub(super) active_occurrences: [Option<(u64, u8)>; MAX_PACKAGE_VOICES],
    pub(super) param_scratch: [AbiParamEvent; PACKAGE_ABI_MAX_PARAM_EVENTS as usize],
    pub(super) note_scratch: [AbiNoteEvent; PACKAGE_ABI_MAX_NOTE_EVENTS as usize],
    pub(super) silence_in: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    pub(super) audio_scratch: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    pub(super) faulted: bool,
}

pub(super) struct InstrumentRuntimeInit {
    pub(super) instance: Option<PackageInstance>,
    pub(super) faulted: bool,
    pub(super) capabilities: u64,
    pub(super) max_release_tail_frames: u64,
    pub(super) required_resource_count: usize,
    pub(super) param_count: usize,
    pub(super) param_descriptors: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    pub(super) base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    pub(super) note_detune_cents: [f32; 128],
}

impl InstalledInstrumentRuntime {
    pub(super) fn new(init: InstrumentRuntimeInit) -> Self {
        Self {
            instance: init.instance,
            capabilities: init.capabilities,
            supports_borrowed_resources: (init.capabilities & CAP_BORROWED_RESOURCES) != 0,
            required_resource_count: init.required_resource_count,
            max_release_tail_frames: init.max_release_tail_frames,
            tail_frames_remaining: 0,
            param_count: init.param_count,
            param_descriptors: init.param_descriptors,
            base_values: init.base_values,
            current_values: init.base_values,
            // Sentinel NaN forces initial base_values synchronization via AbiParamEvent on the
            // first rendered block (covering packages without CAP_STATE_PERSISTENCE too).
            applied_values: [f32::NAN; PACKAGE_ABI_MAX_PARAMS as usize],
            note_detune_cents: init.note_detune_cents,
            active_occurrences: [None; MAX_PACKAGE_VOICES],
            param_scratch: [AbiParamEvent {
                sample_offset: 0,
                parameter_id: 0,
                value: 0.0,
                reserved: 0,
            }; PACKAGE_ABI_MAX_PARAM_EVENTS as usize],
            note_scratch: [AbiNoteEvent {
                sample_offset: 0,
                kind: 0,
                note: 0,
                channel: 0,
                reserved0: 0,
                velocity: 0.0,
                detune_cents: 0.0,
                reserved1: 0,
            }; PACKAGE_ABI_MAX_NOTE_EVENTS as usize],
            silence_in: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            audio_scratch: [[0.0; 2]; PACKAGE_ABI_MAX_FRAMES as usize],
            faulted: init.faulted,
        }
    }

    pub(super) fn supports_param_events(&self) -> bool {
        (self.capabilities & CAP_PARAMETER_EVENTS) != 0 && self.param_count > 0
    }

    pub(super) fn supports_note_expression(&self) -> bool {
        (self.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    pub(super) fn supports_channel_expression(&self) -> bool {
        (self.capabilities & CAP_CHANNEL_EXPRESSION) != 0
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
        resources: &dyn DeviceResources,
    ) {
        if self.faulted || frames.is_empty() || self.instance.is_none() {
            return;
        }
        let max_chunk = PACKAGE_ABI_MAX_FRAMES as usize;
        let mut seg_start = 0usize;
        let mut ev_cursor = 0usize;
        let mut param_count = 0usize;
        let mut note_count = 0usize;
        let mut tail_start_offset_in_seg = 0usize;

        for sample_offset in 0..frames.len() {
            let mut param_changes = 0usize;
            if self.supports_param_events() {
                for slot in 0..self.param_count {
                    let desc = self.param_descriptors[slot];
                    let target = values
                        .and_then(|auto| auto.value_at(desc.id, sample_offset))
                        .and_then(|v| param_value_to_f32(desc, v).ok())
                        .unwrap_or(self.base_values[slot]);
                    if target.to_bits() != self.applied_values[slot].to_bits() {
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
                if call_process_with_borrowed_resources(
                    inst,
                    self.supports_borrowed_resources,
                    &self.silence_in[..chunk_len],
                    &mut self.audio_scratch[..chunk_len],
                    &self.param_scratch[..param_count],
                    &self.note_scratch[..note_count],
                    resources,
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
            if self.supports_param_events() {
                for slot in 0..self.param_count {
                    let desc = self.param_descriptors[slot];
                    let target = values
                        .and_then(|auto| auto.value_at(desc.id, sample_offset))
                        .and_then(|v| param_value_to_f32(desc, v).ok())
                        .unwrap_or(self.base_values[slot]);
                    self.current_values[slot] = target;
                    if target.to_bits() != self.applied_values[slot].to_bits()
                        && param_count < self.param_scratch.len()
                    {
                        self.applied_values[slot] = target;
                        self.param_scratch[param_count] = AbiParamEvent {
                            sample_offset: local_offset,
                            parameter_id: desc.id.value(),
                            value: target,
                            reserved: 0,
                        };
                        param_count += 1;
                    }
                }
            }
            for _ in 0..midi_at_sample {
                let ev = events[ev_cursor];
                ev_cursor += 1;
                if let Some(abi_ev) = self.translate_event(ev, local_offset) {
                    if matches!(ev, NativeInstrumentEvent::NoteOff { .. }) {
                        tail_start_offset_in_seg = local_offset as usize;
                    }
                    if note_count < self.note_scratch.len() {
                        self.note_scratch[note_count] = abi_ev;
                        note_count += 1;
                    }
                }
            }
        }

        if seg_start < frames.len() {
            let chunk_len = frames.len() - seg_start;
            let Some(inst) = self.instance.as_mut() else {
                return;
            };
            if call_process_with_borrowed_resources(
                inst,
                self.supports_borrowed_resources,
                &self.silence_in[..chunk_len],
                &mut self.audio_scratch[..chunk_len],
                &self.param_scratch[..param_count],
                &self.note_scratch[..note_count],
                resources,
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

impl InstrumentParameterRuntime for InstalledInstrumentRuntime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &self.param_descriptors[..self.param_count]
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
            *slot = Some(ParameterValue::Float(self.current_values[idx]));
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
        if !gains.is_empty() {
            return Err(NativeInstrumentRuntimeError::UnsupportedOccurrenceGain);
        }
        self.preflight_events(events, frame_count, resources)?;
        for &id in values.parameter_ids() {
            if self.param_index(id).is_none() {
                return Err(NativeInstrumentRuntimeError::InvalidParameterAutomation);
            }
        }
        for sample_offset in 0..frame_count {
            for &id in values.parameter_ids() {
                if let Some(val) = values.value_at(id, sample_offset)
                    && let Some(slot) = self.param_index(id)
                    && self.param_descriptors[slot].validate(val).is_err()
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
        _clock: Option<&dyn NativeInstrumentClock>,
        _gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) {
        self.process_with_optional_automation(events, frames, Some(values), resources);
    }
}

impl MutableInstrumentRuntime for InstalledInstrumentRuntime {
    fn parameter_automation(&mut self) -> Option<&mut dyn InstrumentParameterRuntime> {
        self.supports_param_events()
            .then_some(self as &mut dyn InstrumentParameterRuntime)
    }

    fn parameter_automation_readonly(&self) -> Option<&dyn InstrumentParameterRuntime> {
        self.supports_param_events()
            .then_some(self as &dyn InstrumentParameterRuntime)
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
        self.process_with_optional_automation(events, frames, None, resources);
    }

    fn reset(&mut self) {
        if self.faulted || self.instance.is_none() {
            self.enter_faulted();
            return;
        }
        self.tail_frames_remaining = 0;
        self.current_values = self.base_values;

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

        // Emit note-off / all-notes-off for every active note so C module clears voices cleanly.
        let mut note_count = 0usize;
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
        if self.supports_channel_expression() && note_count < self.note_scratch.len() {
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
        if let Some(inst) = self.instance.as_mut()
            && (param_count > 0 || note_count > 0)
            && inst
                .process(
                    &self.silence_in[..1],
                    &mut self.audio_scratch[..1],
                    &self.param_scratch[..param_count],
                    &self.note_scratch[..note_count],
                )
                .is_err()
        {
            self.enter_faulted();
        }
    }

    fn is_quiescent(&self) -> bool {
        self.faulted
            || (self.active_occurrences.iter().all(Option::is_none)
                && self.tail_frames_remaining == 0)
    }

    fn can_copy_history_from(&self, _previous: &dyn MutableInstrumentRuntime) -> bool {
        // Opaque C ABI DSP voices cannot be serialized or cloned on the audio thread.
        false
    }

    fn supports_speculative_clone(&self) -> bool {
        // Drive `primary` in place after preflight so consecutive audio blocks
        // never swap to an unseeded silent C instance on `commit_block`.
        false
    }

    fn copy_history_from(&mut self, _previous: &dyn MutableInstrumentRuntime) {}

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
