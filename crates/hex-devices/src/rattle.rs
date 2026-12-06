//! Original one-knob stereo drive with oversampled grit for the native host.
//!
//! Owns one automatable `drive` control (0–1, displayed as percent), a v1
//! little-endian float codec and a fixed-inline runtime. Per channel the input
//! is upsampled 2× through a linear-phase halfband FIR, shaped, and decimated
//! through the same FIR. The shaper runs, at the oversampled rate:
//! biased tanh drive with DC blocking, an algebraic soft clip, a 1 kHz
//! state-variable high-pass split whose high band is re-saturated, envelope-
//! scaled pink-noise grit, a slew limiter and a final tanh bound. The output is
//! divided by a compensation factor that grows with drive. The smoothed drive is
//! squared for the shaper, while a sigmoid curve sets the dry/wet balance.
//!
//! The dry path is delayed by exactly the declared [`LATENCY_FRAMES`], so a
//! settled drive of zero returns the delayed input bit-exactly. Drive moves
//! through a 20 ms one-pole smoother that snaps to its target. The native host
//! can supply a new drive target each frame, including sample-rate modulation. Each runtime owns
//! its own noise generator with a fixed seed, so renders are deterministic and
//! independent of block size. Non-finite input is silenced before it enters
//! recursive history, recursive states flush denormals, and long exact silence
//! clears every history, giving an explicit finite tail. No callback allocation,
//! locks, logging, resources or project-schema changes are needed.
//! The host keeps this same 11-frame latency during bypass, advancing ordinary
//! processing/automation and finite-tail history behind an aligned dry ramp.
//!
//! This is an independent implementation from a behavioural description of a
//! third-party device. It establishes no measured transfer function or parity
//! with that device.

use hex_lattice::{
    NativeDeviceDefinition, NativeProcessorRuntime, OutputTail, PreparedNativeProcessor,
    StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

mod runtime;
pub use runtime::RattleRuntime;
use runtime::{Channel, Shape};

pub const RATTLE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.rattle");
pub const RATTLE_STATE_VERSION: u32 = 1;
const STATE_BYTES: usize = 4;
use hex_lattice_contract::{
    MAX_DEVICE_SAMPLE_RATE as MAX_SAMPLE_RATE, MIN_DEVICE_SAMPLE_RATE as MIN_SAMPLE_RATE,
};
/// Halfband taps at the 2× rate; odd so both resampling filters stay linear phase.
const TAPS: usize = 23;
/// Base-rate history needed by the polyphase upsampler.
const HISTORY: usize = TAPS.div_ceil(2);
/// Up- plus down-sampling group delay: `TAPS - 1` oversampled samples.
pub const LATENCY_FRAMES: u32 = ((TAPS - 1) / 2) as u32;
const SMOOTHING_MS: f64 = 20.0;
const SPLIT_HZ: f64 = 1_000.0;
const DC_BLOCK_HZ: f64 = 10.0;
const NOISE_SEEDS: [u32; 2] = [0x9e37_79b9, 0x85eb_ca6b];

pub mod parameter {
    use hex_lattice_contract::ParameterId;

    pub const DRIVE: ParameterId = ParameterId::from_static(1);
}

const SMOOTHED_ENVELOPE: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };
const BINDINGS: [crate::parameter_binding::Binding<RattleSettings>; 1] =
    [crate::parameter_binding::Binding::float(
        ParameterDescriptor {
            id: parameter::DRIVE,
            label: hex_lattice_contract::ParameterLabel::from_static("drive"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.4),
            presentation: ParameterPresentation::Linear,
        },
        SMOOTHED_ENVELOPE,
        |c| c.drive,
        |c, v| c.drive = v,
    )];
const DESCRIPTORS: &[ParameterDescriptor] =
    &crate::parameter_binding::descriptors(&BINDINGS, BINDINGS[0].descriptor);

#[derive(Clone, Copy, Debug, PartialEq)]
struct RattleSettings {
    drive: f32,
}

impl Default for RattleSettings {
    fn default() -> Self {
        Self { drive: 0.4 }
    }
}

fn validate(settings: RattleSettings) -> Result<(), DeviceContractError> {
    for binding in &BINDINGS {
        binding.descriptor.validate(binding.read(&settings))?;
    }
    Ok(())
}

fn decode(state: &NativeDeviceState) -> Result<RattleSettings, DeviceContractError> {
    if state.type_id() != RATTLE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != RATTLE_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    let bytes: [u8; STATE_BYTES] = state
        .payload()
        .try_into()
        .map_err(|_| DeviceContractError::MalformedState)?;
    let settings = RattleSettings {
        drive: f32::from_le_bytes(bytes),
    };
    validate(settings)?;
    Ok(settings)
}

fn encode(settings: RattleSettings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    NativeDeviceState::new(
        RATTLE_TYPE_ID,
        RATTLE_STATE_VERSION,
        settings.drive.to_le_bytes().to_vec(),
    )
}

fn automation_supported(parameter: ParameterId) -> bool {
    crate::parameter_binding::binding(&BINDINGS, parameter).is_ok_and(|binding| {
        binding.declares_arrangement_automation()
            && binding.semantics.smoothing
                == hex_lattice_contract::ParameterSmoothing::DeviceManaged
            && binding.semantics.change_impact
                == hex_lattice_contract::ParameterChangeImpact::ValueOnly
    })
}

/// Registered rattle metadata, strict portable codec and control-side preparation.
pub struct RattleDefinition;
pub static RATTLE_DEFINITION: RattleDefinition = RattleDefinition;

impl NativeDeviceMetadata for RattleDefinition {
    fn type_id(&self) -> DeviceTypeId {
        RATTLE_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("rattle")
    }
    fn state_version(&self) -> u32 {
        RATTLE_STATE_VERSION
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
        encode(RattleSettings::default())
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
    fn parameter_semantics_for_state(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
    fn patch_parameter(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<NativeDeviceState, DeviceContractError> {
        crate::parameter_binding::patch_parameter(&BINDINGS, state, id, value, decode, encode)
    }
}

impl RattleDefinition {
    /// Asset-free, fixed-inline constructor used by both preparation paths.
    /// All transcendental coefficient work happens here, on control.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        sample_rate: u32,
        parameters: &[ParameterId],
    ) -> Result<PreparedRattle, DeviceContractError> {
        state.require_asset_free_processing()?;
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate)
            || parameters.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut automated = false;
        for parameter in parameters {
            let binding = crate::parameter_binding::binding(&BINDINGS, *parameter)?;
            binding.semantics.validate(binding.descriptor)?;
            if !automation_supported(*parameter) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            automated = true;
        }
        let fast_rate = f64::from(sample_rate) * 2.0;
        let g = (std::f64::consts::PI * SPLIT_HZ / fast_rate).tan();
        let damping = std::f64::consts::SQRT_2;
        let smoothing = hex_dsp::one_pole_coefficient(sample_rate, SMOOTHING_MS * 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let dc_pole = hex_dsp::frequency_pole(DC_BLOCK_HZ, fast_rate)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let fast_rate_u32 = sample_rate
            .checked_mul(2)
            .ok_or(DeviceContractError::InvalidParameterValue)?;
        let attack = hex_dsp::one_pole_pole(fast_rate_u32, 0.001)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let release = hex_dsp::one_pole_pole(fast_rate_u32, 0.040)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let drive_smoother =
            hex_dsp::OnePoleSmoother::from_coefficient(f64::from(settings.drive), smoothing)
                .and_then(|s| s.with_snap_epsilon(1.0e-6))
                .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        // Paul Kellet 3-pole pink-noise approximation scaled from its 44.1 kHz
        // reference to the actual 2x oversampled rate, preserving corner
        // frequencies and per-branch DC gain across 16–384 kHz.
        const PINK_REF_RATE: f64 = 44_100.0;
        const PINK_REF_POLES: [f64; 3] = [0.997_65, 0.963, 0.57];
        const PINK_REF_GAINS: [f64; 3] = [0.099_046, 0.296_516, 1.052_691];
        let pink_ratio = PINK_REF_RATE / fast_rate;
        let pink_poles = PINK_REF_POLES.map(|p| p.powf(pink_ratio));
        let pink_gains = std::array::from_fn(|i| {
            PINK_REF_GAINS[i] * (1.0 - pink_poles[i]) / (1.0 - PINK_REF_POLES[i])
        });
        Ok(PreparedRattle {
            settings,
            sample_rate,
            automated,
            drive_smoother,
            coefficients: Coefficients {
                halfband: hex_dsp::Halfband2xKernel::<TAPS, HISTORY>::shared_blackman(),
                dc_pole,
                svf_g: g,
                svf_damping: damping,
                svf_norm: 1.0 / (1.0 + g * (g + damping)),
                attack,
                release,
                slew_per_hz: std::f64::consts::TAU / fast_rate,
                pink_poles,
                pink_gains,
                silence_frames: LATENCY_FRAMES + sample_rate / 4,
            },
        })
    }
}

impl NativeDeviceDefinition for RattleDefinition {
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
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            Self::prepare_owned(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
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
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<Box<dyn PreparedNativeProcessor>>, DeviceContractError> {
        Ok(Some(Box::new(Self::prepare_owned(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}

/// Control-prepared rate-dependent constants; fixed inline, no transcendental work per sample.
#[derive(Clone, Copy, Debug)]
struct Coefficients {
    halfband: &'static hex_dsp::Halfband2xKernel<TAPS, HISTORY>,
    dc_pole: f64,
    svf_g: f64,
    svf_damping: f64,
    svf_norm: f64,
    attack: f64,
    release: f64,
    slew_per_hz: f64,
    pink_poles: [f64; 3],
    pink_gains: [f64; 3],
    silence_frames: u32,
}

/// Closed fixed-inline rattle factory. Envelope storage remains host-owned.
#[derive(Clone, Copy, Debug)]
pub struct PreparedRattle {
    settings: RattleSettings,
    sample_rate: u32,
    automated: bool,
    drive_smoother: hex_dsp::OnePoleSmoother,
    coefficients: Coefficients,
}

impl PreparedRattle {
    fn supports(&self, parameter: ParameterId) -> bool {
        self.automated && automation_supported(parameter)
    }
}

impl PreparedNativeProcessor for PreparedRattle {
    // The host keeps the exact 11-frame dry delay through settled Off.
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
    fn parameter_modulation_semantics(
        &self,
        parameter: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.supports(parameter).then_some(SMOOTHED_ENVELOPE)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<RattleRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(LATENCY_FRAMES)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.coefficients.silence_frames),
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedRattle {
    type Runtime = RattleRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        let drive = f64::from(self.settings.drive);
        RattleRuntime {
            base: *self,
            controls: crate::parameter_binding::Controls::new(self.settings, [self.automated]),
            drive: self.drive_smoother,
            shape: Shape::new(drive, &self.coefficients),
            channels: [Channel::new(NOISE_SEEDS[0]), Channel::new(NOISE_SEEDS[1])],
            silent_frames: 0,
        }
    }
}

#[cfg(test)]
mod tests;
