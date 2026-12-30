//! Exercise the real source worker and the live callback with a mapped rack preview.
use super::*;
use hex_live_input::ComputerKeyboardInput;
use hex_project::{TrackCommand, TrackDeviceSlot};

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn monitored_rack_audition_sounds_and_releases_on_the_pad_worker() {
    if !in_instrument_driver() {
        return;
    }
    const QUANTUM: usize = 256;
    let _serial = serial();
    let mut backend = ordinary_backend(48_000, QUANTUM as u16, 2);
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(rack) = editor
        .execute(
            TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Instrument,
                    hex_lattice_contract::DRUM_RACK_TYPE_ID,
                )
                .unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("rack")
    };
    // Inserting a pad reserves the channel first and its instrument second.
    // Bind the worker to those identities before installing its prepared state.
    let channel = editor.project().next_identity();
    let identity =
        ProcessorInstanceIdentity::new(ProcessorChainOwner::Track(channel), channel + 1).unwrap();
    let binding = source_for_profile_with_authored_mode(
        &mut backend.control,
        identity,
        "processing",
        QUANTUM as u16,
        None,
        &[],
        crate::plugin_effects::PluginProfile::Instrument,
    );
    let state = backend
        .control
        .native_source_prepared_state(binding)
        .unwrap();
    // The test instrument responds to pitch 60, never to the receive key 36.
    editor
        .execute(
            TrackCommand::InsertDrumPad {
                rack,
                receive_note: 36,
                play_note: 60,
                name: "pad".into(),
                state,
            }
            .into(),
        )
        .unwrap();
    let mut f = backend.finish_fixture(binding, editor, BTreeMap::new());
    let input = Arc::new(ComputerKeyboardInput::default().with_live_notes().unwrap());
    let mut playback = compile(&f, true);
    playback
        .prepare_computer_keyboard(f.editor.project(), rack, Arc::clone(&input))
        .unwrap();
    publish(&mut f.control, playback, PublicationPolicy::InheritRuntime);
    let render = instrument_block::<QUANTUM>;
    assert_eq!(render(&mut f), [[0.; 2]; QUANTUM]);
    for _ in 0..2 {
        input
            .trigger_live_note_audition_on_control(&[(36, 110)], 4096)
            .unwrap();
        let mut heard = false;
        for _ in 0..6 {
            heard |= render(&mut f)
                .iter()
                .flatten()
                .any(|sample| sample.abs() > 0.001);
        }
        assert!(heard, "the mapped pad must sound while stopped");
        input.cancel_live_note_audition_on_control();
        for _ in 0..5 {
            render(&mut f);
        }
        assert_eq!(render(&mut f), [[0.; 2]; QUANTUM]);
        assert!(!input.is_cancelled() && !input.rejected());
        assert_eq!(
            f.control.native_source_endpoint_status(f.binding),
            Some((true, true))
        );
    }
    let returned = dispose(f);
    assert!(
        matches!(returned.disposal,native::PreparationDisposal::Reaped(retired) if retired.status.success())
    );
}
