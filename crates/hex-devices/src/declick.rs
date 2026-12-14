//! Restore isolated impulses with a short, fixed lookahead. Both edges must be
//! abrupt compared to the nearby waveform and the signal must return near its
//! previous level. Sustained attacks and ambiguous material pass through.
//! The repaired interval is interpolated between intact samples. Detection
//! is independent per channel, and output outside repairs is unchanged apart
//! from the declared delay.
//!
//! State v1 stores one little-endian f32 sensitivity percentage.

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
    DeviceContractError, DeviceTypeId, ParameterDescriptor, ParameterId, ParameterSemantics,
    ParameterSmoothing,
};
use std::any::Any;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.declick");
type Definition = ScalarEffectDefinition<PreparedDeclick, 1>;
pub static DEFINITION: Definition = Definition::new();

const RING: usize = 32;
const HISTORY: usize = 4;
const MAX_WIDTH: usize = 12;

/// Fixed-size prepared declick configuration.
#[derive(Clone, Copy)]
pub struct PreparedDeclick {
    authored: [f32; 1],
    admitted: [bool; 1],
    max_width: usize,
    floor: f64,
    contrast: f64,
    enabled: bool,
}

impl PrepareScalars<1> for PreparedDeclick {
    const TYPE_ID: DeviceTypeId = TYPE_ID;
    const NAME: &'static str = "declick";
    const PARAMETERS: &'static [ParameterDescriptor; 1] =
        &[float_parameter(1, "sensitivity", 0.0, 100.0, 45.0, "%")];
    const SMOOTHING: ParameterSmoothing = ParameterSmoothing::None;

    fn prepare_with_automation(
        [sensitivity]: [f32; 1],
        rate: u32,
        admitted: [bool; 1],
    ) -> Result<Self, DeviceContractError> {
        let (floor, contrast, enabled) = declick_thresholds(sensitivity);
        Ok(Self {
            authored: [sensitivity],
            admitted,
            max_width: ((rate / 4_000) as usize).clamp(2, MAX_WIDTH),
            floor,
            contrast,
            enabled,
        })
    }
}

#[inline]
fn declick_thresholds(sensitivity: f32) -> (f64, f64, bool) {
    let amount = f64::from(sensitivity) / 100.0;
    (
        0.035 - amount * 0.025,
        6.0 - amount * 3.5,
        sensitivity > 0.0,
    )
}

impl PreparedDeclick {
    /// Prepare validated authored settings for the closed native effect host.
    pub fn prepare_owned(
        state: &hex_lattice_contract::NativeDeviceState,
        rate: u32,
        automated: &[hex_lattice_contract::ParameterId],
    ) -> Result<Self, DeviceContractError> {
        Definition::prepare_owned(state, rate, automated)
    }

    fn delay(self) -> usize {
        self.max_width + HISTORY
    }
}

impl PreparedNativeProcessor for PreparedDeclick {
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
        size_of::<DeclickRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(self.create_inline_runtime())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.delay() as u32)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: self.max_width as u64,
        }
    }
    fn supports_latency_aligned_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
}

impl InlinePreparedProcessor for PreparedDeclick {
    type Runtime = DeclickRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        DeclickRuntime {
            config: *self,
            floor: self.floor,
            contrast: self.contrast,
            enabled: self.enabled,
            samples: [[0.0; 2]; RING],
            written: 0,
            filled: 0,
            tail: 0,
            repairs: [Repair::default(); 2],
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Repair {
    left: usize,
    step: f64,
    next: f64,
}

/// Bounded transactional DSP history. Every repair reads the original input.
#[derive(Clone, Copy)]
pub struct DeclickRuntime {
    config: PreparedDeclick,
    floor: f64,
    contrast: f64,
    enabled: bool,
    samples: [StereoFrame; RING],
    written: usize,
    filled: usize,
    tail: usize,
    repairs: [Repair; 2],
}

impl DeclickRuntime {
    fn apply_scalars(&mut self, [sensitivity]: [f32; 1]) {
        let (floor, contrast, enabled) = declick_thresholds(sensitivity);
        self.floor = floor;
        self.contrast = contrast;
        self.enabled = enabled;
        if !enabled {
            self.repairs = [Repair::default(); 2];
        }
    }

    fn candidate(&self, center: usize, channel: usize) -> Option<Repair> {
        let at = |offset: usize| f64::from(self.samples[(center + offset) & (RING - 1)][channel]);
        let before = at(RING - 1);
        let first = at(0);
        let leading_edge = first - before;
        if leading_edge.abs() <= self.floor {
            return None;
        }
        let pre_motion = (1..HISTORY).fold(0.0_f64, |peak, i| {
            peak.max((at(RING - i) - at(RING - i - 1)).abs())
        });
        let threshold = (pre_motion * self.contrast).max(self.floor);
        if leading_edge.abs() <= threshold {
            return None;
        }
        let sign = leading_edge.signum();
        let mut weakest = leading_edge.abs();
        for width in 1..=self.config.max_width {
            let after = at(width);
            let trailing_edge = sign * (at(width - 1) - after);
            let baseline_change = (after - before).abs();
            let maximum_baseline_change =
                (leading_edge.abs() * 0.2).max(pre_motion * (width + 1) as f64);
            if trailing_edge > threshold && baseline_change <= maximum_baseline_change {
                let post_motion = (0..HISTORY).fold(0.0_f64, |peak, i| {
                    peak.max((at(width + i + 1) - at(width + i)).abs())
                });
                let prominent = leading_edge.abs().min(trailing_edge);
                if post_motion * self.contrast < prominent && weakest > baseline_change + self.floor
                {
                    let step = (after - before) / (width + 1) as f64;
                    return Some(Repair {
                        left: width,
                        step,
                        next: before + step,
                    });
                }
            }
            weakest = weakest.min(sign * (after - before));
            if weakest <= self.floor {
                return None;
            }
        }
        None
    }

    fn tick(&mut self, input: StereoFrame) -> StereoFrame {
        self.samples[self.written] = input;
        let delay = self.config.delay();
        let center = (self.written + RING - delay) & (RING - 1);
        self.written = (self.written + 1) & (RING - 1);
        self.filled = (self.filled + 1).min(RING);
        if input == [0.0; 2] {
            self.tail = self.tail.saturating_sub(1);
        } else {
            self.tail = delay + self.config.max_width;
        }
        let mut output = self.samples[center];
        if self.enabled && self.filled > delay + HISTORY {
            for (channel, sample) in output.iter_mut().enumerate() {
                if self.repairs[channel].left == 0
                    && let Some(repair) = self.candidate(center, channel)
                {
                    self.repairs[channel] = repair;
                }
                let repair = &mut self.repairs[channel];
                if repair.left != 0 {
                    *sample = repair.next as f32;
                    repair.left -= 1;
                    repair.next += repair.step;
                }
            }
        }
        output
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let (slots, len) =
            resolve_automated_slots(PreparedDeclick::PARAMETERS, &self.config.admitted, values)?;
        let active_slots = &slots[..len];
        for (offset, frame) in frames.iter_mut().enumerate() {
            let effective = sample_automated_scalars(
                PreparedDeclick::PARAMETERS,
                self.config.authored,
                active_slots,
                values,
                offset,
            )?;
            self.apply_scalars(effective);
            let processed = self.tick(*frame);
            if !bypassed {
                *frame = processed;
            }
        }
        Ok(())
    }
}

impl NativeProcessorRuntime for DeclickRuntime {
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
            *frame = self.tick(*frame);
        }
    }

    fn process_bypassed_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        for &frame in frames.iter() {
            self.tick(frame);
        }
    }

    fn reset(&mut self) {
        *self = self.config.create_inline_runtime();
    }
    fn is_quiescent(&self) -> bool {
        self.tail == 0
    }

    fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|source| source.config.max_width == self.config.max_width)
    }

    fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
        if let Some(source) = previous.as_any().downcast_ref::<Self>()
            && source.config.max_width == self.config.max_width
        {
            let config = self.config;
            let (floor, contrast, enabled) = (self.floor, self.contrast, self.enabled);
            *self = Self {
                config,
                floor,
                contrast,
                enabled,
                ..*source
            };
            if !self.enabled {
                self.repairs = [Repair::default(); 2];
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

#[cfg(test)]
mod tests;
