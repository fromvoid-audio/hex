//! Rendered GPUI tests for the top tag selector and combined filtering (#2666).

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
fn top_tag_selector_combines_within_group_or_across_group_and_descendants_query_and_hide_show(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let samples = dir.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();
    let kick_loop = samples.join("kick-loop.wav");
    let snare_oneshot = samples.join("snare-shot.wav");
    let pad_loop = samples.join("pad-loop.wav");
    for path in [&kick_loop, &snare_oneshot, &pad_loop] {
        std::fs::write(path, minimal_wav()).unwrap();
    }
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

    // Seed catalog with hierarchical taxonomy + assigned tags.
    let mut catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    catalog.define_tag("sample", None).unwrap();
    catalog.define_tag("kick", Some("sample")).unwrap();
    catalog.add_tag(&kick_loop, "kick").unwrap();
    catalog.add_tag(&kick_loop, "loop").unwrap();
    catalog.add_tag(&snare_oneshot, "sample").unwrap();
    catalog.add_tag(&snare_oneshot, "one shot").unwrap();
    catalog.add_tag(&pad_loop, "loop").unwrap();
    catalog.add_to_collection("favorites", &kick_loop).unwrap();
    catalog
        .add_to_collection("favorites", &snare_oneshot)
        .unwrap();

    editor.update(&mut visual, |view, cx| {
        view.browser.section = BrowserSection::Samples;
        view.browser.samples.replace(catalog);
        cx.notify();
    });
    visual.run_until_parked();

    // 1. Click "sample" chip in group 0 (content): matches kick_loop (descendant "kick"!) AND snare_oneshot.
    let sample_chip = visual
        .debug_bounds("browser-tag-chip-0-sample")
        .expect("sample tag chip");
    visual.simulate_mouse_down(
        sample_chip.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e.path == kick_loop));
        assert!(entries.iter().any(|e| e.path == snare_oneshot));
    });

    // 2. Click "loop" chip in group 1 (type): AND across groups narrows to kick_loop only!
    let loop_chip = visual
        .debug_bounds("browser-tag-chip-1-loop")
        .expect("loop tag chip");
    visual.simulate_mouse_down(loop_chip.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, kick_loop);
    });

    // 3. Also click "one shot" in group 1 (type): OR within group 1 widens back to kick_loop + snare_oneshot!
    let oneshot_chip = visual
        .debug_bounds("browser-tag-chip-1-one shot")
        .expect("one shot tag chip");
    visual.simulate_mouse_down(
        oneshot_chip.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_entries(cx).len(), 2);
        assert_eq!(view.browser.samples.active_tag_count(), 3);
    });

    // 4. Hide and re-show browser retains active tag filters.
    editor.update_in(&mut visual, |view, window, cx| {
        view.toggle_browser(window, cx);
        view.toggle_browser(window, cx);
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.samples.active_tag_count(), 3);
        assert_eq!(view.browser_visible_entries(cx).len(), 2);
    });

    // 5. Clicking "clear" clears all active tag filters cleanly.
    let clear_btn = visual
        .debug_bounds("browser-tag-clear")
        .expect("clear tag filters button");
    visual.simulate_mouse_down(clear_btn.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.samples.active_tag_count(), 0);
        assert!(!view.browser.samples.has_active_tags());
    });
    editor.update(&mut visual, |view, _| {
        let samples = &mut view.browser.samples;
        assert_eq!(samples.visible_collection("", "favorites").len(), 2);
        samples.toggle_group_tag(1, "loop");
        let filtered = samples.visible_collection("", "favorites");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].path, kick_loop);
        samples.clear_active_tags();
        assert_eq!(samples.visible_collection("", "favorites").len(), 2);
    });
}

#[gpui::test]
fn custom_top_tag_selector_filters_samples_devices_plugins_folders_and_presets(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let samples = dir.0.join("samples");
    let tagged_dir = samples.join("vintage-kit");
    let untagged_dir = samples.join("plain-kit");
    std::fs::create_dir_all(&tagged_dir).unwrap();
    std::fs::create_dir_all(&untagged_dir).unwrap();
    let tagged_wav = samples.join("synth-bass.wav");
    let untagged_wav = samples.join("dry-click.wav");
    let tagged_preset = samples.join("warm.hexpreset");
    let untagged_preset = samples.join("plain.hexpreset");
    for path in [&tagged_wav, &untagged_wav] {
        std::fs::write(path, minimal_wav()).unwrap();
    }
    for path in [&tagged_preset, &untagged_preset] {
        std::fs::write(path, b"{}").unwrap();
    }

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

    let plugin_a = dir.0.join("Vintage.vst3");
    let plugin_b = dir.0.join("Modern.vst3");
    let make_plugin = |path: &std::path::Path, cid_byte: u8, name: &str| {
        serde_json::from_value(serde_json::json!({
            "profile":"explicit-user-trusted-macos-factory-only","request":1,"generation":1,
            "receipt_sha256":"a".repeat(64),"helper_sha256":"b".repeat(64),
            "bundle":{"supplied_path":path,"canonical_path":path,"info_sha256":"c".repeat(64)},
            "executable":{"relative_path":"Contents/MacOS/Mod","sha256":"d".repeat(64),"image":"thin_arm64"},
            "bundle_identifier":"org.hex.test","interruption":null,"error":null,"stdout":"","stderr":"",
            "cleanup":{"direct_reaped":true,"direct_exit_code":0,"direct_exit_signal":null,"custody_lost":false,"cleanup_unconfirmed":false,
              "exit_observed_before_signals":true,"original_group_term":{"status":"absent"},"original_group_kill":{"status":"absent"},"direct_kill":null,"descendants":"unknown","pending":false},
            "discovery":{"request":1,"sdk":"3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96","public_sdk":"586dc5e6c8012c3e4b01c79389375cbe96bdb1da","platform":"darwin-arm64",
              "factory_flags":0,"vendor":"Vendor","url":"","email":"","classes":[{"cid":vec![cid_byte;16],"cardinality":1,"category":"Audio Module Class","name":name,"class_flags":null,"class_version":null,"class_sdk_version":null}]}
        })).unwrap()
    };
    let mut plugin_catalog = hex_plugin_catalog::Catalog::default();
    plugin_catalog
        .record(
            plugin_a.clone(),
            Ok((make_plugin(&plugin_a, 1, "Vintage Synth"), "e".repeat(40))),
        )
        .unwrap();
    plugin_catalog
        .record(
            plugin_b.clone(),
            Ok((make_plugin(&plugin_b, 2, "Modern Utility"), "f".repeat(40))),
        )
        .unwrap();

    let mut catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    catalog.define_tag("synths", None).unwrap();
    catalog.define_tag("vintage", Some("synths")).unwrap();
    catalog.add_tag(&tagged_wav, "vintage").unwrap();
    catalog.add_tag(&tagged_dir, "vintage").unwrap();
    catalog.add_tag(&tagged_preset, "vintage").unwrap();
    catalog
        .add_item_tag("device:instrument:hex.instrument.sampler", "vintage")
        .unwrap();
    let plugin_a_key =
        super::super::plugin_tag_key(&plugin_a, &hex_plugin_catalog::RowClass::Vst3([1u8; 16]));
    catalog.add_item_tag(&plugin_a_key, "vintage").unwrap();

    let listing = hex_library::scan_directory(&samples).unwrap();
    editor.update(&mut visual, |view, cx| {
        view.browser.directory = samples.clone();
        view.browser.listing = Some(listing);
        view.browser.section = BrowserSection::Samples;
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        view.apply_plugin_catalog(plugin_catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();
    // Collapse built-in groups 0..2 and scroll tag selector so custom group 6 is inside its viewport.
    for selector in ["browser-tag-group-0", "browser-tag-group-1"] {
        let b = visual.debug_bounds(selector).unwrap();
        visual.simulate_mouse_down(b.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    let selector_bounds = visual.debug_bounds("browser-tag-selector").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: selector_bounds.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-200.0))),
        ..Default::default()
    });
    visual.run_until_parked();

    // Custom group (index 6) and its hierarchical chips render in the top tag selector!
    assert!(visual.debug_bounds("browser-tag-group-6").is_some());
    let synths_chip = visual
        .debug_bounds("browser-tag-chip-6-synths")
        .expect("parent custom tag chip in top selector");
    assert!(visual.debug_bounds("browser-tag-chip-6-vintage").is_some());

    // Clicking parent custom tag `synths` filters ALL browser item kinds via descendant `vintage`:
    visual.simulate_mouse_down(
        synths_chip.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();

    // 1. Samples section matches tagged_wav only.
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, tagged_wav);
    });

    // 2. Devices section matches ONLY Sampler.
    editor.update(&mut visual, |view, cx| {
        view.browser.section = BrowserSection::Instruments;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let devices = view.browser_visible_devices(cx);
        assert_eq!(devices.len(), 1);
        assert_eq!(
            devices[0].1.type_id.as_str().ok(),
            Some("hex.instrument.sampler")
        );
    });

    // 3. VST3 Plugins section matches ONLY Vintage Synth.
    editor.update(&mut visual, |view, cx| {
        view.browser.section = BrowserSection::Plugins;
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let plugins = view.browser_visible_plugins(cx);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].name, "Vintage Synth");
    });

    // 4. Place section matches tagged sample, folder, and preset (and excludes untagged ones).
    editor.update(&mut visual, |view, cx| {
        view.browser.section = BrowserSection::Place(samples.clone());
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let entries = view.browser_visible_entries(cx);
        assert!(entries.iter().any(|e| e.path == tagged_wav));
        assert!(entries.iter().any(|e| e.path == tagged_dir));
        assert!(entries.iter().any(|e| e.path == tagged_preset));
        assert!(!entries.iter().any(|e| e.path == untagged_wav));
        assert!(!entries.iter().any(|e| e.path == untagged_dir));
        assert!(!entries.iter().any(|e| e.path == untagged_preset));
    });

    // Clearing active tags restores full unfiltered listings.
    let clear = visual.debug_bounds("browser-tag-clear").unwrap();
    visual.simulate_mouse_down(clear.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert!(!view.browser.samples.has_active_tags());
        assert!(view.browser_visible_entries(cx).len() >= 6);
    });
}
