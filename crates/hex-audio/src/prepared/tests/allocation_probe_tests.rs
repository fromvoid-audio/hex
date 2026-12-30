use super::*;

#[test]
fn prepared_channel_accepts_only_supported_sample_rates() {
    for rate in [0, 7_999, 192_001, u32::MAX] {
        assert!(channel(rate).is_err(), "accepted {rate} hz");
    }
    for rate in [8_000, 192_000] {
        assert!(channel(rate).is_ok(), "rejected {rate} hz");
    }
}

#[test]
fn metronome_bypasses_the_monitor_bands_without_bypassing_music() {
    use crate::reference_player::MonitorBand::{self, *};

    fn render(band: MonitorBand, click: bool) -> Vec<Frame> {
        let (mut control, mut callback) = channel(48_000).unwrap();
        control.publish(fresh_spectrum_eq_graph().0).unwrap();
        callback.begin_block();
        control.reference_player.set_monitor_band(band).unwrap();
        control
            .action_with_ticket(PlaybackAction::SetMetronome(click))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        let mut out = vec![[0.0; 2]; 1_024];
        let mut offset = 0;
        for len in [17, 128, 256, 111, 256, 256] {
            callback.begin_block();
            callback.render(&mut out[offset..offset + len]).unwrap();
            offset += len;
        }
        out
    }

    let dry = render(Full, false);
    let clicked = render(Full, true);
    assert_ne!(dry, clicked);
    for band in [Sub, Low, Mid, Presence, High] {
        let music = render(band, false);
        assert_ne!(music, dry, "{band:?} must still filter music");
        let mix = render(band, true);
        for i in 0..mix.len() {
            for ch in 0..2 {
                let expected = clicked[i][ch] - dry[i][ch];
                let actual = mix[i][ch] - music[i][ch];
                // Allow rounding when subtracting two different backing signals.
                assert!(
                    (actual - expected).abs() <= 2.0 * f32::EPSILON,
                    "{band:?} at {i}: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn metronome_follows_project_audition_during_band_switches_and_loop_wraps() {
    use crate::reference_player::MonitorBand;
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let player = &mut control.reference_player;
    player
        .load(Arc::new(
            hex_engine::Audio::new(8_000, vec![[0.0; 2]; 8_000]).unwrap(),
        ))
        .unwrap();
    player.set_playing(true).unwrap();
    player.set_monitor(true).unwrap();
    player.set_monitor_band(MonitorBand::Sub).unwrap();
    callback.begin_block();
    let mut output = [[0.0; 2]; 4_032];
    callback.render(&mut output).unwrap();
    assert!(output[0][0] > 0.0);
    assert!(output[64..].iter().all(|&frame| frame == [0.0; 2]));
    player.set_monitor(false).unwrap();
    player.set_monitor_band(MonitorBand::High).unwrap();
    callback.begin_block();
    let mut back = [[0.0; 2]; 128];
    callback.render(&mut back).unwrap();
    // The loop restarts at 4050, nineteen samples into the 40-frame A/B fade.
    assert!((back[18][0] - 0.16 * 19.0 / 40.0).abs() < 1e-6);
    let mut direct = metronome_graph();
    direct
        .try_apply_action(PlaybackAction::SetMetronome(true))
        .unwrap();
    direct.apply(PlaybackCommand::Play);
    let mut expected = [[0.; 2]; 110];
    direct.render(&mut expected).unwrap();
    assert_eq!(&back[64..], &expected[46..]);
}

#[test]
fn metronome_settings_follow_the_output_without_transport_commands() {
    use hex_engine::playback::{MetronomeSettings, MetronomeSound};
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    assert_eq!(
        control.status.metronome_settings(),
        MetronomeSettings::default()
    );
    let drums = MetronomeSettings::new(MetronomeSound::KickHat, 50);
    control.status.set_metronome_settings(drums);
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let ticket = control.status.consumed_command.load(Acquire);
    let mut output = [[0.0; 2]; 2_001];
    callback.render(&mut output).unwrap();
    assert_eq!(output[0], [0.09; 2]);
    assert_ne!(output[2_000], [0.0; 2]);

    // Multiple edits before the next block coalesce. A fresh graph still
    // uses the same output controls and the existing loop wraps at 4050.
    control
        .status
        .set_metronome_settings(MetronomeSettings::default());
    let click = MetronomeSettings::new(MetronomeSound::Click, 200);
    control.status.set_metronome_settings(click);
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    let mut after = [[0.0; 2]; 2_050];
    callback.render(&mut after).unwrap();
    assert_eq!(after[1_999], [0.24; 2]);
    assert_eq!(after[2_049], [0.36; 2]);
    assert_eq!(control.status.consumed_command.load(Acquire), ticket);
    assert!(control.status.metronome_enabled.load(Relaxed));
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn metronome_admission_is_reported_and_priority_stop_discards_older_toggle() {
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    let ticket = control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    assert!(!control.status.metronome_enabled.load(Relaxed));
    callback.begin_block();
    assert!(control.status.metronome_enabled.load(Relaxed));
    assert!(control.status.consumed_command.load(Acquire) >= ticket);
    control
        .action_with_ticket(PlaybackAction::SetMetronome(false))
        .unwrap();
    control.stop();
    callback.begin_block();
    assert!(control.status.metronome_enabled.load(Relaxed));
    assert!(!control.status.playing.load(Relaxed));
    control
        .action_with_ticket(PlaybackAction::SetMetronome(false))
        .unwrap();
    callback.begin_block();
    assert!(!control.status.metronome_enabled.load(Relaxed));
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn metronome_fresh_seek_preserves_only_monitoring_after_accepted_exact_source_fence() {
    for (same_source, same_context, conditional, enabled) in [
        (true, true, true, true),
        (false, true, true, false),
        (true, false, true, false),
        (true, true, false, false),
    ] {
        let (old, _) = fresh_spectrum_eq_graph();
        let old_source = Arc::clone(old.prepared_revision().unwrap());
        assert!(old_source.arrangement_seek_requires_preroll());
        let source = if same_source {
            Arc::clone(&old_source)
        } else {
            Arc::clone(fresh_spectrum_eq_graph().0.prepared_revision().unwrap())
        };
        let mut oracle = metronome_prerolled_seek(Arc::clone(&source), 200);
        let mut expected = [[0.0; 2]; 128];
        oracle.render(&mut expected).unwrap();
        let candidate = metronome_prerolled_seek(source, 200);
        assert_eq!(
            Arc::ptr_eq(candidate.prepared_revision().unwrap(), &old_source),
            same_source
        );
        assert!(!candidate.metronome_enabled());
        let (mut control, mut callback) = channel(48_000).unwrap();
        control
            .publish_with_policy_and_context_generation(
                old,
                PublicationPolicy::InstallFreshRuntime,
                12,
            )
            .unwrap();
        control
            .action_with_ticket(PlaybackAction::SetMetronome(true))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 37]).unwrap();
        assert!(control.status.metronome_enabled.load(Relaxed));
        let fence = control.capture_fresh_runtime_fence().unwrap();
        let policy = if conditional {
            PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence)
        } else {
            PublicationPolicy::InstallFreshRuntime
        };
        let revision = control
            .publish_with_policy_and_context_generation(
                candidate,
                policy,
                if same_context { 12 } else { 13 },
            )
            .unwrap();
        let mut output = [[0.0; 2]; 128];
        let render = || {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        };
        #[cfg(feature = "allocation-probe")]
        {
            let allocations = allocation_counter::measure(render);
            assert_eq!(
                (
                    allocations.count_total,
                    allocations.bytes_total,
                    allocations.count_current,
                    allocations.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
        #[cfg(not(feature = "allocation-probe"))]
        {
            let mut render = render;
            render();
        }
        assert_eq!(control.status.applied_revision.load(Acquire), revision);
        assert_eq!(control.status.metronome_enabled.load(Relaxed), enabled);
        assert_eq!(control.status.position.load(Relaxed), 328);
        assert_eq!(control.status.performance_frame.load(Relaxed), 328);
        assert_eq!(
            output, expected,
            "fresh DSP/transport history and a reset click tail must match the preroll oracle"
        );
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn metronome_rejected_fresh_seek_keeps_active_toggle_and_position() {
    for cancelled in [false, true] {
        let (old, _) = fresh_spectrum_eq_graph();
        let source = Arc::clone(old.prepared_revision().unwrap());
        let candidate = metronome_prerolled_seek(source, 200);
        let (mut control, mut callback) = channel(48_000).unwrap();
        let active_revision = control
            .publish_with_policy_and_context_generation(
                old,
                PublicationPolicy::InstallFreshRuntime,
                12,
            )
            .unwrap();
        control
            .action_with_ticket(PlaybackAction::SetMetronome(true))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        callback.begin_block();
        callback.render(&mut [[0.0; 2]; 37]).unwrap();
        let fence = control.capture_fresh_runtime_fence().unwrap();
        let rejected = control
            .publish_with_policy_and_context_generation(
                candidate,
                PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                12,
            )
            .unwrap();
        if cancelled {
            assert_eq!(
                control.cancel_fresh_runtime_publication(rejected),
                FreshRuntimeCancellationResult::Cancelled
            );
        } else {
            control.command(PlaybackCommand::Pause).unwrap();
        }
        callback.begin_block();
        assert_eq!(
            control.status.applied_revision.load(Acquire),
            active_revision
        );
        assert_eq!(
            control.status.rejected_revision(),
            Some((
                rejected,
                if cancelled {
                    PlaybackHandoffRejection::FreshRuntimeCancelled
                } else {
                    PlaybackHandoffRejection::RuntimeFenceChanged
                }
            ))
        );
        assert!(control.status.metronome_enabled.load(Relaxed));
        assert_eq!(control.status.position.load(Relaxed), 37);
        // A queued Pause is Applied when consumed but keeps playing
        // through its fade until a render reaches its audible end (#4151).
        assert!(control.status.playing.load(Relaxed));
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
    }
}

#[test]
fn metronome_survives_stopped_arrangement_edit_install_in_same_context() {
    let (mut control, mut callback) = channel(8_000).unwrap();
    let first = control
        .publish_with_policy_and_context_generation(
            metronome_graph(),
            PublicationPolicy::InstallFreshRuntime,
            7,
        )
        .unwrap();
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    callback.begin_block();
    assert!(control.status.metronome_enabled.load(Relaxed));

    let fence = control.request_arrangement_edit_fence(7, first).unwrap();
    callback.begin_block();
    let fresh = metronome_graph();
    assert!(!fresh.metronome_enabled());
    let revision = control
        .publish_with_policy_and_context_generation(
            fresh,
            PublicationPolicy::InstallUnderStoppedArrangement(fence),
            7,
        )
        .unwrap();
    callback.begin_block();
    assert_eq!(control.status.applied_revision.load(Acquire), revision);
    assert!(
        control.status.metronome_enabled.load(Relaxed),
        "same-context stopped arrangement install must keep metronome enabled"
    );
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn clip_gain_with_shaped_fades_and_replacement_allocates_and_frees_nothing_in_callback() {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { asset, clip, .. } = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::ImportAudioTrack {
                name: "clip gain".into(),
                path: "gain.wav".into(),
                sample_rate: 48_000,
                frames: 1_024,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    let fade = hex_project::ClipFade::new(1_024, 0, 64, 64)
        .unwrap()
        .with_shape(4, 4, 700, -700)
        .unwrap()
        .with_curve_positions(250, 750)
        .unwrap()
        .with_curve_laws([
            hex_project::ClipFade::DEFAULT_S_CURVE,
            hex_project::FadeCurveLaw::Linear,
        ]);
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::SetClipFadeEnvelope { clip, fade },
        ))
        .unwrap();
    let audio = hex_engine::Audio::new(48_000, vec![[0.5, -0.25]; 1_024]).unwrap();
    let media = std::collections::BTreeMap::from([(asset, audio)]);
    let prepare = |editor: &hex_project::Editor| {
        let revision = hex_engine::PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap();
        Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap()
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::SetAudioClipGain {
                clip,
                millidb: -6_000,
            },
        ))
        .unwrap();
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(prepare(&editor)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut prefix = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut prefix).unwrap();
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let gain = hex_project::ClipGain::new(-6_000).unwrap().linear();
    assert_eq!(prefix[0], [0.0; 2]);
    assert_eq!(
        prefix[32],
        [
            0.5 * fade.gain_at(32) * gain,
            -0.25 * fade.gain_at(32) * gain
        ]
    );
    assert_eq!(prefix[68], [0.5 * gain, -0.25 * gain]);
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::SetAudioClipGain {
                clip,
                millidb: 6_000,
            },
        ))
        .unwrap();
    control.publish(prepare(&editor)).unwrap();
    let mut output = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    let target = hex_project::ClipGain::new(6_000).unwrap().linear();
    for (i, sample) in output.iter().enumerate() {
        // The first millisecond bridges the old and new gain on the same PCM.
        let level = if i < 48 {
            gain + (target - gain) * (i as f32 / 48.0)
        } else {
            target
        };
        assert_eq!(*sample, [0.5 * level, -0.25 * level], "frame {i}");
    }
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn pattern_renders_both_lanes_and_rests_without_callback_allocations() {
    use hex_engine::playback::{MetronomePattern, MetronomeSettings, MetronomeSound};
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let pattern = MetronomePattern::new(1, 16, 0b0101, 0b0110);
    control
        .status
        .set_metronome_settings(MetronomeSettings::new(
            MetronomeSound::Pattern(pattern),
            100,
        ));
    let mut output = [[0.; 2]; 4_100];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        for block in output.chunks_mut(127) {
            callback.render(block).unwrap();
        }
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0)
    );
    assert_ne!(output[0], [0.; 2]);
    assert_ne!(output[1000], [0.; 2]);
    assert!((output[2000][0] - output[0][0] - output[1000][0]).abs() < 1e-6);
    assert_eq!(output[3000], [0.; 2]);
    assert_eq!(output[4050], output[0]);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn metronome_commands_loops_and_handoff_allocate_and_free_nothing_in_callback() {
    use hex_engine::playback::{MetronomeSettings, MetronomeSound};
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    control
        .status
        .set_metronome_settings(MetronomeSettings::new(MetronomeSound::KickHat, 70));
    let mut output = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        for _ in 0..65 {
            callback.render(&mut output).unwrap();
        }
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(control.status.metronome_enabled.load(Relaxed));
    control.publish(metronome_graph()).unwrap();
    control
        .status
        .set_metronome_settings(MetronomeSettings::default());
    control.command(PlaybackCommand::Seek(0)).unwrap();
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    // The Seek applies after its 21-frame fade at 8 kHz, where the
    // undamped metronome click at frame zero follows (#4140).
    assert_eq!(output[21], [0.16; 2]);
    control.command(PlaybackCommand::Pause).unwrap();
    let allocations = allocation_counter::measure(|| {
        // The first block is the queued Pause's 128-frame fade (#4151).
        for _ in 0..2 {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        }
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(output, [[0.0; 2]; 128]);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn held_mutable_arrangement_loop_handoff_preserves_pcm_without_callback_allocation() {
    use hex_project::{LoopRegion, TrackCommand};
    for (old_enabled, new_enabled, block_frames) in
        [(true, true, 256), (false, true, 17), (true, false, 1)]
    {
        check_held_arrangement_loop_handoff(
            LoopRegion::new(48_000, 96_000_000, old_enabled).unwrap(),
            TrackCommand::SetLoopRegion {
                start: 24_000,
                end: 120_000_000,
                enabled: new_enabled,
            },
            block_frames,
        );
    }
    for enabled in [false, true] {
        check_held_arrangement_loop_handoff(
            LoopRegion::new(0, 48_000, enabled).unwrap(),
            TrackCommand::ToggleLoopRegion,
            128,
        );
    }
    // Both enabled scopes cut through the sounding note (24_000..72_000).
    check_held_arrangement_loop_handoff(
        LoopRegion::new(0, 48_000, true).unwrap(),
        TrackCommand::SetLoopRegion {
            start: 8_000,
            end: 56_000,
            enabled: true,
        },
        128,
    );
}

#[cfg(feature = "allocation-probe")]
#[test]
fn saturator_track_and_return_revision_admission_and_render_allocate_nothing() {
    let (mut control, mut callback) = channel(48_000).expect("channel");
    let playback = saturator_track_and_return_graph(36.0);
    control.publish(playback).expect("publish");
    control.command(PlaybackCommand::Play).expect("play");
    callback.begin_block();
    let mut original_output = [[0.0; 2]; 128];
    callback
        .render(&mut original_output)
        .expect("initial callback render");
    // Each oversampled Saturator answers a step with exact DC once its
    // declared latency and finite tail have elapsed. Main waits for the
    // return path, two Saturators deep; pre-epoch output is silent.
    let saturator = hex_devices::saturator::SaturatorDefinition::prepare_owned(
        &hex_lattice_contract::NativeDeviceMetadata::default_state(
            &hex_devices::saturator::SATURATOR_DEFINITION,
        )
        .expect("default saturator"),
        48_000,
        &[],
    )
    .expect("standalone saturator");
    let latency = hex_lattice::PreparedNativeProcessor::algorithmic_latency_frames(&saturator)
        .expect("declared latency") as usize;
    let hex_lattice::OutputTail::Finite { max_tail_frames } =
        hex_lattice::PreparedNativeProcessor::output_tail(&saturator)
    else {
        panic!("finite saturator tail");
    };
    let settled = 2 * (latency + max_tail_frames as usize);
    assert_eq!((latency, settled), (11, 72));
    assert!(
        original_output[..2 * latency]
            .iter()
            .all(|frame| *frame == [0.0; 2])
    );
    assert!(
        original_output[settled..]
            .iter()
            .all(|frame| { (frame[0] - 1.75).abs() < 1.0e-6 && (frame[1] + 1.75).abs() < 1.0e-6 })
    );

    control
        .publish(saturator_track_and_return_graph(0.0))
        .expect("publish edited prepared revision");
    let mut output = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).expect("callback render");
        callback.begin_block();
        callback
            .render(&mut output)
            .expect("callback render during ramp");
        callback.begin_block();
        callback
            .render(&mut output)
            .expect("callback render after ramp");
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0),
    );
    assert_ne!(output, original_output);
    // At 48 kHz the 5 ms ramp from the edit at frame 128 ends at input
    // frame 368; Main settles on the exact target `settled` frames later,
    // inside the third 128-frame block (frames 384..512).
    let target = 128 + 240 + settled - 384;
    assert_eq!(target, 56);
    assert!(
        output[target..].iter().all(|frame| {
            (frame[0] - 0.34375).abs() < 1.0e-6 && (frame[1] + 0.55).abs() < 1.0e-6
        })
    );
    assert!(output[..target].iter().any(|frame| {
        (frame[0] - 0.34375).abs() >= 1.0e-6 || (frame[1] + 0.55).abs() >= 1.0e-6
    }));
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn overdrive_track_return_handoff_and_render_allocate_nothing() {
    use hex_devices::overdrive::{OVERDRIVE_DEFINITION as d, parameter};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    check_effect_handoff(d.default_state().unwrap(), |original| {
        d.patch_parameter(original, parameter::DRIVE, ParameterValue::Float(1.0))
            .unwrap()
    });
}

#[cfg(feature = "allocation-probe")]
#[test]
fn grain_echo_track_return_handoff_and_render_allocate_nothing() {
    use hex_devices::grain_echo::{DEFINITION as d, parameter};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    check_effect_handoff(d.default_state().unwrap(), |original| {
        d.patch_parameter(original, parameter::PITCH, ParameterValue::Float(7.))
            .unwrap()
    });
}

#[cfg(feature = "allocation-probe")]
#[test]
fn drum_bus_track_return_handoff_and_render_allocate_nothing() {
    use hex_devices::drum_bus::DEFINITION as d;
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterId, ParameterValue};
    check_effect_handoff(d.default_state().unwrap(), |original| {
        d.patch_parameter(
            original,
            ParameterId::from_static(9),
            ParameterValue::Float(70.),
        )
        .unwrap()
    });
}

#[cfg(feature = "allocation-probe")]
fn check_effect_handoff(
    original: hex_lattice_contract::NativeDeviceState,
    change: impl FnOnce(
        &hex_lattice_contract::NativeDeviceState,
    ) -> hex_lattice_contract::NativeDeviceState,
) {
    let (mut control, mut callback) = channel(48_000).unwrap();
    control
        .publish(native_effect_track_and_return_graph(original.clone()))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 128];
    callback.begin_block();
    callback.render(&mut output).unwrap();
    let changed = change(&original);
    control
        .publish(native_effect_track_and_return_graph(changed))
        .unwrap();
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(output.iter().flatten().all(|sample| sample.is_finite()));
    assert!(output.iter().flatten().any(|sample| *sample != 0.0));
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn rattle_track_return_handoff_and_render_allocate_nothing() {
    use hex_devices::rattle::{RATTLE_DEFINITION as d, parameter};
    use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
    let (mut control, mut callback) = channel(48_000).unwrap();
    let original = d.default_state().unwrap();
    control
        .publish(native_effect_track_and_return_graph(original.clone()))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 128];
    callback.begin_block();
    callback.render(&mut output).unwrap();
    // The edited revision inherits oversampler/noise history and glides drive.
    let changed = d
        .patch_parameter(&original, parameter::DRIVE, ParameterValue::Float(1.0))
        .unwrap();
    control
        .publish(native_effect_track_and_return_graph(changed))
        .unwrap();
    let allocations = allocation_counter::measure(|| {
        for _ in 0..4 {
            callback.begin_block();
            callback.render(&mut output).unwrap();
        }
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(output.iter().flatten().all(|sample| sample.is_finite()));
    assert!(output.iter().flatten().any(|sample| *sample != 0.0));
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn compressor_track_and_return_revision_admission_and_render_allocate_nothing() {
    let (mut control, mut callback) = channel(48_000).expect("channel");
    control
        .publish(compressor_track_and_return_graph(-18.0))
        .expect("publish compressor graph");
    control.command(PlaybackCommand::Play).expect("play");
    callback.begin_block();

    let input = [[0.25, -0.4]; 128];
    let mut reference_track = CompressorReferenceHistory::default();
    let mut reference_return = CompressorReferenceHistory::default();
    let expected_before = compressor_routed_reference(
        -18.0,
        -18.0,
        &mut reference_track,
        &mut reference_return,
        &input,
    );
    let mut original_output = [[0.0; 2]; 128];
    callback
        .render(&mut original_output)
        .expect("initial callback render");
    assert_eq!(original_output.as_slice(), expected_before.as_slice());

    let mut changed_track = CompressorReferenceHistory {
        envelope: reference_track.envelope,
        gain_db: reference_track.gain_db,
    };
    let mut changed_return = CompressorReferenceHistory {
        envelope: reference_return.envelope,
        gain_db: reference_return.gain_db,
    };
    let expected_after = compressor_routed_reference(
        -42.0,
        -42.0,
        &mut changed_track,
        &mut changed_return,
        &input,
    );
    control
        .publish(compressor_track_and_return_graph(-42.0))
        .expect("publish edited compressor revision");
    let mut output = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback
            .render(&mut output)
            .expect("edited callback render");
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0),
    );
    assert_eq!(output.as_slice(), expected_after.as_slice());
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn reverb_track_return_render_edit_removal_stop_seek_and_shutdown_allocate_nothing() {
    use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.reverb")).unwrap();
    let changed = hex_engine::patch_native_device_parameter(
        &state,
        ParameterId::from_static(1),
        ParameterValue::Float(2.5),
    )
    .unwrap();
    let frozen = hex_engine::patch_native_device_parameter(
        &changed,
        ParameterId::from_static(26),
        ParameterValue::Bool(true),
    )
    .unwrap();
    let (mut control, mut callback) = channel(48_000).unwrap();
    let mut block = [[0.0; 2]; 127];
    for state in [state, changed, frozen] {
        control
            .publish(native_track_and_return_graph(Some(state)))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        let counts = allocation_counter::measure(|| {
            for _ in 0..40 {
                callback.begin_block();
                callback.render(&mut block).unwrap();
            }
        });
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert!(block.iter().flatten().any(|v| v.abs() > 0.0));
        control.reclaim();
    }
    control
        .publish(native_track_and_return_graph(None))
        .unwrap();
    let counts = allocation_counter::measure(|| {
        for _ in 0..8 {
            callback.begin_block();
            callback.render(&mut block).unwrap();
        }
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert!(
        block.iter().flatten().any(|v| v.abs() > 0.0),
        "removed effects drain their real boxed histories"
    );
    control.reclaim();
    for command in [PlaybackCommand::Seek(0), PlaybackCommand::Stop] {
        control.command(command).unwrap();
        let counts = allocation_counter::measure(|| {
            // A queued Stop fades over 128 frames, past one block (#4151).
            for _ in 0..1 + usize::from(command == PlaybackCommand::Stop) {
                callback.begin_block();
                callback.render(&mut block).unwrap();
            }
        });
        assert_eq!(
            (
                counts.count_total,
                counts.bytes_total,
                counts.count_current,
                counts.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    assert_eq!(block, [[0.0; 2]; 127]);
    control.request_shutdown();
    let counts = allocation_counter::measure(|| {
        callback.begin_block();
    });
    assert_eq!(
        (
            counts.count_total,
            counts.bytes_total,
            counts.count_current,
            counts.bytes_current
        ),
        (0, 0, 0, 0)
    );
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn gate_track_and_return_initial_and_edited_callback_render_allocate_nothing() {
    let (mut control, mut callback) = channel(48_000).expect("channel");
    control
        .publish(gate_track_and_return_graph(-60.0))
        .expect("publish gate graph");
    control.command(PlaybackCommand::Play).expect("play");
    let mut initial = [[0.0; 2]; 128];
    let initial_allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback
            .render(&mut initial)
            .expect("initial callback render");
    });
    assert_eq!(
        (
            initial_allocations.count_total,
            initial_allocations.bytes_total,
            initial_allocations.count_current,
            initial_allocations.bytes_current
        ),
        (0, 0, 0, 0),
    );
    assert!(initial.iter().all(|frame| {
        (frame[0] - 0.00025009375).abs() < 1.0e-8 && (frame[1] + 0.00040015).abs() < 1.0e-8
    }));

    control
        .publish(gate_track_and_return_graph(-20.0))
        .expect("publish floor-edited Gate graph");
    let mut edited = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback
            .render(&mut edited)
            .expect("edited callback render");
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0),
    );
    let start = 10.0_f64.powf(-60.0 / 20.0);
    let target = 10.0_f64.powf(-20.0 / 20.0);
    let step = (target - start) / 4_800.0;
    for (index, frame) in edited.iter().enumerate() {
        let gain = start + step * (index as f64 + 1.0);
        let direct_left = 0.25 * gain;
        let direct_right = -0.4 * gain;
        let expected = [
            direct_left + direct_left * 0.5 * gain * 0.75,
            direct_right + direct_right * 0.5 * gain * 0.75,
        ];
        assert!((f64::from(frame[0]) - expected[0]).abs() < 2.0e-8);
        assert!((f64::from(frame[1]) - expected[1]).abs() < 2.0e-8);
    }
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn synced_preview_tracks_seek_and_wrap_without_callback_allocation() {
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    callback.begin_block();
    let token = control.sample_preview.request().unwrap();
    let audio = hex_engine::Audio::new(8_000, vec![[0.0; 2], [0.5; 2]]).unwrap();
    control
        .sample_preview
        .publish_synced(token, audio, 2.try_into().unwrap())
        .unwrap();
    control.command(PlaybackCommand::Seek(4_048)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 4];
    let mut run = || {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    };
    #[cfg(feature = "allocation-probe")]
    {
        let a = allocation_counter::measure(&mut run);
        assert_eq!(
            (
                a.count_total,
                a.bytes_total,
                a.count_current,
                a.bytes_current
            ),
            (0, 0, 0, 0)
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    run();
    for (sample, expected) in output.iter().zip([0.494, 0.493875, 0.0, 0.000125]) {
        assert!((sample[0] - expected).abs() < 0.000001, "{output:?}");
    }
    control.sample_preview.cancel();
    callback.begin_block();
    callback.render(&mut output).unwrap();
    assert_eq!(output, [[0.0; 2]; 4]);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn repeated_section_wraps_without_callback_allocation() {
    use hex_project::{
        BounceAdoption, BounceTarget, ClipCommand, Command, Created, Editor, Project,
    };
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported {
        asset, mut clip, ..
    } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "pass".into(),
            path: "pass.wav".into(),
            sample_rate: 48_000,
            frames: 32,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    for pass in 0..2 {
        let Created::Clip(copy) = editor
            .execute(Command::from(ClipCommand::DuplicateClip(clip)))
            .unwrap()
        else {
            panic!("copy")
        };
        if pass == 0 {
            editor
                .execute(Command::from(ClipCommand::SetClipFades {
                    clip,
                    fade_in: 4,
                    fade_out: 0,
                }))
                .unwrap();
        }
        let Created::Clip(joined) = editor
            .execute(Command::from(ClipCommand::CommitArrangementBounce {
                target: BounceTarget::Consolidate {
                    clips: vec![clip, copy],
                    range: None,
                },
                in_place: true,
                adoption: BounceAdoption::NewTracks,
                files: vec![],
            }))
            .unwrap()
        else {
            panic!("join")
        };
        clip = joined;
    }
    assert!(editor.project().clip(clip).unwrap().repeats());
    let audio = hex_engine::Audio::new(48_000, vec![[0.5, -0.25]; 32]).unwrap();
    let revision = hex_engine::PreparedRevision::prepare(
        editor.project(),
        &std::collections::BTreeMap::from([(asset, audio)]),
        Arc::new(hex_devices::SineTable::new()),
        None,
    )
    .unwrap();
    let (mut control, mut callback) = channel(48_000).unwrap();
    control
        .publish(Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap())
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.0; 2]; 128];
    let allocations = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            allocations.count_total,
            allocations.bytes_total,
            allocations.count_current,
            allocations.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(output[0], [0.0; 2]);
    assert_eq!(output[32], [0.5, -0.25]);
    assert_eq!(output[..64], output[64..]);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[cfg(feature = "allocation-probe")]
#[test]
fn dyadra_stopped_monitor_with_live_controls_renders_without_allocation() {
    use hex_lattice_contract::NativeDeviceMetadata;
    use hex_project::{Created, Editor, Project, TrackCommand, TrackDeviceSlot};
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::InsertTrackWithDevice {
                name: "Dyadra".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_devices::dyadra::DEFINITION.default_state().unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("instrument track")
    };
    let project = editor.project();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let resources =
        hex_engine::native_device_resources::PreparedDeviceResources::prepare_on_control(
            &Default::default(),
            project,
            20_000_000,
            &cancel,
        )
        .unwrap();
    let revision =
        hex_engine::PreparedRevision::prepare_with_device_resources_and_effect_registry_and_inputs(
            project,
            &Default::default(),
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &Default::default(),
                resources: &resources,
                max_scan_frames: 0,
                cancel: &cancel,
            },
            &hex_devices::native_registry().unwrap(),
            None,
            &hex_engine::global_native_parameter_targets(project).unwrap(),
        )
        .unwrap();
    let mut playback = hex_engine::playback::Playback::try_from_prepared_with_device_resources(
        Arc::new(revision),
        &resources,
    )
    .unwrap();
    let keys = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    playback
        .prepare_computer_keyboard(project, track, Arc::clone(&keys))
        .unwrap();
    let instrument = project.track(track).unwrap().instrument().unwrap().id();
    playback
        .prepare_live_expression(
            project,
            Arc::new(hex_engine::live_expression::LiveExpressionInput::new(
                0, track, instrument,
            )),
        )
        .unwrap();
    playback
        .prepare_resident_paused_source_monitor(Some(&resources))
        .unwrap();
    let mut output = [[0.0; 2]; 128];
    for held in [false, true] {
        if held {
            keys.set_key(0, Some((60, 100, 1))).unwrap();
        }
        let allocations = allocation_counter::measure(|| {
            playback.render(&mut output).unwrap();
        });
        assert_eq!((allocations.count_total, allocations.count_current), (0, 0));
        assert_eq!(output.iter().flatten().any(|sample| *sample != 0.), held);
    }
}

#[cfg(feature = "allocation-probe")]
#[test]
fn live_clip_fade_edits_bridge_the_audible_gain_without_allocations() {
    use hex_project::{ClipCommand, ClipFade, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(
            ClipCommand::ImportAudioTrack {
                name: "fade".into(),
                path: "fade.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("import")
    };
    let samples = (0..4096)
        .map(|i| [0.5, if i % 2 == 0 { 0.25 } else { -0.25 }])
        .collect();
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, samples).unwrap(),
    )]);
    let table = Arc::new(hex_devices::SineTable::new());
    let prepare = |editor: &Editor| {
        let revision = hex_engine::PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::clone(&table),
            None,
        )
        .unwrap();
        Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap()
    };
    let (mut control, mut callback) = channel(48_000).unwrap();
    control.publish(prepare(&editor)).unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    callback.render(&mut [[0.0; 2]; 128]).unwrap();
    let mut start = 128;
    let mut last = 0.5;
    for (length, count) in [(2048, 16), (0, 64), (1024, 64), (0, 64)] {
        let fade = ClipFade::new(4096, 0, length, 0).unwrap();
        editor
            .execute(ClipCommand::SetClipFadeEnvelope { clip, fade }.into())
            .unwrap();
        control.reclaim();
        control.publish(prepare(&editor)).unwrap();
        let mut output = [[0.0; 2]; 64];
        let allocations = allocation_counter::measure(|| {
            for block in output[..count].chunks_mut(16) {
                callback.begin_block();
                callback.render(block).unwrap();
            }
        });
        assert_eq!(
            (
                allocations.count_total,
                allocations.bytes_total,
                allocations.count_current,
                allocations.bytes_current
            ),
            (0, 0, 0, 0)
        );
        for (i, &[left, right]) in output[..count].iter().enumerate() {
            assert!(
                (left - last).abs() < 0.012,
                "step at {start}+{i}: {last} -> {left}"
            );
            assert_eq!(right, left * if i % 2 == 0 { 0.5 } else { -0.5 });
            if i >= 48 {
                assert_eq!(left, 0.5 * fade.gain_at(start + i as u64));
            }
            last = left;
        }
        start += count as u64;
    }
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn scene_metronome_follows_the_audible_loop_and_retires_off_callback() {
    use hex_engine::playback::{MetronomeLoop, MetronomeSettings, MetronomeSound};
    let project = hex_project::Project::new(8_000).unwrap();
    let scene = |level| {
        let mut frames = vec![[0.; 2]; 4000];
        frames[..4].fill([level, -level]);
        MetronomeLoop::new(
            hex_engine::Audio::new(8_000, frames).unwrap(),
            project.tempo_map(),
            hex_project::BeatTime::ZERO,
            hex_project::BeatTime::from_raw(1 << 32),
        )
        .unwrap()
    };
    let (mut control, mut callback) = channel(8_000).unwrap();
    control.publish(metronome_graph()).unwrap();
    let storage = callback
        .scene_metronome
        .constructor_channel_storage()
        .unwrap();
    assert_eq!(
        Some(storage.data_bytes),
        scene_metronome::constructor_storage_quote()
    );
    assert_eq!((storage.shared_groups, storage.shared_handles), (2, 4));
    control.scene_metronome.install(scene(0.1)).unwrap();
    assert!(control.scene_metronome.install(scene(0.02)).is_err());
    let custom = MetronomeSettings::new(MetronomeSound::Custom, 50);
    control.status.set_metronome_settings(custom);
    control
        .action_with_ticket(PlaybackAction::SetMetronome(true))
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut output = [[0.; 2]; 4051];
    let stats = allocation_counter::measure(|| {
        callback.begin_block();
        for block in output.chunks_mut(127) {
            callback.render(block).unwrap();
        }
    });
    assert_eq!((stats.count_total, stats.count_current), (0, 0));
    assert_eq!(output[0], [0.05, -0.05]);
    assert_eq!(output[50], [0.; 2]);
    assert_eq!(output[4000], output[0]);
    assert_eq!(output[4050], output[0]);
    control.scene_metronome.install(scene(0.06)).unwrap();
    let stats = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output[..1]).unwrap();
    });
    assert_eq!((stats.count_total, stats.count_current), (0, 0));
    assert_eq!(output[0], [0.03, -0.03]);
    control
        .status
        .set_metronome_settings(MetronomeSettings::new(MetronomeSound::Custom, 400));
    let stats = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    assert_eq!(
        (
            stats.count_total,
            stats.count_current,
            stats.bytes_total,
            stats.bytes_current
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(output[3998], [0.24, -0.24]);
    control.reclaim();
    control.stop();
    callback.begin_block();
    callback.render(&mut output[..256]).unwrap();
    callback.begin_block();
    callback.render(&mut output[..256]).unwrap();
    assert_eq!(&output[..256], &[[0.; 2]; 256]);
    control
        .status
        .set_metronome_settings(MetronomeSettings::default());
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    callback.render(&mut output[..128]).unwrap();
    assert_eq!(output[0], [0.16; 2]);
    control.request_shutdown();
    callback.begin_block();
    control.reclaim();
}

#[test]
fn metronome_limits_the_combined_monitor_mix_without_touching_ordinary_playback() {
    use hex_engine::playback::{MetronomeLoop, MetronomeSettings, MetronomeSound};
    use hex_project::{BeatTime, ClipCommand, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(8_000).unwrap(), 4).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(
            ClipCommand::ImportPreparedAudioTrack {
                name: "monitor".into(),
                path: "monitor.wav".into(),
                source_sample_rate: 8_000,
                source_frames: 1024,
                playback_frames: 1024,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("expected track")
    };
    let mut samples = vec![[0.5, -0.5]; 1024];
    samples[12] = [0.25, -1.25];
    let revision = Arc::new(
        hex_engine::PreparedRevision::prepare(
            editor.project(),
            &std::collections::BTreeMap::from([(
                asset,
                hex_engine::Audio::new(8_000, samples.clone()).unwrap(),
            )]),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let render = |sound, enabled, size| {
        let (mut control, mut callback) = channel(8_000).unwrap();
        control
            .publish(Playback::from_prepared(Arc::clone(&revision)))
            .unwrap();
        callback.begin_block();
        if sound == MetronomeSound::Custom {
            let mut pcm = vec![[0.; 2]; 4000];
            pcm[0] = [0.125, -0.0625];
            control
                .scene_metronome
                .install(
                    MetronomeLoop::new(
                        hex_engine::Audio::new(8000, pcm).unwrap(),
                        editor.project().tempo_map(),
                        BeatTime::ZERO,
                        BeatTime::ONE,
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        control
            .status
            .set_metronome_settings(MetronomeSettings::new(sound, 400));
        control
            .action_with_ticket(PlaybackAction::SetMetronome(enabled))
            .unwrap();
        control.command(PlaybackCommand::Play).unwrap();
        let mut output = vec![[0.; 2]; 1024];
        let mut delivered = vec![[0_f32; 2]; 1024];
        let stats = allocation_counter::measure(|| {
            for (index, (block, target)) in output
                .chunks_mut(size)
                .zip(delivered.chunks_mut(size))
                .enumerate()
            {
                callback.begin_block();
                let result = callback.render(block);
                assert!(crate::device::finish_host_chunk(
                    &mut callback,
                    target.as_flattened_mut(),
                    block,
                    2,
                    &result,
                    (index * size) as u64,
                    std::time::Instant::now()
                ));
            }
        });
        assert_eq!(
            (
                stats.count_total,
                stats.count_current,
                stats.bytes_total,
                stats.bytes_current
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(output, delivered);
        control.request_shutdown();
        callback.begin_block();
        control.reclaim();
        delivered
    };
    use MetronomeSound::{Click, Custom, KickHat, Wood};
    let ceiling = 10_f32.powf(-1. / 20.);
    assert_eq!(render(Wood, false, 127), samples);
    for sound in [Wood, Click, KickHat, Custom] {
        let frames = render(sound, true, 127);
        assert!(
            frames.iter().flatten().all(|v| v.abs() <= ceiling),
            "{sound:?} {:?}",
            frames[0]
        );
        assert!((frames[0][0] - ceiling).abs() < 2e-6);
        assert_eq!(frames, render(sound, true, 31));
        assert_eq!(frames[1023], samples[1023]);
        if sound == Custom {
            assert!((frames[0][1] + 0.75 * ceiling).abs() < 2e-6);
            assert!(frames[1][0] < 0.5 && frames[1][0] > 0.);
            assert!((frames[12][1] + ceiling).abs() < 2e-6);
        }
    }
}
