//! Shared button/key action over the real filtered virtual list and focus scopes.
use super::super::tree;
use super::*;

fn click_random(visual: &mut VisualTestContext) {
    let button = visual.debug_bounds("browser-random-sample").unwrap();
    visual.simulate_click(button.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn random_button_and_r_reveal_offscreen_audio_and_share_auto_audition(cx: &mut TestAppContext) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, _, directory, path) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(visual, |view, cx| {
        view.browser.auto_audition = false;
        view.browser.listing.as_mut().unwrap().entries = (0..1000)
            .map(|i| LibraryEntry {
                name: format!("row-{i:04}"),
                path: if i == 850 {
                    path.clone()
                } else {
                    directory.0.join(format!("row-{i:04}"))
                },
                kind: if i == 850 {
                    EntryKind::WaveAudio
                } else {
                    EntryKind::Directory
                },
            })
            .collect();
        view.browser.samples.invalidate_listing();
        view.browser.reset_results();
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-entry-850").is_none());
    let state = editor.read_with(visual, |view, _| view.state.clone().unwrap());
    click_random(visual);
    let index = editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx).as_ref(), Some(&path));
        assert_eq!(view.browser.playback_generation, 0);
        assert!(view.browser.results_focused);
        assert!(view.browser.selected_index > 500);
        assert!(Arc::ptr_eq(view.state.as_ref().unwrap(), &state));
        assert!(view.pending_requests.is_empty());
        assert!(view.audio_pub.pending_audio_commands.is_empty());
        assert!(view.test_probes.last_enqueued_import_to_track.is_none());
        assert!(view.test_probes.last_enqueued_import_to_new_track.is_none());
        view.browser.selected_index
    });
    let selector = Box::leak(format!("browser-entry-{index}").into_boxed_str());
    assert!(visual.debug_bounds(selector).is_some());
    editor.update(visual, |view, _| view.browser.auto_audition = true);
    visual.simulate_keystrokes("r");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx).as_ref(), Some(&path));
        assert_eq!(view.browser.playback_generation, 1);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&path));
        assert!(view.pending_requests.is_empty());
        assert!(Arc::ptr_eq(view.state.as_ref().unwrap(), &state));
    });
    click_random(visual);
    assert_eq!(
        editor.read_with(visual, |view, _| view.browser.playback_generation),
        2
    );
}

#[gpui::test]
fn random_pick_obeys_all_search_projection_and_empty_results_leave_playback_unchanged(
    cx: &mut TestAppContext,
) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, _, directory, path) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(visual, |view, cx| {
        view.browser.auto_audition = false;
        view.browser.section = BrowserSection::All;
        view.browser.listing.as_mut().unwrap().entries = vec![
            LibraryEntry {
                name: "mix folder".into(),
                path: directory.0.join("mix folder"),
                kind: EntryKind::Directory,
            },
            LibraryEntry {
                name: "mix audio.wav".into(),
                path: path.clone(),
                kind: EntryKind::WaveAudio,
            },
            LibraryEntry {
                name: "mix project.hex".into(),
                path: directory.0.join("project.hex"),
                kind: EntryKind::Project,
            },
        ];
        view.browser.samples.invalidate_listing();
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("mix", cx));
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert!(
            view.browser_rows(cx).files.start > 0,
            "native devices precede files for this All search"
        )
    });
    click_random(visual);
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx).as_ref(), Some(&path));
        assert!(view.browser.selected_index >= view.browser_rows(cx).files.start);
        assert_eq!(view.browser.playback_generation, 0);
    });
    editor.update(visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("no matching result", cx));
        cx.notify();
    });
    visual.run_until_parked();
    let snapshot = editor.read_with(visual, |view, _| {
        (
            view.browser.selected_index,
            view.browser.results_focused,
            view.browser.playback_generation,
            view.browser.playback_path.clone(),
            view.browser.playback_phase,
        )
    });
    click_random(visual);
    editor.read_with(visual, |view, _| {
        assert_eq!(
            (
                view.browser.selected_index,
                view.browser.results_focused,
                view.browser.playback_generation,
                view.browser.playback_path.clone(),
                view.browser.playback_phase
            ),
            snapshot
        )
    });
}

#[gpui::test]
fn r_types_in_search_and_does_not_pick_from_arrangement_focus(cx: &mut TestAppContext) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, _, _directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let search = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(search, Modifiers::default());
    visual.simulate_keystrokes("r");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.search.read(cx).text(), "r");
        assert_eq!(view.browser.playback_generation, 0);
    });
    editor.update(visual, |view, cx| {
        view.browser.search.update(cx, |input, cx| input.clear(cx));
        view.browser.auto_audition = true;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| editor.read(cx).focus.focus(window));
    visual.simulate_keystrokes("r");
    visual.run_until_parked();
    assert_eq!(
        editor.read_with(visual, |view, _| view.browser.playback_generation),
        0
    );
}

fn click_random_in_context(visual: &mut VisualTestContext) {
    let button = visual.debug_bounds("browser-random-sample").unwrap();
    visual.simulate_click(
        button.center(),
        Modifiers {
            platform: true,
            ..Modifiers::default()
        },
    );
    visual.run_until_parked();
}

#[gpui::test]
fn cmd_alt_r_expands_collapsed_subfolders_to_focus_actual_sample_and_respects_place_scope(
    cx: &mut TestAppContext,
) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let place_a = directory.0.join("drums");
    let kicks = place_a.join("kicks");
    let kicks_deep = kicks.join("vintage");
    let snares = place_a.join("snares");
    let place_b = directory.0.join("synths");
    let pads = place_b.join("pads");
    for dir in [&kicks_deep, &snares, &pads] {
        std::fs::create_dir_all(dir).expect("create subfolder");
    }
    let kick_path = kicks_deep.join("Kick_É.WAV");
    let snare_path = snares.join("Snare_東京.WAV");
    let pad_path = pads.join("pad1.wav");
    for file in [&kick_path, &snare_path, &pad_path] {
        std::fs::write(file, mono_pcm_wav(4_800)).expect("write wav fixture");
    }
    let catalog = hex_library::catalog::scan_samples(&[place_a.clone(), place_b.clone()]).catalog;

    editor.update(visual, |view, cx| {
        view.test_replace_sample_catalog(catalog);
        view.browser.places = vec![place_a.clone(), place_b.clone()];
        view.browser.section = BrowserSection::Place(place_a.clone());
        view.browser.directory = place_a.clone();
        view.browser.loading = false;
        view.browser.error = None;
        view.browser.listing = Some(DirectoryListing {
            directory: place_a.clone(),
            entries: vec![
                LibraryEntry {
                    name: "kicks".into(),
                    path: kicks.clone(),
                    kind: EntryKind::Directory,
                },
                LibraryEntry {
                    name: "snares".into(),
                    path: snares.clone(),
                    kind: EntryKind::Directory,
                },
            ],
            enumerated_entries: 2,
            truncated: false,
        });
        view.browser.samples.invalidate_listing();
        view.browser.reset_results();
        view.browser.auto_audition = true;
        view.browser.results_focused = true;
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| editor.read(cx).browser.results_focus.focus(window));

    // Plain `r` remains scoped to the visible folder listing (only collapsed folders here).
    visual.simulate_keystrokes("r");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.playback_generation, 0);
        assert_eq!(view.browser_visible_entries(cx).len(), 2);
    });

    // `Cmd+Option+R` expands collapsed ancestor folders automatically and focuses the actual file.
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    let (first_pick, first_index) = editor.read_with(visual, |view, cx| {
        let picked = view
            .browser_selected_sample(cx)
            .expect("cmd-alt-r must select a sample");
        assert!(
            picked == kick_path || picked == snare_path,
            "cmd-alt-r must stay within the active place; got {picked:?}"
        );
        assert_ne!(picked, pad_path);
        assert!(
            view.browser.random_context_sample.is_none(),
            "revealed sample must be focused directly in the tree, not detached"
        );
        let focused = view.browser_selected_entry(cx).expect("focused sample row");
        assert_eq!(focused.kind, EntryKind::WaveAudio);
        assert_eq!(focused.path, picked);
        assert_eq!(
            crate::theme::text(view.browser_selected_label(cx)).as_ref(),
            picked.file_name().unwrap().to_str().unwrap(),
            "tag editor label must identify the sample being edited"
        );
        assert_eq!(view.browser.playback_generation, 1);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&picked));
        if picked == kick_path {
            assert_eq!(
                view.browser.tree.disclosure(&kicks),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&kicks_deep),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&snares),
                tree::Disclosure::Collapsed
            );
        } else {
            assert_eq!(
                view.browser.tree.disclosure(&snares),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&kicks),
                tree::Disclosure::Collapsed
            );
        }
        (picked, view.browser.selected_index)
    });
    let first_selector = Box::leak(format!("browser-entry-{first_index}").into_boxed_str());
    assert!(visual.debug_bounds(first_selector).is_some());

    // Second `Cmd+Option+R` avoids immediate repeat, collapses the previous branch,
    // and expands the other subfolder to focus its actual sample.
    click_random_in_context(visual);
    let second_pick = editor.read_with(visual, |view, cx| {
        let picked = view
            .browser_selected_sample(cx)
            .expect("second cmd-alt-r must select a sample");
        assert!(picked == kick_path || picked == snare_path);
        assert_ne!(picked, first_pick);
        assert!(view.browser.random_context_sample.is_none());
        let focused = view.browser_selected_entry(cx).expect("focused sample row");
        assert_eq!(focused.kind, EntryKind::WaveAudio);
        assert_eq!(focused.path, picked);
        assert_eq!(view.browser.playback_generation, 2);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&picked));
        if picked == kick_path {
            assert_eq!(
                view.browser.tree.disclosure(&kicks),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&kicks_deep),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&snares),
                tree::Disclosure::Collapsed
            );
        } else {
            assert_eq!(
                view.browser.tree.disclosure(&snares),
                tree::Disclosure::Expanded
            );
            assert_eq!(
                view.browser.tree.disclosure(&kicks),
                tree::Disclosure::Collapsed
            );
        }
        picked
    });

    // `Right` replays the focused sample row directly.
    visual.simulate_keystrokes("right");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser.playback_generation, 3);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&second_pick));
        assert_eq!(view.browser_selected_entry(cx).unwrap().path, second_pick);
    });

    // `Left` moves from the focused file up to its parent folder cleanly.
    visual.simulate_keystrokes("left");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        let parent = view.browser_selected_entry(cx).expect("parent folder");
        assert_eq!(parent.kind, EntryKind::Directory);
        assert_eq!(second_pick.parent(), Some(parent.path.as_path()));
    });

    // While a folder scan is in flight, audition starts immediately and completing
    // the scan focuses the actual file without interrupting playback.
    editor.update(visual, |view, cx| {
        for folder in [&kicks, &snares] {
            if view.browser.tree.disclosure(folder) == tree::Disclosure::Expanded {
                view.toggle_browser_folder(folder.clone(), true, cx);
            }
        }
        view.browser.selected_index = 0;
        cx.notify();
    });
    visual.run_until_parked();
    let gate = editor.update(visual, |view, _| view.browser.tree.test_gate_next_scan());
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    assert!(gate.reached.load(std::sync::atomic::Ordering::Acquire));
    let pending_pick = editor.read_with(visual, |view, cx| {
        let picked = view.browser_selected_sample(cx).expect("pending pick");
        assert_eq!(view.browser.playback_generation, 4);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&picked));
        assert!(view.browser.random_context_sample.is_some());
        picked
    });
    gate.release();
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert!(view.browser.random_context_sample.is_none());
        let focused = view.browser_selected_entry(cx).expect("revealed file");
        assert_eq!(focused.kind, EntryKind::WaveAudio);
        assert_eq!(focused.path, pending_pick);
        assert_eq!(
            view.browser.playback_generation, 4,
            "completing folder scan must not restart or stop audition"
        );
        assert_eq!(view.browser.playback_path.as_ref(), Some(&pending_pick));
    });

    // Navigating away before a gated scan completes cancels the pending reveal
    // so scan completion does not hijack selection back.
    editor.update(visual, |view, cx| {
        for folder in [&kicks, &snares] {
            if view.browser.tree.disclosure(folder) == tree::Disclosure::Expanded {
                view.toggle_browser_folder(folder.clone(), true, cx);
            }
        }
        view.browser.selected_index = 0;
        cx.notify();
    });
    visual.run_until_parked();
    let gate = editor.update(visual, |view, _| view.browser.tree.test_gate_next_scan());
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    assert!(gate.reached.load(std::sync::atomic::Ordering::Acquire));
    visual.simulate_keystrokes("down");
    let manual_selection = editor.read_with(visual, |view, cx| {
        assert!(view.browser.random_context_sample.is_none());
        view.browser_selected_entry(cx).unwrap().path
    });
    gate.release();
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(
            view.browser_selected_entry(cx).unwrap().path,
            manual_selection
        );
    });

    // Reloading the active place hides unavailable rows cleanly and preserves the focused file.
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    let focused_before_reload = editor.update(visual, |view, cx| {
        let picked = view.browser_selected_sample(cx).unwrap();
        assert_eq!(view.browser_selected_entry(cx).unwrap().path, picked);
        view.request_browser_scan(place_a.clone(), cx);
        assert!(view.browser_place_unavailable());
        assert_eq!(view.browser_selected_sample(cx), None);
        let audition_gain = view.surfaces.browser.read(cx).state.audition_gain;
        let _ = view.browser_audition_row(audition_gain, cx);
        assert!(view.browser.preview_selected.is_none());
        assert!(view.browser.playback_path.is_none());
        picked
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert!(!view.browser_place_unavailable());
        assert_eq!(
            view.browser_selected_entry(cx).unwrap().path,
            focused_before_reload
        );
    });
}

#[gpui::test]
fn cmd_alt_r_respects_search_and_tag_filters_from_search_focus_and_preserves_editor_cmd_r(
    cx: &mut TestAppContext,
) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let place_a = directory.0.join("drums");
    let kicks = place_a.join("kicks");
    let snares = place_a.join("snares");
    let place_b = directory.0.join("synths");
    let pads = place_b.join("pads");
    for dir in [&kicks, &snares, &pads] {
        std::fs::create_dir_all(dir).expect("create subfolder");
    }
    let kick_path = kicks.join("kick1.wav");
    let snare_path = snares.join("snare1.wav");
    let pad_path = pads.join("pad1.wav");
    for file in [&kick_path, &snare_path, &pad_path] {
        std::fs::write(file, mono_pcm_wav(4_800)).expect("write wav fixture");
    }
    let mut catalog =
        hex_library::catalog::scan_samples(&[place_a.clone(), place_b.clone()]).catalog;
    catalog.add_tag(&kick_path, "punchy").unwrap();
    catalog.add_tag(&snare_path, "punchy").unwrap();
    catalog.add_tag(&pad_path, "lush").unwrap();

    editor.update(visual, |view, cx| {
        view.test_replace_sample_catalog(catalog);
        view.browser.places = vec![place_a.clone(), place_b.clone()];
        view.browser.section = BrowserSection::Samples;
        view.browser.directory = place_a.clone();
        view.browser.loading = false;
        view.browser.error = None;
        view.browser.auto_audition = true;
        view.browser.reset_results();
        cx.notify();
    });
    visual.run_until_parked();

    // Pressing `Cmd+Option+R` directly while focused in browser search uses the search filter.
    let search = visual.debug_bounds("browser-search").unwrap().center();
    visual.simulate_click(search, Modifiers::default());
    visual.simulate_keystrokes("p a d");
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    editor.read_with(visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx).as_ref(), Some(&pad_path));
        assert_eq!(view.browser.playback_generation, 1);
        assert_eq!(view.browser.playback_path.as_ref(), Some(&pad_path));
    });

    // Switching to a tag filter shrinks the Cmd+Option+R pool to matching tagged samples only.
    editor.update(visual, |view, cx| {
        view.browser.search.update(cx, |input, cx| input.clear(cx));
        view.browser.samples.tag_filter = Some("punchy".into());
        view.browser.samples.invalidate_visible();
        cx.notify();
    });
    visual.run_until_parked();
    for step in 2..=5 {
        visual.simulate_keystrokes("cmd-alt-r");
        visual.run_until_parked();
        editor.read_with(visual, |view, cx| {
            let picked = view.browser_selected_sample(cx).expect("tagged sample");
            assert!(
                picked == kick_path || picked == snare_path,
                "tag filter must exclude untagged/other-tag samples; got {picked:?}"
            );
            assert_eq!(view.browser.playback_generation, step);
        });
    }

    // Empty filter context leaves selection and playback unchanged.
    editor.update(visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("no-such-sample", cx));
        cx.notify();
    });
    visual.run_until_parked();
    let before_empty = editor.read_with(visual, |view, _| {
        (
            view.browser.playback_generation,
            view.browser.playback_path.clone(),
        )
    });
    visual.update(|window, cx| editor.read(cx).browser.results_focus.focus(window));
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(
            (
                view.browser.playback_generation,
                view.browser.playback_path.clone(),
            ),
            before_empty
        );
    });

    // Outside browser focus (`hex_editor`), `Cmd+R` does not trigger browser random playback.
    editor.update(visual, |view, cx| {
        view.browser.search.update(cx, |input, cx| input.clear(cx));
        view.browser.samples.tag_filter = None;
        view.browser.samples.invalidate_visible();
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| editor.read(cx).focus.focus(window));
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.browser.playback_generation, before_empty.0);
    });
}
#[gpui::test]
fn cmd_alt_r_in_all_keeps_the_picked_import_across_plugin_refresh(cx: &mut TestAppContext) {
    cx.update(super::super::super::bind_editor_keys);
    let (handle, editor, track, directory, path) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.browser.auto_audition = false;
        view.browser.section = BrowserSection::All;
        view.browser.places = vec![directory.0.clone()];
        cx.notify();
    });
    visual.run_until_parked();
    visual.update(|window, cx| editor.read(cx).browser.results_focus.focus(window));
    visual.simulate_keystrokes("cmd-alt-r");
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx).as_ref(), Some(&path));
        assert!(view.browser.random_context_sample.is_none());
        let focused = view.browser_selected_entry(cx).unwrap();
        assert_eq!(focused.kind, EntryKind::WaveAudio);
        assert_eq!(focused.path, path);
        view.apply_plugin_catalog(hex_plugin_catalog::Catalog::default(), cx);
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        assert!(
            matches!(
                view.test_probes.last_enqueued_import_to_track.as_ref(),
                Some((source, target, _, _)) if source == &path && *target == track
            ),
            "Enter lost the picked sample after a plug-in refresh"
        );
    });
}
