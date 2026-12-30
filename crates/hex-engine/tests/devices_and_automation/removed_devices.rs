//! A song that holds a device Hex no longer has opens without it.
use hex_engine::removed_devices::{RemovedDevices, check_unit, project_without_removed};
use hex_lattice::drum_rack::DrumRackSpec;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState, ParameterId};
use hex_project::{
    AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
    Command, Created, DeviceCommand, DeviceComparison, DeviceId, DeviceModulation, DeviceVariant,
    Editor, ElementColor, ModulationSourceId, Modulator, Project, TrackCommand, TrackId,
};
use std::num::NonZeroU64;

fn removed() -> NativeDeviceState {
    NativeDeviceState::new(
        DeviceTypeId::from_static("hex.instrument.multisample"),
        1,
        vec![1, 2, 3],
    )
    .unwrap()
}

fn run(editor: &mut Editor, command: impl Into<Command>) -> Created {
    editor.execute(command.into()).unwrap()
}

fn track(editor: &mut Editor, name: &str) -> TrackId {
    let Created::Track(track) = run(editor, TrackCommand::AddTrack { name: name.into() }) else {
        panic!("track")
    };
    track
}

fn instrument(editor: &mut Editor, track: TrackId, state: NativeDeviceState) -> DeviceId {
    let Created::Device(device) = run(editor, DeviceCommand::InsertInstrument { track, state })
    else {
        panic!("instrument")
    };
    device
}

fn effect(editor: &mut Editor, track: TrackId) -> DeviceId {
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let Created::Device(device) = run(
        editor,
        DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        },
    ) else {
        panic!("effect")
    };
    device
}

fn editor() -> Editor {
    Editor::new(Project::new(48_000).unwrap(), 32).unwrap()
}

#[test]
fn a_removed_instrument_leaves_with_its_lanes_and_its_track_stays() {
    let mut editor = editor();
    let keys = track(&mut editor, "keys");
    let device = instrument(&mut editor, keys, removed());
    let utility = effect(&mut editor, keys);
    run(
        &mut editor,
        AutomationCommand::ReplaceDeviceAutomation {
            device,
            parameter: ParameterId::from_static(1),
            points: vec![AutomationPoint {
                beat: BeatTime::ZERO,
                value: AutomationValue::new(0.5).unwrap(),
                outgoing: AutomationInterpolation::Linear,
            }],
        },
    );
    run(
        &mut editor,
        DeviceCommand::CaptureTrackSound {
            track: keys,
            slot: DeviceVariant::A,
            overwrite: false,
        },
    );

    let (opened, report) = project_without_removed(editor.project()).unwrap().unwrap();
    assert_eq!(
        report,
        RemovedDevices {
            names: vec!["multisample"],
            tracks: vec!["keys".into()],
        }
    );
    let row = opened.track(keys).unwrap();
    assert!(row.instrument().is_none());
    assert_eq!(row.devices().len(), 1);
    assert_eq!(row.devices()[0].id(), utility);
    assert!(opened.native_sources().is_empty());
    assert!(opened.track_sounds().is_empty());
    assert!(project_without_removed(&opened).unwrap().is_none());
}

#[test]
fn a_removed_instrument_leaves_its_group_and_its_drum_pad() {
    let mut editor = editor();
    let lead = track(&mut editor, "lead");
    let Created::Track(group) = run(
        &mut editor,
        TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[lead]).unwrap(),
            name: "synths".into(),
        },
    ) else {
        panic!("group")
    };
    instrument(&mut editor, group, removed());

    let drums = track(&mut editor, "drums");
    let id = NonZeroU64::new(1).unwrap();
    let mut rack = DrumRackSpec::empty_grid(id, 36, 4).unwrap();
    let pads: Vec<_> = rack.pads.iter().map(|pad| pad.pad_id).collect();
    let sampler = hex_devices::sampler::state::empty_state().unwrap();
    rack.set_pad_state(pads[0], Some(removed())).unwrap();
    rack.set_pad_state(pads[1], Some(sampler)).unwrap();
    let state = rack
        .encode_state()
        .and_then(|state| state.with_output_gain_millidb(-3_000))
        .unwrap();
    let kit = instrument(&mut editor, drums, state.clone());
    // The inactive A/B state of the rack holds the device too.
    run(
        &mut editor,
        DeviceCommand::ReplaceDeviceComparison {
            device: kit,
            state: state.clone(),
            comparison: Some(DeviceComparison::new(DeviceVariant::A, state)),
        },
    );

    let (opened, report) = project_without_removed(editor.project()).unwrap().unwrap();
    assert_eq!(report.names, ["multisample"]);
    assert_eq!(report.tracks.len(), 2, "{:?}", report.tracks);
    for name in ["synths", "drums"] {
        assert!(report.tracks.iter().any(|track| track == name), "{name}");
    }
    assert!(opened.track(group).unwrap().instrument().is_none());
    let kit = opened.device(kit).unwrap();
    for state in [kit.state(), kit.comparison().unwrap().inactive()] {
        assert_eq!(state.output_gain_millidb(), -3_000);
        let rack = DrumRackSpec::decode_and_migrate_state(state).unwrap();
        assert!(rack.pad_by_id(pads[0]).unwrap().state.is_none());
        assert!(rack.pad_by_id(pads[1]).unwrap().state.is_some());
    }
}

#[test]
fn other_songs_are_untouched_and_presets_are_refused() {
    let mut editor = editor();
    let keys = track(&mut editor, "keys");
    let sampler = hex_devices::sampler::state::empty_state().unwrap();
    let kept = instrument(&mut editor, keys, sampler);
    assert!(project_without_removed(editor.project()).unwrap().is_none());
    check_unit(&editor.project().capture_portable_device_unit(kept).unwrap()).unwrap();

    let old = track(&mut editor, "old");
    let gone = instrument(&mut editor, old, removed());
    assert_eq!(
        check_unit(&editor.project().capture_portable_device_unit(gone).unwrap()).unwrap_err(),
        "this preset needs multisample, which hex no longer includes"
    );
}

#[test]
fn a_removed_instrument_leaves_every_linked_track_and_its_unlinked_source() {
    let mut editor = editor();
    let first = track(&mut editor, "first");
    instrument(&mut editor, first, removed());
    let source = editor.project().track(first).unwrap().source_id();
    let second = track(&mut editor, "second");
    run(
        &mut editor,
        hex_project::LinkedSourceEdit::BindTrackSource {
            track: second,
            source,
        },
    );
    run(
        &mut editor,
        hex_project::LinkedSourceEdit::CreateNativeSource {
            name: "spare".into(),
            devices: vec![removed()],
            instrument_index: 0,
        },
    );

    let (opened, _) = project_without_removed(editor.project()).unwrap().unwrap();
    assert!(opened.native_sources().is_empty());
    for id in [first, second] {
        assert!(opened.track(id).unwrap().instrument().is_none());
    }
}

#[test]
fn every_removed_instrument_is_named_and_dropped() {
    for (id, name) in [
        ("hex.instrument.multisample", "multisample"),
        ("hex.instrument.subtractive", "subtractive"),
        ("hex.instrument.fm4", "fm4"),
        ("hex.instrument.sine", "sine"),
    ] {
        let type_id = DeviceTypeId::from_static(id);
        assert!(
            hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                type_id,
            )
            .is_err()
        );
        let mut editor = editor();
        let keys = track(&mut editor, "keys");
        let state = NativeDeviceState::new(type_id, 1, vec![1, 2, 3]).unwrap();
        instrument(&mut editor, keys, state);

        let (opened, report) = project_without_removed(editor.project()).unwrap().unwrap();
        assert_eq!(report.names, [name]);
        assert!(opened.track(keys).unwrap().instrument().is_none());
    }
}

#[test]
fn a_removed_instrument_takes_its_removed_modulator_along() {
    let mut editor = editor();
    let keys = track(&mut editor, "keys");
    let fm4 =
        NativeDeviceState::new(DeviceTypeId::from_static("hex.instrument.fm4"), 1, vec![]).unwrap();
    let device = instrument(&mut editor, keys, fm4);
    let pressure = NativeDeviceState::new(
        DeviceTypeId::from_static("hex.modulator.note-pressure"),
        1,
        vec![],
    )
    .unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: ModulationSourceId::new(editor.project().next_identity()).unwrap(),
            color: ElementColor::TRACK_CHOICES[0],
            enabled: true,
            state: pressure,
        }],
        vec![],
    )
    .unwrap();
    run(
        &mut editor,
        DeviceCommand::ReplaceDeviceModulation { device, modulation },
    );

    let (opened, report) = project_without_removed(editor.project()).unwrap().unwrap();
    assert_eq!(report.names, ["fm4"]);
    assert!(opened.track(keys).unwrap().instrument().is_none());
    hex_engine::PreparedRevision::prepare(
        &opened,
        &std::collections::BTreeMap::new(),
        std::sync::Arc::new(hex_devices::SineTable::new()),
        None,
    )
    .unwrap();
}

#[test]
fn channel_eq_leaves_tracks_and_drum_pads_while_eq_three_stays() {
    let channel_eq =
        NativeDeviceState::new(DeviceTypeId::from_static("hex.channel_eq"), 1, vec![0; 24])
            .unwrap();
    let eq_three =
        hex_engine::default_native_device_state(hex_devices::eq_three::EQ_THREE_TYPE_ID).unwrap();
    let mut editor = editor();
    let bass = track(&mut editor, "bass");
    for state in [channel_eq.clone(), eq_three.clone()] {
        run(
            &mut editor,
            DeviceCommand::InsertDevice {
                track: bass,
                before: None,
                state,
            },
        );
    }
    let drums = track(&mut editor, "drums");
    let mut rack = DrumRackSpec::empty_grid(NonZeroU64::new(1).unwrap(), 36, 4).unwrap();
    let pad = rack.pads[0].pad_id;
    let sampler = hex_devices::sampler::state::empty_state().unwrap();
    rack.set_pad_state(pad, Some(sampler)).unwrap();
    rack.pads[0].effects = [channel_eq, eq_three]
        .into_iter()
        .zip(1_u8..)
        .map(|(state, id)| hex_lattice::drum_rack::PadEffect {
            id: std::num::NonZeroU8::new(id).unwrap(),
            bypassed: false,
            state,
        })
        .collect();
    let kit = instrument(&mut editor, drums, rack.encode_state().unwrap());

    let (opened, report) = project_without_removed(editor.project()).unwrap().unwrap();
    assert_eq!(report.names, ["channel eq"]);
    assert_eq!(report.tracks.len(), 2, "{:?}", report.tracks);
    let kept = hex_devices::eq_three::EQ_THREE_TYPE_ID;
    let devices = opened.track(bass).unwrap().devices();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].state().type_id(), kept);
    let rack = DrumRackSpec::decode_and_migrate_state(opened.device(kit).unwrap().state()).unwrap();
    let pad = rack.pad_by_id(pad).unwrap();
    assert!(pad.state.is_some());
    assert_eq!(pad.effects.len(), 1);
    assert_eq!(pad.effects[0].state.type_id(), kept);
}
