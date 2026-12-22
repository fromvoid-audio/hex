//! Borrowed graph-contract checks, not SDK, resource-admission or deadline evidence.
use super::*;
use crate::{
    NativeRuntimeChain, NodeSignalPhase, PreparedProcessorFactory, PreparedRuntimeInstance,
    StereoMatrix,
};
use std::sync::Arc;

mod modulation;
mod program_history;

const TYPE: DeviceTypeId = DeviceTypeId::from_static("test.foreign");

fn state() -> Arc<NativeDeviceState> {
    Arc::new(
        NativeDeviceState::new(TYPE, 1, vec![1, 2, 3])
            .unwrap()
            .with_input_gain_db(20.0)
            .unwrap()
            .with_output_gain_db(-20.0)
            .unwrap(),
    )
}
fn declaration(owner: ProcessorChainOwner, bypassed: bool) -> PreparedRuntimeInstance {
    PreparedRuntimeInstance {
        modulation: None,
        automation: Default::default(),
        meter: Default::default(),
        owner,
        device_id: 17,
        device_type: TYPE,
        matrix: StereoMatrix::identity(),
        bypassed,
        sample_rate: 48_000,
        configuration: Some(state()),
        definition: Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(8, 3, 16).unwrap(),
        )),
    }
}

struct BorrowedEndpoint {
    configuration: Arc<NativeDeviceState>,
    owner: ProcessorChainOwner,
    next: usize,
    segments: usize,
    first_input: Option<StereoFrame>,
    fail: bool,
    revoked: bool,
    rejections: usize,
    drained: bool,
}
impl ForeignProcessors for BorrowedEndpoint {
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        _clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if self.revoked {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        assert_eq!(
            (node.owner, node.device_id, node.device_type),
            (self.owner, 17, TYPE)
        );
        assert_eq!(node.sample_rate, 48_000);
        assert!(std::ptr::eq(
            node.configuration,
            self.configuration.as_ref()
        ));
        assert_eq!(node.prepared.quantum_frames(), 8);
        assert_eq!(node.input_gain, 10.0);
        assert_eq!(frame_offset, self.next);
        self.next += frames.len();
        self.segments += 1;
        if self.first_input.is_none() {
            self.first_input = frames.first().copied();
        }
        if self.fail {
            return Err(DeviceContractError::ForeignProcessingFailed);
        }
        if !node.bypassed {
            for frame in frames {
                frame[0] *= node.input_gain;
                frame[1] *= node.input_gain;
                *frame = [frame[0] * 0.25, frame[1] * 0.25];
            }
        }
        Ok(())
    }
    fn committed_tail_is_drained(&self, _node: ForeignProcessorNode<'_>) -> bool {
        self.drained && !self.revoked
    }
    fn reject_callback(&mut self) {
        self.revoked = true;
        self.rejections += 1;
    }
}
fn endpoint(instance: &PreparedRuntimeInstance) -> BorrowedEndpoint {
    BorrowedEndpoint {
        configuration: Arc::clone(instance.configuration.as_ref().unwrap()),
        owner: instance.owner,
        next: 0,
        segments: 0,
        first_input: None,
        fail: false,
        revoked: false,
        rejections: 0,
        drained: false,
    }
}

#[test]
fn graph_owns_one_program_for_the_exact_effect_binding() {
    struct Program;
    impl ForeignAutomationProgram for Program {
        fn render_quantum(
            &self,
            _: &[Option<u64>],
            _: &[u16],
            output: &mut [ForeignParameterPoint],
        ) -> Result<usize, DeviceContractError> {
            output[0] = ForeignParameterPoint {
                frame: 0,
                id: 0,
                normalized: 0.25,
            };
            Ok(1)
        }
    }
    struct Endpoint(ForeignProcessorBinding);
    impl ForeignProcessors for Endpoint {
        fn process_segment(
            &mut self,
            node: ForeignProcessorNode<'_>,
            _: usize,
            frames: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            let program = node.automation.unwrap();
            assert_eq!(program.binding, self.0);
            assert_eq!(program.revision, NonZeroU64::new(2).unwrap());
            assert!(program.contains_revision(NonZeroU64::MIN));
            let mut points = [ForeignParameterPoint::default()];
            assert_eq!(
                program
                    .program
                    .render_quantum(&[Some(0); 8], &[], &mut points)?,
                1
            );
            assert_eq!(points[0].id, 0);
            frames.fill([points[0].normalized as f32; 2]);
            Ok(())
        }

        fn reject_callback(&mut self) {}
    }

    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let mut instance = declaration(ProcessorChainOwner::Track(5), false);
    let baseline = NativeRuntimeChain::declared_storage_preflight_bytes_for_prepared(
        std::slice::from_ref(&instance),
    )
    .unwrap();
    let previous = PreparedForeignAutomation::new(binding, NonZeroU64::MIN, Program, 0).unwrap();
    let mut program =
        PreparedForeignAutomation::new(binding, NonZeroU64::new(2).unwrap(), Program, 0).unwrap();
    program.retain_previous_on_control(&previous).unwrap();
    drop(previous);
    let bytes = program.storage_bytes();
    instance.automation = crate::PreparedParameterAutomation::for_foreign(program);
    assert!(matches!(
        NativeRuntimeChain::new_prepared(vec![instance.clone()]),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    ));
    instance.definition = Some(PreparedProcessorFactory::Foreign(
        PreparedForeignProcessor::new(8, 3, 16)
            .unwrap()
            .with_binding(binding)
            .unwrap(),
    ));
    assert_eq!(
        NativeRuntimeChain::declared_storage_preflight_bytes_for_prepared(std::slice::from_ref(
            &instance
        )),
        Some(baseline + bytes)
    );
    let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
    assert_eq!(chain.accounted_storage_bytes(), Some(baseline + bytes));
    let mut frames = [[0.0; 2]; 8];
    chain.begin_block();
    chain
        .process_range_with_foreign(0..1, &mut frames, 0, None, None, &mut Endpoint(binding))
        .unwrap();
    chain.commit_block();
    // This endpoint returns pre-trim audio. The chain retains its own gain law.
    assert_eq!(frames, [[0.025; 2]; 8]);
}

#[test]
fn post_trim_endpoint_applies_output_trim_once_and_keeps_bypass_dry() {
    struct PostTrim;
    impl ForeignProcessors for PostTrim {
        fn returns_post_trim(&self, _: ForeignProcessorNode<'_>) -> bool {
            true
        }
        fn process_segment(
            &mut self,
            node: ForeignProcessorNode<'_>,
            _: usize,
            frames: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            if !node.bypassed {
                for frame in frames {
                    frame[0] *= node.output_gain;
                    frame[1] *= node.output_gain;
                }
            }
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }
    for bypassed in [false, true] {
        let instance = declaration(ProcessorChainOwner::Track(5), bypassed);
        let gain = instance
            .configuration
            .as_ref()
            .unwrap()
            .output_gain_linear();
        let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
        let mut frames = [[0.25, -0.5]];
        chain.begin_block();
        chain
            .process_range_with_foreign(0..1, &mut frames, 0, None, None, &mut PostTrim)
            .unwrap();
        chain.commit_block();
        let expected = if bypassed { 1.0 } else { gain };
        assert!((frames[0][0] - 0.25 * expected).abs() < 1e-7);
    }
}

#[test]
fn foreign_nodes_borrow_exact_configuration_and_route_segments_for_all_chain_owners() {
    for owner in [
        ProcessorChainOwner::Track(5),
        ProcessorChainOwner::Return(9),
        ProcessorChainOwner::Main,
    ] {
        for bypassed in [false, true] {
            let instance = declaration(owner, bypassed);
            let meter = Arc::clone(&instance.meter);
            let mut foreign = endpoint(&instance);
            let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
            chain.set_metering(true);
            assert_eq!(
                chain.algorithmic_latency_frames_for_entry(0).unwrap(),
                Some(19)
            );
            let mut frames = [[1.0, -0.5]; 5];
            let mut taps = Vec::new();
            chain.begin_block();
            let (first, second) = frames.split_at_mut(3);
            for (offset, segment) in [(0, first), (3, second)] {
                chain
                    .process_range_tapped_with_context(
                        0..1,
                        segment,
                        crate::StageProcessContext::new(offset, None, None)
                            .with_foreign(&mut foreign),
                        &mut |actual_owner, device, kind, phase, at, samples| {
                            assert_eq!((actual_owner, device, kind), (owner, 17, TYPE));
                            taps.push((phase, at, samples.len()));
                        },
                    )
                    .unwrap();
                let expected = if bypassed {
                    [1.0, -0.5]
                } else {
                    [0.25, -0.125]
                };
                for actual in segment {
                    for (actual, expected) in actual.iter().zip(expected) {
                        assert!((actual - expected).abs() < 1.0e-6);
                    }
                }
            }
            chain.commit_block();
            let peaks = meter.take_peaks();
            assert_eq!(peaks.input, 10.0);
            let output = peaks.output[0].max(peaks.output[1]);
            assert!((output - if bypassed { 1.0 } else { 0.25 }).abs() < 1.0e-6);
            assert_eq!(foreign.first_input, Some([1.0, -0.5]));
            assert_eq!(
                (foreign.segments, foreign.next, foreign.rejections),
                (2, 5, 0)
            );
            assert_eq!(
                taps,
                vec![
                    (NodeSignalPhase::Input, 0, 3),
                    (NodeSignalPhase::Output, 0, 3),
                    (NodeSignalPhase::Input, 3, 2),
                    (NodeSignalPhase::Output, 3, 2)
                ]
            );
        }
    }
}

#[test]
fn missing_foreign_context_refuses_and_failed_processing_revokes_without_replaying_history() {
    let instance = declaration(ProcessorChainOwner::Main, false);
    let mut foreign = endpoint(&instance);
    foreign.fail = true;
    let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
    assert_eq!(
        chain.process_block(&mut [[1.0; 2]]),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    );
    let mut taps = Vec::new();
    chain.begin_block();
    assert_eq!(
        chain.process_range_tapped_with_context(
            0..1,
            &mut [[1.0; 2]],
            crate::StageProcessContext::new(0, None, None).with_foreign(&mut foreign),
            &mut |_, _, _, phase, _, _| taps.push(phase),
        ),
        Err(DeviceContractError::ForeignProcessingFailed)
    );
    chain.rollback_block();
    assert_eq!((foreign.segments, foreign.rejections), (1, 1));
    assert_eq!(taps, vec![NodeSignalPhase::Input]);
    chain.begin_block();
    assert_eq!(
        chain.process_range_tapped_with_context(
            0..1,
            &mut [[1.0; 2]],
            crate::StageProcessContext::new(0, None, None).with_foreign(&mut foreign),
            &mut |_, _, _, _, _, _| {},
        ),
        Err(DeviceContractError::ForeignProcessingFailed)
    );
    assert_eq!((foreign.segments, foreign.rejections), (1, 2));
}

#[test]
fn aligned_foreign_bypass_keeps_only_the_same_graph_configuration_not_tail_or_source_authority() {
    let old = NativeRuntimeChain::new_prepared(vec![declaration(ProcessorChainOwner::Main, false)])
        .unwrap();
    let mut next =
        NativeRuntimeChain::new_prepared(vec![declaration(ProcessorChainOwner::Main, true)])
            .unwrap();
    assert!(old.configuration_matches_range(&next, 0..1));
    assert_eq!(
        old.zero_input_drain_for_range(0..1),
        Some(crate::OutputTail::Unbounded)
    );
    assert_eq!(
        next.process_block(&mut [[1.0; 2]]),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    );
    for change in 0..3 {
        let mut changed = declaration(ProcessorChainOwner::Main, true);
        match change {
            0 => changed.device_id += 1,
            1 => changed.owner = ProcessorChainOwner::Track(5),
            _ => {
                changed.definition = Some(PreparedProcessorFactory::Foreign(
                    PreparedForeignProcessor::new(8, 4, 16).unwrap(),
                ))
            }
        }
        let changed = NativeRuntimeChain::new_prepared(vec![changed]).unwrap();
        assert!(!old.configuration_matches_range(&changed, 0..1));
    }
    let removed = NativeRuntimeChain::new_prepared(Vec::new()).unwrap();
    assert!(!old.configuration_matches_range(&removed, 0..1));
}

#[test]
fn graph_configuration_and_retargeting_keep_the_exact_shared_source_epoch() {
    let binding = hex_lattice_contract::ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let mut before = declaration(ProcessorChainOwner::Main, false);
    let facts = PreparedForeignProcessor::new(8, 3, 16).unwrap();
    before.definition = Some(PreparedProcessorFactory::Foreign(
        facts.with_binding(binding).unwrap(),
    ));
    let before = NativeRuntimeChain::new_prepared(vec![before]).unwrap();
    let mut after = declaration(ProcessorChainOwner::Main, false);
    after.definition = Some(PreparedProcessorFactory::Foreign(
        facts
            .with_binding(hex_lattice_contract::ForeignProcessorBinding {
                epoch: 4,
                ..binding
            })
            .unwrap(),
    ));
    let after = NativeRuntimeChain::new_prepared(vec![after]).unwrap();
    assert!(!before.configuration_matches_range(&after, 0..1));
    assert!(!after.can_retarget_parameters_from_range(&before, 0..1));
    assert!(
        facts
            .with_binding(hex_lattice_contract::ForeignProcessorBinding { root: 0, ..binding })
            .is_err()
    );
}

#[test]
fn malformed_foreign_declarations_refuse_before_any_endpoint_is_borrowed() {
    for args in [(0, 3, 16), (8, 3, 0), (8, u32::MAX, 1)] {
        assert!(PreparedForeignProcessor::new(args.0, args.1, args.2).is_err());
    }
    for variant in 0..3 {
        let mut instance = declaration(ProcessorChainOwner::Track(5), false);
        match variant {
            0 => instance.configuration = None,
            1 => {
                instance.configuration = Some(Arc::new(
                    NativeDeviceState::new(DeviceTypeId::from_static("test.other"), 1, vec![])
                        .unwrap(),
                ))
            }
            _ => instance.matrix = StereoMatrix::new([[0.5, 0.0], [0.0, 0.5]]).unwrap(),
        }
        assert!(matches!(
            NativeRuntimeChain::new_prepared(vec![instance]),
            Err(DeviceContractError::ForeignProcessingUnavailable)
        ));
    }
}

#[test]
fn finite_foreign_tail_requires_original_provider_observation_in_chain_transaction() {
    let mut instance = declaration(ProcessorChainOwner::Main, false);
    let facts = PreparedForeignProcessor::new(8, 3, 16)
        .unwrap()
        .with_output_tail(crate::OutputTail::Finite { max_tail_frames: 3 });
    instance.definition = Some(PreparedProcessorFactory::Foreign(facts));
    let mut foreign = endpoint(&instance);
    let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
    let mut next = declaration(ProcessorChainOwner::Main, false);
    next.definition = Some(PreparedProcessorFactory::Foreign(
        PreparedForeignProcessor::new(8, 4, 16)
            .unwrap()
            .with_output_tail(crate::OutputTail::Finite { max_tail_frames: 3 }),
    ));
    let successor = NativeRuntimeChain::new_prepared(vec![next]).unwrap();
    assert!(!successor.can_inherit_with_completed_foreign_range(&chain, 0..1));
    assert_eq!(
        chain.zero_input_drain_for_range(0..1),
        Some(crate::OutputTail::Finite {
            max_tail_frames: 22
        })
    );
    assert!(!chain.committed_range_is_quiescent(0..1));
    chain.begin_block();
    chain
        .process_range_with_foreign(0..1, &mut [[0.0; 2]], 0, None, None, &mut foreign)
        .unwrap();
    chain.commit_block();
    assert!(
        !chain.committed_range_is_quiescent(0..1),
        "silence is not a host acceptance proof"
    );
    foreign.drained = true;
    chain.begin_block();
    chain
        .process_range_with_foreign(0..1, &mut [[0.0; 2]], 1, None, None, &mut foreign)
        .unwrap();
    assert!(chain.speculative_range_is_quiescent(0..1));
    assert!(!chain.committed_range_is_quiescent(0..1));
    assert!(!successor.can_inherit_with_completed_foreign_range(&chain, 0..1));
    chain.rollback_block();
    assert!(!chain.speculative_range_is_quiescent(0..1));
    chain.begin_block();
    chain
        .process_range_with_foreign(0..1, &mut [[0.0; 2]], 2, None, None, &mut foreign)
        .unwrap();
    chain.commit_block();
    assert!(chain.committed_range_is_quiescent(0..1));
    assert!(successor.can_inherit_with_completed_foreign_range(&chain, 0..1));
    assert!(!successor.can_inherit_from(&chain));
    foreign.drained = false;
    chain.begin_block();
    chain
        .process_range_with_foreign(0..1, &mut [[1.0; 2]], 3, None, None, &mut foreign)
        .unwrap();
    assert!(!chain.speculative_range_is_quiescent(0..1));
    chain.commit_block();
    assert!(!chain.committed_range_is_quiescent(0..1));
    assert!(!successor.can_inherit_with_completed_foreign_range(&chain, 0..1));
}

#[test]
fn parameter_capability_default_refuses_nonempty_without_silent_loss_and_preserves_empty_processing()
 {
    let declaration = declaration(ProcessorChainOwner::Main, false);
    let mut endpoint = endpoint(&declaration);
    let node = ForeignProcessorNode {
        owner: declaration.owner,
        device_id: 17,
        device_type: TYPE,
        sample_rate: 48_000,
        configuration: declaration.configuration.as_deref().unwrap(),
        prepared: PreparedForeignProcessor::new(8, 3, 16).unwrap(),
        automation: None,
        bypassed: false,
        input_gain: 10.0,
        output_gain: 0.1,
    };
    let mut frames = [[1.0, -0.5]; 2];
    endpoint
        .process_segment_with_parameters(node, 0, &mut frames, &[], None)
        .unwrap();
    assert_eq!(frames, [[2.5, -1.25]; 2]);
    assert_eq!(endpoint.segments, 1);
    assert_eq!(
        endpoint.process_segment_with_parameters(
            node,
            2,
            &mut frames,
            &[ForeignParameterPoint {
                frame: 0,
                id: 0,
                normalized: 0.5
            }],
            None
        ),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    );
    assert_eq!(frames, [[0.0; 2]; 2]);
    assert_eq!(endpoint.segments, 1);
    assert_eq!(endpoint.rejections, 1);
}

#[test]
fn retained_programs_keep_exact_allocations_and_refuse_alias_or_capacity_without_mutation() {
    use std::{
        num::NonZeroU64,
        sync::atomic::{AtomicUsize, Ordering},
    };
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    struct Value(f64);
    impl Drop for Value {
        fn drop(&mut self) {
            DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl ForeignAutomationProgram for Value {
        fn render_quantum(
            &self,
            _: &[Option<u64>],
            _: &[u16],
            output: &mut [ForeignParameterPoint],
        ) -> Result<usize, DeviceContractError> {
            output[0] = ForeignParameterPoint {
                id: 0,
                frame: 0,
                normalized: self.0,
            };
            Ok(1)
        }
    }
    let binding = ForeignProcessorBinding {
        root: 1,
        instance: 2,
        graph: 3,
        epoch: 4,
    };
    let make = |binding, key, value| {
        PreparedForeignAutomation::new(binding, NonZeroU64::new(key).unwrap(), Value(value), 0)
            .unwrap()
    };
    let old = make(binding, 1, 0.25);
    let old_bytes = old.storage_bytes();
    let mut next = make(binding, 2, 0.5);
    let current_bytes = next.storage_bytes();
    next.retain_previous_on_control(&old).unwrap();
    assert_eq!(next.storage_bytes(), old_bytes + current_bytes);
    drop(old);
    assert_eq!(DROPS.load(Ordering::SeqCst), 0);
    let runtime = next.clone();
    assert!(runtime.shares_storage_with(&next));
    assert_eq!(runtime.storage_owners().count(), 2);
    for (owner, bytes) in runtime.storage_owners() {
        assert_eq!(Arc::strong_count(owner), 2);
        assert_eq!(bytes, current_bytes);
    }
    let mut points = [ForeignParameterPoint::default(); 1];
    for (key, expected) in [(1, 0.25), (2, 0.5)] {
        runtime
            .borrow()
            .render_revision(NonZeroU64::new(key).unwrap(), &[Some(0)], &[], &mut points)
            .unwrap();
        assert_eq!(points[0].normalized, expected);
    }
    assert!(
        !runtime
            .borrow()
            .contains_revision(NonZeroU64::new(3).unwrap())
    );
    assert!(
        runtime
            .borrow()
            .render_revision(NonZeroU64::new(3).unwrap(), &[Some(0)], &[], &mut points)
            .is_err()
    );
    drop(runtime);
    for key in 3..=9 {
        let mut current = make(binding, key, 0.75);
        current.retain_previous_on_control(&next).unwrap();
        next = current;
    }
    assert_eq!(
        next.storage_owners().count(),
        1 + MAX_RETAINED_FOREIGN_PROGRAMS
    );
    for (other_binding, key) in [
        (binding, 10),
        (binding, 9),
        (
            ForeignProcessorBinding {
                epoch: 5,
                ..binding
            },
            10,
        ),
    ] {
        let mut refused = make(other_binding, key, 0.875);
        let bytes = refused.storage_bytes();
        assert!(refused.retain_previous_on_control(&next).is_err());
        assert_eq!(refused.storage_owners().count(), 1);
        assert_eq!(refused.storage_bytes(), bytes);
        assert!(!refused.shares_storage_with(&next));
    }
    assert_eq!(next.storage_owners().count(), 9);
    next.borrow()
        .render_revision(NonZeroU64::MIN, &[Some(0)], &[], &mut points)
        .unwrap();
    assert_eq!(points[0].normalized, 0.25);
    let huge = usize::MAX / 2;
    let previous =
        PreparedForeignAutomation::new(binding, NonZeroU64::new(20).unwrap(), Value(0.25), huge)
            .unwrap();
    let mut refused =
        PreparedForeignAutomation::new(binding, NonZeroU64::new(21).unwrap(), Value(0.5), huge)
            .unwrap();
    let bytes = refused.storage_bytes();
    assert_eq!(
        refused.retain_previous_on_control(&previous),
        Err(DeviceContractError::RuntimeBudgetExceeded)
    );
    assert_eq!(refused.storage_bytes(), bytes);
    assert_eq!(refused.storage_owners().count(), 1);
}

#[test]
fn exact_foreign_continuation_compares_only_the_named_state_pair() {
    let binding = hex_lattice_contract::ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let identity = crate::ProcessorInstanceIdentity::new(ProcessorChainOwner::Main, 17).unwrap();
    let previous = state();
    let candidate = Arc::new(
        NativeDeviceState::new(TYPE, 1, vec![4, 5, 6])
            .unwrap()
            .with_input_gain_db(20.0)
            .unwrap()
            .with_output_gain_db(-20.0)
            .unwrap(),
    );
    let declaration_for = |state: Arc<NativeDeviceState>, binding| {
        let mut entry = declaration(ProcessorChainOwner::Main, false);
        entry.configuration = Some(state);
        entry.definition = Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(8, 3, 16)
                .unwrap()
                .with_binding(binding)
                .unwrap(),
        ));
        NativeRuntimeChain::new_prepared(vec![entry]).unwrap()
    };
    let old = declaration_for(Arc::clone(&previous), binding);
    let next = declaration_for(Arc::clone(&candidate), binding);
    let proof =
        crate::ForeignConfigurationContinuation::new(identity, binding, &previous, &candidate)
            .unwrap();
    assert!(!old.configuration_matches_range(&next, 0..1));
    assert!(old.configuration_matches_range_with_foreign_continuation(&next, 0..1, &proof));
    assert!(!next.configuration_matches_range_with_foreign_continuation(&old, 0..1, &proof));

    let copied = Arc::new(
        NativeDeviceState::new(TYPE, 1, vec![4, 5, 6])
            .unwrap()
            .with_input_gain_db(20.0)
            .unwrap()
            .with_output_gain_db(-20.0)
            .unwrap(),
    );
    let reconstructed = declaration_for(copied, binding);
    assert!(!old.configuration_matches_range_with_foreign_continuation(
        &reconstructed,
        0..1,
        &proof
    ));
    let changed_epoch = declaration_for(
        Arc::clone(&candidate),
        hex_lattice_contract::ForeignProcessorBinding {
            epoch: 4,
            ..binding
        },
    );
    assert!(!old.configuration_matches_range_with_foreign_continuation(
        &changed_epoch,
        0..1,
        &proof
    ));
    let wrong_identity =
        crate::ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(5), 17).unwrap();
    let wrong = crate::ForeignConfigurationContinuation::new(
        wrong_identity,
        binding,
        &previous,
        &candidate,
    )
    .unwrap();
    assert!(!old.configuration_matches_range_with_foreign_continuation(&next, 0..1, &wrong));
    let mut bypassed = declaration(ProcessorChainOwner::Main, true);
    bypassed.configuration = Some(Arc::clone(&candidate));
    bypassed.definition = Some(PreparedProcessorFactory::Foreign(
        PreparedForeignProcessor::new(8, 3, 16)
            .unwrap()
            .with_binding(binding)
            .unwrap(),
    ));
    let bypassed = NativeRuntimeChain::new_prepared(vec![bypassed]).unwrap();
    assert!(!old.configuration_matches_range_with_foreign_continuation(&bypassed, 0..1, &proof));

    let automation = crate::PreparedParameterAutomation::new_with_host(
        vec![],
        vec![crate::HostAutomationLane {
            target: hex_lattice_contract::DeviceAutomationTarget::HostInputGain,
            points: 0..1,
        }],
        vec![crate::ParameterAutomationPoint {
            beat_raw: 0,
            normalized: 0.5,
            step: true,
            curve_tension_millis: 0,
        }],
    )
    .unwrap();
    let mut automated_old = declaration_for(Arc::clone(&previous), binding);
    let mut automated_next = declaration_for(Arc::clone(&candidate), binding);
    automated_old.entries[0].automation = automation.clone();
    automated_next.entries[0].automation = automation;
    assert!(
        !automated_old.configuration_matches_range_with_foreign_continuation(
            &automated_next,
            0..1,
            &proof
        )
    );
    let instrument_chain = |state| {
        let mut entry = declaration(ProcessorChainOwner::Main, false);
        entry.configuration = Some(state);
        entry.definition = Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(8, 3, 16)
                .unwrap()
                .with_binding(binding)
                .unwrap()
                .with_instrument_profile(),
        ));
        NativeRuntimeChain::new_prepared(vec![entry]).unwrap()
    };
    let instrument_old = instrument_chain(Arc::clone(&previous));
    let instrument_next = instrument_chain(Arc::clone(&candidate));
    assert!(
        !instrument_old.configuration_matches_range_with_foreign_continuation(
            &instrument_next,
            0..1,
            &proof
        )
    );
    let mut native_old = declaration_for(Arc::clone(&previous), binding);
    let mut native_next = declaration_for(Arc::clone(&candidate), binding);
    native_old.entries[0].runtime = crate::runtime_ownership::RuntimeOwnership::Memoryless;
    native_next.entries[0].runtime = crate::runtime_ownership::RuntimeOwnership::Memoryless;
    assert!(
        !native_old.configuration_matches_range_with_foreign_continuation(
            &native_next,
            0..1,
            &proof
        )
    );
    assert!(
        crate::ForeignConfigurationContinuation::new(
            identity,
            hex_lattice_contract::ForeignProcessorBinding { root: 0, ..binding },
            &previous,
            &candidate,
        )
        .is_err()
    );
    assert!(
        crate::ForeignConfigurationContinuation::new(
            identity,
            hex_lattice_contract::ForeignProcessorBinding {
                instance: 18,
                ..binding
            },
            &previous,
            &candidate,
        )
        .is_err()
    );
    let changed_gain = candidate.as_ref().clone().with_input_gain_db(0.0).unwrap();
    assert!(
        crate::ForeignConfigurationContinuation::new(identity, binding, &previous, &changed_gain)
            .is_err()
    );
}

#[test]
fn foreign_auxiliary_stage_delivers_aligned_stereo_sidechain_key() {
    struct SidechainEndpoint {
        seen_key: Vec<StereoFrame>,
        seen_main: Vec<StereoFrame>,
    }
    impl ForeignProcessors for SidechainEndpoint {
        fn process_segment(
            &mut self,
            _: ForeignProcessorNode<'_>,
            _: usize,
            _: &mut [StereoFrame],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            panic!("expected process_segment_with_sidechain for keyed auxiliary stage");
        }
        fn process_segment_with_sidechain(
            &mut self,
            node: ForeignProcessorNode<'_>,
            frame_offset: usize,
            frames: &mut [StereoFrame],
            sidechain: &[StereoFrame],
            parameters: &[ForeignParameterPoint],
            _: Option<&dyn NativeInstrumentClock>,
        ) -> Result<(), DeviceContractError> {
            assert_eq!(frame_offset, 2);
            assert!(parameters.is_empty());
            assert_eq!(frames.len(), sidechain.len());
            self.seen_main.extend_from_slice(frames);
            self.seen_key.extend_from_slice(sidechain);
            if !node.bypassed {
                for (main, key) in frames.iter_mut().zip(sidechain) {
                    main[0] *= 1.0 - key[0].abs();
                    main[1] *= 1.0 - key[1].abs();
                }
            }
            Ok(())
        }
        fn reject_callback(&mut self) {}
    }

    let instance = declaration(ProcessorChainOwner::Track(2), false);
    let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
    let mut frames: [StereoFrame; 4] = [[0.5, -0.5], [0.25, -0.25], [1.0, -1.0], [0.5, 0.5]];
    let key: [StereoFrame; 4] = [[0.5, 0.25], [0.0, 0.5], [0.25, 0.75], [0.5, 0.0]];
    let mut endpoint = SidechainEndpoint {
        seen_key: Vec::new(),
        seen_main: Vec::new(),
    };
    chain.begin_block();
    let mut silence = [[0.0; 2]; 4];
    let block = crate::StereoAuxiliaryBlock::new(&mut frames, Some(&key), &mut silence, 4).unwrap();
    let context = crate::StageProcessContext::new(2, None, None).with_foreign(&mut endpoint);
    chain
        .process_auxiliary_stage_with_context(0, block, context, &mut |_, _, _, _, _, _| {})
        .unwrap();
    assert_eq!(endpoint.seen_key, key);
    assert_eq!(
        endpoint.seen_main,
        vec![[0.5, -0.5], [0.25, -0.25], [1.0, -1.0], [0.5, 0.5]]
    );
    // Endpoint leaves input_gain untouched while host applies -20 dB output trim (*0.1):
    // frame[0] = [0.5 * (1 - 0.5) * 0.1, -0.5 * (1 - 0.25) * 0.1] = [0.025, -0.0375].
    assert!((frames[0][0] - 0.025_f32).abs() < 1e-5);
    assert!((frames[0][1] + 0.0375_f32).abs() < 1e-5);
}

#[test]
fn bypassed_instrument_clock_requires_shared_state_even_with_a_continuation() {
    let owner = ProcessorChainOwner::Track(1);
    let binding = hex_lattice_contract::ForeignProcessorBinding {
        root: 1,
        instance: 17,
        graph: 2,
        epoch: 3,
    };
    let identity = crate::ProcessorInstanceIdentity::new(owner, 17).unwrap();
    let slot = |configuration| {
        let mut node = declaration(owner, true);
        node.configuration = Some(configuration);
        node.definition = Some(PreparedProcessorFactory::Foreign(
            PreparedForeignProcessor::new(8, 3, 16)
                .unwrap()
                .with_binding(binding)
                .unwrap()
                .with_instrument_profile(),
        ));
        node
    };
    let original = state();
    let previous = slot(Arc::clone(&original));
    for (next, expected) in [(Arc::clone(&original), true), (state(), false)] {
        let candidate = slot(Arc::clone(&next));
        let proof =
            crate::ForeignConfigurationContinuation::new(identity, binding, &original, &next)
                .unwrap();
        assert_eq!(proof.matches_instrument(&previous, &candidate), expected);
    }
}
