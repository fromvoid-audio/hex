use super::*;
use hex_project::{AudioViewProjection, AudioViewResizeOperation};

fn marker_fraction(visual: &mut VisualTestContext) -> f32 {
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let marker = visual.debug_bounds("audio-play-start-marker").unwrap();
    f32::from(marker.left() - body.left()) / f32::from(body.size.width)
}
/// Playback start keeps Arrangement clip.start fixed (slip semantics):
/// looped clips retain their exact Arrangement duration; unlooped clips end at
/// `clip_end` (`duration = clip_end - play_start`, no silent tail).
fn assert_region_fixed(span: (u64, u64), source: &hex_project::Clip) {
    assert_eq!(source.start(), span.0);
    let looping = source.audio_edit().map_or(source.looping(), |edit| {
        edit.is_view_looping(source.looping())
    });
    if looping {
        assert_eq!(source.duration(), span.1);
    } else {
        assert!(source.duration() > 0 && source.duration() <= span.1);
    }
}
fn terminal(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
) -> hex_session::service::Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = editor.read_with(&*visual, |v, _| v.service.try_event()) {
            if event.request_complete {
                return event;
            }
            editor.update(&mut *visual, |v, cx| {
                v.receive(event);
                cx.notify();
            });
        }
        assert!(std::time::Instant::now() < until, "play-start terminal");
        std::thread::yield_now();
    }
}
#[gpui::test]
fn ruler_sets_start_here_from_audio_cursor_and_undo_restores_the_clip(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    let ruler = visual.debug_bounds("audio-events-time-ruler").unwrap();
    visual.simulate_click(ruler.center(), Modifiers::default());
    visual.run_until_parked();
    let (cursor, before, transport) = editor.read_with(&visual, |v, _| {
        let cursor = v.audio_detail.event.cursor;
        assert_ne!(v.audio_play_start_position(), Some(cursor));
        (
            cursor,
            v.state.as_ref().unwrap().project.snapshot(),
            v.audio_pub.offline_cursor,
        )
    });
    let at = point(ruler.left() + ruler.size.width * 0.75, ruler.center().y);
    for cancel in [true, false] {
        visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        let item = visual
            .debug_bounds("context-menu-item")
            .expect("clip ruler menu");
        editor.read_with(&visual, |v, _| {
            assert_eq!(
                v.interaction.context_menu.as_ref().unwrap().items[0].label,
                "set start here"
            );
            assert_eq!(v.audio_detail.event.cursor, cursor);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        if cancel {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert!(visual.debug_bounds("context-menu-item").is_none());
        } else {
            visual.simulate_click(item.center(), Modifiers::default());
        }
    }
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        assert_eq!(source.audio_event_root().view_start, cursor);
        assert_eq!(v.audio_pub.offline_cursor, transport);
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn audio_start_drag_submits_held_marker_and_escape_cancels(cx: &mut TestAppContext) {
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    use hex_session::service::PlayStartEdit;
    use std::sync::atomic::Ordering::Release;

    let _output_guard = status_fixture_guard();
    let (_files, mut visual, editor, clip) = open(cx);
    let (mut output, _callback) = headless_status_output();
    let control = output.take_client().unwrap();
    control.status().unwrap().playing.store(true, Release);
    editor.update(&mut visual, |v, cx| {
        v.audio = Some(crate::editor_backend::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "play-start audition fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        v.audio_detail.event.grid = super::super::SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let moved = point(down.x + body.size.width * 0.25, down.y);
    let original = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().revision);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.precision_text(),
            Some(format!(
                "+{} samples",
                v.audio_play_start_position().unwrap()
            ))
        );
        let target = v
            .service
            .held_arrangement_play_start_audition_for_test()
            .unwrap();
        assert_eq!(target.context.editor_revision, original);
        assert_eq!(
            target.edit,
            PlayStartEdit::Audio {
                clip,
                position: v.audio_play_start_position().unwrap(),
            }
        );
        assert_eq!(v.state.as_ref().unwrap().revision, original);
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(
            v.service
                .held_arrangement_play_start_audition_for_test()
                .is_none()
        );
        assert_eq!(v.state.as_ref().unwrap().revision, original);
    });
    assert!(visual.debug_bounds("precision-delta").is_none());
    assert!(marker_fraction(&mut visual).abs() < 0.002);
}

#[gpui::test]
fn degraded_audio_start_drag_recovers_held_or_released_marker(cx: &mut TestAppContext) {
    for (released, failed, replay_refused) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        audio_start_recovery(&mut cx.new_app(), released, failed, replay_refused);
    }
}

fn audio_start_recovery(
    cx: &mut TestAppContext,
    released: bool,
    failed: bool,
    replay_refused: bool,
) {
    use crate::editor::clip_drag_ui_test::upper_rail_fixture_with_service;
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    use hex_engine::playback::{Playback, PlaybackCommand};
    use hex_session::service::{
        CanonicalAudioSourceSnapshot, PlayStartEdit, Service, WorkerAudioSink,
    };
    use std::sync::atomic::{AtomicBool, Ordering::Release};

    struct RestartSink;
    impl WorkerAudioSink for RestartSink {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn restart_audio(&mut self, _: u64, _: u64) -> Result<(), String> {
            Ok(())
        }
    }

    let _serial = status_fixture_guard();
    let service = Service::with_audio_sink(32, 8_000_000, None, Box::new(RestartSink)).unwrap();
    let fixture = upper_rail_fixture_with_service(cx, service);
    let (_files, mut visual, editor, clip) =
        super::super::workflow_tests::open_fixture(cx, fixture);
    let (mut old, old_backend) = headless_status_output();
    let control = old.take_client().unwrap();
    control.status().unwrap().playing.store(true, Release);
    let (revision, span) = editor.update(&mut visual, |v, cx| {
        v.audio = Some(crate::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "degraded fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        v.audio_status()
            .unwrap()
            .render_fault
            .store(true, std::sync::atomic::Ordering::Release);
        v.device_panel.degraded_plugins = crate::editor_backend::DegradedDevices::new(vec![99]);
        v.audio_detail.event.grid = SnapGrid::Off;
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        cx.notify();
        (state.revision, (source.start(), source.duration()))
    });
    visual.run_until_parked();
    let width = visual
        .debug_bounds("audio-events-waveform")
        .unwrap()
        .size
        .width;
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let mods = Modifiers::default();
    let moved = point(down.x + width * 0.25, down.y);
    let end = point(down.x + width * 0.375, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, mods);
    visual.simulate_mouse_move(moved, MouseButton::Left, mods);
    let (recovery, earlier) = editor.read_with(&visual, |v, _| {
        assert!(
            v.recovering_clip_play_start(clip),
            "recover on the first changed marker"
        );
        assert!(v.audio_pub.deferred_play.is_some());
        assert!(
            v.service
                .held_arrangement_play_start_audition_for_test()
                .is_none()
        );
        assert_eq!(
            v.worker_requests_pending, 1,
            "only the restart was submitted"
        );
        (
            v.audio_pub.recovery.generation().unwrap(),
            v.held_audio_play_start_position().unwrap(),
        )
    });
    visual.simulate_mouse_move(end, MouseButton::Left, mods);
    let position = editor.read_with(&visual, |v, _| v.held_audio_play_start_position().unwrap());
    assert!(
        position > earlier,
        "pointer movement remains live while audio opens"
    );
    if released {
        visual.simulate_mouse_up(end, MouseButton::Left, mods);
    }
    visual.run_until_parked();
    let shown = marker_fraction(&mut visual);
    assert!((shown - 0.375).abs() < 0.003);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.audio_pub.recovery.holds_clip_play_start(), released);
        assert_eq!(
            v.worker_requests_pending, 1,
            "release must not submit against the old source"
        );
        assert_eq!(v.state.as_ref().unwrap().revision, revision);
    });

    drop(old_backend);
    old.publication.close();
    drop(old);
    let restart = terminal(&mut visual, &editor);
    assert!(restart.error.is_none(), "{:?}", restart.error);
    editor.update(&mut visual, |v, cx| {
        v.receive(restart);
        if failed {
            v.fail_audio_recovery("fixture output refused");
        }
        cx.notify();
    });
    if failed {
        visual.run_until_parked();
        assert!(marker_fraction(&mut visual).abs() < 0.002);
        editor.read_with(&visual, |v, _| {
            assert!(v.pending_clip_loop_audio(clip).is_none());
            assert_eq!(v.state.as_ref().unwrap().revision, revision);
        });
        return;
    }

    let (mut fresh, mut callback) = headless_status_output();
    fresh
        .publication
        .control()
        .unwrap()
        .publish(Playback::new(
            hex_engine::Project::new(48_000, Vec::new()).unwrap(),
        ))
        .unwrap();
    callback.render(&mut [[0.0; 2]; 64]).unwrap();
    let control = fresh.take_client().unwrap();
    editor.update(&mut visual, |v, _| {
        v.audio = Some(crate::EditorAudio {
            control,
            sample_rate: 48_000,
            label: "fresh fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        v.device_panel.degraded_plugins = Default::default();
        // The fixture installs the fresh endpoint in place of its Opened event.
        assert_eq!(
            v.audio_pub.pending_restart_request.take(),
            Some((v.project_generation, v.audio_pub.restart_request_id))
        );
        v.audio_pub.applied_project_revision = Some(revision);
        assert!(v.audio_pub.recovery.opened(recovery));
        assert!(v.audio_pub.recovery.restored(recovery));
        assert!(!v.finish_audio_recovery_tick());
    });
    callback.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(&mut visual, |v, _| {
        assert!(v.finish_audio_recovery_tick());
        assert!(!v.finish_audio_recovery_tick());
        assert_eq!(v.worker_requests_pending, usize::from(released));
        if !released {
            v.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .unwrap();
        }
    });
    if !released {
        callback.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(&mut visual, |v, _| {
            v.sync_held_play_start_audition();
            assert_eq!(
                v.service
                    .held_arrangement_play_start_audition_for_test()
                    .unwrap()
                    .edit,
                PlayStartEdit::Audio { clip, position }
            );
        });
        visual.simulate_mouse_up(end, MouseButton::Left, mods);
    }
    visual.run_until_parked();
    assert!((marker_fraction(&mut visual) - shown).abs() < 0.003);
    let mut edit = terminal(&mut visual, &editor);
    assert!(edit.error.is_none(), "{:?}", edit.error);
    editor.update(&mut visual, |v, cx| {
        if replay_refused {
            let before = Arc::clone(v.state.as_ref().unwrap());
            edit.state = Arc::clone(&before);
            edit.status = None;
            edit.playback = None;
            edit.error = Some("replacement graph source is unavailable".into());
            edit.resident_edit_source_unavailable = Some(hex_engine::AudioSourceContext {
                project_generation: v.project_generation,
                editor_revision: revision,
            });
            v.receive(edit);
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.pending_clip_loop_audio(clip).is_none());
            assert_eq!(v.state.as_ref().unwrap().project, before.project);
            assert_eq!(v.worker_requests_pending, 0);
            cx.notify();
            return;
        }
        v.receive(edit);
        assert!(v.pending_clip_loop_audio(clip).is_none());
        assert_eq!(v.state.as_ref().unwrap().revision, revision + 1);
        assert_eq!(v.audio_play_start_position(), Some(position));
        assert_region_fixed(span, v.state.as_ref().unwrap().project.clip(clip).unwrap());
        cx.notify();
    });
    visual.run_until_parked();
    let expected = if replay_refused { 0.0 } else { shown };
    assert!((marker_fraction(&mut visual) - expected).abs() < 0.003);
    editor.update(&mut visual, |v, _| {
        v.audio.take().unwrap().control.close();
    });
    drop(callback);
    fresh.publication.close();
}

#[gpui::test]
fn audio_saved_start_hover_drag_delayed_ack_history_and_reopen(cx: &mut TestAppContext) {
    for scenario in ["plain", "crop", "frozen"] {
        let cx = &mut cx.new_app();
        let (files, mut visual, editor, clip) = open(cx);
        if scenario == "crop" {
            for command in [
                Command::from(hex_project::ClipCommand::SetAudioClipPitch { clip, cents: 123 }),
                Command::from(hex_project::ClipCommand::TrimClipEdge {
                    clip,
                    edge: hex_project::TrimEdge::Left,
                    frame: 12_345,
                }),
            ] {
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(command)))
                });
                pump(&editor, &mut visual);
            }
        }
        if scenario == "frozen" {
            for command in [
                Command::from(hex_project::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                }),
                Command::from(hex_project::TrackCommand::SetTempoPoint {
                    beat: hex_project::BeatTime::from_quarters(2).unwrap(),
                    tempo: hex_project::Tempo::new(180_000_000).unwrap(),
                }),
                Command::from(hex_project::TrackCommand::SetProjectTempo {
                    tempo: hex_project::Tempo::new(90_000_000).unwrap(),
                }),
            ] {
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(command)))
                });
                pump(&editor, &mut visual);
            }
        }
        let before_pcm = editor.read_with(&visual, |v, _| render_accepted_event(v, clip));
        let span = editor.read_with(&visual, |v, _| {
            let source = v.state.as_ref().unwrap().project.clip(clip).unwrap();
            (source.start(), source.duration())
        });
        let (before, first, last, cursor, expected) = editor.update(&mut visual, |v, cx| {
            let (_, root, _) = v.event_context().unwrap();
            v.audio_detail.event.grid = super::super::SnapGrid::Off;
            v.audio_detail.event.range = Some((
                root.view_start,
                root.view_start + (root.view_end - root.view_start) / 8,
            ));
            v.audio_detail.event.cursor = root.view_start + 1;
            cx.notify();
            (
                v.state.as_ref().unwrap().project.snapshot(),
                root.view_start,
                root.view_end,
                v.audio_detail.event.cursor,
                {
                    let tempo = v.state.as_ref().unwrap().project.tempo_map();
                    let first = root.root_frame_at(root.view_start, tempo).unwrap();
                    let end = root.root_frame_at(root.view_end, tempo).unwrap();
                    root.root_position_at(first + (end - first) / 4, tempo)
                        .unwrap()
                },
            )
        });
        visual.run_until_parked();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        let handle = visual
            .debug_bounds("audio-play-start-handle")
            .expect("a usable start handle");
        let down = handle.center();
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.rendered_cursor_style(),
            Some(gpui::CursorStyle::ResizeLeftRight)
        );
        assert_eq!(
            visual.rendered_background("audio-play-start-marker"),
            Some(
                gpui::Hsla::from(gpui::rgb(crate::theme::color_in(
                    &visual,
                    crate::theme::PaletteRole::Primary,
                )))
                .into()
            )
        );
        let up = point(down.x + body.size.width * 0.25, down.y);
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!((marker_fraction(&mut visual) - 0.25).abs() < 0.002);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        let terminal = terminal(&mut visual, &editor);
        assert!(terminal.error.is_none(), "{:?}", terminal.error);
        for _ in 0..2 {
            repaint(&mut visual, &editor);
            assert!((marker_fraction(&mut visual) - 0.25).abs() < 0.002);
            editor.read_with(&visual, |v, _| {
                assert!(v.audio_detail.event.gesture.is_none());
                assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
                assert_eq!(v.audio_detail.event.cursor, cursor);
                assert_region_fixed(span, v.pending_clip_loop_audio(clip).unwrap());
            });
        }
        editor.update(&mut visual, |v, cx| {
            v.receive(terminal);
            cx.notify();
        });
        repaint(&mut visual, &editor);
        assert!(
            (marker_fraction(&mut visual) - 0.25).abs() < 0.002,
            "ack keeps the source camera"
        );
        let after = editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let source = state.project.clip(clip).unwrap();
            let root = source.audio_event_root();
            let position = AudioViewProjection::new(source, state.project.tempo_map())
                .unwrap()
                .play_start_position()
                .unwrap()
                .unwrap();
            assert!((i128::from(position) - i128::from(expected)).abs() <= 1);
            assert_eq!((root.view_start, root.view_end), (position, last));
            assert_eq!(root.loop_bounds(), (first, last));
            assert_eq!(v.audio_detail.event.cursor, cursor);
            let root_first = root
                .root_frame_at(first, state.project.tempo_map())
                .unwrap();
            let root_start = root
                .root_frame_at(position, state.project.tempo_map())
                .unwrap();
            let skip = usize::try_from(root_start - root_first).unwrap();
            assert_region_fixed(span, source);
            let pcm = render_accepted_event(v, clip);
            assert_eq!(
                pcm,
                &before_pcm[skip..],
                "unlooped play start slips audio to clip.start and ends at clip_end without silent tail: {scenario}"
            );
            assert!(matches!(
                (v.test_probes.last_enqueued_edit)
                    .as_ref()
                    .and_then(|c| c.as_clip())
                    .cloned(),
                Some(hex_project::ClipCommand::ResizeAudioClipView {
                    operation: AudioViewResizeOperation::PlayStart { .. },
                    ..
                })
            ));
            state.project.snapshot()
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        assert!(
            marker_fraction(&mut visual).abs() < 0.002,
            "undo restores the saved marker inside the same source window: {scenario}"
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        assert!(
            (marker_fraction(&mut visual) - 0.25).abs() < 0.003,
            "redo preserves the source window: {scenario}"
        );
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
        });
        let path = files.root().join("audio-play-start.hex");
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::SaveNew(path.clone())))
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after);
        });
    }
}

#[gpui::test]
fn audio_saved_start_release_modifier_and_outside_clamp_use_final_pointer(cx: &mut TestAppContext) {
    for (fine, outside) in [(false, false), (true, false), (true, true)] {
        let cx = &mut cx.new_app();
        let (_files, mut visual, editor, clip) = open(cx);
        editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = super::super::SnapGrid::Quarter;
            cx.notify();
        });
        visual.run_until_parked();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        let down = visual
            .debug_bounds("audio-play-start-handle")
            .unwrap()
            .center();
        let up = point(
            down.x + body.size.width * if outside { 2.0 } else { 0.3 },
            down.y,
        );
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(
            up,
            MouseButton::Left,
            Modifiers {
                platform: fine,
                ..Default::default()
            },
        );
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let clip = state.project.clip(clip).unwrap();
            let position = AudioViewProjection::new(clip, state.project.tempo_map())
                .unwrap()
                .play_start_position()
                .unwrap()
                .unwrap();
            let expected = if outside {
                96_000 - 750 // 1/128 at 120 bpm, 48 kHz
            } else if fine {
                28_800
            } else {
                24_000
            };
            assert!(
                (i128::from(position) - expected).abs() <= 1,
                "fine={fine} outside={outside} position={position}"
            );
        });
    }
}

#[gpui::test]
fn source_refusal_keeps_released_clip_resize_until_recovery_or_second_refusal(
    cx: &mut TestAppContext,
) {
    use crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::{
        headless_status_output, status_fixture_guard,
    };
    let _serial = status_fixture_guard();
    for operation in [
        AudioViewResizeOperation::PlayStart { position: 6_000 },
        AudioViewResizeOperation::OuterEnd {
            project_frame: 12_000,
        },
    ] {
        let (_files, mut visual, editor, clip) = open(&mut cx.new_app());
        let (mut output, backend) = headless_status_output();
        let client = output.take_client().unwrap();
        let before = editor.update(&mut visual, |view, _| {
            view.audio = Some(crate::EditorAudio {
                control: client,
                sample_rate: 48_000,
                label: "fixture output".into(),
                spectrum_error: None,
                mode: hex_session::DocumentAudioMode::Resident,
            });
            let before = Arc::clone(view.state.as_ref().unwrap());
            view.commit_audio_clip_loop(clip, operation);
            assert!(view.pending_clip_loop_audio(clip).is_some());
            before
        });
        // Exercise the UI's exact FIFO terminal and frozen geometry. The service
        // test injects the native publication failure before canonical commit.
        let mut refused = terminal(&mut visual, &editor);
        refused.state = Arc::clone(&before);
        refused.status = None;
        refused.playback = None;
        refused.error = Some("native graph source is unavailable".into());
        editor.update(&mut visual, |view, cx| {
            refused.resident_edit_source_unavailable = Some(hex_engine::AudioSourceContext {
                project_generation: view.project_generation,
                editor_revision: before.revision,
            });
            view.receive(refused);
            assert!(
                view.audio_pub.recovery.generation().is_some(),
                "{:?}",
                view.error
            );
            let deferred = view.audio_pub.recovery.deferred_edit.as_ref().unwrap();
            assert!(matches!(
                deferred.request.as_ref(),
                Request::Edit(cmd)
                    if matches!(
                        cmd.as_clip(),
                        Some(hex_project::ClipCommand::ResizeAudioClipView {
                            clip: id,
                            operation: op,
                        }) if *id == clip && *op == operation
                    )
            ));
            cx.notify();
        });
        repaint(&mut visual, &editor);
        editor.update(&mut visual, |view, _| {
            assert!(view.pending_clip_loop_audio(clip).is_some());
            view.fail_audio_recovery("replacement output failed");
            assert!(view.pending_clip_loop_audio(clip).is_none());
            assert_eq!(view.state.as_ref().unwrap().project, before.project);
            assert_eq!(view.state.as_ref().unwrap().can_undo, before.can_undo);
        });
        drop(backend);
        output.publication.close();
    }
}

#[gpui::test]
fn injected_refused_start_terminal_retires_preview_with_old_canonical_camera(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    let before = editor.read_with(&visual, |v, _| Arc::clone(v.state.as_ref().unwrap()));
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let up = point(down.x + body.size.width * 0.25, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    let mut event = terminal(&mut visual, &editor);
    // Only the receive/display boundary is injected here. The worker success,
    // current-format roundtrip and canonical invalid-range refusal are tested
    // separately; this is not backend failure-injection evidence.
    event.error = Some("injected preparation refusal".into());
    event.state = Arc::clone(&before);
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert!((marker_fraction(&mut visual) - 0.25).abs() < 0.002);
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    assert!(marker_fraction(&mut visual).abs() < 0.002);
    editor.read_with(&visual, |v, _| {
        assert!(v.pending_clip_loop_audio(clip).is_none());
        assert!(v.audio_detail.event.gesture.is_none());
        assert_eq!(
            v.state.as_ref().unwrap().project.snapshot(),
            before.project.snapshot()
        );
        assert_eq!(v.state.as_ref().unwrap().can_undo, before.can_undo);
        assert!(v.error.is_some());
    });
}

#[gpui::test]
fn held_two_at_saved_start_selects_time_without_moving_audio_start(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    focus_events(&mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let up = point(down.x + body.size.width * 0.25, down.y);
    let key = gpui::Keystroke::parse("2").unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: key.clone(),
        is_held: false,
    });
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        assert!(matches!(
            v.audio_detail.event.gesture.as_ref().map(|g| g.kind),
            Some(Kind::Select)
        ))
    });
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    visual.simulate_event(gpui::KeyUpEvent { keystroke: key });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.range.is_some_and(|(a, b)| a < b));
        assert!(v.pending_clip_loop_audio(clip).is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn directed_audio_saved_start_is_explicitly_readonly_until_its_read_contract_is_extended(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ReverseClips(vec![clip])
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    assert!(visual.debug_bounds("audio-play-start-handle").is_none());
    let at = visual
        .debug_bounds("audio-play-start-readonly")
        .unwrap()
        .center();
    visual.simulate_mouse_move(at, None, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(
        visual.rendered_cursor_style(),
        Some(gpui::CursorStyle::Arrow)
    );
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(at.x - px(20.0), at.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        point(at.x - px(20.0), at.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    editor.read_with(&visual, |v, _| {
        assert!(v.audio_detail.event.gesture.is_none());
        assert!(v.pending_clip_loop_audio(clip).is_none());
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn frozen_start_outside_release_keeps_the_minimum_playable_duration(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    for command in [
        Command::from(hex_project::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }),
        Command::from(hex_project::TrackCommand::SetProjectTempo {
            tempo: hex_project::Tempo::new(90_000_000).unwrap(),
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    let span = editor.read_with(&visual, |v, _| {
        let source = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        (source.start(), source.duration())
    });
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = super::super::SnapGrid::Off;
        cx.notify();
    });
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let up = point(body.right() + px(100.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        assert_region_fixed(span, source);
        let root = source.audio_event_root();
        let end = root
            .root_frame_at(root.view_end, state.project.tempo_map())
            .unwrap();
        let position = v
            .audio_play_start_position()
            .expect("the clamped saved start stays editable");
        let frame = root
            .root_frame_at(position, state.project.tempo_map())
            .unwrap();
        assert_eq!(source.duration(), 1_000, "1/128 at 90 bpm");
        assert_eq!(end - frame, source.duration());
        assert!(
            AudioViewProjection::new(source, state.project.tempo_map())
                .unwrap()
                .root_position_for_frame(source.start())
                .unwrap()
                .is_some()
        );
    });
    assert!(visual.debug_bounds("audio-play-start-handle").is_some());
}

#[gpui::test]
fn live_musical_start_keeps_grabbed_marker_visible_through_ack_and_history(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    for command in [
        Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: hex_project::BeatTime::from_quarters(2).unwrap(),
            tempo: hex_project::Tempo::new(180_000_000).unwrap(),
        }),
        Command::from(hex_project::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    let (before, span) = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = super::super::SnapGrid::Off;
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        assert!(matches!(
            source.audio_event_root().timing,
            hex_project::AudioClipTiming::Musical { .. }
        ));
        cx.notify();
        (
            state.project.snapshot(),
            (source.start(), source.duration()),
        )
    });
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let up = point(down.x + body.size.width * 0.9, down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let root = project.clip(clip).unwrap().audio_event_root();
        let position = v.audio_play_start_position().unwrap();
        let frames = root.root_frame_at(position, project.tempo_map()).unwrap();
        assert_eq!(v.precision_text(), Some(format!("+{frames} samples")));
    });
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    let event = terminal(&mut visual, &editor);
    assert!(event.error.is_none(), "{:?}", event.error);
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        assert!((marker_fraction(&mut visual) - 0.9).abs() < 0.004);
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        (marker_fraction(&mut visual) - 0.9).abs() < 0.004,
        "new root-frame mapping must retain the grabbed source point"
    );
    let after = editor.read_with(&visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        assert_region_fixed(span, source);
        state.project.snapshot()
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert!(marker_fraction(&mut visual).abs() < 0.004);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert!((marker_fraction(&mut visual) - 0.9).abs() < 0.004);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
    });
}

#[gpui::test]
fn live_musical_outside_start_release_keeps_a_readable_source_quantum(cx: &mut TestAppContext) {
    let (files, mut visual, editor, clip) = open(cx);
    for command in [
        Command::from(hex_project::TrackCommand::SetTempoPoint {
            beat: hex_project::BeatTime::from_quarters(2).unwrap(),
            tempo: hex_project::Tempo::new(40_000_000).unwrap(),
        }),
        Command::from(hex_project::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    let (before, span) = editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = super::super::SnapGrid::Off;
        let source = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        assert!(matches!(
            source.audio_event_root().timing,
            hex_project::AudioClipTiming::Musical { .. }
        ));
        cx.notify();
        (
            v.state.as_ref().unwrap().project.snapshot(),
            (source.start(), source.duration()),
        )
    });
    visual.run_until_parked();
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let down = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let up = point(body.right() + px(100.0), down.y);
    visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let held = editor.read_with(&visual, |v, _| v.audio_play_start_position().unwrap());
    visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
    let event = terminal(&mut visual, &editor);
    assert!(event.error.is_none(), "{:?}", event.error);
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.audio_play_start_position(), Some(held))
        });
        assert!(visual.debug_bounds("audio-play-start-handle").is_some());
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let after = editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        assert_region_fixed(span, source);
        let projection = AudioViewProjection::new(source, state.project.tempo_map()).unwrap();
        assert_eq!(projection.play_start_position().unwrap(), Some(held));
        assert!(!projection.has_subframe_intro());
        assert!(
            projection
                .root_position_for_frame(source.start())
                .unwrap()
                .is_some(),
            "the first placed sample must remain readable"
        );
        let first_end = projection.occurrence(0).unwrap().destination_end;
        assert_eq!(
            first_end,
            source.start() + source.duration(),
            "unlooped play start ends cleanly at clip_end without silent tail"
        );
        assert!(source.duration() < span.1);
        assert_eq!(source.duration(), 750, "minimum at the placement tempo");
        state.project.snapshot()
    });
    assert!(visual.debug_bounds("audio-play-start-handle").is_some());
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
    });
    let path = files.root().join("live-start-end.hex");
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "{:?}", v.error);
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after);
    });
}

#[gpui::test]
fn directed_frame_repeat_start_matches_processed_pcm_through_receipt_and_roundtrip(
    cx: &mut TestAppContext,
) {
    for (trimmed, pitch, reversed) in [(false, 123, true), (true, 0, true), (true, 0, false)] {
        let cx = &mut cx.new_app();
        let (files, mut visual, editor, clip) = open(cx);
        if pitch != 0 {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::SetAudioClipPitch { clip, cents: pitch }
                ))))
            });
            pump(&editor, &mut visual);
        }
        let source_pcm = editor.read_with(&visual, |v, _| render_accepted_event(v, clip));
        for command in [
            Command::from(hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::CycleRange {
                    start: 12_000,
                    end: 36_000,
                    looping: true,
                },
            }),
            Command::from(hex_project::ClipCommand::ReverseClips(vec![clip])),
        ] {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(command)))
            });
            pump(&editor, &mut visual);
        }
        if trimmed {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::TrimClipEdge {
                        clip,
                        edge: hex_project::TrimEdge::Left,
                        frame: 5_000
                    }
                ))))
            });
            pump(&editor, &mut visual);
        }
        if !reversed {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::ReverseClips(vec![clip])
                ))))
            });
            pump(&editor, &mut visual);
        }
        let (before, old, original) = editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = super::super::SnapGrid::Off;
            let state = v.state.as_ref().unwrap();
            let source = state.project.clip(clip).unwrap();
            let old = AudioViewProjection::new(source, state.project.tempo_map())
                .unwrap()
                .play_start_position()
                .unwrap()
                .unwrap();
            cx.notify();
            (state.project.snapshot(), old, source.clone())
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("audio-play-start-readonly").is_none());
        let handle = visual.debug_bounds("audio-play-start-handle").unwrap();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        let target = 24_000_u64;
        let length = editor.read_with(&visual, |v, _| {
            v.event_viewport(&original.audio_event_root()).length
        });
        let down = handle.center();
        let up = point(
            down.x + body.size.width * ((target as f64 - old as f64) / length as f64) as f32,
            down.y,
        );
        visual.simulate_mouse_move(down, None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.rendered_cursor_style(),
            Some(gpui::CursorStyle::ResizeLeftRight)
        );
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            assert_eq!(v.audio_play_start_position(), Some(old));
            assert!(v.audio_detail.event.gesture.is_none());
            assert!(v.pending_clip_loop_audio(clip).is_none());
        });
        visual.simulate_mouse_down(down, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.audio_play_start_position(), Some(target));
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        let event = terminal(&mut visual, &editor);
        assert!(event.error.is_none(), "{:?}", event.error);
        for _ in 0..2 {
            repaint(&mut visual, &editor);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.audio_play_start_position(), Some(target))
            });
        }
        editor.update(&mut visual, |v, cx| {
            v.receive(event);
            cx.notify();
        });
        visual.run_until_parked();
        let after = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let state = v.state.as_ref().unwrap();
            let source = state.project.clip(clip).unwrap();
            assert_eq!(
                (source.start(), source.duration()),
                (original.start(), original.duration())
            );
            assert_eq!(
                source.audio_edit().unwrap().content_view.unwrap().window,
                original.audio_edit().unwrap().content_view.unwrap().window
            );
            assert_eq!(v.audio_play_start_position(), Some(target));
            let pcm = render_accepted_event(v, clip);
            for (elapsed, frame) in pcm.iter().enumerate() {
                let offset = elapsed as u64 % 24_000;
                let root = 12_000
                    + if reversed {
                        (target - 12_000 + 24_000 - offset) % 24_000
                    } else {
                        (target - 12_000 + offset) % 24_000
                    };
                assert_eq!(
                    frame, &source_pcm[root as usize],
                    "prepared reverse repeat frame {elapsed}/{trimmed}/{pitch}"
                );
            }
            state.project.snapshot()
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before)
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after)
        });
        let path = files.root().join("directed-start.hex");
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::SaveNew(path.clone())))
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after);
        });
    }
}

#[gpui::test]
fn audio_play_start_keeps_event_grid_through_drag_delayed_ack_and_history(cx: &mut TestAppContext) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = super::super::SnapGrid::Quarter;
        cx.notify();
    });
    visual.run_until_parked();

    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let scope = |visual: &mut VisualTestContext| {
        ["audio-loop-start-marker", "audio-loop-end-marker"].map(|marker| {
            let bounds = visual.debug_bounds(marker).unwrap();
            assert!(!visual.rendered_quad_paint_layers(marker, false).is_empty());
            bounds
        })
    };
    let initial_scope = scope(&mut visual);
    let initial_beat_two = visual.debug_bounds("clip-grid-line-24000").unwrap().left();
    assert!(
        (f32::from(initial_beat_two - body.left()) / f32::from(body.size.width) - 0.25).abs()
            < 0.004,
        "beat 1.2 initially sits at one quarter of the 4-beat clip",
    );

    let handle = visual
        .debug_bounds("audio-play-start-handle")
        .unwrap()
        .center();
    let free = Modifiers {
        platform: true,
        ..Default::default()
    };
    let shifted = point(handle.x + body.size.width * 0.15, handle.y);

    // The flag moves independently of the beat lines.
    visual.simulate_mouse_down(handle, MouseButton::Left, free);
    visual.simulate_mouse_move(shifted, MouseButton::Left, free);
    visual.run_until_parked();
    let held_marker = visual
        .debug_bounds("audio-play-start-marker")
        .unwrap()
        .left();
    let held_beat_two = visual.debug_bounds("clip-grid-line-24000").unwrap().left();
    assert!(held_marker > body.left() + body.size.width * 0.1);
    assert_eq!(held_beat_two, initial_beat_two);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(shifted, MouseButton::Left, free);
    visual.run_until_parked();
    assert!(
        (f32::from(visual.debug_bounds("clip-grid-line-24000").unwrap().left() - initial_beat_two))
            .abs()
            < 1.0,
        "escape restores the original grid alignment",
    );

    // Release holds the fixed grid across delayed-ACK repaints without flicker.
    visual.simulate_mouse_down(handle, MouseButton::Left, free);
    visual.simulate_mouse_move(shifted, MouseButton::Left, free);
    visual.run_until_parked();
    let released_beat_two = visual.debug_bounds("clip-grid-line-24000").unwrap().left();
    visual.simulate_mouse_up(shifted, MouseButton::Left, free);
    let event = terminal(&mut visual, &editor);
    assert!(event.error.is_none(), "{:?}", event.error);
    for _ in 0..2 {
        repaint(&mut visual, &editor);
        let pending_beat_two = visual.debug_bounds("clip-grid-line-24000").unwrap().left();
        assert!(
            (f32::from(pending_beat_two - released_beat_two)).abs() < 0.5,
            "pending play-start receipt must keep the fixed grid without release flicker",
        );
    }

    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    let acked_marker = visual
        .debug_bounds("audio-play-start-marker")
        .unwrap()
        .left();
    assert_eq!(scope(&mut visual), initial_scope);
    let acked_beat_two = visual.debug_bounds("clip-grid-line-24000").unwrap().left();
    assert!(
        (f32::from(acked_beat_two - released_beat_two)).abs() < 0.5,
        "canonical ACK keeps the exact fixed grid",
    );
    assert_eq!(acked_marker, held_marker);

    // Editing stays on the source grid. Playback follows the flag.
    editor.update(&mut visual, |v, _| {
        let state = v.state.as_ref().unwrap();
        let source = state.project.clip(clip).unwrap();
        let play_start = AudioViewProjection::new(source, state.project.tempo_map())
            .unwrap()
            .play_start_position()
            .unwrap()
            .unwrap();
        assert!(play_start > 10_000 && play_start < 20_000);
        assert_eq!(
            v.event_snap_position(26_000, false),
            Some(24_000),
            "event snapping uses the source-aligned quarter-note grid",
        );
        v.audio_detail.event.cursor = play_start;
        assert_eq!(
            v.audio_editor_cursor_play_start(),
            Some(source.start()),
            "cursor at the new play start maps to clip.start()",
        );
    });

    // Undo and Redo preserve grid alignment.
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    assert!(
        (f32::from(visual.debug_bounds("clip-grid-line-24000").unwrap().left() - initial_beat_two))
            .abs()
            < 1.0,
        "undo restores the original grid",
    );
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    assert!(
        (f32::from(visual.debug_bounds("clip-grid-line-24000").unwrap().left() - acked_beat_two))
            .abs()
            < 1.0,
        "redo restores the fixed grid",
    );
}

#[gpui::test]
fn looped_audio_without_placement_drags_play_start_with_delayed_ack_and_undo(
    cx: &mut TestAppContext,
) {
    for warped in [false, true] {
        let cx = &mut cx.new_app();
        let (_files, mut visual, editor, clip) = open(cx);
        if warped {
            editor.update(&mut visual, |v, _| {
                let state = v.state.as_ref().unwrap();
                let settings = hex_project::default_audio_warp(
                    state.project.clip(clip).unwrap(),
                    state.project.tempo_map(),
                    hex_project::WarpMode::RePitch,
                )
                .unwrap();
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::ClipCommand::SetAudioClipWarp {
                        clip,
                        settings: Some(settings),
                    },
                ))));
            });
            pump(&editor, &mut visual);
        }
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::SetClipLooping {
                    clip,
                    looping: true,
                },
            ))));
        });
        pump(&editor, &mut visual);

        let (before, span, source_pcm) = editor.update(&mut visual, |v, cx| {
            v.audio_detail.event.grid = super::super::SnapGrid::Off;
            let state = v.state.as_ref().unwrap();
            let source = state.project.clip(clip).unwrap();
            assert!(source.looping(), "loop should be enabled (warped={warped})");
            assert!(
                source
                    .audio_edit()
                    .and_then(|edit| edit.placement)
                    .is_none(),
                "fixture must exercise looped clip without an existing placement (warped={warped})",
            );
            let pcm = (!warped).then(|| render_accepted_event(v, clip));
            cx.notify();
            (
                state.project.snapshot(),
                (source.start(), source.duration()),
                pcm,
            )
        });
        visual.run_until_parked();

        assert!(
            visual.debug_bounds("audio-play-start-readonly").is_none(),
            "looped clip play start must be editable (warped={warped})",
        );
        let handle = visual
            .debug_bounds("audio-play-start-handle")
            .unwrap()
            .center();
        let body = visual.debug_bounds("audio-events-waveform").unwrap();
        visual.simulate_mouse_move(handle, None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.rendered_cursor_style(),
            Some(gpui::CursorStyle::ResizeLeftRight),
        );

        let moved = point(handle.x + body.size.width * 0.25, handle.y);
        visual.simulate_mouse_down(handle, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(moved, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let target = editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
            v.audio_play_start_position().unwrap()
        });
        assert!(
            target > 0,
            "dragged play start should advance (warped={warped})"
        );
        let dragged_fraction = marker_fraction(&mut visual);

        visual.simulate_mouse_up(moved, MouseButton::Left, Modifiers::default());
        let event = terminal(&mut visual, &editor);
        assert!(event.error.is_none(), "{:?}", event.error);
        for _ in 0..2 {
            repaint(&mut visual, &editor);
            editor.read_with(&visual, |v, _| {
                assert_eq!(v.audio_play_start_position(), Some(target));
            });
            assert!(
                (marker_fraction(&mut visual) - dragged_fraction).abs() < 0.004,
                "pending receipt must hold dragged play start without release flicker (warped={warped})",
            );
        }

        editor.update(&mut visual, |v, cx| {
            v.receive(event);
            cx.notify();
        });
        repaint(&mut visual, &editor);
        let after = editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let source = state.project.clip(clip).unwrap();
            assert_region_fixed(span, source);
            assert!(
                source.looping(),
                "looping must stay enabled (warped={warped})"
            );
            let placement = source.audio_edit().unwrap().placement.unwrap();
            assert_eq!(placement.mode, hex_project::AudioViewMode::Repeat);
            assert_eq!(placement.cycle_phase, target);
            assert_eq!(v.audio_play_start_position(), Some(target));
            if let Some(source_pcm) = source_pcm.as_ref() {
                let pcm = render_accepted_event(v, clip);
                assert_eq!(pcm.len(), source_pcm.len());
                for (elapsed, frame) in pcm.iter().enumerate() {
                    let expected = source_pcm[(target as usize + elapsed) % source_pcm.len()];
                    assert_eq!(*frame, expected, "looped play-start PCM frame {elapsed}");
                }
            }
            state.project.snapshot()
        });
        assert!(
            (marker_fraction(&mut visual) - dragged_fraction).abs() < 0.004,
            "accepted play start must remain aligned with released preview (warped={warped})",
        );

        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().project.snapshot(), after);
        });
    }
}

#[gpui::test]
fn audio_clip_end_drag_resizes_unlooped_clip_through_delayed_ack_and_keeps_grid_and_loop_fixed(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        // Set a retained dimmed loop brace [12_000, 48_000) first so we verify
        // ClipEnd edits never disturb the loop brace, play_start, or grid.
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::ScopeRange {
                    start: 12_000,
                    end: 48_000,
                    looping: false,
                },
            }
        ))));
        cx.notify();
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let grid_before = editor.read_with(&visual, |v, _| {
        let root = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_event_root();
        v.event_project_window(&root).unwrap()
    });
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let end_handle = visual.debug_bounds("audio-clip-end-handle").unwrap();
    let clip_selector = Box::leak(format!("clip-visual-{}", clip.value()).into_boxed_str());
    let original_clip_bounds = visual.debug_bounds(clip_selector).unwrap();
    let drag_target = point(body.left() + body.size.width * 0.75, end_handle.center().y);

    visual.simulate_mouse_down(end_handle.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(drag_target, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    let held_end_x = visual.debug_bounds("audio-clip-end-marker").unwrap().left();
    let held_clip_bounds = visual.debug_bounds(clip_selector).unwrap();
    assert!(
        held_clip_bounds.size.width < original_clip_bounds.size.width,
        "dragging audio clip end must shrink Arrangement clip preview live"
    );
    assert_eq!(held_clip_bounds.left(), original_clip_bounds.left());
    editor.read_with(&visual, |v, _| {
        let root = v
            .state
            .as_ref()
            .unwrap()
            .project
            .clip(clip)
            .unwrap()
            .audio_event_root();
        assert_eq!(
            v.event_project_window(&root).unwrap(),
            grid_before,
            "dragging clip end must not shift the clip editor grid"
        );
    });

    visual.simulate_mouse_up(drag_target, MouseButton::Left, Modifiers::default());
    let event = terminal(&mut visual, &editor);
    assert!(event.error.is_none(), "{:?}", event.error);
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        assert_eq!(
            visual.debug_bounds("audio-clip-end-marker").unwrap().left(),
            held_end_x,
            "pending receipt must hold clip-end marker without release flicker"
        );
        assert_eq!(
            visual.debug_bounds(clip_selector).unwrap(),
            held_clip_bounds,
            "pending receipt must hold Arrangement clip preview without release flicker"
        );
    }

    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let root = c.audio_event_root();
        assert_eq!(c.start(), 0);
        assert!(c.duration() < 96_000 && c.duration() > 48_000);
        assert_eq!(root.view_start, 0);
        assert_eq!(root.view_end, c.duration());
        assert_eq!(root.loop_bounds(), (12_000, 48_000));
        assert_eq!(
            v.event_project_window(&root).unwrap(),
            grid_before,
            "accepted clip-end edit must leave the clip editor grid unchanged"
        );
    });

    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}

#[gpui::test]
fn audio_looped_play_start_lead_in_and_scope_start_preserve_grid_and_alignment(
    cx: &mut TestAppContext,
) {
    let (_files, mut visual, editor, clip) = open(cx);
    editor.update(&mut visual, |v, cx| {
        v.audio_detail.event.grid = SnapGrid::Off;
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: AudioViewResizeOperation::ScopeRange {
                    start: 24_000,
                    end: 72_000,
                    looping: true,
                },
            }
        ))));
        cx.notify();
    });
    pump(&editor, &mut visual);

    // 1. Scope start moved past play_start (0) created repeat_lead_in = 24_000
    // without moving play_start or shifting the grid, and dimmed ClipEnd aligns
    // with single-cycle loop_end (72_000).
    let grid_at_zero = editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let root = c.audio_event_root();
        assert_eq!((c.start(), c.duration()), (0, 96_000));
        assert_eq!(root.loop_bounds(), (24_000, 72_000));
        assert_eq!(root.repeat_lead_in, Some(24_000));
        assert_eq!(v.audio_play_start_position(), Some(0));
        assert_eq!(v.audio_clip_end_position(), Some((72_000, false)));
        v.event_project_window(&root).unwrap()
    });
    assert!(
        visual.debug_bounds("audio-clip-end-readonly").is_some(),
        "looping audio clip displays a single-cycle read-only clip-end marker at loop_end"
    );

    // 2. Dragging PlayStart inside the lead-in region [0, 24_000) updates
    // repeat_lead_in through delayed ACK without release flicker.
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let body = visual.debug_bounds("audio-events-waveform").unwrap();
    let start_handle = visual.debug_bounds("audio-play-start-handle").unwrap();
    let lead_target = point(
        body.left() + body.size.width * 0.125,
        start_handle.center().y,
    );
    visual.simulate_mouse_down(
        start_handle.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(lead_target, MouseButton::Left, Modifiers::default());
    repaint(&mut visual, &editor);
    let held_fraction = marker_fraction(&mut visual);
    visual.simulate_mouse_up(lead_target, MouseButton::Left, Modifiers::default());
    let event = terminal(&mut visual, &editor);
    assert!(event.error.is_none(), "{:?}", event.error);
    for _ in 0..3 {
        repaint(&mut visual, &editor);
        assert!(
            (marker_fraction(&mut visual) - held_fraction).abs() < 0.004,
            "pending receipt must hold lead-in play start without release flicker"
        );
    }
    editor.update(&mut visual, |v, cx| {
        v.receive(event);
        cx.notify();
    });
    repaint(&mut visual, &editor);
    let grid_at_lead = editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let root = c.audio_event_root();
        assert_eq!((c.start(), c.duration()), (0, 96_000));
        assert_eq!(root.loop_bounds(), (24_000, 72_000));
        let play_start = v.audio_play_start_position().unwrap();
        assert!(play_start > 0 && play_start < 24_000);
        assert_eq!(root.repeat_lead_in, Some(24_000 - play_start));
        let grid = v.event_project_window(&root).unwrap();
        assert_eq!(
            grid, grid_at_zero,
            "slipping PlayStart must preserve the clip editor grid"
        );
        grid
    });

    // 3. Moving the loop start edge again leaves play_start AND the grid fixed!
    let loop_start_handle = visual.debug_bounds("audio-loop-start").unwrap();
    let loop_shift = point(
        loop_start_handle.center().x + body.size.width * 0.125,
        loop_start_handle.center().y,
    );
    visual.simulate_mouse_down(
        loop_start_handle.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(loop_shift, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(loop_shift, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let c = v.state.as_ref().unwrap().project.clip(clip).unwrap();
        let root = c.audio_event_root();
        assert!(root.view_start > 24_000);
        assert_eq!(
            v.event_project_window(&root).unwrap(),
            grid_at_lead,
            "adjusting the scope bar start must never shift the clip editor grid"
        );
    });

    // Undo twice returns cleanly to `before`.
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
    });
}
