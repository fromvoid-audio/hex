//! Rendered GPUI tests for quick collections, membership/filtering/missing-media,
//! accessible section icon picker, ordering, last-section guard, and persistence (#2672).

use super::*;
use hex_library::catalog::scan_samples;

fn minimal_wav() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&44u32.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&48_000u32.to_le_bytes());
    out.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out
}

#[gpui::test]
fn collection_tooltip_counts_only_on_hover_and_tracks_scan_availability(cx: &mut TestAppContext) {
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let samples = dir.0.join("icon-home").join("Music");
    std::fs::create_dir_all(&samples).unwrap();
    let kick = samples.join("kick.wav");
    std::fs::write(&kick, minimal_wav()).unwrap();
    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.toggle_sample_collection(&kick, "favorites", cx)
            .unwrap();
        cx.notify();
    });
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-collection-0").unwrap();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .browser
                .samples
                .has_cached_collection_counts("favorites")
        );
    });
    visual.simulate_mouse_move(row.center(), None, Modifiers::default());
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    visual.run_until_parked();
    assert!(visual.debug_bounds("identification-tooltip").is_some());
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .has_cached_collection_counts("favorites")
        );
        assert_eq!(view.collection_item_counts(0), (1, 0));
    });
    std::fs::remove_file(kick).unwrap();
    editor.update(&mut visual, |view, cx| view.refresh_sample_catalog(cx));
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.collection_item_counts(0), (0, 1))
    });
}

#[gpui::test]
fn collections_membership_filtering_crud_and_missing_media_round_trip(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let samples = dir.0.join("icon-home").join("Music");
    std::fs::create_dir_all(&samples).unwrap();
    let kick = samples.join("kick.wav");
    let snare = samples.join("snare.wav");
    std::fs::write(&kick, minimal_wav()).unwrap();
    std::fs::write(&snare, minimal_wav()).unwrap();

    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // 1. Empty collection displays clear summary and empty guidance.
    let fav_row = visual
        .debug_bounds("browser-collection-0")
        .expect("favorites collection row");
    visual.simulate_mouse_down(fav_row.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-collection-summary").is_some());
    assert!(visual.debug_bounds("browser-collection-empty").is_some());

    // 2. Select kick in Samples and assign it to "favorites" via the tag editor checkbox.
    let catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    let listing = hex_library::scan_directory(&samples).unwrap();
    let kick_index = listing
        .entries
        .iter()
        .position(|entry| entry.path == kick)
        .unwrap();
    let kick_row = Box::leak(format!("browser-entry-{kick_index}").into_boxed_str());
    editor.update(&mut visual, |view, cx| {
        view.browser.directory = samples.clone();
        view.browser.listing = Some(listing);
        view.browser.section = BrowserSection::Place(samples.clone());
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        cx.notify();
    });
    visual.run_until_parked();

    let kick_row = visual.debug_bounds(kick_row).unwrap();
    visual.simulate_click(kick_row.center(), Modifiers::default());
    visual.run_until_parked();

    let toggle_btn = visual
        .debug_bounds("browser-control-⋯")
        .expect("tag editor toggle");
    visual.simulate_click(toggle_btn.center(), Modifiers::default());
    visual.run_until_parked();

    enum Change {
        Rename,
        Disable,
        Reorder,
    }
    for change in [Change::Rename, Change::Disable, Change::Reorder] {
        let checkbox = visual
            .debug_bounds("browser-collection-assign-0")
            .unwrap()
            .center();
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| match change {
                Change::Rename => view.rename_browser_collection(0, "renamed", cx).unwrap(),
                Change::Disable => assert!(view.set_browser_collection_enabled(0, false, cx)),
                Change::Reorder => assert!(view.reorder_browser_collection(0, 1, cx)),
            });
            // Deliver the press to the still-painted checkbox.
            window.dispatch_input(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    position: checkbox,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
        });
        visual.simulate_mouse_up(checkbox, MouseButton::Left, Modifiers::default());
        editor.update(&mut visual, |view, cx| {
            assert!(
                view.browser
                    .samples
                    .catalog
                    .collection_members("favorites")
                    .is_none(),
                "a retired checkbox created a collection in the catalog"
            );
            assert_eq!(view.collection_item_counts(0), (0, 0));
            match change {
                Change::Rename => view.rename_browser_collection(0, "favorites", cx).unwrap(),
                Change::Disable => assert!(view.set_browser_collection_enabled(0, true, cx)),
                Change::Reorder => assert!(view.reorder_browser_collection(1, 0, cx)),
            }
            cx.notify();
        });
        visual.run_until_parked();
    }
    let assign_fav = visual
        .debug_bounds("browser-collection-assign-0")
        .expect("favorites assignment checkbox in tag editor");
    visual.simulate_mouse_down(assign_fav.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Switch back to favorites: kick appears as a live entry and empty placeholder disappears.
    let fav_row = visual.debug_bounds("browser-collection-0").unwrap();
    visual.simulate_mouse_down(fav_row.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-collection-empty").is_none());
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, kick);
        assert_eq!(view.browser.samples.collection_counts("favorites"), (1, 0));
    });

    // 3. Missing-media item in a collection is counted truthfully without hiding available items.
    let ghost = samples.join("missing-loop.wav");
    editor.update(&mut visual, |view, cx| {
        view.toggle_sample_collection(&ghost, "favorites", cx)
            .unwrap();
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let (available, missing) = view.collection_item_counts(0);
        assert_eq!((available, missing), (1, 1));
        assert_eq!(
            super::super::layout::collection_summary("favorites", available, missing),
            "favorites · 1 item · 1 missing"
        );
        assert_eq!(view.browser_visible_entries(cx).len(), 1);
    });

    // 4. Create, rename (preserving members), recolor, reorder, and delete collections.
    editor.update(&mut visual, |view, cx| {
        let idx = view
            .create_browser_collection("drums", hex_project::ElementColor::Amber, cx)
            .unwrap();
        assert_eq!(idx, 3);
        view.toggle_sample_collection(&snare, "drums", cx).unwrap();
        view.rename_browser_collection(idx, "percussion", cx)
            .unwrap();
        assert_eq!(view.browser.samples.collection_counts("percussion"), (1, 0));
        assert!(view.recolor_browser_collection(idx, hex_project::ElementColor::Green, cx));
        // Active is Collection(0); moving 0 -> 2 tracks active section to Collection(2).
        assert!(view.reorder_browser_collection(0, 2, cx));
        assert_eq!(view.browser.section, BrowserSection::Collection(2));
        // Deleting the active collection falls back cleanly to a visible section.
        assert!(view.delete_browser_collection(2, cx));
        assert!(!matches!(
            view.browser.section,
            BrowserSection::Collection(_)
        ));
        cx.notify();
    });
    visual.run_until_parked();

    // 5. Restart restores custom collections and their colors from browser.json.
    let (reopened_handle, reopened) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let reopened_visual = &mut VisualTestContext::from_window(reopened_handle, cx);
    reopened_visual.run_until_parked();
    reopened.read_with(reopened_visual, |view, _| {
        let names: Vec<&str> = view
            .browser
            .layout
            .collections
            .iter()
            .map(|c| c.name.as_ref())
            .collect();
        assert_eq!(names, vec!["inspiration", "recent finds", "percussion"]);
        assert_eq!(
            view.browser.layout.collections[2].color,
            hex_project::ElementColor::Green
        );
        assert_eq!(view.browser.samples.collection_counts("percussion"), (1, 0));
    });
}

#[gpui::test]
fn sidebar_section_visibility_accessible_icon_picker_order_and_last_section_persist(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let custom_place = dir.0.join("packs");
    std::fs::create_dir_all(&custom_place).unwrap();
    hex_preferences::save(
        &config,
        &hex_preferences::BrowserPlaces::new([custom_place.clone()]).unwrap(),
    )
    .unwrap();

    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    // Open gear settings.
    let gear = visual.debug_bounds("browser-control-⚙").unwrap();
    visual.simulate_click(gear.center(), Modifiers::default());
    visual.run_until_parked();

    // Hide Projects (index 2).
    let hide_projects = visual
        .debug_bounds("browser-section-visibility-2")
        .expect("projects visibility toggle");
    visual.simulate_click(hide_projects.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-section-projects").is_none());

    // Open accessible icon grid popup for Devices (index 1) and choose cassette (choice 27).
    let devices_icon = visual
        .debug_bounds("browser-section-icon-1")
        .expect("devices icon picker button");
    visual.simulate_mouse_down(
        devices_icon.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        devices_icon.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("context-menu-icon-grid").is_some(),
        "section icon button must open accessible bundled icon grid"
    );
    let cassette_choice = visual.debug_bounds("context-menu-choice-27").unwrap();
    visual.simulate_click(cassette_choice.center(), Modifiers::default());
    visual.run_until_parked();

    // Move Devices (index 1) up one slot in section order.
    let move_up = visual
        .debug_bounds("browser-section-move-up-1")
        .expect("move devices up");
    visual.simulate_mouse_down(move_up.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    // Verify saved preferences on disk keep existing custom place alongside sidebar config.
    let saved = hex_preferences::load(&config).unwrap();
    assert_eq!(saved.additional(), std::slice::from_ref(&custom_place));
    assert!(saved.sidebar_section_hidden(hex_preferences::BrowserSidebarSection::Projects));
    assert_eq!(
        saved.sidebar_section_icon(hex_preferences::BrowserSidebarSection::Devices),
        Some("cassette")
    );
    assert_eq!(
        saved.sidebar_order(),
        &[
            hex_preferences::BrowserSidebarSection::All,
            hex_preferences::BrowserSidebarSection::Devices,
            hex_preferences::BrowserSidebarSection::Samples,
            hex_preferences::BrowserSidebarSection::Projects,
            hex_preferences::BrowserSidebarSection::Plugins,
        ]
    );

    // Restart from disk: Projects stays hidden, Devices keeps cassette icon & moved above Samples.
    let (reopened_handle, reopened) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let reopened_visual = &mut VisualTestContext::from_window(reopened_handle, cx);
    reopened_visual.run_until_parked();
    assert!(
        reopened_visual
            .debug_bounds("browser-section-projects")
            .is_none()
    );
    let devices_bounds = reopened_visual
        .debug_bounds("browser-section-devices")
        .unwrap();
    let samples_bounds = reopened_visual
        .debug_bounds("browser-section-samples")
        .unwrap();
    assert!(
        devices_bounds.top() < samples_bounds.top(),
        "reordered section must stay above samples after restart"
    );
    reopened.read_with(reopened_visual, |view, _| {
        assert_eq!(
            view.browser.layout.section_icon_path(1),
            "icons/browser-place/cassette.svg"
        );
    });

    // Guard last visible section: hiding 3 more sections leaves 1 visible; attempting to hide
    // the final visible section is refused cleanly.
    let gear = reopened_visual.debug_bounds("browser-control-⚙").unwrap();
    reopened_visual.simulate_click(gear.center(), Modifiers::default());
    reopened_visual.run_until_parked();
    for idx in [0, 1, 4] {
        let sel = format!("browser-section-visibility-{idx}");
        let bounds = reopened_visual
            .debug_bounds(Box::leak(sel.into_boxed_str()))
            .unwrap();
        reopened_visual.simulate_click(bounds.center(), Modifiers::default());
        reopened_visual.run_until_parked();
    }
    // Only All (index 3) remains visible; clicking its toggle must be refused.
    let last = reopened_visual
        .debug_bounds("browser-section-visibility-3")
        .unwrap();
    reopened_visual.simulate_click(last.center(), Modifiers::default());
    reopened_visual.run_until_parked();
    assert!(
        reopened_visual
            .debug_bounds("browser-section-all")
            .is_some(),
        "last visible section cannot be hidden"
    );
    // Keep compiler happy about editor binding used earlier.
    let _ = editor;
}

fn settle_browser_window(editor: &gpui::Entity<EditorView>, visual: &mut VisualTestContext) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        let ready = editor.update(visual, |view, cx| {
            view.tick(cx);
            view.state.is_some()
                && !view.browser.preferences_loading
                && !view.browser.places_save_in_flight
                && view.browser.pending_places_save.is_none()
        });
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "browser window did not settle"
        );
        std::thread::yield_now();
    }
}

#[gpui::test]
fn drag_dropping_samples_and_devices_onto_collection_adds_displays_and_persists(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let samples = dir.0.join("icon-home").join("Music");
    std::fs::create_dir_all(&samples).unwrap();
    let kick = samples.join("kick.wav");
    std::fs::write(&kick, minimal_wav()).unwrap();

    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    settle_browser_window(&editor, &mut visual);

    // 1. Load sample catalog and place listing, then drag `kick.wav` onto collection 0 (`favorites`).
    let catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    let listing = hex_library::scan_directory(&samples).unwrap();
    let kick_index = listing
        .entries
        .iter()
        .position(|entry| entry.path == kick)
        .expect("kick in listing");
    editor.update(&mut visual, |view, cx| {
        view.browser.directory = samples.clone();
        view.browser.listing = Some(listing);
        view.browser.section = BrowserSection::Place(samples.clone());
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        cx.notify();
    });
    visual.run_until_parked();

    let entry_selector: &'static str =
        Box::leak(format!("browser-entry-{kick_index}").into_boxed_str());
    enum BeforeRelease {
        Keep,
        Reorder,
        Hide,
    }
    let drop_on_first =
        |visual: &mut VisualTestContext, selector: &'static str, change: BeforeRelease| {
            let start = visual
                .debug_bounds(selector)
                .expect("rendered browser row")
                .center();
            let target = visual
                .debug_bounds("browser-collection-0")
                .unwrap()
                .center();
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                start + gpui::point(px(12.0), px(0.0)),
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            visual.simulate_mouse_move(target, Some(MouseButton::Left), Modifiers::default());
            if matches!(change, BeforeRelease::Keep) {
                visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            } else {
                visual.update(|window, cx| {
                    editor.update(cx, |view, cx| {
                        if matches!(change, BeforeRelease::Hide) {
                            assert!(view.set_browser_collection_enabled(0, false, cx));
                        } else {
                            assert!(view.reorder_browser_collection(0, 1, cx));
                        }
                    });
                    window.dispatch_input(
                        gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                            position: target,
                            button: MouseButton::Left,
                            modifiers: Modifiers::default(),
                            click_count: 1,
                        }),
                        cx,
                    );
                });
            }
            visual.run_until_parked();
        };
    drop_on_first(&mut visual, entry_selector, BeforeRelease::Hide);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.collection_item_counts(0),
            (0, 0),
            "sample entered a hidden collection"
        );
        assert!(view.browser.active_audio_drag.is_none());
        assert!(view.set_browser_collection_enabled(0, true, cx));
        cx.notify();
    });
    visual.run_until_parked();
    drop_on_first(&mut visual, entry_selector, BeforeRelease::Reorder);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(view.browser.layout.collection_name(0), Some("inspiration"));
        assert_eq!(
            view.collection_item_counts(0),
            (0, 0),
            "sample entered the replacement collection"
        );
        assert_eq!(view.collection_item_counts(1), (0, 0));
        assert!(view.browser.active_audio_drag.is_none());
        assert!(view.reorder_browser_collection(1, 0, cx));
        cx.notify();
    });
    visual.run_until_parked();
    drop_on_first(&mut visual, entry_selector, BeforeRelease::Keep);

    editor.read_with(&visual, |view, _| {
        assert!(view.browser.active_audio_drag.is_none());
        assert_eq!(view.collection_item_counts(0), (1, 0));
        assert_eq!(view.status.as_str(), "added to favorites");
    });

    // Dropping the same sample again is idempotent.
    let retained = editor.read_with(&visual, |view, _| view.sample_catalog_snapshot().0);
    drop_on_first(&mut visual, entry_selector, BeforeRelease::Keep);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.collection_item_counts(0), (1, 0));
        assert_eq!(view.status.as_str(), "already in favorites");
        assert!(
            Arc::ptr_eq(&retained, &view.sample_catalog_snapshot().0),
            "duplicate drop copied the retained catalog"
        );
    });

    // Path equality ignores repeated separators, but the catalog validates encoded length.
    let mut oversized = kick.parent().unwrap().as_os_str().to_os_string();
    oversized.push("/".repeat(32_768));
    oversized.push(kick.file_name().unwrap());
    let oversized = std::path::PathBuf::from(oversized);
    assert_eq!(oversized, kick);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.add_sample_to_collection(&oversized, 0, cx),
            Err("sample path exceeds size limit")
        );
    });

    // 2. Switch to Devices and drag the first native device onto collection 0 (`favorites`).
    editor.update(&mut visual, |view, cx| {
        view.select_browser_source(BrowserSection::Instruments, cx);
        cx.notify();
    });
    visual.run_until_parked();

    let (first_class, first_entry) = editor.read_with(&visual, |view, cx| {
        view.browser_visible_devices(cx)
            .into_iter()
            .next()
            .expect("at least one native browser device")
    });
    let class_label = match first_class {
        hex_engine::NativeDeviceClass::MidiProcessor => "midi",
        hex_engine::NativeDeviceClass::Instrument => "instrument",
        hex_engine::NativeDeviceClass::Effect => "effect",
    };
    let device_selector: &'static str = Box::leak(
        format!(
            "browser-device-{class_label}-{}",
            first_entry.type_id.as_str().unwrap()
        )
        .into_boxed_str(),
    );
    drop_on_first(&mut visual, device_selector, BeforeRelease::Reorder);
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.collection_item_counts(0),
            (0, 0),
            "device entered the replacement collection"
        );
        assert_eq!(view.collection_item_counts(1), (1, 0));
        assert!(view.device_panel.active_native_drag.is_none());
        assert!(view.reorder_browser_collection(1, 0, cx));
        cx.notify();
    });
    visual.run_until_parked();
    drop_on_first(&mut visual, device_selector, BeforeRelease::Keep);

    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.active_native_drag.is_none());
        assert_eq!(view.collection_item_counts(0), (2, 0));
        assert_eq!(view.status.as_str(), "added to favorites");
    });

    // 3. Open `favorites` and verify both the sample and the device appear together.
    let fav_row = visual.debug_bounds("browser-collection-0").unwrap();
    visual.simulate_mouse_down(fav_row.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    assert!(visual.debug_bounds("browser-collection-empty").is_none());
    assert!(
        visual.debug_bounds(device_selector).is_some(),
        "dropped native device must render inside the collection results"
    );
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        let devices = view.browser_visible_devices(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, kick);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].0, first_class);
        assert_eq!(devices[0].1.type_id, first_entry.type_id);
    });

    // 4. Wait for browser.json save, then restart and verify persisted device membership renders.
    settle_browser_window(&editor, &mut visual);
    let (reopened_handle, reopened) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let reopened_visual = &mut VisualTestContext::from_window(reopened_handle, cx);
    settle_browser_window(&reopened, reopened_visual);
    reopened.update(reopened_visual, |view, cx| {
        view.select_browser_source(BrowserSection::Collection(0), cx);
        cx.notify();
    });
    reopened_visual.run_until_parked();
    assert!(
        reopened_visual.debug_bounds(device_selector).is_some(),
        "persisted native device must render in collection after restart"
    );
    reopened.read_with(reopened_visual, |view, cx| {
        let devices = view.browser_visible_devices(cx);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].0, first_class);
        assert_eq!(devices[0].1.type_id, first_entry.type_id);
    });
}

#[gpui::test]
fn collection_rename_and_add_accept_all_shortcut_characters_and_submit_with_enter(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    settle_browser_window(&editor, &mut visual);

    // 1. Trigger rename via the real collection menu action and verify immediate focus.
    editor.update(&mut visual, |view, cx| {
        let index = 0;
        let _ = index;
        assert_eq!(view.browser.layout.collection_name(0), Some("favorites"));
        cx.notify();
    });
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.perform_browser_collection_action(
                &view.browser.layout.collections[0].target(0),
                crate::editor::browser::CollectionMenuAction::BeginRename,
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();

    visual.update(|window, cx| {
        editor.read_with(cx, |view, cx| {
            assert!(
                view.browser_inline_text_focused(window, cx),
                "rename input must be focused immediately after BeginRename"
            );
        });
    });

    // Type characters bound to editor/browser shortcuts (`s`, `t`, `d`, `i`, `g`, `x`, `z`, `v`,
    // `a`, `b`, `r`, `f`, `l`, `m`, `space`, `0`, `1`) and submit with `enter`.
    visual.simulate_keystrokes("s t d i g x z v a b r f l m space 0 1 enter");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(view.browser.layout.collection_rename_input.is_none());
        assert_eq!(
            view.browser.layout.collection_name(0),
            Some("stdigxzvabrflm 01")
        );
    });

    // 2. Escape cancels an in-progress rename without modifying the collection name.
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            view.perform_browser_collection_action(
                &view.browser.layout.collections[1].target(1),
                crate::editor::browser::CollectionMenuAction::BeginRename,
                window,
                cx,
            );
        });
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("a b c escape");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(view.browser.layout.collection_rename_input.is_none());
        assert_eq!(view.browser.layout.collection_name(1), Some("inspiration"));
    });

    // 3. Adding a new collection from the tag editor also accepts shortcut letters and Enter.
    let toggle_btn = visual
        .debug_bounds("browser-control-⋯")
        .expect("tag editor toggle");
    visual.simulate_click(toggle_btn.center(), Modifiers::default());
    visual.run_until_parked();

    let add_btn = visual
        .debug_bounds("browser-collection-add")
        .expect("new collection button");
    visual.simulate_mouse_down(add_btn.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    visual.simulate_keystrokes("s t d space f x enter");
    visual.run_until_parked();

    editor.read_with(&visual, |view, _| {
        assert!(view.browser.layout.collection_add_input.is_none());
        assert_eq!(view.browser.layout.collection_name(3), Some("std fx"));
    });
}

#[gpui::test]
fn collections_edit_mode_caps_at_eight_toggles_visibility_and_persists(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let recent = dir.0.join("recent.json");
    let (handle, editor) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let mut visual = VisualTestContext::from_window(handle, cx);
    settle_browser_window(&editor, &mut visual);

    let press_replaced_row = |visual: &mut VisualTestContext, selector: &'static str| {
        let position = visual.debug_bounds(selector).unwrap().center();
        visual.update(|window, cx| {
            let expected = editor.update(cx, |view, cx| {
                assert!(view.reorder_browser_collection(0, 1, cx));
                view.browser.section.clone()
            });
            window.dispatch_input(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            editor.update(cx, |view, cx| {
                assert_eq!(view.browser.section, expected, "stale press changed source");
                assert!(
                    view.browser.layout.collections[0].enabled,
                    "stale press hid replacement"
                );
                assert!(view.reorder_browser_collection(1, 0, cx));
                cx.notify();
            });
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    press_replaced_row(&mut visual, "browser-collection-0");

    // Select collection 0 (`favorites`) so we verify disabling the active collection reconciles cleanly.
    let fav_row = visual.debug_bounds("browser-collection-0").unwrap();
    visual.simulate_mouse_down(fav_row.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.section, BrowserSection::Collection(0));
    });

    // 1. Edit toggle is hidden until hovering the collections heading, then enters edit mode:
    // 3 existing toggles + 5 preset slots = 8 total.
    assert!(
        visual.debug_bounds("browser-collections-edit").is_none(),
        "collections edit toggle should stay hidden until the heading is hovered"
    );
    let collections_heading = visual
        .debug_bounds("browser-picker-heading-collections")
        .expect("collections heading");
    visual.simulate_mouse_move(collections_heading.center(), None, Modifiers::default());
    visual.run_until_parked();
    let edit_btn = visual
        .debug_bounds("browser-collections-edit")
        .expect("collections edit toggle revealed on heading hover");
    visual.simulate_mouse_down(edit_btn.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    for idx in 0..3 {
        let sel: &'static str =
            Box::leak(format!("browser-collection-toggle-{idx}").into_boxed_str());
        assert!(visual.debug_bounds(sel).is_some(), "missing toggle {idx}");
    }
    for slot in 0..5 {
        let sel: &'static str =
            Box::leak(format!("browser-collection-preset-{slot}").into_boxed_str());
        assert!(
            visual.debug_bounds(sel).is_some(),
            "missing preset slot {slot}"
        );
    }
    assert!(visual.debug_bounds("browser-collection-preset-5").is_none());

    press_replaced_row(&mut visual, "browser-collection-toggle-0");

    // 2. Enable preset slot 0, then click its name in edit mode to rename it to "drums".
    let preset_0 = visual.debug_bounds("browser-collection-preset-0").unwrap();
    visual.simulate_mouse_down(preset_0.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.layout.collections.len(), 4);
        assert!(view.browser.layout.collections[3].enabled);
    });
    assert!(visual.debug_bounds("browser-collection-preset-4").is_none());

    let rename_3 = visual.debug_bounds("browser-collection-rename-3").unwrap();
    visual.simulate_mouse_down(rename_3.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_keystrokes("d r u m s enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.layout.collection_name(3), Some("drums"));
    });

    // 3. Disable active collection 0 (`favorites`); active section must fall back cleanly.
    let toggle_0 = visual.debug_bounds("browser-collection-toggle-0").unwrap();
    visual.simulate_mouse_down(toggle_0.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.browser.layout.collections[0].enabled);
        assert_ne!(view.browser.section, BrowserSection::Collection(0));
    });

    // 4. Exit edit mode: disabled collection 0 is hidden, enabled collections stay visible,
    // and leaving the heading hides the edit toggle again.
    let done_btn = visual
        .debug_bounds("browser-collections-edit")
        .expect("done toggle stays visible while editing");
    visual.simulate_mouse_down(done_btn.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-collection-0").is_none());
    let col_1 = visual.debug_bounds("browser-collection-1").unwrap();
    assert!(visual.debug_bounds("browser-collection-2").is_some());
    assert!(visual.debug_bounds("browser-collection-3").is_some());
    visual.simulate_mouse_move(col_1.center(), None, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("browser-collections-edit").is_none(),
        "collections edit toggle hides again once the pointer leaves the heading"
    );

    // 5. Creating up to 8 collections succeeds, and the 9th is refused.
    editor.update(&mut visual, |view, cx| {
        for i in 4..8 {
            assert!(
                view.create_browser_collection(
                    &format!("slot {i}"),
                    hex_project::ElementColor::Blue,
                    cx
                )
                .is_ok()
            );
        }
        assert!(
            view.create_browser_collection("ninth", hex_project::ElementColor::Gray, cx)
                .is_err()
        );
        cx.notify();
    });
    settle_browser_window(&editor, &mut visual);

    // 6. Restart preserves enabled/disabled flags and collection names from browser.json.
    let (reopened_handle, reopened) = place_icon_preferences_window(cx, &dir, &config, &recent);
    let reopened_visual = &mut VisualTestContext::from_window(reopened_handle, cx);
    settle_browser_window(&reopened, reopened_visual);
    assert!(
        reopened_visual
            .debug_bounds("browser-collection-0")
            .is_none()
    );
    assert!(
        reopened_visual
            .debug_bounds("browser-collection-3")
            .is_some()
    );
    reopened.read_with(reopened_visual, |view, _| {
        assert_eq!(view.browser.layout.collections.len(), 8);
        assert!(!view.browser.layout.collections[0].enabled);
        assert!(view.browser.layout.collections[3].enabled);
        assert_eq!(view.browser.layout.collection_name(3), Some("drums"));
    });
}

#[gpui::test]
fn queued_collection_delete_cannot_remove_the_new_occupant_of_a_sidebar_row(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let config = dir.0.join("browser.json");
    let (handle, editor) =
        place_icon_preferences_window(cx, &dir, &config, &dir.0.join("recent.json"));
    let mut visual = VisualTestContext::from_window(handle, cx);
    settle_browser_window(&editor, &mut visual);
    let open_delete = |visual: &mut VisualTestContext| {
        let row = visual.debug_bounds("browser-collection-0").unwrap();
        visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::default());
        visual.simulate_keystrokes("up");
        editor.read_with(visual, |view, _| {
            let menu = view.interaction.context_menu.as_ref().unwrap();
            assert_eq!(menu.items[menu.selected].label, "delete collection");
        });
    };
    open_delete(&mut visual);
    visual.update(|window, cx| {
        editor.update(cx, |view, cx| {
            assert!(view.reorder_browser_collection(0, 1, cx));
        });
        // The key reaches the painted popup before the sidebar redraws.
        window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.layout.collection_name(0), Some("inspiration"));
        assert_eq!(view.browser.layout.collection_name(1), Some("favorites"));
    });
    open_delete(&mut visual);
    editor.update(&mut visual, |view, cx| {
        assert!(view.reorder_browser_collection(0, 1, cx));
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.context_menu.is_none())
    });
    open_delete(&mut visual);
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.layout.collection_name(0), Some("inspiration"));
        assert_eq!(view.browser.layout.collections.len(), 2);
    });
}

#[gpui::test]
fn collection_rename_enter_follows_its_original_collection_and_refuses_replacement(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    for editing in [false, true] {
        let dir = PreferencesTestDirectory::new();
        let (handle, editor) = place_icon_preferences_window(
            cx,
            &dir,
            &dir.0.join("browser.json"),
            &dir.0.join("recent.json"),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        settle_browser_window(&editor, &mut visual);
        let begin = |visual: &mut VisualTestContext, index: usize, draft: &str| {
            visual.update(|window, cx| {
                editor.update(cx, |view, cx| {
                    view.browser.layout.collections_editing = editing;
                    view.perform_browser_collection_action(
                        &view.browser.layout.collections[index].target(index),
                        crate::editor::browser::CollectionMenuAction::BeginRename,
                        window,
                        cx,
                    );
                });
            });
            visual.run_until_parked();
            visual.simulate_input(draft);
        };
        begin(&mut visual, 0, "drums");
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                assert!(view.reorder_browser_collection(0, 1, cx))
            });
            window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.browser.layout.collection_name(0), Some("inspiration"));
            assert_eq!(view.browser.layout.collection_name(1), Some("drums"));
        });

        begin(&mut visual, 0, "retired");
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                assert!(view.delete_browser_collection(0, cx));
                let fresh = view
                    .create_browser_collection("inspiration", hex_project::ElementColor::Blue, cx)
                    .unwrap();
                assert!(view.reorder_browser_collection(fresh, 0, cx));
            });
            window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.browser.layout.collection_name(0), Some("inspiration"));
            assert!(view.browser.layout.collection_rename_input.is_none());
        });
    }
}

#[gpui::test]
fn enter_inserts_the_selected_collection_file_after_rescanning(cx: &mut TestAppContext) {
    use hex_library::catalog::{ScanControl, scan_samples_with};
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, directory, path) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let roots = std::slice::from_ref(&directory.0);
    let earlier = directory.0.join("earlier.wav");
    let mut initial = scan_samples(roots).catalog;
    for member in [&path, &earlier] {
        initial.add_to_collection("favorites", member).unwrap();
    }
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.browser.auto_audition = false;
        view.select_browser_source(BrowserSection::Collection(0), cx);
        view.apply_sample_catalog(initial, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(row.center(), Modifiers::default());
    assert_eq!(
        editor.read_with(&visual, |v, cx| v.browser_selected_sample(cx)),
        Some(path.clone())
    );
    let refresh = |visual: &mut VisualTestContext| {
        editor.update(visual, |view, cx| {
            let refreshed = scan_samples_with(
                roots,
                ScanControl {
                    previous: Some(&view.browser.samples.catalog),
                    ..ScanControl::default()
                },
            );
            assert!(view.apply_sample_catalog(refreshed.catalog, cx));
            cx.notify();
        });
        visual.run_until_parked();
    };
    std::fs::copy(&path, &earlier).unwrap();
    refresh(&mut visual);
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        assert!(
            matches!(view.test_probes.last_enqueued_import_to_track.as_ref(),
            Some((source, target, _, _)) if source == &path && *target == track),
            "unexpected sample import: {:?}",
            view.test_probes.last_enqueued_import_to_track
        );
    });
    std::fs::remove_file(&path).unwrap();
    refresh(&mut visual);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_selected_item(cx), None);
        assert!(!view.browser.results_focused);
    });
}
