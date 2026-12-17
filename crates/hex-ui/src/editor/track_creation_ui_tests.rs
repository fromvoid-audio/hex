//! New-track keyboard intent uses canonical insertion, history and saved order.
use super::{
    EditorMode, EditorView,
    midi_canvas::creation_tests::{fixture, pump},
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use hex_project::{Command, Snapshot, TrackId};
use hex_session::service::Request;

fn snapshot(editor: &Entity<EditorView>, visual: &VisualTestContext) -> Snapshot {
    editor.read_with(visual, |v, _| v.state.as_ref().unwrap().project.snapshot())
}

fn history_matches(actual: Snapshot, expected: &Snapshot) {
    // Undo deliberately preserves the high-water mark of allocated identities.
    assert!(actual.next_id >= expected.next_id);
    let mut expected = expected.clone();
    expected.next_id = actual.next_id;
    assert_eq!(actual, expected);
}

fn setup(
    cx: &mut TestAppContext,
) -> (
    VisualTestContext,
    Entity<EditorView>,
    std::sync::Arc<super::test_environment::Environment>,
    Vec<TrackId>,
) {
    let (mut visual, editor, environment, clip) = fixture(cx);
    let first = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
    for command in [
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "middle".into(),
        }),
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "last".into(),
        }),
        Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "return".into(),
        }),
        Command::from(hex_project::DeviceCommand::InsertInstrument {
            track: first,
            state: hex_project::default_instrument_state().unwrap(),
        }),
        Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 60,
            channel: 0,
            velocity: 100,
        }),
    ] {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(command)))
        });
        pump(&editor, &mut visual);
    }
    let ids = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .map(|t| t.id())
            .collect()
    });
    (visual, editor, environment, ids)
}

fn focus(editor: &Entity<EditorView>, visual: &mut VisualTestContext, selected: Option<TrackId>) {
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.selected_track = selected;
            v.selected_clip = None;
            v.session_grid.focused_return = None;
            v.device_panel.main_selected = None;
            v.focus.focus(window);
            cx.notify();
        })
    });
    visual.run_until_parked();
}

#[gpui::test]
fn section_focus_keeps_new_tracks_sticky_across_selection_until_filled_or_swept(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, _) = fixture(cx);
    let original = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
    let existing_sections: Vec<_> = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .arrangement_sections()
            .iter()
            .map(|s| s.id())
            .collect()
    });
    for id in existing_sections {
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::EditArrangementSection {
                project_generation: v.project_generation,
                revision: v.state.as_ref().unwrap().revision,
                command: Command::from(hex_project::SectionCommand::RemoveArrangementSection(id)),
            }));
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::EditArrangementSection {
            project_generation: v.project_generation,
            revision: v.state.as_ref().unwrap().revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "focused".into(),
                color: hex_project::ElementColor::Cyan,
                start: hex_project::BeatTime::ZERO,
                end: hex_project::BeatTime::ONE,
            }),
        }));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert!(v.error.is_none(), "section setup: {:?}", v.error);
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .arrangement_sections()
                .len(),
            1
        );
    });
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.timeline_nav.sections.selected =
                Some(v.state.as_ref().unwrap().project.arrangement_sections()[0].id());
            v.audio_detail.clip_view_open = false;
            v.focus.focus(window);
            v.toggle_arrangement_focus();
            cx.notify();
        });
    });
    visual.run_until_parked();
    // Create three tracks in sequence: empty, out-of-section clip, and in-section clip.
    // All three remain sticky across selection changes until Smart Q sweeps the unmatched two.
    let mut created_tracks = Vec::new();
    for content_start in [None, Some(4), Some(0)] {
        focus(&editor, &mut visual, Some(original));
        visual.simulate_keystrokes("t");
        pump(&editor, &mut visual);
        let created = editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let created = v.selected_track.unwrap();
            assert_ne!(created, original);
            assert!(
                v.arrangement_track_visible(created),
                "new track must stay visible under section focus"
            );
            created
        });
        created_tracks.push(created);
        let header: &'static str =
            Box::leak(format!("arrangement-track-header-{}", created.value()).into_boxed_str());
        assert!(visual.debug_bounds(header).is_some());
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: created,
                    state: hex_project::default_instrument_state().unwrap(),
                }
            ))));
        });
        pump(&editor, &mut visual);
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.midi_editor.focus.focus(window);
                cx.notify();
            });
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(header).is_some());
        if let Some(start) = content_start {
            editor.update(&mut visual, |v, _| {
                assert!(v.enqueue(Request::Edit(Command::from(
                    hex_project::MidiCommand::PlaceMidiClip {
                        track: created,
                        start: hex_project::BeatTime::from_quarters(start).unwrap(),
                        length: hex_project::BeatTime::ONE,
                    }
                ))));
            });
            pump(&editor, &mut visual);
            assert!(visual.debug_bounds(header).is_some());
            editor.read_with(&visual, |v, _| {
                assert!(v.arrangement_clip_visible(v.selected_clip.unwrap()));
            });
        }
        // Moving selection away keeps earlier empty/out-of-section tracks visible.
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.select_track(original, window);
                cx.notify();
            });
        });
        visual.run_until_parked();
        for &track in &created_tracks {
            let selector: &'static str =
                Box::leak(format!("arrangement-track-header-{}", track.value()).into_boxed_str());
            assert!(
                visual.debug_bounds(selector).is_some(),
                "created tracks must stay sticky across track selection changes"
            );
        }
    }

    // Track 2 (clip inside focused section) self-cleaned; tracks 0 & 1 remain sweepable.
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.arrangement_focus_sweepable_count(), 2);
        assert!(!v.arrangement_retained_tracks().contains(&created_tracks[2]));
    });
    assert!(visual.debug_bounds("section-focus-dirty-dot").is_some());

    // Smart Q sweeps the two unmatched tracks while keeping the in-section track and focus active.
    focus(&editor, &mut visual, Some(original));
    visual.simulate_keystrokes("q");
    visual.run_until_parked();
    assert!(visual.debug_bounds("section-focus-dirty-dot").is_none());
    editor.read_with(&visual, |v, _| {
        assert!(v.timeline_nav.arrangement_focus.projection.enabled);
        assert!(!v.arrangement_track_visible(created_tracks[0]));
        assert!(!v.arrangement_track_visible(created_tracks[1]));
        assert!(v.arrangement_track_visible(created_tracks[2]));
        assert_eq!(v.arrangement_focus_sweepable_count(), 0);
    });
}

#[gpui::test]
fn keyboard_creation_inserts_after_first_middle_last_with_one_history_step_and_reopen(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, environment, ids) = setup(cx);
    for key in ["t", "cmd-shift-t"] {
        for index in 0..ids.len() {
            focus(&editor, &mut visual, Some(ids[index]));
            let before = snapshot(&editor, &visual);
            visual.simulate_keystrokes(key);
            pump(&editor, &mut visual);
            let after = snapshot(&editor, &visual);
            editor.read_with(&visual, |v, _| {
                assert!(v.error.is_none(), "{:?}", v.error);
                let created = v.selected_track.unwrap();
                assert!(!ids.contains(&created));
                let mut expected = ids.clone();
                expected.insert(index + 1, created);
                let actual: Vec<_> = v
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .tracks()
                    .iter()
                    .map(|t| t.id())
                    .collect();
                assert_eq!(actual, expected, "{key}, selected row {index}");
                assert_eq!(v.selected_track_ids(), vec![created]);
            });
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            history_matches(snapshot(&editor, &visual), &before);
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
            pump(&editor, &mut visual);
            assert_eq!(snapshot(&editor, &visual), after);
            if key == "t" && index == 1 {
                let path = environment.root().join("inserted-track.hex");
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::SaveNew(path.clone())))
                });
                pump(&editor, &mut visual);
                editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Open(path))));
                pump(&editor, &mut visual);
                assert_eq!(snapshot(&editor, &visual), after);
                // Reopening deliberately resets history; remove the created row
                // through the same canonical owner before the next case.
                let created = editor.read_with(&visual, |v, _| {
                    v.state.as_ref().unwrap().project.tracks()[index + 1].id()
                });
                editor.update(&mut visual, |v, _| {
                    assert!(v.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::RemoveTrack(created)
                    ))))
                });
            } else {
                editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            }
            pump(&editor, &mut visual);
        }
    }
}

#[gpui::test]
fn no_ordinary_selection_and_return_or_main_focus_append_before_pinned_buses(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, ids) = setup(cx);
    for owner in ["none", "return", "main"] {
        focus(&editor, &mut visual, (owner == "return").then_some(ids[0]));
        editor.update(&mut visual, |v, _| {
            if owner == "return" {
                v.session_grid.focused_return =
                    Some(v.state.as_ref().unwrap().project.return_tracks()[0].id());
            } else if owner == "main" {
                v.device_panel.main_selected = Some(v.project_generation);
            }
        });
        let before = snapshot(&editor, &visual);
        visual.simulate_keystrokes("t");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            let state = v.state.as_ref().unwrap();
            let created = v.selected_track.unwrap();
            let mut expected = ids.clone();
            expected.push(created);
            assert_eq!(
                state
                    .project
                    .tracks()
                    .iter()
                    .map(|t| t.id())
                    .collect::<Vec<_>>(),
                expected,
                "{owner}"
            );
            assert_eq!(v.selected_track_ids(), vec![created]);
            assert!(v.session_grid.focused_return.is_none());
            assert!(v.device_panel.main_selected.is_none());
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        history_matches(snapshot(&editor, &visual), &before);
    }
}

#[gpui::test]
fn empty_track_appears_at_its_insertion_point_before_the_worker_reply(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, ids) = setup(cx);
    for (mode, preview, track_selector) in [
        (
            EditorMode::Arrangement,
            "arrangement-pending-empty-track",
            "arrangement-track-header",
        ),
        (
            EditorMode::Session,
            "session-pending-empty-track",
            "session-track",
        ),
    ] {
        editor.update(&mut visual, |v, cx| {
            v.set_mode(mode);
            cx.notify();
        });
        focus(&editor, &mut visual, Some(ids[0]));
        let before = snapshot(&editor, &visual);
        visual.simulate_keystrokes("t");
        visual.run_until_parked();
        let pending = visual
            .debug_bounds(preview)
            .expect("empty track before worker reply");
        let next = Box::leak(format!("{track_selector}-{}", ids[1].value()).into_boxed_str());
        let after_pending = visual.debug_bounds(next).unwrap();
        if mode == EditorMode::Arrangement {
            assert!(pending.bottom() <= after_pending.top());
        } else {
            assert_eq!(pending.right(), after_pending.left());
        }
        assert_eq!(snapshot(&editor, &visual), before);
        let old_project =
            editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds(preview).is_none());
        editor.read_with(&visual, |v, _| {
            let project = &v.state.as_ref().unwrap().project;
            let track = &project.tracks()[1];
            assert_eq!(v.selected_track, Some(track.id()));
            assert!(track.instrument().is_none() && track.devices().is_empty());
            assert!(track.clips().is_empty() && track.midi_clips().is_empty());
            assert_eq!(project.session(), old_project.session());
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        history_matches(snapshot(&editor, &visual), &before);
    }
}

#[gpui::test]
fn empty_track_preview_waits_for_its_own_reply_even_if_another_edit_finishes_first(
    cx: &mut TestAppContext,
) {
    let (mut visual, editor, _environment, ids) = setup(cx);
    focus(&editor, &mut visual, Some(ids[0]));
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::RenameTrack {
                track: ids[0],
                name: "renamed".into(),
            }
        ))));
    });
    visual.simulate_keystrokes("t");
    visual.run_until_parked();
    let preview = "arrangement-pending-empty-track";
    assert!(visual.debug_bounds(preview).is_some());
    editor.update(&mut visual, |v, cx| {
        let event = super::track_reorder_ui_test::next(&v.service);
        assert!(
            event
                .created
                .is_none_or(|created| created == hex_project::Created::None)
        );
        v.receive(event);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(preview).is_some());
    assert_eq!(snapshot(&editor, &visual).tracks.len(), ids.len());
    pump(&editor, &mut visual);
    assert!(visual.debug_bounds(preview).is_none());
    assert_eq!(snapshot(&editor, &visual).tracks.len(), ids.len() + 1);
}

#[gpui::test]
fn repeated_empty_track_requests_keep_each_preview_until_its_own_reply(cx: &mut TestAppContext) {
    for mode in [EditorMode::Arrangement, EditorMode::Session] {
        let (mut visual, editor, _environment, ids) = setup(cx);
        visual.simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(900.0)));
        editor.update(&mut visual, |v, cx| {
            v.set_mode(mode);
            cx.notify();
        });
        focus(&editor, &mut visual, Some(ids[0]));
        let prefix = if mode == EditorMode::Arrangement {
            "arrangement-track-header"
        } else {
            "session-track"
        };
        let next = Box::leak(format!("{prefix}-{}", ids[1].value()).into_boxed_str());
        let offset = |visual: &mut VisualTestContext| {
            let bounds = visual.debug_bounds(next).unwrap();
            if mode == EditorMode::Arrangement {
                bounds.top()
            } else {
                bounds.left()
            }
        };
        let initial = offset(&mut visual);
        let before = snapshot(&editor, &visual);
        visual.simulate_keystrokes("t");
        visual.run_until_parked();
        let first = offset(&mut visual);
        assert!(first > initial);
        visual.simulate_keystrokes("t");
        visual.run_until_parked();
        let both = offset(&mut visual);
        assert_eq!(
            both - first,
            first - initial,
            "each birth claims a row or column"
        );
        assert_eq!(snapshot(&editor, &visual), before);

        editor.update(&mut visual, |v, cx| {
            v.receive(super::track_reorder_ui_test::next(&v.service));
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(
            offset(&mut visual),
            both,
            "the first real track takes over its preview"
        );
        assert_eq!(snapshot(&editor, &visual).tracks.len(), ids.len() + 1);
        pump(&editor, &mut visual);
        assert_eq!(
            offset(&mut visual),
            both,
            "the second real track takes over its preview"
        );
        assert_eq!(snapshot(&editor, &visual).tracks.len(), ids.len() + 2);

        for count in [ids.len() + 1, ids.len()] {
            editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
            pump(&editor, &mut visual);
            assert_eq!(snapshot(&editor, &visual).tracks.len(), count);
        }
        history_matches(snapshot(&editor, &visual), &before);
    }
}

#[gpui::test]
fn t_inserts_a_sibling_after_the_selected_subtree(cx: &mut TestAppContext) {
    let (mut visual, editor, _environment, ids) = setup(cx);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&ids[..2]).unwrap(),
                name: "group".into(),
            },
        ))));
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |v, _| {
        v.state.as_ref().unwrap().project.tracks()[0].id()
    });
    for (selected, parent) in [(ids[1], Some(group)), (group, None)] {
        focus(&editor, &mut visual, Some(selected));
        let before = snapshot(&editor, &visual);
        visual.simulate_keystrokes("t");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |v, _| {
            assert!(v.error.is_none(), "{:?}", v.error);
            let rows = v.state.as_ref().unwrap().project.tracks();
            let created = v.selected_track.unwrap();
            assert_eq!(
                rows.iter().map(|t| t.id()).collect::<Vec<_>>(),
                [group, ids[0], ids[1], created, ids[2]]
            );
            assert_eq!(rows[3].parent_group(), parent);
        });
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        history_matches(snapshot(&editor, &visual), &before);
    }
}
