//! Real Service open of a saved project whose media moved; disposable files only.
use super::*;
use crate::editor::test_environment;
use crate::test_temp::write_silent_pcm16_wav as wav;
use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use hex_session::service::Service;
use std::time::Instant;

fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    let until = crate::test_wait::hang_deadline();
    loop {
        let done = editor.update(&mut *visual, |view, cx| {
            if view.tick(cx) {
                cx.notify();
            }
            view.worker_requests_pending == 0
                && view.pending_requests.is_empty()
                && view.state.is_some()
                && view.persistence.pending_open_path.is_none()
        });
        visual.run_until_parked();
        if done {
            return;
        }
        assert!(Instant::now() < until, "real Service did not settle");
        std::thread::yield_now();
    }
}

#[gpui::test]
fn moved_media_shows_panel_instead_of_failing_and_opens_with_relink(cx: &mut TestAppContext) {
    let environment = test_environment::Environment::new().unwrap();
    let root = environment.root().to_path_buf();
    std::fs::create_dir(root.join("samples")).unwrap();
    std::fs::create_dir_all(root.join("moved/samples")).unwrap();
    let original = root.join("samples/Kick.WAV");
    wav(&original, 64);
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    pump(&editor, &mut visual);
    let song = root.join("song.hex");
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Import(original.clone())));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(song.clone())));
    });
    pump(&editor, &mut visual);
    let moved = root.join("moved/samples/Kick.WAV");
    std::fs::rename(&original, &moved).unwrap();
    let generation = editor.read_with(&visual, |view, _| view.project_generation);

    // A directory at the saved file path must identify the exact media to fix.
    std::fs::create_dir(&original).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let displayed = theme::text(
            view.error
                .as_ref()
                .expect("expected failed media inspection"),
        );
        assert_eq!(
            displayed.as_ref(),
            format!("media is not a regular file: {}", original.display())
        );
        assert!(!view.persistence.opening_project);
        assert_eq!(view.project_generation, generation);
    });
    std::fs::remove_dir(&original).unwrap();

    editor.update(&mut visual, |view, cx| {
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.persistence.opening_project);
        assert_eq!(view.project_generation, generation);
        let panel = view
            .settings
            .missing_media
            .as_ref()
            .expect("missing-media panel");
        assert_eq!(panel.rows.len(), 1);
        assert_eq!(panel.rows[0].media.expected_path, original);
        assert_eq!(panel.rows[0].media.usage_count, 1);
    });
    assert!(visual.debug_bounds("missing-media-overlay").is_some());

    // The open stays disabled until every file is resolved.
    editor.update(&mut visual, |view, cx| view.missing_media_open(cx));
    assert!(editor.read_with(&visual, |view, _| view.settings.missing_media.is_some()));
    let locate = visual
        .debug_bounds("missing-media-locate-project-folder")
        .unwrap();
    visual.simulate_click(locate.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    assert!(cx.did_prompt_for_paths());
    cx.simulate_paths_selection(Some(vec![root.join("moved")]));
    let until = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| {
            view.settings
                .missing_media
                .as_ref()
                .is_some_and(Panel::complete)
        }) {
            break;
        }
        assert!(
            Instant::now() < until,
            "project-folder search did not settle"
        );
        std::thread::yield_now();
    }
    editor.update(&mut visual, |view, cx| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        assert!(panel.resolved().values().eq([&moved]));
        let cancel = Arc::clone(&panel.catalog_lookup.cancel);
        for _ in 0..crate::editor::UI_REQUEST_CAPACITY {
            view.pending_requests.push_back(Request::Undo);
        }
        view.missing_media_open(cx);
        assert!(
            view.error
                .as_ref()
                .is_some_and(|error| error.contains("queue full"))
        );
        let panel = view
            .settings
            .missing_media
            .as_ref()
            .expect("refused open lost the located file");
        assert!(panel.resolved().values().eq([&moved]));
        assert!(view.persistence.opening_project && !cancel.load(Ordering::Acquire));
        assert_eq!(view.project_generation, generation);
        view.pending_requests.clear();
        view.missing_media_open(cx);
        assert!(
            cancel.load(Ordering::Acquire),
            "finished relink panel left its catalog lookup running"
        );
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.settings.missing_media.is_none() && !view.persistence.opening_project);
        assert_eq!(view.project_generation, generation + 1);
        let state = view.state.as_ref().unwrap();
        assert!(state.unsaved);
        assert_eq!(state.project.assets().next().unwrap().path(), moved);
    });
    assert!(visual.debug_bounds("missing-media-overlay").is_none());
}

#[gpui::test]
fn sample_catalog_matches_are_offered_then_relinked_all_at_once(cx: &mut TestAppContext) {
    let environment = test_environment::Environment::new().unwrap();
    let root = environment.root().to_path_buf();
    for folder in ["originals", "samples/a", "samples/b"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    let kick = root.join("originals/Σkick.wav");
    let snare = root.join("originals/snare.wav");
    let hat = root.join("originals/hat.wav");
    wav(&kick, 64);
    wav(&snare, 32);
    wav(&hat, 16);
    // kick moves once; snare has two equal copies; hat is gone entirely.
    let moved_kick = root.join("samples/a/Σkick.wav");
    std::fs::copy(&kick, &moved_kick).unwrap();
    std::fs::copy(&snare, root.join("samples/b/snare.wav")).unwrap();
    std::fs::copy(&snare, root.join("samples/a/snare.wav")).unwrap();
    // These names fold together in the general catalog, but the project's relink
    // rule only ignores ASCII case. Earlier paths must not exhaust the offer.
    for index in 0..hex_library::catalog::MAX_CANDIDATES {
        let earlier = root.join(format!("samples/00-{index:02}"));
        std::fs::create_dir(&earlier).unwrap();
        wav(&earlier.join("σkick.wav"), 64);
    }
    // The last saved catalog knows only one of the two equivalent snares.
    let cached_root = root.join("samples/b");
    let cached_snare = cached_root.join("snare.wav");
    hex_library::catalog::scan_samples(&[cached_root])
        .catalog
        .save(&root.join("config/browser.samples-v1.db"))
        .unwrap();
    let gate = environment.gate_next_catalog_save();
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    pump(&editor, &mut visual);
    let song = root.join("song.hex");
    for path in [&kick, &snare, &hat] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Import(path.clone())));
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(song.clone())));
    });
    pump(&editor, &mut visual);
    for path in [&kick, &snare, &hat] {
        std::fs::remove_file(path).unwrap();
    }
    assert!(gate.reached.load(Ordering::Acquire));
    editor.update(&mut visual, |view, cx| {
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    let until = crate::test_wait::hang_deadline();
    loop {
        pump(&editor, &mut visual);
        if editor.read_with(&visual, |view, _| {
            view.settings
                .missing_media
                .as_ref()
                .is_some_and(|panel| panel.catalog.is_some())
        }) {
            break;
        }
        assert!(Instant::now() < until, "catalog lookup did not finish");
        std::thread::yield_now();
    }
    editor.read_with(&visual, |view, _| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        let offer = panel.catalog.as_ref().unwrap();
        assert_eq!(offer.coverage, CatalogCoverage::Scanning);
        assert_eq!(
            offer.counts(&panel.rows),
            (0, 1),
            "partial match offered as unique"
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.missing_media_relink_catalog(cx)
    });
    gate.release();
    visual.run_until_parked();
    let snare_row = editor.read_with(&visual, |view, _| {
        view.settings
            .missing_media
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .position(|row| row.media.file_name() == "snare.wav")
            .unwrap()
    });
    let audition_id: &'static str =
        Box::leak(format!("missing-media-audition-{snare_row}-0").into_boxed_str());
    let audition = visual.debug_bounds(audition_id).unwrap();
    visual.simulate_click(audition.center(), gpui::Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.settings.missing_media.as_ref().unwrap().note.as_deref(),
            Some("sample audition unavailable on the current audio output"),
        );
        assert_eq!(view.sample_catalog_snapshot().1, CatalogCoverage::Complete);
        let panel = view.settings.missing_media.as_ref().unwrap();
        assert_eq!(
            panel.catalog.as_ref().unwrap().coverage,
            CatalogCoverage::Complete,
            "settled scan left a partial relink offer"
        );
        assert_eq!(panel.rows.len(), 3);
        for row in &panel.rows {
            if row.media.file_name() == "snare.wav" {
                assert!(matches!(&row.resolution, Resolution::Choices(paths) if paths.as_slice() == std::slice::from_ref(&cached_snare)));
            } else {
                assert_eq!(row.resolution, Resolution::Missing);
            }
        }
        assert_eq!(panel.catalog.as_ref().unwrap().counts(&panel.rows), (1, 1));
    });
    // The scan reaches its depth ceiling before the second kick. Its visible
    // names stay identical, but the single observed kick needs confirmation.
    let top = root.join("samples/deep");
    let mut deep = top.clone();
    for _ in 0..hex_library::catalog::MAX_SCAN_DEPTH {
        deep.push("d");
    }
    std::fs::create_dir_all(&deep).unwrap();
    wav(&deep.join("Σkick.wav"), 64);
    editor.update(&mut visual, |view, cx| view.start_browser_places_load(cx));
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        assert_eq!(
            panel.catalog.as_ref().unwrap().counts(&panel.rows),
            (0, 2),
            "truncated catalog offered a unique kick"
        );
        view.missing_media_relink_catalog(cx);
        let panel = view.settings.missing_media.as_ref().unwrap();
        let kick = panel
            .rows
            .iter()
            .find(|row| row.media.file_name() == "Σkick.wav")
            .unwrap();
        let Resolution::Choices(paths) = &kick.resolution else {
            panic!("limited scan must leave the visible kick for confirmation");
        };
        assert_eq!(paths.as_slice(), std::slice::from_ref(&moved_kick));
    });
    std::fs::rename(top, root.join("outside-catalog")).unwrap();
    editor.update(&mut visual, |view, cx| view.start_browser_places_load(cx));
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        assert_eq!(
            panel.catalog.as_ref().unwrap().counts(&panel.rows),
            (1, 0),
            "complete rescan kept the kick provisional"
        );
    });
    // With both files now reachable, the open panel must replace the old
    // complete offer even though both scans ran to completion.
    let duplicate = root.join("samples/b/Σkick.wav");
    std::fs::copy(&moved_kick, &duplicate).unwrap();
    editor.update(&mut visual, |view, cx| view.start_browser_places_load(cx));
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        assert_eq!(panel.catalog.as_ref().unwrap().counts(&panel.rows), (0, 1));
    });
    std::fs::remove_file(duplicate).unwrap();
    editor.update(&mut visual, |view, cx| view.start_browser_places_load(cx));
    visual.run_until_parked();
    assert!(visual.debug_bounds("missing-media-overlay").is_some());
    editor.update(&mut visual, |view, cx| {
        view.missing_media_relink_catalog(cx)
    });
    editor.read_with(&visual, |view, _| {
        let panel = view.settings.missing_media.as_ref().unwrap();
        let by_name = |name: &str| {
            &panel
                .rows
                .iter()
                .find(|row| row.media.file_name() == name)
                .unwrap()
                .resolution
        };
        assert_eq!(
            *by_name("Σkick.wav"),
            Resolution::Found(moved_kick.clone(), CandidateFit::Matches)
        );
        assert!(matches!(by_name("snare.wav"), Resolution::Choices(paths) if paths.len() == 2));
        assert_eq!(*by_name("hat.wav"), Resolution::Missing);
        assert_eq!(panel.catalog.as_ref().unwrap().counts(&panel.rows), (0, 0));
    });
    visual.run_until_parked();
    let (index, replacement) = editor.read_with(&visual, |view, _| {
        let rows = &view.settings.missing_media.as_ref().unwrap().rows;
        let index = rows
            .iter()
            .position(|row| row.media.file_name() == "snare.wav")
            .unwrap();
        let Resolution::Choices(paths) = &rows[index].resolution else {
            panic!("expected two matches");
        };
        (index, paths[1].clone())
    });
    let selector = [
        "missing-media-choice-0-0",
        "missing-media-choice-1-0",
        "missing-media-choice-2-0",
    ][index];
    let choice = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_mouse_down(choice, gpui::MouseButton::Left, gpui::Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        let panel = view.settings.missing_media.as_mut().unwrap();
        panel.rows[index].resolution = Resolution::Choices(vec![replacement.clone()]);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_mouse_up(choice, gpui::MouseButton::Left, gpui::Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.settings.missing_media.as_ref().unwrap().rows[index].resolution,
            Resolution::Choices(vec![replacement.clone()]),
            "releasing the old choice must not select its replacement"
        );
    });
    let current = visual.debug_bounds(selector).unwrap().center();
    visual.simulate_click(current, gpui::Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.settings.missing_media.as_ref().unwrap().rows[index].resolution,
            Resolution::Found(replacement, CandidateFit::Matches)
        );
        // Not complete: the project still waits for the remaining files.
        view.missing_media_open(cx);
        assert!(view.settings.missing_media.is_some());
        view.missing_media_dismiss(cx);
    });
}

#[gpui::test]
fn missing_media_can_open_offline_and_shows_the_missing_count(cx: &mut TestAppContext) {
    let environment = test_environment::Environment::new().unwrap();
    let root = environment.root().to_path_buf();
    std::fs::create_dir(root.join("samples")).unwrap();
    let kick = root.join("samples/kick.wav");
    let snare = root.join("samples/snare.wav");
    wav(&kick, 64);
    wav(&snare, 32);
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    pump(&editor, &mut visual);
    let song = root.join("song.hex");
    for path in [&kick, &snare] {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Import(path.clone())));
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(song.clone())));
    });
    pump(&editor, &mut visual);
    std::fs::remove_file(&kick).unwrap();
    let generation = editor.read_with(&visual, |view, _| view.project_generation);
    assert!(visual.debug_bounds("missing-media-indicator").is_none());

    editor.update(&mut visual, |view, cx| {
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        let panel = view.settings.missing_media.as_mut().unwrap();
        panel.revision += 1;
        view.missing_media_open_with(true, cx);
        assert!(view.settings.missing_media.is_none() && !view.persistence.opening_project);
        assert_eq!(view.project_generation, generation);
        assert!(
            view.error
                .as_ref()
                .is_some_and(|e| e.contains("project changed"))
        );
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    pump(&editor, &mut visual);
    assert!(editor.read_with(&visual, |view, _| view.settings.missing_media.is_some()));
    editor.update(&mut visual, |view, cx| {
        view.missing_media_open_with(true, cx)
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(view.settings.missing_media.is_none() && !view.persistence.opening_project);
        assert_eq!(view.project_generation, generation + 1);
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.offline_assets().count(), 1);
        assert_eq!(
            project
                .tracks()
                .iter()
                .flat_map(|track| track.clips())
                .count(),
            2
        );
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("missing-media-indicator").is_some());
}

#[gpui::test]
fn offline_media_relinks_in_place_from_the_indicator_and_undoes(cx: &mut TestAppContext) {
    let environment = test_environment::Environment::new().unwrap();
    let root = environment.root().to_path_buf();
    for folder in ["samples", "moved"] {
        std::fs::create_dir(root.join(folder)).unwrap();
    }
    let kick = root.join("samples/kick.wav");
    wav(&kick, 64);
    let handle = *cx.add_window(|_, _| gpui::Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_environment(
                    window,
                    cx,
                    Service::new(48_000, 32, 8_000_000).unwrap(),
                    Arc::clone(&environment),
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    pump(&editor, &mut visual);
    let song = root.join("song.hex");
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Import(kick.clone())));
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::SaveNew(song.clone())));
    });
    pump(&editor, &mut visual);
    let moved = root.join("moved/kick.wav");
    std::fs::rename(&kick, &moved).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.choose_project(song.clone(), DocumentAudioMode::Resident);
        cx.notify();
    });
    pump(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.missing_media_open_with(true, cx)
    });
    pump(&editor, &mut visual);
    visual.run_until_parked();
    let indicator = visual.debug_bounds("missing-media-indicator").unwrap();
    visual.simulate_click(indicator.center(), gpui::Modifiers::default());
    for folder in [false, true] {
        editor.update(&mut visual, |view, cx| {
            if folder {
                view.missing_media_search(cx);
            } else {
                view.missing_media_locate(0, cx);
            }
        });
        visual.run_until_parked();
        assert!(cx.did_prompt_for_paths());
        editor.update(&mut visual, |view, cx| {
            view.missing_media_dismiss(cx);
            view.missing_media_show_offline(cx);
        });
        cx.simulate_paths_selection(Some(vec![if folder {
            root.join("moved")
        } else {
            moved.clone()
        }]));
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let panel = view.settings.missing_media.as_ref().unwrap();
            assert!(
                panel.resolved().is_empty(),
                "old chooser changed the reopened relink panel"
            );
            assert!(panel.search.is_none() && panel.note.is_none());
        });
    }
    let offer = |view: &mut EditorView| {
        let panel = view.settings.missing_media.as_mut().unwrap();
        panel.rows[0].resolution = Resolution::Choices(vec![moved.clone()]);
    };
    editor.update(&mut visual, |view, cx| {
        offer(view);
        cx.notify();
    });
    visual.run_until_parked();
    let choice = visual
        .debug_bounds("missing-media-choice-0-0")
        .unwrap()
        .center();
    visual.simulate_mouse_down(choice, gpui::MouseButton::Left, gpui::Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        view.missing_media_dismiss(cx);
        view.missing_media_show_offline(cx);
        offer(view);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_mouse_up(choice, gpui::MouseButton::Left, gpui::Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(
            view.settings
                .missing_media
                .as_ref()
                .unwrap()
                .resolved()
                .is_empty(),
            "a press from a dismissed panel must not choose the same path in its replacement"
        );
    });
    editor.update(&mut visual, |view, cx| {
        let panel = view.settings.missing_media.as_mut().expect("relink panel");
        assert!(matches!(panel.target, Target::Relink));
        assert_eq!(panel.rows.len(), 1);
        assert_eq!(panel.rows[0].media.expected_path, kick);
        assert!(
            !view.persistence.opening_project,
            "an open project stays editable"
        );
        let media = panel.rows[0].media.clone();
        let fit = missing_media::check_candidate(&media, &moved);
        apply_locate(&mut panel.rows, 0, moved.clone(), fit, Vec::new());
        let cancel = Arc::clone(&panel.catalog_lookup.cancel);
        view.persistence.close_prompt_open = true;
        view.missing_media_relink(cx);
        assert_eq!(view.worker_requests_pending, 0);
        assert!(
            view.settings
                .missing_media
                .as_ref()
                .is_some_and(|panel| panel.resolved().values().eq([&moved]))
        );
        assert!(
            !cancel.load(Ordering::Acquire),
            "refused relink cancelled a retained panel's lookup"
        );
        view.persistence.close_prompt_open = false;
        view.missing_media_relink(cx);
        assert!(
            cancel.load(Ordering::Acquire),
            "finished relink panel left its catalog lookup running"
        );
        assert!(view.settings.missing_media.is_none());
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "{:?}", view.error);
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.offline_assets().count(), 0);
        assert_eq!(project.assets().next().unwrap().path(), moved);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("missing-media-indicator").is_none());
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::Undo));
    });
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        assert_eq!(project.offline_assets().count(), 1);
    });
}
