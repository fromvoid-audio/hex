//! Serial insert processing on pad-local scratch, before compensation and summing.
//! The instrument runtime already supplies the primary/scratch transaction twins.
use super::*;
use crate::{
    EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry, NativeProcessorRuntime, OutputTail,
    PreparedNativeDevice,
};

pub(super) struct PreparedEffect {
    id: (NonZeroU8, DeviceTypeId),
    device: PreparedNativeDevice,
    gains: [f32; 2],
    runtime_bytes: usize,
    pub factory_bytes: usize,
    pub tail: u64,
}

impl PreparedEffect {
    pub(super) fn is_filter(&self) -> bool {
        self.id.1.as_str() == Ok("hex.filter")
    }

    pub fn prepare(
        registry: NativeDeviceRegistry<'_>,
        effect: &PadEffect,
        context: &DevicePreparationContext<'_>,
    ) -> Result<Self, DeviceContractError> {
        let state = &effect.state;
        let id = state.type_id();
        let device = registry.prepare_device(
            state,
            &DevicePreparationContext {
                sample_rate: context.sample_rate,
                tuning: context.tuning,
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )?;
        let (factory_bytes, tail) = if let Some(processor) = &device.processor {
            let OutputTail::Finite { max_tail_frames } = processor.output_tail() else {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            };
            if processor.algorithmic_latency_frames() != Some(0) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            let bytes = registry
                .definition(id)
                .and_then(|d| d.source_effect_factory_bytes())
                .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
            (bytes, max_tail_frames)
        } else {
            (0, 0)
        };
        let runtime_bytes = size_of::<Effect>()
            .checked_add(
                device
                    .processor
                    .as_ref()
                    .map_or(0, |p| p.declared_runtime_bytes()),
            )
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        Ok(Self {
            runtime_bytes,
            gains: [state.input_gain_linear(), state.output_gain_linear()],
            id: (effect.id, id),
            device,
            factory_bytes,
            tail,
        })
    }

    pub fn runtime_bytes(&self) -> usize {
        self.runtime_bytes
    }

    pub fn create(&self) -> Effect {
        Effect {
            id: self.id,
            gains: self.gains,
            matrix: self.device.matrix,
            processor: self.device.processor.as_ref().map(|p| p.create_runtime()),
            bytes: self.runtime_bytes(),
        }
    }
}

pub(super) struct Effect {
    pub(super) id: (NonZeroU8, DeviceTypeId),
    gains: [f32; 2],
    matrix: crate::StereoMatrix,
    processor: Option<Box<dyn NativeProcessorRuntime>>,
    pub bytes: usize,
}

impl Effect {
    pub fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) {
        apply_gain(frames, self.gains[0]);
        if !self.matrix.is_identity() {
            for frame in frames.iter_mut() {
                *frame = self.matrix.apply(*frame);
            }
        }
        if let Some(processor) = &mut self.processor {
            processor.process_block_with_clock(frames, clock, &EMPTY_DEVICE_RESOURCES);
        }
        apply_gain(frames, self.gains[1]);
    }

    pub fn quiet(&self) -> bool {
        self.processor.as_ref().is_none_or(|p| p.is_quiescent())
    }
    pub fn reset(&mut self) {
        if let Some(p) = &mut self.processor {
            p.reset();
        }
    }
    pub fn compatible(&self, old: &Self) -> bool {
        self.id == old.id
            && match (&self.processor, &old.processor) {
                (Some(new), Some(old)) => new.can_copy_history_from(old.as_ref()),
                (None, None) => true,
                _ => false,
            }
    }
    pub fn inherit(&mut self, old: &Self) {
        if let (Some(new), Some(old)) = (&mut self.processor, &old.processor) {
            new.copy_history_from(old.as_ref());
        }
    }
}

/// Check insert eligibility before committing a control-side rack edit.
pub fn validate_pad_effect(
    registry: NativeDeviceRegistry<'_>,
    effect: &PadEffect,
) -> Result<(), DeviceContractError> {
    PreparedEffect::prepare(
        registry,
        effect,
        &DevicePreparationContext {
            sample_rate: 48_000,
            tuning: crate::TuningTable::neutral(),
            resources: &EMPTY_DEVICE_RESOURCES,
        },
    )
    .map(|_| ())
}

fn apply_gain(frames: &mut [StereoFrame], gain: f32) {
    if gain != 1. {
        for frame in frames {
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }
}
