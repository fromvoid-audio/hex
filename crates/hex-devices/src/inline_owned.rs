//! Shared single-owner `OwnedProcessorRuntime` adapter for fixed-inline
//! `Copy` native effects.
//!
//! Replaces the legacy two-box twin-copy path (`RuntimeOwnership::Legacy`)
//! with a single boxed `InlineOwnedRuntime<R>` that keeps committed and
//! speculative copies inline, avoids redundant copies on clean `begin_block`,
//! and forwards every capability hook without per-device boilerplate.

use hex_lattice::{
    DeviceResources, DynamicsMeter, NativeInstrumentClock, NativeParameterAutomation,
    NativeProcessorRuntime, OutputTail, OwnedProcessorRuntime, PreparedNativeProcessor,
    PreparedOwnedProcessorRuntime, PreparedProcessorFactory, PreparedRuntimeDevice,
    StereoAuxiliaryBlock, StereoFrame, StereoMatrix,
};
use hex_lattice_contract::{
    DeviceContractError, ParameterDescriptor, ParameterId, ParameterSemantics,
};
use std::{any::Any, sync::Arc};

/// Transactional state-sync and reusable block-scratch hook for
/// [`InlineOwnedRuntime`].
///
/// Defaults to full `Copy` and zero-sized `BlockScratch = ()`. Runtimes
/// containing large immutable configuration, automation-only caches, or
/// conditionally inactive inline buffers override `copy_state_from` and/or
/// `copy_settled_state_from` using exhaustive field destructuring so untouched
/// regions are skipped on `begin_block`, `commit_block`, and `rollback_block`
/// while preserving bit-exact state. Runtimes that otherwise zero-initialize
/// multi-kilobyte stack buffers per block may associate a control-allocated
/// `BlockScratch` (never copied between `committed` and `speculative` twins)
/// and override the `*_with_scratch` processing hooks.
pub trait InlineRuntimeState: NativeProcessorRuntime + Copy + 'static {
    /// Control-allocated per-instance scratch owned by [`InlineOwnedRuntime`].
    /// Never copied on transactional commit/rollback and never allocated on
    /// the audio callback.
    type BlockScratch: Default + Send + 'static;

    fn note_input(_scratch: &mut Self::BlockScratch) -> Option<&mut hex_lattice::EffectNoteInput> {
        None
    }

    #[inline]
    fn copy_state_from(&mut self, source: &Self) {
        *self = *source;
    }

    /// Synchronize mutable DSP history between identical-twin `committed` and
    /// `speculative` copies after a non-automated, non-auxiliary block where
    /// immutable config and automation-only control caches were never mutated.
    #[inline]
    fn copy_settled_state_from(&mut self, source: &Self) {
        self.copy_state_from(source);
    }

    #[inline]
    fn process_block_with_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        resources: &dyn DeviceResources,
        _scratch: &mut Self::BlockScratch,
    ) {
        self.process_block(frames, resources);
    }

    #[inline]
    fn process_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
        _scratch: &mut Self::BlockScratch,
    ) {
        self.process_block_with_clock(frames, clock, resources);
    }

    #[inline]
    fn process_bypassed_block_with_clock_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
        _scratch: &mut Self::BlockScratch,
    ) {
        self.process_bypassed_block_with_clock(frames, clock, resources);
    }

    #[inline]
    fn process_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
        _scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_block_with_automation(frames, clock, automation, resources)
    }

    #[inline]
    fn process_bypassed_block_with_automation_and_scratch(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
        _scratch: &mut Self::BlockScratch,
    ) -> Result<(), DeviceContractError> {
        self.process_bypassed_block_with_automation(frames, clock, automation, resources)
    }
}

macro_rules! impl_default_inline_runtime_state {
    ($($runtime:ty),+ $(,)?) => {
        $(
            impl InlineRuntimeState for $runtime {
                type BlockScratch = ();
            }
        )+
    };
}

impl_default_inline_runtime_state!(
    crate::bond::BondRuntime,
    crate::declick::DeclickRuntime,
    crate::clipper::ClipperRuntime,
    crate::drum_bus::DrumBusRuntime,
    crate::transient_shaper::TransientShaperRuntime,
    crate::wave_bank::WaveBankRuntime,
    crate::eq_three::EqThreeRuntime,
    crate::erosion::ErosionRuntime,
    crate::kiln::KilnRuntime,
    crate::external_audio_effect::ExternalAudioEffectRuntime,
    crate::multiband_dynamics::MultibandDynamicsRuntime,
    crate::rattle::RattleRuntime,
    crate::redux::ReduxRuntime,
);

/// Control-prepared inline effect factory whose runtime is `Copy`.
pub(crate) trait InlinePreparedProcessor:
    PreparedNativeProcessor + Send + Sync + 'static
{
    type Runtime: InlineRuntimeState;

    fn create_inline_runtime(&self) -> Self::Runtime;
}

macro_rules! impl_inline_owned_factory {
    ($($prepared:ty),+ $(,)?) => {
        $(
            impl PreparedOwnedProcessorRuntime for $prepared {
                fn reserved_bypass_latency_frames(&self) -> Option<u32> {
                    PreparedNativeProcessor::supports_latency_aligned_bypass(self)
                        .then(|| {
                            PreparedNativeProcessor::algorithmic_latency_frames(self)
                                .filter(|&n| n > 0)
                        })
                        .flatten()
                }

                fn supports_smoothed_bypass(&self) -> bool {
                    PreparedNativeProcessor::supports_smoothed_bypass(self)
                }

                fn supports_power_off(&self) -> bool {
                    PreparedNativeProcessor::supports_power_off(self)
                }

                fn parameter_automation_descriptor(
                    &self,
                    parameter: ParameterId,
                ) -> Option<ParameterDescriptor> {
                    PreparedNativeProcessor::parameter_automation_descriptor(self, parameter)
                }

                fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
                    PreparedNativeProcessor::supports_parameter_automation(self, parameter)
                }

                fn parameter_modulation_semantics(
                    &self,
                    parameter: ParameterId,
                ) -> Option<ParameterSemantics> {
                    PreparedNativeProcessor::parameter_modulation_semantics(self, parameter)
                }

                fn runtime_version(&self) -> u32 {
                    PreparedNativeProcessor::runtime_version(self)
                }

                fn declared_pair_bytes(&self) -> usize {
                    std::mem::size_of::<InlineOwnedRuntime<<Self as InlinePreparedProcessor>::Runtime>>()
                }

                fn create_runtime(
                    &self,
                ) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
                    Ok(Box::new(InlineOwnedRuntime::new(
                        InlinePreparedProcessor::create_inline_runtime(self),
                    )))
                }

                fn output_tail(&self) -> OutputTail {
                    PreparedNativeProcessor::output_tail(self)
                }

                fn algorithmic_latency_frames(&self) -> Option<u32> {
                    PreparedNativeProcessor::algorithmic_latency_frames(self)
                }

                fn frequency_response_at_hz(&self, frequency_hz: f32) -> Option<[f32; 2]> {
                    PreparedNativeProcessor::frequency_response_at_hz(self, frequency_hz)
                }
            }
        )+
    };
}

impl_inline_owned_factory!(
    crate::alloy::PreparedAlloy,
    crate::bond::PreparedBond,
    crate::auto_pan::PreparedAutoPan,
    crate::compressor::PreparedCompressor,
    crate::declick::PreparedDeclick,
    crate::clipper::PreparedClipper,
    crate::drum_bus::PreparedDrumBus,
    crate::transient_shaper::PreparedTransientShaper,
    crate::wave_bank::PreparedWaveBank,
    crate::eq_three::PreparedEqThree,
    crate::erosion::PreparedErosion,
    crate::kiln::PreparedKiln,
    crate::external_audio_effect::PreparedExternalAudioEffect,
    crate::filter::PreparedFilter,
    crate::gate::PreparedGate,
    crate::multiband_dynamics::PreparedMultibandDynamics,
    crate::overdrive::PreparedOverdrive,
    crate::phaser_flanger::PreparedPhaserFlanger,
    crate::rattle::PreparedRattle,
    crate::redux::PreparedRedux,
    crate::saturator::PreparedSaturator,
    crate::utility::PreparedUtilityFilterRuntime,
);

const DIRTY_CLEAN: u8 = 0;
const DIRTY_DSP: u8 = 1;
const DIRTY_CONTROLS: u8 = 2;
const DIRTY_MASK: u8 = 0x03;
const MODE_DIRECT_COMMIT: u8 = 0x80;

/// Single-owner transactional runtime for a `Copy` inline processor `R`.
pub struct InlineOwnedRuntime<R: InlineRuntimeState> {
    committed: R,
    speculative: R,
    dirty: u8,
    scratch: R::BlockScratch,
}

impl<R: InlineRuntimeState> InlineOwnedRuntime<R> {
    pub(crate) fn new(initial: R) -> Self {
        Self {
            committed: initial,
            speculative: initial,
            dirty: DIRTY_CLEAN,
            scratch: R::BlockScratch::default(),
        }
    }

    #[inline(always)]
    fn is_direct_commit(&self) -> bool {
        (self.dirty & MODE_DIRECT_COMMIT) != 0
    }

    /// Exact inline allocation size of this single-owner runtime box.
    pub fn control_storage(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[inline(never)]
fn commit_controls_slow<R: InlineRuntimeState>(rt: &mut InlineOwnedRuntime<R>) {
    rt.committed.copy_state_from(&rt.speculative);
    rt.dirty = DIRTY_CLEAN;
}

#[inline(never)]
fn rollback_controls_slow<R: InlineRuntimeState>(rt: &mut InlineOwnedRuntime<R>) {
    rt.speculative.copy_state_from(&rt.committed);
    rt.dirty = DIRTY_CLEAN;
}

impl<R: InlineRuntimeState> OwnedProcessorRuntime for InlineOwnedRuntime<R> {
    fn note_input(&mut self) -> Option<&mut hex_lattice::EffectNoteInput> {
        R::note_input(&mut self.scratch)
    }

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        Some(std::mem::size_of::<Self>())
    }

    fn begin_block(&mut self) {
        if self.dirty == DIRTY_CLEAN || self.is_direct_commit() {
            return;
        }
        if self.dirty == DIRTY_DSP {
            self.speculative.copy_settled_state_from(&self.committed);
            self.dirty = DIRTY_CLEAN;
        } else {
            rollback_controls_slow(self);
        }
    }

    fn process_block(&mut self, frames: &mut [StereoFrame], resources: &dyn DeviceResources) {
        self.dirty |= DIRTY_DSP;
        self.speculative
            .process_block_with_scratch(frames, resources, &mut self.scratch);
    }

    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.dirty |= DIRTY_DSP;
        self.speculative.process_block_with_clock_and_scratch(
            frames,
            clock,
            resources,
            &mut self.scratch,
        );
    }

    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) {
        self.dirty |= DIRTY_DSP;
        self.speculative
            .process_bypassed_block_with_clock_and_scratch(
                frames,
                clock,
                resources,
                &mut self.scratch,
            );
    }

    fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
        self.committed.supports_parameter_automation(parameter)
    }

    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.dirty |= DIRTY_CONTROLS;
        self.speculative.process_block_with_automation_and_scratch(
            frames,
            clock,
            automation,
            resources,
            &mut self.scratch,
        )
    }

    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        automation: &dyn NativeParameterAutomation,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.dirty |= DIRTY_CONTROLS;
        self.speculative
            .process_bypassed_block_with_automation_and_scratch(
                frames,
                clock,
                automation,
                resources,
                &mut self.scratch,
            )
    }

    fn process_block_with_auxiliary(
        &mut self,
        block: StereoAuxiliaryBlock<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
        automation: Option<&dyn NativeParameterAutomation>,
        bypassed: bool,
        resources: &dyn DeviceResources,
    ) -> Result<(), DeviceContractError> {
        self.dirty |= DIRTY_CONTROLS;
        self.speculative
            .process_block_with_auxiliary(block, clock, automation, bypassed, resources)
    }

    fn commit_block(&mut self) {
        if self.dirty == DIRTY_CLEAN || self.is_direct_commit() {
            return;
        }
        if self.dirty == DIRTY_DSP {
            self.committed.copy_settled_state_from(&self.speculative);
            self.dirty = DIRTY_CLEAN;
        } else {
            commit_controls_slow(self);
        }
    }

    fn rollback_block(&mut self) {
        if let Some(notes) = self.note_input() {
            notes.clear();
        }
        if self.dirty == DIRTY_CLEAN || self.is_direct_commit() {
            return;
        }
        if self.dirty == DIRTY_DSP {
            self.speculative.copy_settled_state_from(&self.committed);
            self.dirty = DIRTY_CLEAN;
        } else {
            rollback_controls_slow(self);
        }
    }

    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.is_direct_commit() {
                self.dirty = MODE_DIRECT_COMMIT | (self.dirty & DIRTY_MASK);
            }
        } else if self.is_direct_commit() {
            let dirty_bits = self.dirty & DIRTY_MASK;
            if dirty_bits == DIRTY_DSP {
                self.committed.copy_settled_state_from(&self.speculative);
            } else if dirty_bits != DIRTY_CLEAN {
                self.committed.copy_state_from(&self.speculative);
            }
            self.dirty = DIRTY_CLEAN;
        }
        true
    }

    fn reset(&mut self) {
        if let Some(notes) = self.note_input() {
            notes.clear();
        }
        self.committed.reset();
        self.speculative = self.committed;
        self.dirty &= MODE_DIRECT_COMMIT;
    }

    fn begin_output_tail(&mut self) {
        self.committed.begin_output_tail();
        self.speculative.begin_output_tail();
    }

    fn committed_is_quiescent(&self) -> bool {
        if self.is_direct_commit() {
            self.speculative.is_quiescent()
        } else {
            self.committed.is_quiescent()
        }
    }

    fn speculative_is_quiescent(&self) -> bool {
        self.speculative.is_quiescent()
    }

    fn can_inherit_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| self.committed.can_copy_history_from(&old.committed))
    }

    fn inherit_from(&mut self, previous: &dyn OwnedProcessorRuntime) {
        if let Some(old) = previous.as_any().downcast_ref::<Self>() {
            self.committed.copy_history_from(&old.committed);
            self.speculative = self.committed;
            self.dirty = DIRTY_CLEAN;
        }
    }

    fn can_retarget_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| self.committed.can_retarget_parameters_from(&old.committed))
    }

    fn supports_manual_host_matrix_retarget(&self) -> bool {
        self.committed.supports_manual_host_matrix_retarget()
    }

    fn can_retarget_source_host_matrix_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.committed
                .can_retarget_source_host_matrix_from(&old.committed)
        })
    }

    fn can_retarget_source_parameters_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous.as_any().downcast_ref::<Self>().is_some_and(|old| {
            self.committed
                .can_retarget_source_parameters_from(&old.committed)
        })
    }

    fn permits_memoryless_modulation_handoff(&self) -> bool {
        self.committed.permits_memoryless_modulation_handoff()
    }

    fn permits_memoryless_parameter_retarget(&self) -> bool {
        self.committed.permits_memoryless_parameter_retarget()
    }

    fn supports_detached_source_rejoin(&self) -> bool {
        self.committed.supports_detached_source_rejoin()
    }

    fn transition_busy_from(&self, previous: &dyn OwnedProcessorRuntime) -> bool {
        previous
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| self.committed.transition_busy_from(&old.committed))
    }

    fn settle_idle_transitions(&mut self) {
        self.committed.settle_idle_transitions();
        self.speculative = self.committed;
        self.dirty = DIRTY_CLEAN;
    }

    fn publish_meters(&mut self, meter: Option<&hex_lattice::DeviceMeter>) {
        if self.is_direct_commit() {
            self.speculative.publish_meters(meter);
        } else {
            self.committed.publish_meters(meter);
            if self.dirty == DIRTY_CLEAN {
                // Both copies contain the same completed block. Drain the twin
                // without publishing it again or forcing a full-state copy.
                self.speculative.publish_meters(None);
            }
        }
    }

    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        if self.is_direct_commit() {
            return self.speculative.take_dynamics_meter();
        }
        let meter = self.committed.take_dynamics_meter();
        if meter.is_some() && self.dirty == DIRTY_CLEAN {
            // Committed and speculative are in sync: drain the speculative meter
            // in place instead of marking dirty and forcing a full-struct copy
            // on the next begin_block().
            let _ = self.speculative.take_dynamics_meter();
        }
        meter
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) fn owned_factory<P: PreparedOwnedProcessorRuntime + 'static>(
    factory: P,
) -> PreparedProcessorFactory {
    PreparedProcessorFactory::Owned(Arc::new(factory))
}

pub(crate) fn prepared_owned_runtime<P: PreparedOwnedProcessorRuntime + 'static>(
    factory: P,
) -> PreparedRuntimeDevice {
    PreparedRuntimeDevice {
        matrix: StereoMatrix::identity(),
        processor: Some(owned_factory(factory)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auto_pan::AutoPanDefinition, compressor::CompressorDefinition, filter::FilterDefinition,
        gate::GateDefinition, overdrive::OverdriveDefinition, rattle::RattleDefinition,
        saturator::SaturatorDefinition, utility::UtilityDefinition,
    };
    use hex_lattice::{
        DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceDefinition,
        ProcessorChainOwner, ProcessorInstanceIdentity,
    };
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct CounterRuntime {
        gain: f32,
        calls: u32,
        pending_meter: Option<DynamicsMeter>,
    }

    impl NativeProcessorRuntime for CounterRuntime {
        fn process_block(&mut self, frames: &mut [StereoFrame], _resources: &dyn DeviceResources) {
            self.calls += 1;
            for frame in frames {
                frame[0] *= self.gain;
                frame[1] *= self.gain;
            }
            self.pending_meter = Some(DynamicsMeter {
                reduction_db: [-3.0 * self.calls as f32; 2],
                clipped: false,
                post_input_peak: 0.5,
            });
        }

        fn reset(&mut self) {
            self.calls = 0;
            self.pending_meter = None;
        }

        fn is_quiescent(&self) -> bool {
            self.calls == 0
        }

        fn can_copy_history_from(&self, previous: &dyn NativeProcessorRuntime) -> bool {
            previous.as_any().is::<Self>()
        }

        fn copy_history_from(&mut self, previous: &dyn NativeProcessorRuntime) {
            if let Some(old) = previous.as_any().downcast_ref::<Self>() {
                self.calls = old.calls;
                self.pending_meter = old.pending_meter;
            }
        }

        fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
            self.pending_meter.take()
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl InlineRuntimeState for CounterRuntime {
        type BlockScratch = ();
    }

    #[test]
    fn inline_owned_runtime_commits_rolls_back_inherits_and_resyncs_drained_meter() {
        let mut rt = InlineOwnedRuntime::new(CounterRuntime {
            gain: 0.5,
            calls: 0,
            pending_meter: None,
        });
        assert_eq!(
            rt.fixed_storage_pair_bytes(),
            Some(std::mem::size_of::<InlineOwnedRuntime<CounterRuntime>>())
        );
        assert!(rt.committed_is_quiescent());

        // Rollback preserves committed state.
        rt.begin_block();
        let mut frames = [[1.0, -1.0]; 2];
        rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(frames, [[0.5, -0.5]; 2]);
        assert!(!rt.speculative_is_quiescent());
        assert!(rt.committed_is_quiescent());
        assert!(rt.take_dynamics_meter().is_none());
        rt.rollback_block();
        assert!(rt.speculative_is_quiescent());

        // Commit advances committed state and exposes meter.
        rt.begin_block();
        rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        assert!(!rt.committed_is_quiescent());
        let drained = rt.take_dynamics_meter().expect("committed meter");
        assert_eq!(drained.reduction_db, [-3.0; 2]);
        assert_eq!(
            rt.dirty, DIRTY_CLEAN,
            "draining meter while clean drains speculative in place without forcing a resync copy"
        );
        assert!(rt.speculative.pending_meter.is_none());
        rt.begin_block();
        assert_eq!(rt.dirty, DIRTY_CLEAN);
        assert!(rt.speculative.pending_meter.is_none());

        // Inherit transfers committed history into a fresh successor.
        let mut next = InlineOwnedRuntime::new(CounterRuntime {
            gain: 0.25,
            calls: 0,
            pending_meter: None,
        });
        assert!(next.can_inherit_from(&rt));
        next.inherit_from(&rt);
        assert_eq!(next.committed.calls, 1);
        assert_eq!(next.speculative.calls, 1);
    }

    #[test]
    fn all_eight_inline_effects_prepare_owned_factories() {
        let tuning = hex_lattice::TuningTable::default();
        let context = DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let identity =
            ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(1), 1).expect("identity");
        let utility_state = {
            let state = UtilityDefinition.default_state().expect("default utility");
            UtilityDefinition
                .patch_parameter(
                    &state,
                    crate::utility::parameter::DC_REMOVE,
                    ParameterValue::Bool(true),
                )
                .expect("enable dc remove")
        };
        let defs: [(
            &str,
            &dyn NativeDeviceDefinition,
            hex_lattice_contract::NativeDeviceState,
        ); 8] = [
            (
                "filter",
                &FilterDefinition,
                FilterDefinition.default_state().expect("default filter"),
            ),
            (
                "gate",
                &GateDefinition,
                GateDefinition.default_state().expect("default gate"),
            ),
            (
                "compressor",
                &CompressorDefinition,
                CompressorDefinition
                    .default_state()
                    .expect("default compressor"),
            ),
            (
                "auto_pan",
                &AutoPanDefinition,
                AutoPanDefinition.default_state().expect("default auto_pan"),
            ),
            (
                "rattle",
                &RattleDefinition,
                RattleDefinition.default_state().expect("default rattle"),
            ),
            (
                "saturator",
                &SaturatorDefinition,
                SaturatorDefinition
                    .default_state()
                    .expect("default saturator"),
            ),
            (
                "overdrive",
                &OverdriveDefinition,
                OverdriveDefinition
                    .default_state()
                    .expect("default overdrive"),
            ),
            ("utility", &UtilityDefinition, utility_state),
        ];

        for (name, def, state) in defs {
            let factory = def
                .prepare_runtime_factory(&state, &context)
                .expect("prepare_runtime_factory")
                .expect("stateful factory");
            assert!(
                factory.is_owned(),
                "{name} prepare_runtime_factory must return Owned"
            );
            let auto_param = def
                .descriptors()
                .iter()
                .find(|p| {
                    def.supports_parameter_automation(&state, p.id)
                        .unwrap_or(false)
                })
                .map(|p| p.id)
                .expect("automated parameter");
            let automated = def
                .prepare_automated_runtime_instance(identity, &state, &context, &[auto_param])
                .expect("prepare_automated_runtime_instance");
            assert!(
                automated
                    .processor
                    .as_ref()
                    .is_some_and(PreparedProcessorFactory::is_owned),
                "{name} prepare_automated_runtime_instance must return Owned"
            );
        }
    }

    #[test]
    fn selective_copy_state_matches_full_copy_across_commit_rollback_and_meter_drain() {
        let tuning = hex_lattice::TuningTable::default();
        let context = DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let comp_0 = CompressorDefinition.default_state().unwrap();
        let comp_la = CompressorDefinition
            .patch_parameter(
                &comp_0,
                crate::compressor::parameter::LOOKAHEAD,
                ParameterValue::Choice(1),
            )
            .unwrap();
        let gate_0 = GateDefinition.default_state().unwrap();
        let gate_la = GateDefinition
            .patch_parameter(
                &gate_0,
                crate::gate::parameter::LOOKAHEAD,
                ParameterValue::Choice(1),
            )
            .unwrap();
        let filter_svf = FilterDefinition.default_state().unwrap();
        let comb_idx = crate::filter::MODES
            .iter()
            .position(|&m| m == "comb")
            .unwrap() as u32;
        let filter_comb = FilterDefinition
            .patch_parameter(
                &filter_svf,
                crate::filter::parameter::TYPE,
                ParameterValue::Choice(comb_idx),
            )
            .unwrap();
        let pf_phaser = crate::phaser_flanger::PhaserFlangerDefinition
            .default_state()
            .unwrap();
        let pf_flanger = crate::phaser_flanger::PhaserFlangerDefinition
            .patch_parameter(
                &pf_phaser,
                crate::phaser_flanger::parameter::MODE,
                ParameterValue::Choice(1),
            )
            .unwrap();

        let auto_pan = crate::auto_pan::AutoPanDefinition.default_state().unwrap();
        let utility_default = crate::utility::UtilityDefinition.default_state().unwrap();
        let utility_dc_bass = [
            (
                crate::utility::parameter::DC_REMOVE,
                ParameterValue::Bool(true),
            ),
            (
                crate::utility::parameter::BASS_MONO,
                ParameterValue::Bool(true),
            ),
        ]
        .into_iter()
        .fold(utility_default.clone(), |acc, (id, val)| {
            crate::utility::UtilityDefinition
                .patch_parameter(&acc, id, val)
                .unwrap()
        });
        let sat_default = crate::saturator::SaturatorDefinition
            .default_state()
            .unwrap();
        let sat_colored = [
            (
                crate::saturator::parameter::BASE,
                ParameterValue::Float(6.0),
            ),
            (
                crate::saturator::parameter::COLOR,
                ParameterValue::Bool(true),
            ),
            (
                crate::saturator::parameter::DC_FILTER,
                ParameterValue::Bool(true),
            ),
        ]
        .into_iter()
        .fold(sat_default.clone(), |acc, (id, val)| {
            crate::saturator::SaturatorDefinition
                .patch_parameter(&acc, id, val)
                .unwrap()
        });
        let overdrive = crate::overdrive::OverdriveDefinition
            .default_state()
            .unwrap();

        let cases: [(
            &str,
            &dyn NativeDeviceDefinition,
            hex_lattice_contract::NativeDeviceState,
        ); 13] = [
            ("comp_0ms", &CompressorDefinition, comp_0),
            ("comp_2ms", &CompressorDefinition, comp_la),
            ("gate_0ms", &GateDefinition, gate_0),
            ("gate_2ms", &GateDefinition, gate_la),
            ("filter_svf", &FilterDefinition, filter_svf),
            ("filter_comb", &FilterDefinition, filter_comb),
            (
                "pf_phaser",
                &crate::phaser_flanger::PhaserFlangerDefinition,
                pf_phaser,
            ),
            (
                "pf_flanger",
                &crate::phaser_flanger::PhaserFlangerDefinition,
                pf_flanger,
            ),
            ("auto_pan", &crate::auto_pan::AutoPanDefinition, auto_pan),
            (
                "utility_dc_bass",
                &crate::utility::UtilityDefinition,
                utility_dc_bass,
            ),
            (
                "saturator_default",
                &crate::saturator::SaturatorDefinition,
                sat_default,
            ),
            (
                "saturator_colored",
                &crate::saturator::SaturatorDefinition,
                sat_colored,
            ),
            (
                "overdrive_default",
                &crate::overdrive::OverdriveDefinition,
                overdrive,
            ),
        ];

        let block_a: Vec<StereoFrame> = (0..64)
            .map(|i| {
                let p = i as f32 * 0.19;
                [0.75 * p.sin(), -0.65 * (p * 1.2).cos()]
            })
            .collect();
        let block_b: Vec<StereoFrame> = (64..128)
            .map(|i| {
                let p = i as f32 * 0.23;
                [0.45 * p.cos(), 0.55 * (p * 0.9).sin()]
            })
            .collect();
        let rollback_noise: Vec<StereoFrame> = (0..64).map(|_| [0.95, -0.95]).collect();

        for (name, def, state) in cases {
            let PreparedProcessorFactory::Owned(factory) = def
                .prepare_runtime_factory(&state, &context)
                .unwrap()
                .unwrap()
            else {
                panic!("{name} expected owned factory");
            };
            let mut owned = factory.create_runtime().unwrap();
            let mut oracle = def
                .prepare_processor(&state, &context)
                .unwrap()
                .unwrap()
                .create_runtime();

            // Block 1: process + commit + drain meter.
            let mut out_a = block_a.clone();
            let mut ref_a = block_a.clone();
            owned.begin_block();
            owned.process_block(&mut out_a, &EMPTY_DEVICE_RESOURCES);
            owned.commit_block();
            oracle.process_block(&mut ref_a, &EMPTY_DEVICE_RESOURCES);
            assert_eq!(out_a, ref_a, "{name} block_a mismatch");
            assert_eq!(
                owned.take_dynamics_meter(),
                oracle.take_dynamics_meter(),
                "{name} meter_a mismatch"
            );

            // Speculative perturbation followed by rollback must leave committed untouched.
            let mut junk = rollback_noise.clone();
            owned.begin_block();
            owned.process_block(&mut junk, &EMPTY_DEVICE_RESOURCES);
            owned.rollback_block();

            // Block 2 after rollback must stay bit-exact with uninterrupted oracle.
            let mut out_b = block_b.clone();
            let mut ref_b = block_b.clone();
            owned.begin_block();
            owned.process_block(&mut out_b, &EMPTY_DEVICE_RESOURCES);
            owned.commit_block();
            oracle.process_block(&mut ref_b, &EMPTY_DEVICE_RESOURCES);
            for (i, (lhs, rhs)) in out_b.iter().zip(ref_b.iter()).enumerate() {
                assert_eq!(
                    [lhs[0].to_bits(), lhs[1].to_bits()],
                    [rhs[0].to_bits(), rhs[1].to_bits()],
                    "{name} post-rollback block_b mismatch at frame {i}"
                );
            }
            assert_eq!(
                owned.take_dynamics_meter(),
                oracle.take_dynamics_meter(),
                "{name} meter_b mismatch"
            );
        }
    }

    #[test]
    fn inline_owned_runtime_direct_commit_matches_transactional_and_resyncs_on_disable() {
        let mut rt = InlineOwnedRuntime::new(CounterRuntime {
            gain: 0.5,
            calls: 0,
            pending_meter: None,
        });
        assert!(rt.set_direct_commit(true));
        assert!(rt.committed_is_quiescent());

        let mut block = [[1.0, -0.5]; 4];
        rt.begin_block();
        rt.process_block(&mut block, &EMPTY_DEVICE_RESOURCES);
        rt.commit_block();
        assert_eq!(block, [[0.5, -0.25]; 4]);
        assert!(!rt.committed_is_quiescent());
        assert_eq!(
            rt.take_dynamics_meter().map(|m| m.reduction_db),
            Some([-3.0; 2])
        );
        // Reset preserves direct-commit mode.
        rt.reset();
        assert!(rt.committed_is_quiescent());
        assert!(rt.is_direct_commit());

        let mut block2 = [[0.8, -0.4]; 4];
        rt.process_block(&mut block2, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(rt.speculative.calls, 1);
        assert_eq!(rt.committed.calls, 0);
        // Disabling direct-commit flushes speculative into committed and restores rollback.
        assert!(rt.set_direct_commit(false));
        assert_eq!(rt.committed.calls, 1);
        assert!(!rt.committed_is_quiescent());
        rt.begin_block();
        rt.process_block(&mut block2, &EMPTY_DEVICE_RESOURCES);
        assert_eq!(rt.speculative.calls, 2);
        rt.rollback_block();
        assert_eq!(rt.speculative.calls, 1);
        assert_eq!(rt.committed.calls, 1);
    }

    #[test]
    fn owned_device_runtimes_direct_commit_match_transactional_bit_exact_and_resync() {
        let tuning = hex_lattice::TuningTable::default();
        let context = DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        let defs: Vec<(&str, &dyn NativeDeviceDefinition)> = vec![
            ("compressor", &crate::compressor::CompressorDefinition),
            ("reverb", &crate::reverb::ReverbDefinition),
            ("delay", &crate::delay::DelayDefinition),
            ("limiter", &crate::limiter::LimiterDefinition),
            ("chorus", &crate::chorus::ChorusDefinition),
            ("eq", &crate::eq::EqDefinition),
            ("shifter", &crate::shifter::ShifterDefinition),
        ];
        let blocks: Vec<Vec<StereoFrame>> = (0..6)
            .map(|b| {
                (0..64)
                    .map(|i| {
                        let t = (b * 64 + i) as f32 * 0.13;
                        [0.7 * t.sin(), -0.6 * (t * 1.37).cos()]
                    })
                    .collect()
            })
            .collect();
        let perturbation: Vec<StereoFrame> = (0..64).map(|_| [0.95, -0.95]).collect();

        for (name, def) in defs {
            let state = def.default_state().unwrap();
            let PreparedProcessorFactory::Owned(factory) = def
                .prepare_runtime_factory(&state, &context)
                .unwrap()
                .unwrap()
            else {
                panic!("{name} expected owned factory");
            };
            let mut direct = factory.create_runtime().unwrap();
            let mut tx = factory.create_runtime().unwrap();
            assert_eq!(
                direct.fixed_storage_pair_bytes(),
                Some(factory.declared_pair_bytes()),
                "{name} storage pair bytes mismatch"
            );
            assert!(direct.set_direct_commit(true), "{name} should opt in");

            // 4 blocks in direct-commit mode without begin/commit calls.
            for (idx, src) in blocks[..4].iter().enumerate() {
                let mut a = src.clone();
                let mut b = src.clone();
                direct.process_block(&mut a, &EMPTY_DEVICE_RESOURCES);
                tx.begin_block();
                tx.process_block(&mut b, &EMPTY_DEVICE_RESOURCES);
                tx.commit_block();
                for (f, (lhs, rhs)) in a.iter().zip(b.iter()).enumerate() {
                    assert_eq!(
                        [lhs[0].to_bits(), lhs[1].to_bits()],
                        [rhs[0].to_bits(), rhs[1].to_bits()],
                        "{name} direct block {idx} frame {f} mismatch"
                    );
                }
                assert_eq!(
                    direct.committed_is_quiescent(),
                    tx.committed_is_quiescent(),
                    "{name} quiescence mismatch at block {idx}"
                );
            }

            // Disable direct-commit, verify transactional rollback works cleanly afterward.
            assert!(direct.set_direct_commit(false));
            assert_eq!(direct.committed_is_quiescent(), tx.committed_is_quiescent());
            let mut junk = perturbation.clone();
            direct.begin_block();
            direct.process_block(&mut junk, &EMPTY_DEVICE_RESOURCES);
            direct.rollback_block();

            // Block 5 after disable + rollback must remain 0-ULP bit-exact with tx.
            let mut a = blocks[4].clone();
            let mut b = blocks[4].clone();
            direct.begin_block();
            direct.process_block(&mut a, &EMPTY_DEVICE_RESOURCES);
            direct.commit_block();
            tx.begin_block();
            tx.process_block(&mut b, &EMPTY_DEVICE_RESOURCES);
            tx.commit_block();
            for (f, (lhs, rhs)) in a.iter().zip(b.iter()).enumerate() {
                assert_eq!(
                    [lhs[0].to_bits(), lhs[1].to_bits()],
                    [rhs[0].to_bits(), rhs[1].to_bits()],
                    "{name} post-disable block frame {f} mismatch"
                );
            }

            // Re-enable direct-commit, reset, and verify fresh 0-ULP parity.
            assert!(direct.set_direct_commit(true));
            direct.reset();
            tx.reset();
            let mut a = blocks[5].clone();
            let mut b = blocks[5].clone();
            direct.process_block(&mut a, &EMPTY_DEVICE_RESOURCES);
            tx.begin_block();
            tx.process_block(&mut b, &EMPTY_DEVICE_RESOURCES);
            tx.commit_block();
            for (f, (lhs, rhs)) in a.iter().zip(b.iter()).enumerate() {
                assert_eq!(
                    [lhs[0].to_bits(), lhs[1].to_bits()],
                    [rhs[0].to_bits(), rhs[1].to_bits()],
                    "{name} post-reset direct block frame {f} mismatch"
                );
            }
        }
    }
}
