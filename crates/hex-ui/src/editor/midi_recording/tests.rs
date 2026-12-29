use super::*;
use crate::editor::midi_canvas::creation_tests::{fixture, pump};
use std::time::Instant;

#[gpui::test]
fn midi_take_survives_delayed_commit_and_refusal_while_document_actions_are_blocked(
    cx: &mut gpui::TestAppContext,
) {
    for substitute_source in [false, true] {
        let (mut visual, editor, _environment, clip) = fixture(cx);
        editor.update(&mut visual, |view, _| {
            let track = view.selected_track.unwrap();
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track,
                    state: hex_project::test_instrument_state().unwrap()
                }
            ))));
        });
        pump(&editor, &mut visual);
        let retained = editor.update(&mut visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let project = if substitute_source {
                hex_project::Project::from_snapshot(state.project.snapshot()).unwrap()
            } else {
                (*state.project).clone()
            };
            let binding = Arc::new(
                MidiTakeBinding::capture(&project, view.selected_track.unwrap(), clip).unwrap(),
            );
            let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
                start_frame: 4_800,
                end_frame: 9_600,
                pitch: 60,
                channel: 2,
                velocity: 93,
            }]);
            view.midi_editor.recorder.binding = Some(binding);
            view.midi_editor.recorder.notes = Some(Arc::clone(&notes));
            view.midi_editor.recorder.stop_frame = Some(12_000);
            view.midi_editor.recorder.generation = view.project_generation;
            view.midi_editor.recorder.revision = state.revision;
            view.midi_editor.recorder.mode = Mode::Ready;
            assert!(!view.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "blocked".into()
                }
            ))));
            view.choose_project(
                std::path::PathBuf::from("/tmp/midi-take-guard.hex"),
                hex_session::DocumentAudioMode::Resident,
            );
            assert!(view.persistence.pending_open_path.is_none());
            view.commit_midi_take();
            assert!(view.midi_editor.recorder.mode == Mode::Committing);
            assert!(Arc::ptr_eq(
                view.midi_editor.recorder.notes.as_ref().unwrap(),
                &notes
            ));
            notes
        });
        // Complete repaints while the worker response is deliberately not
        // installed. Notes stay owned by this exact take, independent of UI focus.
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            assert!(view.midi_editor.recorder.blocks_edits());
            assert!(Arc::ptr_eq(
                view.midi_editor.recorder.notes.as_ref().unwrap(),
                &retained
            ));
            cx.notify();
        });
        visual.run_until_parked();
        let deadline = crate::test_wait::hang_deadline();
        let event = loop {
            if let Ok(event) = editor.update(&mut visual, |view, _| view.service.try_event()) {
                break event;
            }
            assert!(Instant::now() < deadline, "take worker did not respond");
            std::thread::yield_now();
        };
        editor.update(&mut visual, |view, _| {
            assert_eq!(
                event.midi_take_complete.unwrap().accepted,
                !substitute_source
            );
            view.receive(event);
            if substitute_source {
                assert!(view.midi_editor.recorder.mode == Mode::Ready);
                assert!(Arc::ptr_eq(
                    view.midi_editor.recorder.notes.as_ref().unwrap(),
                    &retained
                ));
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
                view.discard_midi_take();
            } else {
                assert!(!view.midi_editor.recorder.blocks_edits());
                assert_eq!(
                    view.state
                        .as_ref()
                        .unwrap()
                        .project
                        .midi_clip(clip)
                        .unwrap()
                        .notes()
                        .len(),
                    1
                );
            }
            assert!(!view.midi_editor.recorder.blocks_edits());
        });
    }
}

#[gpui::test]
fn midi_recording_worker_closure_distinguishes_unsubmitted_from_unknown_commit(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track: view.selected_track.unwrap(),
                state: hex_project::test_instrument_state().unwrap()
            }
        ))));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let binding = Arc::new(
            MidiTakeBinding::capture(&state.project, view.selected_track.unwrap(), clip).unwrap(),
        );
        let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
            start_frame: 1,
            end_frame: 10,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }]);
        view.midi_editor.recorder.notes = Some(Arc::clone(&notes));
        view.midi_editor.recorder.binding = Some(Arc::clone(&binding));
        view.midi_editor.recorder.mode = Mode::Committing;
        view.midi_editor.recorder.pending_commit = Some(77);
        let request = Request::CommitMidiTake {
            author_order: None,
            request_id: 77,
            project_generation: view.project_generation,
            revision: state.revision,
            binding,
            notes: Arc::clone(&notes),
            expressions: Arc::from([]),
            stop_frame: 11,
        };
        view.midi_service_disconnected();
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        assert!(view.status.contains("outcome unknown"));
        assert!(Arc::ptr_eq(
            view.midi_editor.recorder.notes.as_ref().unwrap(),
            &notes
        ));
        // A retained Closed(request) subsequently proves this particular queued
        // attempt was never submitted. Only that evidence makes Retry safe.
        view.midi_take_not_submitted(&request);
        assert!(view.midi_editor.recorder.mode == Mode::Ready);
        assert!(Arc::ptr_eq(
            view.midi_editor.recorder.notes.as_ref().unwrap(),
            &notes
        ));
        view.midi_editor.recorder.mode = Mode::Committing;
        view.midi_editor.recorder.pending_commit = Some(78);
        view.midi_service_disconnected();
        view.midi_take_not_submitted(&request); // wrong attempt cannot authorize retry
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        view.toggle_midi_recording();
        assert!(view.midi_editor.recorder.mode == Mode::Interrupted);
        view.discard_midi_take();
        assert!(!view.midi_editor.recorder.blocks_edits());
    });
}

#[gpui::test]
fn stopped_vst3_restore_is_admitted_and_defers_midi_take_commit_until_restored(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let track = view.selected_track.unwrap();
        let binding = Arc::new(MidiTakeBinding::capture(&state.project, track, clip).unwrap());
        let notes: Arc<[RecordedMidiNote]> = Arc::from([RecordedMidiNote {
            start_frame: 4_800,
            end_frame: 9_600,
            pitch: 64,
            channel: 0,
            velocity: 100,
        }]);
        view.midi_editor.recorder.binding = Some(binding);
        view.midi_editor.recorder.notes = Some(notes);
        view.midi_editor.recorder.stop_frame = Some(12_000);
        view.midi_editor.recorder.generation = view.project_generation;
        view.midi_editor.recorder.revision = state.revision;
        view.midi_editor.recorder.mode = Mode::Finishing;

        // While MIDI capture is still active/finishing on audio, stopped VST3
        // restore must wait (enter WaitingForEdits) so RestoreStoppedPlayback
        // is not submitted while publication_pending.recording_active() is set.
        assert!(view.midi_editor.recorder.blocks_edits());
        assert!(view.midi_editor.recorder.capture_active_on_audio());
        assert!(view.edit_pending());
        assert!(view.edit_pending_for_stopped_restore());
        assert!(!view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "blocked".into(),
            }
        ))));

        // Once Receipt::Finished drains on control (Mode::Ready), audio-side
        // capture is cleared so stopped VST3 restore is admitted even though
        // ordinary project edits remain blocked until CommitMidiTake finishes.
        view.midi_editor.recorder.mode = Mode::Ready;
        assert!(view.midi_editor.recorder.blocks_edits());
        assert!(!view.midi_editor.recorder.capture_active_on_audio());
        assert!(view.edit_pending());
        assert!(!view.edit_pending_for_stopped_restore());
        assert!(view.enqueue(Request::RestoreStoppedPlayback));
        view.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Preparing);

        // When the audio callback finishes the take while restoration is still
        // in flight, CommitMidiTake must defer instead of hitting an unavailable
        // stop-revoked native source.
        view.commit_midi_take();
        assert_eq!(view.midi_editor.recorder.mode, Mode::Ready);
        assert!(view.midi_editor.recorder.pending_commit.is_none());
        assert!(view.midi_editor.recorder.commit_deferred);
        assert!(view.midi_editor.recorder.needs_poll());

        // A paired WAV can finish draining after the MIDI take or restore.
        // Do not advance its source revision while audio is still in flight.
        view.recording.audio.set_test_blocks_edits(track, true);
        view.audio_pub.stopped_playback_restore = None;
        assert!(!view.tick_midi_recording());
        assert_eq!(view.midi_editor.recorder.mode, Mode::Ready);
        assert!(view.midi_editor.recorder.pending_commit.is_none());
        view.recording.audio.set_test_blocks_edits(track, false);
        assert!(view.tick_midi_recording());
        assert_eq!(view.midi_editor.recorder.mode, Mode::Committing);
        assert!(view.midi_editor.recorder.pending_commit.is_some());
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.midi_editor.recorder.mode, Mode::Idle);
        assert!(!view.midi_editor.recorder.blocks_edits());
        let state = view.state.as_ref().unwrap();
        let committed = state.project.midi_clip(clip).unwrap();
        assert_eq!(committed.notes().len(), 1);
        assert_eq!(committed.notes()[0].pitch(), 64);
    });
}

#[gpui::test]
fn live_midi_recording_paints_completed_and_held_notes_on_arrangement_lane(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, clip_id) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);

    editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap();
        let track = view.selected_track.unwrap();
        let grid = view.resolve_input_grid().unwrap();
        let binding =
            Arc::new(MidiTakeBinding::capture_track(&state.project, track, 0, grid).unwrap());
        let origin = hex_engine::midi_capture::MidiCaptureClock {
            content_frame: 0,
            performance_frame: 0,
            loop_pass: 0,
        };
        let input = hex_live_input::ComputerKeyboardInput::with_output_activation(Arc::new(
            Default::default(),
        ))
        .unwrap()
        .with_recording_support()
        .unwrap();
        let source = hex_engine::midi_capture::MidiCaptureSource::Computer {
            activation: input.begin_ordered_keys_on_control().unwrap(),
            key: 0,
            press_token: 1,
        };
        let mut take = MidiTake::new(0, 192_000, origin).unwrap();
        // Completed note: pitch 60, frames 4_800..14_400.
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 4_800,
                event: hex_engine::midi_capture::MidiCaptureEvent::On {
                    pitch: 60,
                    velocity: 100,
                },
            },
            4_800,
        )
        .unwrap();
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 1,
                performance_frame: 14_400,
                event: hex_engine::midi_capture::MidiCaptureEvent::Off,
            },
            14_400,
        )
        .unwrap();
        // Currently held note: pitch 64, started at 19_200, not yet released.
        take.push(
            hex_engine::midi_capture::AcceptedMidiNote {
                source,
                occurrence_id: 2,
                performance_frame: 19_200,
                event: hex_engine::midi_capture::MidiCaptureEvent::On {
                    pitch: 64,
                    velocity: 100,
                },
            },
            19_200,
        )
        .unwrap();

        view.midi_editor.recorder.generation = view.project_generation;
        view.midi_editor.recorder.revision = state.revision;
        view.midi_editor.recorder.binding = Some(binding);
        view.midi_editor.recorder.take = Some(take);
        view.midi_editor.recorder.mode = Mode::Capturing;

        let preview = view
            .live_midi_recording_preview_for_track(track)
            .expect("live preview must be available while capturing");
        assert!(view.live_midi_recording_preview(|_| false).is_none());
        assert!(std::ptr::eq(
            preview.completed,
            view.midi_editor.recorder.take.as_ref().unwrap().notes()
        ));
        let notes: Vec<_> = preview.notes().collect();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0], (4_800, 14_400, 60, false));
        assert_eq!(notes[1].0, 19_200);
        assert_eq!(notes[1].2, 64);
        assert!(notes[1].3);
        // The live piano overlay and an unquantized commit use the same
        // source origin when the beginning of the clip has been slipped.
        let mut slipped = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        let q = |n| hex_project::BeatTime::from_quarters(n).unwrap();
        slipped
            .execute(Command::from(hex_project::MidiCommand::SetMidiClipSource {
                clip: clip_id,
                source_length: q(8),
                source_start: q(2),
                loop_start: q(0),
                loop_end: q(8),
                looping: false,
                length: q(4),
            }))
            .unwrap();
        let project = slipped.project();
        let clip = project.midi_clip(clip_id).unwrap();
        let pitch = crate::editor::PitchViewport::default_for_height(480.0);
        let drawn = preview.piano_notes(clip, project.tempo_map(), pitch, 0..i128::MAX);
        // The coarse viewport check must agree with full projection even
        // for windows a single beat tick wide at each rounded boundary.
        for (note, _) in &drawn {
            for edge in [note.start.raw(), note.start.raw() + note.duration.raw()] {
                for delta in [-1, 0, 1] {
                    let left = i128::from(edge) + delta;
                    let expected: Vec<_> = drawn
                        .iter()
                        .filter(|(n, _)| {
                            i128::from(n.start.raw()) < left + 1
                                && i128::from(n.start.raw() + n.duration.raw()) > left
                        })
                        .copied()
                        .collect();
                    assert_eq!(
                        preview.piano_notes(clip, project.tempo_map(), pitch, left..left + 1),
                        expected
                    );
                }
            }
        }
        let target = MidiTakeBinding::capture(project, track, clip_id).unwrap();
        let Some(hex_project::MidiCommand::AddMidiNotes { notes, .. }) =
            hex_session::midi_recording::finish_take(project, &target, preview.completed, 19_200)
                .unwrap()
                .and_then(|cmd| cmd.as_midi().cloned())
        else {
            panic!("add notes")
        };
        assert_eq!(drawn[0].0.start, notes[0].start);
        assert_eq!(drawn[0].0.duration, notes[0].duration);
        assert!(
            preview
                .piano_notes(clip, project.tempo_map(), pitch, 0..i128::from(q(2).raw()))
                .is_empty()
        );
        let prior = [RecordedMidiNote {
            end_frame: 48_000,
            ..preview.completed[0]
        }];
        let wrapped = LiveMidiRecordingPreview {
            completed: &prior,
            cursor: 24_000,
            end_frame: 48_000,
            ..preview
        };
        assert_eq!(wrapped.notes().last(), Some((19_200, 24_000, 64, true)));
        cx.notify();
    });
    visual.run_until_parked();

    let clip_bounds = visual
        .debug_bounds("live-midi-recording-clip")
        .expect("live recording clip must paint on arrangement track lane");
    assert!(f32::from(clip_bounds.size.width) > 0.0);
    let note_bounds = visual
        .debug_bounds("live-midi-recording-notes")
        .expect("live recorded notes must paint inside live recording clip");
    assert!(f32::from(note_bounds.size.width) > 0.0);
}

#[gpui::test]
fn overdub_with_selected_clip_stays_open_ended_across_subsequent_clip_boundary(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use hex_project::{BeatTime, Command, MidiNoteInsert};
    use std::sync::Arc;

    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let (mut visual, editor, _environment, clip1) = fixture(cx);
    editor.update(&mut visual, |view, _| {
        let track = view.selected_track.unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);

    // Place a second clip right after clip1 so overdubbing from clip1 hits clip2.
    let (track, clip1_end_beat) = editor.read_with(&visual, |view, _| {
        let track = view.selected_track.unwrap();
        let c1 = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .find(|c| c.id() == clip1)
            .unwrap();
        (
            track,
            BeatTime::from_raw(c1.start().raw() + c1.length().raw()),
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithNotes {
                track,
                start: clip1_end_beat,
                length: BeatTime::from_quarters(4).unwrap(),
                notes: vec![MidiNoteInsert {
                    active: true,
                    start: BeatTime::ZERO,
                    duration: BeatTime::from_quarters(1).unwrap(),
                    pitch: 67,
                    channel: 0,
                    velocity: 90,
                }],
            }
        ))));
    });
    pump(&editor, &mut visual);

    let (project, generation, revision, clip1_end_frame) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let end_frame = state
            .project
            .tempo_map()
            .beat_to_frame(clip1_end_beat)
            .unwrap();
        (
            Arc::clone(&state.project),
            view.project_generation,
            state.revision,
            end_frame,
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
    let (mut output, mut backend) = super::lifecycle_tests::open_output();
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
        view.audio = Some(lifecycle_tests::audio(client));
        view.recording.computer_keyboard.enabled = true;
        view.selected_track = Some(track);
        view.selected_clip = Some(clip1);
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
        }
        view.toggle_midi_overdub();
        assert!(view.midi_overdub_enabled());

        // Start overdubbing with clip1 selected via transport record path (explicit track).
        view.toggle_midi_recording_for_track(Some(track));
        assert_eq!(view.midi_editor.recorder.mode, Mode::Preparing);
        let binding = view
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .expect("overdub binding");
        assert_eq!(
            binding.end_frame(),
            hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            "overdubbing with a selected clip must stay open-ended past clip1_end_frame ({clip1_end_frame}) so crossing into clip2 never auto-finishes or cuts off held notes"
        );
        // Verify a note held across clip1_end_frame into clip2 survives un-truncated and merges both clips.
        let sustained_start = clip1_end_frame / 2;
        let sustained_end = clip1_end_frame + 24_000;
        let cmd = hex_session::midi_recording::finish_take(
            &project,
            binding,
            &[RecordedMidiNote {
                start_frame: sustained_start,
                end_frame: sustained_end,
                pitch: 64,
                channel: 0,
                velocity: 100,
            }],
            sustained_end + 1_000,
        )
        .unwrap()
        .unwrap();
        let Some(hex_project::MidiCommand::PlaceMidiClipWithNotes { notes, .. }) =
            cmd.as_midi().cloned()
        else {
            panic!("expected merged clip command across clip1 and clip2");
        };
        let held_note = notes
            .iter()
            .find(|n| n.pitch == 64)
            .expect("sustained held note must be present");
        let expected_end_beat = project.tempo_map().frame_to_beat(sustained_end).unwrap();
        let expected_start_beat = project.tempo_map().frame_to_beat(sustained_start).unwrap();
        assert_eq!(
            held_note.start.raw() + held_note.duration.raw(),
            expected_end_beat.raw(),
            "held note must extend through release past clip1 boundary ({expected_start_beat:?}..{expected_end_beat:?})"
        );
        assert!(
            notes.iter().any(|n| n.pitch == 67),
            "existing clip2 notes must be preserved in merged overdub clip"
        );
        view.finish_midi_recording();
        view.cancel_computer_keyboard();
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        if let Some(pending) = view.audio_pub.pending_playback.take() {
            assert_eq!(pending.project_revision, revision);
        }
        // Also verify toggle_midi_recording() (no explicit track) stays open-ended.
        view.toggle_midi_recording();
        assert_eq!(
            view.midi_editor.recorder.mode,
            Mode::Preparing,
            "{:?}",
            view.error
        );
        let binding = view
            .midi_editor
            .recorder
            .binding
            .as_ref()
            .expect("overdub binding");
        assert_eq!(
            binding.end_frame(),
            hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            "toggle_midi_recording with overdub and selected clip must stay open-ended"
        );
        view.finish_midi_recording();
        view.cancel_computer_keyboard();
        view.audio.as_mut().unwrap().control.close();
        view.audio = None;
    });
    backend.close();
}
