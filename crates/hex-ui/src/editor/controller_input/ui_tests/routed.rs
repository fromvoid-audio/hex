use super::*;

#[gpui::test]
fn live_keyboard_plays_into_an_audio_only_take(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::Playing);
}

#[gpui::test]
fn record_keeps_keyboard_ready_when_the_arm_changes_on_start(cx: &mut gpui::TestAppContext) {
    play_keys_into_audio(cx, Start::OnArm);
}

#[gpui::test]
fn record_from_stopped_plays_the_instrument_into_the_selected_audio_lane(
    cx: &mut gpui::TestAppContext,
) {
    play_keys_into_audio(cx, Start::Stopped);
}

enum Start {
    Playing,
    OnArm,
    Stopped,
}

fn play_keys_into_audio(cx: &mut gpui::TestAppContext, start: Start) {
    let immediate = !matches!(start, Start::Playing);
    use hex_project::{RoutingCommand, RoutingOwner, TrackCommand};
    let root = crate::test_temp::TestTempDir::new("live-keyboard-print");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_setup(cx, false, true, None, false, |edit| {
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Instrument,
                hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
            )
            .unwrap();
            edit(
                TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state,
                }
                .into(),
            );
            let project = edit(
                TrackCommand::AddTrack {
                    name: "print".into(),
                }
                .into(),
            );
            let source = project.tracks()[0].id();
            let destination = project.tracks()[1].id();
            edit(
                RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: Some(RoutingOwner::Track(source)),
                }
                .into(),
            );
            let soloed = [source, destination];
            edit(
                TrackCommand::IsolateSoloTracks {
                    tracks: hex_project::TrackSelectionIds::new(if immediate {
                        &soloed[..1]
                    } else {
                        &soloed
                    })
                    .unwrap(),
                }
                .into(),
            );
        });
    let editor = fixture.editor.clone();
    let mut offset = 0;
    let deadline = crate::test_wait::hang_deadline();
    let mut tick = |cx: &mut gpui::TestAppContext| {
        let mut output = [[0.; 2]; 128];
        fixture
            .backend
            .render_recording_fixture(&mut output, offset)
            .unwrap();
        offset += 128;
        editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{} {:?}", view.status, view.error);
            assert!(std::time::Instant::now() < deadline, "{}", view.status);
        });
        std::thread::yield_now();
        output
            .into_iter()
            .flatten()
            .map(f32::abs)
            .fold(0.0, f32::max)
    };
    let (source, destination) = editor.update(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let source = project.tracks()[0].id();
        let destination = project.tracks()[1].id();
        view.selected_track = Some(source);
        assert!(view.enqueue(hex_session::service::Request::SaveNew(root.join("set.hex"))));
        (source, destination)
    });
    while editor.read_with(cx, |view, _| {
        view.state.as_ref().unwrap().document_path.is_none()
    }) {
        tick(cx);
    }
    if !matches!(start, Start::Stopped) {
        editor.update(cx, |view, _| view.toggle_play());
        while !editor.read_with(cx, |view, _| {
            view.audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        }) {
            tick(cx);
        }
    }
    editor.update(cx, |view, _| {
        view.settings.playback.preferences.start_playback_on_record = true;
        view.recording.controller_input.handle = None;
        view.recording.controller_input.selected_port = Some(hex_midi::Port {
            id: 1,
            name: "test keyboard".into(),
        });
        view.toggle_track_arm(destination, view.project_generation, false);
        if immediate {
            view.selected_track = Some(destination);
            view.toggle_normal_record();
        }
    });
    let sink = loop {
        tick(cx);
        if let Some(sink) = editor.update(cx, |view, _| {
            let keyboard = &view.recording.computer_keyboard;
            let controller = &mut view.recording.controller_input;
            if !keyboard.prepared || !controller.expression_prepared {
                assert!(
                    !view.recording.audio.capture_active_on_audio(),
                    "recording started before the keyboard was ready"
                );
                return None;
            }
            let input = keyboard.input.as_ref().unwrap();
            let activation = input.begin_live_notes_activation_on_control().unwrap();
            controller.note_input = Some((Arc::clone(input), activation));
            controller.connected = true;
            Some(monitoring::sink(
                controller.input.clone(),
                controller.held_notes.clone().unwrap(),
                Arc::clone(input),
                activation,
            ))
        }) {
            break sink;
        }
    };
    editor.update(cx, |view, _| {
        if !immediate {
            view.selected_track = Some(destination);
            view.toggle_normal_record();
        }
    });
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            view.audio
                .as_ref()
                .unwrap()
                .control
                .sample_recording_phase()
                == Some(hex_audio::sample_recording::Phase::Capturing)
        }) {
            break;
        }
    }
    send_controller_note(&sink, 1, 62, true);
    let peak = (0..8).map(|_| tick(cx)).fold(0.0, f32::max);
    send_controller_note(&sink, 2, 62, false);
    tick(cx);
    assert!(
        peak > 0.001,
        "keyboard must remain audible during audio capture, peak {peak}"
    );
    editor.update(cx, |view, _| view.stop());
    loop {
        tick(cx);
        if editor.read_with(cx, |view, _| {
            !view.recording.audio.blocks_edits()
                && view.persistence.audio_batch.is_none()
                && !view.edit_pending()
        }) {
            break;
        }
    }
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.track(source).unwrap().midi_clips().is_empty());
        let clips = project.track(destination).unwrap().clips();
        assert_eq!(clips.len(), 1, "{}", view.status);
        let path = project.asset(clips[0].asset()).unwrap().path();
        assert!(
            path.canonicalize()
                .unwrap()
                .starts_with(root.path().canonicalize().unwrap())
        );
        let wav =
            hex_media::decode_wav_file(path, hex_media::Limits::new(1_048_576, 65536)).unwrap();
        assert!(
            wav.audio()
                .frames()
                .iter()
                .flatten()
                .any(|s| s.abs() > 0.001)
        );
    });
    fixture.finish(cx);
}
