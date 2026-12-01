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

use hex_lattice::{
    NativeDeviceDefinition, NativeProcessorRuntime, OutputTail, PreparedNativeProcessor,
    StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceMetadata, NativeDeviceState,
    ParameterDescriptor, ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::any::Any;

use crate::oversampling::{BLOCK_CHUNK, Kernel, LATENCY_FRAMES, Oversampler, Shaper};

/// Guitar-pedal asymmetric diode clipping transfer with exact C1 antiderivative
/// for 8x ADAA oversampling:
/// `f(u) = (tanh(u + b) - tanh(b)) / (1 - tanh²(b))`
/// `F(u) = (ln(cosh(u + b)) - u * tanh(b)) / (1 - tanh²(b))`
///
/// Properties:
/// - `f(0) = 0` (zero quiescent DC offset)
/// - `f'(0) = 1` (unit small-signal gain)
/// - Positive half-wave saturates slightly earlier (`~0.85`) than negative (`~-1.22`),
///   generating warm 2nd + 3rd pedal harmonics while a post-shaper DC blocker removes
///   rectified DC.
const ASYMMETRY_BIAS: f64 = 0.18;
/// Precomputed `tanh(ASYMMETRY_BIAS)` (verified bit-exact against `0.18_f64.tanh()` in tests).
const ASYMMETRY_TB: f64 = 0.178_080_868_117_330_2;
/// Precomputed `1.0 / (1.0 - tanh(ASYMMETRY_BIAS)^2)`.
const ASYMMETRY_INV_SECH2: f64 = 1.0 / (1.0 - ASYMMETRY_TB * ASYMMETRY_TB);

#[derive(Clone, Copy)]
struct AsymmetricPedal {
    tb: f64,
    inv_sech2: f64,
}
static ASYMMETRIC_PEDAL: AsymmetricPedal = AsymmetricPedal {
    tb: ASYMMETRY_TB,
    inv_sech2: ASYMMETRY_INV_SECH2,
};
impl AsymmetricPedal {
    #[inline(always)]
    const fn shared() -> &'static Self {
        &ASYMMETRIC_PEDAL
    }
}
impl Shaper for AsymmetricPedal {
    fn tag(&self) -> u8 {
        2
    }
    #[inline(always)]
    fn value(&self, x: f64) -> f64 {
        ((x + ASYMMETRY_BIAS).tanh() - self.tb) * self.inv_sech2
    }
    #[inline(always)]
    fn antiderivative(&self, x: f64) -> f64 {
        (hex_dsp::fast_ln_cosh_f64(x + ASYMMETRY_BIAS) - x * self.tb) * self.inv_sech2
    }
    #[inline(always)]
    fn antiderivative_8(&self, x: &[f64; 8]) -> [f64; 8] {
        let shifted = [
            x[0] + ASYMMETRY_BIAS,
            x[1] + ASYMMETRY_BIAS,
            x[2] + ASYMMETRY_BIAS,
            x[3] + ASYMMETRY_BIAS,
            x[4] + ASYMMETRY_BIAS,
            x[5] + ASYMMETRY_BIAS,
            x[6] + ASYMMETRY_BIAS,
            x[7] + ASYMMETRY_BIAS,
        ];
        let lc = hex_dsp::fast_ln_cosh_f64_8(&shifted);
        let tb = self.tb;
        let inv = self.inv_sech2;
        [
            (lc[0] - x[0] * tb) * inv,
            (lc[1] - x[1] * tb) * inv,
            (lc[2] - x[2] * tb) * inv,
            (lc[3] - x[3] * tb) * inv,
            (lc[4] - x[4] * tb) * inv,
            (lc[5] - x[5] * tb) * inv,
            (lc[6] - x[6] * tb) * inv,
            (lc[7] - x[7] * tb) * inv,
        ]
    }
    #[inline(always)]
    fn prefers_slice_antiderivative(&self) -> bool {
        true
    }
    #[inline]
    fn antiderivative_slice(&self, xs: &[f64], out: &mut [f64]) {
        let n = xs.len().min(out.len());
        let src = &xs[..n];
        let dst = &mut out[..n];
        hex_dsp::fast_ln_cosh_f64_shifted_slice(src, ASYMMETRY_BIAS, dst);
        let tb = self.tb;
        let inv = self.inv_sech2;
        for (d, &x) in dst.iter_mut().zip(src) {
            *d = (*d - x * tb) * inv;
        }
    }
}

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
        label,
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
    if !(8_000..=192_000).contains(&rate) {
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

#[derive(Clone, Copy, Default)]
struct Channel {
    high: [f64; 2],
    low: [f64; 2],
    oversampler: Oversampler,
    dc_in: f64,
    dc_out: f64,
    tone: f64,
}
fn quiet(value: f64) -> f64 {
    hex_dsp::flush_quiet(value)
}
fn lowpass(input: f64, state: &mut f64, pole: f64) -> f64 {
    *state = quiet(input + pole * (*state - input));
    *state
}
impl Channel {
    fn band(&mut self, input: f64, hp: f64, lp: f64) -> f64 {
        let mut sample = input;
        for state in &mut self.high {
            sample -= lowpass(sample, state, hp);
        }
        for state in &mut self.low {
            sample = lowpass(sample, state, lp);
        }
        sample
    }
    fn block_dc(&mut self, input: f64, dc_pole: f64) -> f64 {
        let out = quiet(input - self.dc_in + dc_pole * self.dc_out);
        self.dc_in = quiet(input);
        self.dc_out = out;
        out
    }
    fn distort(&mut self, input: f64, drive: f64, kernel: &Kernel, dc_pole: f64, tone: f64) -> f64 {
        let shaper = *AsymmetricPedal::shared();
        let shaped = self
            .oversampler
            .process_sample(input, drive, kernel, &shaper);
        let centered = self.block_dc(shaped, dc_pole);
        lowpass(centered, &mut self.tone, tone)
    }
}

/// Fixed-inline Overdrive history audited by the sealed storage owner.
#[derive(Clone, Copy)]
pub struct OverdriveRuntime {
    base_targets: [f64; 6],
    controls: crate::parameter_binding::Controls<Settings, 6>,
    ramps: [hex_dsp::LinearRamp; 6],
    rate: u32,
    channels: [Channel; 2],
    envelope: [f64; 2],
    attack: f64,
    release: f64,
    dc_pole: f64,
    kernel: &'static Kernel,
    /// Dry left/right and input band peak, delayed by the oversampler latency.
    delay: [[f64; 3]; LATENCY_FRAMES],
    delay_index: usize,
    silent_frames: u32,
}

impl crate::inline_owned::InlineRuntimeState for OverdriveRuntime {
    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        let Self {
            base_targets: _,
            controls: _,
            ramps,
            rate: _,
            channels,
            envelope,
            attack: _,
            release: _,
            dc_pole: _,
            kernel: _,
            delay,
            delay_index,
            silent_frames,
        } = source;
        if self.ramps.iter().any(|r| !r.is_settled()) || ramps.iter().any(|r| !r.is_settled()) {
            self.ramps = *ramps;
        }
        self.channels = *channels;
        self.envelope = *envelope;
        self.delay = *delay;
        self.delay_index = *delay_index;
        self.silent_frames = *silent_frames;
    }
}
#[inline(always)]
fn samples_all_finite(samples: &[f32]) -> bool {
    const EXP_MASK: u32 = 0x7f80_0000;
    let mut bad = 0u32;
    let chunks = samples.chunks_exact(8);
    let remainder = chunks.remainder();
    for c in chunks {
        bad |= u32::from((c[0].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[1].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[2].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[3].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[4].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[5].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[6].to_bits() & EXP_MASK) == EXP_MASK)
            | u32::from((c[7].to_bits() & EXP_MASK) == EXP_MASK);
    }
    for &s in remainder {
        bad |= u32::from((s.to_bits() & EXP_MASK) == EXP_MASK);
    }
    bad == 0
}

const SETTLED_BLOCK_CHUNK: usize = 256;

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_overdrive_pre_band_stereo_exact(
    chunk: &[StereoFrame],
    hp: f64,
    lp: f64,
    h0_io: &mut [f64; 2],
    h1_io: &mut [f64; 2],
    l0_io: &mut [f64; 2],
    l1_io: &mut [f64; 2],
    band_l: &mut [f32],
    band_r: &mut [f32],
    band_peak: &mut [f64],
) {
    let mut h0 = *h0_io;
    let mut h1 = *h1_io;
    let mut l0 = *l0_io;
    let mut l1 = *l1_io;
    for i in 0..chunk.len() {
        let frame = chunk[i];
        let input = [f64::from(frame[0]), f64::from(frame[1])];
        h0 = [
            quiet(input[0] + hp * (h0[0] - input[0])),
            quiet(input[1] + hp * (h0[1] - input[1])),
        ];
        let s0 = [input[0] - h0[0], input[1] - h0[1]];
        h1 = [
            quiet(s0[0] + hp * (h1[0] - s0[0])),
            quiet(s0[1] + hp * (h1[1] - s0[1])),
        ];
        let s1 = [s0[0] - h1[0], s0[1] - h1[1]];
        l0 = [
            quiet(s1[0] + lp * (l0[0] - s1[0])),
            quiet(s1[1] + lp * (l0[1] - s1[1])),
        ];
        l1 = [
            quiet(l0[0] + lp * (l1[0] - l0[0])),
            quiet(l0[1] + lp * (l1[1] - l0[1])),
        ];
        band_l[i] = l1[0] as f32;
        band_r[i] = l1[1] as f32;
        band_peak[i] = l1[0].abs().max(l1[1].abs());
    }
    *h0_io = h0;
    *h1_io = h1;
    *l0_io = l0;
    *l1_io = l1;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_overdrive_pre_band_stereo(
    chunk: &[StereoFrame],
    hp: f64,
    lp: f64,
    h0_io: &mut [f64; 2],
    h1_io: &mut [f64; 2],
    l0_io: &mut [f64; 2],
    l1_io: &mut [f64; 2],
    delay: &mut [[f64; 3]; LATENCY_FRAMES],
    delay_index_io: &mut usize,
    band_l: &mut [f32],
    band_r: &mut [f32],
    dry_lr: &mut [StereoFrame],
    delayed_peak: &mut [f64],
) {
    let n = chunk
        .len()
        .min(band_l.len())
        .min(band_r.len())
        .min(dry_lr.len())
        .min(delayed_peak.len());
    let chunk = &chunk[..n];
    let band_l = &mut band_l[..n];
    let band_r = &mut band_r[..n];
    let dry_lr = &mut dry_lr[..n];
    let delayed_peak = &mut delayed_peak[..n];

    let orig_h0 = *h0_io;
    let orig_h1 = *h1_io;
    let orig_l0 = *l0_io;
    let orig_l1 = *l1_io;
    let mut h0 = orig_h0;
    let mut h1 = orig_h1;
    let mut l0 = orig_l0;
    let mut l1 = orig_l1;
    let mut min_abs = [f64::INFINITY, f64::INFINITY];
    if n >= 4 {
        // Software-pipeline the 4-stage one-pole cascade (h0 -> h1 -> l0 -> l1)
        // by 1 sample per stage so all four f64x2 stages execute concurrently in
        // the main loop (4x lower serial recurrence latency, 0-ULP bit-exact).
        let in0 = [f64::from(chunk[0][0]), f64::from(chunk[0][1])];
        h0 = [
            in0[0] + hp * (h0[0] - in0[0]),
            in0[1] + hp * (h0[1] - in0[1]),
        ];
        let mut s0_prev = [in0[0] - h0[0], in0[1] - h0[1]];
        min_abs = [min_abs[0].min(h0[0].abs()), min_abs[1].min(h0[1].abs())];

        let in1 = [f64::from(chunk[1][0]), f64::from(chunk[1][1])];
        h0 = [
            in1[0] + hp * (h0[0] - in1[0]),
            in1[1] + hp * (h0[1] - in1[1]),
        ];
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        let mut s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        s0_prev = [in1[0] - h0[0], in1[1] - h0[1]];
        min_abs = [
            min_abs[0].min(h0[0].abs()).min(h1[0].abs()),
            min_abs[1].min(h0[1].abs()).min(h1[1].abs()),
        ];

        let in2 = [f64::from(chunk[2][0]), f64::from(chunk[2][1])];
        h0 = [
            in2[0] + hp * (h0[0] - in2[0]),
            in2[1] + hp * (h0[1] - in2[1]),
        ];
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        let mut l0_prev = l0;
        s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        s0_prev = [in2[0] - h0[0], in2[1] - h0[1]];
        min_abs = [
            min_abs[0]
                .min(h0[0].abs())
                .min(h1[0].abs())
                .min(l0[0].abs()),
            min_abs[1]
                .min(h0[1].abs())
                .min(h1[1].abs())
                .min(l0[1].abs()),
        ];

        for (((&frame, bl), br), dp) in chunk[3..]
            .iter()
            .zip(&mut band_l[..n - 3])
            .zip(&mut band_r[..n - 3])
            .zip(&mut delayed_peak[..n - 3])
        {
            let input = [f64::from(frame[0]), f64::from(frame[1])];
            h0 = [
                input[0] + hp * (h0[0] - input[0]),
                input[1] + hp * (h0[1] - input[1]),
            ];
            h1 = [
                s0_prev[0] + hp * (h1[0] - s0_prev[0]),
                s0_prev[1] + hp * (h1[1] - s0_prev[1]),
            ];
            l0 = [
                s1_prev[0] + lp * (l0[0] - s1_prev[0]),
                s1_prev[1] + lp * (l0[1] - s1_prev[1]),
            ];
            l1 = [
                l0_prev[0] + lp * (l1[0] - l0_prev[0]),
                l0_prev[1] + lp * (l1[1] - l0_prev[1]),
            ];
            l0_prev = l0;
            s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
            s0_prev = [input[0] - h0[0], input[1] - h0[1]];
            min_abs = [
                min_abs[0]
                    .min(h0[0].abs())
                    .min(h1[0].abs())
                    .min(l0[0].abs())
                    .min(l1[0].abs()),
                min_abs[1]
                    .min(h0[1].abs())
                    .min(h1[1].abs())
                    .min(l0[1].abs())
                    .min(l1[1].abs()),
            ];
            *bl = l1[0] as f32;
            *br = l1[1] as f32;
            *dp = l1[0].abs().max(l1[1].abs());
        }

        // Epilogue: drain the final 3 pipelined samples (`n - 3`, `n - 2`, `n - 1`).
        h1 = [
            s0_prev[0] + hp * (h1[0] - s0_prev[0]),
            s0_prev[1] + hp * (h1[1] - s0_prev[1]),
        ];
        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        l0_prev = l0;
        s1_prev = [s0_prev[0] - h1[0], s0_prev[1] - h1[1]];
        min_abs = [
            min_abs[0]
                .min(h1[0].abs())
                .min(l0[0].abs())
                .min(l1[0].abs()),
            min_abs[1]
                .min(h1[1].abs())
                .min(l0[1].abs())
                .min(l1[1].abs()),
        ];
        band_l[n - 3] = l1[0] as f32;
        band_r[n - 3] = l1[1] as f32;
        delayed_peak[n - 3] = l1[0].abs().max(l1[1].abs());

        l0 = [
            s1_prev[0] + lp * (l0[0] - s1_prev[0]),
            s1_prev[1] + lp * (l0[1] - s1_prev[1]),
        ];
        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        l0_prev = l0;
        min_abs = [
            min_abs[0].min(l0[0].abs()).min(l1[0].abs()),
            min_abs[1].min(l0[1].abs()).min(l1[1].abs()),
        ];
        band_l[n - 2] = l1[0] as f32;
        band_r[n - 2] = l1[1] as f32;
        delayed_peak[n - 2] = l1[0].abs().max(l1[1].abs());

        l1 = [
            l0_prev[0] + lp * (l1[0] - l0_prev[0]),
            l0_prev[1] + lp * (l1[1] - l0_prev[1]),
        ];
        min_abs = [min_abs[0].min(l1[0].abs()), min_abs[1].min(l1[1].abs())];
        band_l[n - 1] = l1[0] as f32;
        band_r[n - 1] = l1[1] as f32;
        delayed_peak[n - 1] = l1[0].abs().max(l1[1].abs());
    } else {
        for i in 0..n {
            let frame = chunk[i];
            let input = [f64::from(frame[0]), f64::from(frame[1])];
            h0 = [
                input[0] + hp * (h0[0] - input[0]),
                input[1] + hp * (h0[1] - input[1]),
            ];
            let s0 = [input[0] - h0[0], input[1] - h0[1]];
            h1 = [s0[0] + hp * (h1[0] - s0[0]), s0[1] + hp * (h1[1] - s0[1])];
            let s1 = [s0[0] - h1[0], s0[1] - h1[1]];
            l0 = [s1[0] + lp * (l0[0] - s1[0]), s1[1] + lp * (l0[1] - s1[1])];
            l1 = [l0[0] + lp * (l1[0] - l0[0]), l0[1] + lp * (l1[1] - l0[1])];
            min_abs[0] = min_abs[0]
                .min(h0[0].abs())
                .min(h1[0].abs())
                .min(l0[0].abs())
                .min(l1[0].abs());
            min_abs[1] = min_abs[1]
                .min(h0[1].abs())
                .min(h1[1].abs())
                .min(l0[1].abs())
                .min(l1[1].abs());
            band_l[i] = l1[0] as f32;
            band_r[i] = l1[1] as f32;
            delayed_peak[i] = l1[0].abs().max(l1[1].abs());
        }
    }
    if min_abs[0].min(min_abs[1]) >= hex_dsp::QUIET_FLOOR
        && (h0[0] + h0[1] + h1[0] + h1[1] + l0[0] + l0[1] + l1[0] + l1[1]).is_finite()
    {
        *h0_io = h0;
        *h1_io = h1;
        *l0_io = l0;
        *l1_io = l1;
    } else {
        *h0_io = orig_h0;
        *h1_io = orig_h1;
        *l0_io = orig_l0;
        *l1_io = orig_l1;
        run_overdrive_pre_band_stereo_exact(
            chunk,
            hp,
            lp,
            h0_io,
            h1_io,
            l0_io,
            l1_io,
            band_l,
            band_r,
            delayed_peak,
        );
    }

    let old_idx = (*delay_index_io) % LATENCY_FRAMES;
    if n >= LATENCY_FRAMES {
        let mut tail_peak = [0.0_f64; LATENCY_FRAMES];
        tail_peak.copy_from_slice(&delayed_peak[n - LATENCY_FRAMES..n]);
        delayed_peak.copy_within(..n - LATENCY_FRAMES, LATENCY_FRAMES);
        dry_lr[LATENCY_FRAMES..n].copy_from_slice(&chunk[..n - LATENCY_FRAMES]);
        let mut idx = old_idx;
        for i in 0..LATENCY_FRAMES {
            let [dl, dr, bp] = delay[idx];
            dry_lr[i] = [dl as f32, dr as f32];
            delayed_peak[i] = bp;
            idx += 1;
            if idx == LATENCY_FRAMES {
                idx = 0;
            }
        }
        let new_idx = (old_idx + n) % LATENCY_FRAMES;
        let mut write_idx = new_idx;
        let tail_chunk = &chunk[n - LATENCY_FRAMES..n];
        for i in 0..LATENCY_FRAMES {
            let frame = tail_chunk[i];
            delay[write_idx] = [f64::from(frame[0]), f64::from(frame[1]), tail_peak[i]];
            write_idx += 1;
            if write_idx == LATENCY_FRAMES {
                write_idx = 0;
            }
        }
        *delay_index_io = new_idx;
    } else {
        let mut delay_idx = old_idx;
        for i in 0..n {
            let frame = chunk[i];
            let slot = &mut delay[delay_idx];
            let [dl, dr, bp] = *slot;
            *slot = [f64::from(frame[0]), f64::from(frame[1]), delayed_peak[i]];
            delay_idx += 1;
            if delay_idx == LATENCY_FRAMES {
                delay_idx = 0;
            }
            dry_lr[i] = [dl as f32, dr as f32];
            delayed_peak[i] = bp;
        }
        *delay_index_io = delay_idx;
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_overdrive_post_stereo_settled_exact<const MIX_MODE: u8>(
    chunk: &mut [StereoFrame],
    band_l: &[f32],
    band_r: &[f32],
    dry_lr: &[StereoFrame],
    delayed_peak: &[f64],
    dc_pole: f64,
    tone: f64,
    attack: f64,
    release: f64,
    dynamics: f64,
    mix: f64,
    dry_mix: f64,
    dc_in_io: &mut [f64; 2],
    dc_out_io: &mut [f64; 2],
    tone_io: &mut [f64; 2],
    env_io: &mut [f64; 2],
) {
    let mut dc_in = *dc_in_io;
    let mut dc_out = *dc_out_io;
    let mut tone_state = *tone_io;
    let mut env = *env_io;
    for i in 0..chunk.len() {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            quiet(inp[0] - dc_in[0] + dc_pole * dc_out[0]),
            quiet(inp[1] - dc_in[1] + dc_pole * dc_out[1]),
        ];
        dc_in = [quiet(inp[0]), quiet(inp[1])];
        tone_state = [
            quiet(dc_out[0] + tone * (tone_state[0] - dc_out[0])),
            quiet(dc_out[1] + tone * (tone_state[1] - dc_out[1])),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            quiet(peaks[0] + p[0] * (env[0] - peaks[0])),
            quiet(peaks[1] + p[1] * (env[1] - peaks[1])),
        ];
        if MIX_MODE == 1 {
            chunk[i] = dry_lr[i];
        } else if MIX_MODE == 2 {
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * mix) as f32,
            ];
        } else if MIX_MODE == 3 {
            let restore = if env[1] > hex_dsp::QUIET_FLOOR {
                (env[0] / env[1]).clamp(0.0, 4.0)
            } else {
                1.0
            };
            let gain = 1.0 + dynamics * (restore - 1.0);
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * gain * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * gain * mix) as f32,
            ];
        }
    }
    *dc_in_io = dc_in;
    *dc_out_io = dc_out;
    *tone_io = tone_state;
    *env_io = env;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_overdrive_post_stereo_settled<const MIX_MODE: u8>(
    chunk: &mut [StereoFrame],
    band_l: &[f32],
    band_r: &[f32],
    dry_lr: &[StereoFrame],
    delayed_peak: &[f64],
    dc_pole: f64,
    tone: f64,
    attack: f64,
    release: f64,
    dynamics: f64,
    mix: f64,
    dry_mix: f64,
    dc_in_io: &mut [f64; 2],
    dc_out_io: &mut [f64; 2],
    tone_io: &mut [f64; 2],
    env_io: &mut [f64; 2],
) {
    let n = chunk
        .len()
        .min(band_l.len())
        .min(band_r.len())
        .min(dry_lr.len())
        .min(delayed_peak.len())
        .min(SETTLED_BLOCK_CHUNK);
    let chunk = &mut chunk[..n];
    let band_l = &band_l[..n];
    let band_r = &band_r[..n];
    let dry_lr = &dry_lr[..n];
    let delayed_peak = &delayed_peak[..n];

    let orig_dc_in = *dc_in_io;
    let orig_dc_out = *dc_out_io;
    let orig_tone = *tone_io;
    let orig_env = *env_io;
    let mut dc_in = orig_dc_in;
    let mut dc_out = orig_dc_out;
    let mut tone_state = orig_tone;
    let mut env = orig_env;
    let mut min_abs = [f64::INFINITY; 2];

    for i in 0..n {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            inp[0] - dc_in[0] + dc_pole * dc_out[0],
            inp[1] - dc_in[1] + dc_pole * dc_out[1],
        ];
        dc_in = inp;
        tone_state = [
            dc_out[0] + tone * (tone_state[0] - dc_out[0]),
            dc_out[1] + tone * (tone_state[1] - dc_out[1]),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            peaks[0] + p[0] * (env[0] - peaks[0]),
            peaks[1] + p[1] * (env[1] - peaks[1]),
        ];
        min_abs[0] = min_abs[0]
            .min(inp[0].abs())
            .min(dc_out[0].abs())
            .min(tone_state[0].abs())
            .min(env[0].abs());
        min_abs[1] = min_abs[1]
            .min(inp[1].abs())
            .min(dc_out[1].abs())
            .min(tone_state[1].abs())
            .min(env[1].abs());
        if MIX_MODE == 1 {
            chunk[i] = dry_lr[i];
        } else if MIX_MODE == 2 {
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * mix) as f32,
            ];
        } else if MIX_MODE == 3 {
            let restore = (env[0] / env[1]).clamp(0.0, 4.0);
            let gain = 1.0 + dynamics * (restore - 1.0);
            let dry = dry_lr[i];
            chunk[i] = [
                (f64::from(dry[0]) * dry_mix + tone_state[0] * gain * mix) as f32,
                (f64::from(dry[1]) * dry_mix + tone_state[1] * gain * mix) as f32,
            ];
        }
    }
    let quiet_ok = if MIX_MODE == 3 {
        min_abs[0].min(min_abs[1]) > hex_dsp::QUIET_FLOOR
    } else {
        min_abs[0].min(min_abs[1]) >= hex_dsp::QUIET_FLOOR
    };
    if quiet_ok
        && (dc_in[0]
            + dc_in[1]
            + dc_out[0]
            + dc_out[1]
            + tone_state[0]
            + tone_state[1]
            + env[0]
            + env[1])
            .is_finite()
    {
        *dc_in_io = dc_in;
        *dc_out_io = dc_out;
        *tone_io = tone_state;
        *env_io = env;
        return;
    }

    *dc_in_io = orig_dc_in;
    *dc_out_io = orig_dc_out;
    *tone_io = orig_tone;
    *env_io = orig_env;
    run_overdrive_post_stereo_settled_exact::<MIX_MODE>(
        chunk,
        band_l,
        band_r,
        dry_lr,
        delayed_peak,
        dc_pole,
        tone,
        attack,
        release,
        dynamics,
        mix,
        dry_mix,
        dc_in_io,
        dc_out_io,
        tone_io,
        env_io,
    );
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_overdrive_post_stereo_buffered(
    n: usize,
    band_l: &[f32; BLOCK_CHUNK],
    band_r: &[f32; BLOCK_CHUNK],
    delayed_peak: &[f64; BLOCK_CHUNK],
    dc_pole: f64,
    tone: f64,
    attack: f64,
    release: f64,
    compute_restore: bool,
    dc_in_io: &mut [f64; 2],
    dc_out_io: &mut [f64; 2],
    tone_io: &mut [f64; 2],
    env_io: &mut [f64; 2],
    wet_l: &mut [f64; BLOCK_CHUNK],
    wet_r: &mut [f64; BLOCK_CHUNK],
    restore_out: &mut [f64; BLOCK_CHUNK],
) {
    let mut dc_in = *dc_in_io;
    let mut dc_out = *dc_out_io;
    let mut tone_state = *tone_io;
    let mut env = *env_io;
    let n = n.min(BLOCK_CHUNK);
    for i in 0..n {
        let inp = [f64::from(band_l[i]), f64::from(band_r[i])];
        dc_out = [
            quiet(inp[0] - dc_in[0] + dc_pole * dc_out[0]),
            quiet(inp[1] - dc_in[1] + dc_pole * dc_out[1]),
        ];
        dc_in = [quiet(inp[0]), quiet(inp[1])];
        tone_state = [
            quiet(dc_out[0] + tone * (tone_state[0] - dc_out[0])),
            quiet(dc_out[1] + tone * (tone_state[1] - dc_out[1])),
        ];
        let wet_peak = tone_state[0].abs().max(tone_state[1].abs());
        let peaks = [delayed_peak[i], wet_peak];
        let p = [
            if peaks[0] > env[0] { attack } else { release },
            if peaks[1] > env[1] { attack } else { release },
        ];
        env = [
            quiet(peaks[0] + p[0] * (env[0] - peaks[0])),
            quiet(peaks[1] + p[1] * (env[1] - peaks[1])),
        ];
        wet_l[i] = tone_state[0];
        wet_r[i] = tone_state[1];
        if compute_restore {
            restore_out[i] = if env[1] > hex_dsp::QUIET_FLOOR {
                (env[0] / env[1]).clamp(0.0, 4.0)
            } else {
                1.0
            };
        }
    }
    *dc_in_io = dc_in;
    *dc_out_io = dc_out;
    *tone_io = tone_state;
    *env_io = env;
}

impl OverdriveRuntime {
    #[inline]
    fn ramps_settled(&self) -> bool {
        self.ramps.iter().all(|r| r.is_settled())
    }

    #[inline]
    fn pre_shaper_ramps_settled(&self) -> bool {
        self.ramps[..4].iter().all(|r| r.is_settled())
    }

    #[inline(always)]
    fn update_silent_frames_chunk(&mut self, chunk: &[StereoFrame], limit: u32) {
        if let Some(last_nz) = chunk.iter().rposition(|f| *f != [0.0; 2]) {
            self.silent_frames = ((chunk.len() - 1 - last_nz) as u32).min(limit);
        } else {
            self.silent_frames = self
                .silent_frames
                .saturating_add(chunk.len() as u32)
                .min(limit);
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn process_chunk_pre_and_shape(
        &mut self,
        chunk: &[StereoFrame],
        hp: f64,
        lp: f64,
        drive: f64,
        band_l: &mut [f32],
        band_r: &mut [f32],
        dry_lr: &mut [StereoFrame],
        delayed_peak: &mut [f64],
    ) {
        let n = chunk.len();
        let limit = self.rate * 4;
        self.update_silent_frames_chunk(chunk, limit);
        let kernel = self.kernel;
        let [left_ch, right_ch] = &mut self.channels;
        let mut h0 = [left_ch.high[0], right_ch.high[0]];
        let mut h1 = [left_ch.high[1], right_ch.high[1]];
        let mut l0 = [left_ch.low[0], right_ch.low[0]];
        let mut l1 = [left_ch.low[1], right_ch.low[1]];
        run_overdrive_pre_band_stereo(
            chunk,
            hp,
            lp,
            &mut h0,
            &mut h1,
            &mut l0,
            &mut l1,
            &mut self.delay,
            &mut self.delay_index,
            band_l,
            band_r,
            dry_lr,
            delayed_peak,
        );
        left_ch.high = [h0[0], h1[0]];
        right_ch.high = [h0[1], h1[1]];
        left_ch.low = [l0[0], l1[0]];
        right_ch.low = [l0[1], l1[1]];
        let shaper = *AsymmetricPedal::shared();
        Oversampler::process_stereo_block(
            &mut left_ch.oversampler,
            &mut right_ch.oversampler,
            &mut band_l[..n],
            &mut band_r[..n],
            drive,
            kernel,
            &shaper,
        );
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn process_chunk_core(
        &mut self,
        chunk: &[StereoFrame],
        hp: f64,
        lp: f64,
        drive: f64,
        tone: f64,
        wet_l: &mut [f64; BLOCK_CHUNK],
        wet_r: &mut [f64; BLOCK_CHUNK],
        dry_l: &mut [f64; BLOCK_CHUNK],
        dry_r: &mut [f64; BLOCK_CHUNK],
        restore_out: &mut [f64; BLOCK_CHUNK],
        compute_restore: bool,
    ) {
        let n = chunk.len();
        let mut band_l = [0.0_f32; BLOCK_CHUNK];
        let mut band_r = [0.0_f32; BLOCK_CHUNK];
        let mut dry_lr = [[0.0_f32; 2]; BLOCK_CHUNK];
        let mut delayed_peak = [0.0_f64; BLOCK_CHUNK];
        self.process_chunk_pre_and_shape(
            chunk,
            hp,
            lp,
            drive,
            &mut band_l,
            &mut band_r,
            &mut dry_lr,
            &mut delayed_peak,
        );
        for i in 0..n {
            dry_l[i] = f64::from(dry_lr[i][0]);
            dry_r[i] = f64::from(dry_lr[i][1]);
        }
        let dc_pole = self.dc_pole;
        let attack = self.attack;
        let release = self.release;
        let [left_ch, right_ch] = &mut self.channels;
        let mut dc_in = [left_ch.dc_in, right_ch.dc_in];
        let mut dc_out = [left_ch.dc_out, right_ch.dc_out];
        let mut tone_state = [left_ch.tone, right_ch.tone];
        run_overdrive_post_stereo_buffered(
            n,
            &band_l,
            &band_r,
            &delayed_peak,
            dc_pole,
            tone,
            attack,
            release,
            compute_restore,
            &mut dc_in,
            &mut dc_out,
            &mut tone_state,
            &mut self.envelope,
            wet_l,
            wet_r,
            restore_out,
        );
        left_ch.dc_in = dc_in[0];
        right_ch.dc_in = dc_in[1];
        left_ch.dc_out = dc_out[0];
        right_ch.dc_out = dc_out[1];
        left_ch.tone = tone_state[0];
        right_ch.tone = tone_state[1];
    }

    pub(super) fn process_block_settled(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        let limit = self.rate * 4;
        if self.silent_frames >= limit
            && self.ramps_settled()
            && frames
                .iter()
                .all(|f| (f[0].to_bits() | f[1].to_bits()) == 0)
        {
            return;
        }
        if !self.ramps_settled() {
            for frame in frames {
                let original = *frame;
                self.frame(frame);
                if bypassed {
                    *frame = original;
                }
            }
            return;
        }
        let [hp, lp, drive, tone, dynamics, mix] = self.ramps.map(hex_dsp::LinearRamp::target);
        let dry_mix = 1.0 - mix;
        let mut band_l = [0.0_f32; SETTLED_BLOCK_CHUNK];
        let mut band_r = [0.0_f32; SETTLED_BLOCK_CHUNK];
        let mut dry_lr = [[0.0_f32; 2]; SETTLED_BLOCK_CHUNK];
        let mut delayed_peak = [0.0_f64; SETTLED_BLOCK_CHUNK];
        for chunk in frames.chunks_mut(SETTLED_BLOCK_CHUNK) {
            let n = chunk.len();
            let near_flush = self.silent_frames.saturating_add(n as u32) >= limit;
            if near_flush || !samples_all_finite(chunk.as_flattened()) {
                for frame in chunk {
                    let original = *frame;
                    self.frame(frame);
                    if bypassed {
                        *frame = original;
                    }
                }
                continue;
            }
            self.process_chunk_pre_and_shape(
                chunk,
                hp,
                lp,
                drive,
                &mut band_l,
                &mut band_r,
                &mut dry_lr,
                &mut delayed_peak,
            );
            let dc_pole = self.dc_pole;
            let attack = self.attack;
            let release = self.release;
            let [left_ch, right_ch] = &mut self.channels;
            let mut dc_in = [left_ch.dc_in, right_ch.dc_in];
            let mut dc_out = [left_ch.dc_out, right_ch.dc_out];
            let mut tone_state = [left_ch.tone, right_ch.tone];
            if bypassed {
                run_overdrive_post_stereo_settled::<0>(
                    chunk,
                    &band_l,
                    &band_r,
                    &dry_lr,
                    &delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else if mix == 0.0 {
                run_overdrive_post_stereo_settled::<1>(
                    chunk,
                    &band_l,
                    &band_r,
                    &dry_lr,
                    &delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else if dynamics == 0.0 {
                run_overdrive_post_stereo_settled::<2>(
                    chunk,
                    &band_l,
                    &band_r,
                    &dry_lr,
                    &delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            } else {
                run_overdrive_post_stereo_settled::<3>(
                    chunk,
                    &band_l,
                    &band_r,
                    &dry_lr,
                    &delayed_peak,
                    dc_pole,
                    tone,
                    attack,
                    release,
                    dynamics,
                    mix,
                    dry_mix,
                    &mut dc_in,
                    &mut dc_out,
                    &mut tone_state,
                    &mut self.envelope,
                );
            }
            left_ch.dc_in = dc_in[0];
            right_ch.dc_in = dc_in[1];
            left_ch.dc_out = dc_out[0];
            right_ch.dc_out = dc_out[1];
            left_ch.tone = tone_state[0];
            right_ch.tone = tone_state[1];
        }
    }

    fn clear_history(&mut self) {
        self.channels = [Channel::default(); 2];
        self.envelope = [0.0; 2];
        self.delay = [[0.0; 3]; LATENCY_FRAMES];
        self.delay_index = 0;
    }
    fn frame(&mut self, frame: &mut StereoFrame) {
        let mut current = [0.0; 6];
        for (slot, ramp) in current.iter_mut().zip(&mut self.ramps) {
            *slot = ramp.advance();
        }
        // Sanitize non-finite input to 0.0 before it enters recursive histories,
        // while still advancing the 11-frame dry delay so latency alignment never slips.
        let sanitized = frame.map(|s| if s.is_finite() { s } else { 0.0 });
        if sanitized == [0.0; 2] {
            let limit = self.rate * 4;
            if self.silent_frames >= limit {
                *frame = [0.0; 2];
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(1).min(limit);
            // Explicit finite-tail guarantee, including all envelope/interpolator history.
            if self.silent_frames == limit {
                self.clear_history();
                *frame = [0.0; 2];
                return;
            }
        } else {
            self.silent_frames = 0;
        }
        let [hp, lp, drive, tone, dynamics, mix] = current;
        let input = sanitized.map(f64::from);
        let mut wet = [0.0; 2];
        let mut input_peak = 0.0_f64;
        let dc_pole = self.dc_pole;
        for (i, channel) in self.channels.iter_mut().enumerate() {
            let band = channel.band(input[i], hp, lp);
            input_peak = input_peak.max(band.abs());
            wet[i] = channel.distort(band, drive, self.kernel, dc_pole, tone);
        }
        // Align the dry path and the envelope's input peak with the wet path.
        let [dry_left, dry_right, band_peak] = std::mem::replace(
            &mut self.delay[self.delay_index],
            [input[0], input[1], input_peak],
        );
        self.delay_index = (self.delay_index + 1) % LATENCY_FRAMES;
        let dry = [dry_left, dry_right];
        let wet_peak = wet[0].abs().max(wet[1].abs());
        for (envelope, peak) in self.envelope.iter_mut().zip([band_peak, wet_peak]) {
            let p = if peak > *envelope {
                self.attack
            } else {
                self.release
            };
            *envelope = quiet(peak + p * (*envelope - peak));
        }
        let restore = if self.envelope[1] > hex_dsp::QUIET_FLOOR {
            (self.envelope[0] / self.envelope[1]).clamp(0.0, 4.0)
        } else {
            1.0
        };
        let gain = 1.0 + dynamics * (restore - 1.0);
        // Keep the zero-mix endpoint bit-exact (delayed by the declared
        // latency) while still advancing histories.
        for i in 0..2 {
            frame[i] = if mix == 0.0 {
                dry[i] as f32
            } else {
                (dry[i] * (1.0 - mix) + wet[i] * gain * mix) as f32
            };
        }
    }
}
impl NativeProcessorRuntime for OverdriveRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(process_automated);
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        self.process_block_settled(frames, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.process_block_settled(frames, true);
    }
    fn reset(&mut self) {
        self.controls.reset();
        self.clear_history();
        self.ramps = self.base_targets.map(hex_dsp::LinearRamp::settled);
        self.silent_frames = self.rate * 4;
    }
    fn is_quiescent(&self) -> bool {
        self.channels.iter().all(|c| {
            c.high == [0.0; 2]
                && c.low == [0.0; 2]
                && c.oversampler.is_quiescent()
                && c.dc_in == 0.0
                && c.dc_out == 0.0
                && c.tone == 0.0
        }) && self.envelope == [0.0; 2]
            && self.delay.iter().flatten().all(|v| *v == 0.0)
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|p| p.rate == self.rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        let Some(previous) = previous
            .as_any()
            .downcast_ref::<Self>()
            .filter(|p| p.rate == self.rate)
        else {
            return;
        };
        self.channels = previous.channels;
        self.envelope = previous.envelope;
        self.delay = previous.delay;
        self.delay_index = previous.delay_index;
        self.silent_frames = previous.silent_frames;
        let mut targets = self.base_targets;
        if BINDINGS
            .iter()
            .any(|b| self.controls.supports(&BINDINGS, b.descriptor.id))
            && BINDINGS
                .iter()
                .any(|b| previous.controls.supports(&BINDINGS, b.descriptor.id))
        {
            self.controls.inherit(&previous.controls);
            targets = previous.ramps.map(hex_dsp::LinearRamp::target);
        }
        self.ramps = previous.ramps;
        if targets
            .iter()
            .zip(&previous.ramps)
            .any(|(&target, ramp)| target != ramp.target())
        {
            let frames = (self.rate / 200).max(1);
            for (ramp, target) in self.ramps.iter_mut().zip(targets) {
                ramp.retarget(target, frames);
            }
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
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
