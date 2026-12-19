//! Zero-latency stereo drum bus. State v1 is sixteen little-endian floats.
//! Linked detectors shape the attack and bass separately. A damped complex
//! pole adds tuned weight without retriggering an oscillator on every hit.
//! Decay is the time to drop 60 dB. Four seconds of exact silence clear
//! history even under automation. The metered input to the bass return
//! mixer is the isolated, level-scaled resonator.

use crate::{
    inline_owned::InlinePreparedProcessor,
    scalar_effect::{
        PrepareScalars, ScalarEffectDefinition, float_parameter, parameter_index,
        resolve_automated_slots, sample_automated_scalars, scalar_semantics,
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
use std::f64::consts::TAU;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.drum-bus");
type Definition = ScalarEffectDefinition<PreparedDrumBus, 16>;
pub static DEFINITION: Definition = Definition::new();

#[derive(Clone, Copy)]
pub struct PreparedDrumBus {
    rate: u32,
    authored: [f32; 16],
    admitted: [bool; 16],
    smoothing: f64,
    split: f64,
    bite: f64,
    release: f64,
    rise: f64,
}

impl PrepareScalars<16> for PreparedDrumBus {
    const TYPE_ID: DeviceTypeId = TYPE_ID;
    const NAME: &'static str = "drum bus";
    const PARAMETERS: &'static [ParameterDescriptor; 16] = &[
        float_parameter(1, "trim", -36., 12., 0., "db"),
        float_parameter(2, "comp", 0., 100., 0., "%"),
        float_parameter(3, "drive", 0., 100., 0., "%"),
        float_parameter(4, "shape", 0., 100., 0., "%"),
        float_parameter(5, "crunch", 0., 100., 0., "%"),
        float_parameter(6, "damp", 500., 20000., 20000., "hz"),
        float_parameter(7, "transient", -100., 100., 0., "%"),
        float_parameter(8, "attack", -100., 100., 0., "%"),
        float_parameter(9, "bass", 0., 100., 0., "%"),
        float_parameter(10, "tune", 25., 120., 55., "hz"),
        float_parameter(11, "snap", 0., 100., 0., "%"),
        float_parameter(12, "decay", 35., 1200., 300., "ms"),
        float_parameter(13, "solo", 0., 100., 0., "%"),
        float_parameter(14, "delta", 0., 100., 0., "%"),
        float_parameter(15, "mix", 0., 100., 100., "%"),
        float_parameter(16, "output", -36., 12., 0., "db"),
    ];
    const ZERO_LATENCY_SOURCE_EFFECT: bool = true;
    fn prepare_with_automation(
        authored: [f32; 16],
        rate: u32,
        admitted: [bool; 16],
    ) -> Result<Self, DeviceContractError> {
        if rate == 0 {
            return Err(DeviceContractError::InvalidParameterValue);
        }
        let pole = |speed: f64| 1. - (-speed / f64::from(rate)).exp();
        Ok(Self {
            rate,
            authored,
            admitted,
            smoothing: pole(200.),
            split: pole(TAU * 100.),
            bite: pole(TAU * 1600.),
            release: pole(10.),
            rise: pole(500.),
        })
    }
}
impl PreparedDrumBus {
    /// Prepare validated authored settings for the closed native effect host.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        automated: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        Definition::prepare_owned(state, rate, automated)
    }
}

impl PreparedNativeProcessor for PreparedDrumBus {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        parameter_index(Self::PARAMETERS, id).is_some_and(|index| self.admitted[index])
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        parameter_index(Self::PARAMETERS, id)
            .filter(|&index| self.admitted[index])
            .map(|index| Self::PARAMETERS[index])
    }
    fn parameter_modulation_semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        self.supports_parameter_automation(id)
            .then_some(scalar_semantics(Self::SMOOTHING))
    }
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<DrumBusRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(self.create_inline_runtime())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(self.rate) * 4,
        }
    }
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
}

impl InlinePreparedProcessor for PreparedDrumBus {
    type Runtime = DrumBusRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        DrumBusRuntime {
            config: *self,
            current: self.authored.map(f64::from),
            history: History::default(),
            peak: 0.,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct History {
    low: [f64; 2],
    mid: [f64; 2],
    damped: [f64; 2],
    ring: [[f64; 2]; 2],
    envelope: f64,
    fast: f64,
    slow: f64,
    bass_peak: f64,
    bass_level: f64,
    body: [f64; 2],
    silent: u64,
}

#[derive(Clone, Copy)]
pub struct DrumBusRuntime {
    config: PreparedDrumBus,
    current: [f64; 16],
    history: History,
    peak: f32,
}

fn blend(a: f64, b: f64, amount: f64) -> f64 {
    a + amount * (b - a)
}
fn peak(frame: [f64; 2]) -> f64 {
    frame[0].abs().max(frame[1].abs())
}

impl DrumBusRuntime {
    fn process(&mut self, input: StereoFrame, target: [f32; 16]) -> StereoFrame {
        let c = &self.config;
        for (x, v) in self.current.iter_mut().zip(target) {
            let v = f64::from(v);
            *x = if (*x - v).abs() < 1e-8 {
                v
            } else {
                blend(*x, v, c.smoothing)
            };
        }
        let [
            trim,
            comp,
            drive,
            shape,
            crunch,
            damp,
            transient,
            attack,
            bass,
            tune,
            snap,
            decay,
            solo,
            delta,
            mix,
            output,
        ] = self.current;
        let dry = input.map(|v| if v.is_finite() { f64::from(v) } else { 0. });
        let h = &mut self.history;
        if peak(dry) == 0. {
            if h.silent == 0 {
                return [0.; 2];
            }
            h.silent -= 1;
            if h.silent == 0 {
                *h = History::default();
                return [0.; 2];
            }
        } else {
            h.silent = u64::from(c.rate) * 4;
        }
        let rate = f64::from(c.rate);
        let level = 10f64.powf(trim / 20.);
        let detector = peak(dry) * level;
        h.envelope = blend(
            h.envelope,
            detector,
            if detector > h.envelope {
                c.rise
            } else {
                c.release
            },
        );
        let gain = level
            * blend(
                1.,
                1.5 * (0.2 / h.envelope.max(0.2)).powf(0.67),
                comp / 100.,
            );
        let driven = dry.map(|x| x * gain);
        let amount = drive / 100.;
        let cutoff = 1. - (-TAU * damp / rate).exp();
        let mut body = [0.; 2];
        let mut top = [0.; 2];
        for (i, x) in driven.into_iter().enumerate() {
            h.low[i] = blend(h.low[i], x, c.split);
            let hot = x * (1. + 9. * amount);
            let soft = hot.tanh();
            let limit = hot / (1. + hot.powi(4)).sqrt().sqrt();
            let hard = (hot + h.low[i] * 2.).clamp(-1., 1.);
            let curve = blend(
                blend(soft, limit, (shape / 50.).min(1.)),
                hard,
                (shape / 50. - 1.).max(0.),
            );
            let y = blend(x, curve, amount);
            h.mid[i] = blend(h.mid[i], y, c.bite);
            let high = y - h.mid[i];
            let grit = y + crunch / 100. * ((high * 4.).sin() - high);
            h.damped[i] = blend(h.damped[i], grit, cutoff);
            let filtered = blend(h.damped[i], grit, ((damp - 18000.) / 2000.).max(0.));
            h.body[i] = blend(h.body[i], filtered, c.split);
            body[i] = h.body[i];
            top[i] = filtered - body[i];
        }
        let hi = peak(top);
        h.fast = blend(
            h.fast,
            hi,
            if hi > h.fast { c.rise } else { c.release * 4. },
        );
        h.slow = blend(h.slow, hi, c.release * 3.);
        let onset = ((h.fast - h.slow) / h.fast.max(1e-9)).max(0.);
        let emphasize = (1.
            + (attack + transient.abs()) / 100. * onset
            + transient / 100. * (1. - onset) * 0.8)
            .max(0.);
        let lo = peak(body);
        // Compare a short peak follower with a longer memory of the hit.
        // Using the resonator pole here would make short decays follow
        // every cycle, losing the ability to attenuate a falling envelope.
        h.bass_peak = lo.max(h.bass_peak * (1. - c.release * 0.35));
        h.bass_level = lo.max(h.bass_level * (1. - c.release * 4.));
        let pole = (-1000. * 3. * std::f64::consts::LN_10 / (rate * decay)).exp();
        let sustain = h.bass_level / h.bass_peak.max(1e-9);
        let weight = 1. + ((decay - 300.) / 300.).clamp(-1., 1.) * (1. - sustain.min(1.));
        let note = (12. * (tune / 440.).log2()).round();
        let hz = blend(tune, 440. * (note / 12.).exp2(), snap / 100.);
        let angle = TAU * hz / rate;
        let (sin, cos) = angle.sin_cos();
        let post = 10f64.powf(output / 20.);
        std::array::from_fn(|i| {
            let [re, im] = h.ring[i];
            let added = pole * (cos * re - sin * im) + body[i] * angle * 0.25;
            h.ring[i] = [added, pole * (sin * re + cos * im)];
            let sub = added.tanh() * bass / 100.;
            self.peak = self.peak.max(sub.abs() as f32);
            let wet = top[i] * emphasize + body[i] * weight + sub;
            let result = blend(dry[i], wet, mix / 100.) * post;
            let listen = blend(result, result - dry[i], delta / 100.);
            blend(listen, sub, solo / 100.).clamp(f32::MIN as f64, f32::MAX as f64) as f32
        })
    }
    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let (slots, len) =
            resolve_automated_slots(PreparedDrumBus::PARAMETERS, &self.config.admitted, values)?;
        let active_slots = &slots[..len];
        for (offset, frame) in frames.iter_mut().enumerate() {
            let effective = sample_automated_scalars(
                PreparedDrumBus::PARAMETERS,
                self.config.authored,
                active_slots,
                values,
                offset,
            )?;

            let out = self.process(*frame, effective);
            if !bypassed {
                *frame = out;
            }
        }
        Ok(())
    }
}
impl NativeProcessorRuntime for DrumBusRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.config.supports_parameter_automation(id)
    }

    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automated(frames, values, false)
    }

    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.process_automated(frames, values, true)
    }

    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        for frame in frames {
            *frame = self.process(*frame, self.config.authored);
        }
    }
    fn process_bypassed_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        for frame in frames {
            self.process(*frame, self.config.authored);
        }
    }
    fn take_dynamics_meter(&mut self) -> Option<hex_lattice::DynamicsMeter> {
        Some(hex_lattice::DynamicsMeter {
            post_input_peak: std::mem::take(&mut self.peak),
            ..Default::default()
        })
    }
    fn reset(&mut self) {
        *self = self.config.create_inline_runtime();
    }
    fn is_quiescent(&self) -> bool {
        self.history.silent == 0
    }

    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|source| source.config.rate == self.config.rate)
    }
    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(source) = previous.as_any().downcast_ref::<Self>()
            && source.config.rate == self.config.rate
        {
            self.history = source.history;
            self.current = source.current;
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
