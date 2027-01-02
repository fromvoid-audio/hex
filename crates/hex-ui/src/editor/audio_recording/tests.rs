use super::*;
use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{AppContext, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_audio::input_capture::{
    CoordinatedOutcome, MonitorStream, TakeSetupJob, spawn_coordinated_take_gated,
};
#[cfg(target_os = "macos")]
use hex_audio::input_devices::InputDevice;
use hex_session::service::Request;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Acquire},
    mpsc,
};

#[gpui::test]
fn recording_still_allows_clip_selection_and_browser_navigation(cx: &mut TestAppContext) {
    let (project, source, destination, clip) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, cx| {
        view.toggle_track_arm(destination, view.project_generation, false);
        view.selected_track = Some(destination);
        view.recording
            .audio
            .set_test_blocks_edits(destination, true);
        cx.notify();
    });
    visual.run_until_parked();
    let label = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
    let bounds = visual.debug_bounds(label).expect("clip label");
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(source));
        assert!(view.clip_is_selected(clip));
        assert!(!view.drag_available());
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let open = view.browser.open;
            view.toggle_browser(window, cx);
            assert_ne!(view.browser.open, open);
            view.toggle_browser(window, cx);
            assert!(view.is_track_armed(destination));
            assert!(view.recording.audio.blocks_edits());
            view.recording
                .audio
                .set_test_blocks_edits(destination, false);
        });
    });
}

#[gpui::test]
fn track_arm_is_exclusive_and_owns_recording_target_until_disarmed(cx: &mut TestAppContext) {
    let (project, first, second, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let click_arm = |visual: &mut VisualTestContext, track: hex_project::TrackId| {
        let selector = Box::leak(format!("track-audio-arm-{}", track.value()).into_boxed_str());
        let point = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(point, Modifiers::default());
        visual.run_until_parked();
    };
    click_arm(&mut visual, first);
    editor.update(&mut visual, |view, _| {
        view.selected_track = Some(second);
        assert!(
            view.recording
                .audio
                .is_audio_armed(view.project_generation, first)
        );
        assert_eq!(
            view.recording.audio.target_track(
                view.project_generation,
                &view.state.as_ref().unwrap().project,
                view.selected_track
            ),
            Some(first)
        );
    });
    click_arm(&mut visual, second);
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .recording
                .audio
                .is_audio_armed(view.project_generation, first)
        );
        assert!(
            view.recording
                .audio
                .is_audio_armed(view.project_generation, second)
        );
    });
    click_arm(&mut visual, second);
    editor.read_with(&visual, |view, _| {
        assert!(view.recording.audio.armed_track.is_none());
        assert_eq!(
            view.recording.audio.target_track(
                view.project_generation,
                &view.state.as_ref().unwrap().project,
                view.selected_track
            ),
            Some(second)
        );
    });
}

#[gpui::test]
fn audio_arm_refuses_changes_during_preparation_and_clears_stale_target(cx: &mut TestAppContext) {
    let (project, first, second, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    let (_sender, result) = mpsc::sync_channel(1);
    editor.update(&mut visual, |view, _| {
        view.toggle_audio_arm(first, view.project_generation);
        let state = view.state.as_ref().unwrap();
        let context = AudioBatchContext {
            project_generation: view.project_generation,
            revision: state.revision,
            active_gesture: false,
        };
        view.recording.audio.stage = Stage::Opening {
            binding: Binding {
                source: AppliedAudioSource {
                    context: hex_engine::AudioSourceContext {
                        project_generation: context.project_generation,
                        editor_revision: context.revision,
                    },
                    audio_revision: 1,
                    output_identity: 2,
                },
                track: first,
                cell: None,
                context,
            },
            setup: TakeSetupJob::from_test_parts(Arc::new(AtomicBool::new(false)), result),
        };
    });
    visual.run_until_parked();
    let arm = Box::leak(format!("track-audio-arm-{}", first.value()).into_boxed_str());
    let position = visual.debug_bounds(arm).unwrap().center();
    visual.simulate_click(
        position,
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        assert!(view.is_track_armed(first));
        assert!(!view.device_panel.sample_recorder.is_armed(
            view.project_generation,
            crate::editor::sample_recorder::Arm::Output(hex_engine::OutputCaptureId::Track(first)),
        ));
        view.toggle_audio_arm(second, view.project_generation);
        assert!(
            view.recording.audio
                .is_audio_armed(view.project_generation, first)
        );
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("finish the audio recording")
        );
        view.recording.audio
            .reconcile_audio_arm(&hex_project::Project::new(48_000).unwrap(), false);
        assert!(view.recording.audio.armed_track.is_none());
        assert!(matches!(&view.recording.audio.stage, Stage::Opening { binding, .. } if binding.track == first));
        view.recording.audio.stage = Stage::Idle;
        view.toggle_audio_arm(second, view.project_generation);
        let project = Arc::clone(&view.state.as_ref().unwrap().project);
        view.recording.audio.reconcile_audio_arm(&project, true);
        assert!(view.recording.audio.armed_track.is_none());
        view.toggle_audio_arm(second, view.project_generation + 1);
        assert!(view.recording.audio.armed_track.is_none());
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::VerifiedStreaming;
        view.toggle_audio_arm(second, view.project_generation);
        assert!(view.recording.audio.armed_track.is_none());
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("reopen the project in resident mode to record")
        );
    });
}

fn monitored_fixture(
    cx: &mut TestAppContext,
    looping: bool,
    console: bool,
) -> (
    super::super::worker_ui_fixture::WorkerUiFixture,
    hex_audio::worker_fixture::InputObserver,
    PathBuf,
) {
    use hex_project::Command;
    let mut commands = vec![Command::from(hex_project::TrackCommand::AddTrack {
        name: "input".into(),
    })];
    if looping {
        commands.push(Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: 0,
            end: 256,
            enabled: true,
        }));
    }
    let mut fixture =
        super::super::worker_ui_fixture::open_with_section_support(cx, commands, false, true);
    fixture
        .observe_recording_source
        .store(looping, std::sync::atomic::Ordering::Release);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        let audio = view.audio.as_mut().unwrap();
        audio
            .control
            .bind_resident_transport(view.project_generation);
        audio
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
        view.recording.audio.software_monitor = true;
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let (binding, reader) = editor.update(cx, |view, _| {
        let context = AudioBatchContext {
            project_generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
            active_gesture: false,
        };
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        let audio = view.audio.as_mut().unwrap();
        let source = audio.control.status().unwrap().recording_source().unwrap();
        assert_eq!(
            source.context.project_generation,
            context.project_generation
        );
        assert_eq!(source.context.editor_revision, context.revision);
        let mut reader = audio.control.start_bound_output_recording(source).unwrap();
        let cell = console.then(|| view.state.as_ref().unwrap().project.scenes()[0].id());
        if let Some(scene) = cell {
            audio
                .control
                .arm_console_audio(
                    track.value(),
                    scene.value(),
                    &mut reader,
                    hex_engine::LaunchQuantization::Immediate,
                )
                .unwrap();
        }
        view.recording.audio.clock = super::loop_switch::TakeClock::new(
            &reader,
            view.state.as_ref().unwrap().project.loop_region(),
        );
        (
            Binding {
                source,
                track,
                cell,
                context,
            },
            reader,
        )
    });
    let (input, monitor, observer) = hex_audio::worker_fixture::monitored_input().unwrap();
    let monitor = Box::new(MonitorStream::new_on_control(monitor, 48_000).ok().unwrap());
    let path = crate::test_temp::unique_file_path("hex-monitor-ui", "wav");
    let job = spawn_coordinated_take_gated(input, reader, path.clone()).unwrap();
    let (sender, result) = mpsc::sync_channel(1);
    sender
        .send(Ok(PreparedTake {
            job,
            monitor: Some(monitor),
        }))
        .unwrap();
    editor.update(cx, |view, _| {
        view.recording.audio.stage = Stage::Opening {
            binding,
            setup: TakeSetupJob::from_test_parts(Arc::new(AtomicBool::new(false)), result),
        };
        assert!(view.tick_audio_recording());
        assert!(matches!(
            view.recording.audio.stage,
            Stage::Capturing {
                monitoring: Monitoring::Waiting,
                ..
            }
        ));
    });
    (fixture, observer, path)
}

#[cfg(target_os = "macos")]
fn prime_recording_fixture(
    fixture: &mut super::super::worker_ui_fixture::WorkerUiFixture,
    observer: &hex_audio::worker_fixture::InputObserver,
    cx: &mut TestAppContext,
    deadline: std::time::Instant,
) -> u32 {
    let mut offset = 0;
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        assert!(!observer.started());
        let capturing = fixture.editor.read_with(cx, |view, _| {
            view.audio
                .as_ref()
                .unwrap()
                .control
                .sample_recording_phase()
                == Some(hex_audio::sample_recording::Phase::Capturing)
        });
        if capturing {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "output timing did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(observer.set_capture_frame(offset + 64));
    let end = offset + 1536;
    while offset < end {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        assert!(!observer.started());
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    offset
}

#[cfg(target_os = "macos")]
fn assert_fixture_take(path: &std::path::Path) {
    let mut wav = hex_media::WavFrameReader::open(
        path,
        hex_media::WavReaderLimits::new(65_536, 2048, 32, 64),
    )
    .unwrap();
    assert_eq!(wav.read_frames(0, 64).unwrap(), vec![[0.25; 2]; 64]);
}

fn assert_monitor_reusable(
    fixture: &mut super::super::worker_ui_fixture::WorkerUiFixture,
    cx: &mut TestAppContext,
) {
    let (input, monitor, _) = hex_audio::worker_fixture::monitored_input().unwrap();
    let stream = Box::new(MonitorStream::new_on_control(monitor, 48_000).ok().unwrap());
    fixture.editor.update(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        let audio = view.audio.as_mut().unwrap();
        let source = audio.control.status().unwrap().recording_source().unwrap();
        let control = audio.control.input_monitor().unwrap();
        assert!(
            control
                .publish(stream, source, hex_engine::OutputCaptureId::Track(track))
                .is_ok()
        );
        control.stop();
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    fixture.editor.update(cx, |view, _| {
        assert!(
            view.audio
                .as_mut()
                .unwrap()
                .control
                .input_monitor()
                .unwrap()
                .reclaim()
                .is_some()
        )
    });
    drop(input);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn monitor_callback_acknowledgment_gates_recording_and_stop_reclaims(cx: &mut TestAppContext) {
    check_input_preview(cx, InputAction::Stop);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn replacing_a_project_retires_its_input_preview_before_the_writer_finishes(
    cx: &mut TestAppContext,
) {
    check_input_preview(cx, InputAction::Replace);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn monitored_input_preserves_wrapped_audio_when_loop_is_switched_off(cx: &mut TestAppContext) {
    check_input_preview(cx, InputAction::SwitchOff);
}

#[cfg(target_os = "macos")]
enum InputAction {
    Stop,
    Replace,
    SwitchOff,
}

#[cfg(target_os = "macos")]
fn check_input_preview(cx: &mut TestAppContext, action: InputAction) {
    let invalidate = matches!(action, InputAction::Replace);
    let switching = matches!(action, InputAction::SwitchOff);
    let (mut fixture, observer, path) = monitored_fixture(cx, switching, false);
    let editor = fixture.editor.clone();
    for _ in 0..4 {
        editor.update(cx, |view, _| {
            view.tick_audio_recording();
        });
        assert!(!observer.started());
    }
    let deadline = crate::test_wait::hang_deadline();
    // Continue output history while the editor withholds its permit.
    let mut offset = prime_recording_fixture(&mut fixture, &observer, cx, deadline);
    // The fixture starts playback 64 frames before its timestamped output,
    // then schedules capture 64 frames into the final 1,536 frames of history.
    let expected_start = u64::from(offset - 1536 + 64 + 64);
    editor.update(cx, |view, _| {
        assert_eq!(
            view.audio
                .as_mut()
                .unwrap()
                .control
                .input_monitor()
                .unwrap()
                .status(),
            MonitorStatus::Priming
        );
        view.tick_audio_recording();
    });
    // Wait for the input capture worker to enter Capturing and for the editor
    // to observe `started == true` before pumping the finite 1,024-sample
    // monitor fixture, so heavy CPU contention cannot drain the monitor ring to
    // Underrun while `started` is still false.
    loop {
        let capture_started = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(
                view.recording.audio.stage,
                Stage::Capturing { started: true, .. }
            )
        });
        if observer.started() && capture_started {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "recording did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let mut heard = false;
    while !heard {
        let mut output = [[0.0; 2]; 64];
        fixture
            .backend
            .render_recording_fixture(&mut output, offset)
            .unwrap();
        heard |= output.iter().any(|frame| *frame != [0.0; 2]);
        offset += 64;
        editor.update(cx, |view, _| {
            view.tick_audio_recording();
        });
        assert!(
            std::time::Instant::now() < deadline,
            "monitored input did not reach output"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(observer.started());
    assert!(heard, "monitored input did not reach output");
    loop {
        let visible = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            let track = view.state.as_ref().unwrap().project.tracks()[0].id();
            assert!(
                view.recording
                    .audio
                    .live_waveform(view.project_generation + 1, track)
                    .is_none()
            );
            let Some(wave) = view
                .recording
                .audio
                .live_waveform(view.project_generation, track)
            else {
                return false;
            };
            assert_eq!(wave.extrema(0..wave.frames()), Some([0.25, 0.25]));
            if switching {
                wave.timeline_start() == Some(0)
                    && wave.frames() == (expected_start + 1024 - 1) % 256 + 1
            } else {
                assert_eq!(wave.timeline_start(), Some(expected_start));
                wave.frames() == 1024
            }
        });
        if visible {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "hardware input is missing from the armed lane before Stop"
        );
        std::thread::yield_now();
    }
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Arrangement;
        view.viewport = Some(crate::editor::Viewport {
            start: if switching {
                0
            } else {
                expected_start.saturating_sub(32)
            },
            length: 1536,
        });
        cx.notify();
    });
    visual.run_until_parked();
    visual
        .debug_bounds("live-audio-recording-waveform")
        .expect("input waveform painted during capture");
    drop(visual);
    if switching {
        let before = editor.read_with(cx, |view, _| {
            view.audio_status().unwrap().recording_source().unwrap()
        });
        editor.update(cx, |view, _| {
            view.toggle_loop();
            assert!(view.pending_recording_loop_toggle(), "{:?}", view.error);
        });
        // The input fixture contains only 1024 frames. Keep the output
        // quiescent until the worker has queued the switch, then let audio
        // install it before the editor can see the worker response.
        while fixture.backend.ordinary_publication_idle_on_control() != Some(false) {
            assert!(
                Instant::now() < deadline,
                "loop publication was not submitted"
            );
            std::thread::yield_now();
        }
        loop {
            let mut output = [[0.; 2]; 64];
            fixture
                .backend
                .render_recording_fixture(&mut output, offset)
                .unwrap();
            offset += 64;
            let source = editor.read_with(cx, |view, _| {
                view.audio_status().unwrap().recording_source().unwrap()
            });
            if source != before {
                assert!(output.iter().any(|frame| *frame != [0.; 2]));
                break;
            }
            assert!(Instant::now() < deadline, "output did not change");
            std::thread::yield_now();
        }
        loop {
            let applied = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                view.recording.audio.permits_loop_toggle()
                    && !view
                        .state
                        .as_ref()
                        .unwrap()
                        .project
                        .loop_region()
                        .unwrap()
                        .enabled()
            });
            if applied {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "editor did not follow the output"
            );
            std::thread::yield_now();
        }
    }
    editor.update(cx, |view, _| {
        if invalidate {
            view.project_generation += 1;
            view.tick_audio_recording();
            assert!(view.recording.audio.preview.is_none());
        } else {
            view.toggle_audio_recording();
        }
    });
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        let done = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(view.recording.audio.stage, Stage::Idle)
                && view.recording.audio.retiring_monitor_output.is_none()
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "recording did not stop"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(path.exists(), "completed take was not retained");
    assert_fixture_take(&path);
    if switching {
        loop {
            let committed = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                let state = view.state.as_ref().unwrap();
                !state.project.tracks()[0].clips().is_empty()
            });
            if committed {
                break;
            }
            fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
            assert!(Instant::now() < deadline, "input commit did not complete");
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            let clip = &state.project.tracks()[0].clips()[0];
            let length = (expected_start + 1024 - 1) % 256 + 1;
            assert_eq!(
                (clip.start(), clip.duration(), clip.source_offset()),
                (0, length, 1024 - length)
            );
            assert!(!state.project.loop_region().unwrap().enabled());
        });
    }
    assert_monitor_reusable(&mut fixture, cx);
    editor.read_with(cx, |view, _| {
        if invalidate {
            assert!(view.recording.audio.preview.is_none());
            assert!(view.persistence.audio_batch.is_none());
            assert!(
                view.error
                    .as_ref()
                    .is_some_and(|e| e.contains("project changed"))
            );
        } else {
            assert!(view.error.is_none(), "{:?}", view.error);
        }
    });
    fixture.finish(cx);
    std::fs::remove_file(path).unwrap();
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn a_console_cell_keeps_the_whole_input_across_arrangement_loops(cx: &mut TestAppContext) {
    let (mut fixture, observer, path) = monitored_fixture(cx, true, true);
    let editor = fixture.editor.clone();
    let (track, scene) = editor.update(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let cell = (project.tracks()[0].id(), project.scenes()[0].id());
        assert_eq!(view.recording_cell(), Some(cell));
        cell
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut offset = prime_recording_fixture(&mut fixture, &observer, cx, deadline);
    // The input fixture holds 1,024 frames, four passes of the 256 frame loop.
    let captured = |view: &mut EditorView| {
        view.tick_audio_recording();
        let audio = &view.recording.audio;
        assert!(
            audio
                .live_waveform(view.project_generation, track)
                .is_none()
        );
        audio.preview.as_ref().is_some_and(|preview| {
            assert_eq!(preview.peaks.timeline_start(), None);
            preview.peaks.frames() == 1024
        })
    };
    while !editor.update(cx, |view, _| captured(view)) {
        assert!(Instant::now() < deadline, "the input was not captured");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // The writer is now ready. Drive the next real output quantum so the
    // device can acknowledge the punch before the control thread stops it.
    fixture
        .backend
        .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
        .unwrap();
    offset += 64;
    editor.update(cx, |view, _| {
        view.tick_audio_recording();
        assert!(
            view.audio
                .as_ref()
                .unwrap()
                .control
                .console_punch()
                .is_some()
        );
        assert!(!view.recording.audio.preparing());
        view.toggle_audio_recording();
    });
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        let filled = editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert!(project.tracks()[0].clips().is_empty());
            let Some(hex_project::SessionCellContent::Audio(clip)) =
                project.session_cell(track, scene)
            else {
                return false;
            };
            let cycle = clip.loop_range().unwrap();
            assert_eq!((clip.source_start(), clip.source_end()), (0, 1024));
            assert_eq!((cycle.start(), cycle.end()), (0, 1024));
            true
        });
        if filled {
            break;
        }
        assert!(Instant::now() < deadline, "the take did not reach its cell");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_fixture_take(&path);
    assert_monitor_reusable(&mut fixture, cx);
    fixture.finish(cx);
    std::fs::remove_file(path).unwrap();
}

#[gpui::test]
fn cancel_before_monitor_ack_never_starts_input_and_retires_owner(cx: &mut TestAppContext) {
    let (mut fixture, observer, path) = monitored_fixture(cx, false, false);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| view.toggle_audio_recording());
    let deadline = crate::test_wait::hang_deadline();
    let mut offset = 0;
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        let done = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(view.recording.audio.stage, Stage::Idle)
                && view.recording.audio.retiring_monitor_output.is_none()
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "canceled job did not stop"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(!observer.started());
    assert!(!path.exists());
    assert_monitor_reusable(&mut fixture, cx);
    fixture.finish(cx);
}

#[gpui::test]
fn output_fault_before_monitor_ack_stops_preparation_and_returns_owner(cx: &mut TestAppContext) {
    let (mut fixture, observer, path) = monitored_fixture(cx, false, false);
    let editor = fixture.editor.clone();
    fixture.backend.report_device_error().unwrap();
    let deadline = crate::test_wait::hang_deadline();
    let mut offset = 0;
    loop {
        let _ = fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset);
        offset += 64;
        let done = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(view.recording.audio.stage, Stage::Idle)
                && view.recording.audio.retiring_monitor_output.is_none()
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "faulted job did not stop"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(!observer.started());
    assert!(!path.exists());
    editor.read_with(cx, |view, _| assert!(view.error.is_some()));
    assert_monitor_reusable(&mut fixture, cx);
    fixture.finish(cx);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn monitor_underrun_reports_error_without_discarding_input_take(cx: &mut TestAppContext) {
    let (mut fixture, observer, path) = monitored_fixture(cx, false, false);
    let editor = fixture.editor.clone();
    let deadline = crate::test_wait::hang_deadline();
    let mut offset = prime_recording_fixture(&mut fixture, &observer, cx, deadline);
    editor.update(cx, |view, _| {
        view.tick_audio_recording();
    });
    // Observe `started == true` before pumping the finite 1,024-sample monitor
    // fixture to underrun so under-load scheduling cannot trigger underrun while
    // `started` is still false (which aborts pre-start setup).
    loop {
        let capture_started = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(
                view.recording.audio.stage,
                Stage::Capturing { started: true, .. }
            )
        });
        if observer.started() && capture_started {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "recording did not start before monitor underrun test"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        let failed = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(
                view.recording.audio.stage,
                Stage::Capturing {
                    started: true,
                    stopping: false,
                    monitoring: Monitoring::Failed,
                    ..
                }
            )
        });
        if failed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "monitor did not report underrun"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(observer.started());
    editor.read_with(cx, |view, _| {
        assert!(view.error.as_ref().unwrap().contains("underrun"))
    });
    editor.update(cx, |view, _| view.toggle_audio_recording());
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        offset += 64;
        let done = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            matches!(view.recording.audio.stage, Stage::Idle)
                && view.recording.audio.retiring_monitor_output.is_none()
        });
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "recording did not stop after monitor failure"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(path.exists(), "input take was lost after monitoring failed");
    editor.read_with(cx, |view, _| {
        assert!(view.error.as_ref().unwrap().contains("underrun"))
    });
    fixture.finish(cx);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn software_monitor_waits_for_priming_and_reports_terminal_states() {
    assert_eq!(
        monitor_action(Monitoring::Waiting, Some(MonitorStatus::Pending)),
        MonitorAction::Wait
    );
    assert_eq!(
        monitor_action(Monitoring::Waiting, Some(MonitorStatus::Priming)),
        MonitorAction::StartInput
    );
    assert_eq!(
        monitor_action(Monitoring::Active, Some(MonitorStatus::Running)),
        MonitorAction::Continue
    );
    assert_eq!(
        monitor_action(Monitoring::Active, Some(MonitorStatus::Underrun)),
        MonitorAction::Failed("input monitor underrun")
    );
    assert_eq!(
        monitor_action(Monitoring::Waiting, Some(MonitorStatus::SourceChanged)),
        MonitorAction::Failed("audio source changed")
    );
    assert_eq!(
        monitor_action(Monitoring::Waiting, None),
        MonitorAction::Failed("audio output is unavailable")
    );
}

#[gpui::test]
fn software_monitor_toggle_is_explicit_and_locked_during_setup(cx: &mut TestAppContext) {
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, _| {
        assert!(!view.recording.audio.software_monitor);
        view.toggle_software_monitor();
        assert!(view.recording.audio.software_monitor);
        let (_sender, result) = mpsc::sync_channel(1);
        let context = AudioBatchContext {
            project_generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
            active_gesture: false,
        };
        view.recording.audio.stage = Stage::Opening {
            binding: Binding {
                source: AppliedAudioSource {
                    context: hex_engine::AudioSourceContext {
                        project_generation: context.project_generation,
                        editor_revision: context.revision,
                    },
                    audio_revision: 1,
                    output_identity: 2,
                },
                track,
                cell: None,
                context,
            },
            setup: TakeSetupJob::from_test_parts(Arc::new(AtomicBool::new(false)), result),
        };
        view.toggle_software_monitor();
        assert!(view.recording.audio.software_monitor);
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("finish audio recording")
        );
        view.recording.audio.stage = Stage::Idle;
        view.recording.audio.retiring_monitor_output = Some(2);
        assert!(view.recording.audio.needs_poll());
        view.toggle_audio_recording();
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("wait for software monitoring")
        );
        view.tick_audio_recording();
        assert!(!view.recording.audio.needs_poll());
    });
}

#[gpui::test]
fn audio_record_target_refuses_a_group_track(cx: &mut TestAppContext) {
    let (project, first, _, _) = audio_project();
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[first]).unwrap(),
                name: "group".into(),
            },
        ))
        .unwrap();
    let project = editor.project();
    let group = project
        .tracks()
        .iter()
        .find(|track| track.is_group())
        .unwrap()
        .id();
    assert_eq!(
        Recorder::default().target_track(0, project, Some(group)),
        None
    );
    let (window, view) = editor_window(cx, project.clone(), Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let selector = Box::leak(format!("track-audio-arm-{}", group.value()).into_boxed_str());
    let position = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(position, Modifiers::default());
    visual.run_until_parked();
    view.read_with(&visual, |view, _| {
        assert!(
            !view
                .recording
                .audio
                .is_audio_armed(view.project_generation, group)
        );
    });
    visual.simulate_click(
        position,
        Modifiers {
            alt: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    visual.simulate_click(position, Modifiers::default());
    visual.run_until_parked();
    view.read_with(&visual, |view, _| {
        assert!(!view.is_track_armed(group));
        assert!(view.device_panel.sample_recorder.is_armed(
            view.project_generation,
            crate::editor::sample_recorder::Arm::Output(hex_engine::OutputCaptureId::Track(group)),
        ));
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn settings_audio_input_selects_exact_identity_preserves_name_and_configures_monitoring(
    cx: &mut TestAppContext,
) {
    cx.update(super::super::bind_editor_keys);
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let first: InputDeviceId = "coreaudio:interface-a".parse().unwrap();
    let second: InputDeviceId = "coreaudio:interface-b".parse().unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(900.0)));
    visual.run_until_parked();

    // Audio input and monitoring controls are no longer in the top toolbar.
    assert!(visual.debug_bounds("audio-input-picker").is_none());
    assert!(visual.debug_bounds("audio-monitor-toggle").is_none());

    // Open Settings and populate two inputs with the same display name.
    visual.simulate_keystrokes("cmd-,");
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.apply_scanned_audio_inputs(vec![
            InputDevice {
                id: first.clone(),
                name: "Studio Input".into(),
                formats: vec![],
            },
            InputDevice {
                id: second.clone(),
                name: "Studio Input".into(),
                formats: vec![],
            },
        ]);
        cx.notify();
    });
    visual.run_until_parked();

    assert!(visual.debug_bounds("settings audio input").is_some());
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual.debug_bounds(selector).expect(selector);
        let center = bounds.center();
        visual.simulate_mouse_down(center, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(center, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };

    // Selecting the second duplicate-named device keeps its exact identity and disambiguated label.
    click(&mut visual, "audio input device 1");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.recording.audio.input.as_ref().map(|(id, _)| id),
            Some(&second)
        );
        assert_eq!(
            view.recording.audio.input_label().as_ref(),
            "Studio Input · coreaudio:interface-b"
        );
    });

    // Monitoring switches cleanly between software and hardware inside Settings.
    assert!(!editor.read_with(&visual, |view, _| view.recording.audio.software_monitor));
    click(&mut visual, "audio monitoring software");
    assert!(editor.read_with(&visual, |view, _| view.recording.audio.software_monitor));
    click(&mut visual, "audio monitoring hardware");
    assert!(!editor.read_with(&visual, |view, _| view.recording.audio.software_monitor));

    // A rescan that drops the selected device preserves the selection and flags it unavailable.
    editor.update(&mut visual, |view, cx| {
        view.apply_scanned_audio_inputs(vec![InputDevice {
            id: first,
            name: "Studio Input".into(),
            formats: vec![],
        }]);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("audio input unavailable selected")
            .is_some()
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.recording.audio.input.as_ref().map(|(id, _)| id),
            Some(&second)
        );
        assert!(
            view.recording
                .audio
                .input_scan_error
                .as_deref()
                .is_some_and(|err| err.contains("selected audio input is unavailable"))
        );
    });

    // Returning to system default clears the pinned device and error.
    click(&mut visual, "audio input system default");
    editor.read_with(&visual, |view, _| {
        assert!(view.recording.audio.input.is_none());
        assert!(view.recording.audio.input_scan_error.is_none());
    });

    // Active recording refuses changes to monitoring and input selection.
    editor.update(&mut visual, |view, cx| {
        view.recording.audio.set_test_blocks_edits(track, true);
        cx.notify();
    });
    visual.run_until_parked();
    click(&mut visual, "audio monitoring software");
    editor.read_with(&visual, |view, _| {
        assert!(!view.recording.audio.software_monitor);
        assert!(
            view.recording
                .audio
                .input_scan_error
                .as_deref()
                .is_some_and(|err| err.contains("finish audio recording"))
        );
    });
}

#[gpui::test]
fn transport_record_control_refuses_unavailable_output(cx: &mut TestAppContext) {
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, _| {
        view.mode = EditorMode::Arrangement;
        view.selected_track = Some(track);
        view.toggle_track_arm(track, view.project_generation, false);
    });
    visual.run_until_parked();
    let button = visual.debug_bounds("record-toggle").unwrap().center();
    visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("audio output is unavailable")
        );
        assert!(!view.recording.audio.blocks_edits());
    });
}

#[gpui::test]
fn close_is_refused_during_audio_preparation(cx: &mut TestAppContext) {
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let (_sender, result) = mpsc::sync_channel(1);
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |view, cx| {
            let context = AudioBatchContext {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                active_gesture: false,
            };
            view.recording.audio.stage = Stage::Opening {
                binding: Binding {
                    source: AppliedAudioSource {
                        context: hex_engine::AudioSourceContext {
                            project_generation: context.project_generation,
                            editor_revision: context.revision,
                        },
                        audio_revision: 1,
                        output_identity: 2,
                    },
                    track,
                    cell: None,
                    context,
                },
                setup: TakeSetupJob::from_test_parts(Arc::new(AtomicBool::new(false)), result),
            };
            view.request_window_close(window, cx);
            assert!(view.error.as_ref().unwrap().contains("finish pending work"));
        });
    })
    .unwrap();
    assert!(!cx.windows().is_empty());
}

#[gpui::test]
fn preparation_cancellation_and_failed_take_do_not_submit_a_clip(cx: &mut TestAppContext) {
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    let path_guard = crate::test_temp::TestTempFile::new("Hex-Audio-Take-MixedCase", "wav");
    let path = path_guard.path().to_path_buf();
    std::fs::write(&path, b"retained").unwrap();
    let (sender, result) = mpsc::sync_channel(1);
    let cancel = Arc::new(AtomicBool::new(false));
    editor.update(&mut visual, |view, _| {
        let binding = Binding {
            source: AppliedAudioSource {
                context: hex_engine::AudioSourceContext {
                    project_generation: view.project_generation,
                    editor_revision: view.state.as_ref().unwrap().revision,
                },
                audio_revision: 1,
                output_identity: 2,
            },
            track,
            cell: None,
            context: AudioBatchContext {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                active_gesture: false,
            },
        };
        view.recording.audio.stage = Stage::Opening {
            binding,
            setup: TakeSetupJob::from_test_parts(Arc::clone(&cancel), result),
        };
        assert!(view.recording.audio.blocks_edits());
        view.toggle_midi_recording();
        assert!(!view.midi_editor.recorder.blocks_edits());
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("before recording midi")
        );
        assert!(
            view.begin_device_gesture(
                hex_session::device_gesture::GestureTarget::TrackGain { track },
                hex_session::device_gesture::ParameterValue::Float(1.0),
            )
            .is_err()
        );
        assert!(!view.enqueue(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "blocked".into()
            }
        ))));
        assert!(!view.finish_audio_recording_before_stop());
        assert!(cancel.load(Acquire));
        sender.send(Err("canceled".into())).unwrap();
        assert!(view.tick_audio_recording());
        assert!(!view.recording.audio.blocks_edits());
        view.recording.mode.set_normal_record(true);
        view.recording.mode.set_automation_record(true);
        view.finish_audio_take(
            binding,
            CoordinatedOutcome::Failed {
                path: path.clone(),
                input: None,
                reason: hex_audio::input_capture::CoordinatedFailure::InputInterrupted,
            },
            false,
        );
        assert!(
            !view.recording.mode.normal_record_enabled(),
            "a failed take must not restart on the next poll"
        );
        assert!(view.recording.mode.automation_record_enabled());
        assert!(
            view.error
                .as_ref()
                .unwrap()
                .contains("input recording was interrupted")
        );
        assert!(view.persistence.audio_batch.is_none());
        assert!(view.recording.audio.pending_commit_path.is_none());
    });
    assert_eq!(std::fs::read(&path).unwrap(), b"retained");
    std::fs::remove_file(path).unwrap();
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn routed_instrument_writes_a_playable_take_to_the_armed_arrangement_lane(cx: &mut TestAppContext) {
    record_routed_instrument(cx, TakeLoop::Off);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn routed_take_keeps_previous_passes_behind_the_last_loop_trim(cx: &mut TestAppContext) {
    record_routed_instrument(cx, TakeLoop::On);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn routed_take_survives_loop_switches_and_stop(cx: &mut TestAppContext) {
    record_routed_instrument(cx, TakeLoop::Switch);
}

#[cfg(target_os = "macos")]
enum TakeLoop {
    Off,
    On,
    Switch,
}

#[cfg(target_os = "macos")]
fn record_routed_instrument(cx: &mut TestAppContext, mode: TakeLoop) {
    let looping = !matches!(mode, TakeLoop::Off);
    use hex_project::{BeatTime, MidiCommand, RoutingCommand, RoutingOwner, TrackCommand};
    let root = crate::test_temp::TestTempDir::new("hex-routed-take");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut fixture =
        super::super::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
            if looping {
                edit(
                    TrackCommand::SetLoopRegion {
                        start: 128,
                        end: 224,
                        enabled: true,
                    }
                    .into(),
                );
            }
            let project = edit(
                TrackCommand::AddTrack {
                    name: "print".into(),
                }
                .into(),
            );
            edit(
                RoutingCommand::AssignTrackAudioInput {
                    destination: project.tracks()[1].id(),
                    source: Some(RoutingOwner::Track(project.tracks()[0].id())),
                }
                .into(),
            );
            if !looping {
                // The fixture's note lasts one beat, but a busy writer can take
                // longer to start. Hold another note so the take has sound.
                let start = BeatTime::ONE;
                let duration = BeatTime::from_quarters(4096).unwrap();
                let source = project.tracks()[0].id();
                let project = edit(
                    MidiCommand::PlaceMidiClip {
                        track: source,
                        start,
                        length: duration,
                    }
                    .into(),
                );
                let clip = project.tracks()[0]
                    .midi_clips()
                    .iter()
                    .find(|clip| clip.start() == start)
                    .expect("held clip")
                    .id();
                edit(
                    MidiCommand::AddMidiNote {
                        clip,
                        start: BeatTime::ZERO,
                        duration,
                        pitch: 60,
                        channel: 0,
                        velocity: 100,
                    }
                    .into(),
                );
            }
        });
    let editor = fixture.editor.clone();
    let track = editor.update(cx, |view, _| {
        let track = view.state.as_ref().unwrap().project.tracks()[1].id();
        view.toggle_track_arm(track, view.project_generation, false);
        view.mode = EditorMode::Session;
        let audio = view.audio.as_mut().unwrap();
        audio
            .control
            .bind_resident_transport(view.project_generation);
        audio
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
        track
    });
    fixture
        .backend
        .render_recording_fixture(&mut [[0.; 2]; 64], 0)
        .unwrap();
    editor.update(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let inputs = super::routed::inputs(&state.project, track);
        let source = view
            .audio
            .as_ref()
            .unwrap()
            .control
            .status()
            .unwrap()
            .recording_source()
            .unwrap();
        let binding = Binding {
            source,
            track,
            cell: None,
            context: AudioBatchContext {
                project_generation: view.project_generation,
                revision: state.revision,
                active_gesture: false,
            },
        };
        view.start_routed_take(binding, &inputs, Some(root.join("set.hex")));
        assert!(
            matches!(view.recording.audio.stage, Stage::Routed(_)),
            "{:?}",
            view.error
        );
    });
    let deadline = crate::test_wait::hang_deadline();
    let mut offset = 64;
    let start = loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.; 2]; 64], offset)
            .unwrap();
        let capturing = editor.update(cx, |view, _| {
            view.tick_audio_recording();
            assert!(view.error.is_none(), "{:?}", view.error);
            view.audio
                .as_ref()
                .unwrap()
                .control
                .sample_recording_phase()
                == Some(hex_audio::sample_recording::Phase::Capturing)
        });
        if capturing {
            break offset;
        }
        assert!(Instant::now() < deadline, "writer did not start");
        offset += 64;
        std::thread::yield_now();
    };
    let wait_for_pass = |cx: &mut TestAppContext, frames: u64| {
        // Writer readiness is asynchronous. Playback can already be on a
        // later pass when the first 64 frames are admitted.
        let first = if looping && start >= 224 {
            128 + (start - 128) % 96
        } else {
            start
        };
        let end = u64::from(first) + frames;
        let (origin, length) = if looping && end > 224 {
            (128, (end - 128 - 1) % 96 + 1)
        } else {
            (u64::from(first), frames)
        };
        loop {
            let peaks = editor.update(cx, |view, _| {
                view.tick_audio_recording();
                assert!(view.error.is_none(), "{:?}", view.error);
                let recorder = &view.recording.audio;
                assert!(
                    recorder
                        .live_waveform(view.project_generation + 1, track)
                        .is_none()
                );
                let wave = recorder.live_waveform(view.project_generation, track)?;
                (wave.frames() == length && wave.timeline_start() == Some(origin))
                    .then(|| wave.clone())
            });
            if let Some(peaks) = peaks {
                return peaks;
            }
            assert!(Instant::now() < deadline, "missing pass {origin}+{length}");
            std::thread::yield_now();
        }
    };
    let mut live = wait_for_pass(cx, 64);
    for block in 2..=4 {
        offset += 64;
        fixture
            .backend
            .render_recording_fixture(&mut [[0.; 2]; 64], offset)
            .unwrap();
        live = wait_for_pass(cx, block * 64);
    }
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    editor.update(&mut visual, |view, cx| {
        view.mode = EditorMode::Arrangement;
        view.viewport = Some(crate::editor::Viewport {
            start: live.timeline_start().unwrap().saturating_sub(32),
            length: 512,
        });
        view.tick_audio_recording();
        cx.notify();
    });
    visual.run_until_parked();
    let preview = visual
        .debug_bounds("live-audio-recording-clip")
        .expect("armed lane must show captured audio before Stop");
    visual
        .debug_bounds("live-audio-recording-waveform")
        .expect("live peaks must be painted");
    editor.update(&mut visual, |view, cx| {
        view.viewport = Some(crate::editor::Viewport {
            start: live.timeline_start().unwrap() + live.frames() / 2,
            length: 128,
        });
        cx.notify();
    });
    visual.run_until_parked();
    let zoomed = visual.debug_bounds("live-audio-recording-clip").unwrap();
    assert!(zoomed.size.width > preview.size.width);
    assert!(zoomed.left() < preview.left());
    if matches!(mode, TakeLoop::Off) {
        let header =
            Box::leak(format!("arrangement-track-header-{}", track.value()).into_boxed_str());
        let before = visual.debug_bounds(header).unwrap().size.height;
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let other = view.state.as_ref().unwrap().project.tracks()[0].id();
                view.select_track(other, window);
                view.focus.focus(window);
                assert!(view.is_track_armed(track));
                assert!(!view.drag_available());
                assert!(!view.arrangement_view_change_available(cx));
            });
        });
        visual.simulate_keystrokes("cmd-h");
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(header).unwrap().size.height < before,
            "overview during recording"
        );
        visual.simulate_keystrokes("cmd-h a");
        assert!(editor.read_with(&visual, |view, _| view.tracks.automation_view.enabled));
        visual.simulate_keystrokes("a tab");
        assert!(editor.read_with(&visual, |view, _| view.mode == EditorMode::Session));
        visual.simulate_keystrokes("tab");
        visual.run_until_parked();
        assert!(visual.debug_bounds("live-audio-recording-clip").is_some());
        assert!(editor.read_with(&visual, |view, _| {
            view.recording.audio.capture_active_on_audio()
        }));
    }
    let mut total = 256;
    let mut last_pass = (u64::from(start) + 256 - 128 - 1) % 96 + 1;
    if matches!(mode, TakeLoop::Switch) {
        fixture
            .observe_recording_source
            .store(true, std::sync::atomic::Ordering::Release);
        editor.update(cx, |view, _| {
            assert!(!view.enqueue(Request::Edit(TrackCommand::ClearLoopRegion.into())));
            assert!(view.error.take().is_some());
        });
        let button = visual
            .debug_bounds("transport-loop-toggle")
            .unwrap()
            .center();
        visual.simulate_click(button, Modifiers::default());

        // Let the worker complete before the next audio block. The old
        // source must keep its take while the new playback is in flight.
        loop {
            let ready = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(
                    view.error.is_none(),
                    "loop switch refused: {:?}",
                    view.error
                );
                assert!(view.recording.audio.capture_active_on_audio());
                !view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .loop_region()
                    .unwrap()
                    .enabled()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "loop was not disabled");
            std::thread::yield_now();
        }

        loop {
            offset += 64;
            total += 64;
            fixture
                .backend
                .render_recording_fixture(&mut [[0.; 2]; 64], offset)
                .unwrap();
            let position = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                view.audio_status().unwrap().position.load(Acquire)
            });
            if position > 224 {
                last_pass = position - 128;
                break;
            }
            assert!(Instant::now() < deadline, "output kept wrapping");
        }

        loop {
            let peaks = editor.update(cx, |view, _| {
                view.tick_audio_recording();
                view.recording
                    .audio
                    .live_waveform(view.project_generation, track)
                    .filter(|wave| wave.timeline_start() == Some(128) && wave.frames() == last_pass)
                    .cloned()
            });
            if let Some(peaks) = peaks {
                live = peaks;
                break;
            }
            assert!(Instant::now() < deadline, "missing linear tail");
            std::thread::yield_now();
        }

        // Request Stop in the same turn as a second switch, before
        // receiving either the editor or the audio acknowledgment.
        editor.update(cx, |view, _| {
            view.toggle_loop();
            assert!(view.interaction.pending_loop.is_some(), "{:?}", view.error);
            view.stop();
        });
    } else {
        editor.update(cx, |view, _| view.toggle_audio_recording());
    }

    loop {
        offset += 64;
        fixture
            .backend
            .render_recording_fixture(&mut [[0.; 2]; 64], offset)
            .unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            !view.recording.audio.blocks_edits()
                && view.persistence.audio_batch.is_none()
                && view.worker_requests_pending == 0
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "recording import did not complete"
        );
        std::thread::yield_now();
    }

    editor.read_with(cx, |view, _| {
        let state = view.state.as_ref().unwrap();
        let clips = state.project.track(track).unwrap().clips();
        assert_eq!(clips.len(), 1);
        if looping {
            assert!(state.project.loop_region().unwrap().enabled());
            assert_eq!(clips[0].start(), 128);
            assert_eq!(clips[0].duration(), last_pass);
            assert_eq!(clips[0].source_offset(), total - last_pass);
        } else {
            assert_eq!(clips[0].start(), u64::from(start));
            assert_eq!(clips[0].duration(), 256);
        }
        let path = state.project.asset(clips[0].asset()).unwrap().path();
        assert!(
            path.canonicalize()
                .unwrap()
                .starts_with(root.path().canonicalize().unwrap())
        );
        let wav = hex_media::decode_wav_file(path, hex_media::Limits::new(8192, 512)).unwrap();
        assert_eq!(wav.audio().frames().len() as u64, total);
        assert!(
            view.recording
                .audio
                .live_waveform(view.project_generation, track)
                .is_none()
        );
        assert_eq!(live.timeline_start(), Some(clips[0].start()));
        assert_eq!(live.frames(), clips[0].duration());
        for i in 0..live.frames() {
            let [l, r] = wav.audio().frames()[(clips[0].source_offset() + i) as usize];
            assert_eq!(live.extrema(i..i + 1), Some([l.min(r), l.max(r)]));
        }
        assert!(
            wav.audio()
                .frames()
                .iter()
                .any(|frame| frame[0].abs() > 1e-6)
        );
    });
    if matches!(mode, TakeLoop::Switch) {
        editor.update(cx, |view, _| assert!(view.enqueue(Request::Undo)));
        while editor.update(cx, |view, cx| {
            view.tick(cx);
            !view
                .state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .clips()
                .is_empty()
        }) {
            fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
            assert!(Instant::now() < deadline, "undo failed");
        }
    }
    fixture.finish(cx);
}

fn recorded_binding(view: &EditorView, track: hex_project::TrackId) -> Binding {
    let context = AudioBatchContext {
        project_generation: view.project_generation,
        revision: view.state.as_ref().unwrap().revision,
        active_gesture: false,
    };
    Binding {
        source: AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: context.project_generation,
                editor_revision: context.revision,
            },
            audio_revision: 1,
            output_identity: 2,
        },
        track,
        cell: None,
        context,
    }
}

#[gpui::test]
fn recovered_output_cannot_import_a_pending_recording_into_a_different_project(
    cx: &mut TestAppContext,
) {
    let (project, track, _, _) = audio_project();
    let (window, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("Sealed.wav", 48_000, 480);
    editor.update(&mut visual, |view, _| {
        let binding = recorded_binding(view, track);
        view.audio_pub.recovery.begin(0).unwrap();
        view.commit_or_defer_audio_take(binding, path.clone(), 128, 0);
        view.tick_audio_recording();
        assert!(view.recording.audio.pending_commit.is_some());
        assert!(view.persistence.audio_batch.is_none());
        view.project_generation += 1;
        view.audio_pub.recovery.fail();
        assert!(view.tick_audio_recording());
        assert!(view.recording.audio.pending_commit.is_none());
        assert!(view.persistence.audio_batch.is_none());
        assert!(view.error.as_deref().unwrap().contains("Sealed.wav"));
        assert!(path.exists());
    });
}

#[gpui::test]
fn recorded_take_commits_at_captured_frame_without_import_auto_warp(cx: &mut TestAppContext) {
    recorded_take_commit(cx, false);
}

#[gpui::test]
fn recorded_take_waits_for_stopped_vst3_restore(cx: &mut TestAppContext) {
    recorded_take_commit(cx, true);
}

fn recorded_take_commit(cx: &mut TestAppContext, restoring: bool) {
    use crate::editor::audio_admission::StoppedPlaybackRestore;
    use hex_session::service::Service;
    use std::time::{Duration, Instant};

    fn next(service: &Service) -> hex_session::service::Event {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(Instant::now() < deadline, "session setup timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let files = super::super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("Recorded.wav", 48_000, 480);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "record".into(),
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let track = state.project.tracks()[0].id();
    let window = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(window, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline ui test".into()))
            });
            editor.update(cx, |view, _| {
                view.state = Some(state);
                view.set_auto_warp_imports_for_test(true);
                let binding = recorded_binding(view, track);
                if restoring {
                    // Stop has revoked the plug-in, but an automation terminal
                    // must drain before the worker can restore the source.
                    view.audio_pub.stopped_playback_restore =
                        Some(StoppedPlaybackRestore::WaitingForEdits {
                            generation: binding.context.project_generation,
                            output: binding.source.output_identity,
                        });
                }
                view.commit_or_defer_audio_take(binding, path.clone(), 128, 0);
                if restoring {
                    assert!(view.persistence.audio_batch.is_none(), "import raced Stop");
                    assert!(view.recording.audio.blocks_edits());
                    assert!(!view.edit_pending_for_stopped_restore());
                    for phase in [
                        StoppedPlaybackRestore::Preparing,
                        StoppedPlaybackRestore::Ready,
                        StoppedPlaybackRestore::Published(2),
                    ] {
                        view.audio_pub.stopped_playback_restore = Some(phase);
                        view.tick_audio_recording();
                        assert!(view.persistence.audio_batch.is_none());
                        assert_eq!(
                            view.recording.audio.pending_commit.as_ref().unwrap().path,
                            path
                        );
                    }
                    view.audio_pub.stopped_playback_restore = None;
                    assert!(view.tick_audio_recording());
                    assert!(view.recording.audio.pending_commit.is_none());
                }
                assert!(view.persistence.audio_batch.is_some());
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(window, cx);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            view.persistence.audio_batch.is_none() && view.worker_requests_pending == 0
        });
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "recorded take commit timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].start(), 128);
        assert_eq!(clips[0].duration(), 480);
        assert!(
            clips[0]
                .audio_edit()
                .is_none_or(|edit| !edit.domain.warp_enabled)
        );
        assert!(view.recording.audio.pending_commit_path.is_none());
    });
    assert!(path.exists());
}

#[gpui::test]
fn recording_lanes_comp_three_committed_passes_and_undo(cx: &mut TestAppContext) {
    use crate::editor::{
        EditorMode,
        arrangement_sections::tests::next,
        device_panel::tests::{actor_editor_window, pump_until},
        external_audio_drop_ui_test::BatchFiles,
        time_selection::TimeSelection,
    };
    use hex_session::service::Service;
    cx.update(crate::editor::bind_editor_keys);
    let files = BatchFiles::new();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Edit(
            hex_project::TrackCommand::AddTrack {
                name: "vocal".into(),
            }
            .into(),
        ))
        .unwrap();
    let state = next(&service).state;
    let target = state.project.tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, target);
    editor.update(cx, |v, _| v.mode = EditorMode::Arrangement);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|w, _| w.activate_window());
    visual.run_until_parked();
    let settle = |cx: &mut TestAppContext| {
        pump_until(&editor, cx, |v| {
            v.worker_requests_pending == 0
                && v.pending_requests.is_empty()
                && v.persistence.audio_batch.is_none()
        });
        editor.read_with(cx, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            v.state.as_ref().unwrap().clone()
        })
    };
    let choose = |visual: &mut VisualTestContext, cx: &mut TestAppContext, label: &str| {
        visual.run_until_parked();
        let index = editor.read_with(cx, |v, _| {
            let items = &v.interaction.context_menu.as_ref().unwrap().items;
            items
                .iter()
                .position(|i| i.label == label)
                .unwrap_or_else(|| panic!("missing {label}"))
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        settle(cx)
    };
    let mut takes = Vec::new();
    for n in 0..3 {
        visual.update(|w, c| {
            editor.update(c, |v, c| {
                v.open_track_context_menu(w.mouse_position(), Some(target), w, c)
            })
        });
        let state = choose(&mut visual, cx, "add take lane");
        let lane = state.project.tracks()[n].id();
        assert_ne!(lane, target);
        assert!(state.project.track(lane).unwrap().muted());
        let path = files.wav(&format!("take{n}.wav"), 48_000, 48_000);
        let mut bytes = std::fs::read(&path).unwrap();
        for sample in bytes[44..].chunks_exact_mut(2) {
            sample.copy_from_slice(&(1000 * (n as i16 + 1)).to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        editor.update(cx, |v, _| {
            v.toggle_track_arm(lane, v.project_generation, false);
            assert!(v.recording.audio.is_audio_armed(v.project_generation, lane));
            let context = AudioBatchContext {
                project_generation: v.project_generation,
                revision: state.revision,
                active_gesture: false,
            };
            let binding = Binding {
                source: AppliedAudioSource {
                    context: hex_engine::AudioSourceContext {
                        project_generation: context.project_generation,
                        editor_revision: context.revision,
                    },
                    audio_revision: 1,
                    output_identity: 2,
                },
                track: lane,
                cell: None,
                context,
            };
            v.commit_audio_take(binding, path, 128, 0);
            assert!(v.persistence.audio_batch.is_some());
        });
        let recorded = settle(cx);
        let take = &recorded.project.track(lane).unwrap().clips()[0];
        takes.push((lane, take.id(), take.asset()));
    }
    let mut before_last = None;
    for (n, &(lane, clip, _)) in takes.iter().enumerate() {
        visual.update(|w, c| {
            editor.update(c, |v, c| {
                v.interaction.time_selection_project_scope = false;
                v.interaction.time_selection = (n > 0).then_some(TimeSelection {
                    anchor_track: Some(lane),
                    end_track: Some(lane),
                    anchor_frame: 128 + 16_000 * n as u64,
                    end_frame: 128 + 16_000 * (n as u64 + 1),
                });
                v.open_clip_context_menu(w.mouse_position(), lane, clip, w, c);
            })
        });
        let state = choose(
            &mut visual,
            cx,
            if n == 0 {
                "comp whole take"
            } else {
                "comp selected range"
            },
        );
        if n == 1 {
            before_last = Some(state.project.clone());
        }
    }
    let state = settle(cx);
    let clips = state.project.track(target).unwrap().clips();
    assert_eq!(clips.len(), 3);
    for (i, &(lane, id, asset)) in takes.iter().enumerate() {
        assert_eq!(state.project.track(lane).unwrap().clips()[0].id(), id);
        assert_eq!(clips[i].asset(), asset);
        assert_eq!(clips[i].start(), 128 + 16_000 * i as u64);
    }
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(&state.project).unwrap()).unwrap(),
        *state.project
    );
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    // Undo retains the ID high-water mark to prevent reuse of the new clip ID.
    let restored = settle(cx);
    let previous = before_last.unwrap();
    assert_eq!(restored.project.tracks(), previous.tracks());
    assert!(restored.project.assets().eq(previous.assets()));
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Redo)));
    assert_eq!(settle(cx).project, state.project);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn consecutive_audio_slots_keep_each_grid_interval_and_loop_the_final_print(
    cx: &mut TestAppContext,
) {
    exercise_recorded_slots(cx, false);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn alternating_audio_destinations_keep_their_source_and_last_launch(cx: &mut TestAppContext) {
    exercise_recorded_slots(cx, true);
}

#[cfg(target_os = "macos")]
fn exercise_recorded_slots(cx: &mut TestAppContext, alternate: bool) {
    use hex_project::{
        ClipCommand, RoutingCommand, RoutingOwner, SessionCellContent, TrackCommand,
    };
    const WIDTH: u64 = 3_000;
    let root = crate::test_temp::TestTempDir::new("console-recorded-windows");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut set =
        crate::editor::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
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
            if alternate {
                let more = edit(
                    TrackCommand::AddTrack {
                        name: "second print".into(),
                    }
                    .into(),
                );
                edit(
                    RoutingCommand::AssignTrackAudioInput {
                        destination: more.tracks()[2].id(),
                        source: Some(RoutingOwner::Track(p.tracks()[0].id())),
                    }
                    .into(),
                );
                edit(
                    TrackCommand::AddTrack {
                        name: "different input".into(),
                    }
                    .into(),
                );
            }
            for i in p.scenes().len()..17 {
                edit(
                    ClipCommand::AddScene {
                        name: format!("print {i}"),
                    }
                    .into(),
                );
            }
        });
    let editor = set.editor.clone();
    let (track, scenes) = editor.update(cx, |v, _| {
        v.mode = EditorMode::Session;
        v.session_grid.quantization = hex_engine::LaunchQuantization::ThirtySecond;
        assert!(v.enqueue(Request::SaveNew(root.join("set.hex"))));
        let p = &v.state.as_ref().unwrap().project;
        (
            p.tracks()[1].id(),
            p.scenes().iter().map(|s| s.id()).collect::<Vec<_>>(),
        )
    });
    let (other, wrong) = editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        if alternate {
            (p.tracks()[2].id(), p.tracks()[3].id())
        } else {
            (track, track)
        }
    });
    let slot = |i: usize| {
        if alternate {
            ([track, other][i % 2], scenes[i / 2])
        } else {
            (track, scenes[i])
        }
    };
    let at = |v: &EditorView| v.audio_status().unwrap().performance_frame.load(Acquire);
    let mut offset = 0;
    let mut until = |cx: &mut TestAppContext, what: &str, done: &dyn Fn(&EditorView) -> bool| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            set.backend
                .render_recording_fixture(&mut [[0.; 2]; 64], offset)
                .unwrap();
            offset += 64;
            if editor.update(cx, |v, cx| {
                v.tick(cx);
                assert!(v.error.is_none(), "{what} failed: {:?}", v.error);
                assert!(Instant::now() < deadline, "{what} stalled: {:?}", v.status);
                done(v)
            }) {
                break;
            }
            std::thread::yield_now();
        }
    };
    let idle = |v: &EditorView| !v.edit_pending() && !v.audio_publication_pending();
    until(cx, "save", &|v| {
        idle(v) && v.state.as_ref().unwrap().document_path.is_some()
    });
    editor.update(cx, |v, _| {
        if alternate {
            // The clicked cell owns this input, even with a different first arm.
            v.toggle_track_arm(wrong, v.project_generation, false);
            v.toggle_track_arm(other, v.project_generation, true);
        }
        v.toggle_track_arm(track, v.project_generation, alternate);
        v.toggle_cell_recording(track, scenes[0]);
    });
    until(cx, "capture", &|v| {
        v.recording.audio.cell() == Some((track, scenes[0])) && !v.recording.audio.preparing()
    });
    let first = editor.read_with(cx, |v, _| {
        v.audio.as_ref().unwrap().control.console_punch().unwrap().0
    });
    for i in 0..16 {
        let (track, scene) = slot(i);
        let start = first + i as u64 * WIDTH;
        until(cx, "record input", &|v| at(v) >= start + 384);
        editor.update(cx, |v, _| {
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
            assert_eq!(v.recording.audio.cell_waveform_start(), i as u64 * WIDTH);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .session_cell(track, scene)
                    .is_none()
            );
            if i == 0 {
                v.toggle_cell_recording(track, scenes[2]);
                assert!(
                    v.error.is_none(),
                    "could not queue audio cell: {:?}",
                    v.error
                );
                v.refresh_cell_feedback();
                assert_eq!(v.cell_feedback(track, scenes[2]).unwrap().label(), "queued");
                v.toggle_cell_recording(track, scenes[2]);
                v.refresh_cell_feedback();
                assert!(v.cell_feedback(track, scenes[2]).is_none());
                assert!(v.error.is_none());
                v.toggle_cell_recording(track, scenes[2]);
                assert!(v.recording.audio.next_cell.as_ref().unwrap().1.pending());
                v.trigger_console_action(hex_project::ConsolePadAction::CancelQueued);
                assert!(v.recording.audio.next_cell.is_none());
                assert_eq!(v.active_recording_cell(), Some((track, scene)));
                assert!(v.error.is_none(), "{:?}", v.error);
            }
            if i == 1 && alternate {
                v.toggle_cell_recording(wrong, scenes[8]);
                assert!(v.error.take().is_some_and(|e| e.contains("input")));
                assert!(v.recording.audio.next_cell.is_none());
            }
            if i == 2 || i == 15 {
                v.toggle_cell_recording(track, if i == 2 { scenes[0] } else { scenes[16] });
                assert!(v.error.take().is_some());
            }
            let (next, row) = slot((i + 1).min(15));
            v.toggle_cell_recording(next, row);
            assert!(v.error.is_none(), "audio destination {i}: {:?}", v.error);
            if i < 15 {
                v.refresh_cell_feedback();
                assert_eq!(v.cell_feedback(next, row).unwrap().label(), "queued");
            }
            assert_eq!(v.active_recording_cell(), Some((track, scene)));
        });
    }
    until(cx, "last loop", &|v| {
        idle(v)
            && v.recording_cell().is_none()
            && v.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(slot(15).0, slot(15).1)
                .is_some()
    });
    editor.read_with(cx, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let mut asset = None;
        for i in 0..16 {
            let (track, scene) = slot(i);
            let Some(SessionCellContent::Audio(clip)) = p.session_cell(track, scene) else {
                panic!("missing cell {i}")
            };
            assert_eq!(*asset.get_or_insert(clip.asset()), clip.asset());
            let start = i as u64 * WIDTH;
            assert_eq!(
                (clip.source_start(), clip.source_end()),
                (start, start + WIDTH)
            );
            assert_eq!(
                clip.loop_range().unwrap().period(),
                Some(hex_project::BeatTime::from_ratio(1, 8).unwrap())
            );
            if i == 15 {
                let mut entries: [_; hex_audio::prepared::SESSION_ROUTE_CAPACITY] =
                    std::array::from_fn(|_| hex_audio::prepared::SessionRouteEntry::default());
                let snapshot = v
                    .audio_status()
                    .unwrap()
                    .session_routes(&mut entries)
                    .unwrap();
                let route = entries[..snapshot.count]
                    .iter()
                    .find(|row| row.track_id == track.value())
                    .unwrap();
                assert_eq!(
                    route.owner,
                    hex_audio::prepared::SessionRouteOwner::Session {
                        clip_id: clip.id().value()
                    }
                );
                assert_eq!(route.audio_launch_frame, Some(first + 16 * WIDTH));
            }
        }
        assert!(p.session_cell(track, scenes[16]).is_none());
    });
    editor.update(cx, |v, _| assert!(v.enqueue(Request::Undo)));
    until(cx, "undo", &|v| {
        idle(v)
            && v.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(slot(15).0, slot(15).1)
                .is_none()
    });
    editor.read_with(cx, |v, _| {
        assert!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(slot(14).0, slot(14).1)
                .is_some()
        )
    });
    set.finish(cx);
}

#[gpui::test]
fn incomplete_audio_reopens_and_click_saves_only_a_verified_copy(cx: &mut TestAppContext) {
    let root = crate::test_temp::TestTempDir::new("hex-audio-recovery");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let document = root.join("set.hex");
    let source = hex_session::service::sample_take_root(Some(&document)).unwrap();
    std::fs::create_dir_all(&source).unwrap();
    let wav = source.join("audio-take-1.wav");
    hex_audio::sample_recording::recovery::interrupt_fixture(&wav, 13).unwrap();
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "input".into(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        assert!(view.enqueue(Request::SaveNew(document.clone())))
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        cx.run_until_parked();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.error.is_none(), "{:?}", view.error);
            view.state.as_ref().unwrap().document_path.as_ref() == Some(&document)
                && view.interrupted_take_status().is_some()
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let before = editor.read_with(&visual, |view, _| {
        let (label, detail) = view.interrupted_take_status().unwrap();
        assert!(label.contains("incomplete · track 13"));
        assert!(detail.contains("64 frames"));
        view.state.as_ref().unwrap().revision
    });
    for destination in [None, Some(root.join("copy.wav"))] {
        let action = visual.debug_bounds("incomplete-audio-take").unwrap();
        visual.simulate_click(action.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.did_prompt_for_new_path());
        visual.simulate_new_path_selection(|_| destination.clone());
        visual.run_until_parked();
        assert!(wav.is_file());
        assert_eq!(
            wav.with_extension("hextake").is_file(),
            destination.is_none()
        );
    }
    assert_eq!(
        std::fs::metadata(root.join("copy.wav")).unwrap().len(),
        44 + 512
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, before);
        assert!(view.interrupted_take_status().is_none());
    });
}

#[gpui::test]
fn play_on_record_waits_for_the_armed_interface_before_advancing(cx: &mut TestAppContext) {
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "input".into(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        view.mode = EditorMode::Arrangement;
        view.settings.playback.preferences.start_playback_on_record = true;
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.toggle_track_arm(track, view.project_generation, false);
        assert!(
            view.recording
                .audio
                .is_audio_armed(view.project_generation, track)
        );
        view.toggle_normal_record();
        assert!(view.error.is_none(), "{:?}", view.error);
    });
    for _ in 0..4 {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], 0)
            .unwrap();
    }
    editor.update(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(Acquire));
        assert_eq!(status.performance_frame.load(Acquire), 0);
        view.toggle_normal_record();
        view.tick_cell_recording();
    });
    fixture
        .backend
        .render_recording_fixture(&mut [[0.0; 2]; 64], 0)
        .unwrap();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.audio_status().unwrap().performance_frame.load(Acquire),
            64
        );
        assert!(!view.recording.audio.blocks_edits());
    });
}

#[gpui::test]
fn arming_claims_pcm_once_and_refuses_a_late_rolling_interface(cx: &mut TestAppContext) {
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "input".into(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let (input, _monitor, observer) = hex_audio::worker_fixture::monitored_input().unwrap();
    let owner = hex_audio::input_capture::ArmedInput::from_test_input(input, None).unwrap();
    let track = editor.update(cx, |view, _| {
        view.mode = EditorMode::Arrangement;
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.recording.audio.fixture_arm = Some(owner);
        view.toggle_track_arm(track, view.project_generation, false);
        view.tick_audio_recording();
        track
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if editor.update(cx, |view, _| {
            view.tick_audio_recording();
            view.interface_ready().unwrap()
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(observer.started());
    editor.update(cx, |view, _| {
        view.toggle_track_arm(track, view.project_generation, false);
        assert!(!view.interface_ready().unwrap());
        view.toggle_play();
    });
    fixture
        .backend
        .render_recording_fixture(&mut [[0.0; 2]; 64], 0)
        .unwrap();
    editor.update(cx, |view, _| {
        assert!(view.audio_status().unwrap().playing.load(Acquire));
        view.toggle_track_arm(track, view.project_generation, false);
        view.toggle_normal_record();
        assert!(!view.recording.mode.normal_record_enabled());
        assert!(!view.recording.audio.blocks_edits());
        assert!(
            view.error.as_ref().is_some_and(|e| e.contains("not ready")),
            "{:?}",
            view.error
        );
    });
    fixture
        .backend
        .render_recording_fixture(&mut [[0.0; 2]; 64], 64)
        .unwrap();
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.audio_status().unwrap().performance_frame.load(Acquire),
            128
        )
    });
}

#[gpui::test]
fn paired_interface_and_keys_commit_the_first_frame(cx: &mut TestAppContext) {
    paired_input_punch(cx, false, false);
}

#[gpui::test]
fn paired_interface_and_keys_commit_with_software_monitoring(cx: &mut TestAppContext) {
    paired_input_punch(cx, true, false);
}

#[gpui::test]
fn paired_interface_and_keys_commit_after_count_in(cx: &mut TestAppContext) {
    paired_input_punch(cx, false, true);
}

fn paired_input_punch(cx: &mut TestAppContext, monitored: bool, count: bool) {
    use hex_project::{Command, TrackCommand};
    let root = crate::test_temp::TestTempDir::new("hex-armed-pair");
    std::fs::write(root.join(".hex-project"), []).unwrap();
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![
            Command::from(TrackCommand::InsertTrackWithDevice {
                name: "keys".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::test_instrument_state().unwrap(),
            }),
            Command::from(TrackCommand::AddTrack {
                name: "input".into(),
            }),
        ],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let (input, monitor, observer) = hex_audio::worker_fixture::monitored_input().unwrap();
    assert!(observer.set_capture_frame(0));
    let owner =
        hex_audio::input_capture::ArmedInput::from_test_input(input, monitored.then_some(monitor))
            .unwrap();
    let audio_track = editor.update(cx, |v, _| {
        v.mode = EditorMode::Arrangement;
        v.set_input_quantization(hex_project::InputQuantization::Off);
        v.settings.playback.preferences.start_playback_on_record = true;
        assert!(v.enqueue(Request::SaveNew(root.join("set.hex"))));
        let tracks = v.state.as_ref().unwrap().project.tracks();
        let (keys, audio) = (tracks[0].id(), tracks[1].id());
        v.recording.audio.fixture_arm = Some(owner);
        v.recording.audio.software_monitor = monitored;
        v.toggle_track_arm(keys, v.project_generation, false);
        v.toggle_track_arm(audio, v.project_generation, true);
        v.recording.computer_keyboard.enabled = true;
        v.tick_computer_keyboard();
        audio
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], 0)
            .unwrap();
        if editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "{:?}", v.error);
            v.recording.computer_keyboard.input.is_some()
                && v.interface_ready().unwrap()
                && v.state.as_ref().unwrap().document_path.is_some()
                && !v.edit_pending()
        }) {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update(cx, |v, _| {
        if count {
            v.toggle_pre_roll();
        }
        v.toggle_normal_record();
    });
    let mut down = false;
    let mut up = false;
    for _ in 0..4200 {
        let (at, playing) = editor.read_with(cx, |v, _| {
            let s = v.audio_status().unwrap();
            (s.performance_frame.load(Acquire), s.playing.load(Acquire))
        });
        if playing && !down {
            assert_eq!(at, 0);
            cx.update_window(fixture.handle, |_, window, cx| {
                editor.update(cx, |v, cx| {
                    v.focus.focus(window);
                    let e = gpui::KeyDownEvent {
                        keystroke: gpui::Keystroke::parse("a").unwrap(),
                        is_held: false,
                    };
                    v.computer_keyboard_down(&e, window, cx);
                });
            })
            .unwrap();
            down = true;
        }
        if at == 384 && !up {
            assert!(editor.update(cx, |v, _| v.computer_keyboard_up("a")));
            up = true;
        }
        // The interface supplies exactly 1,024 samples. Once monitoring is
        // installed, let its worker observe the permit before advancing this
        // unpaced device again. The producer cannot send another packet.
        if monitored {
            while editor.update(cx, |v, _| {
                v.tick_audio_recording();
                assert!(v.error.is_none(), "{:?}", v.error);
                matches!(
                    v.recording.audio.stage,
                    Stage::Capturing {
                        monitoring: Monitoring::Active,
                        started: false,
                        ..
                    }
                )
            }) {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
        }
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], at as u32)
            .unwrap();
        if editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "at {at} {:?} {}", v.error, v.status);
            while at >= 960
                && matches!(
                    v.recording.audio.stage,
                    Stage::Capturing { started: true, .. }
                )
                && v.recording
                    .audio
                    .live_waveform(v.project_generation, audio_track)
                    .is_none_or(|w| w.frames() < 1024)
            {
                v.tick_audio_recording();
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            v.recording
                .audio
                .live_waveform(v.project_generation, audio_track)
                .is_some_and(|w| w.frames() == 1024 && w.timeline_start() == Some(0))
        }) {
            break;
        }
        std::thread::yield_now();
    }
    assert!(down && up);
    editor.update(cx, |v, _| {
        let wave = v
            .recording
            .audio
            .live_waveform(v.project_generation, audio_track)
            .unwrap();
        assert_eq!((wave.timeline_start(), wave.frames()), (Some(0), 1024));
        assert_eq!(wave.extrema(0..wave.frames()), Some([0.25, 0.25]));
        v.toggle_normal_record();
    });
    let after = editor.read_with(cx, |v, _| {
        v.audio_status().unwrap().performance_frame.load(Acquire) as u32
    });
    for i in 0..2400 {
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], after + i * 64)
            .unwrap();
        if editor.update(cx, |v, cx| {
            v.tick(cx);
            assert!(v.error.is_none(), "{:?} {}", v.error, v.status);
            !v.recording.audio.blocks_edits()
                && !v.midi_editor.recorder.blocks_edits()
                && !v.edit_pending()
        }) {
            break;
        }
        std::thread::yield_now();
    }
    editor.read_with(cx, |v, _| {
        let project = &v.state.as_ref().unwrap().project;
        let audio = project.tracks()[1].clips();
        let midi = project.tracks()[0].midi_clips();
        assert_eq!((audio.len(), midi.len()), (1, 1), "{}", v.status);
        assert_eq!(audio[0].start(), 0);
        let notes = midi[0].source().notes();
        assert_eq!(notes.len(), 1);
        assert_eq!(midi[0].start().raw() + notes[0].start().raw(), 0);
    });
}
