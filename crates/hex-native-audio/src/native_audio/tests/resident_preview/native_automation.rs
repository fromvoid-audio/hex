//! Native instrument capture through the real Session and Main output.
use super::*;

#[test]
fn native_vector_recorded_touch_adopts_and_replays_the_actual_delivered_frames() {
    verify_native_vector_take(false);
}

#[test]
fn native_vector_recorded_touch_replays_through_a_source_effect() {
    verify_native_vector_take(true);
}

fn verify_native_vector_take(with_source_effect: bool) {
    use hex_audio::native_parameter_input::{Receipt, Target};
    use hex_engine::{NativeDeviceClass, NativeTransientValue};
    use hex_project::{
        AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, Command, Created,
        DeviceAutomationTarget, TrackDeviceSlot,
    };
    use hex_session::device_gesture::{ParameterId, ParameterValue};
    use hex_session::service::{
        DeviceAutomationTakeAction as Action, DeviceAutomationTakeProgress as Progress,
        DeviceAutomationTakeScope,
    };
    use hex_storage::automation_draft::DraftProvenance;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_recovery(8192, files.0.join("vector.hex-journal"));
    h.next();
    let mut applied = h.applied(0).0;
    let receiver = with_source_effect.then(|| {
        let wave = files.constant_wav("vector-local.wav", 48_000, 8192, &[8192, -4096]);
        let imported = h.run(Request::Import(wave));
        applied = h.applied(applied).0;
        imported.state.project.tracks()[0].id()
    });
    let dry = if with_source_effect {
        [0.25, -0.125]
    } else {
        [0.0; 2]
    };
    let heard_instrument =
        |frame: &[f32; 2]| *frame != [0.0; 2] && (frame[0] - dry[0]).abs() > 0.001;
    let state = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let inserted = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::InsertTrackWithDevice {
            name: "held vector".into(),
            before_track: None,
            slot: TrackDeviceSlot::Instrument,
            state,
        },
    )));
    let Some(Created::Track(track)) = inserted.created else {
        panic!("source track")
    };
    applied = h.applied(applied).0;
    let inserted_track = inserted.state.project.track(track).unwrap();
    let device = inserted_track.instrument().unwrap().id();
    let source_id = inserted_track.source_id().unwrap();
    if let Some(receiver) = receiver {
        let mut edit = |command| {
            let event = h.run(Request::Edit(command));
            applied = h.applied(applied).0;
            event
        };
        edit(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: None,
            },
        ));
        let utility = hex_engine::default_native_device_state(
            hex_engine::DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        // Invert only the right channel of the shared generator, not the
        // local stereo clip on the receiver.
        let utility = hex_engine::patch_native_device_parameter(
            &utility,
            ParameterId::new(6).unwrap(),
            ParameterValue::Bool(true),
        )
        .unwrap();
        edit(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: device,
                state: utility,
            },
        ));
        edit(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track: receiver,
                source: Some(source_id),
            },
        ));
        let bound = edit(Command::from(
            hex_project::LinkedSourceEdit::BindTrackSource {
                track,
                source: Some(source_id),
            },
        ));
        assert_eq!(
            bound
                .state
                .project
                .native_source(source_id)
                .unwrap()
                .receiver(),
            Some(receiver)
        );
    }
    let duration = BeatTime::from_quarters(4).unwrap();
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: duration,
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("midi clip")
    };
    applied = h.applied(applied).0;
    let mut base = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration,
            pitch: 60,
            channel: 2,
            velocity: 96,
        },
    )));
    applied = h.applied(applied).0;
    let id = ParameterId::new(2).unwrap();
    let kind = DeviceAutomationTarget::Parameter(id);
    let authored = with_source_effect.then(|| AutomationPoint {
        beat: BeatTime::ZERO,
        value: AutomationValue::new(0.875).unwrap(),
        outgoing: AutomationInterpolation::Step,
    });
    if let Some(point) = authored {
        assert!(hex_engine::project_device_automation_target_supported(
            &base.state.project,
            device,
            kind
        ));
        base = h.run(Request::Edit(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device,
                target: kind,
                points: vec![point],
            },
        )));
        applied = h.applied(applied).0;
    }
    let instrument = base.state.project.device(device).unwrap();
    let context = h.submitted.unwrap().1.context;
    h.run(Request::ArmNativeParameterRecording {
        project_generation: context.project_generation,
        revision: context.editor_revision,
        target: Some((device, kind)),
    });
    applied = h.applied(applied).0;
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let delivered = |h: &ResidentHarness| {
        let mut pcm = [[0.0; 2]; 64];
        let mut host = [0.0; 128];
        let mut slot = h.callback.lock().unwrap();
        let counts = allocation_counter::measure(|| {
            slot.as_mut()
                .unwrap()
                .render_direct(&mut pcm, &mut host)
                .unwrap();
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
            host.chunks_exact(2)
                .zip(&pcm)
                .all(|(out, frame)| out == frame)
        );
        pcm
    };
    let render_playing = |h: &ResidentHarness, frames: usize| {
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let start = status.performance_frame.load(Acquire);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut pcm = Vec::with_capacity(frames.next_multiple_of(64));
        while pcm.len() < frames {
            let block = delivered(h);
            if status.stream_buffering.load(Acquire) {
                assert_eq!(block, [[0.0; 2]; 64]);
                assert!(
                    Instant::now() < deadline,
                    "Vector receiver file remained buffered"
                );
                std::thread::yield_now();
            } else {
                pcm.extend(block);
            }
            assert_eq!(
                status.performance_frame.load(Acquire),
                start + pcm.len() as u64
            );
        }
        pcm
    };
    let baseline = render_playing(&h, 256);
    assert!(baseline.iter().any(heard_instrument));
    if with_source_effect {
        assert!(
            baseline
                .iter()
                .all(|frame| (frame[0] + frame[1] - dry[0] - dry[1]).abs() < 1e-6)
        );
    }
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let source = status.recording_source().unwrap();
    let transport_epoch = status.transport_epoch.load(Acquire);
    assert_eq!(source.context, context);
    assert_ne!(transport_epoch, 0);
    let input =
        hex_engine::native_parameter_input_target(&base.state.project, device, kind).unwrap();
    let audio_target = Target {
        source,
        transport_epoch,
        input,
        gesture_serial: 1,
    };
    let scope = DeviceAutomationTakeScope {
        target: input.into(),
        stamp: DraftProvenance {
            sample_rate: 48_000,
            output_identity: source.output_identity,
            project_generation: source.context.project_generation,
            editor_revision: source.context.editor_revision,
            audio_revision: source.audio_revision,
            transport_epoch,
            gesture_serial: audio_target.gesture_serial,
        },
    };
    let mut serial = 1;
    let send = |h: &mut ResidentHarness, serial: &mut u64, action| {
        let polling = matches!(&action, Action::Poll);
        let request = Request::DeviceAutomationTake {
            request_id: *serial,
            scope,
            action,
        };
        if !polling {
            let event = h.run(request);
            let completion = event.device_automation_take_complete.as_ref().unwrap();
            assert_eq!(completion.request_id, *serial);
            *serial += 1;
            return (completion.progress.clone(), event);
        }
        h.service.submit(request).unwrap();
        let limit = Instant::now() + Duration::from_secs(3);
        loop {
            h.pump();
            delivered(h);
            if let Ok(event) = h.service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                if let Some(completion) = &event.device_automation_take_complete
                    && completion.request_id == *serial
                {
                    *serial += 1;
                    return (completion.progress.clone(), event);
                }
            }
            assert!(Instant::now() < limit, "native take request did not settle");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert_eq!(
        send(&mut h, &mut serial, Action::Begin).0,
        Progress::Started
    );
    h.audio
        .as_mut()
        .unwrap()
        .control
        .native_parameter_begin(
            audio_target,
            NativeTransientValue::Parameter {
                id,
                value: ParameterValue::Float(0.0),
            },
        )
        .unwrap();
    let first_muted = delivered(&h);
    let Some(Receipt::Applied {
        sequence,
        application,
        ..
    }) = h.audio.as_mut().unwrap().control.native_parameter_receipt()
    else {
        panic!("delivered Vector set")
    };
    assert_eq!(
        send(
            &mut h,
            &mut serial,
            Action::Append(Arc::from([(sequence, application)]))
        )
        .0,
        Progress::Appended
    );
    let mut touch_pcm = Vec::from(first_muted);
    for _ in 0..5 {
        touch_pcm.extend(delivered(&h));
    }
    assert!(touch_pcm[256..].iter().all(|frame| *frame == dry));
    h.audio
        .as_mut()
        .unwrap()
        .control
        .native_parameter_release()
        .unwrap();
    let first_restored = delivered(&h);
    let Some(Receipt::Finished {
        application: restoration,
        ..
    }) = h.audio.as_mut().unwrap().control.native_parameter_receipt()
    else {
        panic!("delivered Vector restoration")
    };
    let mut restored_pcm = Vec::from(first_restored);
    for _ in 0..4 {
        restored_pcm.extend(delivered(&h));
    }
    assert!(restored_pcm[256..].iter().any(heard_instrument));
    assert_eq!(
        send(&mut h, &mut serial, Action::Finish(restoration)).0,
        Progress::Sealing
    );
    let end = Instant::now() + Duration::from_secs(3);
    let committed = loop {
        let (progress, event) = send(&mut h, &mut serial, Action::Poll);
        if progress == Progress::Committed {
            break event;
        }
        assert_eq!(progress, Progress::Pending);
        assert!(Instant::now() < end, "Vector take did not commit");
    };
    applied = h.applied(applied).0;
    let recorded = committed.state.project.device(device).unwrap();
    assert_eq!(recorded.state(), instrument.state());
    let lane = recorded.automation_target(kind).unwrap();
    assert!(lane.touch.is_empty());
    let map = committed.state.project.tempo_map();
    let at = |frame| lane.value_at(map.frame_to_beat(frame).unwrap()).unwrap();
    assert_eq!(at(application.arrangement_frame).get(), 0.0);
    assert_eq!(at(restoration.arrangement_frame - 1).get(), 0.0);
    assert_eq!(
        at(restoration.arrangement_frame),
        at(application.arrangement_frame - 1)
    );
    if let Some(point) = authored {
        assert_eq!(at(restoration.arrangement_frame), point.value);
    }
    h.audio.as_ref().unwrap().control.stop();
    h.render();
    assert_eq!(h.run(Request::Undo).state.project, base.state.project);
    applied = h.applied(applied).0;
    assert_eq!(h.run(Request::Redo).state.project, committed.state.project);
    h.applied(applied);
    let path = files.0.join("vector-touch.hex");
    assert!(h.run(Request::SaveNew(path.clone())).save_complete);
    assert_eq!(hex_storage::load(&path).unwrap(), *committed.state.project);
    let old_output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    let reopened = h.run(Request::Open(path));
    super::super::resident_lifecycle::finish_replacement(&mut h, &reopened, old_output);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let start = usize::try_from(application.arrangement_frame).unwrap();
    let end = usize::try_from(restoration.arrangement_frame).unwrap();
    assert!((64..8192).contains(&start) && (start + 64..8192).contains(&end));
    assert_eq!(end - start, touch_pcm.len());
    let pcm = render_playing(&h, end + restored_pcm.len());
    assert!(pcm[..start].iter().any(heard_instrument));
    // Live edits fade over 1 ms; the saved lane steps at the same frames. Allow
    // only that fade and the oversampling filter's settling to differ.
    const FADE: usize = 48;
    const SETTLED: usize = 128;
    let largest = |pairs: &mut dyn Iterator<Item = (f32, f32)>| {
        pairs.map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max)
    };
    let replay = [&pcm[start..end], &pcm[end..end + restored_pcm.len()]];
    for (edge, (replay, live)) in replay
        .into_iter()
        .zip([&touch_pcm, &restored_pcm])
        .enumerate()
    {
        let error = largest(
            &mut replay[SETTLED..]
                .iter()
                .flatten()
                .copied()
                .zip(live[SETTLED..].iter().flatten().copied()),
        );
        assert!(
            error < 1.0e-6,
            "reopened Vector differs from actual recorded output after edge {edge}: {error}"
        );
    }
    // The restored note must rise along that fade toward the replayed output.
    // The oversampling filter may shift it by up to two of its gain steps.
    let peak = largest(&mut replay[1].iter().map(|frame| (frame[0], dry[0])));
    let error = largest(&mut (0..SETTLED).flat_map(|i| {
        let gain = ((i + 1) as f32 / FADE as f32).min(1.0);
        [0, 1].map(|c| {
            let expected = dry[c] + (replay[1][i][c] - dry[c]) * gain;
            (restored_pcm[i][c], expected)
        })
    }));
    assert!(
        error < peak * 2.0 / FADE as f32,
        "restored Vector does not follow its live fade: {error} of {peak}"
    );
}
