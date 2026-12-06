//! Graph-level source state, including devices with no mapped targets.
use super::*;
use hex_lattice_contract::{
    ParameterAccess, ParameterAutomation, ParameterChangeImpact, ParameterDescriptor, ParameterId,
    ParameterKind, ParameterModulation, ParameterNormalization, ParameterPresentation,
    ParameterSemantics, ParameterSmoothing, ParameterStepping, ParameterValue,
};

fn source() -> PreparedModulationSource {
    PreparedModulationSource::free(ModulationSourceId::new(1).unwrap(), 48_000.0, 12_000.0, 0.0)
        .unwrap()
}
fn chain(bypassed: bool) -> NativeRuntimeChain {
    NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: Some(
            PreparedModulationState::new(
                vec![source()],
                PreparedModulation::new(&[], &[], 1).unwrap(),
                2,
            )
            .unwrap(),
        ),
        automation: Default::default(),
        meter: Default::default(),
        owner: ProcessorChainOwner::Track(1),
        device_id: 2,
        device_type: DeviceTypeId::from_static("test.modulation.graph"),
        matrix: StereoMatrix::new([[2.0, 0.0], [0.0, 2.0]]).unwrap(),
        bypassed,
        sample_rate: 48_000,
        configuration: None,
        definition: None,
    }])
    .unwrap()
}
fn next_value(chain: &NativeRuntimeChain) -> f32 {
    let id = ParameterId::from_static(1);
    let target = ModulationTarget {
        descriptor: ParameterDescriptor {
            id,
            label: hex_lattice_contract::ParameterLabel::from_static("test"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        semantics: ParameterSemantics {
            access: ParameterAccess::ReadWrite,
            normalization: ParameterNormalization::Linear,
            stepping: ParameterStepping::Continuous,
            automation: ParameterAutomation::Unsupported,
            modulation: ParameterModulation::Unsupported,
            smoothing: ParameterSmoothing::None,
            change_impact: ParameterChangeImpact::ValueOnly,
        },
        base: ParameterValue::Float(0.5),
    };
    let program = PreparedModulation::new(
        &[target],
        &[ModulationRoute {
            source: 0,
            target: id,
            amount: 0.1,
            range: [-1.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let mut probe =
        ModulationRuntime::new(ModulationSourceBank::new(&[source()], 2).unwrap(), program)
            .unwrap();
    probe
        .inherit_committed(chain.entries[0].modulation.as_ref().unwrap())
        .unwrap();
    probe.begin();
    let mut result = 0.0;
    probe
        .render_chunk(1, None, |values| {
            let Some(ParameterValue::Float(value)) = values.value_at(id, 0) else {
                return Err(DeviceContractError::InvalidParameterValue);
            };
            result = value;
            Ok(())
        })
        .unwrap();
    result
}

#[test]
fn unassigned_sources_advance_transactionally_on_static_and_bypassed_devices() {
    for bypassed in [false, true] {
        let mut chain = chain(bypassed);
        assert!(chain.has_stateful_processors());
        assert!(!chain.static_processing_matches(&chain));
        assert!(!chain.detached_source_history_matches(&chain));
        chain.begin_block();
        let mut frames = [[0.25, -0.125]; 5];
        chain.process_block(&mut frames).unwrap();
        assert_eq!(
            frames,
            if bypassed {
                [[0.25, -0.125]; 5]
            } else {
                [[0.5, -0.25]; 5]
            }
        );
        chain.rollback_block();
        assert_eq!(next_value(&chain), 0.5);
        chain.begin_block();
        chain.process_block(&mut [[0.1; 2]; 5]).unwrap();
        chain.commit_block();
        assert!((next_value(&chain) - 0.6).abs() < 1e-6);
    }
}

#[test]
fn source_phase_survives_processor_version_changes_and_honors_tail_exclusions() {
    let mut old = chain(false);
    old.begin_block();
    old.process_block(&mut [[0.1; 2]; 5]).unwrap();
    old.commit_block();
    for transfer in [false, true] {
        let mut candidate = chain(false);
        // DSP layout versions may differ when adding/removing a mapping. The
        // source belongs to the stable device, independently of that layout.
        candidate.entries[0].runtime_version = 17;
        if transfer {
            candidate.transfer_history_from(&mut old);
        } else {
            candidate.inherit_from(&old);
        }
        assert!((next_value(&candidate) - 0.6).abs() < 1e-6);
        let mut excluded = chain(false);
        excluded
            .inherit_from_excluding_old_range(&old, 0..1)
            .unwrap();
        assert_eq!(next_value(&excluded), 0.5);
        let mut other_device = chain(false);
        other_device.entries[0].device_id = 3;
        other_device.inherit_from(&old);
        assert_eq!(next_value(&other_device), 0.5);
    }
}

#[test]
fn transient_batch_renders_modulated_and_unmodulated_live_overrides_without_unknown_parameter() {
    use std::sync::{Arc, Mutex};

    let p1 = ParameterId::from_static(1);
    let p2 = ParameterId::from_static(2);
    let descriptor_for = |id: ParameterId| ParameterDescriptor {
        id,
        label: hex_lattice_contract::ParameterLabel::from_static("param"),
        kind: ParameterKind::Float {
            min: 0.0,
            max: 1.0,
            unit: None,
        },
        default: ParameterValue::Float(0.2),
        presentation: ParameterPresentation::Linear,
    };
    let semantics = ParameterSemantics {
        access: ParameterAccess::ReadWrite,
        normalization: ParameterNormalization::Linear,
        stepping: ParameterStepping::Continuous,
        automation: ParameterAutomation::Unsupported,
        modulation: ParameterModulation::SampleRate,
        smoothing: ParameterSmoothing::None,
        change_impact: ParameterChangeImpact::ValueOnly,
    };

    #[derive(Clone, Debug, Default)]
    struct Observation {
        p1_val: Option<f32>,
        p2_val: Option<f32>,
        p1_live: bool,
        p2_live: bool,
        p1_mod: bool,
        p2_mod: bool,
    }

    #[derive(Clone)]
    struct LiveBatchRuntime {
        p1: ParameterId,
        p2: ParameterId,
        observed: Arc<Mutex<Observation>>,
    }

    impl OwnedProcessorRuntime for LiveBatchRuntime {
        fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
            parameter == self.p1 || parameter == self.p2
        }
        fn supports_live_transient_parameter(&self, parameter: ParameterId) -> bool {
            parameter == self.p1 || parameter == self.p2
        }
        fn validate_live_transient_parameter(
            &self,
            parameter: ParameterId,
            value: ParameterValue,
        ) -> Result<(), DeviceContractError> {
            if !self.supports_live_transient_parameter(parameter) {
                return Err(DeviceContractError::UnknownParameter);
            }
            match value {
                ParameterValue::Float(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Ok(()),
                _ => Err(DeviceContractError::InvalidParameterValue),
            }
        }
        fn process_block_with_automation(
            &mut self,
            frames: &mut [StereoFrame],
            _clock: Option<&dyn NativeInstrumentClock>,
            values: &dyn NativeParameterAutomation,
            _resources: &dyn DeviceResources,
        ) -> Result<(), DeviceContractError> {
            if !frames.is_empty() {
                let mut obs = self.observed.lock().unwrap();
                obs.p1_val = match values.value_at(self.p1, 0) {
                    Some(ParameterValue::Float(v)) => Some(v),
                    _ => None,
                };
                obs.p2_val = match values.value_at(self.p2, 0) {
                    Some(ParameterValue::Float(v)) => Some(v),
                    _ => None,
                };
                obs.p1_live = values.is_live_transient_override(self.p1);
                obs.p2_live = values.is_live_transient_override(self.p2);
                obs.p1_mod = values.has_sample_rate_modulation(self.p1);
                obs.p2_mod = values.has_sample_rate_modulation(self.p2);
            }
            Ok(())
        }
        fn fixed_storage_pair_bytes(&self) -> Option<usize> {
            Some(std::mem::size_of::<Self>())
        }
        fn begin_block(&mut self) {}
        fn process_block(&mut self, _frames: &mut [StereoFrame], _resources: &dyn DeviceResources) {
        }
        fn commit_block(&mut self) {}
        fn rollback_block(&mut self) {}
        fn reset(&mut self) {}
        fn committed_is_quiescent(&self) -> bool {
            true
        }
        fn speculative_is_quiescent(&self) -> bool {
            true
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    struct LiveBatchFactory {
        p1: ParameterId,
        p2: ParameterId,
        d1: ParameterDescriptor,
        d2: ParameterDescriptor,
        semantics: ParameterSemantics,
        observed: Arc<Mutex<Observation>>,
    }

    impl PreparedOwnedProcessorRuntime for LiveBatchFactory {
        fn supports_parameter_automation(&self, parameter: ParameterId) -> bool {
            parameter == self.p1 || parameter == self.p2
        }
        fn parameter_automation_descriptor(
            &self,
            parameter: ParameterId,
        ) -> Option<ParameterDescriptor> {
            if parameter == self.p1 {
                Some(self.d1)
            } else if parameter == self.p2 {
                Some(self.d2)
            } else {
                None
            }
        }
        fn parameter_modulation_semantics(
            &self,
            parameter: ParameterId,
        ) -> Option<ParameterSemantics> {
            (parameter == self.p1 || parameter == self.p2).then_some(self.semantics)
        }
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_pair_bytes(&self) -> usize {
            std::mem::size_of::<LiveBatchRuntime>()
        }
        fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
            Ok(Box::new(LiveBatchRuntime {
                p1: self.p1,
                p2: self.p2,
                observed: Arc::clone(&self.observed),
            }))
        }
        fn output_tail(&self) -> OutputTail {
            OutputTail::Finite { max_tail_frames: 0 }
        }
        fn algorithmic_latency_frames(&self) -> Option<u32> {
            Some(0)
        }
    }

    let observed = Arc::new(Mutex::new(Observation::default()));
    let d1 = descriptor_for(p1);
    let d2 = descriptor_for(p2);
    // Only p1 is in the modulation program; p2 is completely unmodulated.
    let mod_source =
        PreparedModulationSource::macro_value(ModulationSourceId::new(1).unwrap(), 48_000, 1.0)
            .unwrap();
    let mod_target = ModulationTarget {
        descriptor: d1,
        semantics,
        base: ParameterValue::Float(0.2),
    };
    let mod_program = PreparedModulation::new(
        &[mod_target],
        &[ModulationRoute {
            source: 0,
            target: p1,
            amount: 0.1,
            range: [0.0, 1.0],
        }],
        1,
    )
    .unwrap();
    let modulation = PreparedModulationState::new(vec![mod_source], mod_program, 16).unwrap();

    let identity = ProcessorInstanceIdentity {
        owner: ProcessorChainOwner::Track(1),
        device_id: 9,
    };
    let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
        modulation: Some(modulation),
        automation: Default::default(),
        meter: Default::default(),
        owner: identity.owner,
        device_id: identity.device_id,
        device_type: DeviceTypeId::from_static("test.modulation.live_batch"),
        matrix: StereoMatrix::identity(),
        bypassed: false,
        sample_rate: 48_000,
        configuration: None,
        definition: Some(PreparedProcessorFactory::Owned(Arc::new(
            LiveBatchFactory {
                p1,
                p2,
                d1,
                d2,
                semantics,
                observed: Arc::clone(&observed),
            },
        ))),
    }])
    .unwrap();

    let batch = NativeTransientBatch::try_from_slice(
        identity,
        &[
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: p1,
                value: ParameterValue::Float(0.5),
            }),
            NativeTransientOperation::Set(NativeTransientValue::Parameter {
                id: p2,
                value: ParameterValue::Float(0.75),
            }),
        ],
    )
    .unwrap();
    assert_eq!(chain.validate_transient_batch(batch), Ok(true));

    chain.begin_block();
    let mut frames = [[0.25, -0.25]; 8];
    chain
        .process_range_tapped_with_context(
            0..1,
            &mut frames,
            StageProcessContext::new(0, None, None).with_transient_batch(Some(&batch)),
            &mut |_, _, _, _, _, _| {},
        )
        .unwrap();
    chain.commit_block();

    let obs = observed.lock().unwrap();
    assert!(
        obs.p1_live,
        "ModulationBlock must forward is_live_transient_override for modulated batch parameter"
    );
    assert!(
        obs.p2_live,
        "unmodulated batch parameter must report is_live_transient_override"
    );
    assert!(obs.p1_mod, "p1 must still report sample-rate modulation");
    assert!(!obs.p2_mod, "p2 must not report sample-rate modulation");
    assert!(
        (obs.p1_val.unwrap() - 0.6).abs() < 1e-5,
        "p1 should compose live base 0.5 + macro route 0.1 = 0.6 (got {:?})",
        obs.p1_val
    );
    assert!(
        (obs.p2_val.unwrap() - 0.75).abs() < 1e-5,
        "p2 should receive unmodulated live batch value 0.75 (got {:?})",
        obs.p2_val
    );
}
