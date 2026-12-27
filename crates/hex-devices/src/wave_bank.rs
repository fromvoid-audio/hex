//! Wave Bank applies a moving spatial pattern to stationary stereo bands.
//! Version 1 stores 48 little-endian floats in descriptor order. Stepped
//! choices use the nearest index, including during continuous automation.
use crate::{
    inline_owned::InlinePreparedProcessor,
    scalar_effect::{
        PrepareScalars, ScalarEffectDefinition, float_parameter, parameter_index,
        process_automated_scalars,
    },
};

use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, NativeProcessorRuntime,
    OutputTail, PreparedNativeProcessor, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceState, ParameterDescriptor, ParameterId,
    ParameterSemantics,
};
use std::any::Any;
mod bank;
mod motion;
use bank::{Bank, Geometry};
use motion::Motion;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.wave-bank");
const N: usize = 48;
type Definition = ScalarEffectDefinition<PreparedWaveBank, N>;
pub static DEFINITION: Definition = Definition::new();
const fn unitless(
    id: u32,
    label: &'static str,
    min: f32,
    max: f32,
    default: f32,
) -> ParameterDescriptor {
    ParameterDescriptor {
        kind: hex_lattice_contract::ParameterKind::Float {
            min,
            max,
            unit: None,
        },
        ..float_parameter(id, label, min, max, default, "%")
    }
}
const fn edge(id: u32, label: &'static str, default: f32) -> ParameterDescriptor {
    ParameterDescriptor {
        presentation: hex_lattice_contract::ParameterPresentation::Logarithmic,
        ..float_parameter(id, label, 20., 20000., default, "hz")
    }
}
const PARAMETERS: [ParameterDescriptor; N] = [
    float_parameter(1, "rate", 0.0, 4.0, 0.2, "hz"),
    unitless(2, "sync", 0.0, 12.0, 0.0),
    unitless(3, "timing", 0.0, 3.0, 0.0),
    unitless(4, "reverse", 0.0, 1.0, 0.0),
    unitless(5, "freeze", 0.0, 1.0, 0.0),
    float_parameter(6, "position", 0.0, 100.0, 0.0, "%"),
    unitless(7, "density", 0.25, 8.0, 2.0),
    float_parameter(8, "ripple", 0.0, 100.0, 28.0, "%"),
    float_parameter(9, "depth", -100.0, 100.0, 85.0, "%"),
    float_parameter(10, "bias", -100.0, 100.0, 0.0, "%"),
    float_parameter(11, "variation", 0.0, 100.0, 15.0, "%"),
    float_parameter(12, "stiffness", 0.0, 100.0, 55.0, "%"),
    float_parameter(13, "release", 0.0, 1000.0, 45.0, "ms"),
    edge(14, "low", 45.0),
    edge(15, "high", 16000.0),
    float_parameter(16, "slide", -5.0, 5.0, 0.0, "oct"),
    float_parameter(17, "slope", 0.125, 4.0, 1.0, "oct"),
    float_parameter(18, "low level", 0.0, 100.0, 100.0, "%"),
    float_parameter(19, "high level", 0.0, 100.0, 100.0, "%"),
    unitless(20, "link levels", 0.0, 1.0, 0.0),
    unitless(21, "stereo", 0.0, 3.0, 2.0),
    float_parameter(22, "width", 0.0, 200.0, 100.0, "%"),
    unitless(23, "mono bass", 0.0, 1.0, 0.0),
    float_parameter(24, "mix", 0.0, 100.0, 100.0, "%"),
    unitless(25, "a route", 0.0, 3.0, 0.0),
    float_parameter(26, "a min", -100.0, 100.0, -25.0, "%"),
    float_parameter(27, "a max", -100.0, 100.0, 25.0, "%"),
    unitless(28, "a shape", 0.0, 4.0, 0.0),
    float_parameter(29, "a rate", 0.0, 4.0, 0.15, "hz"),
    unitless(30, "a sync", 0.0, 12.0, 0.0),
    unitless(31, "a timing", 0.0, 3.0, 0.0),
    unitless(32, "a reverse", 0.0, 1.0, 0.0),
    unitless(33, "b route", 0.0, 3.0, 0.0),
    float_parameter(34, "b min", -100.0, 100.0, -25.0, "%"),
    float_parameter(35, "b max", -100.0, 100.0, 25.0, "%"),
    unitless(36, "b shape", 0.0, 4.0, 1.0),
    float_parameter(37, "b rate", 0.0, 4.0, 0.25, "hz"),
    unitless(38, "b sync", 0.0, 12.0, 0.0),
    unitless(39, "b timing", 0.0, 3.0, 0.0),
    unitless(40, "b reverse", 0.0, 1.0, 0.0),
    unitless(41, "c route", 0.0, 3.0, 0.0),
    float_parameter(42, "c min", -100.0, 100.0, -25.0, "%"),
    float_parameter(43, "c max", -100.0, 100.0, 25.0, "%"),
    unitless(44, "c shape", 0.0, 4.0, 2.0),
    float_parameter(45, "c rate", 0.0, 4.0, 0.5, "hz"),
    unitless(46, "c sync", 0.0, 12.0, 0.0),
    unitless(47, "c timing", 0.0, 3.0, 0.0),
    unitless(48, "c reverse", 0.0, 1.0, 0.0),
];

/// Validated authored values and sample-rate dependent crossover coefficients.
#[derive(Clone, Copy)]
pub struct PreparedWaveBank {
    rate: u32,
    authored: [f32; N],
    geometry: Geometry,
    admitted: [bool; N],
}
impl PrepareScalars<N> for PreparedWaveBank {
    const TYPE_ID: DeviceTypeId = TYPE_ID;
    const NAME: &'static str = "wave bank";
    const PARAMETERS: &'static [ParameterDescriptor; N] = &PARAMETERS;
    const ZERO_LATENCY_SOURCE_EFFECT: bool = true;
    fn semantics_for(descriptor: ParameterDescriptor) -> ParameterSemantics {
        ParameterSemantics {
            smoothing: Self::SMOOTHING,
            ..crate::parameter_binding::descriptor_envelope_semantics(descriptor)
        }
    }
    fn prepare_with_automation(
        authored: [f32; N],
        rate: u32,
        admitted: [bool; N],
    ) -> Result<Self, DeviceContractError> {
        Ok(Self {
            rate,
            authored,
            admitted,
            geometry: Geometry::new(rate),
        })
    }
}
impl PreparedWaveBank {
    /// Prepare validated authored settings for the closed native effect host.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        automated: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        Definition::prepare_owned(state, rate, automated)
    }
}

/// Initial band gains for a stopped transport, using the same clock origin,
/// control ranges and frequency centers as a newly prepared processor.
pub fn preview(state: &NativeDeviceState, rate: u32) -> Result<[f32; 32], DeviceContractError> {
    let config = PreparedWaveBank::prepare_owned(state, rate, &[])?;
    let mut runtime = config.create_inline_runtime();
    runtime
        .motion
        .tick(&config.authored, &config.geometry, None, 0, true);
    Ok(runtime.band_levels())
}

impl PreparedNativeProcessor for PreparedWaveBank {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        parameter_index(Self::PARAMETERS, id).is_some_and(|index| self.admitted[index])
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        parameter_index(Self::PARAMETERS, id)
            .filter(|&index| self.admitted[index])
            .map(|index| Self::PARAMETERS[index])
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        self.parameter_automation_descriptor(id)
            .map(Self::semantics_for)
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<WaveBankRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(self.create_inline_runtime())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.rate),
        }
    }
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
}

impl InlinePreparedProcessor for PreparedWaveBank {
    type Runtime = WaveBankRuntime;
    fn create_inline_runtime(&self) -> WaveBankRuntime {
        WaveBankRuntime {
            config: *self,
            bank: Bank::default(),
            motion: Motion::default(),
        }
    }
}

/// Transactional filter history and gain envelopes. No audio-owned buffers.
#[derive(Clone, Copy)]
pub struct WaveBankRuntime {
    config: PreparedWaveBank,
    bank: Bank,
    motion: Motion,
}
impl WaveBankRuntime {
    /// Actual post-smoothing gains, interleaved left/right from bass to treble.
    pub fn band_levels(&self) -> [f32; 32] {
        std::array::from_fn(|i| self.motion.levels[i] as f32)
    }
    fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        offset: usize,
        p: &[f32; N],
        bypassed: bool,
    ) {
        let g = &self.config.geometry;
        for (i, frame) in frames.iter_mut().enumerate() {
            self.motion.tick(p, g, clock, offset + i, i == 0);
            let wet = self.bank.process(*frame, g, &self.motion, self.config.rate);
            if !bypassed {
                *frame = wet;
            }
        }
    }
    fn automated(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let mut offset = 0;
        process_automated_scalars(
            &PARAMETERS,
            self.config.admitted,
            self.config.authored,
            values,
            frames,
            |chunk, p| {
                self.process(chunk, clock, offset, &p, bypassed);
                offset += chunk.len();
            },
        )
    }
}
impl NativeProcessorRuntime for WaveBankRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.config.supports_parameter_automation(id)
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        self.process_block_with_clock(frames, None, resources);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        let p = self.config.authored;
        self.process(frames, clock, 0, &p, false);
    }
    fn process_bypassed_block(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
    ) {
        self.process_bypassed_block_with_clock(frames, None, resources);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        let p = self.config.authored;
        self.process(frames, clock, 0, &p, true);
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.automated(frames, clock, values, false)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.automated(frames, clock, values, true)
    }
    fn reset(&mut self) {
        *self = self.config.create_inline_runtime();
    }
    fn publish_meters(&mut self, meter: Option<&hex_lattice::DeviceMeter>) {
        if let Some(meter) = meter {
            meter.observe_wave_bank(self.motion.started.then(|| self.band_levels()));
        }
    }
    fn is_quiescent(&self) -> bool {
        self.bank.silent()
    }
    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|s| s.config.rate == self.config.rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(s) = previous.as_any().downcast_ref::<Self>()
            && s.config.rate == self.config.rate
        {
            self.motion = s.motion;
            self.bank = s.bank;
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
mod tests;
