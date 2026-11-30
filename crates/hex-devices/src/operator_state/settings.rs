//! Validated control-side Operator settings, versioned codec, and standalone preparation.
use super::{
    CATALOG_STATE_VERSION, COMPANION_PAYLOAD_BYTES, COMPANION_STATE_VERSION, CORE_FIELDS,
    ENABLE_PAYLOAD_BYTES, ENABLE_STATE_VERSION, ENVELOPE_FIELDS, FEEDBACK_COUNT,
    FEEDBACK_PAYLOAD_BYTES, FEEDBACK_STATE_VERSION, FIELD_COUNT, FILTER_ENV_STATE_VERSION,
    FILTER_PAYLOAD_BYTES, FILTER_SHAPER_STATE_VERSION, FINE_PAYLOAD_BYTES, FINE_STATE_VERSION,
    FLOAT_PARAMETER_COUNT, GLOBAL_PAYLOAD_BYTES, GLOBAL_STATE_VERSION, HARMONIC_PAYLOAD_BYTES,
    HARMONIC_STATE_VERSION, KEYTRACK_STATE_VERSION, LEGACY_PAYLOAD_BYTES, LEGACY_STATE_VERSION,
    LFO_EXT_STATE_VERSION, LFO_PAYLOAD_BYTES, LFO_STATE_VERSION, MOD_MATRIX_STATE_VERSION,
    MODULATION_PAYLOAD_BYTES, OPERATOR_STATE_VERSION, OPERATOR_TYPE_ID,
    OSC_ENV_SHAPE_STATE_VERSION, PAYLOAD_BYTES, PERFORMANCE_STATE_VERSION, PITCH_ENV_STATE_VERSION,
    PITCH_PERF_STATE_VERSION, TLV_STATE_VERSION, TUNING_PAYLOAD_BYTES, TUNING_STATE_VERSION,
    VELOCITY_PAYLOAD_BYTES, WAVEFORM_PAYLOAD_BYTES, WAVEFORM_STATE_VERSION, algorithms, companion,
    descriptors::{OperatorRoutingPreset, PARAMETERS},
    enable, filter_env, filter_shaper, fine, global, harmonics, keytrack, lfo, lfo_ext, mod_matrix,
    modulation, osc_env_shape, parameter, performance, pitch_env, pitch_perf, tlv_codec, tuning,
};
use crate::{
    fm4::{OPERATORS, Oscillator, PreparedOperatorConfiguration, PreparedOperatorFm4, Routing},
    operator_envelope::OperatorEnvelope,
    operator_waveform::OperatorWaveform,
};
use hex_lattice_contract::{DeviceContractError, NativeDeviceState, ParameterId, ParameterValue};

/// Validated control-side configuration. It owns no runtime voices or assets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OperatorSettings {
    pub(in crate::operator_state) fields: [f32; FIELD_COUNT],
    pub(in crate::operator_state) waveforms: [OperatorWaveform; OPERATORS],
    pub(in crate::operator_state) tuning: tuning::TuningState,
    pub(in crate::operator_state) amplitude_velocity: [f32; OPERATORS],
    pub(in crate::operator_state) feedback: [f32; OPERATORS],
    pub(in crate::operator_state) lfo: lfo::LfoSettings,
    pub(in crate::operator_state) enabled: enable::EnableSettings,
    pub(in crate::operator_state) harmonics: harmonics::Harmonics,
    pub(in crate::operator_state) filter: crate::operator_filter::Settings,
    pub(in crate::operator_state) companion: companion::Settings,
    pub(in crate::operator_state) global: global::Settings,
    pub(in crate::operator_state) modulation: modulation::Settings,
    pub(in crate::operator_state) fine: fine::Settings,
    pub(in crate::operator_state) pitch_keytrack: keytrack::Settings,
    pub(in crate::operator_state) performance: performance::Settings,
    pub(in crate::operator_state) pitch_perf: pitch_perf::Settings,
    pub(in crate::operator_state) pitch_env: pitch_env::Settings,
    pub(in crate::operator_state) filter_env: filter_env::Settings,
    pub(in crate::operator_state) filter_shaper: filter_shaper::Settings,
    pub(in crate::operator_state) osc_env_shape: osc_env_shape::Settings,
    pub(in crate::operator_state) lfo_ext: lfo_ext::Settings,
    pub mod_matrix: mod_matrix::ModMatrix,
}

impl OperatorSettings {
    /// Original Hex defaults.
    pub fn defaults() -> Self {
        let mut fields = [0.0; FIELD_COUNT];
        for descriptor in PARAMETERS.iter().take(FLOAT_PARAMETER_COUNT) {
            if let ParameterValue::Float(value) = descriptor.default {
                fields[descriptor.id.value() as usize - 1] = value;
            }
        }
        fields[12..32].copy_from_slice(&algorithms::CATALOG[0].routing_fields());
        let mut settings = Self {
            fields,
            waveforms: [OperatorWaveform::Sine; OPERATORS],
            tuning: tuning::TuningState::default(),
            amplitude_velocity: [0.0; OPERATORS],
            feedback: [0.0; OPERATORS],
            lfo: lfo::LfoSettings::default(),
            enabled: enable::EnableSettings::default(),
            harmonics: harmonics::Harmonics::default(),
            filter: crate::operator_filter::Settings::default(),
            companion: companion::Settings::default(),
            global: global::Settings::default(),
            modulation: modulation::Settings::default(),
            fine: fine::Settings::default(),
            pitch_keytrack: keytrack::Settings::default(),
            performance: performance::Settings::default(),
            pitch_perf: pitch_perf::Settings::default(),
            pitch_env: pitch_env::Settings::default(),
            filter_env: filter_env::Settings::default(),
            filter_shaper: filter_shaper::Settings::default(),
            osc_env_shape: osc_env_shape::Settings::default(),
            lfo_ext: lfo_ext::Settings::default(),
            mod_matrix: mod_matrix::ModMatrix::default(),
        };
        settings.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(&settings, false);
        settings
    }

    /// Global voice settings select the mutable harmonic renderer. This
    /// control-side query does not prepare a voice, context or runtime pair.
    pub fn has_global_voice_runtime(&self) -> bool {
        self.global.active
    }

    pub fn from_state(state: &NativeDeviceState) -> Result<Self, DeviceContractError> {
        if state.type_id() != OPERATOR_TYPE_ID {
            return Err(DeviceContractError::WrongDeviceType);
        }
        if matches!(
            state.state_version(),
            TLV_STATE_VERSION
                | PERFORMANCE_STATE_VERSION
                | PITCH_PERF_STATE_VERSION
                | PITCH_ENV_STATE_VERSION
                | FILTER_ENV_STATE_VERSION
                | FILTER_SHAPER_STATE_VERSION
                | OSC_ENV_SHAPE_STATE_VERSION
                | LFO_EXT_STATE_VERSION
                | MOD_MATRIX_STATE_VERSION
        ) {
            return tlv_codec::decode(state.payload(), state.state_version());
        }
        let expected_len = match state.state_version() {
            LEGACY_STATE_VERSION => LEGACY_PAYLOAD_BYTES,
            WAVEFORM_STATE_VERSION => WAVEFORM_PAYLOAD_BYTES,
            TUNING_STATE_VERSION => TUNING_PAYLOAD_BYTES,
            4 => VELOCITY_PAYLOAD_BYTES,
            FEEDBACK_STATE_VERSION | 6 => FEEDBACK_PAYLOAD_BYTES,
            LFO_STATE_VERSION => LFO_PAYLOAD_BYTES,
            ENABLE_STATE_VERSION => ENABLE_PAYLOAD_BYTES,
            11 => FILTER_PAYLOAD_BYTES,
            HARMONIC_STATE_VERSION | CATALOG_STATE_VERSION => HARMONIC_PAYLOAD_BYTES,
            COMPANION_STATE_VERSION => COMPANION_PAYLOAD_BYTES,
            GLOBAL_STATE_VERSION => MODULATION_PAYLOAD_BYTES,
            FINE_STATE_VERSION => FINE_PAYLOAD_BYTES,
            KEYTRACK_STATE_VERSION => PAYLOAD_BYTES,
            _ => return Err(DeviceContractError::UnsupportedStateVersion),
        };
        if state.payload().len() != expected_len {
            return Err(DeviceContractError::MalformedState);
        }
        let mut fields = [0.0; FIELD_COUNT];
        for (index, bytes) in state.payload()[..LEGACY_PAYLOAD_BYTES]
            .chunks_exact(size_of::<f32>())
            .enumerate()
        {
            let bytes: [u8; 4] = bytes
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?;
            let field = fields
                .get_mut(index)
                .ok_or(DeviceContractError::MalformedState)?;
            *field = f32::from_le_bytes(bytes);
        }
        // Versions 1–5 permitted every stage up to 120s. Validate the old
        // domain before clamping; malformed values must remain errors.
        if state.state_version() < 6 {
            for operator in 0..OPERATORS {
                for (field, max) in [
                    (3, crate::operator_envelope::MAX_ATTACK_SECONDS),
                    (4, crate::operator_envelope::MAX_DECAY_SECONDS),
                    (5, crate::operator_envelope::MAX_RELEASE_SECONDS),
                ] {
                    let value = &mut fields[CORE_FIELDS + operator * ENVELOPE_FIELDS + field];
                    if !value.is_finite() || !(0.0..=120.0).contains(value) {
                        return Err(DeviceContractError::InvalidParameterValue);
                    }
                    *value = value.clamp(if field >= 4 { 0.001 } else { 0.0 }, max as f32);
                }
            }
        }
        let mut waveforms = [OperatorWaveform::Sine; OPERATORS];
        if state.state_version() >= WAVEFORM_STATE_VERSION {
            for (index, bytes) in state.payload()[LEGACY_PAYLOAD_BYTES..WAVEFORM_PAYLOAD_BYTES]
                .chunks_exact(size_of::<u32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                let choice = u32::from_le_bytes(bytes);
                if state.state_version() < CATALOG_STATE_VERSION && choice > 3 {
                    return Err(DeviceContractError::MalformedState);
                }
                waveforms[index] = OperatorWaveform::from_choice(choice)
                    .ok_or(DeviceContractError::MalformedState)?;
            }
        }
        let tuning = if state.state_version() >= TUNING_STATE_VERSION {
            tuning::TuningState::decode(
                &state.payload()[WAVEFORM_PAYLOAD_BYTES..TUNING_PAYLOAD_BYTES],
            )?
        } else {
            tuning::TuningState::default()
        };
        let mut amplitude_velocity = [0.0; OPERATORS];
        if state.state_version() >= 4 {
            for (index, bytes) in state.payload()[TUNING_PAYLOAD_BYTES..VELOCITY_PAYLOAD_BYTES]
                .chunks_exact(size_of::<f32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                amplitude_velocity[index] = f32::from_le_bytes(bytes);
            }
        }
        let mut feedback = [0.0; OPERATORS];
        if state.state_version() >= FEEDBACK_STATE_VERSION {
            for (index, bytes) in state.payload()[VELOCITY_PAYLOAD_BYTES..FEEDBACK_PAYLOAD_BYTES]
                .chunks_exact(size_of::<f32>())
                .enumerate()
            {
                let bytes: [u8; 4] = bytes
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?;
                feedback[index] = f32::from_le_bytes(bytes);
            }
        }
        let lfo = if state.state_version() >= LFO_STATE_VERSION {
            let decoded = lfo::LfoSettings::decode(
                &state.payload()[FEEDBACK_PAYLOAD_BYTES..LFO_PAYLOAD_BYTES],
            )?;
            if decoded.uses_v25_waveform() {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            lfo::LfoSettings::default()
        };
        let enabled = if state.state_version() >= ENABLE_STATE_VERSION {
            enable::EnableSettings::decode(
                &state.payload()[LFO_PAYLOAD_BYTES..ENABLE_PAYLOAD_BYTES],
            )?
        } else {
            enable::EnableSettings::default()
        };
        let harmonics = if state.state_version() >= HARMONIC_STATE_VERSION {
            harmonics::Harmonics::decode(
                &state.payload()[FILTER_PAYLOAD_BYTES..HARMONIC_PAYLOAD_BYTES],
            )?
        } else {
            harmonics::Harmonics::default()
        };
        let filter = if state.state_version() >= 11 {
            let decoded = crate::operator_filter::Settings::decode(
                &state.payload()[ENABLE_PAYLOAD_BYTES..FILTER_PAYLOAD_BYTES],
            )?;
            if decoded.circuit() != 0 {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            crate::operator_filter::Settings::default()
        };
        let companion = if state.state_version() >= COMPANION_STATE_VERSION {
            let decoded = companion::Settings::decode(
                &state.payload()[HARMONIC_PAYLOAD_BYTES..COMPANION_PAYLOAD_BYTES],
            )?;
            if decoded.has_note_pitch_loop() {
                return Err(DeviceContractError::MalformedState);
            }
            decoded
        } else {
            companion::Settings::default()
        };
        let global = if state.state_version() >= GLOBAL_STATE_VERSION {
            global::Settings::decode(
                &state.payload()[COMPANION_PAYLOAD_BYTES..GLOBAL_PAYLOAD_BYTES],
            )?
        } else {
            global::Settings::legacy()
        };
        let modulation = if state.state_version() >= GLOBAL_STATE_VERSION {
            modulation::Settings::decode(
                &state.payload()[GLOBAL_PAYLOAD_BYTES..MODULATION_PAYLOAD_BYTES],
            )?
        } else {
            modulation::Settings::default()
        };
        let fine = if state.state_version() >= FINE_STATE_VERSION {
            fine::Settings::decode(&state.payload()[MODULATION_PAYLOAD_BYTES..FINE_PAYLOAD_BYTES])?
        } else {
            fine::Settings::default()
        };
        let pitch_keytrack = if state.state_version() >= KEYTRACK_STATE_VERSION {
            keytrack::Settings::decode(&state.payload()[FINE_PAYLOAD_BYTES..])?
        } else {
            keytrack::Settings::from_fixed(tuning.fixed_flags())
        };
        if tuning.fixed_flags() != pitch_keytrack.fixed_flags() {
            return Err(DeviceContractError::MalformedState);
        }
        let mut result = Self {
            mod_matrix: mod_matrix::ModMatrix::default(),
            lfo_ext: lfo_ext::Settings::default(),
            osc_env_shape: osc_env_shape::Settings::default(),
            filter_shaper: filter_shaper::Settings::default(),
            filter_env: filter_env::Settings::default(),
            pitch_env: pitch_env::Settings::default(),
            pitch_perf: pitch_perf::Settings::default(),
            performance: performance::Settings::default(),
            pitch_keytrack,
            fine,
            modulation,
            global,
            companion,
            filter,
            fields,
            waveforms,
            tuning,
            amplitude_velocity,
            feedback,
            lfo,
            enabled,
            harmonics,
        };
        result.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(&result, false);
        result.kernel_parts()?;
        Ok(result)
    }

    pub fn to_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        self.kernel_parts()?;
        let mut synced = *self;
        synced.mod_matrix = mod_matrix::ModMatrix::migrate_from_settings(
            self,
            self.mod_matrix.quality_upgraded_from_legacy,
        );
        let payload = tlv_codec::encode(&synced)?;
        NativeDeviceState::new(OPERATOR_TYPE_ID, OPERATOR_STATE_VERSION, payload)
    }

    /// Encode the historical v17 flat positional layout (used for lossless
    /// migration fixtures and compatibility checks).
    #[cfg(test)]
    pub(crate) fn to_v17_state(self) -> Result<NativeDeviceState, DeviceContractError> {
        self.kernel_parts()?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(PAYLOAD_BYTES)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        for field in self.fields {
            payload.extend_from_slice(&field.to_le_bytes());
        }
        for waveform in self.waveforms {
            payload.extend_from_slice(&waveform.choice().to_le_bytes());
        }
        self.tuning.append(&mut payload);
        for amount in self.amplitude_velocity {
            payload.extend_from_slice(&amount.to_le_bytes());
        }
        for amount in self.feedback {
            payload.extend_from_slice(&amount.to_le_bytes());
        }
        self.lfo.append(&mut payload);
        self.enabled.append(&mut payload);
        self.filter.append(&mut payload);
        self.harmonics.append(&mut payload);
        self.companion.append(&mut payload);
        self.global.append(&mut payload);
        self.modulation.append(&mut payload);
        self.fine.append(&mut payload);
        self.pitch_keytrack.append(&mut payload);
        NativeDeviceState::new(OPERATOR_TYPE_ID, KEYTRACK_STATE_VERSION, payload)
    }

    /// Canonical fixed-layout base prefix (fields + waveforms + tuning + velocity +
    /// feedback + lfo + enabled) used for runtime retarget compatibility checks.
    ///
    /// Called during real-time analytic-to-mutable handoff, so this writes directly
    /// into the stack buffer with zero heap allocation.
    pub(in crate::operator_state) fn encode_base_prefix(&self) -> [u8; ENABLE_PAYLOAD_BYTES] {
        let mut bytes = [0_u8; ENABLE_PAYLOAD_BYTES];
        let mut cursor = 0;
        for field in self.fields {
            bytes[cursor..cursor + 4].copy_from_slice(&field.to_le_bytes());
            cursor += 4;
        }
        for waveform in self.waveforms {
            bytes[cursor..cursor + 4].copy_from_slice(&waveform.choice().to_le_bytes());
            cursor += 4;
        }
        self.tuning
            .write_into(&mut bytes[cursor..cursor + tuning::BYTES]);
        cursor += tuning::BYTES;
        for amount in self.amplitude_velocity {
            bytes[cursor..cursor + 4].copy_from_slice(&amount.to_le_bytes());
            cursor += 4;
        }
        for amount in self.feedback {
            bytes[cursor..cursor + 4].copy_from_slice(&amount.to_le_bytes());
            cursor += 4;
        }
        self.lfo.write_into(&mut bytes[cursor..cursor + lfo::BYTES]);
        cursor += lfo::BYTES;
        self.enabled
            .write_into(&mut bytes[cursor..cursor + enable::BYTES]);
        cursor += enable::BYTES;
        debug_assert_eq!(cursor, ENABLE_PAYLOAD_BYTES);
        bytes
    }

    // Control preparation still runs the canonical encoder and preserves its
    // error ordering. Reuse only the exact validated type/version/byte owner;
    // migration or normalization must retain the newly encoded allocation.
    pub(in crate::operator_state) fn prepared_authored_state(
        &self,
        input: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        let canonical = self.to_state()?;
        Ok(if input == &canonical {
            input.clone()
        } else {
            canonical
        })
    }

    /// Decode validated original oscillator, graph and envelope laws on control.
    pub fn kernel_parts(
        &self,
    ) -> Result<
        (
            [Oscillator; OPERATORS],
            Routing,
            [OperatorEnvelope; OPERATORS],
        ),
        DeviceContractError,
    > {
        self.tuning.modes()?;
        if self.tuning.fixed_flags() != self.pitch_keytrack.fixed_flags() {
            return Err(DeviceContractError::MalformedState);
        }
        self.lfo.validate()?;
        self.filter.validate()?;
        self.companion.validate()?;
        self.global.validate()?;
        self.modulation.validate()?;
        self.performance.validate()?;
        self.pitch_perf.validate()?;
        self.pitch_env.validate()?;
        self.filter_env.validate()?;
        self.filter_shaper.validate()?;
        self.osc_env_shape.validate()?;
        self.lfo_ext.validate()?;
        for descriptor in PARAMETERS.iter().take(FLOAT_PARAMETER_COUNT) {
            descriptor.validate(ParameterValue::Float(
                self.fields[descriptor.id.value() as usize - 1],
            ))?;
        }
        for (index, amount) in self.amplitude_velocity.iter().enumerate() {
            PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter::amplitude_velocity(index as u32 + 1))
                .ok_or(DeviceContractError::UnknownParameter)?
                .validate(ParameterValue::Float(*amount))?;
        }
        for (index, amount) in self.feedback.iter().enumerate() {
            PARAMETERS
                .iter()
                .find(|descriptor| descriptor.id == parameter::feedback(index as u32 + 1))
                .ok_or(DeviceContractError::UnknownParameter)?
                .validate(ParameterValue::Float(*amount))?;
        }
        if (0..OPERATORS).any(|operator| self.fields[12 + operator * OPERATORS + operator] != 0.0) {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let oscillators = std::array::from_fn(|operator| {
            let offset = operator * 3;
            Oscillator::new(
                f64::from(self.fields[offset]),
                if self.enabled.flags()[operator] {
                    f64::from(self.fields[offset + 1])
                } else {
                    0.0
                },
                f64::from(self.fields[offset + 2]),
            )
            .map_err(|_| DeviceContractError::InvalidParameterValue)
        });
        let [a, b, c, d] = oscillators;
        let routing = Routing::new(
            std::array::from_fn(|source| {
                std::array::from_fn(|target| {
                    f64::from(self.fields[12 + source * OPERATORS + target])
                })
            }),
            std::array::from_fn(|operator| f64::from(self.fields[28 + operator])),
        )
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let envelopes = std::array::from_fn(|operator| {
            let offset = CORE_FIELDS + operator * ENVELOPE_FIELDS;
            OperatorEnvelope::new(
                f64::from(self.fields[offset]),
                f64::from(self.fields[offset + 1]),
                f64::from(self.fields[offset + 2]),
                f64::from(self.fields[offset + 3]),
                f64::from(self.fields[offset + 4]),
                f64::from(self.fields[offset + 5]),
            )
            .map_err(|_| DeviceContractError::InvalidParameterValue)
        });
        let [ea, eb, ec, ed] = envelopes;
        Ok(([a?, b?, c?, d?], routing, [ea?, eb?, ec?, ed?]))
    }

    pub(in crate::operator_state) fn routing_preset(&self) -> OperatorRoutingPreset {
        for preset in [
            OperatorRoutingPreset::Serial,
            OperatorRoutingPreset::Parallel,
            OperatorRoutingPreset::TwoPairs,
        ] {
            if let Some(expected) = preset.routing_fields()
                && self.fields[12..32] == expected
            {
                return preset;
            }
        }
        OperatorRoutingPreset::Custom
    }

    pub(in crate::operator_state) fn apply_routing_preset(
        &mut self,
        preset: OperatorRoutingPreset,
    ) {
        if let Some(fields) = preset.routing_fields() {
            self.fields[12..32].copy_from_slice(&fields);
        }
    }

    pub(in crate::operator_state) fn amplitude_velocity_index(
        parameter: ParameterId,
    ) -> Option<usize> {
        let index = parameter.value().checked_sub(74)? as usize;
        (index < OPERATORS).then_some(index)
    }

    pub(in crate::operator_state) fn feedback_index(parameter: ParameterId) -> Option<usize> {
        let index = parameter.value().checked_sub(78)? as usize;
        (index < FEEDBACK_COUNT).then_some(index)
    }

    pub(in crate::operator_state) fn feedback_enabled(&self, operator: usize) -> bool {
        operator < OPERATORS
            && (0..OPERATORS).all(|source| {
                source == operator || self.fields[12 + source * OPERATORS + operator] == 0.0
            })
    }

    pub(in crate::operator_state) fn effective_feedback(&self) -> [f32; OPERATORS] {
        std::array::from_fn(|operator| {
            if self.feedback_enabled(operator) {
                self.feedback[operator]
            } else {
                0.0
            }
        })
    }

    /// Standalone control preparation only; no native sampler/registry admission.
    pub fn prepare_configuration(
        &self,
        sample_rate: u32,
    ) -> Result<PreparedOperatorConfiguration, DeviceContractError> {
        let (oscillators, routing, envelopes) = self.kernel_parts()?;
        let fixed_anchors = self.tuning.fixed_anchors()?;
        PreparedOperatorConfiguration::new_with_tuning_and_amplitude_velocity(
            sample_rate,
            oscillators,
            routing,
            envelopes,
            self.waveforms,
            self.tuning.modes()?,
            self.amplitude_velocity,
        )
        .and_then(|configuration| {
            configuration.with_note_modifiers(
                std::array::from_fn(|i| self.companion.float(i, 4) as f32),
                std::array::from_fn(|i| self.companion.float(i, 1) as f32),
                std::array::from_fn(|i| self.companion.words[i][2] != 0),
            )
        })
        .and_then(|configuration| configuration.with_fine_offsets(self.fine.values()))
        .and_then(|configuration| {
            configuration.with_pitch_keytrack(self.pitch_keytrack.values(), fixed_anchors)
        })
        .map_err(|_| DeviceContractError::InvalidParameterValue)
    }

    /// Standalone control preparation only. Free-run and loops require native runtime clocks.
    pub fn prepare_note(
        &self,
        sample_rate: u32,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedOperatorFm4, DeviceContractError> {
        if !self.companion.standalone_supported() {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        let configuration = self.prepare_configuration(sample_rate)?;
        let envelopes = self.companion.envelopes(&self.fields, velocity)?;
        configuration
            .standalone_note(pitch, velocity, envelopes)
            .map_err(|_| DeviceContractError::InvalidParameterValue)
    }
}
