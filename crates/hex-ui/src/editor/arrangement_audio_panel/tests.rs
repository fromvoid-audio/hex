//! Unit and GPUI tests for Arrangement audio Clip View controls and freshness guards.

use super::*;

#[cfg(feature = "ui-test-support")]
mod length_worker_returns;

#[cfg(feature = "ui-test-support")]
fn placed_loop_fixture(
    cx: &mut gpui::TestAppContext,
    mode: AudioViewMode,
) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>, ClipId) {
    use gpui::AppContext;
    use hex_project::{AudioDomainClock, AudioViewPlacement, ClipFade, Created, Editor, Project};
    use std::sync::Arc;
    let mut model = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, clip, .. } = model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "loop fixture".into(),
            path: "never-opened.wav".into(),
            sample_rate: 48_000,
            frames: 480_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    model
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 123,
        }))
        .unwrap();
    let raw_looping = mode == hex_project::AudioViewMode::Once;
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: raw_looping,
        }))
        .unwrap();
    let mut snapshot = model.project().snapshot();
    let c = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
    let edit = c.edit.as_mut().unwrap();
    edit.view_start = 12_000;
    edit.view_end = 36_000;
    edit.placement = Some(AudioViewPlacement {
        mode,
        outer_length: AudioDomainClock::Frames(48_000),
        cycle_phase: 6_000,
    });
    c.duration = 48_000;
    c.fade = ClipFade::neutral(48_000).unwrap();
    let project = Project::from_snapshot(snapshot).unwrap();
    let (handle, editor) =
        super::super::clip_drag_ui_test::editor_window(cx, project, Arc::default());
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            // The merged test constructor owns these paths before starting workers.
            assert!(
                view.browser
                    .directory
                    .starts_with(view.test_environment.root())
            );
            assert!(
                view.browser
                    .places
                    .iter()
                    .all(|p| p.starts_with(view.test_environment.root()))
            );
            view.selected_track = Some(track);
            view.selected_clip = Some(clip);
            view.audio_detail.clip_view_open = true;
            view.focus.focus(window);
            cx.notify();
        })
    })
    .unwrap();
    (handle, editor, clip)
}

#[cfg(feature = "ui-test-support")]
fn visible_loop_button(visual: &mut gpui::VisualTestContext) -> gpui::Point<gpui::Pixels> {
    use gpui::Modifiers;
    visual.run_until_parked();
    let controls = visual.debug_bounds("arrangement-audio-controls").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: controls.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-200.0))),
        modifiers: Modifiers::default(),
        touch_phase: gpui::TouchPhase::Moved,
        ..Default::default()
    });
    visual.run_until_parked();
    let button = visual
        .debug_bounds("audio-clip-loop-toggle")
        .unwrap()
        .center();
    let controls = visual.debug_bounds("arrangement-audio-controls").unwrap();
    assert!(
        controls.contains(&button),
        "loop button {button:?} outside controls {controls:?}"
    );
    button
}

#[cfg(feature = "ui-test-support")]
fn placed_loop_control(cx: &mut gpui::TestAppContext, mode: AudioViewMode) {
    use gpui::{Modifiers, VisualTestContext};
    let (handle, editor, clip) = placed_loop_fixture(cx, mode);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let button = visible_loop_button(&mut visual);
    let raw_looping = mode == AudioViewMode::Once;
    editor.read_with(&visual, |view, _| assert!(!view.edit_pending()));
    visual.simulate_click(button, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.project.clip(clip).unwrap().looping(), raw_looping);
        assert_eq!(
            state
                .project
                .clip(clip)
                .unwrap()
                .audio_edit()
                .unwrap()
                .placement
                .unwrap()
                .mode,
            mode
        );
        assert!(
            matches!(
                view.test_probes
                    .last_enqueued_edit
                    .as_ref()
                    .and_then(Command::as_clip),
                Some(hex_project::ClipCommand::SetClipLooping { clip: id, looping })
                    if *id == clip && *looping == (mode == hex_project::AudioViewMode::Once)
            ),
            "loaded mode={mode:?}, retained source looping={raw_looping}, dispatched={:?}",
            view.test_probes.last_enqueued_edit
        );
        // Apply the actual UI command through canonical history, without
        // claiming this injected-view fixture proves a worker acknowledgement.
        let mut model = hex_project::Editor::new((*state.project).clone(), 8).unwrap();
        let before = model.project().snapshot();
        model
            .execute(view.test_probes.last_enqueued_edit.clone().unwrap())
            .unwrap();
        let current = model.project().clip(clip).unwrap();
        assert_eq!(current.looping(), raw_looping);
        assert_eq!(
            current.source_phase(),
            state.project.clip(clip).unwrap().source_phase()
        );
        assert_ne!(current.audio_edit().unwrap().placement.unwrap().mode, mode);
        assert!(model.undo());
        assert_eq!(model.project().snapshot(), before);
        assert!(model.redo());
        assert_ne!(
            model
                .project()
                .clip(clip)
                .unwrap()
                .audio_edit()
                .unwrap()
                .placement
                .unwrap()
                .mode,
            mode
        );
    });
}

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn review_placed_mode_only_change_invalidates_captured_control(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, VisualTestContext};
    use std::sync::Arc;
    let (handle, editor, _) = placed_loop_fixture(cx, AudioViewMode::Repeat);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let button = visible_loop_button(&mut visual);
    let captured = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let clip = state.project.clip(view.selected_clip.unwrap()).unwrap();
        let captured = ClipWindow {
            track: view.selected_track.unwrap(),
            clip: clip.id(),
            asset: clip.asset(),
            position: clip.start(),
            length: clip.duration(),
            source_start: clip.source_offset(),
            source_length: clip.source_length(),
            source_end: clip.source_offset() + clip.source_length(),
            source_phase: clip.source_phase(),
            source_looping: clip.looping(),
            placement_mode: clip
                .audio_edit()
                .and_then(|edit| edit.placement)
                .map(|p| p.mode),
            gain: clip.gain(),
            event: None,
            pitch_cents: clip.audio_edit().map_or(0, |e| e.domain.pitch_cents),
            asset_frames: state.project.asset(clip.asset()).unwrap().playback_frames(),
            sample_rate: state.project.sample_rate(),
            revision: state.revision,
            generation: view.project_generation,
        };
        assert!(clip_window_is_current(view, captured));
        captured
    });
    editor.update(&mut visual, |view, cx| {
        let old = view.state.as_ref().unwrap();
        let mut snapshot = old.project.snapshot();
        snapshot.tracks[0].audio_clips_mut().unwrap()[0]
            .edit
            .as_mut()
            .unwrap()
            .placement
            .as_mut()
            .unwrap()
            .mode = AudioViewMode::Once;
        // Deliberately retain revision: exercise captured scalar freshness
        // independently of the ordinary revision gate.
        view.state = Some(Arc::new(hex_session::service::ViewState {
            canonical_audio_source: old.canonical_audio_source.clone(),
            comparison_audio: old.comparison_audio.clone(),
            project: Arc::new(hex_project::Project::from_snapshot(snapshot).unwrap()),
            waveforms: old.waveforms.clone(),
            source_overviews: old.source_overviews.clone(),
            audio_clip_waveforms: old.audio_clip_waveforms.clone(),
            midi_preview: old.midi_preview.clone(),
            gain_preview: old.gain_preview.clone(),
            timeline_frames: old.timeline_frames,
            can_undo: old.can_undo,
            can_redo: old.can_redo,
            revision: old.revision,
            unsaved: old.unsaved,
            document_path: old.document_path.clone(),
        }));
        assert!(!clip_window_is_current(view, captured));
        assert!(view.test_probes.last_enqueued_edit.is_none());
        assert_eq!(view.worker_requests_pending, 0);
        cx.notify(); // Model mutation above stands in for a received state.
    });
    // A newly rendered control is valid and must use the new Once mode.
    visual.run_until_parked();
    visual.simulate_click(button, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes
                .last_enqueued_edit
                .as_ref()
                .and_then(Command::as_clip),
            Some(hex_project::ClipCommand::SetClipLooping { looping: true, .. })
        ));
    });
}

#[test]
#[cfg(all(test, not(feature = "ui-test-support")))]
fn review_play_start_uses_retained_source_looping_independent_of_placement_mode() {
    for mode in [AudioViewMode::Once, AudioViewMode::Repeat] {
        for raw in [false, true] {
            let mut captured = window();
            captured.source_looping = raw;
            captured.source_phase = if raw { 7 } else { 0 };
            captured.placement_mode = Some(mode);
            let command = command_for(captured, Field::PlayStart, 1, 1).unwrap();
            if raw {
                assert!(matches!(
                    command.as_clip(),
                    Some(hex_project::ClipCommand::SetClipSourcePhase { phase: 8, .. })
                ));
            } else {
                assert!(matches!(
                    command.as_clip(),
                    Some(hex_project::ClipCommand::TrimClip {
                        source_offset: 21,
                        source_length: 79,
                        ..
                    })
                ));
            }
            assert!(matches!(
                command_for(captured, Field::Looping, 1, 1)
                    .as_ref()
                    .and_then(Command::as_clip),
                Some(hex_project::ClipCommand::SetClipLooping { looping, .. })
                    if *looping == (mode == AudioViewMode::Once)
            ));
            assert!(!captured.loop_tooltip().contains("reset"));
        }
    }
    assert!(window().loop_tooltip().contains("reset play start"));
    let mut ordinary = window();
    ordinary.source_looping = false;
    assert!(matches!(
        command_for(ordinary, Field::Looping, 1, 1)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::SetClipLooping { looping: true, .. })
    ));
}

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn review_placed_repeat_loop_control_dispatches_off(cx: &mut gpui::TestAppContext) {
    placed_loop_control(cx, hex_project::AudioViewMode::Repeat);
}

#[cfg(feature = "ui-test-support")]
#[gpui::test]
fn review_placed_once_loop_control_dispatches_on(cx: &mut gpui::TestAppContext) {
    placed_loop_control(cx, hex_project::AudioViewMode::Once);
}

#[test]
#[cfg(all(test, not(feature = "ui-test-support")))]
fn gain_steps_use_db_units_and_refuse_the_bounds() {
    let mut captured = window();
    assert!(matches!(
        command_for(captured, Field::Gain, -1, 100)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::SetAudioClipGain { millidb: -100, .. })
    ));
    captured.gain = hex_project::ClipGain::new(24_000).unwrap();
    assert!(command_for(captured, Field::Gain, 1, 1_000).is_none());
    captured.gain = hex_project::ClipGain::new(-60_000).unwrap();
    assert!(command_for(captured, Field::Gain, -1, 100).is_none());
}

#[cfg(all(test, not(feature = "ui-test-support")))]
pub(super) fn window() -> ClipWindow {
    use hex_project::{Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "audio".into(),
        }))
        .expect("track")
    else {
        panic!("track")
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "sample.wav".into(),
            sample_rate: 48_000,
            frames: 1_000,
        }))
        .expect("asset")
    else {
        panic!("asset")
    };
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset,
            start: 100,
            duration: 500,
            source_offset: 20,
            source_length: 80,
            looping: true,
        }))
        .expect("clip")
    else {
        panic!("clip")
    };
    ClipWindow {
        track,
        clip,
        asset,
        position: 100,
        length: 500,
        source_start: 20,
        source_length: 80,
        source_end: 100,
        source_phase: editor
            .project()
            .clip(clip)
            .expect("clip data")
            .source_phase(),
        source_looping: true,
        placement_mode: None,
        gain: hex_project::ClipGain::UNITY,
        event: None,
        pitch_cents: 0,
        asset_frames: 1_000,
        sample_rate: 48_000,
        revision: 7,
        generation: 4,
    }
}

#[test]
#[cfg(all(test, not(feature = "ui-test-support")))]
fn controls_map_to_typed_clip_edits_and_loop_toggle() {
    let window = window();
    assert!(matches!(
        command_for(window, Field::Position, 1, 48)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::MoveClip { clip, track, start })
            if *clip == window.clip && *track == window.track && *start == 148
    ));
    assert!(matches!(
        command_for(window, Field::Length, -1, 48)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::TrimClip {
            clip,
            start,
            duration,
            source_offset,
            source_length,
        }) if *clip == window.clip
            && *start == 100
            && *duration == 452
            && *source_offset == 20
            && *source_length == 80
    ));
    assert!(matches!(
        command_for(window, Field::SourceStart, 1, 48)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::TrimClip {
            clip,
            source_offset,
            source_length,
            ..
        }) if *clip == window.clip && *source_offset == 68 && *source_length == 32
    ));
    assert!(matches!(
        command_for(window, Field::SourceEnd, -1, 48)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::TrimClip {
            clip,
            source_offset,
            source_length,
            ..
        }) if *clip == window.clip && *source_offset == 20 && *source_length == 32
    ));
    assert!(matches!(
        command_for(window, Field::PlayStart, 1, 1)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::SetClipSourcePhase { clip, phase })
            if *clip == window.clip && *phase == 1
    ));
    assert!(matches!(
        command_for(window, Field::Looping, 1, 48)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::SetClipLooping {
            clip,
            looping: false
        }) if *clip == window.clip
    ));
}

#[test]
#[cfg(all(test, not(feature = "ui-test-support")))]
fn invalid_edges_and_overflow_refuse_without_partial_command() {
    let window = window();
    assert!(command_for(window, Field::Length, -1, 1_000).is_none());
    assert!(matches!(
        command_for(window, Field::SourceStart, 1, 100)
            .as_ref()
            .and_then(Command::as_clip),
        Some(hex_project::ClipCommand::TrimClip {
            source_offset: 99,
            source_length: 1,
            ..
        })
    ));
    assert!(command_for(window, Field::SourceEnd, 1, u64::MAX).is_none());
    assert!(command_for(window, Field::Position, 1, u64::MAX).is_none());
    assert!(command_for(window, Field::PlayStart, 1, 80).is_none());
}
