//! Real rendered key/mouse routing through the worker's retained whole-clip payload.
use super::{EditorView, musical_time::SnapGrid};
use gpui::{AppContext, Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, point};
use hex_project::{Command, TrackId};
use hex_session::service::{Event, Request, Service};
use std::time::{Duration, Instant};

fn next(service: &Service) -> Event {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        if let Ok(event) = service.try_event() {
            assert!(event.error.is_none(), "{:?}", event.error);
            return event;
        }
        assert!(Instant::now() < deadline, "clipboard worker timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            view.worker_requests_pending == 0 && view.pending_requests.is_empty()
        });
        if done {
            visual.run_until_parked();
            return;
        }
        assert!(Instant::now() < deadline, "UI clipboard request timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}
fn click(visual: &mut VisualTestContext, selector: &'static str, modifiers: Modifiers) {
    let target = visual
        .debug_bounds(selector)
        .expect("rendered target")
        .center();
    visual.simulate_mouse_down(target, MouseButton::Left, modifiers);
    visual.simulate_mouse_up(target, MouseButton::Left, modifiers);
    visual.run_until_parked();
}
fn destination(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
    track: TrackId,
    fraction: f32,
) -> u64 {
    let lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    let target = point(
        lane.left() + lane.size.width * fraction,
        lane.top() + lane.size.height * 0.8,
    );
    visual.simulate_mouse_down(target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&*visual, |view, _| {
        assert!(
            view.selected_clip.is_none(),
            "destination no longer needs source selection"
        );
        assert!(view.normalized_time_selection().is_none());
        let cursor = view
            .interaction
            .edit_cursor
            .expect("actual clicked edit cursor");
        assert_eq!(cursor.track, Some(track));
        cursor.frame
    })
}
fn copied_whole_clips_survive_destination_click_repeated_paste_undo_and_text_focus(
    cx: &mut TestAppContext,
    multiple: bool,
) {
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("whole.wav", 48_000, 48_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path.clone())).unwrap();
    let imported = next(&service);
    let source = imported.state.project.tracks()[0].id();
    let first = imported.state.project.tracks()[0].clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::CopyClipTo {
                clip: first,
                track: source,
                start: 96_000,
            },
        )))
        .unwrap();
    let second_event = next(&service);
    let second = second_event
        .state
        .project
        .track(source)
        .unwrap()
        .clips()
        .iter()
        .find(|c| c.start() == 96_000)
        .unwrap()
        .id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "destination".into(),
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let target = state.project.tracks()[1].id();
    let originals = state.project.track(source).unwrap().clips().to_vec();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.timeline_nav.snap_grid = SnapGrid::Off;
                // An old unrelated range must not turn a header copy into a crop.
                view.interaction.time_selection = Some(super::time_selection::TimeSelection {
                    anchor_track: Some(source),
                    end_track: Some(source),
                    anchor_frame: 12_000,
                    end_frame: 24_000,
                });
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    if multiple {
        click(
            &mut visual,
            Box::leak(format!("clip-name-{}", second.value()).into_boxed_str()),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
    }
    let copied_count = if multiple { 2 } else { 1 };
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let start = destination(&editor, &mut visual, target, 0.55);
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let clips = project.track(target).unwrap().clips();
        assert_eq!(clips.len(), copied_count);
        for (index, old) in originals.iter().take(copied_count).enumerate() {
            let copy = clips
                .iter()
                .find(|c| c.start() == start + index as u64 * 96_000)
                .expect("whole clip at relative offset");
            assert_ne!(copy.id(), old.id());
            assert_eq!(copy.duration(), old.duration());
            assert_eq!(copy.asset(), old.asset());
            assert_eq!(copy.source_offset(), old.source_offset());
            assert_eq!(copy.source_length(), old.source_length());
        }
        project.snapshot()
    });
    visual.simulate_keystrokes("secondary-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let mut expected = before.clone();
        expected.next_id = after.next_id;
        assert_eq!(
            view.state.as_ref().unwrap().project.snapshot(),
            expected,
            "one atomic Undo"
        );
    });
    visual.simulate_keystrokes("secondary-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after)
    });
    // Use a second track so repeated paste cannot overwrite the first result.
    editor.update(&mut visual, |view, _| {
        view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "repeat".into(),
            },
        )));
    });
    pump(&editor, &mut visual);
    let repeat = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[2].id()
    });
    let repeated_start = destination(&editor, &mut visual, repeat, 0.35);
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    let saved = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let clips = project.track(repeat).unwrap().clips();
        assert_eq!(clips.len(), copied_count);
        assert!(
            clips
                .iter()
                .any(|c| c.start() == repeated_start && c.duration() == 48_000)
        );
        project.snapshot()
    });
    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| view.browser.search.read(cx).focus(window))
    });
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input("kept text");
    visual.simulate_keystrokes("secondary-c secondary-v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), saved);
        assert!(view.browser.search.read(cx).text().contains("kept text"));
    });
    // Text copy must not replace the independent Arrangement clipboard.
    let text_destination = destination(&editor, &mut visual, target, 0.10);
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    let persisted = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        for index in 0..copied_count {
            assert!(
                project
                    .track(target)
                    .unwrap()
                    .clips()
                    .iter()
                    .any(|c| c.start() == text_destination + index as u64 * 96_000
                        && c.duration() == 48_000)
            );
        }
        project.snapshot()
    });
    let saved_path = path.with_file_name(if multiple {
        "multiple.hex"
    } else {
        "single.hex"
    });
    editor.update(&mut visual, |view, _| {
        view.enqueue(Request::SaveNew(saved_path.clone()));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        view.enqueue(Request::Open(saved_path));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), persisted)
    });
}

#[gpui::test]
fn copied_single_clip_survives_destination_paste_history_and_text_focus(cx: &mut TestAppContext) {
    copied_whole_clips_survive_destination_click_repeated_paste_undo_and_text_focus(cx, false);
}

#[gpui::test]
fn copied_clip_group_survives_destination_paste_history_and_text_focus(cx: &mut TestAppContext) {
    copied_whole_clips_survive_destination_click_repeated_paste_undo_and_text_focus(cx, true);
}

#[gpui::test]
fn pasted_clip_group_is_selected_and_unrequested_batch_births_are_not(cx: &mut TestAppContext) {
    use std::collections::BTreeSet;
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("group.wav", 48_000, 48_000);
    let recovery = path
        .parent()
        .unwrap()
        .join("project/recovery/untitled.hex-journal");
    let service = Service::with_recovery(48_000, 32, 8_000_000, recovery).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = next(&service);
    let source = imported.state.project.tracks()[0].id();
    let first = imported.state.project.tracks()[0].clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::ClipCommand::CopyClipTo {
                clip: first,
                track: source,
                start: 96_000,
            },
        )))
        .unwrap();
    let second = next(&service)
        .state
        .project
        .track(source)
        .unwrap()
        .clips()
        .iter()
        .find(|c| c.start() == 96_000)
        .unwrap()
        .id();
    for name in ["destination", "other"] {
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack { name: name.into() },
            )))
            .unwrap();
        if name == "destination" {
            next(&service);
        }
    }
    let state = next(&service).state;
    let target = state.project.tracks()[1].id();
    let other = state.project.tracks()[2].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.timeline_nav.snap_grid = SnapGrid::Off;
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", second.value()).into_boxed_str()),
        shift,
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);
    destination(&editor, &mut visual, target, 0.55);
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    let pasted = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let pasted: BTreeSet<_> = project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.id())
            .collect();
        assert_eq!(pasted.len(), 2);
        assert_eq!(
            view.selected_clip_ids()
                .into_iter()
                .collect::<BTreeSet<_>>(),
            pasted,
            "paste selects exactly the pasted clips"
        );
        assert!(view.selected_clip.is_some_and(|c| pasted.contains(&c)));
        pasted
    });
    let coherent = |view: &EditorView| {
        let project = &view.state.as_ref().unwrap().project;
        view.selected_clip_ids().iter().all(|id| {
            project
                .tracks()
                .iter()
                .any(|t| t.clips().iter().any(|c| c.id() == *id))
        })
    };
    visual.simulate_keystrokes("secondary-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.track(target).unwrap().clips().is_empty());
        assert!(coherent(view), "undo leaves no removed clip selected");
    });
    visual.simulate_keystrokes("secondary-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(coherent(view), "redo keeps the selection on live clips");
    });
    // An unrelated bounce must not replace the user's selection.
    let anchor = *pasted.iter().next().unwrap();
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", anchor.value()).into_boxed_str()),
        Modifiers::default(),
    );
    let before = editor.read_with(&visual, |view, _| {
        (view.selected_clip, view.selected_clip_ids())
    });
    editor.update(&mut visual, |view, _| {
        let revision = view.state.as_ref().unwrap().revision;
        assert!(view.enqueue(Request::BounceArrangement {
            project_generation: view.project_generation,
            revision,
            target: hex_project::BounceTarget::Clips(pasted.iter().copied().collect()),
            in_place: false,
            adoption: hex_project::BounceAdoption::Drop(hex_project::BounceDrop {
                anchor,
                track: other,
                position: hex_project::ClipGroupPosition::Audio(0),
            }),
            control: hex_session::service::ExportControl::default(),
        }));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(!project.track(other).unwrap().clips().is_empty());
        assert_eq!(
            (view.selected_clip, view.selected_clip_ids()),
            before,
            "an unrelated bounce leaves the selection alone"
        );
    });
}

#[gpui::test]
fn cmd_x_cuts_single_and_multi_selected_clips_and_pastes_with_atomic_undo(cx: &mut TestAppContext) {
    for multiple in [false, true] {
        cx.update(super::bind_editor_keys);
        let files = super::external_audio_drop_ui_test::BatchFiles::new();
        let path = files.wav("cut.wav", 48_000, 48_000);
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        next(&service);
        service.submit(Request::Import(path)).unwrap();
        let imported = next(&service);
        let asset = imported.state.project.assets().next().unwrap().id();
        let source = imported.state.project.tracks()[0].id();
        let first = imported.state.project.tracks()[0].clips()[0].id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::ClipCommand::CopyClipTo {
                    clip: first,
                    track: source,
                    start: 96_000,
                },
            )))
            .unwrap();
        let second_event = next(&service);
        let second = second_event
            .state
            .project
            .track(source)
            .unwrap()
            .clips()
            .iter()
            .find(|c| c.start() == 96_000)
            .unwrap()
            .id();
        service
            .submit(Request::Edit(Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "destination".into(),
                },
            )))
            .unwrap();
        let state = next(&service).state;
        let target = state.project.tracks()[1].id();
        let before_clips = state.project.track(source).unwrap().clips().to_vec();
        let handle = *cx.add_window(|_, _| gpui::Empty);
        let editor = cx
            .update_window(handle, |_, window, cx| {
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new(window, cx, service, Err("offline UI test".into()))
                });
                editor.update(cx, |view, cx| {
                    view.state = Some(state);
                    view.timeline_nav.snap_grid = SnapGrid::Off;
                    cx.notify();
                });
                editor
            })
            .unwrap();
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        click(
            &mut visual,
            Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
            Modifiers::default(),
        );
        if multiple {
            click(
                &mut visual,
                Box::leak(format!("clip-name-{}", second.value()).into_boxed_str()),
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            );
        }
        if multiple {
            let header = |id: hex_project::ClipId| -> &'static str {
                Box::leak(format!("clip-name-{}", id.value()).into_boxed_str())
            };
            let first_header = header(first);
            let second_header = header(second);
            // Hold the shortcut in the UI FIFO behind the previous clipboard copy.
            editor.update(&mut visual, |view, _| {
                view.pending_requests
                    .push_back(Request::CopyClips(vec![first]));
            });
            visual.simulate_keystrokes("secondary-x");
            visual.run_until_parked();
            editor.update(&mut visual, |view, _| {
                assert_eq!(view.selected_clip_ids(), vec![first, second]);
                let Some(Request::CutClips(ids)) = view.pending_requests.back_mut() else {
                    panic!("expected queued cut");
                };
                // Force a real worker refusal without modifying the canonical clips.
                ids.push(first);
            });
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert!(view.error.is_some(), "expected worker refusal");
                assert_eq!(view.selected_clip_ids(), vec![first, second]);
            });
            editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(Request::PasteTimeRange {
                    track: target,
                    frame: 0
                }));
            });
            pump(&editor, &mut visual);
            let pasted = editor.read_with(&visual, |view, _| {
                let clips = view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(target)
                    .unwrap()
                    .clips();
                assert_eq!(
                    clips.len(),
                    1,
                    "refused cut preserves the previous clipboard"
                );
                clips[0].id()
            });
            let pasted_header = header(pasted);
            click(&mut visual, first_header, Modifiers::default());
            visual.simulate_keystrokes("secondary-x");
            click(&mut visual, pasted_header, Modifiers::default());
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(view.selected_clip_ids(), vec![pasted]);
            });
            for _ in 0..2 {
                visual.simulate_keystrokes("secondary-z");
                pump(&editor, &mut visual);
            }
            click(&mut visual, first_header, Modifiers::default());
            click(
                &mut visual,
                second_header,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
            );
        }
        let expected_cut = if multiple { 2 } else { 1 };
        let expected_remaining = 2 - expected_cut;
        editor.update(&mut visual, |view, _| {
            view.browser.marked_sample = Some(
                super::browser::insertion::PendingBrowserInsertionSource::ProjectSample(asset),
            );
        });
        visual.simulate_keystrokes("secondary-x");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(
                project.track(source).unwrap().clips().len(),
                expected_remaining
            );
            assert!(view.selected_clip.is_none());
            assert!(view.selected_clip_ids().is_empty());
        });

        // The cut replaces the browser mark. No destination click is needed.
        editor.update(&mut visual, |view, _| {
            assert!(view.browser.marked_sample.is_none());
            view.set_input_quantization(hex_project::InputQuantization::Off);
            view.audio_pub.offline_cursor = 168_123;
        });
        visual.simulate_keystrokes("v");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let project = &view.state.as_ref().unwrap().project;
            let clips = project.track(source).unwrap().clips();
            assert_eq!(clips.len(), 2);
            for index in 0..expected_cut {
                assert!(
                    clips
                        .iter()
                        .any(|clip| clip.start() == 168_123 + index as u64 * 96_000)
                );
            }
        });
        visual.simulate_keystrokes("secondary-z");
        pump(&editor, &mut visual);
        let start = destination(&editor, &mut visual, target, 0.45);
        visual.simulate_keystrokes("secondary-v");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let clips = project.track(target).unwrap().clips();
            assert_eq!(clips.len(), expected_cut);
            for index in 0..expected_cut {
                assert!(
                    clips
                        .iter()
                        .any(|c| c.start() == start + index as u64 * 96_000
                            && c.duration() == 48_000)
                );
            }
        });

        // Undo paste, then one atomic Undo restores the cut clip(s).
        visual.simulate_keystrokes("secondary-z");
        pump(&editor, &mut visual);
        visual.simulate_keystrokes("secondary-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.track(source).unwrap().clips().len(), 2);
            assert!(project.track(target).unwrap().clips().is_empty());
            assert_eq!(project.tracks()[0].clips(), before_clips.as_slice());
        });
        if multiple {
            click(
                &mut visual,
                Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
                Modifiers::default(),
            );
            let generation = editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(Request::NewWithAudioMode {
                    mode: hex_session::DocumentAudioMode::Resident,
                    reservation: None,
                }));
                view.project_generation
            });
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert!(view.project_generation > generation);
                assert!(view.selected_clip_ids().is_empty());
            });
        }
    }
}

#[gpui::test]
fn cmd_v_with_time_selection_fills_target_while_cursor_pastes_once(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("fill.wav", 48_000, 48_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = next(&service);
    let first = imported.state.project.tracks()[0].clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "destination".into(),
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let target = state.project.tracks()[1].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.timeline_nav.snap_grid = SnapGrid::Off;
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Copy single non-looping audio clip (48_000 frames) from source track.
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);

    // Select a 120_000-frame time range on target track -> Cmd+V fills 2.5 copies (48k + 48k + 24k).
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(target),
            end_track: Some(target),
            anchor_frame: 48_000,
            end_frame: 168_000,
        });
        cx.notify();
    });
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let spans: Vec<(u64, u64)> = project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(
            spans,
            vec![(48_000, 48_000), (96_000, 48_000), (144_000, 24_000)]
        );
        assert_eq!(view.selected_clip_ids().len(), 3);
    });

    // Only Cmd+V should paste at a bare cursor.
    let cursor_frame = destination(&editor, &mut visual, target, 0.80);
    let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    visual.simulate_keystrokes("secondary-y");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
    });
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let after_cursor: Vec<(u64, u64)> = project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() == cursor_frame)
            .map(|c| (c.start(), c.duration()))
            .collect();
        assert_eq!(after_cursor, vec![(cursor_frame, 48_000)]);
    });
    // Loop-extend the source clip via RepeatOuterEnd (`placement.mode == Repeat`,
    // `clip.looping() == false`), copy it, and paste into a target time selection:
    // it must paint ONE single looping clip spanning the full target range.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: first,
                operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                    project_frame: 96_000,
                },
            },
        ))));
    });
    pump(&editor, &mut visual);
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(target),
            end_track: Some(target),
            anchor_frame: 48_000,
            end_frame: 240_000,
        });
        cx.notify();
    });
    visual.simulate_keystrokes("secondary-v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let pasted: Vec<(u64, u64, bool)> = project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 48_000 && c.start() < 240_000)
            .map(|c| (c.start(), c.duration(), c.repeats()))
            .collect();
        assert_eq!(pasted, vec![(48_000, 192_000, true)]);
        assert_eq!(view.selected_clip_ids().len(), 1);
    });
}

#[gpui::test]
fn v_paste_in_place_jams_audio_clip_quantized_and_unquantized_across_tracks(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("jam.wav", 48_000, 12_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = next(&service);
    let source = imported.state.project.tracks()[0].id();
    let first = imported.state.project.tracks()[0].clips()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "jam target".into(),
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let target = state.project.tracks()[1].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.timeline_nav.snap_grid = SnapGrid::Quarter;
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);

    // Even with a stale time selection present, `v` pastes at the quantized playhead.
    editor.update(&mut visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Quarter);
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(source),
            end_track: Some(source),
            anchor_frame: 0,
            end_frame: 12_000,
        });
        view.audio_pub.offline_cursor = 25_000;
        cx.notify();
    });
    visual.simulate_keystrokes("v");
    editor.update(&mut visual, |view, _| {
        view.audio_pub.offline_cursor = 85_000;
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(source)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.start())
            .collect();
        assert_eq!(starts, vec![0, 24_000, 96_000]);
    });

    // Quantization off uses the exact playhead frame.
    editor.update(&mut visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        view.audio_pub.offline_cursor = 150_123;
        cx.notify();
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(source)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.start())
            .collect();
        assert_eq!(starts, vec![0, 24_000, 96_000, 150_123]);
    });

    // Switching tracks via track header focus targets the newly selected track.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.selected_track = Some(target);
            view.track_header_focus(target, cx).focus(window);
            view.set_input_quantization(hex_project::InputQuantization::Eighth);
            view.audio_pub.offline_cursor = 31_000;
            cx.notify();
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.start())
            .collect();
        assert_eq!(starts, vec![36_000]);
    });

    // Each jammed paste is one atomic Undo step.
    visual.simulate_keystrokes("secondary-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(target)
                .unwrap()
                .clips()
                .is_empty()
        );
    });
    visual.simulate_keystrokes("secondary-shift-z");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(target)
                .unwrap()
                .clips()
                .len(),
            1
        );
    });

    // A track press can still be down when the playhead paste key arrives.
    let lane = visual
        .debug_bounds(Box::leak(
            format!("arrangement-lane-{}", target.value()).into_boxed_str(),
        ))
        .unwrap();
    let press = point(
        lane.left() + lane.size.width * 0.8,
        lane.top() + lane.size.height * 0.8,
    );
    editor.update(&mut visual, |view, _| {
        view.audio_pub.offline_cursor = 120_000;
    });
    visual.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .interaction
                .time_selection_gesture
                .as_ref()
                .unwrap()
                .moved
        );
    });
    visual.simulate_keystrokes("v");
    visual.simulate_mouse_up(press, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let starts: Vec<_> = project
            .track(target)
            .unwrap()
            .clips()
            .iter()
            .map(|clip| clip.start())
            .collect();
        assert_eq!(starts, [36_000, 120_000], "{:?}", view.error);
    });

    // Once the pointer draws a range, the gesture keeps ownership.
    let end = point(lane.left() + lane.size.width * 0.5, press.y);
    visual.simulate_mouse_down(press, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("v");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.interaction
                .time_selection_gesture
                .as_ref()
                .unwrap()
                .moved
        );
        assert!(
            view.error
                .as_deref()
                .is_some_and(|error| error.contains("arrangement is busy"))
        );
    });
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.track(target).unwrap().clips().len(), 2);
    });
}

#[gpui::test]
fn v_paste_in_place_works_for_midi_clip_and_time_range_buffer(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            },
        )))
        .unwrap();
    let track = next(&service).state.project.tracks()[0].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::MidiCommand::PlaceMidiClipWithOverwrite {
                track,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::ONE,
            },
        )))
        .unwrap();
    let state = next(&service).state;
    let midi_clip = state.project.track(track).unwrap().midi_clips()[0].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.selected_track = Some(track);
                view.set_input_quantization(hex_project::InputQuantization::Quarter);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Copy MIDI clip and paste-in-place at quantized playhead.
    editor.update(&mut visual, |view, cx| {
        assert!(view.enqueue(Request::CopyClips(vec![midi_clip])));
        view.audio_pub.offline_cursor = 49_000;
        cx.notify();
    });
    pump(&editor, &mut visual);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(|c| c.start().raw())
            .collect();
        assert_eq!(starts, vec![0, 2 * hex_project::BeatTime::ONE.raw()]);
    });

    // Copy a time range and paste-in-place at a later quantized playhead even while
    // the original time selection remains active.
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 0,
            end_frame: 24_000,
        });
        cx.notify();
    });
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        view.audio_pub.offline_cursor = 97_000;
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(|c| c.start().raw())
            .collect();
        assert_eq!(
            starts,
            vec![
                0,
                2 * hex_project::BeatTime::ONE.raw(),
                4 * hex_project::BeatTime::ONE.raw()
            ]
        );
    });

    // A cut followed immediately by plain v uses the same input grid.
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = Some(super::time_selection::TimeSelection {
            anchor_track: Some(track),
            end_track: Some(track),
            anchor_frame: 0,
            end_frame: 24_000,
        });
        view.audio_pub.offline_cursor = 145_000;
        cx.notify();
    });
    visual.simulate_keystrokes("secondary-x v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        let starts: Vec<_> = project
            .track(track)
            .unwrap()
            .midi_clips()
            .iter()
            .map(|clip| clip.start().raw())
            .collect();
        assert_eq!(
            starts,
            [2, 4, 6].map(|beat| beat * hex_project::BeatTime::ONE.raw())
        );
    });
}

#[gpui::test]
fn v_paste_in_place_adaptive_grid_refusals_and_input_isolation(cx: &mut TestAppContext) {
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("guard.wav", 48_000, 12_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let state = next(&service).state;
    let track = state.project.tracks()[0].id();
    let clip = state.project.tracks()[0].clips()[0].id();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.selected_track = Some(track);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::CopyClips(vec![clip])));
    });
    pump(&editor, &mut visual);
    visual.update(|window, cx| editor.read_with(cx, |view, _| view.focus.focus(window)));

    // Adaptive input quantization with grid off refuses visibly without editing.
    let before = editor.update(&mut visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Adaptive);
        view.timeline_nav.snap_grid = SnapGrid::Off;
        view.audio_pub.offline_cursor = 25_000;
        view.error = None;
        cx.notify();
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|e| e.contains("enable the arrangement grid"))
        );
    });

    // No selected track refuses visibly without editing.
    editor.update(&mut visual, |view, cx| {
        view.set_input_quantization(hex_project::InputQuantization::Quarter);
        view.selected_track = None;
        view.error = None;
        cx.notify();
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert!(
            view.error
                .as_deref()
                .is_some_and(|e| e.contains("select an arrangement track"))
        );
    });

    // Computer keyboard keeps ownership of `v` (velocity up) and does not paste.
    let velocity = editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.recording.computer_keyboard.enabled = true;
        view.error = None;
        cx.notify();
        view.recording.computer_keyboard.velocity
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.recording.computer_keyboard.velocity > velocity);
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });

    // Automation view blocks `v` from editing background clips.
    editor.update(&mut visual, |view, cx| {
        view.recording.computer_keyboard.enabled = false;
        view.tracks.automation_view.enabled = true;
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });

    // Text input keeps `v` as typed text and does not paste.
    editor.update(&mut visual, |view, cx| {
        view.tracks.automation_view.enabled = false;
        cx.notify();
    });
    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| view.browser.search.read(cx).focus(window))
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(view.browser.search.read(cx).text(), "v");
    });

    // Adaptive input quantization with active snap grid pastes on the nearest grid line.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.focus.focus(window);
            view.set_input_quantization(hex_project::InputQuantization::Adaptive);
            view.timeline_nav.snap_grid = SnapGrid::Quarter;
            view.audio_pub.offline_cursor = 25_000;
            cx.notify();
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let starts: Vec<u64> = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .map(|c| c.start())
            .collect();
        assert_eq!(starts, vec![0, 24_000]);
    });
}

#[gpui::test]
fn v_paste_in_place_captures_audition_timing_only_when_playing_in_resident_mode(
    cx: &mut TestAppContext,
) {
    use std::sync::{
        Arc,
        atomic::Ordering::{Acquire, Relaxed},
    };
    let _guard =
        crate::editor::device_panel::tests::eq_ui_tests::graph_layout_tests::status_fixture_guard();
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("live_jam.wav", 48_000, 12_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = next(&service);
    let state = imported.state;
    let first = state.project.tracks()[0].clips()[0].id();

    let deadline = crate::test_wait::hang_deadline();
    let (mut output, mut backend) = loop {
        match hex_audio::worker_fixture::open(48_000) {
            Ok(pair) => break pair,
            Err(error)
                if error == "audio output is open or still shutting down"
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::yield_now();
            }
            Err(error) => panic!("headless output: {error}"),
        }
    };
    let control = output.publication.control().unwrap();
    control
        .configure_device_resource_publication_on_control(
            hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 256,
                root_rows: 128,
                max_retained_bytes: 32_000_000,
                max_construction_peak_bytes: 32_000_000,
            },
        )
        .unwrap();
    let empty_project = hex_project::Project::new(48_000).unwrap();
    let prepared = Arc::new(
        hex_engine::PreparedRevision::prepare(
            &empty_project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    control
        .publish_with_admission_and_source_on_control(
            hex_engine::playback::Playback::try_from_prepared_with_session(prepared).unwrap(),
            hex_audio::prepared::PublicationPolicy::InheritRuntime,
            hex_engine::AudioSourceContext {
                project_generation: 0,
                editor_revision: state.revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .unwrap();
    let client = output.take_client().unwrap();
    let output_identity = client.output_identity().expect("headless output identity");
    let mut frames = [[0.0; 2]; 16];
    let mut host = [0.0; 32];
    backend.render_direct(&mut frames, &mut host).unwrap();

    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(state);
                view.audio = Some(crate::EditorAudio {
                    control: client,
                    sample_rate: 48_000,
                    label: "headless paste audition".into(),
                    spectrum_error: None,
                    mode: hex_session::DocumentAudioMode::Resident,
                });
                view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
                view.set_input_quantization(hex_project::InputQuantization::Quarter);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);

    let set_clocks = |view: &EditorView, scheduled, audible| {
        let status = view.audio_status().unwrap();
        status.position.store(scheduled, Relaxed);
        status.audible_position.store(audible, Relaxed);
    };

    // A paused output can have a frozen playhead behind the edit cursor.
    editor.read_with(&visual, |view, _| set_clocks(view, 24_000, 10_000));
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes.last_paste_in_place_audition,
            Some(None)
        ));
    });

    // Playing in Resident mode: `v` captures BrowserAuditionTiming with exact
    // grid, output_identity, and transport_epoch.
    editor.update(&mut visual, |view, _| {
        view.audio
            .as_mut()
            .unwrap()
            .control
            .command(hex_engine::PlaybackCommand::Play)
            .unwrap();
        view.test_probes.last_paste_in_place_audition = None;
    });
    backend.render_direct(&mut frames, &mut host).unwrap();
    let expected_epoch = editor.read_with(&visual, |view, _| {
        let status = view.audio_status().unwrap();
        assert!(status.playing.load(Acquire));
        // Main latency straddles the midpoint between quarter notes.
        set_clocks(view, 60_123, 59_835);
        status.transport_epoch.load(Acquire)
    });
    let expected_grid = editor.read_with(&visual, |view, _| view.resolve_input_grid().unwrap());
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let Some(Some(timing)) = view.test_probes.last_paste_in_place_audition.as_ref() else {
            panic!("expected captured BrowserAuditionTiming while playing in Resident mode");
        };
        assert_eq!(timing.output_identity, output_identity);
        assert_eq!(timing.transport_epoch, expected_epoch);
        assert_eq!(timing.grid, expected_grid);
    });

    // With no input grid, keep the exact audible frame in both playback modes.
    editor.update(&mut visual, |view, _| {
        view.set_input_quantization(hex_project::InputQuantization::Off);
        set_clocks(view, 84_123, 83_835);
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);

    // Playing in VerifiedStreaming mode: `v` omits audition_timing.
    editor.update(&mut visual, |view, _| {
        set_clocks(view, 108_123, 107_835);
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::VerifiedStreaming;
        view.test_probes.last_paste_in_place_audition = None;
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(matches!(
            view.test_probes.last_paste_in_place_audition,
            Some(None)
        ));
    });

    // A marked sample routes V through browser insertion with the same live clock.
    editor.update(&mut visual, |view, _| {
        view.audio_pub.document_audio_mode = hex_session::DocumentAudioMode::Resident;
        // The render cursor has wrapped already, while Main is still on the prior pass.
        set_clocks(view, 123, 131_835);
        let asset = view
            .state
            .as_ref()
            .unwrap()
            .project
            .assets()
            .next()
            .unwrap()
            .id();
        view.browser.marked_sample =
            Some(super::browser::insertion::PendingBrowserInsertionSource::ProjectSample(asset));
        view.test_probes.last_paste_in_place_audition = None;
    });
    visual.simulate_keystrokes("v");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let Some(Some(timing)) = view.test_probes.last_paste_in_place_audition.as_ref() else {
            panic!("expected live timing for marked sample: {:?}", view.error);
        };
        assert_eq!(timing.output_identity, output_identity);
        assert_eq!(timing.transport_epoch, expected_epoch);
        assert_eq!(timing.grid, hex_project::ResolvedInputGrid::off());
        let starts: Vec<_> = view.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .iter()
            .map(|clip| clip.start())
            .collect();
        assert_eq!(starts, [0, 24_000, 48_000, 83_835, 107_835, 131_835]);
    });

    editor.update(&mut visual, |view, _| {
        view.audio = None;
    });
    backend.close();
    drop(output);
}

#[gpui::test]
fn shift_v_paste_bounce_renders_copied_clip_onto_selected_track_and_blocks_group_target(
    cx: &mut TestAppContext,
) {
    cx.update(super::bind_editor_keys);
    let files = super::external_audio_drop_ui_test::BatchFiles::new();
    let path = files.wav("paste-bounce-src.wav", 48_000, 12_000);
    let service = Service::new(48_000, 32, 8_000_000).unwrap();
    next(&service);
    service.submit(Request::Import(path)).unwrap();
    let imported = next(&service);
    let source = imported.state.project.tracks()[0].id();
    let first = imported.state.project.tracks()[0].clips()[0].id();

    service
        .submit(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "destination".into(),
            },
        )))
        .unwrap();
    let added = next(&service);
    let target = added.state.project.tracks()[1].id();
    service
        .submit(Request::Edit(Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track: target,
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_engine::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            },
        )))
        .unwrap();
    let styled = next(&service);
    let target_device_id = styled.state.project.track(target).unwrap().devices()[0].id();

    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline UI test".into()))
            });
            editor.update(cx, |view, cx| {
                view.state = Some(styled.state.clone());
                view.timeline_nav.snap_grid = SnapGrid::Off;
                view.selected_track = Some(source);
                view.focus.focus(window);
                cx.notify();
            });
            editor
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Copy source clip via Cmd+C.
    click(
        &mut visual,
        Box::leak(format!("clip-name-{}", first.value()).into_boxed_str()),
        Modifiers::default(),
    );
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);

    // Click destination lane to set edit cursor on `target`, then press Shift+V.
    let paste_frame = destination(&editor, &mut visual, target, 0.25);
    visual.simulate_keystrokes("shift-v");
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(
            view.error.is_none(),
            "unexpected UI error: {:?}",
            view.error
        );
        assert!(
            view.persistence.bounce_control.is_none(),
            "bounce_control should clear once PasteBounce completes"
        );
        assert!(
            view.persistence.bounce_lock.is_none(),
            "bounce_lock should clear once PasteBounce completes"
        );
        let project = &view.state.as_ref().unwrap().project;
        let dest = project.track(target).unwrap();
        assert_eq!(dest.clips().len(), 1);
        assert_eq!(dest.clips()[0].start(), paste_frame);
        assert_eq!(dest.clips()[0].duration(), 12_000);
        assert_eq!(dest.devices().len(), 1);
        assert_eq!(dest.devices()[0].id(), target_device_id);
        // The pasted clip uses a fresh bounced WAV asset, not the original asset.
        let src_asset = project.clip(first).unwrap().asset();
        assert_ne!(dest.clips()[0].asset(), src_asset);
        // The newly pasted bounced clip is automatically selected.
        assert_eq!(view.selected_clip, Some(dest.clips()[0].id()));
    });

    // While a bounce is already active, pressing Shift+V must be refused by the single-bounce guard.
    editor.update(&mut visual, |view, _| {
        view.persistence.bounce_control = Some(hex_session::service::ExportControl::default());
    });
    visual.simulate_keystrokes("shift-v");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some(super::bounce_lock::BOUNCE_ALREADY_ACTIVE_ERROR)
        );
    });
    editor.update(&mut visual, |view, _| {
        view.persistence.bounce_control = None;
        view.error = None;
    });

    // Targeting a group track must be refused cleanly without launching a bounce.
    editor.update(&mut visual, |view, cx| {
        let grouped = view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[target]).unwrap(),
                name: "bus".into(),
            },
        )));
        assert!(grouped);
        cx.notify();
    });
    pump(&editor, &mut visual);
    let group_track = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|t| t.is_group())
            .unwrap()
            .id()
    });
    editor.update(&mut visual, |view, cx| {
        view.interaction.edit_cursor = None;
        view.interaction.time_selection = None;
        view.selected_track = Some(group_track);
        view.error = None;
        cx.notify();
    });
    visual.simulate_keystrokes("shift-v");
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("paste bounce requires an ordinary track")
        );
        assert!(view.persistence.bounce_control.is_none());
    });
}

#[gpui::test]
fn cmd_y_pastes_over_the_selected_clips_or_existing_range_in_one_edit(cx: &mut TestAppContext) {
    use super::drag::group_drag_ui_test::{click as click_clip, fixture};

    let (_files, handle, editor, clips) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click_clip(&mut visual, clips[0], false);
    visual.simulate_keystrokes("secondary-c");
    pump(&editor, &mut visual);
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .to_vec()
    });

    for existing_range in [false, true] {
        click_clip(&mut visual, clips[1], false);
        click_clip(&mut visual, clips[2], true);
        if existing_range {
            visual.simulate_keystrokes("y");
        }
        visual.simulate_keystrokes("secondary-y");
        pump(&editor, &mut visual);
        let pasted = editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let result = view.state.as_ref().unwrap().project.tracks()[0].clips();
            assert_eq!(result[0], original[0]);
            assert!(
                result[1..]
                    .iter()
                    .all(|new| original.iter().all(|old| new.id() != old.id()))
            );
            let spans: Vec<_> = result[1..]
                .iter()
                .map(|clip| (clip.start(), clip.duration()))
                .collect();
            if existing_range {
                assert_eq!(
                    spans,
                    [(96_000, 24_000), (120_000, 24_000), (144_000, 24_000)]
                );
            } else {
                assert_eq!(spans, [(96_000, 24_000), (144_000, 24_000)]);
            }
            result.to_vec()
        });
        visual.simulate_keystrokes("secondary-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks()[0].clips(),
                original
            );
        });
        visual.simulate_keystrokes("secondary-shift-z");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks()[0].clips(),
                pasted
            );
        });
        visual.simulate_keystrokes("secondary-z");
        pump(&editor, &mut visual);
    }
}
