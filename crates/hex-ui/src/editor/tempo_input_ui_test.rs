use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};

const PLAY_BUTTON: &str = "play or pause · space · right-click for playback options";

pub(super) fn begin(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    let bounds = visual.debug_bounds("project-tempo-value").unwrap();
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
}

#[gpui::test]
fn project_tempo_layout_is_first_compact_and_keeps_neighbors_at_supported_widths(
    cx: &mut TestAppContext,
) {
    let (handle, editor) = clip_drag_ui_test::editor_window(
        cx,
        hex_project::Project::new(48_000).unwrap(),
        Default::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    for mode in [EditorMode::Arrangement, EditorMode::Session] {
        editor.update(cx, |view, cx| {
            view.mode = mode;
            cx.notify();
        });
        for width in [880.0, 1280.0] {
            visual.simulate_resize(size(px(width), px(540.0)));
            visual.run_until_parked();
            let toolbar = visual.debug_bounds("editor-toolbar").unwrap();
            let tempo = visual.debug_bounds("project-tempo-field").unwrap();
            let tempo_value = visual.debug_bounds("project-tempo-value").unwrap();
            let tuning = visual.debug_bounds("project tuning · cmd+alt+t").unwrap();
            let play = visual.debug_bounds(PLAY_BUTTON).unwrap();
            let output = visual.debug_bounds("audio output status").unwrap();
            assert!(tempo.left() >= toolbar.left() + px(crate::theme::TITLEBAR_LEADING_INSET));
            assert_eq!(tempo_value.size.width, px(40.0));
            assert!(tempo.size.width <= tempo_value.size.width + px(10.0));
            assert!(tempo.size.width <= px(50.0));
            assert!(tempo.right() <= tuning.origin.x && tuning.right() < play.origin.x);
            assert!(play.right() <= toolbar.right());
            assert!(output.right() <= toolbar.right());
        }
    }
}

#[gpui::test]
fn project_tempo_stale_revision_and_project_switch_retire_drafts(cx: &mut TestAppContext) {
    cx.update(bind_editor_keys);
    for project_switch in [false, true] {
        let project = hex_project::Project::new(48_000).unwrap();
        let (handle, editor) =
            clip_drag_ui_test::editor_window(cx, project.clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        begin(&mut visual);
        visual.simulate_input("123.456789");
        editor.update(cx, |view, cx| {
            let mut model = hex_project::Editor::new(project.clone(), 8).unwrap();
            model
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::SetTempoPoint {
                        beat: hex_project::BeatTime::ZERO,
                        tempo: hex_project::Tempo::new(90_000_000).unwrap(),
                    },
                ))
                .unwrap();
            let old = view.state.as_ref().unwrap();
            view.state = Some(std::sync::Arc::new(hex_session::service::ViewState {
                canonical_audio_source: None,
                comparison_audio: None,
                project: std::sync::Arc::new(model.project().clone()),
                waveforms: old.waveforms.clone(),
                source_overviews: old.source_overviews.clone(),
                audio_clip_waveforms: old.audio_clip_waveforms.clone(),
                midi_preview: old.midi_preview.clone(),
                gain_preview: old.gain_preview.clone(),
                timeline_frames: old.timeline_frames,
                can_undo: true,
                can_redo: false,
                revision: old.revision + u64::from(!project_switch),
                unsaved: true,
                document_path: None,
            }));
            if project_switch {
                view.project_generation += 1;
            }
            cx.notify();
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        editor.update(cx, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none());
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .tempo_map()
                    .tempo_at(hex_project::BeatTime::ZERO)
                    .micro_bpm(),
                90_000_000
            );
        });
    }
}

#[gpui::test]
fn project_tempo_cursor_movement_cannot_retarget_an_active_draft(cx: &mut TestAppContext) {
    cx.update(bind_editor_keys);
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetTempoPoint {
                beat: hex_project::BeatTime::from_quarters(2).unwrap(),
                tempo: hex_project::Tempo::new(60_000_000).unwrap(),
            },
        ))
        .unwrap();
    let (handle, editor) =
        clip_drag_ui_test::editor_window(cx, model.project().clone(), Default::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    begin(&mut visual);
    visual.simulate_input("91.234567");
    editor.update(cx, |view, cx| {
        view.audio_pub.offline_cursor = 96_000;
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    let command = editor.read_with(cx, |view, _| {
        view.test_probes.last_enqueued_edit.clone().unwrap()
    });
    model.execute(command).unwrap();
    assert_eq!(
        model.project().tempo_map().points().len(),
        1,
        "a global edit must replace the tempo map, not leave a later tempo point"
    );
    for quarter in [0, 2, 8] {
        assert_eq!(
            model
                .project()
                .tempo_map()
                .tempo_at(hex_project::BeatTime::from_quarters(quarter).unwrap())
                .micro_bpm(),
            91_234_567
        );
    }
}

#[gpui::test]
fn project_tempo_direct_input_validation_cancel_focus_and_canonical_commit(
    cx: &mut TestAppContext,
) {
    cx.update(bind_editor_keys);
    let project = hex_project::Project::new(48_000).unwrap();
    let (handle, editor) =
        clip_drag_ui_test::editor_window(cx, project.clone(), Default::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("project-tempo-value")
        .expect("direct top-left project tempo input");
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    for invalid in [
        "",
        "nan",
        "inf",
        "0.999999",
        "999.990001",
        "1000",
        "1000.000001",
        "-12",
        "abc",
    ] {
        visual.simulate_keystrokes("cmd-a");
        visual.simulate_keystrokes("backspace");
        visual.simulate_input(invalid);
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |view, _| {
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "invalid {invalid:?} must not enqueue"
            );
            assert_eq!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .tempo_map()
                    .tempo_at(hex_project::BeatTime::ZERO)
                    .micro_bpm(),
                120_000_000
            );
        });
    }
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("60");
    visual.simulate_keystrokes("m space z x c v l s");
    editor.read_with(cx, |view, _| {
        assert!(
            !view.recording.computer_keyboard.enabled,
            "text entry must not toggle keyboard"
        )
    });
    visual.simulate_keystrokes("escape");
    editor.read_with(cx, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "cancel leaves canonical tempo alone"
        )
    });
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("123.456789");
    editor.read_with(cx, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "draft stays local"
        )
    });
    visual.simulate_keystrokes("enter");
    let command = editor.read_with(cx, |view, _| {
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("canonical tempo command")
    });
    assert!(
        matches!((command).as_track(), Some(hex_project::TrackCommand::SetProjectTempo { tempo }) if tempo.micro_bpm() == 123_456_789)
    );
    let mut model = hex_project::Editor::new(project.clone(), 8).unwrap();
    model.execute(command).unwrap();
    let beat = hex_project::BeatTime::from_quarters(4).unwrap();
    assert_ne!(
        model.project().tempo_map().beat_to_frame(beat).unwrap(),
        project.tempo_map().beat_to_frame(beat).unwrap()
    );
    let changed = model.project().clone();
    assert!(model.undo());
    assert_eq!(model.project().tempo_map(), project.tempo_map());
    assert!(model.redo());
    assert_eq!(model.project().tempo_map(), changed.tempo_map());

    // Exact upper bound (999.99 BPM, five digits plus decimal point) is accepted.
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("project-tempo-value")
        .expect("direct top-left project tempo input");
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("999.99");
    visual.simulate_keystrokes("enter");
    let max_command = editor.read_with(cx, |view, _| {
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("999.99 BPM command")
    });
    assert!(
        matches!((max_command).as_track(), Some(hex_project::TrackCommand::SetProjectTempo { tempo }) if tempo.micro_bpm() == 999_990_000)
    );
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.surfaces
                .transport
                .read(cx)
                .state
                .tempo_control
                .as_ref()
                .unwrap()
                .entity
                .read(cx)
                .display_text(),
            "999.99"
        );
    });
}

#[gpui::test]
fn project_tempo_legacy_1000_bpm_opens_and_displays_clamped_without_mutating_project(
    cx: &mut TestAppContext,
) {
    cx.update(bind_editor_keys);
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    model
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::SetProjectTempo {
                tempo: hex_project::Tempo::new(1_000_000_000).unwrap(),
            },
        ))
        .unwrap();
    let (handle, editor) =
        clip_drag_ui_test::editor_window(cx, model.project().clone(), Default::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual
        .debug_bounds("project-tempo-value")
        .expect("legacy 1000 BPM project must still render tempo control");
    assert_eq!(bounds.size.width, px(40.0));
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.state()
                .unwrap()
                .project
                .tempo_map()
                .tempo_at(hex_project::BeatTime::ZERO)
                .micro_bpm(),
            1_000_000_000
        );
        assert_eq!(
            view.surfaces
                .transport
                .read(cx)
                .state
                .tempo_control
                .as_ref()
                .unwrap()
                .entity
                .read(cx)
                .display_text(),
            "999.99"
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    // Cancelling leaves the legacy 1000 BPM project untouched.
    begin(&mut visual);
    visual.simulate_keystrokes("escape");
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    // Explicitly committing 999.99 replaces the legacy 1000 BPM value.
    begin(&mut visual);
    visual.simulate_input("999.99");
    visual.simulate_keystrokes("enter");
    let command = editor.read_with(&visual, |view, _| {
        view.test_probes
            .last_enqueued_edit
            .clone()
            .expect("explicit 999.99 commit on legacy 1000 BPM project")
    });
    assert!(
        matches!(command.as_track(), Some(hex_project::TrackCommand::SetProjectTempo { tempo }) if tempo.micro_bpm() == 999_990_000)
    );
}

#[gpui::test]
fn project_tempo_blur_commits_valid_text_and_invalid_blur_releases_editor_shortcuts(
    cx: &mut TestAppContext,
) {
    cx.update(bind_editor_keys);
    for (text, expected) in [("130.25", Some(130_250_000)), ("", None), ("nan", None)] {
        let (handle, editor) = clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Default::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.update(|window, _| window.activate_window());
        begin(&mut visual);
        visual.simulate_keystrokes("backspace");
        visual.simulate_input(text);
        visual.run_until_parked();
        visual.update(|_, cx| {
            editor.update(cx, |view, cx| {
                assert!(
                    view.project_tempo_editing(cx),
                    "draft must actually own text focus before blur"
                )
            })
        });
        visual.update(|window, cx| editor.update(cx, |view, _| view.focus.focus(window)));
        visual.run_until_parked();
        editor.read_with(cx, |view, _| match expected {
            Some(micro) => assert!(matches!(
                view.test_probes
                    .last_enqueued_edit
                    .as_ref()
                    .and_then(hex_project::Command::as_track),
                Some(hex_project::TrackCommand::SetProjectTempo { tempo })
                    if tempo.micro_bpm() == micro
            )),
            None => assert!(view.test_probes.last_enqueued_edit.is_none()),
        });
        if expected.is_none() {
            visual.simulate_keystrokes("m");
            editor.read_with(cx, |view, _| {
                assert!(
                    view.recording.computer_keyboard.enabled,
                    "invalid unfocused tempo draft must not suppress editor shortcuts"
                )
            });
        }
    }
}

#[gpui::test]
fn playback_vector_controls_follow_actual_transport_status(cx: &mut TestAppContext) {
    use std::sync::atomic::Ordering::Acquire;
    use std::time::Instant;

    cx.update(bind_editor_keys);
    let mut fixture = worker_ui_fixture::open_with_section_support(
        cx,
        vec![hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "transport".into(),
            },
        )],
        false,
        true,
    );
    let editor = fixture.editor.clone();
    let mut visual = VisualTestContext::from_window(fixture.handle, cx);
    visual.simulate_resize(size(px(1280.0), px(720.0)));
    visual.run_until_parked();
    editor.read_with(cx, |view, _| assert!(view.normal_start_source().is_some()));
    let play = visual.debug_bounds(PLAY_BUTTON).unwrap();
    let stop = visual.debug_bounds("stop · escape").unwrap();
    assert!(
        !visual
            .rendered_monochrome_colors("transport-play-icon")
            .is_empty()
    );
    assert!(
        !visual
            .rendered_monochrome_colors("transport-stop-icon")
            .is_empty()
    );
    assert!(visual.debug_bounds("transport-pause-icon").is_none());

    let original = crate::theme::preferences_in(&visual);
    for (background, text) in [(0x20, 0xe0), (0xe0, 0x20)] {
        let mut preferences = original;
        preferences.background = hex_preferences::RgbColor::new(background, background, background);
        preferences.text = hex_preferences::RgbColor::new(text, text, text);
        cx.update(|cx| crate::theme::apply_preferences_in(cx, preferences));
        visual.simulate_mouse_move(gpui::point(px(2.0), px(500.0)), None, Modifiers::default());
        editor.update(cx, |_, cx| cx.notify());
        visual.run_until_parked();
        let style = crate::theme::action_style(&visual);
        let normal = gpui::Hsla::from(gpui::rgb(style.text));
        assert!(
            visual
                .rendered_monochrome_colors("transport-play-icon")
                .contains(&normal)
        );
        visual.simulate_mouse_move(
            gpui::point(play.origin.x + px(1.0), play.origin.y + px(1.0)),
            None,
            Modifiers::default(),
        );
        visual.run_until_parked();
        let hover = gpui::Hsla::from(gpui::rgb(style.hover_text.unwrap_or(style.text)));
        assert!(
            visual
                .rendered_monochrome_colors("transport-play-icon")
                .contains(&hover)
        );
    }

    for (button, playing) in [(play, true), (stop, false)] {
        visual.simulate_click(button.center(), Modifiers::default());
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| {
                if view.tick(cx) {
                    cx.notify();
                }
                assert!(
                    view.error.is_none(),
                    "transport action failed: {:?}",
                    view.error
                );
            });
            visual.run_until_parked();
            if fixture.backend.status().unwrap().playing.load(Acquire) == playing {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "transport command did not reach the callback"
            );
        }
        editor.update(cx, |_, cx| cx.notify());
        visual.run_until_parked();
        let (shown, hidden) = if playing {
            ("transport-pause-icon", "transport-play-icon")
        } else {
            ("transport-play-icon", "transport-pause-icon")
        };
        assert!(!visual.rendered_monochrome_colors(shown).is_empty());
        assert!(visual.debug_bounds(hidden).is_none());
        assert_eq!(visual.debug_bounds(PLAY_BUTTON), Some(play));
        assert_eq!(visual.debug_bounds("stop · escape"), Some(stop));
    }
    assert!(fixture.backend.status().unwrap().position.load(Acquire) > 0);
    visual.simulate_click(stop.center(), Modifiers::default());
    fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
    assert_eq!(fixture.backend.status().unwrap().position.load(Acquire), 0);
    fixture.finish(cx);
}

#[gpui::test]
fn transport_edit_vectors_keep_history_commands_and_theme_colors(cx: &mut TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("split selection edges or edit cursor · e")
            .is_none()
    );
    assert!(visual.debug_bounds("undo · cmd+z").is_none());
    assert!(visual.debug_bounds("redo · cmd+shift+z").is_none());
    let stop = visual.debug_bounds("stop · escape").unwrap();
    for selector in ["transport-play-icon", "transport-stop-icon"] {
        assert!(!visual.rendered_monochrome_colors(selector).is_empty());
    }
    let original = crate::theme::preferences_in(&visual);
    for (background, text) in [(0x20, 0xe0), (0xe0, 0x20)] {
        let mut preferences = original;
        preferences.background = hex_preferences::RgbColor::new(background, background, background);
        preferences.text = hex_preferences::RgbColor::new(text, text, text);
        cx.update(|cx| crate::theme::apply_preferences_in(cx, preferences));
        visual.simulate_mouse_move(gpui::point(px(2.0), px(500.0)), None, Modifiers::default());
        editor.update(cx, |_, cx| cx.notify());
        visual.run_until_parked();
        let style = crate::theme::action_style(&visual);
        assert!(
            visual
                .rendered_monochrome_colors("transport-stop-icon")
                .contains(&gpui::Hsla::from(gpui::rgb(style.text)))
        );
        visual.simulate_mouse_move(
            gpui::point(stop.origin.x + px(1.0), stop.origin.y + px(1.0)),
            None,
            Modifiers::default(),
        );
        visual.run_until_parked();
        assert!(
            visual
                .rendered_monochrome_colors("transport-stop-icon")
                .contains(&gpui::Hsla::from(gpui::rgb(
                    style.hover_text.unwrap_or(style.text)
                )))
        );
    }
    let count = editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len());
    editor.update(cx, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "history test".into()
            })
        )))
    });
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len()),
        count + 1
    );
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| view.focus.focus(window));
    });
    visual.update(|window, cx| window.dispatch_action(Box::new(super::Undo), cx));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len()),
        count
    );
    visual.update(|window, cx| window.dispatch_action(Box::new(super::Redo), cx));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len()),
        count + 1
    );
    assert_eq!(visual.debug_bounds("stop · escape"), Some(stop));
}

#[gpui::test]
fn transport_creation_vectors_preserve_track_and_clip_commands(cx: &mut TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    editor.update(cx, |view, cx| {
        view.audio_pub.offline_cursor = 96_000;
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("add track").is_none());
    assert!(
        visual
            .debug_bounds("add four-beat midi clip · cmd+shift+m")
            .is_none()
    );
    assert!(visual.debug_bounds("remove selected track").is_none());
    let (track, tracks, clips) = editor.read_with(cx, |view, _| {
        let track = view.selected_track.unwrap();
        (
            track,
            view.state().unwrap().project.tracks().len(),
            view.state()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .midi_clips()
                .len(),
        )
    });
    visual.update(|window, cx| {
        editor.read_with(cx, |view, _| view.focus.focus(window));
    });
    visual.update(|window, cx| window.dispatch_action(Box::new(super::AddMidiClip), cx));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view
            .state()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .len()),
        clips + 1
    );
    visual.update(|window, cx| window.dispatch_action(Box::new(super::AddTrack), cx));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len()),
        tracks + 1
    );
    editor.update(cx, |view, cx| {
        view.selected_track = view
            .state()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|candidate| candidate.id() != track)
            .map(|candidate| candidate.id());
        cx.notify();
    });
    visual.update(|window, cx| window.dispatch_action(Box::new(super::RemoveTrack), cx));
    pump(&editor, &mut visual);
    assert_eq!(
        editor.read_with(cx, |view, _| view.state().unwrap().project.tracks().len()),
        tracks
    );
}

#[gpui::test]
fn project_tempo_commit_holds_pending_preview_across_delayed_ack_and_retires_on_refusal_and_disconnect(
    cx: &mut TestAppContext,
) {
    use crate::editor::pending_edit_custody::PendingEditCategory;
    cx.update(bind_editor_keys);
    let project = hex_project::Project::new(48_000).unwrap();
    let (handle, editor) = clip_drag_ui_test::editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(handle, cx);

    // Commit 142 BPM without pumping worker ACK yet.
    begin(&mut visual);
    visual.simulate_input("142");
    visual.simulate_keystrokes("enter");
    // Completed repaints while worker ACK is still delayed: must hold 142 BPM without release flicker.
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.state()
                .unwrap()
                .project
                .tempo_map()
                .tempo_at(hex_project::BeatTime::ZERO)
                .micro_bpm(),
            120_000_000,
            "canonical tempo has not yet ACKed"
        );
        let control = &view
            .surfaces
            .transport
            .read(cx)
            .state
            .tempo_control
            .as_ref()
            .expect("tempo control")
            .entity;
        assert!(
            (control.read(cx).value() - 142.0).abs() < 1e-6,
            "released tempo control must hold 142 BPM across delayed-ACK repaints, got {}",
            control.read(cx).value()
        );
        assert!(view.pending_edits.pending_project_tempo.is_some());
        assert!(
            view.pending_edits
                .is_registered(PendingEditCategory::ProjectTempo)
        );
    });

    // Deliver worker ACK: canonical installs 142 BPM and pending custody retires cleanly.
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.state()
                .unwrap()
                .project
                .tempo_map()
                .tempo_at(hex_project::BeatTime::ZERO)
                .micro_bpm(),
            142_000_000
        );
        assert!(view.pending_edits.pending_project_tempo.is_none());
        let control = &view
            .surfaces
            .transport
            .read(cx)
            .state
            .tempo_control
            .as_ref()
            .expect("tempo control")
            .entity;
        assert!((control.read(cx).value() - 142.0).abs() < 1e-6);
    });

    // Disconnect clears pending tempo receipt custody and restores canonical 142 BPM.
    begin(&mut visual);
    visual.simulate_input("155");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert!(view.pending_edits.pending_project_tempo.is_some());
        assert!(view.retire_all_pending_edits_on_disconnect());
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert!(view.pending_edits.pending_project_tempo.is_none());
        let control = &view
            .surfaces
            .transport
            .read(cx)
            .state
            .tempo_control
            .as_ref()
            .expect("tempo control")
            .entity;
        assert!((control.read(cx).value() - 142.0).abs() < 1e-6);
    });

    // Drain the in-flight 155 BPM worker reply, then verify early enqueue refusal retires pending tempo back to 155 BPM.
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    visual.run_until_parked();
    begin(&mut visual);
    visual.simulate_input("98");
    editor.update(&mut visual, |view, _| {
        view.persistence.pending_open_path = Some(std::path::PathBuf::from("/tmp/next.hex"));
    });
    visual.update(|window, cx| {
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    });
    editor.update(&mut visual, |view, cx| {
        view.persistence.pending_open_path = None;
        view.cancel_project_open();
        view.error = None;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert!(view.pending_edits.pending_project_tempo.is_none());
        let control = &view
            .surfaces
            .transport
            .read(cx)
            .state
            .tempo_control
            .as_ref()
            .expect("tempo control")
            .entity;
        assert!((control.read(cx).value() - 155.0).abs() < 1e-6);
    });
}
