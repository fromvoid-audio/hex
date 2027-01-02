use super::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext, point};
use std::{path::PathBuf, sync::Arc};

#[gpui::test]
fn external_audio_drop_uses_regular_lane_and_gap_import_contracts(cx: &mut TestAppContext) {
    for (gap, alt) in [(false, false), (true, false), (false, true)] {
        let (project, source, target, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let source_lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", source.value()).into_boxed_str(),
            ))
            .expect("source lane");
        let lane = visual
            .debug_bounds(Box::leak(
                format!("arrangement-lane-{}", target.value()).into_boxed_str(),
            ))
            .expect("empty target lane");
        let pointer = point(
            lane.origin.x + lane.size.width * 0.5,
            if gap {
                source_lane.bottom_left().y
            } else {
                lane.origin.y + lane.size.height * 0.5
            },
        );
        visual.simulate_mouse_move(
            pointer,
            None,
            Modifiers {
                alt,
                ..Default::default()
            },
        );
        let path = PathBuf::from("/Original Case/Loop.WAV");
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.drop_external_audio_paths(std::slice::from_ref(&path), window, cx)
            });
        })
        .expect("native path adapter");
        editor.read_with(cx, |view, _| {
            if gap || alt {
                let (retained, before, _) = view
                    .test_probes
                    .last_enqueued_import_to_new_track
                    .as_ref()
                    .expect("gap creates track");
                assert_eq!(retained, &path);
                assert_eq!(*before, Some(target));
                assert!(view.test_probes.last_enqueued_import_to_track.is_none());
            } else {
                let (retained, track, start, overwrite) = view
                    .test_probes
                    .last_enqueued_import_to_track
                    .as_ref()
                    .expect("existing lane import");
                assert_eq!(retained, &path);
                assert_eq!(*track, target);
                assert!(*start > 0);
                assert!(*overwrite);
                assert!(view.test_probes.last_enqueued_import_to_new_track.is_none());
            }
        });
    }
}

#[gpui::test]
fn external_audio_drop_refuses_main_stale_geometry_busy_and_empty_paths(cx: &mut TestAppContext) {
    for refusal in 0..4 {
        let (project, _, target, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let lane = visual
            .debug_bounds(if refusal == 0 {
                "main-track-lane"
            } else {
                Box::leak(format!("arrangement-lane-{}", target.value()).into_boxed_str())
            })
            .expect("drop lane");
        let pointer = point(
            lane.origin.x + lane.size.width * 0.5,
            lane.origin.y + lane.size.height * 0.5,
        );
        visual.simulate_mouse_move(pointer, None, Modifiers::default());
        let mut paths = vec![PathBuf::from("/Original Case/Loop.WAV")];
        if refusal == 3 {
            paths.clear();
        }
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                if refusal == 1 {
                    view.timeline_caches.drag_layout_generation =
                        view.timeline_caches.drag_layout_generation.wrapping_add(1);
                }
                if refusal == 2 {
                    view.persistence.opening_project = true;
                }
                view.drop_external_audio_paths(&paths, window, cx);
                assert!(view.test_probes.last_enqueued_import_to_track.is_none());
                assert!(view.test_probes.last_enqueued_import_to_new_track.is_none());
                assert!(view.error.is_some());
                assert_eq!(
                    view.state.as_ref().expect("project").project.tracks().len(),
                    2
                );
            });
        })
        .expect("refused drop");
    }
}

#[gpui::test]
fn external_audio_drop_in_empty_or_trailing_space_appends_one_track(cx: &mut TestAppContext) {
    for empty in [false, true] {
        let (project, _, target, _) = audio_project();
        let project = if empty {
            hex_project::Project::new(48_000).expect("empty project")
        } else {
            project
        };
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let body = visual.debug_bounds("arrangement-content").expect("body");
        let y = if empty {
            body.origin.y + body.size.height * 0.5
        } else {
            let last = visual
                .debug_bounds(Box::leak(
                    format!("arrangement-lane-{}", target.value()).into_boxed_str(),
                ))
                .expect("last lane");
            last.bottom_left().y + gpui::px(12.0)
        };
        visual.simulate_mouse_move(
            point(body.origin.x + body.size.width * 0.4, y),
            None,
            Modifiers::default(),
        );
        let path = PathBuf::from("/Original Case/Loop.WAV");
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.drop_external_audio_paths(std::slice::from_ref(&path), window, cx);
                let (retained, before, _) = view
                    .test_probes
                    .last_enqueued_import_to_new_track
                    .as_ref()
                    .expect("append one new track");
                assert_eq!(retained, &path);
                assert_eq!(*before, None);
                assert!(view.test_probes.last_enqueued_import_to_track.is_none());
                assert!(view.error.is_none());
            });
        })
        .expect("native empty-space adapter");
    }
}

pub(super) struct BatchFiles(crate::test_temp::TestTempDir);
impl BatchFiles {
    pub(super) fn new() -> Self {
        Self(crate::test_temp::TestTempDir::new("hex-batch-ui"))
    }
    pub(super) fn wav(&self, name: &str, rate: u32, count: u32) -> PathBuf {
        let n = count * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + n).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&n.to_le_bytes());
        for _ in 0..count {
            bytes.extend_from_slice(&8192_i16.to_le_bytes());
        }
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }
}
fn receive_worker(
    editor: &gpui::Entity<super::EditorView>,
    cx: &mut TestAppContext,
    initial: bool,
) {
    let end = crate::test_wait::hang_deadline();
    loop {
        cx.run_until_parked();
        let done = editor.update(cx, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            if initial {
                view.state.as_ref().is_some_and(|s| s.revision == 0)
            } else {
                view.worker_requests_pending == 0 && view.persistence.audio_batch.is_none()
            }
        });
        if done {
            return;
        }
        assert!(
            std::time::Instant::now() < end,
            "real worker completion timed out"
        );
        std::thread::yield_now();
    }
}

// Hold the next acknowledgement so one intermediate repaint is deterministic.
fn first_part(editor: &gpui::Entity<super::EditorView>, cx: &mut TestAppContext, cancel: bool) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        editor.update(cx, |view, cx| view.poll_background_import(cx));
        cx.run_until_parked();
        if let Ok(event) = editor.read_with(cx, |v, _| v.service.try_event()) {
            let done = event.audio_batch_complete.is_some();
            editor.update(cx, |view, cx| {
                if cancel && done {
                    view.cancel_audio_batch(cx);
                }
                view.receive(event);
                cx.notify();
            });
            if done {
                break;
            }
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[gpui::test]
fn external_audio_batch_ui_to_real_service_orders_media_and_whole_undo_redo(
    cx: &mut TestAppContext,
) {
    let files = BatchFiles::new();
    let paths = vec![
        files.wav("Z.WAV", 24_000, 24_000),
        files.wav("a.wav", 48_000, 7),
    ];
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    // Replace the layout fixture's model with the actual worker's initial state.
    receive_worker(&editor, cx, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("arrangement-content").unwrap();
    let position = point(
        body.origin.x + body.size.width * 0.4,
        body.origin.y + body.size.height * 0.5,
    );
    let enter = || gpui::FileDropEvent::Entered {
        position,
        paths: paths.clone().into(),
    };
    let drag = |visual: &mut VisualTestContext, event| {
        visual.update(|window, cx| window.dispatch_input(gpui::PlatformInput::FileDrop(event), cx));
        visual.run_until_parked();
    };
    drag(&mut visual, enter());
    let first = visual.debug_bounds("finder-clip-0").expect("first preview");
    let second = visual
        .debug_bounds("finder-clip-1")
        .expect("second preview");
    assert_eq!(first.origin.y, second.origin.y);
    drag(&mut visual, gpui::FileDropEvent::Exited);
    assert!(visual.debug_bounds("finder-clip-0").is_none());
    assert!(visual.debug_bounds("external-waveform-0").is_none());
    drag(&mut visual, enter());
    let option = Modifiers {
        alt: true,
        ..Default::default()
    };
    visual.simulate_modifiers_change(option);
    visual.run_until_parked();
    let second = visual.debug_bounds("finder-clip-1").unwrap();
    assert!(second.origin.y > first.origin.y);
    assert_eq!(second.origin.x, first.origin.x);
    visual.simulate_modifiers_change(Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.debug_bounds("finder-clip-1").unwrap().origin.y,
        first.origin.y
    );
    visual.simulate_modifiers_change(option);
    visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::FileDrop(gpui::FileDropEvent::Submit { position }),
            cx,
        );
        let view = editor.read(cx);
        assert!(view.persistence.audio_batch.is_some(), "{:?}", view.error);
        assert!(view.interaction.external_audio_hover.is_none());
        assert!(view.state.as_ref().unwrap().project.tracks().is_empty());
    });
    // Withhold the worker receipt for two complete repaints. No canonical
    // track ID or hit-test target exists until the result is installed.
    for _ in 0..2 {
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
        assert!(visual.debug_bounds("audio-import-progress").is_some());
        let first = visual.debug_bounds("import-track-0").unwrap();
        let second = visual.debug_bounds("import-track-1").unwrap();
        assert!(second.top() >= first.bottom());
        editor.read_with(cx, |view, _| {
            assert_eq!(view.arrangement_list_track_index(0), None);
            assert_eq!(view.arrangement_list_track_index(1), None);
        });
    }
    first_part(&editor, cx, false);
    visual.run_until_parked();
    assert!(visual.debug_bounds("import-track-0").is_none());
    assert!(visual.debug_bounds("import-track-1").is_some());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.arrangement_list_track_index(0), Some(0));
        assert_eq!(view.arrangement_list_track_index(1), None);
        assert_eq!(view.state.as_ref().unwrap().waveforms.len(), 1);
    });
    receive_worker(&editor, cx, false);
    visual.run_until_parked();
    assert!(visual.debug_bounds("audio-import-progress").is_none());
    assert!(visual.debug_bounds("import-track-0").is_none());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.arrangement_list_track_index(0), Some(0))
    });

    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, 2);
        assert!(state.unsaved);
        assert_eq!(state.waveforms.len(), 2);
        assert!(view.persistence.audio_batch.is_none());
        assert_eq!(state.project.tracks().len(), 2);
        for (i, t) in state.project.tracks().iter().enumerate() {
            let clip = &t.clips()[0];
            let asset = state
                .project
                .assets()
                .find(|a| a.id() == clip.asset())
                .unwrap();
            assert_eq!(asset.path(), paths[i]);
            let stem = ["Z", "a"][i];
            assert_eq!(t.name(), stem);
            assert_eq!(clip.name(), stem);
            assert_eq!(clip.duration(), if i == 0 { 48_000 } else { 7 });
        }
        assert_eq!(
            state.project.tracks()[0].clips()[0].start(),
            state.project.tracks()[1].clips()[0].start()
        );
    });
    for path in paths {
        std::fs::remove_file(path).unwrap();
    }
    editor.update(cx, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Undo))
    });
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let s = view.state.as_ref().unwrap();
        assert!(s.project.tracks().is_empty());
        assert!(!s.can_undo);
        assert!(s.can_redo);
    });
    editor.update(cx, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Redo))
    });
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 2)
    });
}

#[gpui::test]
fn finder_sequence_previews_converted_lengths_and_commits_one_lane(cx: &mut TestAppContext) {
    let files = BatchFiles::new();
    let paths = vec![
        files.wav("first.wav", 24_000, 24_000),
        files.wav("second.wav", 48_000, 96_000),
    ];
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    receive_worker(&editor, cx, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let body = visual.debug_bounds("arrangement-content").unwrap();
    let position = point(body.origin.x + body.size.width * 0.2, body.center().y);
    visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::FileDrop(gpui::FileDropEvent::Entered {
                position,
                paths: paths.into(),
            }),
            cx,
        )
    });
    visual.run_until_parked();
    let first = visual.debug_bounds("finder-clip-0").unwrap();
    let second = visual.debug_bounds("finder-clip-1").unwrap();
    for (selector, clip) in [
        ("external-waveform-0", first),
        ("external-waveform-1", second),
    ] {
        let waveform = visual.debug_bounds(selector).expect("waveform before drop");
        assert!(waveform.top() > clip.top() && waveform.bottom() <= clip.bottom());
        assert!(waveform.size.height > gpui::px(0.));
        assert!(f32::from(clip.size.width - waveform.size.width).abs() <= 2.);
    }
    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, 0);
        assert!(state.waveforms.is_empty() && state.project.tracks().is_empty());
    });
    assert_eq!(first.origin.y, second.origin.y);
    assert!((f32::from(first.right() - second.left())).abs() <= 1.);
    assert!((f32::from(second.size.width - first.size.width * 2.)).abs() <= 3.);
    visual.update(|window, cx| {
        window.dispatch_input(
            gpui::PlatformInput::FileDrop(gpui::FileDropEvent::Submit { position }),
            cx,
        )
    });
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, 1);
        assert_eq!(state.project.tracks().len(), 1);
        let clips = state.project.tracks()[0].clips();
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[1].start(), clips[0].start() + 48_000);
    });
}

#[gpui::test]
fn external_audio_batch_ui_to_real_service_bad_member_and_stale_context_are_atomic(
    cx: &mut TestAppContext,
) {
    let files = BatchFiles::new();
    let good = files.wav("good.wav", 48_000, 4);
    let bad = files.0.join("bad.mp3");
    std::fs::write(&bad, b"unsupported").unwrap();
    for stale in [false, true] {
        let (handle, editor) = editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        receive_worker(&editor, cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let body = visual.debug_bounds("arrangement-content").unwrap();
        visual.simulate_mouse_move(
            point(
                body.origin.x + body.size.width * 0.5,
                body.origin.y + body.size.height * 0.5,
            ),
            None,
            Modifiers::default(),
        );
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                if stale {
                    view.project_generation = 1;
                }
                view.drop_external_audio_paths(&[good.clone(), bad.clone()], window, cx);
                assert!(view.persistence.audio_batch.is_some());
            })
        })
        .unwrap();
        receive_worker(&editor, cx, false);
        editor.read_with(cx, |view, _| {
            let s = view.state.as_ref().unwrap();
            assert_eq!(s.revision, 0);
            assert!(s.project.tracks().is_empty());
            assert!(s.waveforms.is_empty());
            assert!(!s.unsaved);
            assert!(!s.can_undo);
            assert!(view.error.is_some());
            assert!(view.persistence.audio_batch.is_none());
        });
    }
}

#[gpui::test]
fn external_audio_cancel_button_reaches_real_worker_without_fifo_cancel_command(
    cx: &mut TestAppContext,
) {
    let files = BatchFiles::new();
    let paths = vec![
        files.wav("first.wav", 48_000, 4),
        files.wav("second.wav", 48_000, 4),
    ];
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    receive_worker(&editor, cx, true);
    let (request, control) = editor.read_with(cx, |view, _| {
        hex_session::service::Request::audio_batch(
            paths,
            hex_session::import_batch::AudioBatchDestination::NewTracks {
                before_track: None,
                start: 0,
            },
            hex_session::import_batch_decode::AudioBatchContext {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                active_gesture: false,
            },
        )
        .unwrap()
    });
    // Render actual queued metadata before submission, so cancellation wins
    // deterministically rather than depending on filesystem/thread speed.
    editor.update(cx, |view, cx| {
        view.persistence.audio_batch = Some(Arc::clone(&control));
        view.poll_audio_batch();
        cx.notify();
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let button = visual
        .debug_bounds("cancel-audio-import")
        .expect("rendered cancel target");
    visual.simulate_click(button.center(), Modifiers::default());
    assert!(control.progress().cancellation_requested);
    editor.update(cx, |view, _| assert!(view.enqueue(request)));
    receive_worker(&editor, cx, false);
    editor.read_with(cx, |view, _| {
        let s = view.state.as_ref().unwrap();
        assert_eq!(s.revision, 0);
        assert!(s.project.tracks().is_empty());
        assert!(s.waveforms.is_empty());
        assert!(!s.unsaved);
        assert!(!s.can_undo);
        assert!(view.persistence.audio_batch.is_none());
        assert!(view.error.as_ref().unwrap().contains("canceled"));
    });
    assert_eq!(
        control.progress().phase,
        hex_session::import_batch_decode::AudioBatchPhase::Canceled
    );
}

#[gpui::test]
fn finder_dense_selection_track_limit_cancel_and_replacement(cx: &mut TestAppContext) {
    use gpui::{FileDropEvent as Drop, PlatformInput};
    let files = BatchFiles::new();
    let tiny = files.wav("tiny.wav", 48_000, 1);
    let replacement = files.wav("replacement.wav", 48_000, 48_000);
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    receive_worker(&editor, cx, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let position = visual.debug_bounds("arrangement-content").unwrap().center();
    let send = |visual: &mut VisualTestContext, event| {
        visual.update(|w, cx| w.dispatch_input(PlatformInput::FileDrop(event), cx))
    };
    let dense = || Drop::Entered {
        position,
        paths: vec![tiny.clone(); hex_project::MAX_TRACKS + 1].into(),
    };
    send(&mut visual, dense());
    visual.run_until_parked();
    let narrow = visual.debug_bounds("finder-clip-0").unwrap();
    assert!(visual.debug_bounds("finder-clip-1").is_none());
    visual.simulate_modifiers_change(Modifiers {
        alt: true,
        ..Default::default()
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("finder-track-limit").is_some());
    send(&mut visual, Drop::Submit { position });
    editor.read_with(cx, |view, _| {
        assert!(view.persistence.audio_batch.is_none());
        assert!(view.error.as_ref().unwrap().contains("track limit"));
    });
    visual.simulate_modifiers_change(Modifiers::default());
    send(&mut visual, dense());
    send(&mut visual, Drop::Exited);
    send(
        &mut visual,
        Drop::Entered {
            position,
            paths: vec![replacement].into(),
        },
    );
    visual.run_until_parked();
    assert!(visual.debug_bounds("finder-clip-0").unwrap().size.width > narrow.size.width);
    assert!(visual.debug_bounds("finder-clip-1").is_none());
    send(&mut visual, Drop::Exited);
    visual.run_until_parked();
    assert!(visual.debug_bounds("finder-clip-0").is_none());
    assert!(visual.debug_bounds("external-waveform-0").is_none());
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, 0)
    });
}

#[gpui::test]
fn finder_revalidates_after_hover_and_recovers_from_missing_member(cx: &mut TestAppContext) {
    use gpui::{FileDropEvent as Drop, PlatformInput};
    let files = BatchFiles::new();
    let good = files.wav("keep.wav", 48_000, 48_000);
    let missing = files.wav("removed.wav", 48_000, 48_000);
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    receive_worker(&editor, cx, true);
    for retry in [false, true] {
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let position = visual.debug_bounds("arrangement-content").unwrap().center();
        let paths = if retry {
            vec![good.clone()]
        } else {
            vec![good.clone(), missing.clone()]
        };
        visual.update(|w, cx| {
            w.dispatch_input(
                PlatformInput::FileDrop(Drop::Entered {
                    position,
                    paths: paths.into(),
                }),
                cx,
            )
        });
        visual.run_until_parked();
        if !retry {
            assert!(visual.debug_bounds("finder-clip-1").is_some());
            std::fs::remove_file(&missing).unwrap();
        }
        visual.update(|w, cx| {
            w.dispatch_input(PlatformInput::FileDrop(Drop::Submit { position }), cx)
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("import-track-0").is_some());
        assert!(visual.debug_bounds("import-track-1").is_none());
        receive_worker(&editor, cx, false);
        visual.run_until_parked();
        assert!(visual.debug_bounds("import-track-0").is_none());
        editor.read_with(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert_eq!(state.revision, u64::from(retry));
            assert_eq!(state.project.tracks().len(), usize::from(retry));
            assert_eq!(state.project.assets().count(), usize::from(retry));
            assert_eq!(view.error.is_none(), retry);
        });
    }
}

#[gpui::test]
fn interrupted_stem_import_keeps_only_acknowledged_tracks_and_one_undo(cx: &mut TestAppContext) {
    let files = BatchFiles::new();
    let paths = vec![
        files.wav("a.wav", 48000, 32),
        files.wav("b.wav", 48000, 32),
        files.0.join("missing.wav"),
    ];
    for cancel in [false, true] {
        let (handle, editor) = editor_window(
            cx,
            hex_project::Project::new(48000).unwrap(),
            Arc::default(),
        );
        receive_worker(&editor, cx, true);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let position = visual.debug_bounds("arrangement-content").unwrap().center();
        visual.simulate_mouse_move(
            position,
            None,
            Modifiers {
                alt: true,
                ..Default::default()
            },
        );
        visual.update(|w, cx| {
            editor.update(cx, |view, cx| view.drop_external_audio_paths(&paths, w, cx))
        });
        first_part(&editor, cx, cancel);
        receive_worker(&editor, cx, false);
        visual.run_until_parked();
        assert!(visual.debug_bounds("import-track-2").is_none());
        editor.update(cx, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks().len(),
                if cancel { 1 } else { 2 }
            );
            assert!(view.status.contains("tracks kept"), "{}", view.status);
            assert_eq!(view.error.is_some(), !cancel);
            if let Some(error) = &view.error {
                assert!(error.contains("file 3"), "{error:?}");
            }
            assert!(view.enqueue(hex_session::service::Request::Undo));
        });
        receive_worker(&editor, cx, false);
        editor.read_with(cx, |view, _| {
            assert!(view.state.as_ref().unwrap().project.tracks().is_empty())
        });
    }
}

fn grouped_stem_import(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    gpui::Entity<super::EditorView>,
    BatchFiles,
    hex_project::TrackId,
) {
    cx.update(crate::editor::bind_editor_keys);
    let files = BatchFiles::new();
    let paths = vec![
        files.wav("stem1.wav", 48_000, 128),
        files.wav("stem2.wav", 48_000, 128),
        files.wav("stem3.wav", 48_000, 128),
    ];
    let (handle, editor) = editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    receive_worker(&editor, cx, true);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    // Start a 3-file stacked external audio import.
    let position = visual.debug_bounds("arrangement-content").unwrap().center();
    visual.simulate_mouse_move(
        position,
        None,
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    visual.update(|w, cx| {
        editor.update(cx, |view, cx| view.drop_external_audio_paths(&paths, w, cx))
    });

    // Wait for stem1 to finish importing while stem2 and stem3 remain in flight.
    first_part(&editor, cx, false);
    visual.run_until_parked();
    let stem1 = editor.read_with(&visual, |view, _| {
        let tracks = view.state.as_ref().unwrap().project.tracks();
        assert_eq!(tracks.len(), 1);
        tracks[0].id()
    });

    // Group stem1 while the remaining tracks are still importing.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[stem1]).unwrap(),
                name: "group".into(),
            }),
        )));
    });
    let deadline = crate::test_wait::hang_deadline();
    let group = loop {
        visual.run_until_parked();
        if let Some(group) = editor.update(&mut visual, |view, cx| {
            if let Ok(event) = view.service.try_event() {
                view.receive(event);
                cx.notify();
            }
            view.state
                .as_ref()
                .unwrap()
                .project
                .tracks()
                .iter()
                .find(|t| t.is_group())
                .map(|t| t.id())
        }) {
            break group;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "group creation timed out"
        );
        std::thread::yield_now();
    };
    visual.run_until_parked();

    (visual, editor, files, group)
}

#[gpui::test]
fn track_drag_into_group_survives_background_stem_read(cx: &mut TestAppContext) {
    use gpui::MouseButton;

    for cancel in [false, true] {
        let (mut visual, editor, _files, group) = grouped_stem_import(cx);
        first_part(&editor, cx, false);
        // Receive the third file's plan without starting its read until the drag owns input.
        let deadline = crate::test_wait::hang_deadline();
        while editor.update(&mut visual, |view, cx| {
            if let Ok(event) = view.service.try_event() {
                view.receive(event);
                cx.notify();
            }
            view.worker_requests_pending != 0
        }) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        visual.run_until_parked();
        let stem = editor.read_with(&visual, |view, _| {
            let tracks = view.state.as_ref().unwrap().project.tracks();
            assert_eq!(tracks.len(), 3);
            tracks
                .iter()
                .find(|t| !t.is_group() && t.parent_group().is_none())
                .unwrap()
                .id()
        });
        let from = visual
            .debug_bounds(Box::leak(
                format!("track-name-{}", stem.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        let to = visual
            .debug_bounds(Box::leak(
                format!("arrangement-track-header-{}", group.value()).into_boxed_str(),
            ))
            .unwrap()
            .center();
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("track-group-drop-target").is_some());
        assert!(editor.update(&mut visual, |view, cx| view.poll_background_import(cx)));
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("track-group-drop-target").is_some(),
            "a finished read must not cancel the group drop"
        );
        if cancel {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        receive_worker(&editor, cx, false);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(!view.track_reorder_active());
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks().len(), 4);
            assert_eq!(
                project.track(stem).unwrap().parent_group(),
                (!cancel).then_some(group)
            );
        });
    }
}

#[gpui::test]
fn group_rename_keeps_focus_and_commits_while_external_audio_tracks_finish_importing(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _files, group) = grouped_stem_import(cx);
    // Start renaming the group and type the first half of the name.
    let name_area = visual
        .debug_bounds(Box::leak(
            format!("track-name-area-{}", group.value()).into_boxed_str(),
        ))
        .expect("group name area");
    visual.simulate_click(
        point(
            name_area.right() - gpui::px(6.0),
            name_area.bottom() - gpui::px(4.0),
        ),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("track-name-input").is_some(),
        "cmd-r must open inline rename while background import is active"
    );
    visual.simulate_input("found");
    visual.run_until_parked();

    // Let stem2 finish importing while the user is actively typing the group name.
    first_part(&editor, cx, false);
    visual.run_until_parked();

    // Rename draft, window focus, and selection must all remain intact.
    assert!(
        visual.debug_bounds("track-name-input").is_some(),
        "inline rename input must remain open after an imported track lands"
    );
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.name.is_editing());
        assert_eq!(
            view.selected_track,
            Some(group),
            "background import completion must not steal selection while renaming"
        );
        assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 3);
    });

    // Continue typing without re-focusing, then press Enter while stem3 is still importing.
    visual.simulate_input("ation");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();

    // Drain remaining import and queued rename commit.
    receive_worker(&editor, cx, false);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(!view.tracks.name.is_editing());
        assert_eq!(project.track(group).unwrap().name(), "foundation");
        assert_eq!(project.tracks().len(), 4);
    });
}

#[gpui::test]
fn invalid_package_drop_finishes_without_import_or_library_publication(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let files = BatchFiles::new();
    let path = files.0.join("invalid.hexdevice");
    std::fs::write(&path, b"invalid").unwrap();
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            view.browser
                .set_test_preferences_path(files.0.join("browser.json"));
            view.drop_external_paths(&[path], window, cx);
            assert!(view.browser.installing_packages);
        });
    })
    .unwrap();
    cx.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(!view.browser.installing_packages);
        assert!(view.error.as_ref().unwrap().contains("invalid.hexdevice"));
        assert!(view.test_probes.last_enqueued_import_to_track.is_none());
        assert!(view.test_probes.last_enqueued_import_to_new_track.is_none());
    });
    assert!(!files.0.join("devices").exists());
}

// The builder signed this macOS arm64 header over an inert 64-byte test payload.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn signed_device_drop_requires_consent_and_installs_once(cx: &mut TestAppContext) {
    use hex_storage::device_packages::DevicePackageCatalog;
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let files = BatchFiles::new();
    let path = files.0.join("example.hexdevice");
    let header = include_bytes!("external_audio_drop/signed_test_header.json");
    let mut bytes = b"HEXDEV01".to_vec();
    bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
    bytes.extend_from_slice(header);
    bytes.extend_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
    bytes.extend_from_slice(&[0; 60]);
    std::fs::write(&path, bytes).unwrap();
    let root = files.0.join("devices");
    for (answer, expected) in [
        ("cancel", "canceled"),
        ("install", "installed"),
        ("install", "already installed"),
    ] {
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.browser
                    .set_test_preferences_path(files.0.join("browser.json"));
                view.drop_external_paths(std::slice::from_ref(&path), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        editor.read_with(cx, |view, _| {
            if answer == "cancel" {
                assert!(view.error.is_none());
                assert!(view.status.ends_with(expected));
            } else {
                // Inert bytes pass archive validation but must never become playable.
                let message = view.error.as_deref().unwrap();
                assert!(
                    message.contains(&format!("· {expected} · unavailable")),
                    "{message}"
                );
            }
            assert!(!view.browser.installing_packages);
        });
        if answer == "cancel" {
            assert!(!root.exists());
        } else {
            assert_eq!(
                DevicePackageCatalog::open_and_recover(&root)
                    .unwrap()
                    .list()
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}
