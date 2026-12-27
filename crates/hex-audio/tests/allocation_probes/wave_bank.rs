use hex_devices::wave_bank::{DEFINITION, PreparedWaveBank, TYPE_ID};
use hex_lattice::{
    DeviceMeter, NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance,
    ProcessorChainOwner, StereoMatrix,
};
use hex_lattice_contract::NativeDeviceMetadata;
use std::sync::Arc;

#[test]
fn filter_processes_transactions_and_bypass_without_allocating() {
    for bypassed in [false, true] {
        let state = DEFINITION.default_state().unwrap();
        let factory = PreparedWaveBank::prepare_owned(&state, 48000, &[]).unwrap();
        let meter = Arc::new(DeviceMeter::default());
        let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: meter.clone(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 1,
            device_type: TYPE_ID,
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
            assert_eq!(meter.wave_bank(), None);

            for direct in [false, true] {
                chain.set_direct_commit(direct);
                let before = meter.wave_bank();
                chain.begin_block();
                let mut frames = [[0.2, -0.15]; 263];
                chain.process_block(&mut frames).unwrap();
                assert_eq!(meter.wave_bank(), before);
                chain.commit_block();
                if bypassed {
                    assert_eq!(meter.wave_bank(), None);
                } else {
                    assert_ne!(meter.wave_bank(), before);
                }
                assert!(frames.iter().flatten().all(|v| v.is_finite()));
                assert_eq!(frames == [[0.2, -0.15]; 263], bypassed);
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

#[test]
fn wave_bank_ramps_and_meter_publication_are_allocation_free() {
    use hex_lattice::{EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedNativeProcessor};
    use hex_lattice_contract::{ParameterId, ParameterValue};
    struct Sweep([ParameterId; 1]);
    impl NativeParameterAutomation for Sweep {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.0
        }
        fn value_at(&self, _: ParameterId, offset: usize) -> Option<ParameterValue> {
            Some(ParameterValue::Float(offset as f32 * 100. / 256.))
        }
    }
    let sweep = Sweep([ParameterId::from_static(6)]);
    let state = DEFINITION.default_state().unwrap();
    let mut runtime = PreparedWaveBank::prepare_owned(&state, 48000, &sweep.0)
        .unwrap()
        .create_runtime();
    let meter = DeviceMeter::default();
    let mut frames = [[0.3, -0.5]; 257];
    let counts = allocation_counter::measure(|| {
        runtime
            .process_block_with_automation(&mut frames, None, &sweep, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        runtime.publish_meters(Some(&meter));
        runtime
            .process_bypassed_block_with_automation(
                &mut frames,
                None,
                &sweep,
                &EMPTY_DEVICE_RESOURCES,
            )
            .unwrap();
        runtime.reset();
    });
    assert!(meter.wave_bank().is_some());
    assert_eq!(
        (
            counts.count_total,
            counts.count_current,
            counts.bytes_total,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
}
