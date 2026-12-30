//! Voice lifecycle, event application, and `InstrumentParameterRuntime` impl for harmonic runtime.

use super::*;

impl Runtime {
    pub(in super::super) fn current_parameters(&self) -> [f64; 12] {
        self.parameters.map_or_else(
            || self.factory.parameters(),
            |r| r.at(self.factory.parameters()),
        )
    }
    pub(in super::super) fn expire(&mut self) {
        let release = self.factory.configuration.release_frames();
        for voice in &mut self.voices {
            if voice.id == 0 || voice.gate.is_none() {
                continue;
            }
            let finished = if self.factory.settings.global.active {
                voice.drain >= quality::TAIL as u32
            } else if self.factory.companion_active {
                voice.machines.iter().all(|machine| {
                    machine
                        .as_ref()
                        .is_some_and(|machine| machine.finished(voice.age))
                })
            } else {
                voice.gate.is_some_and(|gate| {
                    voice.age >= gate.saturating_add(voice.release_frames(release))
                })
            };
            if finished {
                *voice = Voice::default();
            }
        }
    }
    pub(in super::super) fn apply(
        &mut self,
        event: NativeInstrumentEvent,
        origin: u64,
        beat: Option<u64>,
        running: Option<bool>,
    ) -> Result<(), Error> {
        if self.factory.settings.global.active {
            return self.apply_global(event, origin, beat, running);
        }
        match event {
            NativeInstrumentEvent::NotePressure { .. } => {
                return Err(Error::UnsupportedNotePressure);
            }
            NativeInstrumentEvent::NotePitchBend {
                occurrence_id,
                cents,
                ..
            } => {
                if !(-9_600..=9_600).contains(&cents) {
                    return Err(Error::InvalidEventBatch);
                }
                if let Some(voice) = self.voices.iter_mut().find(|v| v.id == occurrence_id.get()) {
                    voice.pitch_offset_cents = cents;
                }
            }
            NativeInstrumentEvent::NoteTimbre {
                occurrence_id,
                value,
                ..
            } => {
                if value > 127 {
                    return Err(Error::InvalidEventBatch);
                }
                if let Some(voice) = self.voices.iter_mut().find(|v| v.id == occurrence_id.get()) {
                    voice.timbre = value;
                }
            }
            NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                if cc > 127 || value > 127 {
                    return Err(Error::InvalidEventBatch);
                }
                if cc == 1 || cc == 74 {
                    self.cc_timbre = value;
                } else if cc == 121 {
                    self.cc_timbre = 0;
                    self.channel_pitch_bend = 0;
                }
            }
            NativeInstrumentEvent::PitchBend { value, .. } => {
                if !(-8192..=8191).contains(&value) {
                    return Err(Error::InvalidEventBatch);
                }
                self.channel_pitch_bend = value;
            }
            NativeInstrumentEvent::Expression { .. } => return Err(Error::InvalidEventBatch),
            NativeInstrumentEvent::NoteOn {
                occurrence_id,
                pitch,
                velocity,
                ..
            } => {
                if occurrence_id == 0 || self.voices.iter().any(|v| v.id == occurrence_id) {
                    return Err(Error::InvalidEventBatch);
                }
                let prepared = self
                    .factory
                    .prepare_voice(pitch, velocity, origin, beat, running)?;
                let capacity = self.factory.capacity();
                let voice = self.voices[..capacity]
                    .iter_mut()
                    .find(|v| v.id == 0)
                    .ok_or(Error::EventCapacityExceeded)?;
                *voice = Voice {
                    id: occurrence_id,
                    ..prepared
                };
            }
            NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                let voice = self
                    .voices
                    .iter_mut()
                    .find(|v| v.id == occurrence_id)
                    .ok_or(Error::InvalidEventBatch)?;
                if voice.gate.is_some() {
                    return Err(Error::InvalidEventBatch);
                }
                voice.gate = Some(voice.age);
                for machine in voice.machines.iter_mut().flatten() {
                    machine.note_off(voice.age);
                }
                if let Some(pe) = &mut voice.pitch_env {
                    pe.note_off(voice.age);
                }
                if let Some(fe) = &mut voice.filter_env {
                    fe.note_off(voice.age);
                }
                if let Some(le) = &mut voice.lfo_env {
                    le.note_off(voice.age);
                }
                self.expire();
            }
        }
        Ok(())
    }
}

impl InstrumentParameterRuntime for Runtime {
    fn descriptors(&self) -> &[ParameterDescriptor] {
        self.factory.parameter_automation_descriptors()
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        automation::parameter_semantics(parameter)
    }
    fn copy_targets(&self, output: &mut [Option<ParameterValue>]) -> Result<(), Error> {
        if output.len() != self.descriptors().len() {
            return Err(Error::InvalidParameterAutomation);
        }
        for (i, slot) in output.iter_mut().enumerate() {
            let index = if self.factory.envelope_groups == 0 {
                i
            } else {
                automation::COPY_ORDER[i]
            };
            *slot = Some(ParameterValue::Float(self.last_targets[index]));
        }
        Ok(())
    }
    fn preflight(
        &self,
        _: &[NativeInstrumentEvent],
        _: usize,
        _: Option<&dyn NativeInstrumentClock>,
        _: &[NativeInstrumentOccurrenceGain],
        _: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), Error> {
        Ok(())
    }
    fn process(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        values: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) {
        if frames.len() > MAX_INSTRUMENT_AUTOMATION_FRAMES {
            return;
        }
        let mut present_mask: automation::TargetMask = 0;
        let ids = values.parameter_ids();
        for &id in ids {
            if let Some(index) = automation::target_index(id) {
                present_mask |= 1_u128 << index;
            }
        }
        // Resident graphs reserve live controls even without authored lanes.
        // Preserve the mask (including filter and pitch processing), but skip
        // scalar lookups only when every sample selects the prepared base.
        let mut constants = [None; automation::TARGET_COUNT];
        let idle = !values.has_voice_modulation()
            && constants.get_mut(..ids.len()).is_some_and(|block| {
                matches!(values.constant_block_values(frames.len(), block), Ok(true))
                    && block.iter().all(Option::is_none)
            });
        self.process_inner(
            events,
            frames,
            clock,
            gains,
            (!idle).then_some(values),
            present_mask,
        );
    }
}
