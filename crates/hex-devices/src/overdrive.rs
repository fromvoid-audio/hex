//! Original pedal-style stereo overdrive for the registered native host.
//!
//! Owns six validated controls, a v1 little-endian float codec, control-prepared
//! coefficients, inline runtime history and a static pre-filter response query.
//! The signal path is a two-pole high/low band-pass, an 8x polyphase-FIR
//! oversampled tanh drive with first-order antiderivative anti-aliasing (see
//! `crate::oversampling`), a tone low-pass and stereo-linked envelope compensation.
//! Dynamics blends compressed output toward the input envelope. The stage
//! declares 11 frames of latency; the dry path and the envelope's input peak
//! are delayed by the same 11 frames so mix and dynamics stay aligned.
//! Compatible revisions inherit history and ramp coefficients/gains over 5 ms;
//! reset clears history and rate changes refuse inheritance. Host bypass keeps
//! the same 11-frame latency and advances the ordinary wet filter/envelope/tail
//! history behind its bounded aligned dry ramp.
//! No callback allocation, resources, host-contract changes or project-schema
//! changes are needed. This is an independent original implementation.

mod automation;
mod kernels;
mod runtime;

use hex_lattice::{
    NativeDeviceDefinition, NativeProcessorRuntime, OutputTail, PreparedNativeProcessor,
    StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

use crate::oversampling::{
    BLOCK_CHUNK, Kernel, LATENCY_FRAMES, OversampleScratch, Oversampler, Shaper,
};
#[cfg(test)]
use kernels::ASYMMETRY_BIAS;
use kernels::{
    AsymmetricPedal, Channel, SETTLED_BLOCK_CHUNK, quiet, run_overdrive_post_stereo_buffered,
    run_overdrive_post_stereo_settled, run_overdrive_pre_band_stereo, samples_all_finite,
};
pub use runtime::{OverdriveBlockScratch, OverdriveRuntime};

pub const OVERDRIVE_TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.overdrive");
pub const OVERDRIVE_STATE_VERSION: u32 = 1;
const STATE_BYTES: usize = 24;

pub mod parameter {
    use hex_lattice_contract::ParameterId;
    pub const FREQUENCY: ParameterId = ParameterId::from_static(1);
    pub const BANDWIDTH: ParameterId = ParameterId::from_static(2);
    pub const DRIVE: ParameterId = ParameterId::from_static(3);
    pub const TONE: ParameterId = ParameterId::from_static(4);
    pub const DYNAMICS: ParameterId = ParameterId::from_static(5);
    pub const DRY_WET: ParameterId = ParameterId::from_static(6);
}

const fn descriptor(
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
const DESCRIPTORS: &[ParameterDescriptor] = &[
    descriptor(
        parameter::FREQUENCY,
        "frequency",
        50.0,
        20_000.0,
        1_250.0,
        Some("hz"),
        ParameterPresentation::Logarithmic,
    ),
    descriptor(
        parameter::BANDWIDTH,
        "bandwidth",
        0.5,
        9.0,
        6.5,
        Some("oct"),
        ParameterPresentation::Linear,
    ),
    descriptor(
        parameter::DRIVE,
        "drive",
        0.0,
        1.0,
        0.5,
        None,
        ParameterPresentation::Linear,
    ),
    descriptor(
        parameter::TONE,
        "tone",
        0.0,
        1.0,
        0.5,
        None,
        ParameterPresentation::Linear,
    ),
    descriptor(
        parameter::DYNAMICS,
        "dynamics",
        0.0,
        1.0,
        0.5,
        None,
        ParameterPresentation::Linear,
    ),
    descriptor(
        parameter::DRY_WET,
        "dry/wet",
        0.0,
        1.0,
        0.5,
        None,
        ParameterPresentation::Linear,
    ),
];

#[derive(Clone, Copy, PartialEq)]
struct Settings([f32; 6]);
// Every admitted control already receives one native value per frame through
// the original coefficient ramp.
const MODULATED_SCALAR: hex_lattice_contract::ParameterSemantics =
    hex_lattice_contract::ParameterSemantics {
        smoothing: hex_lattice_contract::ParameterSmoothing::DeviceManaged,
        modulation: hex_lattice_contract::ParameterModulation::SampleRate,
        ..crate::parameter_binding::SCALAR_ENVELOPE
    };
const BINDINGS: [crate::parameter_binding::Binding<Settings>; 6] = [
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[0],
        hex_lattice_contract::ParameterSemantics {
            normalization: hex_lattice_contract::ParameterNormalization::PositiveLogarithmic,
            ..MODULATED_SCALAR
        },
        |c| c.0[0],
        |c, v| c.0[0] = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[1],
        MODULATED_SCALAR,
        |c| c.0[1],
        |c, v| c.0[1] = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[2],
        MODULATED_SCALAR,
        |c| c.0[2],
        |c, v| c.0[2] = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[3],
        MODULATED_SCALAR,
        |c| c.0[3],
        |c, v| c.0[3] = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[4],
        MODULATED_SCALAR,
        |c| c.0[4],
        |c, v| c.0[4] = v,
    ),
    crate::parameter_binding::Binding::float(
        DESCRIPTORS[5],
        MODULATED_SCALAR,
        |c| c.0[5],
        |c, v| c.0[5] = v,
    ),
];

impl Default for Settings {
    fn default() -> Self {
        Self([1_250.0, 6.5, 0.5, 0.5, 0.5, 0.5])
    }
}
fn index(id: ParameterId) -> Result<usize, DeviceContractError> {
    DESCRIPTORS
        .iter()
        .position(|d| d.id == id)
        .ok_or(DeviceContractError::UnknownParameter)
}
fn validate(settings: Settings) -> Result<(), DeviceContractError> {
    for (descriptor, value) in DESCRIPTORS.iter().zip(settings.0) {
        descriptor.validate(ParameterValue::Float(value))?;
    }
    Ok(())
}
fn decode(state: &NativeDeviceState) -> Result<Settings, DeviceContractError> {
    if state.type_id() != OVERDRIVE_TYPE_ID {
        return Err(DeviceContractError::WrongDeviceType);
    }
    if state.state_version() != OVERDRIVE_STATE_VERSION {
        return Err(DeviceContractError::UnsupportedStateVersion);
    }
    if state.payload().len() != STATE_BYTES {
        return Err(DeviceContractError::MalformedState);
    }
    let mut settings = Settings::default();
    for (value, bytes) in settings.0.iter_mut().zip(state.payload().chunks_exact(4)) {
        *value = f32::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
    }
    validate(settings)?;
    Ok(settings)
}
fn encode(settings: Settings) -> Result<NativeDeviceState, DeviceContractError> {
    validate(settings)?;
    let mut bytes = Vec::with_capacity(STATE_BYTES);
    for value in settings.0 {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    NativeDeviceState::new(OVERDRIVE_TYPE_ID, OVERDRIVE_STATE_VERSION, bytes)
}

/// Registered metadata, strict portable codec and control-side preparation.
pub struct OverdriveDefinition;
pub static OVERDRIVE_DEFINITION: OverdriveDefinition = OverdriveDefinition;
impl NativeDeviceMetadata for OverdriveDefinition {
    fn type_id(&self) -> DeviceTypeId {
        OVERDRIVE_TYPE_ID
    }
    fn display_name(&self) -> Option<&'static str> {
        Some("overdrive")
    }
    fn state_version(&self) -> u32 {
        OVERDRIVE_STATE_VERSION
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
    ) -> Result<Option<hex_lattice_contract::ParameterSemantics>, DeviceContractError> {
        crate::parameter_binding::parameter_semantics_for_state(&BINDINGS, state, id, decode)
    }
}

fn validate_rate(rate: u32) -> Result<(), DeviceContractError> {
    if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
        return Err(DeviceContractError::InvalidParameterValue);
    }
    Ok(())
}
fn pole(hz: f64, rate: f64) -> f64 {
    hex_dsp::frequency_pole(hz, rate).unwrap_or(0.0)
}
fn band_poles(settings: Settings, rate: u32) -> [f64; 2] {
    let rate = f64::from(rate);
    let spread = 2.0_f64.powf(f64::from(settings.0[1]) * 0.5);
    let center = f64::from(settings.0[0]);
    [
        pole((center / spread).clamp(20.0, rate * 0.45), rate),
        pole((center * spread).clamp(20.0, rate * 0.45), rate),
    ]
}
fn drive_gain(drive: f32) -> f64 {
    hex_dsp::Decibels::new(f64::from(drive) * 30.0)
        .and_then(hex_dsp::Decibels::linear_amplitude)
        .map_or(1.0, hex_dsp::LinearAmplitude::value)
}
/// Post-distortion tone low-pass pole: 400 Hz warm dark roll-off at `0.0`,
/// ~2.8 kHz pedal presence at `0.5`, and smoothly open (`0.0`) at `1.0`.
fn tone_pole(tone: f32, rate: u32) -> f64 {
    let t = f64::from(tone).clamp(0.0, 1.0);
    if t >= 1.0 {
        return 0.0;
    }
    let rate_f = f64::from(rate);
    let cutoff = (400.0 * 50.0_f64.powf(t)).min(rate_f * 0.45);
    pole(cutoff, rate_f) * (1.0 - t.powi(8))
}
// Static targets are prepared on control. Authored changes convert only their
// changed coefficient groups at delivery; held values reuse these targets.
fn targets(settings: Settings, rate: u32) -> [f64; 6] {
    let [hp, lp] = band_poles(settings, rate);
    [
        hp,
        lp,
        drive_gain(settings.0[2]),
        tone_pole(settings.0[3], rate),
        f64::from(settings.0[4]),
        f64::from(settings.0[5]),
    ]
}

impl NativeDeviceDefinition for OverdriveDefinition {
    fn supports_parameter_automation(
        &self,
        state: &NativeDeviceState,
        id: ParameterId,
    ) -> Result<bool, DeviceContractError> {
        decode(state)?;
        Ok(crate::parameter_binding::binding(&BINDINGS, id)
            .is_ok_and(|b| b.declares_arrangement_automation()))
    }
    fn prepare_automated_runtime_instance(
        &self,
        _identity: hex_lattice::ProcessorInstanceIdentity,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
        parameters: &[ParameterId],
    ) -> Result<hex_lattice::PreparedRuntimeDevice, DeviceContractError> {
        Ok(crate::inline_owned::prepared_owned_runtime(
            PreparedOverdrive::new(state, context.sample_rate, parameters)?,
        ))
    }
    fn prepare_runtime_factory(
        &self,
        state: &NativeDeviceState,
        context: &hex_lattice::DevicePreparationContext<'_>,
    ) -> Result<Option<hex_lattice::PreparedProcessorFactory>, DeviceContractError> {
        Ok(Some(crate::inline_owned::owned_factory(
            PreparedOverdrive::new(state, context.sample_rate, &[])?,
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
        Ok(Some(Box::new(PreparedOverdrive::new(
            state,
            context.sample_rate,
            &[],
        )?)))
    }
}
/// Closed asset-free factory with inline settings and oversampling kernel.
pub struct PreparedOverdrive {
    settings: Settings,
    admitted: [bool; 6],
    targets: [f64; 6],
    rate: u32,
    kernel: &'static Kernel,
}
impl PreparedNativeProcessor for PreparedOverdrive {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.supports(id)
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|_| self.supports(id))
            .map(|b| b.descriptor)
    }
    fn parameter_modulation_semantics(
        &self,
        id: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        crate::parameter_binding::binding(&BINDINGS, id)
            .ok()
            .filter(|_| self.supports(id))
            .map(|binding| binding.semantics)
    }

    // The host keeps the exact 11-frame dry delay through settled Off.
    fn supports_latency_aligned_bypass(&self) -> bool {
        true
    }

    fn supports_power_off(&self) -> bool {
        true
    }

    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        std::mem::size_of::<OverdriveRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(crate::inline_owned::InlinePreparedProcessor::create_inline_runtime(self))
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(LATENCY_FRAMES as u32)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.rate) * 4,
        }
    }
}

impl crate::inline_owned::InlinePreparedProcessor for PreparedOverdrive {
    type Runtime = OverdriveRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        let _ = AsymmetricPedal::shared();
        let runtime = OverdriveRuntime {
            base_targets: self.targets,
            controls: crate::parameter_binding::Controls::new(self.settings, self.admitted),
            ramps: self.targets.map(hex_dsp::LinearRamp::settled),
            rate: self.rate,
            channels: [Channel::default(); 2],
            envelope: [0.0; 2],
            attack: hex_dsp::one_pole_pole(self.rate, 0.001).unwrap_or(0.0),
            release: hex_dsp::one_pole_pole(self.rate, 0.080).unwrap_or(0.0),
            dc_pole: pole(15.0, f64::from(self.rate)),
            kernel: self.kernel,
            delay: [[0.0; 3]; LATENCY_FRAMES],
            delay_index: 0,
            silent_frames: self.rate * 4,
        };
        runtime.check_inline_ownership();
        runtime
    }
}

/// Static pre-distortion band response. X is logarithmic 20–20,000 hz; y is
/// -48–0 db. This excludes drive, tone, mix and running envelope history.
#[derive(Clone, Debug, PartialEq)]
pub struct OverdriveFilterResponse {
    pub points: [[f32; 2]; 129],
}
/// Bounded control-side query using the same rate-clamped poles as the runtime.
pub fn filter_response(
    state: &NativeDeviceState,
    sample_rate: u32,
) -> Result<OverdriveFilterResponse, DeviceContractError> {
    validate_rate(sample_rate)?;
    let [hp, lp] = band_poles(decode(state)?, sample_rate);
    let points = std::array::from_fn(|i| {
        let x = i as f64 / 128.0;
        let hz = 20.0 * 1000.0_f64.powf(x);
        if hz >= f64::from(sample_rate) * 0.5 {
            return [x as f32, 0.0];
        }
        let cosine = (std::f64::consts::TAU * hz / f64::from(sample_rate)).cos();
        let high_squared = 2.0 * hp * hp * (1.0 - cosine) / (1.0 + hp * hp - 2.0 * hp * cosine);
        let low_squared = (1.0 - lp).powi(2) / (1.0 + lp * lp - 2.0 * lp * cosine);
        // Two cascaded poles per side: magnitude = squared single-pole response.
        let db = 20.0 * (high_squared * low_squared).max(1.0e-24).log10();
        [x as f32, ((db + 48.0) / 48.0).clamp(0.0, 1.0) as f32]
    });
    Ok(OverdriveFilterResponse { points })
}

#[cfg(test)]
mod tests;
