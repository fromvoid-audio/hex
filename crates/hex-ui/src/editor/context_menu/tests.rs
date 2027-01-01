//! GPUI context-menu interaction and stale-target regression tests.
use super::super::clip_drag_ui_test::{audio_project, editor_window};
use super::*;
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px};
use std::sync::Arc;

#[gpui::test]
fn stale_group_delete_action_cannot_remove_newer_project_tracks(cx: &mut TestAppContext) {
    use super::super::track_reorder_ui_test::{live_tracks, receive};
    use hex_project::TrackSelectionIds;
    let (mut visual, editor, ids) = live_tracks(cx, 1, false);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&ids).unwrap(),
                name: "group".into(),
            }
        ))))
    });
    receive(&mut visual, &editor);
    let group = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(group), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "delete group and tracks")
                .unwrap()
                .action
                .clone()
        })
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "newer track".into()
            }
        ))))
    });
    receive(&mut visual, &editor);
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn stale_group_action_cannot_edit_newer_project(cx: &mut TestAppContext) {
    use super::super::track_reorder_ui_test::{live_tracks, receive};
    let (mut visual, editor, ids) = live_tracks(cx, 1, false);
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(ids[0]), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "group tracks")
                .unwrap()
                .action
                .clone()
        })
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "newer track".into()
            }
        ))))
    });
    receive(&mut visual, &editor);
    let revision = editor.read_with(&visual, |view, _| view.state.as_ref().unwrap().revision);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(!view.state.as_ref().unwrap().project.has_group_tracks());
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn group_action_refuses_during_track_name_edit(cx: &mut TestAppContext) {
    use super::super::track_reorder_ui_test::{bounds, live_tracks};
    let (mut visual, editor, ids) = live_tracks(cx, 1, false);
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(ids[0]), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "group tracks")
                .unwrap()
                .action
                .clone()
        })
    });
    visual.simulate_keystrokes("escape");
    let at = bounds(&mut visual, ids[0]).center();
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| view.tracks.name.is_editing()));
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
    });
    editor.read_with(&visual, |view, _| {
        assert!(view.tracks.name.is_editing());
        assert!(!view.state.as_ref().unwrap().project.has_group_tracks());
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn clip_right_click_picks_color_without_changing_track(cx: &mut TestAppContext) {
    for midi in [false, true] {
        let (project, track, _, clip) = if midi {
            super::super::clip_drag_ui_test::midi_project()
        } else {
            audio_project()
        };
        let original_color = project.track(track).unwrap().color();
        let preview = if midi {
            Arc::new(
                hex_engine::compile::project_with_midi_preview(&project, &Default::default())
                    .expect("midi preview")
                    .1,
            )
        } else {
            Arc::default()
        };
        let (handle, editor) = editor_window(cx, project, preview);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let selector = Box::leak(
            format!(
                "{}clip-visual-{}",
                if midi { "midi-" } else { "" },
                clip.value()
            )
            .into_boxed_str(),
        );
        let bounds = visual.debug_bounds(selector).expect("clip");
        let point = point(
            bounds.origin.x + bounds.size.width / 2.0,
            bounds.origin.y + px(20.0),
        );
        visual.simulate_mouse_down(point, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(point, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let menu = view.interaction.context_menu.as_ref().expect("clip menu");
            assert_eq!(
                menu.items
                    .iter()
                    .filter(|item| matches!(item.action, EditorContextAction::Groove(_)))
                    .map(|item| item.label)
                    .collect::<Vec<_>>(),
                ["copy groove", "add to groove pool", "groove pool…"]
            );
            assert!(menu.items.iter().any(
                |item| matches!(item.action,EditorContextAction::Variations{clip:id,..} if id==clip)
            ));
            assert!(menu.items.iter().all(|item| matches!(
                &item.action,
                EditorContextAction::ClipColor { .. }
                    | EditorContextAction::Groove(_)
                    | EditorContextAction::Variations { .. }
                    | EditorContextAction::ClipAlias(_)
                    | EditorContextAction::AdaptiveGrid { .. }
                    | EditorContextAction::WaveformDecibels { .. }
                    | EditorContextAction::WaveformZoomToggle { .. }
            ) || (!midi
                && matches!(
                    &item.action,
                    EditorContextAction::RemoveClipSilence { .. }
                        | EditorContextAction::RevealPath(_)
                        | EditorContextAction::NormalizeAudio { event: None, .. }
                        | EditorContextAction::SliceSampler { .. }
                ))));
            assert_eq!(
                menu.items
                    .iter()
                    .any(|i| matches!(i.action, EditorContextAction::SliceSampler { .. })),
                !midi
            );
            assert_eq!(menu.items.iter().any(|i| matches!(i.action, EditorContextAction::NormalizeAudio {clip: id,event: None,..} if id == clip)), !midi);
            assert_eq!(menu.items[0].label, "clip color…");
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        for control in ["clip-color-hue", "clip-color-field"] {
            let at = visual
                .debug_bounds(control)
                .expect("picker visible")
                .center();
            visual.simulate_click(at, Modifiers::default());
            visual.run_until_parked();
        }
        let color = editor.read_with(cx, |view, cx| {
            assert!(view.test_probes.last_enqueued_edit.is_none());
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert_eq!(menu.items.len(), 1);
            assert_eq!(menu.items[0].label, "use track color");
            assert!(!menu.items[0].checked);
            clip_color::draft(menu).unwrap().picker.read(cx).color()
        });
        assert!(color.red < color.green && color.green.abs_diff(color.blue) <= 2);
        visual.simulate_keystrokes("enter");
        editor.read_with(cx, |view, _| {
            assert!(view.interaction.context_menu.is_none());
            let expected = ClipFlavor::Rgb([color.red, color.green, color.blue]);
            assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_clip()).cloned(), Some(hex_project::ClipCommand::SetClipFlavor { clip: id, flavor }) if id == clip && flavor == expected));
            assert_eq!(view.state.as_ref().unwrap().project.track(track).unwrap().color(), original_color);
        });
    }
}

// Private bounded startup for the new palette regression; never ambient
// preferences/library roots or a production constructor/global setting edit.
struct ColorTestDirectory(std::path::PathBuf);
impl ColorTestDirectory {
    fn new() -> Self {
        let path = crate::test_temp::unique_path("hex-track-colors");
        std::fs::create_dir(&path).expect("private unique color test directory");
        std::fs::create_dir(path.join("samples")).unwrap();
        Self(path)
    }
}
impl Drop for ColorTestDirectory {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove only owned fixture directory");
    }
}
fn color_test_window(
    cx: &mut TestAppContext,
    project: hex_project::Project,
    directory: &std::path::Path,
) -> (gpui::AnyWindowHandle, gpui::Entity<EditorView>) {
    use gpui::AppContext;
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            let service = hex_session::service::Service::new(48_000, 32, 8_000_000).unwrap();
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_browser_directory(window, cx, service, directory)
            });
            editor.update(cx, |view, cx| {
                view.state = Some(Arc::new(hex_session::service::ViewState {
                    canonical_audio_source: None,
                    comparison_audio: None,
                    project: Arc::new(project),
                    waveforms: Default::default(),
                    source_overviews: Default::default(),
                    audio_clip_waveforms: Default::default(),
                    midi_preview: Arc::default(),
                    gain_preview: Ok(Arc::default()),
                    timeline_frames: 384_000,
                    can_undo: false,
                    can_redo: false,
                    revision: 1,
                    unsaved: false,
                    document_path: None,
                }));
                assert_eq!(view.browser.directory, directory.join("samples"));
                assert!(view.audio.is_none());
                cx.notify();
            });
            editor
        })
        .unwrap();
    (handle, editor)
}

#[gpui::test]
fn global_launch_dropdown_renders_all_choices_and_restores_focus_without_project_edits(
    cx: &mut TestAppContext,
) {
    use gpui::AppContext;
    cx.update(super::super::bind_editor_keys);
    let (project, _, _, _) = audio_project();
    let before = project.clone();
    let directory = ColorTestDirectory::new();
    let (handle, editor) = color_test_window(cx, project, &directory.0);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let bounds = visual.debug_bounds("global-launch-quantization").unwrap();
    let position = bounds.center();
    visual.simulate_mouse_down(position, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert_eq!(
            menu.items.iter().map(|item| item.label).collect::<Vec<_>>(),
            [
                "none", "8 bars", "4 bars", "2 bars", "1 bar", "1/2", "1/2t", "1/4", "1/4t", "1/8",
                "1/8t", "1/16", "1/16t", "1/32"
            ]
        );
        assert_eq!(
            menu.items
                .iter()
                .filter(|item| item.checked)
                .map(|item| item.label)
                .collect::<Vec<_>>(),
            ["1 bar"]
        );
    });
    visual.simulate_keystrokes("up up up up enter");
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert_eq!(
            view.session_grid.quantization,
            hex_engine::LaunchQuantization::Immediate
        );
        assert_eq!(view.state.as_ref().unwrap().project.as_ref(), &before);
    });
    cx.update_window(handle, |_, window, cx| {
        editor.update(cx, |view, cx| {
            let generation = view.project_generation;
            view.project_generation += 1;
            view.select_context_item(
                EditorContextAction::LaunchQuantization {
                    generation,
                    quantization: hex_engine::LaunchQuantization::OneBar,
                },
                window,
                cx,
            );
            assert_eq!(
                view.session_grid.quantization,
                hex_engine::LaunchQuantization::Immediate
            );
        });
    })
    .unwrap();
}

#[gpui::test]
fn track_header_offers_eight_non_blue_swatches_and_stale_clip_action_is_ignored(
    cx: &mut TestAppContext,
) {
    let (project, track, _, clip) = audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    model
        .execute(Command::from(hex_project::TrackCommand::SetTrackColor {
            track,
            color: ElementColor::Orange,
        }))
        .unwrap();
    model
        .execute(Command::from(hex_project::ClipCommand::SetClipFlavor {
            clip,
            flavor: ClipFlavor::Rgb([7, 136, 255]),
        }))
        .unwrap();
    let project = model.project().clone();
    let directory = ColorTestDirectory::new();
    let (handle, editor) = color_test_window(cx, project, &directory.0);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector =
        Box::leak(format!("arrangement-track-header-{}", track.value()).into_boxed_str());
    let bounds = visual.debug_bounds(selector).expect("track header");
    let position = point(bounds.origin.x + px(10.0), bounds.origin.y + px(4.0));
    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(cx, |view, _| {
        let menu = view.interaction.context_menu.as_ref().expect("track menu");
        assert_eq!(
            menu.items
                .iter()
                .filter(|item| item.swatch.is_some())
                .count(),
            8
        );
        let choices: Vec<_> = menu
            .items
            .iter()
            .filter_map(|item| match item.action {
                EditorContextAction::TrackColor { color, .. } => Some(color),
                _ => None,
            })
            .collect();
        assert_eq!(choices, ElementColor::TRACK_CHOICES);
        assert!(!choices.contains(&ElementColor::Gray));
        assert!(!choices.contains(&ElementColor::Blue));
        // Color and density are independent checkmark groups in one popup.
        let checked_colors: Vec<_> = menu
            .items
            .iter()
            .filter(|item| {
                item.checked && matches!(item.action, EditorContextAction::TrackColor { .. })
            })
            .collect();
        assert_eq!(checked_colors.len(), 1);
        let checked_densities: Vec<_> = menu
            .items
            .iter()
            .filter_map(|item| {
                if let EditorContextAction::AdaptiveGrid { density, .. } = item.action {
                    item.checked.then_some(density)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            checked_densities,
            vec![view.timeline_nav.snap_grid.density()]
        );
        assert_eq!(menu.items.iter().filter(|item| item.checked).count(), 2);
        let labels: Vec<_> = menu
            .items
            .iter()
            .filter(|item| item.swatch.is_some())
            .map(|item| item.label)
            .collect();
        assert_eq!(labels, ["1", "2", "3", "4", "5", "6", "7", "8"]);
        assert_eq!(checked_colors[0].label, "2");
    });
    let swatch = visual
        .debug_bounds("context-menu-swatch-6")
        .expect("cyan swatch");
    let click = point(swatch.origin.x + px(5.0), swatch.origin.y + px(5.0));
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_track()).cloned(), Some(hex_project::TrackCommand::SetTrackColor { track: id, color: ElementColor::Cyan }) if id == track));
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.test_probes.last_enqueued_edit = None;
            view.open_clip_context_menu(position, track, clip, window, cx);
            view.open_clip_color_picker(track, clip, cx);
            let reset = view.interaction.context_menu.as_ref().unwrap().items[0]
                .action
                .clone();
            assert!(matches!(
                reset,
                EditorContextAction::ClipColor {
                    choice: ClipColorChoice::UseTrack(_),
                    ..
                }
            ));
            view.project_generation += 1;
            view.select_context_item(reset, window, cx);
            assert!(view.test_probes.last_enqueued_edit.is_none());
        })
    });
}

#[gpui::test]
fn right_click_track_inserts_below_clicked_track(cx: &mut TestAppContext) {
    let (project, source, target, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let selector = Box::leak(format!("arrangement-lane-{}", source.value()).into_boxed_str());
    let bounds = visual.debug_bounds(selector).expect("track lane");
    let position = point(
        bounds.origin.x + bounds.size.width - px(12.0),
        bounds.origin.y + px(20.0),
    );
    visual.simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    let panel = visual
        .debug_bounds("context-menu-panel")
        .expect("menu panel");
    // Insert remains the FIRST row; the generic row selector is ambiguous
    // now that the same popup also contains adaptive-density choices.
    let click = point(panel.origin.x + px(15.0), panel.origin.y + px(14.0));
    visual.simulate_mouse_down(click, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(click, MouseButton::Left, Modifiers::default());
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_track()).cloned(), Some(hex_project::TrackCommand::InsertDefaultTrackWithGain { destination: hex_project::TrackDestination { parent_group: None, before: Some(anchor) }, .. }) if anchor == target));
    });
}

#[gpui::test]
fn menu_escape_outside_click_and_enter_do_not_leak_to_editor(cx: &mut TestAppContext) {
    let (project, _, _, _) = audio_project();
    let (handle, editor) = editor_window(cx, project, Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    let open = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.open_track_context_menu(point(px(600.0), px(100.0)), None, window, cx)
            })
        });
        visual.run_until_parked();
    };
    open(&mut visual);
    visual.simulate_keystrokes("escape");
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    open(&mut visual);
    visual.simulate_mouse_down(
        point(px(5.0), px(100.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        point(px(5.0), px(100.0)),
        MouseButton::Left,
        Modifiers::default(),
    );
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert!(view.test_probes.last_enqueued_edit.is_none());
    });
    open(&mut visual);
    visual.simulate_keystrokes("down up enter");
    editor.read_with(cx, |view, _| {
        assert!(view.interaction.context_menu.is_none());
        assert!(matches!(
            (view.test_probes.last_enqueued_edit)
                .as_ref()
                .and_then(|c| c.as_track())
                .cloned(),
            Some(hex_project::TrackCommand::InsertDefaultTrackWithGain {
                destination: hex_project::TrackDestination {
                    parent_group: None,
                    before: None
                },
                ..
            })
        ));
    });
}

#[gpui::test]
fn context_rename_uses_clicked_ordinary_or_return_identity_and_real_history(
    cx: &mut TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    for return_target in [false, true] {
        let (mut visual, editor, environment, _) = fixture(cx);
        for command in [
            Command::from(hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            }),
            Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "return".into(),
            }),
        ] {
            editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(Request::Edit(command)))
            });
            pump(&editor, &mut visual);
        }
        let (first, target, return_id, original) = editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            (
                p.tracks()[0].id(),
                p.tracks()[1].id(),
                p.return_tracks()[0].id(),
                p.clone(),
            )
        });
        let first_name = Box::leak(format!("track-name-{}", first.value()).into_boxed_str());
        let first_hit = visual.debug_bounds(first_name).unwrap().center();
        visual.simulate_click(first_hit, Modifiers::default());
        visual.run_until_parked();
        let selector = if return_target {
            format!("return-track-focus-{}", return_id.value())
        } else {
            format!("arrangement-track-header-{}", target.value())
        };
        let hit = visual
            .debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap()
            .center();
        visual.simulate_mouse_down(hit, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(hit, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();
        let index = editor.read_with(&visual, |view, _| {
            assert_eq!(view.selected_track, Some(first));
            view.interaction
                .context_menu
                .as_ref()
                .expect("clicked row menu")
                .items
                .iter()
                .position(|item| item.label == "rename track · cmd+r")
                .expect("rename action for clicked row")
        });
        for _ in 0..index {
            visual.simulate_keystrokes("down");
        }
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        let input = if return_target {
            "return-name-input"
        } else {
            "track-name-input"
        };
        assert!(visual.debug_bounds(input).is_some());
        assert!(
            visual.debug_bounds("browser-search-clear").is_none(),
            "shared name mode must not acquire a search clear action"
        );
        visual.simulate_input("Lead Ω");
        visual.simulate_keystrokes("enter");
        pump(&editor, &mut visual);
        let renamed = editor.read_with(&visual, |view, _| {
            let p = &view.state.as_ref().unwrap().project;
            if return_target {
                assert_eq!(
                    p.return_tracks()
                        .iter()
                        .find(|track| track.id() == return_id)
                        .unwrap()
                        .name(),
                    "Lead Ω"
                );
                assert_eq!(p.track(target), original.track(target));
            } else {
                assert_eq!(p.track(target).unwrap().name(), "Lead Ω");
                assert_eq!(
                    p.return_tracks()
                        .iter()
                        .find(|track| track.id() == return_id),
                    original
                        .return_tracks()
                        .iter()
                        .find(|track| track.id() == return_id)
                );
            }
            assert_eq!(p.track(first), original.track(first));
            p.clone()
        });
        for (request, expected) in [(Request::Undo, &original), (Request::Redo, &renamed)] {
            editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
            pump(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                assert_eq!(&*view.state.as_ref().unwrap().project, &**expected)
            });
        }
        // The same inline controller also owns keyboard rename and Escape.
        visual.simulate_keystrokes("cmd-r");
        visual.run_until_parked();
        assert!(visual.debug_bounds(input).is_some());
        visual.simulate_input("cancelled draft");
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.state.as_ref().unwrap().project, renamed);
        });
        let path = environment.root().join("renamed.hex");
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::SaveNew(path.clone())))
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Open(path)))
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().project, renamed)
        });
    }
}

#[gpui::test]
fn context_rename_stale_revision_deleted_target_and_replaced_document_are_noops(
    cx: &mut TestAppContext,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    for return_target in [false, true] {
        for control in 0..3 {
            let (mut visual, editor, _environment, _) = fixture(cx);
            editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::AddReturnTrack {
                        name: "return".into()
                    }
                ))))
            });
            pump(&editor, &mut visual);
            let (track, return_id) = editor.read_with(&visual, |view, _| {
                let p = &view.state.as_ref().unwrap().project;
                (p.tracks()[0].id(), p.return_tracks()[0].id())
            });
            let selector = if return_target {
                format!("return-track-focus-{}", return_id.value())
            } else {
                format!("arrangement-track-header-{}", track.value())
            };
            let bounds = visual
                .debug_bounds(Box::leak(selector.into_boxed_str()))
                .unwrap();
            let hit = point(bounds.left() + px(10.0), bounds.top() + px(4.0));
            visual.simulate_mouse_down(hit, MouseButton::Right, Modifiers::default());
            visual.simulate_mouse_up(hit, MouseButton::Right, Modifiers::default());
            visual.run_until_parked();
            let answer = editor.read_with(&visual, |view, _| {
                view.interaction
                    .context_menu
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .find(|item| item.label == "rename track · cmd+r")
                    .unwrap()
                    .action
                    .clone()
            });
            let request = match control {
                0 => Request::Edit(Command::from(hex_project::TrackCommand::Gain {
                    track,
                    gain: 0.5,
                })),
                1 if return_target => Request::Edit(Command::from(
                    hex_project::TrackCommand::RemoveReturnTrack(return_id),
                )),
                1 => Request::Edit(Command::from(hex_project::TrackCommand::RemoveTrack(track))),
                _ => Request::NewWithAudioMode {
                    mode: hex_session::DocumentAudioMode::Resident,
                    reservation: None,
                },
            };
            editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
            pump(&editor, &mut visual);
            let before = editor.read_with(&visual, |view, _| {
                let state = view.state.as_ref().unwrap();
                assert!(
                    view.interaction.context_menu.is_none(),
                    "stale menu retires"
                );
                (
                    state.project.clone(),
                    state.revision,
                    state.can_undo,
                    state.can_redo,
                )
            });
            // Deliver a genuinely captured answer after its original menu/source retired.
            visual.update(|window, cx| {
                editor.update(cx, |view, cx| view.select_context_item(answer, window, cx))
            });
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                let state = view.state.as_ref().unwrap();
                assert!(!view.tracks.name.is_editing());
                assert_eq!(view.worker_requests_pending, 0);
                assert_eq!(
                    (
                        state.project.clone(),
                        state.revision,
                        state.can_undo,
                        state.can_redo
                    ),
                    before
                );
            });
        }
    }
}
fn track_menu_inserts_return_with_real_history_and_saved_routing(
    cx: &mut TestAppContext,
    mode: super::super::EditorMode,
) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, environment, _) = fixture(cx);
    editor.update(&mut visual, |view, cx| {
        view.mode = mode;
        cx.notify();
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, _| {
        view.settings
            .track_defaults
            .set_test_state(0.5, false, true)
    });
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    let track = original.tracks()[0].id();
    let prefix = if mode == super::super::EditorMode::Arrangement {
        "arrangement-track-header"
    } else {
        "session-track"
    };
    let header = visual
        .debug_bounds(Box::leak(
            format!("{prefix}-{}", track.value()).into_boxed_str(),
        ))
        .unwrap();
    visual.simulate_mouse_down(header.center(), MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(header.center(), MouseButton::Right, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert_eq!(menu.items[0].label, "insert track");
        assert_eq!(menu.items[1].label, "insert return track");
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .return_tracks()
                .is_empty()
        );
    });
    visual.simulate_keystrokes("down enter");
    editor.update(&mut visual, |view, _| {
        view.settings
            .track_defaults
            .set_test_state(0.25, false, true)
    });
    pump(&editor, &mut visual);
    let inserted = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert_eq!(p.tracks(), original.tracks());
        assert_eq!(p.return_tracks().len(), 1);
        assert_eq!(p.return_tracks()[0].name(), "return 1");
        assert_eq!(p.return_tracks()[0].gain(), 0.5);
        assert!(p.return_tracks()[0].devices().is_empty());
        assert!(view.interaction.context_menu.is_none());
        p.clone()
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let mut expected = original.snapshot();
        expected.next_id = inserted.snapshot().next_id;
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), expected);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, inserted)
    });
    let path = environment.root().join("return-menu.hex");
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(path.clone())))
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Open(path)))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project, inserted)
    });
}

#[gpui::test]
fn track_menu_return_arrangement(cx: &mut TestAppContext) {
    track_menu_inserts_return_with_real_history_and_saved_routing(
        cx,
        super::super::EditorMode::Arrangement,
    );
}

#[gpui::test]
fn track_menu_return_session(cx: &mut TestAppContext) {
    track_menu_inserts_return_with_real_history_and_saved_routing(
        cx,
        super::super::EditorMode::Session,
    );
}
#[gpui::test]
fn return_menu_refuses_unavailable_defaults_without_an_edit(cx: &mut TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::fixture;
    for loading in [true, false] {
        let (mut visual, editor, _environment, _) = fixture(cx);
        visual.run_until_parked();
        editor.update(&mut visual, |view, _| {
            view.settings
                .track_defaults
                .set_test_state(0.5, loading, false)
        });
        let before = editor.read_with(&visual, |view, _| {
            view.state.as_ref().unwrap().project.clone()
        });
        let action = visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.open_track_context_menu(point(px(600.0), px(100.0)), None, window, cx);
                view.interaction
                    .context_menu
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .find(|item| item.label == "insert return track")
                    .unwrap()
                    .action
                    .clone()
            })
        });
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
        });
        editor.read_with(&visual, |view, _| {
            assert!(view.error.as_deref().unwrap().contains(if loading {
                "loading"
            } else {
                "open settings"
            }));
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.state.as_ref().unwrap().project, before);
        });
    }
}

#[gpui::test]
fn return_insertion_refuses_stale_menu_and_capacity_consumed_after_open(cx: &mut TestAppContext) {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    let (mut visual, editor, _environment, _) = fixture(cx);
    // Capture from a real current menu, then change document generation.
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(600.0), px(100.0)), None, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "insert return track")
                .unwrap()
                .action
                .clone()
        })
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::NewWithAudioMode {
            mode: hex_session::DocumentAudioMode::Resident,
            reservation: None,
        }))
    });
    pump(&editor, &mut visual);
    let original = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(action, window, cx);
            assert_eq!(view.worker_requests_pending, 0);
            assert_eq!(view.state.as_ref().unwrap().project, original);
        })
    });
    for index in 0..hex_project::MAX_RETURN_TRACKS - 1 {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::AddReturnTrack {
                    name: format!("return {index}")
                }
            ))))
        });
        pump(&editor, &mut visual);
    }
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(600.0), px(100.0)), None, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "insert return track")
                .unwrap()
                .action
                .clone()
        })
    });
    // The last slot is consumed while this menu's generation stays current.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddReturnTrack {
                name: "last slot".into()
            }
        ))))
    });
    pump(&editor, &mut visual);
    let full = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(action, window, cx);
            assert_eq!(view.error.as_deref(), Some("return track limit reached"));
            assert_eq!(view.worker_requests_pending, 0);
            assert!(view.interaction.context_menu.is_none());
            assert_eq!(view.state.as_ref().unwrap().project, full);
        })
    });
}
#[gpui::test]
fn alias_menu_applies_local_settings_and_refuses_captured_stale_action(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::{click, fixture, pump};
    let (_files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    click(&mut visual, originals[0], false);
    visual.simulate_keystrokes("cmd-d");
    pump(&editor, &mut visual);
    let (track, alias) = editor.read_with(&visual, |view, _| {
        (view.selected_track.unwrap(), view.selected_clip.unwrap())
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::ClipCommand::SetClipFades {
                clip: alias,
                fade_in: 120,
                fade_out: 240
            }
        ))))
    });
    pump(&editor, &mut visual);
    let placements = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0]
            .clips()
            .iter()
            .map(|c| (c.id(), c.start(), c.duration()))
            .collect::<Vec<_>>()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(600.0), px(100.0)), track, alias, window, cx)
        })
    });
    visual.run_until_parked();
    let apply = editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        for label in [
            "duplicate · d",
            "create instance · cmd+d",
            "make unique · shift+i",
            "apply settings to instances",
        ] {
            assert!(menu.items.iter().any(|item| item.label == label));
        }
        menu.items
            .iter()
            .find(|item| item.label == "apply settings to instances")
            .unwrap()
            .action
            .clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(apply, window, cx))
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let p = &view.state.as_ref().unwrap().project;
        assert_eq!(
            p.clip(originals[0]).unwrap().retained_fade(),
            p.clip(alias).unwrap().retained_fade()
        );
        assert_eq!(
            p.tracks()[0]
                .clips()
                .iter()
                .map(|c| (c.id(), c.start(), c.duration()))
                .collect::<Vec<_>>(),
            placements
        );
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(600.0), px(100.0)), track, alias, window, cx)
        })
    });
    let stale = editor.read_with(&visual, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|item| item.label == "make unique · shift+i")
            .unwrap()
            .action
            .clone()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::RenameTrack {
                track,
                name: "later".into()
            }
        ))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |view, _| {
        (
            view.state.as_ref().unwrap().revision,
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(stale, window, cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(
            (
                view.state.as_ref().unwrap().revision,
                view.state.as_ref().unwrap().project.clone()
            ),
            before
        );
    });
}

fn write_mono_wav(path: &std::path::Path, rate: u32, samples: &[i16]) {
    let data_bytes = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, wav).unwrap();
}

fn wait_audio_import_ready(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(&*visual, |view, _| !view.settings.audio_import.is_loading()) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "audio import settings timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[gpui::test]
fn remove_silence_context_menu_processes_multi_clip_selection_and_undoes(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    let (files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let rate = 48_000_u32;
    let ms = |n: usize| (rate as usize * n) / 1000;

    let silent_path = files.root().join("silent.wav");
    write_mono_wav(&silent_path, rate, &vec![0_i16; ms(500)]);

    let mut gapped_samples = Vec::new();
    gapped_samples.extend(vec![12_000_i16; ms(200)]);
    gapped_samples.extend(vec![0_i16; ms(300)]);
    gapped_samples.extend(vec![12_000_i16; ms(200)]);
    let gapped_path = files.root().join("gapped.wav");
    write_mono_wav(&gapped_path, rate, &gapped_samples);

    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    wait_audio_import_ready(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::ImportToTrack {
            path: silent_path.clone(),
            track,
            start: 400_000,
        }));
        assert!(view.enqueue(Request::ImportToTrack {
            path: gapped_path.clone(),
            track,
            start: 500_000,
        }));
    });
    pump(&editor, &mut visual);

    let (silent_clip, gapped_clip) = editor.read_with(&visual, |view, _| {
        let clips = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .clips();
        let silent = clips.iter().find(|c| c.start() == 400_000).unwrap().id();
        let gapped = clips.iter().find(|c| c.start() == 500_000).unwrap().id();
        (silent, gapped)
    });

    // Multi-select the silent clip and gapped clip, leaving `originals` unselected.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_clip_header(track, silent_clip, Modifiers::default(), window, cx);
            view.select_clip_header(
                track,
                gapped_clip,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();

    // Verify "remove silence" appears on both the clip context menu and the track context menu.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(400.0), px(120.0)), track, gapped_clip, window, cx)
        })
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(menu.items.iter().any(|item| item.label == "remove silence"));
    });

    let track_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(120.0), px(120.0)), Some(track), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .expect("track context menu must offer remove silence for selected audio clips")
                .action
                .clone()
        })
    });

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(track_action, window, cx)
        })
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(
            view.status.contains("removed silence"),
            "unexpected status: {}",
            view.status
        );
        let project = &view.state.as_ref().unwrap().project;
        // Silent clip was removed completely.
        assert!(project.clip(silent_clip).is_none());
        // Gapped clip was split into 2 audible clips within [500_000, 500_000 + 700ms).
        let gapped_parts: Vec<_> = project
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 500_000)
            .collect();
        assert_eq!(gapped_parts.len(), 2);
        // Unselected original clips remain untouched.
        for original in &originals {
            assert!(project.clip(*original).is_some());
        }
    });

    // Single undo restores both the removed silent clip and the unsplit gapped clip.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert!(project.clip(silent_clip).is_some());
        let restored_gapped = project.clip(gapped_clip).unwrap();
        assert_eq!(restored_gapped.start(), 500_000);
        assert_eq!(restored_gapped.duration(), ms(700) as u64);
    });
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().revision);
    for apply in [false, true] {
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.select_clip_header(track, gapped_clip, Modifiers::default(), window, cx);
                v.open_track_context_menu(point(px(120.), px(120.)), Some(track), window, cx);
                let action = v
                    .interaction
                    .context_menu
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .find(|item| item.label == "preview silence removal…")
                    .unwrap()
                    .action
                    .clone();
                v.select_context_item(action, window, cx);
            })
        });
        visual.run_until_parked();
        for selector in ["lead-plus", "trail-plus", "fade-plus"] {
            let at = visual
                .debug_bounds(selector)
                .expect("preview control")
                .center();
            visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        }
        let deadline = crate::test_wait::hang_deadline();
        loop {
            editor.update(&mut visual, |v, cx| {
                v.tick(cx);
                cx.notify();
            });
            visual.run_until_parked();
            if visual.debug_bounds("silence-apply").is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no preview");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.state.as_ref().unwrap().revision, before)
        });
        if !apply {
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
            assert!(visual.debug_bounds("silence-preview").is_none());
        } else {
            let at = visual.debug_bounds("silence-apply").unwrap().center();
            visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
            pump(&editor, &mut visual);
            editor.read_with(&visual, |v, _| {
                let project = &v.state.as_ref().unwrap().project;
                let parts: Vec<_> = project
                    .track(track)
                    .unwrap()
                    .clips()
                    .iter()
                    .filter(|c| c.start() >= 500_000)
                    .collect();
                assert_eq!(parts.len(), 2);
                assert_eq!(parts[0].duration(), ms(245) as u64);
                assert_eq!(parts[1].start(), 500_000 + ms(485) as u64);
                assert_eq!(
                    parts[0]
                        .visible_corner_fade(project.tempo_map())
                        .unwrap()
                        .fade_out(),
                    ms(6) as u64
                );
            });
        }
    }
}

#[gpui::test]
fn remove_silence_refuses_stale_context_menu_action_and_omits_midi_clips(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    let (_files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let track = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    let stale_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(
                point(px(400.0), px(120.0)),
                track,
                originals[0],
                window,
                cx,
            );
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .unwrap()
                .action
                .clone()
        })
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::RenameTrack {
                track,
                name: "renamed".into(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |view, _| {
        (
            view.state.as_ref().unwrap().revision,
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(stale_action, window, cx)
        })
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(
            (
                view.state.as_ref().unwrap().revision,
                view.state.as_ref().unwrap().project.clone()
            ),
            before
        );
    });

    // MIDI clip context menu must NOT offer "remove silence".
    let (midi_project, midi_track, _, midi_clip) = super::super::clip_drag_ui_test::midi_project();
    let preview = Arc::new(
        hex_engine::compile::project_with_midi_preview(&midi_project, &Default::default())
            .expect("midi preview")
            .1,
    );
    let (midi_handle, midi_editor) = editor_window(cx, midi_project, preview);
    let mut midi_visual = VisualTestContext::from_window(midi_handle, cx);
    midi_visual.run_until_parked();
    midi_visual.update(|window, cx| {
        midi_editor.update(cx, |view, cx| {
            view.open_clip_context_menu(
                point(px(300.0), px(100.0)),
                midi_track,
                midi_clip,
                window,
                cx,
            );
        })
    });
    midi_editor.read_with(&midi_visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(!menu.items.iter().any(|item| item.label == "remove silence"));
    });
}

#[gpui::test]
fn remove_silence_processes_multitrack_shift_selection_time_selection_and_tuned_settings(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    let (files, handle, editor, _originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let rate = 48_000_u32;
    let ms = |n: usize| (rate as usize * n) / 1000;

    // Add a second track so we can exercise multi-track clip & time selections.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "track 2".into(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (t1, t2) = editor.read_with(&visual, |view, _| {
        let tracks = view.state.as_ref().unwrap().project.tracks();
        (tracks[0].id(), tracks[1].id())
    });

    // Build fixtures:
    // - silent_t1: 500ms digital silence on t1 at 400_000
    // - gapped_t2: 200ms loud + 300ms silence + 200ms loud on t2 at 400_000
    // - partial_t1: 300ms silence + 200ms loud + 300ms silence + 200ms loud + 200ms silence (1200ms) at 700_000
    // - noisy_t2: 200ms loud (-6 dBFS) + 250ms quiet (-30 dBFS) + 200ms loud (-6 dBFS) at 700_000
    let silent_path = files.root().join("mt_silent.wav");
    write_mono_wav(&silent_path, rate, &vec![0_i16; ms(500)]);

    let mut gapped = Vec::new();
    gapped.extend(vec![12_000_i16; ms(200)]);
    gapped.extend(vec![0_i16; ms(300)]);
    gapped.extend(vec![12_000_i16; ms(200)]);
    let gapped_path = files.root().join("mt_gapped.wav");
    write_mono_wav(&gapped_path, rate, &gapped);

    let mut partial = Vec::new();
    partial.extend(vec![0_i16; ms(300)]);
    partial.extend(vec![12_000_i16; ms(200)]);
    partial.extend(vec![0_i16; ms(300)]);
    partial.extend(vec![12_000_i16; ms(200)]);
    partial.extend(vec![0_i16; ms(200)]);
    let partial_path = files.root().join("mt_partial.wav");
    write_mono_wav(&partial_path, rate, &partial);

    let loud_amp = (10.0_f32.powf(-6.0 / 20.0) * 32_767.0) as i16;
    let quiet_amp = (10.0_f32.powf(-30.0 / 20.0) * 32_767.0) as i16;
    let mut noisy = Vec::new();
    noisy.extend(vec![loud_amp; ms(200)]);
    noisy.extend(vec![quiet_amp; ms(250)]);
    noisy.extend(vec![loud_amp; ms(200)]);
    let noisy_path = files.root().join("mt_noisy.wav");
    write_mono_wav(&noisy_path, rate, &noisy);

    wait_audio_import_ready(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::ImportToTrack {
            path: silent_path.clone(),
            track: t1,
            start: 400_000,
        }));
        assert!(view.enqueue(Request::ImportToTrack {
            path: gapped_path.clone(),
            track: t2,
            start: 400_000,
        }));
        assert!(view.enqueue(Request::ImportToTrack {
            path: partial_path.clone(),
            track: t1,
            start: 700_000,
        }));
        assert!(view.enqueue(Request::ImportToTrack {
            path: noisy_path.clone(),
            track: t2,
            start: 700_000,
        }));
    });
    pump(&editor, &mut visual);

    let (silent_t1, gapped_t2, partial_t1, noisy_t2) = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        let find = |track, start| {
            p.track(track)
                .unwrap()
                .clips()
                .iter()
                .find(|c| c.start() == start)
                .unwrap()
                .id()
        };
        (
            find(t1, 400_000),
            find(t2, 400_000),
            find(t1, 700_000),
            find(t2, 700_000),
        )
    });

    // 1. Multi-track clip selection via Shift+click across t1 and t2, then remove silence.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_clip_header(t1, silent_t1, Modifiers::default(), window, cx);
            view.select_clip_header(
                t2,
                gapped_t2,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                },
                window,
                cx,
            );
        })
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let ids = view.selected_clip_ids();
        assert!(ids.contains(&silent_t1));
        assert!(ids.contains(&gapped_t2));
        assert!(!ids.contains(&partial_t1));
    });

    let multitrack_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(400.0), px(120.0)), t2, gapped_t2, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .expect("clip menu must offer remove silence for multi-track selection")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(multitrack_action, window, cx)
        })
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.clip(silent_t1).is_none());
        let gapped_parts: Vec<_> = p
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 400_000 && c.start() < 600_000)
            .collect();
        assert_eq!(gapped_parts.len(), 2);
        // Unselected clips at 700_000 remain untouched.
        assert_eq!(p.clip(partial_t1).unwrap().duration(), ms(1200) as u64);
    });

    // Undo restores both tracks atomically.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.clip(silent_t1).is_some());
        assert_eq!(p.clip(gapped_t2).unwrap().duration(), ms(700) as u64);
    });

    // 2. Time selection across [700_000 + 400ms, 700_000 + 900ms) on t1 only cuts the inner silence
    //    and preserves the outer 0..300ms and 1000..1200ms silent ends!
    let range_start = 700_000 + ms(400) as u64;
    let range_end = 700_000 + ms(900) as u64;
    editor.update(&mut visual, |view, cx| {
        view.selected_clip = None;
        view.interaction.time_selection_project_scope = false;
        view.interaction.time_selection = Some(super::super::time_selection::TimeSelection {
            anchor_track: Some(t1),
            end_track: Some(t1),
            anchor_frame: range_start,
            end_frame: range_end,
        });
        cx.notify();
    });
    visual.run_until_parked();

    // Right-clicking on the overlapping clip must preserve the completed time selection
    // and offer remove silence scoped to that time range.
    let range_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(400.0), px(120.0)), t1, partial_t1, window, cx);
            assert!(
                view.normalized_time_selection().is_some(),
                "opening context menu must preserve completed time selection"
            );
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .expect("clip menu must offer remove silence for active time selection")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(range_action, window, cx)
        })
    });
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let p = &view.state.as_ref().unwrap().project;
        let parts: Vec<_> = p
            .track(t1)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 700_000)
            .collect();
        assert_eq!(parts.len(), 2);
        // Leading silence [0..300ms) outside the time range is preserved.
        assert_eq!(parts[0].start(), 700_000);
        // Trailing silence [1000..1200ms) outside the time range is preserved.
        assert_eq!(
            parts[1].start() + parts[1].duration(),
            700_000 + ms(1200) as u64
        );
    });

    // 3. Settings panel tuning: default -60 dBFS leaves the -30 dBFS gap in noisy_t2 intact,
    //    while tuning threshold to -20 dBFS cuts it cleanly.
    editor.update(&mut visual, |view, cx| {
        view.interaction.time_selection = None;
        cx.notify();
    });
    let default_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(400.0), px(120.0)), t2, noisy_t2, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .unwrap()
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(default_action, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert_eq!(p.clip(noisy_t2).unwrap().duration(), ms(650) as u64);
    });

    // Tune silence threshold to -20 dBFS via silence_removal settings.
    let wait_silence_settings = |visual: &mut VisualTestContext| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.read_with(&*visual, |view, _| view.settings.silence_removal.is_ready()) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "silence removal settings timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    };
    wait_silence_settings(&mut visual);
    editor.update(&mut visual, |view, cx| {
        let custom = hex_preferences::SilenceRemovalPreferences::new(-20.0, 150, 10, 40).unwrap();
        view.save_silence_removal(custom, cx);
    });
    wait_silence_settings(&mut visual);

    let tuned_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_clip_context_menu(point(px(400.0), px(120.0)), t2, noisy_t2, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "remove silence")
                .unwrap()
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(tuned_action, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let p = &view.state.as_ref().unwrap().project;
        let parts: Vec<_> = p
            .track(t2)
            .unwrap()
            .clips()
            .iter()
            .filter(|c| c.start() >= 700_000)
            .collect();
        assert_eq!(
            parts.len(),
            2,
            "tuned -20 dBFS threshold must split the -30 dBFS gap"
        );
    });
}

#[gpui::test]
fn track_header_clear_muted_clips_removes_muted_clips_with_undo_and_omits_when_none(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    use hex_project::{BeatTime, ClipCommand, MidiCommand, TrackCommand};

    let (_files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let t1 = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });

    // Right-clicking the track header when all clips are active must omit "clear muted clips".
    let header_selector =
        Box::leak(format!("arrangement-track-header-{}", t1.value()).into_boxed_str());
    let header_bounds = visual
        .debug_bounds(header_selector)
        .expect("arrangement track header");
    visual.simulate_mouse_down(
        header_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        header_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(
            !menu
                .items
                .iter()
                .any(|item| item.label == "clear muted clips")
        );
    });
    visual.simulate_keystrokes("escape");

    // Add a second track with a muted MIDI clip, a muted MIDI clip on t1, and a muted Session cell on t1.
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(TrackCommand::AddTrack {
                name: "t2".into(),
            })))
        );
        assert!(
            view.enqueue(Request::Edit(Command::from(ClipCommand::AddScene {
                name: "s1".into(),
            })))
        );
    });
    pump(&editor, &mut visual);
    let (t2, scene) = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        (p.tracks()[1].id(), p.scenes()[0].id())
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
                track: t1,
                start: BeatTime::from_quarters(32).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            })))
        );
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
                track: t2,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            })))
        );
        assert!(view.enqueue(Request::Edit(Command::from(
            ClipCommand::CreateSessionMidiClip {
                track: t1,
                scene,
                name: "cell".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (t1_midi, t2_midi, session_clip) = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        let t1_midi = p.track(t1).unwrap().midi_clips()[0].id();
        let t2_midi = p.track(t2).unwrap().midi_clips()[0].id();
        let session_clip = match p.session_cell(t1, scene).unwrap() {
            hex_project::SessionCellContent::Midi(clip) => clip.id(),
            _ => panic!("expected session midi clip"),
        };
        (t1_midi, t2_midi, session_clip)
    });

    // Mute originals[0], t1_midi, t2_midi, and the session cell; leave originals[1] & originals[2] active.
    for clip in [originals[0], t1_midi, t2_midi, session_clip] {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(Request::Edit(Command::from(ClipCommand::SetClipActive {
                    clip,
                    active: false,
                })))
            );
        });
    }
    pump(&editor, &mut visual);

    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });

    // Right-click track 1's header via real pointer event and invoke "clear muted clips".
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Arrangement;
        view.selected_clip = None;
        view.tracks
            .scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    let header_bounds = visual
        .debug_bounds(header_selector)
        .expect("arrangement track header");
    visual.simulate_mouse_down(
        header_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        header_bounds.center(),
        MouseButton::Right,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let clear_action = editor.read_with(&visual, |view, _| {
        view.interaction
            .context_menu
            .as_ref()
            .expect("track header menu")
            .items
            .iter()
            .find(|item| item.label == "clear muted clips")
            .expect("track header menu must offer clear muted clips")
            .action
            .clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(clear_action, window, cx)
        })
    });
    pump(&editor, &mut visual);

    let after = editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.clip(originals[0]).is_none());
        assert!(p.midi_clip(t1_midi).is_none());
        assert!(p.clip(originals[1]).is_some());
        assert!(p.clip(originals[2]).is_some());
        assert!(p.midi_clip(t2_midi).is_some());
        assert!(p.session_cell(t1, scene).is_some());
        p.snapshot()
    });

    // Opening track 1's menu again omits "clear muted clips" because none remain.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t1, window, cx)
        })
    });
    editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(
            !menu
                .items
                .iter()
                .any(|item| item.label == "clear muted clips")
        );
    });
    visual.simulate_keystrokes("escape");

    // Single undo restores both removed clips; redo re-applies cleanly.
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after);
    });
}

#[gpui::test]
fn track_header_clear_muted_clips_supports_session_mode_group_and_multi_selection(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    use hex_project::{BeatTime, ClipCommand, MidiCommand, TrackCommand, TrackSelectionIds};

    let (_files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(TrackCommand::AddTrack {
                name: "t2".into(),
            })))
        );
        assert!(
            view.enqueue(Request::Edit(Command::from(ClipCommand::AddScene {
                name: "s1".into(),
            })))
        );
    });
    pump(&editor, &mut visual);
    let (t1, t2, scene) = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        (p.tracks()[0].id(), p.tracks()[1].id(), p.scenes()[0].id())
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
                track: t2,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            })))
        );
        assert!(view.enqueue(Request::Edit(Command::from(
            ClipCommand::CreateSessionMidiClip {
                track: t1,
                scene,
                name: "s-cell".into(),
                source_length: BeatTime::from_quarters(4).unwrap(),
            }
        ))));
    });
    pump(&editor, &mut visual);
    let (t2_midi, session_clip) = editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        let t2_midi = p.track(t2).unwrap().midi_clips()[0].id();
        let session_clip = match p.session_cell(t1, scene).unwrap() {
            hex_project::SessionCellContent::Midi(clip) => clip.id(),
            _ => panic!("session midi"),
        };
        (t2_midi, session_clip)
    });
    for clip in [originals[0], t2_midi, session_clip] {
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(Request::Edit(Command::from(ClipCommand::SetClipActive {
                    clip,
                    active: false,
                })))
            );
        });
    }
    pump(&editor, &mut visual);

    // Session mode: track header context menu clears muted Session clip without touching Arrangement clips.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Session;
        cx.notify();
    });
    visual.run_until_parked();
    let session_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t1, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "clear muted clips")
                .expect("session track header offers clear muted clips")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(session_action, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.session_cell(t1, scene).is_none());
        assert!(p.clip(originals[0]).is_some());
        assert!(p.midi_clip(t2_midi).is_some());
    });

    // Switch back to Arrangement, group both tracks, and clear muted clips via the group track header.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Arrangement;
        assert!(
            view.enqueue(Request::Edit(Command::from(TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[t1, t2]).unwrap(),
                name: "bus".into(),
            })))
        );
        cx.notify();
    });
    pump(&editor, &mut visual);
    let group = editor.read_with(&visual, |view, _| {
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
    let group_action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), group, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "clear muted clips")
                .expect("group track header offers clear muted clips")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(group_action, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let p = &view.state.as_ref().unwrap().project;
        assert!(p.clip(originals[0]).is_none());
        assert!(p.midi_clip(t2_midi).is_none());
        assert!(p.clip(originals[1]).is_some());
        assert!(p.clip(originals[2]).is_some());
    });
}

#[gpui::test]
fn track_header_clear_muted_clips_refuses_stale_and_mode_mismatched_actions(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    use hex_project::{ClipCommand, TrackCommand};

    let (_files, handle, editor, originals) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let t1 = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.tracks()[0].id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue(Request::Edit(Command::from(ClipCommand::SetClipActive {
                clip: originals[0],
                active: false,
            })))
        );
    });
    pump(&editor, &mut visual);

    let captured = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t1, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "clear muted clips")
                .unwrap()
                .action
                .clone()
        })
    });

    // Switching to Session mode refuses an Arrangement-scoped clear action.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Session;
        cx.notify();
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(captured.clone(), window, cx)
        })
    });
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .clip(originals[0])
                .is_some()
        );
    });

    // Advancing project revision refuses the stale captured action even back in Arrangement mode.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Arrangement;
        assert!(
            view.enqueue(Request::Edit(Command::from(TrackCommand::RenameTrack {
                track: t1,
                name: "renamed".into(),
            })))
        );
        cx.notify();
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |view, _| {
        (
            view.state.as_ref().unwrap().revision,
            view.state.as_ref().unwrap().project.clone(),
        )
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(captured, window, cx)
        })
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.worker_requests_pending, 0);
        assert_eq!(
            (
                view.state.as_ref().unwrap().revision,
                view.state.as_ref().unwrap().project.clone()
            ),
            before
        );
    });
}

#[gpui::test]
fn group_context_menu_applies_group_color_to_descendant_tracks_with_single_undo(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::pump;
    use super::super::track_reorder_ui_test::live_tracks;
    use hex_project::{TrackCommand, TrackSelectionIds};

    let (mut visual, editor, ids) = live_tracks(cx, 4, false);
    pump(&editor, &mut visual);
    let [t1, t2, t3, outside] = [ids[0], ids[1], ids[2], ids[3]];
    let apply = |visual: &mut VisualTestContext, command: TrackCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, visual);
    };

    for (track, color) in [
        (t1, ElementColor::Red),
        (t2, ElementColor::Amber),
        (t3, ElementColor::Green),
        (outside, ElementColor::Violet),
    ] {
        apply(&mut visual, TrackCommand::SetTrackColor { track, color });
    }
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t1, t2]).unwrap(),
            name: "inner".into(),
        },
    );
    let inner = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::SetTrackColor {
            track: inner,
            color: ElementColor::Rose,
        },
    );
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[inner, t3]).unwrap(),
            name: "outer".into(),
        },
    );
    let outer = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.id() != inner)
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::SetTrackColor {
            track: outer,
            color: ElementColor::Cyan,
        },
    );

    // Ordinary tracks do not offer the group-color action.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), outside, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(
                !menu
                    .items
                    .iter()
                    .any(|item| item.label == "apply group color to tracks")
            );
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(outside), window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(
                !menu
                    .items
                    .iter()
                    .any(|item| item.label == "apply group color to tracks")
            );
        })
    });

    // Session header menu on the group offers the action with the group's color swatch.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Session;
        cx.notify();
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let expected_swatch = crate::theme::element_colors(
                crate::theme::ActiveTheme::get(cx),
                ElementColor::Cyan,
            )
            .accent;
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), outer, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            let item = menu
                .items
                .iter()
                .find(|item| item.label == "apply group color to tracks")
                .expect("session group menu offers apply group color to tracks");
            assert_eq!(item.swatch, Some(expected_swatch));
        })
    });

    // Arrangement track context menu on the group applies the color atomically.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Arrangement;
        cx.notify();
    });
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(outer), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "apply group color to tracks")
                .expect("arrangement group menu offers apply group color to tracks")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
    });
    pump(&editor, &mut visual);
    let after = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        for id in [outer, inner, t1, t2, t3] {
            assert_eq!(project.track(id).unwrap().color(), ElementColor::Cyan);
        }
        assert_eq!(
            project.track(outside).unwrap().color(),
            ElementColor::Violet
        );
        project.snapshot()
    });

    // Single Undo restores all previous colors; Redo reapplies them.
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after);
    });
}

#[gpui::test]
fn stale_apply_group_color_action_is_refused_after_revision_change(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::pump;
    use super::super::track_reorder_ui_test::live_tracks;
    use hex_project::{TrackCommand, TrackSelectionIds};

    let (mut visual, editor, ids) = live_tracks(cx, 2, false);
    pump(&editor, &mut visual);
    let [t1, t2] = [ids[0], ids[1]];
    let apply = |visual: &mut VisualTestContext, command: TrackCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, visual);
    };
    apply(
        &mut visual,
        TrackCommand::SetTrackColor {
            track: t1,
            color: ElementColor::Red,
        },
    );
    apply(
        &mut visual,
        TrackCommand::SetTrackColor {
            track: t2,
            color: ElementColor::Green,
        },
    );
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t1, t2]).unwrap(),
            name: "group".into(),
        },
    );
    let group = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    let action = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(group), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "apply group color to tracks")
                .unwrap()
                .action
                .clone()
        })
    });
    apply(
        &mut visual,
        TrackCommand::SetTrackColor {
            track: group,
            color: ElementColor::Cyan,
        },
    );
    let before = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| view.select_context_item(action, window, cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(view.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn move_tracks_to_group_menu_lists_all_groups_and_moves_multi_selection_with_single_undo(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::pump;
    use super::super::track_reorder_ui_test::live_tracks;
    use hex_project::{TrackCommand, TrackSelectionIds};

    let (mut visual, editor, ids) = live_tracks(cx, 5, false);
    // Keep all 8 rows (5 tracks + 3 group tracks) visible in the arrangement viewport.
    visual.simulate_resize(gpui::size(px(1320.0), px(960.0)));
    pump(&editor, &mut visual);
    let [t1, t2, t3, t4, t5] = [ids[0], ids[1], ids[2], ids[3], ids[4]];
    let apply = |visual: &mut VisualTestContext, command: TrackCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, visual);
    };

    // Without group tracks, "move to group…" is omitted from the track header menu.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t4, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(!menu.items.iter().any(|item| item.label == "move to group…"));
            view.dismiss_context_menu(window, cx);
        });
    });

    for (track, color) in [
        (t1, ElementColor::Red),
        (t2, ElementColor::Amber),
        (t3, ElementColor::Cyan),
        (t4, ElementColor::Green),
        (t5, ElementColor::Violet),
    ] {
        apply(&mut visual, TrackCommand::SetTrackColor { track, color });
    }
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t2]).unwrap(),
            name: "Perc".into(),
        },
    );
    let perc = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Perc")
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t1, perc]).unwrap(),
            name: "Drums".into(),
        },
    );
    let drums = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Drums")
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t3]).unwrap(),
            name: "Synths".into(),
        },
    );
    let synths = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Synths")
            .unwrap()
            .id()
    });

    // Multi-select t4 and t5, right-click t4's track header, and open "move to group…".
    editor.update(&mut visual, |view, cx| {
        view.tracks.selection.replace(&[t4, t5]);
        view.selected_track = Some(t4);
        cx.notify();
    });
    visual.run_until_parked();
    let header_selector =
        Box::leak(format!("arrangement-track-header-{}", t4.value()).into_boxed_str());
    let header = visual
        .debug_bounds(header_selector)
        .expect("t4 track header");
    let right_click = point(header.origin.x + px(10.0), header.origin.y + px(4.0));
    visual.simulate_mouse_down(right_click, MouseButton::Right, Modifiers::default());
    visual.simulate_mouse_up(right_click, MouseButton::Right, Modifiers::default());
    visual.run_until_parked();

    let open_action = editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().expect("track menu");
        menu.items
            .iter()
            .find(|item| item.label == "move to group…")
            .expect("move to group item")
            .action
            .clone()
    });
    let before_move = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });

    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(open_action, window, cx)
        })
    });
    visual.run_until_parked();

    // Group picker lists all groups in preorder with indentation, preserved casing, and swatches.
    let move_to_perc = editor.read_with(&visual, |view, cx| {
        let active_theme = crate::theme::ActiveTheme::get(cx);
        let menu = view
            .interaction
            .context_menu
            .as_ref()
            .expect("group picker");
        let rendered: Vec<String> = menu
            .items
            .iter()
            .map(|item| crate::theme::text(context_item_label(item).as_ref()).to_string())
            .collect();
        assert_eq!(rendered, vec!["Drums", "  Perc", "Synths"]);
        assert_eq!(menu.selected, 0);
        assert!(menu.items.iter().all(dispatch::context_item_enabled));
        assert!(menu.items.iter().all(|item| !item.checked));
        assert_eq!(
            menu.items
                .iter()
                .map(|item| item.swatch)
                .collect::<Vec<_>>(),
            vec![
                Some(crate::theme::element_colors(active_theme, ElementColor::Red).accent),
                Some(crate::theme::element_colors(active_theme, ElementColor::Amber).accent),
                Some(crate::theme::element_colors(active_theme, ElementColor::Cyan).accent),
            ]
        );
        menu.items[1].action.clone()
    });

    // Moving [t4, t5] into Perc reparents both tracks in canonical order in one undo step.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(move_to_perc, window, cx)
        })
    });
    pump(&editor, &mut visual);
    let after_move = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.track(t4).unwrap().parent_group(), Some(perc));
        assert_eq!(project.track(t5).unwrap().parent_group(), Some(perc));
        assert_eq!(
            project.tracks().iter().map(|t| t.id()).collect::<Vec<_>>(),
            vec![drums, t1, perc, t2, t4, t5, synths, t3]
        );
        project.snapshot()
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), before_move);
    });
    editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Redo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after_move);
    });

    // Right-clicking an unselected track targets only that track rather than the selection.
    editor.update(&mut visual, |view, cx| {
        view.tracks.selection.replace(&[t4]);
        view.selected_track = Some(t4);
        cx.notify();
    });
    let open_unselected = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t3, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "move to group…")
                .expect("unselected t3 move to group")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(open_unselected, window, cx)
        })
    });
    visual.run_until_parked();
    let move_t3_to_drums = editor.read_with(&visual, |view, _| {
        let menu = view.interaction.context_menu.as_ref().expect("t3 picker");
        assert!(dispatch::context_item_enabled(&menu.items[0]));
        assert!(dispatch::context_item_enabled(&menu.items[1]));
        assert!(!dispatch::context_item_enabled(&menu.items[2]));
        assert!(menu.items[2].checked);
        menu.items[0].action.clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(move_t3_to_drums, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.track(t3).unwrap().parent_group(), Some(drums));
        assert_eq!(project.track(t4).unwrap().parent_group(), Some(perc));
    });

    // In Session mode with auto-color enabled, Perc shows as checked+disabled and moving to Synths adopts Cyan.
    editor.update(&mut visual, |view, cx| {
        view.mode = super::super::EditorMode::Session;
        view.service.set_auto_color_group_tracks(true);
        view.tracks.selection.replace(&[t4, t5]);
        view.selected_track = Some(t4);
        cx.notify();
    });
    visual.run_until_parked();
    let open_session = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_color_context_menu(point(px(100.0), px(100.0)), t5, window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "move to group…")
                .expect("session track menu offers move to group")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(open_session, window, cx)
        })
    });
    visual.run_until_parked();
    let move_to_synths = editor.read_with(&visual, |view, _| {
        let menu = view
            .interaction
            .context_menu
            .as_ref()
            .expect("group picker");
        assert!(dispatch::context_item_enabled(&menu.items[0]));
        assert!(!dispatch::context_item_enabled(&menu.items[1]));
        assert!(menu.items[1].checked);
        assert!(dispatch::context_item_enabled(&menu.items[2]));
        assert_eq!(menu.selected, 0);
        menu.items[2].action.clone()
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(move_to_synths, window, cx)
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.track(t4).unwrap().parent_group(), Some(synths));
        assert_eq!(project.track(t5).unwrap().parent_group(), Some(synths));
        assert_eq!(project.track(t4).unwrap().color(), ElementColor::Cyan);
        assert_eq!(project.track(t5).unwrap().color(), ElementColor::Cyan);
    });
}

#[gpui::test]
fn move_group_to_group_disables_self_and_descendants_and_refuses_stale_or_active_edits(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::pump;
    use super::super::track_reorder_ui_test::live_tracks;
    use hex_project::{TrackCommand, TrackSelectionIds};

    let (mut visual, editor, ids) = live_tracks(cx, 3, false);
    pump(&editor, &mut visual);
    let [t1, t2, t3] = [ids[0], ids[1], ids[2]];
    let apply = |visual: &mut VisualTestContext, command: TrackCommand| {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(&editor, visual);
    };
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t2]).unwrap(),
            name: "Perc".into(),
        },
    );
    let perc = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Perc")
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t1, perc]).unwrap(),
            name: "Drums".into(),
        },
    );
    let drums = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Drums")
            .unwrap()
            .id()
    });
    apply(
        &mut visual,
        TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[t3]).unwrap(),
            name: "Synths".into(),
        },
    );
    let synths = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.name() == "Synths")
            .unwrap()
            .id()
    });

    // Opening "move to group…" on Drums disables Drums and Perc, and starts selection on Synths.
    let open_for_drums = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(drums), window, cx);
            view.interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "move to group…")
                .expect("drums move to group")
                .action
                .clone()
        })
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.select_context_item(open_for_drums.clone(), window, cx)
        })
    });
    visual.run_until_parked();
    let move_drums_to_synths = editor.read_with(&visual, |view, _| {
        let menu = view
            .interaction
            .context_menu
            .as_ref()
            .expect("group picker");
        assert!(!dispatch::context_item_enabled(&menu.items[0]));
        assert!(!dispatch::context_item_enabled(&menu.items[1]));
        assert!(dispatch::context_item_enabled(&menu.items[2]));
        assert_eq!(menu.selected, 2);
        menu.items[2].action.clone()
    });

    // Pressing Enter commits the first enabled target (Synths), moving the entire Drums subtree.
    visual.simulate_keystrokes("enter");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.track(drums).unwrap().parent_group(), Some(synths));
        assert_eq!(project.track(perc).unwrap().parent_group(), Some(drums));
        assert_eq!(project.track(t1).unwrap().parent_group(), Some(drums));
        assert_eq!(project.track(t2).unwrap().parent_group(), Some(perc));
    });

    // Stale Open and Move actions from the previous revision are ignored without queueing work.
    let after_move = editor.read_with(&visual, |view, _| {
        view.state.as_ref().unwrap().project.snapshot()
    });
    for stale in [open_for_drums, move_drums_to_synths] {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| view.select_context_item(stale, window, cx))
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.interaction.context_menu.is_none());
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after_move);
            assert_eq!(view.worker_requests_pending, 0);
        });
    }

    // Active track-name edit blocks opening/executing move-to-group without mutating state.
    let (fresh_open, fresh_move) = visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.open_track_context_menu(point(px(100.0), px(100.0)), Some(t3), window, cx);
            let open = view
                .interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| item.label == "move to group…")
                .expect("t3 move to group")
                .action
                .clone();
            view.select_context_item(open.clone(), window, cx);
            let mv = view
                .interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|item| dispatch::context_item_enabled(item))
                .expect("enabled move target for t3")
                .action
                .clone();
            view.dismiss_context_menu(window, cx);
            let revision = view.state.as_ref().unwrap().revision;
            view.begin_captured_name(
                super::super::track_name::Target::Track(t3),
                view.project_generation,
                revision,
                window,
                cx,
            );
            (open, mv)
        })
    });
    visual.run_until_parked();
    assert!(editor.read_with(&visual, |view, _| view.tracks.name.is_editing()));
    for blocked in [fresh_open, fresh_move] {
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| view.select_context_item(blocked, window, cx))
        });
        editor.read_with(&visual, |view, _| {
            assert!(view.tracks.name.is_editing());
            assert!(view.interaction.context_menu.is_none());
            assert_eq!(view.state.as_ref().unwrap().project.snapshot(), after_move);
            assert_eq!(view.worker_requests_pending, 0);
        });
    }
}

#[gpui::test]
fn track_explanation_navigates_to_the_solo_owner_without_editing(cx: &mut TestAppContext) {
    use super::super::track_reorder_ui_test::{live_tracks, receive};
    let (mut visual, editor, ids) = live_tracks(cx, 2, false);
    editor.update(&mut visual, |v, _| {
        assert!(
            v.enqueue(Request::Edit(
                hex_project::TrackCommand::ToggleSolo {
                    track: ids[1],
                    exclusive: false
                }
                .into()
            ))
        )
    });
    receive(&mut visual, &editor);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    visual.update(|w, cx| {
        editor.update(cx, |v, cx| {
            v.open_track_context_menu(point(px(120.), px(120.)), Some(ids[0]), w, cx);
            let item = v
                .interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|i| i.label == "why is this track silent?")
                .unwrap();
            v.select_context_item(item.action.clone(), w, cx);
        })
    });
    visual.run_until_parked();
    visual.simulate_input("solo track 1");
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.selected_track, Some(ids[1]));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), before);
        assert_eq!(v.worker_requests_pending, 0);
    });
}

#[gpui::test]
fn slice_menu_creates_a_playable_pattern_and_rejects_stale_sources(cx: &mut TestAppContext) {
    use super::super::{
        external_audio_drop_ui_test::BatchFiles, worker_ui_fixture::open_with_section_support,
    };
    cx.update(super::super::bind_editor_keys);
    let files = BatchFiles::new();
    let path = files.wav("slice.wav", 48000, 48000);
    let mut bytes = std::fs::read(&path).unwrap();
    for (i, pair) in bytes[44..].chunks_exact_mut(2).enumerate() {
        let value = if i % 12000 < 64 {
            4000 * (1 + (i / 12000) as i16)
        } else {
            0
        };
        pair.copy_from_slice(&value.to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    let mut f = open_with_section_support(cx, vec![], false, true);
    let mut visual = VisualTestContext::from_window(f.handle, cx);
    let mut settle = |cx: &mut VisualTestContext| {
        let deadline = crate::test_wait::hang_deadline();
        loop {
            f.backend.render(&mut [[0.; 2]; 64]).unwrap();
            let done = f.editor.update(cx, |v, cx| {
                if v.tick(cx) {
                    cx.notify();
                }
                assert!(v.error.is_none(), "{:?}", v.error);
                !v.edit_pending()
                    && !v.audio_publication_pending()
                    && v.worker_requests_pending == 0
            });
            cx.run_until_parked();
            if done && f.backend.ordinary_publication_idle_on_control() == Some(true) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    f.editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::Import(path)))
    });
    settle(&mut visual);
    let (revision, clip) = f.editor.update_in(&mut visual, |v, w, cx| {
        let s = v.state.as_ref().unwrap();
        let track = &s.project.tracks()[0];
        let (id, clip, revision) = (track.id(), track.clips()[0].id(), s.revision);
        v.open_clip_context_menu(w.mouse_position(), id, clip, w, cx);
        let menu = v.interaction.context_menu.as_ref().unwrap();
        let action = menu
            .items
            .iter()
            .find(|i| i.label == "slice transients to sampler")
            .unwrap()
            .action
            .clone();
        v.select_context_item(action, w, cx);
        (revision, clip)
    });
    settle(&mut visual);
    f.editor.update(&mut visual, |v, cx| {
        assert!(
            v.slice_to_sampler(v.project_generation, revision, clip, cx)
                .is_err()
        );
        let p = &v.state.as_ref().unwrap().project;
        assert_eq!(p.tracks().len(), 2);
        let sampler = &p.tracks()[1];
        assert_eq!(sampler.midi_clips()[0].notes().len(), 4);
        assert!(
            v.enqueue(Request::Edit(
                hex_project::TrackCommand::ToggleSolo {
                    track: sampler.id(),
                    exclusive: true
                }
                .into()
            ))
        );
    });
    settle(&mut visual);
    let (reply, rx) = std::sync::mpsc::sync_channel(1);
    f.editor.read_with(&visual, |v, _| {
        v.service
            .submit(Request::PreviewArrangementRange {
                project_generation: v.project_generation,
                revision: v.state.as_ref().unwrap().revision,
                start: 0,
                end: 48000,
                cancel: Arc::default(),
                reply,
            })
            .unwrap();
    });
    let audio = rx
        .recv_timeout(crate::test_wait::HANG_GUARD)
        .unwrap()
        .unwrap();
    let mut previous = 0.;
    for (i, chunk) in audio.frames().chunks_exact(12000).enumerate() {
        let peak = chunk[..128].iter().map(|f| f[0].abs()).fold(0., f32::max);
        assert!(peak > previous, "hit {i} peak {peak}, previous {previous}");
        assert!(chunk[512..11500].iter().flatten().all(|v| v.abs() < 0.0001));
        previous = peak;
    }
    drop(visual);
    f.finish(cx);
}

#[gpui::test]
fn reveal_sample_uses_clicked_file_without_a_sampler_and_reports_missing_media(
    cx: &mut TestAppContext,
) {
    let (project, track, _, clip) = audio_project();
    let directory = ColorTestDirectory::new();
    let (handle, editor) = color_test_window(cx, project, &directory.0);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            let position = point(px(40.0), px(40.0));
            view.selected_track = None;
            let path = directory.0.join("Drum.KICK.wav");
            view.open_first_sampler_menu(path.clone(), position, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(
                matches!(&menu.items[0].action, EditorContextAction::RevealPath(p) if p == &path)
            );
            let action = menu.items[0].action.clone();
            view.open_clip_context_menu(position, track, clip, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            let expected = std::path::Path::new("missing.wav");
            assert!(menu.items.iter().any(|item| {
                matches!(&item.action, EditorContextAction::RevealPath(p) if p == expected)
            }));
            view.select_context_item(action, window, cx);
        });
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.error.as_deref(),
            Some("file or folder is missing or unavailable")
        );
    });
}

#[gpui::test]
fn reveal_sample_follows_the_clicked_group_event(cx: &mut TestAppContext) {
    use hex_project::{ClipCommand, Created};
    let (project, track, _, first) = audio_project();
    let mut model = hex_project::Editor::new(project, 8).unwrap();
    let Created::Imported { clip: second, .. } = model
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "second".into(),
            path: "/samples/Second.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    model
        .execute(Command::from(ClipCommand::MoveClip {
            clip: second,
            track,
            start: 96_000,
        }))
        .unwrap();
    model
        .execute(Command::from(ClipCommand::GroupClips(vec![first, second])))
        .unwrap();
    let group = &model.project().track(track).unwrap().clips()[0];
    let id = group.id();
    let event = group.audio_events().events[1].id;
    let (handle, editor) = editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            assert!(reveal_sample::clip_item(view.state.as_ref().unwrap(), id, None).is_none());
            view.selected_clip = Some(id);
            view.open_audio_event_menu(point(px(40.0), px(40.0)), event, window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            let expected = std::path::Path::new("/samples/Second.wav");
            assert!(menu.items.iter().any(|item| {
                matches!(&item.action, EditorContextAction::RevealPath(p) if p == expected)
            }));
        });
    });
}

#[gpui::test]
fn normalize_browser_sample_requires_confirmation_and_replaces_clicked_file(
    cx: &mut TestAppContext,
) {
    use gpui::AppContext;
    let directory = ColorTestDirectory::new();
    let path = directory.0.join("Quiet.wav");
    write_mono_wav(&path, 48000, &[1024, -512]);
    let original = std::fs::read(&path).unwrap();
    let (handle, editor) = color_test_window(cx, audio_project().0, &directory.0);
    for button in ["cancel", "normalize"] {
        cx.update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.open_first_sampler_menu(path.clone(), point(px(40.), px(40.)), window, cx);
                let menu = view.interaction.context_menu.as_ref().unwrap();
                let action = menu
                    .items
                    .iter()
                    .find(|item| item.label == "normalize")
                    .unwrap()
                    .action
                    .clone();
                view.select_context_item(action, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        cx.simulate_prompt_answer(button);
        cx.run_until_parked();
    }
    assert_eq!(&std::fs::read(path).unwrap()[44..], &[255, 127, 0, 192]);
}

#[gpui::test]
fn track_menu_default_devices_survive_reload_and_clear(cx: &mut TestAppContext) {
    use super::super::loop_selection_ui_test::{fixture, pump};
    let (handle, editor, _, _, files) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let track = editor.update(&mut visual, |view, _| {
        let id = view.state.as_ref().unwrap().project.tracks()[1].id();
        assert!(
            view.enqueue(Request::Edit(
                hex_project::DeviceCommand::InsertInstrument {
                    track: id,
                    state: hex_project::test_instrument_state().unwrap()
                }
                .into()
            ))
        );
        id
    });
    pump(&editor, &mut visual);
    let choose = |visual: &mut VisualTestContext, label: &str| {
        visual.update(|window, cx| {
            editor.update(cx, |v, cx| {
                v.open_track_context_menu(point(px(120.), px(100.)), Some(track), window, cx);
                let item = v
                    .interaction
                    .context_menu
                    .as_ref()
                    .unwrap()
                    .items
                    .iter()
                    .find(|i| i.label == label)
                    .expect("track default action")
                    .action
                    .clone();
                v.select_context_item(item, window, cx);
            })
        });
        visual.run_until_parked();
    };
    choose(&mut visual, "save as default track");
    pump(&editor, &mut visual);
    let root = files.root().join("config");
    assert!(
        hex_storage::preset::defaults::load_track(&root)
            .unwrap()
            .is_some()
    );
    editor.update(&mut visual, |v, cx| v.start_track_defaults_load(cx));
    visual.run_until_parked();
    editor.update(&mut visual, |v, _| v.insert_default_track(None));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let rows = v.state.as_ref().unwrap().project.tracks();
        assert_eq!(rows.len(), 3);
        assert_ne!(
            rows[1].instrument().unwrap().id(),
            rows[2].instrument().unwrap().id()
        );
    });
    choose(&mut visual, "clear default track");
    pump(&editor, &mut visual);
    assert!(
        hex_storage::preset::defaults::load_track(&root)
            .unwrap()
            .is_none()
    );
    editor.update(&mut visual, |v, _| v.insert_default_track(None));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let rows = v.state.as_ref().unwrap().project.tracks();
        assert!(rows[2].instrument().is_some());
        assert!(rows[3].instrument().is_none());
    });
}

#[gpui::test]
fn scene_metronome_capture_selects_custom_and_survives_switching_sounds(cx: &mut TestAppContext) {
    use hex_engine::playback::{MetronomeSettings, MetronomeSound};
    let (_files, handle, editor, _) = super::super::drag::group_drag_ui_test::fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let before = editor.update_in(&mut visual, |view, window, cx| {
        let state = view.state.as_ref().unwrap().clone();
        let section = state.project.arrangement_sections()[0].id();
        view.audio_pub.metronome_settings = MetronomeSettings::new(MetronomeSound::Click, 60);
        view.open_metronome_menu(window.mouse_position(), window, cx);
        let menu = view.interaction.context_menu.as_ref().unwrap();
        assert!(!dispatch::context_item_enabled(&menu.items[3]));
        view.dismiss_context_menu(window, cx);
        view.section_menu(section, window.mouse_position(), window, cx);
        let menu = view.interaction.context_menu.as_ref().unwrap();
        let action = menu
            .items
            .iter()
            .find(|item| item.label == "set scene as metronome")
            .unwrap()
            .action
            .clone();
        view.select_context_item(action, window, cx);
        assert!(view.audio_pub.scene_metronome.pending());
        state
    });
    let deadline = crate::test_wait::hang_deadline();
    while editor.update(&mut visual, |view, cx| {
        view.tick(cx);
        view.audio_pub.scene_metronome.pending()
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    editor.update_in(&mut visual, |view, window, cx| {
        assert_eq!(
            view.audio_pub.metronome_settings,
            MetronomeSettings::new(MetronomeSound::Custom, 60),
            "{}",
            view.status
        );
        for (index, expected) in [(0, MetronomeSound::Wood), (3, MetronomeSound::Custom)] {
            view.open_metronome_menu(window.mouse_position(), window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(dispatch::context_item_enabled(&menu.items[3]));
            assert!(
                context_item_label(&menu.items[3])
                    .contains(before.project.arrangement_sections()[0].name())
            );
            view.select_context_item(menu.items[index].action.clone(), window, cx);
            assert_eq!(
                view.audio_pub.metronome_settings,
                MetronomeSettings::new(expected, 60)
            );
        }
        // A superseded worker result must not undo an explicit sound choice.
        let id = before.project.arrangement_sections()[0].id();
        view.set_scene_metronome(
            view.project_generation,
            before.revision,
            hex_session::service::MetronomeScene::Arrangement(id),
        );
        assert!(view.audio_pub.scene_metronome.pending());
        view.open_metronome_menu(window.mouse_position(), window, cx);
        let action = view.interaction.context_menu.as_ref().unwrap().items[1]
            .action
            .clone();
        view.select_context_item(action, window, cx);
        assert!(!view.audio_pub.scene_metronome.pending());
        assert_eq!(
            view.audio_pub.metronome_settings.sound,
            MetronomeSound::Click
        );
        let after = view.state.as_ref().unwrap();
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.project.snapshot(), before.project.snapshot());
        assert!(!view.metronome_enabled());
    });
}

#[gpui::test]
fn metronome_sound_and_pattern_follow_each_saved_project(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    use hex_engine::playback::{MetronomePattern, MetronomeSound};
    let (files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let pattern = MetronomePattern::new(3, 11, 0x8511, 0x4264);
    let first = files.root().join("pattern.hex");
    let second = files.root().join("click.hex");
    for (path, sound) in [
        (&first, MetronomeSound::Pattern(pattern)),
        (&second, MetronomeSound::Click),
    ] {
        editor.update(&mut visual, |view, _| {
            view.choose_metronome_sound(sound);
            assert!(view.enqueue(Request::SaveNew(path.clone())));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error)
        });
    }
    for (path, sound) in [
        (first, MetronomeSound::Pattern(pattern)),
        (second, MetronomeSound::Click),
    ] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Open(path)))
        });
        pump(&editor, &mut visual);
        editor.update_in(&mut visual, |view, window, cx| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.audio_pub.metronome_settings.sound, sound);
            assert_eq!(
                view.interaction.metronome_pattern.last_applied,
                if sound == MetronomeSound::Click {
                    MetronomePattern::default()
                } else {
                    pattern
                }
            );
            view.open_metronome_menu(window.mouse_position(), window, cx);
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert!(menu.items[if sound == MetronomeSound::Click { 1 } else { 5 }].checked);
            view.dismiss_context_menu(window, cx);
            assert!(!view.metronome_enabled());
        });
    }
}

#[gpui::test]
fn scene_metronome_follows_the_saved_document_and_never_leaks_into_another(
    cx: &mut TestAppContext,
) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    use hex_engine::playback::{MetronomeSettings, MetronomeSound};
    let (files, handle, editor, _) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let path = files.root().join("printed.hex");
    let inactive = files.root().join("alternate.hex");
    let (revision, name) = editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        let section = &state.project.arrangement_sections()[0];
        let (revision, id, name) = (state.revision, section.id(), section.name().to_owned());
        view.audio_pub.metronome_settings = MetronomeSettings::new(MetronomeSound::Click, 275);
        assert!(view.save_metronome_settings(view.audio_pub.metronome_settings));
        view.set_scene_metronome(
            view.project_generation,
            revision,
            hex_session::service::MetronomeScene::Arrangement(id),
        );
        assert!(view.audio_pub.scene_metronome.pending());
        (revision, name)
    });
    let deadline = crate::test_wait::hang_deadline();
    while editor.update(&mut visual, |view, cx| {
        view.tick(cx);
        view.audio_pub.scene_metronome.pending()
    }) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, revision);
        assert!(state.unsaved);
        assert_eq!(
            view.audio_pub.metronome_settings.sound,
            MetronomeSound::Custom
        );
        assert!(view.enqueue(Request::SaveNew(path.clone())));
    });
    pump(&editor, &mut visual);
    let saved = hex_storage::load(&path).unwrap();
    let scene = saved
        .scene_metronome()
        .expect("save lost the custom metronome");
    assert_eq!(scene.name(), name);
    assert!(scene.selected());
    editor.update_in(&mut visual, |view, window, cx| {
        view.open_metronome_menu(window.mouse_position(), window, cx);
        let item = view.interaction.context_menu.as_ref().unwrap().items[1]
            .action
            .clone();
        view.select_context_item(item, window, cx);
        assert!(view.enqueue(Request::SaveNew(inactive.clone())));
    });
    pump(&editor, &mut visual);
    assert_eq!(
        hex_storage::load(&inactive).unwrap().scene_metronome(),
        Some(&scene.with_selected(false))
    );
    for (request, custom, available) in [
        (Request::Open(path.clone()), true, true),
        (
            Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::Resident,
                reservation: None,
            },
            false,
            false,
        ),
        (Request::Open(path), true, true),
        (Request::Open(inactive), false, true),
    ] {
        editor.update(&mut visual, |view, _| assert!(view.enqueue(request)));
        pump(&editor, &mut visual);
        editor.update_in(&mut visual, |view, window, cx| {
            assert!(view.error.is_none(), "{:?}", view.error);
            let settings = view.audio_pub.metronome_settings;
            assert_eq!(settings.sound == MetronomeSound::Custom, custom);
            assert_eq!(settings.volume_percent(), if available { 275 } else { 100 });
            assert_eq!(
                settings.sound,
                if custom {
                    MetronomeSound::Custom
                } else if available {
                    MetronomeSound::Click
                } else {
                    MetronomeSound::Wood
                }
            );
            view.open_metronome_menu(window.mouse_position(), window, cx);
            let item = &view.interaction.context_menu.as_ref().unwrap().items[3];
            assert_eq!(dispatch::context_item_enabled(item), available);
            if available {
                assert!(context_item_label(item).contains(&name));
            }
            view.dismiss_context_menu(window, cx);
            assert!(!view.metronome_enabled());
        });
    }
}

#[gpui::test]
fn normalize_selected_clip_headers_keeps_gaps_and_unselected_audio(cx: &mut TestAppContext) {
    use super::super::drag::group_drag_ui_test::{fixture, pump};
    let (files, handle, editor, ids) = fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    std::fs::write(files.root().join(".hex-project"), []).unwrap();
    wait_audio_import_ready(&editor, &mut visual);
    editor.update(&mut visual, |v, _| {
        assert!(v.enqueue(Request::SaveNew(files.root().join("batch.hex"))))
    });
    pump(&editor, &mut visual);
    let before = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.clone());
    let track = before.tracks()[0].id();
    visual.update(|window, cx| {
        editor.update(cx, |v, cx| {
            v.select_clip_header(track, ids[0], Modifiers::default(), window, cx);
            v.select_clip_header(
                track,
                ids[1],
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
                window,
                cx,
            );
            v.open_clip_context_menu(point(px(430.), px(120.)), track, ids[1], window, cx);
            let action = v
                .interaction
                .context_menu
                .as_ref()
                .unwrap()
                .items
                .iter()
                .find(|i| i.label == "normalize")
                .unwrap()
                .action
                .clone();
            v.select_context_item(action, window, cx);
        })
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        let p = &v.state.as_ref().unwrap().project;
        let mut files = std::collections::BTreeSet::new();
        for id in [ids[0], ids[1]] {
            let original = before.clip(id).unwrap();
            let changed = p.clip(id).unwrap();
            assert_ne!(original.asset(), changed.asset());
            assert_eq!(
                (original.start(), original.duration()),
                (changed.start(), changed.duration())
            );
            assert_eq!(changed.gain().millidb(), 0);
            let path = p.asset(changed.asset()).unwrap().path();
            assert!(path.is_file());
            assert!(files.insert(path));
        }
        assert_eq!(p.clip(ids[2]), before.clip(ids[2]));
    });
    editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
    pump(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().project.tracks(), before.tracks())
    });
}
