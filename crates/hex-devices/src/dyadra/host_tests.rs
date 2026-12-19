use super::{DEFINITION, TYPE_ID};
use crate::device_view::{NativeDeviceClass, native_device_catalog_for_class};
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES as EMPTY, NativeInstrumentDefinition,
    NativeInstrumentEvent as Event, NativeParameterAutomation, TuningTable,
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceMetadata, NativeDeviceState, ParameterId,
    ParameterValue as Value,
};

#[test]
fn catalog_and_strict_v1_roundtrip() {
    let catalog = native_device_catalog_for_class(NativeDeviceClass::Instrument).unwrap();
    let entry = catalog.iter().find(|e| e.type_id == TYPE_ID).unwrap();
    assert_eq!(entry.name, "dyadra");
    let state = DEFINITION.default_state().unwrap();
    assert_eq!(DEFINITION.migrate_state(&state).unwrap(), state);
    for (i, d) in entry.parameters.iter().enumerate() {
        assert_eq!(d.id.value() as usize, i + 1);
        assert_eq!(DEFINITION.read_parameter(&state, d.id).unwrap(), d.default);
    }
    let mut payload = state.payload().to_vec();
    payload[4..8].copy_from_slice(&f32::NAN.to_le_bytes());
    for bytes in [payload, vec![0; 4], vec![255; state.payload().len()]] {
        let bad = NativeDeviceState::new(TYPE_ID, 1, bytes).unwrap();
        assert_eq!(DEFINITION.migrate_state(&bad), Err(Error::MalformedState));
    }
    let future = NativeDeviceState::new(TYPE_ID, 2, state.payload().to_vec()).unwrap();
    assert_eq!(
        DEFINITION.migrate_state(&future),
        Err(Error::UnsupportedStateVersion)
    );
}
struct Volume;
const VOLUME: ParameterId = ParameterId::from_static(27);
impl NativeParameterAutomation for Volume {
    fn parameter_ids(&self) -> &[ParameterId] {
        &[VOLUME]
    }
    fn value_at(&self, id: ParameterId, offset: usize) -> Option<Value> {
        (id == VOLUME && offset >= 32).then_some(Value::Float(0.))
    }
}
#[test]
fn gate_automation_and_history_follow_sample_offsets() {
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: TuningTable::neutral(),
        resources: &EMPTY,
    };
    let state = DEFINITION.default_state().unwrap();
    let prepared = DEFINITION.prepare_instrument(&state, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut r = factory.create_runtime();
    let mut twin = factory.create_runtime();
    let events = [
        Event::NoteOn {
            frame_offset: 5,
            occurrence_id: 7,
            pitch: 69,
            velocity: 127,
        },
        Event::NoteOff {
            frame_offset: 61,
            occurrence_id: 7,
        },
    ];
    assert!(r.preflight_events(&events, 61, &EMPTY).is_err());
    assert!(r.is_quiescent());
    let mut out = [[0.; 2]; 64];
    let automate = r.parameter_automation().unwrap();
    automate
        .preflight(&events, 64, None, &[], &Volume, &EMPTY)
        .unwrap();
    automate.process(&events, &mut out, None, &[], &Volume, &EMPTY);
    assert_eq!(out[..5], [[0.; 2]; 5]);
    assert!(out[6..32].iter().all(|x| x[0] > 0.));
    assert_eq!(out[32..], [[0.; 2]; 32]);
    assert!(twin.can_copy_history_from(&*r));
    twin.copy_history_from(&*r);
    let mut a = [[0.; 2]; 96];
    let mut b = a;
    r.process_block(&[], &mut a, &EMPTY);
    twin.process_block(&[], &mut b, &EMPTY);
    assert_eq!(a, b);
    assert!(a.iter().any(|x| x[0] != 0.));
    r.reset();
    assert!(r.is_quiescent());
}
