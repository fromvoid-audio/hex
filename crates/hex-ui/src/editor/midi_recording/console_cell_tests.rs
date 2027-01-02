//! Record buttons in Console cells against a real audio output and worker.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use hex_project::{Command, SessionCellContent};
use std::time::Instant;

#[gpui::test]
fn an_armed_cell_records_until_pressed_again_and_then_plays_from_its_start(
    cx: &mut TestAppContext,
) {
    exercise_armed_midi_cell(cx, false);
}

#[gpui::test]
fn a_console_overdub_keeps_the_held_chord_when_the_arrangement_loop_is_switched_off(
    cx: &mut TestAppContext,
) {
    exercise_armed_midi_cell(cx, true);
}

fn exercise_armed_midi_cell(cx: &mut TestAppContext, wrap: bool) {
    let instrument = hex_project::TrackCommand::InsertTrackWithDevice {
        name: "keys".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Instrument,
        state: hex_project::test_instrument_state().unwrap(),
    };
    let mut commands = vec![Command::from(instrument)];
    if wrap {
        commands.push(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 12_288,
            enabled: true,
        }));
    }
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_section_support(cx, commands, false, true);
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    let scenes = editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Session;
        view.audio_detail.clip_view_open = false;
        cx.notify();
        let scenes = view.state.as_ref().unwrap().project.scenes();
        [scenes[0].id(), scenes[1].id()]
    });
    let selector = |kind: &str, scene: usize| -> &'static str {
        let (track, scene) = (track.value(), scenes[scene].value());
        Box::leak(format!("console-{kind}-cell-{track}-{scene}").into_boxed_str())
    };
    visual.run_until_parked();
    let toggle_arm = |visual: &mut VisualTestContext| {
        editor.update(visual, |view, cx| {
            view.toggle_track_arm(track, view.project_generation, false);
            cx.notify();
        });
        visual.run_until_parked();
    };
    let shows = |visual: &mut VisualTestContext, kind| {
        visual.debug_bounds(selector(kind, 0)).is_some()
            && visual.debug_bounds(selector(kind, 1)).is_some()
    };
    assert!(shows(&mut visual, "stop"));
    toggle_arm(&mut visual);
    assert!(shows(&mut visual, "record"));
    assert!(visual.debug_bounds(selector("stop", 0)).is_none());
    toggle_arm(&mut visual);
    assert!(shows(&mut visual, "stop"));
    toggle_arm(&mut visual);

    let join_pressure = std::cell::Cell::new(false);
    let mut wait = |visual: &mut VisualTestContext,
                    cx: &mut TestAppContext,
                    what: &str,
                    done: &dyn Fn(&EditorView) -> bool| {
        let deadline = crate::test_wait::hang_deadline();
        while !editor.read_with(visual, |view, _| done(view)) {
            let state = editor.read_with(visual, |view, _| {
                (
                    view.midi_editor.recorder.mode,
                    view.error.clone(),
                    view.status.clone(),
                )
            });
            assert!(
                Instant::now() < deadline,
                "{what} never happened: {state:?}"
            );
            // Keep the device quantum small while allowing several blocks per paint.
            for _ in 0..48 {
                // Only the direct path confirms delivery, which a take requires.
                fixture
                    .backend
                    .render_direct(&mut [[0.0; 2]; 64], &mut [0.0; 128])
                    .unwrap();
            }
            editor.update(cx, |view, cx| {
                // Refuse the first join at the real audio endpoint. A committed
                // edit alone must never release the audible take.
                let waiting = view.recording_cell() == Some((track, scenes[0]))
                    && !view.session_grid.cell_joins.is_empty()
                    && view.state.as_ref().is_some_and(|state| {
                        state.project.session_cell(track, scenes[0]).is_some()
                            && view.applied_project_revision() == Some(state.revision)
                    })
                    && !view.edit_pending()
                    && !view.audio_publication_pending();
                let start_next = waiting && !join_pressure.get();
                if start_next {
                    let control = &mut view.audio.as_mut().unwrap().control;
                    let full = (0..=hex_audio::prepared::ACTION_OUTCOME_CAPACITY).any(|_| {
                        control
                            .action_with_ticket(hex_engine::PlaybackAction::SetMetronome(false))
                            .is_err()
                    });
                    assert!(full);
                    join_pressure.set(true);
                }
                if view.tick(cx) {
                    cx.notify();
                }
                if start_next {
                    // The edit is accepted, but the first clip still owns its
                    // temporary loop. A count for the next cell is independent.
                    assert!(!view.pre_roll_enabled());
                    view.toggle_pre_roll();
                    view.toggle_cell_recording(track, scenes[1]);
                    assert_eq!(
                        view.recording_cell(),
                        Some((track, scenes[1])),
                        "{:?}",
                        view.error
                    );
                    assert!(view.count_remaining().is_some());
                    assert!(view.cancel_cell_start_on(track));
                    view.toggle_pre_roll();
                    assert!(view.count_remaining().is_none());
                    assert_eq!(view.recording_cell(), Some((track, scenes[0])));
                }
                if waiting {
                    let routes = view.current_route_snapshot().unwrap();
                    let entry = view
                        .session_grid
                        .routes
                        .entry_for_track(routes, true, track.value())
                        .unwrap();
                    if !matches!(
                        entry.owner,
                        hex_audio::prepared::SessionRouteOwner::Session { .. }
                    ) {
                        let cue = view
                            .cell_feedback(track, scenes[0])
                            .expect("the loop is still live");
                        assert!(cue.phase().is_some(), "{}", cue.label());
                        assert_eq!(
                            view.recording_cell(),
                            Some((track, scenes[0])),
                            "join withdrawn before audio confirmation"
                        );
                    }
                }
            });
            visual.run_until_parked();
        }
    };
    let press = |visual: &mut VisualTestContext, scene| {
        let at = visual.debug_bounds(selector("record", scene)).unwrap();
        visual.simulate_click(at.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    };
    let recording = |view: &EditorView| view.midi_editor.recorder.take.is_some();
    let performance = |view: &EditorView| {
        view.audio_status()
            .map_or(0, |status| status.performance_frame.load(Acquire))
    };
    let owner = |view: &EditorView| {
        let snapshot = view.current_route_snapshot()?;
        let entry = view
            .session_grid
            .routes
            .entry_for_track(snapshot, true, track.value())?;
        Some(entry.owner)
    };

    // A second press during pre-roll cancels before either the transport or take starts.
    let pre_roll = visual.debug_bounds("pre-roll-toggle").unwrap().center();
    visual.simulate_click(pre_roll, gpui::Modifiers::default());
    visual.run_until_parked();
    press(&mut visual, 0);
    assert!(visual.debug_bounds("pre-roll-4").is_some());
    assert!(visual.debug_bounds("midi-clip-view").is_some());
    press(&mut visual, 0);
    assert!(visual.debug_bounds("pre-roll-4").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(!view.desired_playing(false));
        assert!(view.recording_cell().is_none());
    });
    visual.simulate_click(pre_roll, gpui::Modifiers::default());
    visual.run_until_parked();

    // Pressing record starts the stopped transport first.
    press(&mut visual, 0);
    wait(&mut visual, cx, "recording", &recording);
    assert!(visual.debug_bounds("midi-clip-view").is_some());
    let surface = visual
        .debug_bounds("console-recording-clip")
        .expect("clip before the first note");
    let slot = visual
        .debug_bounds(Box::leak(
            format!("console-cell-{}-{}", track.value(), scenes[0].value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(slot.contains(&surface.center()));
    let recorded_notes = |visual: &mut VisualTestContext| {
        crate::editor::midi_thumbnail::rendered_note_layer(visual, "console-recording-notes")
    };
    assert!(recorded_notes(&mut visual).is_empty());
    let started = editor.read_with(&visual, |view, _| {
        assert_eq!(view.recording_cell(), Some((track, scenes[0])));
        performance(view)
    });
    // The next cell stays queued until its boundary. A second press
    // withdraws that switch without ending the active take.
    press(&mut visual, 1);
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.recording_cell(), Some((track, scenes[0])));
        view.refresh_cell_feedback();
        assert_eq!(
            view.cell_feedback(track, scenes[1]).unwrap().label(),
            "queued"
        );
    });
    press(&mut visual, 1);
    editor.read_with(&visual, |view, _| {
        assert!(view.midi_editor.recorder.next_cell.is_none());
    });
    editor.update(&mut visual, |view, _| {
        assert_eq!(view.recording_cell(), Some((track, scenes[0])));
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        input.set_key(0, Some((60, 100, 1))).unwrap();
    });
    wait(&mut visual, cx, "a held note", &|view| {
        performance(view) > started + 6_000
    });
    let layer = visual.debug_bounds("console-recording-notes").unwrap();
    assert!(surface.contains(&layer.center()));
    assert!(layer.left() > visual.debug_bounds(selector("record", 0)).unwrap().right());
    let editor_notes = |visual: &mut VisualTestContext| {
        let ink = visual.update(|_, cx| {
            gpui::Background::from(gpui::rgb(
                theme::ActiveTheme::get(cx).color(theme::PaletteRole::Primary),
            ))
        });
        visual
            .rendered_filled_quads("recording-editor-notes")
            .into_iter()
            .filter(|(_, color)| *color == ink)
            .collect::<Vec<_>>()
    };
    let first = editor_notes(&mut visual);
    assert_eq!(first.len(), 1);
    let early = recorded_notes(&mut visual);
    assert_eq!(early.len(), 1);
    wait(&mut visual, cx, "a longer gate", &|view| {
        performance(view) > started + 12_000
    });
    assert!(editor_notes(&mut visual)[0].0.right() > first[0].0.right());
    let held = recorded_notes(&mut visual);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].0.left(), early[0].0.left());
    assert!(held[0].0.right() > early[0].0.right());
    editor.update(&mut visual, |view, _| {
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        input.set_key(0, None).unwrap();
    });
    wait(&mut visual, cx, "release", &|view| {
        performance(view) > started + 16_000
    });
    let finished = editor_notes(&mut visual);
    let released = recorded_notes(&mut visual);
    assert_eq!(released.len(), 1);
    wait(&mut visual, cx, "silence", &|view| {
        performance(view) > started + 20_000
    });
    assert_eq!(finished.len(), 1);
    assert_eq!(finished, editor_notes(&mut visual));
    assert_eq!(released[0].0, recorded_notes(&mut visual)[0].0);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(track, scenes[0])
                .is_none()
        );
        assert!(view.live_midi_recording_preview_for_track(track).is_none());
    });
    // Well past one bar, so no fixed length ends the take.
    wait(&mut visual, cx, "a long take", &|view| {
        performance(view) > started + 110_000
    });
    assert_eq!(recorded_notes(&mut visual).len(), 1);
    assert_eq!(editor_notes(&mut visual).len(), 1);
    assert!(visual.debug_bounds("console-cell-recording").is_some());
    press(&mut visual, 0);
    wait(
        &mut visual,
        cx,
        "capture after the finish request",
        &|view| performance(view) > started + 115_000,
    );
    assert!(visual.debug_bounds("console-cell-finishing").is_some());
    editor.update(&mut visual, |view, _| {
        assert!(recording(view));
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        input.set_key(0, Some((64, 100, 1))).unwrap();
    });
    wait(&mut visual, cx, "the final note", &|view| {
        performance(view) > started + 120_000
    });
    let notes = editor_notes(&mut visual);
    assert_eq!(notes.len(), 2);
    assert_ne!(notes[0].0.top(), notes[1].0.top());
    editor.update(&mut visual, |view, _| {
        view.recording
            .computer_keyboard
            .input
            .as_ref()
            .unwrap()
            .set_key(0, None)
            .unwrap();
    });
    let clip = |view: &EditorView| {
        let project = &view.state.as_ref().unwrap().project;
        match project.session_cell(track, scenes[0]) {
            Some(SessionCellContent::Midi(clip)) => Some(clip.clone()),
            _ => None,
        }
    };
    wait(&mut visual, cx, "the launched clip", &|view| {
        clip(view).is_some_and(|clip| {
            owner(view)
                == Some(hex_audio::prepared::SessionRouteOwner::Session {
                    clip_id: clip.id().value(),
                })
        })
    });
    editor.read_with(&visual, |view, _| {
        assert!(
            join_pressure.get(),
            "the test must exercise admission pressure"
        );
        let clip = clip(view).unwrap();
        let notes = clip.source().notes();
        assert_eq!(
            (notes.len(), notes[0].pitch(), notes[1].pitch()),
            (2, 60, 64)
        );
        assert_eq!(
            clip.source().loop_end(),
            hex_project::BeatTime::from_ratio(8, 1).unwrap()
        );
        assert!(clip.source().looping());
        assert_eq!(clip.source().source_start(), hex_project::BeatTime::ZERO);
        assert!(!view.midi_editor.recorder.blocks_edits() && view.recording_cell().is_none());
        // The direct endpoint has no action ledger. A consumed join must
        // reconcile against the newly published route, not a stale silence.
        assert_eq!(view.status.as_str(), "recorded clip playing");
    });

    assert!(visual.debug_bounds("console-recording-clip").is_none());
    assert!(visual.debug_bounds("recording-editor-notes").is_none());
    assert!(visual.debug_bounds("midi-clip-view").is_some());
    assert!(visual.debug_bounds("console-recording-notes").is_none());
    assert!(visual.debug_bounds("console-cell-saved").is_some());
    // Explicit cell record must never replace a clip or silently overdub it.
    editor.update(&mut visual, |view, _| {
        view.select_session_cell(track, scenes[0]);
        view.trigger_console_action(hex_project::ConsolePadAction::RecordSelected);
        assert_eq!(
            view.error.take().as_deref(),
            Some("select an empty cell to record")
        );
        assert!(view.recording_cell().is_none());
        assert_eq!(clip(view).unwrap().source().notes().len(), 2);
    });
    // Overdub a chord on the launched clip. Its existing surface stays in place.
    let id = editor.update(&mut visual, |view, cx| {
        let id = clip(view).unwrap().id();
        view.select_session_midi(track, scenes[0], id);
        view.recording.mode.set_midi_record(true);
        view.recording.mode.set_midi_overdub(true);
        view.toggle_midi_recording();
        assert!(view.error.is_none(), "{:?}", view.error);
        cx.notify();
        id
    });
    wait(&mut visual, cx, "overdub", &recording);
    let overdub = editor.update(&mut visual, |view, _| {
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        input.set_key(0, Some((64, 100, 2))).unwrap();
        input.set_key(1, Some((67, 100, 3))).unwrap();
        performance(view)
    });
    wait(&mut visual, cx, "a held chord", &|view| {
        performance(view) > overdub + 6_000
    });
    if wrap {
        editor.update(&mut visual, |view, _| {
            assert!(view.midi_editor.recorder.permits_loop_toggle());
            view.toggle_loop();
            assert!(view.error.is_none(), "{:?}", view.error);
        });
        wait(
            &mut visual,
            cx,
            "switch the saved loop during overdub",
            &|view| {
                assert!(recording(view), "{:?}", view.error);
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .loop_region()
                    .is_some_and(|r| !r.enabled())
                    && !view.audio_publication_pending()
            },
        );
    }
    let existing = visual
        .debug_bounds(Box::leak(
            format!("console-clip-{}", id.value()).into_boxed_str(),
        ))
        .unwrap();
    assert!(
        existing.contains(
            &visual
                .debug_bounds("console-recording-notes")
                .unwrap()
                .center()
        )
    );
    let chord = recorded_notes(&mut visual);
    assert_eq!(chord.len(), 2);
    assert_ne!(chord[0].0.top(), chord[1].0.top());
    editor.update(&mut visual, |view, _| {
        assert!(view.live_midi_recording_preview_for_clip(id).is_none());
        let input = view.recording.computer_keyboard.input.as_ref().unwrap();
        input.set_key(0, None).unwrap();
        input.set_key(1, None).unwrap();
        view.finish_midi_recording();
    });
    wait(&mut visual, cx, "overdub commit", &|view| {
        !view.midi_editor.recorder.blocks_edits()
            && !view.edit_pending()
            && !view.audio_publication_pending()
    });
    assert!(visual.debug_bounds("console-recording-notes").is_none());
    editor.update(&mut visual, |view, _| {
        assert_eq!(clip(view).unwrap().source().notes().len(), 4);
        assert!(view.enqueue(Request::Undo));
    });
    wait(&mut visual, cx, "undo overdub", &|view| {
        clip(view).is_some_and(|clip| clip.source().notes().len() == 2)
            && !view.edit_pending()
            && !view.audio_publication_pending()
    });
    if wrap {
        // Undo removed just the layer and left the prior loop switch in place.
        editor.read_with(&visual, |view, _| {
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .loop_region()
                    .is_some_and(|r| !r.enabled())
            );
        });
        return;
    }
    // One undo removes it, and a cancelled or empty take adds nothing.
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    wait(&mut visual, cx, "the undo", &|view| {
        clip(view).is_none() && !view.edit_pending() && !view.audio_publication_pending()
    });
    visual.run_until_parked();
    press(&mut visual, 1);
    wait(&mut visual, cx, "a second take", &recording);
    // Closing the editor is respected while the take continues and finishes.
    let toggle = visual.debug_bounds("clip-view-toggle").unwrap().center();
    visual.simulate_click(toggle, gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("recording-editor-notes").is_none());
    // A mapped Cancel withdraws the queued finish without ending the take.
    press(&mut visual, 1);
    editor.update(&mut visual, |view, _| {
        assert!(view.session_grid.cell_recording.is_some());
        view.trigger_console_action(hex_project::ConsolePadAction::CancelQueued);
    });
    wait(&mut visual, cx, "the cancelled finish", &|view| {
        recording(view) && view.session_grid.cell_recording.is_none()
    });
    editor.update(&mut visual, |view, _| {
        view.select_session_cell(track, scenes[1]);
        view.trigger_console_action(hex_project::ConsolePadAction::RecordSelected);
        assert!(view.session_grid.cell_recording.is_some());
        view.trigger_console_action(hex_project::ConsolePadAction::CancelSelected);
    });
    wait(&mut visual, cx, "the selected cancellation", &|view| {
        recording(view) && view.session_grid.cell_recording.is_none()
    });
    // Track Stop wins over the second press, even before the grid arrives.
    press(&mut visual, 1);
    assert!(visual.debug_bounds("recording-editor-notes").is_none());
    editor.read_with(&visual, |view, _| {
        assert!(view.session_grid.cell_recording.is_some())
    });
    let stop: &'static str =
        Box::leak(format!("console-stop-track-{}", track.value()).into_boxed_str());
    let at = visual.debug_bounds(stop).unwrap().center();
    visual.simulate_click(at, gpui::Modifiers::default());
    wait(&mut visual, cx, "the empty take's end", &|view| {
        !view.midi_editor.recorder.blocks_edits() && view.recording_cell().is_none()
    });
    assert!(visual.debug_bounds("console-recording-clip").is_none());
    assert!(visual.debug_bounds("recording-editor-notes").is_none());
    editor.update(&mut visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .session_cells()
                .is_empty()
        );
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn an_armed_audio_cell_records_its_input_and_then_plays_it_in_a_loop(cx: &mut TestAppContext) {
    use hex_project::{RoutingCommand, RoutingOwner, TrackCommand};
    let root = crate::test_temp::TestTempDir::new("hex-console-take");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut fixture =
        crate::editor::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
            let project = edit(Command::from(TrackCommand::AddTrack {
                name: "print".into(),
            }));
            edit(Command::from(RoutingCommand::AssignTrackAudioInput {
                destination: project.tracks()[1].id(),
                source: Some(RoutingOwner::Track(project.tracks()[0].id())),
            }));
        });
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    let (track, scenes) = editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        // The take goes beside the saved project.
        assert!(view.enqueue(Request::SaveNew(root.join("set.hex"))));
        view.mode = EditorMode::Session;
        cx.notify();
        let project = &view.state.as_ref().unwrap().project;
        let scenes = [project.scenes()[0].id(), project.scenes()[1].id()];
        (project.tracks()[1].id(), scenes)
    });
    let selector = |kind: &str, scene: usize| -> &'static str {
        let (track, scene) = (track.value(), scenes[scene].value());
        Box::leak(format!("console-{kind}-cell-{track}-{scene}").into_boxed_str())
    };
    let mut offset = 0;
    let mut wait = |visual: &mut VisualTestContext,
                    cx: &mut TestAppContext,
                    what: &str,
                    done: &dyn Fn(&EditorView) -> bool| {
        let deadline = crate::test_wait::hang_deadline();
        while !editor.read_with(visual, |view, _| done(view)) {
            let state =
                editor.read_with(visual, |view, _| (view.error.clone(), view.status.clone()));
            assert!(
                Instant::now() < deadline,
                "{what} never happened: {state:?}"
            );
            // The file worker opens the sink independently. Let it run
            // before advancing this unpaced clock through the five-second
            // abandoned-start timeout. Keep the hang guard and require the
            // actual device punch at zero, even with a delayed editor poll.
            if editor.read_with(visual, |v, _| v.recording.audio.waiting_for_routed_writer()) {
                std::thread::yield_now();
                continue;
            }
            for _ in 0..24 {
                fixture
                    .backend
                    .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
                    .unwrap();
                offset += 64;
            }
            editor.update(cx, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
            });
            visual.run_until_parked();
        }
    };
    let press = |visual: &mut VisualTestContext, scene| {
        let at = visual.debug_bounds(selector("record", scene)).unwrap();
        visual.simulate_click(at.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    };
    let idle = |view: &EditorView| !view.edit_pending() && !view.audio_publication_pending();
    let performance = |view: &EditorView| {
        view.audio_status()
            .map_or(0, |status| status.performance_frame.load(Acquire))
    };
    let clip = |view: &EditorView| {
        let project = &view.state.as_ref().unwrap().project;
        match project.session_cell(track, scenes[0]) {
            Some(SessionCellContent::Audio(clip)) => Some(clip.clone()),
            _ => None,
        }
    };
    wait(&mut visual, cx, "the save", &|view| {
        idle(view) && view.state.as_ref().unwrap().document_path.is_some()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(selector("stop", 0)).is_some());
    editor.update(&mut visual, |view, cx| {
        view.toggle_track_arm(track, view.project_generation, false);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(selector("stop", 0)).is_none());

    // Pressing record starts the stopped transport first.
    editor.update(&mut visual, |view, _| {
        view.session_grid.quantization = hex_engine::LaunchQuantization::Quarter;
    });
    let pre_roll = visual.debug_bounds("pre-roll-toggle").unwrap().center();
    visual.simulate_click(pre_roll, gpui::Modifiers::default());
    visual.run_until_parked();
    press(&mut visual, 0);
    assert!(visual.debug_bounds("pre-roll-4").is_some());
    editor.read_with(&visual, |view, _| {
        assert!(!view.desired_playing(false));
        assert!(!view.recording.audio.blocks_edits());
    });
    wait(&mut visual, cx, "recording", &|view| {
        let audio = &view.recording.audio;
        audio.cell() == Some((track, scenes[0])) && !audio.preparing()
    });
    // Place both gestures relative to the device punch. A worker message
    // or a delayed paint can make the first visible frame much later.
    let started = editor.read_with(&visual, |view, _| {
        let control = &view.audio.as_ref().unwrap().control;
        let (punch, _) = control.console_punch().expect("confirmed audio start");
        assert_eq!(punch, 0, "stopped start at {}", performance(view));
        punch
    });
    assert!(visual.debug_bounds("session-audio-clip-view").is_some());
    let wave_columns = |visual: &mut VisualTestContext| {
        let ink = visual.update(|_, cx| {
            gpui::Background::from(gpui::rgb(
                theme::ActiveTheme::get(cx).color(theme::PaletteRole::Text),
            ))
        });
        visual
            .rendered_filled_quads("recording-editor-waveform")
            .into_iter()
            .filter(|(_, color)| *color == ink)
            .count()
    };
    wait(&mut visual, cx, "the first audio", &|view| {
        performance(view) > started + 10_000
    });
    let first = wave_columns(&mut visual);
    assert!(first > 1);
    let peaks = visual.rendered_filled_quads("console-recording-waveform");
    assert!(
        (2..=256).contains(&peaks.len()),
        "{} peak bins",
        peaks.len()
    );
    assert!(visual.debug_bounds("console-cell-recording").is_some());
    wait(&mut visual, cx, "a long take", &|view| {
        performance(view) > started + 30_000
    });
    assert!(wave_columns(&mut visual) > first);
    editor.update(&mut visual, |view, _| {
        view.session_grid.quantization = hex_engine::LaunchQuantization::Quarter;
    });
    let finish_request = editor.read_with(&visual, |view, _| performance(view));
    assert!(
        (30_000..48_000).contains(&finish_request),
        "finish gesture at {finish_request}"
    );
    press(&mut visual, 0);
    wait(&mut visual, cx, "the launched clip", &|view| {
        let Some((clip, snapshot)) = clip(view).zip(view.current_route_snapshot()) else {
            return false;
        };
        let routes = &view.session_grid.routes;
        routes
            .entry_for_track(snapshot, true, track.value())
            .is_some_and(|entry| {
                entry.owner
                    == hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: clip.id().value(),
                    }
            })
    });
    editor.read_with(&visual, |view, _| {
        let clip = clip(view).unwrap();
        assert_eq!(view.detail_clip_id(), Some(clip.id()));
        let cycle = clip.loop_range().unwrap();
        let route = view
            .session_grid
            .routes
            .entry_for_track(view.current_route_snapshot().unwrap(), true, track.value())
            .unwrap();
        assert_eq!(
            route.audio_launch_frame,
            Some(48_000),
            "finish gesture at {finish_request}"
        );
        assert_eq!(
            cycle.period(),
            Some(hex_project::BeatTime::from_quarters(2).unwrap())
        );
        assert!(clip.source_end() >= 48_000 - started);
        assert_eq!((cycle.start(), cycle.end()), (0, clip.source_end()));
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.track(track).unwrap().clips().is_empty());
        assert!(!view.recording.audio.blocks_edits() && view.recording_cell().is_none());
    });

    assert!(visual.debug_bounds("recording-editor-waveform").is_none());
    assert!(visual.debug_bounds("session-audio-clip-view").is_some());
    // One undo removes it, and a take cancelled before its input adds nothing.
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    wait(&mut visual, cx, "the undo", &|view| {
        clip(view).is_none() && idle(view)
    });
    visual.run_until_parked();
    press(&mut visual, 1);
    press(&mut visual, 1);
    wait(&mut visual, cx, "the cancelled take's end", &|view| {
        view.recording_cell().is_none() && idle(view)
    });
    assert!(visual.debug_bounds("recording-editor-waveform").is_none());
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.session_cells().is_empty());
    });
    fixture.finish(cx);
}

mod launch;
mod transport;
