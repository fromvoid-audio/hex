use super::*;
use gpui::TestAppContext;
use hex_engine::{PlaybackAction, PlaybackCommand};
use std::sync::Arc;

fn editor(cx: &mut TestAppContext) -> gpui::Entity<EditorView> {
    super::super::rendered_test_fixture::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    )
    .1
}

fn open_applied_source(
    cx: &mut TestAppContext,
    commands: Vec<hex_project::Command>,
) -> super::super::worker_ui_fixture::WorkerUiFixture {
    let fixture =
        super::super::worker_ui_fixture::open_with_section_support(cx, commands, false, true);
    fixture.editor.read_with(cx, |view, _| {
        assert!(
            view.normal_start_source().is_some(),
            "fixture requires an installed source witness"
        );
    });
    fixture
}

fn reload_off(view: &mut EditorView, cx: &mut Context<EditorView>) {
    hex_preferences::save_playback_preferences(
        view.settings.playback.path.as_ref().unwrap(),
        PlaybackPreferences {
            note_chase: false,
            ..PlaybackPreferences::default()
        },
    )
    .unwrap();
    view.settings.playback.loading = true;
    view.test_probes.last_transport_command = None;
    view.start_playback_preferences_load(cx);
}

fn finish_load(editor: &gpui::Entity<EditorView>, cx: &mut TestAppContext) {
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.settings.playback.loading) {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "real playback preferences load did not finish"
        );
    }
}

#[gpui::test]
fn real_loader_keeps_latest_captured_start_and_never_admits_placeholder_on(
    cx: &mut TestAppContext,
) {
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 123,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        view.toggle_play();
        let source = view.normal_start_source().unwrap();
        view.queue_applied_source_play(456, source, false);
        assert!(view.settings.playback.pending.is_some());
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert!(!view.settings.playback.preferences.note_chase);
        assert!(view.settings.playback.pending.is_none());
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFromWithNoteChase {
                frame: 456,
                note_chase: NoteChase::Off,
                fade: hex_engine::PlaybackStartFade::Audition
            },)
        );
    });
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(std::sync::atomic::Ordering::Acquire));
        assert!(status.position.load(std::sync::atomic::Ordering::Acquire) >= 456);
    });
    fixture.finish(cx);
}

#[gpui::test]
fn loading_start_is_cancelled_by_second_toggle_stop_history_and_raw_action(
    cx: &mut TestAppContext,
) {
    let fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    for cancel in ["toggle", "stop", "history", "raw"] {
        editor.update(cx, |view, cx| {
            reload_off(view, cx);
            view.toggle_play();
            assert!(view.settings.playback.pending.is_some());
            match cancel {
                "toggle" => view.toggle_play(),
                "stop" => view.stop(),
                "history" => view.request_history_playback(0),
                _ => view.queue_audio_command(PlaybackCommand::Seek(0)),
            }
            assert!(view.settings.playback.pending.is_none());
            if cancel == "toggle" {
                assert_eq!(view.status.as_str(), "playback start cancelled");
            }
            view.test_probes.last_transport_command = None;
        });
        finish_load(&editor, cx);
        editor.read_with(cx, |view, _| {
            assert_eq!(view.test_probes.last_transport_command, None)
        });
    }
    fixture.finish(cx);
}

#[gpui::test]
fn loading_start_refuses_changed_revision_and_real_applied_source_loss(cx: &mut TestAppContext) {
    let first = open_applied_source(cx, Vec::new());
    let editor = first.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        view.queue_normal_play(123);
        let revision = view.state.as_ref().unwrap().revision;
        view.service
            .submit(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::ClipCommand::AddScene {
                    name: "later".into(),
                }),
            ))
            .unwrap();
        let deadline = crate::test_wait::hang_deadline();
        let event = loop {
            if let Ok(event) = view.service.try_event() {
                break event;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(event.state.revision > revision);
        // Supply the real next canonical snapshot at this intent boundary.
        // ViewState deliberately is not cloneable or mutable through its Arc.
        view.state = Some(event.state);
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.error.as_ref().unwrap().contains("target changed"));
    });

    first.finish(cx);
    let mut fixture = open_applied_source(cx, Vec::new());
    fixture.editor.update(cx, |view, cx| {
        reload_off(view, cx);
        assert!(view.normal_start_source().is_some());
        view.queue_normal_play(123);
        view.audio = None;
    });
    finish_load(&fixture.editor, cx);
    fixture.editor.read_with(cx, |view, _| {
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.error.as_ref().unwrap().contains("source changed"));
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    fixture.finish(cx);
}

#[gpui::test]
fn real_save_changes_policy_only_after_success_and_preserves_failed_bytes(cx: &mut TestAppContext) {
    let editor = editor(cx);
    editor.update(cx, |view, cx| {
        assert!(view.settings.playback.preferences.note_chase);
        view.save_note_chase(false, cx);
        assert!(view.settings.playback.saving);
        assert!(view.settings.playback.preferences.note_chase);
    });
    let deadline = crate::test_wait::hang_deadline();
    while editor.read_with(cx, |view, _| view.settings.playback.saving) {
        cx.run_until_parked();
        assert!(std::time::Instant::now() < deadline);
    }
    editor.update(cx, |view, cx| {
        assert!(!view.settings.playback.preferences.note_chase);
        std::fs::write(
            view.settings.playback.path.as_ref().unwrap(),
            b"malformed original",
        )
        .unwrap();
        view.save_note_chase(true, cx);
        assert!(!view.settings.playback.preferences.note_chase);
    });
    while editor.read_with(cx, |view, _| view.settings.playback.saving) {
        cx.run_until_parked();
        assert!(std::time::Instant::now() < deadline);
    }
    editor.read_with(cx, |view, _| {
        assert!(!view.settings.playback.preferences.note_chase);
        assert!(view.settings.playback.error.is_some());
        assert_eq!(
            std::fs::read(view.settings.playback.path.as_ref().unwrap()).unwrap(),
            b"malformed original"
        );
    });
}

#[gpui::test]
fn malformed_real_load_preserves_bytes_and_drops_waiting_start(cx: &mut TestAppContext) {
    let fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        std::fs::write(
            view.settings.playback.path.as_ref().unwrap(),
            b"malformed original",
        )
        .unwrap();
        view.settings.playback.loading = true;
        view.test_probes.last_transport_command = None;
        view.start_playback_preferences_load(cx);
        view.toggle_play();
        assert!(view.settings.playback.pending.is_some());
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert!(!view.settings.playback.writable);
        assert!(view.settings.playback.error.is_some());
        assert!(view.settings.playback.pending.is_none());
        assert_eq!(view.test_probes.last_transport_command, None);
        assert_eq!(
            std::fs::read(view.settings.playback.path.as_ref().unwrap()).unwrap(),
            b"malformed original"
        );
    });
    fixture.finish(cx);
}

#[gpui::test]
fn real_loader_captures_session_scene_launch_policy_before_queueing(cx: &mut TestAppContext) {
    let mut fixture = open_applied_source(
        cx,
        vec![hex_project::Command::from(
            hex_project::ClipCommand::AddScene {
                name: "scene".into(),
            },
        )],
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        let state = view.state.as_ref().unwrap();
        let scene = state.project.scenes()[0].id();
        let revision = state.revision;
        view.queue_session_launch_batch(
            hex_engine::SessionPlaybackCommand::LaunchScene {
                scene,
                quantization: hex_engine::LaunchQuantization::Immediate,
            },
            revision,
        );
        assert!(view.settings.playback.pending.is_some());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
    finish_load(&editor, cx);
    editor.update(cx, |view, cx| {
        assert!(view.settings.playback.pending.is_none());
        assert!(matches!(
            view.audio_pub
                .pending_audio_commands
                .front()
                .unwrap()
                .action,
            PlaybackAction::LaunchAndPlay(
                hex_engine::SessionPlaybackCommand::LaunchSceneWithNoteChase {
                    note_chase: NoteChase::Off,
                    ..
                }
            ),
        ));
        view.tick(cx);
    });
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        assert!(
            view.audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        );
    });
    fixture.finish(cx);
}

#[gpui::test]
fn plugin_space_uses_saved_off_after_real_load_and_callback(cx: &mut TestAppContext) {
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 256,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        let (sender, receiver) = std::sync::mpsc::channel();
        view.audio_pub.audio_events = receiver;
        sender
            .send(crate::EditorAudioEvent::PluginEditorShortcut {
                project_generation: view.project_generation,
                shortcut: crate::EditorShortcut::TransportToggle,
            })
            .unwrap();
        assert!(view.poll_editor_audio_events(cx));
        assert!(view.settings.playback.pending.is_some());
        assert_eq!(view.test_probes.last_transport_command, None);
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFromWithNoteChase {
                frame: 256,
                note_chase: NoteChase::Off,
                fade: hex_engine::PlaybackStartFade::Audition
            }),
        )
    });
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(std::sync::atomic::Ordering::Acquire));
        assert!(status.position.load(std::sync::atomic::Ordering::Acquire) >= 256);
    });
    fixture.finish(cx);
}

#[gpui::test]
fn unknown_or_temporarily_ineligible_gesture_never_adopts_a_later_source(cx: &mut TestAppContext) {
    let fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    for blocked in ["missing", "queued", "stopped"] {
        editor.update(cx, |view, cx| {
            reload_off(view, cx);
            assert!(view.normal_start_source().is_some());
            match blocked {
                "missing" => {
                    let output = view.audio.take();
                    view.queue_normal_play(123);
                    view.audio = output;
                }
                "queued" => {
                    view.audio_pub.pending_audio_commands.push_back(
                        super::super::session_grid::PendingPlaybackAction {
                            action: PlaybackAction::SetMetronome(false),
                            generation: view.project_generation,
                            revision: None,
                            intent_token: None,
                        },
                    );
                    view.toggle_play();
                    view.audio_pub.pending_audio_commands.clear();
                }
                _ => {
                    view.audio_pub.stopped_playback_restore =
                        Some(super::super::audio_admission::StoppedPlaybackRestore::Preparing);
                    view.toggle_play();
                    view.audio_pub.stopped_playback_restore = None;
                }
            }
            assert!(view.settings.playback.pending.is_none());
            assert!(
                view.normal_start_source().is_some(),
                "the source becomes eligible later"
            );
        });
        finish_load(&editor, cx);
        editor.read_with(cx, |view, _| {
            assert_eq!(view.test_probes.last_transport_command, None);
            assert!(view.audio_pub.pending_audio_commands.is_empty());
        });
    }
    fixture.finish(cx);
}

#[gpui::test]
fn waiting_start_cannot_attach_to_a_replacement_recovery_generation(cx: &mut TestAppContext) {
    let fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        let old = view.audio_pub.recovery.begin(123).unwrap();
        view.toggle_play();
        assert!(matches!(view.settings.playback.pending.as_ref().unwrap().source, StartSource::Recovery(generation) if generation == old));
        view.audio_pub.recovery.fail();
        let new = view.audio_pub.recovery.begin(456).unwrap();
        assert_ne!(old, new);
    });
    finish_load(&editor, cx);
    editor.update(cx, |view, _| {
        assert!(view.settings.playback.pending.is_none());
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.error.as_ref().unwrap().contains("source changed"));
        view.audio_pub.recovery.fail();
    });
    fixture.finish(cx);
}

#[gpui::test]
fn ordinary_fresh_playing_seek_captures_off_while_stopped_positioning_keeps_on(
    cx: &mut TestAppContext,
) {
    let fixture = super::super::worker_ui_fixture::open_feedback(cx, true, false);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        view.request_prepared_seek(256, true);
        assert!(view.settings.playback.pending.is_some());
        assert!(view.audio_pub.prepared_seek.is_none());
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        let pending = view.audio_pub.prepared_seek.as_ref().unwrap();
        assert_eq!(pending.note_chase, NoteChase::Off);
        assert_eq!(pending.destination_frame, 256);
        assert!(pending.start_playing);
    });
    fixture.finish(cx);
    let fixture = super::super::worker_ui_fixture::open_feedback(cx, true, false);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        reload_off(view, cx);
        view.request_prepared_seek(0, false);
        assert!(view.settings.playback.pending.is_none());
        let positioning = view.audio_pub.prepared_seek.as_ref().unwrap();
        assert_eq!(positioning.note_chase, NoteChase::On);
        assert!(!positioning.start_playing);
    });
    finish_load(&editor, cx);
    fixture.finish(cx);
}

#[gpui::test]
fn saved_off_toggle_waits_for_exact_prepared_recovery_ack_before_silent_start(
    cx: &mut TestAppContext,
) {
    use std::sync::atomic::Ordering::Acquire;
    let mut fixture = super::super::worker_ui_fixture::open_feedback(cx, true, false);
    let editor = fixture.editor.clone();
    let (generation, request, predecessor) = editor.update(cx, |view, cx| {
        reload_off(view, cx);
        let predecessor = view.audio_status().unwrap().recording_source().unwrap();
        assert_eq!(view.current_seek_requires_preroll(), Some(true));
        let generation = view.audio_pub.recovery.begin(129).unwrap();
        assert!(view.audio_pub.recovery.opened(generation));
        assert!(view.audio_pub.recovery.restored(generation));
        view.audio_pub.pending_recovery_generation = Some(generation);
        view.tick(cx);
        let request = view.audio_pub.recovery.prepared_request().unwrap();
        let positioning = view.audio_pub.prepared_seek.as_ref().unwrap();
        assert_eq!(positioning.request_id, request);
        assert_eq!(positioning.recovery_generation, Some(generation));
        assert_eq!(positioning.note_chase, NoteChase::On);
        assert!(!positioning.start_playing);

        view.interaction.play_start_at_beginning = false;
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 512,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        view.toggle_play();
        assert_eq!(
            view.audio_pub.prepared_seek.as_ref().unwrap().request_id,
            request
        );
        assert_eq!(view.audio_pub.recovery.prepared_request(), Some(request));
        assert!(matches!(
            view.settings.playback.pending.as_ref().unwrap().source,
            StartSource::Recovery(expected) if expected == generation
        ));
        assert!(
            view.audio_pub.deferred_play.is_none(),
            "no raw Play may race the preferences load"
        );
        (generation, request, predecessor)
    });

    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert_eq!(view.audio_pub.recovery.generation(), Some(generation));
        assert_eq!(view.audio_pub.recovery.prepared_request(), Some(request));
        let pending = view.settings.playback.pending.as_ref().unwrap();
        assert_eq!(pending.note_chase, Some(NoteChase::Off));
        assert!(
            matches!(pending.source, StartSource::Recovery(expected) if expected == generation)
        );
        let status = view.audio_status().unwrap();
        assert_eq!(status.recording_source(), Some(predecessor));
        assert!(
            !status.playing.load(Acquire),
            "loading alone cannot acknowledge recovery"
        );
        assert_eq!(view.test_probes.last_transport_command, None);
    });

    let deadline = crate::test_wait::hang_deadline();
    let recovered = loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let recovered = editor.update(cx, |view, cx| {
            view.tick(cx); // Drives the real finish_audio_recovery_tick and its terminal.
            if view.audio_pub.recovery.generation().is_some() {
                return None;
            }
            assert!(view.settings.playback.pending.is_none());
            assert!(view.audio_pub.deferred_play.is_none());
            let status = view.audio_status().unwrap();
            assert!(
                !status.playing.load(Acquire),
                "the transferred command awaits its own callback"
            );
            assert_eq!(status.position.load(Acquire), 129);
            let source = status.recording_source().unwrap();
            assert_ne!(
                source, predecessor,
                "recovery must install its actual fresh runtime"
            );
            assert_eq!(
                view.audio_pub
                    .audible_playback
                    .as_ref()
                    .unwrap()
                    .seek_request_id,
                Some(request)
            );
            Some(source)
        });
        if let Some(source) = recovered {
            break source;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "prepared recovery did not reach its exact ACK"
        );
        std::thread::yield_now();
    };

    let mut off = Vec::new();
    for _ in 0..8 {
        let mut block = [[0.0; 2]; 64];
        fixture.backend.render(&mut block).unwrap();
        off.extend_from_slice(&block);
    }
    editor.read_with(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert_eq!(status.recording_source(), Some(recovered));
        assert!(status.playing.load(Acquire));
        assert_eq!(status.position.load(Acquire), 512 + off.len() as u64);
    });
    assert!(
        off.iter().flatten().all(|sample| *sample == 0.0),
        "Off must suppress the held Vector note"
    );

    // A real persisted On choice makes the same held-note fixture audible.
    // This guards the silence assertion against a nonfunctional transport or fixture.
    editor.update(cx, |view, cx| {
        view.stop();
        view.save_note_chase(true, cx);
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    while editor.read_with(cx, |view, _| view.settings.playback.saving) {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "On preference save did not finish"
        );
    }
    editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(view.settings.playback.preferences.note_chase);
        view.interaction.play_start_at_beginning = false;
        view.toggle_play();
    });
    let mut audible = false;
    for _ in 0..8 {
        let mut block = [[0.0; 2]; 64];
        fixture.backend.render(&mut block).unwrap();
        audible |= block.iter().flatten().any(|sample| sample.abs() > 1.0e-6);
    }
    assert!(
        audible,
        "On must chase the same held Vector note after the real save"
    );
    fixture.finish(cx);
}

#[gpui::test]
fn stopped_edit_pending_gesture_is_not_replayed_on_the_installed_successor(
    cx: &mut TestAppContext,
) {
    use hex_project::{BeatTime, Command, ElementColor};
    use std::sync::atomic::Ordering::Acquire;
    let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
        cx,
        vec![
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            }),
            Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "section".into(),
                color: ElementColor::Blue,
                start: BeatTime::ZERO,
                end: BeatTime::ONE,
            }),
        ],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let predecessor = editor.update(cx, |view, cx| {
        reload_off(view, cx);
        let source = view.normal_start_source().unwrap();
        let section = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
        assert!(
            view.enqueue(hex_session::service::Request::EditArrangementSection {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                command: Command::from(hex_project::SectionCommand::DuplicateArrangementSection(
                    section
                )),
            })
        );
        source
    });

    let deadline = crate::test_wait::hang_deadline();
    // No callback can acknowledge the real section edit's requested stopped fence yet.
    while !editor.read_with(cx, |view, _| {
        view.audio_status().unwrap().stopped_edit_pending()
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "section edit did not request a stopped fence"
        );
        std::thread::yield_now();
    }
    editor.update(cx, |view, _| {
        assert!(view.settings.playback.loading);
        assert!(view.normal_start_source().is_none());
        view.queue_applied_source_play(512, predecessor, false);
        assert!(
            view.settings.playback.pending.is_none(),
            "an ineligible gesture must not wait for a new source"
        );
        assert_eq!(view.test_probes.last_transport_command, None);
    });
    let gesture_error = editor.read_with(cx, |view, _| view.error.clone());
    finish_load(&editor, cx);

    // Acknowledge the predecessor's stopped fence, then hold the callback
    // until the worker has committed the section and submitted its graph.
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    let successor_revision = predecessor.context.editor_revision + 1;
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let committed = editor.update(cx, |view, cx| {
            view.tick(cx);
            assert!(
                view.error.is_none() || view.error == gesture_error,
                "section edit refused: {:?}",
                view.error
            );
            let state = view.state.as_ref().unwrap();
            state.revision == successor_revision && state.project.arrangement_sections().len() == 2
        });
        if committed {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "section edit did not commit"
        );
        std::thread::yield_now();
    }
    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let settled = editor.update(cx, |view, cx| {
            view.tick(cx);
            let status = view.audio_status().unwrap();
            assert!(!status.playing.load(Acquire));
            !status.stopped_edit_pending()
                && status.recording_source().is_some_and(|source| {
                    source.audio_revision != predecessor.audio_revision
                        && source.context.project_generation
                            == predecessor.context.project_generation
                        && source.context.editor_revision == successor_revision
                })
        });
        if settled {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "committed section graph did not install"
        );
        std::thread::yield_now();
    }
    editor.read_with(cx, |view, _| {
        assert!(view.settings.playback.pending.is_none());
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.audio_pub.pending_audio_commands.is_empty());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn toggle_during_loading_cancels_the_future_seek_and_pauses_active_audio(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::Acquire;
    let mut fixture = super::super::worker_ui_fixture::open_feedback(cx, true, false);
    let editor = fixture.editor.clone();
    editor.update(cx, |view, cx| {
        view.queue_audio_command(PlaybackCommand::Play);
        view.tick(cx);
    });
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    editor.update(cx, |view, cx| {
        view.tick(cx);
        assert!(view.audio_status().unwrap().playing.load(Acquire));
        reload_off(view, cx);
        view.request_prepared_seek(512, true);
        assert!(view.settings.playback.pending.is_some());
        view.toggle_play();
        assert!(view.settings.playback.pending.is_none());
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::Pause)
        );
    });
    finish_load(&editor, cx);
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| view.tick(cx));
    }
    editor.read_with(cx, |view, _| {
        assert!(!view.audio_status().unwrap().playing.load(Acquire));
        assert!(view.audio_pub.prepared_seek.is_none());
        assert!(view.audio_pub.latched_seek_intent.is_none());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn section_gesture_keeps_its_loaded_policy_through_a_held_loop_receipt(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::Acquire;
    let mut fixture = super::super::worker_ui_fixture::open_feedback(cx, true, true);
    let editor = fixture.editor.clone();
    let section = editor.update(cx, |view, cx| {
        reload_off(view, cx);
        let section = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
        view.session_grid.quantization = hex_engine::LaunchQuantization::Immediate;
        view.launch_section(section, true);
        assert!(view.settings.playback.pending.is_some());
        assert!(
            view.pending_loop_region().is_none(),
            "loading cannot begin a canonical loop edit"
        );
        assert!(view.state.as_ref().unwrap().project.loop_region().is_none());
        assert_eq!(view.worker_requests_pending, 0);
        section
    });
    finish_load(&editor, cx);
    editor.read_with(cx, |view, _| {
        assert!(!view.settings.playback.preferences.note_chase);
        assert!(view.pending_loop_launch());
        assert!(view.audio_pub.prepared_seek.is_none());
    });

    // Retain the actual worker terminal while allowing its graph handoff to ACK.
    // The existing pending-loop receipt, not another policy slot, still owns the launch.
    let deadline = crate::test_wait::hang_deadline();
    let terminal = loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        if let Ok(event) = editor.read_with(cx, |view, _| view.service.try_event()) {
            assert!(event.request_complete);
            assert!(event.error.is_none(), "{:?}", event.error);
            break event;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "loop terminal was not produced"
        );
        std::thread::yield_now();
    };
    let region = terminal.state.project.loop_region().unwrap();
    editor.update(cx, |view, cx| {
        assert!(view.pending_loop_launch());
        assert!(view.state.as_ref().unwrap().project.loop_region().is_none());
        view.save_note_chase(true, cx);
        view.session_grid.quantization = hex_engine::LaunchQuantization::FourQuarter;
    });
    while editor.read_with(cx, |view, _| view.settings.playback.saving) {
        cx.run_until_parked();
        assert!(
            std::time::Instant::now() < deadline,
            "later preference save did not finish"
        );
    }
    editor.update(cx, |view, _| {
        assert!(view.settings.playback.preferences.note_chase);
        assert!(view.pending_loop_launch());
        assert!(view.audio_pub.prepared_seek.is_none());
        view.receive(terminal);
        assert!(view.section_launch_waiting());
    });

    loop {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        let submitted = editor.update(cx, |view, cx| {
            view.tick(cx);
            // The installed graph can start a stopped section directly.
            if let Some(PlaybackCommand::PlayFromWithNoteChase {
                frame, note_chase, ..
            }) = view.test_probes.last_transport_command
            {
                assert_eq!(frame, region.start());
                assert_eq!(note_chase, NoteChase::Off);
                return true;
            }
            let Some(pending) = view.audio_pub.prepared_seek.as_ref() else {
                return false;
            };
            assert_eq!(pending.note_chase, NoteChase::Off);
            let launch = pending.kind.section().unwrap();
            assert_eq!(launch.region, region);
            assert_eq!(
                launch.quantization,
                hex_engine::LaunchQuantization::Immediate
            );
            true
        });
        if submitted {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "captured section was not submitted"
        );
        std::thread::yield_now();
    }
    loop {
        let mut block = [[0.0; 2]; 64];
        fixture.backend.render(&mut block).unwrap();
        let playing = editor.update(cx, |view, cx| {
            view.tick(cx);
            view.audio_status().unwrap().playing.load(Acquire)
        });
        assert!(block.iter().flatten().all(|sample| *sample == 0.0));
        if playing {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Off section was not installed"
        );
        std::thread::yield_now();
    }
    for _ in 0..4 {
        let mut block = [[0.0; 2]; 64];
        fixture.backend.render(&mut block).unwrap();
        assert!(
            block.iter().flatten().all(|sample| *sample == 0.0),
            "the old Off gesture cannot chase after a later On preference"
        );
    }

    // A subsequent gesture captures the now-active On choice using the same loop and notes.
    editor.update(cx, |view, cx| {
        view.tick(cx);
        view.session_grid.quantization = hex_engine::LaunchQuantization::Immediate;
        view.launch_section(section, true);
    });
    let mut heard_on = false;
    loop {
        let mut block = [[0.0; 2]; 64];
        fixture.backend.render(&mut block).unwrap();
        heard_on |= block.iter().flatten().any(|sample| sample.abs() > 1.0e-6);
        let installed = editor.update(cx, |view, cx| {
            view.tick(cx);
            if let Some(pending) = view.audio_pub.prepared_seek.as_ref() {
                assert_eq!(pending.note_chase, NoteChase::On);
            }
            !view.section_launch_waiting() && view.audio_pub.prepared_seek.is_none()
        });
        if installed && heard_on {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "new On gesture did not chase the held note: installed={installed}, heard={heard_on}, {:?}",
            editor.read_with(cx, |view, _| (
                view.status.clone(),
                view.error.as_ref().map(ToString::to_string),
                view.worker_requests_pending,
                view.audio_status().unwrap().position.load(Acquire),
                view.audio_status().unwrap().playing.load(Acquire),
                view.section_launch_waiting(),
                view.audio_pub
                    .prepared_seek
                    .as_ref()
                    .map(|seek| format!("{:?}", seek.stage))
            ))
        );
        std::thread::yield_now();
    }
    fixture.finish(cx);
}

#[gpui::test]
fn offline_toggle_records_play_from_diagnostic_only_when_settings_are_ready(
    cx: &mut TestAppContext,
) {
    let editor = editor(cx);
    editor.update(cx, |view, _| {
        assert!(view.audio.is_none());
        assert!(!view.settings.playback.loading);
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 48_000,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });

        view.settings.playback.loading = true;
        view.test_probes.last_transport_command = None;
        view.toggle_play();
        assert_eq!(view.test_probes.last_transport_command, None);
        assert!(view.settings.playback.pending.is_none());
        assert!(view.audio_pub.pending_audio_commands.is_empty());

        view.settings.playback.loading = false;
        view.error = None;
        view.toggle_play();
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFrom(48_000))
        );
        assert!(view.settings.playback.pending.is_none());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
        assert!(
            view.error
                .as_deref()
                .is_some_and(|message| message.contains("unavailable"))
        );
    });
}

#[gpui::test]
fn start_playback_on_record_settings_toggle_persists_and_reloads(cx: &mut TestAppContext) {
    cx.update(super::super::bind_editor_keys);
    let dir = crate::test_temp::TestTempDir::new("hex-ui-auto-rec-pref");
    let prefs_path = hex_preferences::playback_preferences_path(dir.path());

    let (handle, editor) = super::super::rendered_test_fixture::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Arc::default(),
    );
    let mut visual = gpui::VisualTestContext::from_window(handle, cx);
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();

    editor.update(&mut visual, |view, cx| {
        assert!(view.start_playback_on_record_enabled());
        view.settings.playback.path = Some(prefs_path.clone());
        view.settings.playback.loading = false;
        view.settings.playback.saving = false;
        view.settings.playback.writable = true;
        view.settings.playback.error = None;
        view.settings.playback.preferences = PlaybackPreferences {
            note_chase: false,
            live_mode: false,
            automation_record_with_record: true,
            start_playback_on_record: true,
            ..PlaybackPreferences::default()
        };
        cx.notify();
    });
    visual.run_until_parked();

    visual.simulate_keystrokes("cmd-,");
    crate::editor::theme_settings::click_tab(&mut visual, "settings-tab-playback");
    assert!(
        visual
            .debug_bounds("automation record with record settings")
            .is_none(),
        "retired automation_record_with_record setting must not render in settings"
    );
    let deadline = crate::test_wait::hang_deadline();

    let play_on_record_bounds = visual
        .debug_bounds("start playback on record settings")
        .expect("start playback on record toggle must render in settings");
    visual.simulate_click(play_on_record_bounds.center(), gpui::Modifiers::default());
    while editor.read_with(&visual, |view, _| view.settings.playback.saving) {
        assert!(std::time::Instant::now() < deadline);
        visual.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    visual.run_until_parked();

    let saved = hex_preferences::load_playback_preferences(&prefs_path).unwrap();
    assert!(!saved.start_playback_on_record);
    assert!(!saved.note_chase);
    assert!(!saved.live_mode);
    assert!(editor.read_with(&visual, |view, _| {
        !view.start_playback_on_record_enabled()
    }));

    // Reload from disk and verify persisted false survives.
    editor.update(&mut visual, |view, cx| {
        view.settings.playback.preferences = PlaybackPreferences::default();
        view.settings.playback.loading = true;
        view.start_playback_preferences_load(cx);
    });
    while editor.read_with(&visual, |view, _| view.settings.playback.loading) {
        assert!(std::time::Instant::now() < deadline);
        visual.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(editor.read_with(&visual, |view, _| {
        !view.start_playback_on_record_enabled()
    }));
}

fn attach_vst3_device_to_view_state(view: &mut EditorView) {
    let current = view.state.as_ref().expect("editor state");
    let mut editor = hex_project::Editor::new((*current.project).clone(), 4).unwrap();
    editor
        .execute(hex_project::Command::from(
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
    view.state = Some(Arc::new(hex_session::service::ViewState {
        canonical_audio_source: current.canonical_audio_source.clone(),
        comparison_audio: current.comparison_audio.clone(),
        project: Arc::new(editor.project().clone()),
        waveforms: Arc::clone(&current.waveforms),
        source_overviews: current.source_overviews.clone(),
        audio_clip_waveforms: Arc::clone(&current.audio_clip_waveforms),
        midi_preview: Arc::clone(&current.midi_preview),
        gain_preview: current.gain_preview.clone(),
        timeline_frames: current.timeline_frames,
        can_undo: current.can_undo,
        can_redo: current.can_redo,
        revision: current.revision,
        unsaved: current.unsaved,
        document_path: current.document_path.clone(),
    }));
}

#[gpui::test]
fn vst3_space_pause_keeps_the_live_graph_on_restart(cx: &mut TestAppContext) {
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        assert!(view.has_live_vst3_for_restore());
        assert!(!view.audio_pub.vst3_dsp_dirty);
        view.toggle_play();
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.audio_pub.vst3_dsp_dirty);
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFromWithNoteChase {
                frame: 0,
                note_chase: NoteChase::On,
                fade: hex_engine::PlaybackStartFade::Audition
            })
        );
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        assert!(
            view.audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        );
        view.toggle_play();
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::Pause)
        );
        assert!(!view.audio_pub.vst3_dsp_dirty);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        assert!(
            !view
                .audio_status()
                .unwrap()
                .playing
                .load(std::sync::atomic::Ordering::Acquire)
        );
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 48_000,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        let frame = super::super::refresh::capture_audio_frame(view.audio_status().unwrap());
        assert!(!view.tick_paused_vst3_buffer_reset(Some(frame.playing)));
        view.toggle_play();
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.audio_pub.vst3_dsp_dirty);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(std::sync::atomic::Ordering::Acquire));
        assert!(status.position.load(std::sync::atomic::Ordering::Acquire) >= 48_000);
    });
    fixture.finish(cx);
}

#[gpui::test]
fn toggle_play_cancels_pending_vst3_buffer_reset_deferred_play(cx: &mut TestAppContext) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    let fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        view.audio_pub.vst3_dsp_dirty = true;
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 12_000,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        view.toggle_play();
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert!(view.audio_pub.deferred_play.is_some());
        // Pressing Space again before restore completes cancels the queued start.
        view.toggle_play();
        assert!(view.audio_pub.deferred_play.is_none());
        assert_eq!(view.status, "playback start cancelled");
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
    });
    fixture.finish(cx);
}

#[gpui::test]
fn non_vst3_restart_after_pause_never_triggers_stopped_restore(cx: &mut TestAppContext) {
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        assert!(!view.has_live_vst3_for_restore());
        view.toggle_play();
        assert!(!view.audio_pub.vst3_dsp_dirty);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        view.toggle_play();
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 24_000,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        view.toggle_play();
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(!view.audio_pub.vst3_dsp_dirty);
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFromWithNoteChase {
                frame: 24_000,
                note_chase: NoteChase::On,
                fade: hex_engine::PlaybackStartFade::Audition
            })
        );
    });
    fixture.finish(cx);
}

#[gpui::test]
fn unrouted_vst3_source_keeps_pause_and_restart_on_the_normal_transport(cx: &mut TestAppContext) {
    use hex_lattice_contract::{NativeDeviceState, VST3_DEVICE_TYPE_ID};
    use hex_project::Command;

    let plugin = NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![0]).unwrap();
    let mut fixture = open_applied_source(
        cx,
        vec![
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            }),
            Command::from(hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "library instrument".into(),
                devices: vec![plugin],
                instrument_index: 0,
            }),
        ],
    );
    let editor = &fixture.editor;
    editor.read_with(cx, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.native_sources().len(), 1);
        assert!(
            project
                .tracks()
                .iter()
                .all(|track| track.source_id().is_none())
        );
    });
    for playing in [true, false, true] {
        editor.update(cx, |view, _| view.toggle_play());
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        }
        let frame = editor.read_with(cx, |view, _| {
            super::super::refresh::capture_audio_frame(view.audio_status().unwrap())
        });
        assert_eq!(frame.playing, playing);
        if !playing {
            let reset = editor.update(cx, |view, _| {
                view.tick_paused_vst3_buffer_reset(Some(frame.playing))
            });
            assert!(!reset, "no endpoint exists to reset");
        }
    }
    fixture.finish(cx);
}

#[gpui::test]
fn vst3_pause_proactively_flushes_buffers_so_next_spacebar_play_starts_immediately(
    cx: &mut TestAppContext,
) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        view.toggle_play();
        assert!(view.audio_pub.vst3_dsp_dirty);
        assert!(!view.audio_pub.vst3_pause_reset_attempted);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        view.queue_audio_command(PlaybackCommand::Pause);
        assert!(!view.desired_playing(true));
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        let frame = view
            .audio
            .as_ref()
            .and_then(|audio| audio.control.status())
            .map(super::super::refresh::capture_audio_frame);
        assert!(frame.as_ref().is_some_and(|frame| !frame.playing));
        // Once Pause settles, the background tick proactively flushes dirty VST3
        // buffers without blocking or queuing a deferred play.
        assert!(view.tick_paused_vst3_buffer_reset(frame.map(|frame| frame.playing)));
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.audio_pub.vst3_pause_reset_attempted);

        // Simulate restore settling while paused.
        view.audio_pub.stopped_playback_restore = None;
        view.audio_pub.vst3_dsp_dirty = false;
        view.audio_pub.vst3_pause_reset_attempted = false;

        view.interaction.edit_cursor = Some(super::super::edit_cursor::EditCursor {
            track: None,
            frame: 48_000,
            generation: view.project_generation,
            pulse_color: 0xffffff,
            pulse_started: std::time::Instant::now(),
        });
        view.test_probes.last_transport_command = None;
        // Next Spacebar Play starts immediately with zero restore deferral.
        view.toggle_play();
        assert!(view.audio_pub.stopped_playback_restore.is_none());
        assert!(view.audio_pub.deferred_play.is_none());
        assert_eq!(
            view.test_probes.last_transport_command,
            Some(PlaybackCommand::PlayFromWithNoteChase {
                frame: 48_000,
                note_chase: NoteChase::On,
                fade: hex_engine::PlaybackStartFade::Audition
            })
        );
    });
    fixture.finish(cx);
}

#[gpui::test]
fn vst3_pause_proactive_reset_attempts_once_and_does_not_spin_on_failure(cx: &mut TestAppContext) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        view.toggle_play();
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        view.queue_audio_command(PlaybackCommand::Pause);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    }
    editor.update(cx, |view, _| {
        let frame = view
            .audio
            .as_ref()
            .and_then(|audio| audio.control.status())
            .map(super::super::refresh::capture_audio_frame);
        assert!(view.tick_paused_vst3_buffer_reset(frame.map(|frame| frame.playing)));
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        // Simulate restore failure: restore clears while vst3_dsp_dirty stays true.
        view.audio_pub.stopped_playback_restore = None;
        assert!(view.audio_pub.vst3_dsp_dirty);
        assert!(!view.tick_paused_vst3_buffer_reset(frame.map(|frame| frame.playing)));
        assert!(view.audio_pub.stopped_playback_restore.is_none());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn device_and_tuning_gesture_begins_wait_for_stopped_vst3_restore_without_breaking_playback(
    cx: &mut TestAppContext,
) {
    use super::super::audio_admission::StoppedPlaybackRestore;
    let fixture = open_applied_source(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )],
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        let track = view.state.as_ref().unwrap().project.tracks()[0].id();
        view.audio_pub.stopped_playback_restore = Some(StoppedPlaybackRestore::Preparing);
        assert!(view.holds_stopped_vst3_requests());

        let pending_before = view.worker_requests_pending;
        view.begin_device_gesture(
            hex_session::device_gesture::GestureTarget::TrackGain { track },
            hex_lattice_contract::ParameterValue::Float(0.0),
        )
        .unwrap();
        view.change_device_gesture(hex_lattice_contract::ParameterValue::Float(-3.0))
            .unwrap();
        // Local preview tracks immediately while Begin waits for the stopped
        // VST3 restore instead of cancelling it mid-flight on the worker.
        assert_eq!(view.worker_requests_pending, pending_before);
        assert_eq!(
            view.device_panel.gesture.snapshot().map(|s| s.value),
            Some(hex_lattice_contract::ParameterValue::Float(-3.0))
        );

        // Pressing Space during the restore defers Play cleanly.
        view.toggle_play();
        assert!(view.audio_pub.deferred_play.is_some());

        // Once the restore settles, both the held gesture Begin and deferred
        // playback proceed cleanly.
        view.audio_pub.stopped_playback_restore = None;
        assert!(view.pump_device_gesture());
        assert_eq!(view.worker_requests_pending, pending_before + 1);
        assert!(view.tick_deferred_play());
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.desired_playing(false));

        // Tuning gesture Begin is likewise held while stopped VST3 restore runs.
        view.audio_pub.stopped_playback_restore = Some(StoppedPlaybackRestore::Preparing);
        let tuning = view.state.as_ref().unwrap().project.tuning();
        view.settings
            .tuning
            .client
            .begin(view.project_generation, tuning)
            .unwrap();
        let pending_before_tuning = view.worker_requests_pending;
        assert!(!view.pump_tuning_gesture());
        assert_eq!(view.worker_requests_pending, pending_before_tuning);

        view.audio_pub.stopped_playback_restore = None;
        assert!(view.pump_tuning_gesture());
        assert_eq!(view.worker_requests_pending, pending_before_tuning + 1);
    });
    fixture.finish(cx);
}

#[gpui::test]
fn vst3_waiting_for_pause_triggers_stopped_restore_directly_on_pause(cx: &mut TestAppContext) {
    use super::super::audio_admission::{PausedRepublish, ProjectRevision, StoppedPlaybackRestore};
    let fixture = open_applied_source(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )],
    );
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        let revision = view.state.as_ref().unwrap().revision;
        assert!(revision > 0);
        let output = view
            .audio
            .as_ref()
            .unwrap()
            .control
            .output_identity()
            .unwrap();
        let project = ProjectRevision {
            generation: view.project_generation,
            revision,
        };
        // Simulate an unapplied live edit refused while playing (applied_project_revision < revision).
        view.audio_pub.applied_project_revision = Some(revision - 1);
        view.audio_pub.paused_republish = Some(PausedRepublish::WaitingForPause {
            project,
            output,
            audio_revision: 99,
        });

        assert!(view.tick_paused_republish());
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert_eq!(
            view.audio_pub.paused_republish,
            Some(PausedRepublish::Exhausted { project, output })
        );
        assert!(view.audio_pub.vst3_pause_reset_attempted);
        assert!(view.error.is_none());

        // If the restore fails and clears stopped_playback_restore while still
        // paused, tick_paused_republish must not spin endlessly.
        view.audio_pub.stopped_playback_restore = None;
        assert!(!view.tick_paused_republish());

        // When a hard blocker (e.g. save dialog) prevents stopped restore while
        // exhausted, recovery returns false rather than enqueuing a restore.
        view.persistence.save_dialog_open = true;
        assert!(!view.defer_play_with_exhausted_paused_republish_restore(0, NoteChase::On));
        view.persistence.save_dialog_open = false;

        // When only a transient worker request is in flight, Space defers into
        // NeedsStoppedRestore + deferred_play instead of refusing playback.
        view.worker_requests_pending = 1;
        assert!(view.defer_play_with_exhausted_paused_republish_restore(0, NoteChase::On));
        assert_eq!(
            view.audio_pub.paused_republish,
            Some(PausedRepublish::NeedsStoppedRestore { project, output })
        );
        assert!(view.audio_pub.deferred_play.is_some());
        view.worker_requests_pending = 0;
        assert!(view.tick_paused_republish());
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        assert!(view.audio_pub.deferred_play.is_some());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn space_cancels_play_waiting_for_a_plugin_commit(cx: &mut TestAppContext) {
    use hex_session::device_gesture::{
        GestureAck, GesturePhase, PluginParameterOrigin, PluginParameterValue,
    };
    use std::sync::atomic::Ordering::Acquire;

    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        attach_vst3_device_to_view_state(view);
        let state = view.state.as_ref().unwrap();
        let gesture = &mut view.device_panel.gesture;
        let key = gesture
            .begin_plugin(PluginParameterOrigin {
                context: hex_engine::AudioSourceContext {
                    project_generation: view.project_generation,
                    editor_revision: state.revision,
                },
                device: state.project.main_devices()[0].id(),
                parameter: 0,
                page_first: 0,
                metadata_revision: 1,
                initial: PluginParameterValue::new(0.25).unwrap(),
            })
            .unwrap();
        let ack = |phase, sequence| GestureAck {
            key,
            phase,
            sequence,
            accepted: true,
            preview_retained: false,
            source_lost: false,
            reason: None,
        };
        gesture.next_request().unwrap();
        gesture.mark_submitted();
        assert!(gesture.acknowledge(&ack(GesturePhase::Begin, 0)));
        gesture
            .finish_plugin(PluginParameterValue::new(0.75).unwrap())
            .unwrap();

        // An automatic resume after a latency rebuild waits for the edit.
        view.queue_audio_command(PlaybackCommand::PlayFrom(256));
        assert!(
            view.audio_pub.deferred_play.is_some(),
            "expected Play to wait for the parameter commit"
        );
        let commit = view.device_panel.gesture.next_request().unwrap();
        view.device_panel.gesture.mark_submitted();
        view.toggle_play();
        assert!(
            view.device_panel
                .gesture
                .acknowledge(&ack(GesturePhase::Commit, commit.sequence()))
        );
        view.tick_deferred_play();
        view.tick_deferred_toggle_play_and_metadata_seek();
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 128]).unwrap();
    }
    editor.update(cx, |view, _| {
        assert!(
            !view.audio_status().unwrap().playing.load(Acquire),
            "the edit restarted playback after Space cancelled it"
        );
        assert!(view.audio_pub.deferred_play.is_none());
        assert!(view.audio_pub.deferred_toggle_play.is_none());
        view.toggle_play();
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 128]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        assert!(view.audio_status().unwrap().playing.load(Acquire))
    });
    fixture.finish(cx);
}

#[gpui::test]
fn stop_cancels_the_resume_after_a_sampler_edit(cx: &mut TestAppContext) {
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        // A streamed edit has paused the output until the new graph is ready.
        view.device_panel.sampler_edit_resume = Some(256);
        view.stop_from_transport();
        view.audio_pub.applied_project_revision = Some(view.state.as_ref().unwrap().revision);
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 128]).unwrap();
    }
    editor.update(cx, |view, _| {
        assert!(
            !view.tick_sampler_edit_resume(),
            "Stop must supersede the edit's resume"
        );
        assert!(view.device_panel.sampler_edit_resume.is_none());
    });
    fixture.finish(cx);
}

#[gpui::test]
fn space_cancels_the_resume_during_a_latency_restore(cx: &mut TestAppContext) {
    check_latency_restore_toggle(cx, false);
}

#[gpui::test]
fn fresh_play_after_cancelling_a_latency_resume_uses_the_new_cursor(cx: &mut TestAppContext) {
    check_latency_restore_toggle(cx, true);
}

fn check_latency_restore_toggle(cx: &mut TestAppContext, restart: bool) {
    use super::super::audio_admission::{LatencyRebuild, ProjectRevision, StoppedPlaybackRestore};
    use std::sync::atomic::Ordering::Acquire;
    let mut fixture = open_applied_source(cx, Vec::new());
    let editor = fixture.editor.clone();
    editor.update(cx, |view, _| {
        let project = ProjectRevision {
            generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
        };
        view.audio_pub.latency_rebuild = Some(LatencyRebuild::Restoring {
            project,
            output: view
                .audio
                .as_ref()
                .unwrap()
                .control
                .output_identity()
                .unwrap(),
            frame: 256,
            resume: true,
            runtime_audio: None,
            installed: false,
        });
        view.audio_pub.stopped_playback_restore = Some(StoppedPlaybackRestore::Preparing);
        view.toggle_play();
        assert_eq!(
            view.audio_pub.stopped_playback_restore,
            Some(StoppedPlaybackRestore::Preparing)
        );
        if restart {
            view.play_from(2048);
        }
        view.audio_pub.stopped_playback_restore = None;
        view.audio_pub.applied_project_revision = Some(project.revision);
        view.tick_latency_rebuild();
        view.tick_deferred_play();
    });
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 128]).unwrap();
    }
    editor.read_with(cx, |view, _| {
        let status = view.audio_status().unwrap();
        assert_eq!(status.playing.load(Acquire), restart);
        if restart {
            assert!(status.position.load(Acquire) >= 2048);
        }
    });
    fixture.finish(cx);
}
