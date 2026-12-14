//! Focused tests for hierarchical tag taxonomy, hexsmp4 persistence, and group filtering (#2665).

use super::*;
use crate::boundary::{CatalogLibraryAdapter, LibraryBoundary};
use crate::test_temp::TestTempDir;
use std::fs;

fn temp_dir(name: &str) -> TestTempDir {
    TestTempDir::new(&format!("hex-taxonomy-{name}"))
}

#[test]
fn all_tags_lists_each_defined_or_assigned_name_in_order() {
    let dir = temp_dir("distinct-tags");
    let kick = dir.join("kick.wav");
    let hat = dir.join("hat.wav");
    let mut catalog = SampleCatalog::default();
    catalog.define_tag("unused", None).unwrap();
    catalog.define_tag("drums", None).unwrap();
    catalog.add_tag(&kick, "drums").unwrap();
    catalog.add_tag(&kick, "bright").unwrap();
    catalog.add_tag(&hat, "bright").unwrap();

    assert_eq!(catalog.all_tags(), ["bright", "drums", "unused"]);
    catalog.remove_tag(&kick, "bright");
    assert_eq!(catalog.all_tags(), ["bright", "drums", "unused"]);
    catalog.remove_tag(&hat, "bright");
    assert_eq!(catalog.all_tags(), ["drums", "unused"]);
}

#[test]
fn hexsmp4_persists_hierarchy_migrates_v3_and_evaluates_group_and_descendant_filters() {
    let dir = temp_dir("hierarchy");
    let kick = dir.join("kick.wav");
    let snare = dir.join("snare.wav");
    let pad = dir.join("pad.wav");
    for path in [&kick, &snare, &pad] {
        std::fs::write(path, []).unwrap();
    }
    let mut catalog = scan_samples(std::slice::from_ref(dir.path_buf())).catalog;

    // Save v3 without taxonomy, verify v3 magic and lossless reopen.
    catalog.add_tag(&kick, "808").unwrap();
    catalog.add_tag(&kick, "punchy").unwrap();
    catalog.add_tag(&snare, "acoustic").unwrap();
    catalog.add_tag(&snare, "punchy").unwrap();
    catalog.add_tag(&pad, "warm").unwrap();
    let v3_path = dir.join("v3.db");
    catalog.save(&v3_path).unwrap();
    assert_eq!(&std::fs::read(&v3_path).unwrap()[..7], b"hexsmp3");
    let mut upgraded = SampleCatalog::load(&v3_path).unwrap();
    assert_eq!(upgraded, catalog);

    // Define hierarchy: drums -> {808, acoustic}; character -> {punchy, warm}.
    upgraded.define_tag("drums", None).unwrap();
    upgraded.define_tag("808", Some("drums")).unwrap();
    upgraded.define_tag("acoustic", Some("drums")).unwrap();
    upgraded.define_tag("character", None).unwrap();
    upgraded.define_tag("punchy", Some("character")).unwrap();
    upgraded.define_tag("warm", Some("character")).unwrap();

    // Reject self-parent, cycle, missing parent, and depth > 8.
    assert!(upgraded.define_tag("drums", Some("drums")).is_err());
    assert!(upgraded.define_tag("drums", Some("808")).is_err());
    assert!(upgraded.define_tag("orphan", Some("missing")).is_err());
    let mut deep_parent = "drums".to_string();
    for depth in 1..=crate::boundary::MAX_TAXONOMY_DEPTH {
        let name = format!("level{depth}");
        upgraded.define_tag(&name, Some(&deep_parent)).unwrap();
        deep_parent = name;
    }
    assert!(upgraded.define_tag("too_deep", Some(&deep_parent)).is_err());
    for depth in (1..=crate::boundary::MAX_TAXONOMY_DEPTH).rev() {
        upgraded.delete_tag(&format!("level{depth}"));
    }

    // Save as hexsmp4 and reopen cleanly, including adapter hydration.
    let v4_path = dir.join("v4.db");
    upgraded.save(&v4_path).unwrap();
    assert_eq!(&std::fs::read(&v4_path).unwrap()[..7], b"hexsmp4");
    let reopened = SampleCatalog::load(&v4_path).unwrap();
    assert_eq!(reopened, upgraded);

    let adapter = CatalogLibraryAdapter::from_catalog(
        reopened.clone(),
        std::slice::from_ref(dir.path_buf()),
        None,
    );
    let drums_id = adapter.tag_id_for_name("drums").unwrap();
    let tag_808_id = adapter.tag_id_for_name("808").unwrap();
    assert!(adapter.descendant_tags(drums_id).contains(&tag_808_id));

    // Hierarchy descendant query: `tag: "drums"` matches BOTH kick (808) and snare (acoustic)!
    let drums_matches = reopened.query(&CatalogQuery {
        tag: Some("drums"),
        ..CatalogQuery::default()
    });
    assert_eq!(drums_matches.len(), 2);

    // Group query: (drums OR warm) AND (punchy) -> matches kick & snare only (excludes pad).
    let groups = vec![
        vec!["drums".to_owned(), "warm".to_owned()],
        vec!["punchy".to_owned()],
    ];
    let combined = reopened.query(&CatalogQuery {
        tag_groups: &groups,
        ..CatalogQuery::default()
    });
    assert_eq!(combined.len(), 2);
    assert!(combined.iter().all(|e| e.path != pad));

    // Rename, merge, delete, and collection rename preserve integrity.
    let mut edited = reopened;
    edited.rename_tag("808", "sub808").unwrap();
    assert!(edited.tags_for(&kick).unwrap().contains("sub808"));
    assert_eq!(
        edited
            .tag_taxonomy()
            .get("sub808")
            .and_then(|p| p.as_deref()),
        Some("drums")
    );
    assert!(edited.merge_tag("drums", "sub808").is_err());
    edited.merge_tag("sub808", "acoustic").unwrap();
    assert!(edited.tags_for(&kick).unwrap().contains("acoustic"));
    edited.delete_tag("drums");
    assert_eq!(
        edited
            .tag_taxonomy()
            .get("acoustic")
            .and_then(|p| p.as_deref()),
        None
    );

    edited.add_to_collection("favs", &kick).unwrap();
    edited.rename_collection("favs", "gold").unwrap();
    assert_eq!(edited.collections(), vec!["gold".to_string()]);
    assert!(edited.collection_members("gold").unwrap().contains(&kick));

    // Malformed / truncated hexsmp4 is refused without touching original bytes.
    let mut corrupt = std::fs::read(&v4_path).unwrap();
    corrupt.truncate(corrupt.len() - 3);
    let corrupt_path = dir.join("corrupt.db");
    std::fs::write(&corrupt_path, &corrupt).unwrap();
    assert!(SampleCatalog::load(&corrupt_path).is_err());
    assert_eq!(std::fs::read(&corrupt_path).unwrap(), corrupt);
}
#[test]
fn moving_tag_children_checks_the_final_depth_before_committing() {
    use crate::boundary::{LibraryCommand, LibraryCommandEnvelope};

    let dir = temp_dir("subtree-depth");
    let mut original = SampleCatalog::default();
    original.define_tag("level0", None).unwrap();
    for depth in 1..=crate::boundary::MAX_TAXONOMY_DEPTH {
        original
            .define_tag(
                &format!("level{depth}"),
                Some(&format!("level{}", depth - 1)),
            )
            .unwrap();
    }
    original.define_tag("group", None).unwrap();
    original.define_tag("child", Some("group")).unwrap();
    original.add_tag(&dir.join("kick.wav"), "group").unwrap();

    let mut reparented = original.clone();
    assert!(reparented.define_tag("group", Some("level7")).is_err());
    assert_eq!(reparented, original);
    reparented.define_tag("group", Some("level6")).unwrap();
    let path = dir.join("moved.db");
    reparented.save(&path).unwrap();
    assert_eq!(SampleCatalog::load(&path).unwrap(), reparented);

    let mut merged = original.clone();
    assert!(merged.merge_tag("group", "level8").is_err());
    assert_eq!(merged, original);
    merged.merge_tag("group", "level7").unwrap();
    merged.save(&path).unwrap();
    assert_eq!(SampleCatalog::load(&path).unwrap(), merged);

    let mut adapter = CatalogLibraryAdapter::from_catalog(original, &[], None);
    let revision = adapter.revision();
    let source = adapter.tag_id_for_name("group").unwrap();
    let target = adapter.tag_id_for_name("level8").unwrap();
    assert!(
        adapter
            .execute(LibraryCommandEnvelope {
                expected_revision: revision,
                command: LibraryCommand::MergeTag { source, target },
            })
            .is_err()
    );
    assert_eq!(adapter.revision(), revision);
    assert_eq!(adapter.tag_id_for_name("group"), Some(source));
}

#[test]
fn descendant_expansion_includes_exactly_the_normalized_branch() {
    let mut catalog = SampleCatalog::default();
    for (name, parent) in [
        ("z", None),
        ("d", Some("z")),
        ("a", Some("d")),
        ("b", Some("a")),
        ("c", Some("d")),
        ("y", None),
        ("x", Some("y")),
    ] {
        catalog.define_tag(name, parent).unwrap();
    }
    for (root, expected) in [
        (" Z ", vec!["a", "b", "c", "d", "z"]),
        ("d", vec!["a", "b", "c", "d"]),
        ("a", vec!["a", "b"]),
        ("b", vec!["b"]),
        ("Y", vec!["x", "y"]),
        ("unlisted", vec!["unlisted"]),
        ("", vec![]),
    ] {
        assert_eq!(
            catalog
                .tag_descendants(root)
                .into_iter()
                .collect::<Vec<_>>(),
            expected
        );
    }
    let mut parent = "y".to_owned();
    for depth in 1..=crate::boundary::MAX_TAXONOMY_DEPTH {
        let child = format!("nested-{depth}");
        catalog.define_tag(&child, Some(&parent)).unwrap();
        parent = child;
    }
    assert!(catalog.tag_descendants("y").contains(&parent));
}

#[test]
fn full_taxonomy_accepts_only_merges_that_fit_after_replacing_the_source() {
    use crate::boundary::{LibraryCommand, LibraryCommandEnvelope, MAX_TAXONOMY_TAGS};
    let dir = temp_dir("merge-at-capacity");
    let sample = dir.join("kick.wav");
    let database = dir.join("catalog.db");
    let mut catalog = SampleCatalog::default();
    catalog.define_tag("source", None).unwrap();
    catalog.define_tag("child", Some("source")).unwrap();
    for index in 2..MAX_TAXONOMY_TAGS {
        catalog.define_tag(&format!("tag-{index}"), None).unwrap();
    }
    for name in ["source", "flat-a", "flat-b"] {
        catalog.add_tag(&sample, name).unwrap();
    }
    let original = catalog.clone();
    assert_eq!(
        catalog.merge_tag("flat-a", "flat-b"),
        Err("taxonomy tag limit reached")
    );
    assert_eq!(catalog, original);
    let mut adapter = CatalogLibraryAdapter::from_catalog(catalog, &[], Some(database.clone()));
    let source = adapter.tag_id_for_name("source").unwrap();
    let target = adapter.tag_id_for_name("flat-b").unwrap();
    let receipt = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: adapter.revision(),
            command: LibraryCommand::MergeTag { source, target },
        })
        .unwrap();
    assert!(receipt.changed);
    let reopened = SampleCatalog::load(&database).unwrap();
    assert_eq!(&reopened, adapter.catalog());
    assert_eq!(reopened.tag_taxonomy().len(), MAX_TAXONOMY_TAGS);
    assert_eq!(reopened.tag_taxonomy()["child"].as_deref(), Some("flat-b"));
    assert!(!reopened.tag_taxonomy().contains_key("source"));
    assert_eq!(
        reopened.tags_for(&sample).unwrap(),
        &BTreeSet::from(["flat-a".into(), "flat-b".into()])
    );
}

#[cfg(unix)]
#[test]
fn database_load_and_save_refuse_symlinks_without_modifying_targets() {
    use std::os::unix::fs::symlink;
    let dir = temp_dir("db-symlink");
    let target = dir.join("real.db");
    let link = dir.join("link.db");
    let mut catalog = SampleCatalog::default();
    catalog.define_tag("drums", None).unwrap();
    catalog.save(&target).unwrap();
    let original_bytes = fs::read(&target).unwrap();
    symlink(&target, &link).unwrap();

    // Opening a symlinked catalog DB must fail rather than following the symlink.
    assert!(SampleCatalog::load(&link).is_err());

    // Saving to a symlinked destination must also fail without mutating the target or replacing the link.
    let mut updated = SampleCatalog::default();
    updated.define_tag("bass", None).unwrap();
    assert!(updated.save(&link).is_err());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&target).unwrap(), original_bytes);
    assert_eq!(SampleCatalog::load(&target).unwrap(), catalog);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn inverted_tag_and_taxonomy_indexes_stay_consistent_across_all_mutations() {
    fn assert_indexes_match(catalog: &SampleCatalog) {
        let mut expected_counts = std::collections::HashMap::<String, usize>::new();
        for set in catalog.tags.values() {
            for tag in set {
                *expected_counts.entry(tag.clone()).or_insert(0) += 1;
            }
        }
        assert_eq!(catalog.tag_counts, expected_counts);
        let mut expected_children = std::collections::BTreeMap::<String, Vec<String>>::new();
        for (name, parent) in &catalog.tag_taxonomy {
            if let Some(p) = parent {
                expected_children
                    .entry(p.clone())
                    .or_default()
                    .push(name.clone());
            }
        }
        assert_eq!(catalog.taxonomy_children, expected_children);
    }

    let dir = temp_dir("tag-index-consistency");
    let root_a = dir.join("root-a");
    let root_b = dir.join("root-b");
    let s1 = root_a.join("kick.wav");
    let s2 = root_a.join("snare.wav");
    let s3 = root_b.join("hat.wav");

    let mut catalog = SampleCatalog::default();
    catalog.define_tag("drums", None).unwrap();
    catalog.define_tag("kicks", Some("drums")).unwrap();
    catalog.define_tag("808", Some("kicks")).unwrap();
    catalog.add_tag(&s1, "808").unwrap();
    catalog.add_tag(&s1, "punchy").unwrap();
    catalog.add_tag(&s2, "punchy").unwrap();
    catalog.add_tag(&s3, "bright").unwrap();
    assert_indexes_match(&catalog);
    assert!(catalog.contains_normalized_tag("punchy"));
    assert!(catalog.contains_normalized_tag("drums"));
    assert!(!catalog.contains_normalized_tag("nonexistent"));
    assert_eq!(
        catalog.tag_descendants("drums"),
        BTreeSet::from(["drums".into(), "kicks".into(), "808".into()])
    );

    // Rename across taxonomy + sample assignments (including overlapping ad-hoc tag).
    catalog.rename_tag("punchy", "tight").unwrap();
    assert_indexes_match(&catalog);
    assert!(!catalog.contains_normalized_tag("punchy"));
    assert!(catalog.contains_normalized_tag("tight"));

    // Merge source into target.
    catalog.merge_tag("kicks", "drums").unwrap();
    assert_indexes_match(&catalog);
    assert_eq!(
        catalog.tag_descendants("drums"),
        BTreeSet::from(["drums".into(), "808".into()])
    );

    // Relocate file onto another tagged file (overlapping tag merge).
    catalog.add_tag(&s2, "808").unwrap();
    catalog.relocate_file(&s1, &root_a.join("kick-moved.wav"));
    assert_indexes_match(&catalog);
    catalog.relocate_root(&root_a, &root_b);
    assert_indexes_match(&catalog);

    // Persist and reload.
    let db = dir.join("catalog.db");
    catalog.save(&db).unwrap();
    let loaded = SampleCatalog::load(&db).unwrap();
    assert_indexes_match(&loaded);
    assert_eq!(
        loaded.tag_descendants("drums"),
        catalog.tag_descendants("drums")
    );
    assert!(loaded.contains_normalized_tag("tight"));

    // Remove and delete tags.
    catalog.remove_tag(&root_b.join("snare.wav"), "tight");
    assert_indexes_match(&catalog);
    assert!(catalog.delete_tag("tight"));
    assert_indexes_match(&catalog);
    assert!(!catalog.contains_normalized_tag("tight"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_path_item_tags_validate_query_sync_taxonomy_and_round_trip_v5() {
    let dir = temp_dir("item-tags-v5");
    let db = dir.join("catalog.db");
    let folder = dir.join("drums-folder");
    fs::create_dir_all(&folder).unwrap();
    let sample = folder.join("kick.wav");
    fs::write(&sample, b"RIFF").unwrap();
    let preset = folder.join("warm.hexpreset");
    let device_key = "device:instrument:hex.instrument.sampler";
    let plugin_key =
        "plugin:vst3:00112233445566778899aabbccddeeff:/Library/Audio/Plug-Ins/VST3/Synth.vst3";

    let mut catalog = SampleCatalog::default();
    // Validation rejects empty, padded, control-char, and oversized item keys.
    assert!(catalog.add_item_tag("", "synth").is_err());
    assert!(catalog.add_item_tag(" padded", "synth").is_err());
    assert!(catalog.add_item_tag("bad\nkey", "synth").is_err());
    assert!(
        catalog
            .add_item_tag(&"k".repeat(MAX_ITEM_KEY_BYTES + 1), "synth")
            .is_err()
    );

    // Build a taxonomy + assign tags to sample, folder, preset, device, and plugin.
    catalog.define_tag("instrument", None).unwrap();
    catalog.define_tag("sampler", Some("instrument")).unwrap();
    catalog.define_tag("analog", None).unwrap();

    assert!(catalog.add_item_tag(device_key, "Sampler").unwrap());
    assert!(!catalog.add_item_tag(device_key, "sampler").unwrap());
    assert!(catalog.add_item_tag(device_key, "analog").unwrap());
    assert!(catalog.add_item_tag(plugin_key, "instrument").unwrap());
    assert!(catalog.add_tag(&folder, "drums").unwrap());
    assert!(catalog.add_tag(&preset, "analog").unwrap());
    assert!(catalog.add_tag(&sample, "drums").unwrap());

    // Enforce MAX_TAGS_PER_SAMPLE on item keys.
    let cap_key = "device:effect:hex.eq";
    for idx in 0..MAX_TAGS_PER_SAMPLE {
        assert!(catalog.add_item_tag(cap_key, &format!("t{idx}")).unwrap());
    }
    assert!(catalog.add_item_tag(cap_key, "overflow").is_err());
    for idx in 0..MAX_TAGS_PER_SAMPLE {
        assert!(catalog.remove_item_tag(cap_key, &format!("t{idx}")));
    }
    assert!(catalog.tags_for_item(cap_key).is_none());

    // Query matching expands taxonomy descendants, supports multi-group OR/AND,
    // inline `tag:`, and free-text matching against display name OR tags.
    assert!(catalog.item_matches_query(device_key, "Sampler", "", Some("instrument"), &[]));
    assert!(catalog.item_matches_query(
        device_key,
        "Sampler",
        "tag:instrument analog",
        None,
        &[vec!["analog".into()]]
    ));
    assert!(!catalog.item_matches_query(plugin_key, "Synth", "", Some("sampler"), &[]));
    assert!(catalog.path_matches_query(&folder, "drums-folder", "", None, &[vec!["drums".into()]]));
    assert!(catalog.path_matches_query(&preset, "warm.hexpreset", "analog", None, &[]));

    // Save emits `hexsmp5` and round-trips identically.
    assert!(catalog.save(&db).unwrap());
    let raw = fs::read(&db).unwrap();
    assert_eq!(&raw[..7], b"hexsmp5");
    assert!(!catalog.save(&db).unwrap());
    let reloaded = SampleCatalog::load(&db).unwrap();
    assert_eq!(reloaded, catalog);
    assert_eq!(
        reloaded.tags_for_item(device_key).unwrap(),
        &BTreeSet::from(["analog".into(), "sampler".into()])
    );

    // Rescan preserves non-path item tags alongside path tags and taxonomy.
    let scanned = scan_samples_with(
        std::slice::from_ref(&folder),
        ScanControl {
            previous: Some(&reloaded),
            ..ScanControl::default()
        },
    );
    assert_eq!(
        scanned.catalog.tags_for_item(device_key),
        reloaded.tags_for_item(device_key)
    );
    assert_eq!(
        scanned.catalog.tags_for(&folder),
        reloaded.tags_for(&folder)
    );

    // Rename, merge, and delete propagate cleanly to item_tags + tag_counts.
    let mut edited = reloaded;
    assert!(edited.rename_tag("analog", "warm").unwrap());
    assert!(edited.tags_for_item(device_key).unwrap().contains("warm"));
    assert!(!edited.tags_for_item(device_key).unwrap().contains("analog"));
    assert!(edited.tags_for(&preset).unwrap().contains("warm"));
    assert!(edited.merge_tag("warm", "instrument").unwrap());
    assert!(
        edited
            .tags_for_item(device_key)
            .unwrap()
            .contains("instrument")
    );
    assert!(edited.delete_tag("sampler"));
    assert!(
        !edited
            .tags_for_item(device_key)
            .unwrap()
            .contains("sampler")
    );

    // Clearing all item tags drops saved format back to `hexsmp4` (since taxonomy remains)
    // and clearing taxonomy drops back to `hexsmp3`.
    assert!(edited.remove_item_tag(device_key, "instrument"));
    assert!(edited.remove_item_tag(plugin_key, "instrument"));
    assert!(edited.tagged_items().is_empty());
    assert!(edited.save(&db).unwrap());
    assert_eq!(&fs::read(&db).unwrap()[..7], b"hexsmp4");
    assert_eq!(SampleCatalog::load(&db).unwrap(), edited);

    // Corrupt v5 (truncated tail / bad version v6) is rejected without clobbering disk bytes.
    let mut bad_v6 = fs::read(&db).unwrap();
    bad_v6[6] = b'6';
    let bad_path = dir.join("bad-v6.db");
    fs::write(&bad_path, &bad_v6).unwrap();
    assert!(SampleCatalog::load(&bad_path).is_err());
    assert_eq!(fs::read(&bad_path).unwrap(), bad_v6);

    let _ = fs::remove_dir_all(&dir);
}
