//! Modulation in the isolated bounce, archived original and live project.
use super::*;
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{
    DeviceAutomationTarget, DeviceCommand, DeviceModulation, DeviceModulationRoute,
    MixerModulationTarget, ModulationAmount, ModulationDestination, ModulationOutputId,
    ModulationRouteId, ModulationSourceId, Modulator,
};

fn macro_bank(project: &Project, targets: &[ModulationDestination]) -> DeviceModulation {
    let next = project.next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let routes = targets
        .iter()
        .copied()
        .enumerate()
        .map(|(index, destination)| DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1 + index as u64).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination,
            amount: ModulationAmount::new(0.25).unwrap(),
            range: Default::default(),
            enabled: true,
        })
        .collect();
    DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: Default::default(),
            enabled: true,
            state: hex_devices::modulation::macro_value::Settings { value: 0.625 }
                .encode()
                .unwrap(),
        }],
        routes,
    )
    .unwrap()
}

#[test]
fn isolated_bounce_keeps_internal_modulation_and_omits_only_excluded_targets() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let mut audio = |name: &str| {
        let Created::Imported { track, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("{name}.wav").into(),
                sample_rate: 48_000,
                frames: 256,
            }))
            .unwrap()
        else {
            panic!("audio track")
        };
        track
    };
    let track = audio("drums");
    let other = audio("bass");
    let state = hex_devices::utility::UTILITY_DEFINITION
        .default_state()
        .unwrap();
    let mut insert = |track| {
        let Created::Device(device) = editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state: state.clone(),
            }))
            .unwrap()
        else {
            panic!("effect")
        };
        device
    };
    let owner = insert(track);
    let local = insert(track);
    let external = insert(other);
    let peer = |device| ModulationDestination::PeerDevice {
        device,
        device_type: state.type_id(),
        target: DeviceAutomationTarget::HostOutputGain,
        vst3_class: None,
    };
    let modulation = macro_bank(
        editor.project(),
        &[
            peer(external),
            peer(local),
            ModulationDestination::Mixer(MixerModulationTarget::TrackPan(other)),
        ],
    );
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: owner,
            modulation: modulation.clone(),
        }))
        .unwrap();
    let original = editor.project();
    let before = original.snapshot();
    let render = |target| {
        let in_place = matches!(target, BounceTarget::Track(_));
        let plan = original.plan_arrangement_bounce(&target, in_place).unwrap();
        isolated(original, &target, &plan[0], in_place).unwrap()
    };
    let archived = original
        .track_as_project(track, &std::env::temp_dir())
        .unwrap();
    let effects = archived.tracks()[0].devices();
    let archived_bank = effects[0].modulation();
    assert_eq!(archived_bank.routes().len(), 1);
    assert_eq!(archived_bank.routes()[0].destination, peer(effects[1].id()));
    assert_eq!(
        Project::from_snapshot(archived.snapshot()).unwrap(),
        archived
    );
    let single = render(BounceTarget::Track(track));
    let bank = single.device(owner).unwrap().modulation();
    assert_eq!(bank.sources(), modulation.sources());
    assert_eq!(bank.routes(), &modulation.routes()[1..2]);
    let merged = render(BounceTarget::MergedRange {
        range: hex_project::TimeRange::new(vec![track, other], 0, 256).unwrap(),
        expand_groups: false,
    });
    assert_eq!(merged.device(owner).unwrap().modulation(), &modulation);
    assert_eq!(original.snapshot(), before);
}

#[test]
fn whole_track_bounce_ignores_a_different_instruments_modulation_without_changing_it() {
    let (mut session, track, _) = fixture_at_rate(8_000);
    let Created::Track(other) = session
        .command(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "unrelated".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_devices::wavetable::WAVETABLE_DEFINITION
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("other track")
    };
    let effect = hex_devices::utility::UTILITY_DEFINITION
        .default_state()
        .unwrap();
    let Created::Device(peer) = session
        .command(Command::from(DeviceCommand::InsertDevice {
            track: other,
            before: None,
            state: effect.clone(),
        }))
        .unwrap()
    else {
        panic!("effect")
    };
    let owner = session
        .project()
        .track(other)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let bank = macro_bank(
        session.project(),
        &[ModulationDestination::PeerDevice {
            device: peer,
            device_type: effect.type_id(),
            target: DeviceAutomationTarget::Parameter(hex_devices::utility::parameter::GAIN),
            vst3_class: None,
        }],
    );
    session
        .command(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: owner,
            modulation: bank.clone(),
        }))
        .unwrap();
    let revision = session.compile_prepared_revision(None).unwrap();
    let expected = pcm(revision.clone(), 12_000);
    let folder = Folder::new();
    let (_, bounced) = session
        .bounce_arrangement(
            BounceTarget::Track(track),
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&revision),
        )
        .unwrap();
    assert!(expected.iter().flatten().any(|s| s.abs() > 0.01));
    assert!(pcm(bounced, expected.len()) == expected);
    assert_eq!(session.project().device(owner).unwrap().modulation(), &bank);
    assert!(session.undo());
    assert_eq!(session.project().device(owner).unwrap().modulation(), &bank);
}
