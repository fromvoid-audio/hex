//! Generic installed `.hexdevice` instrument adapter and zero-allocation mutable runtime.
use super::shared::*;
use super::*;

/// Generic `NativeInstrumentDefinition` backed by an installed `.hexdevice`
/// instrument package (e.g. `hex.pkg.sine`).
pub struct InstalledPackageInstrument {
    shared: SharedPackageDefinition,
}

impl InstalledPackageInstrument {
    /// Load an admitted instrument package `.dylib` on control. Never call on Play.
    pub fn load_on_control(
        dylib_path: &Path,
        publisher_id: impl Into<String>,
        package_sha256: [u8; 32],
    ) -> Result<Self, DeviceContractError> {
        let shared = SharedPackageDefinition::load(
            dylib_path,
            publisher_id.into(),
            package_sha256,
            DEVICE_KIND_INSTRUMENT,
        )?;
        Ok(Self { shared })
    }

    pub fn package_identity(&self) -> &PackageIdentityEnvelope {
        &self.shared.identity
    }

    pub fn parameter_names(&self) -> &[String] {
        &self.shared.parameter_names
    }

    pub fn active_module_leases(&self) -> usize {
        self.shared.module.active_lease_count()
    }
}

impl NativeDeviceMetadata for InstalledPackageInstrument {
    fn type_id(&self) -> DeviceTypeId {
        self.shared.type_id
    }

    fn state_version(&self) -> u32 {
        self.shared.descriptor.state_version
    }

    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        &[]
    }

    fn ports(&self) -> &'static [hex_lattice_contract::DevicePortDescriptor] {
        hex_lattice_contract::STEREO_INSTRUMENT_PORTS
    }

    fn descriptors_for_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<Vec<ParameterDescriptor>, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(self.shared.parameters.clone())
    }

    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.default_state()
    }

    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let _ = self.shared.validate_and_decode(state)?;
        Ok(state.clone())
    }

    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        self.shared.read_parameter(state, parameter)
    }

    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        self.shared.patch_parameter(state, parameter, value)
    }
}

impl NativeInstrumentDefinition for InstalledPackageInstrument {
    fn supports_asset_resources(&self) -> bool {
        (self.shared.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0
    }

    fn resource_factory_inline_bound(&self) -> Option<usize> {
        self.supports_asset_resources()
            .then_some(std::mem::size_of::<PreparedInstalledInstrumentFactory>())
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let (params, raw_state) = self.shared.validate_and_decode(state)?;
        if !state.asset_references().is_empty() && !self.supports_asset_resources() {
            return Err(DeviceContractError::AssetResourcesUnavailable);
        }
        context.validate_for(state)?;
        let mut sorted_params = self.shared.parameters.clone();
        sorted_params.sort_by_key(|desc| desc.id);
        let mut base_values = [0.0f32; PACKAGE_ABI_MAX_PARAMS as usize];
        for (idx, desc) in sorted_params.iter().enumerate() {
            let val = params
                .iter()
                .find(|&&(id, _)| id == desc.id.value())
                .map(|&(_, v)| v)
                .unwrap_or(match desc.default {
                    ParameterValue::Float(v) => v,
                    ParameterValue::Bool(b) => {
                        if b {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    ParameterValue::Choice(c) => c as f32,
                });
            base_values[idx] = val;
        }
        // Precompute exact per-MIDI-note detune cents from the host TuningTable on control
        // so the audio callback performs zero transcendental tuning math.
        let mut note_detune_cents = [0.0f32; 128];
        let freqs = context.tuning.frequencies();
        for (pitch, slot) in note_detune_cents.iter_mut().enumerate() {
            let standard_hz = 440.0 * 2.0_f64.powf((pitch as f64 - 69.0) / 12.0);
            let tuned_hz = freqs[pitch];
            let cents = if tuned_hz.is_finite() && tuned_hz > 0.0 {
                (1200.0 * (tuned_hz / standard_hz).log2()) as f32
            } else {
                0.0
            };
            *slot = if cents.abs() < 1e-4 { 0.0 } else { cents };
        }
        let mut initial_raw_state = [0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize];
        let initial_raw_state_len = raw_state.len().min(initial_raw_state.len());
        initial_raw_state[..initial_raw_state_len]
            .copy_from_slice(&raw_state[..initial_raw_state_len]);
        let mut param_descriptors = [ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: ParameterLabel::from_static("param"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        }; PACKAGE_ABI_MAX_PARAMS as usize];
        let param_count = sorted_params.len().min(param_descriptors.len());
        param_descriptors[..param_count].copy_from_slice(&sorted_params[..param_count]);
        Ok(Box::new(PreparedInstalledInstrument {
            module: self.shared.module.clone(),
            descriptor: self.shared.descriptor,
            sample_rate: context.sample_rate,
            initial_raw_state,
            initial_raw_state_len,
            identity_digest: self.shared.identity.package_sha256,
            parameters: param_descriptors,
            param_count,
            base_values,
            note_detune_cents,
            required_resource_count: state.asset_references().len(),
        }))
    }
}

struct PreparedInstalledInstrument {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    initial_raw_state_len: usize,
    identity_digest: [u8; 32],
    parameters: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    param_count: usize,
    base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    note_detune_cents: [f32; 128],
    required_resource_count: usize,
}

impl PreparedNativeInstrument for PreparedInstalledInstrument {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }

    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(PreparedInstalledInstrumentFactory {
            module: self.module.clone(),
            descriptor: self.descriptor,
            sample_rate: self.sample_rate,
            initial_raw_state: self.initial_raw_state,
            initial_raw_state_len: self.initial_raw_state_len,
            identity_digest: self.identity_digest,
            parameters: self.parameters,
            param_count: self.param_count,
            base_values: self.base_values,
            note_detune_cents: self.note_detune_cents,
            required_resource_count: self.required_resource_count,
        })))
    }
}

/// Inline-only immutable factory for installed instrument packages (`#3002`).
/// Owns zero variable heap buffers; holds only its `PackageModule` generation
/// lease and fixed-size state/parameter metadata.
struct PreparedInstalledInstrumentFactory {
    module: PackageModule,
    descriptor: AbiDescriptor,
    sample_rate: u32,
    initial_raw_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    initial_raw_state_len: usize,
    identity_digest: [u8; 32],
    parameters: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    param_count: usize,
    base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    note_detune_cents: [f32; 128],
    required_resource_count: usize,
}

impl PreparedMutableInstrumentRuntime for PreparedInstalledInstrumentFactory {
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        ((self.descriptor.capabilities & CAP_BORROWED_RESOURCES) != 0)
            .then_some(std::mem::size_of::<Self>())
    }

    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        if (self.descriptor.capabilities & CAP_PARAMETER_EVENTS) != 0 {
            &self.parameters[..self.param_count]
        } else {
            &[]
        }
    }

    fn supports_note_pressure(&self) -> bool {
        (self.descriptor.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.descriptor.reported_latency_frames)
    }

    fn runtime_version(&self) -> u32 {
        self.descriptor.abi_version
    }

    fn declared_twin_bytes(&self) -> usize {
        std::mem::size_of::<InstalledInstrumentRuntime>()
    }

    fn max_events_per_block(&self) -> usize {
        PACKAGE_ABI_MAX_NOTE_EVENTS as usize
    }

    fn max_active_occurrences(&self) -> usize {
        MAX_PACKAGE_VOICES
    }

    fn max_release_tail_frames(&self) -> u64 {
        u64::from(self.descriptor.tail_frames)
    }

    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        let mut instance = self.module.create_instance(self.sample_rate).ok();
        if let Some(inst) = instance.as_mut()
            && (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0
            && self.initial_raw_state_len > 0
        {
            let _ = inst.set_state(&self.initial_raw_state[..self.initial_raw_state_len]);
        }
        Box::new(InstalledInstrumentRuntime {
            instance,
            sample_rate: self.sample_rate,
            capabilities: self.descriptor.capabilities,
            identity_digest: self.identity_digest,
            has_state_persistence: (self.descriptor.capabilities & CAP_STATE_PERSISTENCE) != 0,
            supports_borrowed_resources: (self.descriptor.capabilities & CAP_BORROWED_RESOURCES)
                != 0,
            required_resource_count: self.required_resource_count,
            max_release_tail_frames: u64::from(self.descriptor.tail_frames),
            tail_frames_remaining: 0,
            param_count: self.param_count,
            param_descriptors: self.parameters,
            base_values: self.base_values,
            current_values: self.base_values,
            note_detune_cents: self.note_detune_cents,
            baseline_state: self.initial_raw_state,
            baseline_len: self.initial_raw_state_len,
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
            state_scratch: [0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
            faulted: false,
        })
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct InstalledInstrumentRuntime {
    instance: Option<PackageInstance>,
    sample_rate: u32,
    capabilities: u64,
    identity_digest: [u8; 32],
    has_state_persistence: bool,
    supports_borrowed_resources: bool,
    required_resource_count: usize,
    max_release_tail_frames: u64,
    tail_frames_remaining: u64,
    param_count: usize,
    param_descriptors: [ParameterDescriptor; PACKAGE_ABI_MAX_PARAMS as usize],
    base_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    current_values: [f32; PACKAGE_ABI_MAX_PARAMS as usize],
    note_detune_cents: [f32; 128],
    baseline_state: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    baseline_len: usize,
    active_occurrences: [Option<(u64, u8)>; MAX_PACKAGE_VOICES],
    param_scratch: [AbiParamEvent; PACKAGE_ABI_MAX_PARAM_EVENTS as usize],
    note_scratch: [AbiNoteEvent; PACKAGE_ABI_MAX_NOTE_EVENTS as usize],
    silence_in: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    audio_scratch: [StereoFrame; PACKAGE_ABI_MAX_FRAMES as usize],
    state_scratch: [u8; PACKAGE_ABI_MAX_STATE_BYTES as usize],
    faulted: bool,
}

impl InstalledInstrumentRuntime {
    fn supports_param_events(&self) -> bool {
        (self.capabilities & CAP_PARAMETER_EVENTS) != 0 && self.param_count > 0
    }

    fn supports_note_expression(&self) -> bool {
        (self.capabilities & CAP_NOTE_EXPRESSION) != 0
    }

    fn supports_channel_expression(&self) -> bool {
        (self.capabilities & CAP_CHANNEL_EXPRESSION) != 0
    }

    fn param_index(&self, id: ParameterId) -> Option<usize> {
        self.param_descriptors[..self.param_count]
            .iter()
            .position(|desc| desc.id == id)
    }

    fn translate_event(
        &mut self,
        ev: NativeInstrumentEvent,
        local_offset: u32,
    ) -> Option<AbiNoteEvent> {
        match ev {
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                if let Some(slot) = self.active_occurrences.iter_mut().find(|s| s.is_none()) {
                    *slot = Some((occurrence_id, pitch));
                }
                let detune_cents = self.note_detune_cents[usize::from(pitch.min(127))];
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_ON,
                    note: pitch,
                    channel: 0,
                    reserved0: 0,
                    velocity: f32::from(velocity) / 127.0,
                    detune_cents,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                let slot = self
                    .active_occurrences
                    .iter_mut()
                    .find(|s| matches!(s, Some((id, _)) if *id == occurrence_id))?;
                let pitch = slot.map(|(_, p)| p).unwrap_or(0);
                *slot = None;
                if self.max_release_tail_frames > 0 {
                    self.tail_frames_remaining = self.max_release_tail_frames;
                }
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_OFF,
                    note: pitch,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NotePressure {
                occurrence_id,
                value,
                ..
            } => {
                let pitch = self.active_occurrences.iter().find_map(|s| {
                    s.filter(|(id, _)| *id == occurrence_id.get())
                        .map(|(_, p)| p)
                })?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PRESSURE,
                    note: pitch,
                    channel: 0,
                    reserved0: 0,
                    velocity: f32::from(value) / 127.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                let pitch = self.active_occurrences.iter().find_map(|s| {
                    s.filter(|(id, _)| *id == occurrence_id.get())
                        .map(|(_, p)| p)
                })?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: pitch,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: f32::from(cents),
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                let pitch = self.active_occurrences.iter().find_map(|s| {
                    s.filter(|(id, _)| *id == occurrence_id.get())
                        .map(|(_, p)| p)
                })?;
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_CC,
                    note: NOTE_EVENT_CC_TIMBRE,
                    channel: pitch,
                    reserved0: 0,
                    velocity: f32::from(value) / 127.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                let norm = NativeInstrumentExpression::PitchBend(value).normalized();
                Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: norm * 200.0,
                    reserved1: 0,
                })
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => Some(AbiNoteEvent {
                sample_offset: local_offset,
                kind: NOTE_EVENT_CC,
                note: cc,
                channel: 0,
                reserved0: 0,
                velocity: f32::from(value) / 127.0,
                detune_cents: 0.0,
                reserved1: 0,
            }),
            NativeInstrumentEvent::Expression { expression, .. } => match expression {
                NativeInstrumentExpression::PitchBend(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PITCH_BEND,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: expression.normalized() * 200.0,
                    reserved1: 0,
                }),
                NativeInstrumentExpression::ChannelPressure(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_PRESSURE,
                    note: NOTE_EVENT_CHANNEL_WIDE,
                    channel: 0,
                    reserved0: 0,
                    velocity: expression.normalized(),
                    detune_cents: 0.0,
                    reserved1: 0,
                }),
                NativeInstrumentExpression::ModWheel(_) => Some(AbiNoteEvent {
                    sample_offset: local_offset,
                    kind: NOTE_EVENT_CC,
                    note: 1,
                    channel: 0,
                    reserved0: 0,
                    velocity: expression.normalized(),
                    detune_cents: 0.0,
                    reserved1: 0,
                }),
            },
        }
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

        for sample_offset in 0..frames.len() {
            // Count parameter changes and MIDI events arriving at `sample_offset`.
            let mut param_changes = 0usize;
            if self.supports_param_events() {
                for slot in 0..self.param_count {
                    let desc = self.param_descriptors[slot];
                    let target = values
                        .and_then(|auto| auto.value_at(desc.id, sample_offset))
                        .and_then(|v| param_value_to_f32(desc, v).ok())
                        .unwrap_or(self.base_values[slot]);
                    if target.to_bits() != self.current_values[slot].to_bits() {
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
                    self.faulted = true;
                    return;
                }
                for i in 0..chunk_len {
                    frames[seg_start + i][0] += self.audio_scratch[i][0];
                    frames[seg_start + i][1] += self.audio_scratch[i][1];
                }
                if self.active_occurrences.iter().all(Option::is_none) {
                    self.tail_frames_remaining =
                        self.tail_frames_remaining.saturating_sub(chunk_len as u64);
                }
                seg_start = sample_offset;
                param_count = 0;
                note_count = 0;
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
                    if target.to_bits() != self.current_values[slot].to_bits() {
                        self.current_values[slot] = target;
                        if param_count < self.param_scratch.len() {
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
            }
            for _ in 0..midi_at_sample {
                let ev = events[ev_cursor];
                ev_cursor += 1;
                if let Some(abi_ev) = self.translate_event(ev, local_offset)
                    && note_count < self.note_scratch.len()
                {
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
                self.faulted = true;
                return;
            }
            for i in 0..chunk_len {
                frames[seg_start + i][0] += self.audio_scratch[i][0];
                frames[seg_start + i][1] += self.audio_scratch[i][1];
            }
            if self.active_occurrences.iter().all(Option::is_none) {
                self.tail_frames_remaining =
                    self.tail_frames_remaining.saturating_sub(chunk_len as u64);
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
        if self.required_resource_count > 0 && resources.len() < self.required_resource_count {
            return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
        }
        if events.len() > PACKAGE_ABI_MAX_NOTE_EVENTS as usize {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut active = self.active_occurrences;
        let mut last_offset = 0usize;
        for &ev in events {
            let offset = ev.frame_offset();
            if offset >= frame_count || offset < last_offset {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            last_offset = offset;
            match ev {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    velocity,
                    ..
                } => {
                    if occurrence_id == 0 || pitch > 127 || velocity == 0 || velocity > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if active
                        .iter()
                        .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let Some(slot) = active.iter_mut().find(|s| s.is_none()) else {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    };
                    *slot = Some((occurrence_id, pitch));
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if occurrence_id == 0 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let Some(slot) = active
                        .iter_mut()
                        .find(|s| matches!(s, Some((id, _)) if *id == occurrence_id))
                    else {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    };
                    *slot = None;
                }
                NativeInstrumentEvent::NotePressure {
                    occurrence_id,
                    value,
                    ..
                } => {
                    if !self.supports_note_expression() {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if value > 127
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NotePitchBend {
                    occurrence_id,
                    cents,
                    ..
                } => {
                    if !self.supports_note_expression() {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if !(-4800..=4800).contains(&cents)
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NoteTimbre {
                    occurrence_id,
                    value,
                    ..
                } => {
                    if !self.supports_note_expression() {
                        return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                    }
                    if value > 127
                        || !active
                            .iter()
                            .any(|s| matches!(s, Some((id, _)) if *id == occurrence_id.get()))
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::Expression { expression, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if !expression.is_valid() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if cc > 127 || value > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::PitchBend { value, .. } => {
                    if !self.supports_channel_expression() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    if !(-8192..=8191).contains(&value) {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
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
        self.process_with_optional_automation(events, frames, None, resources);
    }

    fn reset(&mut self) {
        self.faulted = false;
        self.tail_frames_remaining = 0;
        self.current_values = self.base_values;
        // Emit note-off / all-notes-off for every active note so C module clears voices cleanly.
        let mut count = 0usize;
        for slot in &mut self.active_occurrences {
            if let Some((_, pitch)) = slot.take()
                && count < self.note_scratch.len()
            {
                self.note_scratch[count] = AbiNoteEvent {
                    sample_offset: 0,
                    kind: NOTE_EVENT_OFF,
                    note: pitch,
                    channel: 0,
                    reserved0: 0,
                    velocity: 0.0,
                    detune_cents: 0.0,
                    reserved1: 0,
                };
                count += 1;
            }
        }
        if self.supports_channel_expression() && count < self.note_scratch.len() {
            self.note_scratch[count] = AbiNoteEvent {
                sample_offset: 0,
                kind: NOTE_EVENT_ALL_NOTES_OFF,
                note: NOTE_EVENT_CHANNEL_WIDE,
                channel: 0,
                reserved0: 0,
                velocity: 0.0,
                detune_cents: 0.0,
                reserved1: 0,
            };
            count += 1;
        }
        if let Some(inst) = self.instance.as_mut() {
            if count > 0 {
                let _ = inst.process(
                    &self.silence_in[..1],
                    &mut self.audio_scratch[..1],
                    &[],
                    &self.note_scratch[..count],
                );
            }
            if self.has_state_persistence && self.baseline_len > 0 {
                let _ = inst.set_state(&self.baseline_state[..self.baseline_len]);
            }
        }
    }

    fn is_quiescent(&self) -> bool {
        self.active_occurrences.iter().all(Option::is_none) && self.tail_frames_remaining == 0
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|src| {
            src.sample_rate == self.sample_rate && src.identity_digest == self.identity_digest
        })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(src) = previous.as_any().downcast_ref::<Self>() {
            self.active_occurrences = src.active_occurrences;
            self.tail_frames_remaining = src.tail_frames_remaining;
            self.current_values = src.current_values;
            self.faulted = src.faulted;
            if self.has_state_persistence
                && let (Some(src_inst), Some(dst_inst)) = (&src.instance, &mut self.instance)
                && let Ok(len) = src_inst.get_state(&mut self.state_scratch)
            {
                let _ = dst_inst.set_state(&self.state_scratch[..len]);
            }
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
