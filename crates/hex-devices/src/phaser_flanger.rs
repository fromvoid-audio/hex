//! Original stereo Phaser-Flanger-Doubler (`hex.phaser_flanger`) for the
//! registered native host (`#2684`).
//!
//! # Modes
//! - `phaser`: 2–12 cascaded 1st-order bilinear all-pass stages per channel
//!   with LFO-swept pole frequency and soft-clipped bipolar feedback. Blending
//!   with dry creates deep harmonic notches.
//! - `flanger`: Short cubic-Hermite interpolated delay line (`0.1..20 ms`) with
//!   LFO sweep and soft-clipped bipolar feedback for classic metallic comb
//!   filtering.
//! - `doubler`: Modulated stereo doubling delay (`delay + 10 ms`, bounded to
//!   inline ring capacity) with stereo LFO phase offset and feedback bypassed.
//!
//! # Saved-State Compatibility
//! - **Version 1 (current)**: 10 little-endian 32-bit words (40 bytes) in
//!   descriptor order (`mode`, `notches`, `center_freq`, `delay_ms`,
//!   `feedback`, `lfo_rate`, `lfo_amount`, `lfo_shape`, `lfo_phase`,
//!   `dry_wet`).
//! - Newer (`> 1`), zero, or malformed payloads are refused explicitly without
//!   mutating or discarding project data.

use hex_dsp::{OnePoleSmoother, flush_quiet};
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

pub const PHASER_FLANGER_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.phaser_flanger");
pub const PHASER_FLANGER_STATE_VERSION: u32 = 1;
const STATE_WORDS: usize = 10;
const STATE_BYTES: usize = STATE_WORDS * size_of::<u32>();
const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const SMOOTHING_MS: f64 = 5.0;
const MAX_ALLPASS_STAGES: usize = 12;
const DELAY_RING_LEN: usize = 4_096;
const DELAY_RING_MASK: usize = DELAY_RING_LEN - 1;
const SH_SEEDS: [u32; 2] = [0x3c6e_f372, 0xa54f_f53a];

pub const MODES: &[&str] = &["phaser", "flanger", "doubler"];
pub const NOTCH_CHOICES: &[&str] = &["2", "4", "6", "8", "10", "12"];
pub const LFO_SHAPES: &[&str] = &["sine", "triangle", "saw up", "saw down", "s&h"];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const MODE: ParameterId = ParameterId::from_static(1);
    pub const NOTCHES: ParameterId = ParameterId::from_static(2);
    pub const CENTER_FREQ: ParameterId = ParameterId::from_static(3);
    pub const DELAY_MS: ParameterId = ParameterId::from_static(4);
    pub const FEEDBACK: ParameterId = ParameterId::from_static(5);
    pub const LFO_RATE: ParameterId = ParameterId::from_static(6);
    pub const LFO_AMOUNT: ParameterId = ParameterId::from_static(7);
    pub const LFO_SHAPE: ParameterId = ParameterId::from_static(8);
    pub const LFO_PHASE: ParameterId = ParameterId::from_static(9);
    pub const DRY_WET: ParameterId = ParameterId::from_static(10);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    mode: u32,
    notches: u32,
    center_freq_hz: f32,
    delay_ms: f32,
    feedback: f32,
    lfo_rate_hz: f32,
    lfo_amount: f32,
    lfo_shape: u32,
    lfo_phase_deg: f32,
    dry_wet: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: 0,
            notches: 2, // 6 stages
            center_freq_hz: 800.0,
            delay_ms: 2.5,
            feedback: 0.35,
            lfo_rate_hz: 0.5,
            lfo_amount: 0.5,
            lfo_shape: 0,
            lfo_phase_deg: 90.0,
            dry_wet: 0.5,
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
        label,
        kind: ParameterKind::Float { min, max, unit },
        default: ParameterValue::Float(default),
        presentation,
    }
}

const BINDINGS: [crate::parameter_binding::Binding<Settings>; STATE_WORDS] = [
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::MODE,
            label: "mode",
            kind: ParameterKind::Choice { labels: MODES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.mode,
        |s, v| {
            if (v as usize) < MODES.len() {
                s.mode = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::NOTCHES,
            label: "notches",
            kind: ParameterKind::Choice {
                labels: NOTCH_CHOICES,
            },
            default: ParameterValue::Choice(2),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.notches,
        |s, v| {
            if (v as usize) < NOTCH_CHOICES.len() {
                s.notches = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::CENTER_FREQ,
            "center freq",
            50.0,
            12_000.0,
            800.0,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.center_freq_hz,
        |s, v| s.center_freq_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DELAY_MS,
            "delay",
            0.1,
            20.0,
            2.5,
            Some("ms"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.delay_ms,
        |s, v| s.delay_ms = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::FEEDBACK,
            "feedback",
            -0.95,
            0.95,
            0.35,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.feedback,
        |s, v| s.feedback = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_RATE,
            "lfo rate",
            0.02,
            20.0,
            0.5,
            Some("hz"),
            ParameterPresentation::Logarithmic,
        ),
        LOG_SEMANTICS,
        |s| s.lfo_rate_hz,
        |s, v| s.lfo_rate_hz = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_AMOUNT,
            "lfo amount",
            0.0,
            1.0,
            0.5,
            None,
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.lfo_amount,
        |s, v| s.lfo_amount = v,
    ),
    crate::parameter_binding::Binding::choice(
        ParameterDescriptor {
            id: parameter::LFO_SHAPE,
            label: "lfo shape",
            kind: ParameterKind::Choice { labels: LFO_SHAPES },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        CHOICE_SEMANTICS,
        |s| s.lfo_shape,
        |s, v| {
            if (v as usize) < LFO_SHAPES.len() {
                s.lfo_shape = v;
                Ok(())
            } else {
                Err(DeviceContractError::InvalidParameterValue)
            }
        },
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::LFO_PHASE,
            "lfo phase",
            0.0,
            180.0,
            90.0,
            Some("deg"),
            ParameterPresentation::Linear,
        ),
        SCALAR_SEMANTICS,
        |s| s.lfo_phase_deg,
        |s, v| s.lfo_phase_deg = v,
    ),
    crate::parameter_binding::Binding::float(
        float_desc(
            parameter::DRY_WET,
            "dry/wet",
            0.0,
            1.0,
            0.5,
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

fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != PHASER_FLANGER_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != PHASER_FLANGER_STATE_VERSION {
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
        mode: words[0],
        notches: words[1],
        center_freq_hz: f32::from_bits(words[2]),
        delay_ms: f32::from_bits(words[3]),
        feedback: f32::from_bits(words[4]),
        lfo_rate_hz: f32::from_bits(words[5]),
        lfo_amount: f32::from_bits(words[6]),
        lfo_shape: words[7],
        lfo_phase_deg: f32::from_bits(words[8]),
        dry_wet: f32::from_bits(words[9]),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let words = [
        settings.mode,
        settings.notches,
        settings.center_freq_hz.to_bits(),
        settings.delay_ms.to_bits(),
        settings.feedback.to_bits(),
        settings.lfo_rate_hz.to_bits(),
        settings.lfo_amount.to_bits(),
        settings.lfo_shape,
        settings.lfo_phase_deg.to_bits(),
        settings.dry_wet.to_bits(),
    ];
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, PHASER_FLANGER_STATE_VERSION, bytes)
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter)
        .is_ok_and(crate::parameter_binding::Binding::declares_arrangement_automation)
}

pub struct PhaserFlangerDefinition;
pub static PHASER_FLANGER_DEFINITION: PhaserFlangerDefinition = PhaserFlangerDefinition;

impl NativeDeviceMetadata for PhaserFlangerDefinition {
    fn type_id(&self) -> DeviceTypeId {
        PHASER_FLANGER_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("phaser-flanger")
    }
    fn state_version(&self) -> u32 {
        PHASER_FLANGER_STATE_VERSION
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

impl PhaserFlangerDefinition {
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedPhaserFlanger, DeviceContractError> {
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
        Ok(PreparedPhaserFlanger {
            settings,
            sample_rate,
            admitted,
            center_freq: make_smoother(f64::from(settings.center_freq_hz))?,
            delay_ms: make_smoother(f64::from(settings.delay_ms))?,
            feedback: make_smoother(f64::from(settings.feedback))?,
            lfo_rate: make_smoother(f64::from(settings.lfo_rate_hz))?,
            lfo_amount: make_smoother(f64::from(settings.lfo_amount))?,
            lfo_phase: make_smoother(f64::from(settings.lfo_phase_deg))?,
            dry_wet: make_smoother(f64::from(settings.dry_wet))?,
            silence_frames: sample_rate.saturating_mul(2),
        })
    }
}

impl NativeDeviceDefinition for PhaserFlangerDefinition {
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
pub struct PreparedPhaserFlanger {
    settings: Settings,
    sample_rate: u32,
    admitted: [bool; STATE_WORDS],
    center_freq: OnePoleSmoother,
    delay_ms: OnePoleSmoother,
    feedback: OnePoleSmoother,
    lfo_rate: OnePoleSmoother,
    lfo_amount: OnePoleSmoother,
    lfo_phase: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    silence_frames: u32,
}

impl PreparedPhaserFlanger {
    fn supports(&self, parameter: ParameterId) -> bool {
        BINDINGS
            .iter()
            .position(|b| b.descriptor.id == parameter)
            .is_some_and(|index| self.admitted[index])
    }
}

impl PreparedNativeProcessor for PreparedPhaserFlanger {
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
        size_of::<PhaserFlangerRuntime>()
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

impl crate::inline_owned::InlinePreparedProcessor for PreparedPhaserFlanger {
    type Runtime = PhaserFlangerRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        let sr = f64::from(self.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let lfo_phase_cycles = self.lfo_phase.value() * (1.0 / 360.0);
        let (phase_offset_sin, phase_offset_cos) =
            (std::f64::consts::TAU * lfo_phase_cycles).sin_cos();
        PhaserFlangerRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            mode: self.settings.mode,
            notches: self.settings.notches,
            lfo_shape: self.settings.lfo_shape,
            center_freq: self.center_freq,
            delay_ms: self.delay_ms,
            feedback: self.feedback,
            lfo_rate: self.lfo_rate,
            lfo_amount: self.lfo_amount,
            lfo_phase: self.lfo_phase,
            dry_wet: self.dry_wet,
            lfo_inc: self.lfo_rate.value() / sr,
            lfo_phase_cycles,
            phase_offset_sin,
            phase_offset_cos,
            static_coeff: allpass_coeff_scaled(self.center_freq.value(), pi_over_sr, max_freq),
            lfo_cycle: 0.0,
            channels: [
                ChannelState::new(SH_SEEDS[0]),
                ChannelState::new(SH_SEEDS[1]),
            ],
            silent_frames: 0,
            history_clear: true,
        }
    }
}

/// First-order bilinear all-pass coefficient with `-90°` phase shift at `freq_hz`.
#[inline]
fn allpass_coeff_scaled(freq_hz: f64, pi_over_sr: f64, max_freq: f64) -> f64 {
    let clamped = freq_hz.clamp(20.0, max_freq);
    let tan_w = (clamped * pi_over_sr).tan();
    (tan_w - 1.0) / (tan_w + 1.0)
}

#[inline]
fn wrap_unit_phase(phase: f64) -> f64 {
    if (0.0..1.0).contains(&phase) {
        phase
    } else if (1.0..2.0).contains(&phase) {
        phase - 1.0
    } else {
        phase - phase.floor()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChannelState {
    allpass_z: [f64; MAX_ALLPASS_STAGES],
    feedback_sample: f64,
    ring: [f32; DELAY_RING_LEN],
    write_pos: usize,
    sh_value: f64,
    sh_last_phase: f64,
    rng: u32,
    seed: u32,
}

impl ChannelState {
    const fn new(seed: u32) -> Self {
        Self {
            allpass_z: [0.0; MAX_ALLPASS_STAGES],
            feedback_sample: 0.0,
            ring: [0.0; DELAY_RING_LEN],
            write_pos: 0,
            sh_value: 0.0,
            sh_last_phase: 1.0,
            rng: seed,
            seed,
        }
    }

    fn is_clear(&self) -> bool {
        self.write_pos == 0
            && self.feedback_sample == 0.0
            && self.allpass_z == [0.0; MAX_ALLPASS_STAGES]
            && self.rng == self.seed
            && self.ring.iter().all(|&s| s == 0.0)
    }

    fn next_sh(&mut self) -> f64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        f64::from(x) / 2_147_483_648.0 - 1.0
    }

    #[inline]
    fn advance_sh(&mut self, p: f64) -> f64 {
        if p < self.sh_last_phase {
            self.sh_value = self.next_sh();
        }
        self.sh_last_phase = p;
        self.sh_value
    }

    #[inline]
    fn eval_lfo_wrapped(&mut self, p: f64, shape: u32) -> f64 {
        let sh = self.advance_sh(p);
        match shape {
            0 => (std::f64::consts::TAU * p).sin(),
            1 => {
                if p < 0.25 {
                    4.0 * p
                } else if p < 0.75 {
                    2.0 - 4.0 * p
                } else {
                    4.0 * p - 4.0
                }
            }
            2 => 2.0 * p - 1.0,
            3 => 1.0 - 2.0 * p,
            _ => sh,
        }
    }

    #[inline]
    fn read_ring_hermite(&self, delay_frames: f64) -> f64 {
        let clamped = delay_frames.clamp(1.0, (DELAY_RING_LEN - 4) as f64);
        let int_delay = clamped as usize;
        let frac = clamped - int_delay as f64;
        let idx0 = self.write_pos.wrapping_sub(int_delay) & DELAY_RING_MASK;
        let idx1 = idx0.wrapping_sub(1) & DELAY_RING_MASK;
        let idx_m1 = idx0.wrapping_add(1) & DELAY_RING_MASK;
        let idx2 = idx1.wrapping_sub(1) & DELAY_RING_MASK;
        let ym1 = f64::from(self.ring[idx_m1]);
        let y0 = f64::from(self.ring[idx0]);
        let y1 = f64::from(self.ring[idx1]);
        let y2 = f64::from(self.ring[idx2]);
        let c0 = y0;
        let c1 = 0.5 * (y1 - ym1);
        let c2 = ym1 - 2.5 * y0 + 2.0 * y1 - 0.5 * y2;
        let c3 = 0.5 * (y2 - ym1) + 1.5 * (y0 - y1);
        flush_quiet(((c3 * frac + c2) * frac + c1) * frac + c0)
    }

    #[inline]
    fn process_phaser(&mut self, input: f64, stages: usize, coeff: f64, feedback: f64) -> f64 {
        let fb = if feedback.abs() > 1.0e-12 {
            (self.feedback_sample * feedback).tanh()
        } else {
            0.0
        };
        let mut x = input + fb;
        for z in &mut self.allpass_z[..stages] {
            let y = coeff * x + *z;
            *z = flush_quiet(x - coeff * y);
            x = y;
        }
        self.feedback_sample = flush_quiet(x.tanh());
        x
    }

    #[inline]
    fn process_delay_mode(&mut self, input: f64, delay_frames: f64, feedback: f64) -> f64 {
        let delayed = self.read_ring_hermite(delay_frames);
        let fb = if feedback.abs() > 1.0e-6 {
            (delayed * feedback).tanh()
        } else {
            0.0
        };
        let to_write = flush_quiet((input + fb).clamp(-4.0, 4.0));
        self.ring[self.write_pos] = to_write as f32;
        self.write_pos = (self.write_pos + 1) & DELAY_RING_MASK;
        delayed
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameParams {
    center_freq: f64,
    delay_ms: f64,
    feedback: f64,
    lfo_inc: f64,
    lfo_amount: f64,
    lfo_phase_cycles: f64,
    phase_offset_sin: f64,
    phase_offset_cos: f64,
    static_coeff: f64,
    wet_mix: f64,
    stages: usize,
    lfo_shape: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct PhaserFlangerRuntime {
    base: PreparedPhaserFlanger,
    controls: crate::parameter_binding::Controls<Settings, STATE_WORDS>,
    mode: u32,
    notches: u32,
    lfo_shape: u32,
    center_freq: OnePoleSmoother,
    delay_ms: OnePoleSmoother,
    feedback: OnePoleSmoother,
    lfo_rate: OnePoleSmoother,
    lfo_amount: OnePoleSmoother,
    lfo_phase: OnePoleSmoother,
    dry_wet: OnePoleSmoother,
    lfo_inc: f64,
    lfo_phase_cycles: f64,
    phase_offset_sin: f64,
    phase_offset_cos: f64,
    static_coeff: f64,
    lfo_cycle: f64,
    channels: [ChannelState; 2],
    silent_frames: u32,
    history_clear: bool,
}

impl crate::inline_owned::InlineRuntimeState for PhaserFlangerRuntime {
    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        let Self {
            base,
            controls,
            mode,
            notches,
            lfo_shape,
            center_freq,
            delay_ms,
            feedback,
            lfo_rate,
            lfo_amount,
            lfo_phase,
            dry_wet,
            lfo_inc,
            lfo_phase_cycles,
            phase_offset_sin,
            phase_offset_cos,
            static_coeff,
            lfo_cycle,
            channels,
            silent_frames,
            history_clear,
        } = source;
        let skip_ring = (self.history_clear && *history_clear)
            || (self.history_clear == *history_clear
                && self.mode == 0
                && *mode == 0
                && !self.controls.supports(&BINDINGS, parameter::MODE)
                && !controls.supports(&BINDINGS, parameter::MODE));
        self.base = *base;
        self.controls = *controls;
        self.mode = *mode;
        self.notches = *notches;
        self.lfo_shape = *lfo_shape;
        self.center_freq = *center_freq;
        self.delay_ms = *delay_ms;
        self.feedback = *feedback;
        self.lfo_rate = *lfo_rate;
        self.lfo_amount = *lfo_amount;
        self.lfo_phase = *lfo_phase;
        self.dry_wet = *dry_wet;
        self.lfo_inc = *lfo_inc;
        self.lfo_phase_cycles = *lfo_phase_cycles;
        self.phase_offset_sin = *phase_offset_sin;
        self.phase_offset_cos = *phase_offset_cos;
        self.static_coeff = *static_coeff;
        self.lfo_cycle = *lfo_cycle;
        if skip_ring {
            for (dst, src) in self.channels.iter_mut().zip(channels.iter()) {
                let ChannelState {
                    allpass_z,
                    feedback_sample,
                    ring: _,
                    write_pos,
                    sh_value,
                    sh_last_phase,
                    rng,
                    seed,
                } = src;
                dst.allpass_z = *allpass_z;
                dst.feedback_sample = *feedback_sample;
                dst.write_pos = *write_pos;
                dst.sh_value = *sh_value;
                dst.sh_last_phase = *sh_last_phase;
                dst.rng = *rng;
                dst.seed = *seed;
            }
        } else {
            self.channels = *channels;
        }
        self.silent_frames = *silent_frames;
        self.history_clear = *history_clear;
    }
}

impl PhaserFlangerRuntime {
    fn clear_history(&mut self) {
        self.lfo_cycle = 0.0;
        self.channels = [
            ChannelState::new(SH_SEEDS[0]),
            ChannelState::new(SH_SEEDS[1]),
        ];
        self.history_clear = true;
    }

    fn apply_targets(&mut self, settings: Settings) {
        self.mode = settings.mode;
        self.notches = settings.notches;
        self.lfo_shape = settings.lfo_shape;
        self.center_freq
            .set_target(f64::from(settings.center_freq_hz));
        self.delay_ms.set_target(f64::from(settings.delay_ms));
        self.feedback.set_target(f64::from(settings.feedback));
        self.lfo_rate.set_target(f64::from(settings.lfo_rate_hz));
        self.lfo_amount.set_target(f64::from(settings.lfo_amount));
        self.lfo_phase.set_target(f64::from(settings.lfo_phase_deg));
        self.dry_wet.set_target(f64::from(settings.dry_wet));
    }

    fn apply_single_target(&mut self, slot: usize, settings: Settings) {
        match slot {
            0 => self.mode = settings.mode,
            1 => self.notches = settings.notches,
            2 => self
                .center_freq
                .set_target(f64::from(settings.center_freq_hz)),
            3 => self.delay_ms.set_target(f64::from(settings.delay_ms)),
            4 => self.feedback.set_target(f64::from(settings.feedback)),
            5 => self.lfo_rate.set_target(f64::from(settings.lfo_rate_hz)),
            6 => self.lfo_amount.set_target(f64::from(settings.lfo_amount)),
            7 => self.lfo_shape = settings.lfo_shape,
            8 => self.lfo_phase.set_target(f64::from(settings.lfo_phase_deg)),
            _ => self.dry_wet.set_target(f64::from(settings.dry_wet)),
        }
    }

    fn all_smoothers_settled(&self) -> bool {
        self.center_freq.is_settled()
            && self.delay_ms.is_settled()
            && self.feedback.is_settled()
            && self.lfo_rate.is_settled()
            && self.lfo_amount.is_settled()
            && self.lfo_phase.is_settled()
            && self.dry_wet.is_settled()
    }

    #[inline(always)]
    fn eval_stereo_lfo(&mut self, base_phase: f64, p: &FrameParams) -> [f64; 2] {
        let p0 = wrap_unit_phase(base_phase);
        let p1 = wrap_unit_phase(base_phase + p.lfo_phase_cycles);
        if p.lfo_amount == 0.0 {
            self.channels[0].advance_sh(p0);
            self.channels[1].advance_sh(p1);
            return [0.0, 0.0];
        }
        if p.lfo_shape == 0 {
            self.channels[0].advance_sh(p0);
            self.channels[1].advance_sh(p1);
            if p.lfo_phase_cycles == 0.0 {
                let s0 = (std::f64::consts::TAU * p0).sin();
                return [s0, s0];
            }
            let (s0, c0) = (std::f64::consts::TAU * p0).sin_cos();
            let s1 = s0 * p.phase_offset_cos + c0 * p.phase_offset_sin;
            return [s0, s1];
        }
        if p.lfo_phase_cycles == 0.0 && p.lfo_shape < 4 {
            let v = self.channels[0].eval_lfo_wrapped(p0, p.lfo_shape);
            self.channels[1].advance_sh(p1);
            return [v, v];
        }
        [
            self.channels[0].eval_lfo_wrapped(p0, p.lfo_shape),
            self.channels[1].eval_lfo_wrapped(p1, p.lfo_shape),
        ]
    }

    #[inline(always)]
    fn process_frame_params<const MODE: u8, const BYPASSED: bool>(
        &mut self,
        frame: &mut StereoFrame,
        p: &FrameParams,
        pi_over_sr: f64,
        max_freq: f64,
        ms_to_frames: f64,
    ) {
        let mut sample = *frame;
        if !sample[0].is_finite() || !sample[1].is_finite() {
            sample = [0.0; 2];
        }
        if sample == [0.0; 2] {
            let limit = self.base.silence_frames;
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            if self.silent_frames == limit {
                if !self.history_clear {
                    self.clear_history();
                }
                if !BYPASSED {
                    *frame = sample;
                }
                return;
            }
        } else {
            self.silent_frames = 0;
        }

        self.history_clear = false;

        let base_phase = self.lfo_cycle;
        let mut next_cycle = base_phase + p.lfo_inc;
        if next_cycle >= 1.0 {
            next_cycle -= 1.0;
            if next_cycle >= 1.0 {
                next_cycle -= next_cycle.floor();
            }
        }
        self.lfo_cycle = next_cycle;

        let lfo = self.eval_stereo_lfo(base_phase, p);
        let dry0 = f64::from(sample[0]);
        let dry1 = f64::from(sample[1]);

        let (wet0, wet1) = match MODE {
            0 => {
                // Phaser: LFO sweeps center frequency up to +/- 2.5 octaves.
                let (c0, c1) = if p.lfo_amount == 0.0 {
                    (p.static_coeff, p.static_coeff)
                } else {
                    let oct_ln2 = p.lfo_amount * (2.5 * std::f64::consts::LN_2);
                    let f0 = p.center_freq * (lfo[0] * oct_ln2).exp();
                    let c0 = allpass_coeff_scaled(f0, pi_over_sr, max_freq);
                    let c1 = if lfo[1] == lfo[0] {
                        c0
                    } else {
                        let f1 = p.center_freq * (lfo[1] * oct_ln2).exp();
                        allpass_coeff_scaled(f1, pi_over_sr, max_freq)
                    };
                    (c0, c1)
                };
                (
                    self.channels[0].process_phaser(dry0, p.stages, c0, p.feedback),
                    self.channels[1].process_phaser(dry1, p.stages, c1, p.feedback),
                )
            }
            1 => {
                // Flanger: short modulated delay line with bipolar feedback.
                let depth = 0.85 * p.lfo_amount;
                let d0 = (p.delay_ms * (1.0 + depth * lfo[0])).max(0.05) * ms_to_frames;
                let d1 = if lfo[1] == lfo[0] {
                    d0
                } else {
                    (p.delay_ms * (1.0 + depth * lfo[1])).max(0.05) * ms_to_frames
                };
                (
                    self.channels[0].process_delay_mode(dry0, d0, p.feedback),
                    self.channels[1].process_delay_mode(dry1, d1, p.feedback),
                )
            }
            _ => {
                // Doubler: longer stereo delay without feedback.
                let base_ms = p.delay_ms + 10.0;
                let depth = 4.0 * p.lfo_amount;
                let d0 = (base_ms + depth * lfo[0]).max(1.0) * ms_to_frames;
                let d1 = if lfo[1] == lfo[0] {
                    d0
                } else {
                    (base_ms + depth * lfo[1]).max(1.0) * ms_to_frames
                };
                (
                    self.channels[0].process_delay_mode(dry0, d0, 0.0),
                    self.channels[1].process_delay_mode(dry1, d1, 0.0),
                )
            }
        };

        if !BYPASSED {
            if p.wet_mix == 0.0 {
                *frame = [dry0 as f32, dry1 as f32];
            } else {
                *frame = [
                    (dry0 + (wet0 - dry0) * p.wet_mix) as f32,
                    (dry1 + (wet1 - dry1) * p.wet_mix) as f32,
                ];
            }
        }
    }

    #[inline]
    fn current_frame_params(&self) -> FrameParams {
        FrameParams {
            center_freq: self.center_freq.value(),
            delay_ms: self.delay_ms.value(),
            feedback: self.feedback.value(),
            lfo_inc: self.lfo_inc,
            lfo_amount: self.lfo_amount.value(),
            lfo_phase_cycles: self.lfo_phase_cycles,
            phase_offset_sin: self.phase_offset_sin,
            phase_offset_cos: self.phase_offset_cos,
            static_coeff: self.static_coeff,
            wet_mix: self.dry_wet.value(),
            stages: ((self.notches as usize + 1) * 2).clamp(2, MAX_ALLPASS_STAGES),
            lfo_shape: self.lfo_shape,
        }
    }

    #[inline]
    fn advance_frame_params(&mut self, sr: f64, pi_over_sr: f64, max_freq: f64) -> FrameParams {
        let cf_moving = !self.center_freq.is_settled();
        let center_freq = self.center_freq.advance();
        if cf_moving {
            self.static_coeff = allpass_coeff_scaled(center_freq, pi_over_sr, max_freq);
        }
        let delay_ms = self.delay_ms.advance();
        let feedback = self.feedback.advance();
        let rate_moving = !self.lfo_rate.is_settled();
        let lfo_rate = self.lfo_rate.advance();
        if rate_moving {
            self.lfo_inc = lfo_rate / sr;
        }
        let lfo_amount = self.lfo_amount.advance();
        let phase_moving = !self.lfo_phase.is_settled();
        let lfo_phase_deg = self.lfo_phase.advance();
        if phase_moving {
            self.lfo_phase_cycles = lfo_phase_deg * (1.0 / 360.0);
            let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
            self.phase_offset_sin = s;
            self.phase_offset_cos = c;
        }
        let wet_mix = self.dry_wet.advance();
        FrameParams {
            center_freq,
            delay_ms,
            feedback,
            lfo_inc: self.lfo_inc,
            lfo_amount,
            lfo_phase_cycles: self.lfo_phase_cycles,
            phase_offset_sin: self.phase_offset_sin,
            phase_offset_cos: self.phase_offset_cos,
            static_coeff: self.static_coeff,
            wet_mix,
            stages: ((self.notches as usize + 1) * 2).clamp(2, MAX_ALLPASS_STAGES),
            lfo_shape: self.lfo_shape,
        }
    }

    #[inline]
    fn process_frame(
        &mut self,
        frame: &mut StereoFrame,
        bypassed: bool,
        sr: f64,
        pi_over_sr: f64,
        max_freq: f64,
        ms_to_frames: f64,
    ) {
        let p = self.advance_frame_params(sr, pi_over_sr, max_freq);
        match (self.mode, bypassed) {
            (0, false) => {
                self.process_frame_params::<0, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (1, false) => {
                self.process_frame_params::<1, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (_, false) => {
                self.process_frame_params::<2, false>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (0, true) => {
                self.process_frame_params::<0, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (1, true) => {
                self.process_frame_params::<1, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
            (_, true) => {
                self.process_frame_params::<2, true>(frame, &p, pi_over_sr, max_freq, ms_to_frames)
            }
        }
    }

    fn process_frames(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if frames.is_empty() {
            return;
        }
        let sr = f64::from(self.base.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let ms_to_frames = 0.001 * sr;
        if !self.all_smoothers_settled() {
            for frame in frames {
                self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
            }
            return;
        }
        if self.history_clear
            && self.silent_frames == self.base.silence_frames
            && frames.iter().all(|&f| f == [0.0; 2])
        {
            return;
        }
        let p = self.current_frame_params();
        match (self.mode, bypassed) {
            (0, false) => {
                for frame in frames {
                    self.process_frame_params::<0, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (1, false) => {
                for frame in frames {
                    self.process_frame_params::<1, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (_, false) => {
                for frame in frames {
                    self.process_frame_params::<2, false>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (0, true) => {
                for frame in frames {
                    self.process_frame_params::<0, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (1, true) => {
                for frame in frames {
                    self.process_frame_params::<1, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
                    );
                }
            }
            (_, true) => {
                for frame in frames {
                    self.process_frame_params::<2, true>(
                        frame,
                        &p,
                        pi_over_sr,
                        max_freq,
                        ms_to_frames,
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
        let sr = f64::from(self.base.sample_rate);
        let pi_over_sr = std::f64::consts::PI / sr;
        let max_freq = 0.45 * sr;
        let ms_to_frames = 0.001 * sr;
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
            self.process_frame(
                &mut frames[0],
                bypassed,
                sr,
                pi_over_sr,
                max_freq,
                ms_to_frames,
            );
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
                self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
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
            self.process_frame(frame, bypassed, sr, pi_over_sr, max_freq, ms_to_frames);
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for PhaserFlangerRuntime {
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
        self.mode = self.base.settings.mode;
        self.notches = self.base.settings.notches;
        self.lfo_shape = self.base.settings.lfo_shape;
        self.center_freq = self.base.center_freq;
        self.delay_ms = self.base.delay_ms;
        self.feedback = self.base.feedback;
        self.lfo_rate = self.base.lfo_rate;
        self.lfo_amount = self.base.lfo_amount;
        self.lfo_phase = self.base.lfo_phase;
        self.dry_wet = self.base.dry_wet;
        let sr = f64::from(self.base.sample_rate);
        self.lfo_inc = self.lfo_rate.value() / sr;
        self.lfo_phase_cycles = self.lfo_phase.value() * (1.0 / 360.0);
        let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
        self.phase_offset_sin = s;
        self.phase_offset_cos = c;
        self.static_coeff = allpass_coeff_scaled(
            self.center_freq.value(),
            std::f64::consts::PI / sr,
            0.45 * sr,
        );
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
        self.lfo_cycle = previous.lfo_cycle;
        self.silent_frames = previous.silent_frames;
        self.history_clear =
            previous.history_clear && self.channels.iter().all(ChannelState::is_clear);
        self.center_freq.inherit_value(&previous.center_freq);
        self.delay_ms.inherit_value(&previous.delay_ms);
        self.feedback.inherit_value(&previous.feedback);
        self.lfo_rate.inherit_value(&previous.lfo_rate);
        self.lfo_amount.inherit_value(&previous.lfo_amount);
        self.lfo_phase.inherit_value(&previous.lfo_phase);
        self.dry_wet.inherit_value(&previous.dry_wet);
        let sr = f64::from(self.base.sample_rate);
        self.lfo_inc = self.lfo_rate.value() / sr;
        self.lfo_phase_cycles = self.lfo_phase.value() * (1.0 / 360.0);
        let (s, c) = (std::f64::consts::TAU * self.lfo_phase_cycles).sin_cos();
        self.phase_offset_sin = s;
        self.phase_offset_cos = c;
        self.static_coeff = allpass_coeff_scaled(
            self.center_freq.value(),
            std::f64::consts::PI / sr,
            0.45 * sr,
        );
        if self.base.admitted == previous.base.admitted && self.base.admitted.iter().any(|&a| a) {
            self.controls.inherit(&previous.controls);
            self.center_freq.set_target(previous.center_freq.target());
            self.delay_ms.set_target(previous.delay_ms.target());
            self.feedback.set_target(previous.feedback.target());
            self.lfo_rate.set_target(previous.lfo_rate.target());
            self.lfo_amount.set_target(previous.lfo_amount.target());
            self.lfo_phase.set_target(previous.lfo_phase.target());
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

    fn sine_rms(state: &NativeDeviceState, sample_rate: u32, freq_hz: f64) -> f64 {
        let prep = PhaserFlangerDefinition::prepare_owned(state, sample_rate, &[]).unwrap();
        let mut rt = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let total = 8_192;
        let settle = 4_096;
        let mut frames: Vec<StereoFrame> = (0..total)
            .map(|i| {
                let x = (std::f64::consts::TAU * freq_hz * i as f64 / f64::from(sample_rate)).sin()
                    as f32;
                [x, x]
            })
            .collect();
        rt.process_block(&mut frames, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let energy: f64 = frames[settle..]
            .iter()
            .map(|f| f64::from(f[0]) * f64::from(f[0]))
            .sum();
        (energy / (total - settle) as f64).sqrt()
    }

    #[test]
    fn phaser_creates_exact_notch_and_flanger_creates_comb_cancellation() {
        let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        // 2-stage phaser at 1000 Hz, 50/50 dry/wet, no feedback, static LFO -> exact -180 deg notch at 1000 Hz!
        let phaser = PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(0))
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::NOTCHES,
                    ParameterValue::Choice(0), // 2 stages
                )
            })
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::CENTER_FREQ,
                    ParameterValue::Float(1_000.0),
                )
            })
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::FEEDBACK,
                    ParameterValue::Float(0.0),
                )
            })
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::LFO_AMOUNT,
                    ParameterValue::Float(0.0),
                )
            })
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::DRY_WET,
                    ParameterValue::Float(0.5),
                )
            })
            .unwrap();
        let notch_1k = sine_rms(&phaser, 48_000, 1_000.0);
        let pass_100 = sine_rms(&phaser, 48_000, 100.0);
        assert!(
            20.0 * (notch_1k / pass_100).log10() < -35.0,
            "2-stage phaser must deeply cancel 1000 hz notch (notch={notch_1k:.5}, pass={pass_100:.5})"
        );

        // Flanger with 1.0 ms static delay cancels 500 Hz and reinforces 1000 Hz.
        let flanger = PHASER_FLANGER_DEFINITION
            .patch_parameter(&phaser, parameter::MODE, ParameterValue::Choice(1))
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::DELAY_MS,
                    ParameterValue::Float(1.0),
                )
            })
            .unwrap();
        let comb_null_500 = sine_rms(&flanger, 48_000, 500.0);
        let comb_peak_1000 = sine_rms(&flanger, 48_000, 1_000.0);
        assert!(
            20.0 * (comb_null_500 / comb_peak_1000).log10() < -30.0,
            "1 ms flanger must cancel 500 hz relative to 1000 hz ({comb_null_500:.5} vs {comb_peak_1000:.5})"
        );
    }

    #[test]
    fn feedback_stays_bounded_doubler_widens_stereo_and_partition_invariance_holds() {
        let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        let high_fb = PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::FEEDBACK,
                    ParameterValue::Float(0.95),
                )
            })
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::LFO_SHAPE,
                    ParameterValue::Choice(4), // S&H
                )
            })
            .unwrap();

        let prep = PhaserFlangerDefinition::prepare_owned(&high_fb, 48_000, &[]).unwrap();
        let mut single = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut chunked =
            crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
        let mut input = vec![[0.0f32; 2]; 1_024];
        input[0] = [1.0, 1.0];
        let mut out_single = input.clone();
        single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert!(
            out_single
                .iter()
                .all(|f| f[0].is_finite() && f[1].is_finite() && f[0].abs() <= 2.5),
            "high feedback must remain strictly finite and bounded"
        );

        let mut out_chunked = input;
        let mut pos = 0;
        for size in [1, 7, 19, 64, 193, 740] {
            let end = (pos + size).min(out_chunked.len());
            chunked.process_block(
                &mut out_chunked[pos..end],
                &hex_lattice::EMPTY_DEVICE_RESOURCES,
            );
            pos = end;
        }
        assert_eq!(out_single, out_chunked);

        // Doubler with 180 deg phase widens mono input into stereo difference.
        let doubler = PHASER_FLANGER_DEFINITION
            .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(2))
            .and_then(|s| {
                PHASER_FLANGER_DEFINITION.patch_parameter(
                    &s,
                    parameter::LFO_PHASE,
                    ParameterValue::Float(180.0),
                )
            })
            .unwrap();
        let prep_d = PhaserFlangerDefinition::prepare_owned(&doubler, 48_000, &[]).unwrap();
        let mut rt_d = crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep_d);
        let mut mono: Vec<StereoFrame> = (0..4_096)
            .map(|i| {
                let x = (std::f64::consts::TAU * 330.0 * i as f64 / 48_000.0).sin() as f32;
                [x, x]
            })
            .collect();
        rt_d.process_block(&mut mono, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        let diff_energy: f64 = mono[1_024..]
            .iter()
            .map(|f| {
                let d = f64::from(f[0] - f[1]);
                d * d
            })
            .sum();
        assert!(diff_energy > 1.0, "doubler must produce stereo width");

        // Malformed states refused cleanly.
        assert!(
            decode(
                &NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, 2, vec![0; STATE_BYTES]).unwrap()
            )
            .is_err()
        );
        assert!(
            decode(&NativeDeviceState::new(PHASER_FLANGER_TYPE_ID, 1, vec![0; 8]).unwrap())
                .is_err()
        );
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
    fn partition_invariance_across_modes_and_lfo_configurations() {
        let base = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        let configs = [
            base.clone(),
            PHASER_FLANGER_DEFINITION
                .patch_parameter(&base, parameter::LFO_PHASE, ParameterValue::Float(0.0))
                .unwrap(),
            PHASER_FLANGER_DEFINITION
                .patch_parameter(&base, parameter::LFO_AMOUNT, ParameterValue::Float(0.0))
                .unwrap(),
            PHASER_FLANGER_DEFINITION
                .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(1))
                .unwrap(),
            PHASER_FLANGER_DEFINITION
                .patch_parameter(&base, parameter::MODE, ParameterValue::Choice(2))
                .unwrap(),
        ];
        let input: Vec<StereoFrame> = (0..512)
            .map(|i| {
                [
                    (i as f32 * 0.13).sin() * 0.45,
                    (i as f32 * 0.17).cos() * 0.4,
                ]
            })
            .collect();
        for (idx, state) in configs.iter().enumerate() {
            let prep = PhaserFlangerDefinition::prepare_owned(state, 48_000, &[]).unwrap();
            let mut single =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut chunked =
                crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(&prep);
            let mut out_single = input.clone();
            single.process_block(&mut out_single, &hex_lattice::EMPTY_DEVICE_RESOURCES);
            let mut out_chunked = input.clone();
            let mut pos = 0;
            for size in [1, 7, 19, 64, 193, 228] {
                let end = (pos + size).min(out_chunked.len());
                chunked.process_block(
                    &mut out_chunked[pos..end],
                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                );
                pos = end;
            }
            assert_eq!(out_single, out_chunked, "config {idx} partition mismatch");
        }
    }

    #[test]
    fn automation_fast_paths_bypass_silence_wakeup_and_history_copy() {
        let state = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        let params = [parameter::CENTER_FREQ, parameter::DRY_WET];
        let prep = PhaserFlangerDefinition::prepare_owned(&state, 48_000, &params).unwrap();
        let input: Vec<StereoFrame> = (0..128)
            .map(|i| {
                [
                    (i as f32 * 0.11).sin() * 0.4,
                    (i as f32 * 0.19).cos() * 0.35,
                ]
            })
            .collect();

        // 1. Constant-block fast path vs scalar fallback (bit-identical).
        let const_fast = TestAutomation {
            ids: params.to_vec(),
            values: vec![
                vec![Some(ParameterValue::Float(1_100.0)); input.len()],
                vec![Some(ParameterValue::Float(0.65)); input.len()],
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

        // 2. Single-varying-lane fast path (both DRY_WET and CENTER_FREQ) vs 1-frame reference.
        for vary_freq in [false, true] {
            let varying = TestAutomation {
                ids: params.to_vec(),
                values: if vary_freq {
                    vec![
                        (0..input.len())
                            .map(|i| {
                                Some(ParameterValue::Float(400.0 + 1_200.0 * i as f32 / 128.0))
                            })
                            .collect(),
                        vec![Some(ParameterValue::Float(0.5)); input.len()],
                    ]
                } else {
                    vec![
                        vec![Some(ParameterValue::Float(900.0)); input.len()],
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
            assert_eq!(out_single, out_ref, "vary_freq={vary_freq}");
        }

        // 3. Bypass preserves input bit-identically.
        let mut bypassed = input.clone();
        rt_fast.process_bypassed_block(&mut bypassed, &hex_lattice::EMPTY_DEVICE_RESOURCES);
        assert_eq!(bypassed, input);

        // 4. Quiescence via silence, repeated silent blocks, wake-up, and copy_history_from.
        let mut silence = vec![[0.0f32; 2]; 200_000];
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
