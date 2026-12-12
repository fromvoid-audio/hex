//! Rendered GPUI tests for Console scene reordering and Arrangement transfers.

use super::*;
use hex_project::SceneId;

fn console_scene_fixture(
    cx: &mut TestAppContext,
) -> (gpui::AnyWindowHandle, Entity<EditorView>, SceneId) {
    cx.update(super::super::super::bind_editor_keys);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track".into(),
            },
        )))
        .unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "chorus".into(),
            },
        )))
        .unwrap();
    let event = next(&service);
    let Some(Created::Scene(chorus)) = event.created else {
        panic!("expected chorus scene");
    };
    let track = event.state.project.tracks()[0].id();
    // Give the scene an active 4-beat (1-bar) MIDI cell so default placement duration is 4 quarters.
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene: chorus,
                name: "chords".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            },
        )))
        .unwrap();
    let event = next(&service);
    assert!(event.error.is_none(), "{:?}", event.error);
    let (handle, editor) = section_test_window(cx, service, event.state);
    (handle, editor, chorus)
}

#[gpui::test]
fn drag_console_scene_to_main_track_copies_contents_undoes_and_persists(cx: &mut TestAppContext) {
    let (handle, editor, chorus) = console_scene_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Hold the Console scene name and use Tab to reveal the Arrangement target.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.set_mode(EditorMode::Session);
            view.focus.focus(window);
            cx.notify();
        });
    });
    visual.run_until_parked();
    let source = visual
        .debug_bounds(Box::leak(
            format!("console-scene-menu-{}", chorus.value()).into_boxed_str(),
        ))
        .expect("console scene name")
        .center();
    let modifiers = Modifiers::default();
    visual.simulate_mouse_down(source, gpui::MouseButton::Left, modifiers);
    visual.simulate_mouse_move(
        gpui::point(source.x - gpui::px(10.0), source.y),
        gpui::MouseButton::Left,
        modifiers,
    );
    visual.run_until_parked();
    assert!(visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let main_lane = visual
        .debug_bounds("main-track-lane")
        .expect("arrangement main track lane");
    let target = gpui::point(main_lane.origin.x + gpui::px(4.0), main_lane.center().y);
    let drop_y = f32::from(target.y);
    visual.simulate_mouse_move(target, gpui::MouseButton::Left, modifiers);
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("arrangement-section-0").is_some(),
        "live hover preview must paint on main-track-lane"
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .is_empty(),
            "hover must never mutate canonical project state"
        );
    });

    visual.simulate_mouse_up(target, gpui::MouseButton::Left, modifiers);
    // Delayed terminal/repaint check (AGENTS.md Golden Rule #6): run multiple repaints BEFORE delivering terminal.
    visual.run_until_parked();
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.timeline_nav.sections.pending(),
            "frozen preview receipt must stay pending until exact acknowledgement"
        );
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .is_empty()
        );
    });
    assert!(
        visual.debug_bounds("arrangement-section-0").is_some(),
        "frozen final preview must remain painted across repaints before terminal acknowledgement"
    );

    // Deliver exact terminal acknowledgement from service and install canonical scene copy.
    let first_event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(first_event.error.is_none(), "{:?}", first_event.error);
    editor.update(&mut visual, |view, cx| {
        view.receive(first_event);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.timeline_nav.sections.pending());
        let sections = view.state.as_ref().unwrap().project.arrangement_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].linked_scene(), None);
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        let copied = &track.midi_clips()[0];
        assert_eq!(copied.name(), "chords");
        assert_eq!(copied.start(), sections[0].start());
        assert_eq!(copied.length(), BeatTime::from_quarters(4).unwrap());
        assert_eq!(sections[0].name(), "chorus");
    });

    // 2. Repeated placement of the SAME Console scene later on the Main track.
    let second_payload = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        ConsoleSceneDrag {
            project_generation: view.project_generation,
            revision: state.revision,
            scene: chorus,
            row: 0,
            name: "chorus".into(),
            color: ElementColor::Rose,
        }
    });
    let second_x = f32::from(main_lane.origin.x) + f32::from(main_lane.size.width) * 0.6;
    editor.update(&mut visual, |view, cx| {
        assert!(view.drop_console_scene_on_main_track(
            &second_payload,
            second_x,
            drop_y,
            Modifiers::default()
        ));
        cx.notify();
    });
    let second_event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(second_event.error.is_none(), "{:?}", second_event.error);
    editor.update(&mut visual, |view, cx| {
        view.receive(second_event);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.arrangement_sections().len(), 2);
        assert_eq!(project.linked_sections_for_scene(chorus).count(), 0);
        assert_eq!(project.tracks()[0].midi_clips().len(), 2);
    });

    // 3. One Undo removes the repeated placement; Redo restores its contents.
    editor.update(&mut visual, |view, _| {
        view.service.submit(Request::Undo).unwrap();
    });
    let undo_event = editor.update(&mut visual, |view, _| next(&view.service));
    editor.update(&mut visual, |view, cx| {
        view.receive(undo_event);
        cx.notify();
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.tracks()[0]
                .midi_clips()
                .len(),
            1
        );
    });
    editor.update(&mut visual, |view, _| {
        view.service.submit(Request::Redo).unwrap();
    });
    let redo_event = editor.update(&mut visual, |view, _| next(&view.service));
    editor.update(&mut visual, |view, cx| {
        view.receive(redo_event);
        cx.notify();
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.tracks()[0]
                .midi_clips()
                .len(),
            2
        );
    });

    // 4. Save/reopen round-trip through hex-session retains both copied clips.
    let save_dir = crate::test_temp::TestTempDir::new("hex-scene-drop");
    let save_path = save_dir.join("linked-scenes.hex");
    editor.update(&mut visual, |view, _| {
        view.service
            .submit(Request::SaveNew(save_path.clone()))
            .unwrap();
    });
    let save_event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(save_event.error.is_none(), "{:?}", save_event.error);
    editor.update(&mut visual, |view, cx| {
        view.receive(save_event);
        cx.notify();
    });
    editor.update(&mut visual, |view, _| {
        view.service
            .submit(Request::Open(save_path.clone()))
            .unwrap();
    });
    let open_event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(open_event.error.is_none(), "{:?}", open_event.error);
    assert_eq!(open_event.state.project.tracks()[0].midi_clips().len(), 2);
}

#[gpui::test]
fn console_scene_drop_rejects_main_bus_other_track_overlap_cancel_stale_and_replaced_project(
    cx: &mut TestAppContext,
) {
    let (handle, editor, chorus) = console_scene_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let main_lane = visual
        .debug_bounds("main-track-lane")
        .expect("arrangement main track lane");
    let main_bus_header = visual
        .debug_bounds("main-track-header")
        .expect("main bus header");
    let content_area = visual
        .debug_bounds("arrangement-content")
        .expect("ordinary tracks area");

    let payload = editor.read_with(&visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        ConsoleSceneDrag {
            project_generation: view.project_generation,
            revision: state.revision,
            scene: chorus,
            row: 0,
            name: "chorus".into(),
            color: ElementColor::Blue,
        }
    });
    let initial_revision = payload.revision;

    // 1. Dropping on Main bus header (NOT Main track lane) is rejected.
    editor.update(&mut visual, |view, _| {
        assert!(!view.drop_console_scene_on_main_track(
            &payload,
            f32::from(main_bus_header.center().x),
            f32::from(main_bus_header.center().y),
            Modifiers::default(),
        ));
    });

    // 2. Dropping on ordinary track area is rejected.
    editor.update(&mut visual, |view, _| {
        assert!(!view.drop_console_scene_on_main_track(
            &payload,
            f32::from(content_area.center().x),
            f32::from(content_area.center().y),
            Modifiers::default(),
        ));
    });

    // 3. Escape cancels an active hover preview cleanly with zero canonical mutations.
    editor.update(&mut visual, |view, cx| {
        view.begin_console_scene_drag(payload.clone());
        assert!(view.hover_console_scene_on_main_track(
            &payload,
            f32::from(main_lane.origin.x) + 4.0,
            f32::from(main_lane.center().y),
            Modifiers::default(),
        ));
        assert!(view.cancel_section_pointer());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("arrangement-section-0").is_none());

    // 4. Stale revision and replaced project generation are both refused cleanly.
    let stale_rev = ConsoleSceneDrag {
        revision: initial_revision.saturating_add(99),
        ..payload.clone()
    };
    let replaced_gen = ConsoleSceneDrag {
        project_generation: payload.project_generation.wrapping_add(1),
        ..payload.clone()
    };
    editor.update(&mut visual, |view, _| {
        assert!(!view.drop_console_scene_on_main_track(
            &stale_rev,
            f32::from(main_lane.origin.x) + 4.0,
            f32::from(main_lane.center().y),
            Modifiers::default(),
        ));
        assert!(!view.drop_console_scene_on_main_track(
            &replaced_gen,
            f32::from(main_lane.origin.x) + 4.0,
            f32::from(main_lane.center().y),
            Modifiers::default(),
        ));
        assert!(!view.timeline_nav.sections.pending());
        assert_eq!(view.state.as_ref().unwrap().revision, initial_revision);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .is_empty()
        );
    });
}

#[gpui::test]
fn arranger_scene_drag_copies_an_exact_scene_into_the_console(cx: &mut TestAppContext) {
    let (handle, editor, chorus) = console_scene_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        view.service
            .submit(Request::EditArrangementSection {
                project_generation: view.project_generation,
                revision: state.revision,
                command: Command::from(
                    hex_project::SectionCommand::CopyConsoleSceneToArrangement {
                        scene: chorus,
                        start: BeatTime::ZERO,
                        color: ElementColor::Blue,
                    },
                ),
            })
            .unwrap();
    });
    let event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(event.error.is_none(), "{:?}", event.error);
    editor.update(&mut visual, |view, cx| {
        view.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    let header = visual.debug_bounds("arrangement-section-header-0").unwrap();
    let source = gpui::point(header.left() + gpui::px(30.0), header.center().y);
    let modifiers = Modifiers {
        shift: true,
        alt: true,
        ..Modifiers::default()
    };
    visual.simulate_mouse_down(source, gpui::MouseButton::Left, modifiers);
    visual.simulate_mouse_move(
        gpui::point(source.x + gpui::px(12.0), source.y),
        gpui::MouseButton::Left,
        modifiers,
    );
    visual.run_until_parked();
    assert!(visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let target = visual
        .debug_bounds("console-append-scene-drop")
        .unwrap()
        .center();
    visual.simulate_mouse_move(target, gpui::MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, gpui::MouseButton::Left, Modifiers::default());
    let event = editor.update(&mut visual, |view, _| next(&view.service));
    assert!(event.error.is_none(), "{:?}", event.error);
    let Some(Created::Scene(scene)) = event.created else {
        panic!("console scene");
    };
    let project = &event.state.project;
    let track = &project.tracks()[0];
    let arranger = &track.midi_clips()[0];
    let Some(hex_project::SessionCellContent::Midi(copied)) =
        project.session_cell(track.id(), scene)
    else {
        panic!("console clip");
    };
    assert_ne!(scene, chorus);
    assert_ne!(copied.id(), arranger.id());
    assert_eq!(copied.name(), arranger.name());
    assert_eq!(copied.source().source_length(), arranger.length());
    assert_eq!(project.session_cells().len(), 2);
}

#[gpui::test]
fn drag_console_scene_names_reorders_rows_in_both_directions(cx: &mut TestAppContext) {
    let (handle, editor, chorus) = console_scene_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, cx| {
        view.set_mode(EditorMode::Session);
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "verse".into()
            },
        ))));
        cx.notify();
    });
    settle(&editor, &mut visual);
    let initial = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let verse = initial.scenes()[1].id();
    let name = |id: SceneId| -> &'static str {
        Box::leak(format!("console-scene-menu-{}", id.value()).into_boxed_str())
    };
    let source = name(chorus);
    let target = name(verse);
    for expected in [[verse, chorus], [chorus, verse]] {
        let start = visual.debug_bounds(source).unwrap().center();
        let end = visual.debug_bounds(target).unwrap().center();
        let modifiers = Modifiers::default();
        visual.simulate_mouse_down(start, MouseButton::Left, modifiers);
        visual.simulate_mouse_move(
            point(start.x - px(10.0), start.y),
            MouseButton::Left,
            modifiers,
        );
        visual.run_until_parked();
        visual.simulate_mouse_move(end, MouseButton::Left, modifiers);
        visual.run_until_parked();
        visual.simulate_mouse_up(end, MouseButton::Left, modifiers);
        settle(&editor, &mut visual);
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(
                project.scenes().iter().map(|s| s.id()).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(project.session_cells(), initial.session_cells());
            assert_eq!(view.session_grid.selected_scene, Some(chorus));
        });
    }
}
