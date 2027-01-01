//! Clip shortcuts and dragging on a range drawn in Main. Duplicate and delete
//! include the music; the other edits change scenes alone.
use super::range_scope_tests::{drag, frames, main_body};
use super::*;

fn scenes(view: &EditorView) -> Vec<(u64, u64)> {
    let quarter = BeatTime::ONE.raw();
    let project = &view.state.as_ref().unwrap().project;
    let sections = project.arrangement_sections().iter();
    sections
        .map(|section| {
            (
                section.start().raw() / quarter,
                section.end().raw() / quarter,
            )
        })
        .collect()
}

/// Scenes on beats 0..4 and 4..8, with the range drawn over `start..end`.
fn selected(
    cx: &mut TestAppContext,
    (start, end): (u64, u64),
) -> (
    VisualTestContext,
    Entity<EditorView>,
    Arc<hex_project::Project>,
) {
    let (handle, editor, _) = touching_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let (from, to, before) = editor.read_with(&visual, |view, _| {
        (
            main_body(view, start),
            main_body(view, end),
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    drag(&mut visual, from, to, false);
    (visual, editor, before)
}

#[track_caller]
fn check(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    before: &hex_project::Project,
    expected: &[(u64, u64)],
    range: (u64, u64),
) {
    settle(editor, visual);
    editor.read_with(visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(scenes(view), expected);
        assert_eq!(
            view.scene_time_range(),
            Some(frames(view, range.0, range.1))
        );
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.differs_only_in_arrangement_sections(before));
        // Saving and opening keeps the edited scenes.
        let saved = hex_storage::encode(project).unwrap();
        let reopened = hex_storage::decode(&saved).unwrap();
        assert_eq!(
            reopened.arrangement_sections(),
            project.arrangement_sections()
        );
    });
}

#[gpui::test]
fn a_scene_range_cuts_pastes_splits_and_deletes(cx: &mut TestAppContext) {
    let (mut visual, editor, before) = selected(cx, (2, 8));
    visual.simulate_keystrokes("cmd-x");
    check(&mut visual, &editor, &before, &[(0, 2)], (2, 8));

    // One Undo step brings the exact scenes back.
    visual.simulate_keystrokes("cmd-z");
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.arrangement_sections(),
            before.arrangement_sections()
        );
    });

    // The cut scenes land at the cursor in the lane, and the range follows.
    let click = editor.read_with(&visual, |view, _| main_body(view, 10));
    visual.simulate_click(click, Modifiers::default());
    visual.simulate_keystrokes("cmd-v");
    let pasted = [(0, 4), (4, 8), (10, 12), (12, 16)];
    check(&mut visual, &editor, &before, &pasted, (10, 16));

    let (from, to) = editor.read_with(&visual, |view, _| (main_body(view, 1), main_body(view, 6)));
    drag(&mut visual, from, to, false);
    visual.simulate_keystrokes("e");
    let split = [(0, 1), (1, 4), (4, 6), (6, 8), (10, 12), (12, 16)];
    check(&mut visual, &editor, &before, &split, (1, 6));
}

/// Beats covered by the midi clips of the last track, in order.
fn clips(view: &EditorView) -> Vec<(u64, u64)> {
    let quarter = BeatTime::ONE.raw();
    let project = &view.state.as_ref().unwrap().project;
    let clips = project.tracks().last().unwrap().midi_clips().iter();
    clips
        .map(|clip| {
            let start = clip.start().raw();
            (start / quarter, (start + clip.length().raw()) / quarter)
        })
        .collect()
}

/// `selected` with a new track that has a clip on beats 0..2 and another on 4..6.
fn selected_with_clips(
    cx: &mut TestAppContext,
    range: (u64, u64),
) -> (
    VisualTestContext,
    Entity<EditorView>,
    Arc<hex_project::Project>,
) {
    let (handle, editor, _) = touching_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let edit = |visual: &mut VisualTestContext, command: Command| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)));
        });
        settle(&editor, visual);
    };
    edit(
        &mut visual,
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "pattern".into(),
        }),
    );
    let track = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        project.tracks().last().unwrap().id()
    });
    for start in [0, 4] {
        edit(
            &mut visual,
            Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(start).unwrap(),
                length: BeatTime::from_quarters(2).unwrap(),
            }),
        );
    }
    let (from, to, before) = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        (
            main_body(view, range.0),
            main_body(view, range.1),
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    drag(&mut visual, from, to, false);
    (visual, editor, before)
}

#[gpui::test]
fn duplicating_a_scene_range_repeats_its_scenes_and_clips(cx: &mut TestAppContext) {
    let (mut visual, editor, before) = selected_with_clips(cx, (0, 8));
    // The second press arrives while the first copy is still being applied.
    visual.simulate_keystrokes("cmd-d");
    visual.simulate_keystrokes("cmd-d");
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let expected = [(0, 4), (4, 8), (8, 12), (12, 16), (16, 20), (20, 24)];
        assert_eq!(scenes(view), expected);
        assert_eq!(clips(view), expected.map(|(start, _)| (start, start + 2)));
        let sections = view.state.as_ref().unwrap().project.arrangement_sections();
        for (copy, original) in sections[2..].iter().zip(sections) {
            assert_eq!(copy.name(), original.name());
            assert_eq!(copy.color(), original.color());
            assert_ne!(copy.id(), original.id());
        }
        assert_eq!(view.scene_time_range(), Some(frames(view, 16, 24)));
    });
    // Each Undo takes back one copy and returns the range to its source.
    for (count, range) in [(4, (8, 16)), (2, (0, 8))] {
        visual.simulate_keystrokes("cmd-z");
        settle(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(scenes(view).len(), count);
            assert_eq!(clips(view).len(), count);
            assert_eq!(
                view.scene_time_range(),
                Some(frames(view, range.0, range.1))
            );
        });
    }
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.arrangement_sections(),
            before.arrangement_sections()
        );
        assert_eq!(project.tracks(), before.tracks());
    });
}

#[gpui::test]
fn deleting_a_scene_range_removes_its_scenes_and_clips(cx: &mut TestAppContext) {
    let (mut visual, editor, before) = selected_with_clips(cx, (0, 4));
    visual.simulate_keystrokes("backspace");
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert_eq!(scenes(view), [(0, 4)]);
        assert_eq!(clips(view), [(0, 2)]);
        assert_eq!(
            view.state.as_ref().unwrap().project.arrangement_sections()[0].name(),
            before.arrangement_sections()[1].name()
        );
    });
    visual.simulate_keystrokes("cmd-z");
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.arrangement_sections(),
            before.arrangement_sections()
        );
        assert_eq!(project.tracks(), before.tracks());
    });
}

#[gpui::test]
fn dragging_the_handle_moves_a_scene_range_and_option_copies_it(cx: &mut TestAppContext) {
    let (mut visual, editor, before) = selected(cx, (2, 6));
    let (from, to) = editor.read_with(&visual, |view, _| (position(view, 3), position(view, 9)));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.scene_time_preview(), Some(frames(view, 8, 12)));
        assert_eq!(scenes(view), [(0, 4), (4, 8)]);
    });
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    let moved = [(0, 2), (6, 8), (8, 10), (10, 12)];
    check(&mut visual, &editor, &before, &moved, (8, 12));

    let option = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    let (from, to) = editor.read_with(&visual, |view, _| (position(view, 9), position(view, 3)));
    visual.simulate_mouse_down(from, MouseButton::Left, option);
    visual.simulate_mouse_move(to, MouseButton::Left, option);
    visual.simulate_mouse_up(to, MouseButton::Left, option);
    let copied = [(0, 2), (2, 4), (4, 6), (6, 8), (8, 10), (10, 12)];
    check(&mut visual, &editor, &before, &copied, (2, 6));
}

#[gpui::test]
fn clicking_a_header_under_a_scene_range_selects_that_scene(cx: &mut TestAppContext) {
    let (mut visual, editor, before) = selected(cx, (1, 7));
    let header = editor.read_with(&visual, |view, _| position(view, 2));
    visual.simulate_click(header, Modifiers::default());
    settle(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(view.scene_time_range(), None);
        assert_eq!(
            view.timeline_nav.sections.selected,
            Some(project.arrangement_sections()[0].id())
        );
        assert_eq!(*project, before);
    });
}

#[gpui::test]
fn a_scene_range_is_drawn_over_the_scenes_it_covers(cx: &mut TestAppContext) {
    let (mut visual, _editor, _) = selected(cx, (1, 6));
    let orders = |visual: &mut VisualTestContext, name: &'static str| {
        let layers = visual.rendered_quad_paint_layers(name, false);
        let orders: Vec<_> = layers.iter().map(|(order, _)| *order).collect();
        assert!(!orders.is_empty(), "{name} is not painted");
        orders
    };
    let selection = orders(&mut visual, "main-project-time-selection");
    // The seam on beat 4 lies inside the range.
    let scene = orders(&mut visual, "arrangement-section-trailing-0");
    assert!(selection.iter().min() > scene.iter().max());
}

/// Every filled shape in the Arrangement timeline, in a comparable order.
fn painted(visual: &mut VisualTestContext) -> Vec<String> {
    visual.run_until_parked();
    let mut shapes: Vec<_> = visual
        .rendered_filled_quads("arrangement-surface")
        .into_iter()
        .map(|(bounds, color)| format!("{bounds:?} {color:?}"))
        .collect();
    shapes.sort();
    shapes
}

/// Presses Duplicate and compares what is painted while the edit is still being
/// applied with the result. `header` selects the first scene by its header
/// instead of keeping the range.
fn check_one_step(cx: &mut TestAppContext, range: (u64, u64), header: bool) {
    let (mut visual, editor, _) = selected_with_clips(cx, range);
    let (scene, end) = editor.read_with(&visual, |view, _| frames(view, 4, 6));
    let pattern = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        project.tracks().last().unwrap().id()
    });
    for command in [
        Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[pattern]).unwrap(),
            name: "patterns".into(),
        }),
        Command::from(hex_project::SectionCommand::AddArrangementLocator { frame: end }),
        Command::from(hex_project::TrackCommand::SetLoopRegion {
            start: scene,
            end,
            enabled: true,
        }),
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(command)));
        });
        settle(&editor, &mut visual);
    }
    // The group row draws its own summary, header bars and muted section.
    let group = editor.update(&mut visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let group = project.track(pattern).unwrap().parent_group().unwrap();
        let range = hex_project::TimeRange::new(vec![group], scene, end).unwrap();
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetTimeRangeActive {
                range,
                active: false,
            },
        ))));
        group
    });
    settle(&editor, &mut visual);
    editor.update(&mut visual, |_, cx| cx.notify());
    visual.run_until_parked();
    let id = group.value();
    for row in [
        format!("group-overview-{id}"),
        format!("group-head-top-bar-{id}-0"),
        format!("group-output-mute-{id}-0"),
    ] {
        let row: &'static str = Box::leak(row.into_boxed_str());
        assert!(visual.debug_bounds(row).is_some(), "{row} is not painted");
    }
    if header {
        visual.simulate_keystrokes("escape");
        let first = editor.read_with(&visual, |view, _| position(view, 2));
        visual.simulate_click(first, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            assert!(view.timeline_nav.sections.selected.is_some());
            assert_eq!(view.scene_time_range(), None);
        });
    } else {
        // Grouping selected the group row; the range is still the one duplicated.
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.selection.contains(group));
            assert!(view.scene_time_range().is_some());
        });
    }
    let viewport = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let viewport = view.visible_viewport(view.state.as_ref().unwrap().timeline_frames);
            (viewport.start, viewport.length)
        })
    };
    let resting = viewport(&visual);
    let before = painted(&mut visual);

    visual.simulate_keystrokes("cmd-d");
    let first = painted(&mut visual);
    assert_ne!(first, before);

    let terminal = editor.read_with(&visual, |view, _| next(&view.service));
    let committed = editor.read_with(&visual, |view, _| {
        view.service.try_arrangement_edit_view().unwrap()
    });
    editor.update(&mut visual, |view, cx| {
        assert!(view.observe_duplicate_view(committed));
        cx.notify();
    });
    let second = painted(&mut visual);
    editor.update(&mut visual, |view, cx| {
        view.receive(terminal);
        assert!(view.timeline_nav.sections.pending.is_none());
        cx.notify();
    });
    let last = painted(&mut visual);

    for (stage, shapes) in [("first frame", first), ("committed copy", second)] {
        let moved: Vec<_> = shapes
            .iter()
            .filter(|shape| !last.contains(shape))
            .collect();
        let late: Vec<_> = last
            .iter()
            .filter(|shape| !shapes.contains(shape))
            .collect();
        assert!(
            moved.is_empty() && late.is_empty(),
            "{stage} differs from the result\nmoved: {moved:#?}\nlate: {late:#?}"
        );
    }
    assert_eq!(viewport(&visual), resting);
}

#[gpui::test]
fn duplicating_a_scene_moves_the_whole_timeline_in_one_step(cx: &mut TestAppContext) {
    check_one_step(cx, (0, 4), true);
}

#[gpui::test]
fn duplicating_a_scene_range_moves_the_whole_timeline_in_one_step(cx: &mut TestAppContext) {
    check_one_step(cx, (0, 8), false);
}
