//! Authored banks must not reach an engine that would silently omit them.
use super::*;
use hex_lattice_contract::{DeviceTypeId, NativeDeviceMetadata, NativeDeviceState};
use hex_project::{Command, Created, DeviceModulation, Editor, ModulationSourceId, Modulator};

#[test]
fn arrangement_and_session_refuse_unknown_modulator_without_committing() {
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Device(id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_devices::utility::UTILITY_DEFINITION
                    .default_state()
                    .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("device")
    };
    assert!(validate_project(editor.project()).is_ok());
    let before = editor.project().snapshot();
    let refused = editor.execute_prepared(
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device: id,
            modulation: DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    color: Default::default(),
                    id: ModulationSourceId::new(before.next_id).unwrap(),
                    enabled: true,
                    state: NativeDeviceState::new(
                        DeviceTypeId::from_static("test.modulator"),
                        1,
                        vec![1],
                    )
                    .unwrap(),
                }],
                vec![],
            )
            .unwrap(),
        }),
        |candidate| crate::compile::project(candidate, &Default::default()),
    );
    assert!(refused.is_err());
    assert_eq!(editor.project().snapshot(), before);
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device: id,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        color: Default::default(),
                        id: ModulationSourceId::new(editor.project().snapshot().next_id).unwrap(),
                        enabled: true,
                        state: NativeDeviceState::new(
                            DeviceTypeId::from_static("test.modulator"),
                            1,
                            vec![1],
                        )
                        .unwrap(),
                    }],
                    vec![],
                )
                .unwrap(),
            },
        ))
        .unwrap();
    let project = editor.project();
    assert_eq!(
        crate::compile::project(project, &Default::default())
            .err()
            .unwrap()
            .0,
        "modulator state or rate is unsupported"
    );
    assert_eq!(
        crate::PreparedSessionInventory::prepare(
            project,
            std::sync::Arc::new(hex_devices::SineTable::new()),
            None
        )
        .err()
        .unwrap()
        .0,
        "modulator state or rate is unsupported"
    );
}

#[test]
fn saved_lfos_modulate_automation_per_sample_in_arrangement_session_and_sealed_playback() {
    use crate::{
        Audio, LaunchQuantization, PlaybackAction, PlaybackCommand, PreparedRevision, Renderer,
        SessionPlaybackCommand,
    };
    use hex_devices::{
        modulation::lfo::{Rate, Settings},
        utility::{MAX_UTILITY_GAIN, UTILITY_DEFINITION, parameter},
    };
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, DeviceModulationRoute,
        ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId,
    };
    use std::{collections::BTreeMap, sync::Arc};

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    assert!(crate::project_device_modulation_target_supported(
        editor.project(),
        device,
        parameter::GAIN,
    ));
    assert!(!crate::project_device_modulation_target_supported(
        editor.project(),
        device,
        hex_lattice_contract::ParameterId::from_static(u32::MAX),
    ));
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomation {
                device,
                parameter: parameter::GAIN,
                points: vec![AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(2.0 / MAX_UTILITY_GAIN).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                }],
            },
        ))
        .unwrap();
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "modulation".into(),
        }))
        .unwrap()
    else {
        panic!("scene fixture");
    };
    let Created::SessionClip(clip) = editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "modulation".into(),
                asset,
                source_start: 0,
                source_end: 8,
            },
        ))
        .unwrap()
    else {
        panic!("session clip fixture");
    };
    let next = editor.project().snapshot().next_id;
    let source = |offset, rate, phase| Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: ModulationSourceId::new(next + offset).unwrap(),
        enabled: true,
        state: Settings {
            rate,
            phase,
            ..Settings::default()
        }
        .encode()
        .unwrap(),
    };
    let first = source(0, Rate::Hertz(12_000.0), 0.0);
    let second = source(1, Rate::Hertz(0.0), 0.25);
    let destination = ModulationDestination::Device {
        device_type: hex_devices::utility::UTILITY_TYPE_ID,
        target: hex_project::DeviceAutomationTarget::Parameter(parameter::GAIN),
        vst3_class: None,
    };
    let route = |offset, source, amount, range| DeviceModulationRoute {
        id: ModulationRouteId::new(next + offset).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(amount).unwrap(),
        range,
        enabled: true,
    };
    let routes = vec![
        route(
            2,
            first.id,
            1.0 / MAX_UTILITY_GAIN,
            ModulationRange::default(),
        ),
        route(
            3,
            second.id,
            -0.25 / MAX_UTILITY_GAIN,
            ModulationRange {
                start: ModulationAmount::new(0.0).unwrap(),
                end: ModulationAmount::new(1.0).unwrap(),
            },
        ),
    ];
    // Authored order is independent of the stable source IDs in the routes.
    let bank = DeviceModulation::new(vec![second, first], routes).unwrap();
    let audio = Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    editor
        .execute_prepared(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: bank,
            }),
            |project| crate::compile::project(project, &media),
        )
        .unwrap();
    let project = hex_project::Project::from_snapshot(editor.project().snapshot()).unwrap();
    let assert_pcm = |frames: [[f32; 2]; 8]| {
        for (index, frame) in frames.into_iter().enumerate() {
            let offset = [0.0, 1.0, 0.0, -1.0][index % 4] - 0.25;
            let gain =
                2.0 * crate::device_modulation::utility_gain_ratio(offset / MAX_UTILITY_GAIN);
            assert!(
                (frame[0] - 0.125 * gain).abs() < 1e-6,
                "left at {index}: {frame:?}"
            );
            assert!(
                (frame[1] + 0.25 * gain).abs() < 1e-6,
                "right at {index}: {frame:?}"
            );
        }
    };
    let graph = crate::compile::project(&project, &media).unwrap();
    let mut renderer = Renderer::new(&graph);
    renderer.play();
    let mut pcm = [[0.0; 2]; 8];
    renderer.render(&mut pcm).unwrap();
    assert_pcm(pcm);

    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let playing = |revision| {
        let mut playback =
            crate::playback::Playback::try_from_prepared_with_session(revision).unwrap();
        playback
            .try_apply_action(PlaybackAction::Session(
                SessionPlaybackCommand::LaunchClip {
                    clip,
                    quantization: LaunchQuantization::Immediate,
                },
            ))
            .unwrap();
        playback
            .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
        playback
    };
    let mut playback = playing(Arc::clone(&revision));
    playback.render(&mut pcm[..3]).unwrap();
    playback.render(&mut pcm[3..]).unwrap();
    assert_pcm(pcm);

    let mut prior = playing(Arc::clone(&revision));
    prior.render(&mut pcm[..3]).unwrap();
    let bank = project.device(device).unwrap().modulation();
    let mut routes = bank.routes().to_vec();
    routes[0].amount = ModulationAmount::new(0.5 / MAX_UTILITY_GAIN).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(bank.sources().to_vec(), routes).unwrap(),
            },
        ))
        .unwrap();
    let successor = PreparedRevision::prepare(
        editor.project(),
        &media,
        Arc::new(hex_devices::SineTable::new()),
        Some(revision.session()),
    )
    .unwrap();
    let mut next =
        crate::playback::Playback::try_from_prepared_with_session(Arc::new(successor)).unwrap();
    next.try_inherit_runtime_from(&mut prior).unwrap();
    let mut first = [[0.0; 2]];
    next.render(&mut first).unwrap();
    // At the inherited fourth sample the LFO is negative one. Its reduced
    // depth combines with the second route relative to the automated base.
    let gain = 2.0 * crate::device_modulation::utility_gain_ratio(-0.75 / MAX_UTILITY_GAIN);
    assert!((first[0][0] - 0.125 * gain).abs() < 1e-6, "{first:?}");
    assert!((first[0][1] + 0.25 * gain).abs() < 1e-6, "{first:?}");

    if !crate::audio_storage_constructor_layout_supported() {
        eprintln!("sealed modulation playback requires the supported constructor layout");
        return;
    }
    let registry = hex_devices::native_registry().unwrap();
    let effects = crate::AudioCandidateEffects::new(&registry);
    let quote = effects.quote(&project, 1).unwrap();
    let limits = quote.storage_reservation(64).unwrap();
    let mut cell = crate::AudioCandidatePreparation::try_new_on_control(1, limits).unwrap();
    cell.copy_resident_source_on_control(asset, &audio).unwrap();
    effects
        .prepare(
            &mut cell,
            &project,
            11,
            crate::AudioSourceContext {
                project_generation: 2,
                editor_revision: 8,
            },
            None,
        )
        .unwrap();
    let summary = cell
        .owner_on_control()
        .unwrap()
        .seal_constructor_on_control(crate::AudioStorageLedgerReservation {
            data_rows: quote.data_rows,
            handle_rows: quote.handle_rows,
            root_rows: 1,
            max_retained_bytes: limits.max_prepared_data_bytes,
            max_construction_peak_bytes: limits.max_construction_data_bytes,
        })
        .unwrap();
    assert_eq!(summary.data.unknown_storage, 0);
    let owner = cell.owner_on_control().unwrap();
    owner
        .test_apply_action(PlaybackAction::Session(
            SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            },
        ))
        .unwrap();
    owner
        .test_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    owner.test_render(&mut pcm[..5]).unwrap();
    owner.test_render(&mut pcm[5..]).unwrap();
    assert_pcm(pcm);
    cell.cleanup_on_control().unwrap();
}

#[test]
fn envelope_follower_samples_the_owning_effect_input_before_processing() {
    let state = hex_devices::modulation::envelope_follower::Settings {
        attack_seconds: 0.0,
        release_seconds: 0.0,
        ..Default::default()
    }
    .encode()
    .unwrap();
    assert_utility_input_modulation(state, [0.0, 0.25, 0.5, 0.2, 0.0, 0.8, 0.25, 0.125]);
}

#[test]
fn audio_rate_provider_preserves_bipolar_sample_depth_through_the_engine() {
    let state = hex_devices::modulation::audio_rate::default_state().unwrap();
    assert_utility_input_modulation(state, [0.0, -0.0625, -0.2, 0.1, 0.0, 0.55, -0.125, -0.0125]);
}

#[test]
fn shaped_audio_rate_filters_signed_samples_before_rectifying_the_modulation() {
    use hex_devices::modulation::audio_rate;
    let mut payload = 6000i32.to_le_bytes().to_vec();
    payload.extend_from_slice(&12_000u16.to_le_bytes());
    payload.extend_from_slice(&[1, 1]);
    let state =
        hex_lattice_contract::NativeDeviceState::new(audio_rate::TYPE_ID, 2, payload).unwrap();
    // At one fourth of the sample rate the one-pole half-power coefficient is sqrt(3)-1.
    let mut filtered = 0.0_f64;
    let levels = [0.0, -0.0625, -0.2, 0.1, 0.0, 0.55, -0.125, -0.0125].map(|input| {
        filtered += (3.0_f64.sqrt() - 1.) * (input * 10_f64.powf(0.3) - filtered);
        filtered.abs().min(1.0) as f32
    });
    assert_utility_input_modulation(state, levels);
}

#[test]
fn shaped_follower_scales_the_energy_of_both_channels_without_changing_dry_input() {
    use hex_devices::modulation::envelope_follower;
    let mut payload = vec![0; 16];
    payload.extend_from_slice(&(-6000i32).to_le_bytes());
    payload.push(2);
    let state =
        hex_lattice_contract::NativeDeviceState::new(envelope_follower::TYPE_ID, 2, payload)
            .unwrap();
    let powers = [0_f64, 0.078125, 0.26, 0.04, 0.0, 0.73, 0.0625, 0.025625];
    let levels = powers.map(|power| ((0.5 * power).sqrt() * 10_f64.powf(-0.3)) as f32);
    assert_utility_input_modulation(state, levels);
}

fn assert_utility_input_modulation(
    state: hex_lattice_contract::NativeDeviceState,
    levels: [f32; 8],
) {
    use hex_devices::utility::{MAX_UTILITY_GAIN, UTILITY_DEFINITION, UTILITY_TYPE_ID, parameter};
    use hex_project::{
        DeviceModulationRoute, ModulationAmount, ModulationDestination, ModulationOutputId,
        ModulationRange, ModulationRouteId,
    };
    use std::collections::BTreeMap;

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: UTILITY_DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            color: Default::default(),
            id: source,
            enabled: true,
            state,
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: UTILITY_TYPE_ID,
                target: hex_project::DeviceAutomationTarget::Parameter(parameter::GAIN),
                vst3_class: None,
            },
            amount: ModulationAmount::new(1.0 / MAX_UTILITY_GAIN).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    let inputs = [
        [0.0, 0.0],
        [0.125, -0.25],
        [-0.5, 0.1],
        [0.2, 0.0],
        [0.0, 0.0],
        [0.8, 0.3],
        [-0.25, 0.0],
        [0.1, -0.125],
    ];
    let media = BTreeMap::from([(asset, crate::Audio::new(48_000, inputs.to_vec()).unwrap())]);
    editor
        .execute_prepared(
            Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation,
            }),
            |project| crate::compile::project(project, &media),
        )
        .unwrap();
    let graph = crate::compile::project(editor.project(), &media).unwrap();
    let mut renderer = crate::Renderer::new(&graph);
    renderer.play();
    let mut output = [[0.0; 2]; 8];
    renderer.render(&mut output[..3]).unwrap();
    renderer.render(&mut output[3..]).unwrap();
    for ((actual, input), level) in output.into_iter().zip(inputs).zip(levels) {
        let gain = crate::device_modulation::utility_gain_ratio(level / MAX_UTILITY_GAIN);
        for (output, dry) in actual.into_iter().zip(input) {
            assert!((output - dry * gain).abs() < 1e-6, "{output}");
        }
    }
}

#[test]
fn saved_square_lfo_uses_its_shape_at_each_utility_sample() {
    use crate::{Audio, Renderer};
    use hex_devices::{
        modulation::lfo::{Rate, Settings, Waveform},
        utility::{MAX_UTILITY_GAIN, UTILITY_DEFINITION, UTILITY_TYPE_ID, parameter},
    };
    use hex_project::{
        DeviceAutomationTarget, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId,
    };
    use std::collections::BTreeMap;

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let state = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state.clone(),
        }))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let saved = Settings {
        waveform: Waveform::Square,
        rate: Rate::Hertz(12_000.0),
        phase: 0.0,
        ..Default::default()
    }
    .encode()
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(
                    vec![Modulator {
                        input_track: None,
                        scale: Default::default(),
                        id: source,
                        color: Default::default(),
                        enabled: true,
                        state: saved,
                    }],
                    vec![DeviceModulationRoute {
                        id: ModulationRouteId::new(next + 1).unwrap(),
                        source,
                        output: ModulationOutputId::MAIN,
                        destination: ModulationDestination::Device {
                            device_type: UTILITY_TYPE_ID,
                            target: DeviceAutomationTarget::Parameter(parameter::GAIN),
                            vst3_class: None,
                        },
                        amount: ModulationAmount::new(0.5 / MAX_UTILITY_GAIN).unwrap(),
                        range: ModulationRange::default(),
                        enabled: true,
                    }],
                )
                .unwrap(),
            },
        ))
        .unwrap();

    let project = editor.project();
    assert_eq!(project.device(device).unwrap().state(), &state);
    let dry = [0.125, -0.25];
    let media = BTreeMap::from([(asset, Audio::new(48_000, vec![dry; 8]).unwrap())]);
    let graph = crate::compile::project(project, &media).unwrap();
    let mut render = Renderer::new(&graph);
    render.play();
    let mut output = [[0.0; 2]; 8];
    for block in output.chunks_mut(3) {
        render.render(block).unwrap();
    }
    for (i, frame) in output.into_iter().enumerate() {
        let gain = crate::device_modulation::utility_gain_ratio(
            [0.5, 0.5, -0.5, -0.5][i % 4] / MAX_UTILITY_GAIN,
        );
        for (actual, input) in frame.into_iter().zip(dry) {
            assert!((actual - input * gain).abs() < 1e-6);
        }
    }
}

#[test]
fn source_utility_static_matrix_eligibility_tracks_owner_and_filters() {
    use hex_devices::utility::{UTILITY_DEFINITION, parameter};
    use hex_lattice_contract::ParameterValue;
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "receiver".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Device(local) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("local")
    };
    let Created::NativeSource(source) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "source".into(),
                devices: vec![
                    hex_project::test_instrument_state().unwrap(),
                    UTILITY_DEFINITION.default_state().unwrap(),
                ],
                instrument_index: 0,
            },
        ))
        .unwrap()
    else {
        panic!("source")
    };
    let device = editor
        .project()
        .native_source(source)
        .unwrap()
        .post_instrument_effects()[0]
        .id();
    let eligible = |editor: &Editor, id| {
        assert!(!crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            id,
            parameter::MUTE
        ));
        let gain = crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            id,
            parameter::GAIN,
        );
        let balance = crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            id,
            parameter::BALANCE,
        );
        let mono = crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            id,
            parameter::MONO,
        );
        assert_eq!(gain, balance);
        assert_eq!(gain, mono);
        for parameter in [
            parameter::INVERT_LEFT,
            parameter::INVERT_RIGHT,
            parameter::CHANNEL,
        ] {
            assert_eq!(
                gain,
                crate::project_source_utility_matrix_edit_supported(
                    editor.project(),
                    id,
                    parameter
                )
            );
        }
        gain
    };
    assert!(!eligible(&editor, local));
    assert!(!eligible(&editor, device));
    assert!(!crate::project_source_utility_mute_edit_supported(
        editor.project(),
        local
    ));
    assert!(!crate::project_source_utility_mute_edit_supported(
        editor.project(),
        device
    ));
    editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source),
            },
        ))
        .unwrap();
    assert!(eligible(&editor, device));
    assert!(crate::project_source_utility_mute_edit_supported(
        editor.project(),
        device
    ));
    let mode = |editor: &Editor| {
        crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            device,
            parameter::MID_SIDE_ENABLED,
        )
    };
    assert!(mode(&editor));
    let width = |editor: &Editor| {
        crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            device,
            parameter::WIDTH,
        )
    };
    let mid_side = |editor: &Editor| {
        crate::project_source_utility_matrix_edit_supported(
            editor.project(),
            device,
            parameter::MID_SIDE_BALANCE,
        )
    };
    assert!(width(&editor));
    assert!(!mid_side(&editor));
    for (id, value) in [
        (parameter::MID_SIDE_ENABLED, ParameterValue::Bool(true)),
        (parameter::CHANNEL, ParameterValue::Choice(1)),
    ] {
        let state = UTILITY_DEFINITION
            .patch_parameter(editor.project().device(device).unwrap().state(), id, value)
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        assert!(!width(&editor));
        assert_eq!(mid_side(&editor), id == parameter::MID_SIDE_ENABLED);
        assert_eq!(mode(&editor), id == parameter::MID_SIDE_ENABLED);
        assert!(eligible(&editor, device));
        assert!(editor.undo());
    }
    for filter in [parameter::DC_REMOVE, parameter::BASS_MONO] {
        let state = UTILITY_DEFINITION
            .patch_parameter(
                editor.project().device(device).unwrap().state(),
                filter,
                ParameterValue::Bool(true),
            )
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device, state },
            ))
            .unwrap();
        assert!(eligible(&editor, device));
        assert!(width(&editor));
        assert!(crate::project_source_utility_mute_edit_supported(
            editor.project(),
            device
        ));
        assert!(editor.undo());
    }
    editor
        .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
    assert!(!eligible(&editor, device));
    assert!(!crate::project_source_utility_mute_edit_supported(
        editor.project(),
        device
    ));
    assert!(!mid_side(&editor));
    assert!(!mode(&editor));
}
