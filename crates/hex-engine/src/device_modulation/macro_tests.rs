use super::utility_gain_ratio;
use crate::{
    Audio, AudioCandidateEffects, AudioCandidatePreparation, AudioSourceContext,
    AudioStorageLedgerReservation, PlaybackAction, PlaybackCommand, PreparedRevision,
    playback::Playback,
};
use hex_devices::{
    SineTable,
    modulation::macro_value::Settings,
    utility::{MAX_UTILITY_GAIN, UTILITY_DEFINITION, UTILITY_TYPE_ID, parameter},
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{
    Command, Created, DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, Editor,
    ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
    ModulationRouteId, ModulationSourceId, Modulator,
};
use std::{collections::BTreeMap, sync::Arc};

#[test]
fn vector_output_trim_refuses_legacy_and_input_routes() {
    use hex_devices::operator_state::{OPERATOR_METADATA, OPERATOR_TYPE_ID, parameter};
    use hex_lattice_contract::ParameterValue;
    use hex_project::{Project, TrackDeviceSlot};

    let current = OPERATOR_METADATA.default_state().unwrap();
    let legacy = OPERATOR_METADATA
        .patch_parameter(&current, parameter::GLOBAL_MODE, ParameterValue::Choice(0))
        .unwrap();
    for (state, target, output_available) in [
        (legacy, DeviceAutomationTarget::HostOutputGain, false),
        (current, DeviceAutomationTarget::HostInputGain, true),
    ] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "vector".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state,
                },
            ))
            .unwrap()
        else {
            panic!("vector track");
        };
        let device = editor
            .project()
            .track(track)
            .unwrap()
            .instrument()
            .unwrap()
            .id();
        assert_eq!(
            crate::project_device_instrument_output_modulation_supported(editor.project(), device),
            output_available,
        );
        let next = editor.project().next_identity();
        let source = ModulationSourceId::new(next).unwrap();
        let edit = Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    id: source,
                    color: Default::default(),
                    enabled: true,
                    state: Settings { value: 1.0 }.encode().unwrap(),
                }],
                vec![DeviceModulationRoute {
                    id: ModulationRouteId::new(next + 1).unwrap(),
                    source,
                    output: ModulationOutputId::MAIN,
                    destination: ModulationDestination::Device {
                        device_type: OPERATOR_TYPE_ID,
                        target,
                        vst3_class: None,
                    },
                    amount: ModulationAmount::new(0.25).unwrap(),
                    range: ModulationRange::default(),
                    enabled: true,
                }],
            )
            .unwrap(),
        });
        let stable = editor.project().clone();
        assert!(
            editor
                .execute_prepared(edit, |project| {
                    PreparedRevision::prepare(
                        project,
                        &BTreeMap::new(),
                        Arc::new(SineTable::new()),
                        None,
                    )
                })
                .is_err()
        );
        assert_eq!(*editor.project(), stable);
    }
}

#[test]
fn macro_value_updates_active_sample_frames_and_matches_the_sealed_graph() {
    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let base = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: base.clone(),
        }))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let routes: Vec<_> = [
        (parameter::GAIN, 1.0 / MAX_UTILITY_GAIN),
        (parameter::INVERT_LEFT, 1.0),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (parameter, amount))| DeviceModulationRoute {
        id: ModulationRouteId::new(next + index as u64 + 1).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination: ModulationDestination::Device {
            device_type: UTILITY_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(parameter),
            vst3_class: None,
        },
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    })
    .collect();
    let replace = |value| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    color: Default::default(),
                    id: source,
                    enabled: true,
                    state: Settings { value }.encode().unwrap(),
                }],
                routes.clone(),
            )
            .unwrap(),
        })
    };
    let audio = Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let compare = |samples: &[[f32; 2]], gain: f32, polarity: f32| {
        for frame in samples {
            assert!(
                (frame[0] - 0.125 * gain * polarity).abs() < 1e-6,
                "{frame:?}"
            );
            assert!((frame[1] + 0.25 * gain).abs() < 1e-6, "{frame:?}");
        }
    };
    let (_, initial) = editor.execute_prepared(replace(0.25), prepare).unwrap();
    let meter = initial
        .arrangement()
        .device_meter(device.value())
        .unwrap()
        .clone();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(initial)).unwrap();
    playback.set_device_metering(true);
    playback
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut output = [[0.0; 2]; 8];
    playback.render(&mut output[..3]).unwrap();
    compare(
        &output[..3],
        utility_gain_ratio(0.25 / MAX_UTILITY_GAIN),
        1.0,
    );
    assert_eq!(
        meter.modulation_sample(source, ModulationOutputId::MAIN),
        Some(0.25)
    );

    let (_, updated) = editor.execute_prepared(replace(1.0), prepare).unwrap();
    assert_eq!(editor.project().device(device).unwrap().state(), &base);
    let mut successor = Playback::try_from_prepared_with_session(Arc::new(updated)).unwrap();
    successor.try_inherit_runtime_from(&mut playback).unwrap();
    successor.render(&mut output[3..]).unwrap();
    compare(
        &output[3..],
        utility_gain_ratio(1.0 / MAX_UTILITY_GAIN),
        -1.0,
    );

    if render_sealed(editor.project(), asset, &audio, &mut output) {
        compare(&output, utility_gain_ratio(1.0 / MAX_UTILITY_GAIN), -1.0);
    }

    for depth in [0.25, 0., 1.] {
        let bank = editor.project().device(device).unwrap().modulation();
        let mut sources = bank.sources().to_vec();
        sources[0].scale = hex_project::ModulationScale::new(depth).unwrap();
        let (_, revision) = editor
            .execute_prepared(
                Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
                    device,
                    modulation: DeviceModulation::new(sources, routes.clone()).unwrap(),
                }),
                prepare,
            )
            .unwrap();
        let mut next = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
        next.try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
            .unwrap();
        next.render(&mut output).unwrap();
        let gain = utility_gain_ratio(depth / MAX_UTILITY_GAIN);
        let sign = if depth > 0.5 { -1. } else { 1. };
        compare(&output, gain, sign);
        if render_sealed(editor.project(), asset, &audio, &mut output) {
            compare(&output, gain, sign);
        }
        let current = editor.project().device(device).unwrap();
        assert_eq!(current.modulation().routes(), routes);
        assert_eq!(current.state(), &base);
    }
}

#[test]
fn saved_button_switches_signed_gain_after_live_handoff() {
    check_button_gain_handoff(false);
}

#[test]
fn smoothed_button_fades_live_but_a_fresh_render_starts_at_the_saved_value() {
    check_button_gain_handoff(true);
}

fn check_button_gain_handoff(smooth: bool) {
    use hex_devices::modulation::button;

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let base = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: base.clone(),
        }))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let route = DeviceModulationRoute {
        id: ModulationRouteId::new(next + 1).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination: ModulationDestination::Device {
            device_type: UTILITY_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(parameter::GAIN),
            vst3_class: None,
        },
        amount: ModulationAmount::new(-0.5 / MAX_UTILITY_GAIN).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let replace = |on, route| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    color: Default::default(),
                    id: source,
                    enabled: true,
                    state: if smooth {
                        let mut payload = vec![u8::from(on)];
                        payload.extend_from_slice(&125u32.to_le_bytes());
                        hex_lattice_contract::NativeDeviceState::new(button::TYPE_ID, 2, payload)
                            .unwrap()
                    } else {
                        button::encode(on).unwrap()
                    },
                }],
                vec![route],
            )
            .unwrap(),
        })
    };
    let dry = [0.125, -0.25];
    let audio = Audio::new(48_000, vec![dry; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let (_, initial) = editor
        .execute_prepared(replace(false, route), prepare)
        .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(initial)).unwrap();
    playback
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut output = [[0.0; 2]; 8];
    playback.render(&mut output[..3]).unwrap();
    assert_eq!(output[..3], [dry; 3]);

    let prior = editor.project().clone();
    let invalid = DeviceModulationRoute {
        range: ModulationRange {
            start: ModulationAmount::new(0.0).unwrap(),
            end: ModulationAmount::new(1.0).unwrap(),
        },
        ..route
    };
    assert!(
        editor
            .execute_prepared(replace(false, invalid), prepare)
            .is_err()
    );
    assert_eq!(*editor.project(), prior);

    let (_, updated) = editor
        .execute_prepared(replace(true, route), prepare)
        .unwrap();
    let current = editor.project().device(device).unwrap();
    assert_eq!(current.state(), &base);
    assert_eq!(current.modulation().routes(), [route]);
    let mut successor = Playback::try_from_prepared_with_session(Arc::new(updated)).unwrap();
    successor.try_inherit_runtime_from(&mut playback).unwrap();
    successor.render(&mut output[3..]).unwrap();
    if smooth {
        // 125 us at 48 kHz is a six-sample ramp.
        for (i, frame) in output[3..].iter().enumerate() {
            let level = (i + 1) as f32 / 6.;
            let expected =
                dry.map(|sample| sample * utility_gain_ratio(level * (-0.5 / MAX_UTILITY_GAIN)));
            for (&actual, value) in frame.iter().zip(expected) {
                assert!(
                    (actual - value).abs() < 1e-6,
                    "sample {i} was {actual} instead of {value}"
                );
            }
        }
    } else {
        assert_eq!(
            output[3..],
            [dry.map(|sample| sample * utility_gain_ratio(-0.5 / MAX_UTILITY_GAIN)); 5]
        );
    }
    if render_sealed(editor.project(), asset, &audio, &mut output) {
        assert_eq!(
            output,
            [dry.map(|sample| sample * utility_gain_ratio(-0.5 / MAX_UTILITY_GAIN)); 8]
        );
    }
}

fn render_sealed(
    project: &hex_project::Project,
    asset: hex_project::AssetId,
    audio: &Audio,
    output: &mut [[f32; 2]],
) -> bool {
    render_sealed_from(project, asset, audio, output, 0)
}

fn render_sealed_from(
    project: &hex_project::Project,
    asset: hex_project::AssetId,
    audio: &Audio,
    output: &mut [[f32; 2]],
    start: u64,
) -> bool {
    if !crate::audio_storage_constructor_layout_supported() {
        eprintln!("sealed modulation playback requires the supported constructor layout");
        return false;
    }
    let registry = hex_devices::native_registry().unwrap();
    let effects = AudioCandidateEffects::new(&registry);
    let quote = effects.quote(project, 1).unwrap();
    let limits = quote.storage_reservation(64).unwrap();
    let mut candidate = AudioCandidatePreparation::try_new_on_control(1, limits).unwrap();
    candidate
        .copy_resident_source_on_control(asset, audio)
        .unwrap();
    effects
        .prepare(
            &mut candidate,
            project,
            3,
            AudioSourceContext {
                project_generation: 2,
                editor_revision: 8,
            },
            None,
        )
        .unwrap();
    let owner = candidate.owner_on_control().unwrap();
    assert_eq!(
        owner
            .seal_constructor_on_control(AudioStorageLedgerReservation {
                data_rows: quote.data_rows,
                handle_rows: quote.handle_rows,
                root_rows: 1,
                max_retained_bytes: limits.max_prepared_data_bytes,
                max_construction_peak_bytes: limits.max_construction_data_bytes,
            })
            .unwrap()
            .data
            .unknown_storage,
        0,
    );
    owner
        .test_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(start)))
        .unwrap();
    owner.test_render(&mut output[..5]).unwrap();
    owner.test_render(&mut output[5..]).unwrap();
    candidate.cleanup_on_control().unwrap();
    true
}

#[test]
fn saved_source_routes_deliver_sample_rate_pcm_and_preserve_authored_macro_values() {
    use hex_devices::modulation::{lfo, macro_value};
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
    let source_id = |offset| ModulationSourceId::new(next + offset).unwrap();
    let macro_slot = |offset, value| Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: source_id(offset),
        enabled: true,
        state: Settings { value }.encode().unwrap(),
    };
    let sources = vec![
        macro_slot(0, 0.25),
        macro_slot(3, 0.5),
        macro_slot(1, 0.25),
        Modulator {
            input_track: None,
            scale: Default::default(),
            color: Default::default(),
            id: source_id(2),
            enabled: true,
            state: lfo::Settings {
                rate: lfo::Rate::Hertz(12_000.0),
                phase: 0.0,
                ..lfo::Settings::default()
            }
            .encode()
            .unwrap(),
        },
    ];
    let route = |offset, source, destination, amount| DeviceModulationRoute {
        id: ModulationRouteId::new(next + 4 + offset).unwrap(),
        source: source_id(source),
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let macro_target = |index, parameter| ModulationDestination::Modulator {
        source: source_id(index),
        module_type: macro_value::TYPE_ID,
        parameter,
    };
    let mut routes = vec![
        route(
            0,
            0,
            ModulationDestination::Device {
                device_type: UTILITY_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(parameter::GAIN),
                vst3_class: None,
            },
            1.0 / MAX_UTILITY_GAIN,
        ),
        route(1, 1, macro_target(0, macro_value::VALUE_PARAMETER), 1.0),
        route(2, 2, macro_target(1, macro_value::VALUE_PARAMETER), 0.25),
        route(3, 3, macro_target(1, macro_value::VALUE_PARAMETER), 0.25),
    ];
    let replacement = |routes| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(sources.clone(), routes).unwrap(),
        })
    };
    let audio = Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let (_, revision) = editor
        .execute_prepared(replacement(routes.clone()), prepare)
        .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    playback.apply(PlaybackCommand::Play);
    let mut pcm = [[0.0; 2]; 8];
    let compare = |output: &[[f32; 2]], modulation: &[f32]| {
        for (index, frame) in output.iter().enumerate() {
            let gain = utility_gain_ratio(modulation[index % modulation.len()] / MAX_UTILITY_GAIN);
            assert!((frame[0] - 0.125 * gain).abs() < 1e-6, "{frame:?}");
            assert!((frame[1] + 0.25 * gain).abs() < 1e-6, "{frame:?}");
        }
    };
    let expected = [0.625, 0.875, 0.625, 0.375];
    for block in pcm.chunks_mut(3) {
        playback.render(block).unwrap();
    }
    compare(&pcm, &expected);
    if render_sealed(editor.project(), asset, &audio, &mut pcm) {
        compare(&pcm, &expected);
    }

    let original = editor.project().snapshot();
    let mut invalid = routes.clone();
    invalid[2].destination = macro_target(1, hex_lattice_contract::ParameterId::from_static(2));
    assert!(
        editor
            .execute_prepared(replacement(invalid), prepare)
            .is_err()
    );
    assert_eq!(editor.project().snapshot(), original);

    routes[2].enabled = false;
    let (_, revision) = editor
        .execute_prepared(replacement(routes), prepare)
        .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    playback.apply(PlaybackCommand::Play);
    playback.render(&mut pcm).unwrap();
    compare(&pcm, &[0.625]);
    assert_eq!(
        editor
            .project()
            .device(device)
            .unwrap()
            .modulation()
            .sources(),
        &sources
    );
}

#[test]
fn saved_lfo_rate_route_doubles_the_free_and_synced_phase_steps_in_both_graphs() {
    use hex_devices::modulation::{lfo, macro_value};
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
    let manual_id = ModulationSourceId::new(next).unwrap();
    let lfo_id = ModulationSourceId::new(next + 1).unwrap();
    let manual = Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: manual_id,
        enabled: true,
        state: macro_value::Settings { value: 0.25 }.encode().unwrap(),
    };
    let oscillator = |rate, shaped: bool| Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: lfo_id,
        enabled: true,
        state: lfo::Settings {
            rate,
            phase: 0.0,
            waveform: if shaped {
                lfo::Waveform::Square
            } else {
                lfo::Waveform::RisingRamp
            },
            skew: if shaped { 0.5 } else { 0. },
            bipolar: !shaped,
            fade_micros: if shaped { 83 } else { 0 },
            ..Default::default()
        }
        .encode()
        .unwrap(),
    };
    let route = |offset, source, destination, amount| DeviceModulationRoute {
        id: ModulationRouteId::new(next + offset).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let routes = vec![
        route(
            2,
            manual_id,
            ModulationDestination::Modulator {
                source: lfo_id,
                module_type: lfo::TYPE_ID,
                parameter: lfo::RATE_PARAMETER,
            },
            1.0,
        ),
        route(
            3,
            lfo_id,
            ModulationDestination::Device {
                device_type: UTILITY_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(parameter::GAIN),
                vst3_class: None,
            },
            0.5 / MAX_UTILITY_GAIN,
        ),
    ];
    let command = |rate, shaped| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![manual.clone(), oscillator(rate, shaped)],
                routes.clone(),
            )
            .unwrap(),
        })
    };
    let audio = Audio::new(48_000, vec![[0.125, -0.25]; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let beat = hex_project::BeatTime::from_ratio(1, 6_000).unwrap();
    assert_eq!(editor.project().tempo_map().beat_to_frame(beat).unwrap(), 4);
    editor
        .execute(Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat,
            tempo: hex_project::Tempo::new(60_000_000).unwrap(),
        }))
        .unwrap();

    // At +1 octave, the free 6 kHz oscillator advances a quarter
    // cycle per sample. The synced oscillator also advances a quarter
    // cycle until the tempo halves at frame four, then an eighth.
    for (rate, shaped, offsets) in [
        (
            lfo::Rate::Hertz(6_000.0),
            false,
            [-0.5, -0.25, 0.0, 0.25, -0.5, -0.25, 0.0, 0.25],
        ),
        (
            lfo::Rate::BeatsPerCycle(1.0 / 3000.0),
            false,
            [-0.5, -0.25, 0.0, 0.25, -0.5, -0.375, -0.25, -0.125],
        ),
        // At double speed the square edge is at .745, so phase .5 is still high.
        // The first four samples fade in, including across the split render.
        (
            lfo::Rate::Hertz(6_000.),
            true,
            [0., 0.125, 0.25, 0., 0.5, 0.5, 0.5, 0.],
        ),
    ] {
        let (_, revision) = editor
            .execute_prepared(command(rate, shaped), prepare)
            .unwrap();
        let mut playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
        playback.apply(PlaybackCommand::Play);
        let mut pcm = [[0.0; 2]; 8];
        playback.render(&mut pcm[..3]).unwrap();
        playback.render(&mut pcm[3..]).unwrap();
        let compare = |pcm: &[[f32; 2]; 8]| {
            for (index, (frame, offset)) in pcm.iter().zip(offsets).enumerate() {
                let gain = utility_gain_ratio(offset / MAX_UTILITY_GAIN);
                assert!(
                    (frame[0] - 0.125 * gain).abs() < 1e-6,
                    "{rate:?} frame {index}: {frame:?}"
                );
                assert!(
                    (frame[1] + 0.25 * gain).abs() < 1e-6,
                    "{rate:?} frame {index}: {frame:?}"
                );
            }
        };
        compare(&pcm);
        if render_sealed(editor.project(), asset, &audio, &mut pcm) {
            compare(&pcm);
        }
        let authored = editor.project().device(device).unwrap();
        assert_eq!(authored.state(), &state);
        assert_eq!(authored.modulation().routes(), routes);
        assert_eq!(authored.modulation().sources()[1], oscillator(rate, shaped));
    }
}

#[test]
fn macro_four_routes_each_output_and_applies_an_incoming_signal_per_sample() {
    use hex_devices::modulation::{lfo, macro_four};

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
    let upstream = ModulationSourceId::new(next + 1).unwrap();
    let mut routes: Vec<_> = [
        (parameter::GAIN, 1.0 / MAX_UTILITY_GAIN),
        (parameter::INVERT_LEFT, 1.0),
        (parameter::INVERT_RIGHT, 1.0),
        (parameter::GAIN, 0.5 / MAX_UTILITY_GAIN),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (target, amount))| DeviceModulationRoute {
        id: ModulationRouteId::new(next + index as u64 + 2).unwrap(),
        source,
        output: ModulationOutputId::new(index as u32 + 1).unwrap(),
        destination: ModulationDestination::Device {
            device_type: UTILITY_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(target),
            vst3_class: None,
        },
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    })
    .collect();
    routes.push(DeviceModulationRoute {
        id: ModulationRouteId::new(next + 6).unwrap(),
        source: upstream,
        output: ModulationOutputId::MAIN,
        destination: ModulationDestination::Modulator {
            source,
            module_type: macro_four::TYPE_ID,
            parameter: macro_four::VALUE_PARAMETERS[3],
        },
        amount: ModulationAmount::new(0.25).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    });
    let macro_slot = |id, values| Modulator {
        input_track: None,
        scale: Default::default(),
        color: Default::default(),
        id: ModulationSourceId::new(id).unwrap(),
        enabled: true,
        state: macro_four::Settings { values }.encode().unwrap(),
    };
    let replace = |values, routes| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![
                    macro_slot(next, values),
                    Modulator {
                        input_track: None,
                        scale: Default::default(),
                        color: Default::default(),
                        id: upstream,
                        enabled: true,
                        state: lfo::Settings {
                            rate: lfo::Rate::Hertz(12_000.0),
                            phase: 0.0,
                            waveform: lfo::Waveform::Square,
                            ..Default::default()
                        }
                        .encode()
                        .unwrap(),
                    },
                ],
                routes,
            )
            .unwrap(),
        })
    };
    let dry = [0.125, -0.25];
    let audio = Audio::new(48_000, vec![dry; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let initial_values = [0.25, 1.0, 0.0, 0.5];
    let (_, initial) = editor
        .execute_prepared(replace(initial_values, routes.clone()), prepare)
        .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(initial)).unwrap();
    playback
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let compare = |frames: &[[f32; 2]], offsets: &[f32], polarity: [f32; 2]| {
        assert_eq!(frames.len(), offsets.len());
        for (&frame, &offset) in frames.iter().zip(offsets) {
            let gain = utility_gain_ratio(offset / MAX_UTILITY_GAIN);
            assert!(
                (frame[0] - dry[0] * gain * polarity[0]).abs() < 1e-6,
                "{frame:?}"
            );
            assert!(
                (frame[1] - dry[1] * gain * polarity[1]).abs() < 1e-6,
                "{frame:?}"
            );
        }
    };
    let mut output = [[0.0; 2]; 8];
    playback.render(&mut output[..3]).unwrap();
    compare(&output[..3], &[0.625, 0.625, 0.375], [-1.0, 1.0]);

    let prior = editor.project().clone();
    let mut invalid = routes.clone();
    invalid[0].output = ModulationOutputId::new(5).unwrap();
    assert!(
        editor
            .execute_prepared(replace(initial_values, invalid), prepare)
            .is_err()
    );
    let over_budget = Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
        device,
        modulation: DeviceModulation::new(
            (prior.next_identity()..prior.next_identity() + 9)
                .map(|id| macro_slot(id, initial_values))
                .collect(),
            Vec::new(),
        )
        .unwrap(),
    });
    assert!(editor.execute_prepared(over_budget, prepare).is_err());
    assert_eq!(*editor.project(), prior);

    let updated_values = [0.125, 0.0, 1.0, 0.5];
    let (_, updated) = editor
        .execute_prepared(replace(updated_values, routes), prepare)
        .unwrap();
    let mut successor = Playback::try_from_prepared_with_session(Arc::new(updated)).unwrap();
    successor.try_inherit_runtime_from(&mut playback).unwrap();
    successor.render(&mut output[3..]).unwrap();
    compare(&output[3..], &[0.25, 0.5, 0.5, 0.25, 0.25], [1.0, -1.0]);
    if render_sealed(editor.project(), asset, &audio, &mut output) {
        compare(
            &output,
            &[0.5, 0.5, 0.25, 0.25, 0.5, 0.5, 0.25, 0.25],
            [1.0, -1.0],
        );
    }
}

#[test]
fn saved_math_inputs_drive_native_gain_in_ordinary_and_closed_graphs() {
    use hex_devices::modulation::math;
    check_saved_routed_source(
        math::Settings {
            operation: math::Operation::Subtract,
            inputs: [0.0, 0.25],
        }
        .encode()
        .unwrap(),
        &[(0.0, math::INPUT_A, 0.25), (0.25, math::INPUT_B, 0.125)],
        &[0.0, 0.125, -0.125, -0.25],
    );
}

#[test]
fn saved_mix_blends_three_independent_signals_in_ordinary_and_closed_graphs() {
    use hex_devices::modulation::mix;
    check_saved_routed_source(
        mix::Settings {
            inputs: [-0.25, 0.5],
            blend: 0.5,
        }
        .encode()
        .unwrap(),
        &[
            (0.0, mix::INPUT_A, 0.5),
            (0.25, mix::INPUT_B, 0.25),
            (0.5, mix::BLEND, 0.25),
        ],
        &[0.203125, 0.140625, -0.0625, 0.125],
    );
}

#[test]
fn saved_steps_reaches_utility_gain_at_the_same_sample_in_ordinary_and_closed_graphs() {
    use hex_devices::modulation::steps;

    check_saved_routed_source(
        steps::Settings {
            options: Default::default(),
            timing: steps::Timing::FreeMicros(125),
            direction: steps::Direction::Forward,
            pattern: vec![-32767, 32767],
        }
        .encode()
        .unwrap(),
        &[],
        &[-0.25, -0.25, -0.25, -0.25, -0.25, -0.25, 0.25, 0.25],
    );
}

#[test]
fn saved_arrangement_steps_crosses_the_utility_boundary_after_seek() {
    use hex_devices::modulation::steps;

    check_saved_routed_source_from(
        steps::Settings {
            options: Default::default(),
            timing: steps::Timing::Arrangement { steps_per_beat: 16 },
            direction: steps::Direction::Forward,
            pattern: vec![-32767, 32767],
        }
        .encode()
        .unwrap(),
        &[],
        &[-0.25, -0.25, 0.25, 0.25, 0.25, 0.25, 0.25, 0.25],
        1498,
    );
}

fn check_saved_routed_source(
    settings: hex_lattice_contract::NativeDeviceState,
    inputs: &[(f64, hex_lattice_contract::ParameterId, f32)],
    offsets: &[f32],
) {
    check_saved_routed_source_from(settings, inputs, offsets, 0);
}

fn check_saved_routed_source_from(
    settings: hex_lattice_contract::NativeDeviceState,
    inputs: &[(f64, hex_lattice_contract::ParameterId, f32)],
    offsets: &[f32],
    start: u64,
) {
    use hex_devices::modulation::lfo;

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    if start != 0 {
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            }))
            .unwrap();
    }
    let base = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: base.clone(),
        }))
        .unwrap()
    else {
        panic!("utility");
    };
    let next = editor.project().next_identity();
    let identity = |offset| ModulationSourceId::new(next + offset).unwrap();
    let source = identity(0);
    let module_type = settings.type_id();
    let square = |offset, phase| Modulator {
        input_track: None,
        scale: Default::default(),
        id: identity(offset),
        color: Default::default(),
        enabled: true,
        state: lfo::Settings {
            rate: lfo::Rate::Hertz(12_000.0),
            phase,
            waveform: lfo::Waveform::Square,
            ..Default::default()
        }
        .encode()
        .unwrap(),
    };
    let mut slots = vec![Modulator {
        input_track: None,
        scale: Default::default(),
        id: source,
        color: Default::default(),
        enabled: true,
        state: settings,
    }];
    slots.extend(
        inputs
            .iter()
            .enumerate()
            .map(|(index, &(phase, _, _))| square(index as u64 + 1, phase)),
    );
    let route = |id, source, destination, amount| DeviceModulationRoute {
        id: ModulationRouteId::new(next + id).unwrap(),
        source,
        output: ModulationOutputId::MAIN,
        destination,
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    };
    let input = |parameter| ModulationDestination::Modulator {
        source,
        module_type,
        parameter,
    };
    let next_route = inputs.len() as u64 + 1;
    let mut routes: Vec<_> = inputs
        .iter()
        .enumerate()
        .map(|(index, &(_, parameter, amount))| {
            let index = index as u64;
            route(
                next_route + index,
                identity(index + 1),
                input(parameter),
                amount,
            )
        })
        .collect();
    routes.push(route(
        next_route + inputs.len() as u64,
        source,
        ModulationDestination::Device {
            device_type: UTILITY_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(parameter::GAIN),
            vst3_class: None,
        },
        0.25 / MAX_UTILITY_GAIN,
    ));
    let edit = |routes| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(slots.clone(), routes).unwrap(),
        })
    };
    let dry = [0.125, -0.25];
    let audio = Audio::new(48_000, vec![dry; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let (_, revision) = editor
        .execute_prepared(edit(routes.clone()), prepare)
        .unwrap();
    if !inputs.is_empty() {
        let stable = editor.project().clone();
        let mut invalid = routes;
        invalid[0].destination = input(hex_lattice_contract::ParameterId::from_static(100));
        assert!(editor.execute_prepared(edit(invalid), prepare).is_err());
        assert_eq!(*editor.project(), stable);
    }
    assert_eq!(editor.project().device(device).unwrap().state(), &base);
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    playback
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::PlayFrom(start)))
        .unwrap();
    let mut output = [[0.0; 2]; 8];
    playback.render(&mut output[..3]).unwrap();
    playback.render(&mut output[3..]).unwrap();
    let check = |output: &[[f32; 2]]| {
        for (&frame, &offset) in output.iter().zip(offsets.iter().cycle()) {
            let gain = utility_gain_ratio(offset / MAX_UTILITY_GAIN);
            for (&actual, expected) in frame.iter().zip(dry.map(|sample| sample * gain)) {
                assert!((actual - expected).abs() < 1e-6, "{frame:?}");
            }
        }
    };
    check(&output);
    if start != 0 {
        playback
            .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Seek(start)))
            .unwrap();
        playback.render(&mut output).unwrap();
        check(&output);
    }
    if render_sealed_from(editor.project(), asset, &audio, &mut output, start) {
        check(&output);
    }
}

#[test]
fn saved_buttons_route_two_latches_independently_after_live_handoff() {
    use hex_devices::modulation::buttons;

    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let base = UTILITY_DEFINITION.default_state().unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: base.clone(),
        }))
        .unwrap()
    else {
        panic!("utility");
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let routes = [
        (parameter::GAIN, 0.5 / MAX_UTILITY_GAIN),
        (parameter::INVERT_RIGHT, 1.0),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (parameter, amount))| DeviceModulationRoute {
        id: ModulationRouteId::new(next + index as u64 + 1).unwrap(),
        source,
        output: ModulationOutputId::new(index as u32 + 1).unwrap(),
        destination: ModulationDestination::Device {
            device_type: UTILITY_TYPE_ID,
            target: DeviceAutomationTarget::Parameter(parameter),
            vst3_class: None,
        },
        amount: ModulationAmount::new(amount).unwrap(),
        range: ModulationRange::default(),
        enabled: true,
    })
    .collect::<Vec<_>>();
    let edit = |on, routes| {
        Command::from(hex_project::DeviceCommand::ReplaceDeviceModulation {
            device,
            modulation: DeviceModulation::new(
                vec![Modulator {
                    input_track: None,
                    scale: Default::default(),
                    id: source,
                    color: Default::default(),
                    enabled: true,
                    state: buttons::Settings {
                        on,
                        ..Default::default()
                    }
                    .encode()
                    .unwrap(),
                }],
                routes,
            )
            .unwrap(),
        })
    };
    let dry = [0.125, -0.25];
    let audio = Audio::new(48_000, vec![dry; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let prepare = |project: &hex_project::Project| {
        PreparedRevision::prepare(project, &media, Arc::new(SineTable::new()), None)
    };
    let (_, initial) = editor
        .execute_prepared(edit([false; 2], routes.clone()), prepare)
        .unwrap();
    let mut playback = Playback::try_from_prepared_with_session(Arc::new(initial)).unwrap();
    playback
        .try_apply_action(PlaybackAction::Transport(PlaybackCommand::Play))
        .unwrap();
    let mut output = [[0.0; 2]; 8];
    playback.render(&mut output[..2]).unwrap();
    assert_eq!(output[..2], [dry; 2]);

    let stable = editor.project().clone();
    let mut invalid = routes.clone();
    invalid[1].output = ModulationOutputId::new(3).unwrap();
    assert!(
        editor
            .execute_prepared(edit([true, false], invalid), prepare)
            .is_err()
    );
    let mut invalid = routes.clone();
    invalid[0].range.start = ModulationAmount::new(0.0).unwrap();
    assert!(
        editor
            .execute_prepared(edit([true, false], invalid), prepare)
            .is_err()
    );
    assert_eq!(*editor.project(), stable);

    for (window, on, frame) in [
        (
            2..5,
            [true, false],
            dry.map(|sample| sample * utility_gain_ratio(0.5 / MAX_UTILITY_GAIN)),
        ),
        (5..8, [false, true], [0.125, 0.25]),
    ] {
        let (_, next) = editor
            .execute_prepared(edit(on, routes.clone()), prepare)
            .unwrap();
        let mut successor = Playback::try_from_prepared_with_session(Arc::new(next)).unwrap();
        successor.try_inherit_runtime_from(&mut playback).unwrap();
        successor.render(&mut output[window.clone()]).unwrap();
        assert!(output[window].iter().all(|&actual| actual == frame));
        playback = successor;
    }
    let device = editor.project().device(device).unwrap();
    assert_eq!(device.state(), &base);
    assert_eq!(device.modulation().routes(), routes);
    if render_sealed(editor.project(), asset, &audio, &mut output) {
        assert_eq!(output, [[0.125, 0.25]; 8]);
    }
}

#[test]
fn note_snapshots_recall_relative_offsets_latch_and_glide_without_altering_base() {
    use hex_devices::modulation::note_snapshots;
    let mut settings = note_snapshots::Settings {
        glide_micros: 0,
        snapshots: Vec::new(),
    };
    // Offsets in normalized units, relative to the base.
    settings.set_offset(60, 0, 0.25).unwrap();
    settings.set_offset(64, 0, -0.25).unwrap();

    // Oscillator level spans 0.0..=8.0, so base 2.0 is normalized 0.25:
    // C3 (+0.25 -> normalized 0.50 -> 4.0), E3 (-0.25 -> normalized 0.00 -> 0.0).
    let expected = [2.0, 4.0, 4.0, 4.0, 0.0, 0.0];

    assert_vector_note_modulation(settings.encode().unwrap(), expected);
}

#[test]
fn instrument_lfo_restarts_on_overlapping_notes_and_ignores_release() {
    use hex_devices::modulation::lfo;
    let settings = lfo::Settings {
        rate: lfo::Rate::Hertz(6_000.),
        waveform: lfo::Waveform::RisingRamp,
        phase: 0.5,
        trigger: lfo::Trigger::Note,
        ..Default::default()
    };
    // Note onsets at 1, 3 and 4 restart at zero. The first step adds 25% of 8.
    assert_vector_note_modulation(settings.encode().unwrap(), [2., 2., 4., 2., 2., 4.]);
}

#[test]
fn random_note_creates_a_fresh_instrument_level_even_at_zero_rate() {
    use hex_devices::modulation::random_hold as random;
    let settings = random::Settings {
        seed: 0,
        rate: random::Rate::Hertz(0.),
        trigger: random::Trigger::Note,
        ..Default::default()
    };
    // First independent draws for seeds 0 through 3, applied over the
    // normalized 0..8 domain from a base of 2. Releases retain the value.
    assert_vector_note_modulation(
        settings.encode().unwrap(),
        [8., 3.0649843, 3.0649843, 3.459035, 0., 0.],
    );
}

#[test]
fn instrument_steps_advance_on_each_note_but_hold_on_release() {
    use hex_devices::modulation::steps;
    let settings = steps::Settings {
        pattern: vec![-32767, 0, 32767],
        options: steps::Options {
            trigger: steps::Trigger::Advance,
            positive: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_vector_note_modulation(settings.encode().unwrap(), [2., 6., 6., 8., 2., 2.]);
}

#[test]
fn instrument_curve_tracks_pitch_and_resets_to_phase_on_the_onset() {
    use hex_devices::modulation::curve;
    let mut points = [0; curve::CURVE_POINTS];
    // At 20x and 48 kHz, the first sample after C4 lies between points
    // 6 and 7. After E4 it lies between 8 and 9.
    points[6..=7].fill(32);
    points[8..=9].fill(64);
    let curve = curve::Settings {
        points,
        options: curve::Options {
            unit: curve::Unit::Pitch,
            trigger: curve::Trigger::Note,
            rate_milli: 20_000,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_vector_note_modulation(
        curve.encode().unwrap(),
        [2., 2., 2. + 8. * 32. / 127., 2., 2., 2. + 8. * 64. / 127.],
    );
}

fn assert_vector_note_modulation(
    state: hex_lattice_contract::NativeDeviceState,
    expected: [f32; 6],
) {
    use hex_devices::operator_state::{OPERATOR_METADATA, OPERATOR_TYPE_ID, parameter};
    use hex_lattice::{NativeInstrumentEvent, NativeParameterAutomation};
    use hex_lattice_contract::ParameterValue;
    use hex_project::{Project, TrackDeviceSlot};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let base = OPERATOR_METADATA
        .patch_parameter(
            &OPERATOR_METADATA.default_state().unwrap(),
            parameter::oscillator_level(1),
            ParameterValue::Float(2.0),
        )
        .unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "vector".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: base.clone(),
            },
        ))
        .unwrap()
    else {
        panic!("vector track");
    };
    let device = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: Default::default(),
            enabled: true,
            state,
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: OPERATOR_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(parameter::oscillator_level(1)),
                vst3_class: None,
            },
            amount: ModulationAmount::new(1.0).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();
    let project = editor.project();
    let instrument = project.device(device).unwrap();
    assert_eq!(instrument.state(), &base);

    let plan = super::EffectModulation::plan_instrument(instrument, project, &[])
        .unwrap()
        .expect("note snapshots plan");
    let registry = hex_devices::native_instrument_registry().unwrap();
    let context = hex_lattice::DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &hex_lattice::TuningTable::default(),
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    let prepared_factory = registry
        .prepare_instrument(instrument.state(), &context)
        .unwrap();
    let factory = prepared_factory
        .prepare_mutable_runtime()
        .unwrap()
        .expect("vector mutable runtime");
    let prepared = plan
        .prepare_instrument(instrument.state(), &OPERATOR_METADATA, factory.as_ref())
        .unwrap();
    let mut runtime = prepared.prepare().unwrap();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 1,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 2,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 3,
            occurrence_id: 2,
            pitch: 62, // Unmapped in the snapshot fixture.
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 4,
            occurrence_id: 3,
            pitch: 64,
            velocity: 100,
        },
    ];
    let mut observed = [0.0f32; 6];
    runtime.begin();
    runtime
        .render_instrument_chunk(6, None, None, &events, |block| {
            for (offset, slot) in observed.iter_mut().enumerate() {
                let Some(ParameterValue::Float(value)) =
                    block.value_at(parameter::oscillator_level(1), offset)
                else {
                    panic!("expected float parameter value");
                };
                *slot = value;
            }
            Ok(())
        })
        .unwrap();
    runtime.commit().unwrap();
    for (actual, expect) in observed.iter().zip(expected) {
        assert!(
            (actual - expect).abs() < 1e-3,
            "actual={actual} expected={expect}"
        );
    }
}

#[test]
fn extended_instruments_and_midi_processors_prepare_and_modulate_runtime() {
    use hex_devices::midi_pitch::{PITCH_DEFINITION, PITCH_TYPE_ID, parameter as pitch_param};
    use hex_devices::wavetable::{self, WAVETABLE_DEFINITION, WAVETABLE_TYPE_ID};
    use hex_lattice::{
        NativeInstrumentEvent, NativeParameterAutomation,
        midi_processor::NativeMidiProcessorDefinition,
    };
    use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata, ParameterValue};
    use hex_project::{
        Command, Created, DeviceCommand, DeviceModulation, DeviceModulationRoute, Editor,
        ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
        ModulationRouteId, ModulationSourceId, Modulator, Project,
    };

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    // Leave room above the base value for the Macro to raise it.
    let sub_state = WAVETABLE_DEFINITION
        .patch_parameter(
            &WAVETABLE_DEFINITION.default_state().unwrap(),
            wavetable::F1_CUTOFF,
            ParameterValue::Float(1_000.0),
        )
        .unwrap();
    let Created::Device(sub_id) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track,
            state: sub_state.clone(),
        }))
        .unwrap()
    else {
        panic!("expected wavetable");
    };
    let pitch_state = PITCH_DEFINITION.default_state().unwrap();
    let Created::Device(midi_id) = editor
        .execute(Command::from(DeviceCommand::InsertMidiProcessor {
            track,
            state: pitch_state.clone(),
        }))
        .unwrap()
    else {
        panic!("expected midi pitch");
    };

    // Instrument & MIDI processor modulation eligibility checks.
    assert!(super::instrument_modulation_supported(&sub_state));
    assert!(super::instrument_modulation_supported(
        &hex_devices::wavetable::WAVETABLE_DEFINITION
            .default_state()
            .unwrap()
    ));
    let drum_state = hex_devices::native_instrument_registry()
        .unwrap()
        .default_state(hex_lattice::drum_rack::DRUM_RACK_TYPE_ID)
        .unwrap();
    assert!(super::instrument_modulation_supported(&drum_state));
    assert!(super::project_device_modulation_target_supported(
        editor.project(),
        sub_id,
        wavetable::F1_CUTOFF
    ));
    assert!(super::project_device_modulation_target_supported(
        editor.project(),
        midi_id,
        pitch_param::PITCH
    ));
    assert!(super::project_device_has_modulation_note_events(
        editor.project(),
        sub_id
    ));
    assert!(super::project_device_has_modulation_note_events(
        editor.project(),
        midi_id
    ));

    // Add a Macro modulator set to 1.0 driving Pitch semitones and Wavetable filter cutoff.
    let macro_state = Settings { value: 1.0 }.encode().unwrap();
    let next = editor.project().next_identity();
    let mod_id = ModulationSourceId::new(next).unwrap();
    let sub_mod = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: mod_id,
            color: hex_project::ElementColor::default(),
            enabled: true,
            state: macro_state.clone(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: mod_id,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: WAVETABLE_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(wavetable::F1_CUTOFF),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: sub_id,
            modulation: sub_mod,
        }))
        .unwrap();

    let next = editor.project().next_identity();
    let midi_mod_id = ModulationSourceId::new(next).unwrap();
    let midi_mod = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: midi_mod_id,
            color: hex_project::ElementColor::default(),
            enabled: true,
            state: macro_state,
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source: midi_mod_id,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: PITCH_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(pitch_param::PITCH),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.25).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(DeviceCommand::ReplaceDeviceModulation {
            device: midi_id,
            modulation: midi_mod,
        }))
        .unwrap();

    // Full project validation & preparation must succeed cleanly.
    let project = editor.project();
    crate::device_automation::validate_project_with_registry(
        project,
        &hex_devices::native_registry().unwrap(),
    )
    .unwrap();

    // Verify Wavetable modulator runtime shifts F1_CUTOFF upward from base.
    let sub_device = project.device(sub_id).unwrap();
    let sub_plan = super::EffectModulation::plan_instrument(sub_device, project, &[])
        .unwrap()
        .expect("wavetable plan");
    let inst_reg = hex_devices::native_instrument_registry().unwrap();
    let ctx = hex_lattice::DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &hex_lattice::TuningTable::default(),
        resources: &hex_lattice::EMPTY_DEVICE_RESOURCES,
    };
    let sub_factory = inst_reg
        .prepare_instrument(sub_device.state(), &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .expect("wavetable mutable runtime");
    let sub_prepared = sub_plan
        .prepare_instrument(
            sub_device.state(),
            &WAVETABLE_DEFINITION,
            sub_factory.as_ref(),
        )
        .unwrap();
    let mut sub_rt = sub_prepared.prepare().unwrap();
    let base_cutoff = match WAVETABLE_DEFINITION
        .read_parameter(sub_device.state(), wavetable::F1_CUTOFF)
        .unwrap()
    {
        ParameterValue::Float(v) => v,
        other => panic!("unexpected cutoff {other:?}"),
    };
    let mut mod_cutoff = 0.0_f32;
    sub_rt.begin();
    sub_rt
        .render_instrument_chunk(16, None, None, &[], |block| {
            if let Some(ParameterValue::Float(v)) = block.value_at(wavetable::F1_CUTOFF, 0) {
                mod_cutoff = v;
            }
            Ok(())
        })
        .unwrap();
    sub_rt.commit().unwrap();
    assert!(
        mod_cutoff > base_cutoff * 1.5,
        "wavetable cutoff should be modulated upward: base={base_cutoff} mod={mod_cutoff}"
    );

    // Verify MIDI Pitch modulator bank transposes incoming NoteOn through MidiProcessorStage!
    let midi_device = project.device(midi_id).unwrap();
    let midi_plan = super::EffectModulation::plan_midi_processor(midi_device, project, &[])
        .unwrap()
        .expect("midi pitch plan");
    let midi_factory = PITCH_DEFINITION
        .prepare_midi_processor(midi_device.state(), 48_000)
        .unwrap();
    let midi_prepared = midi_plan
        .prepare_midi_processor(
            midi_device.state(),
            &PITCH_DEFINITION,
            midi_factory.as_ref(),
        )
        .unwrap();
    let mut stage = crate::mutable_instrument::midi_processor::MidiProcessorStage::new_with_bypass_automation_and_modulation(
        std::num::NonZeroU64::new(midi_id.value()).unwrap(),
        midi_factory.as_ref(),
        false,
        None,
        Some(&midi_prepared),
    )
    .unwrap();
    let mut events = Vec::with_capacity(16);
    events.push(NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    });
    stage.begin_block();
    stage.process_block(&mut events, 16, None, None).unwrap();
    stage.commit_block();
    match events.as_slice() {
        [NativeInstrumentEvent::NoteOn { pitch, .. }] => {
            assert!(
                *pitch > 60,
                "modulated MIDI Pitch processor must transpose C3 (60) upward, got {pitch}"
            );
        }
        other => panic!("expected single transposed NoteOn, got {other:?}"),
    }
}

#[test]
fn grain_echo_macro_changes_the_wet_balance_in_both_playback_graphs() {
    use hex_devices::grain_echo::{DEFINITION, TYPE_ID, parameter::MIX};
    let mut editor = Editor::new(crate::audio_preparation::candidate_test_project(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().assets().next().unwrap().id();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: DEFINITION.default_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("grain echo")
    };
    let next = editor.project().next_identity();
    let source = ModulationSourceId::new(next).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: Default::default(),
            enabled: true,
            state: Settings { value: 0.5 }.encode().unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(next + 1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            enabled: true,
            destination: ModulationDestination::Device {
                device_type: TYPE_ID,
                target: DeviceAutomationTarget::Parameter(MIX),
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: ModulationRange::default(),
        }],
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();
    let audio = Audio::new(48_000, vec![[0.25, -0.5]; 8]).unwrap();
    let media = BTreeMap::from([(asset, audio.clone())]);
    let graph = crate::compile::project(editor.project(), &media).unwrap();
    let mut renderer = crate::Renderer::new(&graph);
    renderer.play();
    let mut out = [[0.; 2]; 8];
    renderer.render(&mut out).unwrap();
    // Mix is 35% + 50% * 50%. The first echo is still in the delay line.
    for [l, r] in out {
        assert!((l - 0.1).abs() < 1e-6 && (r + 0.2).abs() < 1e-6, "{l} {r}");
    }
    let mut sealed = [[0.; 2]; 8];
    if render_sealed(editor.project(), asset, &audio, &mut sealed) {
        assert_eq!(sealed, out);
    }
}
