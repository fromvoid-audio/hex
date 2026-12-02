//! Original stereo 3-band DJ isolator EQ (`hex.eq_three`) with phase-coherent
//! Linkwitz-Riley crossovers (`24 dB/oct` LR4 and `48 dB/oct` LR8) for the
//! registered native host (`#2683`).
//!
//! # Crossover & Flat-Sum Law
//! The input is split at `freq_low` into `low_raw` and `upper`, then `upper` is
//! split at `freq_high` into `mid` and `high`. `low_raw` passes through the
//! exact complementary phase-matching all-pass network at `freq_high` (one
//! 2nd-order all-pass for LR4; two cascaded 2nd-order Butterworth all-passes
//! for LR8). Because `H_lp(s)^2 + H_hp(s)^2 = B(-s) / B(s)` for both 2nd-order
//! and 4th-order Butterworth factors, `low + mid + high` sums to a flat-magnitude
//! all-pass response (`0.0 dB` across the audio band) when all three band gains
//! are `0 dB` and no band is killed.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 9 little-endian 32-bit words (36 bytes) in
//!   descriptor order (`gain_low`, `gain_mid`, `gain_high`, `kill_low`,
//!   `kill_mid`, `kill_high`, `freq_low`, `freq_high`, `slope`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{BiquadCoefficients, Decibels, OnePoleSmoother, QUIET_FLOOR, flush_quiet};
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

pub const EQ_THREE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.eq_three");
pub const EQ_THREE_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 9;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const SMOOTHING_MS: f64 = 5.0;
const MIN_GAIN_DB: f32 = -60.0;
const MAX_GAIN_DB: f32 = 6.0;
const MIN_FREQ_LOW_HZ: f32 = 50.0;
const MAX_FREQ_LOW_HZ: f32 = 5_000.0;
const MIN_FREQ_HIGH_HZ: f32 = 500.0;
const MAX_FREQ_HIGH_HZ: f32 = 18_000.0;

pub const SLOPES: &[&str] = &["24 db/oct", "48 db/oct"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const GAIN_LOW: ParameterId = ParameterId::from_static(1);
    pub const GAIN_MID: ParameterId = ParameterId::from_static(2);
    pub const GAIN_HIGH: ParameterId = ParameterId::from_static(3);
    pub const KILL_LOW: ParameterId = ParameterId::from_static(4);
    pub const KILL_MID: ParameterId = ParameterId::from_static(5);
    pub const KILL_HIGH: ParameterId = ParameterId::from_static(6);
    pub const FREQ_LOW: ParameterId = ParameterId::from_static(7);
    pub const FREQ_HIGH: ParameterId = ParameterId::from_static(8);
    pub const SLOPE: ParameterId = ParameterId::from_static(9);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    gain_low_db: f32,
    gain_mid_db: f32,
    gain_high_db: f32,
    kill_low: bool,
    kill_mid: bool,
    kill_high: bool,
    freq_low_hz: f32,
    freq_high_hz: f32,
    slope: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            gain_low_db: 0.0,
            gain_mid_db: 0.0,
            gain_high_db: 0.0,
            kill_low: false,
            kill_mid: false,
            kill_high: false,
            freq_low_hz: 250.0,
            freq_high_hz: 2_500.0,
            slope: 0,
        }
    }
}

const GAIN_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const FREQ_SEMANTICS: ParameterSemantics = ParameterSemantics {
    normalization: ParameterNormalization::PositiveLogarithmic,
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const KILL_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    ..crate::parameter_binding::BOOLEAN_ENVELOPE
};

const SLOPE_SEMANTICS: ParameterSemantics = ParameterSemantics {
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
        label,
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

const fn bool_desc(id: ParameterId, label: &'static str, default: bool) -> ParameterDescriptor {
    ParameterDescriptor {
        id,
        label,
        kind: ParameterKind::Bool,
        default: ParameterValue::Bool(default),
        presentation: ParameterPresentation::Linear,
    }
}

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_LOW,
            "gain low",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_low_db,
        |s, v| s.gain_low_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_MID,
            "gain mid",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_mid_db,
        |s, v| s.gain_mid_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::GAIN_HIGH,
            "gain high",
            MIN_GAIN_DB,
            MAX_GAIN_DB,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.gain_high_db,
        |s, v| s.gain_high_db = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_LOW, "kill low", false),
        KILL_SEMANTICS,
        |s| s.kill_low,
        |s, v| s.kill_low = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_MID, "kill mid", false),
        KILL_SEMANTICS,
        |s| s.kill_mid,
        |s, v| s.kill_mid = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::KILL_HIGH, "kill high", false),
        KILL_SEMANTICS,
        |s| s.kill_high,
        |s, v| s.kill_high = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_LOW,
            "freq low",
            MIN_FREQ_LOW_HZ,
            MAX_FREQ_LOW_HZ,
            250.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.freq_low_hz,
        |s, v| s.freq_low_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FREQ_HIGH,
            "freq high",
            MIN_FREQ_HIGH_HZ,
            MAX_FREQ_HIGH_HZ,
            2_500.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.freq_high_hz,
        |s, v| s.freq_high_hz = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::SLOPE,
            label: "slope",
            kind: ParameterKind::Choice { labels: SLOPES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        SLOPE_SEMANTICS,
        |s| s.slope,
        |s, v| {
            if (v as usize) < SLOPES.len() {
                s.slope = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
];

const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

fn decode_bool_word(word: u32) -> Result<bool, DeviceContractError> {
    match word {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(DeviceContractError::MalformedState),
    }
}

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != EQ_THREE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != EQ_THREE_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if state.payload().len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut words = [0u32; STATE_WORDS];
    for (slot, chunk) in words.iter_mut().zip(state.payload().chunks_exact(4)) {
        let bytes: [u8; 4] = chunk
            .try_into()
            .map_err(|_| DeviceContractError::MalformedState)?;
        *slot = u32::from_le_bytes(bytes);
    }
    let settings = Settings {
        gain_low_db: f32::from_bits(words[0]),
        gain_mid_db: f32::from_bits(words[1]),
        gain_high_db: f32::from_bits(words[2]),
        kill_low: decode_bool_word(words[3])?,
        kill_mid: decode_bool_word(words[4])?,
        kill_high: decode_bool_word(words[5])?,
        freq_low_hz: f32::from_bits(words[6]),
        freq_high_hz: f32::from_bits(words[7]),
        slope: words[8],
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.gain_low_db.to_bits(),
        settings.gain_mid_db.to_bits(),
        settings.gain_high_db.to_bits(),
        u32::from(settings.kill_low),
        u32::from(settings.kill_mid),
        u32::from(settings.kill_high),
        settings.freq_low_hz.to_bits(),
        settings.freq_high_hz.to_bits(),
        settings.slope,
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(EQ_THREE_TYPE_ID, EQ_THREE_STATE_VERSION, bytes)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct EqThreeDefinition;
pub static EQ_THREE_DEFINITION: EqThreeDefinition = EqThreeDefinition;

impl NativeDeviceMetadata for EqThreeDefinition {
    fn type_id(&self) -> DeviceTypeId {
        EQ_THREE_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("eq three")
    }
    fn state_version(&self) -> u32 {
        EQ_THREE_STATE_VERSION
    }
    fn descriptors(&self) -> &'static [ParameterDescriptor] {
        DESCRIPTORS
    }
    fn static_descriptors_for_state(
        &self,
        _: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<
        Option<&'static [hex_lattice_contract::ParameterDescriptor]>,
        hex_lattice_contract::DeviceContractError,
    > {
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

fn band_linear_gain(gain_db: f32, killed: bool) -> f64 {
    if killed || gain_db <= MIN_GAIN_DB {
        return 0.0;
    }
    Decibels::new(f64::from(gain_db))
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

fn effective_frequencies(freq_low: f64, freq_high: f64, sample_rate: u32) -> (f64, f64) {
    let max_hz = (f64::from(sample_rate) * 0.45).max(100.0);
    let high = freq_high.clamp(f64::from(MIN_FREQ_HIGH_HZ).min(max_hz), max_hz);
    let low = freq_low.clamp(f64::from(MIN_FREQ_LOW_HZ).min(high), high);
    (low, high)
}

/// Precomputed filter stages for one crossover frequency.
///
/// For `24 dB/oct` (LR4), stages `0..2` carry two cascaded 2nd-order Butterworth
/// biquads (`Q = 1/sqrt(2)`) and `all_pass` carries 1 complementary 2nd-order
/// all-pass (`Q = 1/sqrt(2)`).
/// For `48 dB/oct` (LR8), stages `0..4` carry two cascaded 4th-order Butterworth
/// filters (`Q1, Q2, Q1, Q2`) and `all_pass` carries 2 cascaded complementary
/// 2nd-order all-pass filters (`Q1, Q2`).
#[derive(Clone, Copy, Debug)]
struct CrossoverPair {
    low_lp: [BiquadCoefficients; 4],
    low_hp: [BiquadCoefficients; 4],
    high_lp: [BiquadCoefficients; 4],
    high_hp: [BiquadCoefficients; 4],
    low_phase_ap: [BiquadCoefficients; 2],
    eff_low_hz: f64,
    eff_high_hz: f64,
}

#[inline(always)]
fn validate_crossover_trig(frequency_hz: f64, sample_rate: f64) -> Option<(f64, f64)> {
    if !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !frequency_hz.is_finite()
        || frequency_hz <= 0.0
        || frequency_hz >= sample_rate * 0.5
    {
        return None;
    }
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    Some((cosine, sine))
}

#[inline(always)]
fn design_lp_hp_from_trig(
    cosine: f64,
    sine: f64,
    q: f64,
) -> (BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    if !q.is_finite() || q <= 0.0 {
        return (unity, unity);
    }
    let alpha = sine / (2.0 * q);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let one_minus_cos = 1.0 - cosine;
    let lp_b1 = one_minus_cos / a0;
    let lp_b0 = lp_b1 * 0.5;
    let one_plus_cos = 1.0 + cosine;
    let hp_b1 = (-one_plus_cos) / a0;
    let hp_b0 = (-hp_b1) * 0.5;
    let lp = if lp_b0.is_finite() && lp_b1.is_finite() && a1.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0: lp_b0,
            b1: lp_b1,
            b2: lp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let hp = if hp_b0.is_finite() && hp_b1.is_finite() && a1.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0: hp_b0,
            b1: hp_b1,
            b2: hp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    (lp, hp)
}

#[inline(always)]
fn design_lp_hp_ap_from_trig(
    cosine: f64,
    sine: f64,
    q: f64,
) -> (BiquadCoefficients, BiquadCoefficients, BiquadCoefficients) {
    let unity = BiquadCoefficients::IDENTITY;
    if !q.is_finite() || q <= 0.0 {
        return (unity, unity, unity);
    }
    let alpha = sine / (2.0 * q);
    let a0 = 1.0 + alpha;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return (unity, unity, unity);
    }
    let a1 = (-2.0 * cosine) / a0;
    let a2 = (1.0 - alpha) / a0;
    let one_minus_cos = 1.0 - cosine;
    let lp_b1 = one_minus_cos / a0;
    let lp_b0 = lp_b1 * 0.5;
    let one_plus_cos = 1.0 + cosine;
    let hp_b1 = (-one_plus_cos) / a0;
    let hp_b0 = (-hp_b1) * 0.5;
    let finite_den = a1.is_finite() && a2.is_finite();
    let lp = if finite_den && lp_b0.is_finite() && lp_b1.is_finite() {
        BiquadCoefficients {
            b0: lp_b0,
            b1: lp_b1,
            b2: lp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let hp = if finite_den && hp_b0.is_finite() && hp_b1.is_finite() {
        BiquadCoefficients {
            b0: hp_b0,
            b1: hp_b1,
            b2: hp_b0,
            a1,
            a2,
        }
    } else {
        unity
    };
    let ap = if finite_den {
        BiquadCoefficients {
            b0: a2,
            b1: a1,
            b2: 1.0,
            a1,
            a2,
        }
    } else {
        unity
    };
    (lp, hp, ap)
}

impl CrossoverPair {
    fn compute_low_side(
        fl: f64,
        rate: f64,
        slope_48: bool,
        q_48: [f64; 2],
    ) -> ([BiquadCoefficients; 4], [BiquadCoefficients; 4]) {
        let unity = BiquadCoefficients::IDENTITY;
        let Some((cosine, sine)) = validate_crossover_trig(fl, rate) else {
            return ([unity; 4], [unity; 4]);
        };
        if !slope_48 {
            let (lp_l, hp_l) =
                design_lp_hp_from_trig(cosine, sine, std::f64::consts::FRAC_1_SQRT_2);
            ([lp_l, lp_l, unity, unity], [hp_l, hp_l, unity, unity])
        } else {
            let (lp_l1, hp_l1) = design_lp_hp_from_trig(cosine, sine, q_48[0]);
            let (lp_l2, hp_l2) = design_lp_hp_from_trig(cosine, sine, q_48[1]);
            ([lp_l1, lp_l2, lp_l1, lp_l2], [hp_l1, hp_l2, hp_l1, hp_l2])
        }
    }

    fn compute_high_side(
        fh: f64,
        rate: f64,
        slope_48: bool,
        q_48: [f64; 2],
    ) -> (
        [BiquadCoefficients; 4],
        [BiquadCoefficients; 4],
        [BiquadCoefficients; 2],
    ) {
        let unity = BiquadCoefficients::IDENTITY;
        let Some((cosine, sine)) = validate_crossover_trig(fh, rate) else {
            return ([unity; 4], [unity; 4], [unity; 2]);
        };
        if !slope_48 {
            let (lp_h, hp_h, ap_h) =
                design_lp_hp_ap_from_trig(cosine, sine, std::f64::consts::FRAC_1_SQRT_2);
            (
                [lp_h, lp_h, unity, unity],
                [hp_h, hp_h, unity, unity],
                [ap_h, unity],
            )
        } else {
            let (lp_h1, hp_h1, ap_h1) = design_lp_hp_ap_from_trig(cosine, sine, q_48[0]);
            let (lp_h2, hp_h2, ap_h2) = design_lp_hp_ap_from_trig(cosine, sine, q_48[1]);
            (
                [lp_h1, lp_h2, lp_h1, lp_h2],
                [hp_h1, hp_h2, hp_h1, hp_h2],
                [ap_h1, ap_h2],
            )
        }
    }

    fn compute(
        freq_low: f64,
        freq_high: f64,
        slope_48: bool,
        sample_rate: u32,
        q_48: [f64; 2],
    ) -> Self {
        let rate = f64::from(sample_rate);
        let (fl, fh) = effective_frequencies(freq_low, freq_high, sample_rate);
        let (low_lp, low_hp) = Self::compute_low_side(fl, rate, slope_48, q_48);
        let (high_lp, high_hp, low_phase_ap) = Self::compute_high_side(fh, rate, slope_48, q_48);
        Self {
            low_lp,
            low_hp,
            high_lp,
            high_hp,
            low_phase_ap,
            eff_low_hz: fl,
            eff_high_hz: fh,
        }
    }

    #[inline]
    fn update_frequencies(
        &mut self,
        freq_low: f64,
        freq_high: f64,
        slope_48: bool,
        sample_rate: u32,
        q_48: [f64; 2],
    ) {
        let (fl, fh) = effective_frequencies(freq_low, freq_high, sample_rate);
        let rate = f64::from(sample_rate);
        if fl != self.eff_low_hz {
            let (low_lp, low_hp) = Self::compute_low_side(fl, rate, slope_48, q_48);
            self.low_lp = low_lp;
            self.low_hp = low_hp;
            self.eff_low_hz = fl;
        }
        if fh != self.eff_high_hz {
            let (high_lp, high_hp, low_phase_ap) =
                Self::compute_high_side(fh, rate, slope_48, q_48);
            self.high_lp = high_lp;
            self.high_hp = high_hp;
            self.low_phase_ap = low_phase_ap;
            self.eff_high_hz = fh;
        }
    }
}

impl EqThreeDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedEqThree, DeviceContractError> {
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
        let gain_smoothers = [
            make_smoother(band_linear_gain(settings.gain_low_db, settings.kill_low))?,
            make_smoother(band_linear_gain(settings.gain_mid_db, settings.kill_mid))?,
            make_smoother(band_linear_gain(settings.gain_high_db, settings.kill_high))?,
        ];
        let freq_low_smoother = make_smoother(f64::from(settings.freq_low_hz))?;
        let freq_high_smoother = make_smoother(f64::from(settings.freq_high_hz))?;
        let q_48 = [
            BiquadCoefficients::butterworth_section_q(2, 0).unwrap_or(0.541_196_100_146),
            BiquadCoefficients::butterworth_section_q(2, 1).unwrap_or(1.306_562_964_876),
        ];
        let crossover = CrossoverPair::compute(
            f64::from(settings.freq_low_hz),
            f64::from(settings.freq_high_hz),
            settings.slope != 0,
            sample_rate,
            q_48,
        );
        Ok(PreparedEqThree {
            settings,
            sample_rate,
            admitted,
            gain_smoothers,
            freq_low_smoother,
            freq_high_smoother,
            q_48,
            crossover,
            silence_frames: sample_rate / 2,
        })
    }
}

impl NativeDeviceDefinition for EqThreeDefinition {
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        parameter: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        let Ok(binding) = crate::parameter_binding::binding(&BINDINGS, parameter) else {
            return Ok(false);
        };
        binding.semantics.validate(binding.descriptor)?;
        Ok(automation_supported(parameter))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Option<PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            Self::prepare_owned(state, context.sample_rate, &[])?,
        )))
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
pub struct PreparedEqThree {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    gain_smoothers: [OnePoleSmoother; 3],
    freq_low_smoother: OnePoleSmoother,
    freq_high_smoother: OnePoleSmoother,
    q_48: [f64; 2],
    crossover: CrossoverPair,
    silence_frames: u32,
}

impl PreparedEqThree {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedEqThree {
    fn supports_latency_aligned_bypass(&self) -> bool {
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
        size_of::<EqThreeRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.silence_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedEqThree {
    type Runtime = EqThreeRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        EqThreeRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            gains: self.gain_smoothers,
            freq_low: self.freq_low_smoother,
            freq_high: self.freq_high_smoother,
            slope_48: self.settings.slope != 0,
            crossover: self.crossover,
            channels: [ChannelState::default(); 2],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ChannelState {
    low_lp: [[f64; 2]; 4],
    low_hp: [[f64; 2]; 4],
    high_lp: [[f64; 2]; 4],
    high_hp: [[f64; 2]; 4],
    low_ap: [[f64; 2]; 2],
}

const STEADY_CHUNK_FRAMES: usize = 64;

#[inline(always)]
fn frames_all_safe_nonzero(frames: &[StereoFrame]) -> bool {
    const LIMIT_BITS: u32 = 1.0e10_f32.to_bits();
    for &[l, r] in frames {
        let lb = l.to_bits() & 0x7fff_ffff;
        let rb = r.to_bits() & 0x7fff_ffff;
        if lb >= LIMIT_BITS || rb >= LIMIT_BITS || (lb | rb) == 0 {
            return false;
        }
    }
    true
}

#[inline(always)]
fn tdf2_paired_flush_stereo(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
) -> [f64; 2] {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    let flush_l = n0[0].abs() < QUIET_FLOOR && n1[0].abs() < QUIET_FLOOR;
    let flush_r = n0[1].abs() < QUIET_FLOOR && n1[1].abs() < QUIET_FLOOR;
    *z0 = [
        if flush_l { 0.0 } else { n0[0] },
        if flush_r { 0.0 } else { n0[1] },
    ];
    *z1 = [
        if flush_l { 0.0 } else { n1[0] },
        if flush_r { 0.0 } else { n1[1] },
    ];
    y
}

#[inline(always)]
fn tdf2_unflushed_stereo(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
    min_pair: &mut [f64; 2],
) -> [f64; 2] {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    *z0 = n0;
    *z1 = n1;
    let pm = [n0[0].abs().max(n1[0].abs()), n0[1].abs().max(n1[1].abs())];
    *min_pair = [min_pair[0].min(pm[0]), min_pair[1].min(pm[1])];
    y
}

#[inline(always)]
fn tdf2_unflushed_stereo_init(
    c: BiquadCoefficients,
    x: [f64; 2],
    z0: &mut [f64; 2],
    z1: &mut [f64; 2],
) -> ([f64; 2], [f64; 2]) {
    let y = [c.b0 * x[0] + z0[0], c.b0 * x[1] + z0[1]];
    let n0 = [
        c.b1 * x[0] - c.a1 * y[0] + z1[0],
        c.b1 * x[1] - c.a1 * y[1] + z1[1],
    ];
    let n1 = [c.b2 * x[0] - c.a2 * y[0], c.b2 * x[1] - c.a2 * y[1]];
    *z0 = n0;
    *z1 = n1;
    let pm = [n0[0].abs().max(n1[0].abs()), n0[1].abs().max(n1[1].abs())];
    (y, pm)
}

#[inline(never)]
fn run_stereo_cascade_1_spec(
    buf: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    hl: &mut [f64; 2],
    hr: &mut [f64; 2],
) -> bool {
    let Some((first, rest)) = buf.split_first_mut() else {
        return true;
    };
    let mut z0 = [hl[0], hr[0]];
    let mut z1 = [hl[1], hr[1]];
    let (y0, mut m0) = tdf2_unflushed_stereo_init(c0, *first, &mut z0, &mut z1);
    *first = y0;
    for sample in rest.iter_mut() {
        *sample = tdf2_unflushed_stereo(c0, *sample, &mut z0, &mut z1, &mut m0);
    }
    *hl = [z0[0], z1[0]];
    *hr = [z0[1], z1[1]];
    m0[0] >= QUIET_FLOOR
        && m0[1] >= QUIET_FLOOR
        && z0[0].is_finite()
        && z0[1].is_finite()
        && z1[0].is_finite()
        && z1[1].is_finite()
}

#[inline(never)]
fn run_stereo_cascade_2_spec(
    buf: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    c1: BiquadCoefficients,
    hl: &mut [[f64; 2]; 2],
    hr: &mut [[f64; 2]; 2],
) -> bool {
    let n = buf.len();
    if n == 0 {
        return true;
    }
    let mut s0_z0 = [hl[0][0], hr[0][0]];
    let mut s0_z1 = [hl[0][1], hr[0][1]];
    let mut s1_z0 = [hl[1][0], hr[1][0]];
    let mut s1_z1 = [hl[1][1], hr[1][1]];
    let (mut prev_y0, mut m0) = tdf2_unflushed_stereo_init(c0, buf[0], &mut s0_z0, &mut s0_z1);
    let mut m1 = if n == 1 {
        let (y1, m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        buf[0] = y1;
        m1
    } else {
        let cur_y0 = tdf2_unflushed_stereo(c0, buf[1], &mut s0_z0, &mut s0_z1, &mut m0);
        let (y1, mut m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        buf[0] = y1;
        prev_y0 = cur_y0;
        for i in 2..n {
            let cur_y0 = tdf2_unflushed_stereo(c0, buf[i], &mut s0_z0, &mut s0_z1, &mut m0);
            buf[i - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
            prev_y0 = cur_y0;
        }
        buf[n - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
        m1
    };
    let _ = &mut m1;
    hl[0] = [s0_z0[0], s0_z1[0]];
    hr[0] = [s0_z0[1], s0_z1[1]];
    hl[1] = [s1_z0[0], s1_z1[0]];
    hr[1] = [s1_z0[1], s1_z1[1]];
    m0[0].min(m1[0]) >= QUIET_FLOOR
        && m0[1].min(m1[1]) >= QUIET_FLOOR
        && s0_z0[0].is_finite()
        && s0_z0[1].is_finite()
        && s0_z1[0].is_finite()
        && s0_z1[1].is_finite()
        && s1_z0[0].is_finite()
        && s1_z0[1].is_finite()
        && s1_z1[0].is_finite()
        && s1_z1[1].is_finite()
}

#[inline(never)]
fn run_stereo_cascade_2_out_spec(
    src: &[[f64; 2]],
    dst: &mut [[f64; 2]],
    c0: BiquadCoefficients,
    c1: BiquadCoefficients,
    hl: &mut [[f64; 2]; 2],
    hr: &mut [[f64; 2]; 2],
) -> bool {
    let n = src.len().min(dst.len());
    if n == 0 {
        return true;
    }
    let mut s0_z0 = [hl[0][0], hr[0][0]];
    let mut s0_z1 = [hl[0][1], hr[0][1]];
    let mut s1_z0 = [hl[1][0], hr[1][0]];
    let mut s1_z1 = [hl[1][1], hr[1][1]];
    let (mut prev_y0, mut m0) = tdf2_unflushed_stereo_init(c0, src[0], &mut s0_z0, &mut s0_z1);
    let m1 = if n == 1 {
        let (y1, m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        dst[0] = y1;
        m1
    } else {
        let cur_y0 = tdf2_unflushed_stereo(c0, src[1], &mut s0_z0, &mut s0_z1, &mut m0);
        let (y1, mut m1) = tdf2_unflushed_stereo_init(c1, prev_y0, &mut s1_z0, &mut s1_z1);
        dst[0] = y1;
        prev_y0 = cur_y0;
        for i in 2..n {
            let cur_y0 = tdf2_unflushed_stereo(c0, src[i], &mut s0_z0, &mut s0_z1, &mut m0);
            dst[i - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
            prev_y0 = cur_y0;
        }
        dst[n - 1] = tdf2_unflushed_stereo(c1, prev_y0, &mut s1_z0, &mut s1_z1, &mut m1);
        m1
    };
    hl[0] = [s0_z0[0], s0_z1[0]];
    hr[0] = [s0_z0[1], s0_z1[1]];
    hl[1] = [s1_z0[0], s1_z1[0]];
    hr[1] = [s1_z0[1], s1_z1[1]];
    m0[0].min(m1[0]) >= QUIET_FLOOR
        && m0[1].min(m1[1]) >= QUIET_FLOOR
        && s0_z0[0].is_finite()
        && s0_z0[1].is_finite()
        && s0_z1[0].is_finite()
        && s0_z1[1].is_finite()
        && s1_z0[0].is_finite()
        && s1_z0[1].is_finite()
        && s1_z1[0].is_finite()
        && s1_z1[1].is_finite()
}

#[inline(always)]
fn run_stereo_cascade_4_spec(
    buf: &mut [[f64; 2]],
    c: &[BiquadCoefficients; 4],
    hl: &mut [[f64; 2]; 4],
    hr: &mut [[f64; 2]; 4],
) -> bool {
    let mut l0 = [hl[0], hl[1]];
    let mut r0 = [hr[0], hr[1]];
    let ok0 = run_stereo_cascade_2_spec(buf, c[0], c[1], &mut l0, &mut r0);
    hl[0] = l0[0];
    hl[1] = l0[1];
    hr[0] = r0[0];
    hr[1] = r0[1];

    let mut l1 = [hl[2], hl[3]];
    let mut r1 = [hr[2], hr[3]];
    let ok1 = run_stereo_cascade_2_spec(buf, c[2], c[3], &mut l1, &mut r1);
    hl[2] = l1[0];
    hl[3] = l1[1];
    hr[2] = r1[0];
    hr[3] = r1[1];
    ok0 & ok1
}

#[inline(always)]
fn run_stereo_cascade_4_out_spec(
    src: &[[f64; 2]],
    dst: &mut [[f64; 2]],
    c: &[BiquadCoefficients; 4],
    hl: &mut [[f64; 2]; 4],
    hr: &mut [[f64; 2]; 4],
) -> bool {
    let mut l0 = [hl[0], hl[1]];
    let mut r0 = [hr[0], hr[1]];
    let ok0 = run_stereo_cascade_2_out_spec(src, dst, c[0], c[1], &mut l0, &mut r0);
    hl[0] = l0[0];
    hl[1] = l0[1];
    hr[0] = r0[0];
    hr[1] = r0[1];

    let mut l1 = [hl[2], hl[3]];
    let mut r1 = [hr[2], hr[3]];
    let ok1 = run_stereo_cascade_2_spec(dst, c[2], c[3], &mut l1, &mut r1);
    hl[2] = l1[0];
    hl[3] = l1[1];
    hr[2] = r1[0];
    hr[3] = r1[1];
    ok0 & ok1
}

#[inline(always)]
fn run_chunk_crossover_spec<const SLOPE_48: bool>(
    chunk: &[StereoFrame],
    low_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    upper_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    mid_buf: &mut [[f64; 2]; STEADY_CHUNK_FRAMES],
    channels: &mut [ChannelState; 2],
    c: &CrossoverPair,
) -> bool {
    let n = chunk.len();
    let low = &mut low_buf[..n];
    let upper = &mut upper_buf[..n];
    let mid = &mut mid_buf[..n];
    for i in 0..n {
        let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
        low[i] = s;
        upper[i] = s;
    }
    let mut ch = *channels;
    let [ch_l, ch_r] = &mut ch;
    let ok = if SLOPE_48 {
        run_stereo_cascade_4_spec(low, &c.low_lp, &mut ch_l.low_lp, &mut ch_r.low_lp)
            & run_stereo_cascade_2_spec(
                low,
                c.low_phase_ap[0],
                c.low_phase_ap[1],
                &mut ch_l.low_ap,
                &mut ch_r.low_ap,
            )
            & run_stereo_cascade_4_spec(upper, &c.low_hp, &mut ch_l.low_hp, &mut ch_r.low_hp)
            & run_stereo_cascade_4_out_spec(
                upper,
                mid,
                &c.high_lp,
                &mut ch_l.high_lp,
                &mut ch_r.high_lp,
            )
            & run_stereo_cascade_4_spec(upper, &c.high_hp, &mut ch_l.high_hp, &mut ch_r.high_hp)
    } else {
        let mut l_lp = [ch_l.low_lp[0], ch_l.low_lp[1]];
        let mut r_lp = [ch_r.low_lp[0], ch_r.low_lp[1]];
        let ok0 = run_stereo_cascade_2_spec(low, c.low_lp[0], c.low_lp[1], &mut l_lp, &mut r_lp);
        ch_l.low_lp[0] = l_lp[0];
        ch_l.low_lp[1] = l_lp[1];
        ch_r.low_lp[0] = r_lp[0];
        ch_r.low_lp[1] = r_lp[1];

        let ok1 = run_stereo_cascade_1_spec(
            low,
            c.low_phase_ap[0],
            &mut ch_l.low_ap[0],
            &mut ch_r.low_ap[0],
        );

        let mut l_hp = [ch_l.low_hp[0], ch_l.low_hp[1]];
        let mut r_hp = [ch_r.low_hp[0], ch_r.low_hp[1]];
        let ok2 = run_stereo_cascade_2_spec(upper, c.low_hp[0], c.low_hp[1], &mut l_hp, &mut r_hp);
        ch_l.low_hp[0] = l_hp[0];
        ch_l.low_hp[1] = l_hp[1];
        ch_r.low_hp[0] = r_hp[0];
        ch_r.low_hp[1] = r_hp[1];

        let mut l_hlp = [ch_l.high_lp[0], ch_l.high_lp[1]];
        let mut r_hlp = [ch_r.high_lp[0], ch_r.high_lp[1]];
        let ok3 = run_stereo_cascade_2_out_spec(
            upper,
            mid,
            c.high_lp[0],
            c.high_lp[1],
            &mut l_hlp,
            &mut r_hlp,
        );
        ch_l.high_lp[0] = l_hlp[0];
        ch_l.high_lp[1] = l_hlp[1];
        ch_r.high_lp[0] = r_hlp[0];
        ch_r.high_lp[1] = r_hlp[1];

        let mut l_hhp = [ch_l.high_hp[0], ch_l.high_hp[1]];
        let mut r_hhp = [ch_r.high_hp[0], ch_r.high_hp[1]];
        let ok4 =
            run_stereo_cascade_2_spec(upper, c.high_hp[0], c.high_hp[1], &mut l_hhp, &mut r_hhp);
        ch_l.high_hp[0] = l_hhp[0];
        ch_l.high_hp[1] = l_hhp[1];
        ch_r.high_hp[0] = r_hhp[0];
        ch_r.high_hp[1] = r_hhp[1];

        ok0 & ok1 & ok2 & ok3 & ok4
    };
    if ok {
        *channels = ch;
        true
    } else {
        false
    }
}

#[inline(always)]
fn process_stereo_frame_channels<const SLOPE_48: bool>(
    channels: &mut [ChannelState; 2],
    input: [f64; 2],
    c: &CrossoverPair,
    gains: [f64; 3],
) -> [f64; 2] {
    let stages = if SLOPE_48 { 4 } else { 2 };
    let ap_stages = if SLOPE_48 { 2 } else { 1 };
    let [ch_l, ch_r] = channels;
    let mut low_raw = input;
    let mut upper = input;
    for i in 0..stages {
        let mut z0 = [ch_l.low_lp[i][0], ch_r.low_lp[i][0]];
        let mut z1 = [ch_l.low_lp[i][1], ch_r.low_lp[i][1]];
        low_raw = tdf2_paired_flush_stereo(c.low_lp[i], low_raw, &mut z0, &mut z1);
        ch_l.low_lp[i] = [z0[0], z1[0]];
        ch_r.low_lp[i] = [z0[1], z1[1]];

        let mut hz0 = [ch_l.low_hp[i][0], ch_r.low_hp[i][0]];
        let mut hz1 = [ch_l.low_hp[i][1], ch_r.low_hp[i][1]];
        upper = tdf2_paired_flush_stereo(c.low_hp[i], upper, &mut hz0, &mut hz1);
        ch_l.low_hp[i] = [hz0[0], hz1[0]];
        ch_r.low_hp[i] = [hz0[1], hz1[1]];
    }
    let mut mid = upper;
    let mut high = upper;
    for i in 0..stages {
        let mut z0 = [ch_l.high_lp[i][0], ch_r.high_lp[i][0]];
        let mut z1 = [ch_l.high_lp[i][1], ch_r.high_lp[i][1]];
        mid = tdf2_paired_flush_stereo(c.high_lp[i], mid, &mut z0, &mut z1);
        ch_l.high_lp[i] = [z0[0], z1[0]];
        ch_r.high_lp[i] = [z0[1], z1[1]];

        let mut hz0 = [ch_l.high_hp[i][0], ch_r.high_hp[i][0]];
        let mut hz1 = [ch_l.high_hp[i][1], ch_r.high_hp[i][1]];
        high = tdf2_paired_flush_stereo(c.high_hp[i], high, &mut hz0, &mut hz1);
        ch_l.high_hp[i] = [hz0[0], hz1[0]];
        ch_r.high_hp[i] = [hz0[1], hz1[1]];
    }
    let mut low = low_raw;
    for i in 0..ap_stages {
        let mut z0 = [ch_l.low_ap[i][0], ch_r.low_ap[i][0]];
        let mut z1 = [ch_l.low_ap[i][1], ch_r.low_ap[i][1]];
        low = tdf2_paired_flush_stereo(c.low_phase_ap[i], low, &mut z0, &mut z1);
        ch_l.low_ap[i] = [z0[0], z1[0]];
        ch_r.low_ap[i] = [z0[1], z1[1]];
    }
    [
        flush_quiet(low[0] * gains[0] + mid[0] * gains[1] + high[0] * gains[2]),
        flush_quiet(low[1] * gains[0] + mid[1] * gains[1] + high[1] * gains[2]),
    ]
}

#[inline(always)]
fn process_frame_split<const SLOPE_48: bool, const BYPASSED: bool>(
    channels: &mut [ChannelState; 2],
    silent_frames: &mut u32,
    history_clear: &mut bool,
    silence_limit: u32,
    crossover: &CrossoverPair,
    gains: [f64; 3],
    frame: &mut StereoFrame,
) {
    let mut sample = *frame;
    if !sample[0].is_finite() || !sample[1].is_finite() {
        sample = [0.0; 2];
    }
    if sample == [0.0; 2] {
        *silent_frames = silent_frames.saturating_add(1).min(silence_limit);
        if *silent_frames == silence_limit {
            if !*history_clear {
                *channels = [ChannelState::default(); 2];
                *history_clear = true;
            }
            if !BYPASSED {
                *frame = sample;
            }
            return;
        }
    } else {
        *silent_frames = 0;
    }
    *history_clear = false;
    let out = process_stereo_frame_channels::<SLOPE_48>(
        channels,
        [f64::from(sample[0]), f64::from(sample[1])],
        crossover,
        gains,
    );
    if !BYPASSED {
        *frame = [out[0] as f32, out[1] as f32];
    }
}

impl ChannelState {
    fn is_clear(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct EqThreeRuntime {
    base: PreparedEqThree,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    gains: [OnePoleSmoother; 3],
    freq_low: OnePoleSmoother,
    freq_high: OnePoleSmoother,
    slope_48: bool,
    crossover: CrossoverPair,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl EqThreeRuntime {
    fn apply_targets(&mut self, settings: Settings) {
        self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low));
        self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid));
        self.gains[2].set_target(band_linear_gain(settings.gain_high_db, settings.kill_high));
        self.freq_low.set_target(f64::from(settings.freq_low_hz));
        self.freq_high.set_target(f64::from(settings.freq_high_hz));
        let next_slope = settings.slope != 0;
        if next_slope != self.slope_48 {
            self.slope_48 = next_slope;
            self.crossover = CrossoverPair::compute(
                self.freq_low.value(),
                self.freq_high.value(),
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 | 3 => {
                self.gains[0].set_target(band_linear_gain(settings.gain_low_db, settings.kill_low))
            }
            1 | 4 => {
                self.gains[1].set_target(band_linear_gain(settings.gain_mid_db, settings.kill_mid))
            }
            2 | 5 => self.gains[2]
                .set_target(band_linear_gain(settings.gain_high_db, settings.kill_high)),
            6 => self.freq_low.set_target(f64::from(settings.freq_low_hz)),
            7 => self.freq_high.set_target(f64::from(settings.freq_high_hz)),
            _ => {
                let next_slope = settings.slope != 0;
                if next_slope != self.slope_48 {
                    self.slope_48 = next_slope;
                    self.crossover = CrossoverPair::compute(
                        self.freq_low.value(),
                        self.freq_high.value(),
                        self.slope_48,
                        self.base.sample_rate,
                        self.base.q_48,
                    );
                }
            }
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.gains[0].is_settled()
            && self.gains[1].is_settled()
            && self.gains[2].is_settled()
            && self.freq_low.is_settled()
            && self.freq_high.is_settled()
    }

    #[inline]
    fn advance_parameters(&mut self) -> [f64; 3] {
        let gains = [
            self.gains[0].advance(),
            self.gains[1].advance(),
            self.gains[2].advance(),
        ];
        if !self.freq_low.is_settled() || !self.freq_high.is_settled() {
            let fl = self.freq_low.advance();
            let fh = self.freq_high.advance();
            self.crossover.update_frequencies(
                fl,
                fh,
                self.slope_48,
                self.base.sample_rate,
                self.base.q_48,
            );
        }
        gains
    }

    #[inline]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool) {
        let gains = self.advance_parameters();
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => process_frame_split::<false, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, false) => process_frame_split::<true, false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (false, true) => process_frame_split::<false, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
            (true, true) => process_frame_split::<true, true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.crossover,
                gains,
                frame,
            ),
        }
    }

    fn process_steady_finite_nonzero<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        gains: [f64; 3],
    ) {
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let g0 = gains[0];
        let g1 = gains[1];
        let g2 = gains[2];
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            if run_chunk_crossover_spec::<SLOPE_48>(
                chunk,
                &mut low_buf,
                &mut upper_buf,
                &mut mid_buf,
                &mut self.channels,
                &self.crossover,
            ) {
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                for frame in chunk.iter_mut() {
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
        }
    }

    #[inline(never)]
    fn process_automated_gains_fast<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
    ) -> Result<(), DeviceContractError> {
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut chunk_gains = [[0.0_f64; 3]; STEADY_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in chunk_gains[..n].iter_mut().enumerate() {
                let offset = base_offset + i;
                if offset > 0
                    && let Some(slot_idx) = self.controls.update_initialized_single_varying(
                        &BINDINGS,
                        resolved,
                        varying_slot,
                        lane_values[offset],
                    )?
                {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                *slot = [
                    self.gains[0].advance(),
                    self.gains[1].advance(),
                    self.gains[2].advance(),
                ];
            }
            base_offset += n;
            if run_chunk_crossover_spec::<SLOPE_48>(
                chunk,
                &mut low_buf,
                &mut upper_buf,
                &mut mid_buf,
                &mut self.channels,
                &self.crossover,
            ) {
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let [g0, g1, g2] = chunk_gains[i];
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                for (frame, &g) in chunk.iter_mut().zip(chunk_gains[..n].iter()) {
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        g,
                        frame,
                    );
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_automated_freq_low_fast<const SLOPE_48: bool, const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        fh_raw: f64,
        gains: [f64; 3],
    ) -> Result<(), DeviceContractError> {
        let rate = f64::from(self.base.sample_rate);
        let q_48 = self.base.q_48;
        let silence_limit = self.base.silence_frames;
        let mut low_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut upper_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut mid_buf = [[0.0_f64; 2]; STEADY_CHUNK_FRAMES];
        let mut chunk_fl = [0.0_f64; STEADY_CHUNK_FRAMES];
        let g0 = gains[0];
        let g1 = gains[1];
        let g2 = gains[2];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(STEADY_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in chunk_fl[..n].iter_mut().enumerate() {
                let offset = base_offset + i;
                if offset > 0
                    && self
                        .controls
                        .update_initialized_single_varying(
                            &BINDINGS,
                            resolved,
                            varying_slot,
                            lane_values[offset],
                        )?
                        .is_some()
                {
                    let hz = self.controls.effective_ref().freq_low_hz;
                    self.freq_low.set_target(f64::from(hz));
                }
                let fl = self.freq_low.advance();
                *slot = effective_frequencies(fl, fh_raw, self.base.sample_rate).0;
            }
            base_offset += n;
            let start_fl = self.crossover.eff_low_hz;
            let start_lp = self.crossover.low_lp;
            let start_hp = self.crossover.low_hp;
            let mut prev_fl = start_fl;
            let mut cur_lp = start_lp;
            let mut cur_hp = start_hp;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let c = &self.crossover;
            let ok = if SLOPE_48 {
                let mut lp0_z0 = [ch_l.low_lp[0][0], ch_r.low_lp[0][0]];
                let mut lp0_z1 = [ch_l.low_lp[0][1], ch_r.low_lp[0][1]];
                let mut lp1_z0 = [ch_l.low_lp[1][0], ch_r.low_lp[1][0]];
                let mut lp1_z1 = [ch_l.low_lp[1][1], ch_r.low_lp[1][1]];
                let mut lp2_z0 = [ch_l.low_lp[2][0], ch_r.low_lp[2][0]];
                let mut lp2_z1 = [ch_l.low_lp[2][1], ch_r.low_lp[2][1]];
                let mut lp3_z0 = [ch_l.low_lp[3][0], ch_r.low_lp[3][0]];
                let mut lp3_z1 = [ch_l.low_lp[3][1], ch_r.low_lp[3][1]];
                let mut hp0_z0 = [ch_l.low_hp[0][0], ch_r.low_hp[0][0]];
                let mut hp0_z1 = [ch_l.low_hp[0][1], ch_r.low_hp[0][1]];
                let mut hp1_z0 = [ch_l.low_hp[1][0], ch_r.low_hp[1][0]];
                let mut hp1_z1 = [ch_l.low_hp[1][1], ch_r.low_hp[1][1]];
                let mut hp2_z0 = [ch_l.low_hp[2][0], ch_r.low_hp[2][0]];
                let mut hp2_z1 = [ch_l.low_hp[2][1], ch_r.low_hp[2][1]];
                let mut hp3_z0 = [ch_l.low_hp[3][0], ch_r.low_hp[3][0]];
                let mut hp3_z1 = [ch_l.low_hp[3][1], ch_r.low_hp[3][1]];
                let mut ml0 = [f64::INFINITY; 2];
                let mut ml1 = [f64::INFINITY; 2];
                let mut ml2 = [f64::INFINITY; 2];
                let mut ml3 = [f64::INFINITY; 2];
                let mut mh0 = [f64::INFINITY; 2];
                let mut mh1 = [f64::INFINITY; 2];
                let mut mh2 = [f64::INFINITY; 2];
                let mut mh3 = [f64::INFINITY; 2];
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != prev_fl {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, true, q_48);
                        cur_lp = lp;
                        cur_hp = hp;
                        prev_fl = fl;
                    }
                    let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                    let ly0 =
                        tdf2_unflushed_stereo(cur_lp[0], s, &mut lp0_z0, &mut lp0_z1, &mut ml0);
                    let ly1 =
                        tdf2_unflushed_stereo(cur_lp[1], ly0, &mut lp1_z0, &mut lp1_z1, &mut ml1);
                    let ly2 =
                        tdf2_unflushed_stereo(cur_lp[2], ly1, &mut lp2_z0, &mut lp2_z1, &mut ml2);
                    low_buf[i] =
                        tdf2_unflushed_stereo(cur_lp[3], ly2, &mut lp3_z0, &mut lp3_z1, &mut ml3);

                    let hy0 =
                        tdf2_unflushed_stereo(cur_hp[0], s, &mut hp0_z0, &mut hp0_z1, &mut mh0);
                    let hy1 =
                        tdf2_unflushed_stereo(cur_hp[1], hy0, &mut hp1_z0, &mut hp1_z1, &mut mh1);
                    let hy2 =
                        tdf2_unflushed_stereo(cur_hp[2], hy1, &mut hp2_z0, &mut hp2_z1, &mut mh2);
                    upper_buf[i] =
                        tdf2_unflushed_stereo(cur_hp[3], hy2, &mut hp3_z0, &mut hp3_z1, &mut mh3);
                }
                ch_l.low_lp = [
                    [lp0_z0[0], lp0_z1[0]],
                    [lp1_z0[0], lp1_z1[0]],
                    [lp2_z0[0], lp2_z1[0]],
                    [lp3_z0[0], lp3_z1[0]],
                ];
                ch_r.low_lp = [
                    [lp0_z0[1], lp0_z1[1]],
                    [lp1_z0[1], lp1_z1[1]],
                    [lp2_z0[1], lp2_z1[1]],
                    [lp3_z0[1], lp3_z1[1]],
                ];
                ch_l.low_hp = [
                    [hp0_z0[0], hp0_z1[0]],
                    [hp1_z0[0], hp1_z1[0]],
                    [hp2_z0[0], hp2_z1[0]],
                    [hp3_z0[0], hp3_z1[0]],
                ];
                ch_r.low_hp = [
                    [hp0_z0[1], hp0_z1[1]],
                    [hp1_z0[1], hp1_z1[1]],
                    [hp2_z0[1], hp2_z1[1]],
                    [hp3_z0[1], hp3_z1[1]],
                ];
                let min_l = ml0[0]
                    .min(ml1[0])
                    .min(ml2[0])
                    .min(ml3[0])
                    .min(mh0[0])
                    .min(mh1[0])
                    .min(mh2[0])
                    .min(mh3[0]);
                let min_r = ml0[1]
                    .min(ml1[1])
                    .min(ml2[1])
                    .min(ml3[1])
                    .min(mh0[1])
                    .min(mh1[1])
                    .min(mh2[1])
                    .min(mh3[1]);
                let low_ok = min_l >= QUIET_FLOOR
                    && min_r >= QUIET_FLOOR
                    && ch_l.low_lp.iter().flatten().all(|v| v.is_finite())
                    && ch_r.low_lp.iter().flatten().all(|v| v.is_finite())
                    && ch_l.low_hp.iter().flatten().all(|v| v.is_finite())
                    && ch_r.low_hp.iter().flatten().all(|v| v.is_finite());
                low_ok
                    & run_stereo_cascade_2_spec(
                        &mut low_buf[..n],
                        c.low_phase_ap[0],
                        c.low_phase_ap[1],
                        &mut ch_l.low_ap,
                        &mut ch_r.low_ap,
                    )
                    & run_stereo_cascade_4_out_spec(
                        &upper_buf[..n],
                        &mut mid_buf[..n],
                        &c.high_lp,
                        &mut ch_l.high_lp,
                        &mut ch_r.high_lp,
                    )
                    & run_stereo_cascade_4_spec(
                        &mut upper_buf[..n],
                        &c.high_hp,
                        &mut ch_l.high_hp,
                        &mut ch_r.high_hp,
                    )
            } else {
                let mut lp0_z0 = [ch_l.low_lp[0][0], ch_r.low_lp[0][0]];
                let mut lp0_z1 = [ch_l.low_lp[0][1], ch_r.low_lp[0][1]];
                let mut lp1_z0 = [ch_l.low_lp[1][0], ch_r.low_lp[1][0]];
                let mut lp1_z1 = [ch_l.low_lp[1][1], ch_r.low_lp[1][1]];
                let mut hp0_z0 = [ch_l.low_hp[0][0], ch_r.low_hp[0][0]];
                let mut hp0_z1 = [ch_l.low_hp[0][1], ch_r.low_hp[0][1]];
                let mut hp1_z0 = [ch_l.low_hp[1][0], ch_r.low_hp[1][0]];
                let mut hp1_z1 = [ch_l.low_hp[1][1], ch_r.low_hp[1][1]];
                let mut ml0 = [f64::INFINITY; 2];
                let mut ml1 = [f64::INFINITY; 2];
                let mut mh0 = [f64::INFINITY; 2];
                let mut mh1 = [f64::INFINITY; 2];
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != prev_fl {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, false, q_48);
                        cur_lp = lp;
                        cur_hp = hp;
                        prev_fl = fl;
                    }
                    let s = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                    let ly0 =
                        tdf2_unflushed_stereo(cur_lp[0], s, &mut lp0_z0, &mut lp0_z1, &mut ml0);
                    low_buf[i] =
                        tdf2_unflushed_stereo(cur_lp[1], ly0, &mut lp1_z0, &mut lp1_z1, &mut ml1);
                    let hy0 =
                        tdf2_unflushed_stereo(cur_hp[0], s, &mut hp0_z0, &mut hp0_z1, &mut mh0);
                    upper_buf[i] =
                        tdf2_unflushed_stereo(cur_hp[1], hy0, &mut hp1_z0, &mut hp1_z1, &mut mh1);
                }
                ch_l.low_lp[0] = [lp0_z0[0], lp0_z1[0]];
                ch_r.low_lp[0] = [lp0_z0[1], lp0_z1[1]];
                ch_l.low_lp[1] = [lp1_z0[0], lp1_z1[0]];
                ch_r.low_lp[1] = [lp1_z0[1], lp1_z1[1]];
                ch_l.low_hp[0] = [hp0_z0[0], hp0_z1[0]];
                ch_r.low_hp[0] = [hp0_z0[1], hp0_z1[1]];
                ch_l.low_hp[1] = [hp1_z0[0], hp1_z1[0]];
                ch_r.low_hp[1] = [hp1_z0[1], hp1_z1[1]];

                let min_l = ml0[0].min(ml1[0]).min(mh0[0]).min(mh1[0]);
                let min_r = ml0[1].min(ml1[1]).min(mh0[1]).min(mh1[1]);
                let low_ok = min_l >= QUIET_FLOOR
                    && min_r >= QUIET_FLOOR
                    && lp0_z0[0].is_finite()
                    && lp0_z0[1].is_finite()
                    && lp0_z1[0].is_finite()
                    && lp0_z1[1].is_finite()
                    && lp1_z0[0].is_finite()
                    && lp1_z0[1].is_finite()
                    && lp1_z1[0].is_finite()
                    && lp1_z1[1].is_finite()
                    && hp0_z0[0].is_finite()
                    && hp0_z0[1].is_finite()
                    && hp0_z1[0].is_finite()
                    && hp0_z1[1].is_finite()
                    && hp1_z0[0].is_finite()
                    && hp1_z0[1].is_finite()
                    && hp1_z1[0].is_finite()
                    && hp1_z1[1].is_finite();

                let ok1 = run_stereo_cascade_1_spec(
                    &mut low_buf[..n],
                    c.low_phase_ap[0],
                    &mut ch_l.low_ap[0],
                    &mut ch_r.low_ap[0],
                );
                let mut l_hlp = [ch_l.high_lp[0], ch_l.high_lp[1]];
                let mut r_hlp = [ch_r.high_lp[0], ch_r.high_lp[1]];
                let ok2 = run_stereo_cascade_2_out_spec(
                    &upper_buf[..n],
                    &mut mid_buf[..n],
                    c.high_lp[0],
                    c.high_lp[1],
                    &mut l_hlp,
                    &mut r_hlp,
                );
                ch_l.high_lp[0] = l_hlp[0];
                ch_l.high_lp[1] = l_hlp[1];
                ch_r.high_lp[0] = r_hlp[0];
                ch_r.high_lp[1] = r_hlp[1];

                let mut l_hhp = [ch_l.high_hp[0], ch_l.high_hp[1]];
                let mut r_hhp = [ch_r.high_hp[0], ch_r.high_hp[1]];
                let ok3 = run_stereo_cascade_2_spec(
                    &mut upper_buf[..n],
                    c.high_hp[0],
                    c.high_hp[1],
                    &mut l_hhp,
                    &mut r_hhp,
                );
                ch_l.high_hp[0] = l_hhp[0];
                ch_l.high_hp[1] = l_hhp[1];
                ch_r.high_hp[0] = r_hhp[0];
                ch_r.high_hp[1] = r_hhp[1];

                low_ok & ok1 & ok2 & ok3
            };
            if ok {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for i in 0..n {
                        let l = flush_quiet(
                            low_buf[i][0] * g0 + mid_buf[i][0] * g1 + upper_buf[i][0] * g2,
                        );
                        let r = flush_quiet(
                            low_buf[i][1] * g0 + mid_buf[i][1] * g1 + upper_buf[i][1] * g2,
                        );
                        chunk[i] = [l as f32, r as f32];
                    }
                }
            } else {
                let mut cx = self.crossover;
                cx.eff_low_hz = start_fl;
                cx.low_lp = start_lp;
                cx.low_hp = start_hp;
                for i in 0..n {
                    let fl = chunk_fl[i];
                    if fl != cx.eff_low_hz {
                        let (lp, hp) = CrossoverPair::compute_low_side(fl, rate, SLOPE_48, q_48);
                        cx.low_lp = lp;
                        cx.low_hp = hp;
                        cx.eff_low_hz = fl;
                    }
                    process_frame_split::<SLOPE_48, BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &cx,
                        gains,
                        &mut chunk[i],
                    );
                }
            }
            self.crossover.low_lp = cur_lp;
            self.crossover.low_hp = cur_hp;
            self.crossover.eff_low_hz = prev_fl;
        }
        Ok(())
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let gains = [
            self.gains[0].value(),
            self.gains[1].value(),
            self.gains[2].value(),
        ];
        if frames_all_safe_nonzero(frames) {
            match (self.slope_48, bypassed) {
                (false, false) => self.process_steady_finite_nonzero::<false, false>(frames, gains),
                (true, false) => self.process_steady_finite_nonzero::<true, false>(frames, gains),
                (false, true) => self.process_steady_finite_nonzero::<false, true>(frames, gains),
                (true, true) => self.process_steady_finite_nonzero::<true, true>(frames, gains),
            }
            return;
        }
        let silence_limit = self.base.silence_frames;
        match (self.slope_48, bypassed) {
            (false, false) => {
                for frame in frames {
                    process_frame_split::<false, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, false) => {
                for frame in frames {
                    process_frame_split::<true, false>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (false, true) => {
                for frame in frames {
                    process_frame_split::<false, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
            (true, true) => {
                for frame in frames {
                    process_frame_split::<true, true>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.crossover,
                        gains,
                        frame,
                    );
                }
            }
        }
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
        if let Some((varying_slot, varying_id)) = resolved.single_varying_lane()
            && frames.len() <= 256
        {
            let mut lane_values = [None; 256];
            values.fill_values(varying_id, &mut lane_values[..frames.len()])?;
            let first = lane_values[0];
            if lane_values[1..frames.len()].iter().all(|&v| v == first) {
                if let Some(next) = self.controls.sample_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    first,
                )? {
                    self.apply_targets(next.effective());
                    self.controls.install(next);
                }
                self.process_frames(frames, bypassed);
                return Ok(());
            }
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            if matches!(
                varying_id,
                parameter::GAIN_LOW
                    | parameter::GAIN_MID
                    | parameter::GAIN_HIGH
                    | parameter::KILL_LOW
                    | parameter::KILL_MID
                    | parameter::KILL_HIGH
            ) && self.freq_low.is_settled()
                && self.freq_high.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                let lane = &lane_values[..frames.len()];
                return match (self.slope_48, bypassed) {
                    (false, false) => self.process_automated_gains_fast::<false, false>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (true, false) => self.process_automated_gains_fast::<true, false>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (false, true) => self.process_automated_gains_fast::<false, true>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                    (true, true) => self.process_automated_gains_fast::<true, true>(
                        frames,
                        &mut resolved,
                        varying_slot,
                        lane,
                    ),
                };
            }
            if varying_id == parameter::FREQ_LOW
                && self.gains[0].is_settled()
                && self.gains[1].is_settled()
                && self.gains[2].is_settled()
                && self.freq_high.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                let fh_raw = self.freq_high.value();
                let (_, eff_high) =
                    effective_frequencies(self.freq_low.value(), fh_raw, self.base.sample_rate);
                if eff_high == self.crossover.eff_high_hz {
                    let gains = [
                        self.gains[0].value(),
                        self.gains[1].value(),
                        self.gains[2].value(),
                    ];
                    let lane = &lane_values[..frames.len()];
                    return match (self.slope_48, bypassed) {
                        (false, false) => self.process_automated_freq_low_fast::<false, false>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            fh_raw,
                            gains,
                        ),
                        (true, false) => self.process_automated_freq_low_fast::<true, false>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            fh_raw,
                            gains,
                        ),
                        (false, true) => self.process_automated_freq_low_fast::<false, true>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            fh_raw,
                            gains,
                        ),
                        (true, true) => self.process_automated_freq_low_fast::<true, true>(
                            frames,
                            &mut resolved,
                            varying_slot,
                            lane,
                            fh_raw,
                            gains,
                        ),
                    };
                }
            }
            self.process_frame(&mut frames[0], bypassed);
            for (offset, frame) in frames.iter_mut().enumerate().skip(1) {
                if let Some(slot_idx) = self.controls.update_initialized_single_varying(
                    &BINDINGS,
                    &mut resolved,
                    varying_slot,
                    lane_values[offset],
                )? {
                    let effective = *self.controls.effective_ref();
                    self.apply_single_target(slot_idx, effective);
                }
                self.process_frame(frame, bypassed);
            }
            return Ok(());
        }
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
        Ok(())
    }
}

impl NativeProcessorRuntime for EqThreeRuntime {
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
        self.gains = self.base.gain_smoothers;
        self.freq_low = self.base.freq_low_smoother;
        self.freq_high = self.base.freq_high_smoother;
        self.slope_48 = self.base.settings.slope != 0;
        self.crossover = self.base.crossover;
        self.channels = [ChannelState::default(); 2];
        self.silent_frames = 0;
        self.history_clear = true;
    }
    fn is_quiescent(&self) -> bool {
        self.history_clear || self.channels.iter().all(ChannelState::is_clear)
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
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
            dst.inherit_value(src);
        }
        self.freq_low.inherit_value(&previous.freq_low);
        self.freq_high.inherit_value(&previous.freq_high);
        self.crossover = CrossoverPair::compute(
            self.freq_low.value(),
            self.freq_high.value(),
            self.slope_48,
            self.base.sample_rate,
            self.base.q_48,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            for (dst, src) in self.gains.iter_mut().zip(&previous.gains) {
                dst.set_target(src.target());
            }
            self.freq_low.set_target(previous.freq_low.target());
            self.freq_high.set_target(previous.freq_high.target());
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms_of_sine(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
        let prepared = EqThreeDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
        let mut runtime =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
        let total = sample_rate as usize / 2;
        let settle = total / 2;
        let mut frames = Vec::with_capacity(total);
        for i in 0..total {
            let x =
                (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin() as f32;
            frames.push([x, x]);
        }
        runtime.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let energy: f64 = frames[settle..]
            .iter()
            .map(|f| f64::from(f[0]) * f64::from(f[0]))
            .sum();
        (energy / (total - settle) as f64).sqrt()
    }

    #[test]
    fn flat_sum_is_unity_across_audio_band_for_both_lr4_and_lr8_slopes() {
        let ref_rms = std::f64::consts::FRAC_1_SQRT_2;
        for slope in [0u32, 1u32] {
            let state = EQ_THREE_DEFINITION
                .patch_parameter(
                    &EQ_THREE_DEFINITION.default_state().unwrap(),
                    parameter::SLOPE,
                    ParameterValue::Choice(slope),
                )
                .unwrap();
            for freq in [60.0, 250.0, 800.0, 2_500.0, 8_000.0] {
                let rms = rms_of_sine(&state, 48_000, freq);
                let db_err = 20.0 * (rms / ref_rms).log10();
                assert!(
                    db_err.abs() < 0.05,
                    "slope={slope} freq={freq} hz deviated by {db_err:.4} db from flat unity"
                );
            }
        }
    }

    #[test]
    fn band_kills_and_gains_isolate_low_mid_and_high_cleanly() {
        let base = EQ_THREE_DEFINITION.default_state().unwrap();
        // Kill mid + high -> only low passes.
        let low_only = EQ_THREE_DEFINITION
            .patch_parameter(&base, parameter::KILL_MID, ParameterValue::Bool(true))
            .and_then(|s| {
                EQ_THREE_DEFINITION.patch_parameter(
                    &s,
                    parameter::KILL_HIGH,
                    ParameterValue::Bool(true),
                )
            })
            .unwrap();
        let low_at_60 = rms_of_sine(&low_only, 48_000, 60.0);
        let low_at_4k = rms_of_sine(&low_only, 48_000, 4_000.0);
        assert!(low_at_60 > 0.65, "low passband should retain 60 hz");
        assert!(
            20.0 * (low_at_4k / low_at_60).log10() < -40.0,
            "low band must attenuate 4 khz by > 40 db"
        );

        // Kill low + high -> only mid passes.
        let mid_only = EQ_THREE_DEFINITION
            .patch_parameter(&base, parameter::KILL_LOW, ParameterValue::Bool(true))
            .and_then(|s| {
                EQ_THREE_DEFINITION.patch_parameter(
                    &s,
                    parameter::KILL_HIGH,
                    ParameterValue::Bool(true),
                )
            })
            .unwrap();
        let mid_at_800 = rms_of_sine(&mid_only, 48_000, 800.0);
        let mid_at_50 = rms_of_sine(&mid_only, 48_000, 50.0);
        let mid_at_10k = rms_of_sine(&mid_only, 48_000, 10_000.0);
        assert!(mid_at_800 > 0.65);
        assert!(20.0 * (mid_at_50 / mid_at_800).log10() < -25.0);
        assert!(20.0 * (mid_at_10k / mid_at_800).log10() < -20.0);

        // +6 dB boost on high band amplifies 8 kHz by ~6 dB.
        let high_boost = EQ_THREE_DEFINITION
            .patch_parameter(&base, parameter::GAIN_HIGH, ParameterValue::Float(6.0))
            .unwrap();
        let boost_db = 20.0
            * (rms_of_sine(&high_boost, 48_000, 8_000.0) / std::f64::consts::FRAC_1_SQRT_2).log10();
        assert!(
            (boost_db - 6.0).abs() < 0.2,
            "expected +6 db boost at 8 khz, got {boost_db:.3} db"
        );
    }

    #[test]
    fn block_partition_invariant_finite_tail_and_malformed_state_refusal() {
        let state = EQ_THREE_DEFINITION
            .patch_parameter(
                &EQ_THREE_DEFINITION.default_state().unwrap(),
                parameter::GAIN_LOW,
                ParameterValue::Float(-12.0),
            )
            .unwrap();
        let prepared = EqThreeDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut single =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);

        let input: Vec<StereoFrame> = (0..512)
            .map(|i| {
                let s = ((i as f32) * 0.13).sin() * 0.5;
                [s, -s * 0.7]
            })
            .collect();
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);

        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 7, 19, 64, 128, 293] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked);

        // Finite tail reaches quiescence after silence window.
        let mut silence = vec![[0.0f32; 2]; 25_000];
        single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(single.is_quiescent());

        // Malformed states refused cleanly.
        assert!(
            decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
                .is_err()
        );
        assert!(decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
        let mut bad_bool = state.payload().to_vec();
        bad_bool[12..16].copy_from_slice(&2u32.to_le_bytes());
        assert!(decode(&NativeDeviceState::new(EQ_THREE_TYPE_ID, 1, bad_bool).unwrap()).is_err());
    }

    struct TestAutomation {
        ids: Vec<ParameterId>,
        values: Vec<Vec<Option<ParameterValue>>>,
        advertise_constant: bool,
    }

    impl hex_lattice::NativeParameterAutomation for TestAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            let idx = self.ids.iter().position(|&p| p == id)?;
            self.values[idx][offset]
        }
        fn constant_block_values(
            &self,
            _frames: usize,
            output: &mut [Option<ParameterValue>],
        ) -> Result<bool, DeviceContractError> {
            if !self.advertise_constant {
                return Ok(false);
            }
            for (slot, lane) in output.iter_mut().zip(&self.values) {
                *slot = lane[0];
            }
            Ok(true)
        }
    }

    #[test]
    fn automation_fast_paths_partial_crossover_bypass_and_silence() {
        let base = EQ_THREE_DEFINITION.default_state().unwrap();
        let state = EQ_THREE_DEFINITION
            .patch_parameter(&base, parameter::SLOPE, ParameterValue::Choice(1))
            .unwrap();
        let params = [
            parameter::GAIN_LOW,
            parameter::FREQ_LOW,
            parameter::FREQ_HIGH,
        ];
        let prep = EqThreeDefinition::prepare_owned(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.45,
                    (i as f32 * 0.19).cos() * 0.4,
                ]
            })
            .collect();

        // 1. Constant-block fast path vs scalar fallback (bit-identical).
        let const_fast = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(-4.0)); input.len()],
                vec![Some(ParameterValue::Float(220.0)); input.len()],
                vec![Some(ParameterValue::Float(3_000.0)); input.len()],
            ],
            advertise_constant: true,
        };
        let const_scalar = TestAutomation {
            ids: params.to_vec(),
            values: const_fast.values.clone(),
            advertise_constant: false,
        };
        let mut rt_fast =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut rt_scalar =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_fast = input.clone();
        let mut out_scalar = input.clone();
        rt_fast
            .process_block_with_automation(
                &mut out_fast,
                None,
                &const_fast,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        rt_scalar
            .process_block_with_automation(
                &mut out_scalar,
                None,
                &const_scalar,
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        assert_eq!(out_fast, out_scalar);

        // 2. Single-varying-lane on GAIN_LOW, FREQ_LOW, and FREQ_HIGH vs 1-frame reference.
        for varying_lane in 0..3 {
            let varying = TestAutomation {
                ids: params.to_vec(),
                values: vec![
                    if varying_lane == 0 {
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(-12.0 + 12.0 * i as f32 / 128.0)))
                            .collect()
                    } else {
                        vec![Some(ParameterValue::Float(-2.0)); input.len()]
                    },
                    if varying_lane == 1 {
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(120.0 + 400.0 * i as f32 / 128.0)))
                            .collect()
                    } else {
                        vec![Some(ParameterValue::Float(250.0)); input.len()]
                    },
                    if varying_lane == 2 {
                        (0..input.len())
                            .map(|i| {
                                Some(ParameterValue::Float(1_500.0 + 3_000.0 * i as f32 / 128.0))
                            })
                            .collect()
                    } else {
                        vec![Some(ParameterValue::Float(2_500.0)); input.len()]
                    },
                ],
                advertise_constant: false,
            };
            let mut rt_single =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut rt_ref =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut out_single = input.clone();
            let mut out_ref = input.clone();
            rt_single
                .process_block_with_automation(
                    &mut out_single,
                    None,
                    &varying,
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                )
                .unwrap();
            for (i, frame) in out_ref.iter_mut().enumerate() {
                let one = TestAutomation {
                    ids: params.to_vec(),
                    values: vec![
                        vec![varying.values[0][i]],
                        vec![varying.values[1][i]],
                        vec![varying.values[2][i]],
                    ],
                    advertise_constant: false,
                };
                rt_ref
                    .process_block_with_automation(
                        std::slice::from_mut(frame),
                        None,
                        &one,
                        &hex_lattice::EMPTY_DEVICE_RESOURCES,
                    )
                    .unwrap();
            }
            assert_eq!(out_single, out_ref, "varying_lane={varying_lane}");
        }

        // 3. Bypass, silence quiescence, wake-up, and history copy.
        let mut bypassed = input.clone();
        rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(bypassed, input);

        let mut silence = vec![[0.0f32; 2]; 25_000];
        rt_fast.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(rt_fast.is_quiescent());
        let mut more_silence = vec![[0.0f32; 2]; 256];
        rt_fast.process_block(&mut more_silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(rt_fast.is_quiescent());

        let mut wake = input.clone();
        rt_fast.process_block(&mut wake, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(!rt_fast.is_quiescent());

        let mut copied = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        copied.copy_history_from(&rt_fast);
        assert!(!copied.is_quiescent());
        let mut a = input.clone();
        let mut b = input;
        rt_fast.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        copied.process_block(&mut b, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(a, b);
    }

    #[test]
    fn optimized_crossover_design_and_stereo_paths_match_scalar_oracle_bit_exact() {
        let assert_coeff_bits_eq = |a: BiquadCoefficients, b: BiquadCoefficients| {
            assert_eq!(a.b0.to_bits(), b.b0.to_bits());
            assert_eq!(a.b1.to_bits(), b.b1.to_bits());
            assert_eq!(a.b2.to_bits(), b.b2.to_bits());
            assert_eq!(a.a1.to_bits(), b.a1.to_bits());
            assert_eq!(a.a2.to_bits(), b.a2.to_bits());
        };
        let q_48 = [
            BiquadCoefficients::butterworth_section_q(2, 0).unwrap(),
            BiquadCoefficients::butterworth_section_q(2, 1).unwrap(),
        ];
        for rate in [44_100_u32, 48_000, 96_000] {
            for slope_48 in [false, true] {
                for (fl, fh) in [(80.0, 1_200.0), (250.0, 2_500.0), (1_500.0, 8_000.0)] {
                    let cx = CrossoverPair::compute(fl, fh, slope_48, rate, q_48);
                    let r = f64::from(rate);
                    if !slope_48 {
                        let q = std::f64::consts::FRAC_1_SQRT_2;
                        assert_coeff_bits_eq(
                            cx.low_lp[0],
                            BiquadCoefficients::low_pass(fl, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.low_hp[0],
                            BiquadCoefficients::high_pass(fl, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.high_lp[0],
                            BiquadCoefficients::low_pass(fh, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.high_hp[0],
                            BiquadCoefficients::high_pass(fh, r, q).unwrap(),
                        );
                        assert_coeff_bits_eq(
                            cx.low_phase_ap[0],
                            BiquadCoefficients::all_pass(fh, r, q).unwrap(),
                        );
                    } else {
                        for (idx, &q) in q_48.iter().enumerate() {
                            assert_coeff_bits_eq(
                                cx.low_lp[idx],
                                BiquadCoefficients::low_pass(fl, r, q).unwrap(),
                            );
                            assert_coeff_bits_eq(
                                cx.low_hp[idx],
                                BiquadCoefficients::high_pass(fl, r, q).unwrap(),
                            );
                            assert_coeff_bits_eq(
                                cx.high_lp[idx],
                                BiquadCoefficients::low_pass(fh, r, q).unwrap(),
                            );
                            assert_coeff_bits_eq(
                                cx.high_hp[idx],
                                BiquadCoefficients::high_pass(fh, r, q).unwrap(),
                            );
                            assert_coeff_bits_eq(
                                cx.low_phase_ap[idx],
                                BiquadCoefficients::all_pass(fh, r, q).unwrap(),
                            );
                        }
                    }
                }
            }
        }

        // Compare chunked steady, quiet-floor fallback, non-finite, zero, and bypassed blocks
        // against 1-frame processing bit-for-bit across both 24 dB/oct and 48 dB/oct slopes.
        let base = EQ_THREE_DEFINITION.default_state().unwrap();
        for slope in [0_u32, 1] {
            let state = EQ_THREE_DEFINITION
                .patch_parameter(&base, parameter::SLOPE, ParameterValue::Choice(slope))
                .and_then(|s| {
                    EQ_THREE_DEFINITION.patch_parameter(
                        &s,
                        parameter::GAIN_LOW,
                        ParameterValue::Float(2.5),
                    )
                })
                .and_then(|s| {
                    EQ_THREE_DEFINITION.patch_parameter(
                        &s,
                        parameter::GAIN_MID,
                        ParameterValue::Float(-4.0),
                    )
                })
                .and_then(|s| {
                    EQ_THREE_DEFINITION.patch_parameter(
                        &s,
                        parameter::GAIN_HIGH,
                        ParameterValue::Float(1.5),
                    )
                })
                .unwrap();
            let prep = EqThreeDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
            let mut block_rt =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut scalar_rt =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);

            let blocks: Vec<Vec<StereoFrame>> = vec![
                // Active block triggering speculative stereo path.
                (0..131)
                    .map(|i| {
                        [
                            (i as f32 * 0.11).sin() * 0.4,
                            (i as f32 * 0.17).cos() * 0.35,
                        ]
                    })
                    .collect(),
                // Ultra-quiet input triggering speculative quiet-floor fallback.
                vec![[1.0e-34_f32, -1.0e-34_f32]; 70],
                // Mixed non-finite and zero frames.
                vec![
                    [0.2, -0.1],
                    [f32::NAN, 0.3],
                    [0.0, 0.0],
                    [f32::INFINITY, -0.2],
                    [-0.15, 0.25],
                ],
            ];
            for src in blocks {
                let mut a = src.clone();
                let mut b = src;
                block_rt.process_block(&mut a, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                for frame in &mut b {
                    scalar_rt.process_block(
                        std::slice::from_mut(frame),
                        &hex_lattice::EMPTY_DEVICE_RESOURCES,
                    );
                }
                for (idx, (&fa, &fb)) in a.iter().zip(b.iter()).enumerate() {
                    assert_eq!(
                        fa[0].to_bits(),
                        fb[0].to_bits(),
                        "slope={slope} idx={idx} L"
                    );
                    assert_eq!(
                        fa[1].to_bits(),
                        fb[1].to_bits(),
                        "slope={slope} idx={idx} R"
                    );
                }
            }
        }
    }
}
