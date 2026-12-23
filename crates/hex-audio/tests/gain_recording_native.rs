//! Native adapter quantum semantics without opening a physical device.
use hex_audio::{
    gain_recording::{AbortReason, Receipt, Target},
    prepared,
};
use hex_devices::SineTable;
use hex_engine::{Audio, PlaybackCommand, PreparedRevision, playback::Playback};
use hex_project::{Command, Created, Editor, Project};
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::Ordering::Acquire},
};

fn fixture() -> (prepared::Control, prepared::Callback, Target) {
    fixture_with_mixer(false)
}

fn fixture_with_mixer(automated: bool) -> (prepared::Control, prepared::Callback, Target) {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "touch".into(),
                path: "memory.wav".into(),
                source_sample_rate: 48000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track,
            gain: 0.0,
        }))
        .unwrap();
    if automated {
        automate_mixer(&mut editor, track);
    }
    let prepared = Arc::new(
        PreparedRevision::prepare_for_gain_recording(
            editor.project(),
            &BTreeMap::from([(asset, Audio::new(48000, vec![[0.25, -0.5]; 4096]).unwrap())]),
            Arc::new(SineTable::new()),
            None,
            track,
        )
        .unwrap(),
    );
    let playback = Playback::try_from_prepared_with_session(prepared).unwrap();
    let (mut control, mut callback) = prepared::channel(48000).unwrap();
    let revision = control
        .publish(playback)
        .unwrap_or_else(|error| panic!("{}", error.reason));
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let mut output = [[9.0; 2]; 16];
    callback.render(&mut output).unwrap();
    callback.finish_gain_recording_quantum(true);
    assert_eq!(output, [[0.0; 2]; 16]);
    assert!(control.status.gain_recording_ready.load(Acquire));
    let target = Target {
        track_id: track.value(),
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: 0,
        canonical_revision: 1,
        audio_revision: revision,
        recording_epoch: 1,
        transport_epoch: control.status.transport_epoch.load(Acquire),
        gesture_serial: 1,
        sample_rate: 48000,
    };
    (control, callback, target)
}

fn automate_mixer(editor: &mut Editor, track: hex_project::TrackId) {
    use hex_project::{
        AutomationCommand, AutomationInterpolation, MixerAutomationPoint, MixerLaneTarget,
    };
    for (target, steps) in [
        (MixerLaneTarget::Balance, [(0, 0.0), (24, 1.0), (48, -1.0)]),
        (MixerLaneTarget::Mute, [(0, 0.0), (32, 1.0), (40, 0.0)]),
    ] {
        let points = steps
            .into_iter()
            .map(|(frame, value)| MixerAutomationPoint {
                beat: editor.project().tempo_map().frame_to_beat(frame).unwrap(),
                value,
                outgoing: AutomationInterpolation::Step,
            })
            .collect();
        editor
            .execute(Command::from(AutomationCommand::SetTrackMixerAutomation {
                track,
                target,
                points,
            }))
            .unwrap();
    }
}

#[test]
fn armed_gain_preserves_pan_and_mute_automation() {
    let (mut control, mut callback, target) = fixture_with_mixer(true);
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut output = [[0.0; 2]; 48];
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    for (index, frame) in output.iter().enumerate() {
        let gain = 0.8 * (index + 1) as f32 / 240.0;
        let expected = match index + 16 {
            16..24 => [0.25, -0.5],
            32..40 => [0.0, 0.0],
            48.. => [0.25, 0.0],
            _ => [0.0, -0.5],
        };
        for (sample, source) in frame.iter().zip(expected) {
            assert!(
                (sample - source * gain).abs() < 1e-6,
                "frame {}: {frame:?}",
                index + 16
            );
        }
    }
}

fn callback_scope(action: impl FnOnce()) {
    #[cfg(feature = "allocation-probe")]
    {
        let stats = allocation_counter::measure(action);
        assert_eq!(
            (
                stats.count_total,
                stats.bytes_total,
                stats.count_current,
                stats.bytes_current
            ),
            (0, 0, 0, 0),
            "{stats:?}"
        );
    }
    #[cfg(not(feature = "allocation-probe"))]
    action();
}

#[test]
fn armed_gain_and_pan_touches_remain_independent() {
    check_concurrent_touches(fixture(), [0.0, 0.0], 0);
}

#[cfg(feature = "allocation-probe")]
#[test]
fn compensated_armed_gain_and_pan_touches_remain_independent() {
    check_concurrent_touches(compensated_fixture(false), [0.25, -0.5], 7);
}

fn check_concurrent_touches(
    (mut control, mut callback, gain): (prepared::Control, prepared::Callback, Target),
    other_track: [f32; 2],
    delay: usize,
) {
    let pan = Target {
        control: hex_engine::MixerRecordingControl::Balance,
        gesture_serial: 2,
        ..gain
    };
    let mut previous = [0.0; 2];
    let mut check = |expected: [f32; 2]| {
        let mut output = [[0.0; 2]; 256];
        for block in output.chunks_mut(16) {
            callback_scope(|| {
                callback.begin_block();
                callback.render(block).unwrap();
                callback.finish_gain_recording_quantum(true);
            });
        }
        // Each gesture changes one control at a time over five milliseconds.
        for (i, frame) in output.iter().enumerate() {
            let progress = (i + 1).saturating_sub(delay).min(240) as f32 / 240.0;
            for ch in 0..2 {
                let value = previous[ch] + (expected[ch] - previous[ch]) * progress;
                assert!(
                    (frame[ch] - other_track[ch] - value).abs() < 1e-6,
                    "frame {i}, channel {ch}: {frame:?}, expected {value} before summing"
                );
            }
        }
        previous = expected;
    };
    control.gain_recording.begin(gain, 0.8).unwrap();
    check([0.2, -0.4]);
    control.gain_recording.begin(pan, 1.0).unwrap();
    check([0.0, -0.4]);
    control.gain_recording.change_for(gain, 0.4).unwrap();
    check([0.0, -0.2]);
    control.gain_recording.release_for(pan).unwrap();
    check([0.1, -0.2]);
    control.gain_recording.release_for(gain).unwrap();
    check([0.0, 0.0]);
}

#[test]
fn unchanged_touch_input_survives_multiple_callback_quantums() {
    let (mut control, mut callback, target) = fixture();
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut output = [[0.0; 2]; 16];
    for block in 0..4 {
        callback_scope(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_gain_recording_quantum(true);
        });
        for (index, frame) in output.iter().enumerate() {
            let gain = 0.8 * (block * 16 + index + 1) as f32 / 240.0;
            assert!((frame[0] - 0.25 * gain).abs() < 1e-6);
            assert!((frame[1] + 0.5 * gain).abs() < 1e-6);
        }
    }
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Applied { gain: 0.8, .. })
    ));
    assert!(control.gain_recording.try_receipt().is_none());
    control.gain_recording.change(0.4).unwrap();
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    let start = 0.8 * 64.0 / 240.0;
    for (index, frame) in output.iter().enumerate() {
        let gain = start + (0.4 - start) * (index + 1) as f32 / 240.0;
        assert!((frame[0] - 0.25 * gain).abs() < 1e-6);
    }
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Applied { gain: 0.4, .. })
    ));
    control.gain_recording.release().unwrap();
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert!(control.gain_recording.try_receipt().is_none());
    for _ in 0..14 {
        callback_scope(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_gain_recording_quantum(true);
        });
    }
    assert_eq!(output[15], [0.0; 2]);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Finished { .. })
    ));
}

#[test]
fn touch_recording_rapid_retarget_and_release_are_click_free() {
    let (mut control, mut callback, target) = fixture();
    let mut captured = Vec::new();
    control.gain_recording.begin(target, 0.8).unwrap();
    for operation in 0..3 {
        if operation == 1 {
            control.gain_recording.change(0.2).unwrap();
        } else if operation == 2 {
            control.gain_recording.release().unwrap();
        }
        let mut output = [[0.0; 2]; 16];
        callback_scope(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_gain_recording_quantum(true);
        });
        captured.extend(output);
    }
    assert!(captured.iter().flatten().any(|sample| sample.abs() > 1e-5));
    let mut previous = [0.0_f32; 2];
    for (index, frame) in captured.iter().enumerate() {
        for channel in 0..2 {
            assert!(
                (frame[channel] - previous[channel]).abs() < 0.005,
                "frame {index}, channel {channel}: {} -> {}",
                previous[channel],
                frame[channel]
            );
        }
        previous = *frame;
    }
}

#[test]
fn delivered_touch_quantums_record_absolute_gain_and_release_returns_to_saved_read() {
    let (mut control, mut callback, target) = fixture();
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut output = [[9.0; 2]; 16];
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
    });
    for (index, frame) in output.iter().enumerate() {
        let gain = 0.8 * (index + 1) as f32 / 240.0;
        assert!((frame[0] - 0.25 * gain).abs() < 1e-6);
    }
    assert!(
        control.gain_recording.try_receipt().is_none(),
        "rendering alone never acknowledges sink delivery"
    );
    callback_scope(|| callback.finish_gain_recording_quantum(true));
    assert!(
        matches!(control.gain_recording.try_receipt(), Some(Receipt::Applied {
        target: actual, gain: 0.8, performance_frame: 16, content_frame: 16, loop_pass: 0, ..
    }) if actual == target)
    );
    control.gain_recording.release().unwrap();
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert!(control.gain_recording.try_receipt().is_none());
    for _ in 0..14 {
        callback_scope(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_gain_recording_quantum(true);
        });
    }
    assert_eq!(output[15], [0.0; 2]);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Finished {
            performance_frame: 32,
            content_frame: 32,
            ..
        })
    ));
    assert!(control.gain_recording.target().is_none());
}

#[test]
fn failed_sink_discards_take_and_priority_stop_works_with_a_full_transport_queue() {
    let (mut control, mut callback, target) = fixture();
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut output = [[0.0; 2]; 16];
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(false);
    });
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::OutputFailed,
            ..
        })
    ));
    let next = Target {
        gesture_serial: 2,
        ..target
    };
    control.gain_recording.begin(next, 0.5).unwrap();
    for _ in 0..32 {
        control.command(PlaybackCommand::Play).unwrap();
    }
    assert!(control.command(PlaybackCommand::Play).is_err());
    control.stop();
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert_eq!(output, [[0.0; 2]; 16]);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Superseded { .. })
    ));
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Aborted {
            reason: AbortReason::TransportChanged,
            ..
        })
    ));
    assert!(control.gain_recording.try_receipt().is_none());
    assert!(!control.status.gain_recording_fault.load(Acquire));
}

#[cfg(feature = "allocation-probe")]
#[path = "../../hex-engine/examples/support/latency_fixture.rs"]
mod latency_fixture;

#[cfg(feature = "allocation-probe")]
#[test]
fn compensated_touch_waits_for_the_main_sample_and_preserves_release_to_read() {
    for automated in [false, true] {
        check_compensated_touch(automated);
    }
}

#[cfg(feature = "allocation-probe")]
fn compensated_fixture(automated: bool) -> (prepared::Control, prepared::Callback, Target) {
    use hex_lattice::{NativeDeviceDefinition, NativeDeviceRegistry, NativeInstrumentRegistry};
    use hex_lattice_contract::NativeDeviceMetadata;
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let mut media = BTreeMap::new();
    let mut tracks = Vec::new();
    for delayed in [false, true] {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(
                hex_project::ClipCommand::ImportPreparedAudioTrack {
                    name: "compensated touch".into(),
                    path: "memory.wav".into(),
                    source_sample_rate: 48000,
                    source_frames: 4096,
                    playback_frames: 4096,
                    conversion_version: hex_project::IDENTITY_CONVERSION,
                },
            ))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_project::default_instrument_state().unwrap(),
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::RemoveInstrument { track },
            ))
            .unwrap();
        if delayed {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: latency_fixture::Definition.default_state().unwrap(),
                }))
                .unwrap();
        } else {
            editor
                .execute(Command::from(hex_project::TrackCommand::Gain {
                    track,
                    gain: 0.0,
                }))
                .unwrap();
        }
        media.insert(asset, Audio::new(48000, vec![[0.25, -0.5]; 4096]).unwrap());
        tracks.push(track);
    }
    if automated {
        automate_mixer(&mut editor, tracks[0]);
    }
    let definitions: [&dyn NativeDeviceDefinition; 1] = [&latency_fixture::Definition];
    let effects = NativeDeviceRegistry::new(&definitions).unwrap();
    let instruments = NativeInstrumentRegistry::new(&[]).unwrap();
    let revision = PreparedRevision::prepare_with_test_registries(
        editor.project(),
        &media,
        Arc::new(SineTable::new()),
        None,
        &effects,
        &instruments,
    )
    .unwrap()
    .with_test_gain_recording(editor.project(), tracks[0])
    .unwrap();
    let playback = Playback::try_from_prepared_with_session(Arc::new(revision)).unwrap();
    let (mut control, mut callback) = prepared::channel(48000).unwrap();
    let audio_revision = control
        .publish(playback)
        .unwrap_or_else(|error| panic!("{}", error.reason));
    control.command(PlaybackCommand::Play).unwrap();
    callback.begin_block();
    let mut warmup = [[0.0; 2]; 16];
    callback.render(&mut warmup).unwrap();
    callback.finish_gain_recording_quantum(true);
    assert_eq!(warmup[15], [0.25, -0.5]);
    let target = Target {
        track_id: tracks[0].value(),
        control: hex_engine::MixerRecordingControl::Gain,
        project_generation: 0,
        canonical_revision: 1,
        audio_revision,
        recording_epoch: 1,
        transport_epoch: control.status.transport_epoch.load(Acquire),
        gesture_serial: 1,
        sample_rate: 48000,
    };
    (control, callback, target)
}

#[cfg(feature = "allocation-probe")]
fn check_compensated_touch(automated: bool) {
    let (mut control, mut callback, target) = compensated_fixture(automated);
    control.gain_recording.begin(target, 0.8).unwrap();
    let mut output = [[0.0; 2]; 4];
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert_eq!(output, [[0.25, -0.5]; 4]);
    assert!(control.gain_recording.try_receipt().is_none());
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert_eq!(&output[..3], &[[0.25, -0.5]; 3]);
    let first_gain = 0.8 / 240.0;
    assert!((output[3][0] - (0.25 + 0.25 * first_gain)).abs() < 1e-6);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Applied {
            performance_frame: 16,
            content_frame: 16,
            gain: 0.8,
            ..
        })
    ));
    control.gain_recording.release().unwrap();
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    assert!(output.iter().all(|frame| frame[0] > 0.25));
    assert!(control.gain_recording.try_receipt().is_none());
    callback_scope(|| {
        callback.begin_block();
        callback.render(&mut output).unwrap();
        callback.finish_gain_recording_quantum(true);
    });
    if automated {
        // Seven frames of latency put the pan change at output frame 31.
        assert!(output[..3].iter().all(|frame| frame[0] > 0.25));
        assert_eq!(output[3][0], 0.25);
        assert!(output[3][1] < -0.5);
    } else {
        assert!(output.iter().all(|frame| frame[0] > 0.25));
    }
    assert!(control.gain_recording.try_receipt().is_none());
    for _ in 0..60 {
        callback_scope(|| {
            callback.begin_block();
            callback.render(&mut output).unwrap();
            callback.finish_gain_recording_quantum(true);
        });
    }
    assert_eq!(output[3], [0.25, -0.5]);
    assert!(matches!(
        control.gain_recording.try_receipt(),
        Some(Receipt::Finished {
            performance_frame: 24,
            content_frame: 24,
            ..
        })
    ));
    assert!(control.gain_recording.target().is_none());
}

#[test]
fn unarmed_mixer_gain_balance_and_send_capture_make_zero_callback_allocations() {
    let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "unarmed".into(),
                path: "memory/tone.wav".into(),
                source_sample_rate: 48000,
                source_frames: 4096,
                playback_frames: 4096,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("import")
    };
    let Created::ReturnTrack(ret) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "ret".into(),
        }))
        .unwrap()
    else {
        panic!("return")
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::Gain {
            track,
            gain: 0.5,
        }))
        .unwrap();
    let media = BTreeMap::from([(asset, Audio::new(48000, vec![[0.5, 0.5]; 4096]).unwrap())]);
    // Ordinary preparation without arm_gain_recording!
    let prepared = Arc::new(
        PreparedRevision::prepare(editor.project(), &media, Arc::new(SineTable::new()), None)
            .unwrap(),
    );
    let (mut control, mut callback) = prepared::channel(48000).unwrap();
    let audio_revision = control
        .publish(Playback::try_from_prepared_with_session(prepared).unwrap())
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    let mut warmup = [[0.0; 2]; 16];
    callback.begin_block();
    callback.render(&mut warmup).unwrap();
    callback.finish_gain_recording_quantum(true);
    assert!(!control.status.gain_recording_ready.load(Acquire));

    for (serial, (control_kind, value, check_output)) in [
        (
            hex_engine::MixerRecordingControl::Gain,
            1.0_f32,
            Box::new(|frame: [f32; 2]| (frame[0] - 0.5).abs() < 1e-4)
                as Box<dyn Fn([f32; 2]) -> bool>,
        ),
        (
            hex_engine::MixerRecordingControl::Balance,
            1.0_f32,
            Box::new(|frame: [f32; 2]| frame[0].abs() < 1e-4 && (frame[1] - 0.25).abs() < 1e-4),
        ),
        (
            hex_engine::MixerRecordingControl::Send(ret.value()),
            1.0_f32,
            Box::new(|frame: [f32; 2]| (frame[0] - 0.5).abs() < 1e-4),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let target = Target {
            track_id: track.value(),
            control: control_kind,
            project_generation: 0,
            canonical_revision: 1,
            audio_revision,
            recording_epoch: 1,
            transport_epoch: control.status.transport_epoch.load(Acquire),
            gesture_serial: (serial + 1) as u64,
            sample_rate: 48000,
        };
        control.gain_recording.begin(target, value).unwrap();
        let mut out = [[0.0; 2]; 16];
        for _ in 0..17 {
            callback_scope(|| {
                callback.begin_block();
                callback.render(&mut out).unwrap();
                callback.finish_gain_recording_quantum(true);
            });
        }
        assert!(
            check_output(out[15]),
            "unexpected output for {control_kind:?}: {:?}",
            out[15]
        );
        assert!(matches!(
            control.gain_recording.try_receipt(),
            Some(Receipt::Applied { gain, .. }) if (gain - value).abs() < 1e-6
        ));
        control.gain_recording.release().unwrap();
        for _ in 0..18 {
            callback_scope(|| {
                callback.begin_block();
                callback.render(&mut out).unwrap();
                callback.finish_gain_recording_quantum(true);
            });
        }
        assert!(matches!(
            control.gain_recording.try_receipt(),
            Some(Receipt::Finished { .. })
        ));
        assert!(
            (out[15][0] - 0.25).abs() < 1e-4,
            "rejoin failed for {control_kind:?}: {:?}",
            out[15]
        );
    }
}
