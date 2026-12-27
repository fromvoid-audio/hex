use hex_devices::phaser_flanger::{
    PHASER_FLANGER_DEFINITION, PHASER_FLANGER_TYPE_ID, PhaserFlangerDefinition,
};
use hex_lattice::{
    DeviceMeter, NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance,
    ProcessorChainOwner, StereoMatrix,
};
use hex_lattice_contract::NativeDeviceMetadata;
use std::sync::Arc;

#[test]
fn sweep_publishes_only_audible_commits_without_allocating() {
    for bypassed in [false, true] {
        let state = PHASER_FLANGER_DEFINITION.default_state().unwrap();
        let factory = PhaserFlangerDefinition::prepare_owned(&state, 48000, &[]).unwrap();
        let meter = Arc::new(DeviceMeter::default());
        let mut chain = NativeRuntimeChain::new_prepared(vec![PreparedRuntimeInstance {
            modulation: None,
            automation: Default::default(),
            meter: meter.clone(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 1,
            device_type: PHASER_FLANGER_TYPE_ID,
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
            assert_eq!(meter.stereo_sweep(), None);
            for direct in [false, true] {
                chain.set_direct_commit(direct);
                let before = meter.stereo_sweep();
                chain.begin_block();
                chain.process_block(&mut [[0.2, -0.15]; 263]).unwrap();
                assert_eq!(meter.stereo_sweep(), before);
                chain.commit_block();
                let after = meter.stereo_sweep();
                if bypassed {
                    assert_eq!(after, None);
                } else {
                    assert_ne!(before, after);
                    assert_eq!(meter.stereo_sweep(), after);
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
