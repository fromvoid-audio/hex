use hex_devices::grain_echo::{TYPE_ID, parameter::*};
use hex_engine::{NativeDeviceClass, default_native_device_state, native_device_view};
use hex_lattice_contract::ParameterValue::{Choice, Float};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
};
use hex_session::Session;

#[test]
fn grain_echo_free_time_pitch_and_automation_survive_history_and_reopen() {
    let mut session = Session::new(48_000, 32, 0).unwrap();
    let Created::Track(track) = session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "echo".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(device) = session
        .command(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: default_native_device_state(TYPE_ID).unwrap(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    for (id, value) in [(GRID, Choice(0)), (TIME, Float(126.5)), (PITCH, Float(-7.))] {
        session
            .commit_device_parameter(device, id, value, None)
            .unwrap();
    }
    let edited = session.project().clone();
    assert!(session.undo());
    assert_ne!(session.project(), &edited);
    assert!(session.redo());
    assert_eq!(session.project(), &edited);
    assert!(hex_engine::project_device_modulation_target_supported(
        session.project(),
        device,
        SPREAD
    ));
    let state = edited.device(device).unwrap().state();
    for p in native_device_view(state).unwrap().parameters {
        assert!(hex_engine::native_device_automation_target_supported(
            NativeDeviceClass::Effect,
            state,
            hex_lattice_contract::DeviceAutomationTarget::Parameter(p.descriptor.id)
        ));
    }
    session
        .command(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: SCATTER,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(0.5).unwrap(),
                    outgoing: AutomationInterpolation::Linear,
                }],
            },
        ))
        .unwrap();
    let reopened = hex_storage::decode(&hex_storage::encode(session.project()).unwrap()).unwrap();
    assert_eq!(&reopened, session.project());
    let saved = reopened.device(device).unwrap();
    assert_eq!(saved.automation().len(), 1);
    let view = native_device_view(saved.state()).unwrap();
    assert_eq!(view.name, "grain echo");
    assert_eq!(view.parameters.len(), 10);
    for (id, expected) in [(GRID, Choice(0)), (TIME, Float(126.5)), (PITCH, Float(-7.))] {
        let p = view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == id)
            .unwrap();
        assert_eq!(p.value, expected);
        assert!(p.enabled);
    }
}
