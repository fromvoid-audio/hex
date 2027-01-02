use super::*;
use crate::{EditorAudioEvent, EditorPublicationState, editor_backend::EditorAudio};
use hex_audio::prepared::{AdmittedPublishError, PublicationPolicy};
use hex_engine::{native_device_resources::DeviceResourceAdmission, playback::Playback};
use hex_project::{BeatTime, Command, Created};
use hex_session::service::{
    CanonicalAudioSourceSnapshot, Request, ResidentPublicationAcceptance,
    ResidentPublicationPolicy, ResidentPublicationRefusal, Service, WorkerAudioSink,
};
use std::sync::{
    Arc, Mutex,
    atomic::{
        AtomicBool, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Release},
    },
    mpsc::{SyncSender, TryRecvError, sync_channel},
};
use std::time::Instant;

fn project_with_main_vst3() -> hex_project::Project {
    let mut project =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    project
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_lattice_contract::NativeDeviceState::new(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.vst3"),
                    1,
                    vec![0],
                )
                .unwrap(),
            },
        ))
        .unwrap();
    project.project().clone()
}

#[gpui::test]
fn stop_before_first_vst3_graph_cancels_play_without_revoking_sources(
    cx: &mut gpui::TestAppContext,
) {
    use hex_audio::audio_diagnostics::{AudioDiagnosticKind, AudioDiagnosticsFlags};

    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    output
        .publication
        .control()
        .unwrap()
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 8,
                handle_rows: 8,
                root_rows: 4,
                max_retained_bytes: 4096,
                max_construction_peak_bytes: 8192,
            },
        )
        .unwrap();
    let client = output.take_client().unwrap();
    client.set_audio_diagnostics(AudioDiagnosticsFlags::TRANSPORT);
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        project_with_main_vst3(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "fresh recovery fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        // The outgoing output can still report an audio revision after the
        // editor has installed a replacement with no applied project revision.
        view.project_generation = 1;
        view.audio_status()
            .unwrap()
            .applied_revision
            .store(1, Release);
        view.defer_toggle_play_with_retries(
            120,
            crate::editor::TogglePlayTarget::Publication,
            0,
            hex_engine::PlaybackStartFade::Audition,
        );
        view.stop();
        assert!(view.audio_pub.deferred_toggle_play.is_none());
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let control = &mut view.audio.as_mut().unwrap().control;
        assert!(
            !std::iter::from_fn(|| control.take_audio_diagnostic())
                .any(|event| matches!(event.kind, AudioDiagnosticKind::PriorityStop { .. })),
            "stop must not revoke the document's first VST3 graph"
        );

        view.audio_status()
            .unwrap()
            .applied_revision
            .store(0, Release);
        let generation = view.audio_pub.recovery.begin(120).unwrap();
        assert!(view.audio_pub.recovery.opened(generation));
        view.audio_pub.pending_recovery_generation = Some(generation);
        view.defer_play_until_audio_recovers();
        view.stop();
        assert!(view.audio_pub.deferred_play.is_none());
        assert_eq!(view.audio_pub.recovery.position(), Some(0));
        assert_eq!(view.audio_pub.recovery.generation(), Some(generation));
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let control = &mut view.audio.as_mut().unwrap().control;
        assert!(
            !std::iter::from_fn(|| control.take_audio_diagnostic())
                .any(|event| matches!(event.kind, AudioDiagnosticKind::PriorityStop { .. })),
            "stop must leave the fresh recovery output intact"
        );
    });
    drop(backend);
    output.publication.close();
}

#[gpui::test]
fn stop_waits_for_the_last_audio_edit_before_renewing_vst3(cx: &mut gpui::TestAppContext) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    use hex_audio::audio_diagnostics::{AudioDiagnosticKind, AudioDiagnosticsFlags};

    let (mut guard, audio) = FixtureOutputGuard::open();
    let output = audio.control.output_identity().unwrap();
    audio
        .control
        .set_audio_diagnostics(AudioDiagnosticsFlags::TRANSPORT);
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        project_with_main_vst3(),
        Arc::default(),
    );
    // The edit receipt can reach the editor before the callback installs
    // its preview. A new restore cannot claim the outgoing plug-in source.
    let pending = guard
        .output
        .as_mut()
        .unwrap()
        .publication
        .control()
        .unwrap()
        .publish(Playback::new(
            hex_engine::Project::new(48_000, Vec::new()).unwrap(),
        ))
        .unwrap();
    editor.update(cx, |view, cx| {
        // Drain the fixture's initial empty document before ticking the plug-in view.
        next_service_event(&view.service);
        view.audio = Some(audio);
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio_pub.applied_project_revision = Some(view.state().unwrap().revision);
        assert!(view.audio_publication_pending());
        assert!(!view.edit_pending());
        view.stop_from_escape();
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::WaitingForEdits {
                generation: view.project_generation,
                output,
            }),
        );
        view.tick(cx);
        assert!(view.edit_pending_for_stopped_restore());
        assert_eq!(view.worker_requests_pending, 0);
        guard.render_block();
        let control = &mut view.audio.as_mut().unwrap().control;
        assert!(
            std::iter::from_fn(|| control.take_audio_diagnostic())
                .any(|event| matches!(event.kind, AudioDiagnosticKind::PriorityStop { .. }))
        );
        assert_eq!(
            control.status().unwrap().applied_revision.load(Acquire),
            pending
        );
        assert!(!view.audio_publication_pending());
        view.tick(cx);
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert_eq!(view.worker_requests_pending, 1);
        assert!(view.error.is_none(), "{:?}", view.error);
        view.audio = None;
    });
}

#[gpui::test]
fn stop_renews_current_resident_vst3_playback_before_an_edit(cx: &mut gpui::TestAppContext) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    use hex_audio::audio_diagnostics::{AudioDiagnosticKind, AudioDiagnosticsFlags};

    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    client.set_audio_diagnostics(AudioDiagnosticsFlags::TRANSPORT);
    let stop_count = |view: &mut EditorView| {
        let control = &mut view.audio.as_mut().unwrap().control;
        std::iter::from_fn(|| control.take_audio_diagnostic())
            .filter(|event| matches!(event.kind, AudioDiagnosticKind::PriorityStop { .. }))
            .count()
    };
    let mut project =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = project
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_lattice_contract::NativeDeviceState::new(
                    hex_lattice_contract::DeviceTypeId::from_static("hex.vst3"),
                    1,
                    vec![0],
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("vst3 effect");
    };
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        project.project().clone(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        let revision = view.state.as_ref().unwrap().revision;
        let identity = client.output_identity().unwrap();
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "stopped vst3 fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio_pub.applied_project_revision = Some(revision);
        view.audio_pub.audible_playback = Some(super::super::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: None,
            observation: None,
            audio_revision: 0,
            project_generation: view.project_generation,
            state: view.state.as_ref().unwrap().clone(),
            prepared_revision: None,
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        view.stop_from_escape();
        let restore = Some(StoppedPlaybackRestore::Preparing);
        assert_eq!(view.audio_pub.stopped_playback_restore, restore);
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert_eq!(stop_count(view), 1, "first stop reaches the callback");

        view.stop_from_escape();
        assert!(view.interaction.play_start_at_beginning);
        assert_eq!(view.audio_pub.stopped_playback_restore, restore);
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert_eq!(
            stop_count(view),
            0,
            "repeat stop leaves the pending restore alone"
        );

        view.device_panel.degraded_plugins =
            crate::editor_backend::DegradedDevices::new(vec![device.value()]);
        view.queue_audio_command(PlaybackCommand::PlayFrom(0));
        assert!(view.audio_pub.deferred_play.is_some());
        view.stop();
        assert!(view.audio_pub.deferred_play.is_none());
        assert_eq!(view.audio_pub.stopped_playback_restore, restore);
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert_eq!(
            stop_count(view),
            0,
            "cancel deferred play without revoking the restore"
        );

        view.queue_audio_command(PlaybackCommand::PlayFrom(0));
        assert!(view.audio_pub.deferred_play.is_some());
        assert_eq!(
            view.audio.as_ref().unwrap().control.output_identity(),
            Some(identity)
        );
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::DeviceCommand::RemoveDevice(device)
        ))));
        assert!(matches!(
            view.pending_requests.back(),
            Some(Request::Edit(cmd))
                if matches!(cmd.as_device(), Some(hex_project::DeviceCommand::RemoveDevice(id)) if *id == device)
        ));
    });
    drop(backend);
    output.publication.close();
}

#[gpui::test]
fn degraded_native_effect_waits_for_recovery_and_uses_the_original_track(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(cx, EditFixture::Effect, EditRecovery::Ready);
}

#[gpui::test]
fn degraded_native_effect_refuses_changed_project_and_failed_recovery(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::Effect,
        EditRecovery::ProjectChanged,
    );
    graph_edit_recovery(&mut cx.new_app(), EditFixture::Effect, EditRecovery::Failed);
}

#[gpui::test]
fn degraded_sample_drop_waits_for_recovery_and_keeps_the_captured_destination(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::ExistingTrackSample,
        EditRecovery::Ready,
    );
    graph_edit_recovery(cx, EditFixture::NewTrackSample, EditRecovery::Ready);
}

#[gpui::test]
fn degraded_sample_drop_releases_the_preview_on_failed_or_stale_recovery(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::NewTrackSample,
        EditRecovery::ProjectChanged,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::ExistingTrackSample,
        EditRecovery::ProjectEditPending,
    );
    graph_edit_recovery(cx, EditFixture::NewTrackSample, EditRecovery::Failed);
}

#[gpui::test]
fn degraded_time_duplicate_waits_for_recovery_and_rejects_stale_or_failed_recovery(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::TimeDuplicate,
        EditRecovery::Ready,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::TimeDuplicate,
        EditRecovery::ProjectChanged,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::TimeDuplicate,
        EditRecovery::ProjectEditPending,
    );
    graph_edit_recovery(cx, EditFixture::TimeDuplicate, EditRecovery::Failed);
}

#[gpui::test]
fn in_flight_time_duplicate_recovers_only_its_refused_copy(cx: &mut gpui::TestAppContext) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::Ready,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::ProjectChanged,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::ProjectEditPending,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::SelectionChanged,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::UnrelatedTerminal,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::RetryTerminal,
    );
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::InFlightTimeDuplicate,
        EditRecovery::PendingTerminal,
    );
    graph_edit_recovery(cx, EditFixture::InFlightTimeDuplicate, EditRecovery::Failed);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditFixture {
    Effect,
    ExistingTrackSample,
    NewTrackSample,
    TimeDuplicate,
    InFlightTimeDuplicate,
    LoopToggle,
    LoopRange,
}

#[gpui::test]
fn degraded_loop_edit_keeps_one_intent_until_recovery_and_its_terminal(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::LoopToggle,
        EditRecovery::Ready,
    );
    graph_edit_recovery(cx, EditFixture::LoopRange, EditRecovery::Ready);
}

#[gpui::test]
fn degraded_loop_edit_clears_the_preview_after_stale_or_failed_recovery(
    cx: &mut gpui::TestAppContext,
) {
    graph_edit_recovery(
        &mut cx.new_app(),
        EditFixture::LoopToggle,
        EditRecovery::ProjectChanged,
    );
    graph_edit_recovery(cx, EditFixture::LoopRange, EditRecovery::Failed);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditRecovery {
    Ready,
    ProjectChanged,
    ProjectEditPending,
    SelectionChanged,
    UnrelatedTerminal,
    RetryTerminal,
    PendingTerminal,
    Failed,
}

fn graph_edit_recovery(cx: &mut gpui::TestAppContext, edit: EditFixture, outcome: EditRecovery) {
    use crate::editor::drag::BrowserDropDestination;
    use hex_engine::{DeviceTypeId, NativeDeviceClass};
    use hex_session::service::ArrangementDeviceDestination;

    // Substitute only output creation. Restart and the eventual edit go
    // through the real session FIFO, and a headless callback owns the cursor.
    struct RestartObserver(SyncSender<(u64, u64)>);
    impl WorkerAudioSink for RestartObserver {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn restart_audio(&mut self, generation: u64, request: u64) -> Result<(), String> {
            self.0
                .try_send((generation, request))
                .map_err(|e| e.to_string())
        }
    }

    let (restarts, restarted) = sync_channel(1);
    let service =
        Service::with_audio_sink(16, 8_000_000, None, Box::new(RestartObserver(restarts))).unwrap();
    let next = |service: &Service| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            match service.try_event() {
                Ok(event) => {
                    assert!(event.error.is_none(), "{:?}", event.error);
                    break event;
                }
                Err(TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "session event");
                    std::thread::yield_now();
                }
                Err(error) => panic!("{error}"),
            }
        }
    };
    next(&service);
    let add_track = |name: &str| {
        Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
            name: name.into(),
        }))
    };
    service
        .submit(
            if matches!(
                edit,
                EditFixture::TimeDuplicate | EditFixture::InFlightTimeDuplicate
            ) {
                Request::Edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
                    name: "target".into(),
                }))
            } else {
                add_track("target")
            },
        )
        .unwrap();
    let first = next(&service);
    let target = first.state.project.tracks()[0].id();
    service.submit(add_track("other")).unwrap();
    let ready = next(&service).state;
    let other = ready.project.tracks()[1].id();
    let loop_edit = matches!(edit, EditFixture::LoopToggle | EditFixture::LoopRange);
    let ready = if loop_edit {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 32_768,
                    enabled: false,
                },
            )))
            .unwrap();
        next(&service).state
    } else {
        ready
    };
    let expected_loop = loop_edit.then(|| {
        hex_project::LoopRegion::new(
            if edit == EditFixture::LoopToggle {
                0
            } else {
                4_096
            },
            if edit == EditFixture::LoopToggle {
                32_768
            } else {
                65_536
            },
            true,
        )
        .unwrap()
    });
    let mut refusal_event = None;
    let ready = if matches!(
        edit,
        EditFixture::TimeDuplicate | EditFixture::InFlightTimeDuplicate
    ) {
        service
            .submit(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track: target,
                    start: BeatTime::ZERO,
                    length: BeatTime::from_raw(4 << 32),
                },
            )))
            .unwrap();
        let event = next(&service);
        let state = Arc::clone(&event.state);
        refusal_event = Some(event);
        state
    } else {
        ready
    };
    let revision = ready.revision;
    let sample = matches!(
        edit,
        EditFixture::ExistingTrackSample | EditFixture::NewTrackSample
    )
    .then(|| {
        let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
        let path = files.wav("recovery.wav", 48_000, 512);
        (files, path)
    });
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        ready.project.as_ref().clone(),
        Arc::clone(&ready.midi_preview),
    );
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let open = || {
        let (mut output, mut backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
        let playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
        output
            .publication
            .control()
            .unwrap()
            .publish(playback)
            .unwrap();
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let audio = EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "effect recovery fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        };
        (output, backend, audio)
    };
    let (mut old_output, mut old_backend, mut old_audio) = open();
    old_audio.control.command(PlaybackCommand::Play).unwrap();
    old_backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let request = || Request::DropBrowserDeviceOnArrangement {
        project_generation: 0,
        revision,
        source: hex_session::service::ArrangementDeviceSource::Catalog {
            class: NativeDeviceClass::Effect,
            type_id: DeviceTypeId::from_static("hex.eq"),
        },
        destination: ArrangementDeviceDestination::ExistingTrack {
            track: target,
            instrument: None,
        },
        new_track_gain: None,
        control: None,
    };
    let recovery = editor.update(cx, |v, _| {
        v.service = service;
        v.state = Some(ready);
        v.project_generation = 0;
        v.audio = Some(old_audio);
        if edit != EditFixture::InFlightTimeDuplicate {
            v.audio_status()
                .unwrap()
                .render_fault
                .store(true, std::sync::atomic::Ordering::Release);
            v.device_panel.degraded_plugins = crate::editor_backend::DegradedDevices::new(vec![2]);
        }
        if let Some((_, path)) = &sample {
            let start = 24_000;
            let (destination, import) = if edit == EditFixture::NewTrackSample {
                let before_track = Some(other);
                (
                    BrowserDropDestination::NewTrack {
                        before_track,
                        start,
                    },
                    Request::ImportToNewTrack {
                        path: path.clone(),
                        before_track,
                        start,
                    },
                )
            } else {
                (
                    BrowserDropDestination::ExistingTrack {
                        track: target,
                        start,
                    },
                    Request::ImportToTrackWithOverwrite {
                        path: path.clone(),
                        track: target,
                        start,
                    },
                )
            };
            v.settings.track_defaults.set_test_state(0.25, false, true);
            v.set_auto_warp_imports_for_test(edit == EditFixture::NewTrackSample);
            let drag = v
                .audio_file_drag_payload(path.clone(), "recovery".into(), None, Default::default())
                .unwrap();
            assert!(
                v.enqueue_sample_drop(import, &drag, destination),
                "{:?}",
                v.error
            );
            assert_eq!(v.sample_drop_target(), Some(destination));
            v.set_auto_warp_imports_for_test(false);
            v.settings.track_defaults.set_test_state(0.5, false, true);
        } else if matches!(
            edit,
            EditFixture::TimeDuplicate | EditFixture::InFlightTimeDuplicate
        ) {
            let range = hex_project::TimeRange::new(vec![target], 0, 96_000).unwrap();
            v.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
                anchor_track: Some(target),
                end_track: Some(target),
                anchor_frame: 0,
                end_frame: 96_000,
            });
            if edit == EditFixture::InFlightTimeDuplicate {
                // The session boundary has separately proved that this typed
                // terminal is emitted only for an uncommitted refused copy.
                v.fixture_submitted_time_duplicate(range);
                if outcome == EditRecovery::RetryTerminal {
                    v.mark_time_duplicate_recovery_started();
                }
                if outcome == EditRecovery::PendingTerminal {
                    assert!(v.enqueue(add_track("later edit")));
                }
                let mut refused = refusal_event.take().unwrap();
                refused.error = Some("native graph source is unavailable".into());
                refused.resident_edit_source_unavailable = Some(AudioSourceContext {
                    project_generation: 0,
                    editor_revision: if outcome == EditRecovery::UnrelatedTerminal {
                        revision + 1
                    } else {
                        revision
                    },
                });
                v.receive(refused);
                if matches!(
                    outcome,
                    EditRecovery::UnrelatedTerminal
                        | EditRecovery::RetryTerminal
                        | EditRecovery::PendingTerminal
                ) {
                    assert!(v.audio_pub.recovery.generation().is_none());
                    assert!(v.interaction.pending_time_range_move.is_none());
                    assert!(v.error.is_some());
                    return None;
                }
                assert!(v.status.contains("restarting audio"));
                assert!(v.error.is_none());
            } else {
                v.start_time_duplicate(range, 0);
            }
            assert!(v.interaction.pending_time_range_move.is_some());
        } else if let Some(region) = expected_loop {
            if edit == EditFixture::LoopToggle {
                v.toggle_loop();
            } else {
                v.submit_selection_loop_preview(region, false);
            }
            assert_eq!(v.pending_loop_region(), Some(region));
            assert!(
                v.audio_pub.recovery.generation().is_some(),
                "loop must wait for fresh audio"
            );
            assert_eq!(v.worker_requests_pending, 1, "only restart is queued");
            assert!(
                v.audio_pub.deferred_play.is_some(),
                "playing intent must survive recovery"
            );
            v.toggle_loop();
            v.submit_selection_loop_preview(
                hex_project::LoopRegion::new(0, 2048, true).unwrap(),
                false,
            );
            assert_eq!(
                v.pending_loop_region(),
                Some(region),
                "repeats preserve the original loop"
            );
            assert_eq!(v.worker_requests_pending, 1, "repeats do not queue edits");
        } else {
            v.insert_builtin_arrangement_device(
                AudioSourceContext {
                    project_generation: 0,
                    editor_revision: revision,
                },
                NativeDeviceClass::Effect,
                DeviceTypeId::from_static("hex.eq"),
                ArrangementDeviceDestination::ExistingTrack {
                    track: target,
                    instrument: None,
                },
                None,
            );
            assert!(
                v.device_panel.pending_plugin_effect.is_some(),
                "{:?}",
                v.error
            );
        }
        let generation = v
            .audio_pub
            .recovery
            .generation()
            .expect("graph edit starts audio recovery");
        assert_eq!(v.audio_pub.recovery.position(), Some(64));
        assert!(v.audio_pub.deferred_play.is_some());
        assert!(!v.enqueue_device_barrier(request()), "one deferred effect");
        assert_eq!(v.worker_requests_pending, 1, "only restart is admitted");
        v.selected_track = Some(other);
        Some(generation)
    });
    let Some(recovery) = recovery else {
        assert!(restarted.try_recv().is_err());
        editor.update(cx, |v, _| {
            if let Some(mut audio) = v.audio.take() {
                audio.control.close();
            }
            v.service
                .shutdown(std::time::Duration::from_secs(2))
                .unwrap();
        });
        drop(old_backend);
        old_output.publication.close();
        return;
    };
    assert_eq!(
        restarted
            .recv_timeout(std::time::Duration::from_millis(500))
            .unwrap(),
        (0, 1)
    );
    drop(old_backend);
    old_output.publication.close();
    drop(old_output);

    editor.update(cx, |v, _| {
        let restart = next(&v.service);
        assert_eq!(restart.state.revision, revision);
        v.receive(restart);
        assert!(v.service.try_event().is_err());
        if outcome == EditRecovery::ProjectChanged {
            // Simulate an intervening worker-side project revision change during
            // recovery; UI-side graph edits are intentionally rejected while a
            // deferred recovery edit is already pending.
            v.service.submit(add_track("intervening edit")).unwrap();
            let changed = next(&v.service);
            assert_eq!(changed.state.revision, revision + 1);
            v.receive(changed);
        }
        if outcome == EditRecovery::SelectionChanged {
            v.advance_selection_intent();
        }
        if outcome == EditRecovery::Failed {
            v.fail_audio_recovery("fixture audio recovery failed");
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            if edit == EditFixture::Effect {
                assert!(v.device_panel.pending_plugin_effect.is_none());
                assert!(v.device_panel.failed_plugin_proposal.is_some());
            }
            assert!(v.browser.pending_sample_drop.is_none());
            assert!(v.interaction.pending_time_range_move.is_none());
            assert!(v.pending_loop_region().is_none());
            assert!(v.service.try_event().is_err());
            assert_eq!(v.state.as_ref().unwrap().revision, revision);
        }
    });
    if outcome == EditRecovery::Failed {
        return;
    }

    let (mut fresh_output, mut fresh_backend, fresh_audio) = open();
    editor.update(cx, |v, _| {
        // Model the matched Opened event, including consumption of its request.
        assert_eq!(v.audio_pub.pending_restart_request.take(), Some((0, 1)));
        v.audio = Some(fresh_audio);
        // Opening a new output clears observations belonging to the old one.
        v.device_panel.degraded_plugins = Default::default();
        let current_revision = v.state.as_ref().map(|s| s.revision);
        v.audio_pub.applied_project_revision = current_revision;
        // Any offline edit received while audio was closed queued a local
        // candidate; this fixture models the restored graph already installed
        // at that same revision, so retire the redundant candidate on control.
        if let Some(pending) = v.audio_pub.pending_playback.take() {
            assert_eq!(Some(pending.project_revision), current_revision);
        }
        assert!(v.audio_pub.recovery.opened(recovery));
        assert!(
            !v.finish_audio_recovery_tick(),
            "an open output is not a restored graph"
        );
        assert!(v.service.try_event().is_err());
        assert!(v.audio_pub.recovery.restored(recovery));
        assert!(
            !v.finish_audio_recovery_tick(),
            "cursor seek must reach the callback"
        );
        if outcome == EditRecovery::ProjectEditPending {
            v.service.submit(add_track("intervening edit")).unwrap();
            v.worker_requests_pending += 1;
            assert!(v.edit_pending());
        }
    });
    fresh_backend.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(cx, |v, _| {
        assert!(v.finish_audio_recovery_tick());
        assert!(v.audio_pub.recovery.deferred_edit.is_none());
        assert!(!v.finish_audio_recovery_tick());
        if outcome == EditRecovery::SelectionChanged {
            assert!(v.interaction.pending_time_range_move.is_none());
            assert!(v.service.try_event().is_err());
            assert!(
                v.error
                    .as_deref()
                    .unwrap()
                    .contains("time selection changed")
            );
            return;
        }
        if outcome == EditRecovery::ProjectChanged {
            assert!(v.service.try_event().is_err());
            if edit == EditFixture::Effect {
                assert!(v.device_panel.pending_plugin_effect.is_none());
                assert!(v.device_panel.failed_plugin_proposal.is_some());
            }
            assert!(v.browser.pending_sample_drop.is_none());
            assert!(v.interaction.pending_time_range_move.is_none());
            assert!(v.pending_loop_region().is_none());
            assert!(
                v.error
                    .as_deref()
                    .unwrap()
                    .contains("project changed during audio recovery")
            );
            return;
        }
        if outcome == EditRecovery::ProjectEditPending {
            assert!(v.browser.pending_sample_drop.is_none());
            assert!(v.interaction.pending_time_range_move.is_none());
            assert_eq!(v.worker_requests_pending, 1, "only the intervening edit");
            assert!(v.error.as_deref().unwrap().contains("project work pending"));
            let changed = next(&v.service);
            assert_eq!(changed.state.revision, revision + 1);
            assert!(
                changed
                    .state
                    .project
                    .track(target)
                    .unwrap()
                    .clips()
                    .is_empty()
            );
            v.receive(changed);
            assert!(v.service.try_event().is_err());
            return;
        }
        assert_eq!(v.worker_requests_pending, 1, "{:?}", v.error);
        let added = next(&v.service);
        assert_eq!(added.state.revision, revision + 1);
        let project = &added.state.project;
        match edit {
            EditFixture::TimeDuplicate | EditFixture::InFlightTimeDuplicate => {
                assert_eq!(project.track(target).unwrap().midi_clips().len(), 2);
            }
            EditFixture::Effect => {
                let devices = project.track(target).unwrap().devices();
                assert_eq!(devices.len(), 1);
                assert_eq!(
                    devices[0].state().type_id(),
                    DeviceTypeId::from_static("hex.eq")
                );
                assert!(project.track(other).unwrap().devices().is_empty());
            }
            EditFixture::ExistingTrackSample => {
                assert_eq!(project.tracks().len(), 2);
                let [clip] = project.track(target).unwrap().clips() else {
                    panic!("one sample on the captured track");
                };
                assert_eq!(clip.start(), 24_000);
                assert!(project.track(other).unwrap().clips().is_empty());
            }
            EditFixture::NewTrackSample => {
                let [first, inserted, last] = project.tracks() else {
                    panic!("one inserted track");
                };
                assert_eq!((first.id(), last.id()), (target, other));
                assert_eq!(inserted.gain(), 0.25);
                let [clip] = inserted.clips() else {
                    panic!("one sample on the inserted track");
                };
                assert_eq!(clip.start(), 24_000);
                assert!(
                    clip.audio_edit().is_some(),
                    "capture auto-warp before recovery"
                );
            }
            EditFixture::LoopToggle | EditFixture::LoopRange => {
                assert_eq!(project.loop_region(), expected_loop);
                assert_eq!(
                    v.pending_loop_region(),
                    expected_loop,
                    "preview waits for the loop terminal"
                );
                assert!(
                    !v.tick_deferred_play(),
                    "resume waits for the loop terminal"
                );
            }
        }
        if sample.is_some() {
            assert!(
                v.browser.pending_sample_drop.is_some(),
                "preview waits for its terminal"
            );
        }
        v.receive(added);
        assert!(v.browser.pending_sample_drop.is_none());
        assert!(v.pending_loop_region().is_none());
        assert!(v.service.try_event().is_err(), "no repeated insertion");
        if matches!(
            edit,
            EditFixture::TimeDuplicate | EditFixture::InFlightTimeDuplicate
        ) {
            v.service.submit(Request::Undo).unwrap();
            let undone = next(&v.service);
            assert_eq!(undone.state.revision, revision + 2);
            assert_eq!(
                undone
                    .state
                    .project
                    .track(target)
                    .unwrap()
                    .midi_clips()
                    .len(),
                1
            );
        }
    });
    editor.update(cx, |v, _| assert!(v.retire_audio_preserving_gain_take()));
    drop(fresh_backend);
    fresh_output.publication.close();
}

// An already-open actual worker endpoint, without a second lifecycle implementation. The native
// desktop tests own reopen/teardown; this fixture exercises UI recovery through the real Service
// seek worker, ordinary resource book, callback and protected scalar observation channel.
#[derive(Default)]
struct SeekFaults {
    remaining_advances: AtomicUsize,
    fail: AtomicBool,
    foreign_acceptance: AtomicBool,
}

struct Sink {
    output: hex_audio::WorkerPreparedOutput,
    events: SyncSender<EditorAudioEvent>,
    audition_ready: bool,
    hold: Arc<AtomicBool>,
    held: Arc<Mutex<Option<EditorAudioEvent>>>,
    publication_gate: Arc<Mutex<()>>,
    consume_next_inherited_candidate: Option<Arc<AtomicBool>>,
    observe_recording_source: Arc<AtomicBool>,
    reject_next_fresh: Arc<AtomicBool>,
    seek_faults: Arc<SeekFaults>,
    cancel_next_fresh: Arc<AtomicBool>,
    cancellation_done: Arc<AtomicBool>,
    section_wait_observed: Option<Arc<AtomicU64>>,
    section_fence: Option<(hex_audio::prepared::StoppedEditFence, Option<u64>)>,
    paused_monitor_enabled: bool,
    paused_monitor: Option<hex_engine::PausedMonitorStorageHold>,
}

/// Existing production-path test sink with neutral gates. Callers retain the
/// real resource reservation, output carriers and protected observation channel.
pub(in crate::editor) fn worker_fixture_sink(
    output: hex_audio::WorkerPreparedOutput,
    events: SyncSender<EditorAudioEvent>,
    audition_ready: bool,
    publication_gate: Arc<Mutex<()>>,
    consume_next_inherited_candidate: Arc<AtomicBool>,
    section_wait_observed: Option<Arc<AtomicU64>>,
    paused_monitor_enabled: bool,
) -> (Box<dyn WorkerAudioSink>, Arc<AtomicBool>) {
    let observe_recording_source = Arc::new(AtomicBool::new(false));
    (
        Box::new(Sink {
            output,
            events,
            audition_ready,
            observe_recording_source: observe_recording_source.clone(),
            hold: Arc::new(AtomicBool::new(false)),
            held: Arc::new(Mutex::new(None)),
            publication_gate,
            consume_next_inherited_candidate: Some(consume_next_inherited_candidate),
            reject_next_fresh: Arc::new(AtomicBool::new(false)),
            seek_faults: Arc::default(),
            cancel_next_fresh: Arc::new(AtomicBool::new(false)),
            cancellation_done: Arc::new(AtomicBool::new(false)),
            section_wait_observed,
            section_fence: None,
            paused_monitor_enabled,
            paused_monitor: None,
        }),
        observe_recording_source,
    )
}

#[gpui::test]
fn restart_uses_fault_cursor_instead_of_rewound_transport(cx: &mut gpui::TestAppContext) {
    restart_from_fault(cx, false);
}

#[gpui::test]
fn restart_respects_unconsumed_seek_and_stop_after_fault(cx: &mut gpui::TestAppContext) {
    restart_from_fault(cx, true);
}

fn restart_from_fault(cx: &mut gpui::TestAppContext, stop: bool) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
    output
        .publication
        .control()
        .unwrap()
        .publish(playback)
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.command(PlaybackCommand::Play).unwrap();
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    backend.report_render_error().unwrap();
    let status = client.status().unwrap();
    assert_eq!(status.position.load(Acquire), 0);
    assert_eq!(status.recovery_position(), 64);

    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "recovery fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        if stop {
            let ticket = view
                .audio
                .as_mut()
                .unwrap()
                .control
                .command_with_ticket(PlaybackCommand::Seek(37))
                .unwrap();
            view.audio_pub.pending_seek_ticket = Some(ticket);
            view.recover_audio();
            assert!(view.audio.is_some());
            assert_eq!(
                view.error.as_deref(),
                Some("seek pending · wait for audio or press stop before restarting")
            );
            view.stop();
        }
        view.recover_audio();
        assert_eq!(view.audio_pub.offline_cursor, if stop { 0 } else { 64 });
    });
    drop(backend);
    output.publication.close();
}
#[gpui::test]
fn stop_restarts_audio_from_zero_when_a_vst3_worker_is_degraded(cx: &mut gpui::TestAppContext) {
    degraded_worker_recovers(cx, true, None);
}

#[gpui::test]
fn play_recovers_a_faulted_output_with_a_degraded_worker(cx: &mut gpui::TestAppContext) {
    degraded_worker_recovers(cx, false, None);
}

#[gpui::test]
fn explicit_play_from_recovers_degraded_vst3_at_the_requested_frame(cx: &mut gpui::TestAppContext) {
    degraded_worker_recovers(cx, false, Some(PlaybackCommand::PlayFrom(18_000)));
}

#[gpui::test]
fn explicit_no_chase_recovery_retains_the_exact_deferred_action(cx: &mut gpui::TestAppContext) {
    degraded_worker_recovers(
        cx,
        false,
        Some(PlaybackCommand::PlayFromWithNoteChase {
            frame: 18_000,
            note_chase: hex_engine::NoteChase::Off,
            fade: hex_engine::PlaybackStartFade::Audition,
        }),
    );
}

fn degraded_worker_recovers(
    cx: &mut gpui::TestAppContext,
    stop_first: bool,
    explicit_command: Option<PlaybackCommand>,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
    output
        .publication
        .control()
        .unwrap()
        .publish(playback)
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.command(PlaybackCommand::Play).unwrap();
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    assert_eq!(client.status().unwrap().position.load(Acquire), 64);
    if !stop_first {
        client.stop();
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    client.status().unwrap().device_fault.store(true, Release);

    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "degraded vst3 fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.device_panel.degraded_plugins = crate::editor_backend::DegradedDevices::new(vec![2]);
        if stop_first {
            view.stop();
            assert!(view.audio_pub.deferred_play.is_none());
        }
        if let Some(command) = explicit_command {
            view.queue_audio_command(command);
            assert_eq!(
                view.audio_pub.deferred_play,
                Some((
                    hex_engine::playback::PlaybackAction::Transport(
                        explicit_command
                            .filter(|command| matches!(
                                command,
                                PlaybackCommand::PlayFromWithNoteChase { .. }
                            ))
                            .unwrap_or(PlaybackCommand::Play)
                    ),
                    None,
                    view.project_generation
                ))
            );
            assert!(!view.tick_deferred_play());
        } else {
            view.settings.playback.loading = false;
            view.toggle_play();
            assert!(view.settings.playback.pending.is_some());
        }
        assert!(view.audio.is_none());
        assert!(view.audio_pub.pending_restart_request.is_some());
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        let frame = match explicit_command {
            Some(
                PlaybackCommand::PlayFrom(frame)
                | PlaybackCommand::PlayFromWithNoteChase { frame, .. },
            ) => frame,
            _ => 0,
        };
        assert_eq!(view.audio_pub.recovery.position(), Some(frame));
        view.stop();
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.settings.playback.pending.is_none());
    });
    drop(backend);
    output.publication.close();
}

#[gpui::test]
fn play_after_pause_keeps_the_applied_output_when_a_vst3_is_degraded(
    cx: &mut gpui::TestAppContext,
) {
    play_on_degraded_output(cx, None);
}

#[gpui::test]
fn explicit_play_from_keeps_the_requested_cursor_when_a_vst3_is_degraded(
    cx: &mut gpui::TestAppContext,
) {
    play_on_degraded_output(cx, Some(18_000));
}

fn play_on_degraded_output(cx: &mut gpui::TestAppContext, explicit_frame: Option<u64>) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let source = hex_engine::Audio::new(48_000, vec![[0.25; 2]; 20_000]).unwrap();
    let clip = hex_engine::Clip::new(source, 0, 20_000, false).unwrap();
    let track = hex_engine::Track::new(vec![clip], 1.0, false).unwrap();
    let playback = Playback::new(hex_engine::Project::new(48_000, vec![track]).unwrap());
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let (canonical_state, project_generation, editor_revision) = editor.update(cx, |view, _| {
        let initial = next_service_event(&view.service).state;
        let rev = initial.revision;
        let generation = view.project_generation;
        view.state = Some(Arc::clone(&initial));
        (initial, generation, rev)
    });
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    let revision = control
        .publish_with_admission_and_source_on_control(
            playback,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.bind_resident_transport(project_generation);
    let identity = client.output_identity().unwrap();
    client.command(PlaybackCommand::Play).unwrap();
    let mut frames = [[0.0; 2]; 64];
    backend.render(&mut frames).unwrap();

    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "degraded vst3 fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        let state = Arc::clone(&canonical_state);
        view.audio_pub.applied_project_revision = Some(state.revision);
        view.audio_pub.audible_playback = Some(super::super::PlaybackCandidate {
            clip_preview_identity: None,
            worker_requires_preroll: Some(false),
            observation: None,
            audio_revision: revision,
            project_generation: view.project_generation,
            state,
            prepared_revision: None,
            seek_request_id: None,
            device_preview_identity: None,
            tuning_preview_identity: None,
        });
        view.device_panel.degraded_plugins = crate::editor_backend::DegradedDevices::new(vec![2]);
        view.settings.playback.loading = false;
        view.toggle_play();
        backend.render(&mut frames).unwrap();
        backend.render(&mut frames).unwrap();
        assert!(!view.audio_status().unwrap().playing.load(Acquire));

        if let Some(frame) = explicit_frame {
            view.queue_audio_command(PlaybackCommand::PlayFrom(frame));
        } else {
            view.toggle_play();
        }
        assert!(view.audio_pub.pending_restart_request.is_none());
        assert!(view.audio_pub.deferred_play.is_none());
        assert_eq!(
            view.audio.as_ref().unwrap().control.output_identity(),
            Some(identity)
        );
        backend.render(&mut frames).unwrap();
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(Acquire));
        assert_eq!(status.applied_revision.load(Acquire), revision);
        assert_eq!(
            status.position.load(Acquire),
            explicit_frame.unwrap_or(0) + 64
        );
        assert!(frames.iter().any(|frame| *frame != [0.0; 2]));
    });
    drop(backend);
    output.publication.close();
}

#[gpui::test]
fn restart_keeps_vst3_capture_open_until_worker_releases_the_output(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let identity = client.output_identity().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        project_with_main_vst3(),
        Arc::default(),
    );
    editor.update(cx, |view, cx| {
        let (sender, receiver) = sync_channel(1);
        view.audio_pub.audio_events = receiver;
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "restart fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.recover_audio_at(120);
        assert!(view.audio_pub.pending_restart_request.is_some());
        assert!(
            !backend.shutdown_requested(),
            "worker still needs to capture plug-in state"
        );
        let (project_generation, request) = view.audio_pub.pending_restart_request.unwrap();
        sender
            .send(EditorAudioEvent::Unavailable {
                project_generation,
                restart_request: Some(request),
                error: "plug-in capture refused".into(),
            })
            .unwrap();
        assert!(view.poll_editor_audio_events(cx));
        assert!(view.audio_pub.pending_restart_request.is_none());
        assert!(view.audio_pub.recovery.generation().is_none());
        assert!(
            !backend.shutdown_requested(),
            "refusal must keep the original client"
        );
        view.recover_audio_at(120);
        assert!(view.audio_pub.pending_restart_request.is_some());
        output.publication.close();
        assert!(view.audio_output_closed());
        assert!(!view.finish_audio_recovery_tick());
        assert!(view.audio_pub.pending_restart_request.is_some());
        sender
            .send(EditorAudioEvent::OutputReleased {
                project_generation: view.project_generation,
                old_output_identity: identity,
            })
            .unwrap();
        assert!(view.poll_editor_audio_events(cx));
        assert!(backend.shutdown_requested());
        assert!(view.audio.is_none());
        assert!(
            !view.finish_audio_recovery_tick(),
            "await the replacement output"
        );
        assert_eq!(view.audio_pub.recovery.position(), Some(120));
    });
    drop(backend);
    output.publication.close();
}

/// Pulse #16959: the worker closed the output, and the project could neither
/// play nor save until Hex was killed.
#[gpui::test]
fn a_lost_output_restarts_audio_and_drops_its_pending_restore(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let identity = client.output_identity().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    editor.update(cx, |view, cx| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "lost fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.audio_events = receiver;
        assert!(!view.audio_output_closed());
        output.publication.close();
        assert!(view.audio_output_closed());
        // Neither the seek nor the restore can complete on a closed output.
        view.audio_pub.pending_seek_ticket = Some(7);
        assert!(view.seek_pending());
        view.audio_pub.stopped_playback_restore =
            Some(crate::editor::audio_admission::StoppedPlaybackRestore::Published(9));
        sender
            .send(EditorAudioEvent::OutputLost {
                output_identity: identity,
            })
            .unwrap();
        assert!(view.poll_editor_audio_events(cx));
        assert!(view.follow_output_route());
        assert!(view.audio_pub.pending_restart_request.is_some());
        assert_eq!(
            view.status.to_string(),
            "audio stopped responding · reopening"
        );
        assert!(view.audio_pub.stopped_playback_restore.is_none());
    });
    drop(backend);
}

#[gpui::test]
fn a_changed_output_route_restarts_audio_once_its_guards_allow(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let identity = client.output_identity().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "route fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        // A notice for an output that is no longer current is dropped.
        view.audio_pub.route_follow = Some(identity + 1);
        assert!(!view.follow_output_route());
        assert_eq!(view.audio_pub.route_follow, None);
        // An open dialog defers the move without reporting an error.
        let error = view.error.clone();
        view.audio_pub.route_follow = Some(identity);
        view.persistence.save_dialog_open = true;
        assert!(!view.follow_output_route());
        assert_eq!(view.audio_pub.route_follow, Some(identity));
        assert_eq!(view.error, error);
        assert!(view.audio_pub.pending_recovery_generation.is_none());
        // Once allowed, the move uses the restart-audio recovery exactly once.
        view.persistence.save_dialog_open = false;
        assert!(view.follow_output_route());
        assert_eq!(view.audio_pub.route_follow, None);
        assert!(view.audio_pub.pending_recovery_generation.is_some());
        assert!(view.audio_pub.pending_restart_request.is_some());
        assert_eq!(view.status.to_string(), "audio output changed · reopening");
        assert!(!view.follow_output_route());
    });
    drop(backend);
    output.publication.close();
}

// The editor receives the same callback outcome as an ordinary device
// insertion. Do not treat successful publication as a successful install.
#[derive(Debug)]
struct FixtureInsertReceipt {
    submission: hex_session::service::ResidentGraphSubmission,
    receipt: hex_audio::prepared::CancellablePublicationReceipt,
}

impl hex_session::service::DeviceInsertAudioReceipt for FixtureInsertReceipt {
    fn submission(&self) -> hex_session::service::ResidentGraphSubmission {
        self.submission
    }

    fn state(&self) -> hex_session::service::DeviceInsertAudioState {
        use hex_audio::prepared::PublicationReceiptState as Receipt;
        use hex_session::service::DeviceInsertAudioState as State;
        match self.receipt.state() {
            Receipt::Pending => State::Pending,
            Receipt::Applying => State::Applying,
            Receipt::Installed => State::Installed,
            Receipt::Cancelled => State::Cancelled,
            Receipt::Expired => State::Expired,
            Receipt::Refused(reason) => State::Refused(reason),
            Receipt::OutputClosed => State::OutputClosed,
        }
    }

    fn cancel(&self) -> bool {
        self.receipt.cancel() == hex_audio::prepared::FreshRuntimeCancellationResult::Cancelled
    }
}

impl WorkerAudioSink for Sink {
    fn bound_recording_active(&mut self) -> bool {
        self.output
            .publication
            .control()
            .is_some_and(|control| control.status.bound_recording_active())
    }

    fn publish_resident_transition(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        if request.playback.contains_streamed_sources()
            || (request.inputs.device_insert_control.is_some() && !self.confirms_device_inserts())
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback: request.playback,
                error: "fixture requires resident playback and an enabled insert receipt".into(),
            }));
        }
        self.publish_resident(request, admit)
    }

    fn confirms_device_inserts(&self) -> bool {
        self.observe_recording_source.load(Acquire)
    }

    fn device_insert_receipt(
        &mut self,
        submission: hex_session::service::ResidentGraphSubmission,
    ) -> Option<Box<dyn hex_session::service::DeviceInsertAudioReceipt>> {
        let control = self.output.publication.control()?;
        let receipt = control.fresh_runtime_receipt(submission.audio_revision)?;
        assert_eq!(submission.output_identity, receipt.output_identity());
        Some(Box::new(FixtureInsertReceipt {
            submission,
            receipt,
        }))
    }
    fn resident_runtime_loop(
        &mut self,
        _: hex_engine::AudioSourceContext,
    ) -> Result<Option<hex_session::service::ResidentRuntimeLoop>, String> {
        if !self.observe_recording_source.load(Acquire) {
            return Ok(None);
        }
        // This fixture opts in only with a canonical ordinary graph, never a
        // preview or a transient section. Read the actual installed revision.
        let control = self.output.publication.control().unwrap();
        Ok(control.status.recording_source().map(|source| {
            hex_session::service::ResidentRuntimeLoop {
                output_identity: source.output_identity,
                audio_revision: source.audio_revision,
                source_context: Some(source.context),
                source_origin: hex_session::service::ResidentSourceOrigin::CanonicalCandidate,
                section_loop: None,
            }
        }))
    }
    fn device_automation_source(
        &mut self,
        context: hex_engine::AudioSourceContext,
        target: hex_session::service::DeviceCaptureTarget,
        submission: Option<hex_session::service::ResidentGraphSubmission>,
    ) -> Result<Option<hex_session::service::DeviceAutomationSource>, String> {
        let control = self
            .output
            .publication
            .control()
            .ok_or("fixture output closed")?;
        let status = &control.status;
        let Some(source) = status.recording_source() else {
            return Ok(None);
        };
        let expected = hex_session::service::ResidentGraphSubmission {
            context,
            audio_revision: source.audio_revision,
            output_identity: source.output_identity,
        };
        if !matches!(target, hex_session::service::DeviceCaptureTarget::Native(_))
            || source.context != context
            || submission != Some(expected)
            || !status.playing.load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(None);
        }
        Ok(Some(hex_session::service::DeviceAutomationSource {
            target,
            sample_rate: 48_000,
            output_identity: source.output_identity,
            audio_revision: source.audio_revision,
            transport_epoch: status
                .transport_epoch
                .load(std::sync::atomic::Ordering::Acquire),
            section_loop: None,
        }))
    }

    fn begin_section_edit(
        &mut self,
        context: hex_engine::AudioSourceContext,
        _: bool,
    ) -> Result<(), String> {
        self.poll();
        if self.section_wait_observed.is_none() || self.section_fence.is_some() {
            return Err("fixture section fence unavailable".into());
        }
        let control = self
            .output
            .publication
            .control()
            .ok_or("fixture output closed")?;
        let source = control
            .status
            .recording_source()
            .filter(|source| source.context == context)
            .ok_or("fixture source changed")?;
        let fence = control
            .request_live_arrangement_edit_fence(context.project_generation, source.audio_revision)
            .map_err(str::to_owned)?;
        self.section_fence = Some((fence, None));
        Ok(())
    }
    fn section_edit_ready(
        &mut self,
    ) -> Option<Result<hex_session::service::ArrangementEditPosition, String>> {
        let (fence, _) = self.section_fence?;
        let control = self.output.publication.control()?;
        match control.stopped_edit_fence_state(fence) {
            hex_audio::prepared::StoppedEditFenceState::Pending => None,
            hex_audio::prepared::StoppedEditFenceState::Refused => {
                Some(Err("fixture section fence refused".into()))
            }
            hex_audio::prepared::StoppedEditFenceState::Ready => Some(
                control
                    .arrangement_edit_position(fence)
                    .zip(control.arrangement_edit_playing(fence))
                    .ok_or_else(|| "fixture position unavailable".to_string())
                    .and_then(|(frame, playing)| {
                        hex_session::service::ArrangementEditPosition::from_frames(
                            frame,
                            playing,
                            control.arrangement_edit_section_loop(fence),
                        )
                    }),
            ),
        }
    }
    fn cancel_section_edit(&mut self) {
        if self
            .section_fence
            .is_some_and(|(_, revision)| revision.is_some())
        {
            return;
        }
        if let Some((fence, None)) = self.section_fence.take()
            && let Some(control) = self.output.publication.control()
        {
            control.release_stopped_edit_fence(fence);
        }
    }
    fn resident_publication_readiness(
        &mut self,
    ) -> hex_session::service::ResidentPublicationReadiness {
        use hex_session::service::ResidentPublicationReadiness;
        if !self.audition_ready
            && !self.paused_monitor_enabled
            && self.section_wait_observed.is_none()
        {
            return ResidentPublicationReadiness::NoOutput;
        }
        let Some(control) = self.output.publication.control() else {
            return ResidentPublicationReadiness::NoOutput;
        };
        let Some(output_identity) = control.output_identity() else {
            return ResidentPublicationReadiness::NoOutput;
        };
        // Record the exact submission seen by the worker while the callback
        // is held. The section history fixture uses this to drive the next block.
        if let Some(observed) = &self.section_wait_observed
            && let Some((_, Some(revision))) = self.section_fence
            && control.status.publication_in_flight()
        {
            observed.store(revision, Release);
        }
        if self.paused_monitor_enabled
            && let Some(source) = control.status.recording_source()
        {
            return ResidentPublicationReadiness::Applied {
                submission: hex_session::service::ResidentRuntimeLoop {
                    output_identity,
                    audio_revision: source.audio_revision,
                    source_context: Some(source.context),
                    source_origin: hex_session::service::ResidentSourceOrigin::Unknown,
                    section_loop: None,
                },
                publication_in_flight: control.status.publication_in_flight(),
            };
        }
        ResidentPublicationReadiness::Idle {
            output_identity,
            applied_revision: control.status.applied_revision.load(Acquire),
            publication_in_flight: control.status.publication_in_flight(),
        }
    }
    fn resident_publication_enabled(&self) -> bool {
        true
    }
    fn resident_admission(&self) -> [DeviceResourceAdmission<'_>; 3] {
        let monitor_view = DeviceResourceAdmission::default();
        [
            self.output
                .publication
                .device_resource_admission_on_control()
                .unwrap(),
            self.paused_monitor
                .as_ref()
                .map_or(monitor_view, |hold| monitor_view.with_paused_monitor(hold)),
            DeviceResourceAdmission::default(),
        ]
    }
    fn prepare_paused_input_monitor(
        &mut self,
        request: hex_session::service::PausedInputMonitorRequest,
        revision: &Arc<hex_engine::PreparedRevision>,
        resources: &hex_engine::native_device_resources::PreparedDeviceResources,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<hex_engine::PausedTrackMonitor, String> {
        if !self.paused_monitor_enabled || self.paused_monitor.is_some() {
            return Err("fixture paused monitor unavailable".into());
        }
        let (monitor, hold) = hex_engine::PausedTrackMonitor::prepare_admitted_resident_on_control(
            Arc::clone(revision),
            resources,
            request.track,
            4096,
            |view| {
                let [current, retired, pending] = self.resident_admission();
                admit(&[current, retired, pending, view])
            },
        )
        .map_err(|error| format!("{error:?}"))?;
        self.paused_monitor = Some(hold);
        Ok(monitor)
    }
    fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
        Ok(48_000)
    }
    fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
    fn poll(&mut self) {
        if self
            .paused_monitor
            .as_ref()
            .is_some_and(|hold| hold.released_on_control())
        {
            self.paused_monitor = None;
        }
        let control = self.output.publication.control().unwrap();
        control.reclaim();
        if let Some((fence, Some(revision))) = self.section_fence
            && (control.status.applied_revision.load(Acquire) == revision
                || control
                    .status
                    .rejected_revision()
                    .is_some_and(|(rejected, _)| rejected == revision))
        {
            control.release_stopped_edit_fence(fence);
            self.section_fence = None;
        }
    }
    fn close(&mut self) {
        self.output.publication.close();
    }
    fn publish_resident(
        &mut self,
        request: hex_session::service::ResidentPublicationRequest<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<ResidentPublicationAcceptance, Box<ResidentPublicationRefusal>> {
        drop(
            self.publication_gate
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let hex_session::service::ResidentPublicationRequest {
            mut playback,
            resources,
            observation,
            metadata,
            policy,
            inputs,
            ..
        } = request;
        if let ResidentPublicationPolicy::FreshIfUnchanged(fence) = policy
            && self.seek_faults.foreign_acceptance.swap(false, AcqRel)
        {
            return Ok(ResidentPublicationAcceptance::Submitted {
                output_identity: fence.output_identity.checked_add(1).unwrap(),
                audio_revision: fence.active_audio_revision.checked_add(1).unwrap(),
            });
        }
        if matches!(policy, ResidentPublicationPolicy::FreshIfUnchanged(_))
            && self.seek_faults.fail.swap(false, AcqRel)
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "fixture recovery preparation failed".into(),
            }));
        }
        if matches!(policy, ResidentPublicationPolicy::FreshIfUnchanged(_))
            && self
                .seek_faults
                .remaining_advances
                .fetch_update(AcqRel, Acquire, |remaining| remaining.checked_sub(1))
                .is_ok()
        {
            // The output finishes a same-project restoration after the UI captured
            // its seek fence. Publish a real successor and let the callback apply it.
            let replacement = Playback::try_from_prepared_with_device_resources(
                Arc::clone(playback.prepared_revision().unwrap()),
                resources.unwrap(),
            )
            .unwrap();
            let replacement_observation =
                Arc::new(replacement.prepare_observation_on_control().unwrap());
            let mut replacement_metadata = metadata;
            replacement_metadata.seek_request = None;
            let ResidentPublicationAcceptance::Submitted { audio_revision, .. } = self
                .publish_resident(
                    hex_session::service::ResidentPublicationRequest {
                        playback: replacement,
                        resources,
                        observation: replacement_observation,
                        metadata: replacement_metadata,
                        policy: ResidentPublicationPolicy::InstallFreshRuntime,
                        metadata_limit: 0,
                        inputs: Default::default(),
                    },
                    admit,
                )
                .unwrap()
            else {
                panic!("successor must be submitted");
            };
            let deadline = crate::test_wait::hang_deadline();
            while self
                .output
                .publication
                .control()
                .unwrap()
                .status
                .applied_revision
                .load(Acquire)
                != audio_revision
            {
                assert!(Instant::now() < deadline, "successor did not apply");
                std::thread::yield_now();
            }
        }
        if matches!(policy, ResidentPublicationPolicy::InstallFreshRuntime)
            && self.reject_next_fresh.swap(false, AcqRel)
        {
            return Err(Box::new(ResidentPublicationRefusal {
                kind: hex_session::service::ResidentPublicationFailure::Other,
                playback,
                error: "fixture refused stopped restoration".into(),
            }));
        }
        let cancel_fresh = matches!(policy, ResidentPublicationPolicy::InstallFreshRuntime)
            && self.cancel_next_fresh.swap(false, AcqRel);
        if matches!(policy, ResidentPublicationPolicy::InheritRuntime)
            && self
                .consume_next_inherited_candidate
                .as_ref()
                .is_some_and(|armed| armed.swap(false, AcqRel))
        {
            // A used candidate refuses ordinary inheritance on the actual
            // callback. Pause consumes the candidate without cancelling the
            // keyboard input shared with the worker's committed revision.
            playback.apply(PlaybackCommand::Pause);
        }
        let current = self.resident_runtime_loop(metadata.context).unwrap();
        let control = self.output.publication.control().unwrap();
        let output_identity = control.output_identity().unwrap();
        let mut insert_deadline = None;
        let policy = match policy {
            ResidentPublicationPolicy::DeviceInsert {
                predecessor: expected,
                confirmation: None,
                stopped_fence: None,
                preparation_deadline,
                ..
            } if current == Some(expected) => {
                insert_deadline = Some(preparation_deadline);
                PublicationPolicy::DeviceInsert {
                    predecessor: control.status.recording_source().unwrap(),
                    fence: control.capture_fresh_runtime_fence().unwrap(),
                }
            }
            ResidentPublicationPolicy::InheritRuntimeAt(expected) if current == Some(expected) => {
                PublicationPolicy::InheritRuntime
            }
            ResidentPublicationPolicy::InheritRuntime => PublicationPolicy::InheritRuntime,
            ResidentPublicationPolicy::InheritRuntimeAt(_)
            | ResidentPublicationPolicy::DeviceInsert { .. } => {
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: hex_session::service::ResidentPublicationFailure::Other,
                    playback,
                    error: "fixture cannot confirm the source of the live edit".into(),
                }));
            }
            ResidentPublicationPolicy::InstallFreshRuntime => {
                if cancel_fresh {
                    PublicationPolicy::InstallFreshRuntimeIfUnchanged(
                        control.capture_fresh_runtime_fence().unwrap(),
                    )
                } else {
                    PublicationPolicy::InstallFreshRuntime
                }
            }
            ResidentPublicationPolicy::RestorePluginState => {
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: hex_session::service::ResidentPublicationFailure::Other,
                    playback,
                    error: "fixture has no fresh native plugin restoration".into(),
                }));
            }
            ResidentPublicationPolicy::FreshIfUnchanged(expected)
            | ResidentPublicationPolicy::QuantizedSeekWhenReady {
                fence: expected, ..
            } => {
                let Some(actual) = control.capture_fresh_runtime_fence().filter(|actual| {
                    output_identity == expected.output_identity
                        && actual.expected_active_revision() == expected.active_audio_revision
                        && actual.route_state_generation() == expected.route_generation
                        && actual.admitted_command_ticket() == expected.admitted_command_ticket
                        && actual.output_fault_epoch() == expected.output_fault_epoch
                        && actual.consumed_stop_generation() == expected.consumed_stop_generation
                }) else {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "fixture fence changed".into(),
                    }));
                };
                match policy {
                    ResidentPublicationPolicy::QuantizedSeekWhenReady { quantization, .. } => {
                        PublicationPolicy::InstallQuantizedSeekWhenReady {
                            fence: actual,
                            quantization,
                        }
                    }
                    _ => PublicationPolicy::InstallFreshRuntimeIfUnchanged(actual),
                }
            }
            ResidentPublicationPolicy::ArrangementEdit => {
                let Some((fence, None)) = self.section_fence else {
                    return Err(Box::new(ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback,
                        error: "fixture arrangement fence unavailable".into(),
                    }));
                };
                if control.arrangement_edit_playing(fence) == Some(true) {
                    PublicationPolicy::InheritUnderArrangement(fence)
                } else {
                    PublicationPolicy::InstallUnderStoppedArrangement(fence)
                }
            }
            ResidentPublicationPolicy::ReplaceDocument { .. } => {
                return Err(Box::new(ResidentPublicationRefusal {
                    kind: hex_session::service::ResidentPublicationFailure::Other,
                    playback,
                    error: "fixture does not replace documents".into(),
                }));
            }
        };
        let revision = if let Some(deadline) = insert_deadline {
            control.publish_device_insert_with_receipt_on_control(
                playback,
                policy,
                metadata.context,
                deadline,
                |receipt| {
                    if let Some(operation) = inputs.device_insert_control {
                        operation.bind_device_insert_receipt(Box::new(FixtureInsertReceipt {
                            submission: hex_session::service::ResidentGraphSubmission {
                                context: metadata.context,
                                audio_revision: receipt.revision(),
                                output_identity,
                            },
                            receipt: receipt.clone(),
                        }));
                    }
                },
                |view| admit(&[view, DeviceResourceAdmission::default(), DeviceResourceAdmission::default()]),
            )
        } else if self.section_wait_observed.is_some() {
            control.publish_with_admission_and_source_on_control(
                playback,
                policy,
                metadata.context,
                |view| {
                    admit(&[
                        view,
                        DeviceResourceAdmission::default(),
                        DeviceResourceAdmission::default(),
                    ])
                },
            )
        } else {
            control.publish_with_admission_on_control(
                playback,
                policy,
                metadata.context.project_generation,
                |view| {
                    admit(&[
                        view,
                        DeviceResourceAdmission::default(),
                        DeviceResourceAdmission::default(),
                    ])
                },
            )
        }
        .map_err(|error| {
            Box::new(match error {
                AdmittedPublishError::Admission { reason, playback } => {
                    ResidentPublicationRefusal {
                        kind: hex_session::service::ResidentPublicationFailure::Other,
                        playback: *playback,
                        error: reason,
                    }
                }
                AdmittedPublishError::Publication(error) => {
                    let kind = match error.kind {
                        hex_audio::prepared::PublishErrorKind::NativeSourceUnavailable => {
                            hex_session::service::ResidentPublicationFailure::NativeSourceUnavailable
                        }
                        hex_audio::prepared::PublishErrorKind::Other
                        | hex_audio::prepared::PublishErrorKind::GraphPreparationBusy => {
                            hex_session::service::ResidentPublicationFailure::Other
                        }
                    };
                    ResidentPublicationRefusal {
                        kind,
                        playback: *error.playback,
                        error: error.reason.into(),
                    }
                }
            })
        })?;
        if let Some((_, submitted)) = self.section_fence.as_mut() {
            *submitted = Some(revision);
        }
        if cancel_fresh {
            assert_eq!(
                control.cancel_fresh_runtime_publication(revision),
                hex_audio::prepared::FreshRuntimeCancellationResult::Cancelled
            );
            self.cancellation_done.store(true, Release);
        }
        let event = EditorAudioEvent::Publication {
            context: metadata.context,
            output_identity,
            state: EditorPublicationState::ResidentSubmitted {
                audio_revision: revision,
                metadata: Box::new(metadata),
                observation,
            },
        };
        if self.hold.load(Acquire) {
            assert!(self.held.lock().unwrap().replace(event).is_none());
        } else {
            self.events.try_send(event).unwrap();
        }
        Ok(ResidentPublicationAcceptance::Submitted {
            output_identity,
            audio_revision: revision,
        })
    }
}

#[gpui::test]
fn seek_during_latency_rebuild_cancels_the_automatic_resume(cx: &mut gpui::TestAppContext) {
    let project = hex_project::Project::new(48_000).unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    editor.update(cx, |view, _| {
        view.audio_pub.latency_rebuild =
            Some(super::super::audio_admission::LatencyRebuild::Restoring {
                project: super::super::audio_admission::ProjectRevision {
                    generation: 0,
                    revision: 0,
                },
                output: 1,
                frame: 123,
                resume: true,
                runtime_audio: None,
                installed: false,
            });
        view.audio_pub.stopped_playback_restore =
            Some(super::super::audio_admission::StoppedPlaybackRestore::Preparing);
        view.request_seek(456);
        assert!(view.audio_pub.latency_rebuild.is_none());
        assert!(
            view.error
                .as_deref()
                .unwrap()
                .contains("wait before seeking")
        );
    });
}

#[gpui::test]
fn replaced_project_cannot_resume_an_older_latency_rebuild(cx: &mut gpui::TestAppContext) {
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        view.audio_pub.latency_rebuild =
            Some(super::super::audio_admission::LatencyRebuild::Restoring {
                project: super::super::audio_admission::ProjectRevision {
                    generation: 0,
                    revision: 0,
                },
                output: 1,
                frame: 123,
                resume: true,
                runtime_audio: None,
                installed: false,
            });
        view.project_generation = 1;
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_none());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
}

#[gpui::test]
fn failed_native_latency_restore_cannot_resume_the_old_audio(cx: &mut gpui::TestAppContext) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision, StoppedPlaybackRestore};
    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let client = output.take_client().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    editor.update(cx, |view, _| {
        let output = client.output_identity().unwrap();
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "latency restore fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        let revision = view.state.as_ref().unwrap().revision;
        view.audio_pub.applied_project_revision = Some(revision);
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Restoring {
            project: ProjectRevision {
                generation: view.project_generation,
                revision,
            },
            output,
            frame: 123,
            resume: true,
            runtime_audio: Some(1),
            installed: false,
        });
        view.audio_pub.stopped_playback_restore = Some(StoppedPlaybackRestore::Published(2));
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_some());
        // A failed publication clears its pending state. The old graph still
        // represents the canonical project revision, but cannot justify Play.
        view.audio_pub.stopped_playback_restore = None;
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_none());
        let mut pcm = [[0.0; 2]; 64];
        backend.render(&mut pcm).unwrap();
        let status = view.audio.as_ref().unwrap().status().unwrap();
        assert!(!status.playing.load(Acquire));
        assert_eq!(status.position.load(Acquire), 0);
        view.audio.take().unwrap().control.close();
    });
    backend.close();
}

#[gpui::test]
fn second_limiter_while_playing_applies_without_stopping(cx: &mut gpui::TestAppContext) {
    let files = super::super::test_environment::Environment::new().unwrap();
    let wav_path = files.root().join("latency-recovery.wav");
    let frames = 96_000_u32;
    let mut wav = Vec::with_capacity(44 + frames as usize * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + frames * 2).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&96_000_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(frames * 2).to_le_bytes());
    for _ in 0..frames {
        wav.extend_from_slice(&8192_i16.to_le_bytes());
    }
    std::fs::write(&wav_path, wav).unwrap();
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let deadline = crate::test_wait::hang_deadline();
    let (mut output, mut backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(output) => break output,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            Err(error) => panic!("{error}"),
        }
    };
    let bytes = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let reservation = hex_session::ResidentNativeReservation {
        storage: hex_engine::AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 256,
            root_rows: 128,
            max_retained_bytes: bytes.checked_mul(2).unwrap(),
            max_construction_peak_bytes: bytes.checked_mul(3).unwrap(),
        },
        max_scan_frames: 100_000,
    };
    output
        .publication
        .control()
        .unwrap()
        .configure_device_resource_publication_on_control(reservation.storage)
        .unwrap();
    let client = output.take_client().unwrap();
    let (events, receiver) = sync_channel(64);
    let hold = Arc::new(AtomicBool::new(false));
    let held = Arc::new(Mutex::new(None));
    let reject_next_fresh = Arc::new(AtomicBool::new(false));
    let cancel_next_fresh = Arc::new(AtomicBool::new(false));
    let cancellation_done = Arc::new(AtomicBool::new(false));
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        None,
        Box::new(Sink {
            output,
            events,
            audition_ready: false,
            hold: Arc::clone(&hold),
            held: Arc::clone(&held),
            publication_gate: Arc::default(),
            consume_next_inherited_candidate: None,
            observe_recording_source: Arc::default(),
            reject_next_fresh: Arc::clone(&reject_next_fresh),
            seek_faults: Arc::default(),
            cancel_next_fresh: Arc::clone(&cancel_next_fresh),
            cancellation_done: Arc::clone(&cancellation_done),
            section_wait_observed: None,
            section_fence: None,
            paused_monitor_enabled: false,
            paused_monitor: None,
        }),
        reservation,
    )
    .unwrap();
    let mut receive = || {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            backend.render(&mut [[0.0; 2]; 64]).unwrap();
            match service.try_event() {
                Ok(event) => {
                    assert!(event.error.is_none(), "{:?}", event.error);
                    break event;
                }
                Err(TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "second_limiter_while_playing_applies_without_stopping: hang guard expired"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("{error}"),
            }
        }
    };
    receive();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            },
        )))
        .unwrap();
    let track = match receive().created.unwrap() {
        Created::Track(track) => track,
        other => panic!("{other:?}"),
    };
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "second".into(),
            },
        )))
        .unwrap();
    let second_track = match receive().created.unwrap() {
        Created::Track(track) => track,
        other => panic!("{other:?}"),
    };
    service
        .submit(Request::ImportToTrack {
            path: wav_path,
            track,
            start: 0,
        })
        .unwrap();
    let imported = receive();
    assert_eq!(
        imported.state.project.track(track).unwrap().clips().len(),
        1
    );
    let add_limiter = |track| Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.limiter")),
        before: None,
    };
    service.submit(add_limiter(track)).unwrap();
    let current = receive().state;
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        current.project.as_ref().clone(),
        Arc::clone(&current.midi_preview),
    );
    editor.update(cx, |view, cx| {
        view.service = service;
        view.state = Some(current);
        view.project_generation = 0;
        view.audio_pub.audio_events = receiver;
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "latency fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio_pub.pending_playback = None;
        view.tick(cx);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            view.state
                .as_ref()
                .is_some_and(|s| view.audio_pub.applied_project_revision == Some(s.revision))
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "initial graph did not apply");
        std::thread::yield_now();
    }
    editor.update(cx, |view, _| {
        view.queue_audio_command(PlaybackCommand::PlayFrom(123))
    });
    let mut audible_before = false;
    for _ in 0..32 {
        let mut output = [[0.0; 2]; 64];
        backend.render(&mut output).unwrap();
        audible_before |= output.iter().flatten().any(|sample| sample.abs() > 0.05);
    }
    assert!(
        audible_before,
        "the original graph must produce the fixture audio"
    );
    // A latency-layout change while playing applies at a block boundary:
    // the transport keeps running, with no stop/rebuild and no error.
    editor.update(cx, |view, _| {
        assert!(view.enqueue(add_limiter(second_track)));
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(view.audio_pub.latency_rebuild.is_none());
            assert!(view.audio_status().unwrap().playing.load(Acquire));
            view.state.as_ref().is_some_and(|s| {
                view.audio_pub.applied_project_revision == Some(s.revision)
                    && s.project
                        .track(second_track)
                        .is_some_and(|track| !track.devices().is_empty())
            })
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "latency change did not apply while playing: {:?}",
            editor.read_with(cx, |view, _| view.error.clone())
        );
        std::thread::yield_now();
    }
    editor.update(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(second_track)
                .unwrap()
                .devices()
                .len(),
            1
        );
    });
    let mut audible_after = false;
    for _ in 0..32 {
        let mut output = [[0.0; 2]; 64];
        backend.render(&mut output).unwrap();
        audible_after |= output.iter().flatten().any(|sample| sample.abs() > 0.05);
    }
    assert!(audible_after, "playback continues with the new graph");
}

#[gpui::test]
fn recovered_mutable_cursor_uses_stopped_preroll_and_exact_callback_ack(
    cx: &mut gpui::TestAppContext,
) {
    recovered_cursor(cx, RecoveryResult::Restored);
}

#[gpui::test]
fn recovered_cursor_retains_latest_seek_through_superseded_preparation(
    cx: &mut gpui::TestAppContext,
) {
    recovered_cursor(cx, RecoveryResult::Retargeted);
}

#[gpui::test]
fn recovered_cursor_refuses_repeated_advances_without_retiring_a_healthy_output(
    cx: &mut gpui::TestAppContext,
) {
    recovered_cursor(cx, RecoveryResult::AdvancedTwice);
}

#[gpui::test]
fn recovered_cursor_reports_a_current_preparation_failure(cx: &mut gpui::TestAppContext) {
    recovered_cursor(cx, RecoveryResult::Failed);
}

#[gpui::test]
fn recovered_cursor_retries_a_success_for_another_output(cx: &mut gpui::TestAppContext) {
    recovered_cursor(cx, RecoveryResult::ForeignAcceptance);
}

#[gpui::test]
fn console_latency_restore_keeps_a_paused_cursor_inside_a_sampler_note(
    cx: &mut gpui::TestAppContext,
) {
    recovered_cursor(cx, RecoveryResult::LatencyRestart);
}

#[derive(Clone, Copy)]
enum RecoveryResult {
    LatencyRestart,
    Restored,
    Retargeted,
    AdvancedTwice,
    Failed,
    ForeignAcceptance,
}

fn recovered_cursor(cx: &mut gpui::TestAppContext, result: RecoveryResult) {
    let retarget = matches!(result, RecoveryResult::Retargeted);
    let recovery_position = if retarget { 193 } else { 129 };
    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let deadline = crate::test_wait::hang_deadline();
    let (mut output, mut backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(output) => break output,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            Err(error) => panic!("{error}"),
        }
    };
    // Recovery constructs an interactive runtime with full release/handoff banks.
    let runtime_storage = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES;
    let reservation = hex_session::ResidentNativeReservation {
        storage: hex_engine::AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 256,
            root_rows: 128,
            max_retained_bytes: runtime_storage.checked_mul(2).unwrap(),
            max_construction_peak_bytes: runtime_storage.checked_mul(3).unwrap(),
        },
        max_scan_frames: 100_000,
    };
    output
        .publication
        .control()
        .unwrap()
        .configure_device_resource_publication_on_control(reservation.storage)
        .unwrap();
    let client = output.take_client().unwrap();
    let (events, receiver) = sync_channel(64);
    let hold = Arc::new(AtomicBool::new(false));
    let held = Arc::new(Mutex::new(None));
    let release = events.clone();
    let seek_faults = Arc::new(SeekFaults {
        remaining_advances: AtomicUsize::new(match result {
            RecoveryResult::Restored | RecoveryResult::Retargeted => 1,
            RecoveryResult::AdvancedTwice => 2,
            RecoveryResult::Failed
            | RecoveryResult::ForeignAcceptance
            | RecoveryResult::LatencyRestart => 0,
        }),
        fail: AtomicBool::new(matches!(result, RecoveryResult::Failed)),
        foreign_acceptance: AtomicBool::new(matches!(result, RecoveryResult::ForeignAcceptance)),
    });
    let service = Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        None,
        Box::new(Sink {
            output,
            events,
            audition_ready: false,
            hold: hold.clone(),
            held: held.clone(),
            publication_gate: Arc::default(),
            consume_next_inherited_candidate: None,
            observe_recording_source: Arc::default(),
            reject_next_fresh: Arc::new(AtomicBool::new(false)),
            seek_faults: Arc::clone(&seek_faults),
            cancel_next_fresh: Arc::new(AtomicBool::new(false)),
            cancellation_done: Arc::new(AtomicBool::new(false)),
            section_wait_observed: None,
            section_fence: None,
            paused_monitor_enabled: false,
            paused_monitor: None,
        }),
        reservation,
    )
    .unwrap();
    let mut receive = || {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            backend.render(&mut [[0.0; 2]; 64]).unwrap();
            match service.try_event() {
                Ok(event) => {
                    backend.render(&mut [[0.0; 2]; 64]).unwrap();
                    assert!(event.error.is_none(), "{:?}", event.error);
                    break event;
                }
                Err(TryRecvError::Empty) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "recovered_mutable_cursor_uses_stopped_preroll_and_exact_callback_ack: hang guard expired"
                    );
                    std::thread::yield_now();
                }
                Err(error) => panic!("{error}"),
            }
        }
    };
    receive();
    service
        .submit(hex_session::service::Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "recovery".into(),
            },
        )))
        .unwrap();
    let event = receive();
    let track = event.state.project.tracks()[0].id();
    let _temp_wav = crate::test_temp::TestTempFile::new("hex-recovery", "wav");
    let path = _temp_wav.path().to_path_buf();
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&68_u32.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&48_000_u32.to_le_bytes());
    wav.extend_from_slice(&192_000_u32.to_le_bytes());
    wav.extend_from_slice(&4_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&32_u32.to_le_bytes());
    for _ in 0..16 {
        wav.extend_from_slice(&8192_i16.to_le_bytes());
    }
    std::fs::write(&path, wav).unwrap();
    service
        .submit(hex_session::service::Request::LoadFirstSampler {
            request_id: 1,
            project_generation: 0,
            revision: event.state.revision,
            target: hex_session::service::SamplerLoadTarget::Track {
                track,
                slot: hex_session::service::SamplerLoadSlot::New(
                    hex_project::InstrumentLoadPlacement::First,
                ),
            },
            path: path.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
        })
        .unwrap();
    let loaded = receive();
    let Created::Asset(asset) = loaded.created.unwrap() else {
        panic!("asset")
    };
    let state = hex_engine::native_device_resources::current_sampler_fixture::classic_loop_state(
        8, asset, 0.0,
    )
    .unwrap();
    let device = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    service
        .submit(hex_session::service::Request::Edit(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        )))
        .unwrap();
    receive();
    service
        .submit(hex_session::service::Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            },
        )))
        .unwrap();
    let clip = receive();
    let Created::Clip(clip) = clip.created.unwrap() else {
        panic!("clip")
    };
    service
        .submit(hex_session::service::Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::ONE,
                pitch: 60,
                velocity: 127,
                channel: 0,
            },
        )))
        .unwrap();
    let current = receive().state;
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        current.project.as_ref().clone(),
        Arc::clone(&current.midi_preview),
    );
    editor.update(cx, |view, cx| {
        view.service = service;
        view.state = Some(current);
        view.project_generation = 0;
        view.mode = super::super::EditorMode::Session;
        view.audio_pub.audio_events = receiver;
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "recovery fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        view.audio_pub.pending_playback = None;
        view.tick(cx);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let ready = editor.update(cx, |view, cx| {
            view.tick(cx);
            view.state.as_ref().is_some_and(|state| {
                view.audio_pub.applied_project_revision == Some(state.revision)
            }) && view.current_seek_requires_preroll() == Some(true)
        });
        if ready {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "initial protected publication did not apply"
        );
        std::thread::yield_now();
    }
    editor.update(cx, |view, cx| {
        assert_eq!(view.current_seek_requires_preroll(), Some(true));
        if matches!(result, RecoveryResult::LatencyRestart) {
            use super::super::audio_admission::{LatencyRebuild, ProjectRevision};
            let output = view
                .audio
                .as_ref()
                .unwrap()
                .control
                .output_identity()
                .unwrap();
            let audio_revision = view.audio_status().unwrap().applied_revision.load(Acquire);
            view.audio_pub.latency_rebuild = Some(LatencyRebuild::Restoring {
                project: ProjectRevision {
                    generation: view.project_generation,
                    revision: view.state.as_ref().unwrap().revision,
                },
                output,
                frame: recovery_position,
                resume: false,
                runtime_audio: Some(audio_revision),
                installed: true,
            });
            assert!(view.tick_latency_rebuild());
            return;
        }
        let generation = view.audio_pub.recovery.begin(129).unwrap();
        view.audio_pub.recovery.opened(generation);
        view.audio_pub.recovery.restored(generation);
        view.audio_pub.pending_recovery_generation = Some(generation);
        view.tick(cx);
        let pending = view
            .audio_pub
            .prepared_seek
            .as_ref()
            .expect("recovery must submit a prepared seek, not raw Seek");
        assert_eq!(pending.recovery_generation, Some(generation));
        assert!(!pending.start_playing);
        assert!(pending.prepared_revision.is_none());
        if retarget {
            view.audio_pub.deferred_play = Some((
                hex_engine::PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                    frame: 129,
                    note_chase: hex_engine::NoteChase::On,
                    fade: hex_engine::PlaybackStartFade::Audition,
                }),
                None,
                view.project_generation,
            ));
            view.request_seek(recovery_position);
            assert_eq!(view.audio_pub.recovery.position(), Some(recovery_position));
        }
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            if !matches!(result, RecoveryResult::Failed) {
                assert!(
                    view.audio.is_some(),
                    "healthy replacement retired: {:?}",
                    view.error
                );
            }
            assert!(
                view.audio_pub.recovery.prepared_request().is_none()
                    || view.audio_pub.prepared_seek.is_some(),
                "recovery must retain or release its exact pending request"
            );
            if matches!(result, RecoveryResult::LatencyRestart) {
                let status = view.audio_status().unwrap();
                assert_eq!(
                    status.rejected_action(),
                    None,
                    "paused cursor restore was rejected"
                );
                assert!(!status.playing.load(Acquire));
                assert!(view.error.is_none(), "{:?}", view.error);
                return !view.seek_pending() && status.position.load(Acquire) == recovery_position;
            }
            view.audio_pub.recovery.generation().is_none()
        });
        if done {
            break;
        }
        assert!(Instant::now() < deadline, "recovery did not finish");
        std::thread::yield_now();
    }
    if matches!(
        result,
        RecoveryResult::AdvancedTwice | RecoveryResult::Failed
    ) {
        editor.update(cx, |view, _| {
            let message = view.error.as_ref().unwrap().to_string();
            match result {
                RecoveryResult::AdvancedTwice => {
                    assert!(message.contains("audio changed again"), "{message}");
                    assert!(view.audio.is_some());
                    assert!(view.audio_pub.pending_recovery_generation.is_none());
                }
                RecoveryResult::Failed => {
                    assert!(
                        message.contains("fixture recovery preparation failed"),
                        "{message}"
                    );
                    assert!(view.audio.is_none());
                }
                _ => unreachable!(),
            }
            if let Some(mut audio) = view.audio.take() {
                audio.control.close();
            }
            let old = std::mem::replace(&mut view.service, Service::new(48_000, 1, 0).unwrap());
            drop(old);
        });
        backend.close();
        return;
    }
    editor.update(cx, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let audible = view.audio_pub.audible_playback.as_ref().unwrap();
        assert!(audible.seek_request_id.is_some());
        let audio = view.audio.as_mut().unwrap();
        let status = audio.control.status().unwrap();
        assert_eq!(status.position.load(Relaxed), recovery_position);
        assert!(!status.playing.load(Relaxed));
        assert_eq!(
            status.applied_revision.load(Acquire),
            audible.audio_revision
        );
        if !retarget {
            audio
                .control
                .command_with_ticket(PlaybackCommand::Play)
                .unwrap();
        }
    });
    // Resume from a nonzero cursor ramps in (128 frames at 48 kHz, rate
    // scaled; 257 frames cover up to 96 kHz). The prerolled voice must sound
    // from the first frame and settle at its exact level after the ramp.
    let mut ramp = [[0.0; 2]; 257];
    backend.render(&mut ramp).unwrap();
    assert!(
        ramp[0][0] > 0.0 && ramp.windows(2).all(|pair| pair[0][0] <= pair[1][0]),
        "prerolled sampler history must remain playable through the ramp-in: {:?}",
        &ramp[..4]
    );
    assert_eq!(
        ramp[256], [0.25; 2],
        "prerolled sampler history must settle at its exact level"
    );
    hold.store(true, std::sync::atomic::Ordering::Release);
    editor.update(cx, |view, cx| {
        let generation = view.audio_pub.recovery.begin(257).unwrap();
        view.audio_pub.recovery.opened(generation);
        view.audio_pub.recovery.restored(generation);
        view.audio_pub.pending_recovery_generation = Some(generation);
        view.tick(cx);
        let request = view.audio_pub.recovery.prepared_request().unwrap();
        view.request_seek(64);
        assert_eq!(
            view.audio_pub.recovery.prepared_request(),
            Some(request),
            "new cursor intent must retain the in-flight request until its acknowledgement"
        );
    });
    // Apply the real graph while its protected metadata is withheld from the UI.
    let deadline = crate::test_wait::hang_deadline();
    let delayed_revision = loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let revision = held.lock().unwrap().as_ref().and_then(|event| match event {
            EditorAudioEvent::Publication {
                state: EditorPublicationState::ResidentSubmitted { audio_revision, .. },
                ..
            } => Some(*audio_revision),
            _ => None,
        });
        let applied = editor.update(cx, |view, cx| {
            view.tick(cx);
            view.audio
                .as_ref()
                .unwrap()
                .control
                .status()
                .unwrap()
                .applied_revision
                .load(Acquire)
        });
        if let Some(revision) = revision.filter(|revision| applied == *revision) {
            break revision;
        }
        assert!(Instant::now() < deadline, "withheld recovery did not apply");
        std::thread::yield_now();
    };
    editor.update(cx, |view, _| {
        view.stop();
        assert_eq!(view.audio_pub.recovery.position(), Some(0));
        assert_eq!(view.audio_pub.recovery.prepared_request(), None);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let done = editor.update(cx, |view, cx| {
            view.tick(cx);
            view.audio_pub.recovery.generation().is_none()
        });
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Stop did not supersede prepared recovery"
        );
        std::thread::yield_now();
    }
    hold.store(false, std::sync::atomic::Ordering::Release);
    release
        .try_send(held.lock().unwrap().take().unwrap())
        .unwrap();
    for _ in 0..4 {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
        });
    }
    editor.update(cx, |view, _| {
        let status = view.audio.as_ref().unwrap().control.status().unwrap();
        assert_eq!(status.position.load(Relaxed), 0);
        assert!(!status.playing.load(Relaxed));
        assert_eq!(
            view.audio_pub
                .audible_playback
                .as_ref()
                .unwrap()
                .audio_revision,
            delayed_revision,
            "late metadata must preserve the actual applied source after Stop"
        );
        assert!(
            view.current_preroll_source().is_some(),
            "normal seek must remain available"
        );
        view.audio.take().unwrap().control.close();
        let old = std::mem::replace(&mut view.service, Service::new(48_000, 1, 0).unwrap());
        drop(old);
    });
    backend.close();
}

#[gpui::test]
fn automatic_latency_rebuild_renders_the_stop_fade_before_requesting_restore(
    cx: &mut gpui::TestAppContext,
) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision, StoppedPlaybackRestore};
    let _serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let dc = hex_engine::Audio::new(48_000, vec![[1.0, -1.0]; 4096]).unwrap();
    let clip = hex_engine::Clip::new(dc, 0, 4096, false).unwrap();
    let track = hex_engine::Track::new(vec![clip], 1.0, false).unwrap();
    output
        .publication
        .control()
        .unwrap()
        .publish(Playback::new(
            hex_engine::Project::new(48_000, vec![track]).unwrap(),
        ))
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.command(PlaybackCommand::Play).unwrap();
    let mut pcm = [[0.0; 2]; 64];
    backend.render(&mut pcm).unwrap();
    assert_eq!(pcm[63], [1.0, -1.0]);
    // Rebuild requires every live route to have a matching Arrangement track.
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "latency fade".into(),
            },
        ))
        .unwrap();
    let (_, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, model.project().clone(), Arc::default());
    editor.update(cx, |view, _| {
        let output = client.output_identity().unwrap();
        let frame = client.status().unwrap().position.load(Acquire);
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "latency fade fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project: ProjectRevision { generation: view.project_generation, revision: view.state.as_ref().unwrap().revision },
            output,
            runtime_audio: None,
        });
        assert!(view.tick_latency_rebuild(), "expected queued Stop, got {:?}",view.audio_pub.latency_rebuild);
        for half in 0..2 {
            backend.render(&mut pcm).unwrap();
            for (offset, frame) in pcm.iter().enumerate() {
                let elapsed = half * pcm.len() + offset + 1;
                let gain = 1.0 - elapsed as f32 / 128.0;
                assert_eq!(*frame, [gain, -gain], "fade frame {elapsed}");
            }
            if half == 0 {
                assert!(!view.tick_latency_rebuild(), "consuming Stop only starts the fade");
                assert!(view.audio_pub.stopped_playback_restore.is_none());
            }
        }
        assert!(view.tick_latency_rebuild());
        assert_eq!(view.audio_pub.stopped_playback_restore, Some(StoppedPlaybackRestore::Preparing));
        assert!(matches!(view.audio_pub.latency_rebuild, Some(LatencyRebuild::Restoring { frame: saved, .. }) if saved == frame));
        view.audio.take().unwrap().control.close();
    });
    backend.close();
}

#[gpui::test]
fn refused_latency_edit_in_midi_project_shows_waiting_until_applied_or_stopped(
    cx: &mut gpui::TestAppContext,
) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision, StoppedPlaybackRestore};
    use super::super::controller::LATENCY_EDIT_WAITING;
    let _output_fixture_guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    let (project, ..) = super::super::clip_drag_ui_test::midi_project();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let deadline = crate::test_wait::hang_deadline();
    let (mut output, _backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(output) => break output,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && Instant::now() < deadline =>
            {
                std::thread::yield_now()
            }
            Err(error) => panic!("{error}"),
        }
    };
    let client = output.take_client().unwrap();
    editor.update(cx, |view, _| {
        let output = client.output_identity().unwrap();
        // The callback reports playing; the refused revision is current.
        client.status().unwrap().playing.store(true, Release);
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "midi latency fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.project_generation = 0;
        let revision = view.state.as_ref().unwrap().revision;
        let project = ProjectRevision {
            generation: 0,
            revision,
        };
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project,
            output,
            runtime_audio: None,
        });

        // Playing: MIDI voices are kept, and the wait is visible, once.
        assert!(view.tick_latency_rebuild());
        assert_eq!(view.error.as_deref(), Some(LATENCY_EDIT_WAITING));
        assert!(view.audio_pub.latency_rebuild.is_some());
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.pending_audio_commands.is_empty());

        // Once the revision is audible, the notice retires with the wait.
        view.audio_pub.applied_project_revision = Some(revision);
        assert!(view.tick_latency_rebuild());
        assert!(view.error.is_none());
        assert!(view.audio_pub.latency_rebuild.is_none());

        // Stop installs the waiting revision through the stopped restore.
        view.audio_pub.applied_project_revision = None;
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project,
            output,
            runtime_audio: None,
        });
        assert!(view.tick_latency_rebuild());
        view.stop();
        assert!(view.audio_pub.latency_rebuild.is_none());
        assert_ne!(view.error.as_deref(), Some(LATENCY_EDIT_WAITING));
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
    });
}

#[gpui::test]
fn stopped_native_latency_restart_in_midi_project_restores_instead_of_waiting(
    cx: &mut gpui::TestAppContext,
) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision, StoppedPlaybackRestore};
    use super::super::controller::LATENCY_EDIT_WAITING;
    let _serial = hex_audio::worker_fixture::serial_output();
    let (project, ..) = super::super::clip_drag_ui_test::midi_project();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let (window, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    let revision_on_audio = control
        .publish_with_admission_and_source_on_control(
            Playback::try_from_prepared_with_session(Arc::clone(&prepared)).unwrap(),
            hex_audio::prepared::PublicationPolicy::InstallFreshRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: 0,
            },
            |_| Ok::<(), &'static str>(()),
        )
        .unwrap();
    let mut pcm = [[0.0; 2]; 64];
    backend.render(&mut pcm).unwrap();
    let client = output.take_client().unwrap();
    client
        .status()
        .unwrap()
        .set_ordinary_native_revision_for_test(revision_on_audio);
    let applied = client.status().unwrap().native_effect_source().unwrap();
    assert_eq!(applied.audio_revision, revision_on_audio);

    let mut visual = gpui::VisualTestContext::from_window(window, cx);
    editor.update(&mut visual, |view, cx| {
        let output_id = client.output_identity().unwrap();
        let revision = view.state.as_ref().unwrap().revision;
        let project = ProjectRevision {
            generation: 0,
            revision,
        };
        client.status().unwrap().playing.store(true, Release);
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "midi native latency fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        view.project_generation = 0;
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project,
            output: output_id,
            runtime_audio: Some(applied.audio_revision),
        });

        // A graph replacement can retire this source between polling the
        // notification and processing the waiting state, even in one project.
        let current = view.audio_pub.latency_rebuild;
        view.audio_status()
            .unwrap()
            .set_ordinary_native_revision_for_test(0);
        view.tick_latency_rebuild();
        assert!(
            view.audio_pub.latency_rebuild.is_none(),
            "retired native source is still waiting"
        );
        assert!(view.error.is_none());
        assert!(view.audio_pub.pending_audio_commands.is_empty());

        view.audio_status()
            .unwrap()
            .set_ordinary_native_revision_for_test(revision_on_audio);
        view.audio_pub.latency_rebuild = current;
        view.status = "vst3 editor opened".into();
        view.tick_latency_rebuild();
        assert!(
            view.error.is_none(),
            "a latency request isn't a refused edit"
        );
        assert_eq!(view.status, "vst3 editor opened");
        assert!(view.audio_pub.pending_audio_commands.is_empty());
        assert!(view.audio_pub.latency_rebuild.is_some());
        assert!(!view.tick_latency_rebuild());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("plugin-latency-check").is_some());
    editor.update(&mut visual, |view, cx| {
        let revision = view.state.as_ref().unwrap().revision;
        let output_id = view
            .audio
            .as_ref()
            .unwrap()
            .control
            .output_identity()
            .unwrap();
        let project = ProjectRevision {
            generation: 0,
            revision,
        };
        // Repeated notices must leave subsequent UI actions alone.
        view.status = "track selected".into();
        assert!(!view.tick_latency_rebuild());
        assert_eq!(view.status, "track selected");
        assert!(view.error.is_none());

        // An ordinary edit advancing state.revision followed by another native
        // latency notice on the same project/output must not re-spam the error.
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project: ProjectRevision {
                generation: 0,
                revision: revision + 1,
            },
            output: output_id,
            runtime_audio: Some(applied.audio_revision),
        });
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_none());
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project,
            output: output_id,
            runtime_audio: Some(applied.audio_revision),
        });
        assert!(!view.tick_latency_rebuild());
        assert!(view.error.is_none());

        // A newer action error is not clobbered by the waiting notice.
        view.error = Some("bounce failed".into());
        assert!(!view.tick_latency_rebuild());
        assert_eq!(view.error.as_deref(), Some("bounce failed"));

        // A pending publication still can be refused. Hide its predecessor's
        // notice without losing it until the callback decides which graph won.
        let replacement = output
            .publication
            .control()
            .unwrap()
            .publish_with_admission_and_source_on_control(
                Playback::try_from_prepared_with_session(prepared).unwrap(),
                hex_audio::prepared::PublicationPolicy::InstallFreshRuntime,
                applied.context,
                |_| Ok::<(), &'static str>(()),
            )
            .unwrap();
        assert!(view.audio_status().unwrap().publication_in_flight());
        assert!(!view.plugin_latency_check_pending());
        assert!(!view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_some());
        backend.render(&mut pcm).unwrap();
        let status = view.audio_status().unwrap();
        status.set_ordinary_native_revision_for_test(replacement);
        assert_eq!(
            status.native_effect_source().unwrap().audio_revision,
            replacement
        );
        assert!(view.tick_latency_rebuild());
        assert!(view.audio_pub.latency_rebuild.is_none());
        assert_eq!(view.error.as_deref(), Some("bounce failed"));
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Waiting {
            project,
            output: output_id,
            runtime_audio: Some(replacement),
        });

        // Once stopped or paused, native latency restart restores immediately
        // instead of remaining stuck in LATENCY_EDIT_WAITING, and resets the
        // once-per-run waiting guard for future playback runs.
        view.error = Some(LATENCY_EDIT_WAITING.into());
        view.audio
            .as_ref()
            .unwrap()
            .status()
            .unwrap()
            .playing
            .store(false, Release);
        assert!(view.tick_latency_rebuild());
        assert!(view.error.is_none());
        assert!(view.audio_pub.latency_waiting_notified.is_none());
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert!(matches!(
            view.audio_pub.latency_rebuild,
            Some(LatencyRebuild::Restoring {
                resume: false,
                runtime_audio: Some(rev),
                ..
            }) if rev == replacement
        ));
        view.audio.take().unwrap().control.close();
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("plugin-latency-check").is_none());
    backend.close();
}

/// Live Mode protects an uninterrupted stream. Outside Live Mode retain
/// the stopped restore and same-frame resume from #3784, even on refusal.
#[gpui::test]
fn streamed_sampler_edit_while_playing_stops_and_resumes_at_its_frame(
    cx: &mut gpui::TestAppContext,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let audio = hex_engine::Audio::new(48_000, vec![[0.125; 2]; 48_000]).unwrap();
    let graph = Playback::from_shared(Arc::new(
        hex_engine::Project::new(
            48_000,
            vec![
                hex_engine::Track::new(
                    vec![hex_engine::Clip::new(audio, 0, 48_000, false).unwrap()],
                    1.0,
                    false,
                )
                .unwrap(),
            ],
        )
        .unwrap(),
    ));
    output
        .publication
        .control()
        .unwrap()
        .publish(graph)
        .unwrap();
    let client = output.take_client().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let transport = |view: &EditorView| {
        let status = view.audio.as_ref().unwrap().control.status().unwrap();
        (
            status.playing.load(std::sync::atomic::Ordering::Acquire),
            status.position.load(std::sync::atomic::Ordering::Acquire),
        )
    };
    let frame = editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "streamed fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::VerifiedStreaming,
        });
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::VerifiedStreaming;
        view.audio_pub.applied_project_revision = view.state.as_ref().map(|state| state.revision);
        view.queue_audio_command(hex_engine::PlaybackCommand::Play);
        for _ in 0..4 {
            backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        let (playing, frame) = transport(view);
        assert!(playing && frame > 0);
        let revision = view.state.as_ref().unwrap().revision;
        let generation = view.project_generation;
        let edit = |revision| {
            Request::SamplerEdit(hex_session::service::SamplerEdit::History(
                hex_session::service::SamplerHistoryEdit {
                    request_id: 1,
                    project_generation: generation,
                    revision,
                    redo: false,
                    cancel: Arc::new(AtomicBool::new(false)),
                },
            ))
        };
        let pending = view.worker_requests_pending;
        view.settings.playback.preferences.live_mode = true;
        for revision in [revision + 1, revision] {
            let at = transport(view).1;
            assert!(
                !view.enqueue(edit(revision)),
                "live edit must leave the set running"
            );
            assert!(view.error.as_ref().is_some_and(|e| e.contains("live mode")));
            assert_eq!(view.worker_requests_pending, pending);
            assert!(view.device_panel.sampler_edit_resume.is_none());
            let mut out = [[0.0; 2]; 64];
            backend.render(&mut out).unwrap();
            assert_eq!(transport(view), (true, at + 64));
            assert!(out.iter().all(|s| s[0].abs() > 0.001 && s[1].abs() > 0.001));
        }
        assert_eq!(transport(view).1, frame + 128);
        let frame = transport(view).1;
        view.settings.playback.preferences.live_mode = false;
        assert!(view.enqueue(edit(revision)));
        assert_eq!(view.device_panel.sampler_edit_resume, Some(frame));
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(!transport(view).0, "the edit stops playback first");
        frame
    });
    // The fixture has no worker sink: settle the worker's refusal, then
    // stand in for the native stopped restore and its applied acknowledgement.
    let deadline = crate::test_wait::hang_deadline();
    loop {
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if editor.update(cx, |view, cx| {
            view.tick(cx);
            !view.edit_pending()
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "sampler edit settle hang guard");
        std::thread::yield_now();
    }
    editor.update(cx, |view, _| {
        assert_eq!(view.device_panel.sampler_edit_resume, Some(frame));
        assert!(
            !view.tick_sampler_edit_resume(),
            "waits for the stopped restore"
        );
        view.audio_pub.stopped_playback_restore = None;
        view.audio_pub.applied_project_revision = view.state.as_ref().map(|state| state.revision);
        assert!(view.tick_sampler_edit_resume());
        assert!(view.device_panel.sampler_edit_resume.is_none());
    });
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(cx, |view, _| {
        let (playing, position) = transport(view);
        assert!(playing, "playback resumes after the edit settles");
        assert!(
            position >= frame && position <= frame + 128,
            "{position} vs {frame}"
        );
        view.settings.playback.preferences.live_mode = true;
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.enqueue(Request::SamplerEdit(
            hex_session::service::SamplerEdit::History(hex_session::service::SamplerHistoryEdit {
                request_id: 2,
                project_generation: view.project_generation,
                revision,
                redo: false,
                cancel: Arc::new(AtomicBool::new(false)),
            }),
        )));
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert_eq!(transport(view), (true, position + 64));
        assert!(view.device_panel.sampler_edit_resume.is_none());
    });
    // Release the shared headless output for other fixture tests.
    backend.close();
    drop(output);
    editor.update(cx, |view, _| view.audio = None);
}

/// Pulse #3784: Play pressed while the stopped restore renews effects (for
/// example vst3) is held rather than refused, then starts once the restore
/// settles. A later Stop cancels the held Play.
#[gpui::test]
fn play_during_stopped_restore_starts_once_the_restore_settles(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let audio = hex_engine::Audio::new(48_000, vec![[0.0; 2]; 48_000]).unwrap();
    let graph = Playback::from_shared(Arc::new(
        hex_engine::Project::new(
            48_000,
            vec![
                hex_engine::Track::new(
                    vec![hex_engine::Clip::new(audio, 0, 48_000, false).unwrap()],
                    1.0,
                    false,
                )
                .unwrap(),
            ],
        )
        .unwrap(),
    ));
    output
        .publication
        .control()
        .unwrap()
        .publish(graph)
        .unwrap();
    let client = output.take_client().unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let playing = |view: &EditorView| {
        view.audio
            .as_ref()
            .unwrap()
            .control
            .status()
            .unwrap()
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
    };
    editor.update(cx, |view, _| {
        view.audio = Some(EditorAudio {
            control: client,
            sample_rate: 48_000,
            label: "restore fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        });
        let restoring = Some(super::super::audio_admission::StoppedPlaybackRestore::Preparing);
        // A Stop while held cancels the deferred Play.
        view.audio_pub.stopped_playback_restore = restoring;
        view.queue_audio_command(hex_engine::PlaybackCommand::Play);
        assert!(view.audio_pub.deferred_play.is_some());
        view.queue_audio_command(hex_engine::PlaybackCommand::Stop);
        assert!(view.audio_pub.deferred_play.is_none());
        view.queue_audio_command(hex_engine::PlaybackCommand::Play);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.status.contains("playback starts when ready"));
        assert!(!view.tick_deferred_play(), "held while restoring");
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(!playing(view));
        view.audio_pub.stopped_playback_restore = None;
        assert!(view.tick_deferred_play());
        assert!(view.audio_pub.deferred_play.is_none());
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        assert!(playing(view), "held play starts after the restore");
    });
    // Release the shared headless output for other fixture tests.
    backend.close();
    drop(output);
    editor.update(cx, |view, _| view.audio = None);
}

struct FixtureOutputGuard {
    backend: Option<hex_audio::worker_fixture::HeadlessBackend>,
    output: Option<hex_audio::WorkerPreparedOutput>,
}

impl FixtureOutputGuard {
    fn open() -> (Self, EditorAudio) {
        let (mut output, mut backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
        let playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
        output
            .publication
            .control()
            .unwrap()
            .publish(playback)
            .unwrap();
        backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let audio = EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "degraded recovery fixture".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        };
        (
            Self {
                backend: Some(backend),
                output: Some(output),
            },
            audio,
        )
    }

    fn render_block(&mut self) {
        self.backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
    }
}

impl Drop for FixtureOutputGuard {
    fn drop(&mut self) {
        if let Some(mut backend) = self.backend.take() {
            backend.close();
        }
        if let Some(mut output) = self.output.take() {
            output.publication.close();
        }
    }
}

fn next_service_event(service: &Service) -> hex_session::service::Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        match service.try_event() {
            Ok(event) => {
                assert!(event.error.is_none(), "{:?}", event.error);
                break event;
            }
            Err(TryRecvError::Empty) => {
                assert!(Instant::now() < deadline, "session event");
                std::thread::yield_now();
            }
            Err(error) => panic!("{error}"),
        }
    }
}

fn setup_degraded_device_recovery(
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<EditorView>,
    hex_project::TrackId,
    hex_project::DeviceId,
    FixtureOutputGuard,
    std::sync::mpsc::Receiver<(u64, u64)>,
) {
    struct RestartObserver(SyncSender<(u64, u64)>);
    impl WorkerAudioSink for RestartObserver {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {}
        fn close(&mut self) {}
        fn restart_audio(&mut self, generation: u64, request: u64) -> Result<(), String> {
            self.0
                .try_send((generation, request))
                .map_err(|e| e.to_string())
        }
    }

    let (restarts, restarted) = sync_channel(1);
    let service =
        Service::with_audio_sink(16, 8_000_000, None, Box::new(RestartObserver(restarts))).unwrap();
    next_service_event(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "vst-track".into(),
            },
        )))
        .unwrap();
    let track = next_service_event(&service).state.project.tracks()[0].id();
    service
        .submit(Request::AddNativeDevice {
            track,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.eq")),
            before: None,
        })
        .unwrap();
    let ready = next_service_event(&service).state;
    let device = ready.project.track(track).unwrap().devices()[0].id();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        ready.project.as_ref().clone(),
        Arc::clone(&ready.midi_preview),
    );
    let (old_guard, old_audio) = FixtureOutputGuard::open();
    editor.update(cx, |v, _| {
        v.service = service;
        v.state = Some(ready);
        v.project_generation = 0;
        v.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        v.audio = Some(old_audio);
        v.audio_status()
            .unwrap()
            .render_fault
            .store(true, std::sync::atomic::Ordering::Release);
        v.device_panel.degraded_plugins =
            crate::editor_backend::DegradedDevices::new(vec![device.value()]);
    });
    (editor, track, device, old_guard, restarted)
}

fn open_fresh_recovery_output(
    cx: &mut gpui::TestAppContext,
    editor: &gpui::Entity<EditorView>,
    restarted: &std::sync::mpsc::Receiver<(u64, u64)>,
    old_guard: FixtureOutputGuard,
) -> FixtureOutputGuard {
    let request = restarted
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("restart_audio signal");
    drop(old_guard);
    let recovery = editor.update(cx, |v, _| {
        let restart = next_service_event(&v.service);
        v.receive(restart);
        v.audio_pub.recovery.generation().expect("recovery active")
    });
    let (fresh_guard, fresh_audio) = FixtureOutputGuard::open();
    editor.update(cx, |v, _| {
        assert_eq!(v.audio_pub.pending_restart_request.take(), Some(request));
        v.audio = Some(fresh_audio);
        v.device_panel.degraded_plugins = Default::default();
        v.audio_pub.applied_project_revision = v.state.as_ref().map(|s| s.revision);
        assert!(v.audio_pub.recovery.opened(recovery));
        assert!(v.audio_pub.recovery.restored(recovery));
        let _ = v.finish_audio_recovery_tick();
    });
    fresh_guard
}

fn finish_fresh_recovery_output(
    cx: &mut gpui::TestAppContext,
    editor: &gpui::Entity<EditorView>,
    restarted: &std::sync::mpsc::Receiver<(u64, u64)>,
    old_guard: FixtureOutputGuard,
) -> FixtureOutputGuard {
    let mut fresh_guard = open_fresh_recovery_output(cx, editor, restarted, old_guard);
    fresh_guard.render_block();
    editor.update(cx, |v, _| {
        assert!(v.finish_audio_recovery_tick());
    });
    fresh_guard
}

#[gpui::test]
fn closed_replacement_releases_edits_save_and_restart(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (editor, _, device, old_guard, restarted) = setup_degraded_device_recovery(cx);
    let remove = || {
        Request::Edit(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
    };
    editor.update(cx, |view, _| {
        assert!(view.enqueue(remove()));
        assert!(view.audio_pub.recovery.deferred_edit.is_some());
    });
    let mut fresh = open_fresh_recovery_output(cx, &editor, &restarted, old_guard);
    // The replacement closes after Opened but before its first cursor ACK.
    fresh.output.as_mut().unwrap().publication.close();
    let files = crate::test_temp::TestTempDir::new("closed-replacement");
    let path = files.join("project.hex");
    let preferences = files.join("audio-device.json");
    editor.update(cx, |view, cx| {
        assert!(view.audio_output_closed());
        assert!(
            view.finish_audio_recovery_tick(),
            "still waiting on a closed output"
        );
        assert!(view.audio_pub.recovery.generation().is_none());
        assert!(view.audio_pub.recovery.deferred_edit.is_none());
        assert!(view.audio_pub.pending_seek_ticket.is_none());
        assert!(view.audio.is_none());
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .is_some()
        );

        assert!(view.enqueue(remove()), "{:?}", view.error);
        let removed = next_service_event(&view.service);
        view.receive(removed);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .device(device)
                .is_none()
        );
        assert!(view.submit_project_save(Request::SaveNew(path.clone())));
        let saved = next_service_event(&view.service);
        assert!(saved.save_complete);
        view.receive(saved);
        assert_eq!(
            hex_storage::load(&path).unwrap(),
            *view.state.as_ref().unwrap().project
        );

        let settings = &mut view.settings.audio_device;
        settings.path = Some(preferences.clone());
        settings.loading = false;
        settings.preferences.buffer_size_frames = Some(128);
        settings.draft = settings.preferences.clone();
        settings.draft.buffer_size_frames = Some(256);
        assert!(settings.can_apply());
        view.apply_audio_device_settings(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        hex_preferences::load_audio_device_preferences(&preferences)
            .unwrap()
            .buffer_size_frames,
        Some(256)
    );
    editor.read_with(cx, |view, _| {
        let retry = view
            .audio_pub
            .pending_restart_request
            .expect("retry admitted");
        assert_eq!(
            restarted
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            retry
        );
    });
}

#[gpui::test]
fn degraded_remove_device_recovers_audio_and_applies_or_cancels(cx: &mut gpui::TestAppContext) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    // Ready path: RemoveDevice defers behind recovery, then removes the device.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::RemoveDevice(device)
            ))));
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert_eq!(
                v.status.as_str(),
                "restarting audio · device will be removed when ready"
            );
            assert!(v.state.as_ref().unwrap().project.device(device).is_some());
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            let removed = next_service_event(&v.service);
            v.receive(removed);
            assert!(v.state.as_ref().unwrap().project.device(device).is_none());
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .devices()
                    .is_empty()
            );
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }
    // Failed recovery path: clears deferred RemoveDevice cleanly.
    {
        let (editor, _track, device, old_guard, _restarted) = setup_degraded_device_recovery(cx);
        editor.update(cx, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::RemoveDevice(device)
            ))));
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            v.fail_audio_recovery("fixture recovery failure");
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.state.as_ref().unwrap().project.device(device).is_some());
            v.audio = None;
        });
        drop(old_guard);
    }
}

#[gpui::test]
fn degraded_toggle_device_bypass_preserves_receipt_through_recovery_and_retires_on_failure(
    cx: &mut gpui::TestAppContext,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    // Ready path: queued receipt survives retire_abandoned_bypass, then applies.
    {
        let mut app = cx.new_app();
        let (editor, _track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, _| {
            assert!(
                !v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .bypassed()
            );
            v.toggle_device_bypass(device);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert_eq!(
                v.status.as_str(),
                "restarting audio · device bypass will update when ready"
            );
            assert!(
                !v.retire_abandoned_bypass(),
                "deferred ToggleDeviceBypass receipt must survive recovery"
            );
            assert!(v.device_panel.displayed_bypass(device, false));
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            let toggled = next_service_event(&v.service);
            v.receive(toggled);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .bypassed()
            );
            assert!(v.device_panel.displayed_bypass(device, true));
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }
    // Failed recovery path: clear_recovery retires the queued bypass receipt.
    {
        let (editor, _track, device, old_guard, _restarted) = setup_degraded_device_recovery(cx);
        editor.update(cx, |v, _| {
            v.toggle_device_bypass(device);
            assert!(v.device_panel.displayed_bypass(device, false));
            v.fail_audio_recovery("fixture recovery failure");
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert!(
                !v.device_panel.displayed_bypass(device, false),
                "failed recovery must retire the queued bypass receipt"
            );
            v.audio = None;
        });
        drop(old_guard);
    }
}

#[gpui::test]
fn degraded_insert_plugin_effect_recovers_audio_and_settles_proposal_on_failure(
    cx: &mut gpui::TestAppContext,
) {
    use hex_plugin_catalog::{PluginRole, PluginSelection};
    use hex_session::service::PluginEffectDestination;

    let _output_serial = hex_audio::worker_fixture::serial_output();
    let selection = PluginSelection {
        role: PluginRole::Effect,
        module: std::path::PathBuf::from("fixture.vst3"),
        cid: [1u8; 16],
        class_name: "fixture".into(),
        executable_relative_path: "Contents/MacOS/fixture".into(),
        executable_sha256: "0".repeat(64),
        info_sha256: "1".repeat(64),
    };

    // Ready path: insert_plugin_effect waits for recovery and submits once audio is ready.
    {
        let mut app = cx.new_app();
        let (editor, track, _device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, cx| {
            v.insert_plugin_effect(&selection, PluginEffectDestination::Track(track), None, cx);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(v.device_panel.pending_plugin_effect.is_some());
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert_eq!(v.status.as_str(), "adding plug-in");
            assert!(v.device_panel.pending_plugin_effect.is_some());
            v.audio = None;
        });
        drop(fresh_guard);
    }
    // Failed recovery path: clear_recovery settles pending_plugin_effect cleanly.
    {
        let (editor, track, _device, old_guard, _restarted) = setup_degraded_device_recovery(cx);
        editor.update(cx, |v, cx| {
            v.insert_plugin_effect(&selection, PluginEffectDestination::Track(track), None, cx);
            assert!(v.device_panel.pending_plugin_effect.is_some());
            v.fail_audio_recovery("fixture recovery failure");
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert!(
                v.device_panel.pending_plugin_effect.is_none(),
                "failed recovery must settle pending_plugin_effect"
            );
            assert!(
                v.device_panel.failed_plugin_proposal.is_some(),
                "failed recovery must record failed_plugin_proposal"
            );
            v.audio = None;
        });
        drop(old_guard);
    }
}

#[gpui::test]
fn degraded_toggle_solo_and_mute_recover_audio_while_playing_and_paused(
    cx: &mut gpui::TestAppContext,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    // Playing path: Cmd-clicking Solo recovers degraded VST3 output, preserves
    // playback intent, and applies ToggleSolo without surfacing a raw source error.
    {
        let mut app = cx.new_app();
        let (editor, track, _device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, _| {
            v.audio_status()
                .unwrap()
                .playing
                .store(true, std::sync::atomic::Ordering::Release);
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleSolo {
                    track,
                    exclusive: false,
                }
            ))));
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(
                v.audio_pub.deferred_play.is_some(),
                "playing state must preserve deferred play through recovery"
            );
            assert_eq!(
                v.status.as_str(),
                "restarting audio · solo will update when ready"
            );
            assert!(
                !v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed()
            );
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(v.status.as_str(), "updating solo");
            let applied = next_service_event(&v.service);
            v.receive(applied);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed()
            );
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }
    // Paused path: ToggleMute recovers degraded VST3 output, stays paused, and applies mute.
    {
        let mut app = cx.new_app();
        let (editor, track, _device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, _| {
            assert!(
                !v.audio_status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleMute(track)
            ))));
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(
                v.audio_pub.deferred_play.is_none(),
                "paused recovery must stay paused"
            );
            assert_eq!(
                v.status.as_str(),
                "restarting audio · mute will update when ready"
            );
            assert!(
                !v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .muted()
            );
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(v.status.as_str(), "updating mute");
            let applied = next_service_event(&v.service);
            v.receive(applied);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .muted()
            );
            assert!(v.audio_pub.deferred_play.is_none());
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }
}

#[gpui::test]
fn degraded_general_graph_edits_and_pending_receipts_recover_or_retire_cleanly(
    cx: &mut gpui::TestAppContext,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    // Ready path: Undo recovers degraded VST3 output and reverts the prior edit;
    // non-graph/guarded requests stay unintercepted.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        editor.update(&mut app, |v, _| {
            let tracks = hex_project::TrackSelectionIds::new(&[track]).unwrap();
            assert_eq!(
                v.recoverable_graph_edit(&Request::Edit(Command::from(
                    hex_project::TrackCommand::ToggleSoloTracks {
                        tracks: tracks.clone(),
                        exclusive: false,
                    }
                ))),
                Some(crate::editor::recovery_state::DeferredEditKind::GraphEdit)
            );
            assert_eq!(
                v.recoverable_graph_edit(&Request::Edit(Command::from(
                    hex_project::TrackCommand::ToggleTracksMute(tracks.clone())
                ))),
                Some(crate::editor::recovery_state::DeferredEditKind::GraphEdit)
            );
            assert_eq!(
                v.recoverable_graph_edit(&Request::Edit(Command::from(
                    hex_project::TrackCommand::Mute { track, muted: true }
                ))),
                Some(crate::editor::recovery_state::DeferredEditKind::GraphEdit)
            );
            assert!(v.recoverable_graph_edit(&Request::SaveCurrent).is_none());
            assert!(
                v.recoverable_graph_edit(&Request::RestoreStoppedPlayback)
                    .is_none()
            );
            assert!(
                v.recoverable_graph_edit(&Request::CopyClips(Vec::new()))
                    .is_none()
            );
            assert!(
                v.recoverable_graph_edit(&Request::TrackClipboard {
                    project_generation: v.project_generation,
                    revision: v.state.as_ref().unwrap().revision,
                    action: hex_session::service::TrackClipboardAction::Copy(tracks),
                })
                .is_none()
            );
            assert!(v.enqueue(Request::Undo));
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert_eq!(
                v.status.as_str(),
                "restarting audio · undo will apply when ready"
            );
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(v.status.as_str(), "undoing");
            let undone = next_service_event(&v.service);
            v.receive(undone);
            assert!(v.state.as_ref().unwrap().project.device(device).is_none());
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }
    // Pending UI receipt custody survives recovery ticks and retires cleanly on failure.
    {
        let (editor, track, _device, old_guard, _restarted) = setup_degraded_device_recovery(cx);
        editor.update(cx, |v, _| {
            let tracks = hex_project::TrackSelectionIds::new(&[track]).unwrap();
            let generation = v.project_generation;
            let revision = v.state.as_ref().unwrap().revision;
            v.selected_track = Some(track);
            v.start_track_clipboard(
                generation,
                revision,
                hex_session::service::TrackClipboardAction::Duplicate {
                    tracks,
                    without_clips: false,
                },
            );
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(v.pending_edits.pending_track_clipboard.is_some());
            assert!(
                !v.retire_abandoned_track_clipboard(),
                "deferred track-clipboard receipt must survive recovery ticks"
            );
            assert!(v.pending_edits.pending_track_clipboard.is_some());
            // Submitting a second graph edit while recovery is pending refuses cleanly.
            assert!(!v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::ToggleSolo {
                    track,
                    exclusive: false,
                }
            ))));
            assert_eq!(
                v.error.as_deref(),
                Some("audio recovery pending · wait before editing")
            );
            // Failing recovery retires the deferred track-clipboard receipt without leaking state.
            v.fail_audio_recovery("fixture recovery failure");
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert!(
                v.pending_edits.pending_track_clipboard.is_none(),
                "failed recovery must retire deferred pending_track_clipboard"
            );
            assert_eq!(v.state.as_ref().unwrap().revision, revision);
            v.audio = None;
        });
        drop(old_guard);
    }
}

fn install_eq_node_and_strand_pair_commit(
    app: &mut gpui::TestAppContext,
    editor: &gpui::Entity<EditorView>,
    device: hex_project::DeviceId,
    other_faulted_device_id: u64,
    preview_pair: (f32, f32),
    released_pair: (f32, f32),
) -> hex_devices::eq::NodeId {
    use hex_devices::eq::{EqState, Node, NodeId, NodeParameter};
    use hex_session::device_gesture::{
        GestureAck, GesturePhase, ParameterPairValue, ParameterValue,
    };
    let node_id = editor.update(app, |v, _| {
        let existing = v
            .state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .state()
            .clone();
        let mut eq = EqState::decode(&existing).unwrap();
        if let Some(first_node) = eq.nodes.first() {
            first_node.id
        } else {
            let id = NodeId::new(1).unwrap();
            eq.add(Node::new(id, 120.0, 0.0, 0).unwrap()).unwrap();
            let encoded = eq
                .encode()
                .unwrap()
                .with_host_metadata_from(&existing)
                .unwrap();
            v.service
                .submit(Request::Edit(Command::from(
                    hex_project::DeviceCommand::ReplaceDeviceState {
                        device,
                        state: encoded,
                    },
                )))
                .unwrap();
            let updated = next_service_event(&v.service);
            v.receive(updated);
            id
        }
    });
    let first = node_id.parameter(NodeParameter::Frequency).unwrap();
    let second = node_id.parameter(NodeParameter::Gain).unwrap();
    editor.update(app, |v, _| {
        // Start and accept a live paired EQ preview on the worker before a
        // different VST3 endpoint faults and strands the released Commit.
        v.device_panel.degraded_plugins = Default::default();
        v.begin_device_pair_gesture(
            device,
            first,
            second,
            ParameterPairValue {
                first: ParameterValue::Float(120.0),
                second: ParameterValue::Float(0.0),
            },
        )
        .unwrap();
        assert_eq!(v.worker_requests_pending, 1);
        let begin_ev = next_service_event(&v.service);
        v.receive(begin_ev);

        v.change_device_pair_gesture(ParameterPairValue {
            first: ParameterValue::Float(preview_pair.0),
            second: ParameterValue::Float(preview_pair.1),
        })
        .unwrap();
        assert_eq!(v.worker_requests_pending, 1);
        let change_ev = next_service_event(&v.service);
        v.receive(change_ev);
        let worker_preview = v
            .device_panel
            .gesture
            .snapshot()
            .expect("accepted worker preview");

        // A different VST3 endpoint faults before the user releases the drag.
        // Stage Commit locally without submitting so this test can inject the
        // exact degraded-source refusal ACK against the held commit request.
        v.device_panel.degraded_plugins =
            crate::editor_backend::DegradedDevices::new(vec![other_faulted_device_id]);
        v.device_panel
            .gesture
            .finish_pair(ParameterPairValue {
                first: ParameterValue::Float(released_pair.0),
                second: ParameterValue::Float(released_pair.1),
            })
            .unwrap();
        let commit_req = v
            .device_panel
            .gesture
            .next_request()
            .expect("commit request");
        v.device_panel.gesture.mark_submitted();
        let refused_ack = GestureAck {
            preview_retained: true,
            source_lost: false,
            key: commit_req.key(),
            phase: GesturePhase::Commit,
            sequence: commit_req.sequence(),
            accepted: false,
            reason: Some("resident audio source is degraded".into()),
        };
        assert!(v.acknowledge_device_gesture_with_snapshot(&refused_ack, Some(worker_preview)));
        assert!(v.device_panel.gesture.is_recovery_pending());
        assert!(v.device_panel.gesture.has_stranded_commit());
        assert!(!v.device_panel.gesture.has_pending_requests());
    });
    node_id
}

#[gpui::test]
fn stranded_released_pair_drag_recovers_solo_and_mute_while_playing_and_paused(
    cx: &mut gpui::TestAppContext,
) {
    use hex_devices::eq::{EqState, NodeId, NodeParameter};
    use hex_session::device_gesture::{ParameterPairValue, ParameterValue};

    let _output_serial = hex_audio::worker_fixture::serial_output();

    // 1. Playing transport: Solo shortcut recovers, reconciles released EQ values,
    // applies Solo once, preserves Undo history, and preserves deferred play.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        let other_faulted_id = device.value().saturating_add(99);
        let node_id = install_eq_node_and_strand_pair_commit(
            &mut app,
            &editor,
            device,
            other_faulted_id,
            (320.0, 3.0),
            (540.0, -4.5),
        );
        editor.update(&mut app, |v, _| {
            v.audio_status()
                .unwrap()
                .playing
                .store(true, std::sync::atomic::Ordering::Release);
            v.toggle_solo(track, false);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(
                v.audio_pub.deferred_play.is_some(),
                "playing recovery must preserve deferred play"
            );
            assert_eq!(
                v.status.as_str(),
                "restarting audio · solo will update when ready"
            );
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(v.status.as_str(), "updating solo");
            assert!(
                v.device_panel.gesture.snapshot().is_none(),
                "restart retirement must clear stranded gesture"
            );
            // Event 1: reconciled EQ pair edit; Event 2: Solo toggle applied once.
            let eq_event = next_service_event(&v.service);
            v.receive(eq_event);
            let solo_event = next_service_event(&v.service);
            v.receive(solo_event);

            let state = v.state.as_ref().unwrap();
            let track_ref = state.project.track(track).unwrap();
            assert!(track_ref.soloed(), "solo must be applied once");
            assert_eq!(v.displayed_track_switches(track_ref), (false, true, false));
            let decoded = EqState::decode(state.project.device(device).unwrap().state()).unwrap();
            let node = decoded.nodes.iter().find(|n| n.id == node_id).unwrap();
            assert!((node.frequency_hz - 540.0).abs() < 1e-2);
            assert!((node.gain_db - (-4.5)).abs() < 1e-2);
            assert!(v.error.is_none(), "{:?}", v.error);

            // Undo history preserves both Solo and the reconciled EQ parameter edit.
            assert!(v.enqueue(Request::Undo));
            let undo_solo = next_service_event(&v.service);
            v.receive(undo_solo);
            assert!(
                !v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed()
            );
            let eq_after_solo_undo = EqState::decode(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
            )
            .unwrap();
            let node_after_solo_undo = eq_after_solo_undo
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .unwrap();
            assert!((node_after_solo_undo.frequency_hz - 540.0).abs() < 1e-2);
            assert!(v.enqueue(Request::Undo));
            let undo_eq = next_service_event(&v.service);
            v.receive(undo_eq);
            let eq_after_second_undo = EqState::decode(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .state(),
            )
            .unwrap();
            let node_after_second_undo = eq_after_second_undo
                .nodes
                .iter()
                .find(|n| n.id == node_id)
                .unwrap();
            assert!((node_after_second_undo.frequency_hz - 120.0).abs() < 1e-2);
            v.audio = None;
        });
        drop(fresh_guard);
    }

    // 2. Paused transport: track-header Mute recovers, stays paused, reconciles
    // released EQ values, applies Mute once, and preserves committed edits.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        let other_faulted_id = device.value().saturating_add(99);
        let node_id = install_eq_node_and_strand_pair_commit(
            &mut app,
            &editor,
            device,
            other_faulted_id,
            (260.0, 2.0),
            (780.0, 6.0),
        );
        editor.update(&mut app, |v, _| {
            assert!(
                !v.audio_status()
                    .unwrap()
                    .playing
                    .load(std::sync::atomic::Ordering::Acquire)
            );
            v.toggle_mute(track);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            assert!(
                v.audio_pub.deferred_play.is_none(),
                "paused recovery must stay paused"
            );
            assert_eq!(
                v.status.as_str(),
                "restarting audio · mute will update when ready"
            );
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(v.status.as_str(), "updating mute");
            let eq_event = next_service_event(&v.service);
            v.receive(eq_event);
            let mute_event = next_service_event(&v.service);
            v.receive(mute_event);

            let state = v.state.as_ref().unwrap();
            let track_ref = state.project.track(track).unwrap();
            assert!(track_ref.muted(), "mute must be applied once");
            assert_eq!(v.displayed_track_switches(track_ref), (true, false, false));
            let decoded = EqState::decode(state.project.device(device).unwrap().state()).unwrap();
            let node = decoded.nodes.iter().find(|n| n.id == node_id).unwrap();
            assert!((node.frequency_hz - 780.0).abs() < 1e-2);
            assert!((node.gain_db - 6.0).abs() < 1e-2);
            assert!(v.audio_pub.deferred_play.is_none());
            assert!(v.error.is_none(), "{:?}", v.error);
            v.audio = None;
        });
        drop(fresh_guard);
    }

    // 3. Failure, replacement project, healthy-graph refusal, and unreconcilable plug-in edit.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        let other_faulted_id = device.value().saturating_add(99);
        let _node_id = install_eq_node_and_strand_pair_commit(
            &mut app,
            &editor,
            device,
            other_faulted_id,
            (300.0, 1.5),
            (620.0, -3.0),
        );
        // Healthy-graph path: when degraded_plugins is empty, ToggleSolo does
        // not trigger audio recovery; drain its worker reply before testing
        // degraded recovery failure.
        editor.update(&mut app, |v, _| {
            v.audio_status()
                .unwrap()
                .render_fault
                .store(false, std::sync::atomic::Ordering::Release);
            v.device_panel.degraded_plugins = Default::default();
            v.toggle_solo(track, false);
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            let healthy_solo = next_service_event(&v.service);
            v.receive(healthy_solo);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .soloed()
            );
            // Restore degraded state so ToggleSolo starts recovery.
            v.device_panel.degraded_plugins =
                crate::editor_backend::DegradedDevices::new(vec![other_faulted_id]);
            v.toggle_solo(track, false);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            // Second genuine failure surfaces an actionable terminal and leaves retry available.
            v.fail_audio_recovery("fixture recovery failure");
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert_eq!(
                v.status.as_str(),
                "audio unavailable · restart audio to restore playback"
            );
            assert!(
                v.error
                    .as_deref()
                    .is_some_and(|e| e.contains("interrupted parameter edit was not saved")),
                "expected unreconciled parameter accounting, got {:?}",
                v.error
            );
            v.audio = None;
        });
        drop(restarted);
        drop(old_guard);
    }

    // 3b. Active unreleased drag while degraded keeps normal edit_pending blocking.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, _restarted) =
            setup_degraded_device_recovery(&mut app);
        let first = NodeId::new(1)
            .unwrap()
            .parameter(NodeParameter::Frequency)
            .unwrap();
        let second = NodeId::new(1)
            .unwrap()
            .parameter(NodeParameter::Gain)
            .unwrap();
        editor.update(&mut app, |v, _| {
            v.begin_device_pair_gesture(
                device,
                first,
                second,
                ParameterPairValue {
                    first: ParameterValue::Float(120.0),
                    second: ParameterValue::Float(0.0),
                },
            )
            .unwrap();
            assert!(!v.device_panel.gesture.is_recovery_pending());
            v.toggle_solo(track, false);
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert_eq!(
                v.error.as_deref(),
                Some("finish the current edit before restarting audio")
            );
            v.audio = None;
        });
        drop(old_guard);
    }

    // 4. Opening a replacement project retires stranded recovery; late failed-graph
    // events cannot apply to the replacement project.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, _restarted) =
            setup_degraded_device_recovery(&mut app);
        let other_faulted_id = device.value().saturating_add(99);
        let node_id = install_eq_node_and_strand_pair_commit(
            &mut app,
            &editor,
            device,
            other_faulted_id,
            (300.0, 1.5),
            (620.0, -3.0),
        );
        editor.update(&mut app, |v, _| {
            v.toggle_mute(track);
            assert!(v.audio_pub.recovery.generation().is_some());
            assert!(v.audio_pub.recovery.deferred_edit.is_some());
            v.retire_audio_for_future_generation();
            v.project_generation += 1;
            assert!(v.audio_pub.recovery.generation().is_none());
            assert!(v.audio_pub.recovery.deferred_edit.is_none());
            assert!(!v.finish_audio_recovery_tick());
            let state = v.state.as_ref().unwrap();
            assert!(!state.project.track(track).unwrap().muted());
            let decoded = EqState::decode(state.project.device(device).unwrap().state()).unwrap();
            let node = decoded.nodes.iter().find(|n| n.id == node_id).unwrap();
            assert!((node.frequency_hz - 120.0).abs() < 1e-2);
            v.audio = None;
        });
        drop(old_guard);
    }

    // 5. Unreconcilable stranded plug-in edit is explicitly accounted for while Mute applies.
    {
        let mut app = cx.new_app();
        let (editor, track, device, old_guard, restarted) =
            setup_degraded_device_recovery(&mut app);
        let other_faulted_id = device.value().saturating_add(99);
        let _node_id = install_eq_node_and_strand_pair_commit(
            &mut app,
            &editor,
            device,
            other_faulted_id,
            (300.0, 1.5),
            (620.0, -3.0),
        );
        editor.update(&mut app, |v, _| {
            v.toggle_mute(track);
            let deferred = v
                .audio_pub
                .recovery
                .deferred_edit
                .as_mut()
                .expect("deferred mute");
            let stranded = deferred
                .stranded_gesture
                .as_mut()
                .expect("stranded gesture metadata");
            stranded.reconcilable = None;
            stranded.is_plugin = true;
        });
        let fresh_guard = finish_fresh_recovery_output(&mut app, &editor, &restarted, old_guard);
        editor.update(&mut app, |v, _| {
            assert_eq!(
                v.error.as_deref(),
                Some("interrupted plug-in parameter edit was not saved · audio restarted")
            );
            let mute_event = next_service_event(&v.service);
            v.receive(mute_event);
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .muted()
            );
            v.audio = None;
        });
        drop(fresh_guard);
    }
}

#[gpui::test]
fn save_offers_a_committed_copy_without_retrying_a_stranded_pair(app: &mut gpui::TestAppContext) {
    let _serial = hex_audio::worker_fixture::serial_output();
    let (editor, _, device, _old_output, _restarts) = setup_degraded_device_recovery(app);
    let files = crate::editor::test_environment::Environment::new().unwrap();
    let path = files.root().join("source.hex");
    editor.update(app, |view, _| {
        view.service.submit(Request::SaveNew(path.clone())).unwrap();
        let saved = next_service_event(&view.service);
        assert!(saved.save_complete && saved.error.is_none());
        view.receive(saved);
    });
    let original = std::fs::read(&path).unwrap();
    install_eq_node_and_strand_pair_commit(
        app,
        &editor,
        device,
        device.value() + 99,
        (900.0, 1.0),
        (1600.0, 2.0),
    );
    let committed = editor.read_with(app, |v, _| v.state.as_ref().unwrap().project.clone());
    let released = editor.read_with(app, |v, _| {
        v.device_panel.gesture.reconcilable_snapshot().unwrap()
    });
    for answer in ["cancel", "save committed copy…"] {
        editor.update(app, |v, cx| {
            v.save_project(cx);
            cx.notify();
        });
        app.run_until_parked();
        assert!(
            app.has_pending_prompt(),
            "a refused release must offer a committed copy"
        );
        assert!(editor.read_with(app, |v, _| !v.device_panel.gesture.has_pending_requests()));
        app.simulate_prompt_answer(answer);
        app.run_until_parked();
        if answer == "save committed copy…" {
            let deadline = crate::test_wait::hang_deadline();
            while app.pending_save_options().is_none() {
                assert!(Instant::now() < deadline, "copy picker did not open");
                editor.update(app, |v, cx| {
                    v.tick(cx);
                    cx.notify();
                });
                app.run_until_parked();
                std::thread::yield_now();
            }
            // Drive the receipt here. The normal poll also handles audio and
            // session events, either of which can replace the status text.
            editor.update(app, |v, _| v.diagnostics.poll_cadence = Default::default());
            let destination = files.root().join("copy.hex");
            app.simulate_new_path_selection(|_| Some(destination));
            app.run_until_parked();
            editor.update(app, |v, _| {
                assert_eq!(v.status, "saving committed copy", "{:?}", v.error);
                let deadline = crate::test_wait::hang_deadline();
                while !v.poll_committed_copy() {
                    assert!(
                        Instant::now() < deadline,
                        "session did not return the copy receipt"
                    );
                    std::thread::yield_now();
                }
                assert!(v.error.is_none(), "{:?}", v.error);
                assert!(
                    v.status.starts_with("committed copy saved · "),
                    "{}",
                    v.status
                );
            });
            assert_eq!(
                hex_storage::load(files.root().join("copy").join("copy.hex")).unwrap(),
                *committed
            );
        }
        assert_eq!(std::fs::read(&path).unwrap(), original);
        editor.read_with(app, |v, _| {
            assert_eq!(
                v.device_panel.gesture.reconcilable_snapshot(),
                Some(released)
            );
            assert_eq!(v.state.as_ref().unwrap().project, committed);
            assert!(!v.persistence.saving_project);
        });
    }
}

#[gpui::test]
fn single_degraded_vst3_isolates_unrelated_edits_and_stop_from_teardown(
    cx: &mut gpui::TestAppContext,
) {
    let _output_serial = hex_audio::worker_fixture::serial_output();
    let (editor, track, device, old_guard, restarted) = setup_degraded_device_recovery(cx);
    let healthy_vst3_id = device.value().saturating_add(10);
    let faulted_vst3_id = device.value().saturating_add(20);
    editor.update(cx, |v, _| {
        // Clear the output-level render fault so ONLY a single VST3 plugin is degraded.
        let status = v.audio_status().unwrap();
        status
            .render_fault
            .store(false, std::sync::atomic::Ordering::Release);
        status
            .device_fault
            .store(false, std::sync::atomic::Ordering::Release);
        status
            .playing
            .store(true, std::sync::atomic::Ordering::Release);
        v.device_panel.plugin_editor_windows = vec![healthy_vst3_id];
        v.device_panel.degraded_plugins = crate::editor_backend::DegradedDevices::with_reasons(
            vec![faulted_vst3_id],
            vec![(faulted_vst3_id, "vst3 helper exited".into())],
        );

        let tracks = hex_project::TrackSelectionIds::new(&[track]).unwrap();
        let unrelated_requests = [
            Request::Edit(Command::from(hex_project::TrackCommand::ToggleMute(track))),
            Request::Edit(Command::from(hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: false,
            })),
            Request::Edit(Command::from(hex_project::TrackCommand::ToggleSoloTracks {
                tracks: tracks.clone(),
                exclusive: false,
            })),
            Request::Edit(Command::from(hex_project::TrackCommand::ToggleTracksMute(
                tracks,
            ))),
            Request::Edit(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.75,
            })),
            Request::Edit(Command::from(hex_project::TrackCommand::Balance {
                track,
                balance: -0.25,
            })),
            Request::Edit(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: true,
            })),
            Request::Edit(Command::from(hex_project::TrackCommand::AddTrack {
                name: "other".into(),
            })),
            Request::Edit(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_engine::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            })),
            Request::Undo,
            Request::Redo,
        ];
        for request in &unrelated_requests {
            assert_eq!(
                v.recoverable_graph_edit(request),
                None,
                "single degraded VST3 must not trigger full-engine recovery for {request:?}"
            );
        }

        // Submitting unrelated edits (ToggleMute, ToggleSolo, Gain, AddTrack, Undo, Redo)
        // must NOT trigger recover_audio(), stop playback, or close healthy VST3 editors.
        let identity = v.audio.as_ref().unwrap().control.output_identity();
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleMute(track)
        ))));
        let muted = next_service_event(&v.service);
        v.receive(muted);
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::ToggleSolo {
                track,
                exclusive: false,
            }
        ))));
        let soloed = next_service_event(&v.service);
        v.receive(soloed);
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::Gain { track, gain: 0.5 }
        ))));
        let gained = next_service_event(&v.service);
        v.receive(gained);
        assert!(v.enqueue(Request::Undo));
        let undone = next_service_event(&v.service);
        v.receive(undone);
        assert!(v.enqueue(Request::Redo));
        let redone = next_service_event(&v.service);
        v.receive(redone);

        assert!(v.audio_pub.recovery.generation().is_none());
        assert!(v.audio_pub.pending_restart_request.is_none());
        assert_eq!(
            v.audio.as_ref().unwrap().control.output_identity(),
            identity
        );
        assert!(v.audio_status().unwrap().playing.load(Acquire));
        assert_eq!(v.device_panel.plugin_editor_windows, vec![healthy_vst3_id]);
        assert!(
            restarted.try_recv().is_err(),
            "no audio restart must be requested for unrelated edits"
        );

        // Pressing Stop with a single degraded VST3 uses RestoreStoppedPlayback
        // rather than tearing down the audio output.
        v.stop();
        assert!(v.audio_pub.recovery.generation().is_none());
        assert!(v.audio_pub.pending_restart_request.is_none());
        assert!(
            restarted.try_recv().is_err(),
            "Stop with a single degraded VST3 must not trigger full audio restart"
        );
        v.audio = None;
    });
    drop(old_guard);
}

#[gpui::test]
fn toggle_play_during_stopped_restore_defers_instead_of_refusing_with_applying_edit_error(
    cx: &mut gpui::TestAppContext,
) {
    let (mut guard, audio) = FixtureOutputGuard::open();
    let project = hex_project::Project::new(48_000).unwrap();
    let (_, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
    editor.update(cx, |v, _| {
        v.audio = Some(audio);
        v.settings.playback.loading = false;
        v.audio_pub.stopped_playback_restore =
            Some(super::super::audio_admission::StoppedPlaybackRestore::Preparing);
        // Simulate the active stopped-edit fence set during stopped VST3 restore,
        // which makes `section_install_pending()` true via `status.stopped_edit_pending()`.
        let fence = guard
            .output
            .as_mut()
            .unwrap()
            .publication
            .control()
            .unwrap()
            .request_arrangement_edit_fence(0, 1)
            .unwrap();
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(v.section_install_pending());

        // First Play during stopped restore defers cleanly without an error.
        v.toggle_play();
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
        assert!(v.audio_pub.deferred_play.is_some());
        assert!(v.status.contains("playback starts when ready"));

        // Second Play while still restoring cancels the deferred start cleanly.
        v.toggle_play();
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
        assert!(v.audio_pub.deferred_play.is_none());
        assert_eq!(v.status, "playback start cancelled");

        // Re-request Play, then finish the stopped restore -> playback starts.
        v.toggle_play();
        assert!(v.audio_pub.deferred_play.is_some());
        v.audio_pub.stopped_playback_restore = None;
        // While the callback still holds the stopped-edit fence, deferred play waits
        // without popping or setting an error.
        assert!(!v.tick_deferred_play());
        assert!(v.audio_pub.deferred_play.is_some());
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);

        guard
            .output
            .as_mut()
            .unwrap()
            .publication
            .control()
            .unwrap()
            .release_stopped_edit_fence(fence);
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(!v.section_install_pending());
        assert!(v.tick_deferred_play());
        assert!(v.audio_pub.deferred_play.is_none());
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(
            v.audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire),
            "deferred play must start once stopped restore settles"
        );
        v.audio = None;
    });
    drop(guard);
}

#[gpui::test]
fn stream_action_cancelled_receipt_clears_seek_without_error_while_real_rejections_still_report(
    cx: &mut gpui::TestAppContext,
) {
    let (guard, audio) = FixtureOutputGuard::open();
    let project = hex_project::Project::new(48_000).unwrap();
    let (_, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
    editor.update(cx, |v, _| {
        v.audio = Some(audio);
        v.status = "paused".into();
        v.error = None;
        v.audio_pub.pending_seek_ticket = Some(418);
        let mut batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        batch[0] = Some(hex_audio::prepared::ActionOutcomeReceipt {
            ticket: 418,
            outcome: hex_audio::prepared::ActionOutcome::Rejected(
                hex_engine::PlaybackActionRejection::StreamActionCancelled,
            ),
        });
        v.reconcile_audio_outcomes_for_tick(false, None, true, batch, None);
        assert!(v.audio_pub.pending_seek_ticket.is_none());
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
        assert_eq!(v.status, "paused");

        // Real rejections (e.g. StreamActionBusy) must still surface status and error.
        v.audio_pub.pending_seek_ticket = Some(419);
        let mut real_batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        real_batch[0] = Some(hex_audio::prepared::ActionOutcomeReceipt {
            ticket: 419,
            outcome: hex_audio::prepared::ActionOutcome::Rejected(
                hex_engine::PlaybackActionRejection::StreamActionBusy,
            ),
        });
        v.reconcile_audio_outcomes_for_tick(false, None, true, real_batch, None);
        assert!(v.audio_pub.pending_seek_ticket.is_none());
        assert_eq!(v.status, "seek was not applied");
        assert!(v.error.is_some());
        v.audio = None;
    });
    drop(guard);
}

#[gpui::test]
fn toggle_play_defers_while_audio_publication_pending_and_retries_stream_action_busy_boundedly(
    cx: &mut gpui::TestAppContext,
) {
    let (mut guard, audio) = FixtureOutputGuard::open();
    let project = hex_project::Project::new(48_000).unwrap();
    let (_, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
    // Submit a real pending publication without rendering the callback yet.
    let pending_playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
    guard
        .output
        .as_mut()
        .unwrap()
        .publication
        .control()
        .unwrap()
        .publish(pending_playback)
        .unwrap();

    editor.update(cx, |v, _| {
        v.audio = Some(audio);
        assert!(v.audio_publication_pending());

        // 1. Pressing play while publication_in_flight() is true defers instead of firing into StreamActionBusy.
        v.toggle_play();
        assert!(
            v.audio_pub.deferred_toggle_play.is_some(),
            "play start must defer while publication_in_flight is set"
        );
        assert!(v.audio_pub.pending_seek_ticket.is_none());
        assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
        // Tick while publication_in_flight stays true keeps deferral intact.
        assert!(!v.tick_deferred_toggle_play_and_metadata_seek());
        assert!(v.audio_pub.deferred_toggle_play.is_some());
    });

    // Rendering one audio callback installs the publication and clears publication_in_flight.
    guard
        .backend
        .as_mut()
        .unwrap()
        .render(&mut [[0.0; 2]; 64])
        .unwrap();

    editor.update(cx, |v, _| {
        assert!(!v.audio_publication_pending());
        v.audio_pub.deferred_toggle_play = None;

        // 2. If a play-start ticket races a publication and returns StreamActionBusy,
        //    it re-defers cleanly without surfacing "seek was not applied" or an error.
        v.error = None;
        v.audio_pub.pending_seek_ticket = Some(407);
        v.audio_pub.pending_play_start_retry = Some(super::super::PendingPlayStartRetry {
            ticket: 407,
            generation: v.project_generation,
            frame: 5_921_119,
            retries_remaining: 2,
            fade: hex_engine::PlaybackStartFade::Audition,
        });
        let mut busy_batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        busy_batch[0] = Some(hex_audio::prepared::ActionOutcomeReceipt {
            ticket: 407,
            outcome: hex_audio::prepared::ActionOutcome::Rejected(
                hex_engine::PlaybackActionRejection::StreamActionBusy,
            ),
        });
        v.reconcile_audio_outcomes_for_tick(false, None, true, busy_batch, None);
        assert!(v.audio_pub.pending_seek_ticket.is_none());
        assert!(
            v.error.is_none(),
            "retryable StreamActionBusy must not error: {:?}",
            v.error
        );
        let deferred = v
            .audio_pub
            .deferred_toggle_play
            .expect("StreamActionBusy on play start must defer a retry");
        assert_eq!(deferred.frame, 5_921_119);
        assert_eq!(deferred.busy_retries_remaining, 1);

        // 3. Once the retry budget is exhausted (retries_remaining == 0), StreamActionBusy still reports.
        v.audio_pub.deferred_toggle_play = None;
        v.audio_pub.pending_seek_ticket = Some(408);
        v.audio_pub.pending_play_start_retry = Some(super::super::PendingPlayStartRetry {
            ticket: 408,
            generation: v.project_generation,
            frame: 5_921_119,
            retries_remaining: 0,
            fade: hex_engine::PlaybackStartFade::Audition,
        });
        let mut final_batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        final_batch[0] = Some(hex_audio::prepared::ActionOutcomeReceipt {
            ticket: 408,
            outcome: hex_audio::prepared::ActionOutcome::Rejected(
                hex_engine::PlaybackActionRejection::StreamActionBusy,
            ),
        });
        v.reconcile_audio_outcomes_for_tick(false, None, true, final_batch, None);
        assert!(v.audio_pub.deferred_toggle_play.is_none());
        assert_eq!(v.status, "seek was not applied");
        assert!(v.error.is_some());
        v.audio = None;
    });
    drop(guard);
}

#[gpui::test]
fn toggle_play_pauses_device_gesture_change_previews_until_play_start_lands(
    cx: &mut gpui::TestAppContext,
) {
    use hex_lattice_contract::ParameterValue;
    use hex_session::device_gesture::{GestureAck, GesturePhase, GestureTarget};

    let mut editor_doc =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
    let hex_project::Created::Track(track) = editor_doc
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "lead".into(),
            },
        ))
        .unwrap()
    else {
        panic!("track");
    };
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        editor_doc.project().clone(),
        std::sync::Arc::default(),
    );
    let (project_generation, editor_revision) = editor.update(cx, |v, _| {
        let initial = next_service_event(&v.service).state;
        let rev = initial.revision;
        let generation = v.project_generation;
        v.state = Some(Arc::clone(&initial));
        (generation, rev)
    });
    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let initial_playback = Playback::new(hex_engine::Project::new(48_000, Vec::new()).unwrap());
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    control
        .publish_with_admission_and_source_on_control(
            initial_playback,
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.bind_resident_transport(project_generation);
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let audio = EditorAudio {
        control: client,
        sample_rate: 48_000,
        label: "gesture play-start fixture".into(),
        spectrum_error: None,
        mode: hex_session::DocumentAudioMode::Resident,
    };
    let guard = FixtureOutputGuard {
        backend: Some(backend),
        output: Some(output),
    };

    editor.update(cx, |v, _| {
        v.audio = Some(audio);
        v.settings.playback.loading = false;
        v.audio_pub.stopped_playback_restore = None;
        assert!(v.normal_start_source().is_some());
        let key = v
            .device_panel
            .gesture
            .begin(
                v.project_generation,
                GestureTarget::TrackGain { track },
                ParameterValue::Float(1.0),
            )
            .unwrap();
        let begin_req = v.device_panel.gesture.next_request().unwrap();
        assert_eq!(begin_req.phase(), GesturePhase::Begin);
        v.device_panel.gesture.mark_submitted();
        assert!(v.device_panel.gesture.acknowledge(&GestureAck {
            key,
            sequence: begin_req.sequence(),
            phase: GesturePhase::Begin,
            accepted: true,
            preview_retained: false,
            source_lost: false,
            reason: None,
        }));

        // Submit one Change preview so the gesture has a live worker request in flight.
        v.device_panel
            .gesture
            .change(ParameterValue::Float(0.6))
            .unwrap();
        let change_1 = v.device_panel.gesture.next_request().unwrap();
        assert_eq!(change_1.phase(), GesturePhase::Change);
        v.device_panel.gesture.mark_submitted();
        assert!(v.device_panel.gesture.has_submitted_request());

        // Pressing Spacebar while a gesture preview is in flight defers instead
        // of racing PlayFrom against the worker's upcoming preview publication.
        v.toggle_play();
        assert!(
            v.audio_pub.deferred_toggle_play.is_some(),
            "play start must defer while a gesture preview request is in flight"
        );
        assert!(v.audio_pub.pending_seek_ticket.is_none());

        // Acknowledging change_1 frees the gesture slot, while newer pointer
        // changes keep coalescing without being submitted ahead of PlayFrom.
        v.device_panel
            .gesture
            .change(ParameterValue::Float(0.7))
            .unwrap();
        assert!(v.device_panel.gesture.acknowledge(&GestureAck {
            key,
            sequence: change_1.sequence(),
            phase: GesturePhase::Change,
            accepted: true,
            preview_retained: false,
            source_lost: false,
            reason: None,
        }));
        assert!(!v.device_panel.gesture.has_submitted_request());
        assert!(
            !v.pump_device_gesture(),
            "Change previews must pause while deferred_toggle_play is active"
        );
        assert!(!v.device_panel.gesture.has_submitted_request());

        // Further pointer moves still coalesce cleanly in latest_change.
        v.device_panel
            .gesture
            .change(ParameterValue::Float(0.8))
            .unwrap();
        assert!(!v.pump_device_gesture());

        // Tick dispatches PlayFrom once no publication or submitted gesture is in flight.
        assert!(v.tick_deferred_toggle_play_and_metadata_seek());
        let play_ticket = v
            .audio_pub
            .pending_seek_ticket
            .expect("deferred play start must dispatch PlayFrom");
        assert!(v.audio_pub.pending_play_start_retry.is_some());
        assert!(
            !v.pump_device_gesture(),
            "Change previews must stay held while PlayFrom ticket is in flight"
        );

        // Once PlayFrom applies, the coalesced Change(0.8) resumes immediately.
        let mut applied_batch = [None; hex_audio::prepared::ACTION_OUTCOME_CAPACITY];
        applied_batch[0] = Some(hex_audio::prepared::ActionOutcomeReceipt {
            ticket: play_ticket,
            outcome: hex_audio::prepared::ActionOutcome::Applied,
        });
        v.reconcile_audio_outcomes_for_tick(false, None, true, applied_batch, None);
        assert!(v.audio_pub.pending_play_start_retry.is_none());
        assert!(
            v.device_panel.gesture.has_submitted_request(),
            "held coalesced Change preview must resume once PlayFrom applies"
        );
        assert_eq!(
            v.device_panel.gesture.snapshot().map(|s| s.value),
            Some(ParameterValue::Float(0.8))
        );
        v.audio = None;
    });
    drop(guard);
}

#[gpui::test]
fn native_latency_rebuild_waits_for_stopped_edit_fence_before_resuming_or_seeking(
    cx: &mut gpui::TestAppContext,
) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision};
    for resume in [true, false] {
        let (mut guard, audio) = FixtureOutputGuard::open();
        let project = hex_project::Project::new(48_000).unwrap();
        let (_, editor) =
            super::super::clip_drag_ui_test::editor_window(cx, project, std::sync::Arc::default());
        editor.update(cx, |v, _| {
            let output_id = audio.control.output_identity().unwrap();
            v.audio = Some(audio);
            let revision = v.state.as_ref().unwrap().revision;
            v.audio_pub.applied_project_revision = Some(revision);
            v.audio_pub.stopped_playback_restore = None;
            v.audio_pub.latency_rebuild = Some(LatencyRebuild::Restoring {
                project: ProjectRevision {
                    generation: v.project_generation,
                    revision,
                },
                output: output_id,
                frame: 256,
                resume,
                runtime_audio: Some(1),
                installed: true,
            });
            let fence = guard
                .output
                .as_mut()
                .unwrap()
                .publication
                .control()
                .unwrap()
                .request_arrangement_edit_fence(0, 1)
                .unwrap();
            guard
                .backend
                .as_mut()
                .unwrap()
                .render(&mut [[0.0; 2]; 64])
                .unwrap();
            assert!(v.section_install_pending());

            // While the stopped-edit fence is still held after graph install,
            // latency rebuild keeps waiting without setting an error or dropping resume.
            assert!(!v.tick_latency_rebuild());
            assert!(v.audio_pub.latency_rebuild.is_some());
            assert!(v.error.is_none(), "unexpected error: {:?}", v.error);

            guard
                .output
                .as_mut()
                .unwrap()
                .publication
                .control()
                .unwrap()
                .release_stopped_edit_fence(fence);
            guard
                .backend
                .as_mut()
                .unwrap()
                .render(&mut [[0.0; 2]; 64])
                .unwrap();
            assert!(!v.section_install_pending());

            assert!(v.tick_latency_rebuild());
            assert!(v.audio_pub.latency_rebuild.is_none());
            assert!(v.error.is_none(), "unexpected error: {:?}", v.error);
            guard
                .backend
                .as_mut()
                .unwrap()
                .render(&mut [[0.0; 2]; 64])
                .unwrap();
            let status = v.audio_status().unwrap();
            assert_eq!(
                status.playing.load(Acquire),
                resume,
                "resume={resume} must match playing state after fence release"
            );
            v.audio = None;
        });
        drop(guard);
    }
}

#[gpui::test]
fn metronome_stays_enabled_when_pressing_play_across_stopped_restore_and_fresh_install(
    cx: &mut gpui::TestAppContext,
) {
    let _serial = hex_audio::worker_fixture::serial_output();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &hex_project::Project::new(48_000).unwrap(),
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let make_metronome_playback =
        || Playback::try_from_prepared_with_session(Arc::clone(&prepared)).unwrap();

    let (mut output, mut backend) =
        hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
    let (_, editor) = super::super::clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let (project_generation, editor_revision) = editor.update(cx, |v, _| {
        let initial = next_service_event(&v.service).state;
        let rev = initial.revision;
        let generation = v.project_generation;
        v.state = Some(Arc::clone(&initial));
        (generation, rev)
    });
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    control
        .publish_with_admission_and_source_on_control(
            make_metronome_playback(),
            hex_audio::prepared::PublicationPolicy::InstallFreshRuntime,
            hex_engine::AudioSourceContext {
                project_generation,
                editor_revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let mut client = output.take_client().unwrap();
    client.bind_resident_transport(project_generation);
    backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let audio = EditorAudio {
        control: client,
        sample_rate: 48_000,
        label: "metronome restore fixture".into(),
        spectrum_error: None,
        mode: hex_session::DocumentAudioMode::Resident,
    };
    let mut guard = FixtureOutputGuard {
        backend: Some(backend),
        output: Some(output),
    };

    editor.update(cx, |v, _| {
        v.audio = Some(audio);
        v.settings.playback.loading = false;
        v.audio_pub.stopped_playback_restore = None;

        // 1. User turns the metronome ON.
        assert!(!v.metronome_enabled());
        v.toggle_metronome();
        assert_eq!(v.audio_pub.desired_metronome, Some(true));
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(v.metronome_enabled());
        v.audio_pub.pending_metronome_ticket = None;

        // 2. Simulate an unconditional fresh runtime install (e.g. stopped VST3
        //    restore or audio recovery) that installs a fresh Playback with
        //    metronome off while a deferred PlayFrom is queued to start.
        guard
            .output
            .as_mut()
            .unwrap()
            .publication
            .control()
            .unwrap()
            .publish_with_admission_and_source_on_control(
                make_metronome_playback(),
                hex_audio::prepared::PublicationPolicy::InstallFreshRuntime,
                hex_engine::AudioSourceContext {
                    project_generation,
                    editor_revision,
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(!v.metronome_enabled());

        v.audio_pub.deferred_play = Some((
            PlaybackAction::Transport(PlaybackCommand::PlayFromWithNoteChase {
                frame: 0,
                note_chase: hex_engine::NoteChase::On,
                fade: hex_engine::PlaybackStartFade::Audition,
            }),
            None,
            v.project_generation,
        ));
        assert!(v.tick_deferred_play());
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(
            v.audio_status().unwrap().playing.load(Acquire),
            "deferred Play must start playback"
        );
        assert!(
            v.metronome_enabled(),
            "metronome must remain ON when starting playback after a fresh install"
        );
        v.audio_pub.pending_metronome_ticket = None;

        // 3. Turning the metronome OFF explicitly updates desired_metronome and stays OFF.
        v.toggle_metronome();
        assert_eq!(v.audio_pub.desired_metronome, Some(false));
        guard
            .backend
            .as_mut()
            .unwrap()
            .render(&mut [[0.0; 2]; 64])
            .unwrap();
        assert!(!v.metronome_enabled());
        v.audio_pub.pending_metronome_ticket = None;
        assert!(!v.tick_desired_metronome());

        v.audio = None;
    });
    drop(guard);
}
