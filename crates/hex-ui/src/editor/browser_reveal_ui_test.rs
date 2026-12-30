//! Reveal uses the real virtual list and toolbar, without entering audition/import.
use super::*;
use crate::editor::browser::tree::Disclosure;

fn click_reveal(visual: &mut VisualTestContext) {
    let hit = visual
        .debug_bounds("browser-reveal-sample")
        .unwrap()
        .center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn browser_reveal_scrolls_both_directions_and_preserves_sample_and_audition(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(visual, |view, cx| {
        view.browser.auto_audition = false;
        let listing = view.browser.listing.as_mut().unwrap();
        listing.entries = (0..1000)
            .map(|i| LibraryEntry {
                name: format!("sample-{i:04}.wav"),
                path: directory.0.join(format!("sample-{i:04}.wav")),
                kind: EntryKind::WaveAudio,
            })
            .collect();
        view.browser.samples.invalidate_listing();
        cx.notify();
    });
    for (selected, offscreen) in [(850, 0), (10, 850)] {
        editor.update(visual, |view, cx| {
            view.browser.selected_index = selected;
            view.browser.results_focused = true;
            view.browser
                .scroll
                .scroll_to_item_strict(offscreen, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        visual.run_until_parked();
        let selector = Box::leak(format!("browser-entry-{selected}").into_boxed_str());
        assert!(visual.debug_bounds(selector).is_none());
        let before = editor.read_with(visual, |view, cx| {
            (
                view.browser_selected_sample(cx),
                view.browser.playback_generation,
                view.browser.playback_path.clone(),
                view.browser.playback_phase,
                view.browser.preview_preparations,
                view.browser.search.read(cx).text().to_owned(),
                view.pending_requests.len(),
                view.audio_pub.pending_audio_commands.len(),
            )
        });
        click_reveal(visual);
        assert!(
            visual.debug_bounds(selector).is_some(),
            "selected sample must be rendered after reveal"
        );
        visual
            .update_window(handle, |_, window, cx| {
                editor.read_with(cx, |view, cx| {
                    assert!(view.browser.results_focus.is_focused(window));
                    assert!(view.browser.results_focused);
                    assert_eq!(view.browser.selected_index, selected);
                    assert_eq!(
                        (
                            view.browser_selected_sample(cx),
                            view.browser.playback_generation,
                            view.browser.playback_path.clone(),
                            view.browser.playback_phase,
                            view.browser.preview_preparations,
                            view.browser.search.read(cx).text().to_owned(),
                            view.pending_requests.len(),
                            view.audio_pub.pending_audio_commands.len()
                        ),
                        before
                    );
                })
            })
            .unwrap();
    }
}

#[gpui::test]
fn browser_reveal_is_inert_without_a_sample_and_rejects_stale_identity(cx: &mut TestAppContext) {
    let (handle, editor, _, _directory, path) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    // No selection: a disabled click must preserve the text input focus and query.
    let hit = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
    click_reveal(visual);
    visual
        .update_window(handle, |_, window, cx| {
            editor.read_with(cx, |view, cx| {
                assert!(
                    view.browser
                        .search
                        .read(cx)
                        .focus_handle()
                        .is_focused(window)
                );
                assert!(!view.browser.results_focused);
                assert_eq!(view.browser.search.read(cx).text(), "");
            })
        })
        .unwrap();
    editor.update(visual, |view, cx| {
        view.browser.results_focused = true;
        view.browser.selected_index = 0;
        view.browser.auto_audition = false;
        cx.notify();
    });
    visual.run_until_parked();
    // Results disappear between paint and input. An obsolete stable key cannot
    // select the replacement at index zero, focus it or issue media work.
    visual
        .update_window(handle, |_, window, cx| {
            editor.update(cx, |view, cx| {
                view.browser.listing.as_mut().unwrap().entries.clear();
                view.browser.samples.invalidate_listing();
                view.browser.search.read(cx).focus_handle().focus(window);
                view.reveal_browser_sample(&path, window, cx);
                assert!(
                    view.browser
                        .search
                        .read(cx)
                        .focus_handle()
                        .is_focused(window)
                );
                assert!(
                    view.browser
                        .scroll
                        .0
                        .borrow()
                        .deferred_scroll_to_item
                        .is_none()
                );
                assert!(view.browser_selected_sample(cx).is_none());
                assert!(view.pending_requests.is_empty());
            })
        })
        .unwrap();
    visual.run_until_parked();
    click_reveal(visual);
}

#[gpui::test]
fn browser_reveal_resolves_remapped_identity_and_keeps_filters(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _, directory, path) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(visual, |view, cx| {
        view.browser.results_focused = true;
        view.browser.auto_audition = false;
        let key = view.browser_selected_item(cx);
        let listing = view.browser.listing.as_mut().unwrap();
        listing.entries.extend((0..150).map(|i| LibraryEntry {
            name: format!("aaa-{i:04}.wav"),
            path: directory.0.join(format!("aaa-{i:04}.wav")),
            kind: EntryKind::WaveAudio,
        }));
        listing.entries.sort_by(|a, b| a.name.cmp(&b.name));
        view.browser.samples.invalidate_listing();
        // Same stable remapping used by asynchronous browser results.
        view.restore_browser_selection(key, cx);
        assert_eq!(view.browser_selected_sample(cx), Some(path.clone()));
        assert_eq!(view.browser.selected_index, 150);
        view.browser
            .scroll
            .scroll_to_item_strict(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-entry-150").is_none());
    click_reveal(visual);
    assert!(visual.debug_bounds("browser-entry-150").is_some());
    assert_eq!(
        visual.rendered_background("browser-entry-150").unwrap(),
        gpui::rgb(crate::theme::color_in(
            &visual,
            crate::theme::PaletteRole::Secondary,
        ))
        .into()
    );
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("loop");
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-entry-0").unwrap().center();
    visual.simulate_click(row, Modifiers::default());
    visual.run_until_parked();
    click_reveal(visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "loop");
        assert_eq!(view.browser_selected_sample(cx), Some(path));
        assert!(view.pending_requests.is_empty());
    });
    // Searching for a missing result has no target and must not clear filters.
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("missing-sample");
    visual.run_until_parked();
    click_reveal(visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "missing-sample");
        assert!(view.browser_selected_sample(cx).is_none());
    });
}

/// `kits/drums/vintage` holds enough files that `kick.wav` starts offscreen;
/// `synths` is an unrelated sibling branch. The place shows only collapsed roots.
fn nested_place(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    root: &std::path::Path,
) -> [std::path::PathBuf; 5] {
    let place = root.join("place");
    let kits = place.join("kits");
    let drums = kits.join("drums");
    let vintage = drums.join("vintage");
    let synths = place.join("synths");
    std::fs::create_dir_all(&vintage).unwrap();
    std::fs::create_dir_all(&synths).unwrap();
    for index in 0..60 {
        std::fs::write(
            vintage.join(format!("a-{index:02}.wav")),
            mono_pcm_wav(4_800),
        )
        .unwrap();
    }
    let sample = vintage.join("kick.wav");
    std::fs::write(&sample, mono_pcm_wav(4_800)).unwrap();
    let catalog = hex_library::catalog::scan_samples(std::slice::from_ref(&place)).catalog;
    editor.update(visual, |view, cx| {
        view.test_replace_sample_catalog(catalog);
        view.browser.auto_audition = false;
        view.browser.places = vec![place.clone()];
        view.select_browser_source(BrowserSection::Place(place.clone()), cx);
    });
    visual.run_until_parked();
    [kits, drums, vintage, synths, sample]
}

fn click_selector(visual: &mut VisualTestContext, selector: String) {
    let selector = Box::leak(selector.into_boxed_str());
    let hit = visual.debug_bounds(selector).expect(selector).center();
    visual.simulate_click(hit, Modifiers::default());
    visual.run_until_parked();
}

fn row_of(
    visual: &VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    path: &std::path::Path,
) -> usize {
    editor.read_with(visual, |view, cx| {
        view.browser_visible_entries(cx)
            .iter()
            .position(|entry| entry.path == path)
            .expect("visible row")
    })
}

fn click_disclosure(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    path: &std::path::Path,
) {
    let row = row_of(visual, editor, path);
    click_selector(visual, format!("browser-disclosure-{row}"));
}

/// Open the whole branch and select the sample with the pointer.
fn open_and_select(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    [kits, drums, vintage, _, sample]: &[std::path::PathBuf; 5],
) {
    for folder in [kits, drums, vintage] {
        click_disclosure(visual, editor, folder);
    }
    let row = row_of(visual, editor, sample);
    editor.update(visual, |view, cx| {
        view.browser
            .scroll
            .scroll_to_item(row, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    click_selector(visual, format!("browser-entry-{row}"));
}

#[track_caller]
fn assert_revealed(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    folders: &[std::path::PathBuf; 5],
) {
    let sample = &folders[4];
    let row = row_of(visual, editor, sample);
    editor.read_with(visual, |view, cx| {
        assert_eq!(
            view.browser_selected_entry(cx).map(|entry| entry.path),
            Some(sample.clone())
        );
        assert!(view.browser.random_context_sample.is_none());
        for folder in &folders[..3] {
            assert_eq!(view.browser.tree.disclosure(folder), Disclosure::Expanded);
        }
        let highlighted: Vec<_> = (0..view.browser_result_count(cx))
            .filter(|&index| view.browser_row_selected(index))
            .collect();
        assert_eq!(highlighted, [row], "only the exact file is highlighted");
        assert_eq!(
            view.browser.playback_generation, 0,
            "reveal never auditions"
        );
    });
    let selector = Box::leak(format!("browser-entry-{row}").into_boxed_str());
    assert!(
        visual.debug_bounds(selector).is_some(),
        "file is in the viewport"
    );
}

#[gpui::test]
fn browser_reveal_reopens_collapsed_and_replaced_branches_to_the_exact_file(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let folders = nested_place(visual, &editor, &directory.0);
    let [kits, drums, _, synths, _] = &folders;
    open_and_select(visual, &editor, &folders);

    // Collapse the whole branch, then only part of it.
    for folder in [kits, drums] {
        click_disclosure_at_top(visual, &editor, folder);
        click_reveal(visual);
        assert_revealed(visual, &editor, &folders);
    }

    // Opening a sibling closes this branch. Selecting it keeps the last sample.
    editor.update(visual, |view, cx| {
        view.toggle_browser_folder(synths.clone(), false, cx)
    });
    visual.run_until_parked();
    let row = row_of(visual, &editor, synths);
    click_selector(visual, format!("browser-entry-{row}"));
    click_reveal(visual);
    assert_revealed(visual, &editor, &folders);
}

#[gpui::test]
fn browser_reveal_opens_unvisited_folders_after_clearing_search(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let folders = nested_place(visual, &editor, &directory.0);
    let set_search = |visual: &mut VisualTestContext, text: &str| {
        editor.update(visual, |view, cx| {
            view.browser
                .search
                .update(cx, |input, cx| input.set_text(text, cx))
        });
        visual.run_until_parked();
    };
    set_search(visual, "kick");
    click_selector(visual, "browser-entry-0".into());

    // A search that hides the sample is kept, with the reason shown.
    set_search(visual, "a-01");
    click_reveal(visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "a-01");
        assert!(view.browser_selected_sample(cx).is_none());
        assert_eq!(
            view.browser.tree.status.as_deref(),
            Some("sample hidden by the current search or filters")
        );
    });

    // The first child listing is still loading when the button returns.
    set_search(visual, "");
    let gate = editor.update(visual, |view, _| {
        assert!(view.browser.tree.status.is_none());
        view.browser.tree.test_gate_next_scan()
    });
    click_reveal(visual);
    assert!(gate.reached.load(std::sync::atomic::Ordering::Acquire));
    gate.release();
    visual.run_until_parked();
    assert_revealed(visual, &editor, &folders);
}

#[gpui::test]
fn browser_reveal_reports_missing_samples_and_retries_old_listings(cx: &mut TestAppContext) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let folders = nested_place(visual, &editor, &directory.0);
    let [kits, _, vintage, synths, sample] = &folders;
    open_and_select(visual, &editor, &folders);
    click_disclosure_at_top(visual, &editor, kits);

    let assert_not_found = |visual: &mut VisualTestContext, status: &str| {
        editor.read_with(visual, |view, cx| {
            assert_eq!(view.browser.tree.status.as_deref(), Some(status));
            assert!(view.browser_selected_sample(cx).is_none());
            let folder = view.browser_selected_entry(cx).expect("containing folder");
            assert!(sample.starts_with(&folder.path), "{folder:?} is unrelated");
        });
    };
    // Missing file, then the file returns under a listing cached without it.
    let bytes = std::fs::read(sample).unwrap();
    std::fs::remove_file(sample).unwrap();
    click_reveal(visual);
    assert_not_found(
        visual,
        "sample not found · it may be moved, deleted or in trash",
    );
    std::fs::write(sample, bytes).unwrap();
    click_reveal(visual);
    assert_revealed(visual, &editor, &folders);

    // An earlier folder error is retried too.
    let away = directory.0.join("away");
    std::fs::rename(vintage, &away).unwrap();
    editor.update(visual, |view, cx| {
        for _ in 0..2 {
            view.toggle_browser_folder(vintage.clone(), false, cx);
        }
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.tree.disclosure(vintage), Disclosure::Error);
    });
    std::fs::rename(&away, vintage).unwrap();
    click_reveal(visual);
    assert_revealed(visual, &editor, &folders);

    // A place that does not contain the sample keeps its own selection.
    editor.update(visual, |view, cx| {
        view.browser.places.push(synths.clone());
        view.select_browser_source(BrowserSection::Place(synths.clone()), cx);
    });
    visual.run_until_parked();
    click_reveal(visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(
            view.browser.tree.status.as_deref(),
            Some("sample is outside the folders shown here")
        );
        assert!(view.browser_selected_item(cx).is_none());
        assert_eq!(view.browser.section, BrowserSection::Place(synths.clone()));
    });
}

fn click_disclosure_at_top(
    visual: &mut VisualTestContext,
    editor: &gpui::Entity<EditorView>,
    path: &std::path::Path,
) {
    editor.update(visual, |view, cx| {
        view.browser
            .scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();
    click_disclosure(visual, editor, path);
}
