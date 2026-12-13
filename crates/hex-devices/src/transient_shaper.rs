//! Stereo-linked transient shaping with separate attack and sustain gains.
//! Three bounded peak envelopes distinguish fast onset motion and slower
//! decay. Neutral controls are transparent and processing adds no latency.
//!
//! State v1 stores little-endian f32 attack and sustain percentages.

use crate::{
    inline_owned::InlinePreparedProcessor,
    scalar_effect::{PrepareScalars, ScalarEffectDefinition, float_parameter},
};
use hex_dsp::{OnePoleSmoother, one_pole_coefficient};
use hex_lattice::{
    DeviceResources, NativeProcessorRuntime, OutputTail, PreparedNativeProcessor, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceState, ParameterDescriptor, ParameterId,
};
use std::any::Any;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.transient-shaper");
type Definition = ScalarEffectDefinition<PreparedTransientShaper, 2>;
pub static DEFINITION: Definition = Definition::new();

#[derive(Clone, Copy)]
struct Follower {
    rise: f64,
    fall: f64,
}

impl Follower {
    fn new(rate: u32, rise: f64, fall: f64) -> Result<Self, DeviceContractError> {
        let coefficient = |seconds| {
            one_pole_coefficient(rate, seconds)
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        Ok(Self {
            rise: coefficient(rise)?,
            fall: coefficient(fall)?,
        })
    }
}

/// Fixed-size prepared transient shaper coefficients.
#[derive(Clone, Copy)]
pub struct PreparedTransientShaper {
    rate: u32,
    envelopes: [Follower; 3],
    attack: OnePoleSmoother,
    sustain: OnePoleSmoother,
}

impl PrepareScalars<2> for PreparedTransientShaper {
    const TYPE_ID: DeviceTypeId = TYPE_ID;
    const NAME: &'static str = "transient shaper";
    const PARAMETERS: &'static [ParameterDescriptor; 2] = &[
        float_parameter(1, "attack", -100.0, 100.0, 0.0, "%"),
        float_parameter(2, "sustain", -100.0, 100.0, 0.0, "%"),
    ];

    fn prepare([attack, sustain]: [f32; 2], rate: u32) -> Result<Self, DeviceContractError> {
        let smoothing = one_pole_coefficient(rate, 0.005)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let smoother = |value| {
            OnePoleSmoother::from_coefficient(f64::from(value) / 100.0, smoothing)
                .and_then(|smoother| smoother.with_snap_epsilon(1e-8))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        Ok(Self {
            rate,
            envelopes: [
                Follower::new(rate, 0.0005, 0.022)?,
                Follower::new(rate, 0.012, 0.022)?,
                Follower::new(rate, 0.008, 0.13)?,
            ],
            attack: smoother(attack)?,
            sustain: smoother(sustain)?,
        })
    }
}

impl PreparedTransientShaper {
    /// Prepare validated authored settings for the closed native effect host.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        automated: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        Definition::prepare_owned(state, rate, automated)
    }
}

impl PreparedNativeProcessor for PreparedTransientShaper {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_runtime_bytes(&self) -> usize {
        size_of::<TransientShaperRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(self.create_inline_runtime())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn supports_smoothed_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
}

impl InlinePreparedProcessor for PreparedTransientShaper {
    type Runtime = TransientShaperRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        TransientShaperRuntime {
            config: *self,
            levels: [0.0; 3],
            attack: self.attack,
            sustain: self.sustain,
        }
    }
}

/// Fixed-size transactional envelope history.
#[derive(Clone, Copy)]
pub struct TransientShaperRuntime {
    config: PreparedTransientShaper,
    levels: [f64; 3],
    attack: OnePoleSmoother,
    sustain: OnePoleSmoother,
}

impl TransientShaperRuntime {
    fn gain(&mut self, input: StereoFrame) -> f64 {
        let peak = f64::from(input[0].abs().max(input[1].abs()));
        for (level, follower) in self.levels.iter_mut().zip(self.config.envelopes) {
            let coefficient = if peak > *level {
                follower.rise
            } else {
                follower.fall
            };
            *level += coefficient * (peak - *level);
            if *level < 1e-12 {
                *level = 0.0;
            }
        }
        let [fast, slow, held] = self.levels;
        let attack = (fast - slow).max(0.0) / fast.max(1e-9);
        let sustain = (held - fast).max(0.0) / held.max(1e-9);
        (1.0 + 0.9 * (self.attack.advance() * attack + self.sustain.advance() * sustain)).max(0.1)
    }
}

impl NativeProcessorRuntime for TransientShaperRuntime {
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        for frame in frames {
            let gain = self.gain(*frame);
            for sample in frame {
                *sample = (f64::from(*sample) * gain)
                    .clamp(f64::from(f32::MIN), f64::from(f32::MAX))
                    as f32;
            }
        }
    }

    fn process_bypassed_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        for frame in frames {
            self.gain(*frame);
        }
    }

    fn reset(&mut self) {
        *self = self.config.create_inline_runtime();
    }
    fn is_quiescent(&self) -> bool {
        true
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
            self.levels = source.levels;
            self.attack.inherit_value(&source.attack);
            self.sustain.inherit_value(&source.sustain);
        }
    }
    fn can_retarget_parameters_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        self.can_copy_history_from(previous)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Normalized output envelope for a reference hit at 48 kHz, sampled every
/// millisecond. Use the actual detector to derive the two independent gain
/// contributions once. The runtime combines those terms linearly before applying its gain floor.
pub fn reference_hit(attack: f32, sustain: f32) -> [[f32; 2]; 128] {
    static HIT: std::sync::OnceLock<[[f32; 3]; 128]> = std::sync::OnceLock::new();
    let hit = HIT.get_or_init(|| {
        let prepare = |settings| {
            PreparedTransientShaper::prepare(settings, 48_000)
                .expect("fixed reference hit settings are valid")
                .create_inline_runtime()
        };
        let mut onset = prepare([100., 0.]);
        let mut tail = prepare([0., 100.]);
        std::array::from_fn(|i| {
            let input = 0.5 * (-(i as f32) / 55.).exp();
            let frame = [input; 2];
            let mut a = 0.;
            let mut b = 0.;
            for _ in 0..48 {
                a = onset.gain(frame);
                b = tail.gain(frame);
            }
            [input, (a - 1.) as f32, (b - 1.) as f32]
        })
    });
    std::array::from_fn(|i| {
        let [input, onset, tail] = hit[i];
        let gain = (1. + (attack * onset + sustain * tail) / 100.).max(0.1);
        [i as f32 / 127., input * gain]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice::EMPTY_DEVICE_RESOURCES;

    #[test]
    fn reference_hit_matches_the_processor_at_mixed_settings() {
        let settings = [72., -81.];
        let mut runtime = PreparedTransientShaper::prepare(settings, 48_000)
            .unwrap()
            .create_inline_runtime();
        for (i, [_, level]) in reference_hit(settings[0], settings[1])
            .into_iter()
            .enumerate()
        {
            let mut frames = [[0.5 * (-(i as f32) / 55.).exp(); 2]; 48];
            runtime.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
            assert!((level - frames[47][0]).abs() < 1e-6);
        }
    }

    #[test]
    fn shapes_the_attack_and_tail_independently_and_keeps_stereo_linked() {
        let mut input = [[0.0; 2]; 6_000];
        for frame in &mut input[256..2_560] {
            *frame = [0.5, 0.25];
        }
        for frame in &mut input[2_560..] {
            *frame = [0.1, 0.05];
        }
        let render = |values| {
            let mut output = input;
            let mut runtime = PreparedTransientShaper::prepare(values, 48_000)
                .unwrap()
                .create_inline_runtime();
            for block in output.chunks_mut(31) {
                runtime.process_block(block, &EMPTY_DEVICE_RESOURCES);
            }
            output
        };
        assert_eq!(render([0.0, 0.0]), input);
        let thrust = render([100.0, 0.0]);
        let softened = render([-100.0, 0.0]);
        let more_tail = render([0.0, 100.0]);
        let less_tail = render([0.0, -100.0]);
        assert!(thrust[270][0] > input[270][0] * 1.5);
        assert!(softened[270][0] < input[270][0] * 0.5);
        assert_eq!(more_tail[270], input[270]);
        assert!(more_tail[4_000][0] > input[4_000][0] * 1.3);
        assert!(less_tail[4_000][0] < input[4_000][0] * 0.7);
        assert_eq!(thrust[270][1], thrust[270][0] * 0.5);
        assert_eq!(more_tail[4_000][1], more_tail[4_000][0] * 0.5);
    }
}
