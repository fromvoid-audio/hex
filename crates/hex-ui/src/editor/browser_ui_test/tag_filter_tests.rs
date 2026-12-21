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
    catalog.define_tag("audio clip", None).unwrap();
    catalog.define_tag("kick", Some("audio clip")).unwrap();
    catalog.add_tag(&kick_loop, "kick").unwrap();
    catalog.add_tag(&kick_loop, "loop").unwrap();
    catalog.add_tag(&snare_oneshot, "audio clip").unwrap();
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

    for active in [true, false] {
        let chip = visual.debug_bounds("browser-tag-chip-0-sample").unwrap();
        visual.simulate_mouse_down(chip.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            assert_eq!(view.browser.samples.has_active_tags(), active);
            if active {
                assert_eq!(view.browser_visible_entries(cx).len(), 3);
            }
        });
    }
    // 1. Click "audio clip" chip in group 0 (content): matches kick_loop (descendant "kick"!) AND snare_oneshot.
    let clip_chip = visual
        .debug_bounds("browser-tag-chip-0-audio clip")
        .expect("audio clip tag chip");
    visual.simulate_mouse_down(clip_chip.center(), MouseButton::Left, Modifiers::default());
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
        samples.toggle_group_tag(0, "sample");
        assert_eq!(samples.visible_collection("", "favorites").len(), 2);
        assert!(
            samples
                .visible_collection("tag:preset", "favorites")
                .is_empty()
        );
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

    let other = dir.0.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let outside = other.join("outside.wav");
    let nested = untagged_dir.join("nested.wav");
    for path in [&outside, &nested] {
        std::fs::write(path, minimal_wav()).unwrap();
    }
    let mut catalog = scan_samples(&[samples.clone(), other.clone()]).catalog;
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

    // A folder listing can arrive before the background sample index.
    let project = samples.join("song.hex");
    let package = samples.join("voice.hexdevice");
    for path in [&project, &package] {
        std::fs::write(path, b"{}").unwrap();
    }
    let fresh = samples.join("fresh.wav");
    std::fs::write(&fresh, minimal_wav()).unwrap();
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
    editor.update(&mut visual, |view, cx| {
        view.browser.samples.toggle_group_tag(0, "sample");
        let files = view.browser_visible_entries(cx);
        assert_eq!(files.len(), 4, "{files:?}");
        for path in [&tagged_wav, &untagged_wav, &fresh, &nested] {
            assert!(files.iter().any(|entry| &entry.path == path));
        }
        view.browser.section = BrowserSection::Place(other);
        let entries = view.browser_visible_entries(cx);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, outside);
        view.browser.section = BrowserSection::Place(samples.clone());
        view.browser.samples.toggle_group_tag(0, "preset");
        assert_eq!(view.browser_visible_entries(cx).len(), 6);
        view.browser.samples.toggle_group_tag(0, "sample");
        let presets = view.browser_visible_entries(cx);
        assert_eq!(presets.len(), 2);
        assert!(
            presets
                .iter()
                .all(|e| e.kind == hex_library::EntryKind::DevicePreset)
        );
        for (tag, path) in [("project", &project), ("package", &package)] {
            view.browser.samples.clear_active_tags();
            view.browser.samples.toggle_group_tag(0, tag);
            let entries = view.browser_visible_entries(cx);
            assert_eq!(entries.len(), 1);
            assert_eq!(&entries[0].path, path);
        }
        view.browser.samples.clear_active_tags();
        view.browser.samples.toggle_group_tag(0, "folder");
        let folders = view.browser_visible_entries(cx);
        assert_eq!(folders.len(), 2);
        assert!(
            folders
                .iter()
                .all(|e| e.kind == hex_library::EntryKind::Directory)
        );
        view.browser.section = BrowserSection::All;
        assert!(view.browser_visible_plugins(cx).is_empty());
        assert!(view.browser_visible_devices(cx).is_empty());
        view.browser.samples.clear_active_tags();
        view.browser.samples.toggle_group_tag(0, "vst3");
        assert_eq!(view.browser_visible_plugins(cx).len(), 2);
        assert!(view.browser_visible_devices(cx).is_empty());
        assert!(view.browser_visible_entries(cx).is_empty());
        view.browser.samples.clear_active_tags();
        view.browser.samples.toggle_group_tag(0, "device");
        assert!(!view.browser_visible_devices(cx).is_empty());
        assert!(view.browser_visible_plugins(cx).is_empty());
    });
}

fn minimal_wav_header(sample_rate: u32, channels: u16, bit_depth: u16, frames: u32) -> Vec<u8> {
    let block_align = channels * (bit_depth / 8);
    let data_bytes = frames.saturating_mul(u32::from(block_align));
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36_u32.saturating_add(data_bytes)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bit_depth.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out
}

fn minimal_flac_header(sample_rate: u32, channels: u16, bit_depth: u16, frames: u64) -> Vec<u8> {
    let mut flac = vec![0_u8; 42];
    flac[0..4].copy_from_slice(b"fLaC");
    flac[4] = 0x80;
    flac[7] = 34;
    let ch_m1 = u32::from(channels - 1);
    let bps_m1 = u32::from(bit_depth - 1);
    flac[18] = (sample_rate >> 12) as u8;
    flac[19] = (sample_rate >> 4) as u8;
    flac[20] = (((sample_rate & 0x0f) << 4) | (ch_m1 << 1) | (bps_m1 >> 4)) as u8;
    flac[21] = (((bps_m1 & 0x0f) << 4) | ((frames >> 32) as u32 & 0x0f)) as u8;
    flac[22..26].copy_from_slice(&(frames as u32).to_be_bytes());
    flac
}

#[gpui::test]
fn metadata_filters_and_catalog_sort_ui_filter_sort_combine_with_tags_and_clear(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let dir = PreferencesTestDirectory::new();
    let samples = dir.0.join("samples");
    std::fs::create_dir_all(&samples).unwrap();

    let alpha = samples.join("alpha_short_mono.wav");
    let beta = samples.join("beta_mid_stereo.wav");
    let gamma = samples.join("gamma_long_hi.flac");
    let delta = samples.join("delta_ambient.wav");

    // 44.1kHz mono 16-bit 500ms (< 1s), 44 bytes.
    std::fs::write(&alpha, minimal_wav_header(44_100, 1, 16, 22_050)).unwrap();
    // 48kHz stereo 24-bit 2000ms (1-5s), 1024 bytes.
    let mut beta_bytes = minimal_wav_header(48_000, 2, 24, 96_000);
    beta_bytes.resize(1_024, 0);
    std::fs::write(&beta, beta_bytes).unwrap();
    // 96kHz stereo 24-bit 10_000ms (5-30s) FLAC, 256 bytes.
    let mut gamma_bytes = minimal_flac_header(96_000, 2, 24, 960_000);
    gamma_bytes.resize(256, 0);
    std::fs::write(&gamma, gamma_bytes).unwrap();
    // 88.2kHz stereo 16-bit 35_000ms (> 30s), 512 bytes.
    let mut delta_bytes = minimal_wav_header(88_200, 2, 16, 3_087_000);
    delta_bytes.resize(512, 0);
    std::fs::write(&delta, delta_bytes).unwrap();

    let mut catalog = scan_samples(std::slice::from_ref(&samples)).catalog;
    catalog.add_tag(&alpha, "kick").unwrap();
    catalog.add_tag(&beta, "kick").unwrap();
    catalog.add_tag(&gamma, "bass").unwrap();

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

    editor.update(&mut visual, |view, cx| {
        view.browser.places = vec![samples.clone()];
        view.browser.directory = samples.clone();
        view.browser.section = BrowserSection::Samples;
        view.browser.samples.replace(catalog);
        view.browser.samples.invalidate_listing();
        cx.notify();
    });
    visual.run_until_parked();

    // Collapse default-open built-in groups 0..2 and expand `audio & sort`.
    for selector in ["browser-tag-group-0", "browser-tag-group-1"] {
        let b = visual.debug_bounds(selector).unwrap();
        visual.simulate_mouse_down(b.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    }
    let meta_heading = visual
        .debug_bounds("browser-metadata-group")
        .expect("audio & sort group heading visible");
    visual.simulate_mouse_down(
        meta_heading.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();

    // Scroll down inside the tag selector so all audio & sort rows are inside its viewport.
    let selector_bounds = visual.debug_bounds("browser-tag-selector").unwrap();
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: selector_bounds.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-220.0))),
        ..Default::default()
    });
    visual.run_until_parked();

    let click_chip = |visual: &mut VisualTestContext, selector: &'static str| {
        let viewport = visual.debug_bounds("browser-tag-selector-groups").unwrap();
        let mut b = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("expected chip {selector}"));
        if b.bottom() > viewport.bottom() {
            let delta = (b.bottom() - viewport.bottom()) + px(16.0);
            visual.simulate_event(gpui::ScrollWheelEvent {
                position: viewport.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), -delta)),
                ..Default::default()
            });
            visual.run_until_parked();
            b = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("expected chip {selector} after scroll"));
        } else if b.top() < viewport.top() {
            let delta = (viewport.top() - b.top()) + px(16.0);
            visual.simulate_event(gpui::ScrollWheelEvent {
                position: viewport.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), delta)),
                ..Default::default()
            });
            visual.run_until_parked();
            b = visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("expected chip {selector} after scroll"));
        }
        visual.simulate_mouse_down(b.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
    };
    let visible_names = |visual: &VisualTestContext| -> Vec<String> {
        editor.read_with(visual, |view, cx| {
            view.browser_visible_entries(cx)
                .iter()
                .map(|e| e.name.clone())
                .collect()
        })
    };

    // 1. Codec filter (`flac`).
    click_chip(&mut visual, "browser-meta-codec-flac");
    assert_eq!(visible_names(&visual), vec!["gamma_long_hi.flac"]);
    click_chip(&mut visual, "browser-meta-codec-flac");

    // 2. Sample rate filter (`48k`).
    click_chip(&mut visual, "browser-meta-rate-48000");
    assert_eq!(visible_names(&visual), vec!["beta_mid_stereo.wav"]);
    click_chip(&mut visual, "browser-meta-rate-48000");

    // 3. Channel filter (`mono` vs `stereo`).
    click_chip(&mut visual, "browser-meta-ch-1");
    assert_eq!(visible_names(&visual), vec!["alpha_short_mono.wav"]);
    click_chip(&mut visual, "browser-meta-ch-2");
    assert_eq!(
        visible_names(&visual),
        vec![
            "beta_mid_stereo.wav",
            "delta_ambient.wav",
            "gamma_long_hi.flac",
        ]
    );
    click_chip(&mut visual, "browser-meta-ch-2");

    // 4. Duration bands (`< 1s`, `1-5s`, `5-30s`, `> 30s`).
    click_chip(&mut visual, "browser-meta-dur-under1s");
    assert_eq!(visible_names(&visual), vec!["alpha_short_mono.wav"]);
    click_chip(&mut visual, "browser-meta-dur-1to5s");
    assert_eq!(visible_names(&visual), vec!["beta_mid_stereo.wav"]);
    click_chip(&mut visual, "browser-meta-dur-5to30s");
    assert_eq!(visible_names(&visual), vec!["gamma_long_hi.flac"]);
    click_chip(&mut visual, "browser-meta-dur-over30s");
    assert_eq!(visible_names(&visual), vec!["delta_ambient.wav"]);
    click_chip(&mut visual, "browser-meta-dur-over30s");

    // 5. Catalog sort orders (entering indexed mode even with empty search/tags).
    click_chip(&mut visual, "browser-sort-duration-desc");
    assert_eq!(
        visible_names(&visual),
        vec![
            "delta_ambient.wav",
            "gamma_long_hi.flac",
            "beta_mid_stereo.wav",
            "alpha_short_mono.wav",
        ]
    );
    click_chip(&mut visual, "browser-sort-rate-desc");
    assert_eq!(
        visible_names(&visual),
        vec![
            "gamma_long_hi.flac",
            "delta_ambient.wav",
            "beta_mid_stereo.wav",
            "alpha_short_mono.wav",
        ]
    );
    click_chip(&mut visual, "browser-sort-size-desc");
    assert_eq!(
        visible_names(&visual),
        vec![
            "beta_mid_stereo.wav",
            "delta_ambient.wav",
            "gamma_long_hi.flac",
            "alpha_short_mono.wav",
        ]
    );
    click_chip(&mut visual, "browser-sort-name-desc");
    assert_eq!(
        visible_names(&visual),
        vec![
            "gamma_long_hi.flac",
            "delta_ambient.wav",
            "beta_mid_stereo.wav",
            "alpha_short_mono.wav",
        ]
    );

    // 6. Combine tag filter + audio metadata filter + non-default sort, then clear cleanly.
    editor.update(&mut visual, |view, cx| {
        view.browser.samples.toggle_group_tag(3, "kick");
        cx.notify();
    });
    visual.run_until_parked();
    click_chip(&mut visual, "browser-meta-rate-48000");
    assert_eq!(visible_names(&visual), vec!["beta_mid_stereo.wav"]);
    editor.read_with(&visual, |view, _| {
        // 1 tag + 1 rate + 1 non-default sort = 3 active.
        assert_eq!(view.browser.samples.active_filter_count(), 3);
    });

    let clear = visual
        .debug_bounds("browser-tag-clear")
        .expect("pinned clear button visible");
    visual.simulate_mouse_down(clear.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.browser.samples.has_active_filters());
        assert_eq!(view.browser.samples.active_filter_count(), 0);
        assert_eq!(
            view.browser.samples.sort,
            hex_library::catalog::CatalogSort::NameAsc
        );
    });
}
