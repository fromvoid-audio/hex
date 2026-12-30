//! Modulated EQ parameters sound the same in native and sealed playback.
use super::host_output_modulation_tests::compare_native_and_sealed_pcm;
use crate::Audio;
use hex_devices::eq::{EQ_DEFINITION, test_support as parameter};
use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
    DeviceAutomationTarget, Editor, Project,
};
use std::cell::Cell;

#[test]
fn sealed_eq_matches_ordinary_pcm_during_a_mode_fade_and_automated_gain() {
    const RATE: u32 = 48_000;
    const FRAMES: usize = 557;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "eq".into(),
            path: "eq.wav".into(),
            sample_rate: RATE,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("audio fixture");
    };
    let mut state = hex_devices::eq::test_support::banded_state();
    for (id, value) in [
        (parameter::enabled(0, 0), ParameterValue::Bool(true)),
        (parameter::gain(0, 0), ParameterValue::Float(8.0)),
        (parameter::enabled(1, 0), ParameterValue::Bool(true)),
        (parameter::gain(1, 0), ParameterValue::Float(-12.0)),
    ] {
        state = EQ_DEFINITION.patch_parameter(&state, id, value).unwrap();
    }
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("eq fixture");
    };
    let change = editor.project().tempo_map().frame_to_beat(101).unwrap();
    for (parameter, start, end) in [
        (parameter::MODE, 0.0, 0.5),
        (parameter::OUTPUT_GAIN, 0.25, 0.75),
    ] {
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: DeviceAutomationTarget::Parameter(parameter),
                    points: [(BeatTime::ZERO, start), (change, end)]
                        .map(|(beat, value)| AutomationPoint {
                            beat,
                            value: AutomationValue::new(value).unwrap(),
                            outgoing: AutomationInterpolation::Step,
                        })
                        .to_vec(),
                },
            ))
            .unwrap();
    }

    let dry: [[f32; 2]; FRAMES] = std::array::from_fn(|frame| {
        let signal = (frame as f32 * 0.08).sin() * 0.3;
        [signal, -signal * 0.7]
    });
    let audio = Audio::new(RATE, dry.to_vec()).unwrap();
    let reference = Cell::new(None);
    compare_native_and_sealed_pcm::<FRAMES>(editor.project(), asset, &audio, |pcm| {
        if let Some(expected) = reference.get() {
            assert_eq!(*pcm, expected);
        } else {
            assert!(pcm.iter().flatten().all(|sample| sample.is_finite()));
            assert_ne!(*pcm, dry);
            reference.set(Some(*pcm));
        }
    });
}

#[test]
fn eq_gain_modulation_follows_every_sample() {
    use hex_devices::eq::EQ_TYPE_ID;
    use hex_devices::modulation::lfo::{Rate, Settings, Waveform};
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };
    const RATE: u32 = 48_000;
    const FRAMES: usize = 293;
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 4).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "eq".into(),
            path: "eq.wav".into(),
            sample_rate: RATE,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    let state = hex_devices::eq::test_support::banded_state();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state.clone(),
        }))
        .unwrap()
    else {
        panic!("eq fixture")
    };
    assert!(crate::project_device_modulation_target_supported(
        editor.project(),
        device,
        parameter::OUTPUT_GAIN
    ));
    assert!(crate::project_device_modulation_target_supported(
        editor.project(),
        device,
        parameter::MODE
    ));
    let identity = editor.project().next_identity();
    let source = ModulationSourceId::new(identity).unwrap();
    const DEPTH: f32 = 0.03125;
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            enabled: true,
            color: Default::default(),
            state: Settings {
                rate: Rate::Hertz(12_000.0),
                waveform: Waveform::Square,
                phase: 0.0,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(identity + 1).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: EQ_TYPE_ID,
                target: DeviceAutomationTarget::Parameter(parameter::OUTPUT_GAIN),
                vst3_class: None,
            },
            amount: ModulationAmount::new(DEPTH).unwrap(),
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

    let dry = [0.25, -0.125];
    let audio = Audio::new(RATE, vec![dry; FRAMES]).unwrap();
    let project = editor.project();
    assert_eq!(project.device(device).unwrap().state(), &state);
    compare_native_and_sealed_pcm::<FRAMES>(project, asset, &audio, |pcm| {
        // The top 75% of the gain dial spans -18 dB to 16x amplitude.
        // Around unity the two LFO polarities move by equal dB amounts.
        let depth_db = f64::from(DEPTH) * (18.0 + 20.0 * 16.0_f64.log10()) / 0.75;
        let [high, low] =
            [depth_db, -depth_db].map(|db| f64::from(10.0_f64.powf(db / 20.0) as f32));
        for (index, frame) in pcm.iter().enumerate() {
            // The square wave turns after every two samples.
            let gain = if index % 4 < 2 { high } else { low };
            assert_eq!(*frame, dry.map(|sample| (f64::from(sample) * gain) as f32));
        }
    });
}

#[test]
fn eq_band_modulation_matches_independent_per_frame_filter_targets() {
    use hex_devices::eq::{EQ_TYPE_ID, EqDefinition};
    use hex_devices::modulation::lfo::{Rate, Settings, Waveform};
    use hex_lattice::{
        EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedOwnedProcessorRuntime,
    };
    use hex_lattice_contract::ParameterId;
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };
    const RATE: u32 = 48_000;
    const FRAMES: usize = 293;
    const IDS: [ParameterId; 3] = [
        parameter::frequency(0, 0),
        parameter::gain(0, 0),
        parameter::q(0, 0),
    ];

    struct BandFrames;
    impl NativeParameterAutomation for BandFrames {
        fn parameter_ids(&self) -> &[ParameterId] {
            &IDS
        }

        fn value_at(&self, id: ParameterId, frame: usize) -> Option<ParameterValue> {
            let depth = if frame % 4 < 2 { 0.0625 } else { -0.0625 };
            let value = match IDS.iter().position(|&parameter| parameter == id)? {
                0 => 1_000.0 * 1_000.0_f64.powf(depth),
                1 => 48.0 * depth,
                _ => 180.0_f64.powf(depth),
            };
            Some(ParameterValue::Float(value as f32))
        }
    }

    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "eq".into(),
            path: "eq-band.wav".into(),
            sample_rate: RATE,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    let mut state = hex_devices::eq::test_support::banded_state();
    for (id, value) in [
        (parameter::enabled(0, 0), ParameterValue::Bool(true)),
        (IDS[0], ParameterValue::Float(1_000.0)),
        (IDS[1], ParameterValue::Float(0.0)),
        (IDS[2], ParameterValue::Float(1.0)),
        (parameter::enabled(0, 1), ParameterValue::Bool(true)),
        (parameter::gain(0, 1), ParameterValue::Float(-8.0)),
    ] {
        state = EQ_DEFINITION.patch_parameter(&state, id, value).unwrap();
    }
    let cut = EQ_DEFINITION
        .patch_parameter(&state, parameter::kind(0, 0), ParameterValue::Choice(3))
        .unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: cut,
        }))
        .unwrap()
    else {
        panic!("eq fixture")
    };
    assert!(!crate::project_device_modulation_target_supported(
        editor.project(),
        device,
        IDS[1]
    ));
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device,
                state: state.clone(),
            },
        ))
        .unwrap();
    for bank in 0..5 {
        for id in [
            parameter::frequency(bank, 0),
            parameter::gain(bank, 0),
            parameter::q(bank, 0),
        ] {
            assert!(crate::project_device_modulation_target_supported(
                editor.project(),
                device,
                id
            ));
        }
    }
    let identity = editor.project().next_identity();
    let source = ModulationSourceId::new(identity).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            enabled: true,
            color: Default::default(),
            state: Settings {
                rate: Rate::Hertz(12_000.0),
                waveform: Waveform::Square,
                phase: 0.0,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        }],
        IDS.into_iter()
            .enumerate()
            .map(|(index, parameter)| DeviceModulationRoute {
                id: ModulationRouteId::new(identity + 1 + index as u64).unwrap(),
                source,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Device {
                    device_type: EQ_TYPE_ID,
                    target: DeviceAutomationTarget::Parameter(parameter),
                    vst3_class: None,
                },
                amount: ModulationAmount::new(0.0625).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            })
            .collect(),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();

    let dry: [[f32; 2]; FRAMES] = std::array::from_fn(|frame| {
        let signal = (frame as f32 * 0.35).sin() * 0.2;
        [signal, -signal * 0.8]
    });
    let audio = Audio::new(RATE, dry.to_vec()).unwrap();
    let mut expected = dry;
    let mut expected_rt = EqDefinition::prepare_owned(&state, RATE, &IDS)
        .unwrap()
        .create_runtime()
        .unwrap();
    expected_rt.begin_block();
    expected_rt
        .process_block_with_automation(&mut expected, None, &BandFrames, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    expected_rt.commit_block();
    let project = editor.project();
    assert_eq!(project.device(device).unwrap().state(), &state);
    assert_ne!(expected, dry);
    compare_native_and_sealed_pcm::<FRAMES>(project, asset, &audio, |pcm| {
        for (index, (actual, expected)) in pcm.iter().zip(expected).enumerate() {
            for (actual, expected) in actual.iter().zip(expected) {
                assert!(
                    (actual - expected).abs() < 1e-6,
                    "frame {index}: {actual} != {expected}"
                );
            }
        }
    });
}

#[test]
fn eq_discrete_modulation_matches_enable_kind_and_mode_frames_in_both_graphs() {
    use hex_devices::eq::{EQ_TYPE_ID, EqDefinition};
    use hex_devices::modulation::lfo::{Rate, Settings, Waveform};
    use hex_lattice::{
        EMPTY_DEVICE_RESOURCES, NativeParameterAutomation, PreparedOwnedProcessorRuntime,
    };
    use hex_lattice_contract::ParameterId;
    use hex_project::{
        DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
        ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    };
    const RATE: u32 = 48_000;
    const FRAMES: usize = 607;
    const IDS: [ParameterId; 3] = [
        parameter::MODE,
        parameter::enabled(0, 0),
        parameter::kind(0, 0),
    ];
    struct DiscreteFrames;
    impl NativeParameterAutomation for DiscreteFrames {
        fn parameter_ids(&self) -> &[ParameterId] {
            &IDS
        }
        fn value_at(&self, id: ParameterId, frame: usize) -> Option<ParameterValue> {
            let positive = (frame * 3 % 512) < 256;
            match IDS.iter().position(|&parameter| parameter == id)? {
                1 => Some(ParameterValue::Bool(positive)),
                _ => Some(ParameterValue::Choice(u32::from(positive))),
            }
        }
    }

    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "eq".into(),
            path: "eq-discrete.wav".into(),
            sample_rate: RATE,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("audio fixture")
    };
    let mut state = hex_devices::eq::test_support::banded_state();
    for (id, value) in [
        (parameter::frequency(0, 0), ParameterValue::Float(1_000.0)),
        (parameter::gain(0, 0), ParameterValue::Float(12.0)),
        (parameter::enabled(1, 1), ParameterValue::Bool(true)),
        (parameter::gain(1, 1), ParameterValue::Float(-8.0)),
        (parameter::enabled(2, 1), ParameterValue::Bool(true)),
        (parameter::gain(2, 1), ParameterValue::Float(10.0)),
    ] {
        state = EQ_DEFINITION.patch_parameter(&state, id, value).unwrap();
    }
    let Created::Device(device) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state.clone(),
        }))
        .unwrap()
    else {
        panic!("eq fixture")
    };
    for id in IDS {
        assert!(crate::project_device_modulation_target_supported(
            editor.project(),
            device,
            id
        ));
    }
    let identity = editor.project().next_identity();
    let source = ModulationSourceId::new(identity).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            enabled: true,
            color: Default::default(),
            state: Settings {
                rate: Rate::Hertz(281.25),
                waveform: Waveform::Square,
                phase: 0.0,
                ..Default::default()
            }
            .encode()
            .unwrap(),
        }],
        IDS.into_iter()
            .zip([0.6, 1.0, 0.2])
            .enumerate()
            .map(|(index, (parameter, amount))| DeviceModulationRoute {
                id: ModulationRouteId::new(identity + 1 + index as u64).unwrap(),
                source,
                output: ModulationOutputId::MAIN,
                destination: ModulationDestination::Device {
                    device_type: EQ_TYPE_ID,
                    target: DeviceAutomationTarget::Parameter(parameter),
                    vst3_class: None,
                },
                amount: ModulationAmount::new(amount).unwrap(),
                range: ModulationRange::default(),
                enabled: true,
            })
            .collect(),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
        ))
        .unwrap();

    let dry: [[f32; 2]; FRAMES] = std::array::from_fn(|frame| {
        let signal = (frame as f32 * 0.35).sin() * 0.2;
        [signal, -signal * 0.8]
    });
    let audio = Audio::new(RATE, dry.to_vec()).unwrap();
    let mut expected = dry;
    let mut expected_rt = EqDefinition::prepare_owned(&state, RATE, &IDS)
        .unwrap()
        .create_runtime()
        .unwrap();
    expected_rt.begin_block();
    expected_rt
        .process_block_with_automation(
            &mut expected,
            None,
            &DiscreteFrames,
            &EMPTY_DEVICE_RESOURCES,
        )
        .unwrap();
    expected_rt.commit_block();
    let project = editor.project();
    assert_eq!(project.device(device).unwrap().state(), &state);
    assert_ne!(expected, dry);
    compare_native_and_sealed_pcm::<FRAMES>(project, asset, &audio, |pcm| {
        assert_eq!(*pcm, expected);
    });
}
