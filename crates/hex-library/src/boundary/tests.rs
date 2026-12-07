//! Focused boundary tests for neutral library identity & validated tag commands (#7420).

use super::*;
use crate::catalog::{SampleCatalog, scan_samples};
use crate::test_temp::TestTempDir;

fn temp_dir(name: &str) -> TestTempDir {
    TestTempDir::new(&format!("hex-lib-boundary-{name}"))
}

fn minimal_wav_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&44u32.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&2u16.to_le_bytes()); // stereo
    out.extend_from_slice(&48_000u32.to_le_bytes());
    out.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&8u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out
}

#[test]
fn catalog_availability_follows_the_sample_file_at_its_saved_path() {
    let dir = temp_dir("availability");
    let path = dir.join("kick.wav");
    std::fs::write(&path, minimal_wav_bytes()).unwrap();
    let roots = [dir.path_buf().clone()];
    let catalog = scan_samples(&roots).catalog;
    let adapter = CatalogLibraryAdapter::from_catalog(catalog, &roots, None);
    let query = || {
        adapter
            .page_items(None, PageRequest::new(0, 1))
            .items
            .remove(0)
    };
    let original = query();
    assert!(!original.missing);
    let moved = dir.join("original.wav");
    std::fs::rename(&path, &moved).unwrap();
    std::fs::create_dir(&path).unwrap();
    let offline = query();
    assert!(
        offline.missing,
        "a directory cannot supply the saved audio file"
    );
    assert_eq!(offline.id, original.id);
    std::fs::remove_dir(&path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        assert_eq!(query(), original);
        std::fs::remove_file(&path).unwrap();
    }
    std::fs::rename(moved, path).unwrap();
    assert_eq!(query(), original);
}

#[test]
fn removing_the_last_legacy_assignment_retires_only_the_unpersisted_tag_id() {
    let dir = temp_dir("last-tag");
    let path = dir.join("kick.wav");
    std::fs::write(&path, minimal_wav_bytes()).unwrap();
    let roots = [dir.path_buf().clone()];
    let mut catalog = scan_samples(&roots).catalog;
    for name in ["flat", "offline", "defined"] {
        catalog.add_tag(&path, name).unwrap();
    }
    catalog
        .add_tag(&dir.join("missing.wav"), "offline")
        .unwrap();
    catalog.define_tag("defined", None).unwrap();

    for bulk in [false, true] {
        let database = dir.join(format!("catalog-{bulk}.db"));
        catalog.save(&database).unwrap();
        let mut adapter =
            CatalogLibraryAdapter::from_catalog(catalog.clone(), &roots, Some(database.clone()));
        let item = adapter.item_id_for_path(&path).unwrap();
        let remove = |adapter: &mut CatalogLibraryAdapter, name| {
            let tag = adapter.tag_id_for_name(name).unwrap();
            let command = if bulk {
                LibraryCommand::BulkRemoveTag {
                    items: vec![item, item],
                    tag,
                }
            } else {
                LibraryCommand::RemoveTag { item, tag }
            };
            adapter.execute(LibraryCommandEnvelope {
                expected_revision: adapter.revision(),
                command,
            })
        };
        let flat = adapter.tag_id_for_name("flat").unwrap();
        let before = adapter.revision();
        adapter.backing_path = Some(path.join("unwritable.db"));
        assert!(matches!(
            remove(&mut adapter, "flat"),
            Err(LibraryBoundaryError::Storage(_))
        ));
        assert_eq!(adapter.revision(), before);
        assert_eq!(adapter.tag_id_for_name("flat"), Some(flat));
        assert_eq!(adapter.catalog(), &catalog);
        adapter.backing_path = Some(database.clone());

        for name in ["defined", "offline", "flat"] {
            remove(&mut adapter, name).unwrap();
        }
        let revision = adapter.revision();
        let rename = adapter.execute(LibraryCommandEnvelope {
            expected_revision: revision,
            command: LibraryCommand::RenameTag {
                tag: flat,
                name: "phantom".into(),
            },
        });
        assert_eq!(rename, Err(LibraryBoundaryError::UnknownTag(flat)));
        assert_eq!(adapter.revision(), revision);
        assert_eq!(adapter.tag_id_for_name("flat"), None);
        let reopened = CatalogLibraryAdapter::from_catalog(
            SampleCatalog::load(&database).unwrap(),
            &roots,
            None,
        );
        let names = |adapter: &CatalogLibraryAdapter| {
            adapter
                .list_tags()
                .into_iter()
                .map(|tag| tag.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&adapter), ["defined", "offline"]);
        assert_eq!(names(&adapter), names(&reopened));
    }
}

#[test]
fn source_relocation_preserves_item_identity_and_refuses_occupied_destinations() {
    let dir = temp_dir("relocation-identity");
    let old = dir.join("source");
    let nested = old.join("nested");
    let other = dir.join("other");
    let paths = [&old, &nested, &other].map(|root| root.join("kick.wav"));
    for root in [&nested, &other] {
        std::fs::create_dir_all(root).unwrap();
    }
    for path in &paths {
        std::fs::write(path, minimal_wav_bytes()).unwrap();
    }
    let roots = [old.clone(), other.clone()];
    let mut catalog = scan_samples(&roots).catalog;
    catalog.add_tag(&paths[0], "source-tag").unwrap();
    catalog.add_tag(&paths[2], "destination-tag").unwrap();
    let database = dir.join("catalog.db");
    catalog.save(&database).unwrap();
    let before = std::fs::read(&database).unwrap();
    let mut adapter = CatalogLibraryAdapter::from_catalog(catalog, &roots, Some(database.clone()));
    let ids = paths
        .each_ref()
        .map(|path| adapter.item_id_for_path(path).unwrap());
    let sources = adapter.list_sources();
    let source = sources[0].id;
    let page = PageRequest::new(0, 3);
    let original = adapter.page_items(None, page);

    let oversized = dir.join("x".repeat(crate::catalog::MAX_PATH_BYTES));
    assert!(adapter.relocate_source(source, oversized).is_err());
    assert_eq!(
        adapter.relocate_source(source, other),
        Err(LibraryBoundaryError::ConflictingItemPath(paths[2].clone()))
    );
    assert_eq!(adapter.list_sources(), sources);
    assert_eq!(adapter.page_items(None, page), original);
    assert_eq!(
        paths.each_ref().map(|path| adapter.item_id_for_path(path)),
        ids.map(Some)
    );
    assert_eq!(std::fs::read(&database).unwrap(), before);

    // The old nested path is vacated by this same move, so both items can keep their IDs.
    let revision = adapter.relocate_source(source, nested.clone()).unwrap();
    assert!(revision > original.revision);
    assert_eq!(adapter.item_id_for_path(&paths[1]), Some(ids[0]));
    assert_eq!(
        adapter.item_id_for_path(&nested.join("nested/kick.wav")),
        Some(ids[1])
    );
    assert_eq!(adapter.item_id_for_path(&paths[2]), Some(ids[2]));
    assert_eq!(adapter.catalog(), &SampleCatalog::load(&database).unwrap());
}

#[test]
fn lists_sources_pages_items_assigns_tags_observes_revision_and_rejects_stale_commands() {
    let root = temp_dir("basic");
    let src_a = root.join("drums");
    let src_b = root.join("synths");
    std::fs::create_dir_all(&src_a).unwrap();
    std::fs::create_dir_all(&src_b).unwrap();
    let kick = src_a.join("kick.wav");
    let snare = src_a.join("snare.wav");
    let pad = src_b.join("pad.wav");
    for p in [&kick, &snare, &pad] {
        std::fs::write(p, minimal_wav_bytes()).unwrap();
    }
    let db_path = root.join("catalog.hexsmp3");
    let roots = vec![src_a.clone(), src_b.clone()];
    let scan = scan_samples(&roots);
    scan.catalog.save(&db_path).unwrap();

    let mut adapter =
        CatalogLibraryAdapter::from_catalog(scan.catalog, &roots, Some(db_path.clone()));
    assert_eq!(adapter.list_sources().len(), 2);
    let drums_src = adapter.list_sources()[0].id;

    // Paging metadata returns bounded pages with total counts and stable IDs.
    let page0 = adapter.page_items(Some(drums_src), PageRequest::new(0, 1));
    assert_eq!(page0.total, 2);
    assert_eq!(page0.items.len(), 1);
    assert_eq!(page0.items[0].path, kick);
    let last = adapter.page_items(Some(drums_src), PageRequest::new(1, usize::MAX));
    assert_eq!(last.items.len(), 1);
    assert_eq!(last.items[0].path, snare);
    for (source, total) in [
        (None, 3),
        (Some(drums_src), 2),
        (Some(SourceId(u64::MAX)), 0),
    ] {
        let empty = adapter.page_items(source, PageRequest::new(usize::MAX, 1));
        assert!(empty.items.is_empty());
        assert_eq!(
            (empty.offset, empty.total, empty.revision),
            (usize::MAX, total, page0.revision)
        );
    }
    let kick_id = adapter.item_id_for_path(&kick).unwrap();
    let snare_id = adapter.item_id_for_path(&snare).unwrap();

    // Create hierarchical tags: drums -> punchy.
    let r0 = adapter.revision();
    let drums_tag = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: r0,
            command: LibraryCommand::CreateTag {
                name: "Drums".into(),
                parent: None,
            },
        })
        .unwrap();
    let drums_tag_id = drums_tag.created_tag.unwrap();
    let punchy_tag = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: drums_tag.committed_revision,
            command: LibraryCommand::CreateTag {
                name: "punchy".into(),
                parent: Some(drums_tag_id),
            },
        })
        .unwrap();
    let punchy_tag_id = punchy_tag.created_tag.unwrap();
    assert_eq!(
        adapter.descendant_tags(drums_tag_id),
        vec![drums_tag_id, punchy_tag_id]
    );

    // Assign tag and observe committed revision + persistence.
    let assigned = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: punchy_tag.committed_revision,
            command: LibraryCommand::AssignTag {
                item: kick_id,
                tag: punchy_tag_id,
            },
        })
        .unwrap();
    assert!(assigned.changed);
    assert!(assigned.committed_revision > punchy_tag.committed_revision);

    // Stale revision is rejected without mutating state.
    let stale_err = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: r0,
            command: LibraryCommand::RemoveTag {
                item: kick_id,
                tag: punchy_tag_id,
            },
        })
        .unwrap_err();
    assert!(matches!(
        stale_err,
        LibraryBoundaryError::StaleRevision { .. }
    ));

    // Relocating source root preserves stable LibraryItemId and attached tags.
    let relocated = root.join("drums_moved");
    std::fs::rename(&src_a, &relocated).unwrap();
    let after_reloc = adapter
        .relocate_source(drums_src, relocated.clone())
        .unwrap();
    assert_eq!(
        adapter.item_id_for_path(&relocated.join("kick.wav")),
        Some(kick_id)
    );
    assert_eq!(
        adapter.item_id_for_path(&relocated.join("snare.wav")),
        Some(snare_id)
    );
    assert!(
        adapter
            .catalog()
            .tags_for(&relocated.join("kick.wav"))
            .unwrap()
            .contains("punchy")
    );

    // Reopen persisted catalog from disk and verify tag survived.
    let reopened = SampleCatalog::load(&db_path).unwrap();
    assert!(
        reopened
            .tags_for(&relocated.join("kick.wav"))
            .unwrap()
            .contains("punchy")
    );

    // Bulk assign + remove + rename + merge + delete keep taxonomy valid.
    let bulk = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: after_reloc,
            command: LibraryCommand::BulkAssignTag {
                items: vec![kick_id, snare_id],
                tag: drums_tag_id,
            },
        })
        .unwrap();
    assert!(bulk.changed);
    let renamed = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: bulk.committed_revision,
            command: LibraryCommand::RenameTag {
                tag: punchy_tag_id,
                name: "snappy".into(),
            },
        })
        .unwrap();
    assert!(renamed.changed);
    assert!(
        adapter
            .catalog()
            .tags_for(&relocated.join("kick.wav"))
            .unwrap()
            .contains("snappy")
    );
}

#[test]
fn failed_persistence_and_invalid_commands_preserve_prior_state_without_data_loss() {
    let root = temp_dir("rollback");
    let src = root.join("samples");
    std::fs::create_dir_all(&src).unwrap();
    let wav = src.join("lead.wav");
    std::fs::write(&wav, minimal_wav_bytes()).unwrap();
    let scan = scan_samples(std::slice::from_ref(&src));

    // Point backing_path inside a non-existent directory where atomic save must fail.
    let bad_backing = root.join("missing_parent_file");
    std::fs::write(&bad_backing, b"not a dir").unwrap();
    let unwritable = bad_backing.join("catalog.hexsmp3");

    let mut adapter = CatalogLibraryAdapter::from_catalog(
        scan.catalog,
        std::slice::from_ref(&src),
        Some(unwritable),
    );
    let rev0 = adapter.revision();
    let item_id = adapter.item_id_for_path(&wav).unwrap();
    let sources = adapter.list_sources();
    let page = PageRequest::new(0, 1);
    let initial_page = adapter.page_items(None, page);
    let destination = root.join("moved");
    assert!(matches!(
        adapter.relocate_source(sources[0].id, destination.clone()),
        Err(LibraryBoundaryError::Storage(_))
    ));
    assert_eq!(adapter.list_sources(), sources);
    assert_eq!(adapter.page_items(None, page), initial_page);
    assert_eq!(adapter.item_id_for_path(&wav), Some(item_id));
    assert_eq!(
        adapter.item_id_for_path(&destination.join("lead.wav")),
        None
    );

    // Failed write rolls back both revision and taxonomy in memory.
    let err = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: rev0,
            command: LibraryCommand::CreateTag {
                name: "synth".into(),
                parent: None,
            },
        })
        .unwrap_err();
    assert!(matches!(err, LibraryBoundaryError::Storage(_)));
    assert_eq!(adapter.revision(), rev0);
    assert!(adapter.list_tags().is_empty());

    // Invalid empty label and unknown tag/item are refused cleanly.
    assert!(matches!(
        adapter.execute(LibraryCommandEnvelope {
            expected_revision: rev0,
            command: LibraryCommand::CreateTag {
                name: "   ".into(),
                parent: None,
            },
        }),
        Err(LibraryBoundaryError::InvalidLabel(_))
    ));
    assert!(matches!(
        adapter.execute(LibraryCommandEnvelope {
            expected_revision: rev0,
            command: LibraryCommand::AssignTag {
                item: item_id,
                tag: TagId(9_999),
            },
        }),
        Err(LibraryBoundaryError::UnknownTag(_))
    ));
}

#[test]
fn create_tag_promotes_adhoc_parent_and_merge_tag_maps_depth_and_limit_errors() {
    let root = temp_dir("adhoc-parent-and-merge-errors");
    let sample = root.join("kick.wav");

    // 1. An ad-hoc tag present only in tag_counts is advertised by from_catalog and must
    //    succeed as a parent for CreateTag (promoting it into tag_taxonomy).
    let mut catalog = SampleCatalog::default();
    catalog.add_tag(&sample, "drums").unwrap();
    let mut adapter = CatalogLibraryAdapter::from_catalog(catalog, &[], None);
    let drums_id = adapter.tag_id_for_name("drums").unwrap();
    let created = adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: adapter.revision(),
            command: LibraryCommand::CreateTag {
                name: "kick".into(),
                parent: Some(drums_id),
            },
        })
        .unwrap();
    assert!(created.changed);
    assert_eq!(
        adapter.catalog().tag_taxonomy().get("drums"),
        Some(&None),
        "ad-hoc parent must be promoted into tag_taxonomy"
    );
    assert_eq!(
        adapter.catalog().tag_taxonomy().get("kick"),
        Some(&Some("drums".into()))
    );

    // 2. MergeTag pushing children past MAX_TAXONOMY_DEPTH returns DepthLimitExceeded.
    let mut depth_cat = SampleCatalog::default();
    let mut prev: Option<String> = None;
    for i in 0..=MAX_TAXONOMY_DEPTH {
        let name = format!("t{i}");
        depth_cat.define_tag(&name, prev.as_deref()).unwrap();
        prev = Some(name);
    }
    depth_cat.define_tag("src_root", None).unwrap();
    depth_cat.define_tag("src_child", Some("src_root")).unwrap();
    let mut depth_adapter = CatalogLibraryAdapter::from_catalog(depth_cat, &[], None);
    let src_root = depth_adapter.tag_id_for_name("src_root").unwrap();
    let deepest = depth_adapter
        .tag_id_for_name(&format!("t{MAX_TAXONOMY_DEPTH}"))
        .unwrap();
    let depth_err = depth_adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: depth_adapter.revision(),
            command: LibraryCommand::MergeTag {
                source: src_root,
                target: deepest,
            },
        })
        .unwrap_err();
    assert!(
        matches!(depth_err, LibraryBoundaryError::DepthLimitExceeded),
        "expected DepthLimitExceeded, got {depth_err:?}"
    );

    // 3. MergeTag exceeding MAX_TAXONOMY_TAGS (merging two ad-hoc tags at full taxonomy)
    //    returns LimitReached instead of InvalidLabel.
    let mut full_cat = SampleCatalog::default();
    for i in 0..MAX_TAXONOMY_TAGS {
        full_cat.define_tag(&format!("tax-{i}"), None).unwrap();
    }
    full_cat.add_tag(&sample, "flat-a").unwrap();
    full_cat.add_tag(&sample, "flat-b").unwrap();
    let mut full_adapter = CatalogLibraryAdapter::from_catalog(full_cat, &[], None);
    let flat_a = full_adapter.tag_id_for_name("flat-a").unwrap();
    let flat_b = full_adapter.tag_id_for_name("flat-b").unwrap();
    let limit_err = full_adapter
        .execute(LibraryCommandEnvelope {
            expected_revision: full_adapter.revision(),
            command: LibraryCommand::MergeTag {
                source: flat_a,
                target: flat_b,
            },
        })
        .unwrap_err();
    assert!(
        matches!(limit_err, LibraryBoundaryError::LimitReached(_)),
        "expected LimitReached, got {limit_err:?}"
    );
}
