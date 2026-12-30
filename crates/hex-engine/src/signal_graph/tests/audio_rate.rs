use super::*;
use hex_devices::utility::{MAX_UTILITY_GAIN, UTILITY_DEFINITION, UTILITY_TYPE_ID, parameter};
use hex_project::{
    DeviceModulation, DeviceModulationRoute, ModulationAmount, ModulationDestination,
    ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
};

#[test]
fn routed_audio_rate_aligns_independent_and_shared_keys_in_both_renderers() {
    for destination in [
        CompressorDestination::Track,
        CompressorDestination::Return,
        CompressorDestination::Main,
    ] {
        assert_routed_input(destination);
    }
}

fn assert_routed_input(destination: CompressorDestination) {
    const N: usize = 576;
    const DELAY: usize = 7;
    let mut f = fixture(&[&[], &[], &[DELAY as u32]], N);
    let dst = f.tracks[0];
    let input = vec![[0.0625, -0.03125]; N];
    let first = (0..N)
        .map(|i| [if i % 29 == 1 { 0.25 } else { 0. }; 2])
        .collect::<Vec<_>>();
    let second = (0..N)
        .map(|i| [if i % 13 == 3 { -0.125 } else { 0. }; 2])
        .collect::<Vec<_>>();
    for (&track, samples) in f.tracks.iter().zip([&input, &first, &second]) {
        let asset = f.editor.project().track(track).unwrap().clips()[0].asset();
        f.media
            .insert(asset, Audio::new(48000, samples.clone()).unwrap());
        if track != dst || destination == CompressorDestination::Return {
            f.editor
                .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
                    track,
                    destination: hex_project::TrackOutputDestination::SendsOnly,
                }))
                .unwrap();
        }
    }
    let device = insert_keyed_test_effect(
        &mut f,
        destination,
        UTILITY_DEFINITION.default_state().unwrap(),
    );
    let next = f.editor.project().next_identity();
    let mut sources = Vec::new();
    let mut routes = Vec::new();
    for (i, (track, scale)) in [(1, 1.), (2, 1.), (1, 0.5)].into_iter().enumerate() {
        let id = ModulationSourceId::new(next + i as u64).unwrap();
        sources.push(Modulator {
            input_track: Some(f.tracks[track]),
            id,
            enabled: true,
            state: hex_devices::modulation::audio_rate::default_state().unwrap(),
            color: Default::default(),
            scale: Default::default(),
        });
        routes.push(DeviceModulationRoute {
            id: ModulationRouteId::new(next + 3 + i as u64).unwrap(),
            source: id,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: UTILITY_TYPE_ID,
                target: hex_project::DeviceAutomationTarget::Parameter(parameter::GAIN),
                vst3_class: None,
            },
            amount: ModulationAmount::new(scale / MAX_UTILITY_GAIN).unwrap(),
            range: ModulationRange::default(),
            enabled: true,
        });
    }
    f.editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: DeviceModulation::new(sources, routes).unwrap(),
            },
        ))
        .unwrap();
    let definitions: [&dyn NativeDeviceDefinition; 2] = [&Definition, &UTILITY_DEFINITION];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    for solo in [false, true] {
        if solo {
            f.editor
                .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                    track: dst,
                    exclusive: true,
                }))
                .unwrap();
        }
        let revision = Arc::new(
            PreparedRevision::prepare_with_registries(
                f.editor.project(),
                &f.media,
                Arc::new(SineTable::new()),
                None,
                &effects,
                &instruments,
            )
            .unwrap(),
        );
        let latency = revision.arrangement().main_latency_frames();
        assert_eq!(latency, DELAY as u32, "{destination:?}, solo={solo}");
        let actual = session(Arc::clone(&revision), N + DELAY, 256);
        assert_eq!(actual, session(Arc::clone(&revision), N + DELAY, 17));
        let mut offline = SessionPlayback::new_finite_arrangement_bounce(
            Arc::clone(&revision),
            None,
            (N + DELAY) as u64,
        )
        .unwrap();
        offline.apply(SessionPlaybackCommand::Play).unwrap();
        let mut bounced = vec![[0.; 2]; N + DELAY];
        offline.render(&mut bounced).unwrap();
        assert_eq!(bounced, actual);
        let mut scalar = vec![[0.; 2]; N + DELAY];
        let mut renderer = Renderer::new(revision.arrangement());
        renderer.play();
        renderer.render(&mut scalar).unwrap();
        assert_eq!(scalar, actual);
        assert_eq!(&actual[..DELAY], &[[0.; 2]; DELAY]);
        for i in 0..N {
            let gain = crate::device_modulation::utility_gain_ratio(
                (1.5 * first[i][0] + second[i][0]) / MAX_UTILITY_GAIN,
            );
            for (wet, dry) in actual[i + DELAY].into_iter().zip(input[i]) {
                assert!(
                    (wet - dry * gain).abs() < 1e-6,
                    "solo={solo} sample={i} actual={wet} expected={}",
                    dry * gain
                );
            }
        }
    }
}
