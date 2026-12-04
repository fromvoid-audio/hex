use super::*;

fn audio_with_filter() -> SessionPlayback {
    let project = with_utility_filter_state(&audio_project(0, 32, 4), true, true);
    let audio = crate::Audio::new(48_000, vec![[0.3, -0.1]; 32]).unwrap();
    let media = audio_media(&project, &audio, &audio);
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let clip = revision.session().audio_clips()[0].id;
    let mut playback = SessionPlayback::new(revision).unwrap();
    playback
        .apply(SessionPlaybackCommand::LaunchClip {
            clip,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    let mut prefix = [[0.0; 2]; 32];
    playback.render(&mut prefix).unwrap();
    playback
}
fn silence(playback: &mut SessionPlayback) {
    playback
        .apply(SessionPlaybackCommand::StopTrack {
            track: playback.route_state.routes[0].id,
            quantization: LaunchQuantization::Immediate,
        })
        .unwrap();
    assert!(matches!(
        playback.route_state.routes[0].owner,
        RouteOwner::Silence
    ));
    assert!(playback.route_state.releases.is_empty());
}

#[test]
fn stopped_audio_session_drains_filter_history_like_exhausted_one_shot() {
    let mut reference = audio_with_filter();
    let mut stopped = audio_with_filter();
    silence(&mut stopped);
    let mut expected = [[0.0; 2]; 512];
    reference.render(&mut expected).unwrap();
    assert!(expected.iter().flatten().any(|value| value.abs() > 1.0e-6));
    let mut actual = [[0.0; 2]; 512];
    let mut offset = 0;
    for size in [1, 17, 127, 256, 111] {
        stopped.render(&mut actual[offset..offset + size]).unwrap();
        offset += size;
    }
    assert_eq!(actual, expected);
}

#[test]
fn silent_route_filter_residual_freezes_on_pause_and_cuts_on_global_discontinuity() {
    let mut reference = audio_with_filter();
    let mut paused = audio_with_filter();
    silence(&mut reference);
    silence(&mut paused);
    paused.apply(SessionPlaybackCommand::Pause).unwrap();
    let position = paused.clocks.performance_frame;
    let mut output = [[1.0; 2]; 64];
    paused.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 64]);
    assert_eq!(paused.clocks.performance_frame, position);
    paused.apply(SessionPlaybackCommand::Play).unwrap();
    let mut expected = [[0.0; 2]; 64];
    reference.render(&mut expected).unwrap();
    paused.render(&mut output).unwrap();
    assert_eq!(output, expected);
    for command in [
        SessionPlaybackCommand::Stop,
        SessionPlaybackCommand::Seek(0),
    ] {
        let mut playback = audio_with_filter();
        silence(&mut playback);
        playback.apply(command).unwrap();
        playback.apply(SessionPlaybackCommand::Play).unwrap();
        playback.render(&mut output).unwrap();
        assert_eq!(output, [[0.0; 2]; 64]);
        assert!(
            playback.device_chains[0]
                .committed_range_is_quiescent(0..playback.device_chains[0].len())
        );
    }
}

#[test]
fn offline_direct_commit_matches_transactional_playback_bit_for_bit_and_preserves_quiescence() {
    use hex_lattice_contract::NativeDeviceMetadata;

    let base = with_utility_filter_state(&audio_project(0, 32, 4), true, true);
    let mut snapshot = base.snapshot();
    for def in [
        &hex_devices::compressor::CompressorDefinition as &dyn NativeDeviceMetadata,
        &hex_devices::delay::DelayDefinition,
        &hex_devices::reverb::ReverbDefinition,
        &hex_devices::eq8::Eq8Definition,
    ] {
        snapshot.tracks[0]
            .devices
            .push(hex_project::DeviceSnapshot {
                modulation: Default::default(),
                parent: None,
                automation: Vec::new(),
                comparison: None,
                id: snapshot.next_id,
                bypassed: false,
                state: def.default_state().expect("default device state"),
            });
        snapshot.next_id += 1;
    }
    snapshot.main_devices.push(hex_project::DeviceSnapshot {
        modulation: Default::default(),
        parent: None,
        automation: Vec::new(),
        comparison: None,
        id: snapshot.next_id,
        bypassed: false,
        state: hex_devices::limiter::LimiterDefinition
            .default_state()
            .expect("default limiter"),
    });
    snapshot.next_id += 1;
    let project = legacy_project_from_snapshot(snapshot).unwrap();
    let samples: Vec<[f32; 2]> = (0..32)
        .map(|i| {
            let t = i as f32 * 0.17;
            [0.65 * t.sin(), -0.55 * (t * 1.3).cos()]
        })
        .collect();
    let audio = crate::Audio::new(48_000, samples).unwrap();
    let media = audio_media(&project, &audio, &audio);
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );

    let mut transactional =
        SessionPlayback::new_linear_arrangement_export(Arc::clone(&revision)).unwrap();
    let mut direct = SessionPlayback::new_linear_arrangement_export(revision).unwrap();
    transactional.apply(SessionPlaybackCommand::Play).unwrap();
    direct.apply(SessionPlaybackCommand::Play).unwrap();
    direct.enable_offline_direct_commit();

    for step in 0..8 {
        let mut expected = [[0.0; 2]; 256];
        let mut actual = [[0.0; 2]; 256];
        transactional.render(&mut expected).unwrap();
        direct.render(&mut actual).unwrap();
        for (i, (lhs, rhs)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                [lhs[0].to_bits(), lhs[1].to_bits()],
                [rhs[0].to_bits(), rhs[1].to_bits()],
                "direct-commit linear export mismatch at block {step} frame {i}"
            );
        }
        assert_eq!(
            direct.device_chains[0].committed_range_is_quiescent(0..direct.device_chains[0].len()),
            transactional.device_chains[0]
                .committed_range_is_quiescent(0..transactional.device_chains[0].len()),
            "track quiescence mismatch at block {step}"
        );
        assert_eq!(
            direct
                .main_chain
                .committed_range_is_quiescent(0..direct.main_chain.len()),
            transactional
                .main_chain
                .committed_range_is_quiescent(0..transactional.main_chain.len()),
            "main quiescence mismatch at block {step}"
        );
    }

    // Seeking resets both runtimes while preserving direct-commit bit-exact parity.
    transactional
        .apply(SessionPlaybackCommand::Seek(0))
        .unwrap();
    direct.apply(SessionPlaybackCommand::Seek(0)).unwrap();
    let mut expected = [[0.0; 2]; 256];
    let mut actual = [[0.0; 2]; 256];
    transactional.render(&mut expected).unwrap();
    direct.render(&mut actual).unwrap();
    for (i, (lhs, rhs)) in actual.iter().zip(expected.iter()).enumerate() {
        assert_eq!(
            [lhs[0].to_bits(), lhs[1].to_bits()],
            [rhs[0].to_bits(), rhs[1].to_bits()],
            "post-seek direct-commit mismatch at frame {i}"
        );
    }
}
