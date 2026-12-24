//! Parallel insert around a contiguous prepared subtree. The host still runs
//! every child normally, including foreign workers and stage-by-stage clocks.
//! The parent queues aligned dry samples until the last child emits them.
use crate::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, OutputTail,
    OwnedProcessorRuntime, PreparedOwnedProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError as Error, ParameterDescriptor, ParameterId, ParameterValue,
};
use std::any::Any;

pub const MIX: ParameterId = ParameterId::from_static(1);
pub const DESCRIPTOR: ParameterDescriptor = ParameterDescriptor {
    id: MIX,
    label: hex_lattice_contract::ParameterLabel::from_static("mix"),
    kind: hex_lattice_contract::ParameterKind::Float {
        min: 0.0,
        max: 100.0,
        unit: Some("%"),
    },
    default: ParameterValue::Float(50.0),
    presentation: hex_lattice_contract::ParameterPresentation::Linear,
};
const BLOCK: usize = crate::MAX_MODULATION_BLOCK_FRAMES;
const MAX_DELAY: usize = crate::MAX_MAIN_PASS_DELAY_FRAMES as usize;

pub struct PreparedContainer {
    mix: f32,
    children: usize,
}

impl PreparedContainer {
    pub fn new(mix: f32, children: usize) -> Result<Self, Error> {
        if !(0.0..=100.0).contains(&mix) {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self {
            mix: mix / 100.0,
            children,
        })
    }
}

impl PreparedOwnedProcessorRuntime for PreparedContainer {
    fn runtime_version(&self) -> u32 {
        1
    }
    fn declared_pair_bytes(&self) -> usize {
        ContainerRuntime::BYTES
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(0)
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        id == MIX
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        (id == MIX).then_some(DESCRIPTOR)
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, Error> {
        Ok(Box::new(ContainerRuntime {
            children: self.children,
            mix: self.mix,
            latency: 0,
            committed: History::new(self.mix),
            scratch: History::new(self.mix),
            pending: vec![[0.0; 3]; BLOCK].into_boxed_slice(),
            read: 0,
            written: 0,
        }))
    }
}

struct History {
    delay: Box<[StereoFrame]>,
    cursor: usize,
    mix: f32,
    remaining: usize,
}

impl History {
    fn new(mix: f32) -> Self {
        Self {
            delay: vec![[0.0; 2]; MAX_DELAY].into_boxed_slice(),
            cursor: 0,
            mix,
            remaining: 0,
        }
    }
    fn copy(&mut self, from: &Self, latency: usize) {
        self.delay[..latency].copy_from_slice(&from.delay[..latency]);
        self.cursor = from.cursor;
        self.mix = from.mix;
        self.remaining = from.remaining;
    }
}

pub struct ContainerRuntime {
    pub(crate) children: usize,
    mix: f32,
    latency: usize,
    committed: History,
    scratch: History,
    pending: Box<[[f32; 3]]>,
    read: usize,
    written: usize,
}

impl ContainerRuntime {
    const BYTES: usize = size_of::<Self>()
        + 2 * MAX_DELAY * size_of::<StereoFrame>()
        + BLOCK * size_of::<[f32; 3]>();
    pub fn control_storage(&self) -> usize {
        size_of::<Self>()
            + size_of_val(&*self.pending)
            + size_of_val(&*self.committed.delay)
            + size_of_val(&*self.scratch.delay)
    }
    pub(crate) fn set_latency(&mut self, frames: usize) -> Result<(), Error> {
        if frames > MAX_DELAY {
            return Err(Error::UnsupportedProcessingClass);
        }
        self.latency = frames;
        Ok(())
    }
    fn capture(
        &mut self,
        frames: &[StereoFrame],
        automation: Option<&dyn NativeParameterAutomation>,
    ) -> Result<(), Error> {
        if self.children == 0 {
            return Ok(());
        }
        if self.read == self.written {
            self.read = 0;
            self.written = 0;
        }
        let slots = self
            .pending
            .get_mut(self.written..)
            .and_then(|v| v.get_mut(..frames.len()))
            .ok_or(Error::InvalidDescriptor)?;
        let constant = automation.is_some_and(|a| a.has_constant_values::<1>(frames.len()));
        let mut wet = self.mix;
        for (index, (slot, &input)) in slots.iter_mut().zip(frames).enumerate() {
            if index == 0 || !constant {
                wet = match automation.and_then(|a| a.value_at(MIX, index)) {
                    None => self.mix,
                    Some(ParameterValue::Float(v)) if (0.0..=100.0).contains(&v) => v / 100.0,
                    _ => return Err(Error::InvalidParameterValue),
                };
            }
            let h = &mut self.scratch;
            let dry = if self.latency == 0 {
                input
            } else {
                let dry = std::mem::replace(&mut h.delay[h.cursor], input);
                h.cursor = (h.cursor + 1) % self.latency;
                h.remaining = if input == [0.0; 2] {
                    h.remaining.saturating_sub(1)
                } else {
                    self.latency
                };
                dry
            };
            h.mix += (wet - h.mix).clamp(-1.0 / 128.0, 1.0 / 128.0);
            *slot = [dry[0], dry[1], h.mix];
        }
        self.written += frames.len();
        Ok(())
    }
    pub(crate) fn finish(&mut self, frames: &mut [StereoFrame]) -> Result<(), Error> {
        let queued = self
            .pending
            .get(self.read..self.written)
            .and_then(|v| v.get(..frames.len()))
            .ok_or(Error::InvalidDescriptor)?;
        for (frame, &[l, r, wet]) in frames.iter_mut().zip(queued) {
            *frame = [
                l * (1.0 - wet) + frame[0] * wet,
                r * (1.0 - wet) + frame[1] * wet,
            ];
        }
        self.read += frames.len();
        Ok(())
    }
}

impl OwnedProcessorRuntime for ContainerRuntime {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        Some(self.control_storage())
    }
    fn begin_block(&mut self) {
        self.scratch.copy(&self.committed, self.latency);
        self.read = 0;
        self.written = 0;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        if self.capture(frames, None).is_err() {
            self.written = 0;
        }
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        id == MIX
    }
    fn validate_live_transient_parameter(
        &self,
        id: ParameterId,
        value: ParameterValue,
    ) -> Result<(), Error> {
        if id == MIX && matches!(value,ParameterValue::Float(v) if (0.0..=100.0).contains(&v)) {
            Ok(())
        } else {
            Err(Error::InvalidParameterValue)
        }
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        _: &dyn DeviceResources,
    ) -> Result<(), Error> {
        self.capture(frames, Some(automation))
    }
    fn commit_block(&mut self) {
        std::mem::swap(&mut self.committed, &mut self.scratch);
    }
    fn rollback_block(&mut self) {
        self.begin_block();
    }
    fn reset(&mut self) {
        self.committed.delay.fill([0.0; 2]);
        self.committed.cursor = 0;
        self.committed.remaining = 0;
        self.committed.mix = self.mix;
        self.begin_block();
    }
    fn committed_is_quiescent(&self) -> bool {
        self.committed.remaining == 0
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.scratch.remaining == 0
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|o| o.latency == self.latency)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if let Some(o) = old
            .as_any()
            .downcast_ref::<Self>()
            .filter(|o| o.latency == self.latency)
        {
            self.committed.copy(&o.committed, self.latency);
            self.begin_block();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance, ProcessorChainOwner,
        StereoMatrix,
        foreign::{ForeignProcessorNode, ForeignProcessors, PreparedForeignProcessor},
    };
    use hex_lattice_contract::{
        CLAP_DEVICE_TYPE_ID, DeviceTypeId, NativeDeviceState, VST3_DEVICE_TYPE_ID,
    };
    use std::sync::Arc;

    #[test]
    fn steady_automation_container_preserves_mix_smoothing_and_changes() {
        struct Mix {
            step: bool,
            reads: std::cell::Cell<usize>,
        }
        impl NativeParameterAutomation for Mix {
            fn parameter_ids(&self) -> &[ParameterId] {
                &[MIX]
            }
            fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
                self.reads.set(self.reads.get() + 1);
                if self.step && offset >= 32 {
                    None
                } else {
                    Some(ParameterValue::Float(100.0))
                }
            }
            fn constant_block_values(
                &self,
                _: usize,
                out: &mut [Option<ParameterValue>],
            ) -> Result<bool, Error> {
                out[0] = Some(ParameterValue::Float(100.0));
                Ok(!self.step)
            }
        }
        let mut runtime = PreparedContainer::new(0.0, 1)
            .unwrap()
            .create_runtime()
            .unwrap();
        let runtime = runtime
            .as_any_mut()
            .unwrap()
            .downcast_mut::<ContainerRuntime>()
            .unwrap();
        for step in [false, true] {
            let mix = Mix {
                step,
                reads: std::cell::Cell::new(0),
            };
            runtime.begin_block();
            runtime.capture(&[[0.0; 2]; 128], Some(&mix)).unwrap();
            let mut wet = [[1.0; 2]; 128];
            runtime.finish(&mut wet).unwrap();
            runtime.commit_block();
            if step {
                assert_eq!(wet[31], [1.0; 2]);
                assert_eq!(wet[32], [127.0 / 128.0; 2]);
                assert_eq!(wet[127], [0.25; 2]);
            } else {
                assert!(mix.reads.get() <= 1);
                assert_eq!(wet[0], [1.0 / 128.0; 2]);
                assert_eq!(wet[127], [1.0; 2]);
            }
        }
    }

    #[test]
    fn serial_vst3_and_clap_share_one_dry_tap_across_stage_splits() {
        #[derive(Default)]
        struct Workers {
            previous: [StereoFrame; 2],
        }
        impl ForeignProcessors for Workers {
            fn process_segment(
                &mut self,
                node: ForeignProcessorNode<'_>,
                _: usize,
                frames: &mut [StereoFrame],
                _: Option<&dyn NativeInstrumentClock>,
            ) -> Result<(), Error> {
                let index = match node.device_type {
                    VST3_DEVICE_TYPE_ID => 0,
                    CLAP_DEVICE_TYPE_ID => 1,
                    _ => panic!("unexpected plug-in"),
                };
                for frame in frames {
                    *frame = std::mem::replace(&mut self.previous[index], frame.map(|v| v * 0.5));
                }
                Ok(())
            }
            fn reject_callback(&mut self) {
                panic!("valid mixed chain")
            }
        }
        let entry = |device_id, device_type, definition| PreparedRuntimeInstance {
            owner: ProcessorChainOwner::Track(1),
            device_id,
            device_type,
            definition: Some(definition),
            configuration: Some(Arc::new(
                NativeDeviceState::new(device_type, 1, vec![1]).unwrap(),
            )),
            modulation: None,
            automation: Default::default(),
            meter: Default::default(),
            sample_rate: 48000,
            matrix: StereoMatrix::identity(),
            bypassed: false,
        };
        let worker =
            PreparedProcessorFactory::Foreign(PreparedForeignProcessor::new(1, 0, 1).unwrap());
        let mut chain = NativeRuntimeChain::new_prepared(vec![
            entry(
                1,
                DeviceTypeId::from_static("hex.container"),
                PreparedProcessorFactory::Owned(Arc::new(PreparedContainer::new(50.0, 2).unwrap())),
            ),
            entry(2, VST3_DEVICE_TYPE_ID, worker.clone()),
            entry(3, CLAP_DEVICE_TYPE_ID, worker),
        ])
        .unwrap();
        let mut frames = [[1.0, -1.0], [0.0; 2], [0.0; 2], [0.0; 2]];
        let mut workers = Workers::default();
        chain.begin_block();
        for stage in 0..3 {
            for part in frames.chunks_mut(stage + 1) {
                chain
                    .process_range_with_foreign(stage..stage + 1, part, 0, None, None, &mut workers)
                    .unwrap();
            }
        }
        chain.commit_block();
        assert_eq!(frames, [[0.0; 2], [0.0; 2], [0.625, -0.625], [0.0; 2]]);
    }
}
