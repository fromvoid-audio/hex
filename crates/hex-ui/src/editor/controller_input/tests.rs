//! Non-GPUI unit tests for controller input connection ownership.
use super::*;
#[test]
fn delayed_connection_a_results_cannot_cancel_or_mark_connection_b() {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "controller".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let instrument = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let input = Arc::new(LiveExpressionInput::new(1, track, instrument));
    let mut state = ControllerInput::default();
    state.activation = 2;
    state.input = Some(Arc::clone(&input));
    let notes = Arc::new(hex_midi::HeldNoteInput::default());
    state.held_notes = Some(Arc::clone(&notes));
    assert_eq!(
        state.connection_event(1, Err("delayed a failure".into())),
        None
    );
    assert!(!input.is_cancelled());
    assert!(!notes.is_cancelled());
    assert_eq!(state.connection_event(1, Ok(true)), None);
    assert!(!state.connected);
    state.connection_event(2, Ok(true));
    assert!(state.connected);
    state.connection_event(1, Ok(false));
    assert!(state.connected);
    assert!(!input.is_cancelled());
    assert_eq!(
        state.connection_event(2, Err("b disconnected".into())),
        Some("b disconnected".into())
    );
    assert!(input.is_cancelled());
    assert!(notes.is_cancelled());
    assert!(state.step_faulted);
    assert!(!state.connected);
}
