//! Resident graph-edit oracle with two dry feeds and a shared Return.
use super::*;

#[test]
fn removing_plain_arrangement_track_fades_the_feed_and_keeps_shared_return_history() {
    shared_return_survives_track_removal(false, false, false);
}

#[test]
fn removing_compensated_arrangement_track_drains_the_feed_into_the_shared_return() {
    shared_return_survives_track_removal(true, false, false);
}

#[test]
fn removing_session_audio_track_fades_the_feed_and_keeps_shared_return_history() {
    shared_return_survives_track_removal(false, true, false);
}

#[test]
fn removing_compensated_session_audio_track_drains_the_feed_into_the_shared_return() {
    shared_return_survives_track_removal(true, true, false);
}

#[test]
fn removing_track_with_delay_cuts_its_feedback_and_keeps_the_shared_return() {
    shared_return_survives_track_removal(false, false, true);
}

#[test]
fn removing_compensated_track_with_effects_keeps_the_surviving_mix_continuous() {
    shared_return_survives_track_removal(true, false, true);
}

#[test]
fn removing_compensated_session_track_with_effects_keeps_the_surviving_mix_continuous() {
    shared_return_survives_track_removal(true, true, true);
}

fn shared_return_survives_track_removal(compensated: bool, session: bool, track_delay: bool) {
    use hex_devices::delay::{
        DEFINITION, DRY_WET, FEEDBACK, FILTER, HIGH_QUALITY, LEFT_SYNC, TIME,
    };

    const FRAMES: usize = 2_048;
    const CUT: usize = 512;
    const FADE: usize = RATE.div_ceil(200) as usize;
    const ECHO_FRAMES: usize = (RATE / 100) as usize;
    let feeds = [[0.25, -0.125], [0.125, -0.25]];
    let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
    let Created::ReturnTrack(bus) = editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "delay".into(),
        }))
        .unwrap()
    else {
        panic!("return");
    };
    let mut echo = DEFINITION.default_state().unwrap();
    for parameter in [LEFT_SYNC, FILTER, HIGH_QUALITY] {
        echo = DEFINITION
            .patch_parameter(&echo, parameter, ParameterValue::Bool(false))
            .unwrap();
    }
    for (parameter, value) in [(TIME, 10.0), (FEEDBACK, 0.5), (DRY_WET, 1.0)] {
        echo = DEFINITION
            .patch_parameter(&echo, parameter, ParameterValue::Float(value))
            .unwrap();
    }
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertReturnDevice {
                return_track: bus,
                before: None,
                state: echo,
            },
        ))
        .unwrap();
    let mut media = BTreeMap::new();
    let mut import = |name: &str, sample: Frame| {
        let Created::Imported { track, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("{name}.wav").into(),
                sample_rate: RATE,
                frames: FRAMES as u64,
            }))
            .unwrap()
        else {
            panic!("audio import");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::SetReturnSend {
                track,
                return_track: bus,
                gain: 0.5,
            }))
            .unwrap();
        media.insert(
            asset,
            hex_engine::Audio::new(RATE, vec![sample; FRAMES]).unwrap(),
        );
        (track, asset)
    };
    let (removed, asset) = import("removed", feeds[0]);
    let (kept, _) = import("kept", feeds[1]);
    let mut departing_pcm = vec![feeds[0]; FRAMES];
    let removed_delay = track_delay.then(|| {
        if compensated {
            editor
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track: removed,
                    before: None,
                    state: hex_devices::utility::UTILITY_DEFINITION
                        .default_state()
                        .unwrap(),
                }))
                .unwrap();
        }
        // Input stops at the cut. The departing Delay still has a live echo.
        departing_pcm[CUT..].fill([0.0; 2]);
        media.insert(
            asset,
            hex_engine::Audio::new(RATE, departing_pcm.clone()).unwrap(),
        );
        let Created::Device(device) = editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: removed,
                before: None,
                state: feedback_delay(10.0),
            }))
            .unwrap()
        else {
            panic!("departing delay");
        };
        device
    });
    let session_clip = session.then(|| {
        let clip = editor.project().track(removed).unwrap().clips()[0].id();
        editor
            .execute(Command::from(hex_project::ClipCommand::RemoveClip(clip)))
            .unwrap();
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track: removed,
                    scene,
                    name: "removed".into(),
                    asset,
                    source_start: 0,
                    source_end: FRAMES as u64,
                },
            ))
            .unwrap()
        else {
            panic!("session clip");
        };
        clip
    });
    let latency = if compensated {
        use hex_devices::limiter::{DEFINITION, parameter::LOOKAHEAD};

        let limiter = DEFINITION
            .patch_parameter(
                &DEFINITION.default_state().unwrap(),
                LOOKAHEAD,
                ParameterValue::Choice(0),
            )
            .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: kept,
                before: None,
                state: limiter,
            }))
            .unwrap();
        DELAY
    } else {
        0
    };
    // The fader must complete its last (zero) frame, and the ring must emit
    // the previous (nonzero) frame before the successor can take over.
    let prefix = FADE + latency.saturating_sub(1);
    let table = Arc::new(hex_devices::SineTable::new());
    let prepare = |project: &Project, media: &BTreeMap<_, _>| {
        Arc::new(
            hex_engine::PreparedRevision::prepare(project, media, Arc::clone(&table), None)
                .unwrap(),
        )
    };
    let before = prepare(editor.project(), &media);
    assert_eq!(before.arrangement().main_latency_frames() as usize, latency);

    // Bake the departing track's post-device PCM independently, then shape
    // its fader. The shared Return remains a real processor in the oracle.
    let mut reference_editor = Editor::new(editor.project().clone(), 8).unwrap();
    let mut filtered = departing_pcm.clone();
    if let Some(delay) = removed_delay {
        let (mut isolated, track, prepare) = resident_input(departing_pcm);
        isolated
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: feedback_delay(10.0),
            }))
            .unwrap();
        let mut playback =
            Playback::try_from_prepared_with_session(prepare(isolated.project())).unwrap();
        playback.apply(PlaybackCommand::Play);
        playback.render(&mut filtered).unwrap();
        assert!(
            filtered[CUT + FADE..CUT + FADE + BLOCK]
                .iter()
                .any(|frame| { frame[0].abs() > 0.01 })
        );
        reference_editor
            .execute(Command::from(hex_project::DeviceCommand::RemoveDevice(
                delay,
            )))
            .unwrap();
    }
    for (position, frame) in filtered[CUT..].iter_mut().enumerate() {
        let gain = FADE.saturating_sub(position + 1) as f32 / FADE as f32;
        frame.iter_mut().for_each(|sample| *sample *= gain);
    }
    let mut reference_media = media.clone();
    reference_media.insert(asset, hex_engine::Audio::new(RATE, filtered).unwrap());
    let reference = prepare(reference_editor.project(), &reference_media);
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            removed,
        )))
        .unwrap();
    let after = prepare(editor.project(), &media);
    assert_eq!(after.arrangement().main_latency_frames() as usize, latency);
    let oracle = |revision, launch| {
        let mut playback = Playback::try_from_prepared_with_session(revision).unwrap();
        if let Some(clip) = session_clip.filter(|_| launch) {
            // The successor has no departing clip. Only the independent old
            // graph oracle launches it and retains its Return history.
            playback
                .try_apply_action(PlaybackAction::Session(
                    SessionPlaybackCommand::LaunchClip {
                        clip,
                        quantization: LaunchQuantization::Immediate,
                    },
                ))
                .unwrap();
        }
        playback.apply(PlaybackCommand::Play);
        let mut pcm = vec![[0.0; 2]; FRAMES];
        playback.render(&mut pcm).unwrap();
        pcm
    };
    let expected = oracle(reference, true);
    let without_old_feed = oracle(Arc::clone(&after), false);
    assert!(
        expected[CUT + prefix..CUT + prefix + BLOCK]
            .iter()
            .zip(&without_old_feed[CUT + prefix..])
            .any(|(kept, fresh)| (kept[0] - fresh[0]).abs() > 0.01)
    );

    for partition in [1, BLOCK] {
        let (control, mut callback, source, receipt) =
            begin_track_removal(Arc::clone(&before), Arc::clone(&after), session_clip, CUT);
        let mut pcm = vec![[0.0; 2]; prefix + ECHO_FRAMES + BLOCK];
        for chunk in pcm[..prefix].chunks_mut(partition) {
            measured_render(&mut callback, chunk);
            assert_eq!(receipt.state(), PublicationReceiptState::Pending);
            assert_eq!(control.status.recording_source(), Some(source));
        }
        for chunk in pcm[prefix..].chunks_mut(BLOCK) {
            measured_render(&mut callback, chunk);
            assert_eq!(receipt.state(), PublicationReceiptState::Installed);
        }
        let active = control.status.recording_source().unwrap();
        assert_eq!(active.audio_revision, receipt.revision());
        assert_eq!(active.output_identity, source.output_identity);
        assert_eq!(
            control.status.position.load(Acquire),
            (CUT + pcm.len()) as u64
        );
        for (frame, (actual, expected)) in pcm.iter().zip(&expected[CUT..]).enumerate() {
            assert!(
                (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
                "partition {partition}, frame {frame}: {actual:?} vs {expected:?}"
            );
        }
    }
}

fn begin_track_removal(
    old: Arc<hex_engine::PreparedRevision>,
    next: Arc<hex_engine::PreparedRevision>,
    session_clip: Option<hex_project::ClipId>,
    position: usize,
) -> (
    Control,
    Callback,
    AppliedAudioSource,
    CancellablePublicationReceipt,
) {
    let Some(clip) = session_clip else {
        return begin_insert_with_pending_track(old, next, None, position);
    };
    let context = hex_engine::AudioSourceContext {
        project_generation: 5,
        editor_revision: 7,
    };
    let (mut control, mut callback) = channel(RATE).unwrap();
    let mut playback = Playback::try_from_prepared_with_session(old).unwrap();
    playback
        .try_apply_action(PlaybackAction::Session(
            SessionPlaybackCommand::LaunchClip {
                clip,
                quantization: LaunchQuantization::Immediate,
            },
        ))
        .unwrap();
    control
        .publish_unaccounted_pcm_obligation(
            playback,
            PublicationPolicy::InstallFreshRuntime,
            context.project_generation,
            true,
            false,
            Some(context),
        )
        .unwrap();
    control.command(PlaybackCommand::Play).unwrap();
    measured_render(&mut callback, &mut vec![[0.0; 2]; position]);
    let predecessor = control.status.recording_source().unwrap();
    let fence = control.capture_fresh_runtime_fence().unwrap();
    let revision = control
        .publish_unaccounted_pcm_obligation(
            Playback::try_from_prepared_with_session(next).unwrap(),
            PublicationPolicy::DeviceInsert { predecessor, fence },
            context.project_generation,
            true,
            false,
            Some(hex_engine::AudioSourceContext {
                editor_revision: 8,
                ..context
            }),
        )
        .unwrap();
    let receipt = control.fresh_runtime_receipt(revision).unwrap();
    (control, callback, predecessor, receipt)
}

#[test]
fn an_aborted_track_removal_restores_its_running_fader() {
    aborted_track_removal(false);
}

#[test]
fn an_aborted_session_audio_track_removal_restores_its_running_fader() {
    aborted_track_removal(true);
}

fn aborted_track_removal(session: bool) {
    const FADE: usize = RATE.div_ceil(200) as usize;
    let (mut editor, removed, prepare) = resident_input(vec![SIGNAL; 2048]);
    let session_clip = session.then(|| {
        let clip = editor.project().track(removed).unwrap().clips()[0].id();
        let asset = editor.project().assets().next().unwrap().id();
        editor
            .execute(Command::from(hex_project::ClipCommand::RemoveClip(clip)))
            .unwrap();
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene");
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track: removed,
                    scene,
                    name: "removed".into(),
                    asset,
                    source_start: 0,
                    source_end: 2048,
                },
            ))
            .unwrap()
        else {
            panic!("session clip");
        };
        clip
    });
    let old = prepare(editor.project());
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            removed,
        )))
        .unwrap();
    let next = prepare(editor.project());
    for stop in [false, true] {
        let (control, mut callback, source, receipt) =
            begin_track_removal(Arc::clone(&old), Arc::clone(&next), session_clip, 384);
        let mut prefix = [[0.0; 2]; 32];
        measured_render(&mut callback, &mut prefix);
        assert_eq!(receipt.state(), PublicationReceiptState::Pending);
        assert!(prefix[0][0] < SIGNAL[0] && prefix[31][0] < prefix[0][0]);
        let mut resumed = [[0.0; 2]; FADE];
        let expected = if stop {
            control.stop();
            measured_render(&mut callback, &mut resumed);
            assert_eq!(resumed, [[0.0; 2]; FADE]);
            assert_eq!(control.status.position.load(Acquire), 0);
            let mut control = control;
            control.command(PlaybackCommand::Play).unwrap();
            measured_render(&mut callback, &mut resumed);
            PublicationReceiptState::Refused(PlaybackHandoffRejection::RuntimeFenceChanged)
        } else {
            assert_eq!(receipt.cancel(), FreshRuntimeCancellationResult::Cancelled);
            measured_render(&mut callback, &mut resumed);
            assert!(resumed[0][0] > prefix[31][0]);
            assert_eq!(control.status.recording_source(), Some(source));
            PublicationReceiptState::Cancelled
        };
        assert_eq!(resumed[FADE - 1], SIGNAL);
        assert_eq!(receipt.state(), expected);
    }
}

#[test]
fn removing_compensated_audio_track_drains_its_faded_pcm_before_installing() {
    use hex_devices::limiter::{DEFINITION, parameter::LOOKAHEAD};

    const FRAMES: usize = 2_048;
    const CUT: usize = 512;
    const FADE: usize = RATE.div_ceil(200) as usize;
    const PREFIX: usize = FADE + DELAY - 1;
    let survivor_pcm: Vec<_> = (0..FRAMES)
        .map(|i| [0.125 + i as f32 / 65_536.0, -0.125])
        .collect();
    let (mut editor, survivor, _) = resident_input(survivor_pcm.clone());
    let original = editor.project().assets().next().unwrap().id();
    let limiter = DEFINITION
        .patch_parameter(
            &DEFINITION.default_state().unwrap(),
            LOOKAHEAD,
            ParameterValue::Choice(0),
        )
        .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: survivor,
            before: None,
            state: limiter,
        }))
        .unwrap();
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "removed".into(),
            path: "removed.wav".into(),
            sample_rate: RATE,
            frames: FRAMES as u64,
        }))
        .unwrap()
    else {
        panic!("added audio track");
    };
    let table = Arc::new(hex_devices::SineTable::new());
    let prepare = |project: &Project, departing: Vec<Frame>| {
        let media = BTreeMap::from([
            (
                original,
                hex_engine::Audio::new(RATE, survivor_pcm.clone()).unwrap(),
            ),
            (asset, hex_engine::Audio::new(RATE, departing).unwrap()),
        ]);
        Arc::new(
            hex_engine::PreparedRevision::prepare(project, &media, Arc::clone(&table), None)
                .unwrap(),
        )
    };
    let old = prepare(editor.project(), vec![SIGNAL; FRAMES]);
    assert_eq!(old.arrangement().main_latency_frames() as usize, DELAY);

    // Independent timeline: write the fade into the departing clip before
    // compensation, then keep the entire old graph to render its delay ring.
    let mut faded = vec![SIGNAL; FRAMES];
    for (offset, frame) in faded[CUT..].iter_mut().enumerate() {
        let gain = FADE.saturating_sub(offset + 1) as f32 / FADE as f32;
        *frame = [SIGNAL[0] * gain, SIGNAL[1] * gain];
    }
    let reference = prepare(editor.project(), faded);
    let mut oracle = Playback::try_from_prepared_with_session(reference).unwrap();
    oracle.apply(PlaybackCommand::Play);
    let mut expected = [[0.0; 2]; CUT + PREFIX + BLOCK];
    oracle.render(&mut expected).unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(track)))
        .unwrap();
    let next = prepare(editor.project(), vec![SIGNAL; FRAMES]);
    assert_eq!(next.arrangement().main_latency_frames() as usize, DELAY);

    for partition in [1, BLOCK] {
        let (control, mut callback, source, receipt) =
            begin_insert_with_pending_track(Arc::clone(&old), Arc::clone(&next), None, CUT);
        let mut pcm = [[0.0; 2]; PREFIX + BLOCK];
        // The fader can be at zero while the 72-frame alignment ring still
        // contains the last samples of the ramp. Keep the exact predecessor.
        for chunk in pcm[..PREFIX].chunks_mut(partition) {
            measured_render(&mut callback, chunk);
            assert_eq!(receipt.state(), PublicationReceiptState::Pending);
            assert_eq!(control.status.recording_source(), Some(source));
        }
        measured_render(&mut callback, &mut pcm[PREFIX..]);
        let installed = control.status.recording_source().unwrap();
        assert_eq!(receipt.state(), PublicationReceiptState::Installed);
        assert_eq!(installed.audio_revision, receipt.revision());
        assert_eq!(installed.output_identity, source.output_identity);
        assert_eq!(
            control.status.position.load(Acquire),
            (CUT + pcm.len()) as u64
        );
        for (frame, (actual, expected)) in pcm.iter().zip(&expected[CUT..]).enumerate() {
            assert!(
                (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
                "partition {partition}, frame {frame}: {actual:?} vs {expected:?}"
            );
        }
    }

    let mut unchanged = Playback::try_from_prepared_with_session(Arc::clone(&old)).unwrap();
    unchanged.apply(PlaybackCommand::Play);
    let mut original_pcm = [[0.0; 2]; CUT + FADE + PREFIX + 2];
    unchanged.render(&mut original_pcm).unwrap();
    let (control, mut callback, source, receipt) =
        begin_insert_with_pending_track(old, next, None, CUT);
    measured_render(&mut callback, &mut [[0.0; 2]; FADE]);
    assert_eq!(receipt.state(), PublicationReceiptState::Pending);
    assert_eq!(receipt.cancel(), FreshRuntimeCancellationResult::Cancelled);
    let mut resumed = [[0.0; 2]; PREFIX + 2];
    measured_render(&mut callback, &mut resumed);
    assert_eq!(receipt.state(), PublicationReceiptState::Cancelled);
    assert_eq!(control.status.recording_source(), Some(source));
    assert_eq!(
        control.status.position.load(Acquire),
        (CUT + FADE + resumed.len()) as u64
    );
    for (frame, (actual, expected)) in resumed[..DELAY]
        .iter()
        .zip(&expected[CUT + FADE..])
        .enumerate()
    {
        assert!(
            (actual[0] - expected[0]).abs() < 1e-6 && (actual[1] - expected[1]).abs() < 1e-6,
            "cancelled alignment ring at frame {frame}: {actual:?} vs {expected:?}"
        );
    }
    assert_eq!(resumed.last(), original_pcm.last());
}

#[test]
fn removing_the_slowest_track_keeps_buffered_audio_in_order_until_stop() {
    use hex_devices::limiter::{DEFINITION, parameter::LOOKAHEAD};

    const CUT: usize = 512;
    const FADE: usize = RATE.div_ceil(200) as usize;
    const FRAMES: usize = 2048;
    for sounding in [false, true] {
        let mut editor = Editor::new(Project::new(RATE).unwrap(), 8).unwrap();
        let mut media = BTreeMap::new();
        let mut import = |name: &str, pcm: Vec<Frame>| {
            let Created::Imported { track, asset, .. } = editor
                .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                    name: name.into(),
                    path: format!("{name}.wav").into(),
                    sample_rate: RATE,
                    frames: FRAMES as u64,
                }))
                .unwrap()
            else {
                panic!("audio track");
            };
            media.insert(asset, hex_engine::Audio::new(RATE, pcm).unwrap());
            track
        };
        // Distinct samples on the left expose even a one-frame slip. The
        // right channel isolates the departing track's post-device fade.
        import(
            "ramp",
            (0..FRAMES)
                .map(|i| [0.125 + i as f32 / 65536.0, 0.0])
                .collect(),
        );
        let removed = if sounding {
            let track = import("limited", vec![[0.0, 0.125]; FRAMES]);
            import("bed", vec![[0.0625, 0.0]; FRAMES]);
            track
        } else {
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: "empty".into(),
                }))
                .unwrap()
            else {
                panic!("empty track");
            };
            track
        };
        let limiter = DEFINITION
            .patch_parameter(
                &DEFINITION.default_state().unwrap(),
                LOOKAHEAD,
                ParameterValue::Choice(0),
            )
            .unwrap();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: removed,
                before: None,
                state: limiter,
            }))
            .unwrap();
        let table = Arc::new(hex_devices::SineTable::new());
        let prepare = |project: &Project| {
            Arc::new(
                hex_engine::PreparedRevision::prepare(project, &media, Arc::clone(&table), None)
                    .unwrap(),
            )
        };
        let old = prepare(editor.project());
        assert_eq!(old.arrangement().main_latency_frames() as usize, DELAY);
        editor
            .execute(Command::from(hex_project::TrackCommand::RemoveTracks(
                vec![removed],
            )))
            .unwrap();
        let next = prepare(editor.project());
        assert_eq!(next.arrangement().main_latency_frames(), 0);

        let mut reference = Playback::try_from_prepared_with_session(Arc::clone(&old)).unwrap();
        reference.apply(PlaybackCommand::Play);
        let mut expected = [[0.0; 2]; CUT + FADE + BLOCK * 2];
        reference.render(&mut expected).unwrap();
        assert!(expected[CUT][0] > 0.0);
        assert_eq!(expected[CUT][1] > 0.0, sounding);
        for partition in [1, 128, BLOCK] {
            let (control, mut callback, source, receipt) =
                begin_insert_with_pending_track(Arc::clone(&old), Arc::clone(&next), None, CUT);
            let mut actual = [[0.0; 2]; FADE + BLOCK * 2];
            for block in actual.chunks_mut(partition) {
                measured_render(&mut callback, block);
            }
            assert_eq!(receipt.state(), PublicationReceiptState::Installed);
            assert_eq!(
                control.status.recording_source().unwrap().output_identity,
                source.output_identity
            );
            assert_eq!(
                control.status.position.load(Acquire),
                (CUT + actual.len()) as u64
            );
            for (i, frame) in actual.iter().enumerate() {
                let [left, right] = expected[CUT + i];
                let gain = FADE.saturating_sub(i + 1) as f32 / FADE as f32;
                assert_eq!(frame[0], left, "frame {i}, block {partition}");
                assert!(
                    (frame[1] - right * gain).abs() < 1e-6,
                    "frame {i}, block {partition}: {frame:?}"
                );
            }
            let latency = |callback: &Callback| {
                callback
                    .custody
                    .active()
                    .and_then(ActivePublication::current)
                    .and_then(|active| active.playback.main_output_latency_frames())
            };
            assert_eq!(latency(&callback), Some(DELAY as u32));
            control.stop();
            measured_render(&mut callback, &mut actual[..1]);
            assert_eq!(latency(&callback), Some(0));
        }

        // Cancelling during the fade must leave the donor's rings intact.
        let (control, mut callback, source, receipt) =
            begin_insert_with_pending_track(old, next, None, CUT);
        let mut block = [[0.0; 2]; FADE / 2 + BLOCK];
        measured_render(&mut callback, &mut block[..FADE / 2]);
        assert_eq!(receipt.state(), PublicationReceiptState::Pending);
        assert_eq!(receipt.cancel(), FreshRuntimeCancellationResult::Cancelled);
        measured_render(&mut callback, &mut block[FADE / 2..]);
        assert_eq!(receipt.state(), PublicationReceiptState::Cancelled);
        assert_eq!(control.status.recording_source(), Some(source));
        for (frame, reference) in block.iter().zip(&expected[CUT..]) {
            assert_eq!(frame[0], reference[0]);
        }
        assert_eq!(block.last(), expected.get(CUT + block.len() - 1));
    }
}

fn measured_render(callback: &mut Callback, output: &mut [Frame]) {
    let stats = allocation_counter::measure(|| {
        callback.begin_block();
        callback.render(output).unwrap();
    });
    assert_eq!(
        (
            stats.count_total,
            stats.bytes_total,
            stats.count_current,
            stats.bytes_current
        ),
        (0, 0, 0, 0)
    );
}
