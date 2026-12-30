//! Bounded worker-backed GPUI fixture. Canonical Service state, ordinary resource
//! admission, protected observations and callback ACKs remain real. No native
//! device/window is opened and no scalar ACK or owner is fabricated.
use super::EditorView;
use crate::editor_backend::EditorAudio;
use gpui::{App, AppContext, AsyncApp, Entity, TestAppContext};
use hex_session::service::{Event, Request, Service};
use std::{
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, MutexGuard,
        atomic::{AtomicBool, AtomicU64},
        mpsc::sync_channel,
    },
    time::{Duration, Instant},
};

pub(super) struct WorkerUiFixture {
    pub handle: gpui::AnyWindowHandle,
    pub editor: Entity<EditorView>,
    pub publication_gate: Arc<std::sync::Mutex<()>>,
    pub backend: hex_audio::worker_fixture::HeadlessBackend,
    consume_next_inherited_candidate: Arc<AtomicBool>,
    pub section_wait_observed: Option<Arc<AtomicU64>>,
    pub observe_recording_source: Arc<AtomicBool>,
    cleanup_app: Option<AsyncApp>,
    _serial: MutexGuard<'static, ()>,
}

fn receive(service: &Service, backend: &mut hex_audio::worker_fixture::HeadlessBackend) -> Event {
    let deadline = crate::test_wait::hang_deadline();
    let event = loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "fixture canonical event unavailable"
        );
        std::thread::yield_now();
    };
    // The worker can send its canonical event after the most recent render.
    // Drain any admitted graph before submitting the next fixture edit.
    while backend.ordinary_publication_idle_on_control() != Some(true) {
        assert!(
            Instant::now() < deadline,
            "fixture publication did not finish"
        );
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        std::thread::yield_now();
    }
    event
}

/// Mirror the worker's blank project scenes, so IDs that a fixture predicts from
/// its own model match the ones the worker allocates.
pub(super) fn seed_blank_scenes(editor: &mut hex_project::Editor) {
    for number in 1..=hex_session::service::BLANK_PROJECT_SCENES {
        editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddScene {
                    name: format!("scene {number}"),
                },
            ))
            .unwrap();
    }
}

/// Open with authoritative canonical state and an acknowledged ordinary graph.
/// Commands are fixture setup, before the view exists. Keep callbacks paused by
/// withholding `backend.render`; UI ticks/repaints alone never imply an ACK.
pub(super) fn open(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
) -> WorkerUiFixture {
    open_with_audition_readiness(cx, commands, false)
}

pub(super) fn open_with_audition_readiness(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
    audition_ready: bool,
) -> WorkerUiFixture {
    open_with_section_support(cx, commands, audition_ready, false)
}

pub(super) fn open_with_section_support(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
    audition_ready: bool,
    section_fixture: bool,
) -> WorkerUiFixture {
    open_with_section_and_recovery(cx, commands, audition_ready, section_fixture, None)
}

pub(super) fn open_with_section_and_recovery(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
    audition_ready: bool,
    section_fixture: bool,
    recovery: Option<std::path::PathBuf>,
) -> WorkerUiFixture {
    open_worker(
        cx,
        commands,
        audition_ready,
        section_fixture,
        recovery,
        false,
    )
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) fn open_for_paused_monitor(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
) -> WorkerUiFixture {
    open_worker(cx, commands, false, true, None, true)
}

fn open_worker(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
    audition_ready: bool,
    section_fixture: bool,
    recovery: Option<std::path::PathBuf>,
    paused_monitor_enabled: bool,
) -> WorkerUiFixture {
    open_with_setup(
        cx,
        audition_ready,
        section_fixture,
        recovery,
        paused_monitor_enabled,
        |edit| {
            for command in commands {
                edit(command);
            }
        },
    )
}

/// Use each acknowledged identity, including when startup has already added a scene.
pub(super) fn open_feedback(
    cx: &mut TestAppContext,
    section_fixture: bool,
    held_section: bool,
) -> WorkerUiFixture {
    open_feedback_with_edits(cx, section_fixture, held_section, |_| {})
}

pub(super) fn open_feedback_with_edits(
    cx: &mut TestAppContext,
    section_fixture: bool,
    held_section: bool,
    extra: impl FnOnce(&mut dyn FnMut(hex_project::Command) -> Arc<hex_project::Project>),
) -> WorkerUiFixture {
    use hex_project::{BeatTime, Command, ElementColor};
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
    )
    .unwrap();
    let state = hex_engine::patch_native_device_parameter_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        &state,
        hex_lattice_contract::ParameterId::from_static(78),
        hex_lattice_contract::ParameterValue::Float(0.3),
    )
    .unwrap();
    let fixture = open_with_setup(cx, false, section_fixture, None, false, |edit| {
        let project = edit(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "feedback".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state,
            },
        ));
        let [track] = project.tracks() else {
            panic!("expected one feedback track")
        };
        let project = edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track.id(),
            start: BeatTime::ZERO,
            length: BeatTime::ONE,
        }));
        let [clip] = project.tracks()[0].midi_clips() else {
            panic!("expected one feedback clip")
        };
        let project = edit(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: clip.id(),
            start: BeatTime::ZERO,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }));
        extra(edit);
        if held_section {
            for section in project.arrangement_sections() {
                edit(Command::from(
                    hex_project::SectionCommand::RemoveArrangementSection(section.id()),
                ));
            }
            edit(Command::from(
                hex_project::SectionCommand::AddArrangementSection {
                    name: "held note".into(),
                    color: ElementColor::Blue,
                    start: BeatTime::from_ratio(1, 16).unwrap(),
                    // Start inside the note, with space for its release before the next wrap.
                    end: BeatTime::from_quarters(16).unwrap(),
                },
            ));
        }
    });
    if section_fixture {
        fixture
            .editor
            .read_with(cx, |view, _| assert!(view.normal_start_source().is_some()));
    }
    fixture
}

pub(super) fn open_with_setup(
    cx: &mut TestAppContext,
    audition_ready: bool,
    section_fixture: bool,
    recovery: Option<std::path::PathBuf>,
    paused_monitor_enabled: bool,
    setup: impl FnOnce(&mut dyn FnMut(hex_project::Command) -> Arc<hex_project::Project>),
) -> WorkerUiFixture {
    let serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let runtime = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let reservation = hex_session::ResidentNativeReservation {
        storage: hex_engine::AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 256,
            root_rows: 128,
            max_retained_bytes: runtime * 2,
            max_construction_peak_bytes: runtime * 3,
        },
        max_scan_frames: 100_000,
    };
    output
        .publication
        .control()
        .unwrap()
        .configure_device_resource_publication_on_control(reservation.storage)
        .unwrap();
    let mut client = output.take_client().unwrap();
    if section_fixture {
        client.bind_resident_transport(0);
    }
    let section_wait_observed = section_fixture.then(|| Arc::new(AtomicU64::new(0)));
    let (events, receiver) = sync_channel(64);
    let publication_gate = Arc::new(std::sync::Mutex::new(()));
    let consume_next_inherited_candidate = Arc::new(AtomicBool::new(false));
    let (sink, observe_recording_source) = super::recovery::tests::worker_fixture_sink(
        output,
        events,
        audition_ready,
        Arc::clone(&publication_gate),
        Arc::clone(&consume_next_inherited_candidate),
        section_wait_observed.clone(),
        paused_monitor_enabled,
    );
    let service =
        Service::with_audio_sink_and_native_reservation(16, 8_000_000, recovery, sink, reservation)
            .unwrap();
    let mut current = receive(&service, &mut backend).state;
    setup(&mut |command| {
        let request = if matches!(
            command.as_section(),
            Some(
                hex_project::SectionCommand::AddArrangementSection { .. }
                    | hex_project::SectionCommand::RemoveArrangementSection(_)
            )
        ) {
            Request::EditArrangementSection {
                project_generation: 0,
                revision: current.revision,
                command,
            }
        } else {
            Request::Edit(command)
        };
        service.submit(request).unwrap();
        current = receive(&service, &mut backend).state;
        current.project.clone()
    });
    let (handle, editor) = super::clip_drag_ui_test::editor_window(
        cx,
        current.project.as_ref().clone(),
        current.midi_preview.clone(),
    );
    let mut fixture = WorkerUiFixture {
        handle,
        editor,
        backend,
        publication_gate,
        consume_next_inherited_candidate,
        observe_recording_source,
        section_wait_observed,
        cleanup_app: Some(cx.to_async()),
        _serial: serial,
    };
    fixture.editor.update(cx, |view, cx| {
        view.service = service;
        view.state = Some(current);
        view.project_generation = 0;
        view.audio_pub.audio_events = receiver;
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "worker ui fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio_pub.pending_playback = None;
        view.error = None;
        view.tick(cx);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let ready = fixture.editor.update(cx, |view, cx| {
            view.tick(cx);
            view.state.as_ref().is_some_and(|state| {
                view.audio_pub.applied_project_revision == Some(state.revision)
            }) && view
                .audio_pub
                .audible_playback
                .as_ref()
                .is_some_and(|source| {
                    source.audio_revision
                        == view
                            .audio_status()
                            .unwrap()
                            .applied_revision
                            .load(std::sync::atomic::Ordering::Acquire)
                })
        });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fixture ordinary source was not acknowledged"
        );
        std::thread::yield_now();
    }
    fixture
}

impl WorkerUiFixture {
    /// Quiesce callback before joining its canonical control owner. Removing the
    /// disposable test window never invokes the user's real close/save workflow.
    pub fn finish(mut self, cx: &mut TestAppContext) {
        self.cleanup_app = None;
        cx.update(|cx| self.retire(cx)).unwrap();
    }

    fn retire(&mut self, cx: &mut App) -> gpui::Result<()> {
        self.editor.update(cx, |view, _| {
            if let Some(audio) = view.audio.as_mut() {
                audio.control.close();
            }
            view.audio = None;
        });
        self.backend.close();
        let shutdown = self
            .editor
            .update(cx, |view, _| view.service.shutdown(Duration::from_secs(2)));
        let removed = cx.update_window(self.handle, |_, window, _| window.remove_window());
        shutdown?;
        removed
    }
}

impl Drop for WorkerUiFixture {
    fn drop(&mut self) {
        let Some(app) = self.cleanup_app.take() else {
            return;
        };
        // A failed test can leave the editor alive in GPUI. Retire it before
        // releasing the fixture lock. A second GPUI panic must leave the
        // original failure observable.
        let cleanup = catch_unwind(AssertUnwindSafe(|| app.update(|cx| self.retire(cx))?));
        if let Ok(Err(error)) = cleanup {
            let _ = writeln!(std::io::stderr(), "worker ui fixture cleanup: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::arrangement_seek::SeekStage;
    use super::*;
    use gpui::{Modifiers, MouseButton, VisualTestContext};
    use hex_project::{BeatTime, Command, ElementColor, LoopRegion};
    use std::sync::atomic::Ordering::{Acquire, Release};

    #[gpui::test]
    fn worker_fixture_unwind_retires_output_before_next_open(cx: &mut TestAppContext) {
        let cx = &mut cx.new_app();
        let fixture = open(cx, Vec::new());
        let failure = catch_unwind(AssertUnwindSafe(move || {
            let _fixture = fixture;
            panic!("fixture test assertion");
        }))
        .unwrap_err();
        assert_eq!(
            failure.downcast_ref::<&str>().copied(),
            Some("fixture test assertion")
        );
        assert!(
            cx.windows().is_empty(),
            "fixture left its editor window alive after unwinding"
        );
        open(cx, Vec::new()).finish(cx);
    }

    /// Tests that open an output themselves have no fixture to retire it. The
    /// editor must still let go of it when such a test fails, or every later
    /// test waits for an output that never closes.
    #[test]
    fn failed_test_releases_the_output_its_editor_holds() {
        let _serial = hex_audio::worker_fixture::serial_output();
        let failure = catch_unwind(|| {
            gpui::run_test(
                1,
                &[],
                0,
                &mut |dispatcher, _| {
                    let mut cx = TestAppContext::build(dispatcher, None);
                    let (mut output, _backend) =
                        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
                    let control = output.take_client().unwrap();
                    let window = cx.add_window(|window, cx| {
                        let service = Service::new(48_000, 32, 8_000_000).unwrap();
                        EditorView::new(window, cx, service, Err("offline ui test".into()))
                    });
                    window
                        .update(&mut cx, |view, _, _| {
                            view.audio = Some(EditorAudio {
                                control,
                                sample_rate: 48_000,
                                label: "test output".into(),
                                spectrum_error: None,
                                mode: hex_session::DocumentAudioMode::Resident,
                            });
                        })
                        .unwrap();
                    panic!("failed ui test");
                },
                None,
            );
        })
        .unwrap_err();
        assert_eq!(
            failure.downcast_ref::<&str>().copied(),
            Some("failed ui test")
        );
        drop(
            hex_audio::worker_fixture::open_after_retirement(48_000, false)
                .expect("the failed test kept its output open"),
        );
    }

    #[gpui::test]
    fn section_button_plays_through_and_l_click_uses_the_visible_loop(cx: &mut TestAppContext) {
        section_button_case(cx, false);
    }

    #[gpui::test]
    fn section_button_launches_after_live_loop_handoff_refusal(cx: &mut TestAppContext) {
        section_button_case(cx, true);
    }

    fn section_fixture(cx: &mut TestAppContext) -> WorkerUiFixture {
        cx.update(super::super::bind_editor_keys);
        let start = BeatTime::from_quarters(2).unwrap();
        let end = BeatTime::from_quarters(3).unwrap();
        open_with_section_support(
            cx,
            vec![
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "arrangement".into(),
                }),
                Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "section".into(),
                    color: ElementColor::Blue,
                    start,
                    end,
                }),
                Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "next section".into(),
                    color: ElementColor::Blue,
                    start: end,
                    end: BeatTime::from_quarters(4).unwrap(),
                }),
            ],
            false,
            true,
        )
    }

    #[gpui::test]
    fn section_button_submits_a_matching_loop_on_the_stopped_click(cx: &mut TestAppContext) {
        cx.update(super::super::bind_editor_keys);
        let mut fixture = open_with_section_support(
            cx,
            vec![
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "arrangement".into(),
                }),
                Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 48_000,
                    end: 72_000,
                    enabled: true,
                }),
                Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "loop".into(),
                    color: ElementColor::Blue,
                    start: BeatTime::from_quarters(2).unwrap(),
                    end: BeatTime::from_quarters(3).unwrap(),
                }),
            ],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let selector: &'static str = fixture.editor.update(&mut visual, |view, cx| {
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            let state = view.state.as_ref().unwrap();
            assert_eq!(view.applied_project_revision(), Some(state.revision));
            assert!(!view.audio_status().unwrap().playing.load(Acquire));
            let id = state.project.arrangement_sections()[0].id();
            cx.notify();
            Box::leak(format!("section-launch-{}", id.value()).into_boxed_str())
        });
        visual.run_until_parked();
        let button = visual.debug_bounds(selector).unwrap().center();
        crate::editor::section_launch::test_section_loop_key(&mut visual, true);
        visual.simulate_click(button, Modifiers::default());
        fixture.editor.read_with(&visual, |view, _| {
            assert!(view.pending_loop_region().is_none());
            assert!(
                view.audio_pub.pending_seek_ticket.is_some()
                    && view.audio_pub.prepared_seek.is_none(),
                "matching installed loop waited for background preparation"
            );
        });
        let revision = fixture.editor.read_with(&visual, |view, _| {
            view.audio_status().unwrap().applied_revision.load(Acquire)
        });
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.read_with(&visual, |view, _| {
            let status = view.audio_status().unwrap();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), 48_064);
        });
        // 375 blocks span precisely the 24,000-frame loop.
        for _ in 0..375 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        fixture.editor.read_with(&visual, |view, _| {
            let status = view.audio_status().unwrap();
            assert_eq!(status.position.load(Acquire), 48_064);
            assert_eq!(status.applied_revision.load(Acquire), revision);
        });
        crate::editor::section_launch::test_section_loop_key(&mut visual, false);
        fixture.finish(cx);
    }

    #[gpui::test]
    fn section_button_starts_an_applied_stateful_graph_on_the_first_callback(
        cx: &mut TestAppContext,
    ) {
        let catalog =
            hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Effect)
                .unwrap();
        let limiter = catalog
            .iter()
            .find(|entry| entry.name == "limiter")
            .unwrap();
        let mut fixture = open_with_section_support(
            cx,
            vec![
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "arrangement".into(),
                }),
                Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(limiter.type_id).unwrap(),
                }),
                Command::from(hex_project::SectionCommand::AddArrangementSection {
                    name: "chorus".into(),
                    color: ElementColor::Blue,
                    start: BeatTime::from_quarters(2).unwrap(),
                    end: BeatTime::from_quarters(3).unwrap(),
                }),
            ],
            false,
            true,
        );
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let selector: &'static str = fixture.editor.update(&mut visual, |view, cx| {
            assert_eq!(view.current_seek_requires_preroll(), Some(true));
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            let id = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
            cx.notify();
            Box::leak(format!("section-launch-{}", id.value()).into_boxed_str())
        });
        visual.run_until_parked();
        let button = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(button, Modifiers::default());
        let revision = fixture.editor.read_with(&visual, |view, _| {
            assert!(
                view.audio_pub.pending_seek_ticket.is_some(),
                "stopped stateful section waited for graph preparation"
            );
            assert!(view.audio_pub.prepared_seek.is_none());
            view.audio_status().unwrap().applied_revision.load(Acquire)
        });
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            let status = view.audio_status().unwrap();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), 48_064);
            assert_eq!(status.applied_revision.load(Acquire), revision);
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn section_button_starts_stopped_graph_with_a_different_locked_start(cx: &mut TestAppContext) {
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let selector: &'static str = fixture.editor.update(&mut visual, |view, cx| {
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            view.interaction.locked_play_start = Some(crate::editor::edit_cursor::EditCursor {
                track: None,
                frame: 1000,
                generation: view.project_generation,
                pulse_color: 0,
                pulse_started: Instant::now(),
            });
            cx.notify();
            let id = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
            Box::leak(format!("section-launch-{}", id.value()).into_boxed_str())
        });
        visual.run_until_parked();
        let button = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(button, Modifiers::default());
        fixture.editor.read_with(&visual, |view, _| {
            assert!(view.pending_loop_region().is_none());
            assert!(view.state.as_ref().unwrap().project.loop_region().is_none());
            assert!(view.audio_pub.prepared_seek.is_none());
            assert!(
                view.audio_pub.pending_seek_ticket.is_some(),
                "{:?}",
                view.error
            );
        });
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            let status = view.audio_status().unwrap();
            assert!(status.playing.load(Acquire));
            assert_eq!(status.position.load(Acquire), 48_064);
            assert_eq!(view.valid_locked_play_start().unwrap().frame, 1000);
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn section_button_replaces_an_uncommitted_loop_launch(cx: &mut TestAppContext) {
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let disabled = LoopRegion::new(48_000, 72_000, false).unwrap();
        fixture.editor.update(&mut visual, |view, _| {
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            let sections = view.state.as_ref().unwrap().project.arrangement_sections();
            let first = sections[0].id();
            let next = sections[1].id();
            view.launch_section(first, true);
            assert!(view.pending_loop_region().unwrap().enabled());
            view.launch_section(next, false);
            assert_eq!(
                view.pending_loop_region(),
                Some(disabled),
                "plain launch retained the earlier enabled loop"
            );
            assert!(view.pending_loop_launch());
            let submitted = view.worker_requests_pending;
            let queued = view.pending_requests.len();
            view.launch_section(next, false);
            assert_eq!(view.worker_requests_pending, submitted);
            assert_eq!(view.pending_requests.len(), queued);
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let playing = fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                let status = view.audio_status().unwrap();
                if !status.playing.load(Acquire) {
                    return false;
                }
                assert_eq!(
                    view.state.as_ref().unwrap().project.loop_region(),
                    Some(disabled)
                );
                assert_eq!(status.position.load(Acquire), 72_064);
                true
            });
            if playing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "replacement section did not start"
            );
            std::thread::yield_now();
        }
        fixture.finish(cx);
    }
    #[gpui::test]
    fn shift_space_moves_running_playback_to_the_cursor(cx: &mut TestAppContext) {
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        for frame in [12_000, 60_000, 24_000] {
            fixture.editor.update(&mut visual, |view, _| {
                view.interaction.edit_cursor = Some(crate::editor::edit_cursor::EditCursor::new(
                    None,
                    frame,
                    view.project_generation,
                ));
            });
            visual.simulate_keystrokes("shift-space");
            let deadline = crate::test_wait::hang_deadline();
            while !fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                let status = view.audio_status().unwrap();
                let position = status.position.load(Acquire);
                status.playing.load(Acquire) && (frame..frame + 4_800).contains(&position)
            }) {
                assert!(Instant::now() < deadline, "{frame} never played");
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                std::thread::yield_now();
            }
            fixture.editor.read_with(&visual, |view, _| {
                assert_eq!(view.playback_start_frame(), frame);
            });
        }
        fixture.finish(cx);
    }

    #[gpui::test]
    fn section_button_repeat_keeps_preparation_while_playing(cx: &mut TestAppContext) {
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        visual.simulate_keystrokes("space");
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert!(view.audio_status().unwrap().playing.load(Acquire));
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            let sections = view.state.as_ref().unwrap().project.arrangement_sections();
            let first = sections[0].id();
            let second = sections[1].id();
            view.launch_section(first, false);
            assert!(view.tick_section_launch());
            let pending = view.audio_pub.prepared_seek.as_ref().unwrap();
            let request = pending.request_id;
            let cancel = pending.worker_cancel.clone();
            view.launch_section(first, false);
            assert!(view.tick_section_launch());
            assert!(
                !cancel.load(Acquire),
                "the identical launch restarted preparation"
            );
            assert_eq!(
                view.audio_pub.prepared_seek.as_ref().unwrap().request_id,
                request
            );
            view.launch_section(second, false);
            assert!(view.tick_section_launch());
            assert!(
                cancel.load(Acquire),
                "a different section must replace the first"
            );
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn section_button_repeat_keeps_the_queued_bar(cx: &mut TestAppContext) {
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        visual.simulate_keystrokes("space");
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let first = fixture.editor.update(&mut visual, |view, cx| {
            view.viewport = Some(crate::editor::Viewport {
                start: 0,
                length: 120_000,
            });
            cx.notify();
            view.tick(cx);
            assert!(view.audio_status().unwrap().playing.load(Acquire));
            view.session_grid.quantization = hex_engine::LaunchQuantization::OneBar;
            let first = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
            view.launch_section(first, false);
            assert!(view.tick_section_launch());
            first
        });
        let deadline = crate::test_wait::hang_deadline();
        let (request, revision) = loop {
            let queued = fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                let pending = view.audio_pub.prepared_seek.as_ref().unwrap();
                if let SeekStage::Published { audio_revision } = pending.stage {
                    Some((pending.request_id, audio_revision))
                } else {
                    None
                }
            });
            if let Some(queued) = queued {
                break queued;
            }
            assert!(
                Instant::now() < deadline,
                "section never reached the quantized queue"
            );
            std::thread::yield_now();
        };
        fixture.editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert!(visual.debug_bounds("queued-scene-launch").is_some());
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert_eq!(view.audio_status().unwrap().position.load(Acquire), 128);
            let cancel = view
                .audio_pub
                .prepared_seek
                .as_ref()
                .unwrap()
                .worker_cancel
                .clone();
            view.launch_section(first, false);
            assert!(view.tick_section_launch());
            assert!(
                !cancel.load(Acquire),
                "second click canceled the queued bar"
            );
            let pending = view.audio_pub.prepared_seek.as_ref().unwrap();
            assert_eq!(pending.request_id, request);
            assert_eq!(
                pending.stage,
                SeekStage::Published {
                    audio_revision: revision
                }
            );
        });
        for _ in 0..((96_064 - 128) / 64) {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            let status = view.audio_status().unwrap();
            assert_eq!(status.applied_revision.load(Acquire), revision);
            assert_eq!(status.position.load(Acquire), 48_064);
            view.launch_section(first, false);
            assert!(view.tick_section_launch());
            assert_ne!(
                view.audio_pub.prepared_seek.as_ref().unwrap().request_id,
                request
            );
        });
        fixture.finish(cx);
    }

    fn section_button_case(cx: &mut TestAppContext, refuse_loop_handoff: bool) {
        let region = LoopRegion::new(48_000, 72_000, true).unwrap();
        let mut fixture = section_fixture(cx);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let selector: &'static str = fixture.editor.read_with(&visual, |view, _| {
            let id = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
            Box::leak(format!("section-launch-{}", id.value()).into_boxed_str())
        });
        fixture.editor.update(&mut visual, |view, cx| {
            view.session_grid.quantization = hex_engine::LaunchQuantization::Immediate;
            cx.notify();
        });
        visual.run_until_parked();
        let button = visual.debug_bounds(selector).unwrap().center();
        crate::editor::section_launch::test_section_loop_key(&mut visual, true);
        visual.simulate_mouse_down(button, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(button, MouseButton::Left, Modifiers::default());
        crate::editor::section_launch::test_section_loop_key(&mut visual, false);
        visual.run_until_parked();
        let pending_bar = visual.debug_bounds("loop-rail-range").unwrap();
        fixture.editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert!(state.project.loop_region().is_none());
            assert_eq!(
                super::super::loop_rail::displayed_region(view, state),
                Some(region)
            );
            assert!(view.audio_pub.prepared_seek.is_none());
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let committed = fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                view.state.as_ref().unwrap().project.loop_region() == Some(region)
                    && view.applied_project_revision()
                        == Some(view.state.as_ref().unwrap().revision)
            });
            if committed {
                break;
            }
            assert!(Instant::now() < deadline, "loop revision was not applied");
            std::thread::yield_now();
        }
        let deadline = crate::test_wait::hang_deadline();
        loop {
            let published = fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                view.audio_pub.pending_seek_ticket.is_some()
                    || matches!(
                        view.audio_pub
                            .prepared_seek
                            .as_ref()
                            .map(|pending| pending.stage),
                        Some(SeekStage::Published { .. })
                    )
            });
            if published {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "worker did not submit: {:?}",
                fixture.editor.read_with(&visual, |view, _| (
                    view.status.to_string(),
                    view.error.as_ref().map(|e| e.to_string())
                ))
            );
            std::thread::yield_now();
        }
        for _ in 0..2 {
            fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                cx.notify();
            });
            visual.run_until_parked();
            fixture.editor.read_with(&visual, |view, _| {
                assert!(
                    view.audio_pub.pending_seek_ticket.is_some()
                        || view.audio_pub.prepared_seek.is_some()
                );
                assert_eq!(view.audio_status().unwrap().position.load(Acquire), 0);
            });
        }
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(visual.debug_bounds("loop-rail-range"), Some(pending_bar));
        fixture.editor.read_with(&visual, |view, _| {
            assert!(view.audio_pub.prepared_seek.is_none());
            let status = view.audio_status().unwrap();
            assert_eq!(status.position.load(Acquire), region.start() + 64);
            assert!(status.playing.load(Acquire));
        });
        visual.simulate_keystrokes("space");
        // The callback finishes the transport declick before reporting Pause.
        for _ in 0..3 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            assert_eq!(
                view.test_probes.last_transport_command,
                Some(hex_engine::PlaybackCommand::Pause)
            );
            assert!(!view.audio_status().unwrap().playing.load(Acquire));
            assert!(view.audio_pub.prepared_seek.is_none());
        });
        visual.simulate_keystrokes("space");
        for _ in 0..400 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        fixture.editor.update(&mut visual, |view, cx| {
            view.tick(cx);
            let status = view.audio_status().unwrap();
            assert!(status.playing.load(Acquire));
            assert!((region.start()..region.end()).contains(&status.position.load(Acquire)));
        });
        let button = visual.debug_bounds(selector).unwrap().center();
        visual.update(|window, cx| {
            fixture.editor.update(cx, |view, cx| {
                view.recording.computer_keyboard.enabled = true;
                view.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();
        visual.simulate_mouse_move(
            gpui::point(gpui::px(1.0), gpui::px(1.0)),
            None,
            Modifiers::default(),
        );
        crate::editor::section_launch::test_section_loop_key(&mut visual, true);
        fixture.editor.read_with(&visual, |view, _| {
            assert_eq!(view.recording.computer_keyboard.physical_notes().count(), 1);
        });
        visual.simulate_click(button, Modifiers::default());
        crate::editor::section_launch::test_section_loop_key(&mut visual, false);
        fixture.editor.update(&mut visual, |view, _| {
            assert_eq!(view.recording.computer_keyboard.physical_notes().count(), 0);
            assert!(view.section_launch_waiting());
            assert!(view.pending_loop_region().is_none());
            view.cancel_section_launch_wait();
            view.recording.computer_keyboard.enabled = false;
        });

        fixture
            .consume_next_inherited_candidate
            .store(refuse_loop_handoff, Release);
        visual.simulate_click(button, Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let installed = fixture.editor.update(&mut visual, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                state.project.loop_region()
                    == Some(LoopRegion::new(region.start(), region.end(), false).unwrap())
                    && view.applied_project_revision() == Some(state.revision)
                    && view
                        .audio_pub
                        .audio_admission
                        .current()
                        .is_some_and(|admission| {
                            admission.state
                                == super::super::audio_admission::AdmissionState::Applied
                        })
                    && !view.section_launch_waiting()
                    && view.audio_pub.prepared_seek.is_none()
                    && view.audio_pub.latched_seek_intent.is_none()
            });
            if installed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "plain section launch was not applied: {:?}",
                fixture.editor.read_with(&visual, |view, _| (
                    view.status.to_string(),
                    view.error.as_ref().map(|e| e.to_string())
                ))
            );
            std::thread::yield_now();
        }
        for _ in 0..400 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        fixture.editor.read_with(&visual, |view, _| {
            let status = view.audio_status().unwrap();
            if refuse_loop_handoff {
                assert!(matches!(
                    status.rejected_revision(),
                    Some((revision, hex_engine::PlaybackHandoffRejection::SessionRuntime))
                        if revision < status.applied_revision.load(Acquire)
                ));
            }
            assert!(
                status.position.load(Acquire) > region.end(),
                "plain launch must advance into the next section"
            );
            assert!(status.playing.load(Acquire));
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn midi_move_latency_refusal_recovers_before_insertion_with_an_idle_keyboard(
        cx: &mut TestAppContext,
    ) {
        use crate::editor::audio_admission::{LatencyRebuild, PausedRepublish};
        let mut fixture = open_feedback(cx, true, false);
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();
        let mut drive_until = |cx: &mut TestAppContext, ready: &dyn Fn(&EditorView) -> bool| {
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                if editor.update(cx, |view, cx| {
                    view.tick(cx);
                    ready(view)
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{}",
                    editor.read_with(cx, |v, _| format!(
                        "{} · {:?} · {:?} · {:?}",
                        v.status,
                        v.error,
                        v.audio_pub.audio_admission.current(),
                        v.audio_pub.paused_republish
                    ))
                );
                std::thread::yield_now();
            }
        };
        drive_until(cx, &|view| {
            !view.settings.playback.loading && view.applied_project_revision().is_some()
        });
        editor.update(cx, |view, _| view.toggle_play());
        drive_until(cx, &|view| {
            view.audio_status().unwrap().playing.load(Acquire)
        });

        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        let track = editor.update(cx, |view, _| {
            let track = &view.state.as_ref().unwrap().project.tracks()[0];
            let clip = track.midi_clips()[0].id();
            let track = track.id();
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::MoveMidiClipWithOverwrite {
                    clip,
                    track,
                    start: BeatTime::ONE
                },
            ))));
            track
        });
        drive_until(cx, &|view| {
            assert!(view.error.is_none(), "{} · {:?}", view.status, view.error);
            view.paused_republish_waiting_for_current()
        });
        let eq = hex_lattice_contract::DeviceTypeId::from_static("hex.eq");
        let revision = editor.update(cx, |view, cx| {
            // The fixture forces a real inheritance refusal. Exercise the latency
            // recovery path with that exact rejected project, output and clock.
            let Some(PausedRepublish::WaitingForPause {
                project, output, ..
            }) = view.audio_pub.paused_republish.take()
            else {
                unreachable!()
            };
            view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
                project,
                output,
                runtime_audio: None,
            });
            let keyboard = Arc::new(
                hex_live_input::ComputerKeyboardInput::default()
                    .with_live_notes()
                    .unwrap(),
            );
            view.recording.computer_keyboard.input = Some(Arc::clone(&keyboard));
            view.error = Some(
                hex_engine::PlaybackHandoffRejection::LatencyLayoutChanged
                    .message()
                    .into(),
            );
            view.tick_latency_rebuild();
            assert!(
                view.paused_republish_waiting_for_current(),
                "the idle keyboard stranded the refused MIDI edit"
            );
            assert!(
                view.enqueue_catalog_device(Request::LoadTrackCatalogDevice {
                    project_generation: project.generation,
                    revision: project.revision,
                    track,
                    class: hex_engine::NativeDeviceClass::Effect,
                    type_id: eq,
                    placement: hex_session::service::TrackCatalogPlacement::Insert { before: None },
                    control: Arc::default(),
                })
            );
            keyboard.set_key(0, Some((60, 100, 1))).unwrap();
            view.tick_paused_republish();
            assert!(view.desired_playing(true), "never interrupt a held key");
            keyboard.set_key(0, None).unwrap();
            view.tick(cx);
            assert!(
                !view.desired_playing(true),
                "wait for the refreshed sound before inserting"
            );
            project.revision + 1
        });
        drive_until(cx, &|view| {
            assert!(
                view.device_panel.failed_plugin_proposal.is_none(),
                "{} · {:?}",
                view.status,
                view.error
            );
            view.device_panel.pending_plugin_effect.is_none()
                && view.applied_project_revision() == Some(revision)
                && view.audio_status().unwrap().playing.load(Acquire)
                && !view.play_start_in_flight()
        });
        editor.update(cx, |view, _| {
            let track = view.state.as_ref().unwrap().project.track(track).unwrap();
            assert_eq!(track.devices().len(), 1);
            assert_eq!(track.devices()[0].state().type_id(), eq);
            assert_eq!(track.midi_clips()[0].start(), BeatTime::ONE);
            assert!(view.error.is_none(), "{:?}", view.error);
            view.request_seek(24_000);
            assert!(view.seek_pending(), "seek refused: {:?}", view.error);
        });
        drive_until(cx, &|view| {
            view.audio_status().unwrap().position.load(Acquire) >= 24_000 && !view.seek_pending()
        });
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(view.audio_status().unwrap().playing.load(Acquire));
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn limiter_on_refused_group_refreshes_at_the_playhead(cx: &mut TestAppContext) {
        exercise_group_insert(cx, DuringRefresh::Continue);
    }

    #[gpui::test]
    fn limiter_on_refused_group_respects_stop_during_refresh(cx: &mut TestAppContext) {
        exercise_group_insert(cx, DuringRefresh::Stop);
    }

    #[gpui::test]
    fn limiter_on_refused_group_can_be_cancelled_without_losing_playback(cx: &mut TestAppContext) {
        exercise_group_insert(cx, DuringRefresh::Cancel);
    }

    enum DuringRefresh {
        Continue,
        Stop,
        Cancel,
    }

    fn exercise_group_insert(cx: &mut TestAppContext, action: DuringRefresh) {
        use hex_project::{Command, TrackCommand, TrackSelectionIds};
        use std::sync::atomic::Ordering::{Acquire, Release};

        let mut fixture = open_with_section_support(
            cx,
            ["first", "second"]
                .map(|name| Command::from(TrackCommand::AddTrack { name: name.into() }))
                .into(),
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();
        let mut drive_until = |cx: &mut TestAppContext, ready: &dyn Fn(&EditorView) -> bool| {
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                if editor.update(cx, |view, cx| {
                    view.tick(cx);
                    ready(view)
                }) {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{}",
                    editor.read_with(cx, |view, _| format!("{} · {:?}", view.status, view.error))
                );
                std::thread::yield_now();
            }
        };
        drive_until(cx, &|view| !view.settings.playback.loading);
        editor.update(cx, |view, _| view.play_from(24_000));
        drive_until(cx, &|view| {
            view.audio_status().unwrap().playing.load(Acquire)
        });
        // Force just the grouping handoff to fail. The project already owns
        // the group, but the currently audible graph cannot accept its devices.
        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| {
            let tracks = view.state.as_ref().unwrap().project.tracks();
            assert!(
                view.enqueue(Request::Edit(Command::from(TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&[tracks[0].id(), tracks[1].id()]).unwrap(),
                    name: "bus".into(),
                })))
            );
        });
        drive_until(cx, &EditorView::paused_republish_waiting_for_current);
        let limiter = hex_lattice_contract::DeviceTypeId::from_static("hex.limiter");
        let (group, revision, frame) = editor.update(cx, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let group = state
                .project
                .tracks()
                .iter()
                .find(|t| t.is_group())
                .unwrap()
                .id();
            let revision = state.revision;
            let frame = view.audio_status().unwrap().position.load(Acquire);
            assert!(frame >= 24_000);
            assert!(
                view.enqueue_catalog_device(Request::LoadTrackCatalogDevice {
                    project_generation: view.project_generation,
                    revision,
                    track: group,
                    class: hex_engine::NativeDeviceClass::Effect,
                    type_id: limiter,
                    placement: hex_session::service::TrackCatalogPlacement::Insert { before: None },
                    control: Arc::default(),
                })
            );
            view.tick(cx);
            assert!(
                !view.desired_playing(true),
                "still waiting for a manual pause: {}",
                view.status
            );
            match action {
                DuringRefresh::Continue => {}
                DuringRefresh::Stop => view.stop(),
                DuringRefresh::Cancel => view.cancel_plugin_effect(),
            }
            (group, revision, frame)
        });
        let stop = matches!(action, DuringRefresh::Stop);
        let installed = !matches!(action, DuringRefresh::Cancel);
        let expected = revision + u64::from(installed);
        drive_until(cx, &|view| {
            assert!(
                view.device_panel.failed_plugin_proposal.is_none(),
                "{} · {:?}",
                view.status,
                view.error
            );
            view.device_panel.pending_plugin_effect.is_none()
                && view.applied_project_revision() == Some(expected)
                && view.audio_status().unwrap().playing.load(Acquire) != stop
                && !view.play_start_in_flight()
        });
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let state = view.state.as_ref().unwrap();
            assert_eq!(state.revision, expected);
            let chain = state.project.track(group).unwrap().devices();
            assert_eq!(chain.len(), usize::from(installed));
            if installed {
                assert_eq!(chain[0].state().type_id(), limiter);
            }
            assert!(!view.play_start_in_flight());
            let position = view.audio_status().unwrap().position.load(Acquire);
            if stop {
                assert_eq!(position, 0);
            } else {
                assert!(
                    position >= frame && position <= frame + 512,
                    "{frame} → {position}"
                );
            }
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn eq_waits_for_rejected_loop_republish_before_loading_once(cx: &mut TestAppContext) {
        exercise_paused_republish(cx, RecoveryCase::PauseWithEq);
    }

    #[gpui::test]
    fn eq_waits_for_rejected_loop_stop_restore(cx: &mut TestAppContext) {
        exercise_paused_republish(cx, RecoveryCase::StopWithEq);
    }

    #[gpui::test]
    fn session_runtime_refusal_republishes_on_pause_and_resumes_play(cx: &mut TestAppContext) {
        exercise_paused_republish(cx, RecoveryCase::Pause);
    }

    enum RecoveryCase {
        Pause,
        PauseWithEq,
        StopWithEq,
    }

    fn exercise_paused_republish(cx: &mut TestAppContext, case: RecoveryCase) {
        use hex_project::{Command, LoopRegion};
        use std::sync::atomic::Ordering::{Acquire, Release};

        let mut fixture = open_with_section_support(
            cx,
            vec![
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "track".into(),
                }),
                Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 48_000,
                    enabled: false,
                }),
            ],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();

        // Wait for playback settings load and start playing on the initial revision.
        loop {
            let ready = editor.update(cx, |view, cx| {
                view.tick(cx);
                !view.settings.playback.loading && view.applied_project_revision().is_some()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "editor did not become ready");
            cx.run_until_parked();
            std::thread::yield_now();
        }
        let before_revision = editor.update(cx, |view, _| {
            view.toggle_play();
            view.state.as_ref().unwrap().revision
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let playing = editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            });
            if playing {
                break;
            }
            assert!(Instant::now() < deadline, "playback did not start");
        }

        // Force the live ToggleLoopRegion publication to be rejected at the
        // callback with SessionRuntime, leaving audio on `before_revision`.
        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleLoopRegion
            ))));
        });
        let edited_revision = loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let settled = editor.update(cx, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                if state.revision > before_revision
                    && matches!(
                        view.audio_pub.audio_admission.current().map(|c| c.state),
                        Some(super::super::audio_admission::AdmissionState::Rejected(_))
                    )
                {
                    Some(state.revision)
                } else {
                    None
                }
            });
            if let Some(revision) = settled {
                break revision;
            }
            assert!(
                Instant::now() < deadline,
                "refused loop edit did not settle"
            );
            std::thread::yield_now();
        };
        editor.read_with(cx, |view, _| {
            assert_eq!(view.applied_project_revision(), Some(before_revision));
            assert_eq!(
                view.state.as_ref().unwrap().project.loop_region(),
                Some(LoopRegion::new(0, 48_000, true).unwrap())
            );
            assert!(
                !view.status.contains("waiting for playback"),
                "stale submitted status remained: {}",
                view.status
            );
            assert!(view.paused_republish_waiting_for_current());
        });

        let eq = hex_lattice_contract::DeviceTypeId::from_static("hex.eq");
        let insert_eq = !matches!(case, RecoveryCase::Pause);
        if insert_eq {
            editor.update(cx, |view, _| {
                let track = view.state.as_ref().unwrap().project.tracks()[0].id();
                let generation = view.project_generation;
                let request = || Request::LoadTrackCatalogDevice {
                    project_generation: generation,
                    revision: edited_revision,
                    track,
                    class: hex_engine::NativeDeviceClass::Effect,
                    type_id: eq,
                    placement: hex_session::service::TrackCatalogPlacement::Insert { before: None },
                    control: std::sync::Arc::default(),
                };
                assert!(view.enqueue_catalog_device(request()));
                assert!(!view.enqueue_catalog_device(request()));
                view.cancel_plugin_effect();
                assert!(view.tick_waiting_effect());
                assert!(view.device_panel.pending_plugin_effect.is_none());
                assert!(view.device_panel.failed_plugin_proposal.is_none());

                assert!(view.enqueue_catalog_device(request()));
                view.project_generation += 1;
                assert!(view.tick_waiting_effect());
                assert!(view.device_panel.pending_plugin_effect.is_none());
                view.project_generation = generation;

                assert!(view.enqueue_catalog_device(request()));
                assert!(!view.tick_waiting_effect());
                assert!(
                    view.device_panel
                        .pending_plugin_effect
                        .as_ref()
                        .unwrap()
                        .status
                        .contains("refreshing audio")
                );
                assert!(view.audio_status().unwrap().playing.load(Acquire));
            });
        }

        // Both explicit transport actions must restore the edited revision
        // before admitting a device against it.
        editor.update(cx, |view, _| match case {
            RecoveryCase::StopWithEq => view.stop(),
            _ => view.toggle_play(),
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let republished = editor.update(cx, |view, cx| {
                view.tick(cx);
                let status = view.audio_status().unwrap();
                !status.playing.load(Acquire)
                    && view.applied_project_revision() == Some(edited_revision)
                    && matches!(
                        view.audio_pub.audio_admission.current().map(|c| c.state),
                        Some(super::super::audio_admission::AdmissionState::Applied)
                    )
            });
            if republished {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "paused republish did not apply: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string()),
                    view.applied_project_revision(),
                    view.audio_pub.audio_admission.current()
                ))
            );
            std::thread::yield_now();
        }

        let expected_revision = if insert_eq {
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                let loaded = editor.update(cx, |view, cx| {
                    view.tick(cx);
                    assert!(view.error.is_none(), "{:?}", view.error);
                    let state = view.state.as_ref().unwrap();
                    if view.device_panel.pending_plugin_effect.is_some()
                        || view.applied_project_revision() != Some(state.revision)
                    {
                        return None;
                    }
                    let chain = state.project.tracks()[0].devices();
                    assert_eq!(chain.len(), 1);
                    assert_eq!(chain[0].state().type_id(), eq);
                    Some(state.revision)
                });
                if let Some(revision) = loaded {
                    break revision;
                }
                assert!(Instant::now() < deadline, "eq did not settle");
                std::thread::yield_now();
            }
        } else {
            edited_revision
        };

        // Pressing Space (TogglePlay) again must start playback cleanly rather
        // than reporting "playback source is unavailable".
        editor.update(cx, |view, _| view.toggle_play());
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let resumed = editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            });
            if resumed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "playback did not resume after paused republish: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string())
                ))
            );
        }
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "unexpected error: {:?}", view.error);
            assert_eq!(view.applied_project_revision(), Some(expected_revision));
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn play_pressed_while_paused_republish_is_in_flight_starts_once_ready(cx: &mut TestAppContext) {
        play_during_republish(cx, KeyboardAction::None);
    }

    #[gpui::test]
    fn play_recovers_after_rejected_loop_and_keyboard_track_change(cx: &mut TestAppContext) {
        play_during_republish(cx, KeyboardAction::Release);
    }

    #[gpui::test]
    fn an_unidentified_rejection_preserves_the_committed_edit_waiting_for_pause(
        cx: &mut TestAppContext,
    ) {
        play_during_republish(cx, KeyboardAction::DelayedPublication);
    }

    #[gpui::test]
    fn stop_cancels_play_waiting_for_a_keyboard_release(cx: &mut TestAppContext) {
        play_during_republish(cx, KeyboardAction::Stop);
    }

    enum KeyboardAction {
        None,
        Release,
        DelayedPublication,
        Stop,
    }

    fn play_during_republish(cx: &mut TestAppContext, action: KeyboardAction) {
        use crate::editor::audio_admission::PausedRepublish;
        use hex_project::Command;
        use std::sync::atomic::Ordering::{Acquire, Release};

        let switch_keyboard = !matches!(action, KeyboardAction::None);
        let mut commands = vec![
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }),
            Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: false,
            }),
        ];
        if switch_keyboard {
            commands.push(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_engine::default_native_device_state_for_class(
                        hex_engine::NativeDeviceClass::Instrument,
                        hex_engine::DeviceTypeId::from_static("hex.instrument.operator"),
                    )
                    .unwrap(),
                },
            ));
        }
        let mut fixture = open_with_section_support(cx, commands, false, true);
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();

        loop {
            let ready = editor.update(cx, |view, cx| {
                view.tick(cx);
                !view.settings.playback.loading && view.applied_project_revision().is_some()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline);
            cx.run_until_parked();
            std::thread::yield_now();
        }
        let before_revision = editor.update(cx, |view, _| {
            view.toggle_play();
            view.state.as_ref().unwrap().revision
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }

        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleLoopRegion
            ))));
        });
        let edited_revision = loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let settled = editor.update(cx, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                (state.revision > before_revision && view.paused_republish_waiting_for_current())
                    .then_some(state.revision)
            });
            if let Some(revision) = settled {
                break revision;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };

        if switch_keyboard {
            // Same project edit, newer refused audio revision for the selected instrument.
            fixture
                .consume_next_inherited_candidate
                .store(true, Release);
            let waiting_revision = |view: &EditorView| match view.audio_pub.paused_republish {
                Some(PausedRepublish::WaitingForPause { audio_revision, .. }) => {
                    Some(audio_revision)
                }
                _ => None,
            };
            let first = editor.update(cx, |view, _| {
                view.selected_track = Some(view.state.as_ref().unwrap().project.tracks()[1].id());
                view.recording.computer_keyboard.enabled = true;
                waiting_revision(view).unwrap()
            });
            if matches!(action, KeyboardAction::DelayedPublication) {
                // Observe the callback before the worker identifies this graph.
                // A failed proposal may never become a committed project edit.
                let (_sender, empty) = sync_channel(1);
                let events = editor.update(cx, |view, _| {
                    std::mem::replace(&mut view.audio_pub.audio_events, empty)
                });
                loop {
                    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                    if editor.update(cx, |view, cx| {
                        view.tick(cx);
                        view.audio_pub.observed_rejected_revision > first
                    }) {
                        break;
                    }
                    assert!(Instant::now() < deadline, "second rejection not observed");
                    std::thread::yield_now();
                }
                let waiting = editor.update(cx, |view, _| {
                    view.audio_pub.audio_events = events;
                    waiting_revision(view)
                });
                assert_eq!(waiting, Some(first));
            }
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                if editor.update(cx, |view, cx| {
                    view.tick(cx);
                    !view.edit_pending() && waiting_revision(view).is_some_and(|next| next > first)
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "keyboard refusal did not settle");
                std::thread::yield_now();
            }
            editor.update(cx, |view, _| {
                assert!(view.recording.computer_keyboard.input.is_some());
                assert!(view.recording.computer_keyboard.key_down("a", false));
                view.publish_computer_keyboard();
            });
        }

        // Pause and wait until the callback reports !playing, then immediately
        // press Play before the republished audio revision installs.
        editor.update(cx, |view, _| view.toggle_play());
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if !editor.read_with(cx, |view, _| {
                view.audio_status().unwrap().playing.load(Acquire)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }
        editor.update(cx, |view, cx| {
            view.toggle_play();
            assert!(
                view.error.is_none(),
                "must defer play instead of failing: {:?}",
                view.error
            );
            assert!(view.audio_pub.deferred_play.is_some());
            if switch_keyboard {
                assert!(
                    view.paused_republish_waiting_for_current(),
                    "a held note must wait"
                );
                if matches!(action, KeyboardAction::Stop) {
                    view.stop_from_transport();
                    assert!(view.audio_pub.deferred_play.is_none());
                } else {
                    assert!(view.computer_keyboard_up("a"));
                    view.tick(cx);
                    assert!(
                        !view.paused_republish_waiting_for_current(),
                        "idle keyboard blocked the paused edit"
                    );
                }
            }
        });

        if matches!(action, KeyboardAction::Stop) {
            loop {
                fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
                if editor.update(cx, |view, cx| {
                    view.tick(cx);
                    assert!(!view.audio_status().unwrap().playing.load(Acquire));
                    view.applied_project_revision() == Some(edited_revision)
                        && view.audio_pub.stopped_playback_restore.is_none()
                }) {
                    break;
                }
                assert!(Instant::now() < deadline, "stop did not restore the edit");
                std::thread::yield_now();
            }
            editor.update(cx, |view, _| view.toggle_play());
        }

        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let playing = editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
                    && view.applied_project_revision() == Some(edited_revision)
            });
            if playing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "deferred play did not start once republish installed: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string()),
                    view.applied_project_revision()
                ))
            );
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(view.audio_pub.deferred_play.is_none());
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn repeated_session_runtime_refusal_on_paused_republish_stops_retrying(
        cx: &mut TestAppContext,
    ) {
        use hex_project::Command;
        use std::sync::atomic::Ordering::{Acquire, Release};

        let mut fixture = open_with_section_support(
            cx,
            vec![
                Command::from(hex_project::TrackCommand::AddTrack {
                    name: "track".into(),
                }),
                Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 48_000,
                    enabled: false,
                }),
            ],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();

        loop {
            let ready = editor.update(cx, |view, cx| {
                view.tick(cx);
                !view.settings.playback.loading && view.applied_project_revision().is_some()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline);
            cx.run_until_parked();
            std::thread::yield_now();
        }
        let before_revision = editor.update(cx, |view, _| {
            view.toggle_play();
            view.state.as_ref().unwrap().revision
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }

        // Refuse the initial live edit.
        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleLoopRegion
            ))));
        });
        let edited_revision = loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let settled = editor.update(cx, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                (state.revision > before_revision && view.paused_republish_waiting_for_current())
                    .then_some(state.revision)
            });
            if let Some(revision) = settled {
                break revision;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };

        // Refuse the automatic paused republish too.
        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| view.toggle_play());
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                view.paused_republish_exhausted_for_current()
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "republish did not reach exhausted"
            );
            std::thread::yield_now();
        }
        editor.update(cx, |view, _| {
            // Subsequent ticks must not re-enqueue endlessly.
            assert!(!view.tick_paused_republish());
            // Pressing Space while paused and exhausted must restore stopped
            // playback (immediately or once transient in-flight work clears)
            // and defer Play instead of deadlocking playback.
            view.toggle_play();
            assert!(
                view.error.is_none(),
                "spacebar play must recover instead of refusing: {:?}",
                view.error
            );
            assert!(
                view.audio_pub.stopped_playback_restore.is_some()
                    || view.paused_republish_needs_stopped_restore_for_current()
            );
            assert!(view.audio_pub.deferred_toggle_play.is_none());
            assert!(view.audio_pub.deferred_play.is_some());
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let playing = editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
                    && view.applied_project_revision() == Some(edited_revision)
            });
            if playing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "spacebar recovery after exhausted paused republish did not start playback: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string()),
                    view.applied_project_revision(),
                    view.audio_pub.stopped_playback_restore,
                    view.audio_pub.paused_republish,
                ))
            );
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(view.audio_pub.deferred_play.is_none());
            assert!(view.audio_pub.paused_republish.is_none());
        });
        fixture.finish(cx);
    }

    #[gpui::test]
    fn paused_foreign_tail_rejection_auto_restores_and_allows_spacebar_play(
        cx: &mut TestAppContext,
    ) {
        use hex_project::Command;
        use std::sync::atomic::Ordering::{Acquire, Release};

        let mut fixture = open_with_section_support(
            cx,
            vec![Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            })],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let deadline = crate::test_wait::hang_deadline();

        loop {
            let ready = editor.update(cx, |view, cx| {
                view.tick(cx);
                !view.settings.playback.loading && view.applied_project_revision().is_some()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline);
            cx.run_until_parked();
            std::thread::yield_now();
        }
        let (track_id, before_revision) = editor.update(cx, |view, _| {
            let state = view.state.as_ref().unwrap();
            let track = state.project.tracks()[0].id();
            let revision = state.revision;
            view.toggle_play();
            (track, revision)
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }

        // Refuse a live solo edit while playing, then pause via Space.
        fixture
            .consume_next_inherited_candidate
            .store(true, Release);
        editor.update(cx, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleSolo {
                    track: track_id,
                    exclusive: false,
                }
            ))));
        });
        let edited_revision = loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let settled = editor.update(cx, |view, cx| {
                view.tick(cx);
                let state = view.state.as_ref().unwrap();
                (state.revision > before_revision && view.paused_republish_waiting_for_current())
                    .then_some(state.revision)
            });
            if let Some(revision) = settled {
                break revision;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };

        // Pause and simulate the callback refusing paused inheritance with
        // ForeignTailSourcePaused (`NeedsStoppedRestore`).
        editor.update(cx, |view, _| view.toggle_play());
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if !editor.read_with(cx, |view, _| {
                view.audio_status().unwrap().playing.load(Acquire)
            }) {
                break;
            }
            assert!(Instant::now() < deadline);
        }
        editor.update(cx, |view, _| {
            let output = view
                .audio
                .as_ref()
                .unwrap()
                .control
                .output_identity()
                .unwrap();
            view.audio_pub.paused_republish = Some(
                super::super::audio_admission::PausedRepublish::NeedsStoppedRestore {
                    project: super::super::audio_admission::ProjectRevision {
                        generation: view.project_generation,
                        revision: edited_revision,
                    },
                    output,
                },
            );
        });
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let restored = editor.update(cx, |view, cx| {
                view.tick(cx);
                !view.audio_status().unwrap().playing.load(Acquire)
                    && view.applied_project_revision() == Some(edited_revision)
                    && view.audio_pub.stopped_playback_restore.is_none()
                    && view.audio_pub.paused_republish.is_none()
            });
            if restored {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "paused ForeignTailSourcePaused recovery did not apply: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string()),
                    view.applied_project_revision(),
                    view.audio_pub.stopped_playback_restore,
                    view.audio_pub.paused_republish,
                ))
            );
            std::thread::yield_now();
        }

        // Subsequent Spacebar Play must succeed cleanly on the restored soloed graph.
        editor.update(cx, |view, _| view.toggle_play());
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let playing = editor.update(cx, |view, cx| {
                view.tick(cx);
                view.audio_status().unwrap().playing.load(Acquire)
            });
            if playing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "spacebar play after paused restore failed: {:?}",
                editor.read_with(cx, |view, _| (
                    view.status.clone(),
                    view.error.as_ref().map(|e| e.to_string()),
                ))
            );
            std::thread::yield_now();
        }
        editor.read_with(cx, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.applied_project_revision(), Some(edited_revision));
            assert!(view.state.as_ref().unwrap().project.tracks()[0].soloed());
        });
        fixture.finish(cx);
    }
}
