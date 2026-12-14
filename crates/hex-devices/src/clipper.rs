//! 2× oversampled stereo hard clipper. Only the clipping correction is
//! decimated and added to an exact delayed dry path. This avoids filtering
//! clean material. A final sample ceiling contains reconstruction overshoot.
//!
//! State v1 stores little-endian f32 drive and ceiling in dB.

use crate::{
    inline_owned::InlinePreparedProcessor,
    scalar_effect::{
        PrepareScalars, ScalarEffectDefinition, float_parameter, parameter_index,
        resolve_automated_slots, sample_automated_scalars, scalar_semantics,
    },
};
use hex_dsp::{Halfband2x, Halfband2xKernel, OnePoleSmoother, one_pole_coefficient};
use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, NativeProcessorRuntime,
    OutputTail, PreparedNativeProcessor, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, NativeDeviceState, ParameterDescriptor, ParameterId,
    ParameterSemantics,
};
use std::any::Any;

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.clipper");
type Definition = ScalarEffectDefinition<PreparedClipper, 2>;
pub static DEFINITION: Definition = Definition::new();

const TAPS: usize = 23;
const HISTORY: usize = TAPS.div_ceil(2);
const LATENCY: u32 = ((TAPS - 1) / 2) as u32;

/// Prepared halfband kernel and linear level targets.
#[derive(Clone, Copy)]
pub struct PreparedClipper {
    rate: u32,
    authored: [f32; 2],
    admitted: [bool; 2],
    kernel: &'static Halfband2xKernel<TAPS, HISTORY>,
    drive: OnePoleSmoother,
    ceiling: OnePoleSmoother,
}

impl PrepareScalars<2> for PreparedClipper {
    const TYPE_ID: DeviceTypeId = TYPE_ID;
    const NAME: &'static str = "clipper";
    const PARAMETERS: &'static [ParameterDescriptor; 2] = &[
        float_parameter(1, "drive", 0.0, 24.0, 0.0, "db"),
        float_parameter(2, "ceiling", -24.0, 0.0, 0.0, "db"),
    ];

    fn prepare_with_automation(
        [drive, ceiling]: [f32; 2],
        rate: u32,
        admitted: [bool; 2],
    ) -> Result<Self, DeviceContractError> {
        let smoothing = one_pole_coefficient(rate, 0.005)
            .map_err(|_| DeviceContractError::InvalidParameterValue)?;
        let smoother = |db| {
            OnePoleSmoother::from_coefficient(10.0_f64.powf(f64::from(db) / 20.0), smoothing)
                .and_then(|smoother| smoother.with_snap_epsilon(1e-8))
                .map_err(|_| DeviceContractError::InvalidParameterValue)
        };
        Ok(Self {
            rate,
            authored: [drive, ceiling],
            admitted,
            kernel: Halfband2xKernel::shared_blackman(),
            drive: smoother(drive)?,
            ceiling: smoother(ceiling)?,
        })
    }
}

impl PreparedClipper {
    /// Prepare validated authored settings for the closed native effect host.
    pub fn prepare_owned(
        state: &NativeDeviceState,
        rate: u32,
        automated: &[ParameterId],
    ) -> Result<Self, DeviceContractError> {
        Definition::prepare_owned(state, rate, automated)
    }
}

impl PreparedNativeProcessor for PreparedClipper {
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
        size_of::<ClipperRuntime>()
    }
    fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
        Box::new(self.create_inline_runtime())
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(LATENCY)
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite {
            max_tail_frames: u64::from(LATENCY),
        }
    }
    fn supports_latency_aligned_bypass(&self) -> bool {
        true
    }
    fn supports_power_off(&self) -> bool {
        true
    }
}

impl InlinePreparedProcessor for PreparedClipper {
    type Runtime = ClipperRuntime;
    fn create_inline_runtime(&self) -> Self::Runtime {
        ClipperRuntime {
            config: *self,
            lanes: [Halfband2x::new(); 2],
            drive: self.drive,
            ceiling: self.ceiling,
        }
    }
}

/// Fixed-size transactional oversampling histories.
#[derive(Clone, Copy)]
pub struct ClipperRuntime {
    config: PreparedClipper,
    lanes: [Halfband2x<TAPS, HISTORY>; 2],
    drive: OnePoleSmoother,
    ceiling: OnePoleSmoother,
}

impl ClipperRuntime {
    fn tick(&mut self, frame: StereoFrame) -> StereoFrame {
        let drive = self.drive.advance();
        let ceiling = self.ceiling.advance();
        let mut output = frame;
        for (sample, lane) in output.iter_mut().zip(&mut self.lanes) {
            let driven = f64::from(*sample) * drive;
            let (dry, residual) = lane.process_sample(driven, self.config.kernel, |input| {
                input.clamp(-ceiling, ceiling) - input
            });
            *sample = (dry + residual).clamp(-ceiling, ceiling) as f32;
        }
        output
    }
    fn apply_scalars(&mut self, [drive, ceiling]: [f32; 2]) {
        self.drive
            .set_target(10.0_f64.powf(f64::from(drive) / 20.0));
        self.ceiling
            .set_target(10.0_f64.powf(f64::from(ceiling) / 20.0));
    }

    fn process_automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), DeviceContractError> {
        let (slots, len) =
            resolve_automated_slots(PreparedClipper::PARAMETERS, &self.config.admitted, values)?;
        let active_slots = &slots[..len];
        for (offset, frame) in frames.iter_mut().enumerate() {
            let effective = sample_automated_scalars(
                PreparedClipper::PARAMETERS,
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

impl NativeProcessorRuntime for ClipperRuntime {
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
        for frame in frames {
            self.tick(*frame);
        }
    }

    fn reset(&mut self) {
        *self = self.config.create_inline_runtime();
    }
    fn is_quiescent(&self) -> bool {
        self.lanes.iter().all(Halfband2x::is_clear)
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
            self.lanes = source.lanes;
            self.drive.inherit_value(&source.drive);
            self.ceiling.inherit_value(&source.ceiling);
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
    use hex_lattice::EMPTY_DEVICE_RESOURCES;

    #[test]
    fn preserves_clean_material_and_clips_both_polarities_at_the_ceiling() {
        let prepared = PreparedClipper::prepare([0.0, -6.0], 48_000).unwrap();
        let mut input = [[0.0; 2]; 160];
        input[16] = [0.25, -0.125];
        input[48..96].fill([1.0, -1.0]);
        let ceiling = 10.0_f64.powf(-6.0 / 20.0) as f32;
        let mut reference = None;
        for block in [1, 13, 64, 256] {
            let mut output = input;
            let mut runtime = prepared.create_inline_runtime();
            for frames in output.chunks_mut(block) {
                runtime.process_block(frames, &EMPTY_DEVICE_RESOURCES);
            }
            assert_eq!(output[..LATENCY as usize], [[0.0; 2]; LATENCY as usize]);
            assert_eq!(output[16 + LATENCY as usize], input[16]);
            assert!(
                output
                    .iter()
                    .flatten()
                    .all(|sample| sample.abs() <= ceiling)
            );
            assert!((output[80][0] - ceiling).abs() < 1e-5);
            assert_eq!(output[80][0], -output[80][1]);
            if let Some(reference) = reference {
                assert_eq!(output, reference);
            }
            reference = Some(output);
        }
    }

    #[test]
    fn drives_sub_ceiling_audio_into_clipping() {
        let input = [[0.375, -0.375]; 96];
        for (drive, expected) in [(0.0, 0.375), (12.0, 1.0)] {
            let prepared = PreparedClipper::prepare([drive, 0.0], 48_000).unwrap();
            let mut output = input;
            prepared
                .create_inline_runtime()
                .process_block(&mut output, &EMPTY_DEVICE_RESOURCES);
            assert!((output[64][0] - expected).abs() < 1e-5);
            assert_eq!(output[64][0], -output[64][1]);
        }
    }

    #[test]
    fn automates_drive_and_ceiling_smoothly_and_rejects_unadmitted_ids() {
        use hex_lattice::NativeDeviceDefinition;
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterAutomation, ParameterValue};
        struct Fixed {
            ids: Vec<ParameterId>,
            drive: f32,
            ceiling: f32,
        }
        impl NativeParameterAutomation for Fixed {
            fn parameter_ids(&self) -> &[ParameterId] {
                &self.ids
            }
            fn value_at(&self, parameter: ParameterId, _offset: usize) -> Option<ParameterValue> {
                match parameter.value() {
                    1 => Some(ParameterValue::Float(self.drive)),
                    2 => Some(ParameterValue::Float(self.ceiling)),
                    _ => None,
                }
            }
        }

        let state = DEFINITION.default_state().unwrap();
        let ids = [ParameterId::from_static(1), ParameterId::from_static(2)];
        for id in ids {
            assert_eq!(
                DEFINITION.supports_parameter_automation(&state, id),
                Ok(true)
            );
            let semantics = DEFINITION
                .parameter_semantics_for_state(&state, id)
                .unwrap()
                .expect("clipper semantics");
            assert_eq!(
                semantics.automation,
                ParameterAutomation::DeviceArrangementEnvelope
            );
        }

        let prepared = PreparedClipper::prepare_owned(&state, 48_000, &ids).unwrap();
        let mut runtime = prepared.create_inline_runtime();
        let mut output = [[0.5, -0.5]; 2048];
        runtime
            .process_block_with_automation(
                &mut output,
                None,
                &Fixed {
                    ids: ids.to_vec(),
                    drive: 12.0,
                    ceiling: -6.0,
                },
                &EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        let ceiling = 10.0_f64.powf(-6.0 / 20.0) as f32;
        assert!(output[120][0] > ceiling && output[120][0] < 1.0);
        assert!((output[2000][0] - ceiling).abs() < 1e-3);
        assert!(output.iter().flatten().all(|s| s.is_finite()));

        // Reject unadmitted parameter ID on a runtime prepared with only drive.
        let drive_only = PreparedClipper::prepare_owned(&state, 48_000, &[ids[0]]).unwrap();
        let mut drive_runtime = drive_only.create_inline_runtime();
        let mut scratch = [[0.25; 2]; 16];
        assert_eq!(
            drive_runtime.process_block_with_automation(
                &mut scratch,
                None,
                &Fixed {
                    ids: ids.to_vec(),
                    drive: 6.0,
                    ceiling: -3.0,
                },
                &EMPTY_DEVICE_RESOURCES,
            ),
            Err(DeviceContractError::UnknownParameter)
        );
    }
}
