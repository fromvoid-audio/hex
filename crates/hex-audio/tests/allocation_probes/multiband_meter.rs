use hex_devices::multiband_dynamics::{
    MULTIBAND_DYNAMICS_DEFINITION, MULTIBAND_DYNAMICS_TYPE_ID, MultibandDynamicsDefinition,
};
use hex_lattice::{
    DeviceMeter, NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance,
    ProcessorChainOwner, StereoMatrix,
};
use hex_lattice_contract::NativeDeviceMetadata;
use std::sync::Arc;

#[test]
fn multiband_switch_automation_and_history_transfer_do_not_allocate() {
    use hex_lattice::{EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedNativeProcessor};
    use hex_lattice_contract::{ParameterId, ParameterValue};
    const SWITCHES: [ParameterId; 3] = [
        ParameterId::from_static(28),
        ParameterId::from_static(32),
        ParameterId::from_static(36),
    ];
    struct Switches;
    impl NativeParameterAutomation for Switches {
        fn parameter_ids(&self) -> &[ParameterId] {
            &SWITCHES
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Bool(offset > id.value() as usize))
        }
    }
    let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
    let prep = MultibandDynamicsDefinition::prepare_owned(&state, 48_000, &SWITCHES).unwrap();
    let mut first = prep.create_runtime();
    let mut next = prep.create_runtime();
    let mut block = [[0.3, -0.5]; 257];
    let counts = allocation_counter::measure(|| {
        first
            .process_block_with_automation(&mut block, None, &Switches, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        next.copy_history_from(first.as_ref());
        next.process_block_with_automation(&mut block, None, &Switches, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn multiband_meter_publishes_only_committed_audible_blocks_without_allocating() {
    for bypassed in [false, true] {
        let state = MULTIBAND_DYNAMICS_DEFINITION.default_state().unwrap();
        let factory = MultibandDynamicsDefinition::prepare_owned(&state, 48000, &[]).unwrap();
        let meter = Arc::new(DeviceMeter::default());
        let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: meter.clone(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 1,
            device_type: MULTIBAND_DYNAMICS_TYPE_ID,
            matrix: StereoMatrix::identity(),
            bypassed,
            sample_rate: 48000,
            configuration: Some(Arc::new(state)),
            definition: Some(PreparedProcessorFactory::Owned(Arc::new(factory))),
        }])
        .unwrap();
        chain.set_metering(true);
        let counts = allocation_counter::measure(|| {
            chain.begin_block();
            chain.process_block(&mut [[0.9, -0.5]; 257]).unwrap();
            chain.rollback_block();
            assert_eq!(
                meter.take_multiband(),
                [hex_lattice::BandReading::default(); 3]
            );
            chain.begin_block();
            chain.process_block(&mut [[0.; 2]; 31]).unwrap();
            chain.commit_block();
            assert_eq!(
                meter.take_multiband(),
                [hex_lattice::BandReading::default(); 3]
            );
            for direct in [false, true] {
                chain.set_direct_commit(direct);
                chain.begin_block();
                chain.process_block(&mut [[0.2, -0.15]; 263]).unwrap();
                assert_eq!(
                    meter.take_multiband(),
                    [hex_lattice::BandReading::default(); 3]
                );
                chain.commit_block();
                let bands = meter.take_multiband();
                if bypassed {
                    assert_eq!(bands, [hex_lattice::BandReading::default(); 3]);
                } else {
                    assert!(bands[0].level > 0.1 && bands[0].level < 0.4);
                    assert_eq!(bands[0].gain_db, 0.);
                }
            }
        });
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
}
