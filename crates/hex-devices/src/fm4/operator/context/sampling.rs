//! Envelope/waveform sampling, feedback parameter helpers, and `PreparedOperatorNote` encoding.

use super::*;

impl PreparedOperatorConfiguration {
    pub(crate) fn prepared_envelopes(&self) -> PreparedOperatorEnvelopes {
        self.envelopes
    }

    pub(crate) fn envelope_levels(&self, age: u64, gate: u64) -> [f64; 4] {
        self.envelopes.levels(age, gate)
    }

    pub(crate) fn has_uniform_envelopes(&self) -> bool {
        self.envelopes.is_uniform()
    }

    pub(crate) fn uniform_envelope_levels(&self, age: u64, gate: u64) -> [f64; 4] {
        self.envelopes.uniform_levels(age, gate)
    }

    #[inline]
    pub(crate) fn uniform_held_level(&self, age: u64) -> f64 {
        self.envelopes.uniform_held_level(age)
    }

    #[inline]
    pub(crate) fn uniform_level_with_gate_held(&self, age: u64, gate: u64, gate_held: f64) -> f64 {
        self.envelopes
            .uniform_level_with_gate_held(age, gate, gate_held)
    }

    #[inline]
    pub(crate) fn held_levels(&self, age: u64) -> [f64; 4] {
        self.envelopes.held_levels(age)
    }

    #[inline]
    pub(crate) fn levels_with_gate_held(
        &self,
        age: u64,
        gate: u64,
        gate_held: [f64; 4],
    ) -> [f64; 4] {
        self.envelopes.levels_with_gate_held(age, gate, gate_held)
    }

    #[inline]
    pub(crate) fn oscillator_phases(&self) -> [u64; OPERATORS] {
        self.configuration.phases
    }

    pub(crate) fn has_modulation(&self) -> bool {
        self.configuration.routing.has_modulation()
    }

    /// Borrow a provider-owned waveform law while preserving original routing,
    /// envelope, velocity and phase arithmetic. No preparation occurs here.
    // Specialize the render loop for its borrowed waveform sampler. The caller
    // computes `has_modulation` once from this immutable configuration.
    #[inline(always)]
    pub(crate) fn sample_with_waveform_sampler(
        &self,
        note: &PreparedOperatorNote,
        frame: OperatorSampleFrame,
        filter: Option<(
            &mut [crate::operator_filter::Carrier; 4],
            crate::operator_filter::Frame,
        )>,
        mut sample: impl FnMut(usize, u64, u64) -> f32,
    ) -> (f32, [f64; 4]) {
        let OperatorSampleFrame {
            mut amplitudes,
            phases,
            previous,
            levels,
            carriers,
            feedback,
            has_modulation,
        } = frame;
        if note.amplitude_velocity_active {
            super::scale_operator_amplitudes(&mut amplitudes, note.amplitude_velocity_scales);
        }
        let mut signals = [0.0; 4];
        let mut raw = [0.0; 4];
        for target_u8 in self.configuration.routing.order() {
            let target = usize::from(target_u8);
            if levels[target] == 0.0 {
                continue;
            }
            let mut modulation = if has_modulation {
                self.configuration.routing.modulation_sum(target, &signals)
            } else {
                0.0
            };
            if feedback[target] != 0.0 {
                modulation += feedback[target] * previous[target];
            }
            let mut phase = phases[target].wrapping_add(self.configuration.phases[target]);
            if modulation != 0.0 {
                phase = phase.wrapping_add(crate::fm4::phase_from_turns(modulation));
            }
            raw[target] = f64::from(sample(target, phase, note.steps[target])) * levels[target];
            signals[target] = raw[target] * amplitudes[target];
        }
        let output: f64 = if let Some((filters, frame)) = filter {
            (0..4)
                .map(|i| filters[i].process(raw[i], frame) * amplitudes[i] * carriers[i])
                .sum()
        } else {
            signals
                .iter()
                .zip(carriers)
                .map(|(signal, weight)| signal * weight)
                .sum()
        };
        ((output * note.velocity) as f32, signals)
    }

    pub(crate) fn harmonic_initial_phases(note: &PreparedOperatorNote, age: u64) -> [u64; 4] {
        note.steps.map(|step| step.wrapping_mul(age))
    }

    pub(crate) fn note_matches_configuration(&self, note: &PreparedOperatorNote) -> bool {
        if note.key_scaling != self.key_amounts.iter().any(|amount| *amount != 0.0)
            || note
                .amplitude_velocity_scales
                .iter()
                .enumerate()
                .any(|(i, scale)| *scale > if self.key_amounts[i] == 0.0 { 1.0 } else { 8.0 })
        {
            return false;
        }
        if self.all_sine {
            return note.harmonic_caps == 0;
        }
        let caps = unpack_caps(note.harmonic_caps);
        (0..OPERATORS).all(|index| {
            if self.waveforms[index] == OperatorWaveform::Sine {
                caps[index] == 0
            } else {
                is_canonical_harmonic_cap(note.steps[index], caps[index])
            }
        })
    }

    pub(in super::super) fn feedback_amounts_are_valid(
        &self,
        feedback_turns: [f64; OPERATORS],
    ) -> bool {
        if feedback_turns
            .iter()
            .any(|amount| !amount.is_finite() || !(0.0..=1.0).contains(amount))
        {
            return false;
        }
        (0..OPERATORS).all(|target| {
            feedback_turns[target] == 0.0
                || (0..OPERATORS).all(|source| {
                    source == target
                        || self.configuration.routing.modulation_weight(source, target) == 0.0
                })
        })
    }

    pub(crate) fn feedback_parameters(
        &self,
        feedback_turns: [f64; OPERATORS],
    ) -> Result<OperatorFeedbackParameters, Invalid> {
        if !self.feedback_amounts_are_valid(feedback_turns) {
            return Err(Invalid("invalid Operator feedback retarget values"));
        }
        Ok(self.validated_feedback_parameters(feedback_turns))
    }

    /// Build parameters for feedback already accepted by `feedback_parameters`
    /// on control. Render paths use this so they never revalidate or fail.
    pub(crate) fn validated_feedback_parameters(
        &self,
        feedback_turns: [f64; OPERATORS],
    ) -> OperatorFeedbackParameters {
        OperatorFeedbackParameters {
            oscillator_levels: self.oscillator_levels,
            carrier_weights: self.configuration.routing.carriers,
            feedback_turns,
        }
    }

    /// Immutable enable continuation: borrow the unchanged note and override
    /// only validated levels, with zero feedback. No owners or voice limits.
    pub(crate) fn sample_with_oscillator_levels(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        age_frames: u64,
        gate_frames: u64,
        levels: [f64; OPERATORS],
    ) -> Result<f32, Invalid> {
        if levels
            .iter()
            .any(|level| !level.is_finite() || !(0.0..=8.0).contains(level))
            || !self.note_matches_configuration(note)
        {
            return Err(Invalid("invalid Operator enable continuation"));
        }
        let mut parameters = self.feedback_parameters([0.0; OPERATORS])?;
        parameters.oscillator_levels = levels;
        Ok(self
            .sample_with_feedback_parameters(
                table,
                note,
                age_frames,
                gate_frames,
                parameters,
                [0.0; OPERATORS],
            )
            .0)
    }

    pub(crate) const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) const fn configuration_id(&self) -> u64 {
        self.configuration_id
    }

    #[cfg(test)]
    pub(crate) const fn effective_oscillator_levels(&self) -> [f64; OPERATORS] {
        self.oscillator_levels
    }

    pub(crate) fn retarget_compatible_with(&self, target: &PreparedOperatorConfiguration) -> bool {
        self.sample_rate == target.sample_rate
            && self.ratios == target.ratios
            && self.tuning == target.tuning
            && self.fine_offsets_hz == target.fine_offsets_hz
            && self.configuration.phases == target.configuration.phases
            && self
                .configuration
                .routing
                .same_modulation_and_order(&target.configuration.routing)
            && self.envelopes == target.envelopes
            && self.waveforms == target.waveforms
            && self.amplitude_velocity == target.amplitude_velocity
            && self.key_amounts == target.key_amounts
            && self.oscillator_velocity == target.oscillator_velocity
            && self.oscillator_quantize == target.oscillator_quantize
    }

    pub(crate) fn identical_to(&self, target: &PreparedOperatorConfiguration) -> bool {
        self.retarget_compatible_with(target)
            && self.oscillator_levels == target.oscillator_levels
            && self.configuration.routing.carriers == target.configuration.routing.carriers
    }

    pub(in super::super) fn sample_with_feedback(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        age_frames: u64,
        gate_frames: u64,
        feedback_turns: [f64; OPERATORS],
        previous_outputs: [f64; OPERATORS],
    ) -> (f32, [f64; OPERATORS]) {
        let mut amplitudes = self.envelopes.levels(age_frames, gate_frames);
        if amplitudes.iter().all(|amplitude| *amplitude == 0.0) {
            return (0.0, [0.0; OPERATORS]);
        }
        if note.amplitude_velocity_active {
            super::scale_operator_amplitudes(&mut amplitudes, note.amplitude_velocity_scales);
        }
        let phase_modulation =
            std::array::from_fn(|index| previous_outputs[index] * feedback_turns[index]);
        let (routed, signals) = if self.all_sine {
            self.configuration.routed_output_with_feedback::<true>(
                table,
                age_frames,
                &note.steps,
                amplitudes,
                phase_modulation,
            )
        } else if let Some(bank) = self.waveform_bank {
            let harmonic_caps = unpack_caps(note.harmonic_caps);
            self.configuration
                .routed_output_with_waveforms_and_feedback(
                    table,
                    bank,
                    (age_frames, &note.steps),
                    amplitudes,
                    (&self.waveforms, &harmonic_caps),
                    phase_modulation,
                )
        } else {
            return (0.0, [0.0; OPERATORS]);
        };
        ((routed * note.velocity) as f32, signals)
    }

    #[inline]
    pub(in super::super) fn sample_with_feedback_parameters(
        &self,
        table: &SineTable,
        note: &PreparedOperatorNote,
        age_frames: u64,
        gate_frames: u64,
        parameters: OperatorFeedbackParameters,
        previous_outputs: [f64; OPERATORS],
    ) -> (f32, [f64; OPERATORS]) {
        let mut configuration = self.configuration;
        configuration.levels = parameters.oscillator_levels;
        configuration
            .routing
            .set_carriers(parameters.carrier_weights);
        let mut amplitudes = self.envelopes.levels(age_frames, gate_frames);
        if amplitudes.iter().all(|amplitude| *amplitude == 0.0) {
            return (0.0, [0.0; OPERATORS]);
        }
        if note.amplitude_velocity_active {
            super::scale_operator_amplitudes(&mut amplitudes, note.amplitude_velocity_scales);
        }
        let phase_modulation =
            std::array::from_fn(|index| previous_outputs[index] * parameters.feedback_turns[index]);
        let (routed, signals) = if self.all_sine {
            configuration.routed_output_with_feedback::<true>(
                table,
                age_frames,
                &note.steps,
                amplitudes,
                phase_modulation,
            )
        } else if let Some(bank) = self.waveform_bank {
            let harmonic_caps = unpack_caps(note.harmonic_caps);
            configuration.routed_output_with_waveforms_and_feedback(
                table,
                bank,
                (age_frames, &note.steps),
                amplitudes,
                (&self.waveforms, &harmonic_caps),
                phase_modulation,
            )
        } else {
            return (0.0, [0.0; OPERATORS]);
        };
        ((routed * note.velocity) as f32, signals)
    }
}

impl PreparedOperatorNote {
    /// Leave one oscillator out of this note with a legal stand-in step.
    pub(super) fn silence_oscillator(&mut self, index: usize) {
        self.steps[index] = super::tuning::SILENCED_STEP;
        self.amplitude_velocity_scales[index] = 0.0;
        self.amplitude_velocity_active = true;
    }

    pub(crate) fn midi_origin(self) -> (u8, u8) {
        (self.pitch, self.midi_velocity)
    }

    #[inline]
    pub(crate) fn velocity_gain(self) -> f64 {
        self.velocity
    }

    #[inline]
    pub(crate) fn amplitude_velocity_scale(self, operator: usize) -> Option<f64> {
        self.amplitude_velocity_active
            .then(|| f64::from(self.amplitude_velocity_scales[operator]))
    }
    /// Encode only the already prepared phase increments and velocity. The
    /// shared-context host supplies the configuration separately.
    pub(crate) fn into_shared_payload(
        self,
    ) -> [u64; hex_lattice::SHARED_ANALYTIC_NOTE_PAYLOAD_WORDS] {
        let mut payload = [0; hex_lattice::SHARED_ANALYTIC_NOTE_PAYLOAD_WORDS];
        payload[..OPERATORS].copy_from_slice(&self.steps);
        payload[OPERATORS] = self.velocity.to_bits();
        payload[5] = u64::from(
            self.harmonic_caps
                | if self.key_scaling { 1 << 30 } else { 0 }
                | if self.amplitude_velocity_active {
                    1 << 31
                } else {
                    0
                },
        );
        payload[5] |= (0x4f50_u64 << 48)
            | (u64::from(self.pitch) << 32)
            | (u64::from(self.midi_velocity) << 40);
        payload[6] = u64::from(self.amplitude_velocity_scales[0].to_bits())
            | (u64::from(self.amplitude_velocity_scales[1].to_bits()) << 32);
        payload[7] = u64::from(self.amplitude_velocity_scales[2].to_bits())
            | (u64::from(self.amplitude_velocity_scales[3].to_bits()) << 32);
        payload
    }

    /// Decode the private, control-created payload without allocation. Reject
    /// malformed values defensively; supported notes are emitted by
    /// `PreparedOperatorConfiguration::prepare_note` above.
    pub(crate) fn from_shared_payload(
        payload: &[u64; hex_lattice::SHARED_ANALYTIC_NOTE_PAYLOAD_WORDS],
    ) -> Option<Self> {
        let steps = std::array::from_fn(|index| payload[index]);
        if payload[5] >> 48 != 0x4f50 {
            return None;
        }
        let pitch = ((payload[5] >> 32) & 255) as u8;
        let midi_velocity = ((payload[5] >> 40) & 255) as u8;
        if pitch > 127 || !(1..=127).contains(&midi_velocity) {
            return None;
        }
        let encoded_caps = payload[5] as u32;
        let amplitude_velocity_active = encoded_caps & (1 << 31) != 0;
        let key_scaling = encoded_caps & (1 << 30) != 0;
        let harmonic_caps = encoded_caps & !((1 << 31) | (1 << 30));
        if steps.contains(&0) || unpack_caps(harmonic_caps).iter().any(|cap| *cap >= 10) {
            return None;
        }
        let velocity = f64::from_bits(payload[OPERATORS]);
        if !velocity.is_finite() || velocity != f64::from(midi_velocity) / 127.0 {
            return None;
        }
        let amplitude_velocity_scales =
            if payload[6] == 0 && payload[7] == 0 && !amplitude_velocity_active {
                // Earlier Operator contexts left these two words reserved-zero.
                [1.0; OPERATORS]
            } else {
                let unpack = |word: u64| {
                    [
                        f32::from_bits(word as u32),
                        f32::from_bits((word >> 32) as u32),
                    ]
                };
                let [a, b] = unpack(payload[6]);
                let [c, d] = unpack(payload[7]);
                [a, b, c, d]
            };
        if amplitude_velocity_scales.iter().any(|scale| {
            !scale.is_finite() || !(0.0..=if key_scaling { 8.0 } else { 1.0 }).contains(scale)
        }) || amplitude_velocity_active != (amplitude_velocity_scales != [1.0; OPERATORS])
        {
            return None;
        }
        Some(Self {
            pitch,
            midi_velocity,
            key_scaling,
            steps,
            velocity,
            harmonic_caps,
            amplitude_velocity_active,
            amplitude_velocity_scales,
        })
    }
}

pub(super) const fn pack_caps(caps: [u8; OPERATORS]) -> u32 {
    u32::from_le_bytes(caps)
}

pub(super) const fn unpack_caps(packed: u32) -> [u8; OPERATORS] {
    packed.to_le_bytes()
}
