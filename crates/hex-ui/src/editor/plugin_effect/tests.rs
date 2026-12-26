use super::*;
use hex_plugin_catalog::PluginRole;
use hex_project::{Command, Created, Editor, Project, TrackSelectionIds};

#[test]
fn resolve_plugin_destination_replaces_occupied_instruments_and_respects_track_ownership() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(empty_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "empty".into(),
        }))
        .unwrap()
    else {
        panic!("empty track");
    };
    let Created::Track(native_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "native".into(),
        }))
        .unwrap()
    else {
        panic!("native track");
    };
    let sine = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.test.sine"),
    )
    .unwrap();
    let Created::Device(native_instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: native_track,
                state: sine,
            },
        ))
        .unwrap()
    else {
        panic!("native instrument");
    };
    let source = editor
        .project()
        .track(native_track)
        .unwrap()
        .source_id()
        .unwrap();
    let Created::Track(contributor) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "contributor".into(),
        }))
        .unwrap()
    else {
        panic!("contributor");
    };
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: contributor,
                source: Some(source),
            },
        ))
        .unwrap();
    let Created::Track(vst3_track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "vst3".into(),
        }))
        .unwrap()
    else {
        panic!("vst3 track");
    };
    let vst3_state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![1],
    )
    .unwrap();
    let Created::Device(vst3_instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: vst3_track,
                state: vst3_state,
            },
        ))
        .unwrap()
    else {
        panic!("vst3 instrument");
    };
    let Created::Track(group) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[empty_track]).unwrap(),
            name: "group".into(),
        }))
        .unwrap()
    else {
        panic!("group");
    };
    let Created::ReturnTrack(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };

    let project = editor.project();
    // Empty track (from Track or pre-resolved Instrument drop target) -> Instrument(track).
    for destination in [
        PluginEffectDestination::Track(empty_track),
        PluginEffectDestination::Instrument(empty_track),
    ] {
        assert_eq!(
            EditorView::resolve_plugin_destination(
                project,
                PluginRole::Instrument,
                destination,
                None,
            ),
            Ok((PluginEffectDestination::Instrument(empty_track), None))
        );
    }
    // Occupied track (native or VST3) -> ReplaceInstrument { track, instrument }.
    assert_eq!(
        EditorView::resolve_plugin_destination(
            project,
            PluginRole::Instrument,
            PluginEffectDestination::Track(native_track),
            None,
        ),
        Ok((
            PluginEffectDestination::ReplaceInstrument {
                track: native_track,
                instrument: native_instrument,
            },
            None,
        ))
    );
    assert_eq!(
        EditorView::resolve_plugin_destination(
            project,
            PluginRole::Instrument,
            PluginEffectDestination::Track(vst3_track),
            None,
        ),
        Ok((
            PluginEffectDestination::ReplaceInstrument {
                track: vst3_track,
                instrument: vst3_instrument,
            },
            None,
        ))
    );
    // A group takes an instrument for the tracks inside it.
    assert_eq!(
        EditorView::resolve_plugin_destination(
            project,
            PluginRole::Instrument,
            PluginEffectDestination::Track(group),
            None,
        ),
        Ok((PluginEffectDestination::Instrument(group), None))
    );
    // Non-receiving contributor track, Return, and Main refuse VST3 instrument.
    for destination in [
        PluginEffectDestination::Track(contributor),
        PluginEffectDestination::Instrument(contributor),
        PluginEffectDestination::Return(bus),
        PluginEffectDestination::Main,
    ] {
        assert!(
            EditorView::resolve_plugin_destination(
                project,
                PluginRole::Instrument,
                destination,
                None,
            )
            .is_err()
        );
    }
    // VST3 effect keeps Track(track) and preserves before == Some(instrument).
    assert_eq!(
        EditorView::resolve_plugin_destination(
            project,
            PluginRole::Effect,
            PluginEffectDestination::Track(native_track),
            Some(native_instrument),
        ),
        Ok((
            PluginEffectDestination::Track(native_track),
            Some(native_instrument),
        ))
    );
}
