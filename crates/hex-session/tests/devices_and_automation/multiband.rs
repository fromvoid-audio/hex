use hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID;
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::{Created, TrackCommand, TrackDeviceSlot};
use hex_session::Session;

#[test]
fn multiband_switches_edit_independently_and_reopen_with_the_band_settings() {
    let mut session = Session::new(48_000, 32, 0).unwrap();
    let state = hex_engine::default_native_device_state(MULTIBAND_DYNAMICS_TYPE_ID).unwrap();
    let Created::Track(track) = session
        .command(
            TrackCommand::InsertTrackWithDevice {
                name: "bus".into(),
                before_track: None,
                slot: TrackDeviceSlot::Effect,
                state,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let device = session.project().track(track).unwrap().devices()[0].id();
    session
        .commit_device_parameter(
            device,
            ParameterId::from_static(7),
            ParameterValue::Float(-22.5),
            None,
        )
        .unwrap();
    for id in 28..=36 {
        let before = session.project().clone();
        let value = ParameterValue::Bool((id - 28) % 3 != 0);
        session
            .commit_device_parameter(device, ParameterId::from_static(id), value, None)
            .unwrap();
        let after = session.project().clone();
        assert_ne!(before, after);
        assert!(session.undo());
        assert_eq!(session.project(), &before);
        assert!(session.redo());
        assert_eq!(session.project(), &after);
    }

    let bytes = hex_storage::encode(session.project()).unwrap();
    let reopened = hex_storage::decode(&bytes).unwrap();
    assert_eq!(&reopened, session.project());
    let view = hex_engine::native_device_view(reopened.device(device).unwrap().state()).unwrap();
    assert_eq!(view.parameters.len(), 36);
    assert_eq!(view.parameters[6].value, ParameterValue::Float(-22.5));
    for (i, p) in view.parameters[27..].iter().enumerate() {
        assert_eq!(p.value, ParameterValue::Bool(i % 3 != 0));
    }
}
