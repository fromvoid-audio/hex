use super::*;
use crate::editor::midi_canvas::creation_tests::{fixture, pump};
use std::time::Instant;

pub(super) fn open_output() -> (
    hex_audio::WorkerPreparedOutput,
    hex_audio::worker_fixture::HeadlessBackend,
) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok((mut output, backend)) => {
                output
                    .publication
                    .control()
                    .unwrap()
                    .configure_device_resource_publication_on_control(
                        hex_engine::AudioStorageLedgerReservation {
                            data_rows: 512,
                            handle_rows: 256,
                            root_rows: 128,
                            max_retained_bytes: 20_000_000,
                            max_construction_peak_bytes: 20_000_000,
                        },
                    )
                    .unwrap();
                return (output, backend);
            }
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            Err(error) => panic!("{error}"),
        }
    }
}
pub(super) fn audio(client: hex_audio::prepared::Client) -> crate::EditorAudio {
    crate::EditorAudio {
        control: client,
        sample_rate: 48_000,
        label: "headless".into(),
        spectrum_error: None,
        mode: hex_session::DocumentAudioMode::Resident,
    }
}
#[gpui::test]
fn midi_recording_captures_input_quantization_before_worker_preparation(
    cx: &mut gpui::TestAppContext,
) {
    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::default_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (project, generation, revision) = editor.read_with(&visual, |view, _| {
        (
            Arc::clone(&view.state.as_ref().unwrap().project),
            view.project_generation,
            view.state.as_ref().unwrap().revision,
        )
    });
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let (mut output, mut backend) = open_output();
    let client = output.take_client().unwrap();
    let mut playback =
        hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap();
    playback.apply(hex_engine::playback::PlaybackCommand::Play);
    output
        .publication
        .control()
        .unwrap()
        .publish_with_admission_and_source_on_control(
            playback,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: generation,
                editor_revision: revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    backend
        .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
        .unwrap();
    editor.update(&mut visual, |view, _| {
        view.audio = Some(audio(client));
        view.recording.computer_keyboard.enabled = true;
        // This fixture authoring happened before it had an audio output.
        // Its offline candidate is redundant with the same canonical source
        // actually installed above; retire it on control, not as a fake ACK.
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
            assert_eq!(pending.project_generation, generation);
        }
        assert!(view.worker_owns_keyboard_publication());
        assert!(!view.edit_pending());
        // With overdub OFF (default), recording over an existing clip binds
        // an auto-created replacement clip rather than merging into `clip`.
        assert!(!view.midi_overdub_enabled());
        view.toggle_midi_recording();
        assert!(
            view.midi_editor.recorder.mode == Mode::Preparing,
            "{:?}",
            view.error
        );
        assert_eq!(
            view.midi_editor.recorder.binding.as_ref().unwrap().clip(),
            None
        );
        view.finish_midi_recording();
        view.cancel_computer_keyboard();
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
            assert_eq!(pending.project_generation, generation);
        }
        // With overdub ON, recording binds the existing selected clip and
        // merges new notes into it with frozen input quantization.
        view.toggle_midi_overdub();
        assert!(view.midi_overdub_enabled());
        view.toggle_midi_recording();
        assert!(
            view.midi_editor.recorder.mode == Mode::Preparing,
            "{:?}",
            view.error
        );
        view.set_input_quantization(hex_project::InputQuantization::Quarter);
        assert_eq!(
            view.recording.input_quantization,
            hex_project::InputQuantization::Sixteenth
        );
        let binding = Arc::clone(view.midi_editor.recorder.binding.as_ref().unwrap());
        // Later display state cannot reinterpret the retained admission.
        view.recording.input_quantization = hex_project::InputQuantization::Off;
        view.timeline_nav.snap_grid = crate::editor::musical_time::SnapGrid::Off;
        let command = hex_session::midi_recording::finish_take(
            &project,
            &binding,
            &[RecordedMidiNote {
                start_frame: 17_000,
                end_frame: 18_000,
                pitch: 60,
                channel: 0,
                velocity: 100,
            }],
            20_000,
        )
        .unwrap()
        .unwrap();
        let Some(hex_project::MidiCommand::AddMidiNotes {
            clip: target,
            notes,
        }) = command.as_midi().cloned()
        else {
            panic!("take")
        };
        assert_eq!(target, clip);
        assert_eq!(
            notes[0].start,
            hex_project::BeatTime::from_ratio(3, 4).unwrap()
        );
        view.finish_midi_recording(); // cancel preparation, without a completed take
        view.cancel_computer_keyboard();
        view.audio.as_mut().unwrap().control.close();
        view.audio = None;
    });
    backend.close();
}

fn exercise_midi_recording_terminal(cx: &mut gpui::TestAppContext, case: u8) {
    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::default_instrument_state().unwrap()
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (project, revision, generation, track) = editor.read_with(&visual, |view, _| {
        (
            Arc::clone(&view.state.as_ref().unwrap().project),
            view.state.as_ref().unwrap().revision,
            view.project_generation,
            view.selected_track.unwrap(),
        )
    });
    let context = hex_engine::AudioSourceContext {
        project_generation: generation,
        editor_revision: revision,
    };
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let (mut output, mut backend) = open_output();
    let client = output.take_client().unwrap();
    let old_input = Arc::new(client.new_computer_keyboard_input_on_control().unwrap());
    let mut old =
        hex_engine::playback::Playback::try_from_prepared_with_session(Arc::clone(&prepared))
            .unwrap();
    old.prepare_computer_keyboard(&project, track, old_input)
        .unwrap();
    let old_revision = output
        .publication
        .control()
        .unwrap()
        .publish_with_admission_and_source_on_control(
            old,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let mut frames = [[0.0; 2]; 64];
    let mut host = [0.0; 128];
    backend.render_direct(&mut frames, &mut host).unwrap();
    let input = Arc::new(
        client
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    let mut next =
        hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap();
    next.prepare_computer_keyboard(&project, track, Arc::clone(&input))
        .unwrap();
    let new_revision = output
        .publication
        .control()
        .unwrap()
        .publish_with_admission_and_source_on_control(
            next,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    editor.update(&mut visual, |view, _| {
        view.audio = Some(audio(client));
        view.recording.computer_keyboard.enabled = true;
        view.recording.computer_keyboard.prepared = true; // worker submission has completed
        view.recording.computer_keyboard.request_id = 42;
        view.recording.computer_keyboard.input = Some(Arc::clone(&input));
        view.midi_editor.recorder.mode = Mode::Preparing;
        view.midi_editor.recorder.binding = Some(Arc::new(
            MidiTakeBinding::capture(&project, track, clip).unwrap(),
        ));
        view.midi_editor.recorder.generation = generation;
        view.midi_editor.recorder.revision = revision;
        view.midi_editor.recorder.output_identity =
            view.audio.as_ref().unwrap().control.output_identity();
        view.midi_recording_published(context, Some(42), new_revision);
        assert_eq!(
            view.audio
                .as_ref()
                .unwrap()
                .status()
                .unwrap()
                .recording_source()
                .unwrap()
                .audio_revision,
            old_revision
        );
        assert!(!view.arm_prepared_midi_take().unwrap());
        assert!(view.audio.as_ref().unwrap().control.midi_target().is_none());
    });
    backend.render_direct(&mut frames, &mut host).unwrap();
    editor.update(&mut visual, |view, _| {
        view.audio
            .as_mut()
            .unwrap()
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
    });
    backend.render_direct(&mut frames, &mut host).unwrap();
    editor.update(&mut visual, |view, _| {
        assert!(view.arm_prepared_midi_take().unwrap());
    });
    input.set_key(0, Some((60, 100, 1))).unwrap();
    input.set_key(0, None).unwrap();
    backend.render_direct(&mut frames, &mut host).unwrap();
    let captured = editor.update(&mut visual, |view, _| {
        assert!(view.tick_midi_recording());
        let notes = view
            .midi_editor
            .recorder
            .take
            .as_ref()
            .unwrap()
            .notes()
            .to_vec();
        assert_eq!(notes.len(), 1);
        // Close and replace without any tick seeing an absent endpoint.
        if case == 0 {
            view.audio.as_mut().unwrap().control.close();
        }
        notes
    });
    if case != 0 {
        if case == 1 {
            input.cancel();
        } // disconnect before Stop, without a callback
        editor.update(&mut visual, |view, _| {
            view.stop();
            if case == 2 {
                view.stop();
            }
        });
        backend.render_direct(&mut frames, &mut host).unwrap();
        editor.update(&mut visual, |view, _| {
            if case == 1 {
                let before = view.state.as_ref().unwrap().project.snapshot();
                let revision = view.state.as_ref().unwrap().revision;
                assert!(view.tick_midi_recording());
                assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
                assert!(view.midi_editor.recorder.blocks_edits());
                assert!(view.midi_editor.recorder.pending_commit.is_none());
                assert!(view.error.as_ref().unwrap().contains("cancelled"));
                assert_eq!(view.state.as_ref().unwrap().revision, revision);
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
            } else {
                let terminal = view.audio.as_mut().unwrap().control.midi_receipt().unwrap();
                assert!(matches!(terminal, Receipt::Finished { clock: Some(_), .. }));
            }
            assert!(
                view.audio
                    .as_mut()
                    .unwrap()
                    .control
                    .midi_receipt()
                    .is_none()
            );
            assert_eq!(
                view.midi_editor.recorder.take.as_ref().unwrap().notes(),
                captured
            );
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_clip(clip)
                    .unwrap()
                    .notes()
                    .is_empty()
            );
            if case == 1 {
                view.discard_midi_take();
                assert!(!view.midi_editor.recorder.blocks_edits());
            } else {
                view.midi_editor.recorder.clear();
            }
            view.audio.as_mut().unwrap().control.close();
            view.audio = None;
        });
        backend.close();
        drop(output);
        return;
    }
    backend.close();
    drop(output);
    let (mut replacement, mut replacement_backend) = open_output();
    let replacement_client = replacement.take_client().unwrap();
    editor.update(&mut visual, |view, _| {
        view.audio = Some(audio(replacement_client));
        assert!(view.audio.as_ref().unwrap().status().is_some());
        assert!(view.tick_midi_recording());
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        assert_eq!(
            view.midi_editor.recorder.take.as_ref().unwrap().notes(),
            captured
        );
        view.discard_midi_take();
        assert!(!view.midi_editor.recorder.blocks_edits());
        view.audio.as_mut().unwrap().control.close();
        view.audio = None;
    });
    replacement_backend.close();
}

#[gpui::test]
fn midi_recording_retains_take_on_same_tick_output_replacement(cx: &mut gpui::TestAppContext) {
    exercise_midi_recording_terminal(cx, 0);
}

#[gpui::test]
fn midi_recording_retains_take_when_input_disconnect_races_stop(cx: &mut gpui::TestAppContext) {
    exercise_midi_recording_terminal(cx, 1);
}

#[gpui::test]
fn midi_recording_stop_twice_finishes_once(cx: &mut gpui::TestAppContext) {
    exercise_midi_recording_terminal(cx, 2);
}
