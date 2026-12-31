//! Exercise the real Session request and private VST3 worker startup/return.
use super::*;
use hex_audio::{input_capture::MonitorStream, prepared::input_monitor::MonitorStatus};
use hex_session::service::{PausedInputMonitorRequest, ResidentGraphSubmission};

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn session_automatically_auditions_notes_after_pause_without_physical_input() {
    use hex_engine::PlaybackCommand;
    use hex_live_input::ComputerKeyboardInput;

    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 4096)));
    assert!(imported.error.is_none());
    let (applied, _) = h.applied(applied);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "keys".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("midi track")
    };
    let (applied, _) = h.applied(applied);
    let instrument = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertInstrument {
            track,
            state: hex_project::test_instrument_state().unwrap(),
        },
    )));
    assert!(instrument.error.is_none(), "{:?}", instrument.error);
    let (applied, _) = h.applied(applied);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &instrument.state,
            PluginEffectDestination::Main,
        )))
        .unwrap();
    let effect = terminal(&mut h);
    assert!(
        effect.error.is_none() && effect.plugin_effect_complete[0].accepted,
        "{:?}",
        effect.error
    );
    let (applied, _) = h.applied(applied);
    let keys = Arc::new(ComputerKeyboardInput::default());
    let keyboard = h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: effect.state.revision,
        request_id: 1,
        track,
        input: Arc::clone(&keys),
    });
    assert!(keyboard.error.is_none(), "{:?}", keyboard.error);
    let (applied, _) = h.applied(applied);
    fn status(h: &ResidentHarness) -> &hex_audio::prepared::Status {
        h.audio.as_ref().unwrap().status().unwrap()
    }

    let render = |h: &mut ResidentHarness| {
        h.pump();
        wait(|| {
            h.callback
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .native_workers_idle_on_control()
                == Some(true)
        });
        h.render_plugin_block()
    };
    let command = |h: &mut ResidentHarness, command| {
        h.audio.as_mut().unwrap().control.command(command).unwrap();
    };
    command(&mut h, PlaybackCommand::Play);
    assert!((0..5).any(|_| render(&mut h).iter().any(|frame| *frame != [0.0; 2])));
    command(&mut h, PlaybackCommand::Pause);
    render(&mut h);
    let first_scope = status(&h).paused_note_source().unwrap();
    let first_position = status(&h).position.load(Acquire);
    command(&mut h, PlaybackCommand::Play);
    render(&mut h);
    assert!(status(&h).position.load(Acquire) > first_position);
    assert!(status(&h).paused_note_source().is_none());

    command(&mut h, PlaybackCommand::Pause);
    render(&mut h);
    let scope = status(&h).paused_note_source().unwrap();
    assert_ne!(scope, first_scope);
    let position = status(&h).position.load(Acquire);
    // Pause drains the Main effect's 512-frame presentation delay. At 48 kHz
    // the fade took the first 128 frames of the pause callback, so its last
    // 128 frames have already drained. No new arrangement input may follow.
    let queued = render(&mut h);
    let last = render(&mut h);
    assert!(
        queued
            .iter()
            .chain(&last[..128])
            .all(|frame| frame[0] > 0.0 && frame[0] == frame[1])
    );
    assert_eq!(last[128..], [[0.0; 2]; 128]);
    assert_eq!(render(&mut h), [[0.0; 2]; 256]);
    assert_eq!(status(&h).position.load(Acquire), position);
    assert_eq!(status(&h).paused_note_source(), Some(scope));
    keys.set_key(0, Some((60, 127, 1))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if render(&mut h).iter().any(|frame| frame[0].abs() > 0.001) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "paused note never reached the private worker"
        );
        std::thread::yield_now();
    }
    assert_eq!(status(&h).position.load(Acquire), position);
    assert_eq!(status(&h).paused_note_source(), Some(scope));
    assert_eq!(
        h.audio
            .as_mut()
            .unwrap()
            .control
            .input_monitor()
            .unwrap()
            .status(),
        MonitorStatus::Idle
    );
    keys.set_key(0, None).unwrap();
    for _ in 0..16 {
        render(&mut h);
    }
    assert_eq!(render(&mut h), [[0.0; 2]; 256]);
    command(&mut h, PlaybackCommand::Play);
    assert!((0..5).any(|_| render(&mut h).iter().any(|frame| *frame != [0.0; 2])));
    assert!(status(&h).position.load(Acquire) > position);

    // Delete on the first stopped callback with private monitoring eligible
    // again. The edit and its undo must each publish exactly once.
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    command(&mut h, PlaybackCommand::Pause);
    render(&mut h);
    assert!(status(&h).paused_note_source().is_some());
    let deleted = resident_sections::run_callback(
        &mut h,
        Request::Edit(hex_project::ClipCommand::RemoveClip(clip).into()),
    );
    assert!(deleted.error.is_none(), "{:?}", deleted.error);
    assert!(deleted.state.project.clip(clip).is_none());
    let (applied, _) = h.applied(applied);
    let restored = resident_sections::run_callback(&mut h, Request::Undo);
    assert!(restored.error.is_none(), "{:?}", restored.error);
    assert_eq!(
        restored.state.project.clip(clip),
        imported.state.project.clip(clip)
    );
    h.applied(applied);
}

#[test]
#[ignore = "explicit original SDK helper and source fixtures required"]
fn session_rearms_stopped_vst3_monitor_with_fresh_private_workers() {
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(
        hex_project::TrackCommand::AddTrack {
            name: "input".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("armed audio track");
    };
    let (applied, _) = h.applied(applied);
    h.service
        .submit(Request::InsertPluginEffect(request(
            &added.state,
            PluginEffectDestination::Track(track),
        )))
        .unwrap();
    let accepted = terminal(&mut h);
    assert!(
        accepted.error.is_none() && accepted.plugin_effect_complete[0].accepted,
        "{:?}",
        accepted.error
    );
    h.applied(applied);
    let (source, transport_epoch) = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .paused_input_source()
        .unwrap();
    let request = PausedInputMonitorRequest {
        source: ResidentGraphSubmission {
            output_identity: source.output_identity,
            audio_revision: source.audio_revision,
            context: source.context,
        },
        track,
        transport_epoch,
    };
    let mut previous = None;
    for _ in 0..2 {
        let (reply, receive) = mpsc::sync_channel(1);
        h.service
            .submit(Request::PreparePausedInputMonitor { request, reply })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let monitor = loop {
            h.pump();
            h.render();
            match receive.try_recv() {
                Ok(ready) => break ready.unwrap(),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => panic!("monitor request ended"),
            }
            assert!(Instant::now() < deadline, "monitor endpoint ACK timed out");
            std::thread::yield_now();
        };
        let private = monitor.foreign_effect_bindings().next().unwrap();
        let (_, original, completed) =
            h.plugin_progress.lock().unwrap().source_bindings[0].unwrap();
        assert_eq!(private.instance, original.instance);
        assert_ne!(private, original);
        assert_ne!(Some(private), previous);
        assert_eq!(completed, Some(0));
        previous = Some(private);

        let (input, feed, ready) = hex_audio::worker_fixture::monitor_only_input().unwrap();
        let stream = Box::new(MonitorStream::new_on_control(feed, 48_000).ok().unwrap());
        assert!(input.start_on_control());
        wait(|| ready.started());
        assert!(
            h.audio
                .as_mut()
                .unwrap()
                .control
                .input_monitor()
                .unwrap()
                .publish_paused(stream, monitor, source, transport_epoch)
                .is_ok()
        );
        let first = loop {
            let pcm = h.render_plugin_block();
            let status = h
                .audio
                .as_mut()
                .unwrap()
                .control
                .input_monitor()
                .unwrap()
                .status();
            if status == MonitorStatus::Running {
                break pcm;
            }
            assert_eq!(status, MonitorStatus::Priming);
            assert!(Instant::now() < deadline, "monitor input did not prime");
            std::thread::yield_now();
        };
        assert_eq!(first, [[0.0; 2]; 256]);
        for expected in [[0.0; 2], [0.125; 2]] {
            wait(|| {
                h.callback
                    .lock()
                    .unwrap()
                    .as_mut()
                    .unwrap()
                    .native_workers_idle_on_control()
                    == Some(true)
            });
            let pcm = h.render_plugin_block();
            assert_eq!(pcm, [expected; 256]);
        }
        assert_eq!(
            h.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .paused_input_source(),
            Some((source, transport_epoch))
        );
        h.audio
            .as_mut()
            .unwrap()
            .control
            .input_monitor()
            .unwrap()
            .stop();
        input.stop_on_control();
        assert_eq!(h.render_plugin_block(), [[0.0; 2]; 256]);
        let control = h.audio.as_mut().unwrap().control.input_monitor().unwrap();
        assert_eq!(control.status(), MonitorStatus::Stopped);
        assert!(control.reclaim().is_some());
    }
}
