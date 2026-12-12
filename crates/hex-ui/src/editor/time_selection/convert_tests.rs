//! Rendered GPUI tests for toggling Arrangement and piano-roll selections with `y`.

use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
use gpui::{Modifiers, TestAppContext, VisualTestContext};
use hex_project::{BeatTime, Command, Created, Editor, Project};
use std::sync::Arc;

#[gpui::test]
fn y_converts_single_and_multi_track_clip_selections_to_time_selection_and_yields_to_keyboard(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (mut project, track_a, track_b, audio_clip) = audio_project();
    let mut ed = Editor::new(project, 8).expect("editor");
    let Created::Clip(midi_clip) = ed
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: track_b,
            start: BeatTime::from_quarters(2).expect("start"),
            length: BeatTime::from_quarters(3).expect("length"),
        }))
        .expect("place midi clip")
    else {
        panic!("midi clip");
    };
    project = ed.project().clone();
    let expected_audio = {
        let c = &project.track(track_a).unwrap().clips()[0];
        (c.start(), c.start() + c.duration())
    };
    let expected_midi = {
        let c = &project.track(track_b).unwrap().midi_clips()[0];
        let map = project.tempo_map();
        let s = map.beat_to_frame(c.start()).unwrap();
        let e = map
            .beat_to_frame(BeatTime::from_raw(c.start().raw() + c.length().raw()))
            .unwrap();
        (s, e)
    };

    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // 1. Single audio clip selected -> `y` converts to track-scoped time selection.
    editor.update_in(&mut visual, |view, window, cx| {
        view.select_clip_header(track_a, audio_clip, Modifiers::default(), window, cx);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        let range = view
            .normalized_time_selection()
            .expect("single clip converts to time selection");
        assert_eq!(range.tracks(), &[track_a]);
        assert_eq!((range.start(), range.end()), expected_audio);
        assert!(!view.interaction.time_selection_project_scope);
        assert_eq!(view.selected_clip, None);
        assert_eq!(
            view.interaction.edit_cursor.map(|c| (c.track, c.frame)),
            Some((Some(track_a), expected_audio.0))
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });

    // 2. Multi-clip selection across tracks (audio + MIDI) -> `y` converts to union bounds.
    editor.update_in(&mut visual, |view, window, cx| {
        view.interaction.time_selection = None;
        view.select_clip_header(track_a, audio_clip, Modifiers::default(), window, cx);
        let cmd = Modifiers {
            platform: true,
            ..Modifiers::default()
        };
        view.select_clip_header(track_b, midi_clip, cmd, window, cx);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        let range = view
            .normalized_time_selection()
            .expect("multi-clip selection converts to time selection");
        assert_eq!(range.tracks(), &[track_a, track_b]);
        assert_eq!(
            (range.start(), range.end()),
            (
                expected_audio.0.min(expected_midi.0),
                expected_audio.1.max(expected_midi.1)
            )
        );
        assert!(!view.interaction.time_selection_project_scope);
        assert_eq!(view.selected_clip, None);
    });

    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.normalized_time_selection().is_none());
        assert_eq!(view.selected_clip_ids(), [audio_clip, midi_clip]);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });

    // A project range selects a partially intersected clip, but not a clip at its end.
    let start = expected_audio.0 + 1;
    let end = expected_midi.0;
    editor.update(&mut visual, |view, cx| {
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.select_project_time_range(start, end, view.project_generation, revision));
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.normalized_time_selection().is_none());
        assert_eq!(view.selected_clip_ids(), [audio_clip]);
    });

    // Keep an empty stretch of time selected so the user can still work with it.
    editor.update(&mut visual, |view, cx| {
        let revision = view.state.as_ref().unwrap().revision;
        let start = expected_audio.1.max(expected_midi.1) + 1;
        assert!(view.select_project_time_range(
            start,
            start + 24_000,
            view.project_generation,
            revision
        ));
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.normalized_time_selection().is_some());
        assert!(view.selected_clip_ids().is_empty());
    });

    // 3. Computer MIDI keyboard active -> `y` yields and does NOT convert.
    editor.update_in(&mut visual, |view, window, cx| {
        view.interaction.time_selection = None;
        view.select_clip_header(track_a, audio_clip, Modifiers::default(), window, cx);
        view.recording.computer_keyboard.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(
            view.normalized_time_selection().is_none(),
            "computer keyboard mode must retain plain `y` for musical notes"
        );
        assert_eq!(view.selected_clip, Some(audio_clip));
    });
}

#[gpui::test]
fn y_converts_selected_midi_notes_and_arrangement_loop_region_to_time_selection(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let mut ed = Editor::new(Project::new(48_000).expect("project"), 8).expect("editor");
    let Created::Track(track) = ed
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "midi".into(),
        }))
        .expect("track")
    else {
        panic!("track");
    };
    let Created::Clip(clip) = ed
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(4).expect("len"),
        }))
        .expect("clip")
    else {
        panic!("clip");
    };
    let Created::Note(note_a) = ed
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ONE,
            duration: BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }))
        .expect("note a")
    else {
        panic!("note a");
    };
    let Created::Note(note_b) = ed
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::from_quarters(2).expect("s2"),
            duration: BeatTime::ONE,
            pitch: 64,
            channel: 0,
            velocity: 100,
        }))
        .expect("note b")
    else {
        panic!("note b");
    };
    ed.execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
        start: 24_000,
        end: 96_000,
        enabled: true,
    }))
    .expect("set loop");
    let project = ed.project().clone();

    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // 1. MIDI clip editor focused with selected notes -> `y` converts to MIDI time selection.
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = false;
        view.selected_track = Some(track);
        view.selected_clip = Some(clip);
        view.set_detail_context(Some(clip));
        view.midi_editor.selection.set_single(note_a);
        view.midi_editor.selection.toggle(note_b).unwrap();
        cx.notify();
    });
    visual.update(|window, cx| editor.read(cx).midi_editor.focus.focus(window));
    visual.run_until_parked();

    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.midi_time_selection_bounds(),
            Some((
                BeatTime::ONE.raw(),
                BeatTime::from_quarters(3).unwrap().raw()
            ))
        );
        assert!(view.midi_editor.selection.is_empty());
        assert_eq!(view.midi_editor.marker, Some(BeatTime::ONE.raw()));
    });

    visual.simulate_keystrokes("y");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.midi_time_selection_bounds().is_none());
        assert_eq!(view.midi_editor.selection.ids(), [note_a, note_b]);
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });

    // 2. Arrangement focused with no clip/time selection -> `y` converts loop region.
    editor.update(&mut visual, |view, cx| {
        view.selected_clip = None;
        view.reconcile_clip_selection();
        view.interaction.time_selection = None;
        view.selected_track = Some(track);
        cx.notify();
    });
    visual.update(|window, cx| editor.read(cx).focus.focus(window));
    visual.run_until_parked();

    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        let range = view
            .normalized_time_selection()
            .expect("loop region converts to track time selection");
        assert_eq!(range.tracks(), &[track]);
        assert_eq!((range.start(), range.end()), (24_000, 96_000));
        assert!(!view.interaction.time_selection_project_scope);
    });

    // 3. Main selected with no clip/time selection -> `y` converts loop region to project scope.
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = None;
        view.device_panel.main_selected = Some(view.project_generation);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("y");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        let range = view
            .normalized_time_selection()
            .expect("loop region with Main selected converts to project time selection");
        assert_eq!((range.start(), range.end()), (24_000, 96_000));
        assert!(view.interaction.time_selection_project_scope);
    });
}
