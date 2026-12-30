//! Control-prepared Lattice factory and allocation-free sample-offset renderer.
//! Voice history is transferable across tuning changes because voices hold
//! fractional key positions and phases, never cached frequency increments.
use super::{
    device::{AUTOMATED, CONTROLS, PARAMETERS, Settings, automation_index, semantics},
    voice_controls::{VoiceFrame, VoiceLanes},
    voices::{MAX_VOICES, Patch, Voices},
};
use hex_lattice::{
    DeviceResources, InstrumentHistoryRetargetPreparation, InstrumentParameterRuntime,
    MutableInstrumentRuntime, NativeInstrumentClock, NativeInstrumentEvent as Event,
    NativeInstrumentExpression as Expression, NativeInstrumentOccurrenceGain as Gain,
    NativeInstrumentRuntimeError as Error, NativeParameterAutomation, PreparedAnalyticNote,
    PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
    StereoFrame, TuningTable,
};
use hex_lattice_contract::{
    DeviceContractError, ParameterDescriptor, ParameterId, ParameterSemantics, ParameterValue,
};
use std::any::Any;

const EVENTS: usize = 259;
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Factory {
    pub settings: Settings,
    pub rate: u32,
    pub tuning: TuningTable,
}

impl PreparedNativeInstrument for Factory {
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        if pitch > 127 || velocity > 127 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        Ok(())
    }
    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn PreparedMutableInstrumentRuntime>>, DeviceContractError> {
        Ok(Some(Box::new(*self)))
    }
}
impl PreparedInstrumentHistoryRetarget for Factory {
    fn declared_fixed_storage_bytes(&self) -> usize {
        size_of::<Self>()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
impl PreparedMutableInstrumentRuntime for Factory {
    fn parameter_automation_descriptors(&self) -> &[ParameterDescriptor] {
        &PARAMETERS
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        semantics(id)
    }
    fn supports_note_pressure(&self) -> bool {
        true
    }
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn resource_factory_inline_bytes(&self) -> Option<usize> {
        Some(size_of::<Self>())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_twin_bytes(&self) -> usize {
        size_of::<Runtime>() + Voices::FILTER_BYTES
    }
    fn max_events_per_block(&self) -> usize {
        EVENTS
    }
    fn max_active_occurrences(&self) -> usize {
        MAX_VOICES
    }
    fn max_release_tail_frames(&self) -> u64 {
        // A trigger can run attack, decay and release after a short gate.
        60 * u64::from(self.rate)
    }
    fn steals_releasing_voices(&self) -> bool {
        true
    }
    fn create_runtime(&self) -> Box<dyn MutableInstrumentRuntime> {
        Box::new(Runtime {
            config: *self,
            voices: Voices::with_matrix(&self.settings.1),
            targets: self.settings,
            bend: 0,
        })
    }
    fn prepare_history_retarget_target(
        &self,
    ) -> Result<InstrumentHistoryRetargetPreparation, DeviceContractError> {
        Ok(InstrumentHistoryRetargetPreparation::Prepared(Box::new(
            *self,
        )))
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
struct Runtime {
    config: Factory,
    voices: Voices,
    targets: Settings,
    bend: i16,
}
impl Runtime {
    fn event(&mut self, p: &Patch, event: Event) {
        match event {
            Event::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => self.voices.on(p, occurrence_id, pitch, velocity),
            Event::NoteOff { occurrence_id, .. } => self.voices.off(p, occurrence_id),
            Event::PitchBend { value, .. }
            | Event::Expression {
                expression: Expression::PitchBend(value),
                ..
            } => {
                self.bend = value;
                self.voices.channel[0] = f64::from(Expression::PitchBend(value).normalized());
            }
            Event::NotePressure {
                occurrence_id,
                value,
                ..
            } => self
                .voices
                .expression(occurrence_id.get(), 0, f64::from(value) / 127.),
            Event::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => self
                .voices
                .expression(occurrence_id.get(), 1, f64::from(value) / 127.),
            Event::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => self
                .voices
                .expression(occurrence_id.get(), 2, f64::from(cents)),
            Event::Expression {
                expression: Expression::ChannelPressure(value),
                ..
            } => self.voices.channel[1] = f64::from(value) / 127.,
            Event::Expression {
                expression: Expression::ModWheel(value),
                ..
            }
            | Event::ControlChange { cc: 1, value, .. } => {
                self.voices.channel[2] = f64::from(value) / 127.
            }
            Event::ControlChange { cc: 121, .. } => {
                self.voices.channel = [0.; 3];
                self.bend = 0;
            }

            Event::ControlChange { cc: 120, .. } => {
                self.voices.reset();
                self.bend = 0;
            }
            _ => {}
        }
    }
    fn render(
        &mut self,
        events: &[Event],
        frames: &mut [StereoFrame],
        gains: &[Gain],
        automation: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        let mut events = events.iter().peekable();
        self.targets = self.config.settings;
        let mut varying = [0usize; AUTOMATED];
        let mut count = 0;
        if let Some(values) = automation.filter(|_| !frames.is_empty()) {
            let ids = values.parameter_ids();
            let ids = &ids[..ids.len().min(AUTOMATED)];
            let mut constants = [None; AUTOMATED];
            let mut fixed = [false; AUTOMATED];
            // Preflight bounds the sorted IDs. An inconclusive provider must
            // still see every sample, including gaps that restore the patch.
            if values
                .classify_block_lanes(
                    frames.len(),
                    &mut constants[..ids.len()],
                    &mut fixed[..ids.len()],
                )
                .is_err()
            {
                fixed.fill(false);
            }
            for (lane, id) in ids.iter().enumerate() {
                let Some(i) = automation_index(*id) else {
                    continue;
                };
                if fixed[lane] {
                    if let Some(value) =
                        constants[lane].filter(|v| CONTROLS[i].validate(*v).is_ok())
                    {
                        self.targets.0[i] = value;
                    }
                } else {
                    varying[count] = i;
                    count += 1;
                }
            }
        }
        let voice_lanes = automation.and_then(VoiceLanes::new);
        let mut patch = self.targets.patch(self.config.rate);
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(values) = automation.filter(|_| count != 0) {
                let mut changed = false;
                for &i in &varying[..count] {
                    let descriptor = CONTROLS[i];
                    let value = values
                        .value_at(descriptor.id, offset)
                        .filter(|v| descriptor.validate(*v).is_ok())
                        .unwrap_or(self.config.settings.0[i]);
                    if self.targets.0[i] != value {
                        self.targets.0[i] = value;
                        changed = true;
                    }
                }
                if changed {
                    patch = self.targets.patch(self.config.rate);
                }
            }
            while let Some(&&e) = events.peek()
                && e.frame_offset() == offset
            {
                self.event(&patch, e);
                events.next();
            }
            let mut current = patch;
            // Without a transport the free-running clock uses 120 bpm.
            let tempo = clock
                .and_then(|c| c.tempo_micro_bpm_at_offset(offset))
                .filter(|v| *v > 0);
            current.bps = tempo.map_or(2., |v| f64::from(v) / 60_000_000.);
            let bend = 200. * f64::from(self.bend) / if self.bend < 0 { 8192. } else { 8191. };
            if self.bend != 0 {
                for layer in &mut current.layers {
                    layer.cents += bend;
                }
            }
            let controls = voice_lanes.map(|lanes| VoiceFrame {
                lanes,
                tempo,
                offset,
                settings: &self.targets,
                bend,
            });
            let out = self.voices.sample_with_modulation(
                &current,
                self.config.rate,
                &self.config.tuning,
                controls,
                |id| {
                    gains
                        .binary_search_by_key(&id, |g| g.occurrence_id())
                        .map_or(1., |i| gains[i].value_at_offset(offset as u64))
                },
            );
            for (dst, sample) in frame.iter_mut().zip(out) {
                *dst += sample as f32;
            }
        }
    }
}
impl MutableInstrumentRuntime for Runtime {
    fn parameter_automation(&mut self) -> Option<&mut dyn InstrumentParameterRuntime> {
        Some(self)
    }
    fn parameter_automation_readonly(&self) -> Option<&dyn InstrumentParameterRuntime> {
        Some(self)
    }
    fn supports_note_pressure(&self) -> bool {
        true
    }
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn active_occurrence_ids(&self, out: &mut [u64]) -> Result<usize, Error> {
        let mut count = 0;
        for id in self.voices.ids() {
            *out.get_mut(count)
                .ok_or(Error::ActiveOccurrenceCapacityExceeded)? = id;
            count += 1;
        }
        out[..count].sort_unstable();
        Ok(count)
    }
    fn preflight_occurrence_gains(&self, events: &[Event], gains: &[Gain]) -> Result<(), Error> {
        if gains.len() > MAX_VOICES + EVENTS || events.len() > EVENTS {
            return Err(Error::EventCapacityExceeded);
        }
        let mut known = [false; MAX_VOICES + EVENTS];
        let mut mark = |id| {
            if let Ok(index) = gains.binary_search_by_key(&id, |gain| gain.occurrence_id()) {
                known[index] = true;
            }
        };
        for id in self.voices.ids() {
            mark(id);
        }
        for event in events {
            if let Event::NoteOn { occurrence_id, .. } = event {
                mark(*occurrence_id);
            }
        }
        if known[..gains.len()].contains(&false) {
            return Err(Error::InvalidOccurrenceGain);
        }
        Ok(())
    }
    fn preflight_events(
        &self,
        events: &[Event],
        frames: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), Error> {
        if events.len() > EVENTS {
            return Err(Error::EventCapacityExceeded);
        }
        if !resources.is_empty() {
            return Err(Error::ResourceUnavailable);
        }
        let mut cursor = 0;
        for &e in events {
            if e.frame_offset() < cursor
                || e.frame_offset() >= frames
                || e.occurrence_id() == Some(0)
            {
                return Err(Error::InvalidEventBatch);
            }
            cursor = e.frame_offset();
            let valid = match e {
                Event::NoteOn {
                    pitch, velocity, ..
                } => pitch <= 127 && velocity <= 127,
                Event::NoteOff { .. } => true,
                Event::ControlChange { cc, value, .. } => cc <= 127 && value <= 127,
                Event::Expression { expression, .. } => expression.is_valid(),
                Event::PitchBend { value, .. } => (-8192..=8191).contains(&value),
                Event::NotePressure { value, .. } | Event::NoteTimbre { value, .. } => value <= 127,
                Event::NotePitchBend { cents, .. } => (-9600..=9600).contains(&cents),
            };
            if !valid {
                return Err(Error::InvalidEventBatch);
            }
        }
        Ok(())
    }
    fn process_block(&mut self, e: &[Event], frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.render(e, frames, &[], None, None);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        e: &[Event],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[Gain],
        _: &dyn DeviceResources,
    ) {
        self.render(e, frames, gains, None, clock);
    }
    fn reset(&mut self) {
        self.voices.reset();
        self.bend = 0;
        self.targets = self.config.settings;
    }
    fn is_quiescent(&self) -> bool {
        self.voices.idle()
    }
    fn can_copy_history_from(&self, prev: &dyn MutableInstrumentRuntime) -> bool {
        prev.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|r| r.config == self.config)
    }
    fn copy_history_from(&mut self, prev: &dyn MutableInstrumentRuntime) {
        if let Some(r) = prev
            .as_any()
            .downcast_ref::<Self>()
            .filter(|r| r.config == self.config)
        {
            self.voices.copy_history(&r.voices, false);
            self.bend = r.bend;
            self.targets = r.targets;
        }
    }
    fn can_retarget_history_from(
        &self,
        prev: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        proof.as_any().downcast_ref::<Factory>() == Some(&self.config)
            && prev.as_any().downcast_ref::<Self>().is_some_and(|r| {
                r.config.rate == self.config.rate
                    && r.config.settings.0[33..38] == self.config.settings.0[33..38]
            })
    }
    fn retarget_history_from(
        &mut self,
        prev: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if self.can_retarget_history_from(prev, proof)
            && let Some(r) = prev.as_any().downcast_ref::<Self>()
        {
            self.voices.copy_history(&r.voices, true);
            self.bend = r.bend;
        }
    }
    fn fixed_storage_bytes(&self) -> usize {
        size_of::<Self>() + Voices::FILTER_BYTES
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}
impl InstrumentParameterRuntime for Runtime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        &PARAMETERS
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        semantics(id)
    }
    fn copy_targets(&self, out: &mut [Option<ParameterValue>]) -> Result<(), Error> {
        if out.len() != AUTOMATED {
            return Err(Error::InvalidParameterAutomation);
        }
        for (dst, d) in out.iter_mut().zip(&PARAMETERS) {
            *dst = Some(self.targets.0[d.id.value() as usize - 1]);
        }
        Ok(())
    }
    fn preflight(
        &self,
        e: &[Event],
        frames: usize,
        _: Option<&dyn NativeInstrumentClock>,
        gains: &[Gain],
        values: &dyn NativeParameterAutomation,
        r: &dyn DeviceResources,
    ) -> Result<(), Error> {
        self.preflight_events(e, frames, r)?;
        self.preflight_occurrence_gains(e, gains)?;
        let ids = values.parameter_ids();
        if ids.len() > AUTOMATED
            || ids.iter().any(|id| automation_index(*id).is_none())
            || ids.windows(2).any(|w| w[0] >= w[1])
        {
            return Err(Error::InvalidParameterAutomation);
        }
        Ok(())
    }
    fn process(
        &mut self,
        e: &[Event],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[Gain],
        values: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) {
        self.render(e, frames, gains, Some(values), clock);
    }
}
