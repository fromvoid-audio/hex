//! Original stereo digital sample-rate reducer and bitcrusher (`hex.redux`) for
//! the registered native host (`#2685`).
//!
//! # Signal Path
//! 1. Optional pre-filter anti-aliasing 2nd-order Butterworth low-pass tracking
//!    `0.45 * min(rate, sample_rate)` (5 ms crossfade when toggled).
//! 2. Fractional sample-and-hold clock downsampler (`20..40000 Hz`) with
//!    deterministic seeded per-channel clock jitter (`0..1`).
//! 3. Continuous bit-depth quantizer (`1..16` bits) with adjustable companding
//!    `shape` (`0` = uniform mid-tread staircase, `1` = mu-law-style soft
//!    companding that preserves low-level detail).
//! 4. Optional post-filter reconstruction low-pass tracking
//!    `0.45 * min(rate, sample_rate)` to smooth staircase imaging.
//! 5. Smooth `dry/wet` mix.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 7 little-endian 32-bit words (28 bytes) in
//!   descriptor order (`rate`, `jitter`, `bits`, `shape`, `pre_filter`,
//!   `post_filter`, `dry_wet`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{BiquadCoefficients, OnePoleSmoother, flush_quiet};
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

pub const REDUX_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.redux");
pub const REDUX_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 7;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const SMOOTHING_MS: f64 = 5.0;
const JITTER_SEEDS: [u32; 2] = [0x243f_6a88, 0x85a3_08d3];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const RATE: ParameterId = ParameterId::from_static(1);
    pub const JITTER: ParameterId = ParameterId::from_static(2);
    pub const BITS: ParameterId = ParameterId::from_static(3);
    pub const SHAPE: ParameterId = ParameterId::from_static(4);
    pub const PRE_FILTER: ParameterId = ParameterId::from_static(5);
    pub const POST_FILTER: ParameterId = ParameterId::from_static(6);
    pub const DRY_WET: ParameterId = ParameterId::from_static(7);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    rate_hz: f32,
    jitter: f32,
    bits: f32,
    shape: f32,
    pre_filter: bool,
    post_filter: bool,
    dry_wet: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            rate_hz: 40_000.0,
            jitter: 0.0,
            bits: 16.0,
            shape: 0.0,
            pre_filter: false,
            post_filter: false,
            dry_wet: 1.0,
        }
    }
}

const SCALAR_SEMANTICS: ParameterSemantics = ParameterSemantics {
    smoothing: ParameterSmoothing::DeviceManaged,
    modulation: ParameterModulation::SampleRate,
    ..crate::parameter_binding::SCALAR_ENVELOPE
};

const RATE_SEMANTICS: ParameterSemantics = ParameterSemantics {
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
            parameter::RATE,
            "rate",
            20.0,
            40_000.0,
            40_000.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        RATE_SEMANTICS,
        |s| s.rate_hz,
        |s, v| s.rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::JITTER,
            "jitter",
            0.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.jitter,
        |s, v| s.jitter = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::BITS,
            "bits",
            1.0,
            16.0,
            16.0,
            Some("bit"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.bits,
        |s, v| s.bits = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::SHAPE,
            "shape",
            0.0,
            1.0,
            0.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.shape,
        |s, v| s.shape = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::PRE_FILTER, "pre filter", false),
        BOOL_SEMANTICS,
        |s| s.pre_filter,
        |s, v| s.pre_filter = v,
    ),
    crate::parameter_binding::Binding::boolean(
        bool_desc(parameter::POST_FILTER, "post filter", false),
        BOOL_SEMANTICS,
        |s| s.post_filter,
        |s, v| s.post_filter = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DRY_WET,
            "dry/wet",
            0.0,
            1.0,
            1.0,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.dry_wet,
        |s, v| s.dry_wet = v,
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
    if state.type_id() != REDUX_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != REDUX_STATE_VERSION {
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
        rate_hz: f32::from_bits(words[0]),
        jitter: f32::from_bits(words[1]),
        bits: f32::from_bits(words[2]),
        shape: f32::from_bits(words[3]),
        pre_filter: decode_bool_word(words[4])?,
        post_filter: decode_bool_word(words[5])?,
        dry_wet: f32::from_bits(words[6]),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.rate_hz.to_bits(),
        settings.jitter.to_bits(),
        settings.bits.to_bits(),
        settings.shape.to_bits(),
        u32::from(settings.pre_filter),
        u32::from(settings.post_filter),
        settings.dry_wet.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(REDUX_TYPE_ID, REDUX_STATE_VERSION, bytes)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct ReduxDefinition;
pub static REDUX_DEFINITION: ReduxDefinition = ReduxDefinition;

impl NativeDeviceMetadata for ReduxDefinition {
    fn type_id(&self) -> DeviceTypeId {
        REDUX_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("redux")
    }
    fn state_version(&self) -> u32 {
        REDUX_STATE_VERSION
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

fn tracking_low_pass(rate_hz: f64, sample_rate: u32) -> BiquadCoefficients {
    let sr = f64::from(sample_rate);
    let cutoff = (0.45 * rate_hz.min(sr)).clamp(20.0, sr * 0.45);
    BiquadCoefficients::butterworth_low_pass(cutoff, sr).unwrap_or(BiquadCoefficients::IDENTITY)
}

/// Precomputed derived constants for `bits` (`1..=16`) and mu-law companding `shape`.
///
/// Recomputed only on prepare, reset, history copy, or while `bits`/`shape` smoothers move.
#[derive(Clone, Copy, Debug)]
struct QuantizerParams {
    bypass_quantize: bool,
    levels: f64,
    inv_levels: f64,
    use_compand: bool,
    mu: f64,
    ln_1p_mu: f64,
    inv_ln_1p_mu: f64,
    inv_mu: f64,
}

impl QuantizerParams {
    fn from_bits_shape(bits: f64, shape: f64) -> Self {
        if bits >= 16.0 {
            return Self {
                bypass_quantize: true,
                levels: 32_768.0,
                inv_levels: 1.0 / 32_768.0,
                use_compand: false,
                mu: 0.0,
                ln_1p_mu: 0.0,
                inv_ln_1p_mu: 0.0,
                inv_mu: 0.0,
            };
        }
        let levels = 2.0_f64.powf((bits - 1.0).clamp(0.0, 15.0));
        let inv_levels = 1.0 / levels;
        let mu = 15.0 * shape.clamp(0.0, 1.0);
        if mu <= 1.0e-6 {
            Self {
                bypass_quantize: false,
                levels,
                inv_levels,
                use_compand: false,
                mu: 0.0,
                ln_1p_mu: 0.0,
                inv_ln_1p_mu: 0.0,
                inv_mu: 0.0,
            }
        } else {
            let ln_1p_mu = mu.ln_1p();
            Self {
                bypass_quantize: false,
                levels,
                inv_levels,
                use_compand: true,
                mu,
                ln_1p_mu,
                inv_ln_1p_mu: 1.0 / ln_1p_mu,
                inv_mu: 1.0 / mu,
            }
        }
    }

    #[inline]
    fn quantize(&self, sample: f64) -> f64 {
        if self.bypass_quantize {
            return sample;
        }
        if !self.use_compand {
            (sample * self.levels).round() * self.inv_levels
        } else {
            let sign = sample.signum();
            let mag = sample.abs().min(1.0);
            let compressed = (self.mu * mag).ln_1p() * self.inv_ln_1p_mu;
            let stepped = (compressed * self.levels).round() * self.inv_levels;
            let expanded = (stepped * self.ln_1p_mu).exp_m1() * self.inv_mu;
            sign * expanded
        }
    }
}

impl ReduxDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedRedux, DeviceContractError> {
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
        let filter = tracking_low_pass(f64::from(settings.rate_hz), sample_rate);
        let quantizer =
            QuantizerParams::from_bits_shape(f64::from(settings.bits), f64::from(settings.shape));
        Ok(PreparedRedux {
            settings,
            sample_rate,
            admitted,
            rate: make_smoother(f64::from(settings.rate_hz))?,
            jitter: make_smoother(f64::from(settings.jitter))?,
            bits: make_smoother(f64::from(settings.bits))?,
            shape: make_smoother(f64::from(settings.shape))?,
            pre_mix: make_smoother(if settings.pre_filter { 1.0 } else { 0.0 })?,
            post_mix: make_smoother(if settings.post_filter { 1.0 } else { 0.0 })?,
            dry_wet: make_smoother(f64::from(settings.dry_wet))?,
            filter,
            quantizer,
            silence_frames: sample_rate / 2,
        })
    }
}

impl NativeDeviceDefinition for ReduxDefinition {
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
pub struct PreparedRedux {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    rate: OnePoleSmoother,
    jitter: OnePoleSmoother,
    bits: OnePoleSmoother,
    shape: OnePoleSmoother,
    pre_mix: OnePoleSmoother,
    post_mix: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    filter: BiquadCoefficients,
    quantizer: QuantizerParams,
    silence_frames: u32,
}

impl PreparedRedux {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedRedux {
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
        size_of::<ReduxRuntime>()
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

impl crate::inline_owned::InlinePreparedProcessor for PreparedRedux {
    type Runtime = ReduxRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        ReduxRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            rate: self.rate,
            jitter: self.jitter,
            bits: self.bits,
            shape: self.shape,
            pre_mix: self.pre_mix,
            post_mix: self.post_mix,
            dry_wet: self.dry_wet,
            filter: self.filter,
            quantizer: self.quantizer,
            rate_ratio: (self.rate.value() / f64::from(self.sample_rate)).clamp(1.0e-5, 1.0),
            channels: [
                ChannelState::new(JITTER_SEEDS[0]),
                ChannelState::new(JITTER_SEEDS[1]),
            ],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChannelState {
    pre_lpf: [f64; 2],
    post_lpf: [f64; 2],
    phase: f64,
    threshold: f64,
    held: f64,
    rng: u32,
    seed: u32,
}

impl ChannelState {
    const fn new(seed: u32) -> Self {
        Self {
            pre_lpf: [0.0; 2],
            post_lpf: [0.0; 2],
            phase: 1.0,
            threshold: 1.0,
            held: 0.0,
            rng: seed,
            seed,
        }
    }

    fn is_clear(&self) -> bool {
        *self == Self::new(self.seed)
    }

    fn next_bipolar(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn process(
        &mut self,
        input: f64,
        filter: &BiquadCoefficients,
        rate_ratio: f64,
        jitter: f64,
        quantizer: &QuantizerParams,
        pre_mix: f64,
        post_mix: f64,
        cached_crushed: &mut Option<f64>,
        can_use_cache: bool,
    ) -> f64 {
        let pre_filtered = filter.process_tdf2_paired_flush(input, &mut self.pre_lpf);
        let pre = input + (pre_filtered - input) * pre_mix;

        let held_updated = if rate_ratio >= 1.0 && jitter <= 1.0e-6 {
            self.held = pre;
            self.phase = 1.0;
            self.threshold = 1.0;
            true
        } else {
            let mut updated = false;
            if self.phase >= self.threshold {
                self.phase -= self.threshold;
                if self.phase >= 1.0 {
                    self.phase = self.phase.fract();
                }
                self.held = pre;
                let jitter_offset = if jitter > 1.0e-6 {
                    self.next_bipolar() * 0.5 * jitter
                } else {
                    0.0
                };
                self.threshold = (1.0 + jitter_offset).clamp(0.25, 1.75);
                updated = true;
            }
            self.phase += rate_ratio;
            updated
        };

        let crushed = if !held_updated && can_use_cache {
            if let Some(cached) = *cached_crushed {
                cached
            } else {
                let c = quantizer.quantize(self.held);
                *cached_crushed = Some(c);
                c
            }
        } else {
            let c = quantizer.quantize(self.held);
            if can_use_cache {
                *cached_crushed = Some(c);
            }
            c
        };
        let post_filtered = filter.process_tdf2_paired_flush(crushed, &mut self.post_lpf);
        flush_quiet(crushed + (post_filtered - crushed) * post_mix)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ReduxRuntime {
    base: PreparedRedux,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    rate: OnePoleSmoother,
    jitter: OnePoleSmoother,
    bits: OnePoleSmoother,
    shape: OnePoleSmoother,
    pre_mix: OnePoleSmoother,
    post_mix: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    filter: BiquadCoefficients,
    quantizer: QuantizerParams,
    rate_ratio: f64,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl ReduxRuntime {
    fn clear_history(&mut self) {
        self.channels = [
            ChannelState::new(JITTER_SEEDS[0]),
            ChannelState::new(JITTER_SEEDS[1]),
        ];
        self.history_clear = true;
    }

    fn apply_targets(&mut self, settings: Settings) {
        self.rate.set_target(f64::from(settings.rate_hz));
        self.jitter.set_target(f64::from(settings.jitter));
        self.bits.set_target(f64::from(settings.bits));
        self.shape.set_target(f64::from(settings.shape));
        self.pre_mix
            .set_target(if settings.pre_filter { 1.0 } else { 0.0 });
        self.post_mix
            .set_target(if settings.post_filter { 1.0 } else { 0.0 });
        self.dry_wet.set_target(f64::from(settings.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.rate.set_target(f64::from(settings.rate_hz)),
            1 => self.jitter.set_target(f64::from(settings.jitter)),
            2 => self.bits.set_target(f64::from(settings.bits)),
            3 => self.shape.set_target(f64::from(settings.shape)),
            4 => self
                .pre_mix
                .set_target(if settings.pre_filter { 1.0 } else { 0.0 }),
            5 => self
                .post_mix
                .set_target(if settings.post_filter { 1.0 } else { 0.0 }),
            _ => self.dry_wet.set_target(f64::from(settings.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.rate.is_settled()
            && self.jitter.is_settled()
            && self.bits.is_settled()
            && self.shape.is_settled()
            && self.pre_mix.is_settled()
            && self.post_mix.is_settled()
            && self.dry_wet.is_settled()
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn process_frame_params(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        filter: &BiquadCoefficients,
        quantizer: &QuantizerParams,
        rate_ratio: f64,
        jitter: f64,
        pre_mix: f64,
        post_mix: f64,
        wet_mix: f64,
        cached_crushed: &mut [Option<f64>; 2],
        can_use_cache: bool,
    ) {
        let mut sample = *frame;
        if !sample.iter().all(|s| s.is_finite()) {
            sample = [0.0; 2];
        }
        if sample == [0.0; 2] {
            let limit = self.base.silence_frames;
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                if !self.history_clear {
                    self.clear_history();
                    *cached_crushed = [None, None];
                }
                if !bypassed {
                    *frame = sample;
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        self.history_clear = false;

        let dry0 = f64::from(sample[0]);
        let dry1 = f64::from(sample[1]);
        let wet0 = self.channels[0].process(
            dry0,
            filter,
            rate_ratio,
            jitter,
            quantizer,
            pre_mix,
            post_mix,
            &mut cached_crushed[0],
            can_use_cache,
        );
        let wet1 = self.channels[1].process(
            dry1,
            filter,
            rate_ratio,
            jitter,
            quantizer,
            pre_mix,
            post_mix,
            &mut cached_crushed[1],
            can_use_cache,
        );
        if !bypassed {
            if wet_mix == 0.0 {
                *frame = [dry0 as f32, dry1 as f32];
            } else {
                *frame = [
                    (dry0 + (wet0 - dry0) * wet_mix) as f32,
                    (dry1 + (wet1 - dry1) * wet_mix) as f32,
                ];
            }
        }
    }

    fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        cached_crushed: &mut [Option<f64>; 2],
    ) {
        let rate_moving = !self.rate.is_settled();
        let rate_hz = self.rate.advance();
        if rate_moving {
            self.filter = tracking_low_pass(rate_hz, self.base.sample_rate);
            self.rate_ratio = (rate_hz / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        }
        let jitter = self.jitter.advance();
        let quantizer_moving = !self.bits.is_settled() || !self.shape.is_settled();
        let bits = self.bits.advance();
        let shape = self.shape.advance();
        if quantizer_moving {
            self.quantizer = QuantizerParams::from_bits_shape(bits, shape);
            *cached_crushed = [None, None];
        }
        let pre_mix = self.pre_mix.advance();
        let post_mix = self.post_mix.advance();
        let wet_mix = self.dry_wet.advance();
        let rate_ratio = self.rate_ratio;
        let filter = self.filter;
        let quantizer = self.quantizer;
        self.process_frame_params(
            frame,
            bypassed,
            &filter,
            &quantizer,
            rate_ratio,
            jitter,
            pre_mix,
            post_mix,
            wet_mix,
            cached_crushed,
            !quantizer_moving,
        );
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let mut cached_crushed = [None, None];
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed, &mut cached_crushed);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let filter = self.filter;
        let quantizer = self.quantizer;
        let rate_ratio = self.rate_ratio;
        let jitter = self.jitter.value();
        let pre_mix = self.pre_mix.value();
        let post_mix = self.post_mix.value();
        let wet_mix = self.dry_wet.value();
        for frame in frames {
            self.process_frame_params(
                frame,
                bypassed,
                &filter,
                &quantizer,
                rate_ratio,
                jitter,
                pre_mix,
                post_mix,
                wet_mix,
                &mut cached_crushed,
                true,
            );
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
            let mut cached_crushed = [None, None];
            if let Some(next) = self.controls.sample_single_varying(
                &BINDINGS,
                &mut resolved,
                varying_slot,
                first,
            )? {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(&mut frames[0], bypassed, &mut cached_crushed);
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
                self.process_frame(frame, bypassed, &mut cached_crushed);
            }
            return Ok(());
        }
        let mut cached_crushed = [None, None];
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .controls
                .sample(&BINDINGS, &mut resolved, values, offset)?
            {
                self.apply_targets(next.effective());
                self.controls.install(next);
            }
            self.process_frame(frame, bypassed, &mut cached_crushed);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for ReduxRuntime {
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
        self.rate = self.base.rate;
        self.jitter = self.base.jitter;
        self.bits = self.base.bits;
        self.shape = self.base.shape;
        self.pre_mix = self.base.pre_mix;
        self.post_mix = self.base.post_mix;
        self.dry_wet = self.base.dry_wet;
        self.filter = self.base.filter;
        self.quantizer = self.base.quantizer;
        self.rate_ratio = (self.rate.value() / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        self.clear_history();
        self.silent_frames = 0;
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
        self.rate.inherit_value(&previous.rate);
        self.jitter.inherit_value(&previous.jitter);
        self.bits.inherit_value(&previous.bits);
        self.shape.inherit_value(&previous.shape);
        self.pre_mix.inherit_value(&previous.pre_mix);
        self.post_mix.inherit_value(&previous.post_mix);
        self.dry_wet.inherit_value(&previous.dry_wet);
        self.filter = tracking_low_pass(self.rate.value(), self.base.sample_rate);
        self.quantizer = QuantizerParams::from_bits_shape(self.bits.value(), self.shape.value());
        self.rate_ratio = (self.rate.value() / f64::from(self.base.sample_rate)).clamp(1.0e-5, 1.0);
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.rate.set_target(previous.rate.target());
            self.jitter.set_target(previous.jitter.target());
            self.bits.set_target(previous.bits.target());
            self.shape.set_target(previous.shape.target());
            self.pre_mix.set_target(previous.pre_mix.target());
            self.post_mix.set_target(previous.post_mix.target());
            self.dry_wet.set_target(previous.dry_wet.target());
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

    #[test]
    fn sample_rate_reduction_holds_exact_staircase_and_bit_quantization_reduces_levels() {
        // 48 kHz -> 6 kHz holds every 8 samples cleanly.
        let base = REDUX_DEFINITION.default_state().unwrap();
        let downsampled = REDUX_DEFINITION
            .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
            .unwrap();
        let prepared = ReduxDefinition::prepare_owned(&downsampled, 48_000, &[]).unwrap();
        let mut runtime =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared);
        let mut frames: Vec<StereoFrame> = (0..32).map(|i| [(i as f32) / 32.0; 2]).collect();
        runtime.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        for chunk in frames.chunks_exact(8) {
            let first = chunk[0][0];
            for sample in chunk {
                assert_eq!(sample[0], first, "8-sample hold staircase must stay flat");
            }
        }

        // 3-bit quantization produces at most 9 distinct values on [-1, 1] ramp.
        let crushed = REDUX_DEFINITION
            .patch_parameter(&base, parameter::BITS, ParameterValue::Float(3.0))
            .unwrap();
        let prepared_bits = ReduxDefinition::prepare_owned(&crushed, 48_000, &[]).unwrap();
        let mut rt_bits =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prepared_bits);
        let mut ramp: Vec<StereoFrame> = (0..401)
            .map(|i| {
                let x = -1.0 + 2.0 * (i as f32) / 400.0;
                [x, x]
            })
            .collect();
        rt_bits.process_block(&mut ramp, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut distinct: Vec<i32> = ramp
            .iter()
            .map(|f| (f[0] * 1_000.0).round() as i32)
            .collect();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(distinct.len(), 9, "3-bit mid-tread quantizer has 9 levels");
    }

    #[test]
    fn post_filter_smooths_staircase_and_jitter_is_block_partition_invariant() {
        let base = REDUX_DEFINITION.default_state().unwrap();
        let raw_state = REDUX_DEFINITION
            .patch_parameter(&base, parameter::RATE, ParameterValue::Float(3_000.0))
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::JITTER, ParameterValue::Float(0.6))
            })
            .unwrap();
        let filtered_state = REDUX_DEFINITION
            .patch_parameter(
                &raw_state,
                parameter::POST_FILTER,
                ParameterValue::Bool(true),
            )
            .unwrap();

        let input: Vec<StereoFrame> = (0..1_024)
            .map(|i| {
                let x = (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32;
                [x, x]
            })
            .collect();

        // Measure high-frequency step energy (RMS of first difference).
        let hf_step_rms = |state: &NativeDeviceState| -> f64 {
            let prep = ReduxDefinition::prepare_owned(state, 48_000, &[]).unwrap();
            let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut buf = input.clone();
            rt.process_block(&mut buf, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            let sum_sq: f64 = buf
                .windows(2)
                .map(|w| {
                    let d = f64::from(w[1][0] - w[0][0]);
                    d * d
                })
                .sum();
            (sum_sq / buf.len() as f64).sqrt()
        };
        let raw_rough = hf_step_rms(&raw_state);
        let filtered_rough = hf_step_rms(&filtered_state);
        assert!(
            filtered_rough < raw_rough * 0.5,
            "post-filter must reduce staircase step energy by > 2x ({filtered_rough:.5} vs {raw_rough:.5})"
        );

        // Partition invariance with jitter enabled!
        let prep = ReduxDefinition::prepare_owned(&raw_state, 48_000, &[]).unwrap();
        let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 3, 13, 64, 191, 752] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked);

        // Finite tail & malformed state refusal.
        let mut silence = vec![[0.0f32; 2]; 25_000];
        single.process_block(&mut silence, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(single.is_quiescent());
        assert!(
            decode(&NativeDeviceState::new(REDUX_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap())
                .is_err()
        );
        assert!(decode(&NativeDeviceState::new(REDUX_TYPE_ID, 1, vec![0; 4]).unwrap()).is_err());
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
    fn companded_quantizer_matches_reference_and_is_partition_invariant() {
        let reference = |sample: f64, bits: f64, shape: f64| -> f64 {
            if bits >= 16.0 {
                return sample;
            }
            let levels = 2.0_f64.powf((bits - 1.0).clamp(0.0, 15.0));
            let mu = 15.0 * shape.clamp(0.0, 1.0);
            if mu <= 1.0e-6 {
                (sample * levels).round() / levels
            } else {
                let sign = sample.signum();
                let mag = sample.abs().min(1.0);
                let compressed = (1.0 + mu * mag).ln() / (1.0 + mu).ln();
                let stepped = (compressed * levels).round() / levels;
                let expanded = ((1.0 + mu).powf(stepped) - 1.0) / mu;
                sign * expanded
            }
        };

        for bits in [2.0, 4.5, 8.0, 12.0, 16.0] {
            for shape in [0.0, 0.25, 0.75, 1.0] {
                let q = QuantizerParams::from_bits_shape(bits, shape);
                for i in -100..=100 {
                    let s = i as f64 / 100.0;
                    let got = q.quantize(s);
                    let want = reference(s, bits, shape);
                    assert!(
                        (got - want).abs() <= 1.0e-12,
                        "bits={bits} shape={shape} s={s}: got={got} want={want}"
                    );
                }
            }
        }

        // Partition invariance with companding + downsampling + jitter (exercises held-sample cache).
        let base = REDUX_DEFINITION.default_state().unwrap();
        let state = REDUX_DEFINITION
            .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::BITS, ParameterValue::Float(6.0))
            })
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::SHAPE, ParameterValue::Float(0.75))
            })
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::JITTER, ParameterValue::Float(0.4))
            })
            .unwrap();
        let prep = ReduxDefinition::prepare_owned(&state, 48_000, &[]).unwrap();
        let input: Vec<StereoFrame> = (0..512)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.7,
                    (i as f32 * 0.17).cos() * 0.65,
                ]
            })
            .collect();
        let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 3, 7, 17, 64, 191, 229] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked);
    }

    #[test]
    fn automation_fast_paths_bypass_silence_wakeup_and_history_copy() {
        let base = REDUX_DEFINITION.default_state().unwrap();
        let state = REDUX_DEFINITION
            .patch_parameter(&base, parameter::RATE, ParameterValue::Float(6_000.0))
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::BITS, ParameterValue::Float(6.0))
            })
            .and_then(|s| {
                REDUX_DEFINITION.patch_parameter(&s, parameter::SHAPE, ParameterValue::Float(0.75))
            })
            .unwrap();
        let params = [parameter::BITS, parameter::DRY_WET];
        let prep = ReduxDefinition::prepare_owned(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.5,
                    (i as f32 * 0.19).cos() * 0.45,
                ]
            })
            .collect();

        // 1. Constant-block fast path vs scalar fallback (bit-identical).
        let const_fast = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(5.0)); input.len()],
                vec![Some(ParameterValue::Float(0.75)); input.len()],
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

        // 2. Single-varying-lane on DRY_WET (quantizer fixed) and on BITS (quantizer moving).
        for vary_bits in [false, true] {
            let varying = TestAutomation {
                ids: params.to_vec(),
                values: if vary_bits {
                    vec![
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(3.0 + 8.0 * i as f32 / 128.0)))
                            .collect(),
                        vec![Some(ParameterValue::Float(0.8)); input.len()],
                    ]
                } else {
                    vec![
                        vec![Some(ParameterValue::Float(6.0)); input.len()],
                        (0..input.len())
                            .map(|i| Some(ParameterValue::Float(0.2 + 0.6 * i as f32 / 128.0)))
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
            assert_eq!(out_single, out_ref, "vary_bits={vary_bits}");
        }

        // 3. Bypass preserves input bit-identically.
        let mut bypassed = input.clone();
        rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(bypassed, input);

        // 4. Quiescence via silence, repeated silent blocks, wake-up, and copy_history_from.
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
}
