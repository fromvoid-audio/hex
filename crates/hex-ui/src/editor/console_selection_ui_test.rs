//! Console header selection is visible, fold-aware, and shared with drag.
use super::{
    EditorMode, EditorView,
    track_reorder_ui_test::{live_tracks, receive},
};
use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_project::{Command, TrackId, TrackSelectionIds};
use hex_session::service::Request;
fn header(visual: &mut VisualTestContext, id: TrackId) -> gpui::Bounds<gpui::Pixels> {
    visual
        .debug_bounds(Box::leak(
            format!("session-track-{}", id.value()).into_boxed_str(),
        ))
        .unwrap()
}
fn click(visual: &mut VisualTestContext, id: TrackId, modifiers: Modifiers) {
    let at = header(visual, id).center();
    visual.simulate_mouse_down(at, MouseButton::Left, modifiers);
    visual.simulate_mouse_up(at, MouseButton::Left, modifiers);
    visual.run_until_parked();
}
fn group(visual: &mut VisualTestContext, editor: &Entity<EditorView>, ids: &[TrackId]) -> TrackId {
    editor.update(visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(ids).unwrap(),
                name: "group".into()
            }
        ))))
    });
    receive(visual, editor);
    editor.read_with(visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|t| t.is_group())
            .unwrap()
            .id()
    })
}
fn session(visual: &mut VisualTestContext, editor: &Entity<EditorView>) {
    visual.update(|w, cx| {
        editor.update(cx, |v, cx| {
            v.set_mode(EditorMode::Session);
            v.focus.focus(w);
            cx.notify();
        })
    });
    visual.run_until_parked();
}
#[gpui::test]
fn double_click_empty_console_cell_creates_and_opens_one_midi_clip(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = live_tracks(cx, 1, false);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::AddScene {
                name: "first".into(),
            },
        ))));
    });
    receive(&mut visual, &editor);
    session(&mut visual, &editor);
    let track = tracks[0];
    let scene = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.scenes()[0].id()
    });
    let position = visual
        .debug_bounds(Box::leak(
            format!("console-cell-{}-{}", track.value(), scene.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    visual.simulate_click(position, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.session_grid.selected_cell, Some((track, scene)));
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(track, scene)
                .is_none()
        );
    });
    visual.simulate_event(gpui::MouseDownEvent {
        position,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    visual.simulate_event(gpui::MouseUpEvent {
        position,
        modifiers: Modifiers::default(),
        button: MouseButton::Left,
        click_count: 2,
    });
    receive(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let Some(hex_project::SessionCellContent::Midi(clip)) = project.session_cell(track, scene)
        else {
            panic!("expected a MIDI clip");
        };
        assert_eq!(view.selected_clip, Some(clip.id()));
        assert!(view.audio_detail.clip_view_open);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .session_cell(track, scene)
                .is_none()
        );
    });
}

#[gpui::test]
fn console_navigation_stays_available_while_recording(cx: &mut TestAppContext) {
    let (mut visual, editor, ids) = live_tracks(cx, 16, false);
    session(&mut visual, &editor);
    let before = header(&mut visual, ids[1]).left();
    editor.update(&mut visual, |view, cx| {
        view.recording.audio.set_test_blocks_edits(ids[0], true);
        assert!(view.edit_pending());
        assert!(!view.drag_available());
        assert!(
            view.scroll_console_horizontal_by(27., cx),
            "scroll during recording"
        );
        view.recording.audio.set_test_blocks_edits(ids[0], false);
    });
    visual.run_until_parked();
    assert!(header(&mut visual, ids[1]).left() < before);
}

#[gpui::test]
fn selected_console_columns_span_the_grid_and_mixer_through_horizontal_scroll(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, ids) = live_tracks(cx, 16, false);
    session(&mut visual, &editor);
    let selection = |id: TrackId| -> &'static str {
        Box::leak(format!("selected-console-column-{}", id.value()).into_boxed_str())
    };
    click(&mut visual, ids[0], Modifiers::default());
    click(
        &mut visual,
        ids[1],
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    for offset in [0.0, 27.0] {
        if offset > 0.0 {
            editor.update(&mut visual, |view, cx| {
                assert!(view.scroll_console_horizontal_by(offset, cx));
            });
            visual.run_until_parked();
        }
        let mixer = visual.debug_bounds("console-mixer-row").unwrap();
        for id in &ids[..2] {
            let column = visual.debug_bounds(selection(*id)).expect("full selection");
            let track = header(&mut visual, *id);
            assert_eq!(column.origin, track.origin);
            assert_eq!(column.size.width, track.size.width);
            assert_eq!(column.bottom(), mixer.bottom());
        }
        assert!(visual.debug_bounds(selection(ids[2])).is_none());
    }
    click(&mut visual, ids[2], Modifiers::default());
    assert!(visual.debug_bounds(selection(ids[0])).is_none());
    assert!(visual.debug_bounds(selection(ids[1])).is_none());
    assert!(visual.debug_bounds(selection(ids[2])).is_some());
}

#[gpui::test]
fn console_multi_selection_is_visible_and_drags_as_one_history_step(cx: &mut TestAppContext) {
    let (mut visual, editor, ids) = live_tracks(cx, 4, false);
    let group = group(&mut visual, &editor, &ids[..1]);
    session(&mut visual, &editor);
    click(&mut visual, ids[1], Modifiers::default());
    click(
        &mut visual,
        ids[2],
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_track_ids(), [ids[1], ids[2]])
    });
    for id in [ids[1], ids[2]] {
        assert!(
            visual
                .debug_bounds(Box::leak(
                    format!("selected-console-track-{}", id.value()).into_boxed_str()
                ))
                .is_some()
        );
    }
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let from = header(&mut visual, ids[2]).center();
    let to = header(&mut visual, group).center();
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("console-track-group-target").is_some());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    receive(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        for id in [ids[1], ids[2]] {
            assert_eq!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(id)
                    .unwrap()
                    .parent_group(),
                Some(group)
            );
        }
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    editor.update(&mut visual, |v, cx| {
        v.set_mode(EditorMode::Arrangement);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(v.selected_track_ids(), [ids[1], ids[2]]);
    });
}

#[gpui::test]
fn console_solo_applies_to_the_selected_tracks(cx: &mut TestAppContext) {
    let (mut visual, editor, ids) = live_tracks(cx, 3, false);
    session(&mut visual, &editor);
    click(&mut visual, ids[0], Modifiers::default());
    click(
        &mut visual,
        ids[1],
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track_ids(), [ids[0], ids[1]])
    });
    let solo = visual
        .debug_bounds(Box::leak(
            format!("console-track-solo-{}", ids[1].value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    visual.simulate_mouse_down(solo, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(solo, MouseButton::Left, Modifiers::default());
    receive(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.track(ids[0]).unwrap().soloed());
        assert!(project.track(ids[1]).unwrap().soloed());
        assert!(!project.track(ids[2]).unwrap().soloed());
        assert_eq!(view.selected_track_ids(), [ids[0], ids[1]]);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(!project.track(ids[0]).unwrap().soloed());
        assert!(!project.track(ids[1]).unwrap().soloed());
    });
}
#[gpui::test]
fn console_shift_range_respects_folded_tracks_and_retains_additive_hidden_selection(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, ids) = live_tracks(cx, 5, false);
    let group = group(&mut visual, &editor, &ids[..2]);
    session(&mut visual, &editor);
    click(&mut visual, ids[0], Modifiers::default());
    let fold = visual
        .debug_bounds(Box::leak(
            format!("console-group-fold-{}", group.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    visual.simulate_mouse_down(fold, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(fold, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| assert_eq!(v.selected_track_ids(), [ids[0]]));
    click(
        &mut visual,
        ids[4],
        Modifiers {
            shift: true,
            platform: true,
            ..Default::default()
        },
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_track_ids(), [ids[0], ids[2], ids[3], ids[4]])
    });
    click(&mut visual, group, Modifiers::default());
    click(
        &mut visual,
        ids[4],
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_track_ids(), [group, ids[2], ids[3], ids[4]])
    });
}

#[gpui::test]
fn console_midi_clip_drop_to_arrangement_keeps_final_preview_until_ack(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand, SessionCellContent};

    let (mut visual, editor, tracks) = live_tracks(cx, 2, false);
    let [source_track, target_track] = [tracks[0], tracks[1]];
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(
                ClipCommand::AddScene {
                    name: "first".into(),
                }
                .into()
            ))
        );
    });
    receive(&mut visual, &editor);
    let scene = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.scenes()[0].id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(
                ClipCommand::CreateSessionMidiClip {
                    track: source_track,
                    scene,
                    name: "from console".into(),
                    source_length: BeatTime::from_quarters(4).unwrap(),
                }
                .into()
            ))
        );
    });
    receive(&mut visual, &editor);
    session(&mut visual, &editor);
    let position = visual
        .debug_bounds(Box::leak(
            format!("console-cell-{}-{}", source_track.value(), scene.value()).into_boxed_str(),
        ))
        .unwrap()
        .center();
    let mods = Modifiers::default();
    visual.simulate_mouse_down(position, MouseButton::Left, mods);
    visual.simulate_mouse_move(
        gpui::point(position.x + gpui::px(10.0), position.y),
        MouseButton::Left,
        mods,
    );
    visual.run_until_parked();
    assert!(visual.update(|_, app| app.has_active_drag()));
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let target = editor.read_with(&visual, |view, _| {
        assert_eq!(view.mode, EditorMode::Arrangement);
        let lane = view.painted_track_drop_lane(target_track).unwrap();
        gpui::point(
            gpui::px(lane.left + lane.width * 0.3),
            gpui::px(lane.top + lane.height * 0.5),
        )
    });
    visual.simulate_mouse_move(target, MouseButton::Left, mods);
    visual.run_until_parked();
    let preview = visual.debug_bounds("clip-drop-preview").unwrap();

    visual.simulate_mouse_up(target, MouseButton::Left, mods);
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("clip-drop-preview"), Some(preview));
    editor.read_with(&visual, |view, _| {
        assert!(view.session_grid.active_clip_drag.is_none());
        assert!(view.session_grid.pending_clip_drop.is_some());
    });
    receive(&mut visual, &editor);
    assert!(visual.debug_bounds("clip-drop-preview").is_none());
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let Some(SessionCellContent::Midi(source)) = project.session_cell(source_track, scene)
        else {
            panic!("source clip");
        };
        let placed = &project.track(target_track).unwrap().midi_clips()[0];
        assert_ne!(placed.id(), source.id());
        assert_eq!(placed.name(), source.name());
        assert_eq!(placed.length(), BeatTime::from_quarters(4).unwrap());
    });

    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.track(target_track).unwrap().midi_clips().is_empty());
        assert!(project.session_cell(source_track, scene).is_some());
    });
}

#[gpui::test]
fn a_group_cell_launches_the_scene_inside_the_group(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = live_tracks(cx, 2, false);
    let group = group(&mut visual, &editor, &tracks[..1]);
    let edit = |visual: &mut VisualTestContext, command: hex_project::ClipCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        receive(visual, &editor);
    };
    for name in ["first", "second"] {
        let name = name.into();
        edit(&mut visual, hex_project::ClipCommand::AddScene { name });
    }
    let scenes = editor.read_with(&visual, |view, _| {
        let scenes = view.state.as_ref().unwrap().project.scenes();
        [scenes[0].id(), scenes[1].id()]
    });
    // Only the first scene has something inside the group.
    for (track, scene) in [(tracks[0], scenes[0]), (tracks[1], scenes[1])] {
        let stop = hex_project::ClipCommand::SetSessionStopCell { track, scene };
        edit(&mut visual, stop);
    }
    session(&mut visual, &editor);
    let button = |scene: hex_project::SceneId| -> &'static str {
        let name = format!("console-launch-group-{}-{}", group.value(), scene.value());
        Box::leak(name.into_boxed_str())
    };
    assert!(visual.debug_bounds(button(scenes[1])).is_none());
    let at = visual.debug_bounds(button(scenes[0])).unwrap().center();
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.session_grid.selected_cell,
            Some((group, scenes[0])),
            "the group's cell is selected"
        );
        // Without an output the launch is refused, and only when it is sent.
        let error = view.error.as_ref().map(ToString::to_string);
        assert_eq!(
            error.as_deref(),
            Some("session playback requires an audio output")
        );
    });
}

#[gpui::test]
fn shift_click_selects_a_block_that_duplicates_and_deletes_as_one(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = live_tracks(cx, 2, false);
    visual.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(900.0)));
    let run = |visual: &mut VisualTestContext, command| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))))
        });
        receive(visual, &editor);
    };
    for name in ["one", "two"] {
        let name = name.into();
        run(&mut visual, hex_project::ClipCommand::AddScene { name });
    }
    let scenes = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let ids = project.scenes().iter().map(|scene| scene.id());
            ids.collect::<Vec<_>>()
        })
    };
    let clips = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            view.state.as_ref().unwrap().project.session_cells().len()
        })
    };
    let rows = scenes(&visual);
    for index in 0..2 {
        run(
            &mut visual,
            hex_project::ClipCommand::CreateSessionMidiClip {
                track: tracks[index],
                scene: rows[index],
                name: "clip".into(),
                source_length: hex_project::BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    let press =
        |visual: &mut VisualTestContext, track: TrackId, scene: hex_project::SceneId, modifiers| {
            let selector = format!("console-cell-{}-{}", track.value(), scene.value());
            let cell = visual
                .debug_bounds(Box::leak(selector.into_boxed_str()))
                .unwrap();
            visual.simulate_click(cell.center(), modifiers);
            visual.run_until_parked();
        };
    let block = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let block = view.selected_cell_block()?;
            Some((block.tracks, block.scenes))
        })
    };
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    press(&mut visual, tracks[0], rows[0], Modifiers::default());
    assert_eq!(block(&visual), None);
    press(&mut visual, tracks[1], rows[1], shift);
    assert_eq!(block(&visual), Some((tracks.clone(), rows.clone())));

    // The copies land on new rows, stay separate and become the selection.
    visual.simulate_keystrokes("d");
    receive(&mut visual, &editor);
    assert_eq!(clips(&visual), 4);
    let after = scenes(&visual);
    assert_eq!(after.len(), 4);
    assert_eq!(block(&visual), Some((tracks.clone(), after[2..].to_vec())));

    visual.simulate_keystrokes("delete");
    receive(&mut visual, &editor);
    assert_eq!(clips(&visual), 2);
    assert_eq!(block(&visual), None);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    assert_eq!(clips(&visual), 4);

    // A plain click is a single cell again. The last row is in view.
    press(&mut visual, tracks[0], after[3], Modifiers::default());
    press(&mut visual, tracks[1], after[3], shift);
    assert_eq!(block(&visual), Some((tracks.clone(), after[3..].to_vec())));
    press(&mut visual, tracks[1], after[3], Modifiers::default());
    assert_eq!(block(&visual), None);
}

#[gpui::test]
fn console_marquee_and_additive_clicks_only_edit_marked_cells(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = live_tracks(cx, 3, false);
    visual.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(900.)));
    let run = |visual: &mut VisualTestContext, cmd: hex_project::ClipCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(cmd))))
        });
        receive(visual, &editor);
    };
    for name in ["one", "two"] {
        run(
            &mut visual,
            hex_project::ClipCommand::AddScene { name: name.into() },
        );
    }
    let rows = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .scenes()
            .iter()
            .map(|s| s.id())
            .collect::<Vec<_>>()
    });
    for (x, y) in [(0, 0), (1, 0), (1, 1)] {
        run(
            &mut visual,
            hex_project::ClipCommand::CreateSessionMidiClip {
                track: tracks[x],
                scene: rows[y],
                name: "test".into(),
                source_length: hex_project::BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    let mut at = |x: usize, y: usize| {
        visual
            .debug_bounds(Box::leak(
                format!("console-cell-{}-{}", tracks[x].value(), rows[y].value()).into_boxed_str(),
            ))
            .unwrap()
            .center()
    };
    let (a, b, c, d) = (at(0, 0), at(1, 0), at(1, 1), at(2, 1));
    let selected = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| {
            let p = &v.state.as_ref().unwrap().project;
            assert!(v.session_grid.active_clip_drag.is_none());
            v.selected_cell_block()
                .map(|block| block.clips(p).len())
                .unwrap_or_default()
        })
    };
    let plain = Modifiers::default();
    let cmd = Modifiers {
        platform: true,
        ..plain
    };
    let mark = |x: usize, y: usize| -> &'static str {
        Box::leak(
            format!(
                "console-selection-{}-{}",
                tracks[x].value(),
                rows[y].value()
            )
            .into_boxed_str(),
        )
    };
    let drag = |visual: &mut VisualTestContext, from, to, mods| {
        visual.simulate_mouse_down(from, MouseButton::Left, mods);
        visual.simulate_mouse_move(to, MouseButton::Left, mods);
        visual.run_until_parked();
        assert_eq!(selected(visual), 3, "live rectangle");
        assert!(visual.debug_bounds(mark(0, 0)).is_some());
        assert!(visual.debug_bounds(mark(1, 1)).is_some());
        visual.simulate_mouse_up(to, MouseButton::Left, mods);
        visual.run_until_parked();
        assert_eq!(selected(visual), 3, "released rectangle");
    };
    drag(&mut visual, d, a, plain);
    visual.simulate_click(a, plain);
    visual.run_until_parked();
    assert_eq!(selected(&visual), 0);
    drag(&mut visual, a, c, cmd);
    visual.simulate_click(b, cmd);
    visual.run_until_parked();
    assert_eq!(selected(&visual), 2);
    assert!(visual.debug_bounds(mark(1, 0)).is_none());
    visual.simulate_click(b, cmd);
    visual.run_until_parked();
    assert_eq!(selected(&visual), 3);
    visual.simulate_click(a, plain);
    visual.simulate_click(c, cmd);
    visual.run_until_parked();
    assert_eq!(selected(&visual), 2);
    visual.simulate_keystrokes("d");
    receive(&mut visual, &editor);
    assert_eq!(selected(&visual), 2);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.session_cells().len(), 5)
    });
    visual.simulate_click(a, plain);
    visual.simulate_click(c, cmd);
    visual.run_until_parked();
    visual.simulate_keystrokes("delete");
    receive(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.session_cells().len(), 3);
        assert!(p.session_cell(tracks[1], rows[0]).is_some());
    });
}
