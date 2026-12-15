//! Serial insert processing on pad-local scratch, before compensation and summing.
//! The instrument runtime already supplies the primary/scratch transaction twins.
use super::*;
use crate::{
    EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry, NativeProcessorRuntime, OutputTail,
    OwnedProcessorRuntime, PreparedProcessorFactory, PreparedRuntimeDevice,
};

pub(super) struct PreparedEffect {
    id: (NonZeroU8, DeviceTypeId),
    device: PreparedRuntimeDevice,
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
        let ctx = DevicePreparationContext {
            sample_rate: context.sample_rate,
            tuning: context.tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        // Preserve the established pad implementation for dual-path stock
        // processors. An owned-only processor must opt in to rack history.
        let device = match registry.prepare_device(state, &ctx) {
            Ok(legacy) => PreparedRuntimeDevice {
                matrix: legacy.matrix,
                processor: legacy
                    .processor
                    .map(|p| PreparedProcessorFactory::Legacy(std::sync::Arc::from(p))),
            },
            Err(DeviceContractError::UnsupportedProcessingClass) => {
                registry.prepare_runtime_device(state, &ctx)?
            }
            Err(error) => return Err(error),
        };
        let (factory_bytes, tail, storage) = if let Some(processor) = &device.processor {
            let OutputTail::Finite { max_tail_frames } = processor.output_tail() else {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            };
            if processor.algorithmic_latency_frames() != Some(0) {
                return Err(DeviceContractError::UnsupportedProcessingClass);
            }
            let (bytes, storage) = match processor {
                PreparedProcessorFactory::Legacy(p) => (
                    registry
                        .definition(id)
                        .and_then(|d| d.source_effect_factory_bytes())
                        .ok_or(DeviceContractError::UnsupportedProcessingClass)?,
                    p.declared_runtime_bytes(),
                ),
                PreparedProcessorFactory::Owned(p) => {
                    let heap = p
                        .pad_factory_heap_bytes()
                        .ok_or(DeviceContractError::UnsupportedProcessingClass)?;
                    let bytes = processor
                        .native_factory_arc_bytes()
                        .and_then(|n| n.checked_add(heap))
                        .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
                    (bytes, p.declared_pair_bytes())
                }
                _ => return Err(DeviceContractError::UnsupportedProcessingClass),
            };
            (bytes, max_tail_frames, storage)
        } else {
            (0, 0, 0)
        };
        let runtime_bytes = size_of::<Effect>()
            .checked_add(storage)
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
            processor: match &self.device.processor {
                None => Processor::Matrix,
                Some(PreparedProcessorFactory::Legacy(p)) => Processor::Legacy(p.create_runtime()),
                Some(PreparedProcessorFactory::Owned(p)) => match p.create_runtime() {
                    Ok(runtime)
                        if runtime
                            .fixed_storage_pair_bytes()
                            .is_some_and(|n| n <= p.declared_pair_bytes()) =>
                    {
                        Processor::Owned(runtime)
                    }
                    _ => Processor::Unavailable,
                },
                _ => Processor::Unavailable,
            },
            bytes: self.runtime_bytes(),
        }
    }
}

enum Processor {
    Matrix,
    Legacy(Box<dyn NativeProcessorRuntime>),
    Owned(Box<dyn OwnedProcessorRuntime>),
    Unavailable,
}

pub(super) struct Effect {
    pub(super) id: (NonZeroU8, DeviceTypeId),
    gains: [f32; 2],
    matrix: crate::StereoMatrix,
    processor: Processor,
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
        match &mut self.processor {
            Processor::Matrix => {}
            Processor::Legacy(p) => {
                p.process_block_with_clock(frames, clock, &EMPTY_DEVICE_RESOURCES)
            }
            Processor::Owned(p) => {
                // Commit only inside this scratch rack. Outer rollback discards
                // its history by copying the unchanged primary before reuse.
                p.begin_block();
                p.process_block_with_clock(frames, clock, &EMPTY_DEVICE_RESOURCES);
                p.commit_block();
            }
            Processor::Unavailable => frames.fill([0.; 2]),
        }
        apply_gain(frames, self.gains[1]);
    }

    pub fn available(&self) -> bool {
        !matches!(self.processor, Processor::Unavailable)
    }

    pub fn quiet(&self) -> bool {
        match &self.processor {
            Processor::Legacy(p) => p.is_quiescent(),
            Processor::Owned(p) => p.committed_is_quiescent(),
            Processor::Matrix => true,
            Processor::Unavailable => false,
        }
    }
    pub fn reset(&mut self) {
        match &mut self.processor {
            Processor::Legacy(p) => p.reset(),
            Processor::Owned(p) => p.reset(),
            _ => {}
        }
    }
    pub fn compatible(&self, old: &Self) -> bool {
        self.id == old.id
            && match (&self.processor, &old.processor) {
                (Processor::Legacy(new), Processor::Legacy(old)) => {
                    new.can_copy_history_from(old.as_ref())
                }
                (Processor::Owned(new), Processor::Owned(old)) => {
                    new.can_inherit_from(old.as_ref())
                }
                (Processor::Matrix, Processor::Matrix) => true,
                _ => false,
            }
    }
    pub fn inherit(&mut self, old: &Self) {
        match (&mut self.processor, &old.processor) {
            (Processor::Legacy(new), Processor::Legacy(old)) => new.copy_history_from(old.as_ref()),
            (Processor::Owned(new), Processor::Owned(old)) => new.inherit_from(old.as_ref()),
            _ => {}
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
