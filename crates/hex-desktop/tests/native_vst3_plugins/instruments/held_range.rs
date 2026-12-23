//! A live resident clip-range deactivation releases held VST3 gates and keeps later mixer edits usable.
use super::*;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn resident_held_range_deactivation_releases_note_and_keeps_later_mixer_edits() {
    const CHILD: &str = "HEX_TEST_HELD_RANGE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let traces = Files::new();
        let name = std::thread::current().name().unwrap().to_owned();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_NOTE_TRACE_DIR", &traces.0)
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let files = Files::new();
    let dir = files.0.canonicalize().unwrap();
    let mut selected = selection();
    let module = dir.join("original.vst3");
    super::super::ui::copy_original_module(&selected.module, &module);
    selected.module = module;
    hex_ui::write_plugin_effect_test_catalog(&dir, &selected, "Instrument|Synth", 0).unwrap();
    let mut h = ResidentHarness::with_plugins_at_rate_and_catalog(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
        44_100,
        dir.join("plugin-catalog.json"),
        8_000_000,
    );
    h.next();
    let (mut revision, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(44_100, 131_072)));
    let audio_track = imported.state.project.tracks()[0].id();
    (revision, _) = h.applied(revision);
    let added = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiTrack {
            name: "held note".into(),
        },
    )));
    let Some(Created::Track(track)) = added.created else {
        panic!("midi track")
    };
    (revision, _) = h.applied(revision);
    let length = BeatTime::from_quarters(32).unwrap();
    let Some(Created::Clip(clip)) = h
        .run(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length,
            },
        )))
        .created
    else {
        panic!("midi clip")
    };
    (revision, _) = h.applied(revision);
    let authored = h.run(Request::Edit(Command::from(
        hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: length,
            pitch: 60,
            channel: 0,
            velocity: 63,
        },
    )));
    (revision, _) = h.applied(revision);
    let mut insertion = request(&authored.state, PluginEffectDestination::Instrument(track));
    insertion.selection = selected.into();
    h.run(Request::InsertPluginEffect(insertion));
    let installed = terminal(&mut h);
    assert!(
        installed.plugin_effect_complete[0].accepted,
        "{:?}",
        installed.error
    );
    h.applied(revision);
    h.enable_confirmed_device_inserts();
    let source = |h: &ResidentHarness| {
        h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .recording_source()
            .unwrap()
    };
    let before = source(&h);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let settled = |h: &ResidentHarness| {
        for _ in 0..7 {
            render_completed_block(h);
        }
        render_completed_block(h)[255]
    };
    let sounding = settled(&h);
    let held = 63.0 / 127.0;
    assert!(
        sounding.iter().all(|sample| *sample > held + 0.1),
        "held instrument and imported track: {sounding:?}"
    );
    let traces = PathBuf::from(std::env::var_os("HEX_ORIGINAL_NOTE_TRACE_DIR").unwrap());
    let paths = fs::read_dir(&traces)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bin"))
        .collect::<Vec<_>>();
    let [original_trace]: [PathBuf; 1] = paths.try_into().expect("one original instrument helper");
    let until = installed
        .state
        .project
        .tempo_map()
        .beat_to_frame(length)
        .unwrap();
    let range = hex_project::TimeRange::new(vec![track], 0, until).unwrap();
    let pending = h.run(Request::Edit(Command::from(
        hex_project::ClipCommand::SetTimeRangeActive {
            range: range.clone(),
            active: false,
        },
    )));
    assert!(
        !pending.request_complete,
        "a held range requires the actual audio decision"
    );
    assert_eq!(pending.state.revision, installed.state.revision);
    let applied = edit_terminal(&mut h);
    assert!(applied.error.is_none(), "{:?}", applied.error);
    assert_eq!(applied.state.revision, installed.state.revision + 1);
    assert!(!applied.state.project.midi_clip(clip).unwrap().active());
    let after_deactivate = source(&h);
    assert_eq!(
        after_deactivate.context.editor_revision,
        applied.state.revision
    );
    assert!(after_deactivate.audio_revision > before.audio_revision);
    let after_release = settled(&h);
    let audio_only = [sounding[0] - held, sounding[1] - held];
    for (actual, expected) in after_release.into_iter().zip(audio_only) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "held VST3 note must release immediately on live deactivation: {actual} != {expected}"
        );
    }
    let mut states = vec![
        installed.state.project.clone(),
        applied.state.project.clone(),
    ];
    let mut last_audio = after_deactivate.audio_revision;
    for muted in [true, false] {
        let event = h.run(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(audio_track),
        )));
        assert_eq!(
            event.state.project.track(audio_track).unwrap().muted(),
            muted
        );
        states.push(event.state.project.clone());
        let (next, receipt) = h.applied(last_audio);
        assert!(next > last_audio);
        assert_eq!(receipt.context.editor_revision, event.state.revision);
        assert_eq!(source(&h).context, receipt.context);
        last_audio = next;
        let pcm = settled(&h);
        let expected = if muted { [0.0; 2] } else { audio_only };
        for (actual, expected) in pcm.into_iter().zip(expected) {
            assert!(
                (actual - expected).abs() < 1e-4,
                "mute={muted}: {actual} != {expected}"
            );
        }
    }
    h.audio.as_ref().unwrap().control.stop();
    assert_eq!(h.render_plugin_block(), [[0.0; 2]; 256]);
    // Retire the original helper so its control lane writes the final note ledger.
    let mut restored = h.run(Request::RestoreStoppedPlayback);
    if !restored.stopped_playback_restore_complete {
        restored = restored_terminal(&mut h);
    }
    assert!(restored.error.is_none(), "{:?}", restored.error);
    wait(|| {
        h.pump();
        let Ok(bytes) = fs::read(&original_trace) else {
            return false;
        };
        let Ok(data) = <[u8; 20]>::try_from(bytes) else {
            return false;
        };
        let [_, ons, offs, on_id, off_id] =
            std::array::from_fn(|i| i32::from_ne_bytes(data[i * 4..i * 4 + 4].try_into().unwrap()));
        ons == 1 && offs == 1 && on_id > 0 && on_id == off_id
    });

    // Each mute toggle is a separate edit after the range deactivation.
    // Walk back to the held clip, then forward through both mixer states.
    let undo = states
        .iter()
        .rev()
        .skip(1)
        .map(|state| (Request::Undo, state));
    let redo = states.iter().skip(1).map(|state| (Request::Redo, state));
    for (request, expected) in undo.chain(redo) {
        h.service.submit(request).unwrap();
        let history = edit_terminal(&mut h);
        assert!(history.error.is_none(), "history: {:?}", history.error);
        assert_eq!(&history.state.project, expected);
    }
}

fn edit_terminal(h: &mut ResidentHarness) -> Event {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        h.pump();
        if h.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .load(Acquire)
        {
            render_completed_block(h);
        } else {
            h.render_plugin_block();
        }
        if let Ok(event) = h.service.try_event()
            && event.request_complete
        {
            return event;
        }
        assert!(
            Instant::now() < deadline,
            "resident edit did not reach a terminal"
        );
    }
}
