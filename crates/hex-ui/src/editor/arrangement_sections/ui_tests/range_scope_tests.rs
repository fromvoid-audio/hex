//! Main selects time for scenes; both beat rulers select time on every track.
use super::*;
use crate::editor::viewport::Viewport;
use gpui::{Bounds, Pixels, Point};
use hex_project::{ClipCommand, TimeRange, TrackCommand};

fn drag(visual: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>, free: bool) {
    let modifiers = if free {
        Modifiers::secondary_key()
    } else {
        Modifiers::default()
    };
    visual.simulate_mouse_down(from, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(to, MouseButton::Left, modifiers);
    visual.simulate_mouse_up(to, MouseButton::Left, modifiers);
    visual.run_until_parked();
}

/// A point on the lower body of Main, below the scene headers.
fn main_body(view: &EditorView, quarters: u64) -> Point<Pixels> {
    let [_, top, _, height] = view.section_layout().unwrap();
    point(position(view, quarters).x, px(top + height * 0.75))
}

fn frames(view: &EditorView, start: u64, end: u64) -> (u64, u64) {
    let state = view.state.as_ref().unwrap();
    let frame = |quarters| {
        state
            .project
            .tempo_map()
            .beat_to_frame(BeatTime::from_quarters(quarters).unwrap())
            .unwrap()
    };
    (frame(start), frame(end))
}

/// Changes the project through the worker itself, outside the editor's own requests.
fn submit(editor: &Entity<EditorView>, visual: &mut VisualTestContext, request: Request) {
    editor.update(visual, |view, cx| {
        let before = view.state.as_ref().unwrap().revision;
        view.service.submit(request).unwrap();
        while view.state.as_ref().unwrap().revision == before {
            let event = next(&view.service);
            assert!(event.error.is_none(), "{:?}", event.error);
            view.receive(event);
        }
        cx.notify();
    });
    visual.run_until_parked();
}

#[gpui::test]
fn main_drag_selects_scene_time_without_any_track_and_g_merges_the_scenes(cx: &mut TestAppContext) {
    let (handle, editor, ids) = touching_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (from, to, before) = editor.read_with(&visual, |view, _| {
        (
            main_body(view, 1),
            main_body(view, 6),
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    let track = before.tracks()[0].id();
    // Ordinary content selected beforehand must not survive the scene range.
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        cx.notify();
    });
    drag(&mut visual, from, to, false);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.scene_time_range(), Some(frames(view, 1, 6)));
        assert!(view.normalized_time_selection().is_none());
        assert!(!view.interaction.time_selection_project_scope);
        assert_eq!(view.selected_track, None);
        assert!(view.selected_clip_ids().is_empty());
        assert_eq!(view.playback_start_frame(), frames(view, 1, 6).0);
    });
    assert!(visual.debug_bounds("main-project-time-selection").is_some());
    let overlay = Box::leak(format!("edit-time-selection-{}", track.value()).into_boxed_str());
    assert!(visual.debug_bounds(overlay).is_none());

    // No track command reaches content through the range.
    for keys in ["cmd-c", "cmd-x", "backspace", "cmd-d", "e"] {
        visual.simulate_keystrokes(keys);
        editor.update(&mut visual, |view, _| {
            assert_eq!(
                view.error.take().as_deref(),
                Some("this range selects scenes · drag a beat ruler to select time on every track"),
                "{keys}"
            );
            assert!(!view.edit_pending(), "{keys}");
            assert_eq!(view.test_probes.last_time_request, None, "{keys}");
            assert_eq!(view.state.as_ref().unwrap().project, before, "{keys}");
        });
    }

    visual.simulate_keystrokes("g");
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let [merged] = project.arrangement_sections() else {
            panic!("one merged scene")
        };
        assert_eq!(merged.id(), ids[0]);
        assert_eq!(merged.start(), BeatTime::ZERO);
        assert_eq!(merged.end(), BeatTime::from_quarters(8).unwrap());
        assert_eq!(project.tracks(), before.tracks());
    });
}

#[gpui::test]
fn shift_extends_a_main_range_and_one_scene_alone_cannot_merge(cx: &mut TestAppContext) {
    let (handle, editor, _) = touching_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let at = |visual: &VisualTestContext, quarters| {
        editor.read_with(visual, |view, _| main_body(view, quarters))
    };
    let (one, two, three) = (at(&visual, 1), at(&visual, 2), at(&visual, 3));
    drag(&mut visual, one, two, false);
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    // Shift over a scene extends the scene span instead, so extend on a gap.
    let gap = at(&visual, 10);
    visual.simulate_click(gap, shift);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.scene_time_range(), Some(frames(view, 1, 10)));
    });
    drag(&mut visual, one, three, false);
    visual.simulate_keystrokes("g");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("select empty time to create a scene, or two scenes to merge")
        );
        assert!(!view.edit_pending());
    });
    visual.simulate_keystrokes("escape");
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.time_selection.is_none());
    });
}

fn ruler_point(row: Bounds<Pixels>, x: Pixels) -> Point<Pixels> {
    point(x, row.center().y)
}

#[gpui::test]
fn both_beat_rulers_select_the_same_project_range_in_both_directions(cx: &mut TestAppContext) {
    let (handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    submit(
        &editor,
        &mut visual,
        Request::Edit(Command::from(TrackCommand::AddTrack {
            name: "second".into(),
        })),
    );
    for viewport in [
        None,
        Some(Viewport {
            start: 24_000,
            length: 300_000,
        }),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.viewport = viewport;
            cx.notify();
        });
        visual.run_until_parked();
        let main = visual.debug_bounds("pinned-main-track").unwrap();
        let lane = visual.debug_bounds("main-track-lane").unwrap();
        let top = visual.debug_bounds("arrangement-beat-row").unwrap();
        let bottom = visual.debug_bounds("bottom-beat-row").unwrap();
        assert_eq!(bottom.top(), main.bottom());
        for row in [top, bottom] {
            assert_eq!((row.left(), row.right()), (lane.left(), lane.right()));
        }
        let beat = editor.read_with(&visual, |view, _| frames(view, 2, 5));
        for frame in [beat.0, beat.1] {
            let tick = |visual: &mut VisualTestContext, name: &str| {
                visual
                    .debug_bounds(Box::leak(format!("{name}-{frame}").into_boxed_str()))
                    .map(|bounds| bounds.left())
            };
            assert_eq!(
                tick(&mut visual, "ruler-tick"),
                tick(&mut visual, "bottom-ruler-tick")
            );
        }
        for free in [false, true] {
            // Off the grid, so snapped and free bounds differ.
            let xs = [0.23, 0.61].map(|part| lane.left() + lane.size.width * part);
            let mut ranges: Vec<TimeRange> = Vec::new();
            for row in [top, bottom] {
                for [from, to] in [xs, [xs[1], xs[0]]] {
                    drag(
                        &mut visual,
                        ruler_point(row, from),
                        ruler_point(row, to),
                        free,
                    );
                    ranges.push(editor.read_with(&visual, |view, _| {
                        assert!(view.interaction.time_selection_project_scope);
                        assert!(!view.scrub_active());
                        view.normalized_time_selection().expect("project range")
                    }));
                    for track in ranges[0].tracks() {
                        let overlay = Box::leak(
                            format!("edit-time-selection-{}", track.value()).into_boxed_str(),
                        );
                        assert!(visual.debug_bounds(overlay).is_some());
                    }
                    assert!(visual.debug_bounds("main-project-time-selection").is_some());
                }
            }
            assert_eq!(ranges[0].tracks().len(), 2);
            assert!(ranges.iter().all(|range| *range == ranges[0]), "{ranges:?}");
        }
    }
    // Only the ruler above the tracks shows seconds.
    let elapsed = visual.debug_bounds("arrangement-elapsed-row").unwrap();
    assert!(elapsed.top() < visual.debug_bounds("arrangement-beat-row").unwrap().top());
}

#[gpui::test]
fn ruler_clicks_and_the_seconds_row_still_seek(cx: &mut TestAppContext) {
    let (handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, cx| {
        // Hold the seek so its target can be read.
        view.audio_pub.pending_seek_ticket = Some(1);
        cx.notify();
    });
    visual.run_until_parked();
    let top = visual.debug_bounds("arrangement-beat-row").unwrap();
    let bottom = visual.debug_bounds("bottom-beat-row").unwrap();
    let (x, expected) =
        editor.read_with(&visual, |view, _| (position(view, 3).x, frames(view, 3, 4)));
    for row in [top, bottom] {
        let press = ruler_point(row, x);
        visual.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(press, MouseButton::Left, Modifiers::default());
        editor.update(&mut visual, |view, _| {
            assert_eq!(view.scrub_target(), Some(expected.0));
            assert!(view.interaction.time_selection.is_none());
            view.cancel_scrub();
        });
    }
    let seconds = visual.debug_bounds("arrangement-elapsed-row").unwrap();
    let from = ruler_point(seconds, seconds.left() + px(20.0));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        ruler_point(seconds, x),
        MouseButton::Left,
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.scrub_target(), Some(expected.0));
        assert!(view.interaction.time_selection.is_none());
    });
    visual.simulate_mouse_up(
        ruler_point(seconds, x),
        MouseButton::Left,
        Modifiers::default(),
    );
}

#[gpui::test]
fn deleting_a_ruler_range_edits_audio_midi_and_hidden_rows_as_one_undo_step(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let wav = crate::test_temp::TestTempFile::new("ruler-range", "wav");
    crate::test_temp::write_silent_pcm16_wav(wav.path(), 384_000);
    submit(
        &editor,
        &mut visual,
        Request::Import(wav.path().to_path_buf()),
    );
    // Push the last MIDI track far below the visible rows.
    for index in 0..30 {
        submit(
            &editor,
            &mut visual,
            Request::Edit(Command::from(TrackCommand::AddTrack {
                name: format!("row {index}"),
            })),
        );
    }
    let last = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .last()
            .unwrap()
            .id()
    });
    submit(
        &editor,
        &mut visual,
        Request::Edit(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: last,
            start: BeatTime::ZERO,
            length: BeatTime::from_quarters(16).unwrap(),
        })),
    );
    let last_lane = Box::leak(format!("arrangement-lane-{}", last.value()).into_boxed_str());
    assert!(
        visual.debug_bounds(last_lane).is_none(),
        "row is off screen"
    );

    for selector in ["arrangement-beat-row", "bottom-beat-row"] {
        let row = visual.debug_bounds(selector).unwrap();
        let (from, to, span, before) = editor.read_with(&visual, |view, _| {
            (
                position(view, 2).x,
                position(view, 5).x,
                frames(view, 2, 5),
                view.state.as_ref().unwrap().project.clone(),
            )
        });
        drag(
            &mut visual,
            ruler_point(row, from),
            ruler_point(row, to),
            false,
        );
        let range = editor.read_with(&visual, |view, _| view.normalized_time_selection().unwrap());
        assert_eq!((range.start(), range.end()), span);
        // The exact canonical edit defines what "only this time" means.
        let mut model = hex_project::Editor::new((*before).clone(), 8).unwrap();
        model
            .execute(Command::from(ClipCommand::DeleteTimeRange { range }))
            .unwrap();
        visual.simulate_keystrokes("backspace");
        settle(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.tracks(), model.project().tracks());
            assert_eq!(project.track(last).unwrap().midi_clips().len(), 2);
            assert_eq!(
                project.arrangement_sections(),
                before.arrangement_sections()
            );
        });
        visual.simulate_keystrokes("cmd-z");
        settle(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks(),
                before.tracks()
            );
        });
    }
}
