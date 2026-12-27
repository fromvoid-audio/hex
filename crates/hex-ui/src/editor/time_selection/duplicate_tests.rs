//! Real worker and rendered shortcut regressions; no user project/audio output.
use super::*;
use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, Command, Created};
use hex_session::service::{Event, Request, Service};
use std::time::Duration;

fn next(service: &Service) -> Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(
            std::time::Instant::now() < until,
            "next: hang guard expired"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let until = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            !view.edit_pending()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "pump: hang guard expired"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[gpui::test]
fn command_d_duplicates_bounded_audio_midi_gaps_and_advances_scope_atomically(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let wav = files.wav("duplicate.wav", 48_000, 48_000);
    for scope in 0..3 {
        // A one-entry project-wide history also exercises repeated copies
        // whose descriptions and stack depth stay identical at capacity.
        let history_capacity = if scope == 2 { 1 } else { 32 };
        let service = Service::new(48_000, history_capacity, 8_000_000).unwrap();
        next(&service);
        service.submit(Request::Import(wav.clone())).unwrap();
        let audio_event = next(&service);
        let audio = audio_event.state.project.tracks()[0].id();
        let original_audio = audio_event.state.project.tracks()[0].clips()[0].clone();
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "midi".into(),
                },
            )))
            .unwrap();
        let added = next(&service);
        let midi = added.state.project.tracks()[1].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track: midi,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_raw(4 << 32),
                },
            )))
            .unwrap();
        let placed = next(&service);
        let Created::Clip(clip) = placed.created.unwrap() else {
            panic!("midi clip")
        };
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::AddMidiNote {
                    clip,
                    start: BeatTime::ZERO,
                    duration: BeatTime::from_raw(2 << 32),
                    pitch: 60,
                    channel: 0,
                    velocity: 100,
                },
            )))
            .unwrap();
        let event = next(&service);
        let before = event.state.project.snapshot();
        let original_midi = event.state.project.track(midi).unwrap().clone();
        let handle = *cx.add_window(|_, _| gpui::Empty);
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("offline duplicate test".into()))
                });
                editor.update(cx, |view, cx| {
                    view.state = Some(event.state);
                    view.selected_clip = Some(clip); // Time range must beat whole MIDI duplication.
                    view.interaction.time_selection = Some(TimeSelection {
                        anchor_track: Some(audio),
                        end_track: Some(if scope == 0 { audio } else { midi }),
                        anchor_frame: 12_000,
                        end_frame: 72_000,
                    });
                    view.interaction.time_selection_project_scope = scope == 2;
                    view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
                        track: Some(audio),
                        frame: 12_000,
                        generation: view.project_generation,
                        pulse_color: 0,
                        pulse_started: Instant::now(),
                    });
                    view.focus.focus(window);
                    cx.notify();
                });
                editor
            })
            .unwrap();
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let selection = |visual: &VisualTestContext| {
            editor.read_with(visual, |view, _| {
                let cursor = view.interaction.edit_cursor.unwrap();
                (
                    view.interaction.time_selection,
                    view.interaction.time_selection_project_scope,
                    cursor.track,
                    cursor.frame,
                )
            })
        };
        let source = selection(&visual);
        visual.simulate_keystrokes("cmd-d");
        pump(&editor, &mut visual);
        let destination = selection(&visual);
        let after = editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            let copied = p
                .track(audio)
                .unwrap()
                .clips()
                .iter()
                .find(|c| c.start() == 72_000)
                .expect("bounded audio copy");
            assert_eq!(copied.duration(), 36_000);
            assert_eq!(copied.source_offset(), 12_000);
            assert_eq!(copied.asset(), original_audio.asset());
            assert_ne!(copied.id(), original_audio.id());
            assert_eq!(
                p.track(audio)
                    .unwrap()
                    .clips()
                    .iter()
                    .find(|c| c.id() == original_audio.id())
                    .unwrap(),
                &original_audio
            );
            if scope == 0 {
                assert_eq!(p.track(midi).unwrap(), &original_midi);
            } else {
                let fragment = p
                    .track(midi)
                    .unwrap()
                    .midi_clips()
                    .iter()
                    .find(|c| p.tempo_map().beat_to_frame(c.start()).unwrap() == 72_000)
                    .expect("partial MIDI copy");
                assert_ne!(fragment.id(), clip);
                assert_eq!(
                    p.tempo_map().beat_to_frame(fragment.length()).unwrap(),
                    60_000
                );
                assert_eq!(fragment.notes().len(), 1);
                assert_eq!(fragment.notes()[0].start(), BeatTime::ZERO);
                assert_eq!(
                    p.tempo_map()
                        .beat_to_frame(fragment.notes()[0].duration())
                        .unwrap(),
                    36_000
                );
                assert_eq!(fragment.notes()[0].pitch(), 60);
                assert_ne!(
                    fragment.notes()[0].id(),
                    original_midi.midi_clips()[0].notes()[0].id()
                );
            }
            let range = view.normalized_time_selection().unwrap();
            assert_eq!((range.start(), range.end()), (72_000, 132_000));
            assert_eq!(view.interaction.time_selection_project_scope, scope == 2);
            p.snapshot()
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let mut expected = before.clone();
            expected.next_id = after.next_id;
            assert_eq!(
                view.state.as_ref().unwrap().project.snapshot(),
                expected,
                "single Undo restores all source/destination rows"
            );
        });
        assert_eq!(
            selection(&visual),
            source,
            "Undo also restores the source range"
        );
        visual.simulate_keystrokes("cmd-shift-z");
        pump(&editor, &mut visual);
        assert_eq!(selection(&visual), destination, "Redo reselects the copy");
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
        });
        visual.simulate_keystrokes("cmd-d");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let range = view.normalized_time_selection().unwrap();
            assert_eq!((range.start(), range.end()), (132_000, 192_000));
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(audio)
                    .unwrap()
                    .clips()
                    .iter()
                    .any(|c| c.start() == 132_000 && c.duration() == 36_000)
            );
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        assert_eq!(selection(&visual), destination, "Undo the second copy");
        visual.update(|window, cx| {
            editor.read_with(cx, |view, _| view.browser.search.read(cx).focus(window))
        });
        visual.run_until_parked();
        let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
        visual.simulate_keystrokes("cmd-d");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().revision,
                revision,
                "browser text owns focus"
            )
        });
    }
}

#[gpui::test]
fn command_d_refuses_overflow_and_pending_time_edits(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (project, audio, _, _clip) = crate::editor::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        crate::editor::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.run_until_parked();
    for pending in [false, true] {
        visual.update(|window, cx| {
            editor.update(cx, |view, _| {
                view.interaction.time_selection = Some(TimeSelection {
                    anchor_track: Some(audio),
                    end_track: Some(audio),
                    anchor_frame: if pending { 12_000 } else { u64::MAX - 1 },
                    end_frame: if pending { 24_000 } else { u64::MAX },
                });
                view.worker_requests_pending = usize::from(pending);
                assert!(view.duplicate_time_selection(window));
                assert!(view.test_probes.last_enqueued_edit.is_none());
                assert!(view.interaction.pending_time_range_move.is_none());
                assert!(view.error.is_some());
                view.worker_requests_pending = 0;
            })
        });
    }
}

#[gpui::test]
fn pointer_time_range_move_uses_receipt_across_earlier_ack_repaints_and_refusal(
    cx: &mut TestAppContext,
) {
    let (project, audio, _, _clip) = crate::editor::clip_drag_ui_test::audio_project();
    let (handle, editor) =
        crate::editor::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let source = hex_project::TimeRange::new(vec![audio], 0, 48_000).unwrap();
    let destination = hex_project::TimeRange::new(vec![audio], 48_000, 96_000).unwrap();

    // Simulate a pointer MoveTimeRange admitted behind an earlier in-flight request.
    let (source_revision, state_arc) = editor.update(&mut visual, |view, cx| {
        let state = view.state.as_ref().unwrap().clone();
        let source_revision = state.revision;
        view.interaction.time_selection = Some(TimeSelection {
            anchor_track: Some(audio),
            end_track: Some(audio),
            anchor_frame: source.start(),
            end_frame: source.end(),
        });
        view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
            track: Some(audio),
            frame: source.start(),
            generation: view.project_generation,
            pulse_color: 0,
            pulse_started: std::time::Instant::now(),
        });
        // Seed one earlier in-flight request before finishing the pointer move.
        let mut receipt = crate::editor::pending_edit::Receipt::new(view.project_generation);
        assert!(receipt.submitted(2));
        view.worker_requests_pending = 2;
        view.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
            receipt,
            source: source.clone(),
            destination: PendingTimeRangeDestination::Existing {
                range: destination.clone(),
                first_index: 0,
                last_index: 0,
            },
            project_scope: false,
            source_revision,
            selection_intent_epoch: view.interaction.selection_intent_epoch.unwrap(),
            copy_modifier: false,
            keyboard: None,
        });
        cx.notify();
        (source_revision, state)
    });
    visual.run_until_parked();

    // First completion belongs to the earlier unrelated request (same revision):
    // must NOT drop pending_time_range_move or flicker across completed repaints.
    let mut earlier_event =
        crate::editor::arrangement_main_track_ui_test::completed_event(&state_arc);
    earlier_event.state = std::sync::Arc::clone(&state_arc);
    editor.update(&mut visual, |view, cx| {
        view.move_time_selection_complete(&earlier_event);
        assert!(
            view.interaction.pending_time_range_move.is_some(),
            "earlier unrelated completion must not retire pointer pending_time_range_move"
        );
        assert_eq!(view.normalized_time_selection().as_ref(), Some(&source));
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.interaction.pending_time_range_move.is_some(),
            "pointer move preview must survive repaints until its own terminal arrives"
        );
    });

    // Second completion is the pointer move's own terminal: retires preview and
    // advances selection to destination in one receive.
    let move_terminal = crate::editor::arrangement_main_track_ui_test::completed_event(&state_arc);
    editor.update(&mut visual, |view, cx| {
        view.move_time_selection_complete(&move_terminal);
        assert!(view.interaction.pending_time_range_move.is_none());
        assert_eq!(
            view.normalized_time_selection().as_ref(),
            Some(&destination),
            "terminal must advance selection to destination in one receive"
        );
        cx.notify();
    });
    visual.run_until_parked();

    // Submission refusal must retire queued pointer MoveTimeRange and CopyTimeRangeTo custodies.
    for copy_modifier in [false, true] {
        editor.update(&mut visual, |view, _| {
            let cmd = if copy_modifier {
                hex_project::Command::from(hex_project::ClipCommand::CopyTimeRangeTo {
                    range: source.clone(),
                    track: audio,
                    frame: destination.start(),
                })
            } else {
                hex_project::Command::from(hex_project::ClipCommand::MoveTimeRange {
                    range: source.clone(),
                    track: audio,
                    frame: destination.start(),
                })
            };
            let request = hex_session::service::Request::Edit(cmd);
            view.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
                receipt: crate::editor::pending_edit::Receipt::new(view.project_generation),
                source: source.clone(),
                destination: PendingTimeRangeDestination::Existing {
                    range: destination.clone(),
                    first_index: 0,
                    last_index: 0,
                },
                project_scope: false,
                source_revision,
                selection_intent_epoch: view.interaction.selection_intent_epoch.unwrap(),
                copy_modifier,
                keyboard: None,
            });
            assert!(view.pending_time_range_move_matches(&request));
            assert!(view.retire_unsubmitted_request(&request, Some("refused")));
            assert!(
                view.interaction.pending_time_range_move.is_none(),
                "submission refusal must clear pointer pending_time_range_move (copy={copy_modifier})"
            );
        });
    }
}

fn audio_and_midi_drag_fixture(
    cx: &mut TestAppContext,
    wav_name: &str,
    selection: impl FnOnce(TrackId, TrackId) -> TimeSelection,
) -> (
    crate::editor::external_audio_drop_ui_test::BatchFiles,
    Entity<EditorView>,
    VisualTestContext,
    TrackId,
    TrackId,
) {
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let wav = files.wav(wav_name, 48_000, 96_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(wav)).unwrap();
    let audio = next(&service).state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            },
        )))
        .unwrap();
    let midi = next(&service).state.project.tracks()[1].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track: midi,
                start: BeatTime::ZERO,
                length: BeatTime::from_raw(4 << 32),
            },
        )))
        .unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "target".into(),
            },
        )))
        .unwrap();
    let event = next(&service);
    let initial_selection = selection(audio, midi);
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline drag test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                view.interaction.time_selection = Some(initial_selection);
                view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor {
                    track: initial_selection.anchor_track,
                    frame: initial_selection.anchor_frame,
                    generation: view.project_generation,
                    pulse_color: 0,
                    pulse_started: Instant::now(),
                });
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    (files, editor, visual, audio, midi)
}

#[gpui::test]
fn time_selection_drag_between_tracks_renders_insert_line_retains_delayed_ack_and_commits_new_track(
    cx: &mut TestAppContext,
) {
    let (_files, editor, mut visual, audio, midi) =
        audio_and_midi_drag_fixture(cx, "slice-between.wav", |audio, _| TimeSelection {
            anchor_track: Some(audio),
            end_track: Some(audio),
            anchor_frame: 24_000,
            end_frame: 72_000,
        });

    editor.update(&mut visual, |view, _| {
        view.settings.track_defaults.set_test_split_fade(true, 5)
    });
    let (grab_x, grab_y, seam_y) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let viewport = view.visible_viewport(state.timeline_frames);
        let t0 = *view.timeline_caches.drag_lanes.get(&audio).unwrap();
        let t0_full = view.painted_track_drop_lane(audio).unwrap();
        let t1_full = view.painted_track_drop_lane(midi).unwrap();
        let grab_x = t0.left + (36_000 - viewport.start) as f32 / viewport.length as f32 * t0.width;
        let grab_y = t0.top + header_hit_height(t0.height) * 0.5;
        let seam_y = (t0_full.top + t0_full.height + t1_full.top) * 0.5;
        (grab_x, grab_y, seam_y)
    });

    // Drag onto the seam between t0 and t1: track-insert-preview must appear.
    editor.update(&mut visual, |view, cx| {
        assert!(view.begin_time_range_move_gesture(grab_x, grab_y));
        assert!(view.update_time_range_move_gesture(grab_x + 40.0, seam_y, true));
        assert!(
            view.time_range_move_display().is_none(),
            "new-track seam drop must not show an existing-track overlay"
        );
        assert!(view.time_range_move_insertion_line_y().is_some());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("track-insert-preview").is_some(),
        "dragging a time selection onto the seam between tracks must paint track-insert-preview"
    );

    // Release and repaint BEFORE draining worker completion: delayed ACK must keep the insert line.
    editor.update(&mut visual, |view, cx| {
        assert!(view.finish_time_range_move_gesture());
        assert!(matches!(
            view.interaction
                .pending_time_range_move
                .as_ref()
                .map(|pending| &pending.destination),
            Some(PendingTimeRangeDestination::NewTracks {
                before_track: Some(before),
                ..
            }) if *before == midi
        ));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("track-insert-preview").is_some(),
        "track-insert-preview must persist across repaints during delayed ACK without flicker"
    );

    // Drain worker completion: new track is inserted between audio and midi with the moved slice.
    pump(&editor, &mut visual);
    let created = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.interaction.pending_time_range_move.is_none());
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.tracks().len(), 3);
        let created = project.tracks()[1].id();
        assert_eq!(project.tracks()[0].id(), audio);
        assert_eq!(project.tracks()[2].id(), midi);
        assert_eq!(project.track(created).unwrap().clips().len(), 1);
        assert_eq!(
            project.track(created).unwrap().clips()[0].duration(),
            48_000
        );
        let fade = project.track(created).unwrap().clips()[0].fade();
        assert_eq!((fade.fade_in(), fade.fade_out()), (240, 240));
        // Source audio clip was split around [24_000, 72_000).
        let remaining = project.track(audio).unwrap().clips();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].fade().fade_out(), 240);
        assert_eq!(remaining[1].fade().fade_in(), 240);
        let selection = view
            .normalized_time_selection()
            .expect("selection on new track");
        assert_eq!(selection.tracks(), &[created]);
        assert_eq!(selection.duration(), 48_000);
        created
    });
    assert!(visual.debug_bounds("track-insert-preview").is_none());

    // Single undo removes the created track and restores the unsplit source clip.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.tracks().len(), 2);
        assert!(project.track(created).is_none());
        assert_eq!(project.track(audio).unwrap().clips().len(), 1);
        assert_eq!(project.track(audio).unwrap().clips()[0].duration(), 96_000);
    });
}

#[gpui::test]
fn multitrack_time_selection_option_drag_to_tail_copies_into_new_tracks_and_handles_refusal(
    cx: &mut TestAppContext,
) {
    let (_files, editor, mut visual, audio, midi) =
        audio_and_midi_drag_fixture(cx, "multi-tail.wav", |audio, midi| TimeSelection {
            anchor_track: Some(audio),
            end_track: Some(midi),
            anchor_frame: 0,
            end_frame: 48_000,
        });

    let (grab_x, grab_y, tail_y, source, source_revision) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let viewport = view.visible_viewport(state.timeline_frames);
        let t0 = *view.timeline_caches.drag_lanes.get(&audio).unwrap();
        let t1_full = view.painted_track_drop_lane(midi).unwrap();
        let grab_x = t0.left + (12_000 - viewport.start) as f32 / viewport.length as f32 * t0.width;
        let grab_y = t0.top + header_hit_height(t0.height) * 0.5;
        let tail_y = t1_full.top + t1_full.height + 12.0;
        (
            grab_x,
            grab_y,
            tail_y,
            view.normalized_time_selection().unwrap(),
            state.revision,
        )
    });

    // Submission refusal retires queued NewTracks custodies for both move and copy.
    for copy_modifier in [false, true] {
        editor.update(&mut visual, |view, _| {
            let cmd = if copy_modifier {
                Command::from(hex_project::ClipCommand::CopyTimeRangeToNewTracks {
                    range: source.clone(),
                    before_track: None,
                    frame: 24_000,
                    initial_gain: None,
                })
            } else {
                Command::from(hex_project::ClipCommand::MoveTimeRangeToNewTracks {
                    range: source.clone(),
                    before_track: None,
                    frame: 24_000,
                    initial_gain: None,
                })
            };
            let request = Request::Edit(cmd);
            view.interaction.pending_time_range_move = Some(PendingTimeRangeMove {
                receipt: crate::editor::pending_edit::Receipt::new(view.project_generation),
                source: source.clone(),
                destination: PendingTimeRangeDestination::NewTracks {
                    before_track: None,
                    insertion_line_y: tail_y,
                    start_frame: 24_000,
                    end_frame: 72_000,
                },
                project_scope: false,
                source_revision,
                selection_intent_epoch: view.interaction.selection_intent_epoch.unwrap(),
                copy_modifier,
                keyboard: None,
            });
            assert!(view.pending_time_range_move_matches(&request));
            assert!(view.retire_unsubmitted_request(&request, Some("refused")));
            assert!(view.interaction.pending_time_range_move.is_none());
        });
    }

    // Option-drag [audio, midi] into the tail below the last track: appends 2 new tracks.
    editor.update(&mut visual, |view, cx| {
        assert!(view.begin_time_range_move_gesture(grab_x, grab_y));
        assert!(view.update_time_range_copy_modifier(true));
        assert!(view.update_time_range_move_gesture(grab_x + 24.0, tail_y, true));
        assert!(view.time_range_move_insertion_line_y().is_some());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("track-insert-preview").is_some());

    editor.update(&mut visual, |view, cx| {
        assert!(view.finish_time_range_move_gesture());
        cx.notify();
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.tracks().len(), 4);
        let first = project.tracks()[2].id();
        let last = project.tracks()[3].id();
        // Original audio and midi tracks remain intact under Option-copy.
        assert_eq!(project.track(audio).unwrap().clips().len(), 1);
        assert_eq!(project.track(midi).unwrap().midi_clips().len(), 1);
        // Appended tracks receive the copied audio and MIDI slices in row order.
        assert_eq!(project.track(first).unwrap().clips().len(), 1);
        assert_eq!(project.track(last).unwrap().midi_clips().len(), 1);
        let selection = view
            .normalized_time_selection()
            .expect("selection on appended tracks");
        assert_eq!(selection.tracks(), &[first, last]);
    });
}

#[gpui::test]
fn tab_during_range_drag_copies_only_selected_audio_and_midi_to_console(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};
    use hex_project::SessionCellContent;
    let (_files, editor, mut visual, audio, midi) =
        audio_and_midi_drag_fixture(cx, "console-range.wav", |audio, midi| TimeSelection {
            anchor_track: Some(audio),
            end_track: Some(midi),
            anchor_frame: 24_000,
            end_frame: 72_000,
        });
    let (grab, scene, before) = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let viewport = view.visible_viewport(state.timeline_frames);
        let lane = view.timeline_caches.drag_lanes[&audio];
        let x = lane.left + (36_000 - viewport.start) as f32 / viewport.length as f32 * lane.width;
        (
            point(px(x), px(lane.top + header_hit_height(lane.height) * 0.5)),
            state.project.scenes()[0].id(),
            state.project.clone(),
        )
    });
    let mods = Modifiers::default();
    visual.simulate_mouse_down(grab, MouseButton::Left, mods);
    visual.simulate_mouse_move(grab + point(px(14.), px(0.)), MouseButton::Left, mods);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.time_range_move_gesture.is_some())
    });
    for mode in [
        crate::editor::EditorMode::Session,
        crate::editor::EditorMode::Arrangement,
        crate::editor::EditorMode::Session,
    ] {
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.mode, mode);
            assert!(
                view.interaction.time_range_move_gesture.is_some(),
                "tick retired the held range"
            );
        });
    }
    let at = visual
        .debug_bounds(Box::leak(
            format!("console-cell-{}-{}", audio.value(), scene.value()).into_boxed_str(),
        ))
        .expect("Console after Tab")
        .center();
    visual.simulate_mouse_move(at, MouseButton::Left, mods);
    visual.simulate_mouse_up(at, MouseButton::Left, mods);
    editor.read_with(&visual, |view, _| {
        assert!(view.edit_pending(), "release missed cell: {:?}", view.error);
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.interaction.time_range_move_gesture.is_none());
        let project = &view.state.as_ref().unwrap().project;
        let Some(SessionCellContent::Audio(copy)) = project.session_cell(audio, scene) else {
            panic!("missing audio copy: {:?}", view.error)
        };
        assert_eq!((copy.source_start(), copy.source_end()), (24_000, 72_000));
        let Some(SessionCellContent::Midi(copy)) = project.session_cell(midi, scene) else {
            panic!("missing midi copy")
        };
        assert_eq!(
            copy.source().source_length(),
            BeatTime::from_quarters(2).unwrap()
        );
        assert_eq!(project.tracks(), before.tracks());
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.session_cell(audio, scene).is_none());
        assert!(project.session_cell(midi, scene).is_none());
    });
}
