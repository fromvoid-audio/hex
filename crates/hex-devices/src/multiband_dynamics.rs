//! Original stereo 3-band upward/downward dynamics processor
//! (`hex.multiband_dynamics`) for the registered native host (`#2685`).
//!
//! # Signal Path
//! Splits stereo input through a phase-coherent 3-band Linkwitz-Riley LR4
//! (`24 dB/oct`) crossover (`freq_low`, `freq_high`) with complementary
//! phase-matching all-pass on the low band so `low + mid + high` sums to a
//! flat `0.0 dB` all-pass response when dynamics are transparent.
//!
//! Each band (`low`, `mid`, `high`) runs an independent stereo-linked Peak or
//! RMS envelope detector driving dual-zone dynamics:
//! - **Above threshold** (`above_thresh`, `above_ratio`): downward compression
//!   for levels above `above_thresh`.
//! - **Below threshold** (`below_thresh`, `below_ratio`): bounded upward
//!   compression (up to `+24 dB` above a `-96 dBFS` noise gate floor so
//!   silence never blows up) for levels below `below_thresh`.
//! - Per-band **Attack**, **Release** (scaled by global **Time**), and **Gain**,
//!   plus global **Amount** (`0..1` dynamics depth) and **Output Gain**.
//!
//! Zero algorithmic latency (`0` frames), fixed-inline `Copy` runtime with zero
//! callback heap allocations, full sample-rate parameter automation, smoothed
//! bypass, and finite quiescent tail.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 27 little-endian 32-bit words (108 bytes) in
//!   descriptor order (`freq_low`, `freq_high`, `detector`, `amount`, `time`,
//!   `output_gain`, followed by 7 parameters each for `low`, `mid`, `high`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{BiquadCoefficients, Decibels, OnePoleSmoother, flush_quiet};
use hex_lattice::{
    DevicePreparationContext, NativeDeviceDefinition, NativeProcessorRuntime, OutputTail,
    PreparedNativeProcessor, PreparedProcessorFactory, PreparedRuntimeDevice,
    ProcessorInstanceIdentity, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterModulation, ParameterNormalization,
    ParameterPresentation, ParameterSemantics, ParameterSmoothing, ParameterValue,
};
use std::any::Any;

pub const MULTIBAND_DYNAMICS_TYPE_ID: DeviceTypeId =
    DeviceTypeId::from_static("hex.multiband_dynamics");
pub const MULTIBAND_DYNAMICS_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 27;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
const SMOOTHING_MS: f64 = 5.0;
const RMS_WINDOW_SECONDS: f64 = 0.010;
const SILENCE_FLOOR_DB: f64 = -96.0;
const MAX_UPWARD_BOOST_DB: f64 = 24.0;
const MAX_TAIL_SECONDS: u32 = 12;

pub const DETECTORS: &[&str] = &["peak", "rms"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const FREQ_LOW: ParameterId = ParameterId::from_static(1);
    pub const FREQ_HIGH: ParameterId = ParameterId::from_static(2);
    pub const DETECTOR: ParameterId = ParameterId::from_static(3);
    pub const AMOUNT: ParameterId = ParameterId::from_static(4);
    pub const TIME: ParameterId = ParameterId::from_static(5);
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(6);

    pub const LOW_ABOVE_THRESH: ParameterId = ParameterId::from_static(7);
    pub const LOW_ABOVE_RATIO: ParameterId = ParameterId::from_static(8);
    pub const LOW_BELOW_THRESH: ParameterId = ParameterId::from_static(9);
    pub const LOW_BELOW_RATIO: ParameterId = ParameterId::from_static(10);
    pub const LOW_ATTACK: ParameterId = ParameterId::from_static(11);
    pub const LOW_RELEASE: ParameterId = ParameterId::from_static(12);
    pub const LOW_GAIN: ParameterId = ParameterId::from_static(13);

    pub const MID_ABOVE_THRESH: ParameterId = ParameterId::from_static(14);
    pub const MID_ABOVE_RATIO: ParameterId = ParameterId::from_static(15);
    pub const MID_BELOW_THRESH: ParameterId = ParameterId::from_static(16);
    pub const MID_BELOW_RATIO: ParameterId = ParameterId::from_static(17);
    pub const MID_ATTACK: ParameterId = ParameterId::from_static(18);
    pub const MID_RELEASE: ParameterId = ParameterId::from_static(19);
    pub const MID_GAIN: ParameterId = ParameterId::from_static(20);

    pub const HIGH_ABOVE_THRESH: ParameterId = ParameterId::from_static(21);
    pub const HIGH_ABOVE_RATIO: ParameterId = ParameterId::from_static(22);
    pub const HIGH_BELOW_THRESH: ParameterId = ParameterId::from_static(23);
    pub const HIGH_BELOW_RATIO: ParameterId = ParameterId::from_static(24);
    pub const HIGH_ATTACK: ParameterId = ParameterId::from_static(25);
    pub const HIGH_RELEASE: ParameterId = ParameterId::from_static(26);
    pub const HIGH_GAIN: ParameterId = ParameterId::from_static(27);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BandSettings {
    above_thresh_db: f32,
    above_ratio: f32,
    below_thresh_db: f32,
    below_ratio: f32,
    attack_ms: f32,
    release_ms: f32,
    gain_db: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    freq_low_hz: f32,
    freq_high_hz: f32,
    detector: u32,
    amount: f32,
    time: f32,
    output_gain_db: f32,
    bands: [BandSettings; 3],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            freq_low_hz: 120.0,
            freq_high_hz: 2_500.0,
            detector: 0,
            amount: 1.0,
            time: 1.0,
            output_gain_db: 0.0,
            bands: [
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 15.0,
                    release_ms: 200.0,
                    gain_db: 0.0,
                },
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 10.0,
                    release_ms: 150.0,
                    gain_db: 0.0,
                },
                BandSettings {
                    above_thresh_db: -12.0,
                    above_ratio: 1.0,
                    below_thresh_db: -40.0,
                    below_ratio: 1.0,
                    attack_ms: 5.0,
                    release_ms: 100.0,
                    gain_db: 0.0,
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

const CHOICE_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::CHOICE_ENVELOPE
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

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_LOW,
            "freq low",
            50.0,
            5_000.0,
            120.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.freq_low_hz,
        |s, v| s.freq_low_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_HIGH,
            "freq high",
            500.0,
            18_000.0,
            2_500.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.freq_high_hz,
        |s, v| s.freq_high_hz = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::DETECTOR,
            label: hex_lattice_contract::ParameterLabel::from_static("detector"),
            kind: ParameterKind::Choice { labels: DETECTORS },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.detector,
        |s, v| {
            if (v as usize) < DETECTORS.len() {
                s.detector = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::AMOUNT,
            "amount",
            0.0,
            1.0,
            1.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.amount,
        |s, v| s.amount = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::TIME,
            "time",
            0.1,
            10.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.time,
        |s, v| s.time = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::OUTPUT_GAIN,
            "output",
            -24.0,
            24.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.output_gain_db,
        |s, v| s.output_gain_db = v,
    ),
    // Low band (7..=13)
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_ABOVE_THRESH,
            "low above thresh",
            -60.0,
            0.0,
            -12.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[0].above_thresh_db,
        |s, v| s.bands[0].above_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_ABOVE_RATIO,
            "low above ratio",
            1.0,
            20.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[0].above_ratio,
        |s, v| s.bands[0].above_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_BELOW_THRESH,
            "low below thresh",
            -80.0,
            -6.0,
            -40.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[0].below_thresh_db,
        |s, v| s.bands[0].below_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_BELOW_RATIO,
            "low below ratio",
            1.0,
            10.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[0].below_ratio,
        |s, v| s.bands[0].below_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_ATTACK,
            "low attack",
            0.1,
            200.0,
            15.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[0].attack_ms,
        |s, v| s.bands[0].attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_RELEASE,
            "low release",
            10.0,
            2_000.0,
            200.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[0].release_ms,
        |s, v| s.bands[0].release_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_GAIN,
            "low gain",
            -24.0,
            24.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[0].gain_db,
        |s, v| s.bands[0].gain_db = v,
    ),
    // Mid band (14..=20)
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_ABOVE_THRESH,
            "mid above thresh",
            -60.0,
            0.0,
            -12.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[1].above_thresh_db,
        |s, v| s.bands[1].above_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_ABOVE_RATIO,
            "mid above ratio",
            1.0,
            20.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[1].above_ratio,
        |s, v| s.bands[1].above_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_BELOW_THRESH,
            "mid below thresh",
            -80.0,
            -6.0,
            -40.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[1].below_thresh_db,
        |s, v| s.bands[1].below_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_BELOW_RATIO,
            "mid below ratio",
            1.0,
            10.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[1].below_ratio,
        |s, v| s.bands[1].below_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_ATTACK,
            "mid attack",
            0.1,
            200.0,
            10.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[1].attack_ms,
        |s, v| s.bands[1].attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_RELEASE,
            "mid release",
            10.0,
            2_000.0,
            150.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[1].release_ms,
        |s, v| s.bands[1].release_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_GAIN,
            "mid gain",
            -24.0,
            24.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[1].gain_db,
        |s, v| s.bands[1].gain_db = v,
    ),
    // High band (21..=27)
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_ABOVE_THRESH,
            "high above thresh",
            -60.0,
            0.0,
            -12.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[2].above_thresh_db,
        |s, v| s.bands[2].above_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_ABOVE_RATIO,
            "high above ratio",
            1.0,
            20.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[2].above_ratio,
        |s, v| s.bands[2].above_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_BELOW_THRESH,
            "high below thresh",
            -80.0,
            -6.0,
            -40.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[2].below_thresh_db,
        |s, v| s.bands[2].below_thresh_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_BELOW_RATIO,
            "high below ratio",
            1.0,
            10.0,
            1.0,
            None,
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[2].below_ratio,
        |s, v| s.bands[2].below_ratio = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_ATTACK,
            "high attack",
            0.1,
            200.0,
            5.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[2].attack_ms,
        |s, v| s.bands[2].attack_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_RELEASE,
            "high release",
            10.0,
            2_000.0,
            100.0,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.bands[2].release_ms,
        |s, v| s.bands[2].release_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_GAIN,
            "high gain",
            -24.0,
            24.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bands[2].gain_db,
        |s, v| s.bands[2].gain_db = v,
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
    BINDINGS[22].descriptor,
    BINDINGS[23].descriptor,
    BINDINGS[24].descriptor,
    BINDINGS[25].descriptor,
    BINDINGS[26].descriptor,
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
    NativeDeviceState::new(
        MULTIBAND_DYNAMICS_TYPE_ID,
        MULTIBAND_DYNAMICS_STATE_VERSION,
        payload,
    )
}

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != MULTIBAND_DYNAMICS_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != MULTIBAND_DYNAMICS_STATE_VERSION {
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
            ParameterKind::Bool => ParameterValue::Bool(word != 0),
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

pub struct MultibandDynamicsDefinition;
pub static MULTIBAND_DYNAMICS_DEFINITION: MultibandDynamicsDefinition = MultibandDynamicsDefinition;

impl NativeDeviceMetadata for MultibandDynamicsDefinition {
    fn type_id(&self) -> DeviceTypeId {
        MULTIBAND_DYNAMICS_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("multiband dynamics")
    }
    fn state_version(&self) -> u32 {
        MULTIBAND_DYNAMICS_STATE_VERSION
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct Lr4Crossover {
    low_lp: BiquadCoefficients,
    low_hp: BiquadCoefficients,
    high_lp: BiquadCoefficients,
    high_hp: BiquadCoefficients,
    low_ap: BiquadCoefficients,
}

fn butterworth_2nd(
    freq_hz: f64,
    sample_rate: f64,
) -> (BiquadCoefficients, BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    let clamped = freq_hz.clamp(20.0, (sample_rate * 0.45).max(20.0));
    let omega = std::f64::consts::TAU * clamped / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    let alpha = sine / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let lp_b1 = (1.0 - cosine) / a0;
    let lp_b0 = lp_b1 * 0.5;
    let hp_b1 = -(1.0 + cosine) / a0;
    let hp_b0 = -hp_b1 * 0.5;
    let lp = BiquadCoefficients {
        b0: lp_b0,
        b1: lp_b1,
        b2: lp_b0,
        a1,
        a2,
    };
    let hp = BiquadCoefficients {
        b0: hp_b0,
        b1: hp_b1,
        b2: hp_b0,
        a1,
        a2,
    };
    let ap = BiquadCoefficients {
        b0: a2,
        b1: a1,
        b2: 1.0,
        a1,
        a2,
    };
    (lp, hp, ap)
}

impl Lr4Crossover {
    fn compute(freq_low_hz: f64, freq_high_hz: f64, sample_rate: u32) -> Self {
        let sr = f64::from(sample_rate);
        let max_hz = (sr * 0.45).max(100.0);
        let high = freq_high_hz.clamp(500.0_f64.min(max_hz), max_hz);
        let low = freq_low_hz.clamp(50.0_f64.min(high), high);
        let (low_lp, low_hp, _) = butterworth_2nd(low, sr);
        let (high_lp, high_hp, low_ap) = butterworth_2nd(high, sr);
        Self {
            low_lp,
            low_hp,
            high_lp,
            high_hp,
            low_ap,
        }
    }
}

#[inline]
fn db_to_linear(db: f64) -> f64 {
    Decibels::new(db)
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[inline]
fn linear_to_db(amp: f64) -> f64 {
    if !amp.is_finite() || amp <= 1.0e-6 {
        return SILENCE_FLOOR_DB;
    }
    (20.0 * amp.log10()).max(SILENCE_FLOOR_DB)
}

#[inline]
fn envelope_coeff(ms: f64, sample_rate: u32) -> f64 {
    let seconds = (ms * 0.001).clamp(1.0e-5, 20.0);
    (-1.0 / (seconds * f64::from(sample_rate))).exp()
}

/// Static dual-zone gain law (dB) for a band detector level in dBFS.
fn band_target_gain_db(level_db: f64, band: BandSettings, amount: f64) -> f64 {
    if !level_db.is_finite() || level_db <= SILENCE_FLOOR_DB || amount <= 0.0 {
        return 0.0;
    }
    let above_thresh = f64::from(band.above_thresh_db);
    let above_ratio = f64::from(band.above_ratio).max(1.0);
    let below_thresh = f64::from(band.below_thresh_db).min(above_thresh);
    let below_ratio = f64::from(band.below_ratio).max(1.0);

    let delta_db = if level_db > above_thresh && above_ratio > 1.0 {
        // Downward compression above upper threshold.
        -((level_db - above_thresh) * (1.0 - 1.0 / above_ratio))
    } else if level_db < below_thresh && below_ratio > 1.0 {
        // Upward compression below lower threshold, bounded so noise floor never blows up.
        ((below_thresh - level_db) * (1.0 - 1.0 / below_ratio)).min(MAX_UPWARD_BOOST_DB)
    } else {
        0.0
    };
    delta_db * amount.clamp(0.0, 1.0)
}

impl MultibandDynamicsDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedMultibandDynamics, DeviceContractError> {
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
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let make_smoother = |initial: f64| -> Result<OnePoleSmoother, DeviceContractError> {
            OnePoleSmoother::from_coefficient(initial, smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        let freq_low = make_smoother(f64::from(settings.freq_low_hz))?;
        let freq_high = make_smoother(f64::from(settings.freq_high_hz))?;
        let amount = make_smoother(f64::from(settings.amount))?;
        let output_gain = make_smoother(db_to_linear(f64::from(settings.output_gain_db)))?;
        let band_gains = [
            make_smoother(db_to_linear(f64::from(settings.bands[0].gain_db)))?,
            make_smoother(db_to_linear(f64::from(settings.bands[1].gain_db)))?,
            make_smoother(db_to_linear(f64::from(settings.bands[2].gain_db)))?,
        ];
        let crossover = Lr4Crossover::compute(
            f64::from(settings.freq_low_hz),
            f64::from(settings.freq_high_hz),
            sample_rate,
        );
        let rms_coeff = (-1.0 / (RMS_WINDOW_SECONDS * f64::from(sample_rate))).exp();
        let max_tail_frames = u64::from(sample_rate) * u64::from(MAX_TAIL_SECONDS);
        Ok(PreparedMultibandDynamics {
            settings,
            sample_rate,
            admitted,
            freq_low,
            freq_high,
            amount,
            output_gain,
            band_gains,
            crossover,
            rms_coeff,
            max_tail_frames,
        })
    }
}

impl NativeDeviceDefinition for MultibandDynamicsDefinition {
    fn source_effect_factory_bytes(&self) -> Option<usize> {
        Some(crate::source_effect_arc_bytes::<PreparedMultibandDynamics>())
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
            processor: Some(PreparedProcessorFactory::Owned(std::sync::Arc::new(
                factory,
            ))),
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
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreparedMultibandDynamics {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    freq_low: OnePoleSmoother,
    freq_high: OnePoleSmoother,
    amount: OnePoleSmoother,
    output_gain: OnePoleSmoother,
    band_gains: [OnePoleSmoother; 3],
    crossover: Lr4Crossover,
    rms_coeff: f64,
    max_tail_frames: u64,
}

impl PreparedMultibandDynamics {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedMultibandDynamics {
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
    fn parameter_automation_descriptor(
        &self,
        parameter: ParameterId,
    ) -> Option<ParameterDescriptor> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.descriptor)
            })
            .flatten()
    }
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.supports(parameter)
    }
    fn parameter_modulation_semantics(&self, parameter: ParameterId) -> Option<ParameterSemantics> {
        self.supports(parameter)
            .then(|| {
                crate::parameter_binding::binding(&BINDINGS, parameter)
                    .ok()
                    .map(|b| b.semantics)
            })
            .flatten()
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<MultibandDynamicsRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: self.max_tail_frames,
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedMultibandDynamics {
    type Runtime = MultibandDynamicsRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        MultibandDynamicsRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            current: self.settings,
            freq_low: self.freq_low,
            freq_high: self.freq_high,
            amount: self.amount,
            output_gain: self.output_gain,
            band_gains: self.band_gains,
            crossover: self.crossover,
            channels: [CrossoverChannelState::default(); 2],
            bands: [BandDetectorState::default(); 3],
            quiescent: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
    #[inline]
    fn is_clear(&self) -> bool {
        self.z1 == 0.0 && self.z2 == 0.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CrossoverChannelState {
    low_lp: [BiquadState; 2],
    low_hp: [BiquadState; 2],
    high_lp: [BiquadState; 2],
    high_hp: [BiquadState; 2],
    low_ap: BiquadState,
}

impl CrossoverChannelState {
    #[inline(always)]
    fn split(&mut self, input: f64, x: &Lr4Crossover) -> [f64; 3] {
        let low_s1 = self.low_lp[0].process(input, x.low_lp);
        let low_raw = self.low_lp[1].process(low_s1, x.low_lp);
        let up_s1 = self.low_hp[0].process(input, x.low_hp);
        let upper = self.low_hp[1].process(up_s1, x.low_hp);
        let low = self.low_ap.process(low_raw, x.low_ap);
        let mid_s1 = self.high_lp[0].process(upper, x.high_lp);
        let mid = self.high_lp[1].process(mid_s1, x.high_lp);
        let high_s1 = self.high_hp[0].process(upper, x.high_hp);
        let high = self.high_hp[1].process(high_s1, x.high_hp);
        [low, mid, high]
    }
    fn flush(&mut self) {
        for s in &mut self.low_lp {
            s.flush();
        }
        for s in &mut self.low_hp {
            s.flush();
        }
        for s in &mut self.high_lp {
            s.flush();
        }
        for s in &mut self.high_hp {
            s.flush();
        }
        self.low_ap.flush();
    }
    fn is_clear(&self) -> bool {
        self.low_lp.iter().all(BiquadState::is_clear)
            && self.low_hp.iter().all(BiquadState::is_clear)
            && self.high_lp.iter().all(BiquadState::is_clear)
            && self.high_hp.iter().all(BiquadState::is_clear)
            && self.low_ap.is_clear()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct BandDetectorState {
    rms_sq: f64,
    gain_db: f64,
}

impl BandDetectorState {
    fn flush(&mut self) {
        self.rms_sq = flush_quiet(self.rms_sq);
        self.gain_db = flush_quiet(self.gain_db);
    }
    fn is_clear(&self) -> bool {
        self.rms_sq == 0.0 && self.gain_db == 0.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MultibandDynamicsRuntime {
    base: PreparedMultibandDynamics,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    current: Settings,
    freq_low: OnePoleSmoother,
    freq_high: OnePoleSmoother,
    amount: OnePoleSmoother,
    output_gain: OnePoleSmoother,
    band_gains: [OnePoleSmoother; 3],
    crossover: Lr4Crossover,
    channels: [CrossoverChannelState; 2],
    bands: [BandDetectorState; 3],
    quiescent: bool,
}

impl MultibandDynamicsRuntime {
    fn apply_targets(&mut self, next: Settings) {
        self.current = next;
        self.freq_low.set_target(f64::from(next.freq_low_hz));
        self.freq_high.set_target(f64::from(next.freq_high_hz));
        self.amount.set_target(f64::from(next.amount));
        self.output_gain
            .set_target(db_to_linear(f64::from(next.output_gain_db)));
        for (i, band) in next.bands.iter().enumerate() {
            self.band_gains[i].set_target(db_to_linear(f64::from(band.gain_db)));
        }
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let freq_moving = !self.freq_low.is_settled() || !self.freq_high.is_settled();
        let freq_low = self.freq_low.advance();
        let freq_high = self.freq_high.advance();
        if freq_moving {
            self.crossover = Lr4Crossover::compute(freq_low, freq_high, self.base.sample_rate);
        }
        let amount = self.amount.advance();
        let out_gain = self.output_gain.advance();
        let band_out_gains = [
            self.band_gains[0].advance(),
            self.band_gains[1].advance(),
            self.band_gains[2].advance(),
        ];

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

        let left_bands = self.channels[0].split(in_l, &self.crossover);
        let right_bands = self.channels[1].split(in_r, &self.crossover);

        let use_rms = self.current.detector == 1;
        let rms_c = self.base.rms_coeff;
        let time_scale = f64::from(self.current.time).clamp(0.1, 10.0);
        let sr = self.base.sample_rate;

        let mut sum_l = 0.0;
        let mut sum_r = 0.0;
        for b in 0..3 {
            let bl = left_bands[b];
            let br = right_bands[b];
            let linked_sq = 0.5 * (bl * bl + br * br);
            let det = &mut self.bands[b];
            det.rms_sq = rms_c * det.rms_sq + (1.0 - rms_c) * linked_sq;
            let level = if use_rms {
                det.rms_sq.max(0.0).sqrt()
            } else {
                bl.abs().max(br.abs())
            };
            let level_db = linear_to_db(level);
            let band_cfg = self.current.bands[b];
            let target_db = band_target_gain_db(level_db, band_cfg, amount);
            let moving_away_from_zero = target_db.abs() > det.gain_db.abs();
            let ms = if moving_away_from_zero {
                f64::from(band_cfg.attack_ms) * time_scale
            } else {
                f64::from(band_cfg.release_ms) * time_scale
            };
            let c = envelope_coeff(ms, sr);
            det.gain_db = c * det.gain_db + (1.0 - c) * target_db;
            let linear = db_to_linear(det.gain_db) * band_out_gains[b];
            sum_l += bl * linear;
            sum_r += br * linear;
        }

        if !bypassed {
            *frame = [(sum_l * out_gain) as f32, (sum_r * out_gain) as f32];
        }
    }

    fn flush_block_state(&mut self) {
        self.channels[0].flush();
        self.channels[1].flush();
        for band in &mut self.bands {
            band.flush();
        }
        self.quiescent = self.channels.iter().all(CrossoverChannelState::is_clear)
            && self.bands.iter().all(BandDetectorState::is_clear);
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if self.quiescent
            && self.freq_low.is_settled()
            && self.freq_high.is_settled()
            && self.amount.is_settled()
            && self.output_gain.is_settled()
            && self.band_gains.iter().all(|s| s.is_settled())
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        self.quiescent = false;
        for frame in frames {
            self.process_frame(frame, bypassed);
        }
        self.flush_block_state();
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn hex_lattice::NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        if frames.is_empty() {
            return Ok(());
        }
        let mut resolved = self
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        if resolved.is_constant_block() {
            if let Some(next) = self.controls.sample(&BINDINGS, &mut resolved, values, 0)? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frames(frames, bypassed);
            return Ok(());
        }
        self.quiescent = false;
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed);
        }
        self.flush_block_state();
        Ok(())
    }
}

impl NativeProcessorRuntime for MultibandDynamicsRuntime {
    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.base.supports(parameter)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_frames(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_frames(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.current = self.base.settings;
        self.freq_low = self.base.freq_low;
        self.freq_high = self.base.freq_high;
        self.amount = self.base.amount;
        self.output_gain = self.base.output_gain;
        self.band_gains = self.base.band_gains;
        self.crossover = self.base.crossover;
        self.channels = [CrossoverChannelState::default(); 2];
        self.bands = [BandDetectorState::default(); 3];
        self.quiescent = true;
    }
    fn is_quiescent(&self) -> bool {
        self.quiescent
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|previous| previous.base.sample_rate == self.base.sample_rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|previous| previous.base.sample_rate == self.base.sample_rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.bands = previous.bands;
        self.quiescent = previous.quiescent;
        self.freq_low.inherit_value(&previous.freq_low);
        self.freq_high.inherit_value(&previous.freq_high);
        self.amount.inherit_value(&previous.amount);
        self.output_gain.inherit_value(&previous.output_gain);
        for (dst, src) in self.band_gains.iter_mut().zip(&previous.band_gains) {
            dst.inherit_value(src);
        }
        self.crossover = Lr4Crossover::compute(
            self.freq_low.value(),
            self.freq_high.value(),
            self.base.sample_rate,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.freq_low.set_target(previous.freq_low.target());
            self.freq_high.set_target(previous.freq_high.target());
            self.amount.set_target(previous.amount.target());
            self.output_gain.set_target(previous.output_gain.target());
            for (dst, src) in self.band_gains.iter_mut().zip(&previous.band_gains) {
                dst.set_target(src.target());
            }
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

    fn sine_block(
        freq_hz: f64,
        amplitude: f32,
        frames: usize,
        sample_rate: u32,
    ) -> Vec<StereoFrame> {
        (0..frames)
            .map(|i| {
                let s = (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin()
                    as f32
                    * amplitude;
                [s, s]
            })
            .collect()
    }

    fn rms_tail(frames: &[StereoFrame], skip: usize) -> f64 {
        let slice = &frames[skip..];
        let sum: f64 = slice
            .iter()
            .map(|f| 0.5 * (f64::from(f[0]).powi(2) + f64::from(f[1]).powi(2)))
            .sum();
        (sum / slice.len().max(1) as f64).sqrt()
    }

    #[test]
    fn codec_round_trips_and_rejects_malformed_or_unsupported_versions() {
        let default = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
        assert_eq!(default.state_version(), 1);
        assert_eq!(default.payload().len(), STATE_BYTES);
        assert_eq!(
            MULTIBAND_DYNAMICS_DEFINITION
                .migrate_state(&default)
                .unwrap(),
            default
        );

        let patched = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &default,
                parameter::LOW_ABOVE_RATIO,
                ParameterValue::Float(4.0),
            )
            .unwrap();
        assert_eq!(
            MULTIBAND_DYNAMICS_DEFINITION
                .read_parameter(&patched, parameter::LOW_ABOVE_RATIO)
                .unwrap(),
            ParameterValue::Float(4.0)
        );

        // Wrong version / truncated / NaN payloads must be explicitly refused.
        let future =
            NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 2, default.payload().to_vec())
                .unwrap();
        assert_eq!(
            MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&future),
            Err(DeviceContractError::UnsupportedStateVersion)
        );
        let short = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 1, vec![0; 12]).unwrap();
        assert_eq!(
            MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&short),
            Err(DeviceContractError::MalformedState)
        );
        let mut nan_bytes = default.payload().to_vec();
        nan_bytes[0..4].copy_from_slice(&f32::NAN.to_bits().to_le_bytes());
        let nan_state = NativeDeviceState::new(MULTIBAND_DYNAMICS_TYPE_ID, 1, nan_bytes).unwrap();
        assert_eq!(
            MULTIBAND_DYNAMICS_DEFINITION.migrate_state(&nan_state),
            Err(DeviceContractError::MalformedState)
        );
    }

    #[test]
    fn lr4_crossover_reconstructs_flat_unity_across_low_mid_and_high_bands() {
        let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
        let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        assert_eq!(prepared.algorithmic_latency_frames(), Some(0));

        for freq_hz in [60.0, 120.0, 800.0, 2_500.0, 8_000.0] {
            // 9600 frames at 48 kHz: settle 4800 frames, measure 4800 frames (0.1 s),
            // which is an exact integer number of cycles for every test frequency.
            let input = sine_block(freq_hz, 0.5, 9_600, 48_000);
            let mut output = input.clone();
            let mut runtime = prepared.create_runtime();
            runtime.process_block(&mut output, &EMPTY_DEVICE_RESOURCES);
            let in_rms = rms_tail(&input, 4_800);
            let out_rms = rms_tail(&output, 4_800);
            let diff_db = 20.0 * (out_rms / in_rms).log10();
            assert!(
                diff_db.abs() < 0.01,
                "expected flat 0 dB LR4 sum at {freq_hz} Hz, got {diff_db:.4} dB"
            );
        }
    }

    #[test]
    fn downward_and_upward_compression_operate_independently_per_band() {
        let mut down_state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
        // Compress Low band above -18 dB at 4:1; leave Mid and High transparent.
        down_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &down_state,
                parameter::LOW_ABOVE_THRESH,
                ParameterValue::Float(-18.0),
            )
            .unwrap();
        down_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &down_state,
                parameter::LOW_ABOVE_RATIO,
                ParameterValue::Float(4.0),
            )
            .unwrap();
        down_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &down_state,
                parameter::LOW_ATTACK,
                ParameterValue::Float(1.0),
            )
            .unwrap();

        let prepared_down =
            MultibandDynamicsDefinition::prepare_owned(&down_state, 48_000, &[]).unwrap();

        // Loud 55 Hz low-band tone (-6 dBFS peak) should be attenuated significantly.
        let low_in = sine_block(55.0, 0.5, 9_600, 48_000);
        let mut low_out = low_in.clone();
        let mut rt = prepared_down.create_runtime();
        rt.process_block(&mut low_out, &EMPTY_DEVICE_RESOURCES);
        let low_gain_db = 20.0 * (rms_tail(&low_out, 4_800) / rms_tail(&low_in, 4_800)).log10();
        assert!(
            low_gain_db < -4.0,
            "expected downward compression on loud low band, got {low_gain_db:.2} dB"
        );

        // Loud 800 Hz mid-band tone stays transparent since Mid ratio is 1:1.
        let mid_in = sine_block(800.0, 0.5, 9_600, 48_000);
        let mut mid_out = mid_in.clone();
        rt.reset();
        rt.process_block(&mut mid_out, &EMPTY_DEVICE_RESOURCES);
        let mid_gain_db = 20.0 * (rms_tail(&mid_out, 4_800) / rms_tail(&mid_in, 4_800)).log10();
        assert!(
            mid_gain_db.abs() < 0.05,
            "expected transparent mid band, got {mid_gain_db:.4} dB"
        );

        // Upward compress High band below -20 dB at 4:1.
        let mut up_state = down_state;
        up_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &up_state,
                parameter::HIGH_BELOW_THRESH,
                ParameterValue::Float(-20.0),
            )
            .unwrap();
        up_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &up_state,
                parameter::HIGH_BELOW_RATIO,
                ParameterValue::Float(4.0),
            )
            .unwrap();
        up_state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &up_state,
                parameter::HIGH_ATTACK,
                ParameterValue::Float(1.0),
            )
            .unwrap();
        let prepared_up =
            MultibandDynamicsDefinition::prepare_owned(&up_state, 48_000, &[]).unwrap();

        // Quiet 8 kHz high-band tone (-34 dBFS) should receive upward boost.
        let high_in = sine_block(8_000.0, 0.02, 9_600, 48_000);
        let mut high_out = high_in.clone();
        let mut rt_up = prepared_up.create_runtime();
        rt_up.process_block(&mut high_out, &EMPTY_DEVICE_RESOURCES);
        let high_gain_db = 20.0 * (rms_tail(&high_out, 4_800) / rms_tail(&high_in, 4_800)).log10();
        assert!(
            high_gain_db > 4.0,
            "expected upward boost on quiet high band, got {high_gain_db:.2} dB"
        );

        // Pure silence never explodes into noise despite upward compression.
        let mut silence = vec![[0.0, 0.0]; 2_048];
        rt_up.reset();
        rt_up.process_block(&mut silence, &EMPTY_DEVICE_RESOURCES);
        assert!(silence.iter().all(|&f| f == [0.0, 0.0]));
        assert!(rt_up.is_quiescent());
    }

    #[test]
    fn block_partition_invariance_extreme_inputs_and_quiescence() {
        let mut state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
        state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(
                &state,
                parameter::MID_ABOVE_RATIO,
                ParameterValue::Float(6.0),
            )
            .unwrap();
        state = MULTIBAND_DYNAMICS_DEFINITION
            .patch_parameter(&state, parameter::DETECTOR, ParameterValue::Choice(1)) // RMS
            .unwrap();
        let prepared = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &[]).unwrap();

        let input = sine_block(750.0, 0.8, 1_024, 48_000);
        let mut whole = input.clone();
        let mut rt_whole = prepared.create_runtime();
        rt_whole.process_block(&mut whole, &EMPTY_DEVICE_RESOURCES);

        let mut split = input;
        let mut rt_split = prepared.create_runtime();
        let mut cursor = 0;
        for chunk in [1, 7, 13, 64, 128, 31, 255, 525] {
            let end = (cursor + chunk).min(split.len());
            rt_split.process_block(&mut split[cursor..end], &EMPTY_DEVICE_RESOURCES);
            cursor = end;
        }
        assert_eq!(whole, split, "block partitioning must be bit-exact");

        // Non-finite inputs are sanitized to finite output.
        let mut bad = vec![[f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, 0.25]];
        rt_whole.process_block(&mut bad, &EMPTY_DEVICE_RESOURCES);
        assert!(bad.iter().flatten().all(|s| s.is_finite()));

        // Reset restores quiescence.
        rt_whole.reset();
        assert!(rt_whole.is_quiescent());
    }
}
