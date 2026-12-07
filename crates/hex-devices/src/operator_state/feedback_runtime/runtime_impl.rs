//! `MutableInstrumentRuntime` and `VoiceHistory` implementations for `OperatorFeedbackRuntime`.

use super::*;

impl MutableInstrumentRuntime for OperatorFeedbackRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        true
    }
    fn supports_occurrence_gain(&self) -> bool {
        true
    }
    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, hex_lattice::NativeInstrumentRuntimeError> {
        super::super::occurrence_gain::active_ids(
            self.voices
                .iter()
                .filter(|v| v.voice.is_some())
                .map(|v| v.occurrence_id),
            output,
        )
    }
    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
    ) -> Result<(), hex_lattice::NativeInstrumentRuntimeError> {
        super::super::occurrence_gain::preflight(
            self.voices
                .iter()
                .filter(|v| v.voice.is_some())
                .map(|v| v.occurrence_id),
            events,
            gains,
        )
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > MAX_EVENTS {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        let mut proof = self.proof();
        let mut previous_offset = 0;
        for event in events.iter().copied() {
            let offset = event.frame_offset();
            if offset >= frame_count || offset < previous_offset {
                return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
            }
            Self::advance_proof(&mut proof, offset - previous_offset, self.release_frames)?;
            match event {
                NativeInstrumentEvent::NotePressure { .. } => {
                    return Err(NativeInstrumentRuntimeError::UnsupportedNotePressure);
                }
                NativeInstrumentEvent::ControlChange { cc, value, .. } => {
                    if cc > 127 || value > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::PitchBend { value, .. } => {
                    if !(-8192..=8191).contains(&value) {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NotePitchBend { cents, .. } => {
                    if !(-9_600..=9_600).contains(&cents) {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::NoteTimbre { value, .. } => {
                    if value > 127 {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                }
                NativeInstrumentEvent::Expression { .. } => {
                    return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                }
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    velocity,
                    ..
                } => {
                    if occurrence_id == 0
                        || proof
                            .iter()
                            .any(|voice| voice.active && voice.occurrence_id == occurrence_id)
                        || self
                            .configuration
                            .prepare_feedback_voice(pitch, velocity, self.feedback_turns)
                            .is_err()
                    {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    let elapsed_at_event = if self.retarget.is_some() {
                        self.retarget_elapsed
                            .checked_add(
                                u32::try_from(offset)
                                    .map_err(|_| NativeInstrumentRuntimeError::InvalidEventBatch)?,
                            )
                            .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?
                    } else {
                        0
                    };
                    if let Some(ramp) = self.retarget
                        && elapsed_at_event < ramp.frames()
                    {
                        self.configuration
                            .prepare_feedback_voice(pitch, velocity, self.feedback_turns)
                            .and_then(|mut voice| {
                                voice.enroll_in_retarget(
                                    &self.configuration,
                                    &ramp,
                                    elapsed_at_event,
                                )?;
                                Ok(voice)
                            })
                            .map_err(|_| NativeInstrumentRuntimeError::InvalidEventBatch)?;
                    }
                    let slot = proof
                        .iter_mut()
                        .find(|voice| !voice.active)
                        .ok_or(NativeInstrumentRuntimeError::EventCapacityExceeded)?;
                    *slot = VoiceProof {
                        occurrence_id,
                        age_frames: 0,
                        gate_frame: None,
                        active: true,
                    };
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    let voice = proof
                        .iter_mut()
                        .find(|voice| voice.active && voice.occurrence_id == occurrence_id)
                        .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
                    if voice.gate_frame.is_some() {
                        return Err(NativeInstrumentRuntimeError::InvalidEventBatch);
                    }
                    voice
                        .age_frames
                        .checked_add(self.release_frames)
                        .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
                    voice.gate_frame = Some(voice.age_frames);
                    if self.release_frames == 0 {
                        *voice = VoiceProof::default();
                    }
                }
            }
            previous_offset = offset;
        }
        let remaining = frame_count
            .checked_sub(previous_offset)
            .ok_or(NativeInstrumentRuntimeError::InvalidEventBatch)?;
        Self::advance_proof(&mut proof, remaining, self.release_frames)?;
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], _resources);
    }
    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        _clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
        gains: &[hex_lattice::NativeInstrumentOccurrenceGain],
        _resources: &dyn hex_lattice::DeviceResources,
    ) {
        // The lattice pair calls this only after generic and device preflight.
        // The exact immutable configuration and events were validated there;
        // admitted note construction and sampling are allocation-free.
        let mut event_index = 0;
        for (frame_index, frame) in frames.iter_mut().enumerate() {
            while events
                .get(event_index)
                .is_some_and(|event| event.frame_offset() == frame_index)
            {
                self.apply_event(events[event_index]);
                event_index += 1;
            }
            self.process_voice_sample(frame, frame_index, gains);
        }
    }

    fn reset(&mut self) {
        self.voices = [VoiceSlot::EMPTY; MAX_VOICES];
        self.active_mask = 0;
        self.retarget = None;
        self.retarget_elapsed = 0;
    }

    fn is_quiescent(&self) -> bool {
        self.active_mask == 0
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| {
                self.compatibility_state == previous.compatibility_state
                    && self.sample_rate == previous.sample_rate
                    && self.feedback_turns == previous.feedback_turns
                    && self.release_frames == previous.release_frames
                    && std::ptr::eq(self.sine_table, previous.sine_table)
                    && self.can_copy_history_from_runtime(previous)
            })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        if let Some(previous) = previous.as_any().downcast_ref::<Self>()
            && self.can_copy_history_from(previous)
        {
            let rebound = match previous.retarget {
                Some(ramp) => match ramp.rebind_target_after_exact_history_copy(
                    &previous.configuration,
                    &self.configuration,
                    previous.retarget_elapsed,
                ) {
                    Ok(rebound) => Some(rebound),
                    Err(_) => return,
                },
                None => None,
            };
            self.voices = previous.voices;
            self.active_mask = previous.active_mask;
            if let (Some(original), Some(rebound)) = (previous.retarget, rebound) {
                for slot in &mut self.voices {
                    if let Some(voice) = slot.voice.as_mut() {
                        let _ = voice.rebind_after_exact_history_copy_with_ramp(
                            &previous.configuration,
                            &self.configuration,
                            Some((&original, &rebound, previous.retarget_elapsed)),
                        );
                    }
                }
                self.retarget = Some(rebound);
                self.retarget_elapsed = previous.retarget_elapsed;
            } else {
                for slot in &mut self.voices {
                    if let Some(voice) = slot.voice.as_mut() {
                        let _ = voice.rebind_after_exact_history_copy_with_ramp(
                            &previous.configuration,
                            &self.configuration,
                            None,
                        );
                    }
                }
                self.retarget = None;
                self.retarget_elapsed = 0;
            }
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let (Some(previous), Some(proof)) = (
            previous.as_any().downcast_ref::<Self>(),
            proof
                .as_any()
                .downcast_ref::<OperatorFeedbackHistoryRetarget>(),
        ) else {
            return false;
        };
        self.can_retarget_from(previous, proof)
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if let (Some(previous), Some(proof)) = (
            previous.as_any().downcast_ref::<Self>(),
            proof
                .as_any()
                .downcast_ref::<OperatorFeedbackHistoryRetarget>(),
        ) && self.can_retarget_from(previous, proof)
        {
            self.apply_retarget_from(previous, proof);
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        size_of::<Self>()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl super::super::harmonic_runtime::VoiceHistory for OperatorFeedbackRuntime {
    fn voice(&self, index: usize) -> Option<super::super::harmonic_runtime::Voice> {
        use super::super::harmonic_runtime::Voice;
        let old = self.voices.get(index)?;
        let Some(voice) = old.voice else {
            return Some(Voice::default());
        };
        let (note, age, gate, previous) = voice.harmonic_snapshot();
        Some(Voice {
            note,
            phases: PreparedOperatorConfiguration::harmonic_initial_phases(&note, age),
            previous,
            age,
            gate,
            id: old.occurrence_id,
            ..Voice::default()
        })
    }
}

pub(in super::super::super) fn export_harmonic_history(
    runtime: &dyn MutableInstrumentRuntime,
) -> Option<super::super::harmonic_runtime::Legacy<'_>> {
    use super::super::harmonic_runtime::{
        Legacy, ParameterRamp, builtin_spectrum, parameter_words,
    };
    let runtime = runtime.as_any().downcast_ref::<OperatorFeedbackRuntime>()?;
    let mut base = [0; super::super::ENABLE_PAYLOAD_BYTES];
    base[..FEEDBACK_PAYLOAD_BYTES].copy_from_slice(&runtime.compatibility_state);
    for (i, word) in super::super::lfo::LfoSettings::default()
        .0
        .iter()
        .enumerate()
    {
        base[FEEDBACK_PAYLOAD_BYTES + i * 4..FEEDBACK_PAYLOAD_BYTES + i * 4 + 4]
            .copy_from_slice(&word.to_le_bytes());
    }
    for i in 0..4 {
        base[super::super::LFO_PAYLOAD_BYTES + i * 4..super::super::LFO_PAYLOAD_BYTES + i * 4 + 4]
            .copy_from_slice(&1u32.to_le_bytes());
    }
    let parameters = parameter_words(
        runtime
            .configuration
            .feedback_parameters(runtime.feedback_turns)
            .ok()?,
    );
    let ramp = if let Some(r) = runtime.retarget {
        Some(ParameterRamp {
            source: parameter_words(r.values_at(0).ok()?),
            elapsed: runtime.retarget_elapsed,
            frames: r.frames(),
        })
    } else {
        None
    };
    let spectrum = builtin_spectrum(&base)?;
    Some(Legacy {
        fine_offsets: runtime.configuration.fine_offsets_hz(),
        pitch_keytrack: runtime.configuration.pitch_keytrack_percent(),
        tuning: None,
        rate: runtime.sample_rate,
        companion: super::super::companion::Settings::default(),
        local_frame: 0,
        base,
        voices: runtime,
        parameters,
        ramp,
        phase: (0.0, 0),
        source: spectrum,
        target: spectrum,
        elapsed: 1,
        frames: 1,
        filter: super::super::harmonic_runtime::FilterTrajectory::inactive(runtime.sample_rate),
    })
}
