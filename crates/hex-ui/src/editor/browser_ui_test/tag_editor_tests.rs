//! Rendered GPUI tests for the inline mini tag strip, vertical resize, and full tag editor (#2667).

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
fn inline_and_full_tag_editors_share_canonical_state_support_bulk_and_resize_without_moving_audition(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let samples = dir.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let kick = samples.join("kick.wav");
    let snare = samples.join("snare.wav");
    std::fs::write(&kick, minimal_wav()).unwrap();
    std::fs::write(&snare, minimal_wav()).unwrap();

    let handle = *cx.add_window(|_, _| Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_browser_directory(
                    window,
                    cx,
                    Service::new(48_000, 16, 8_000_000).unwrap(),
                    &dir.0,
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();

    let catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    let listing = hex_library::scan_directory(&samples).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.browser.directory = samples.clone();
        view.browser.listing = Some(listing);
        view.browser.section = BrowserSection::Place(samples.clone());
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        view.browser.selected_index = 0;
        cx.notify();
    });
    visual.run_until_parked();

    // 1. Open full right-side tag editor and click checkbox for "loop" (group 1).
    let toggle_btn = visual
        .debug_bounds("browser-control-⋯")
        .expect("tag editor toggle");
    visual.simulate_click(toggle_btn.center(), Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-tag-editor").is_some());

    editor.update(&mut visual, |view, cx| {
        assert!(view.add_sample_tag(&kick, "retained", cx).unwrap());
        cx.notify();
    });
    let mut stale_edits = Vec::new();
    for selector in [
        "browser-tag-editor-toggle-1-loop",
        "browser-mini-tag-remove-retained",
        "browser-collection-assign-0",
    ] {
        let kick_row = visual.debug_bounds("browser-entry-0").unwrap();
        visual.simulate_click(kick_row.center(), Modifiers::default());
        visual.run_until_parked();
        let position = visual.debug_bounds(selector).unwrap().center();
        let snapshot =
            editor.read_with(&visual, |view, _| Arc::clone(&view.browser.samples.catalog));
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
            assert!(editor.read(cx).browser_selected_item(cx).is_none());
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
        });
        visual.simulate_mouse_up(position, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            if *snapshot != *view.browser.samples.catalog {
                stale_edits.push(selector);
            }
        });
    }
    assert!(
        stale_edits.is_empty(),
        "retired controls changed the catalog: {stale_edits:?}"
    );
    editor.update(&mut visual, |view, cx| {
        assert!(view.remove_sample_tag(&kick, "retained", cx));
        cx.notify();
    });
    visual.run_until_parked();
    let mini_add = visual.debug_bounds("browser-mini-tag-add").unwrap();
    visual.simulate_click(mini_add.center(), Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(view.browser.layout.mini_tag_input.is_none())
    });
    let kick_row = visual.debug_bounds("browser-entry-0").unwrap();
    visual.simulate_click(kick_row.center(), Modifiers::default());
    visual.run_until_parked();
    let loop_checkbox = visual
        .debug_bounds("browser-tag-editor-toggle-1-loop")
        .expect("loop checkbox in full tag editor");
    visual.simulate_mouse_down(
        loop_checkbox.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();

    // Mini tag strip immediately reflects the assigned "loop" tag chip!
    let mini_chip = visual
        .debug_bounds("browser-mini-tag-remove-loop")
        .expect("mini tag chip for loop");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&kick)
                .unwrap()
                .contains("loop")
        );
    });

    // 2. Clicking the mini tag chip removes it from canonical state and full editor.
    visual.simulate_mouse_down(mini_chip.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("browser-mini-tag-remove-loop")
            .is_none()
    );
    editor.read_with(&visual, |view, _| {
        assert!(view.browser.samples.catalog.tags_for(&kick).is_none());
    });

    // 3. Atomic bulk mixed-state toggle across kick & snare assigns to both, then clears both,
    //    and preserves existing tags when an invalid label fails validation.
    editor.update(&mut visual, |view, cx| {
        view.add_sample_tag(&kick, "punchy", cx).unwrap();
        let pair = vec![kick.clone(), snare.clone()];
        assert!(view.bulk_toggle_sample_tag(&pair, "punchy", cx).unwrap());
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&snare)
                .unwrap()
                .contains("punchy")
        );
        assert!(view.bulk_toggle_sample_tag(&pair, "   ", cx).is_err());
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&kick)
                .unwrap()
                .contains("punchy")
        );
        assert!(view.bulk_toggle_sample_tag(&pair, "punchy", cx).unwrap());
        assert!(view.browser.samples.catalog.tags_for(&kick).is_none());
        assert!(view.browser.samples.catalog.tags_for(&snare).is_none());
        cx.notify();
    });
    visual.run_until_parked();

    // An open editor must pick up a custom tag added or removed while it is visible.
    let custom_tag = "browser-tag-editor-custom-test-tag";
    assert!(visual.debug_bounds(custom_tag).is_none());
    editor.update(&mut visual, |view, cx| {
        assert!(view.add_sample_tag(&kick, "test-tag", cx).unwrap());
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(custom_tag).is_some());
    editor.update(&mut visual, |view, cx| {
        assert!(view.remove_sample_tag(&kick, "test-tag", cx));
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(custom_tag).is_none());

    // A draft started on kick must never assign its text to a later selection.
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    click(&mut visual, "browser-entry-0");
    click(&mut visual, "browser-mini-tag-add");
    visual.simulate_input("kickonly");
    click(&mut visual, "browser-entry-1");
    if visual.debug_bounds("browser-mini-tag-input").is_some() {
        click(&mut visual, "browser-mini-tag-input");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
    }
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .browser
                .samples
                .catalog
                .tags_for(&snare)
                .is_some_and(|tags| tags.contains("kickonly")),
            "kick draft was saved to snare"
        );
    });
    click(&mut visual, "browser-mini-tag-add");
    visual.simulate_input("snareonly");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&snare)
                .is_some_and(|tags| tags.contains("snareonly"))
        );
        assert!(view.browser.samples.catalog.tags_for(&kick).is_none());
    });

    // 4. Dragging the mini tag resize divider upward expands ONLY the tag area;
    //    the bottom waveform/audition row stays pinned at identical height and bounds!
    let audition_before = visual
        .debug_bounds("browser-audition-row")
        .expect("audition row before resize");
    let preview_before = visual
        .debug_bounds("browser-selection-preview")
        .expect("preview before resize");
    let resize_handle = visual
        .debug_bounds("browser-mini-tags-resize")
        .expect("mini tags resize handle");
    let drag_target = point(
        resize_handle.center().x,
        resize_handle.center().y - px(48.0),
    );
    visual.simulate_mouse_down(
        resize_handle.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(drag_target, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(drag_target, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();

    let preview_after = visual
        .debug_bounds("browser-selection-preview")
        .expect("preview after resize");
    let audition_after = visual
        .debug_bounds("browser-audition-row")
        .expect("audition row after resize");
    assert!(
        preview_after.size.height > preview_before.size.height + px(20.0),
        "mini tag area must grow upward when divider is dragged up"
    );
    assert_eq!(
        audition_after, audition_before,
        "audition/waveform row must stay completely stationary and unresized"
    );
}

#[gpui::test]
fn universal_item_tagging_multi_selection_bulk_and_taxonomy_crud_ui(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let samples = dir.0.join("samples");
    let subfolder = samples.join("kits");
    std::fs::create_dir_all(&subfolder).unwrap();
    let kick = samples.join("kick.wav");
    let snare = samples.join("snare.wav");
    let preset = samples.join("warm.hexpreset");
    std::fs::write(&kick, minimal_wav()).unwrap();
    std::fs::write(&snare, minimal_wav()).unwrap();
    std::fs::write(&preset, b"{}").unwrap();

    let handle = *cx.add_window(|_, _| Empty);
    let editor = cx
        .update_window(handle, |_, window, cx| {
            window.replace_root(cx, |window, cx| {
                EditorView::new_for_test_with_browser_directory(
                    window,
                    cx,
                    Service::new(48_000, 16, 8_000_000).unwrap(),
                    &dir.0,
                )
            })
        })
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(gpui::size(px(1400.0), px(900.0)));
    visual.run_until_parked();

    let catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    let listing = hex_library::scan_directory(&samples).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.browser.directory = samples.clone();
        view.browser.listing = Some(listing);
        view.browser.section = BrowserSection::Place(samples.clone());
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        cx.notify();
    });
    visual.run_until_parked();

    let click_selector =
        |visual: &mut VisualTestContext, selector: &'static str, mods: Modifiers| {
            let bounds = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("missing selector {selector}"));
            visual.simulate_click(bounds.center(), mods);
            visual.run_until_parked();
        };
    click_selector(&mut visual, "browser-control-⋯", Modifiers::default());

    // 1. Tag a folder (entry 0 is `kits/` since directories sort first) and a preset (entry 3).
    click_selector(&mut visual, "browser-entry-0", Modifiers::default());
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-3-kick",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&subfolder)
                .is_some_and(|tags| tags.contains("kick")),
            "folder must accept tags"
        );
    });

    // Entry order: 0=kits/, 1=kick.wav, 2=snare.wav, 3=warm.hexpreset.
    click_selector(&mut visual, "browser-entry-3", Modifiers::default());
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-0-preset",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .browser
                .samples
                .catalog
                .tags_for(&preset)
                .is_some_and(|tags| tags.contains("preset"))
        );
    });
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-3-kick",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&preset)
                .is_some_and(|tags| tags.contains("kick")),
            "device preset must accept tags"
        );
    });

    // 2. Cmd+click multi-selection on kick.wav (1) and snare.wav (2) enables live bulk tagging.
    click_selector(&mut visual, "browser-entry-1", Modifiers::default());
    click_selector(
        &mut visual,
        "browser-entry-2",
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_selected_tag_targets(cx).len(), 2);
        assert_eq!(view.browser_selected_label(cx), "2 items selected");
    });
    // Tagging "loop" assigns to BOTH kick and snare; clicking again removes from BOTH.
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-1-loop",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&kick)
                .unwrap()
                .contains("loop")
        );
        assert!(
            view.browser
                .samples
                .catalog
                .tags_for(&snare)
                .unwrap()
                .contains("loop")
        );
    });
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-1-loop",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(view.browser.samples.catalog.tags_for(&kick).is_none());
        assert!(view.browser.samples.catalog.tags_for(&snare).is_none());
    });

    // 3. Switch to Devices section and tag a native instrument (Sampler) via editor + mini-tags.
    // Collapse built-in editor groups 0..5 so group 5 (`devices`) and custom taxonomy stay inside viewport.
    for selector in [
        "browser-tag-editor-group-0",
        "browser-tag-editor-group-1",
        "browser-tag-editor-group-2",
        "browser-tag-editor-group-3",
        "browser-tag-editor-group-4",
    ] {
        click_selector(&mut visual, selector, Modifiers::default());
    }
    editor.update(&mut visual, |view, cx| {
        view.browser.section = BrowserSection::Instruments;
        cx.notify();
    });
    visual.run_until_parked();
    click_selector(
        &mut visual,
        "browser-device-instrument-hex.instrument.sampler",
        Modifiers::default(),
    );
    click_selector(
        &mut visual,
        "browser-tag-editor-toggle-5-instrument",
        Modifiers::default(),
    );
    click_selector(&mut visual, "browser-mini-tag-add", Modifiers::default());
    visual.simulate_input("favorite-synth");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    let sampler_key = "device:instrument:hex.instrument.sampler";
    editor.read_with(&visual, |view, _| {
        let tags = view
            .browser
            .samples
            .catalog
            .tags_for_item(sampler_key)
            .expect("native device tags");
        assert!(tags.contains("instrument") && tags.contains("favorite-synth"));
    });

    // 4. Taxonomy Management UI: create root, add child, parent/child shorthand, rename,
    //    re-parent (to root and back), merge, and delete.
    click_selector(
        &mut visual,
        "browser-tag-editor-group-5",
        Modifiers::default(),
    );

    click_selector(&mut visual, "browser-tag-create", Modifiers::default());
    visual.simulate_input("synths");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("browser-tag-editor-custom-synths")
            .is_some()
    );

    click_selector(
        &mut visual,
        "browser-tag-add-child-synths",
        Modifiers::default(),
    );
    visual.simulate_input("acid");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.browser
                .samples
                .catalog
                .tag_taxonomy()
                .get("acid")
                .and_then(|p| p.as_deref()),
            Some("synths")
        );
    });

    // parent/child shorthand in `+ new tag…`.
    click_selector(&mut visual, "browser-tag-create", Modifiers::default());
    visual.simulate_input("perc/breaks");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.browser
                .samples
                .catalog
                .tag_taxonomy()
                .get("breaks")
                .and_then(|p| p.as_deref()),
            Some("perc")
        );
    });

    // Rename `acid` -> `tb303`.
    click_selector(&mut visual, "browser-tag-rename-acid", Modifiers::default());
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("tb303");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.browser
                .samples
                .catalog
                .tag_taxonomy()
                .get("tb303")
                .and_then(|p| p.as_deref()),
            Some("synths")
        );
    });

    // Re-parent `tb303` to top level, then under `perc`.
    click_selector(
        &mut visual,
        "browser-tag-reparent-tb303",
        Modifiers::default(),
    );
    click_selector(
        &mut visual,
        "browser-tag-reparent-root",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.browser.samples.catalog.tag_taxonomy().get("tb303"),
            Some(&None)
        );
    });
    click_selector(
        &mut visual,
        "browser-tag-reparent-tb303",
        Modifiers::default(),
    );
    click_selector(
        &mut visual,
        "browser-tag-reparent-to-perc",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.browser
                .samples
                .catalog
                .tag_taxonomy()
                .get("tb303")
                .and_then(|p| p.as_deref()),
            Some("perc")
        );
    });

    // Merge `tb303` into `synths`.
    click_selector(&mut visual, "browser-tag-merge-tb303", Modifiers::default());
    click_selector(
        &mut visual,
        "browser-tag-merge-to-synths",
        Modifiers::default(),
    );
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .browser
                .samples
                .catalog
                .tag_taxonomy()
                .contains_key("tb303")
        );
        assert!(
            view.browser
                .samples
                .catalog
                .tag_taxonomy()
                .contains_key("synths")
        );
    });

    // Delete `perc` -> promotes child `breaks` to top level.
    click_selector(&mut visual, "browser-tag-delete-perc", Modifiers::default());
    editor.read_with(&visual, |view, _| {
        assert!(
            !view
                .browser
                .samples
                .catalog
                .tag_taxonomy()
                .contains_key("perc")
        );
        assert_eq!(
            view.browser.samples.catalog.tag_taxonomy().get("breaks"),
            Some(&None)
        );
    });
}
