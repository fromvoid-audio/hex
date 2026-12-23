use super::*;
use crate::storage::{MAX_PATH_BYTES, TestDirectory};
use std::fs;

#[test]
fn vst3_scan_sources_default_for_older_preferences_and_round_trip() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    fs::write(&config, br#"{"version":1,"additional_places":[]}"#).unwrap();
    let mut places = load(&config).unwrap();
    assert_eq!(places.vst3_scan_sources(), &Vst3ScanSources::default());
    places
        .set_vst3_scan_sources(Vst3ScanSources {
            system: false,
            user: true,
            custom_enabled: false,
            custom_folder: Some(PathBuf::from("/offline/plug-ins")),
        })
        .unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
}

#[test]
fn vst3_scan_sources_setters_validate_custom_folder_before_mutating() {
    let mut places = BrowserPlaces::default();
    let valid = PathBuf::from("/offline/plug-ins");
    places
        .set_vst3_scan_custom_folder(Some(valid.clone()))
        .unwrap();
    assert_eq!(
        places.vst3_scan_sources().custom_folder,
        Some(valid.clone())
    );

    assert!(matches!(
        places.set_vst3_scan_custom_folder(Some(PathBuf::new())),
        Err(PreferencesError::EmptyPath)
    ));
    assert!(matches!(
        places.set_vst3_scan_custom_folder(Some(PathBuf::from("/bad\0plugin"))),
        Err(PreferencesError::InvalidDocument(_))
    ));
    assert!(matches!(
        places.set_vst3_scan_sources(Vst3ScanSources {
            system: false,
            user: false,
            custom_enabled: true,
            custom_folder: Some(PathBuf::from(format!("/{}", "x".repeat(MAX_PATH_BYTES)))),
        }),
        Err(PreferencesError::PathTooLong {
            maximum: MAX_PATH_BYTES
        })
    ));
    // Rejected setters must preserve prior valid state.
    assert_eq!(places.vst3_scan_sources().custom_folder, Some(valid));
    assert!(places.vst3_scan_sources().system);
}

#[cfg(unix)]
#[test]
fn load_and_save_refuse_symlink_preferences_files() {
    use std::os::unix::fs::symlink;
    let directory = TestDirectory::new("hex-browser-places-symlink");
    let real = directory.0.join("real.json");
    let link = directory.0.join("browser.json");
    let valid = br#"{"version":1,"additional_places":[]}"#;
    fs::write(&real, valid).unwrap();
    symlink(&real, &link).unwrap();

    assert!(matches!(load(&link), Err(PreferencesError::Io(_))));
    assert!(matches!(
        save(&link, &BrowserPlaces::default()),
        Err(PreferencesError::Io(_))
    ));
    assert_eq!(fs::read(&real).unwrap(), valid);
}

#[test]
fn future_schema_version_with_unknown_fields_reports_unsupported_version_and_preserves_bytes() {
    let directory = TestDirectory::new("hex-browser-places-version");
    let config = directory.0.join("browser.json");
    let future = br#"{"version":2,"additional_places":[],"future_v2_flag":true}"#;
    fs::write(&config, future).unwrap();
    let err = load(&config).unwrap_err();
    match err {
        PreferencesError::InvalidDocument(msg) => {
            assert!(
                msg.contains("unsupported version 2"),
                "expected unsupported version error, got: {msg}"
            );
        }
        other => panic!("expected InvalidDocument, got {other:?}"),
    }
    assert!(save(&config, &BrowserPlaces::default()).is_err());
    assert_eq!(fs::read(&config).unwrap(), future);
}

#[test]
fn missing_file_is_empty_and_save_round_trips_ordered_missing_paths() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    assert_eq!(
        load(&config).expect("missing defaults"),
        BrowserPlaces::default()
    );
    let places = BrowserPlaces::new([
        PathBuf::from("/path/that/no-longer-exists"),
        PathBuf::from("/another/offline/place"),
    ])
    .expect("places");
    save(&config, &places).expect("atomic save");
    assert_eq!(load(&config).expect("load saved"), places);
}

#[test]
fn duplicate_places_keep_first_order_and_empty_or_nul_paths_are_rejected() {
    let places = BrowserPlaces::new([
        PathBuf::from("/first"),
        PathBuf::from("/second"),
        PathBuf::from("/first"),
    ])
    .expect("deduplicated places");
    assert_eq!(
        places.additional(),
        &[PathBuf::from("/first"), PathBuf::from("/second")]
    );
    assert!(matches!(
        BrowserPlaces::new([PathBuf::new()]),
        Err(PreferencesError::EmptyPath)
    ));
    assert!(matches!(
        BrowserPlaces::new([PathBuf::from("/bad\0place")]),
        Err(PreferencesError::InvalidDocument(_))
    ));
}

#[test]
fn malformed_document_is_reported_without_changing_its_bytes() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let corrupt = br#"{"version":99,"additional_places":[]}"#;
    fs::write(&config, corrupt).expect("write malformed document");
    assert!(matches!(
        load(&config),
        Err(PreferencesError::InvalidDocument(_))
    ));
    assert_eq!(fs::read(&config).expect("read preserved document"), corrupt);
}

#[test]
fn save_refuses_to_replace_malformed_preferences() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let corrupt = b"not json";
    fs::write(&config, corrupt).expect("write malformed document");
    let places = BrowserPlaces::new([PathBuf::from("/new-folder")]).expect("new place");
    assert!(matches!(
        save(&config, &places),
        Err(PreferencesError::InvalidDocument(_))
    ));
    assert_eq!(fs::read(&config).expect("read preserved document"), corrupt);
}

#[test]
fn oversized_paths_are_rejected_before_serialization() {
    let path = PathBuf::from(format!("/{}", "x".repeat(MAX_PATH_BYTES)));
    assert!(matches!(
        BrowserPlaces::new([path]),
        Err(PreferencesError::PathTooLong {
            maximum: MAX_PATH_BYTES
        })
    ));
}

#[test]
fn aggregate_path_payload_is_bounded_before_serialization() {
    let paths =
        (0..5).map(|index| PathBuf::from(format!("/{index}-{}", "x".repeat(MAX_PATH_BYTES / 2))));
    assert!(matches!(
        BrowserPlaces::new(paths),
        Err(PreferencesError::DocumentTooLarge { .. })
    ));
}

#[cfg(unix)]
#[test]
fn non_utf8_unix_path_bytes_round_trip() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let path = PathBuf::from(OsString::from_vec(b"/tmp/folder-\xff".to_vec()));
    let places = BrowserPlaces::new([path]).expect("native path");
    save(&config, &places).expect("save native path");
    assert_eq!(load(&config).expect("load native path"), places);
}

#[test]
fn many_places_round_trip_in_order_with_icons_and_visibility() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let paths = (0..48)
        .map(|index| PathBuf::from(format!("/place-{index}")))
        .collect::<Vec<_>>();
    let mut places = BrowserPlaces::new(paths.clone()).unwrap();
    for path in &paths {
        places.set_icon(path, Some("samples")).unwrap();
        places.set_place_hidden(path, true).unwrap();
    }
    save(&config, &places).unwrap();
    let loaded = load(&config).unwrap();
    assert_eq!(loaded.additional(), paths);
    assert_eq!(loaded, places);
}

#[test]
fn place_icons_round_trip_by_native_identity_allow_reuse_and_preserve_unknown() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let first = directory.0.join("one/same");
    let second = directory.0.join("two/same");
    let mut places = BrowserPlaces::new([second.clone(), first.clone()]).unwrap();
    assert_eq!(places.icon(&first), None);
    places.set_icon(&first, Some("samples")).unwrap();
    places.set_icon(&second, Some("samples")).unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
    places
        .set_icon(&second, Some("future-bundled-icon"))
        .unwrap();
    save(&config, &places).unwrap();
    let loaded = load(&config).unwrap();
    assert_eq!(loaded.additional(), &[second.clone(), first.clone()]);
    assert_eq!(loaded.icon(&first), Some("samples"));
    assert_eq!(loaded.icon(&second), Some("future-bundled-icon"));
    places.set_icon(&first, None).unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap().icon(&first), None);
    assert!(
        places
            .set_icon(&directory.0.join("absent"), Some("folder"))
            .is_err()
    );
    assert!(
        places
            .set_icon(&first, Some(&"x".repeat(MAX_PLACE_ICON_ID_BYTES + 1)))
            .is_err()
    );
    assert!(places.set_icon(&first, Some("bad\nicon")).is_err());
}

#[test]
fn invalid_icon_metadata_refuses_load_and_preserves_original_on_save() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let stored = serde_json::json!({"encoding":"utf8", "value":"/added"});
    let icon = serde_json::json!({"path":stored.clone(), "id":"samples"});
    for icons in [
        serde_json::json!([icon.clone(), icon]),
        serde_json::json!([{"path":{"encoding":"utf8", "value":"/orphan"}, "id":"folder"}]),
        serde_json::json!([{"path":stored.clone(), "id":""}]),
        serde_json::json!([{"path":stored.clone(), "id":"x".repeat(65)}]),
    ] {
        let bytes = serde_json::to_vec(&serde_json::json!({"version":1,
            "additional_places":[stored.clone()], "place_icons":icons}))
        .unwrap();
        fs::write(&config, &bytes).unwrap();
        assert!(load(&config).is_err());
        assert!(save(&config, &BrowserPlaces::default()).is_err());
        assert_eq!(fs::read(&config).unwrap(), bytes);
    }
    fs::write(
        &config,
        br#"{"version":1,"additional_places":[{"encoding":"utf8","value":"/added"}]}"#,
    )
    .unwrap();
    assert_eq!(load(&config).unwrap().icon(Path::new("/added")), None);
}

#[cfg(unix)]
#[test]
fn place_icon_keys_preserve_non_utf8_native_paths() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let path = directory.0.join(OsString::from_vec(vec![b'f', 0xff]));
    let mut places = BrowserPlaces::new([path.clone()]).unwrap();
    places.set_icon(&path, Some("waveform")).unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
    assert_eq!(load(&config).unwrap().icon(&path), Some("waveform"));
}

#[test]
fn builtin_sources_and_hidden_places_round_trip_without_path_or_icon_loss() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let first = directory.0.join("one/same");
    let second = directory.0.join("two/same");
    let mut places = BrowserPlaces::new([first.clone(), second.clone()]).unwrap();
    places.set_icon(&first, Some("samples")).unwrap();
    places.set_place_hidden(&first, true).unwrap();
    places
        .set_builtin_icon(BrowserBuiltin::Home, Some("future-bundled-icon"))
        .unwrap();
    places
        .set_builtin_icon(BrowserBuiltin::Music, Some("samples"))
        .unwrap();
    for source in [
        BrowserBuiltin::Home,
        BrowserBuiltin::Music,
        BrowserBuiltin::Samples,
    ] {
        places.set_builtin_hidden(source, true);
    }
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
    assert_eq!(
        load(&config).unwrap().additional(),
        &[first.clone(), second.clone()]
    );
    assert_eq!(
        load(&config).unwrap().builtin_icon(BrowserBuiltin::Home),
        Some("future-bundled-icon")
    );
    places.set_builtin_icon(BrowserBuiltin::Home, None).unwrap();
    places.set_builtin_hidden(BrowserBuiltin::Music, false);
    places.set_place_hidden(&first, false).unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
    assert!(!places.place_hidden(&second));
    assert_eq!(places.icon(&first), Some("samples"));
    assert!(
        !first.exists() && !second.exists(),
        "preferences must not create source folders"
    );
}

#[test]
fn relocating_a_place_keeps_order_icon_and_hidden_state_and_refuses_aliases() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let [first, moved, last, new] =
        ["first", "old/samples", "last", "new/samples"].map(|name| directory.0.join(name));
    let mut places = BrowserPlaces::new([first.clone(), moved.clone(), last.clone()]).unwrap();
    places.set_icon(&moved, Some("samples")).unwrap();
    places.set_place_hidden(&moved, true).unwrap();
    places.relocate(&moved, new.clone()).unwrap();
    assert_eq!(
        places.additional(),
        &[first.clone(), new.clone(), last.clone()]
    );
    assert_eq!(places.icon(&new), Some("samples"));
    assert_eq!(places.icon(&moved), None);
    assert!(places.place_hidden(&new) && !places.place_hidden(&moved));
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);

    let unchanged = places.clone();
    assert!(places.relocate(&new, last.clone()).is_err());
    assert!(places.relocate(&moved, directory.0.join("other")).is_err());
    assert!(places.relocate(&new, PathBuf::new()).is_err());
    assert!(places.relocate(&new, PathBuf::from("/bad\0reloc")).is_err());
    assert!(
        places
            .relocate(&new, PathBuf::from("/".repeat(MAX_PATH_BYTES + 1)))
            .is_err()
    );
    assert_eq!(places, unchanged, "refused relocation leaves places intact");
    assert!(!new.exists(), "preferences never create or move folders");
}

#[test]
fn builtin_source_invalid_identity_duplicate_and_hidden_path_errors_preserve_document() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    for sources in [
        serde_json::json!([{"source":"home","hidden":false,"icon":null},{"source":"home","hidden":true,"icon":null}]),
        serde_json::json!([{"source":"unknown-source","hidden":false,"icon":null}]),
        serde_json::json!([{"source":"music","hidden":false,"icon":"bad\nicon"}]),
    ] {
        let bytes = serde_json::to_vec(
            &serde_json::json!({"version":1,"additional_places":[],"builtin_sources":sources}),
        )
        .unwrap();
        fs::write(&config, &bytes).unwrap();
        assert!(load(&config).is_err());
        assert!(save(&config, &BrowserPlaces::default()).is_err());
        assert_eq!(fs::read(&config).unwrap(), bytes);
    }
    let mut places = BrowserPlaces::default();
    assert!(
        places
            .set_place_hidden(&directory.0.join("absent"), true)
            .is_err()
    );
    assert!(
        places
            .set_builtin_icon(BrowserBuiltin::Home, Some(""))
            .is_err()
    );
    assert!(
        places
            .set_builtin_icon(BrowserBuiltin::Home, Some(&"x".repeat(65)))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn hidden_places_preserve_original_native_bytes_and_reject_orphan_records() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let native = PathBuf::from(OsString::from_vec(b"/offline/same-\xff".to_vec()));
    let mut places = BrowserPlaces::new([native.clone()]).unwrap();
    places.set_place_hidden(&native, true).unwrap();
    save(&config, &places).unwrap();
    assert_eq!(load(&config).unwrap(), places);
    let stored = serde_json::to_value(StoredPath::from_path(&native).unwrap()).unwrap();
    for additional in [serde_json::json!([]), serde_json::json!([stored.clone()])] {
        let hidden = if additional.as_array().unwrap().is_empty() {
            serde_json::json!([stored.clone()])
        } else {
            serde_json::json!([stored.clone(), stored.clone()])
        };
        let bytes = serde_json::to_vec(
            &serde_json::json!({"version":1,"additional_places":additional,"hidden_places":hidden}),
        )
        .unwrap();
        fs::write(&config, &bytes).unwrap();
        assert!(load(&config).is_err());
        assert!(save(&config, &places).is_err());
        assert_eq!(fs::read(&config).unwrap(), bytes);
    }
}

#[test]
fn sidebar_sections_order_collections_and_pane_prefs_round_trip_and_guard_last_section() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let custom_place = directory.0.join("packs");
    let mut places = BrowserPlaces::new([custom_place.clone()]).unwrap();
    places.set_icon(&custom_place, Some("waveform")).unwrap();
    places
        .set_sidebar_section_hidden(BrowserSidebarSection::Projects, true)
        .unwrap();
    places
        .set_sidebar_section_icon(BrowserSidebarSection::Devices, Some("waveform"))
        .unwrap();
    places
        .set_sidebar_order(vec![
            BrowserSidebarSection::Samples,
            BrowserSidebarSection::All,
            BrowserSidebarSection::Devices,
            BrowserSidebarSection::Plugins,
            BrowserSidebarSection::Projects,
        ])
        .unwrap();
    let vst_path = directory.0.join("MyPlugin.vst3");
    let cid = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    places
        .set_collections(Some(vec![
            BrowserCollectionPreference {
                name: "  Drums ".into(),
                color: "Amber".into(),
                enabled: true,
                devices: vec![
                    "instrument:hex.synth.basic".into(),
                    "instrument:hex.synth.basic".into(),
                ],
                plugins: vec![
                    BrowserCollectionPlugin {
                        module: vst_path.clone(),
                        cid,
                    },
                    BrowserCollectionPlugin {
                        module: vst_path.clone(),
                        cid,
                    },
                ],
            },
            BrowserCollectionPreference {
                name: "synths".into(),
                color: "cyan".into(),
                enabled: false,
                devices: Vec::new(),
                plugins: Vec::new(),
            },
        ]))
        .unwrap();
    places.set_sidebar_width(Some(148)).unwrap();
    places.set_tags_visible(Some(false));
    save(&config, &places).unwrap();

    let loaded = load(&config).unwrap();
    assert_eq!(loaded, places);
    assert_eq!(loaded.additional(), std::slice::from_ref(&custom_place));
    assert_eq!(loaded.icon(&custom_place), Some("waveform"));
    assert!(loaded.sidebar_section_hidden(BrowserSidebarSection::Projects));
    assert!(!loaded.sidebar_section_hidden(BrowserSidebarSection::Samples));
    assert_eq!(
        loaded.sidebar_section_icon(BrowserSidebarSection::Devices),
        Some("waveform")
    );
    assert_eq!(
        loaded.collections(),
        Some(
            [
                BrowserCollectionPreference {
                    name: "drums".into(),
                    color: "amber".into(),
                    enabled: true,
                    devices: vec!["instrument:hex.synth.basic".into()],
                    plugins: vec![BrowserCollectionPlugin {
                        module: vst_path,
                        cid,
                    }],
                },
                BrowserCollectionPreference {
                    name: "synths".into(),
                    color: "cyan".into(),
                    enabled: false,
                    devices: Vec::new(),
                    plugins: Vec::new(),
                },
            ]
            .as_slice()
        )
    );
    assert_eq!(loaded.sidebar_width(), Some(148));
    assert_eq!(loaded.tags_visible(), Some(false));

    // Older collection entries without `enabled`/`devices`/`plugins` still load cleanly.
    let legacy = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "collections": [{"name": "legacy", "color": "blue"}]
    });
    let legacy_path = directory.0.join("legacy-browser.json");
    fs::write(&legacy_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let legacy_loaded = load(&legacy_path).unwrap();
    assert_eq!(
        legacy_loaded.collections(),
        Some(
            [BrowserCollectionPreference {
                name: "legacy".into(),
                color: "blue".into(),
                enabled: true,
                devices: Vec::new(),
                plugins: Vec::new(),
            }]
            .as_slice()
        )
    );

    // Hiding the last remaining visible section is refused.
    let mut guarded = BrowserPlaces::default();
    for section in [
        BrowserSidebarSection::Samples,
        BrowserSidebarSection::Devices,
        BrowserSidebarSection::Projects,
        BrowserSidebarSection::Plugins,
    ] {
        guarded.set_sidebar_section_hidden(section, true).unwrap();
    }
    assert!(
        guarded
            .set_sidebar_section_hidden(BrowserSidebarSection::All, true)
            .is_err()
    );
    assert!(!guarded.sidebar_section_hidden(BrowserSidebarSection::All));
}

#[test]
fn malformed_sidebar_and_collection_documents_fail_load_and_preserve_bytes() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let all_hidden = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "sidebar_sections": [
            {"section": "samples", "hidden": true, "icon": null},
            {"section": "devices", "hidden": true, "icon": null},
            {"section": "projects", "hidden": true, "icon": null},
            {"section": "all", "hidden": true, "icon": null},
            {"section": "plugins", "hidden": true, "icon": null}
        ]
    });
    let dup_collection = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "collections": [
            {"name": "drums", "color": "red"},
            {"name": "Drums", "color": "cyan"}
        ]
    });
    let bad_color = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "collections": [{"name": "drums", "color": "neon"}]
    });
    let bad_order = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "sidebar_order": ["samples", "samples", "all", "devices", "plugins"]
    });
    let bad_width = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "sidebar_width": 5
    });
    let bad_device = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "collections": [{"name": "drums", "color": "red", "devices": ["   "]}]
    });
    let bad_plugin_cid = serde_json::json!({
        "version": 1,
        "additional_places": [],
        "collections": [{
            "name": "drums",
            "color": "red",
            "plugins": [{"module": {"utf8": "/tmp/a.vst3"}, "cid": "not-hex"}]
        }]
    });
    for doc in [
        all_hidden,
        dup_collection,
        bad_color,
        bad_order,
        bad_width,
        bad_device,
        bad_plugin_cid,
    ] {
        let bytes = serde_json::to_vec(&doc).unwrap();
        fs::write(&config, &bytes).unwrap();
        assert!(load(&config).is_err());
        assert!(save(&config, &BrowserPlaces::default()).is_err());
        assert_eq!(fs::read(&config).unwrap(), bytes);
    }
}

#[test]
fn projects_folder_is_optional_validated_and_separate_from_places() {
    let directory = TestDirectory::new("projects-root");
    let config = directory.0.join("browser.json");
    fs::write(&config, br#"{"version":1,"additional_places":[]}"#).unwrap();
    let mut places = load(&config).unwrap();
    assert!(places.projects_folder().is_none());
    assert!(places.include_project_bpm());
    places.set_include_project_bpm(false);
    places
        .set_projects_folder(Some(directory.0.clone()))
        .unwrap();
    assert!(places.set_projects_folder(Some("relative".into())).is_err());
    save(&config, &places).unwrap();
    let mut restored = load(&config).unwrap();
    assert_eq!(restored.projects_folder(), Some(directory.0.as_path()));
    assert!(!restored.include_project_bpm());
    assert!(restored.additional().is_empty());
    restored.set_projects_folder(None).unwrap();
    save(&config, &restored).unwrap();
    assert!(load(&config).unwrap().projects_folder().is_none());
}

#[test]
fn project_stages_are_optional_and_keyed_by_full_path() {
    let directory = TestDirectory::new("hex-project-stages");
    let config = directory.0.join("browser.json");
    fs::write(&config, br#"{"version":1,"additional_places":[]}"#).unwrap();
    let mut places = load(&config).unwrap();
    let first = directory.0.join("first/song");
    let other = directory.0.join("second/song");
    assert_eq!(places.project_stage(&first), None);
    places
        .set_project_stage(&first, Some(ProjectStage::Idea))
        .unwrap();
    places
        .set_project_stage(&other, Some(ProjectStage::Mixing))
        .unwrap();
    places
        .set_project_stage(&first, Some(ProjectStage::Archived))
        .unwrap();
    save(&config, &places).unwrap();
    let mut restored = load(&config).unwrap();
    assert_eq!(restored.project_stage(&first), Some(ProjectStage::Archived));
    restored.set_project_stage(&first, None).unwrap();
    save(&config, &restored).unwrap();
    let restored = load(&config).unwrap();
    assert_eq!(restored.project_stage(&first), None);
    assert_eq!(restored.project_stage(&other), Some(ProjectStage::Mixing));
}

#[test]
fn legacy_hidden_samples_stay_hidden_after_an_icon_edit() {
    let directory = TestDirectory::new("hex-browser-places");
    let config = directory.0.join("browser.json");
    let mut legacy = BrowserPlaces::default();
    legacy.set_builtin_hidden(BrowserBuiltin::Samples, true);

    let section = BrowserSidebarSection::Samples;
    for icon in [Some("waveform"), None] {
        save(&config, &legacy).unwrap();
        let mut places = load(&config).unwrap();
        assert!(places.sidebar_section_hidden(section));
        places.set_sidebar_section_icon(section, icon).unwrap();
        save(&config, &places).unwrap();
        let reopened = load(&config).unwrap();
        assert!(reopened.sidebar_section_hidden(section));
        assert_eq!(reopened.sidebar_section_icon(section), icon);
    }
}
