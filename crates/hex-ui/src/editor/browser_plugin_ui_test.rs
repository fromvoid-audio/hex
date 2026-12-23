//! Source-level rendered browser metadata/focus/history contract, no app launch.
use super::*;
use hex_plugin_catalog::RowClass;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn wait_for_plugin_scan(visual: &mut VisualTestContext, editor: &gpui::Entity<EditorView>) {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| {
            !view.browser.plugins.loading && !view.browser.plugins.busy
        }) {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let evidence = editor.read_with(visual, |view, _| {
                format!("{:?}", view.browser.plugins.scan_evidence())
            });
            panic!("selected scan/retirement completion: {evidence}");
        }
        std::thread::yield_now();
    }
}

fn original_plugin_catalog(path: std::path::PathBuf) -> hex_plugin_catalog::Catalog {
    let report=serde_json::from_value(serde_json::json!({
        "profile":"explicit-user-trusted-macos-factory-only","request":1,"generation":1,
        "receipt_sha256":"a".repeat(64),"helper_sha256":"b".repeat(64),
        "bundle":{"supplied_path":path,"canonical_path":path,"info_sha256":"c".repeat(64)},
        "executable":{"relative_path":"Contents/MacOS/Original","sha256":"d".repeat(64),"image":"thin_arm64"},
        "bundle_identifier":"org.hex.original","interruption":null,"error":null,"stdout":"","stderr":"",
        "cleanup":{"direct_reaped":true,"direct_exit_code":0,"direct_exit_signal":null,"custody_lost":false,"cleanup_unconfirmed":false,
          "exit_observed_before_signals":true,"original_group_term":{"status":"absent"},"original_group_kill":{"status":"absent"},"direct_kill":null,"descendants":"unknown","pending":false},
        "discovery":{"request":1,"sdk":"3cdf9ca5d1f5b1b21e0a86832aa4abe55607bd96","public_sdk":"586dc5e6c8012c3e4b01c79389375cbe96bdb1da","platform":"darwin-arm64",
          "factory_flags":0,"vendor":"Original Vendor","url":"","email":"","classes":[{"cid":vec![1u8;16],"cardinality":1,"category":"Audio Module Class","name":"Original Processor","class_flags":null,"class_version":null,"class_sdk_version":null}]}
    })).expect("original copied report fixture");
    let mut catalog = hex_plugin_catalog::Catalog::default();
    catalog
        .record(path, Ok((report, "e".repeat(40))))
        .expect("validated original catalog");
    catalog
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn verified_main_drag_captures_the_rendered_replace_pad(cx: &mut TestAppContext) {
    assert_verified_effect_replacement(cx, VerifiedEffectOwner::Main);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn verified_return_drag_captures_the_rendered_replace_pad(cx: &mut TestAppContext) {
    assert_verified_effect_replacement(cx, VerifiedEffectOwner::Return);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn verified_track_drag_captures_the_rendered_replace_pad(cx: &mut TestAppContext) {
    assert_verified_effect_replacement(cx, VerifiedEffectOwner::Track);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
enum VerifiedEffectOwner {
    Main,
    Return,
    Track,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn assert_verified_effect_replacement(cx: &mut TestAppContext, owner: VerifiedEffectOwner) {
    use crate::editor::{
        drag::{EffectBusDropSlot, NativeDeviceDropTarget},
        rendered_test_fixture,
    };
    use hex_session::{DocumentAudioMode, service::PluginEffectDestination};

    cx.update(crate::editor::bind_editor_keys);
    let directory = PreferencesTestDirectory::new();
    let module = directory.0.canonicalize().unwrap().join("Original.vst3");
    let mut catalog = original_plugin_catalog(module);
    let class = &mut catalog.entries[0]
        .last_good
        .as_mut()
        .unwrap()
        .discovery
        .as_mut()
        .unwrap()
        .classes[0];
    class.class_flags = Some(0);
    class.subcategories = Some("Fx".into());
    class.class_vendor = Some("Original Vendor".into());
    class.class_version = Some("1".into());
    class.class_sdk_version = Some("3.8".into());

    let mut model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let authored = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::VST3_DEVICE_TYPE_ID,
        1,
        vec![0],
    )
    .unwrap();
    let (prefix, effect, destination) = match owner {
        VerifiedEffectOwner::Main => {
            let Created::Device(effect) = model
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: authored,
                    },
                ))
                .unwrap()
            else {
                panic!("main effect");
            };
            (
                "main-",
                effect,
                PluginEffectDestination::ReplaceMainEffect { replacing: effect },
            )
        }
        VerifiedEffectOwner::Return => {
            let Created::ReturnTrack(return_track) = model
                .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: "wet".into(),
                }))
                .unwrap()
            else {
                panic!("return track");
            };
            let Created::Device(effect) = model
                .execute(Command::from(
                    hex_project::DeviceCommand::InsertReturnDevice {
                        return_track,
                        before: None,
                        state: authored,
                    },
                ))
                .unwrap()
            else {
                panic!("return effect");
            };
            (
                "return-",
                effect,
                PluginEffectDestination::ReplaceReturnEffect {
                    return_track,
                    replacing: effect,
                },
            )
        }
        VerifiedEffectOwner::Track => {
            let Created::Track(track) = model
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: "processed audio".into(),
                }))
                .unwrap()
            else {
                panic!("audio track");
            };
            let Created::Device(effect) = model
                .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: authored,
                }))
                .unwrap()
            else {
                panic!("track effect");
            };
            (
                "",
                effect,
                PluginEffectDestination::ReplaceTrackEffect {
                    track,
                    replacing: effect,
                },
            )
        }
    };
    let (handle, editor) =
        rendered_test_fixture::editor_window(cx, model.project().clone(), Arc::default());
    let mut visual = VisualTestContext::from_window(handle, cx);
    editor.update(&mut visual, |view, cx| {
        view.audio_detail.clip_view_open = true;
        view.device_panel.active = true;
        view.select_browser_source(BrowserSection::Plugins, cx);
    });
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.audio_pub.document_audio_mode = DocumentAudioMode::VerifiedStreaming;
        match destination {
            PluginEffectDestination::ReplaceMainEffect { .. } => {
                view.device_panel.main_selected = Some(view.project_generation);
            }
            PluginEffectDestination::ReplaceReturnEffect { return_track, .. } => {
                view.session_grid.focused_return = Some(return_track);
            }
            PluginEffectDestination::ReplaceTrackEffect { track, .. } => {
                view.selected_track = Some(track);
            }
            _ => panic!("replacement target"),
        }
        view.apply_plugin_catalog(catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();

    let selector = |control: &str| -> &'static str {
        Box::leak(format!("{prefix}{control}-{}", effect.value()).into_boxed_str())
    };
    let row = visual.debug_bounds("browser-vst3-row-0").unwrap().center();
    let card = visual.debug_bounds(selector("device-drop-card")).unwrap();
    let left_button = MouseButton::Left;
    let modifiers = Modifiers::default();
    assert!(visual.debug_bounds(selector("vst3-replace")).is_none());
    visual.simulate_mouse_down(row, left_button, modifiers);
    visual.simulate_mouse_move(point(row.x + px(12.0), row.y), left_button, modifiers);
    for (x, edge) in [
        (card.origin.x + px(12.0), "before"),
        (card.right() - px(12.0), "after"),
    ] {
        visual.simulate_mouse_move(point(x, card.center().y), left_button, modifiers);
        visual.run_until_parked();
        assert!(
            visual
                .debug_bounds(selector(&format!("device-insertion-{edge}")))
                .is_some()
        );
    }
    let drop = visual
        .debug_bounds(selector("vst3-replace"))
        .expect("occupied effect has a replace pad during catalog drag")
        .center();
    visual.simulate_mouse_move(drop, left_button, modifiers);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let drag = view.device_panel.active_native_drag.as_ref().unwrap();
        if let PluginEffectDestination::ReplaceTrackEffect { track, .. } = destination {
            assert_eq!(
                drag.destination.get(),
                Some(NativeDeviceDropTarget {
                    track,
                    section: hex_project::DeviceChainSection::Main,
                    before: None,
                    replace: Some(effect),
                })
            );
        } else {
            assert_eq!(
                drag.return_destination.get().unwrap().slot,
                EffectBusDropSlot::Replace(effect)
            );
        }
    });
    visual.simulate_mouse_up(drop, left_button, modifiers);
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        let pending = view
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .unwrap_or_else(|| panic!("effect drop did not enqueue replacement: {:?}", view.error));
        assert_eq!(pending.proposal.destination, destination);
        assert_eq!(pending.proposal.before, None);
        assert_eq!(
            view.state.as_ref().unwrap().project.as_ref(),
            model.project()
        );
    });
    for _ in 0..3 {
        editor.update(&mut visual, |_, cx| cx.notify());
        visual.run_until_parked();
        assert!(visual.debug_bounds(selector("device-drop-card")).is_some());
        assert!(visual.debug_bounds("device-chain-loading-slot").is_some());
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_result_rows_use_compact_native_text_and_keep_selected_hover(cx: &mut TestAppContext) {
    use crate::theme;
    cx.use_native_text_system().expect("native text shaping");
    cx.update(|cx| {
        theme::load_fonts(cx).expect("bundled ioskeley mono");
        crate::editor::bind_editor_keys(cx);
    });
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.browser.auto_audition = false;
        view.apply_plugin_catalog(
            original_plugin_catalog(directory.0.join("Original.vst3")),
            cx,
        );
    });
    let fill = theme::color_in(&*visual, theme::PaletteRole::Secondary);
    let ink = theme::readable_text(
        fill,
        theme::color_in(&*visual, theme::PaletteRole::Background),
    );
    for (source, query, row, label, icon) in [
        (
            BrowserSection::All,
            "loop",
            "browser-entry-0",
            "browser-entry-label-0",
            "browser-file-icon-0",
        ),
        (
            BrowserSection::All,
            "mix",
            "browser-device-effect-hex.utility",
            "browser-device-label-effect-hex.utility",
            "browser-device-icon-effect-hex.utility",
        ),
        (
            BrowserSection::Plugins,
            "",
            "browser-vst3-row-0",
            "browser-vst3-name-0",
            "browser-vst3-icon-0",
        ),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.select_browser_source(source.clone(), cx);
            view.browser
                .search
                .update(cx, |input, cx| input.set_text(query, cx));
            view.sync_browser_query(cx);
            cx.notify();
        });
        visual.run_until_parked();
        let bounds = visual.debug_bounds(row).expect("actual projected result");
        assert_eq!(bounds.size.height, px(18.0));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_move(bounds.center(), None, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.rendered_background(row),
            Some(gpui::Background::from(gpui::rgb(fill)))
        );
        assert!(
            visual
                .rendered_monochrome_colors(label)
                .contains(&gpui::rgb(ink).into()),
            "selected text: {label}"
        );
        let label_bounds = visual.debug_bounds(label).unwrap();
        assert!(label_bounds.top() >= bounds.top() && label_bounds.bottom() <= bounds.bottom());
        assert!(
            visual
                .rendered_monochrome_colors(icon)
                .contains(&gpui::rgb(ink).into())
        );
        editor.read_with(&visual, |view, _| {
            assert!(view.audio_pub.pending_audio_commands.is_empty())
        });
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn vst3_groups_are_visible_without_becoming_keyboard_items(cx: &mut TestAppContext) {
    use crate::editor::browser::BrowserItemKey;
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let mut catalog = hex_plugin_catalog::Catalog::default();
    for (module, name, role) in [
        ("A-delay.vst3", "Space Delay", Some("Fx")),
        ("Z-synth.vst3", "Zebra Synth", Some("Instrument")),
        ("other.vst3", "Unknown Processor", None),
    ] {
        let mut entry = original_plugin_catalog(physical.join(module))
            .entries
            .remove(0);
        let class = &mut entry
            .last_good
            .as_mut()
            .unwrap()
            .discovery
            .as_mut()
            .unwrap()
            .classes[0];
        class.name = name.into();
        if let Some(role) = role {
            class.class_flags = Some(0);
            class.subcategories = Some(role.into());
            class.class_vendor = Some("Original Vendor".into());
            class.class_version = Some("1".into());
            class.class_sdk_version = Some("3.8".into());
        }
        catalog.entries.push(entry);
    }
    catalog.validate().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.apply_plugin_catalog(catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let instruments = visual
        .debug_bounds("browser-vst3-group-instruments")
        .unwrap();
    let scan = visual.debug_bounds("browser-vst3-scan").unwrap();
    let gap = instruments.top() - scan.bottom();
    assert!(gap < scan.size.height, "unexpected scanner row: {gap:?}");
    let effects = visual.debug_bounds("browser-vst3-group-effects").unwrap();
    let first = visual.debug_bounds("browser-vst3-row-0").unwrap();
    let second = visual.debug_bounds("browser-vst3-row-1").unwrap();
    assert!(instruments.origin.y < first.origin.y && first.origin.y < effects.origin.y);
    assert!(effects.origin.y < second.origin.y);
    assert!(
        visual
            .debug_bounds("browser-vst3-group-other vst3")
            .is_some()
    );
    visual.simulate_click(first.center(), Modifiers::default());
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.browser_selected_item(cx),
            Some(BrowserItemKey::Plugin(
                physical.join("Z-synth.vst3"),
                RowClass::Vst3([1; 16])
            ))
        );
    });
    visual.simulate_keystrokes("down");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.browser_selected_item(cx),
            Some(BrowserItemKey::Plugin(
                physical.join("A-delay.vst3"),
                RowClass::Vst3([1; 16])
            ))
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("space", cx));
        view.sync_browser_query(cx);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-vst3-group-effects").is_some());
    assert!(
        visual
            .debug_bounds("browser-vst3-group-instruments")
            .is_none()
    );
    assert!(
        visual
            .debug_bounds("browser-vst3-group-other vst3")
            .is_none()
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_vst3_reload_marks_missing_source_without_rewriting_last_good_or_scanning(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let path = physical.join("plugin-catalog.json");
    let module = physical.join("missing.vst3");
    hex_plugin_catalog::storage::update(&path, |catalog| {
        *catalog = original_plugin_catalog(module.clone());
        catalog
            .entries
            .extend(original_plugin_catalog(physical.join("AAA.vst3")).entries);
        catalog.validate()?;
        Ok(())
    })
    .unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.browser.preferences_path = Some(physical.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.start_plugin_catalog(cx);
    });
    wait_for_plugin_scan(&mut visual, &editor);
    let row = visual
        .debug_bounds("browser-vst3-row-1")
        .expect("painted explicit duplicate module");
    visual.simulate_click(row.center(), Modifiers::default());
    editor.update(&mut visual, |view, cx| view.start_plugin_catalog(cx));
    wait_for_plugin_scan(&mut visual, &editor);
    editor.read_with(&visual, |view, cx| {
        let rows = view.browser_visible_plugins(cx);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].module, module);
        assert_eq!(rows[0].class.vst3_cid(), rows[1].class.vst3_cid());
        assert_eq!(rows[1].class.vst3_cid(), Some([1; 16]));
        assert!(matches!(view.browser_selected_item(cx), Some(crate::editor::browser::BrowserItemKey::Plugin(ref path, RowClass::Vst3(id))) if path == &module && id == [1;16]), "reload must preserve selected path, never substitute another duplicate CID");
        assert!(
            rows[1]
                .status
                .contains("source unavailable · rescan required"),
            "missing source must not look current: {:?}",
            rows[1]
        );
        assert!(
            view.browser.plugins.diagnostics.is_none(),
            "reload must not start scanner"
        );
    });
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[gpui::test]
fn browser_vst3_effect_enter_reaches_worker_and_unavailable_terminal_retires_pending(
    cx: &mut TestAppContext,
) {
    unavailable_effect_activation(cx, false);
}

#[gpui::test]
fn browser_vst3_effect_double_click_reaches_worker_and_unavailable_terminal_retires_pending(
    cx: &mut TestAppContext,
) {
    unavailable_effect_activation(cx, true);
}

fn unavailable_effect_activation(cx: &mut TestAppContext, pointer: bool) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, directory, _) = browser_drag_fixture(cx);
    let mut log = pointer.then(|| {
        let log = hex_diagnostics::SessionLog::start(directory.0.join("vst3-diagnostics")).unwrap();
        cx.update(|cx| {
            crate::diagnostics::install_session_log(cx, Ok(log.handle()));
            crate::diagnostics::install_action_diagnostics(cx, true);
        });
        log
    });
    let module = directory.0.canonicalize().unwrap().join("Original.vst3");
    let mut catalog = original_plugin_catalog(module);
    let class = &mut catalog.entries[0]
        .last_good
        .as_mut()
        .unwrap()
        .discovery
        .as_mut()
        .unwrap()
        .classes[0];
    class.class_flags = Some(0);
    class.subcategories = Some("Fx".into());
    class.class_vendor = Some("Original Vendor".into());
    class.class_version = Some("1".into());
    class.class_sdk_version = Some("3.8".into());
    catalog
        .select_effect(&catalog.entries[0].path, [1; 16])
        .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.select_browser_source(BrowserSection::Plugins, cx);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "startup catalog load");
        std::thread::yield_now();
    }
    editor.update(&mut visual, |view, cx| {
        view.apply_plugin_catalog(catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let row = visual
        .debug_bounds("browser-vst3-row-0")
        .expect("painted effect");
    if pointer {
        visual.simulate_event(gpui::MouseDownEvent {
            position: row.center(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
            modifiers: Modifiers::default(),
        });
        visual.simulate_mouse_up(row.center(), MouseButton::Left, Modifiers::default());
    } else {
        visual.simulate_click(row.center(), Modifiers::default());
        visual.simulate_keystrokes("enter");
    }
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.pending_plugin_effect.is_some(),
            "effect activation must reach the canonical worker: error={:?} status={} selected={:?} state={:?}",
            view.error, view.status, view.selected_track, view.state.as_ref().map(|s| (s.revision, s.project.tracks().len()))
        );
    });
    if log.is_some() {
        // Paint twice while the worker terminal is still in the receive queue.
        for _ in 0..2 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert!(view.device_panel.pending_plugin_effect.is_some());
            });
            assert!(visual.debug_bounds("editor-status-message").is_some());
        }
    }
    let deadline = crate::test_wait::hang_deadline();
    loop {
        cx.background_executor
            .advance_clock(std::time::Duration::from_millis(16));
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| {
            view.device_panel.pending_plugin_effect.is_none()
        }) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "actual unavailable-output terminal"
        );
        std::thread::yield_now();
    }
    editor.read_with(&visual, |view, _| {
        assert!(
            view.error
                .as_ref()
                .is_some_and(|e| e.contains("vst3 hosting unavailable for this output")),
            "{:?}",
            view.error
        );
        let state = view.state.as_ref().unwrap();
        assert!(!state.can_undo && !state.can_redo && !state.unsaved);
        assert!(
            state.project.tracks().is_empty(),
            "refusal restores the actual worker snapshot"
        );
        assert_eq!(view.worker_requests_pending, 0);
    });
    if let Some(log) = log.as_mut() {
        log.shutdown().unwrap();
        let trace = std::fs::read_to_string(log.path()).unwrap();
        let records: Vec<_> = trace
            .lines()
            .filter(|line| line.contains("vst3_load"))
            .collect();
        assert_eq!(records.len(), 3);
        assert!(records[0].contains("stage=submitted"));
        assert!(records[1].contains("stage=loading_feedback_painted"));
        assert!(records[2].contains("stage=refused"));
        for record in records {
            assert!(record.contains("Original Processor") && record.contains("rate_hz=48000"));
            assert!(!record.contains("Original.vst3"));
        }
    }
}

#[gpui::test]
fn browser_vst3_restores_searchable_typed_rows_and_enter_refuses_unavailable_inventory(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let module = physical.join("Original.vst3");
    let catalog_path = physical.join("plugin-catalog.json");
    let catalog = original_plugin_catalog(module.clone());
    hex_plugin_catalog::storage::update(&catalog_path, |target| {
        *target = catalog;
        Ok(())
    })
    .unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.browser.preferences_path = Some(physical.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.start_plugin_catalog(cx);
    });
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "catalog load completion"
        );
        std::thread::yield_now();
    }
    let bounds = visual
        .debug_bounds("browser-vst3-row-0")
        .expect("painted actual VST3 row");
    visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
    editor.read_with(&visual, |view, cx| {
        assert!(matches!(view.browser_selected_item(cx),Some(crate::editor::browser::BrowserItemKey::Plugin(ref path,RowClass::Vst3(id))) if path==&module && id==[1;16]));
        assert!(view.browser_visible_devices(cx).is_empty());
        assert_eq!(view.browser_visible_plugins(cx)[0].name, "Original Processor");
        assert_eq!(crate::theme::text(view.browser_selected_label(cx)).as_ref(), "Original Processor");
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        assert!(
            view.pending_requests.is_empty() && view.audio_pub.pending_audio_commands.is_empty()
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
        assert!(
            view.error.is_some(),
            "unavailable inventory must refuse explicitly"
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("vendor", cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_plugins(cx).len(), 1)
    });
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("absent", cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert!(view.browser_visible_plugins(cx).is_empty())
    });
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("", cx));
        view.select_browser_source(BrowserSection::All, cx);
    });
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.restore_browser_selection(
            Some(crate::editor::browser::BrowserItemKey::Plugin(
                module.clone(),
                RowClass::Vst3([1; 16]),
            )),
            cx,
        );
    });
    visual.run_until_parked();
    editor.read_with(&visual,|view,cx|{
        assert!(view.browser.selected_index>=view.browser_visible_entries(cx).len()+view.browser_visible_devices(cx).len());
        assert!(matches!(view.browser_selected_item(cx),Some(crate::editor::browser::BrowserItemKey::Plugin(ref path,RowClass::Vst3(id))) if path==&module&&id==[1;16]));
    });
    editor.update(&mut visual,|view,cx|{
        let mut updated=original_plugin_catalog(module.clone());
        updated.entries.extend(original_plugin_catalog(physical.join("AAA.vst3")).entries);
        updated.entries.sort_by(|a,b|a.path.cmp(&b.path));updated.validate().unwrap();
        view.apply_plugin_catalog(updated,cx);
        assert!(matches!(view.browser_selected_item(cx),Some(crate::editor::browser::BrowserItemKey::Plugin(ref path,RowClass::Vst3(id))) if path==&module&&id==[1;16]));
        view.browser.results_focused=false;view.browser.selected_index=1;
        view.apply_plugin_catalog(original_plugin_catalog(module.clone()),cx);
        assert_eq!(view.browser.selected_index,1,"background metadata must not reset unfocused browser position");
    });
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "explicit original signed package and native fixtures required"]
fn browser_vst3_native_refusal_keeps_actual_report_and_unavailable_scene(cx: &mut TestAppContext) {
    let app = std::path::PathBuf::from(std::env::var_os("HEX_VST3_CATALOG_TEST_APP").unwrap());
    let module = std::path::PathBuf::from(std::env::var_os("HEX_VST3_CATALOG_FIXTURES").unwrap())
        .join("hex-vst3-host.app/Contents/Resources/factory-fixtures/factory2-mismatch.vst3");
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(app, physical.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.scan_trusted_plugin(module.clone(), cx);
    });
    wait_for_plugin_scan(&mut visual, &editor);
    editor.read_with(&visual, |view, cx| {
        let evidence = || format!("{:?}", view.browser.plugins.scan_evidence());
        let rows = view.browser_visible_plugins(cx);
        assert_eq!(rows.len(), 1, "{}", evidence());
        assert_eq!(rows[0].module, module, "{}", evidence());
        assert!(
            rows[0].class.vst3_cid().is_none(),
            "refusal has no accepted class: {}",
            evidence()
        );
        assert!(
            view.browser.plugins.status.contains("failed"),
            "{}",
            evidence()
        );
        let observed = view
            .browser
            .plugins
            .diagnostics
            .as_ref()
            .expect("actual native observations");
        assert!(
            observed.scanner_started && observed.scanner_exit.is_some(),
            "{}",
            evidence()
        );
        let report: serde_json::Value = serde_json::from_slice(&observed.report).unwrap();
        assert!(report["error"].is_string(), "{}", evidence());
        let cleanup = observed.native_cleanup.as_ref().expect("reported cleanup");
        assert!(cleanup.direct_reaped && !cleanup.pending, "{}", evidence());
        assert!(
            evidence().contains("direct_reaped"),
            "scene assertion evidence retains cleanup"
        );
    });
    assert!(visual.debug_bounds("browser-vst3-row-0").is_some());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "explicit original signed package and native fixtures required"]
fn browser_vst3_selected_native_worker_persists_real_row_and_reload_without_foreign_rescan(
    cx: &mut TestAppContext,
) {
    let app = std::path::PathBuf::from(
        std::env::var_os("HEX_VST3_CATALOG_TEST_APP")
            .expect("explicit original signed package fixture"),
    );
    let module = std::path::PathBuf::from(
        std::env::var_os("HEX_VST3_CATALOG_FIXTURES").expect("explicit original native fixtures"),
    )
    .join("hex-vst3-host.app/Contents/Resources/factory-fixtures/factory2-instrument.vst3");
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(app, physical.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.scan_trusted_plugin(module.clone(), cx);
    });
    wait_for_plugin_scan(&mut visual, &editor);
    let discovered = editor.read_with(&visual, |view, cx| {
        let rows = view.browser_visible_plugins(cx);
        let evidence = || format!("{:?}", view.browser.plugins.scan_evidence());
        assert_eq!(rows.len(), 1, "{}", evidence());
        assert_eq!(
            rows[0].name,
            "hex original factory processor",
            "{}",
            evidence()
        );
        assert_eq!(rows[0].module, module, "{}", evidence());
        assert_eq!(
            rows[0].status,
            "vst3 instrument · drag or enter to insert",
            "{}",
            evidence()
        );
        assert_eq!(rows[0].vendor, "original extended vendor", "{}", evidence());
        assert!(
            rows[0]
                .class
                .vst3_cid()
                .is_some_and(|id| id[..4] == *b"HEXF" && id[15] == 1),
            "{}",
            evidence()
        );
        assert!(
            view.browser.plugins.status.contains("discovered"),
            "{}",
            evidence()
        );
        assert!(rows[0].selection.is_some(), "{}", evidence());
        rows
    });
    assert!(visual.debug_bounds("browser-vst3-row-0").is_some());
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("instrument", cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_plugins(cx), discovered)
    });
    let stored = std::fs::read(physical.join("plugin-catalog.json")).unwrap();
    editor.update(&mut visual, |view, cx| view.start_plugin_catalog(cx));
    wait_for_plugin_scan(&mut visual, &editor);
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_plugins(cx), discovered)
    });
    assert_eq!(
        std::fs::read(physical.join("plugin-catalog.json")).unwrap(),
        stored,
        "reload must not rewrite or rescan foreign code"
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn wait_plugin_browser(visual: &mut VisualTestContext, editor: &gpui::Entity<EditorView>) -> bool {
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(visual, |view, _| {
            !view.browser.plugins.loading && !view.browser.plugins.busy
        }) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::yield_now();
    }
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn copy_original_plugin(source: &std::path::Path, target: &std::path::Path) {
    std::fs::create_dir(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let destination = target.join(entry.file_name());
        assert!(!entry.file_type().unwrap().is_symlink());
        if entry.file_type().unwrap().is_dir() {
            copy_original_plugin(&entry.path(), &destination);
        } else {
            std::fs::copy(entry.path(), destination).unwrap();
        }
    }
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "explicit original signed package and owned native fixture roots required"]
fn browser_vst3_standard_folder_button_scans_owned_roots_and_restores_type_search(
    cx: &mut TestAppContext,
) {
    browser_vst3_folder_scan(cx, false);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
#[ignore = "explicit original signed package and owned native fixture roots required"]
fn browser_vst3_custom_folder_picker_scans_owned_root_and_restores_type_search(
    cx: &mut TestAppContext,
) {
    browser_vst3_folder_scan(cx, true);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn browser_vst3_folder_scan(cx: &mut TestAppContext, custom: bool) {
    let app = std::path::PathBuf::from(
        std::env::var_os("HEX_VST3_CATALOG_TEST_APP").expect("explicit signed original package"),
    );
    let fixtures = std::path::PathBuf::from(
        std::env::var_os("HEX_VST3_CATALOG_FIXTURES").expect("explicit original fixtures"),
    )
    .join("hex-vst3-host.app/Contents/Resources/factory-fixtures");
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let roots = physical.join("owned-standard-root");
    std::fs::create_dir(&roots).unwrap();
    copy_original_plugin(
        &fixtures.join("factory2-instrument.vst3"),
        &roots.join("A.vst3"),
    );
    copy_original_plugin(
        &fixtures.join("factory2-effect.vst3"),
        &roots.join("B.vst3"),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    if !wait_plugin_browser(&mut visual, &editor) {
        std::mem::forget(directory);
        panic!("owned roots retained at {physical:?}; startup unresolved");
    }
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(app.clone(), physical.join("browser.json"));
        if !custom {
            view.set_plugin_test_roots(vec![roots.clone(), physical.join("missing-standard-root")]);
        }
        view.select_browser_source(BrowserSection::Plugins, cx);
        cx.notify();
    });
    visual.run_until_parked();
    if custom {
        let gear = visual.debug_bounds("browser-control-⚙").unwrap();
        visual.simulate_click(gear.center(), Modifiers::default());
        visual.run_until_parked();
        for source in ["browser-vst3-source-system", "browser-vst3-source-user"] {
            let flag = visual.debug_bounds(source).unwrap();
            visual.simulate_click(flag.center(), Modifiers::default());
            visual.run_until_parked();
        }
        editor.read_with(&visual, |view, _| {
            let sources = view.browser.source_preferences.vst3_scan_sources();
            assert!(!sources.system && !sources.user);
        });
        let choose = visual.debug_bounds("browser-vst3-choose-folder").unwrap();
        visual.simulate_click(choose.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.did_prompt_for_paths());
        visual.simulate_paths_selection(Some(vec![roots.clone()]));
        visual.run_until_parked();
        assert!(!editor.read_with(&visual, |view, _| view.browser.plugins.busy));
    }
    let scan = visual.debug_bounds("browser-vst3-scan").unwrap();
    visual.simulate_click(scan.center(), Modifiers::default());
    if !wait_plugin_browser(&mut visual, &editor) {
        std::mem::forget(directory);
        panic!(
            "owned roots retained at {physical:?}; scanner retirement unresolved; no forced termination"
        );
    }
    editor.read_with(&visual, |view, cx| {
        let rows = view.browser_visible_plugins(cx);
        assert_eq!(rows.len(), 2, "{}", view.browser.plugins.status);
        assert!(
            view.browser.plugins.status.contains("2 discovered"),
            "{}; rows: {rows:?}",
            view.browser.plugins.status
        );
        assert_ne!(
            rows[0].module, rows[1].module,
            "same reported UID in different modules remains visible"
        );
        assert_eq!(rows[0].class.vst3_cid(), rows[1].class.vst3_cid());
    });
    for (modifiers, expected) in [
        (Modifiers::default(), "2 unchanged plug-ins reused"),
        (
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            "2 discovered",
        ),
    ] {
        visual.simulate_click(scan.center(), modifiers);
        if !wait_plugin_browser(&mut visual, &editor) {
            std::mem::forget(directory);
            panic!("owned roots retained at {physical:?}; scanner retirement unresolved");
        }
        editor.read_with(&visual, |view, _| {
            assert!(
                view.browser.plugins.status.contains(expected),
                "{}",
                view.browser.plugins.status,
            );
        });
    }
    assert!(visual.debug_bounds("browser-vst3-row-1").is_some());
    assert!(visual.debug_bounds("browser-vst3-scan-activity").is_none());
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("instrument", cx))
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let rows = view.browser_visible_plugins(cx);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].selection.is_some());
        assert_eq!(rows[0].status, "vst3 instrument · drag or enter to insert");
    });
    let stored = std::fs::read(physical.join("plugin-catalog.json")).unwrap();
    editor.update(&mut visual, |view, cx| view.start_plugin_catalog(cx));
    if !wait_plugin_browser(&mut visual, &editor) {
        std::mem::forget(directory);
        panic!("owned roots retained at {physical:?}; reload unresolved");
    }
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_plugins(cx).len(), 1)
    });
    assert_eq!(
        std::fs::read(physical.join("plugin-catalog.json")).unwrap(),
        stored
    );

    // Reload resolves the running executable again, so restore the fixture scanner.
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(app, physical.join("browser.json"));
        cx.notify();
    });
    visual.run_until_parked();
    // Quick scan must refresh an active search even when the remaining effect is cached.
    std::fs::remove_dir_all(roots.join("A.vst3")).unwrap();
    visual.simulate_click(scan.center(), Modifiers::default());
    if !wait_plugin_browser(&mut visual, &editor) {
        std::mem::forget(directory);
        panic!("owned roots retained at {physical:?}; quick scan unresolved");
    }
    editor.read_with(&visual, |view, cx| {
        assert!(
            view.browser_visible_plugins(cx).is_empty(),
            "{}",
            view.browser.plugins.status
        );
    });
    editor.update(&mut visual, |view, cx| {
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("", cx));
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        let rows = view.browser_visible_plugins(cx);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].module, roots.join("B.vst3"));
    });
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_vst3_custom_picker_cancel_and_error_preserve_catalog_without_scanner(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        // No package exists: cancellation/error must never try to inspect or run it.
        view.set_plugin_test_app(physical.join("absent.app"), physical.join("browser.json"));
        view.apply_plugin_catalog(original_plugin_catalog(physical.join("Original.vst3")), cx);
        view.select_browser_source(BrowserSection::Plugins, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let gear = visual.debug_bounds("browser-control-⚙").unwrap();
    visual.simulate_click(gear.center(), Modifiers::default());
    for error in [false, true] {
        visual.run_until_parked();
        let bounds = visual.debug_bounds("browser-vst3-choose-folder").unwrap();
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(visual.did_prompt_for_paths());
        if error {
            visual.simulate_paths_error("original picker failure");
        } else {
            visual.simulate_paths_selection(None);
        }
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            assert!(!view.browser.plugins.busy);
            assert!(view.browser.plugins.diagnostics.is_none());
            assert_eq!(view.browser_visible_plugins(cx).len(), 1);
            if error {
                assert_eq!(view.browser.plugins.status, "plugin selection failed");
            }
        });
        assert!(!physical.join("plugin-catalog.json").exists());
    }
}

#[gpui::test]
fn browser_vst3_sidebar_visibility_selects_real_source_and_preserves_search_history(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    let deadline = crate::test_wait::hang_deadline();
    loop {
        visual.run_until_parked();
        if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "metadata restoration completes"
        );
        std::thread::yield_now();
    }
    // No discovery is requested: the existing validated original metadata
    // fixture is enough to verify sidebar navigation and typed row selection.
    let module = directory.0.canonicalize().unwrap().join("Original.vst3");
    editor.update(&mut visual, |view, cx| {
        view.apply_plugin_catalog(original_plugin_catalog(module.clone()), cx);
        cx.notify();
    });
    visual.run_until_parked();
    let click = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    };
    for source in [
        "browser-section-all",
        "browser-section-samples",
        "browser-section-devices",
        "browser-section-projects",
        "browser-section-vst3",
    ] {
        assert!(
            visual.debug_bounds(source).is_some(),
            "enabled source {source} must paint"
        );
    }
    click(&mut visual, "browser-control-⚙");
    click(&mut visual, "browser-section-visibility-4");
    assert!(visual.debug_bounds("browser-section-vst3").is_none());
    click(&mut visual, "browser-section-visibility-4");
    click(&mut visual, "browser-section-vst3");
    click(&mut visual, "browser-vst3-row-0");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::Plugins);
        assert!(matches!(view.browser_selected_item(cx), Some(crate::editor::browser::BrowserItemKey::Plugin(ref path, RowClass::Vst3(id))) if path == &module && id == [1; 16]));
        assert!(view.browser_visible_devices(cx).is_empty());
        assert!(view.browser.plugins.status.contains("unavailable"), "catalog metadata must retain truthful discovery/hosting status");
    });
    click(&mut visual, "browser-search");
    visual.simulate_input("vendor");
    visual.run_until_parked();
    // A query edit deliberately clears result focus. Select the filtered row
    // before navigating so history has a real selected identity to restore.
    click(&mut visual, "browser-vst3-row-0");
    click(&mut visual, "browser-section-devices");
    click(&mut visual, "browser-history-back");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::Plugins);
        assert_eq!(view.browser.search.read(cx).text(), "vendor");
        assert_eq!(view.browser_visible_plugins(cx).len(), 1);
        assert!(matches!(view.browser_selected_item(cx), Some(crate::editor::browser::BrowserItemKey::Plugin(ref path, RowClass::Vst3(id))) if path == &module && id == [1; 16]));
    });
    click(&mut visual, "browser-section-visibility-4");
    assert!(visual.debug_bounds("browser-section-vst3").is_none());
    editor.read_with(&visual, |view, cx| {
        assert_eq!(
            view.browser.section,
            BrowserSection::All,
            "hiding active vst3 selects the first visible section in the default order"
        );
        assert_eq!(view.browser.search.read(cx).text(), "vendor");
    });
    click(&mut visual, "browser-history-back");
    editor.read_with(&visual, |view, _| {
        assert_ne!(
            view.browser.section,
            BrowserSection::Plugins,
            "history cannot restore a hidden source"
        )
    });
    click(&mut visual, "browser-section-visibility-4");
    click(&mut visual, "browser-section-vst3");
    editor.update(&mut visual, |view, cx| {
        view.apply_plugin_catalog(hex_plugin_catalog::Catalog::default(), cx);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("browser-section-vst3").is_some(),
        "empty metadata must not remove the sidebar entry"
    );
    assert!(visual.debug_bounds("browser-vst3-row-0").is_none());
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser.section, BrowserSection::Plugins);
        assert!(view.browser_visible_plugins(cx).is_empty());
        assert!(
            view.pending_requests.is_empty() && view.audio_pub.pending_audio_commands.is_empty()
        );
        assert!(view.test_probes.last_enqueued_edit.is_none());
        assert!(
            !view.browser.plugins.busy,
            "source navigation leaves the scan idle"
        );
    });
}

#[gpui::test]
fn collection_plugin_results_follow_membership_query_and_catalog_changes(cx: &mut TestAppContext) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let first = directory.0.join("first.vst3");
    let second = directory.0.join("second.vst3");
    editor.update(visual, |view, cx| {
        let mut both = original_plugin_catalog(first.clone());
        both.entries
            .extend(original_plugin_catalog(second.clone()).entries);
        view.apply_plugin_catalog(both, cx);
        view.select_browser_source(BrowserSection::Collection(0), cx);
        view.add_plugin_to_collection(first.clone(), [1; 16], 0, cx)
            .unwrap();
        let initial = view.browser_visible_plugins(cx);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].module, first);
        assert!(Arc::ptr_eq(&initial, &view.browser_visible_plugins(cx)));
        view.toggle_plugin_collection(first.clone(), [1; 16], 0, cx)
            .unwrap();
        view.add_plugin_to_collection(second.clone(), [1; 16], 0, cx)
            .unwrap();
        let replaced = view.browser_visible_plugins(cx);
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].module, second);
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("absent", cx));
        assert!(view.browser_visible_plugins(cx).is_empty());
        view.browser.search.update(cx, |input, cx| input.clear(cx));
        assert_eq!(view.browser_visible_plugins(cx)[0].module, second);
        view.apply_plugin_catalog(original_plugin_catalog(first), cx);
        assert!(view.browser_visible_plugins(cx).is_empty());
    });
}

#[gpui::test]
fn collection_plugin_selection_follows_rescans_and_clears_on_removal(cx: &mut TestAppContext) {
    use crate::editor::browser::BrowserItemKey;
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let first = directory.0.join("first.vst3");
    let second = directory.0.join("second.vst3");
    let initial = original_plugin_catalog(second.clone());
    let mut both = original_plugin_catalog(first.clone());
    both.entries.extend(initial.entries.clone());
    editor.update(&mut visual, |view, cx| {
        view.select_browser_source(BrowserSection::Collection(0), cx);
        for module in [&first, &second] {
            view.add_plugin_to_collection(module.clone(), [1; 16], 0, cx)
                .unwrap();
        }
        view.apply_plugin_catalog(initial, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let only = visual.debug_bounds("browser-vst3-row-0").unwrap();
    visual.simulate_click(only.center(), Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        let selected = Some(BrowserItemKey::Plugin(second, RowClass::Vst3([1; 16])));
        assert_eq!(view.browser_selected_item(cx), selected);
        view.apply_plugin_catalog(both, cx);
        assert_eq!(
            view.browser_selected_item(cx),
            selected,
            "rescan replaced selection"
        );
        view.apply_plugin_catalog(original_plugin_catalog(first), cx);
        assert!(
            !view.browser.results_focused,
            "removed class retained a highlight"
        );
        assert_eq!(view.browser_selected_item(cx), None);
    });
}

#[gpui::test]
fn collection_plugin_counts_follow_rescans_without_discarding_the_filtered_catalog(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let visual = &mut VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    let first = directory.0.join("first.vst3");
    let second = directory.0.join("second.vst3");
    editor.update(visual, |view, cx| {
        view.select_browser_source(BrowserSection::All, cx);
        view.browser
            .search
            .update(cx, |input, cx| input.set_text("Original", cx));
        view.browser.layout.collections[0].plugins = [first.clone(), second.clone()]
            .into_iter()
            .map(|module| hex_preferences::BrowserCollectionPlugin {
                module,
                cid: [1; 16],
            })
            .collect::<Vec<_>>()
            .into();
        let mut both = original_plugin_catalog(first.clone());
        both.entries
            .extend(original_plugin_catalog(second.clone()).entries);
        for (catalog, expected) in [
            (original_plugin_catalog(first), (1, 1)),
            (both, (2, 0)),
            (hex_plugin_catalog::Catalog::default(), (0, 2)),
        ] {
            view.apply_plugin_catalog(catalog, cx);
            let visible = view.browser_visible_plugins(cx);
            assert_eq!(visible.len(), expected.0);
            assert_eq!(view.collection_item_counts(0), expected);
            assert!(
                std::sync::Arc::ptr_eq(&visible, &view.browser_visible_plugins(cx)),
                "collection count evicted live search results"
            );
        }
    });
}

#[gpui::test]
fn all_search_devices_precede_samples_and_refresh_keeps_activation_identity(
    cx: &mut TestAppContext,
) {
    use crate::editor::browser::BrowserItemKey;
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, directory, wave) = browser_drag_fixture(cx);
    let first = directory.0.join("a mix.wav");
    let last = directory.0.join("z mix.wav");
    for path in [&first, &last] {
        std::fs::copy(&wave, path).unwrap();
    }
    let module = directory.0.join("utility.vst3");
    let mut catalog = original_plugin_catalog(module.clone());
    catalog.entries[0]
        .last_good
        .as_mut()
        .unwrap()
        .discovery
        .as_mut()
        .unwrap()
        .classes[0]
        .name = "mix plugin".into();
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.apply_plugin_catalog(catalog.clone(), cx);
        view.apply_sample_catalog(
            hex_library::catalog::scan_samples(std::slice::from_ref(&directory.0)).catalog,
            cx,
        );
    });
    visual.simulate_keystrokes("cmd-f");
    visual.simulate_input("MiX");
    visual.run_until_parked();
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_visible_devices(cx).len(), 1);
        assert_eq!(view.browser_visible_plugins(cx).len(), 1);
        let files = view.browser_visible_entries(cx);
        assert_eq!(files.iter().map(|f| &f.path).collect::<Vec<_>>(), [&first, &last]);
        assert!(matches!(view.browser_item_at(0, cx), Some(BrowserItemKey::Device(..))));
        assert!(matches!(view.browser_item_at(1, cx), Some(BrowserItemKey::Plugin(ref p, _)) if p == &module));
        assert!(matches!(view.browser_item_at(2, cx), Some(BrowserItemKey::Entry(ref p, EntryKind::WaveAudio)) if p == &first));
        assert!(matches!(view.browser_item_at(3, cx), Some(BrowserItemKey::Entry(ref p, EntryKind::WaveAudio)) if p == &last));
        assert!(view.browser_item_at(4, cx).is_none());
        // The global hint can still point before the files or to a different file.
        for hint in [1, 2, 3, usize::MAX] {
            assert_eq!(view.painted_browser_file_index(hint, &first, EntryKind::WaveAudio, cx), Some(2));
        }
        assert_eq!(view.painted_browser_file_index(2, &first, EntryKind::Directory, cx), None);
        assert_eq!(view.painted_browser_file_index(2, &module, EntryKind::WaveAudio, cx), None);
    });
    let device = visual
        .debug_bounds("browser-device-effect-hex.utility")
        .unwrap();
    let plugin = visual.debug_bounds("browser-vst3-row-1").unwrap();
    let sample = visual.debug_bounds("browser-entry-2").unwrap();
    assert!(device.origin.y < plugin.origin.y && plugin.origin.y < sample.origin.y);
    visual.simulate_keystrokes("down enter");
    editor.read_with(&visual, |view, cx| {
        assert!(matches!(
            view.browser_selected_item(cx),
            Some(BrowserItemKey::Device(..))
        ));
        assert!(view.browser_selected_sample(cx).is_none());
        assert!(view.pending_requests.is_empty());
        assert_eq!(
            view.status,
            "drag a browser device onto a track or device rail"
        );
    });
    let click_control = |visual: &mut VisualTestContext, selector: &'static str| {
        let control = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_click(control, Modifiers::default());
        visual.run_until_parked();
    };
    click_control(&mut visual, "browser-control-⋯");
    click_control(&mut visual, "browser-device-effect-hex.utility");
    let selector = "browser-collection-assign-0";
    let checkbox = visual.debug_bounds(selector).unwrap().center();
    visual.update(|window, cx| {
        window.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx);
        assert!(matches!(
            editor.read(cx).browser_selected_item(cx),
            Some(BrowserItemKey::Plugin(..))
        ));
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
    editor.read_with(&visual, |view, _| {
        assert!(view.browser.layout.collections[0].devices.is_empty());
        assert!(view.browser.layout.collections[0].plugins.is_empty());
    });
    click_control(&mut visual, selector);
    editor.read_with(&visual, |view, _| {
        assert_eq!(view.browser.layout.collections[0].plugins[0].module, module);
    });
    click_control(&mut visual, selector);
    visual.simulate_keystrokes("up");
    visual.simulate_keystrokes("down down");
    editor.read_with(&visual, |view, cx| {
        assert_eq!(view.browser_selected_sample(cx), Some(first.clone()));
    });
    // These are the same receive methods used by asynchronous catalog workers.
    // New device/sample matches shift global indices without changing selection.
    let extra = directory.0.join("0 utility.vst3");
    let earlier = directory.0.join("0 mix.wav");
    std::fs::copy(&wave, &earlier).unwrap();
    editor.update(&mut visual, |view, cx| {
        let mut refreshed = catalog;
        let mut added = original_plugin_catalog(extra);
        added.entries[0]
            .last_good
            .as_mut()
            .unwrap()
            .discovery
            .as_mut()
            .unwrap()
            .classes[0]
            .name = "another mix plugin".into();
        refreshed.entries.extend(added.entries);
        view.apply_plugin_catalog(refreshed, cx);
        assert_eq!(view.browser_selected_sample(cx), Some(first.clone()));
        view.apply_sample_catalog(
            hex_library::catalog::scan_samples(std::slice::from_ref(&directory.0)).catalog,
            cx,
        );
        assert_eq!(view.browser.selected_index, 4);
        assert_eq!(view.browser_selected_sample(cx), Some(first.clone()));
        assert!(
            view.browser_history_index(
                &BrowserItemKey::Entry(last.clone(), EntryKind::WaveAudio),
                cx
            )
            .is_some()
        );
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        assert!(view.error.is_none(), "sample import: {:?}", view.error);
        assert!(view.persistence.audio_batch.is_some());
        assert!(matches!(view.test_probes.last_enqueued_import_to_track.as_ref(), Some((path, target, _, _)) if path == &first && *target == track));
    });
}

#[gpui::test]
fn all_search_keeps_within_kind_order_and_single_kind_queries(cx: &mut TestAppContext) {
    use crate::editor::browser::BrowserItemKey;
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.run_until_parked();
    for (section, query) in [
        (BrowserSection::All, "e"),
        (BrowserSection::All, "VeCtOr"),
        (BrowserSection::All, "loop"),
        (BrowserSection::All, "no-such-result-3270"),
        (BrowserSection::All, ""),
        (BrowserSection::Samples, "loop"),
        (BrowserSection::Instruments, "i"),
        (BrowserSection::Plugins, "processor"),
        (BrowserSection::Place(directory.0.clone()), "loop"),
    ] {
        editor.update(&mut visual, |view, cx| {
            view.select_browser_source(section.clone(), cx);
            view.browser
                .search
                .update(cx, |input, cx| input.set_text(query, cx));
            view.sync_browser_query(cx);
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            let files: Vec<_> = view
                .browser_visible_entries(cx)
                .iter()
                .map(|row| BrowserItemKey::Entry(row.path.clone(), row.kind))
                .collect();
            let devices: Vec<_> = view
                .browser_visible_devices(cx)
                .iter()
                .map(|(class, row)| BrowserItemKey::Device(*class, row.type_id))
                .collect();
            let plugins: Vec<_> = view
                .browser_visible_plugins(cx)
                .iter()
                .map(|row| BrowserItemKey::Plugin(row.module.clone(), row.class.clone()))
                .collect();
            if section == BrowserSection::All {
                match query {
                    "VeCtOr" => assert!(!devices.is_empty() && files.is_empty()),
                    "loop" => assert!(!files.is_empty() && devices.is_empty()),
                    "no-such-result-3270" => {
                        assert!(files.is_empty() && devices.is_empty() && plugins.is_empty())
                    }
                    _ => {}
                }
            }
            let expected: Vec<_> = if section == BrowserSection::All && !query.is_empty() {
                devices.into_iter().chain(plugins).chain(files).collect()
            } else {
                files.into_iter().chain(devices).chain(plugins).collect()
            };
            let actual: Vec<_> = (0..expected.len())
                .map(|index| view.browser_item_at(index, cx).unwrap())
                .collect();
            assert_eq!(actual, expected, "section={section:?}, query={query}");
            for (index, key) in expected.iter().enumerate() {
                assert_eq!(view.browser_history_index(key, cx), Some(index));
            }
            assert!(view.browser_item_at(expected.len(), cx).is_none());
        });
    }
}

#[gpui::test]
fn pending_vst_new_track_paints_a_loading_row_before_worker_outcome(cx: &mut TestAppContext) {
    check_vst_proposal(cx, false, false, crate::editor::EditorMode::Arrangement);
}

#[gpui::test]
fn cancel_vst_new_track_removes_the_proposal_before_the_worker_terminal(cx: &mut TestAppContext) {
    check_vst_proposal(cx, true, false, crate::editor::EditorMode::Arrangement);
}

#[gpui::test]
fn cancel_vst_session_track_before_worker_terminal_restores_the_column(cx: &mut TestAppContext) {
    check_vst_proposal(cx, true, false, crate::editor::EditorMode::Session);
}

#[gpui::test]
fn failed_vst_session_track_retains_its_column_until_dismissed(cx: &mut TestAppContext) {
    check_vst_proposal(cx, false, false, crate::editor::EditorMode::Session);
}

#[gpui::test]
fn pending_vst_slot_retains_failed_load_at_the_requested_chain_position(cx: &mut TestAppContext) {
    check_vst_proposal(cx, false, true, crate::editor::EditorMode::Arrangement);
}

#[gpui::test]
fn cancel_vst_slot_with_keyboard_preserves_the_existing_chain(cx: &mut TestAppContext) {
    check_vst_proposal(cx, true, true, crate::editor::EditorMode::Arrangement);
}

fn check_vst_proposal(
    cx: &mut TestAppContext,
    cancel_first: bool,
    existing_chain: bool,
    mode: crate::editor::EditorMode,
) {
    use hex_project::TrackDeviceSlot;
    use hex_session::service::{
        CanonicalAudioSourceSnapshot, PluginEffectDestination, Request, Service, WorkerAudioSink,
    };
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    // Hold only the Session control worker so Cancel can reliably win before
    // the request reaches preparation. The worker still returns its own event.
    struct Gate {
        armed: Arc<AtomicBool>,
        entered: mpsc::SyncSender<()>,
        release: mpsc::Receiver<()>,
    }
    impl WorkerAudioSink for Gate {
        fn initialize(&mut self, _: &AtomicBool) -> Result<u32, String> {
            Ok(48_000)
        }
        fn canonical_changed(&mut self, _: Arc<CanonicalAudioSourceSnapshot>) {}
        fn poll(&mut self) {
            if self.armed.swap(false, Ordering::AcqRel) {
                self.entered.try_send(()).unwrap();
                let _ = self.release.recv_timeout(Duration::from_secs(3));
            }
        }
        fn close(&mut self) {}
    }
    let armed = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let service = if cancel_first {
        Service::with_audio_sink(
            32,
            8_000_000,
            None,
            Box::new(Gate {
                armed: Arc::clone(&armed),
                entered: entered_tx,
                release: release_rx,
            }),
        )
    } else {
        Service::new(48_000, 32, 8_000_000)
    }
    .unwrap();
    let (mut visual, editor, tracks) =
        crate::editor::track_reorder_ui_test::live_tracks_on_service(cx, 1, 0, service);
    let track = tracks[0];
    let before_device = existing_chain.then(|| {
        editor.update(&mut visual, |view, cx| {
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap();
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state,
                }
            ))));
            let event = crate::editor::track_reorder_ui_test::next(&view.service);
            assert!(event.error.is_none(), "{:?}", event.error);
            let id = event.state.project.track(track).unwrap().devices()[0].id();
            view.receive(event);
            view.audio_detail.clip_view_open = true;
            view.device_panel.active = true;
            cx.notify();
            id
        })
    });
    let directory = PreferencesTestDirectory::new();
    let module = directory.0.canonicalize().unwrap().join("Original.vst3");
    let mut catalog = original_plugin_catalog(module.clone());
    let class = &mut catalog.entries[0]
        .last_good
        .as_mut()
        .unwrap()
        .discovery
        .as_mut()
        .unwrap()
        .classes[0];
    class.class_flags = Some(0);
    class.subcategories = Some("Fx".into());
    class.class_vendor = Some("Original Vendor".into());
    class.class_version = Some("1".into());
    class.class_sdk_version = Some("3.8".into());
    let selection = catalog.select_effect(&module, [1; 16]).unwrap();

    if cancel_first {
        armed.store(true, Ordering::Release);
        entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    let prior = editor.read_with(&visual, |view, _| view.state.clone().unwrap());
    let session = mode == crate::editor::EditorMode::Session;
    editor.update(&mut visual, |view, cx| {
        view.set_mode(mode);
        let before = view.state.as_ref().unwrap().project.next_identity();
        view.selected_track = Some(track);
        let destination = if existing_chain {
            PluginEffectDestination::Track(track)
        } else {
            PluginEffectDestination::NewTrack {
                before_track: Some(track),
                slot: TrackDeviceSlot::Effect,
                gain: 1.0,
                track_identity: before,
            }
        };
        view.insert_plugin_effect(&selection, destination, before_device, cx);
        assert!(view.device_panel.pending_plugin_effect.is_some());
        cx.notify();
    });
    // Paint without advancing the editor's worker-receive timer.
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.pending_plugin_effect.is_some(),
            "pending load must reach repaint"
        );
        assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 1);
        assert_eq!(view.selected_track, Some(track));
    });
    let (surface, cancel, dismiss) = if existing_chain {
        (
            "device-chain-loading-slot",
            "device-chain-loading-cancel",
            "device-chain-loading-dismiss",
        )
    } else if session {
        (
            "session-pending-device-track",
            "session-pending-device-cancel",
            "session-pending-device-dismiss",
        )
    } else {
        (
            "arrangement-pending-device-track",
            "arrangement-pending-device-cancel",
            "arrangement-pending-device-dismiss",
        )
    };
    let pending = visual.debug_bounds(surface).expect("loading proposal");
    let cancel_bounds = visual.debug_bounds(cancel).expect("cancel on proposal");
    let original = Box::leak(
        before_device
            .map_or_else(
                || {
                    if session {
                        format!("session-track-{}", track.value())
                    } else {
                        format!("arrangement-track-header-{}", track.value())
                    }
                },
                |id| format!("device-drop-card-{}", id.value()),
            )
            .into_boxed_str(),
    );
    let original_bounds = visual.debug_bounds(original).unwrap();
    assert!(pending.contains(&cancel_bounds.center()));
    if existing_chain || session {
        assert!(pending.right() <= original_bounds.left());
    } else {
        assert!(pending.bottom() <= original_bounds.top());
    }

    if cancel_first {
        if existing_chain || session {
            let focus = editor.read_with(&visual, |view, _| {
                view.device_panel
                    .proposed_plugin_action_focus
                    .as_ref()
                    .unwrap()
                    .clone()
            });
            visual.update(|window, _| focus.focus(window));
            visual.simulate_keystrokes("enter");
        } else {
            visual.simulate_click(cancel_bounds.center(), Modifiers::default());
        }
        visual.run_until_parked();
        assert!(visual.debug_bounds(surface).is_none());
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.pending_plugin_effect.is_some())
        });
        release_tx.send(()).unwrap();
    }
    editor.update(&mut visual, |view, cx| {
        let event = crate::editor::track_reorder_ui_test::next(&view.service);
        assert_eq!(event.plugin_effect_complete.len(), 1);
        assert!(!event.plugin_effect_complete[0].accepted);
        assert_eq!(
            event.plugin_effect_complete[0].control.is_cancelled(),
            cancel_first
        );
        if !cancel_first {
            assert!(
                event
                    .error
                    .as_ref()
                    .unwrap()
                    .contains("vst3 hosting unavailable")
            );
        }
        view.receive(event);
        assert!(view.device_panel.pending_plugin_effect.is_none());
        assert_eq!(view.selected_track, Some(track));
        let state = view.state.as_ref().unwrap();
        assert_eq!(state.revision, prior.revision);
        assert_eq!(state.project, prior.project);
        assert_eq!(state.can_undo, prior.can_undo);
        cx.notify();
    });
    visual.run_until_parked();
    if !cancel_first {
        assert_eq!(visual.debug_bounds(surface), Some(pending));
        assert!(visual.debug_bounds(cancel).is_none());
        let dismiss = visual
            .debug_bounds(dismiss)
            .expect("failed proposal retains an explicit dismissal");
        visual.simulate_click(dismiss.center(), Modifiers::default());
        visual.run_until_parked();
    }
    assert!(visual.debug_bounds(surface).is_none());
    let original_bounds = visual.debug_bounds(original).unwrap();
    if existing_chain || session {
        assert!(original_bounds.left() < pending.right());
    } else {
        assert!(original_bounds.top() < pending.bottom());
    }
}

#[gpui::test]
fn vst_browser_drag_captures_the_header_lane_or_new_track(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    use hex_project::TrackDeviceSlot;
    use hex_session::service::PluginEffectDestination;
    for (mode, lane, new_track_slot) in [
        (crate::editor::EditorMode::Arrangement, false, None),
        (crate::editor::EditorMode::Session, false, None),
        (crate::editor::EditorMode::Arrangement, true, None),
        (
            crate::editor::EditorMode::Arrangement,
            true,
            Some(TrackDeviceSlot::Effect),
        ),
        (
            crate::editor::EditorMode::Arrangement,
            true,
            Some(TrackDeviceSlot::Instrument),
        ),
        (
            crate::editor::EditorMode::Session,
            false,
            Some(TrackDeviceSlot::Instrument),
        ),
    ] {
        let (handle, editor, tracks, directory, _) =
            browser_drag_fixture_with_tracks(cx, &["selected", "target"]);
        let module = directory.0.canonicalize().unwrap().join("Original.vst3");
        let mut catalog = original_plugin_catalog(module);
        let class = &mut catalog.entries[0]
            .last_good
            .as_mut()
            .unwrap()
            .discovery
            .as_mut()
            .unwrap()
            .classes[0];
        class.class_flags = Some(0);
        class.subcategories = Some(
            if new_track_slot == Some(TrackDeviceSlot::Instrument) {
                "Instrument|Synth"
            } else {
                "Fx"
            }
            .into(),
        );
        class.class_vendor = Some("Original Vendor".into());
        class.class_version = Some("1".into());
        class.class_sdk_version = Some("3.8".into());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(tracks[0]);
            view.mode = mode;
            view.select_browser_source(BrowserSection::Plugins, cx);
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        editor.update(&mut visual, |view, cx| {
            view.apply_plugin_catalog(catalog, cx);
            cx.notify();
        });
        visual.run_until_parked();
        let source = visual.debug_bounds("browser-vst3-row-0").unwrap().center();
        let selector = Box::leak(
            format!(
                "{}-{}",
                if lane {
                    "arrangement-lane"
                } else if mode == crate::editor::EditorMode::Arrangement {
                    "arrangement-track-header"
                } else if new_track_slot.is_some() {
                    "console-column-header-before"
                } else {
                    "session-track"
                },
                tracks[1].value()
            )
            .into_boxed_str(),
        );
        let bounds = visual.debug_bounds(selector).unwrap();
        let target = if lane && new_track_slot.is_some() {
            point(bounds.center().x, bounds.origin.y)
        } else {
            bounds.center()
        };
        for refusal in 0..2 {
            visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                point(source.x + px(12.0), source.y),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.run_until_parked();
            editor.update(&mut visual, |view, _| {
                if refusal == 0 {
                    view.worker_requests_pending = 1;
                } else {
                    view.project_generation += 1;
                }
            });
            visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            editor.update(&mut visual, |view, cx| {
                assert!(view.device_panel.pending_plugin_effect.is_none());
                assert!(view.device_panel.active_native_drag.is_none());
                if refusal == 0 {
                    view.worker_requests_pending = 0;
                } else {
                    view.project_generation -= 1;
                }
                cx.notify();
            });
            visual.run_until_parked();
        }
        let original_feedback = visual.rendered_background(selector);
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(source.x + px(12.0), source.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        if lane {
            assert!(
                visual
                    .debug_bounds("arrangement-device-drop-preview")
                    .is_some()
            );
        } else {
            assert_ne!(visual.rendered_background(selector), original_feedback);
        }
        editor.read_with(&visual, |view, _| {
            assert!(
                view.device_panel.pending_plugin_effect.is_none(),
                "hover must not instantiate the plugin"
            )
        });
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            let pending = view
                .device_panel
                .pending_plugin_effect
                .as_ref()
                .unwrap_or_else(|| {
                    panic!("header drop must reach the plugin worker: {:?}", view.error)
                });
            assert_eq!(
                pending.proposal.destination,
                match new_track_slot {
                    Some(slot) => PluginEffectDestination::NewTrack {
                        before_track: Some(tracks[1]),
                        slot,
                        gain: 0.251_188_64,
                        track_identity: view.state.as_ref().unwrap().project.next_identity(),
                    },
                    None => PluginEffectDestination::Track(tracks[1]),
                }
            );
            assert_eq!(
                pending.proposal.before, None,
                "no device-card insertion anchor"
            );
            assert_eq!(view.selected_track, Some(tracks[0]));
        });
    }
}

#[gpui::test]
fn vst3_browser_drop_on_arrangement_header_column_gaps_and_tail_inserts_tracks(
    cx: &mut TestAppContext,
) {
    use hex_project::TrackDeviceSlot;
    use hex_session::service::PluginEffectDestination;

    for (slot, subcategories) in [
        (TrackDeviceSlot::Effect, "Fx"),
        (TrackDeviceSlot::Instrument, "Instrument|Synth"),
    ] {
        for drop_below_last in [false, true] {
            let (handle, editor, tracks, directory, _) =
                browser_drag_fixture_with_tracks(cx, &["selected", "target"]);
            let module = directory.0.canonicalize().unwrap().join("Original.vst3");
            let mut catalog = original_plugin_catalog(module);
            let class = &mut catalog.entries[0]
                .last_good
                .as_mut()
                .unwrap()
                .discovery
                .as_mut()
                .unwrap()
                .classes[0];
            class.class_flags = Some(0);
            class.subcategories = Some(subcategories.into());
            class.class_vendor = Some("Original Vendor".into());
            class.class_version = Some("1".into());
            class.class_sdk_version = Some("3.8".into());
            let mut visual = VisualTestContext::from_window(handle, cx);
            visual.run_until_parked();
            editor.update(&mut visual, |view, cx| {
                view.selected_track = Some(tracks[0]);
                view.mode = crate::editor::EditorMode::Arrangement;
                view.select_browser_source(BrowserSection::Plugins, cx);
            });
            let deadline = crate::test_wait::hang_deadline();
            loop {
                visual.run_until_parked();
                if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            editor.update(&mut visual, |view, cx| {
                view.apply_plugin_catalog(catalog, cx);
                cx.notify();
            });
            visual.run_until_parked();
            let source = visual.debug_bounds("browser-vst3-row-0").unwrap().center();
            let header = visual
                .debug_bounds(Box::leak(
                    format!("arrangement-track-header-{}", tracks[1].value()).into_boxed_str(),
                ))
                .expect("second track header");
            let target = if drop_below_last {
                point(header.center().x, header.bottom() + px(16.0))
            } else {
                point(header.center().x, header.origin.y)
            };
            visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(
                point(source.x + px(12.0), source.y),
                MouseButton::Left,
                Modifiers::default(),
            );
            visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            assert!(
                visual
                    .debug_bounds("arrangement-device-drop-preview")
                    .is_some(),
                "vst3 header-column drop must show insertion preview"
            );
            visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
            editor.read_with(&visual, |view, _| {
                let pending = view
                    .device_panel
                    .pending_plugin_effect
                    .as_ref()
                    .unwrap_or_else(|| {
                        panic!(
                            "vst3 header-column drop must enqueue new track insertion: {:?}",
                            view.error
                        )
                    });
                assert_eq!(
                    pending.proposal.destination,
                    PluginEffectDestination::NewTrack {
                        before_track: (!drop_below_last).then_some(tracks[1]),
                        slot,
                        gain: 0.251_188_64,
                        track_identity: view.state.as_ref().unwrap().project.next_identity(),
                    }
                );
                assert!(view.error.is_none(), "{:?}", view.error);
                assert_eq!(view.selected_track, Some(tracks[0]));
            });
        }
    }
}

#[gpui::test]
fn vst3_instrument_browser_drop_on_existing_empty_track_header_lane_and_session(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    use hex_session::service::PluginEffectDestination;

    for (mode, selector_prefix, select_target) in [
        (
            crate::editor::EditorMode::Arrangement,
            "arrangement-track-header",
            false,
        ),
        (
            crate::editor::EditorMode::Arrangement,
            "arrangement-lane",
            false,
        ),
        (crate::editor::EditorMode::Session, "session-track", false),
        (
            crate::editor::EditorMode::Arrangement,
            "device-drop-end",
            true,
        ),
    ] {
        let (handle, editor, tracks, directory, _) =
            browser_drag_fixture_with_tracks(cx, &["selected", "target"]);
        let module = directory.0.canonicalize().unwrap().join("Original.vst3");
        let mut catalog = original_plugin_catalog(module);
        let class = &mut catalog.entries[0]
            .last_good
            .as_mut()
            .unwrap()
            .discovery
            .as_mut()
            .unwrap()
            .classes[0];
        class.class_flags = Some(0);
        class.subcategories = Some("Instrument|Synth".into());
        class.class_vendor = Some("Original Vendor".into());
        class.class_version = Some("1".into());
        class.class_sdk_version = Some("3.8".into());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(if select_target { tracks[1] } else { tracks[0] });
            if select_target {
                view.audio_detail.clip_view_open = true;
                view.device_panel.active = true;
            }
            view.mode = mode;
            view.select_browser_source(BrowserSection::Plugins, cx);
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            visual.run_until_parked();
            if editor.read_with(&visual, |view, _| !view.browser.plugins.loading) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        editor.update(&mut visual, |view, cx| {
            view.apply_plugin_catalog(catalog, cx);
            cx.notify();
        });
        visual.run_until_parked();
        let source = visual.debug_bounds("browser-vst3-row-0").unwrap().center();
        let selector =
            Box::leak(format!("{selector_prefix}-{}", tracks[1].value()).into_boxed_str());
        let target = visual.debug_bounds(selector).unwrap().center();
        visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            point(source.x + px(12.0), source.y),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(target, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(target, MouseButton::Left, Modifiers::default());
        editor.read_with(&visual, |view, _| {
            let pending = view
                .device_panel
                .pending_plugin_effect
                .as_ref()
                .unwrap_or_else(|| {
                    panic!(
                        "vst3 instrument drop on {selector_prefix} must enqueue insertion: {:?}",
                        view.error
                    )
                });
            assert_eq!(
                pending.proposal.destination,
                PluginEffectDestination::Instrument(tracks[1])
            );
            assert_eq!(pending.proposal.before, None);
            assert!(view.error.is_none(), "{:?}", view.error);
        });
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn clap_browser_click_and_catalog_refresh_follow_descriptor_id(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, directory, _) = browser_drag_fixture(cx);
    let path = directory.0.canonicalize().unwrap().join("Pair.clap");
    let second_name = "séCoNd\u{2068}FX\u{2069}";
    let descriptor = |id: &str, name: &str, feature: &str| {
        serde_json::json!({
            "api": [1, 2, 0], "id": id, "name": name, "vendor": "original fixture",
            "url": "", "manual_url": "", "support_url": "", "version": "1",
            "description": "", "features": [feature]
        })
    };
    let mut catalog = hex_plugin_catalog::Catalog::default();
    catalog.clap_entries.push(
        serde_json::from_value(serde_json::json!({
            "path": path, "last_good": {
                "supplied_path": path, "canonical_path": path, "bundle_name": "Pair",
                "executable_relative_path": "Contents/MacOS/Pair",
                "executable_sha256": "c".repeat(64), "thin_arm64_module": true
            },
            "descriptors": [
                descriptor("org.hex.first", "first", "instrument"),
                descriptor("org.hex.second", second_name, "audio-effect")
            ],
            "failure": null
        }))
        .unwrap(),
    );
    catalog.validate().unwrap();
    let rows = catalog.clap_rows("");
    assert_eq!(
        rows[0].reported_role,
        Some(hex_plugin_catalog::PluginRole::Instrument)
    );
    assert_eq!(
        rows[1].reported_role,
        Some(hex_plugin_catalog::PluginRole::Effect)
    );
    assert!(rows.iter().all(|row| row.selection.is_none()));
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.selected_track = Some(track);
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.apply_plugin_catalog(catalog.clone(), cx);
        cx.notify();
    });
    visual.run_until_parked();
    let second = visual.debug_bounds("browser-vst3-row-1").unwrap();
    let source = second.center();
    visual.simulate_mouse_down(source, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(source.x + px(12.0), source.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.active_native_drag.is_some(),
            "CLAP effect should start a device drag"
        )
    });
    visual.simulate_mouse_up(source, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_click(second.center(), Modifiers::default());
    editor.update(&mut visual, |view, cx| {
        assert_eq!(
            view.browser.selected_index, 1,
            "click selected the wrong descriptor"
        );
        assert_eq!(
            crate::theme::text(view.browser_selected_label(cx)).as_ref(),
            second_name
        );
        let selected = view.browser_selected_item(cx).unwrap();
        let descriptors = &mut catalog.clap_entries[0].descriptors;
        descriptors[0].name = "duplicate".into();
        descriptors[1].name = "duplicate".into();
        descriptors.swap(0, 1);
        view.apply_plugin_catalog(catalog, cx);
        assert_eq!(view.browser.selected_index, 0);
        assert_eq!(view.browser_selected_item(cx), Some(selected));
    });
    visual.simulate_keystrokes("enter");
    editor.read_with(&visual, |view, _| {
        let pending = view
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .unwrap_or_else(|| panic!("CLAP insertion failed: {:?}", view.error));
        assert_eq!(
            pending.proposal.destination,
            hex_session::service::PluginEffectDestination::Track(track)
        );
        assert!(view.status.starts_with("loading clap"));
    });
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_vst3_scan_button_live_updates_label_when_option_is_held(cx: &mut TestAppContext) {
    let (handle, editor, _track, directory, _wave) = browser_drag_fixture(cx);
    let physical = directory.0.canonicalize().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(physical.join("absent.app"), physical.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        cx.notify();
    });
    visual.run_until_parked();
    let normal_width = visual.debug_bounds("browser-vst3-scan").unwrap().size.width;

    visual.simulate_event(gpui::ModifiersChangedEvent {
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::default()
        },
        capslock: Default::default(),
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.interaction.option_held);
    });
    let option_width = visual.debug_bounds("browser-vst3-scan").unwrap().size.width;
    assert!(
        option_width > normal_width,
        "holding option must repaint scan vst3 as rescan all vst3 ({option_width:?} <= {normal_width:?})"
    );

    visual.simulate_event(gpui::ModifiersChangedEvent {
        modifiers: Modifiers::default(),
        capslock: Default::default(),
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.interaction.option_held);
    });
    let released_width = visual.debug_bounds("browser-vst3-scan").unwrap().size.width;
    assert_eq!(released_width, normal_width);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_vst3_quick_scan_without_helper_refreshes_deleted_plugins(cx: &mut TestAppContext) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let mut log = hex_diagnostics::SessionLog::start(directory.0.join("scan-log")).unwrap();
    cx.update(|cx| crate::diagnostics::install_session_log(cx, Ok(log.handle())));
    let root = directory.0.canonicalize().unwrap();
    let path = root.join("plugin-catalog.json");
    let catalog = original_plugin_catalog(root.join("Deleted.vst3"));
    std::fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();
    std::fs::create_dir(root.join("New.vst3")).unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(None, root.join("browser.json"));
        view.set_plugin_test_roots(vec![root]);
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.apply_plugin_catalog(catalog, cx);
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("browser-vst3-row-0").is_some());
    let scan = visual.debug_bounds("browser-vst3-scan").unwrap();
    visual.simulate_click(scan.center(), Modifiers::default());
    wait_for_plugin_scan(&mut visual, &editor);
    editor.read_with(&visual, |view, cx| {
        assert!(
            view.browser_visible_plugins(cx).is_empty(),
            "deleted plugin still visible"
        );
        assert!(view.browser.plugins.status.contains("1 removed"));
        assert!(
            view.browser
                .plugins
                .status
                .contains("discovery unavailable")
        );
        assert!(view.browser.plugins.diagnostics.is_none());
    });
    log.shutdown().unwrap();
    let trace = std::fs::read_to_string(log.path()).unwrap();
    assert!(trace.lines().any(|line| line.contains("category=plugin")
        && line.contains("1 removed")
        && line.contains("discovery unavailable")));
    assert!(
        hex_plugin_catalog::Catalog::load(&path)
            .unwrap()
            .entries
            .is_empty()
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_vst3_scan_during_catalog_load_can_be_cancelled_or_run_after_restore(
    cx: &mut TestAppContext,
) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let root = directory.0.canonicalize().unwrap();
    let path = root.join("plugin-catalog.json");
    let catalog = original_plugin_catalog(root.join("Deleted.vst3"));
    std::fs::write(&path, serde_json::to_vec(&catalog).unwrap()).unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    for cancel in [true, false] {
        editor.update(&mut visual, |view, cx| {
            view.set_plugin_test_app(None, root.join("browser.json"));
            view.set_plugin_test_roots(vec![root.clone()]);
            view.select_browser_source(BrowserSection::Plugins, cx);
            // Hold the loading state across clicks independently of filesystem speed.
            view.browser.plugins.loading = true;
            cx.notify();
        });
        visual.run_until_parked();
        for _ in 0..if cancel { 2 } else { 1 } {
            let scan = visual.debug_bounds("browser-vst3-scan").unwrap();
            visual.simulate_click(scan.center(), Modifiers::default());
            visual.run_until_parked();
        }
        assert_eq!(
            hex_plugin_catalog::Catalog::load(&path)
                .unwrap()
                .entries
                .len(),
            1
        );
        editor.update(&mut visual, |view, cx| {
            view.browser.plugins.loading = false;
            view.start_plugin_catalog(cx);
        });
        wait_for_plugin_scan(&mut visual, &editor);
        assert_eq!(
            hex_plugin_catalog::Catalog::load(&path)
                .unwrap()
                .entries
                .len(),
            usize::from(cancel)
        );
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[gpui::test]
fn browser_clap_scan_without_helper_preserves_catalog(cx: &mut TestAppContext) {
    let (handle, editor, _, directory, _) = browser_drag_fixture(cx);
    let root = directory.0.canonicalize().unwrap();
    let mut visual = VisualTestContext::from_window(handle, cx);
    wait_for_plugin_scan(&mut visual, &editor);
    editor.update(&mut visual, |view, cx| {
        view.set_plugin_test_app(None, root.join("browser.json"));
        view.select_browser_source(BrowserSection::Plugins, cx);
        view.apply_plugin_catalog(original_plugin_catalog(root.join("Keep.vst3")), cx);
        cx.notify();
    });
    visual.run_until_parked();
    let scan = visual
        .debug_bounds("browser-clap-scan")
        .expect("scan clap button");
    visual.simulate_click(scan.center(), Modifiers::default());
    wait_for_plugin_scan(&mut visual, &editor);
    editor.read_with(&visual, |view, cx| {
        assert!(
            view.browser
                .plugins
                .status
                .contains("clap helper unavailable")
        );
        assert!(!view.browser_visible_plugins(cx).is_empty());
    });
}
