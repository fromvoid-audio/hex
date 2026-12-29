//! Native header-key routing through a disposable canonical worker/history.
use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use hex_session::service::{Event, Service};
use std::time::Duration;
fn next(service: &Service) -> Event {
    let until = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(
            std::time::Instant::now() < until,
            "next: hang guard expired"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let until = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            !view.edit_pending()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(
            std::time::Instant::now() < until,
            "pump: hang guard expired"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn header(visual: &mut VisualTestContext, track: TrackId, modifiers: Modifiers) {
    let b = visual
        .debug_bounds(Box::leak(
            format!("track-name-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    // The compact mixer now occupies the old top-right header coordinate.
    // Select through the actual track-name region rather than a child control.
    let p = b.center();
    visual.simulate_mouse_down(p, MouseButton::Left, modifiers);
    visual.simulate_mouse_up(p, MouseButton::Left, modifiers);
    visual.run_until_parked();
}
#[gpui::test]
fn header_backspace_removes_one_track_and_restores_contents_in_one_undo(cx: &mut TestAppContext) {
    header_backspace_removes_tracks(cx, false, "backspace");
}

#[gpui::test]
fn header_backspace_removes_multiple_tracks_and_restores_contents_in_one_undo(
    cx: &mut TestAppContext,
) {
    header_backspace_removes_tracks(cx, true, "backspace");
}

#[gpui::test]
fn header_x_removes_selected_tracks_and_cmd_z_restores_them(cx: &mut TestAppContext) {
    header_backspace_removes_tracks(cx, true, "x");
}

#[gpui::test]
fn option_x_also_uses_explicit_header_membership(cx: &mut TestAppContext) {
    header_backspace_removes_tracks(cx, true, "alt-x");
}

fn header_backspace_removes_tracks(cx: &mut TestAppContext, multiple: bool, key: &str) {
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let wav = files.wav("delete.wav", 48_000, 48_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(wav.clone())).unwrap();
    let imported = next(&service);
    let audio = imported.state.project.tracks()[0].id();
    service
        .submit(Request::AddNativeDevice {
            track: audio,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(
                hex_engine::native_device_catalog()
                    .unwrap()
                    .remove(0)
                    .type_id,
            ),
            before: None,
        })
        .unwrap();
    let with_device = next(&service);
    let device = with_device.state.project.track(audio).unwrap().devices()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            },
        )))
        .unwrap();
    let event = next(&service);
    let midi = event.state.project.tracks()[1].id();
    let before = event.state.project.snapshot();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline delete test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    header(&mut visual, audio, Modifiers::default());
    // A real device numeric field takes focus from the selected header.
    let numeric = visual
        .debug_bounds(Box::leak(
            format!("device-{}-parameter-1-value", device.value()).into_boxed_str(),
        ))
        .expect("utility gain numeric field");
    visual.simulate_click(numeric.center(), Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("12");
    visual.simulate_keystrokes("backspace");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(
            !view.edit_pending(),
            "numeric Backspace must not submit a track edit"
        );
    });
    visual.simulate_keystrokes("escape");
    header(&mut visual, audio, Modifiers::default());
    if multiple {
        header(
            &mut visual,
            midi,
            Modifiers {
                platform: true,
                ..Default::default()
            },
        );
    }
    if matches!(key, "x" | "alt-x") {
        editor.update(&mut visual, |view, _| {
            view.persistence.close_prompt_open = true
        });
        visual.simulate_keystrokes(key);
        editor.read_with(&visual, |view, _| {
            assert!(view.test_probes.last_enqueued_edit.is_none())
        });
        editor.update(&mut visual, |view, _| {
            view.persistence.close_prompt_open = false
        });
    }
    visual.simulate_keystrokes(key);
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert!(
            p.track(audio).is_none(),
            "header Backspace removes the selected track"
        );
        assert_eq!(p.track(midi).is_none(), multiple);
        if multiple {
            assert!(view.selected_track_ids().is_empty());
        } else {
            assert_eq!(view.selected_track_ids(), [midi]);
            assert_eq!(view.selected_track, Some(midi));
        }
        p.snapshot()
    });
    if !multiple {
        visual.update(|window, cx| {
            assert_eq!(
                editor.read(cx).focused_header_target(window),
                Some(Target::Track(midi))
            );
        });
    }
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state.as_ref().unwrap().project.snapshot(),
            before,
            "one Undo restores every removed track and its contents"
        )
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
    });
}

#[gpui::test]
fn header_backspace_respects_clip_rename_browser_and_empty_selection(cx: &mut TestAppContext) {
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use std::sync::Arc;
    cx.update(crate::editor::bind_editor_keys);
    let (project, track, _, clip) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    // With root focus and no object selection Backspace leaves regular tracks
    // and the protected Main strip intact.
    visual.simulate_keystrokes("backspace");
    assert!(visual.debug_bounds("main-track-header").is_some());
    editor.read_with(&visual, |view, _| {
        assert!(view.state.as_ref().unwrap().project.track(track).is_some());
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    // Platform-toggle off the only selected header: focus alone cannot delete.
    header(&mut visual, track, Modifiers::default());
    header(
        &mut visual,
        track,
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    visual.simulate_keystrokes("backspace");
    editor.read_with(&visual, |view, _| {
        assert!(view.selected_track_ids().is_empty());
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    header(&mut visual, track, Modifiers::default());
    visual.simulate_keystrokes("cmd-r");
    visual.simulate_input("draft");
    visual.simulate_keystrokes("backspace");
    editor.read_with(&visual, |view, cx| {
        assert!(view.tracks.name.edit.is_some());
        assert_eq!(
            view.tracks
                .name
                .edit
                .as_ref()
                .unwrap()
                .input
                .read(cx)
                .text(),
            "draf"
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    visual.simulate_keystrokes("escape");
    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| view.browser.search.read(cx).focus(window))
    });
    visual.simulate_input("abc");
    visual.simulate_keystrokes("alt-x");
    visual.simulate_keystrokes("backspace");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "ab");
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    let b = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(b.center(), Modifiers::default());
    visual.simulate_keystrokes("backspace");
    editor.read_with(&visual, |view, _| {
        assert!(
            matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(),Some(hex_project::ClipCommand::RemoveClip(id)) if id==clip),
            "clip focus keeps clip deletion"
        );
    });
}

#[gpui::test]
fn toolbar_remove_keeps_single_track_semantics_after_header_selection_toggle(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    for retained_focus in [false, true] {
        for toggled_out in [true, false] {
            let service = Service::new(48_000, 32, 8_000_000).unwrap();
            next(&service);
            for name in ["first", "focused"] {
                service
                    .submit(Request::Edit(Command::from(
                        hex_project::TrackCommand::AddTrack { name: name.into() },
                    )))
                    .unwrap();
                if name == "first" {
                    next(&service);
                }
            }
            let event = next(&service);
            let first = event.state.project.tracks()[0].id();
            let focused = event.state.project.tracks()[1].id();
            let before = event.state.project.snapshot();
            let handle = *cx.add_window(|_, _| gpui::Empty);
            let editor = cx
                .update_window(handle, |_, window, cx| {
                    let editor = window.replace_root(cx, |window, cx| {
                        EditorView::new(window, cx, service, Err("offline toolbar test".into()))
                    });
                    editor.update(cx, |view, cx| {
                        view.state = Some(event.state);
                        cx.notify();
                    });
                    editor
                })
                .unwrap();
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.run_until_parked();
            header(&mut visual, first, Modifiers::default());
            let additive = Modifiers {
                platform: true,
                ..Default::default()
            };
            header(&mut visual, focused, additive);
            if toggled_out {
                header(&mut visual, focused, additive);
                visual.simulate_keystrokes("backspace");
                editor.read_with(&visual, |view, _| {
                    assert_eq!(view.selected_track_ids(), vec![first]);
                    assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
                    assert!(
                        !view.edit_pending(),
                        "toggled-out header Backspace stays a no-op"
                    );
                });
            }
            visual.update(|window, cx| {
                editor.read_with(cx, |view, _| {
                    assert!(view.track_header_focused(window));
                    assert!(
                        view.tracks.name.focuses[&super::Target::Track(focused)].is_focused(window)
                    );
                    assert_eq!(view.selected_track, Some(focused));
                })
            });
            assert!(visual.debug_bounds("remove selected track").is_none());
            // Native menu dispatch keeps focus on the root or retains header focus;
            // exercise both conditions through the real RemoveTrack action.
            if !retained_focus {
                visual.update(|window, cx| {
                    editor.read_with(cx, |view, _| view.focus.focus(window));
                });
            }
            visual.update(|window, cx| {
                window.dispatch_action(Box::new(crate::editor::RemoveTrack), cx);
            });
            visual.update(|window, cx| {
                editor.read_with(cx, |view, _| {
                    eprintln!(
                        "toolbar retained_focus={retained_focus} toggled_out={toggled_out} immediate_focus={} pending={} edit={:?}",
                        view.tracks.name.focuses[&super::Target::Track(focused)].is_focused(window),
                        view.edit_pending(),
                        view.test_probes.last_enqueued_edit
                    );
                })
            });
            pump(&editor, &mut visual);
            let after = editor.read_with(&visual, |view, _| {
                let project = &view.state.as_ref().unwrap().project;
                assert!(
                    project.track(focused).is_none(),
                    "toolbar removes focused single track even after toggling it out"
                );
                assert!(
                    project.track(first).is_some(),
                    "toolbar does not inherit multi-header deletion"
                );
                project.snapshot()
            });
            visual.simulate_keystrokes("cmd-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before)
            });
            visual.simulate_keystrokes("cmd-shift-z");
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
            });
        }
    }
}

#[gpui::test]
fn header_forward_delete_removes_track_and_keeps_previously_selected_clip(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let wav = files.wav("forward.wav", 48_000, 48_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(wav)).unwrap();
    let imported = next(&service);
    let audio = imported.state.project.tracks()[0].id();
    let clip = imported.state.project.track(audio).unwrap().clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            },
        )))
        .unwrap();
    let event = next(&service);
    let target = event.state.project.tracks()[1].id();
    let before = event.state.project.snapshot();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(
                    window,
                    cx,
                    service,
                    Err("offline forward delete test".into()),
                )
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let name = visual
        .debug_bounds(Box::leak(
            format!("clip-name-{}", clip.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_click(name.center(), Modifiers::default());
    header(&mut visual, target, Modifiers::default());
    // Clip selection can outlive a header focus change (clip navigation and
    // acknowledgement reconciliation restore it), so hold that hazard state.
    visual.update(|window, cx| {
        editor.update(cx, |view, _| {
            assert!(view.track_header_focused(window));
            view.selected_clip = Some(clip);
        })
    });
    // A routed DeleteClip from the focused header never removes the clip.
    visual.update(|window, cx| window.dispatch_action(Box::new(crate::editor::DeleteClip), cx));
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.test_probes.last_enqueued_edit.is_none(),
            "header-focused DeleteClip must not remove the selected clip"
        );
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
    visual.simulate_keystrokes("delete");
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.track(target).is_none(), "header Delete removes the track");
        assert_eq!(
            view.selected_track_ids(),
            [audio],
            "last header falls back to the previous visible track"
        );
        assert!(
            p.track(audio)
                .is_some_and(|t| t.clips().iter().any(|c| c.id() == clip)),
            "header Delete must not remove the previously selected clip"
        );
        p.snapshot()
    });
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before)
    });
    visual.simulate_keystrokes("cmd-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
    });
}

#[gpui::test]
fn option_x_removes_only_active_lanes_and_undo_restores_the_span(cx: &mut TestAppContext) {
    use crate::editor::{edit_cursor::EditCursor, time_selection::TimeSelection};
    cx.update(crate::editor::bind_editor_keys);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    let mut event = next(&service);
    for name in ["outside", "bass", "kick"] {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() },
            )))
            .unwrap();
        event = next(&service);
    }
    let ids: Vec<_> = event.state.project.tracks().iter().map(Track::id).collect();
    let before = event.state.project.snapshot();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline shortcut test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for end in [Some(100), Some(200), None] {
        editor.update(&mut visual, |view, cx| {
            // Keep a different previous selection to catch fallback to the wrong row.
            view.select_lane_track(ids[0]);
            view.interaction.edit_cursor =
                Some(EditCursor::new(Some(ids[2]), 200, view.project_generation));
            view.interaction.time_selection = end.map(|end_frame| TimeSelection {
                anchor_track: Some(ids[2]),
                end_track: Some(ids[1]),
                anchor_frame: 200,
                end_frame,
            });
            view.interaction.time_selection_project_scope = true;
            cx.notify();
        });
        visual.simulate_keystrokes("alt-x");
        editor.update(&mut visual, |view, _| {
            assert!(!view.edit_pending());
            view.interaction.time_selection_project_scope = false;
        });
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("alt-x").unwrap(),
            is_held: true,
        });
        editor.read_with(&visual, |view, _| assert!(!view.edit_pending()));
        visual.simulate_keystrokes("alt-x");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            assert!(p.track(ids[0]).is_some());
            assert!(p.track(ids[2]).is_none());
            assert_eq!(p.track(ids[1]).is_none(), end.is_some());
        });
        visual.simulate_keystrokes("cmd-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before)
        });
    }
}

#[gpui::test]
fn option_x_prefers_a_selected_clip_owner_over_an_old_cursor_and_protects_main(
    cx: &mut TestAppContext,
) {
    use crate::editor::{
        edit_cursor::EditCursor,
        rendered_test_fixture::{audio_project, editor_window},
    };
    cx.update(crate::editor::bind_editor_keys);
    let (project, track, other, clip) = audio_project();
    let (handle, editor) = editor_window(cx, project, Default::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.interaction.edit_cursor =
                Some(EditCursor::new(Some(other), 100, view.project_generation));
            view.selected_track = None;
            view.selected_clip = None;
            view.device_panel.main_selected = Some(view.project_generation);
            view.focus.focus(window);
            cx.notify();
        })
    });
    visual.simulate_keystrokes("alt-x");
    editor.read_with(&visual, |view, _| {
        assert!(view.test_probes.last_enqueued_edit.is_none())
    });
    let name = Box::leak(format!("clip-name-{}", clip.value()).into_boxed_str());
    let pos = visual.debug_bounds(name).unwrap().center();
    visual.simulate_click(pos, Modifiers::default());
    visual.simulate_keystrokes("alt-x");
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes.last_enqueued_edit.as_ref().and_then(|c| c.as_track()),
            Some(hex_project::TrackCommand::RemoveTracks(ids)) if ids == &[track]
        ));
    });
}

#[test]
fn track_cleanup_keeps_mixer_only_pads_of_a_playing_rack() {
    use hex_project::{BeatTime, Created, Editor, MidiCommand, TrackCommand, TrackDeviceSlot};
    let mut model = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
    let instruments = hex_devices::native_instrument_registry().unwrap();
    let Created::Track(rack) = model
        .execute(
            TrackCommand::InsertTrackWithDevice {
                name: "kit".into(),
                slot: TrackDeviceSlot::Instrument,
                before_track: None,
                state: instruments
                    .default_state(hex_lattice_contract::DeviceTypeId::from_static(
                        "hex.rack.drum",
                    ))
                    .unwrap(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("rack")
    };
    model
        .execute(
            TrackCommand::InsertDrumPad {
                rack,
                receive_note: 36,
                play_note: 60,
                name: "kick".into(),
                state: instruments
                    .default_state(hex_devices::TEST_INSTRUMENT_TYPE_ID)
                    .unwrap(),
            }
            .into(),
        )
        .unwrap();
    model
        .execute(
            MidiCommand::PlaceMidiClip {
                track: rack,
                start: BeatTime::ZERO,
                length: BeatTime::ONE,
            }
            .into(),
        )
        .unwrap();
    let Created::Track(empty) = model
        .execute(
            TrackCommand::AddTrack {
                name: "empty".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("empty")
    };
    assert_eq!(track_cleanup_candidates(model.project()), [empty]);
}

#[gpui::test]
fn track_cleanup_confirms_all_views_and_undo_restores_every_track(cx: &mut TestAppContext) {
    use hex_project::{BeatTime, ClipCommand, MidiCommand, TrackCommand, TrackSelectionIds};
    cx.update(crate::editor::bind_editor_keys);
    let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Import(files.wav("cleanup.wav", 48_000, 48_000)))
        .unwrap();
    let imported = next(&service);
    let edit = |command| {
        service.submit(Request::Edit(command)).unwrap();
        next(&service)
    };
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    edit(
        ClipCommand::SetClipActive {
            clip,
            active: false,
        }
        .into(),
    );
    let [empty, muted, live, session] = ["empty", "muted", "live", "session"].map(|name| {
        let added = edit(TrackCommand::AddTrack { name: name.into() }.into());
        added.state.project.tracks().last().unwrap().id()
    });
    service
        .submit(Request::AddNativeDevice {
            track: empty,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: Box::new(
                hex_engine::native_device_catalog()
                    .unwrap()
                    .remove(0)
                    .type_id,
            ),
            before: None,
        })
        .unwrap();
    next(&service);
    let length = BeatTime::from_quarters(4).unwrap();
    for track in [live, muted] {
        let added = edit(
            MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::from_quarters(0).unwrap(),
                length,
            }
            .into(),
        );
        if track == muted {
            let clip = added.state.project.track(track).unwrap().midi_clips()[0].id();
            edit(
                ClipCommand::SetClipActive {
                    clip,
                    active: false,
                }
                .into(),
            );
        }
    }
    edit(TrackCommand::ToggleMute(live).into());
    let added = edit(
        ClipCommand::AddScene {
            name: "scene".into(),
        }
        .into(),
    );
    let scene = added.state.project.scenes().last().unwrap().id();
    for track in [muted, session] {
        let added = edit(
            ClipCommand::CreateSessionMidiClip {
                track,
                scene,
                name: "cell".into(),
                source_length: length,
            }
            .into(),
        );
        if track == muted {
            let Some(hex_project::SessionCellContent::Midi(cell)) =
                added.state.project.session_cell(track, scene)
            else {
                panic!("missing midi cell")
            };
            edit(
                ClipCommand::SetClipActive {
                    clip: cell.id(),
                    active: false,
                }
                .into(),
            );
        }
    }
    let event = edit(
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[muted, live]).unwrap(),
            name: "group".into(),
        }
        .into(),
    );
    let before = event.state.project.snapshot();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline cleanup test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(event.state);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let cleanup = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            window.dispatch_action(Box::new(crate::editor::RemoveEmptyTracks), cx)
        });
        visual.run_until_parked();
    };
    for answer in ["cancel", "remove"] {
        cleanup(&mut visual);
        assert!(
            visual
                .pending_prompt()
                .expect("confirm cleanup")
                .0
                .contains("3 tracks")
        );
        visual.simulate_prompt_answer(answer);
        visual.run_until_parked();
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            if answer == "cancel" {
                assert_eq!(project.snapshot(), before);
            } else {
                assert_eq!(project.tracks().len(), 3);
                assert!(project.track(live).unwrap().muted());
                assert!(project.track(session).is_some());
                assert!(project.tracks().iter().any(Track::is_group));
            }
        });
    }
    cleanup(&mut visual);
    assert!(!visual.has_pending_prompt());
    visual.simulate_keystrokes("cmd-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before)
    });
}

#[gpui::test]
fn header_deletion_preserves_a_newer_selection_before_worker_completion(cx: &mut TestAppContext) {
    let (mut visual, editor, tracks) =
        crate::editor::track_reorder_ui_test::live_tracks(cx, 3, false);
    header(&mut visual, tracks[0], Modifiers::default());
    visual.simulate_keystrokes("backspace");
    header(&mut visual, tracks[2], Modifiers::default());
    pump(&editor, &mut visual);
    visual.update(|window, cx| {
        let view = editor.read(cx);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(tracks[0])
                .is_none()
        );
        assert_eq!(view.selected_track_ids(), [tracks[2]]);
        assert_eq!(
            view.focused_header_target(window),
            Some(Target::Track(tracks[2]))
        );
    });
}

#[gpui::test]
fn deleting_headers_follows_the_filtered_scene_until_no_visible_track_remains(
    cx: &mut TestAppContext,
) {
    use hex_project::{BeatTime, MidiCommand};
    let (mut visual, editor, tracks) =
        crate::editor::track_reorder_ui_test::live_tracks(cx, 4, false);
    for track in [tracks[1], tracks[3]] {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
                    track,
                    start: BeatTime::ZERO,
                    length: BeatTime::ONE,
                })))
            );
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |view, cx| {
        let section = view.state.as_ref().unwrap().project.arrangement_sections()[0].id();
        view.timeline_nav.sections.select_single(section);
        view.toggle_arrangement_focus();
        assert_eq!(view.arrangement_track_indices(), &[1, 3]);
        cx.notify();
    });
    visual.run_until_parked();
    header(&mut visual, tracks[1], Modifiers::default());
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.arrangement_track_indices(), &[2]);
        assert_eq!(view.selected_track_ids(), [tracks[3]]);
        assert_eq!(view.selected_track, Some(tracks[3]));
    });
    visual.simulate_keystrokes("backspace");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(
            project.tracks().iter().map(Track::id).collect::<Vec<_>>(),
            [tracks[0], tracks[2]]
        );
        // The automatic scene vanished. Neither previously hidden track is a delete target.
        assert!(project.arrangement_sections().is_empty());
        assert!(view.selected_track_ids().is_empty());
        assert_eq!(view.selected_track, None);
    });
}
