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
            assert!(visual.rendered_border(selection(*id)).is_none());
        }
        // The second track remains fully in view, even with a partial first track.
        let divider =
            Box::leak(format!("session-track-divider-{}", ids[1].value()).into_boxed_str());
        let line = visual.debug_bounds(divider).unwrap();
        assert_eq!(line.origin, header(&mut visual, ids[1]).origin);
        assert_eq!(line.bottom(), mixer.bottom());
        assert_eq!(line.size.width, gpui::px(2.));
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
    drag_cell_through_tab(&mut visual, &editor, source_track, scene);
    let mods = Modifiers::default();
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
    for scene in scenes {
        let preview = format!("console-group-preview-{}-{}", group.value(), scene.value());
        assert!(
            visual
                .debug_bounds(Box::leak(preview.into_boxed_str()))
                .is_none()
        );
    }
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

#[gpui::test]
fn console_drag_carries_selected_clips_and_inserts_columns_at_gaps(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand as C};
    let (mut visual, editor, tracks) = live_tracks(cx, 4, false);
    visual.simulate_resize(gpui::size(gpui::px(1350.), gpui::px(900.)));
    let run = |visual: &mut VisualTestContext, cmd: C| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(cmd))))
        });
        receive(visual, &editor);
    };
    let project = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.clone())
    };
    for name in ["one", "two", "three"] {
        run(&mut visual, C::AddScene { name: name.into() });
    }
    let before = project(&visual);
    let rows = before.scenes().iter().map(|s| s.id()).collect::<Vec<_>>();
    for (x, y) in [(0, 0), (1, 1)] {
        run(
            &mut visual,
            C::CreateSessionMidiClip {
                track: tracks[x],
                scene: rows[y],
                name: "test".into(),
                source_length: BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    let at = |visual: &mut VisualTestContext, prefix: &str, x: usize, y: usize| {
        visual
            .debug_bounds(Box::leak(
                format!("console-{prefix}-{}-{}", tracks[x].value(), rows[y].value())
                    .into_boxed_str(),
            ))
            .unwrap()
            .center()
    };
    let cell = |visual: &mut VisualTestContext, x, y| at(visual, "cell", x, y);
    let plain = Modifiers::default();
    let alt = Modifiers { alt: true, ..plain };
    let drag = |visual: &mut VisualTestContext, from: gpui::Point<gpui::Pixels>, to, mods| {
        visual.simulate_mouse_down(from, MouseButton::Left, mods);
        visual.simulate_mouse_move(
            gpui::point(from.x + gpui::px(10.), from.y),
            MouseButton::Left,
            mods,
        );
        visual.run_until_parked();
        assert!(visual.update(|_, app| app.has_active_drag()));
        visual.simulate_mouse_move(to, MouseButton::Left, mods);
        visual.run_until_parked();
        visual.simulate_mouse_up(to, MouseButton::Left, mods);
        visual.run_until_parked();
        editor.read_with(visual, |v, _| {
            assert!(v.edit_pending(), "no move submitted: {:?}", v.error)
        });
        receive(visual, &editor);
    };
    let first = cell(&mut visual, 0, 0);
    let second = cell(&mut visual, 1, 1);
    let target = cell(&mut visual, 2, 2);
    visual.simulate_click(first, plain);
    visual.simulate_click(
        second,
        Modifiers {
            shift: true,
            ..plain
        },
    );
    visual.run_until_parked();
    let before = project(&visual);
    let id = |p: &hex_project::Project, x: usize, y: usize| {
        p.session_cell(tracks[x], rows[y]).and_then(|c| c.clip_id())
    };
    drag(&mut visual, second, target, plain);
    let moved = project(&visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.session_grid.selected_cell,
            Some((tracks[2], rows[2])),
            "selection follows the grabbed clip"
        );
        let block = v.selected_cell_block().unwrap();
        assert_eq!(block.clips(&moved).len(), 2);
        assert!(block.contains(tracks[1], rows[1]));
    });
    assert_eq!(
        id(&moved, 2, 2),
        id(&before, 1, 1),
        "grabbed clip reaches target"
    );
    assert_eq!(id(&moved, 1, 1), id(&before, 0, 0));
    assert!(id(&moved, 0, 0).is_none());
    let undo = |visual: &mut VisualTestContext| {
        editor.update(visual, |v, _| assert!(v.enqueue(Request::Undo)));
        receive(visual, &editor);
        assert_eq!(project(visual).session_cells(), before.session_cells());
    };
    undo(&mut visual);
    visual.simulate_click(first, plain);
    visual.run_until_parked();
    drag(&mut visual, first, target, alt);
    let copied = project(&visual);
    assert_eq!(id(&copied, 0, 0), id(&before, 0, 0));
    assert_ne!(id(&copied, 2, 2).unwrap(), id(&before, 0, 0).unwrap());
    undo(&mut visual);
    for mods in [plain, alt] {
        let gap = at(&mut visual, "column-before", 2, 1);
        drag(&mut visual, first, gap, mods);
        let inserted = project(&visual);
        assert_eq!(inserted.tracks().len(), 5);
        let new = inserted.tracks()[2].id();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.session_grid.selected_cell, Some((new, rows[1])))
        });
        assert_eq!(
            inserted.session_cell(new, rows[1]).unwrap().clip_id(),
            id(&before, 0, 0)
        );
        assert!(id(&inserted, 0, 0).is_none());
        assert_eq!(inserted.tracks()[3].id(), tracks[2]);
        undo(&mut visual);
    }
}

#[gpui::test]
fn console_drag_scrolls_at_the_edge_and_refuses_occupied_slots(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand as C};
    let (mut visual, editor, tracks) = live_tracks(cx, 10, false);
    visual.simulate_resize(gpui::size(gpui::px(1050.), gpui::px(790.)));
    let run = |visual: &mut VisualTestContext, cmd: C| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(cmd))))
        });
        receive(visual, &editor);
    };
    run(&mut visual, C::AddScene { name: "one".into() });
    let scene = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.scenes()[0].id()
    });
    for &track in &tracks[..2] {
        run(
            &mut visual,
            C::CreateSessionMidiClip {
                track,
                scene,
                name: "clip".into(),
                source_length: BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    editor.update(&mut visual, |v, cx| {
        v.set_console_scroll_px(0., cx);
        cx.notify();
    });
    visual.run_until_parked();
    let mut at = |track: TrackId| {
        visual
            .debug_bounds(Box::leak(
                format!("console-cell-{}-{}", track.value(), scene.value()).into_boxed_str(),
            ))
            .unwrap()
            .center()
    };
    let (first, second) = (at(tracks[0]), at(tracks[1]));
    let m = Modifiers::default();
    let start = |visual: &mut VisualTestContext| {
        visual.simulate_mouse_down(first, MouseButton::Left, m);
        visual.simulate_mouse_move(
            gpui::point(first.x + gpui::px(10.), first.y),
            MouseButton::Left,
            m,
        );
        visual.run_until_parked();
        assert!(visual.update(|_, app| app.has_active_drag()));
    };
    start(&mut visual);
    visual.simulate_mouse_move(second, MouseButton::Left, m);
    visual.simulate_mouse_up(second, MouseButton::Left, m);
    visual.run_until_parked();
    let edge = editor.read_with(&visual, |v, _| {
        assert!(!v.edit_pending());
        assert_eq!(v.state.as_ref().unwrap().project.session_cells().len(), 2);
        let width = tracks.len() as f32 * v.console_column_width() - v.console_max_scroll_px();
        let left = v
            .session_grid
            .scene_scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .left();
        gpui::point(left + gpui::px(width - 5.), first.y)
    });
    start(&mut visual);
    visual.simulate_mouse_move(edge, MouseButton::Left, m);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(
            v.console_scroll_px() > 0.,
            "drag at right edge should scroll"
        )
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(edge, MouseButton::Left, m);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(!v.edit_pending());
        assert!(v.session_grid.active_clip_drag.is_none());
        assert_eq!(v.state.as_ref().unwrap().project.session_cells().len(), 2);
    });
}

#[gpui::test]
fn console_tab_drop_moves_the_selection_to_the_previewed_arranger_gap(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand as C};
    let (mut visual, editor, tracks) = live_tracks(cx, 4, false);
    visual.simulate_resize(gpui::size(gpui::px(1350.), gpui::px(900.)));
    let run = |visual: &mut VisualTestContext, cmd: C| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(cmd))))
        });
        receive(visual, &editor);
    };
    let project = |visual: &VisualTestContext| {
        editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.clone())
    };
    for name in ["one", "two", "three"] {
        run(&mut visual, C::AddScene { name: name.into() });
    }
    let before = project(&visual);
    let rows = before.scenes().iter().map(|s| s.id()).collect::<Vec<_>>();
    for (x, y) in [(0, 0), (1, 1)] {
        run(
            &mut visual,
            C::CreateSessionMidiClip {
                track: tracks[x],
                scene: rows[y],
                name: "test".into(),
                source_length: BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    let at = |visual: &mut VisualTestContext, prefix: &str, x: usize, y: usize| {
        visual
            .debug_bounds(Box::leak(
                format!("console-{prefix}-{}-{}", tracks[x].value(), rows[y].value())
                    .into_boxed_str(),
            ))
            .unwrap()
            .center()
    };
    let cell = |visual: &mut VisualTestContext, x, y| at(visual, "cell", x, y);
    let plain = Modifiers::default();
    let alt = Modifiers { alt: true, ..plain };

    let first = cell(&mut visual, 0, 0);
    let second = cell(&mut visual, 1, 1);
    visual.simulate_click(first, plain);
    visual.simulate_click(
        second,
        Modifiers {
            shift: true,
            ..plain
        },
    );
    visual.run_until_parked();
    let before = project(&visual);
    visual.simulate_mouse_down(first, MouseButton::Left, plain);
    visual.simulate_mouse_move(
        gpui::point(first.x + gpui::px(10.), first.y),
        MouseButton::Left,
        plain,
    );
    visual.run_until_parked();
    assert!(visual.update(|_, app| app.has_active_drag()));
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    let target = editor.read_with(&visual, |view, _| {
        let lane = view.painted_track_drop_lane(tracks[2]).unwrap();
        gpui::point(
            gpui::px(lane.left + lane.width * 0.4),
            gpui::px(lane.top + 0.5),
        )
    });
    visual.simulate_mouse_move(target, MouseButton::Left, alt);
    visual.run_until_parked();
    let line = visual
        .debug_bounds("track-insert-preview")
        .expect("preview the gap");
    let marker = visual
        .debug_bounds("console-insert-time")
        .expect("show snapped time");
    visual.simulate_mouse_up(target, MouseButton::Left, alt);
    visual.run_until_parked();
    assert_eq!(visual.debug_bounds("track-insert-preview"), Some(line));
    assert_eq!(visual.debug_bounds("console-insert-time"), Some(marker));
    receive(&mut visual, &editor);
    assert!(visual.debug_bounds("track-insert-preview").is_none());
    let after = project(&visual);
    assert_eq!(after.tracks().len(), 6);
    assert_eq!(after.tracks()[4].id(), tracks[2]);
    assert!(after.session_cells().is_empty());
    let left = &after.tracks()[2].midi_clips()[0];
    let right = &after.tracks()[3].midi_clips()[0];
    assert_eq!(
        right.start().raw(),
        left.start().raw() + BeatTime::ONE.raw()
    );
    editor.read_with(&visual, |v, _| {
        let lane = v.painted_track_drop_lane(after.tracks()[2].id()).unwrap();
        let viewport = v.visible_viewport(v.state.as_ref().unwrap().timeline_frames);
        let frame = after.tempo_map().beat_to_frame(left.start()).unwrap();
        let x = lane.left + lane.width * (frame - viewport.start) as f32 / viewport.length as f32;
        assert!((f32::from(marker.left()) - x).abs() < 2.);
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    let restored = project(&visual);
    assert_eq!(restored.tracks(), before.tracks());
    assert_eq!(restored.session_cells(), before.session_cells());
}

fn drag_cell_through_tab(
    visual: &mut VisualTestContext,
    editor: &Entity<EditorView>,
    source_track: TrackId,
    scene: hex_project::SceneId,
) {
    session(visual, editor);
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
}

#[gpui::test]
fn console_tab_drop_into_folded_group_reveals_child_and_retains_source(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand as C};
    let (mut visual, editor, tracks) = live_tracks(cx, 2, false);
    let g = group(&mut visual, &editor, &tracks[1..]);
    let run = |visual: &mut VisualTestContext, c: C| {
        editor.update(visual, |v, _| assert!(v.enqueue(Request::Edit(c.into()))));
        receive(visual, &editor);
    };
    run(&mut visual, C::AddScene { name: "row".into() });
    let scene = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.scenes()[0].id()
    });
    run(
        &mut visual,
        C::CreateSessionMidiClip {
            track: tracks[0],
            scene,
            name: "move".into(),
            source_length: BeatTime::ONE,
        },
    );
    editor.update(&mut visual, |v, cx| {
        v.timeline_nav.arrangement_focus.projection.toggle_fold(g);
        v.reconcile_arrangement_focus();
        cx.notify()
    });
    drag_cell_through_tab(&mut visual, &editor, tracks[0], scene);
    let target = editor.read_with(&visual, |v, _| {
        let lane = v.painted_track_drop_lane(g).unwrap();
        gpui::point(
            gpui::px(lane.left + lane.width * 0.3),
            gpui::px(lane.top + lane.height * 0.5),
        )
    });
    let mods = Modifiers::default();
    visual.simulate_mouse_move(target, MouseButton::Left, mods);
    visual.run_until_parked();
    visual.simulate_mouse_up(target, MouseButton::Left, mods);
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| assert!(v.edit_pending(), "no group drop"));
    receive(&mut visual, &editor);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.tracks().len(), 4);
        let t = p.track(v.selected_track.unwrap()).unwrap();
        assert_eq!(t.parent_group(), Some(g));
        assert_eq!(t.midi_clips().len(), 1);
        assert!(p.session_cell(tracks[0], scene).is_some());
        assert!(v.arrangement_track_visible(t.id()), "show inserted child");
    });
}

#[gpui::test]
fn launcher_group_preview_expands_when_children_fold(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) = live_tracks(cx, 3, false);
    visual.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1200.)));
    let inner = group(&mut visual, &editor, &tracks[..1]);
    let group = group(&mut visual, &editor, &[inner, tracks[1]]);
    let edit = |visual: &mut VisualTestContext, command: hex_project::ClipCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        receive(visual, &editor);
    };
    for name in ["verse", "chorus"] {
        edit(
            &mut visual,
            hex_project::ClipCommand::AddScene { name: name.into() },
        );
    }
    let [scene, other] = editor.read_with(&visual, |view, _| {
        let scenes = view.state.as_ref().unwrap().project.scenes();
        [scenes[0].id(), scenes[1].id()]
    });
    for (track, scene) in [
        (tracks[0], scene),
        (tracks[1], scene),
        (tracks[2], scene),
        (tracks[0], other),
    ] {
        edit(
            &mut visual,
            hex_project::ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "pulse".into(),
                source_length: hex_project::BeatTime::ONE,
            },
        );
    }
    session(&mut visual, &editor);
    let selector = |name: String| -> &'static str { Box::leak(name.into_boxed_str()) };
    let preview = selector(format!(
        "console-group-preview-{}-{}",
        group.value(),
        scene.value()
    ));
    let launch = selector(format!(
        "console-launch-group-{}-{}",
        group.value(),
        scene.value()
    ));
    let fold = selector(format!("console-group-fold-{}", group.value()));
    let child = selector(format!("session-track-{}", tracks[0].value()));
    assert_ne!(group, inner);
    assert!(visual.debug_bounds(fold).is_some(), "visible group header");
    let cell = selector(format!("console-cell-{}-{}", group.value(), scene.value()));
    assert!(visual.debug_bounds(cell).is_some(), "group cell is in view");
    assert!(
        visual.debug_bounds(launch).is_some(),
        "populated group launch button"
    );
    let narrow = visual
        .debug_bounds(preview)
        .expect("group shows child content");
    assert!(narrow.size.width <= gpui::px(16.));
    assert!(visual.debug_bounds(child).is_some());
    let toggle = |visual: &mut VisualTestContext| {
        let button = visual.debug_bounds(fold).unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
    };
    toggle(&mut visual);
    assert!(visual.debug_bounds(child).is_none());
    let wide = visual.debug_bounds(preview).unwrap();
    assert!(wide.size.width >= header(&mut visual, group).size.width - gpui::px(38.));
    assert!(wide.left() >= visual.debug_bounds(launch).unwrap().right());
    let flavors = |visual: &VisualTestContext| {
        editor.read_with(visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            project
                .session_cells()
                .iter()
                .map(|cell| {
                    (
                        cell.track(),
                        cell.scene(),
                        project.clip_flavor(cell.clip_id().unwrap()).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let before = flavors(&visual);
    visual.simulate_mouse_down(wide.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(wide.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    let at = visual
        .debug_bounds("clip-color-field")
        .expect("group clip picker")
        .center();
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(flavors(&visual), before);
    visual.simulate_keystrokes("enter");
    receive(&mut visual, &editor);
    let after = flavors(&visual);
    let hex_project::ClipFlavor::Rgb(rgb) = after
        .iter()
        .find(|(t, s, _)| *t == tracks[0] && *s == scene)
        .unwrap()
        .2
    else {
        panic!("expected a custom color")
    };
    for (track, row, color) in after {
        if row == scene && track != tracks[2] {
            assert_eq!(color, hex_project::ClipFlavor::Rgb(rgb));
        } else {
            assert!(before.contains(&(track, row, color)));
        }
    }
    let ink = gpui::rgb(u32::from_be_bytes([0, rgb[0], rgb[1], rgb[2]])).into();
    let pattern = gpui::pattern_slash(ink, 2.5, 2.5);
    assert_eq!(visual.rendered_background(preview), Some(pattern));
    toggle(&mut visual);
    assert_eq!(visual.rendered_background(preview), Some(pattern));
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    receive(&mut visual, &editor);
    assert_eq!(flavors(&visual), before);
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    receive(&mut visual, &editor);
    visual.simulate_mouse_down(narrow.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(narrow.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("down enter");
    receive(&mut visual, &editor);
    assert_eq!(flavors(&visual), before);
    assert_eq!(visual.debug_bounds(preview), Some(narrow));
    assert!(visual.debug_bounds(child).is_some());

    let resize = selector(format!("console-column-resize-{}", group.value()));
    let start = visual.debug_bounds(resize).unwrap().center();
    let end = gpui::point(start.x - gpui::px(135.), start.y);
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_eq!(header(&mut visual, group).size.width, gpui::px(24.));
    toggle(&mut visual);
    assert!(visual.debug_bounds(child).is_none());
    assert!(visual.debug_bounds(preview).is_none());
    assert!(visual.debug_bounds(launch).is_some());
}
