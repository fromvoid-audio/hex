//! Original stereo 3-tap filtered feedback delay (`hex.filter_delay`) for the
//! registered native host (`#2684`).
//!
//! # Signal Path
//! Three independent filtered delay lines operate in parallel on distinct input
//! taps:
//! - Tap `L`: fed by the left channel (`in_l`).
//! - Tap `L+R`: fed by the mono sum (`0.5 * (in_l + in_r)`).
//! - Tap `R`: fed by the right channel (`in_r`).
//!
//! Each tap shapes its input through a 2nd-order band-pass filter (`freq`,
//! `width`), delays it through a fractional delay line (`1..=1000 ms`, linear
//! interpolation) with soft-saturated feedback (`0..=0.95`), scales by tap
//! volume (`-60..=+12 dB`, silent at `-60 dB` or when `on == false`), and pans
//! into stereo `L`/`R`, summed with the `dry` signal (`-60..=+12 dB`).
//!
//! # Architecture & Bounds
//! - Zero algorithmic latency (`0` frames) and bounded finite tail (`12 s`
//!   maximum tail ceiling with strict subnormal flushing to quiescence).
//! - Twin preallocated transaction rings (`committed` + `scratch` of
//!   `Vec<[f32; 3]>`, sized to `1.0 s + 8` guard frames at `sample_rate`)
//!   allocated once on control via `try_reserve_exact`. Callback paths perform
//!   zero allocations, zero locks, `O(dirty_len)` commit/rollback, and `O(1)`
//!   reset.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 22 little-endian 32-bit words (88 bytes) in
//!   descriptor order (`dry_db`, followed by 7 parameters each for taps `L`,
//!   `L+R`, `R`: `on`, `time_ms`, `feedback`, `freq_hz`, `width`, `volume_db`,
//!   `pan`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{BiquadCoefficients, Decibels, OnePoleSmoother, flush_quiet};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeInstrumentClock,
    NativeParameterAutomation, OutputTail, OwnedProcessorRuntime, PreparedOwnedProcessorRuntime,
    PreparedProcessorFactory, PreparedRuntimeDevice, ProcessorInstanceIdentity, StereoFrame,
    StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};
use std::any::Any;
use std::sync::Arc;

pub const FILTER_DELAY_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.filter_delay");
pub const FILTER_DELAY_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 22;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const MAX_DELAY_MS: f32 = 1_000.0;
const RING_GUARD_FRAMES: usize = 8;
const MAX_TAIL_SECONDS: u32 = 12;
const MIN_DB: f32 = -60.0;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const DRY_DB: ParameterId = ParameterId::from_static(1);

    pub const L_ON: ParameterId = ParameterId::from_static(2);
    pub const L_TIME_MS: ParameterId = ParameterId::from_static(3);
    pub const L_FEEDBACK: ParameterId = ParameterId::from_static(4);
    pub const L_FILTER_FREQ: ParameterId = ParameterId::from_static(5);
    pub const L_FILTER_WIDTH: ParameterId = ParameterId::from_static(6);
    pub const L_VOLUME_DB: ParameterId = ParameterId::from_static(7);
    pub const L_PAN: ParameterId = ParameterId::from_static(8);

    pub const C_ON: ParameterId = ParameterId::from_static(9);
    pub const C_TIME_MS: ParameterId = ParameterId::from_static(10);
    pub const C_FEEDBACK: ParameterId = ParameterId::from_static(11);
    pub const C_FILTER_FREQ: ParameterId = ParameterId::from_static(12);
    pub const C_FILTER_WIDTH: ParameterId = ParameterId::from_static(13);
    pub const C_VOLUME_DB: ParameterId = ParameterId::from_static(14);
    pub const C_PAN: ParameterId = ParameterId::from_static(15);

    pub const R_ON: ParameterId = ParameterId::from_static(16);
    pub const R_TIME_MS: ParameterId = ParameterId::from_static(17);
    pub const R_FEEDBACK: ParameterId = ParameterId::from_static(18);
    pub const R_FILTER_FREQ: ParameterId = ParameterId::from_static(19);
    pub const R_FILTER_WIDTH: ParameterId = ParameterId::from_static(20);
    pub const R_VOLUME_DB: ParameterId = ParameterId::from_static(21);
    pub const R_PAN: ParameterId = ParameterId::from_static(22);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TapSettings {
    on: bool,
    time_ms: f32,
    feedback: f32,
    filter_freq_hz: f32,
    filter_width: f32,
    volume_db: f32,
    pan: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    dry_db: f32,
    taps: [TapSettings; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dry_db: 0.0,
            taps: [
                TapSettings {
                    on: true,
                    time_ms: 180.0,
                    feedback: 0.35,
                    filter_freq_hz: 1_200.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: -0.8,
                },
                TapSettings {
                    on: true,
                    time_ms: 360.0,
                    feedback: 0.35,
                    filter_freq_hz: 2_400.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: 0.0,
                },
                TapSettings {
                    on: true,
                    time_ms: 270.0,
                    feedback: 0.35,
                    filter_freq_hz: 3_600.0,
                    filter_width: 0.707,
                    volume_db: -6.0,
                    pan: 0.8,
                },
            ],
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const LOG_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const BOOL_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
};

const fn float_desc(
    id: ParameterId,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
    unit: Option<&'static str>,
    presentation: ParameterPresentation,
) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

const fn bool_desc(id: ParameterId, label: &'static str, default: bool) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static(label),
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(default),
        presentation: ParameterPresentation::Linear,
    }
}

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DRY_DB,
            "dry",
            MIN_DB,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.dry_db,
        |s, v| s.dry_db = v,
    ),
    // Tap L (2..=8)
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::L_ON, "l on", true),
        BOOL_SEMANTICS,
        |s| s.taps[0].on,
        |s, v| s.taps[0].on = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_TIME_MS,
            "l time",
            1.0,
            MAX_DELAY_MS,
            180.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[0].time_ms,
        |s, v| s.taps[0].time_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_FEEDBACK,
            "l feedback",
            0.0,
            0.95,
            0.35,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[0].feedback,
        |s, v| s.taps[0].feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_FILTER_FREQ,
            "l freq",
            50.0,
            18_000.0,
            1_200.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[0].filter_freq_hz,
        |s, v| s.taps[0].filter_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_FILTER_WIDTH,
            "l width",
            0.2,
            4.0,
            0.707,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[0].filter_width,
        |s, v| s.taps[0].filter_width = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_VOLUME_DB,
            "l volume",
            MIN_DB,
            12.0,
            -6.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[0].volume_db,
        |s, v| s.taps[0].volume_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::L_PAN,
            "l pan",
            -1.0,
            1.0,
            -0.8,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[0].pan,
        |s, v| s.taps[0].pan = v,
    ),
    // Tap L+R (9..=15)
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::C_ON, "l+r on", true),
        BOOL_SEMANTICS,
        |s| s.taps[1].on,
        |s, v| s.taps[1].on = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_TIME_MS,
            "l+r time",
            1.0,
            MAX_DELAY_MS,
            360.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[1].time_ms,
        |s, v| s.taps[1].time_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_FEEDBACK,
            "l+r feedback",
            0.0,
            0.95,
            0.35,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[1].feedback,
        |s, v| s.taps[1].feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_FILTER_FREQ,
            "l+r freq",
            50.0,
            18_000.0,
            2_400.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[1].filter_freq_hz,
        |s, v| s.taps[1].filter_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_FILTER_WIDTH,
            "l+r width",
            0.2,
            4.0,
            0.707,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[1].filter_width,
        |s, v| s.taps[1].filter_width = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_VOLUME_DB,
            "l+r volume",
            MIN_DB,
            12.0,
            -6.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[1].volume_db,
        |s, v| s.taps[1].volume_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::C_PAN,
            "l+r pan",
            -1.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[1].pan,
        |s, v| s.taps[1].pan = v,
    ),
    // Tap R (16..=22)
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::R_ON, "r on", true),
        BOOL_SEMANTICS,
        |s| s.taps[2].on,
        |s, v| s.taps[2].on = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_TIME_MS,
            "r time",
            1.0,
            MAX_DELAY_MS,
            270.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[2].time_ms,
        |s, v| s.taps[2].time_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_FEEDBACK,
            "r feedback",
            0.0,
            0.95,
            0.35,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[2].feedback,
        |s, v| s.taps[2].feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_FILTER_FREQ,
            "r freq",
            50.0,
            18_000.0,
            3_600.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[2].filter_freq_hz,
        |s, v| s.taps[2].filter_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_FILTER_WIDTH,
            "r width",
            0.2,
            4.0,
            0.707,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.taps[2].filter_width,
        |s, v| s.taps[2].filter_width = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_VOLUME_DB,
            "r volume",
            MIN_DB,
            12.0,
            -6.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[2].volume_db,
        |s, v| s.taps[2].volume_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::R_PAN,
            "r pan",
            -1.0,
            1.0,
            0.8,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.taps[2].pan,
        |s, v| s.taps[2].pan = v,
    ),
];

const DESCRIPTORS: &[ParameterDescriptor] = &[
    BINDINGS[0].descriptor,
    BINDINGS[1].descriptor,
    BINDINGS[2].descriptor,
    BINDINGS[3].descriptor,
    BINDINGS[4].descriptor,
    BINDINGS[5].descriptor,
    BINDINGS[6].descriptor,
    BINDINGS[7].descriptor,
    BINDINGS[8].descriptor,
    BINDINGS[9].descriptor,
    BINDINGS[10].descriptor,
    BINDINGS[11].descriptor,
    BINDINGS[12].descriptor,
    BINDINGS[13].descriptor,
    BINDINGS[14].descriptor,
    BINDINGS[15].descriptor,
    BINDINGS[16].descriptor,
    BINDINGS[17].descriptor,
    BINDINGS[18].descriptor,
    BINDINGS[19].descriptor,
    BINDINGS[20].descriptor,
    BINDINGS[21].descriptor,
];

fn validate(settings: Settings) -> Result<Settings, DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    let settings = validate(settings)?;
    let mut payload = Vec::with_capacity(STATE_BYTES);
    for binding in &BINDINGS {
        let bits = match binding.read(&settings) {
            ParameterValue::Float(v) => v.to_bits(),
            ParameterValue::Choice(v) => v,
            ParameterValue::Bool(v) => u32::from(v),
        };
        payload.extend_from_slice(&bits.to_le_bytes());
    }
    NativeDeviceState::new(FILTER_DELAY_TYPE_ID, FILTER_DELAY_STATE_VERSION, payload)
}

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != FILTER_DELAY_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != FILTER_DELAY_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let payload = state.payload();
    if payload.len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut settings = Settings::default();
    for (index, binding) in BINDINGS.iter().enumerate() {
        let offset = index * 4;
        let word = u32::from_le_bytes([
            payload[offset],
            payload[offset + 1],
            payload[offset + 2],
            payload[offset + 3],
        ]);
        let value = match binding.descriptor.kind {
            ParameterKind::Float { .. } => ParameterValue::Float(f32::from_bits(word)),
            ParameterKind::Choice { .. } => ParameterValue::Choice(word),
            ParameterKind::Bool => {
                if word > 1 {
                    return Err(DeviceContractError::MalformedState);
                }
                ParameterValue::Bool(word != 0)
            }
        };
        binding
            .descriptor
            .validate(value)
            .map_err(|_| DeviceContractError::MalformedState)?;
        binding
            .write(&mut settings, value)
            .map_err(|_| DeviceContractError::MalformedState)?;
    }
    validate(settings).map_err(|_| DeviceContractError::MalformedState)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

#[inline]
fn level_linear(db: f32, enabled: bool) -> f64 {
    if !enabled || db <= MIN_DB {
        return 0.0;
    }
    Decibels::new(f64::from(db))
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[inline]
fn pan_gains(pan: f64) -> (f64, f64) {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * std::f64::consts::FRAC_PI_4;
    (angle.cos(), angle.sin())
}

#[inline]
fn tap_bandpass(freq_hz: f64, width: f64, sample_rate: u32) -> BiquadCoefficients {
    let sr = f64::from(sample_rate);
    let cutoff = freq_hz.clamp(20.0, sr * 0.45);
    let q = width.clamp(0.2, 4.0);
    BiquadCoefficients::band_pass_peak(cutoff, sr, q).unwrap_or(BiquadCoefficients::IDENTITY)
}

pub struct FilterDelayDefinition;
pub static FILTER_DELAY_DEFINITION: FilterDelayDefinition = FilterDelayDefinition;

impl FilterDelayDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedFilterDelay, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; STATE_WORDS];
        for &parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            if let Some(index) = BINDINGS.iter().position(|b| b.descriptor.id == parameter) {
                admitted[index] = true;
            }
        }
        Ok(PreparedFilterDelay {
            settings,
            rate: sample_rate,
            admitted,
        })
    }
}

impl NativeDeviceMetadata for FilterDelayDefinition {
    fn type_id(&self) -> DeviceTypeId {
        FILTER_DELAY_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("filter delay")
    }
    fn state_version(&self) -> u32 {
        FILTER_DELAY_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &NativeDeviceState,
    ) -> Result<Option<&'static [ParameterDescriptor]>, DeviceContractError> {
        Ok(Some(self.descriptors()))
    }
    fn default_state(&self) -> Result<NativeDeviceState, DeviceContractError> {
        encode(Settings::default())
    }
    fn migrate_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        encode(decode(state)?)
    }
    fn read_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<ParameterValue, DeviceContractError> {
        Ok(crate::parameter_binding::binding(&BINDINGS, id)?.read(&decode(state)?))
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

impl NativeDeviceDefinition for FilterDelayDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedFilterDelay>())
    }
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(automation_supported(id))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        let factory = Self::prepare_owned(state, context.sample_rate, parameters)?;
        Ok(PreparedRuntimeDevice {
            matrix: StereoMatrix::identity(),
            processor: Some(PreparedProcessorFactory::Owned(Arc::new(factory))),
        })
    }
    fn prepare_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_effect_matrix(
        &self,
        state: &NativeDeviceState,
    ) -> Result<StereoMatrix, DeviceContractError> {
        decode(state)?;
        Ok(StereoMatrix::identity())
    }
    fn prepare_processor(
        &self,
        state: &NativeDeviceState,
        _context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn hex_lattice::PreparedNativeProcessor>>, DeviceContractError> {
        decode(state)?;
        Err(DeviceContractError::UnsupportedProcessingClass)
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(PreparedProcessorFactory::Owned(Arc::new(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        ))))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedFilterDelay {
    settings: Settings,
    rate: u32,
    admitted: [bool; STATE_WORDS],
}

impl PreparedFilterDelay {
    fn ring_len(&self) -> usize {
        self.rate as usize + RING_GUARD_FRAMES
    }

    fn tail_limit(&self) -> u32 {
        self.rate.saturating_mul(MAX_TAIL_SECONDS)
    }

    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedOwnedProcessorRuntime for PreparedFilterDelay {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        self.supports(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.supports(id)
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        self.supports(id)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, id)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_pair_bytes(&self) -> usize {
        size_of::<FilterDelayRuntime>() + self.ring_len() * 2 * size_of::<[f32; 3]>()
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
        let length = self.ring_len();
        let alloc_ring = || -> Result<Vec<[f32; 3]>, DeviceContractError> {
            let mut ring = Vec::new();
            ring.try_reserve_exact(length)
                .map_err(|_| DeviceContractError::RuntimeAllocation)?;
            ring.resize(length, [0.0; 3]);
            Ok(ring)
        };
        let scalar = FilterDelayScalar::new(self.settings, self.rate, self.admitted)?;
        let runtime = FilterDelayRuntime {
            settings: self.settings,
            rate: self.rate,
            tail_limit: self.tail_limit(),
            committed: alloc_ring()?,
            scratch: alloc_ring()?,
            primary: scalar,
            speculative: scalar,
            dirty_start: 0,
            dirty_len: 0,
            open: false,
            direct_commit: false,
        };
        if runtime.fixed_storage_pair_bytes() != Some(self.declared_pair_bytes()) {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.tail_limit()),
        }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline(always)]
    fn process(&mut self, input: f64, c: BiquadCoefficients) -> f64 {
        let out = c.b0 * input + self.z1;
        self.z1 = c.b1 * input - c.a1 * out + self.z2;
        self.z2 = c.b2 * input - c.a2 * out;
        out
    }
    #[inline]
    fn flush(&mut self) {
        self.z1 = flush_quiet(self.z1);
        self.z2 = flush_quiet(self.z2);
    }
}

#[derive(Clone, Copy, Debug)]
struct TapScalar {
    time_ms: OnePoleSmoother,
    feedback: OnePoleSmoother,
    freq_hz: OnePoleSmoother,
    width: OnePoleSmoother,
    volume: OnePoleSmoother,
    pan: OnePoleSmoother,
    bp: BiquadCoefficients,
    filter: BiquadState,
}

impl TapScalar {
    fn new(tap: TapSettings, rate: u32, smoothing: f64) -> Result<Self, DeviceContractError> {
        let mk = |v: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(v, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        Ok(Self {
            time_ms: mk(f64::from(tap.time_ms))?,
            feedback: mk(f64::from(tap.feedback))?,
            freq_hz: mk(f64::from(tap.filter_freq_hz))?,
            width: mk(f64::from(tap.filter_width))?,
            volume: mk(level_linear(tap.volume_db, tap.on))?,
            pan: mk(f64::from(tap.pan))?,
            bp: tap_bandpass(
                f64::from(tap.filter_freq_hz),
                f64::from(tap.filter_width),
                rate,
            ),
            filter: BiquadState::default(),
        })
    }

    fn retarget(&mut self, tap: TapSettings) {
        self.time_ms.set_target(f64::from(tap.time_ms));
        self.feedback.set_target(f64::from(tap.feedback));
        self.freq_hz.set_target(f64::from(tap.filter_freq_hz));
        self.width.set_target(f64::from(tap.filter_width));
        self.volume.set_target(level_linear(tap.volume_db, tap.on));
        self.pan.set_target(f64::from(tap.pan));
    }
}

#[derive(Clone, Copy, Debug)]
struct FilterDelayScalar {
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    dry_gain: OnePoleSmoother,
    taps: [TapScalar; 3],
    next: usize,
    valid: usize,
    silent_frames: u32,
    stale_slots: bool,
}

impl FilterDelayScalar {
    fn new(
        settings: Settings,
        rate: u32,
        admitted: [bool; STATE_WORDS],
    ) -> Result<Self, DeviceContractError> {
        let smoothing = hex_dsp::one_pole_coefficient(rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let dry_gain =
            OnePoleSmoother::from_coefficient(level_linear(settings.dry_db, true), smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        Ok(Self {
            controls: crate::parameter_binding::Controls::new(settings, admitted),
            dry_gain,
            taps: [
                TapScalar::new(settings.taps[0], rate, smoothing)?,
                TapScalar::new(settings.taps[1], rate, smoothing)?,
                TapScalar::new(settings.taps[2], rate, smoothing)?,
            ],
            next: 0,
            valid: 0,
            silent_frames: 0,
            stale_slots: false,
        })
    }

    fn retarget(&mut self, next: Settings) {
        self.dry_gain.set_target(level_linear(next.dry_db, true));
        for (dst, &src) in self.taps.iter_mut().zip(&next.taps) {
            dst.retarget(src);
        }
    }

    fn is_quiescent(&self, tail_limit: u32) -> bool {
        self.valid == 0 || self.silent_frames >= tail_limit
    }
}

pub struct FilterDelayRuntime {
    settings: Settings,
    rate: u32,
    tail_limit: u32,
    committed: Vec<[f32; 3]>,
    scratch: Vec<[f32; 3]>,
    primary: FilterDelayScalar,
    speculative: FilterDelayScalar,
    dirty_start: usize,
    dirty_len: usize,
    open: bool,
    direct_commit: bool,
}

impl FilterDelayRuntime {
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((
            size_of::<Self>(),
            [
                self.committed
                    .capacity()
                    .checked_mul(size_of::<[f32; 3]>())?,
                self.scratch.capacity().checked_mul(size_of::<[f32; 3]>())?,
            ],
        ))
    }

    fn copy_interval(src: &[[f32; 3]], dst: &mut [[f32; 3]], start: usize, len: usize) {
        let cap = dst.len();
        if cap == 0 || len == 0 {
            return;
        }
        let count = len.min(cap);
        let first = count.min(cap - start);
        dst[start..start + first].copy_from_slice(&src[start..start + first]);
        let rem = count - first;
        if rem > 0 {
            dst[..rem].copy_from_slice(&src[..rem]);
        }
    }

    #[inline(always)]
    fn read_tap(&self, tap: usize, delay_frames: f64) -> f64 {
        let len = self.scratch.len();
        let valid = self.speculative.valid;
        if valid == 0 {
            return 0.0;
        }
        let clamped = delay_frames.clamp(1.0, (len.saturating_sub(2)) as f64);
        let whole = clamped.floor() as usize;
        let frac = clamped - whole as f64;
        let s0 = if whole <= valid {
            let idx = (self.speculative.next + len - whole) % len;
            f64::from(self.scratch[idx][tap])
        } else {
            0.0
        };
        let s1 = if whole < valid {
            let idx = (self.speculative.next + len - (whole + 1)) % len;
            f64::from(self.scratch[idx][tap])
        } else {
            0.0
        };
        s0 + (s1 - s0) * frac
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let in_l = if frame[0].is_finite() {
            f64::from(frame[0])
        } else {
            0.0
        };
        let in_r = if frame[1].is_finite() {
            f64::from(frame[1])
        } else {
            0.0
        };
        let sr = f64::from(self.rate);
        let samples_per_ms = sr * 1e-3;
        let dry_gain = self.speculative.dry_gain.advance();

        let inputs = [in_l, 0.5 * (in_l + in_r), in_r];
        let mut wet_l = 0.0;
        let mut wet_r = 0.0;
        let mut write_entry = [0.0_f32; 3];
        let mut max_tap_energy = 0.0_f64;

        for tap in 0..3 {
            let delay_ms = self.speculative.taps[tap].time_ms.advance();
            let feedback = self.speculative.taps[tap].feedback.advance();
            let freq_moving = !self.speculative.taps[tap].freq_hz.is_settled()
                || !self.speculative.taps[tap].width.is_settled();
            let freq_hz = self.speculative.taps[tap].freq_hz.advance();
            let width = self.speculative.taps[tap].width.advance();
            if freq_moving {
                self.speculative.taps[tap].bp = tap_bandpass(freq_hz, width, self.rate);
            }
            let vol = self.speculative.taps[tap].volume.advance();
            let pan = self.speculative.taps[tap].pan.advance();
            let bp = self.speculative.taps[tap].bp;

            let delayed = self.read_tap(tap, delay_ms * samples_per_ms);
            let filtered_in = self.speculative.taps[tap].filter.process(inputs[tap], bp);
            let fed = filtered_in + delayed * feedback;
            // Soft saturation keeps high-feedback loops strictly bounded.
            let stored = if fed.abs() > 2.0 {
                2.0 * (fed * 0.5).tanh()
            } else {
                fed
            };
            let stored_clean = flush_quiet(stored);
            write_entry[tap] = stored_clean as f32;
            max_tap_energy = max_tap_energy.max(delayed.abs()).max(stored_clean.abs());

            let (pl, pr) = pan_gains(pan);
            wet_l += delayed * vol * pl;
            wet_r += delayed * vol * pr;
        }

        let len = self.scratch.len();
        let pos = self.speculative.next;
        self.scratch[pos] = write_entry;
        self.speculative.next = (pos + 1) % len;
        if self.speculative.valid < len {
            self.speculative.valid += 1;
        }
        if self.dirty_len < len {
            self.dirty_len += 1;
        }

        if in_l == 0.0 && in_r == 0.0 && max_tap_energy < 1.0e-7 {
            self.speculative.silent_frames = self
                .speculative
                .silent_frames
                .saturating_add(1)
                .min(self.tail_limit);
        } else {
            self.speculative.silent_frames = 0;
        }

        if !bypassed {
            *frame = [
                (in_l * dry_gain + wet_l) as f32,
                (in_r * dry_gain + wet_r) as f32,
            ];
        }
    }

    fn flush_filters(&mut self) {
        for tap in &mut self.speculative.taps {
            tap.filter.flush();
        }
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if self.speculative.is_quiescent(self.tail_limit)
            && self.speculative.dry_gain.is_settled()
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        for frame in frames {
            self.process_frame(frame, bypassed);
        }
        self.flush_filters();
    }

    fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if !self.open {
            self.begin_block();
        }
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved =
            self.speculative
                .controls
                .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, 0)?
            {
                self.speculative.retarget(next.effective());
                self.speculative.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) =
                self.speculative
                    .controls
                    .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.speculative.retarget(next.effective());
                self.speculative.controls.install(next);
            }
            self.process_frame(frame, bypassed);
        }
        self.flush_filters();
        Ok(())
    }
}

impl OwnedProcessorRuntime for FilterDelayRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.primary.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [a, b]) = self.control_storage()?;
        inline.checked_add(a)?.checked_add(b)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.dirty_start = self.speculative.next;
        self.dirty_len = 0;
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block(frames, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        if !self.open {
            self.begin_block();
        }
        self.process_frames(frames, true);
    }
    fn commit_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        Self::copy_interval(
            &self.scratch,
            &mut self.committed,
            self.dirty_start,
            self.dirty_len,
        );
        self.primary = self.speculative;
        self.dirty_len = 0;
        self.open = false;
    }
    fn rollback_block(&mut self) {
        if self.direct_commit || !self.open {
            return;
        }
        Self::copy_interval(
            &self.committed,
            &mut self.scratch,
            self.dirty_start,
            self.dirty_len,
        );
        self.speculative = self.primary;
        self.dirty_len = 0;
        self.open = false;
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                Self::copy_interval(
                    &self.scratch,
                    &mut self.committed,
                    self.dirty_start,
                    self.dirty_len,
                );
                self.primary = self.speculative;
                self.dirty_len = 0;
                self.open = false;
            }
        }
        true
    }
    fn reset(&mut self) {
        let admitted = std::array::from_fn(|i| self.primary.controls.admitted(i));
        if let Ok(mut fresh) = FilterDelayScalar::new(self.settings, self.rate, admitted) {
            fresh.stale_slots = true;
            self.primary = fresh;
            self.speculative = fresh;
        }
        self.dirty_start = 0;
        self.dirty_len = 0;
        self.open = self.direct_commit;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.speculative.is_quiescent(self.tail_limit)
        } else {
            self.primary.is_quiescent(self.tail_limit)
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.speculative.is_quiescent(self.tail_limit)
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| !self.open && !old.open && self.rate == old.rate)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            let len = old.committed.len();
            let start = (old.primary.next + len - old.primary.valid) % len;
            Self::copy_interval(
                &old.committed,
                &mut self.committed,
                start,
                old.primary.valid,
            );
            Self::copy_interval(&old.committed, &mut self.scratch, start, old.primary.valid);
            self.primary.next = old.primary.next;
            self.primary.valid = old.primary.valid;
            self.primary.silent_frames = old.primary.silent_frames;
            self.primary.stale_slots = true;
            self.primary.dry_gain.inherit_value(&old.primary.dry_gain);
            for (dst, src) in self.primary.taps.iter_mut().zip(&old.primary.taps) {
                dst.filter = src.filter;
                dst.time_ms.inherit_value(&src.time_ms);
                dst.feedback.inherit_value(&src.feedback);
                dst.freq_hz.inherit_value(&src.freq_hz);
                dst.width.inherit_value(&src.width);
                dst.volume.inherit_value(&src.volume);
                dst.pan.inherit_value(&src.pan);
                dst.bp = tap_bandpass(dst.freq_hz.value(), dst.width.value(), self.rate);
            }
            self.speculative = self.primary;
            self.dirty_start = self.primary.next;
            self.dirty_len = 0;
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice::EMPTY_DEVICE_RESOURCES;

    #[test]
    fn codec_round_trips_and_refuses_malformed_or_unsupported_versions() {
        let default = FILTER_DELAY_DEFINITION.default_state().unwrap();
        assert_eq!(default.state_version(), 1);
        assert_eq!(default.payload().len(), STATE_BYTES);
        assert_eq!(
            FILTER_DELAY_DEFINITION.migrate_state(&default).unwrap(),
            default
        );

        let patched = FILTER_DELAY_DEFINITION
            .patch_parameter(&default, parameter::L_TIME_MS, ParameterValue::Float(100.0))
            .unwrap();
        assert_eq!(
            FILTER_DELAY_DEFINITION
                .read_parameter(&patched, parameter::L_TIME_MS)
                .unwrap(),
            ParameterValue::Float(100.0)
        );

        let future =
            NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 2, default.payload().to_vec()).unwrap();
        assert_eq!(
            FILTER_DELAY_DEFINITION.migrate_state(&future),
            Err(DeviceContractError::UnsupportedStateVersion)
        );
        let short = NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 1, vec![0; 16]).unwrap();
        assert_eq!(
            FILTER_DELAY_DEFINITION.migrate_state(&short),
            Err(DeviceContractError::MalformedState)
        );
        // Non-boolean word for L_ON must be refused.
        let mut bad_bool = default.payload().to_vec();
        bad_bool[4..8].copy_from_slice(&2_u32.to_le_bytes());
        let bad_state = NativeDeviceState::new(FILTER_DELAY_TYPE_ID, 1, bad_bool).unwrap();
        assert_eq!(
            FILTER_DELAY_DEFINITION.migrate_state(&bad_state),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn impulse_produces_exact_tap_arrival_panning_and_decaying_feedback() {
        let mut state = FILTER_DELAY_DEFINITION.default_state().unwrap();
        // Mute dry, enable only L tap at 10 ms (480 frames at 48 kHz), pan hard left, 0 dB, 0.5 fb.
        for (param, val) in [
            (parameter::DRY_DB, ParameterValue::Float(MIN_DB)),
            (parameter::L_ON, ParameterValue::Bool(true)),
            (parameter::L_TIME_MS, ParameterValue::Float(10.0)),
            (parameter::L_FEEDBACK, ParameterValue::Float(0.5)),
            (parameter::L_VOLUME_DB, ParameterValue::Float(0.0)),
            (parameter::L_PAN, ParameterValue::Float(-1.0)),
            (parameter::C_ON, ParameterValue::Bool(false)),
            (parameter::R_ON, ParameterValue::Bool(false)),
        ] {
            state = FILTER_DELAY_DEFINITION
                .patch_parameter(&state, param, val)
                .unwrap();
        }
        let prepared = FilterDelayDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        assert_eq!(prepared.algorithmic_latency_frames(), Some(0));
        let mut rt = prepared.create_runtime().unwrap();

        let mut buf = vec![[0.0_f32; 2]; 1_200];
        buf[0] = [1.0, 0.0];
        rt.begin_block();
        rt.process_block(&mut buf, &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();

        // Silent before 480 frames.
        assert!(buf[..480].iter().all(|&f| f == [0.0, 0.0]));
        // First echo arrives at frame 480 on left channel only (right pan gain == 0).
        let first_peak = buf[480..520]
            .iter()
            .map(|f| f[0].abs())
            .fold(0.0_f32, f32::max);
        let first_right = buf[480..520]
            .iter()
            .map(|f| f[1].abs())
            .fold(0.0_f32, f32::max);
        assert!(
            first_peak > 0.05,
            "expected tap echo at 10 ms, got {first_peak}"
        );
        assert!(
            first_right < 1e-6,
            "hard-left pan must keep right channel silent"
        );

        // Second echo at frame 960 decays by feedback factor 0.5.
        let second_peak = buf[960..1_000]
            .iter()
            .map(|f| f[0].abs())
            .fold(0.0_f32, f32::max);
        let ratio = second_peak / first_peak;
        assert!(
            (ratio - 0.5).abs() < 0.05,
            "expected feedback decay ~0.5, got {ratio:.3}"
        );
    }

    #[test]
    fn block_partition_rollback_and_non_finite_safety() {
        let state = FILTER_DELAY_DEFINITION.default_state().unwrap();
        let prepared = FilterDelayDefinition::prepare_owned(&state, 48_000, &[]).unwrap();

        let mut input = vec![[0.0_f32; 2]; 1_024];
        for (i, frame) in input.iter_mut().enumerate() {
            let s = (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32 * 0.4;
            *frame = [s, -s * 0.5];
        }

        let mut whole = input.clone();
        let mut rt_whole = prepared.create_runtime().unwrap();
        rt_whole.begin_block();
        rt_whole.process_block(&mut whole, &EMPTY_DEVICE_RESOURCES);
        rt_whole.commit_block();

        let mut split = input.clone();
        let mut rt_split = prepared.create_runtime().unwrap();
        let mut cursor = 0;
        for chunk in [1, 17, 64, 128, 33, 256, 525] {
            let end = (cursor + chunk).min(split.len());
            // Exercise rollback before commit to prove transactional ring isolation.
            let mut discarded = split[cursor..end].to_vec();
            rt_split.begin_block();
            rt_split.process_block(&mut discarded, &EMPTY_DEVICE_RESOURCES);
            rt_split.rollback_block();

            rt_split.begin_block();
            rt_split.process_block(&mut split[cursor..end], &EMPTY_DEVICE_RESOURCES);
            rt_split.commit_block();
            cursor = end;
        }
        assert_eq!(
            whole, split,
            "block partitioning + rollback must be bit-exact"
        );

        // Non-finite input produces finite output and reset restores quiescence.
        let mut bad = vec![[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, 0.25]];
        rt_whole.begin_block();
        rt_whole.process_block(&mut bad, &EMPTY_DEVICE_RESOURCES);
        rt_whole.commit_block();
        assert!(bad.iter().flatten().all(|s| s.is_finite()));

        rt_whole.reset();
        assert!(rt_whole.committed_is_quiescent());
    }
}
