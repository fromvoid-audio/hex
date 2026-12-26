//! Exercise the registered effect through the public host contract.
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, PreparedProcessorFactory, TuningTable,
};
use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};

#[test]
fn grain_echo_anchor_repeats_a_stereo_impulse_on_time() {
    let registry = hex_devices::native_registry().unwrap();
    let id = DeviceTypeId::from_static("hex.grain-echo");
    let def = registry
        .definition(id)
        .expect("grain echo in the effect catalog");
    let mut state = def.default_state().unwrap();
    for (number, value) in [
        (1, ParameterValue::Choice(0)),
        (2, ParameterValue::Float(10.0)),
        (8, ParameterValue::Float(1.0)),
        (9, ParameterValue::Float(0.5)),
        (10, ParameterValue::Float(1.0)),
    ] {
        state = def
            .patch_parameter(&state, ParameterId::from_static(number), value)
            .unwrap();
    }
    let prepared = registry
        .prepare_runtime_device(
            &state,
            &DevicePreparationContext {
                sample_rate: 48_000,
                tuning: &TuningTable::default(),
                resources: &EMPTY_DEVICE_RESOURCES,
            },
        )
        .unwrap();
    let Some(PreparedProcessorFactory::Owned(factory)) = prepared.processor else {
        panic!("expected an owned stereo effect")
    };
    assert_eq!(factory.algorithmic_latency_frames(), Some(0));
    let mut runtime = factory.create_runtime().unwrap();
    let mut frames = [[0.0; 2]; 1_441];
    frames[0] = [0.5, -0.25];
    for block in frames.chunks_mut(127) {
        runtime.begin_block();
        runtime.process_block(block, &EMPTY_DEVICE_RESOURCES);
        runtime.commit_block();
    }
    for (i, sample) in frames.iter().enumerate() {
        let expected = match i {
            480 => [0.5, -0.25],
            960 => [0.25, -0.125],
            1440 => [0.125, -0.0625],
            _ => [0.; 2],
        };
        assert_eq!(*sample, expected, "frame {i}");
    }
}
