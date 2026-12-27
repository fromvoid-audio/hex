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
            meter,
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

            for direct in [false, true] {
                chain.set_direct_commit(direct);
                chain.begin_block();
                let mut frames = [[0.2, -0.15]; 263];
                chain.process_block(&mut frames).unwrap();
                chain.commit_block();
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
