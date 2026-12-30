//! Commit an unlaned effect parameter while preserving the actual source.
use super::*;
use hex_project::{BeatTime, DeviceAutomationTarget};
use hex_session::{
    device_gesture::{GestureClient, PluginParameterOrigin, PluginParameterValue},
    service::{Event, PluginParameterQuery},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrangement {
    Direct,
    Grouped,
    GroupedWithInstrument,
}

#[test]
#[ignore = "explicit source-bound signed SDK receipts required"]
fn unlaned_effect_commit_keeps_the_running_source() {
    verify_unlaned_effect_commit(Arrangement::Direct);
}

#[test]
#[ignore = "explicit source-bound signed SDK receipts required"]
fn grouped_unlaned_effect_commit_keeps_the_running_source() {
    verify_unlaned_effect_commit(Arrangement::Grouped);
}

#[test]
#[ignore = "explicit source-bound signed SDK receipts required"]
fn captured_group_effect_commit_preserves_the_unrelated_instrument_gate() {
    verify_unlaned_effect_commit(Arrangement::GroupedWithInstrument);
}

fn verify_unlaned_effect_commit(arrangement: Arrangement) {
    let with_instrument = arrangement == Arrangement::GroupedWithInstrument;
    const CHILD: &str = "HEX_DESKTOP_TEST_UNLANED_EFFECT_COMMIT";
    if std::env::var_os(CHILD).is_none() {
        let gates = Files::new();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_RELEASE", gates.0.join("release"));
        if with_instrument {
            child
                .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
                .env("HEX_ORIGINAL_TAIL_INSTANCE_VARIANT", "147");
        } else {
            child.env("HEX_ORIGINAL_INSTANCE_VARIANT", "147");
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        print!("{stdout}");
        return;
    }
    let _native = native_fixture();
    let files = Files::new();
    let directory = files.0.canonicalize().unwrap();
    // A small file exceeds this test's resident budget and exercises the
    // verified-file playback handoff without the historical large project.
    let wave = if with_instrument {
        // The effect stays in the stereo difference, leaving the center as an
        // independent witness for the instrument's held note.
        files.constant_wav("group-effect.wav", 48_000, 32_768, &[4096, -4096])
    } else {
        files.wav(48_000, 32_768)
    };
    let mut h = ResidentHarness::with_plugins_at_rate_and_catalog_recovery(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        48_000,
        16_384,
        directory.join("unused-catalog.json"),
        directory.join("effect.hex-journal"),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let imported = h.run(Request::Import(wave));
    assert!(imported.error.is_none());
    assert!(
        imported
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .sources()
            .values()
            .any(|source| matches!(source, hex_session::AudioSourceBinding::VerifiedFile(_))),
        "fixture must exercise file-backed audio"
    );
    let track = imported.state.project.tracks().last().unwrap().id();
    let (applied, _) = h.applied(applied);
    // The callback can advance faster than wall time in optimized builds.
    // Repeat the same verified file so the measurement never relies on the
    // original short clip still covering the current playback position.
    let asset = imported.state.project.assets().next().unwrap().id();
    h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 32_768,
            duration: 32_768 * 256,
            source_offset: 0,
            source_length: 32_768,
            looping: true,
        },
    )));
    let (applied, _) = h.applied(applied);
    let (applied, group) = if arrangement != Arrangement::Direct {
        let event = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
                name: "compensated source group".into(),
            },
        )));
        assert!(event.error.is_none(), "grouping: {:?}", event.error);
        let Some(Created::Track(group)) = event.created else {
            panic!("group track was not created");
        };
        assert_eq!(
            event.state.project.track(track).unwrap().parent_group(),
            Some(group)
        );
        (h.applied(applied).0, Some(group))
    } else {
        (applied, None)
    };
    let mut eq = hex_devices::eq::EqState::default();
    let node_id = hex_devices::eq::NodeId::new(800).unwrap();
    let node = hex_devices::eq::Node::new(node_id, 90.97308, 0.0, 0).unwrap();
    eq.add(node).unwrap();
    let with_eq = h.run(Request::Edit(Command::from(
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: eq.encode().unwrap(),
        },
    )));
    assert!(
        with_eq.error.is_none(),
        "native EQ insertion: {:?}",
        with_eq.error
    );
    let Some(Created::Device(eq_device)) = with_eq.created else {
        panic!("native EQ was not created");
    };
    let (applied, metadata) = h.applied(applied);
    if !with_instrument {
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::Play)
            .unwrap();
        for _ in 0..4 {
            h.render_worker_step();
        }
    }
    let mut eq_client = GestureClient::default();
    let key = eq_client
        .reserve_plugin_editor_key(metadata.context.project_generation)
        .unwrap();
    let target = hex_session::device_gesture::GestureTarget::DeviceParameterPair {
        device: eq_device,
        first: node_id
            .parameter(hex_devices::eq::NodeParameter::Frequency)
            .unwrap(),
        second: node_id
            .parameter(hex_devices::eq::NodeParameter::Q)
            .unwrap(),
    };
    let drive = |h: &mut ResidentHarness, request: Request| {
        h.service.submit(request).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            h.pump();
            h.render_worker_step();
            if let Ok(event) = h.service.try_event() {
                return event;
            }
            assert!(Instant::now() < deadline, "EQ gesture timed out");
            std::thread::yield_now();
        }
    };
    let event = drive(
        &mut h,
        Request::device_gesture(hex_session::device_gesture::GestureRequest::Begin { key, target }),
    );
    assert!(
        event.gesture_ack.as_ref().unwrap().accepted,
        "EQ begin: {:?}",
        event.gesture_ack
    );
    let pair = hex_session::device_gesture::ParameterPairValue {
        first: hex_session::device_gesture::ParameterValue::Float(478.10144),
        second: hex_session::device_gesture::ParameterValue::Float(0.55396205),
    };
    let event = drive(
        &mut h,
        Request::device_gesture(hex_session::device_gesture::GestureRequest::CommitPair {
            key,
            sequence: 2,
            manual_edit: true,
            value: pair,
        }),
    );
    assert!(
        event.gesture_ack.as_ref().unwrap().accepted,
        "EQ commit: {:?}",
        event.gesture_ack
    );
    let (applied, _) = h.applied(applied);
    let (event, applied) = if with_instrument {
        insert_instrument_phrase(&mut h, applied)
    } else {
        (event, applied)
    };
    let mut insert = request(&event.state, PluginEffectDestination::Track(track));
    if with_instrument {
        insert.selection = signed_effect_selection("tail").into();
    }
    let class = vst3_class(&insert.selection);
    h.run(Request::InsertPluginEffect(insert));
    let before = terminal(&mut h);
    assert!(before.error.is_none());
    let (applied, metadata) = h.applied(applied);
    let starting_epoch = if with_instrument {
        const START: u64 = 4096;
        h.audio
            .as_mut()
            .unwrap()
            .control
            .command(PlaybackCommand::PlayFrom(START))
            .unwrap();
        let status = h.audio.as_ref().unwrap().status().unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            h.render_worker_step();
            let frame = status.position.load(Acquire);
            if status.playing.load(Acquire) && frame >= START {
                assert!(frame < START + 2048, "play start landed at {frame}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "play start did not reach {START}"
            );
        }
        for _ in 0..16 {
            instruments::render_completed_block(&h);
        }
        Some(status.transport_epoch.load(Acquire))
    } else {
        None
    };
    let check_gate = |frames: &[hex_engine::Frame; 256]| {
        if with_instrument {
            for [left, right] in frames {
                let center = (left + right) * 0.5;
                assert!(
                    (center - 88.0 / 127.0).abs() < 1.0e-5,
                    "the unrelated original note must remain audible: {center}"
                );
            }
        }
    };
    let prior = before
        .state
        .project
        .track(track)
        .unwrap()
        .devices()
        .last()
        .unwrap();
    let device = prior.id();
    let target = DeviceAutomationTarget::Vst3 { parameter: 7 };
    assert!(prior.automation_target(target).is_none());
    let binding = h.plugin_progress.lock().unwrap().binding.unwrap();
    let output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    std::fs::write(
        std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap(),
        b"editor",
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_millis(250);
    let receipts = loop {
        h.render_worker_step();
        h.pump();
        let progress = *h.plugin_progress.lock().unwrap();
        if progress.editor_receipt_count >= 3 {
            break progress.editor_receipts;
        }
        assert!(Instant::now() < deadline, "editor receipts did not arrive");
        // The editor replies on a separate control thread. Unpaced
        // rendering can advance past the unrelated note's release.
        std::thread::sleep(Duration::from_millis(1));
    };
    use hex_audio::plugin_worker::ParameterEditKind;
    let [Some(begin), Some(perform), Some(end), ..] = receipts else {
        panic!("missing editor receipts");
    };
    assert_eq!(
        (begin.kind, perform.kind, end.kind),
        (
            ParameterEditKind::Begin,
            ParameterEditKind::Perform,
            ParameterEditKind::End
        )
    );
    assert_eq!((begin.id, perform.id, end.id), (7, 7, 7));
    assert_eq!(perform.normalized, 0.75);
    assert!(begin.sequence < perform.sequence && perform.sequence < end.sequence);
    std::fs::remove_file(std::env::var_os("HEX_ORIGINAL_INSTANCE_RELEASE").unwrap()).unwrap();
    h.run(Request::QueryPluginParameters(PluginParameterQuery {
        context: metadata.context,
        device,
        output_identity: output,
        request_id: 1,
        page_first: None,
    }));
    let result = h.next().plugin_parameters.unwrap();
    let original_source = result.source.unwrap();
    let rows = result.rows.unwrap();
    let [row] = rows.as_slice() else {
        panic!("one SDK parameter")
    };
    assert_eq!((row.id, row.automation_class), (7, Some(class)));
    let origin = PluginParameterOrigin {
        context: metadata.context,
        device,
        parameter: row.id,
        page_first: row.page_first,
        metadata_revision: row.metadata_revision,
        initial: PluginParameterValue::new(row.normalized).unwrap(),
    };
    assert_eq!(
        origin.initial.normalized(),
        0.75,
        "the original editor input must precede the host gesture"
    );
    let slope = |h: &ResidentHarness| {
        // The signed effect scales each successful SDK block by 0.5 + block/8.
        // Once the pipeline is settled, consecutive PCM peaks isolate the
        // processor gain from that intentionally advancing fixture clock.
        let peak = || {
            let block = instruments::render_completed_block(h);
            check_gate(&block);
            if with_instrument {
                block
                    .into_iter()
                    .map(|[left, right]| ((left - right) * 0.5).abs())
                    .fold(0.0, f32::max)
            } else {
                block
                    .into_iter()
                    .flatten()
                    .map(f32::abs)
                    .fold(0.0, f32::max)
            }
        };
        for _ in 0..4 {
            peak();
        }
        let before = peak();
        let after = peak();
        assert!(
            before > 0.001,
            "the original SDK must be processing the imported clip"
        );
        after - before
    };
    let base = slope(&h);
    assert!(base > 0.001);
    let send = |h: &mut ResidentHarness, client: &mut GestureClient| {
        let request = client.next_request().unwrap();
        client.mark_submitted();
        h.service
            .submit(Request::device_gesture(request.clone()))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let event = loop {
            h.pump();
            if let Ok(event) = h.service.try_event()
                && event.gesture_protocol_ack
                && event
                    .gesture_ack
                    .as_ref()
                    .is_some_and(|ack| ack.key == request.key() && ack.phase == request.phase())
            {
                break event;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {request:?}"
            );
            // Pace each 256-frame block against the actual SDK workers while
            // the Session service waits for the gesture reply.
            check_gate(&h.render_plugin_block());
            while h
                .callback
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .native_workers_idle_on_control()
                != Some(true)
            {
                assert!(Instant::now() < deadline, "native worker timed out");
                std::thread::yield_now();
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(event.error.is_none(), "{:?}", event.error);
        let ack = event.gesture_ack.as_ref().unwrap();
        let mut diagnostics = Vec::new();
        if !ack.accepted {
            while let Some(event) = h.audio.as_mut().unwrap().control.take_audio_diagnostic() {
                diagnostics.push(event);
            }
        }
        let status = h.audio.as_ref().unwrap().status().unwrap();
        if let Some(epoch) = starting_epoch {
            assert_eq!(status.transport_epoch.load(Acquire), epoch);
        }
        assert!(
            ack.accepted,
            "{request:?} refused: {ack:?}; source={:?}, fault={:?}, position={}, diagnostics={diagnostics:?}",
            status.native_parameter_source(true),
            status.render_fault_snapshot(),
            status.position.load(Acquire),
        );
        assert!(
            client.acknowledge_with_snapshot(ack, event.active_device_gesture),
            "acknowledgment did not match {request:?}: {ack:?}, {:?}",
            event.active_device_gesture
        );
        event
    };
    let mut client = eq_client;
    client.begin_plugin(origin).unwrap();
    send(&mut h, &mut client);
    // Reverse direction twice. Undo must retain the editor's value from
    // before the first host point, not the most recent preview.
    for value in [0.375, 0.875, 0.5] {
        client
            .change_plugin(PluginParameterValue::new(value).unwrap())
            .unwrap();
        send(&mut h, &mut client);
    }
    assert!((slope(&h) - base * (2.0 / 3.0)).abs() < 1.0e-6);
    h.audio
        .as_ref()
        .unwrap()
        .control
        .set_audio_diagnostics(hex_audio::audio_diagnostics::AudioDiagnosticsFlags::ALL);
    client
        .finish_plugin(PluginParameterValue::new(0.5).unwrap())
        .unwrap();
    let committed = send(&mut h, &mut client);
    let (commit_applied, successor) = h.applied(applied);
    assert_eq!(
        successor.context,
        committed
            .state
            .canonical_audio_source
            .as_ref()
            .unwrap()
            .context()
    );
    assert_eq!(
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source(),
        Some(hex_audio::prepared::AppliedAudioSource {
            context: successor.context,
            audio_revision: commit_applied,
            output_identity: output,
        })
    );
    assert_eq!(
        committed.state.project.track(track).unwrap().parent_group(),
        group
    );
    assert_ne!(
        committed
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .last()
            .unwrap()
            .state(),
        prior.state()
    );
    assert!(
        committed
            .state
            .project
            .track(track)
            .unwrap()
            .devices()
            .last()
            .unwrap()
            .automation_target(target)
            .is_none()
    );
    let mut serial = 1;
    let source = installed_edits::query(&mut h, device, None, &mut serial)
        .source
        .unwrap();
    let commit_binding = h.plugin_progress.lock().unwrap().binding;
    assert!((slope(&h) - base * (2.0 / 3.0)).abs() < 1.0e-6);
    assert_eq!(source, original_source);
    assert_eq!(commit_binding, Some(binding));
    if let Some(epoch) = starting_epoch {
        let status = h.audio.as_ref().unwrap().status().unwrap();
        assert_eq!(status.transport_epoch.load(Acquire), epoch);
    }
    let mut revision = commit_applied;
    for (request, expected) in [(Request::Undo, 0.75), (Request::Redo, 0.5)] {
        h.service.submit(request).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let history = loop {
            h.pump();
            h.render_worker_step();
            if let Ok(event) = h.service.try_event()
                && event.request_complete
            {
                break event;
            }
            assert!(Instant::now() < until, "history terminal timed out");
        };
        assert!(history.error.is_none(), "{:?}", history.error);
        revision = h.applied(revision).0;
        let result = installed_edits::query(&mut h, device, None, &mut serial);
        let row = result
            .rows
            .unwrap()
            .into_iter()
            .find(|row| row.id == 7)
            .unwrap();
        assert_eq!(
            row.normalized, expected,
            "history restored the wrong VST3 value"
        );
    }
}

pub(super) fn insert_instrument_phrase(h: &mut ResidentHarness, mut applied: u64) -> (Event, u64) {
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "unrelated instrument".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("midi track was not created");
    };
    applied = h.applied(applied).0;
    let placed = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_ratio(8, 1).unwrap(),
        },
    )));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("midi clip was not created");
    };
    applied = h.applied(applied).0;
    let note = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_ratio(32, 125).unwrap(),
            duration: BeatTime::from_ratio(7, 1).unwrap(),
            pitch: 60,
            channel: 0,
            velocity: 88,
        },
    )));
    assert!(note.error.is_none(), "{:?}", note.error);
    applied = h.applied(applied).0;
    let insert = request(&note.state, PluginEffectDestination::Instrument(track));
    h.service
        .submit(Request::InsertPluginEffect(insert))
        .unwrap();
    let inserted = terminal(h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    assert!(inserted.plugin_effect_complete[0].accepted);
    (inserted, h.applied(applied).0)
}
