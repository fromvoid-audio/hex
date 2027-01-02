//! Real Console record action, direct callback and resident worker.
use super::*;
use crate::editor::worker_ui_fixture::{WorkerUiFixture, open_with_setup};
use gpui::TestAppContext;
use hex_engine::LaunchQuantization;
use hex_project::{BeatTime, ClipCommand, TrackCommand, TrackDeviceSlot};
use std::time::Instant;

fn render(set: &mut WorkerUiFixture, mut frames: u64) {
    while frames > 0 {
        let n = frames.min(256) as usize;
        set.backend
            .render_direct(&mut [[0.0; 2]; 256][..n], &mut [0.0; 512][..2 * n])
            .unwrap();
        frames -= n as u64;
    }
}

fn wait(
    set: &mut WorkerUiFixture,
    cx: &mut TestAppContext,
    what: &str,
    done: impl Fn(&EditorView) -> bool,
) {
    wait_with_output(set, cx, what, done, |set| render(set, 64));
}

fn wait_with_output(
    set: &mut WorkerUiFixture,
    cx: &mut TestAppContext,
    what: &str,
    done: impl Fn(&EditorView) -> bool,
    mut output: impl FnMut(&mut WorkerUiFixture),
) {
    let end = crate::test_wait::hang_deadline();
    loop {
        output(set);
        let ready = set.editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "{what}: {:?}", v.error);
            assert!(
                Instant::now() < end,
                "{what} stalled: {:?} {}",
                v.midi_editor.recorder.mode,
                v.status
            );
            done(v)
        });
        if ready {
            return;
        }
        std::thread::yield_now();
    }
}

fn begin(
    cx: &mut TestAppContext,
    count: usize,
) -> (
    WorkerUiFixture,
    hex_project::TrackId,
    Vec<hex_project::SceneId>,
) {
    begin_tracks(cx, count, false)
}

fn begin_tracks(
    cx: &mut TestAppContext,
    count: usize,
    alternate: bool,
) -> (
    WorkerUiFixture,
    hex_project::TrackId,
    Vec<hex_project::SceneId>,
) {
    let mut set = open_with_setup(cx, false, true, None, false, |edit| {
        let p = edit(
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        );
        if alternate {
            edit(
                TrackCommand::InsertTrackWithDevice {
                    name: "second keys".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                }
                .into(),
            );
        }
        for i in p.scenes().len()..count {
            edit(
                ClipCommand::AddScene {
                    name: format!("take {i}"),
                }
                .into(),
            );
        }
    });
    let editor = set.editor.clone();
    let (track, scenes) = editor.update(cx, |v, _| {
        v.mode = EditorMode::Session;
        v.session_grid.quantization = LaunchQuantization::ThirtySecond;
        let p = &v.state.as_ref().unwrap().project;
        let track = p.tracks()[0].id();
        let scenes: Vec<_> = p.scenes().iter().map(|s| s.id()).collect();
        let other = p.tracks().last().unwrap().id();
        v.toggle_track_arm(track, v.project_generation, false);
        if alternate {
            v.toggle_track_arm(other, v.project_generation, true);
        }
        v.toggle_cell_recording(track, scenes[0]);
        (track, scenes)
    });
    wait(&mut set, cx, "capture", |v| {
        v.midi_editor.recorder.take.is_some()
    });
    (set, track, scenes)
}

#[gpui::test]
fn successive_console_takes_keep_their_own_pitches_and_launch_only_the_last_cell(
    cx: &mut TestAppContext,
) {
    exercise_slots(cx, false);
}

#[gpui::test]
fn alternating_midi_destinations_keep_their_own_pitches_and_last_launch(cx: &mut TestAppContext) {
    exercise_slots(cx, true);
}

fn exercise_slots(cx: &mut TestAppContext, alternate: bool) {
    const WIDTH: u64 = 3_000;
    let (mut set, track, scenes) = begin_tracks(cx, 17, alternate);
    let editor = set.editor.clone();
    let other = editor.read_with(cx, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .last()
            .unwrap()
            .id()
    });
    let slot = |i: usize| {
        if alternate {
            ([track, other][i % 2], scenes[i / 2])
        } else {
            (track, scenes[i])
        }
    };
    let (input, first) = editor.read_with(cx, |v, _| {
        let r = &v.midi_editor.recorder;
        (
            r.input.clone().unwrap(),
            r.take.as_ref().unwrap().first_frame(),
        )
    });
    for i in 0..16 {
        let (track, scene) = slot(i);
        let pitch = 48 + i as u8;
        input.set_key(0, Some((pitch, 100, i as u64 + 1))).unwrap();
        render(&mut set, 256);
        input.set_key(0, None).unwrap();
        render(&mut set, 256);
        let ahead = editor.update(cx, |v, cx| {
            v.tick(cx);
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
            let (preview, _) = v
                .live_midi_recording_preview_for_cell(track, scene, None)
                .unwrap();
            assert_eq!(preview.start_frame, first + i as u64 * WIDTH);
            assert_eq!(
                preview.cell_notes().map(|n| n.2).collect::<Vec<_>>(),
                [pitch]
            );
            assert!(v.state.as_ref().unwrap().project.session_cells().is_empty());
            if i == 0 {
                v.toggle_cell_recording(track, scenes[2]);
                assert!(v.error.is_none(), "could not queue a switch: {:?}", v.error);
                v.toggle_cell_recording(track, scenes[2]);
                assert!(v.error.is_none());
            }
            if i == 2 || i == 15 {
                v.toggle_cell_recording(track, if i == 2 { scenes[0] } else { scenes[16] });
                assert!(v.error.take().is_some());
            }
            let (next, row) = slot((i + 1).min(15));
            v.toggle_cell_recording(next, row);
            assert!(v.error.is_none(), "midi destination {i}: {:?}", v.error);
            if i < 15 {
                v.refresh_cell_feedback();
                assert_eq!(v.cell_feedback(next, row).unwrap().label(), "queued");
            }
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
            let at = v.audio_status().unwrap().performance_frame.load(Acquire);
            first + (i as u64 + 1) * WIDTH - at
        });
        // The entire cut and the beginning of the next cell go by without
        // a paint, worker request or poll. Delivery decides where notes go.
        render(&mut set, ahead + 128);
    }
    let idle = |v: &EditorView| {
        !v.midi_editor.recorder.blocks_edits()
            && !v.edit_pending()
            && !v.audio_publication_pending()
            && v.recording_cell().is_none()
    };
    wait(&mut set, cx, "final join", |v| {
        idle(v) && v.state.as_ref().unwrap().project.session_cells().len() == 16
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        for i in 0..16 {
            let (track, scene) = slot(i);
            let id = p.session_cell(track, scene).unwrap().clip_id().unwrap();
            let source = p.midi_source(id).unwrap();
            assert_eq!(source.loop_end(), BeatTime::from_ratio(1, 8).unwrap());
            assert_eq!(source.notes().len(), 1);
            assert_eq!(source.notes()[0].pitch(), 48 + i as u8);
            assert_eq!(source.notes()[0].start(), BeatTime::ZERO);
            if i == 15 {
                let routes = v.current_route_snapshot().unwrap();
                let entry = v
                    .session_grid
                    .routes
                    .entry_for_track(routes, true, track.value())
                    .unwrap();
                assert_eq!(
                    entry.owner,
                    hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: id.value()
                    }
                );
            }
        }
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    wait(&mut set, cx, "undo", |v| {
        idle(v) && v.state.as_ref().unwrap().project.session_cells().len() == 15
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert!(p.session_cell(slot(15).0, slot(15).1).is_none());
        assert!(p.session_cell(slot(14).0, slot(14).1).is_some());
    });
    set.finish(cx);
}

#[gpui::test]
fn undo_a_sealed_console_recording_before_the_editor_poll(cx: &mut TestAppContext) {
    for (with_note, refuse) in [(true, false), (false, false), (true, true)] {
        let (mut set, track, scenes) = begin(cx, 2);
        let editor = set.editor.clone();
        let (input, first) = editor.read_with(cx, |v, _| {
            let r = &v.midi_editor.recorder;
            (
                r.input.clone().unwrap(),
                r.take.as_ref().unwrap().first_frame(),
            )
        });

        if with_note {
            input.set_key(0, Some((60, 100, 1))).unwrap();
        }
        render(&mut set, 256);
        input.set_key(0, None).unwrap();
        render(&mut set, 256);
        let ahead = editor.update(cx, |v, cx| {
            v.tick(cx);
            v.toggle_cell_recording(track, scenes[0]);
            assert!(v.error.is_none(), "{:?}", v.error);
            assert!(!v.enqueue(Request::Undo), "an open take must stay open");
            assert!(v.error.take().is_some());
            let at = v.audio_status().unwrap().performance_frame.load(Acquire);
            first + 3000 - at
        });
        render(&mut set, ahead + 128);
        editor.update(cx, |v, _| {
            assert!(
                v.enqueue(Request::Undo),
                "undo after the cut was refused: {:?}",
                v.error
            );
            assert!(
                v.enqueue(Request::Undo),
                "repeating undo must not reach an older edit"
            );
        });
        if refuse {
            // Make the actual worker refuse this terminal as stale.
            editor.update(cx, |v, _| v.midi_editor.recorder.revision = u64::MAX);
            let deadline = crate::test_wait::hang_deadline();
            loop {
                render(&mut set, 64);
                if editor.update(cx, |v, cx| {
                    v.tick(cx);
                    assert!(Instant::now() < deadline, "refusal stalled: {:?}", v.status);
                    if v.midi_editor.recorder.mode != Mode::Ready
                        || v.midi_editor.recorder.pending_commit.is_some()
                    {
                        return false;
                    }
                    assert!(v.error.take().is_some());
                    assert!(v.session_grid.cell_recording.is_none());
                    assert!(
                        v.midi_editor
                            .recorder
                            .notes
                            .as_ref()
                            .is_some_and(|n| !n.is_empty())
                    );
                    v.discard_midi_take();
                    true
                }) {
                    break;
                }
                std::thread::yield_now();
            }
        }
        let idle = |v: &EditorView| {
            !v.midi_editor.recorder.blocks_edits()
                && !v.edit_pending()
                && !v.audio_publication_pending()
                && v.recording_cell().is_none()
        };
        wait(&mut set, cx, "undo recorded cell", |v| {
            idle(v)
                && v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .session_cell(track, scenes[0])
                    .is_none()
        });
        render(&mut set, 3200);
        editor.update(cx, |v, cx| {
            v.tick(cx);
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(p.scenes().len(), scenes.len());
            assert!(p.track(track).is_some());
            assert!(p.session_cells().is_empty());
            if let Some(snapshot) = v.current_route_snapshot()
                && let Some(entry) =
                    v.session_grid
                        .routes
                        .entry_for_track(snapshot, true, track.value())
            {
                assert!(!matches!(
                    entry.owner,
                    hex_audio::prepared::SessionRouteOwner::Session { .. }
                ));
            }
            if with_note && !refuse {
                assert!(v.enqueue(Request::Redo));
            }
        });
        if with_note && !refuse {
            wait(&mut set, cx, "restore recorded cell", |v| {
                idle(v) && v.state.as_ref().unwrap().project.session_cells().len() == 1
            });
            editor.read_with(cx, |v, _| {
                let p = &v.state.as_ref().unwrap().project;
                let id = p.session_cell(track, scenes[0]).unwrap().clip_id().unwrap();
                assert_eq!(p.midi_source(id).unwrap().notes()[0].pitch(), 60);
            });
        }
        set.finish(cx);
    }
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_records_the_instrument_and_print_once_and_undoes_the_pair(
    cx: &mut TestAppContext,
) {
    record_scene(cx, SceneEnd::Play);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_cancels_both_lanes_before_punch_and_can_rearm(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::CancelAndRetry);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_stop_before_the_cut_never_relaunches_either_lane(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::Stop);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_retains_the_notes_when_the_writer_fails(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::FailedWriter);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_includes_four_interface_pairs_in_the_same_undo(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::Physical)
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_audio_pairs_without_an_instrument(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::AudioOnly)
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn scene_trigger_refuses_an_incomplete_interface_without_starting(cx: &mut TestAppContext) {
    record_scene(cx, SceneEnd::ShortInput)
}

#[cfg(target_os = "macos")]
enum SceneEnd {
    AudioOnly,
    ShortInput,
    Physical,
    Play,
    CancelAndRetry,
    Stop,
    FailedWriter,
}

#[cfg(target_os = "macos")]
fn record_scene(cx: &mut TestAppContext, end: SceneEnd) {
    use hex_project::{RoutingCommand, RoutingOwner, SessionCellContent};
    let physical = matches!(
        end,
        SceneEnd::Physical | SceneEnd::AudioOnly | SceneEnd::ShortInput
    );
    let with_keys = !matches!(end, SceneEnd::AudioOnly);
    let mut observer = None;
    let root = crate::test_temp::TestTempDir::new("console-recorded-scene");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut set = open_with_setup(cx, false, true, None, false, |edit| {
        edit(
            TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }
            .into(),
        );
        let p = edit(
            TrackCommand::AddTrack {
                name: "print".into(),
            }
            .into(),
        );
        edit(
            RoutingCommand::AssignTrackAudioInput {
                destination: p.tracks()[1].id(),
                source: Some(RoutingOwner::Track(p.tracks()[0].id())),
            }
            .into(),
        );
        if physical {
            for index in 1..=4 {
                edit(
                    TrackCommand::AddTrack {
                        name: format!("pair {index}"),
                    }
                    .into(),
                );
            }
        }
        if p.scenes().is_empty() {
            edit(
                ClipCommand::AddScene {
                    name: "pass".into(),
                }
                .into(),
            );
        }
    });
    let editor = set.editor.clone();
    let (keys, print, row) = editor.update(cx, |v, _| {
        v.mode = EditorMode::Session;
        v.session_grid.quantization = LaunchQuantization::ThirtySecond;
        assert!(v.enqueue(Request::SaveNew(root.join("set.hex"))));
        let p = &v.state.as_ref().unwrap().project;
        (p.tracks()[0].id(), p.tracks()[1].id(), p.scenes()[0].id())
    });
    let idle = |v: &EditorView| {
        !v.edit_pending()
            && !v.audio_publication_pending()
            && !v.midi_editor.recorder.blocks_edits()
            && v.recording_cell().is_none()
    };
    wait(&mut set, cx, "save", |v| {
        idle(v) && v.state.as_ref().unwrap().document_path.is_some()
    });
    let handle = set.handle;
    let press = |cx: &mut TestAppContext| {
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        let selector = Box::leak(format!("console-record-scene-{}", row.value()).into_boxed_str());
        let target = visual
            .debug_bounds(selector)
            .expect("record button on armed scene");
        visual.simulate_click(target.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    };
    editor.update(cx, |v, _| {
        if with_keys {
            v.toggle_track_arm(keys, v.project_generation, false);
            v.toggle_track_arm(print, v.project_generation, true);
        }
        if physical {
            v.recording.audio.software_monitor = true;
            let n = if matches!(end, SceneEnd::ShortInput) {
                1
            } else {
                4
            };
            let pairs: Vec<_> = (0..n).map(|p| (p, true)).collect();
            let (setup, watch) = hex_audio::worker_fixture::monitored_scene_input(&pairs).unwrap();
            observer = Some(watch);
            v.midi_editor.recorder.test_scene_input = Some(setup);
            let project = std::sync::Arc::clone(&v.state.as_ref().unwrap().project);
            for t in project.tracks().iter().skip(2).rev() {
                v.toggle_track_arm(t.id(), v.project_generation, true);
            }
            v.toggle_scene_recording(row);
            assert!(
                v.error.is_none(),
                "six armed destinations were refused: {:?}",
                v.error
            );
            for t in project.tracks().iter().skip(if with_keys { 0 } else { 2 }) {
                assert!(v.is_scene_destination(t.id(), row))
            }
            return;
        }
        if matches!(end, SceneEnd::CancelAndRetry) {
            v.toggle_scene_recording(row);
            assert!(v.is_scene_destination(print, row));
            v.toggle_cell_recording(print, row);
            assert!(v.recording_scene().is_none());
            assert!(v.active_recording_cell().is_none());
            assert!(!v.midi_editor.recorder.blocks_edits());
        }
        if !matches!(end, SceneEnd::Play) {
            v.toggle_scene_recording(row);
        }
    });
    if physical {
        let observer = observer.unwrap();
        if matches!(end, SceneEnd::ShortInput) {
            let limit = crate::test_wait::hang_deadline();
            loop {
                render(&mut set, 64);
                if editor.update(cx, |v, cx| {
                    v.tick(cx);
                    assert!(Instant::now() < limit);
                    if let Some(why) = &v.error {
                        assert!(why.contains("interface"), "{why}");
                        assert!(v.recording_scene().is_none());
                        assert!(!v.edit_pending());
                        assert_eq!(
                            v.audio
                                .as_ref()
                                .unwrap()
                                .control
                                .console_capacity()
                                .unwrap()
                                .free_loops,
                            16
                        );
                        assert!(v.state.as_ref().unwrap().project.session_cells().is_empty());
                        return true;
                    }
                    false
                }) {
                    break;
                }
                std::thread::yield_now()
            }
            assert!(!observer.started());
        } else {
            finish_interface_scene(&mut set, cx, row, with_keys, observer);
        }
        set.finish(cx);
        return;
    }
    if matches!(end, SceneEnd::Play) {
        press(cx)
    }
    wait(&mut set, cx, "capture", |v| {
        assert!(
            v.recording_scene() == Some(row) && v.active_recording_cell() == Some((keys, row)),
            "scene lost before punch · {:?} · {} · transport requested {}",
            v.midi_editor.recorder.mode,
            v.status,
            v.desired_playing(false)
        );
        v.midi_editor.recorder.take.is_some()
    });
    let (input, first) = editor.read_with(cx, |v, _| {
        let r = &v.midi_editor.recorder;
        (
            r.input.clone().unwrap(),
            r.take.as_ref().unwrap().first_frame(),
        )
    });
    input.set_key(0, Some((67, 100, 1))).unwrap();
    render(&mut set, 512);
    input.set_key(0, None).unwrap();
    render(&mut set, 256);
    if matches!(end, SceneEnd::FailedWriter) {
        editor.update(cx, |v, cx| {
            v.tick(cx);
            let scene = v.midi_editor.recorder.scene.as_mut().unwrap();
            let (send, recv) = std::sync::mpsc::channel();
            send.send(Err(hex_audio::sample_recording::TakeWriteError::Storage(
                "recording volume offline".into(),
            )))
            .unwrap();
            scene.replace_writer(
                hex_audio::sample_recording::TakeWriteJob::from_test_receiver(recv),
            );
            v.tick(cx);
            assert!(
                v.error
                    .as_ref()
                    .is_some_and(|s| s.contains("volume offline")),
                "{:?}",
                v.error
            );
            assert_eq!(v.midi_editor.recorder.mode, Mode::Interrupted);
            assert!(v.midi_editor.recorder.take.is_some());
            assert!(v.state.as_ref().unwrap().project.session_cells().is_empty());
            assert!(v.persistence.audio_batch.is_none());
            v.discard_midi_take();
        });
        render(&mut set, 6100);
        editor.read_with(cx, |v, _| {
            assert_eq!(
                v.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .console_capacity()
                    .unwrap()
                    .free_loops,
                16
            )
        });
        set.finish(cx);
        return;
    }
    editor.update(cx, |v, cx| {
        v.tick(cx);
    });
    if matches!(end, SceneEnd::Play) {
        press(cx)
    } else {
        editor.update(cx, |v, _| v.toggle_scene_recording(row))
    }
    let at = editor.read_with(cx, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert!(
            v.session_grid.cell_recording.is_some(),
            "the second press must queue the armed scene finish"
        );
        v.audio_status().unwrap().performance_frame.load(Acquire)
    });
    if matches!(end, SceneEnd::Stop) {
        editor.update(cx, |v, _| v.stop_from_transport());
        render(&mut set, 9100);
        let mut blocks = 0;
        loop {
            blocks += 1;
            let settled = editor.update(cx, |v, cx| {
                v.tick(cx);
                let r = &v.midi_editor.recorder;
                assert!(
                    blocks < 4096,
                    "stop stalled · {:?} · {} · {:?} · commit deferred {} · awaiting edit {} · writer {:?}",
                    r.mode,v.status,v.error,r.commit_deferred,v.edit_pending(),
                    v.audio.as_ref().unwrap().control.sample_recording_phase()
                );
                assert!(v.session_grid.cell_joins.is_empty());
                matches!(r.mode, Mode::Interrupted | Mode::Idle | Mode::Ready)
                    && !r.commit_deferred
                    && v.worker_requests_pending==0
                    && v.pending_requests.is_empty()
            });
            if settled {
                break;
            }
            render(&mut set, 64);
            std::thread::yield_now();
        }
        editor.read_with(cx, |v, _| {
            assert!(!v.audio_status().unwrap().playing.load(Acquire));
            assert!(v.session_grid.cell_recording.is_none());
            assert_eq!(
                v.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .console_capacity()
                    .unwrap()
                    .free_loops,
                16
            );
            let p = &v.state.as_ref().unwrap().project;
            assert_eq!(
                p.session_cell(keys, row).is_some(),
                p.session_cell(print, row).is_some()
            );
        });
        editor.update(cx, |v, _| {
            assert!(
                v.audio
                    .as_ref()
                    .unwrap()
                    .control
                    .sample_recording_phase()
                    .is_none()
            );
            if v.midi_editor.recorder.mode == Mode::Interrupted {
                let r = &v.midi_editor.recorder;
                assert!(
                    r.notes.as_ref().is_some_and(|notes| !notes.is_empty()) || r.take.is_some()
                );
                assert!(v.error.as_ref().is_some_and(|e| e.contains("recorded")));
                // Retention intentionally blocks edits until recovery or an
                // explicit discard. Neither the old take nor a join may survive.
                v.discard_midi_take();
            }
            assert!(
                !v.edit_pending(),
                "an edit remained after stopping the scene"
            );
        });
        render(&mut set, 6100);
        editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(!v.audio_status().unwrap().playing.load(Acquire));
            assert!(v.session_grid.cell_joins.is_empty())
        });
        set.finish(cx);
        return;
    }
    // The device completes the cut and two full cycles before any editor poll.
    render(&mut set, first + 3 * 3000 + 64 - at);
    let free = editor.read_with(cx, |v, _| {
        v.audio
            .as_ref()
            .unwrap()
            .control
            .console_capacity()
            .unwrap()
            .free_loops
    });
    assert_eq!(
        free, 14,
        "both recordings must loop before the worker sees the result"
    );
    wait(&mut set, cx, "paired publication", |v| {
        idle(v)
            && v.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(keys, row)
                .is_some()
    });
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let routes = v.current_route_snapshot().unwrap();
        for track in [keys, print] {
            let id = project.session_cell(track, row).unwrap().clip_id().unwrap();
            let entry = v
                .session_grid
                .routes
                .entry_for_track(routes, true, track.value())
                .unwrap();
            assert_eq!(
                entry.owner,
                hex_audio::prepared::SessionRouteOwner::Session {
                    clip_id: id.value()
                }
            );
        }
        let midi = project
            .midi_source(project.session_cell(keys, row).unwrap().clip_id().unwrap())
            .unwrap();
        assert_eq!(midi.notes().len(), 1);
        assert_eq!(midi.notes()[0].pitch(), 67);
        let Some(SessionCellContent::Audio(clip)) = project.session_cell(print, row) else {
            panic!("missing print")
        };
        assert_eq!((clip.source_start(), clip.source_end()), (0, 3000));
        assert_eq!(clip.loop_range().unwrap().period(), Some(midi.loop_end()));
        assert!(project.asset(clip.asset()).unwrap().path().is_file());
    });
    editor.update(cx, |v, _| {
        v.toggle_scene_recording(row);
        assert!(v.error.take().is_some_and(|s| s.contains("empty")));
        assert!(v.recording_scene().is_none());
        assert_eq!(
            v.audio
                .as_ref()
                .unwrap()
                .control
                .console_capacity()
                .unwrap()
                .free_loops,
            16
        );
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    wait(&mut set, cx, "undo", |v| {
        idle(v) && v.state.as_ref().unwrap().project.session_cells().is_empty()
    });
    set.finish(cx);
}

#[cfg(target_os = "macos")]
fn finish_interface_scene(
    set: &mut WorkerUiFixture,
    cx: &mut TestAppContext,
    row: hex_project::SceneId,
    with_keys: bool,
    observer: hex_audio::worker_fixture::InputObserver,
) {
    use hex_project::SessionCellContent;
    let editor = set.editor.clone();
    let mut offset = 0;
    let render_clock = |set: &mut WorkerUiFixture, offset: &mut u32, frames: usize| {
        set.backend
            .render_recording_fixture(&mut [[0.0; 2]; 256][..frames], *offset)
            .unwrap();
        *offset += frames as u32;
    };
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let mode = editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "arming physical scene: {:?}", v.error);
            v.midi_editor.recorder.mode
        });
        if mode == Mode::Capturing {
            break;
        }
        render(set, 64);
        assert!(Instant::now() < deadline, "preparing scene {mode:?}");
        std::thread::yield_now();
    }
    while !observer.started() {
        assert!(
            Instant::now() < deadline,
            "writer never started the interface"
        );
        std::thread::yield_now();
    }
    let mut punched = None;
    while punched.is_none() {
        render_clock(set, &mut offset, 64);
        punched = editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "punch: {:?}", v.error);
            let audio = &v.audio.as_ref().unwrap().control;
            audio
                .console_punch()
                .filter(|(at, _)| v.audio_status().unwrap().performance_frame.load(Acquire) >= *at)
        });
        assert!(
            offset <= 4096,
            "input did not punch on the first ready grid"
        );
        std::thread::yield_now();
    }
    let first = punched.unwrap().0;
    let input = editor.read_with(cx, |v, _| v.midi_editor.recorder.input.clone());
    if with_keys {
        input
            .as_ref()
            .unwrap()
            .set_key(0, Some((67, 100, 1)))
            .unwrap()
    }
    render_clock(set, &mut offset, 256);
    if with_keys {
        input.as_ref().unwrap().set_key(0, None).unwrap()
    }
    render_clock(set, &mut offset, 256);
    editor.update(cx, |v, cx| {
        v.tick(cx);
        assert!(v.error.is_none(), "live performance: {:?}", v.error);
        v.toggle_scene_recording(row);
        assert!(v.error.is_none(), "finish: {:?}", v.error);
        assert!(v.session_grid.cell_recording.is_some());
    });
    let head = editor.read_with(cx, |v, _| {
        v.audio_status().unwrap().performance_frame.load(Acquire)
    });
    let mut remaining = first + 6100 - head;
    while remaining > 0 {
        let n = remaining.min(128) as usize;
        render_clock(set, &mut offset, n);
        remaining -= n as u64;
        std::thread::yield_now();
    }
    let expected = if with_keys { 6 } else { 4 };
    editor.read_with(cx, |v, _| {
        let room = v
            .audio
            .as_ref()
            .unwrap()
            .control
            .console_capacity()
            .unwrap();
        assert_eq!(
            room.free_loops,
            16 - expected,
            "every cell should be looping before publication"
        );
    });
    // The writer can still be draining a compensated print after every
    // loop has started. Keep the same device clock through its stop receipt.
    wait_with_output(
        set,
        cx,
        "publish interface scene",
        |v| {
            !v.edit_pending()
                && v.recording_cell().is_none()
                && v.session_grid.cell_joins.is_empty()
                && v.state.as_ref().unwrap().project.session_cells().len() == expected
        },
        |set| render_clock(set, &mut offset, 64),
    );
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let routes = v.current_route_snapshot().unwrap();
        for (i, t) in p
            .tracks()
            .iter()
            .enumerate()
            .skip(if with_keys { 0 } else { 2 })
        {
            let cell = p.session_cell(t.id(), row).unwrap();
            let id = cell.clip_id().unwrap();
            assert!(v.is_track_armed(t.id()));
            let entry = v
                .session_grid
                .routes
                .entry_for_track(routes, true, t.id().value())
                .unwrap();
            assert_eq!(
                entry.owner,
                hex_audio::prepared::SessionRouteOwner::Session {
                    clip_id: id.value()
                }
            );
            if i == 0 {
                let midi = p.midi_source(id).unwrap();
                assert_eq!(midi.notes().len(), 1);
                assert_eq!(midi.notes()[0].pitch(), 67);
                continue;
            }
            let SessionCellContent::Audio(clip) = cell else {
                panic!("missing audio destination")
            };
            assert_eq!((clip.source_start(), clip.source_end()), (0, 3000));
            assert!(clip.loop_range().unwrap().period().is_some());
            let pcm = hex_media::decode_wav_file(
                p.asset(clip.asset()).unwrap().path(),
                hex_media::Limits::new(65536, 4096),
            )
            .unwrap();
            let frames = pcm.audio().frames();
            assert_eq!(frames.len(), 3000);
            if i >= 2 {
                let first_channel = (i - 2) * 2 + 1;
                let sample = [first_channel as f32 / 16., (first_channel + 1) as f32 / 16.];
                assert!(
                    frames.iter().all(|&f| f == sample),
                    "pair in project column {i}"
                );
            }
        }
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    wait(set, cx, "undo interface scene", |v| {
        !v.edit_pending() && v.state.as_ref().unwrap().project.session_cells().is_empty()
    });
}

#[gpui::test]
fn cancel_selected_only_withdraws_the_matching_recording_destination(cx: &mut TestAppContext) {
    use hex_project::ConsolePadAction as Pad;
    let (mut set, track, scenes) = begin_tracks(cx, 3, true);
    let editor = set.editor.clone();
    editor.update(cx, |v, _| {
        let other = v.state.as_ref().unwrap().project.tracks()[1].id();
        v.toggle_cell_recording(other, scenes[1]);
        v.select_session_cell(track, scenes[0]);
        v.trigger_console_action(Pad::CancelSelected);
        assert!(
            v.midi_editor
                .recorder
                .next_cell
                .as_ref()
                .unwrap()
                .1
                .pending()
        );
        v.select_session_cell(other, scenes[1]);
        v.trigger_console_action(Pad::CancelSelected);
        assert!(v.midi_editor.recorder.next_cell.is_none());
        assert!(v.error.is_none(), "{:?}", v.error);
    });
    render(&mut set, 3_100);
    editor.update(cx, |v, cx| {
        v.tick(cx);
        assert_eq!(v.recording_cell(), Some((track, scenes[0])));
        assert!(v.midi_editor.recorder.take.is_some());
    });
}

#[gpui::test]
fn cancel_queued_respects_the_audio_clock_after_a_confirmed_switch(cx: &mut TestAppContext) {
    use hex_project::ConsolePadAction as Pad;
    let (mut set, track, scenes) = begin(cx, 3);
    let editor = set.editor.clone();
    for late in [false, true] {
        editor.update(cx, |v, _| {
            v.toggle_cell_recording(track, scenes[1]);
            assert!(
                v.midi_editor
                    .recorder
                    .next_cell
                    .as_ref()
                    .unwrap()
                    .1
                    .pending()
            );
            if !late {
                v.trigger_console_action(Pad::CancelQueued);
            }
        });
        render(&mut set, 3_100);
        editor.update(cx, |v, cx| {
            if late {
                assert!(
                    v.midi_editor
                        .recorder
                        .next_cell
                        .as_ref()
                        .unwrap()
                        .1
                        .confirmed()
                        .is_some()
                );
                v.trigger_console_action(Pad::CancelQueued);
            }
            v.tick(cx);
            assert!(v.error.is_none(), "{:?}", v.error);
            assert_eq!(v.recording_cell(), Some((track, scenes[usize::from(late)])));
            assert!(v.midi_editor.recorder.next_cell.is_none());
            assert!(v.midi_editor.recorder.take.is_some());
        });
    }
}
