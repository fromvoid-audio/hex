//! Prepared native instrument definition and shared analytic context for Operator.
use super::{OPERATOR_TYPE_ID, OperatorMetadata, OperatorSettings, companion, harmonic_runtime};
use crate::{
    SineTable,
    fm4::{OPERATORS, PreparedOperatorConfiguration, PreparedOperatorNote},
};
use hex_lattice::{
    NativeInstrumentDefinition, PreparedAnalyticNote, PreparedNativeInstrument,
    PreparedSharedAnalyticContext, PreparedSharedAnalyticNote, StereoFrame,
};
use hex_lattice_contract::{DeviceContractError, NativeDeviceState};

#[cfg(test)]
#[derive(Clone, Copy)]
pub(in crate::operator_state) struct FilterVoiceSeed {
    pub(in crate::operator_state) note: PreparedOperatorNote,
    pub(in crate::operator_state) age: u64,
    pub(in crate::operator_state) gate: Option<u64>,
    pub(in crate::operator_state) previous: [f64; 4],
    pub(in crate::operator_state) id: u64,
}

impl NativeInstrumentDefinition for OperatorMetadata {
    fn supports_modulation_bank(&self, state: &NativeDeviceState) -> bool {
        OperatorSettings::from_state(state)
            .is_ok_and(|settings| settings.has_global_voice_runtime())
    }

    fn supports_per_note_pitch(&self) -> bool {
        true
    }

    fn prepare_instrument(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Box<dyn PreparedNativeInstrument>, DeviceContractError> {
        let sample_rate = context.sample_rate;
        let tuning = context.tuning;
        let settings = OperatorSettings::from_state(state)?;
        let configuration = settings.prepare_configuration(sample_rate)?;
        let authored_state = settings.prepared_authored_state(state)?;
        let effective_levels = *configuration
            .feedback_parameters([0.0; OPERATORS])
            .map_err(|_| DeviceContractError::InvalidParameterValue)?
            .oscillator_levels();
        let continuation_format =
            hex_lattice::analytic::AnalyticContinuationFormat::new(OPERATOR_TYPE_ID, 2)?;
        // The shared table is initialized on the control side before any
        // callback can borrow it for note sampling.
        let sine_table = crate::shared_sine_table();
        Ok(Box::new(PreparedOperatorInstrument {
            configuration: configuration.clone(),
            authored_state,
            effective_levels,
            continuation_format,
            sine_table,
            harmonic_runtime: harmonic_runtime::Factory::new_with_tuning(
                settings,
                configuration.clone(),
                sine_table,
                sample_rate,
                (!tuning.is_neutral()).then_some(*tuning),
            )?,
        }))
    }
}

struct PreparedOperatorInstrument {
    configuration: PreparedOperatorConfiguration,
    authored_state: NativeDeviceState,
    effective_levels: [f64; OPERATORS],
    continuation_format: hex_lattice::analytic::AnalyticContinuationFormat,
    sine_table: &'static SineTable,
    harmonic_runtime: harmonic_runtime::Factory,
}

impl PreparedNativeInstrument for PreparedOperatorInstrument {
    fn prefers_mutable_continuation(&self) -> bool {
        self.harmonic_runtime.tuning.is_some()
            || !self.harmonic_runtime.settings.performance.is_neutral()
            || !self.harmonic_runtime.settings.pitch_perf.is_neutral()
            || self.harmonic_runtime.settings.pitch_env.enabled()
            || !self.harmonic_runtime.settings.filter_env.is_neutral()
            || !self.harmonic_runtime.settings.filter_shaper.is_neutral()
            || !self.harmonic_runtime.settings.osc_env_shape.is_neutral()
            || !self.harmonic_runtime.settings.lfo_ext.is_neutral()
            || self.harmonic_runtime.settings.lfo.uses_v25_waveform()
            || self.harmonic_runtime.settings.filter.circuit() != 0
            || self.harmonic_runtime.settings.fine.values() != [0.0; OPERATORS]
            || self
                .harmonic_runtime
                .settings
                .pitch_keytrack
                .values()
                .iter()
                .any(|v| *v != 0.0 && *v != 100.0)
            || self
                .harmonic_runtime
                .settings
                .harmonics
                .custom
                .iter()
                .any(|v| *v)
            || self.harmonic_runtime.settings.companion.requires_runtime()
            || self.harmonic_runtime.settings.global.active
    }
    fn prepare_mutable_continuation_runtime(
        &self,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedMutableInstrumentRuntime>>, DeviceContractError>
    {
        Ok(Some(Box::new(self.harmonic_runtime.clone())))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }

    fn validate_event_note(&self, pitch: u8, velocity: u8) -> Result<(), DeviceContractError> {
        let tuning = self.harmonic_runtime.tuning.as_ref();
        if self.harmonic_runtime.settings.lfo.active() {
            self.configuration
                .prepare_lfo_note_with_tuning(pitch, velocity, tuning)
        } else {
            self.configuration
                .prepare_note_with_tuning(pitch, velocity, tuning)
        }
        .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(())
    }

    fn prepare_note(&self, _: u8, _: u8) -> Result<PreparedAnalyticNote, DeviceContractError> {
        Err(DeviceContractError::UnsupportedProcessingClass)
    }

    fn prepare_shared_analytic_context(
        &self,
    ) -> Result<Option<Box<dyn PreparedSharedAnalyticContext>>, DeviceContractError> {
        if self.prefers_mutable_continuation()
            || self.harmonic_runtime.settings.lfo.active()
            || self.harmonic_runtime.settings.effective_feedback() != [0.0; OPERATORS]
            || self.harmonic_runtime.settings.filter.armed
        {
            // Mutable execution (feedback, LFO, filter, harmonics, global,
            // companion, tuning, or parameter automation/modulation) routes
            // through the single unified `harmonic_runtime::Factory`.
            return Ok(None);
        }
        Ok(Some(Box::new(PreparedOperatorContext {
            companion: self.harmonic_runtime.settings.companion,
            configuration: self.configuration.clone(),
            authored_state: self.authored_state.clone(),
            effective_levels: self.effective_levels,
            continuation_format: self.continuation_format,
            sine_table: self.sine_table,
        })))
    }

    fn prepare_mutable_runtime(
        &self,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedMutableInstrumentRuntime>>, DeviceContractError>
    {
        if self.prefers_mutable_continuation()
            || self.harmonic_runtime.settings.lfo.active()
            || self.harmonic_runtime.settings.effective_feedback() != [0.0; OPERATORS]
            || self.harmonic_runtime.settings.filter.armed
        {
            return self.prepare_mutable_continuation_runtime();
        }
        Ok(None)
    }
}

pub(in crate::operator_state) struct PreparedOperatorContext {
    pub(in crate::operator_state) companion: companion::Settings,
    pub(in crate::operator_state) configuration: PreparedOperatorConfiguration,
    pub(in crate::operator_state) authored_state: NativeDeviceState,
    pub(in crate::operator_state) effective_levels: [f64; OPERATORS],
    pub(in crate::operator_state) continuation_format:
        hex_lattice::analytic::AnalyticContinuationFormat,
    pub(in crate::operator_state) sine_table: &'static SineTable,
}

impl PreparedSharedAnalyticContext for PreparedOperatorContext {
    fn analytic_continuation(
        &self,
    ) -> Option<&dyn hex_lattice::analytic::PreparedAnalyticContinuation> {
        Some(self)
    }

    fn import_identity(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn declared_context_bytes(&self) -> usize {
        // Charge the canonical payload even while the control factory shares
        // its Arc. The allocation includes the two reference-count words.
        size_of::<Self>() + self.authored_state.payload().len() + 2 * size_of::<usize>()
    }

    fn prepare_note(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> Result<PreparedSharedAnalyticNote, DeviceContractError> {
        let note = self
            .configuration
            .prepare_note(pitch, velocity)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(PreparedSharedAnalyticNote::new(
            note.into_shared_payload(),
            self.configuration.release_frames(),
        ))
    }

    fn sample(
        &self,
        note: &PreparedSharedAnalyticNote,
        age_frames: u64,
        gate_frames: u64,
        _resources: &dyn hex_lattice::DeviceResources,
    ) -> StereoFrame {
        if note.release_frames() != self.configuration.release_frames() {
            return [0.0; 2];
        }
        let Some(note) = PreparedOperatorNote::from_shared_payload(note.payload()) else {
            return [0.0; 2];
        };
        if !self.configuration.note_matches_configuration(&note) {
            return [0.0; 2];
        }
        let sample = self
            .configuration
            .sample(self.sine_table, &note, age_frames, gate_frames);
        [sample, sample]
    }
}
