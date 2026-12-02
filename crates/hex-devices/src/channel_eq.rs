//! Original stereo 3-band musical channel-strip EQ (`hex.channel_eq`) for the
//! registered native host (`#2683`).
//!
//! # Signal Path
//! 1. Switchable 80 Hz 2nd-order Butterworth high-pass filter with 5 ms de-click
//!    crossfade when toggled.
//! 2. 100 Hz low shelf (`-15..+15 dB`, slope `0.7`).
//! 3. Sweepable mid peaking bell (`120..7500 Hz`, `-12..+12 dB`) with musical
//!    proportional Q (broader ~0.7 Q for subtle shaping, tighter ~2.0 Q at full
//!    boost/cut).
//! 4. 3.5 kHz high shelf (`-15..+15 dB`, slope `0.7`).
//! 5. Output trim (`-12..+12 dB`).
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 6 little-endian 32-bit words (24 bytes) in
//!   descriptor order (`high_pass`, `low_gain`, `mid_gain`, `mid_freq`,
//!   `high_gain`, `output_gain`).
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

pub const CHANNEL_EQ_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.channel_eq");
pub const CHANNEL_EQ_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 6;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const SMOOTHING_MS: f64 = 5.0;
const HPF_HZ: f64 = 80.0;
const LOW_SHELF_HZ: f64 = 100.0;
const HIGH_SHELF_HZ: f64 = 3_500.0;
const SHELF_SLOPE: f64 = 0.7;

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const HIGH_PASS: ParameterId = ParameterId::from_static(1);
    pub const LOW_GAIN: ParameterId = ParameterId::from_static(2);
    pub const MID_GAIN: ParameterId = ParameterId::from_static(3);
    pub const MID_FREQ: ParameterId = ParameterId::from_static(4);
    pub const HIGH_GAIN: ParameterId = ParameterId::from_static(5);
    pub const OUTPUT_GAIN: ParameterId = ParameterId::from_static(6);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    high_pass: bool,
    low_gain_db: f32,
    mid_gain_db: f32,
    mid_freq_hz: f32,
    high_gain_db: f32,
    output_gain_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            high_pass: false,
            low_gain_db: 0.0,
            mid_gain_db: 0.0,
            mid_freq_hz: 1_000.0,
            high_gain_db: 0.0,
            output_gain_db: 0.0,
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

const HPF_SEMANTICS: ParameterSemantics = ParameterSemantics {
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
        label,
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::boolean(
        ParameterDescriptor {
            id: parameter::HIGH_PASS,
            label: "high pass",
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        HPF_SEMANTICS,
        |s| s.high_pass,
        |s, v| s.high_pass = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LOW_GAIN,
            "low",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.low_gain_db,
        |s, v| s.low_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_GAIN,
            "mid",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.mid_gain_db,
        |s, v| s.mid_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::MID_FREQ,
            "mid freq",
            120.0,
            7_500.0,
            1_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        FREQ_SEMANTICS,
        |s| s.mid_freq_hz,
        |s, v| s.mid_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::HIGH_GAIN,
            "high",
            -15.0,
            15.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.high_gain_db,
        |s, v| s.high_gain_db = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::OUTPUT_GAIN,
            "output",
            -12.0,
            12.0,
            0.0,
            Some("db"),
            ParameterPresentation::Linear,
        ),
        GAIN_SEMANTICS,
        |s| s.output_gain_db,
        |s, v| s.output_gain_db = v,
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

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != CHANNEL_EQ_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != CHANNEL_EQ_STATE_VERSION {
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
    let high_pass = match words[0] {
        0 => false,
        1 => true,
        _ => return Err(DeviceContractError::MalformedState),
    };
    let settings = Settings {
        high_pass,
        low_gain_db: f32::from_bits(words[1]),
        mid_gain_db: f32::from_bits(words[2]),
        mid_freq_hz: f32::from_bits(words[3]),
        high_gain_db: f32::from_bits(words[4]),
        output_gain_db: f32::from_bits(words[5]),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        u32::from(settings.high_pass),
        settings.low_gain_db.to_bits(),
        settings.mid_gain_db.to_bits(),
        settings.mid_freq_hz.to_bits(),
        settings.high_gain_db.to_bits(),
        settings.output_gain_db.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, CHANNEL_EQ_STATE_VERSION, bytes)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct ChannelEqDefinition;
pub static CHANNEL_EQ_DEFINITION: ChannelEqDefinition = ChannelEqDefinition;

impl NativeDeviceMetadata for ChannelEqDefinition {
    fn type_id(&self) -> DeviceTypeId {
        CHANNEL_EQ_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("channel eq")
    }
    fn state_version(&self) -> u32 {
        CHANNEL_EQ_STATE_VERSION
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

fn proportional_mid_q(mid_gain_db: f64) -> f64 {
    let norm = (mid_gain_db.abs() / 12.0).clamp(0.0, 1.0);
    0.7 + 1.3 * norm
}

fn db_to_linear(db: f64) -> f64 {
    Decibels::new(db)
        .and_then(Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}

#[derive(Clone, Copy, Debug)]
struct FilterBank {
    hpf: BiquadCoefficients,
    low: BiquadCoefficients,
    mid: BiquadCoefficients,
    high: BiquadCoefficients,
    output_gain: f64,
    mid_cache_db: f64,
    mid_cache_a: f64,
    mid_cache_two_q: f64,
}

#[inline(always)]
fn peaking_with_cached_gain(
    frequency_hz: f64,
    sample_rate: f64,
    two_q: f64,
    a: f64,
) -> BiquadCoefficients {
    let unity = BiquadCoefficients::IDENTITY;
    if !sample_rate.is_finite()
        || sample_rate <= 0.0
        || !frequency_hz.is_finite()
        || frequency_hz <= 0.0
        || frequency_hz >= sample_rate * 0.5
        || !two_q.is_finite()
        || two_q <= 0.0
        || !a.is_finite()
    {
        return unity;
    }
    let omega = std::f64::consts::TAU * frequency_hz / sample_rate;
    let (sine, cosine) = omega.sin_cos();
    let alpha = sine / two_q;
    let alpha_div_a = alpha / a;
    let a0 = 1.0 + alpha_div_a;
    if !a0.is_finite() || a0.abs() < f64::MIN_POSITIVE {
        return unity;
    }
    let alpha_mul_a = alpha * a;
    let b0 = (1.0 + alpha_mul_a) / a0;
    let b1 = (-2.0 * cosine) / a0;
    let b2 = (1.0 - alpha_mul_a) / a0;
    let a2 = (1.0 - alpha_div_a) / a0;
    if b0.is_finite() && b1.is_finite() && b2.is_finite() && a2.is_finite() {
        BiquadCoefficients {
            b0,
            b1,
            b2,
            a1: b1,
            a2,
        }
    } else {
        unity
    }
}

impl FilterBank {
    fn compute_low(low_db: f64, rate: f64, max_hz: f64) -> BiquadCoefficients {
        if low_db.abs() < 1.0e-5 {
            BiquadCoefficients::IDENTITY
        } else {
            BiquadCoefficients::low_shelf_slope(LOW_SHELF_HZ.min(max_hz), rate, SHELF_SLOPE, low_db)
                .unwrap_or(BiquadCoefficients::IDENTITY)
        }
    }

    #[inline(always)]
    fn update_mid(&mut self, mid_db: f64, mid_hz: f64, rate: f64, max_hz: f64) {
        if mid_db.abs() < 1.0e-5 {
            self.mid = BiquadCoefficients::IDENTITY;
            return;
        }
        if mid_db != self.mid_cache_db {
            self.mid_cache_db = mid_db;
            self.mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
            self.mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        }
        self.mid = peaking_with_cached_gain(
            mid_hz.clamp(20.0, max_hz),
            rate,
            self.mid_cache_two_q,
            self.mid_cache_a,
        );
    }

    fn compute_high(high_db: f64, rate: f64, max_hz: f64) -> BiquadCoefficients {
        if high_db.abs() < 1.0e-5 {
            BiquadCoefficients::IDENTITY
        } else {
            BiquadCoefficients::high_shelf_slope(
                HIGH_SHELF_HZ.min(max_hz),
                rate,
                SHELF_SLOPE,
                high_db,
            )
            .unwrap_or(BiquadCoefficients::IDENTITY)
        }
    }

    fn compute(
        low_db: f64,
        mid_db: f64,
        mid_hz: f64,
        high_db: f64,
        output_db: f64,
        sample_rate: u32,
    ) -> Self {
        let rate = f64::from(sample_rate);
        let max_hz = (rate * 0.45).max(100.0);
        let hpf = BiquadCoefficients::butterworth_high_pass(HPF_HZ.min(max_hz), rate)
            .unwrap_or(BiquadCoefficients::IDENTITY);
        let mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
        let mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        let mut bank = Self {
            hpf,
            low: Self::compute_low(low_db, rate, max_hz),
            mid: BiquadCoefficients::IDENTITY,
            high: Self::compute_high(high_db, rate, max_hz),
            output_gain: db_to_linear(output_db),
            mid_cache_db: mid_db,
            mid_cache_a,
            mid_cache_two_q,
        };
        bank.update_mid(mid_db, mid_hz, rate, max_hz);
        bank
    }

    fn magnitude_at_hz(&self, frequency_hz: f64, sample_rate: u32, hpf_enabled: bool) -> f64 {
        let rate = f64::from(sample_rate);
        let hpf_mag = if hpf_enabled {
            self.hpf.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0)
        } else {
            1.0
        };
        let low_mag = self.low.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        let mid_mag = self.mid.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        let high_mag = self.high.magnitude_at_hz(frequency_hz, rate).unwrap_or(1.0);
        hpf_mag * low_mag * mid_mag * high_mag * self.output_gain
    }
}

impl ChannelEqDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedChannelEq, DeviceContractError> {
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
        let filters = FilterBank::compute(
            f64::from(settings.low_gain_db),
            f64::from(settings.mid_gain_db),
            f64::from(settings.mid_freq_hz),
            f64::from(settings.high_gain_db),
            f64::from(settings.output_gain_db),
            sample_rate,
        );
        Ok(PreparedChannelEq {
            settings,
            sample_rate,
            admitted,
            hpf_mix: make_smoother(if settings.high_pass { 1.0 } else { 0.0 })?,
            low_db: make_smoother(f64::from(settings.low_gain_db))?,
            mid_db: make_smoother(f64::from(settings.mid_gain_db))?,
            mid_hz: make_smoother(f64::from(settings.mid_freq_hz))?,
            high_db: make_smoother(f64::from(settings.high_gain_db))?,
            output_db: make_smoother(f64::from(settings.output_gain_db))?,
            filters,
            silence_frames: sample_rate / 2,
        })
    }
}

impl NativeDeviceDefinition for ChannelEqDefinition {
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
pub struct PreparedChannelEq {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    hpf_mix: OnePoleSmoother,
    low_db: OnePoleSmoother,
    mid_db: OnePoleSmoother,
    mid_hz: OnePoleSmoother,
    high_db: OnePoleSmoother,
    output_db: OnePoleSmoother,
    filters: FilterBank,
    silence_frames: u32,
}

impl PreparedChannelEq {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedChannelEq {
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
        size_of::<ChannelEqRuntime>()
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
    fn frequency_response_at_hz(&self, frequency_hz: f32) -> Option<[f32; 2]> {
        if !frequency_hz.is_finite() || frequency_hz <= 0.0 {
            return None;
        }
        let mag = self.filters.magnitude_at_hz(
            f64::from(frequency_hz),
            self.sample_rate,
            self.settings.high_pass,
        ) as f32;
        Some([mag, mag])
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedChannelEq {
    type Runtime = ChannelEqRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        ChannelEqRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            hpf_mix: self.hpf_mix,
            low_db: self.low_db,
            mid_db: self.mid_db,
            mid_hz: self.mid_hz,
            high_db: self.high_db,
            output_db: self.output_db,
            filters: self.filters,
            channels: [ChannelState::default(); 2],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ChannelState {
    hpf: [f64; 2],
    low: [f64; 2],
    mid: [f64; 2],
    high: [f64; 2],
}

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

const SPEC_CHUNK_FRAMES: usize = 64;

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
fn stage_is_bypassed_identity(c: BiquadCoefficients, z0: [f64; 2], z1: [f64; 2]) -> bool {
    c == BiquadCoefficients::IDENTITY && z0 == [0.0; 2] && z1 == [0.0; 2]
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_hpf_low_spec_leaf(
    chunk: &[StereoFrame],
    work: &mut [[f64; 2]],
    hpf: BiquadCoefficients,
    low: BiquadCoefficients,
    hpf_mix: f64,
    hl_hpf: &mut [f64; 2],
    hr_hpf: &mut [f64; 2],
    hl_low: &mut [f64; 2],
    hr_low: &mut [f64; 2],
) -> bool {
    let n = chunk.len().min(work.len());
    if n == 0 {
        return true;
    }
    let mut hpf_z0 = [hl_hpf[0], hr_hpf[0]];
    let mut hpf_z1 = [hl_hpf[1], hr_hpf[1]];
    let mut low_z0 = [hl_low[0], hr_low[0]];
    let mut low_z1 = [hl_low[1], hr_low[1]];
    let run_low = !stage_is_bypassed_identity(low, low_z0, low_z1);
    let in0 = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
    let (hp0, mut m_hpf) = tdf2_unflushed_stereo_init(hpf, in0, &mut hpf_z0, &mut hpf_z1);
    let mut prev_s0 = [
        in0[0] + (hp0[0] - in0[0]) * hpf_mix,
        in0[1] + (hp0[1] - in0[1]) * hpf_mix,
    ];
    let m_low = if run_low {
        if n == 1 {
            let (y1, m1) = tdf2_unflushed_stereo_init(low, prev_s0, &mut low_z0, &mut low_z1);
            work[0] = y1;
            m1
        } else {
            let in1 = [f64::from(chunk[1][0]), f64::from(chunk[1][1])];
            let hp1 = tdf2_unflushed_stereo(hpf, in1, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
            let cur_s0 = [
                in1[0] + (hp1[0] - in1[0]) * hpf_mix,
                in1[1] + (hp1[1] - in1[1]) * hpf_mix,
            ];
            let (y1, mut m1) = tdf2_unflushed_stereo_init(low, prev_s0, &mut low_z0, &mut low_z1);
            work[0] = y1;
            prev_s0 = cur_s0;
            for i in 2..n {
                let inp = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
                let hp = tdf2_unflushed_stereo(hpf, inp, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
                let next_s0 = [
                    inp[0] + (hp[0] - inp[0]) * hpf_mix,
                    inp[1] + (hp[1] - inp[1]) * hpf_mix,
                ];
                work[i - 1] =
                    tdf2_unflushed_stereo(low, prev_s0, &mut low_z0, &mut low_z1, &mut m1);
                prev_s0 = next_s0;
            }
            work[n - 1] = tdf2_unflushed_stereo(low, prev_s0, &mut low_z0, &mut low_z1, &mut m1);
            m1
        }
    } else {
        work[0] = prev_s0;
        for i in 1..n {
            let inp = [f64::from(chunk[i][0]), f64::from(chunk[i][1])];
            let hp = tdf2_unflushed_stereo(hpf, inp, &mut hpf_z0, &mut hpf_z1, &mut m_hpf);
            work[i] = [
                inp[0] + (hp[0] - inp[0]) * hpf_mix,
                inp[1] + (hp[1] - inp[1]) * hpf_mix,
            ];
        }
        m_hpf
    };
    *hl_hpf = [hpf_z0[0], hpf_z1[0]];
    *hr_hpf = [hpf_z0[1], hpf_z1[1]];
    *hl_low = [low_z0[0], low_z1[0]];
    *hr_low = [low_z0[1], low_z1[1]];
    m_hpf[0].min(m_low[0]) >= QUIET_FLOOR
        && m_hpf[1].min(m_low[1]) >= QUIET_FLOOR
        && hpf_z0[0].is_finite()
        && hpf_z0[1].is_finite()
        && hpf_z1[0].is_finite()
        && hpf_z1[1].is_finite()
        && low_z0[0].is_finite()
        && low_z0[1].is_finite()
        && low_z1[0].is_finite()
        && low_z1[1].is_finite()
}

#[inline(never)]
fn run_mid_high_spec_leaf(
    work: &mut [[f64; 2]],
    mid: BiquadCoefficients,
    high: BiquadCoefficients,
    hl_mid: &mut [f64; 2],
    hr_mid: &mut [f64; 2],
    hl_high: &mut [f64; 2],
    hr_high: &mut [f64; 2],
) -> bool {
    let n = work.len();
    if n == 0 {
        return true;
    }
    let mut mid_z0 = [hl_mid[0], hr_mid[0]];
    let mut mid_z1 = [hl_mid[1], hr_mid[1]];
    let mut high_z0 = [hl_high[0], hr_high[0]];
    let mut high_z1 = [hl_high[1], hr_high[1]];
    let run_mid = !stage_is_bypassed_identity(mid, mid_z0, mid_z1);
    let run_high = !stage_is_bypassed_identity(high, high_z0, high_z1);
    let (m_mid, m_high) = match (run_mid, run_high) {
        (true, true) => {
            let (mut prev_s2, mut mm) =
                tdf2_unflushed_stereo_init(mid, work[0], &mut mid_z0, &mut mid_z1);
            let mh = if n == 1 {
                let (s3, mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                mh
            } else {
                let cur_s2 = tdf2_unflushed_stereo(mid, work[1], &mut mid_z0, &mut mid_z1, &mut mm);
                let (s3, mut mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                prev_s2 = cur_s2;
                for i in 2..n {
                    let next_s2 =
                        tdf2_unflushed_stereo(mid, work[i], &mut mid_z0, &mut mid_z1, &mut mm);
                    work[i - 1] =
                        tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                    prev_s2 = next_s2;
                }
                work[n - 1] =
                    tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                mh
            };
            (mm, mh)
        }
        (true, false) => {
            let (s2, mut mm) = tdf2_unflushed_stereo_init(mid, work[0], &mut mid_z0, &mut mid_z1);
            work[0] = s2;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(mid, *sample, &mut mid_z0, &mut mid_z1, &mut mm);
            }
            (mm, mm)
        }
        (false, true) => {
            let (s3, mut mh) =
                tdf2_unflushed_stereo_init(high, work[0], &mut high_z0, &mut high_z1);
            work[0] = s3;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(high, *sample, &mut high_z0, &mut high_z1, &mut mh);
            }
            (mh, mh)
        }
        (false, false) => ([1.0; 2], [1.0; 2]),
    };
    *hl_mid = [mid_z0[0], mid_z1[0]];
    *hr_mid = [mid_z0[1], mid_z1[1]];
    *hl_high = [high_z0[0], high_z1[0]];
    *hr_high = [high_z0[1], high_z1[1]];
    m_mid[0].min(m_high[0]) >= QUIET_FLOOR
        && m_mid[1].min(m_high[1]) >= QUIET_FLOOR
        && mid_z0[0].is_finite()
        && mid_z0[1].is_finite()
        && mid_z1[0].is_finite()
        && mid_z1[1].is_finite()
        && high_z0[0].is_finite()
        && high_z0[1].is_finite()
        && high_z1[0].is_finite()
        && high_z1[1].is_finite()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_varying_mid_high_spec_leaf(
    work: &mut [[f64; 2]],
    mid_coeffs: &[BiquadCoefficients],
    high: BiquadCoefficients,
    mid_active: bool,
    hl_mid: &mut [f64; 2],
    hr_mid: &mut [f64; 2],
    hl_high: &mut [f64; 2],
    hr_high: &mut [f64; 2],
) -> bool {
    let n = work.len().min(mid_coeffs.len());
    if n == 0 {
        return true;
    }
    let mut mid_z0 = [hl_mid[0], hr_mid[0]];
    let mut mid_z1 = [hl_mid[1], hr_mid[1]];
    let mut high_z0 = [hl_high[0], hr_high[0]];
    let mut high_z1 = [hl_high[1], hr_high[1]];
    let run_mid = mid_active || mid_z0 != [0.0; 2] || mid_z1 != [0.0; 2];
    let run_high = !stage_is_bypassed_identity(high, high_z0, high_z1);
    let (m_mid, m_high) = match (run_mid, run_high) {
        (true, true) => {
            let (mut prev_s2, mut mm) =
                tdf2_unflushed_stereo_init(mid_coeffs[0], work[0], &mut mid_z0, &mut mid_z1);
            let mh = if n == 1 {
                let (s3, mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                mh
            } else {
                let cur_s2 = tdf2_unflushed_stereo(
                    mid_coeffs[1],
                    work[1],
                    &mut mid_z0,
                    &mut mid_z1,
                    &mut mm,
                );
                let (s3, mut mh) =
                    tdf2_unflushed_stereo_init(high, prev_s2, &mut high_z0, &mut high_z1);
                work[0] = s3;
                prev_s2 = cur_s2;
                for i in 2..n {
                    let next_s2 = tdf2_unflushed_stereo(
                        mid_coeffs[i],
                        work[i],
                        &mut mid_z0,
                        &mut mid_z1,
                        &mut mm,
                    );
                    work[i - 1] =
                        tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                    prev_s2 = next_s2;
                }
                work[n - 1] =
                    tdf2_unflushed_stereo(high, prev_s2, &mut high_z0, &mut high_z1, &mut mh);
                mh
            };
            (mm, mh)
        }
        (true, false) => {
            let (s2, mut mm) =
                tdf2_unflushed_stereo_init(mid_coeffs[0], work[0], &mut mid_z0, &mut mid_z1);
            work[0] = s2;
            for i in 1..n {
                work[i] = tdf2_unflushed_stereo(
                    mid_coeffs[i],
                    work[i],
                    &mut mid_z0,
                    &mut mid_z1,
                    &mut mm,
                );
            }
            (mm, mm)
        }
        (false, true) => {
            let (s3, mut mh) =
                tdf2_unflushed_stereo_init(high, work[0], &mut high_z0, &mut high_z1);
            work[0] = s3;
            for sample in &mut work[1..n] {
                *sample = tdf2_unflushed_stereo(high, *sample, &mut high_z0, &mut high_z1, &mut mh);
            }
            (mh, mh)
        }
        (false, false) => ([1.0; 2], [1.0; 2]),
    };
    *hl_mid = [mid_z0[0], mid_z1[0]];
    *hr_mid = [mid_z0[1], mid_z1[1]];
    *hl_high = [high_z0[0], high_z1[0]];
    *hr_high = [high_z0[1], high_z1[1]];
    m_mid[0].min(m_high[0]) >= QUIET_FLOOR
        && m_mid[1].min(m_high[1]) >= QUIET_FLOOR
        && mid_z0[0].is_finite()
        && mid_z0[1].is_finite()
        && mid_z1[0].is_finite()
        && mid_z1[1].is_finite()
        && high_z0[0].is_finite()
        && high_z0[1].is_finite()
        && high_z1[0].is_finite()
        && high_z1[1].is_finite()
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
fn process_stereo_frame_channels(
    channels: &mut [ChannelState; 2],
    input: [f64; 2],
    bank: &FilterBank,
    hpf_mix: f64,
) -> [f64; 2] {
    let [ch_l, ch_r] = channels;
    let mut hpf_z0 = [ch_l.hpf[0], ch_r.hpf[0]];
    let mut hpf_z1 = [ch_l.hpf[1], ch_r.hpf[1]];
    let hp_out = tdf2_paired_flush_stereo(bank.hpf, input, &mut hpf_z0, &mut hpf_z1);
    ch_l.hpf = [hpf_z0[0], hpf_z1[0]];
    ch_r.hpf = [hpf_z0[1], hpf_z1[1]];

    let stage0 = [
        input[0] + (hp_out[0] - input[0]) * hpf_mix,
        input[1] + (hp_out[1] - input[1]) * hpf_mix,
    ];

    let mut low_z0 = [ch_l.low[0], ch_r.low[0]];
    let mut low_z1 = [ch_l.low[1], ch_r.low[1]];
    let stage1 = tdf2_paired_flush_stereo(bank.low, stage0, &mut low_z0, &mut low_z1);
    ch_l.low = [low_z0[0], low_z1[0]];
    ch_r.low = [low_z0[1], low_z1[1]];

    let mut mid_z0 = [ch_l.mid[0], ch_r.mid[0]];
    let mut mid_z1 = [ch_l.mid[1], ch_r.mid[1]];
    let stage2 = tdf2_paired_flush_stereo(bank.mid, stage1, &mut mid_z0, &mut mid_z1);
    ch_l.mid = [mid_z0[0], mid_z1[0]];
    ch_r.mid = [mid_z0[1], mid_z1[1]];

    let mut high_z0 = [ch_l.high[0], ch_r.high[0]];
    let mut high_z1 = [ch_l.high[1], ch_r.high[1]];
    let stage3 = tdf2_paired_flush_stereo(bank.high, stage2, &mut high_z0, &mut high_z1);
    ch_l.high = [high_z0[0], high_z1[0]];
    ch_r.high = [high_z0[1], high_z1[1]];

    [
        flush_quiet(stage3[0] * bank.output_gain),
        flush_quiet(stage3[1] * bank.output_gain),
    ]
}

#[inline(always)]
fn process_frame_split<const BYPASSED: bool>(
    channels: &mut [ChannelState; 2],
    silent_frames: &mut u32,
    history_clear: &mut bool,
    silence_limit: u32,
    bank: &FilterBank,
    hpf_mix: f64,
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
    let out = process_stereo_frame_channels(
        channels,
        [f64::from(sample[0]), f64::from(sample[1])],
        bank,
        hpf_mix,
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
pub struct ChannelEqRuntime {
    base: PreparedChannelEq,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    hpf_mix: OnePoleSmoother,
    low_db: OnePoleSmoother,
    mid_db: OnePoleSmoother,
    mid_hz: OnePoleSmoother,
    high_db: OnePoleSmoother,
    output_db: OnePoleSmoother,
    filters: FilterBank,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl ChannelEqRuntime {
    fn apply_targets(&mut self, settings: Settings) {
        self.hpf_mix
            .set_target(if settings.high_pass { 1.0 } else { 0.0 });
        self.low_db.set_target(f64::from(settings.low_gain_db));
        self.mid_db.set_target(f64::from(settings.mid_gain_db));
        self.mid_hz.set_target(f64::from(settings.mid_freq_hz));
        self.high_db.set_target(f64::from(settings.high_gain_db));
        self.output_db
            .set_target(f64::from(settings.output_gain_db));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self
                .hpf_mix
                .set_target(if settings.high_pass { 1.0 } else { 0.0 }),
            1 => self.low_db.set_target(f64::from(settings.low_gain_db)),
            2 => self.mid_db.set_target(f64::from(settings.mid_gain_db)),
            3 => self.mid_hz.set_target(f64::from(settings.mid_freq_hz)),
            4 => self.high_db.set_target(f64::from(settings.high_gain_db)),
            _ => self
                .output_db
                .set_target(f64::from(settings.output_gain_db)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.hpf_mix.is_settled()
            && self.low_db.is_settled()
            && self.mid_db.is_settled()
            && self.mid_hz.is_settled()
            && self.high_db.is_settled()
            && self.output_db.is_settled()
    }

    #[inline]
    fn advance_parameters(&mut self, rate: f64, max_hz: f64) -> f64 {
        let hpf_mix = self.hpf_mix.advance();
        if !self.low_db.is_settled() {
            let low_db = self.low_db.advance();
            self.filters.low = FilterBank::compute_low(low_db, rate, max_hz);
        }
        if !self.mid_db.is_settled() || !self.mid_hz.is_settled() {
            let mid_db = self.mid_db.advance();
            let mid_hz = self.mid_hz.advance();
            self.filters.update_mid(mid_db, mid_hz, rate, max_hz);
        }
        if !self.high_db.is_settled() {
            let high_db = self.high_db.advance();
            self.filters.high = FilterBank::compute_high(high_db, rate, max_hz);
        }
        if !self.output_db.is_settled() {
            let output_db = self.output_db.advance();
            self.filters.output_gain = db_to_linear(output_db);
        }
        hpf_mix
    }

    #[inline]
    fn process_frame(&mut self, frame: &mut StereoFrame, bypassed: bool, rate: f64, max_hz: f64) {
        let hpf_mix = self.advance_parameters(rate, max_hz);
        let silence_limit = self.base.silence_frames;
        if bypassed {
            process_frame_split::<true>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.filters,
                hpf_mix,
                frame,
            );
        } else {
            process_frame_split::<false>(
                &mut self.channels,
                &mut self.silent_frames,
                &mut self.history_clear,
                silence_limit,
                &self.filters,
                hpf_mix,
                frame,
            );
        }
    }

    fn process_steady_finite_nonzero<const BYPASSED: bool>(
        &mut self,
        frames: &mut [StereoFrame],
        hpf_mix: f64,
    ) {
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let mid = self.filters.mid;
        let high = self.filters.high;
        let output_gain = self.filters.output_gain;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                hpf,
                low,
                hpf_mix,
                &mut ch_l.hpf,
                &mut ch_r.hpf,
                &mut ch_l.low,
                &mut ch_r.low,
            );
            let ok1 = run_mid_high_spec_leaf(
                &mut work_buf[..n],
                mid,
                high,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !BYPASSED {
                    for (dst, &src) in chunk.iter_mut().zip(work_buf[..n].iter()) {
                        *dst = [
                            flush_quiet(src[0] * output_gain) as f32,
                            flush_quiet(src[1] * output_gain) as f32,
                        ];
                    }
                }
            } else {
                for frame in chunk.iter_mut() {
                    process_frame_split::<BYPASSED>(
                        &mut self.channels,
                        &mut self.silent_frames,
                        &mut self.history_clear,
                        silence_limit,
                        &self.filters,
                        hpf_mix,
                        frame,
                    );
                }
            }
        }
    }

    #[inline(never)]
    fn process_automated_output_gain_fast(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let hpf_mix = self.hpf_mix.value();
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let mid = self.filters.mid;
        let high = self.filters.high;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        let mut gains = [0.0_f64; SPEC_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in gains[..n].iter_mut().enumerate() {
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
                    let db = self.controls.effective_ref().output_gain_db;
                    self.output_db.set_target(f64::from(db));
                }
                if !self.output_db.is_settled() {
                    let db = self.output_db.advance();
                    self.filters.output_gain = db_to_linear(db);
                }
                *slot = self.filters.output_gain;
            }
            base_offset += n;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                hpf,
                low,
                hpf_mix,
                &mut ch_l.hpf,
                &mut ch_r.hpf,
                &mut ch_l.low,
                &mut ch_r.low,
            );
            let ok1 = run_mid_high_spec_leaf(
                &mut work_buf[..n],
                mid,
                high,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !bypassed {
                    for ((dst, &src), &g) in chunk
                        .iter_mut()
                        .zip(work_buf[..n].iter())
                        .zip(gains[..n].iter())
                    {
                        *dst = [
                            flush_quiet(src[0] * g) as f32,
                            flush_quiet(src[1] * g) as f32,
                        ];
                    }
                }
            } else {
                let mut bank = self.filters;
                for (frame, &g) in chunk.iter_mut().zip(gains[..n].iter()) {
                    bank.output_gain = g;
                    if bypassed {
                        process_frame_split::<true>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    } else {
                        process_frame_split::<false>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_automated_mid_freq_fast(
        &mut self,
        frames: &mut [StereoFrame],
        resolved: &mut crate::parameter_binding::Resolved<STATE_WORDS>,
        varying_slot: usize,
        lane_values: &[Option<ParameterValue>],
        bypassed: bool,
        rate: f64,
        max_hz: f64,
    ) -> Result<(), DeviceContractError> {
        let hpf_mix = self.hpf_mix.value();
        let hpf = self.filters.hpf;
        let low = self.filters.low;
        let high = self.filters.high;
        let output_gain = self.filters.output_gain;
        let mid_db = self.mid_db.value();
        let mid_active = mid_db.abs() >= 1.0e-5;
        if mid_active && mid_db != self.filters.mid_cache_db {
            self.filters.mid_cache_db = mid_db;
            self.filters.mid_cache_a = 10.0_f64.powf(mid_db / 40.0);
            self.filters.mid_cache_two_q = 2.0 * proportional_mid_q(mid_db);
        }
        let mid_a = self.filters.mid_cache_a;
        let mid_two_q = self.filters.mid_cache_two_q;
        let silence_limit = self.base.silence_frames;
        let mut work_buf = [[0.0_f64; 2]; SPEC_CHUNK_FRAMES];
        let mut mid_coeffs = [BiquadCoefficients::IDENTITY; SPEC_CHUNK_FRAMES];
        let mut base_offset = 0_usize;
        for chunk in frames.chunks_mut(SPEC_CHUNK_FRAMES) {
            let n = chunk.len();
            for (i, slot) in mid_coeffs[..n].iter_mut().enumerate() {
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
                    let hz = self.controls.effective_ref().mid_freq_hz;
                    self.mid_hz.set_target(f64::from(hz));
                }
                let hz = self.mid_hz.advance();
                *slot = if mid_active {
                    peaking_with_cached_gain(hz.clamp(20.0, max_hz), rate, mid_two_q, mid_a)
                } else {
                    BiquadCoefficients::IDENTITY
                };
            }
            base_offset += n;
            let mut ch = self.channels;
            let [ch_l, ch_r] = &mut ch;
            let ok0 = run_hpf_low_spec_leaf(
                chunk,
                &mut work_buf[..n],
                hpf,
                low,
                hpf_mix,
                &mut ch_l.hpf,
                &mut ch_r.hpf,
                &mut ch_l.low,
                &mut ch_r.low,
            );
            let ok1 = run_varying_mid_high_spec_leaf(
                &mut work_buf[..n],
                &mid_coeffs[..n],
                high,
                mid_active,
                &mut ch_l.mid,
                &mut ch_r.mid,
                &mut ch_l.high,
                &mut ch_r.high,
            );
            if ok0 && ok1 {
                self.channels = ch;
                self.silent_frames = 0;
                self.history_clear = false;
                if !bypassed {
                    for (dst, &src) in chunk.iter_mut().zip(work_buf[..n].iter()) {
                        *dst = [
                            flush_quiet(src[0] * output_gain) as f32,
                            flush_quiet(src[1] * output_gain) as f32,
                        ];
                    }
                }
            } else {
                let mut bank = self.filters;
                for (frame, &mid_c) in chunk.iter_mut().zip(mid_coeffs[..n].iter()) {
                    bank.mid = mid_c;
                    if bypassed {
                        process_frame_split::<true>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    } else {
                        process_frame_split::<false>(
                            &mut self.channels,
                            &mut self.silent_frames,
                            &mut self.history_clear,
                            silence_limit,
                            &bank,
                            hpf_mix,
                            frame,
                        );
                    }
                }
            }
            self.filters.mid = mid_coeffs[n - 1];
        }
        Ok(())
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        if !self.all_smoothers_settled() {
            let rate = f64::from(self.base.sample_rate);
            let max_hz = (rate * 0.45).max(100.0);
            for frame in frames {
                self.process_frame(frame, bypassed, rate, max_hz);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let hpf_mix = self.hpf_mix.value();
        if frames_all_safe_nonzero(frames) {
            if bypassed {
                self.process_steady_finite_nonzero::<true>(frames, hpf_mix);
            } else {
                self.process_steady_finite_nonzero::<false>(frames, hpf_mix);
            }
            return;
        }
        let silence_limit = self.base.silence_frames;
        if bypassed {
            for frame in frames {
                process_frame_split::<true>(
                    &mut self.channels,
                    &mut self.silent_frames,
                    &mut self.history_clear,
                    silence_limit,
                    &self.filters,
                    hpf_mix,
                    frame,
                );
            }
        } else {
            for frame in frames {
                process_frame_split::<false>(
                    &mut self.channels,
                    &mut self.silent_frames,
                    &mut self.history_clear,
                    silence_limit,
                    &self.filters,
                    hpf_mix,
                    frame,
                );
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
        let rate = f64::from(self.base.sample_rate);
        let max_hz = (rate * 0.45).max(100.0);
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
            if varying_id == parameter::OUTPUT_GAIN
                && self.hpf_mix.is_settled()
                && self.low_db.is_settled()
                && self.mid_db.is_settled()
                && self.mid_hz.is_settled()
                && self.high_db.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                return self.process_automated_output_gain_fast(
                    frames,
                    &mut resolved,
                    varying_slot,
                    &lane_values[..frames.len()],
                    bypassed,
                );
            }
            if varying_id == parameter::MID_FREQ
                && self.hpf_mix.is_settled()
                && self.low_db.is_settled()
                && self.mid_db.is_settled()
                && self.high_db.is_settled()
                && self.output_db.is_settled()
                && frames_all_safe_nonzero(frames)
            {
                return self.process_automated_mid_freq_fast(
                    frames,
                    &mut resolved,
                    varying_slot,
                    &lane_values[..frames.len()],
                    bypassed,
                    rate,
                    max_hz,
                );
            }
            self.process_frame(&mut frames[0], bypassed, rate, max_hz);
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
                self.process_frame(frame, bypassed, rate, max_hz);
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
            self.process_frame(frame, bypassed, rate, max_hz);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ChannelEqRuntime {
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
        self.hpf_mix = self.base.hpf_mix;
        self.low_db = self.base.low_db;
        self.mid_db = self.base.mid_db;
        self.mid_hz = self.base.mid_hz;
        self.high_db = self.base.high_db;
        self.output_db = self.base.output_db;
        self.filters = self.base.filters;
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
        self.hpf_mix.inherit_value(&previous.hpf_mix);
        self.low_db.inherit_value(&previous.low_db);
        self.mid_db.inherit_value(&previous.mid_db);
        self.mid_hz.inherit_value(&previous.mid_hz);
        self.high_db.inherit_value(&previous.high_db);
        self.output_db.inherit_value(&previous.output_db);
        self.filters = FilterBank::compute(
            self.low_db.value(),
            self.mid_db.value(),
            self.mid_hz.value(),
            self.high_db.value(),
            self.output_db.value(),
            self.base.sample_rate,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.hpf_mix.set_target(previous.hpf_mix.target());
            self.low_db.set_target(previous.low_db.target());
            self.mid_db.set_target(previous.mid_db.target());
            self.mid_hz.set_target(previous.mid_hz.target());
            self.high_db.set_target(previous.high_db.target());
            self.output_db.set_target(previous.output_db.target());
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

    fn measure_gain_db(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
        let prepared = ChannelEqDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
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
        let rms = (energy / (total - settle) as f64).sqrt();
        20.0 * (rms / std::f64::consts::FRAC_1_SQRT_2).log10()
    }

    #[test]
    fn default_channel_eq_is_transparent_and_matches_analytic_response() {
        let default = CHANNEL_EQ_DEFINITION.default_state().unwrap();
        let prepared = ChannelEqDefinition::prepare_owned(&default, 48_000, &[]).unwrap();
        for freq in [40.0, 100.0, 1_000.0, 3_500.0, 10_000.0] {
            let measured = measure_gain_db(&default, 48_000, freq);
            assert!(
                measured.abs() < 0.01,
                "default channel eq must be flat at {freq} hz (got {measured:.4} db)"
            );
            let analytic = prepared.frequency_response_at_hz(freq as f32).unwrap()[0];
            assert!((analytic - 1.0).abs() < 1.0e-5);
        }
    }

    #[test]
    fn hpf_shelves_mid_bell_and_output_trim_match_analytic_oracle() {
        let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
        let shaped = CHANNEL_EQ_DEFINITION
            .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::LOW_GAIN,
                    ParameterValue::Float(6.0),
                )
            })
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::MID_FREQ,
                    ParameterValue::Float(1_200.0),
                )
            })
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::MID_GAIN,
                    ParameterValue::Float(-6.0),
                )
            })
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::HIGH_GAIN,
                    ParameterValue::Float(4.5),
                )
            })
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::OUTPUT_GAIN,
                    ParameterValue::Float(-3.0),
                )
            })
            .unwrap();
        let prepared = ChannelEqDefinition::prepare_owned(&shaped, 48_000, &[]).unwrap();
        for freq in [35.0, 80.0, 1_200.0, 8_000.0] {
            let measured_db = measure_gain_db(&shaped, 48_000, freq);
            let analytic_mag = prepared.frequency_response_at_hz(freq as f32).unwrap()[0];
            let analytic_db = 20.0 * f64::from(analytic_mag).log10();
            assert!(
                (measured_db - analytic_db).abs() < 0.15,
                "freq={freq} hz measured={measured_db:.3} db vs analytic={analytic_db:.3} db"
            );
        }
        // HPF attenuates 35 Hz significantly relative to 100 Hz.
        assert!(measure_gain_db(&shaped, 48_000, 35.0) < -6.0);
    }

    #[test]
    fn low_and_high_shelves_apply_requested_boost_and_cut_gains() {
        let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
        let rate = 48_000_u32;
        for gain_db in [-12.0_f32, -6.0, 6.0, 12.0] {
            // Low shelf (100 Hz, slope 0.7): deep bass matches requested boost/cut; high band stays flat.
            let low_state = CHANNEL_EQ_DEFINITION
                .patch_parameter(&base, parameter::LOW_GAIN, ParameterValue::Float(gain_db))
                .unwrap();
            let low_prepared = ChannelEqDefinition::prepare_owned(&low_state, rate, &[]).unwrap();
            let expected_low = BiquadCoefficients::low_shelf_slope(
                LOW_SHELF_HZ,
                f64::from(rate),
                SHELF_SLOPE,
                f64::from(gain_db),
            )
            .unwrap();
            let expected_low_db = 20.0
                * expected_low
                    .magnitude_at_hz(20.0, f64::from(rate))
                    .unwrap()
                    .log10();
            let measured_low_db = measure_gain_db(&low_state, rate, 20.0);
            let analytic_low_db =
                20.0 * f64::from(low_prepared.frequency_response_at_hz(20.0).unwrap()[0]).log10();
            assert!(
                (measured_low_db - expected_low_db).abs() < 0.15,
                "low shelf gain={gain_db} db at 20 hz: measured={measured_low_db:.3} vs expected={expected_low_db:.3}"
            );
            assert!(
                (analytic_low_db - expected_low_db).abs() < 1.0e-4,
                "low shelf analytic gain={gain_db} db at 20 hz: got={analytic_low_db:.4} vs expected={expected_low_db:.4}"
            );
            assert!(
                (measured_low_db - f64::from(gain_db)).abs() < 1.0,
                "low shelf gain={gain_db} db must reach near full shelf gain at 20 hz (got {measured_low_db:.3})"
            );
            assert!(
                measure_gain_db(&low_state, rate, 10_000.0).abs() < 0.15,
                "low shelf gain={gain_db} db must remain flat at 10 khz"
            );

            // High shelf (3.5 kHz, slope 0.7): high treble matches requested boost/cut; low band stays flat.
            let high_state = CHANNEL_EQ_DEFINITION
                .patch_parameter(&base, parameter::HIGH_GAIN, ParameterValue::Float(gain_db))
                .unwrap();
            let high_prepared = ChannelEqDefinition::prepare_owned(&high_state, rate, &[]).unwrap();
            let expected_high = BiquadCoefficients::high_shelf_slope(
                HIGH_SHELF_HZ,
                f64::from(rate),
                SHELF_SLOPE,
                f64::from(gain_db),
            )
            .unwrap();
            let expected_high_db = 20.0
                * expected_high
                    .magnitude_at_hz(16_000.0, f64::from(rate))
                    .unwrap()
                    .log10();
            let measured_high_db = measure_gain_db(&high_state, rate, 16_000.0);
            let analytic_high_db = 20.0
                * f64::from(high_prepared.frequency_response_at_hz(16_000.0).unwrap()[0]).log10();
            assert!(
                (measured_high_db - expected_high_db).abs() < 0.15,
                "high shelf gain={gain_db} db at 16 khz: measured={measured_high_db:.3} vs expected={expected_high_db:.3}"
            );
            assert!(
                (analytic_high_db - expected_high_db).abs() < 1.0e-4,
                "high shelf analytic gain={gain_db} db at 16 khz: got={analytic_high_db:.4} vs expected={expected_high_db:.4}"
            );
            assert!(
                (measured_high_db - f64::from(gain_db)).abs() < 1.0,
                "high shelf gain={gain_db} db must reach near full shelf gain at 16 khz (got {measured_high_db:.3})"
            );
            assert!(
                measure_gain_db(&high_state, rate, 100.0).abs() < 0.15,
                "high shelf gain={gain_db} db must remain flat at 100 hz"
            );
        }
    }

    #[test]
    fn block_partition_invariant_finite_tail_and_malformed_state_refusal() {
        let state = CHANNEL_EQ_DEFINITION
            .patch_parameter(
                &CHANNEL_EQ_DEFINITION.default_state().unwrap(),
                parameter::MID_GAIN,
                ParameterValue::Float(8.0),
            )
            .unwrap();
        let prepared = ChannelEqDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let mut single =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
        let input: Vec<StereoFrame> = (0..512)
            .map(|i| {
                let s = ((i as f32) * 0.17).sin() * 0.4;
                [s, s * 0.5]
            })
            .collect();
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 5, 17, 63, 128, 298] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked);

        let mut silence = vec![[0.0f32; 2]; 25_000];
        single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(single.is_quiescent());

        assert!(
            decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
                .is_err()
        );
        assert!(
            decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err()
        );
        let mut bad_bool = state.payload().to_vec();
        bad_bool[0..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(decode(&NativeDeviceState::new(CHANNEL_EQ_TYPE_ID, 1, bad_bool).unwrap()).is_err());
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
    fn automation_fast_paths_partial_redesign_bypass_and_silence() {
        let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
        let state = CHANNEL_EQ_DEFINITION
            .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::LOW_GAIN,
                    ParameterValue::Float(3.0),
                )
            })
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::MID_GAIN,
                    ParameterValue::Float(-3.0),
                )
            })
            .unwrap();
        let params = [parameter::MID_FREQ, parameter::OUTPUT_GAIN];
        let prep = ChannelEqDefinition::prepare_owned(&state, 48_000, &params).unwrap();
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
                vec![Some(ParameterValue::Float(1_400.0)); input.len()],
                vec![Some(ParameterValue::Float(-2.5)); input.len()],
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

        // 2. Single-varying-lane on OUTPUT_GAIN and MID_FREQ vs 1-frame scalar reference.
        for vary_mid in [false, true] {
            let varying = TestAutomation {
                ids: params.to_vec(),
                values: if vary_mid {
                    vec![
                        (0..input.len())
                            .map(|i| {
                                Some(ParameterValue::Float(400.0 + 2_000.0 * i as f32 / 128.0))
                            })
                            .collect(),
                        vec![Some(ParameterValue::Float(-1.0)); input.len()],
                    ]
                } else {
                    vec![
                        vec![Some(ParameterValue::Float(1_200.0)); input.len()],
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(-6.0 + 6.0 * i as f32 / 128.0)))
                            .collect(),
                    ]
                },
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
                    values: vec![vec![varying.values[0][i]], vec![varying.values[1][i]]],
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
            assert_eq!(out_single, out_ref, "vary_mid={vary_mid}");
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
    fn optimized_peaking_and_stereo_paths_match_scalar_oracle_bit_exact() {
        for rate in [44_100.0_f64, 48_000.0, 96_000.0] {
            for gain_db in [-12.0_f64, -3.5, 2.5, 10.0] {
                let a = 10.0_f64.powf(gain_db / 40.0);
                let two_q = 2.0 * proportional_mid_q(gain_db);
                for freq in [120.0_f64, 850.0, 2_400.0, 7_500.0] {
                    let fast = peaking_with_cached_gain(freq, rate, two_q, a);
                    let exact = BiquadCoefficients::peaking(
                        freq,
                        rate,
                        proportional_mid_q(gain_db),
                        gain_db,
                    )
                    .unwrap();
                    assert_eq!(fast.b0.to_bits(), exact.b0.to_bits());
                    assert_eq!(fast.b1.to_bits(), exact.b1.to_bits());
                    assert_eq!(fast.b2.to_bits(), exact.b2.to_bits());
                    assert_eq!(fast.a1.to_bits(), exact.a1.to_bits());
                    assert_eq!(fast.a2.to_bits(), exact.a2.to_bits());
                }
            }
        }

        // Verify steady (both full-active and partial-identity bands), quiet-floor fallback,
        // non-finite inputs, and single-lane OUTPUT_GAIN / MID_FREQ automation match 1-frame
        // processing bit-for-bit.
        let base = CHANNEL_EQ_DEFINITION.default_state().unwrap();
        let partial = CHANNEL_EQ_DEFINITION
            .patch_parameter(&base, parameter::HIGH_PASS, ParameterValue::Bool(true))
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::MID_GAIN,
                    ParameterValue::Float(-4.0),
                )
            })
            .unwrap();
        let full = CHANNEL_EQ_DEFINITION
            .patch_parameter(&partial, parameter::LOW_GAIN, ParameterValue::Float(3.0))
            .and_then(|s| {
                CHANNEL_EQ_DEFINITION.patch_parameter(
                    &s,
                    parameter::HIGH_GAIN,
                    ParameterValue::Float(2.0),
                )
            })
            .unwrap();

        for state in [partial, full] {
            let prep = ChannelEqDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
            let mut block_rt =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut scalar_rt =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let blocks: Vec<Vec<StereoFrame>> = vec![
                (0..131)
                    .map(|i| {
                        [
                            (i as f32 * 0.13).sin() * 0.45,
                            (i as f32 * 0.19).cos() * 0.4,
                        ]
                    })
                    .collect(),
                vec![[1.0e-34_f32, -1.0e-34_f32]; 70],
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
                    assert_eq!(fa[0].to_bits(), fb[0].to_bits(), "idx={idx} L");
                    assert_eq!(fa[1].to_bits(), fb[1].to_bits(), "idx={idx} R");
                }
            }
        }
    }
}
