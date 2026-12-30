//! Modulator panel pure unit tests.
use super::*;
use hex_project::{Command, Created, Editor, Project};

fn utility_fixture() -> (Editor, DeviceId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_devices::utility::UTILITY_TYPE_ID,
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    (editor, device)
}

#[test]
fn enabling_a_route_that_closes_a_cycle_preserves_the_existing_bank() {
    let (mut editor, device) = utility_fixture();
    for _ in 0..2 {
        let modulation = apply(
            editor.project(),
            device,
            Edit::Add(SourceChoice::builtin(SourceKind::Macro)),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let bank = editor.project().device(device).unwrap().modulation();
    let [first, second] = [bank.sources()[0].id, bank.sources()[1].id];
    let mapped = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(first),
            MappingTarget::Macro(second),
            DEFAULT_MAPPING_DEPTH,
        ),
    )
    .unwrap();
    let mut routes = mapped.routes().to_vec();
    let id = ModulationRouteId::new(editor.project().next_identity() + 1).unwrap();
    routes.push(DeviceModulationRoute {
        id,
        source: second,
        destination: macro_destination(first),
        enabled: false,
        ..routes[0]
    });
    let modulation = DeviceModulation::new(mapped.sources().to_vec(), routes).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: modulation.clone(),
            },
        ))
        .unwrap();

    assert_eq!(
        apply(editor.project(), device, Edit::ToggleRoute(id)),
        Err(Invalid("modulation routes form a cycle")),
    );
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &modulation
    );
}

#[test]
fn gain_reach_follows_the_base_and_keeps_db_units_during_preview_and_edit() {
    use hex_devices::utility::{
        MAX_UTILITY_GAIN,
        parameter::{BALANCE, GAIN},
    };
    let (mut editor, device) = utility_fixture();
    let commit = |editor: &mut Editor, modulation| {
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    };
    let added = apply(
        editor.project(),
        device,
        Edit::Add(SourceChoice::builtin(SourceKind::Macro)),
    )
    .unwrap();
    let id = added.sources()[0].id;
    commit(&mut editor, added);
    let depth = 10. / hex_engine::GAIN_DEPTH_DB;
    let mapped = apply(
        editor.project(),
        device,
        Edit::Map(MappingOutput::main(id), MappingTarget::Device(GAIN), depth),
    )
    .unwrap();
    let route = mapped.routes()[0];
    assert!(route.amount.is_gain_depth());
    commit(&mut editor, mapped);
    let bank = apply(editor.project(), device, Edit::Scale(id, 0.5)).unwrap();
    let target = DeviceAutomationTarget::Parameter(GAIN);
    let scale = Some(gain_scale_for(editor.project(), device, GAIN).unwrap());
    let reach = reach(
        theme::ActiveTheme::default(),
        &bank,
        &[],
        target,
        None,
        None,
        None,
    )
    .unwrap();
    let reversed = depth_for_route(&route, -depth).unwrap();
    assert!(reversed.is_gain_depth());
    for db in [-20_f32, -4., 20.] {
        let base = 10_f32.powf(db / 20.) / MAX_UTILITY_GAIN;
        let delta = |position: f32| 20. * (position / base).log10();
        let live = |preview| {
            live::Signal::Target(target, base, None)
                .position(&bank, preview, scale, Offset::default(), |_, _| Some(1.))
                .unwrap()
        };
        assert!((delta(reach.high.apply(base, scale)) - 5.).abs() < 1e-4);
        assert!((delta(live(None)) - 5.).abs() < 1e-4);
        assert!((delta(live(Some((route.id, reversed)))) + 5.).abs() < 1e-4);
    }
    assert_eq!(reach.high.apply(0., scale), 0.);
    assert_eq!(reach.high.apply(1., scale), 1.);
    for bipolar in [true, false] {
        for state in [
            curve::Settings {
                options: curve::Options {
                    positive: !bipolar,
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode()
            .unwrap(),
            steps::Settings {
                options: steps::Options {
                    positive: !bipolar,
                    ..Default::default()
                },
                ..Default::default()
            }
            .encode()
            .unwrap(),
            lfo::Settings {
                bipolar,
                skew: -0.5,
                ..Default::default()
            }
            .encode()
            .unwrap(),
            random::Settings {
                bipolar,
                slew: 0.25,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        ] {
            let mut oscillator = bank.sources()[0].clone();
            oscillator.state = state;
            let oscillator_bank =
                hex_project::DeviceModulation::new(vec![oscillator], vec![route]).unwrap();
            let span = overlays::reach(
                theme::ActiveTheme::default(),
                &oscillator_bank,
                &[],
                target,
                None,
                None,
                None,
            )
            .unwrap();
            let base = 0.1;
            let delta = |position: f32| 20. * (position / base).log10();
            let lower = if bipolar { -5. } else { 0. };
            assert!((delta(span.low.apply(base, scale)) - lower).abs() < 1e-4);
            assert!((delta(span.high.apply(base, scale)) - 5.).abs() < 1e-4);
        }
    }
    let edited = apply(editor.project(), device, Edit::SetDepth(route.id, -depth)).unwrap();
    assert_eq!(edited.routes()[0].amount, reversed);
    let remapped = apply(
        editor.project(),
        device,
        Edit::Remap(route.id, MappingTarget::Device(BALANCE)),
    )
    .unwrap();
    assert!(!remapped.routes()[0].amount.is_gain_depth());
}

#[test]
fn added_sources_receive_distinct_canonical_colors_and_effective_feedback_matches_range_law() {
    use hex_devices::utility::parameter::GAIN;
    let (mut editor, device) = utility_fixture();

    for kind in [SourceKind::Macro, SourceKind::Lfo, SourceKind::Button] {
        let modulation = apply(
            editor.project(),
            device,
            Edit::Add(SourceChoice::builtin(kind)),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let sources = editor
        .project()
        .device(device)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    assert_eq!(sources.len(), 3);
    assert_ne!(sources[0].color, sources[1].color);
    assert_ne!(sources[1].color, sources[2].color);

    // Saved gain mappings from before fixed dB depths keep their dial travel.
    let legacy = |bank: DeviceModulation| {
        let mut routes = bank.routes().to_vec();
        for route in &mut routes {
            route.amount = ModulationAmount::new(route.amount.get()).unwrap();
        }
        DeviceModulation::new(bank.sources().to_vec(), routes).unwrap()
    };

    // Raise macro value to 0.50 and map to GAIN with depth +0.40 => static_delta = +0.20.
    for _ in 0..10 {
        let modulation = apply(
            editor.project(),
            device,
            Edit::MacroValue(sources[0].id, 0.05),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let mapped = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(sources[0].id),
            MappingTarget::Device(GAIN),
            0.4,
        ),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: legacy(mapped),
            },
        ))
        .unwrap();
    for level in [0., 0.5, 1.] {
        let scaled = apply(editor.project(), device, Edit::Scale(sources[0].id, level)).unwrap();
        let target = DeviceAutomationTarget::Parameter(GAIN);
        let feedback = reach(
            theme::ActiveTheme::default(),
            &scaled,
            &[],
            target,
            None,
            None,
            None,
        )
        .unwrap();
        assert!((feedback.static_delta.dial as f32 - 0.2 * level).abs() < 1e-5);
        assert!((feedback.high.dial as f32 - 0.4 * level).abs() < 1e-5);
        let live = live::Signal::Target(target, 0.3, None)
            .position(&scaled, None, None, Offset::default(), |_, _| Some(0.5))
            .unwrap();
        assert!((live - 0.3 - 0.2 * level).abs() < 1e-5);
    }
    let active_theme = theme::ActiveTheme::default();
    let bank = editor.project().device(device).unwrap().modulation();
    let eff = reach(
        active_theme,
        bank,
        &[],
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        None,
    )
    .expect("macro effective feedback");
    assert!(
        (eff.static_delta.dial as f32 - 0.2).abs() < 1e-5,
        "got {}",
        eff.static_delta.dial as f32
    );
    assert_eq!((eff.low.dial as f32, eff.high.dial as f32), (0.0, 0.4));
    assert_eq!(
        eff.color,
        theme::element_colors(active_theme, sources[0].color).accent
    );

    // Also map LFO with -0.30 depth => bipolar reach ±0.30, static_delta preserved.
    let mapped_lfo = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(sources[1].id),
            MappingTarget::Device(GAIN),
            -0.3,
        ),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: legacy(mapped_lfo),
            },
        ))
        .unwrap();
    let bank = editor.project().device(device).unwrap().modulation();
    let eff = reach(
        active_theme,
        bank,
        &[],
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        None,
    )
    .expect("combined effective feedback");
    assert!((eff.static_delta.dial as f32 - 0.2).abs() < 1e-5);
    assert_eq!(eff.low.dial as f32, -0.3);
    assert!((eff.high.dial as f32 - 0.7).abs() < 1e-5);
    let focused = reach(
        active_theme,
        bank,
        &[],
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        Some(MappingOutput::main(sources[1].id)),
    )
    .unwrap();
    assert_eq!(
        (focused.low.dial as f32, focused.high.dial as f32),
        (-0.3, 0.3)
    );
    assert_eq!(
        focused.color,
        theme::element_colors(active_theme, sources[1].color).accent
    );

    // With no new edit, a negative-depth LFO moves the target in the
    // opposite direction. Include the macro, then clamp the combined result.
    let target = live::Signal::Target(DeviceAutomationTarget::Parameter(GAIN), 0.6, None);
    let at = |lfo| {
        target.position(bank, None, None, Offset::default(), |id, _| {
            if id == sources[0].id { Some(0.5) } else { lfo }
        })
    };
    assert_eq!(at(None), None);
    assert!((at(Some(1.0)).unwrap() - 0.5).abs() < 1e-5);
    assert_eq!(at(Some(-1.0)), Some(1.0));
    let source = live::Signal::Source(MappingOutput::main(sources[1].id));
    assert_eq!(
        source.position(bank, None, None, Offset::default(), |_, _| Some(-1.0)),
        Some(0.0)
    );
    assert_eq!(
        source.position(bank, None, None, Offset::default(), |_, _| Some(1.0)),
        Some(1.0)
    );

    // Disabling both sources clears effective modulation feedback.
    for source_id in [sources[0].id, sources[1].id] {
        let modulation = apply(editor.project(), device, Edit::ToggleSource(source_id)).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let bank = editor.project().device(device).unwrap().modulation();
    assert!(
        reach(
            active_theme,
            bank,
            &[],
            DeviceAutomationTarget::Parameter(GAIN),
            None,
            None,
            None
        )
        .is_none()
    );
}

#[test]
fn installed_sources_copy_settings_with_fresh_identities_and_keep_note_guards() {
    static PRESET: std::sync::OnceLock<NativeDeviceState> = std::sync::OnceLock::new();
    static NOTES: std::sync::OnceLock<NativeDeviceState> = std::sync::OnceLock::new();
    let preset = PRESET.get_or_init(|| manual::Settings { value: 0.75 }.encode().unwrap());
    let notes = NOTES.get_or_init(|| adsr::Settings::default().encode().unwrap());
    let (mut editor, device) = utility_fixture();
    let add = |project: &Project, state| {
        apply(
            project,
            device,
            Edit::Add(SourceChoice::installed(state).unwrap()),
        )
    };
    assert!(add(editor.project(), notes).is_err());
    static TRIGGERED: std::sync::OnceLock<NativeDeviceState> = std::sync::OnceLock::new();
    let triggered = TRIGGERED.get_or_init(|| {
        lfo::Settings {
            trigger: lfo::Trigger::Note,
            ..Default::default()
        }
        .encode()
        .unwrap()
    });
    assert!(add(editor.project(), triggered).is_err());
    static ADVANCE: std::sync::OnceLock<NativeDeviceState> = std::sync::OnceLock::new();
    let advance = ADVANCE.get_or_init(|| {
        steps::Settings {
            options: steps::Options {
                trigger: steps::Trigger::Advance,
                ..Default::default()
            },
            ..Default::default()
        }
        .encode()
        .unwrap()
    });
    assert!(add(editor.project(), advance).is_err());
    for _ in 0..2 {
        let modulation = add(editor.project(), preset).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .device(device)
            .unwrap()
            .modulation()
            .sources()
            .len(),
        1
    );
    assert!(editor.redo());
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    let sources = reopened.device(device).unwrap().modulation().sources();
    assert_eq!(sources.len(), 2);
    assert_ne!(sources[0].id, sources[1].id);
    assert!(sources.iter().all(|source| source.state == *preset));
}

#[test]
fn every_native_modulator_resolves_to_a_menu_kind() {
    let registry = hex_devices::native_modulator_registry().unwrap();
    assert_eq!(
        SourceKind::ALL.len(),
        hex_lattice_contract::modulator::BUILTIN_MODULATOR_TYPES.len()
    );
    for id in hex_lattice_contract::modulator::BUILTIN_MODULATOR_TYPES {
        let state = registry.default_state(id).unwrap();
        assert!(SourceKind::from_state(&state).is_some());
    }
}

#[test]
fn wavetable_drum_rack_and_midi_pitch_admit_modulators_and_note_sources() {
    use hex_devices::midi_pitch::{PITCH_DEFINITION, parameter as pitch_param};
    use hex_devices::wavetable::{self, WAVETABLE_DEFINITION};
    use hex_lattice_contract::NativeDeviceMetadata;

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    let Created::Device(sub_id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: WAVETABLE_DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("expected wavetable");
    };
    let Created::Device(midi_id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMidiProcessor {
                track,
                state: PITCH_DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("expected midi pitch");
    };

    // Both Wavetable and MIDI Pitch accept note-event modulators (ADSR) and parameter routes.
    for (device, param) in [
        (sub_id, wavetable::F1_CUTOFF),
        (midi_id, pitch_param::PITCH),
    ] {
        let added = apply(
            editor.project(),
            device,
            Edit::Add(SourceChoice::builtin(SourceKind::Adsr)),
        )
        .unwrap();
        let source_id = added.sources()[0].id;
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: added,
                },
            ))
            .unwrap();
        let mapped = apply(
            editor.project(),
            device,
            Edit::Map(
                MappingOutput::main(source_id),
                MappingTarget::Device(param),
                0.4,
            ),
        )
        .unwrap();
        assert_eq!(mapped.routes().len(), 1);
    }

    // Drum Rack also admits modulator banks on its gain parameter.
    let drum_state = hex_devices::native_instrument_registry()
        .unwrap()
        .default_state(hex_lattice_contract::DRUM_RACK_TYPE_ID)
        .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::LoadInstrument {
            track,
            replacing: Some(sub_id),
            state: drum_state,
            device_name: "drum rack".into(),
        }))
        .unwrap();
    let drum_id = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let drum_added = apply(
        editor.project(),
        drum_id,
        Edit::Add(SourceChoice::builtin(SourceKind::Lfo)),
    )
    .unwrap();
    assert_eq!(drum_added.sources().len(), 2);
}

#[test]
fn cross_device_and_mixer_mapping_enforces_acyclicity_source_class_and_undo_redo() {
    use hex_devices::utility::parameter::GAIN;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track_a) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("track_a");
    };
    let Created::Track(track_b) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("track_b");
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "rev".into(),
        }))
        .unwrap()
    else {
        panic!("ret");
    };
    let util_state =
        hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID).unwrap();
    let Created::Device(dev_a) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track_a,
            before: None,
            state: util_state.clone(),
        }))
        .unwrap()
    else {
        panic!("dev_a");
    };
    let Created::Device(dev_b) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: track_b,
            before: None,
            state: util_state,
        }))
        .unwrap()
    else {
        panic!("dev_b");
    };

    // Add LFO + Envelope Follower to dev_a and LFO to dev_b.
    for (dev, kind) in [
        (dev_a, SourceKind::Lfo),
        (dev_a, SourceKind::Follower),
        (dev_b, SourceKind::Lfo),
    ] {
        let modulation = apply(
            editor.project(),
            dev,
            Edit::Add(SourceChoice::builtin(kind)),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device: dev,
                    modulation,
                },
            ))
            .unwrap();
    }
    let lfo_a = editor
        .project()
        .device(dev_a)
        .unwrap()
        .modulation()
        .sources()[0]
        .id;
    let follower_a = editor
        .project()
        .device(dev_a)
        .unwrap()
        .modulation()
        .sources()[1]
        .id;
    let lfo_b = editor
        .project()
        .device(dev_b)
        .unwrap()
        .modulation()
        .sources()[0]
        .id;

    // Audio-input modulator (Follower) must be refused on PeerDevice and Mixer targets.
    assert!(
        apply(
            editor.project(),
            dev_a,
            Edit::Map(
                MappingOutput::main(follower_a),
                MappingTarget::PeerDevice(dev_b, GAIN),
                0.25,
            ),
        )
        .is_err()
    );
    assert!(
        apply(
            editor.project(),
            dev_a,
            Edit::Map(
                MappingOutput::main(follower_a),
                MappingTarget::Mixer(MixerModulationTarget::MainGain),
                0.25,
            ),
        )
        .is_err()
    );

    // Map dev_a LFO -> dev_b GAIN (cross-device PeerDevice).
    let peer_mapped = apply(
        editor.project(),
        dev_a,
        Edit::Map(
            MappingOutput::main(lfo_a),
            MappingTarget::PeerDevice(dev_b, GAIN),
            0.35,
        ),
    )
    .unwrap();
    assert!(peer_mapped.routes().last().unwrap().amount.is_gain_depth());
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: dev_a,
                modulation: peer_mapped,
            },
        ))
        .unwrap();
    assert!(peer_route_would_cycle(editor.project(), dev_b, dev_a));

    // Closing the cycle dev_b LFO -> dev_a GAIN must be refused.
    assert_eq!(
        apply(
            editor.project(),
            dev_b,
            Edit::Map(
                MappingOutput::main(lfo_b),
                MappingTarget::PeerDevice(dev_a, GAIN),
                0.25,
            ),
        ),
        Err(Invalid("cross-device modulation routes form a cycle")),
    );

    // Map all 6 MixerModulationTarget variants from dev_a LFO and verify Undo/Redo.
    let mixer_targets = [
        MixerModulationTarget::TrackGain(track_b),
        MixerModulationTarget::TrackPan(track_b),
        MixerModulationTarget::TrackSend {
            track: track_b,
            return_track: ret,
        },
        MixerModulationTarget::ReturnGain(ret),
        MixerModulationTarget::ReturnPan(ret),
        MixerModulationTarget::MainGain,
    ];
    for target in mixer_targets {
        let next_mod = apply(
            editor.project(),
            dev_a,
            Edit::Map(
                MappingOutput::main(lfo_a),
                MappingTarget::Mixer(target),
                0.2,
            ),
        )
        .unwrap();
        assert_eq!(
            next_mod.routes().last().unwrap().amount.is_gain_depth(),
            !matches!(
                target,
                MixerModulationTarget::TrackPan(_) | MixerModulationTarget::ReturnPan(_)
            )
        );
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device: dev_a,
                    modulation: next_mod,
                },
            ))
            .unwrap();
    }
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        7
    );

    assert!(editor.undo());
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        6
    );
    assert!(editor.redo());
    assert_eq!(
        editor
            .project()
            .device(dev_a)
            .unwrap()
            .modulation()
            .routes()
            .len(),
        7
    );
}

#[test]
fn curve_edit_keeps_gain_mapping_through_history_and_reopen() {
    let (mut editor, device) = utility_fixture();
    let replace = |editor: &mut Editor, edit| {
        let modulation = apply(editor.project(), device, edit).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    };
    replace(
        &mut editor,
        Edit::Add(SourceChoice::builtin(SourceKind::Curve)),
    );
    let bank = |editor: &Editor| {
        editor
            .project()
            .device(device)
            .unwrap()
            .modulation()
            .clone()
    };
    let source = bank(&editor).sources()[0].id;
    replace(
        &mut editor,
        Edit::Map(
            MappingOutput::main(source),
            MappingTarget::Mixer(MixerModulationTarget::MainGain),
            0.5,
        ),
    );
    let before = bank(&editor);
    let mut settings = curve::Settings {
        sixteenths: 8,
        ..Default::default()
    };
    settings.options.positive = true;
    settings.options.phase_tenths = 350;
    settings.points[21] = 97;
    let mut note = settings;
    note.options.trigger = curve::Trigger::Note;
    assert!(apply(editor.project(), device, Edit::Curve(source, note)).is_err());
    replace(&mut editor, Edit::Curve(source, settings));
    let after = bank(&editor);
    assert_eq!(after.routes(), before.routes());
    assert_eq!(
        curve::Settings::decode(&after.sources()[0].state).unwrap(),
        settings
    );
    assert!(editor.undo());
    assert_eq!(bank(&editor), before);
    assert!(editor.redo());
    let reopened = hex_storage::decode(&hex_storage::encode(editor.project()).unwrap()).unwrap();
    assert_eq!(reopened.device(device).unwrap().modulation(), &after);
}

#[test]
fn pulse_uses_the_requested_channel_and_source_scale_before_any_assignment() {
    let (mut editor, device) = utility_fixture();
    let modulation = apply(
        editor.project(),
        device,
        Edit::Add(SourceChoice::builtin(SourceKind::MacroFour)),
    )
    .unwrap();
    let source = modulation.sources()[0].id;
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();
    let bank = apply(editor.project(), device, Edit::Scale(source, 0.5)).unwrap();
    let position = |channel| {
        let output = ModulationOutputId::new(channel).unwrap();
        live::Signal::Source(MappingOutput { source, output })
            .position(&bank, None, None, Offset::default(), |id, out| {
                assert_eq!(id, source);
                Some([0., 0.25, 0.5, 1.][out.value() as usize - 1])
            })
            .unwrap()
    };
    assert_eq!(
        [position(1), position(2), position(3), position(4)],
        [0.5, 0.5625, 0.625, 0.75]
    );
}

#[test]
fn per_note_oscillator_routes_reject_incompatible_inputs_targets_and_stale_mode_changes() {
    use hex_devices::operator_state::{OPERATOR_METADATA, parameter};
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "voice".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: OPERATOR_METADATA.default_state().unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let set = |editor: &mut Editor, edit| {
        let modulation = apply(editor.project(), device, edit).unwrap();
        editor
            .execute(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation }.into(),
            )
            .unwrap();
    };
    for kind in [SourceKind::Lfo, SourceKind::Macro] {
        set(&mut editor, Edit::Add(SourceChoice::builtin(kind)));
    }
    let bank = editor.project().device(device).unwrap().modulation();
    let (lfo_id, other) = (bank.sources()[0].id, bank.sources()[1].id);
    let voice = || {
        Edit::LfoSettings(
            lfo_id,
            lfo::Settings {
                trigger: lfo::Trigger::Note,
                per_voice: true,
                ..Default::default()
            },
        )
    };
    let map = |id, target| Edit::Map(MappingOutput::main(id), target, DEFAULT_MAPPING_DEPTH);
    let pan = MappingTarget::Device(parameter::PAN);
    let level = MappingTarget::Device(parameter::oscillator_level(1));
    let rate = MappingTarget::LfoRate(lfo_id);
    let check = |editor: &Editor, edit| apply(editor.project(), device, edit);
    assert!(check(&editor, map(lfo_id, pan)).is_ok());
    assert!(check(&editor, map(other, rate)).is_ok());
    set(&mut editor, voice());
    assert!(check(&editor, map(lfo_id, pan)).is_err());
    assert!(check(&editor, map(other, rate)).is_err());
    assert!(check(&editor, map(lfo_id, MappingTarget::Macro(other))).is_err());
    set(&mut editor, map(lfo_id, level));
    let route = editor
        .project()
        .device(device)
        .unwrap()
        .modulation()
        .routes()[0]
        .id;
    assert!(check(&editor, Edit::Remap(route, pan)).is_err());
    set(
        &mut editor,
        Edit::LfoSettings(lfo_id, lfo::Settings::default()),
    );
    set(&mut editor, Edit::Remap(route, pan));
    assert!(check(&editor, voice()).is_err());
}
