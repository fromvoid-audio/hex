use super::open::{asset_requires_resident_processing, asset_used_as_clip_or_freeze};
use super::slots::{claim_untitled_slot_in, user_home_directory_from};
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn ordinary_file_recovery_only_exempts_complete_plain_pitch() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "clip".into(),
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 32,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 700,
        }))
        .unwrap();
    assert!(!asset_requires_resident_processing(editor.project(), asset));
    let mut cropped = hex_project::Editor::new(editor.project().clone(), 8).unwrap();
    let start = cropped.project().clip(clip).unwrap().start();
    cropped
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Right,
            frame: start + 16,
        }))
        .unwrap();
    assert!(asset_requires_resident_processing(cropped.project(), asset));
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
        ))
        .unwrap();
    assert!(asset_requires_resident_processing(editor.project(), asset));
}

#[test]
fn ordinary_recovery_preserves_short_repitch_resident_path() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "clip".into(),
            path: "clip.wav".into(),
            sample_rate: 48_000,
            frames: 32,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let warp = hex_project::default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        hex_project::WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp),
        }))
        .unwrap();
    assert!(asset_requires_resident_processing(editor.project(), asset));
}

#[test]
fn ordinary_loading_keeps_complete_long_granular_roots_streamed() {
    for mode in [
        hex_project::WarpMode::Tones { grain_ms: 32 },
        hex_project::WarpMode::Texture {
            grain_ms: 32,
            fluctuation: 35,
            seed: 42,
        },
    ] {
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "long".into(),
                path: "long.wav".into(),
                sample_rate: 48_000,
                frames: 20_000_000,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        editor
            .execute(Command::from(hex_project::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let warp = hex_project::default_audio_warp(
            editor.project().clip(clip).unwrap(),
            editor.project().tempo_map(),
            mode,
        )
        .unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
                clip,
                settings: Some(warp),
            }))
            .unwrap();
        assert!(!asset_requires_resident_processing(editor.project(), asset));
    }
}

#[test]
fn ordinary_recovery_allows_bounded_grouped_clips_to_stay_file_backed() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "long-stem".into(),
            path: "long-stem.wav".into(),
            sample_rate: 48_000,
            frames: 20_000_000,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    let hex_project::Created::Clip(right) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip,
            frame: 100_000,
        }))
        .unwrap()
    else {
        panic!("first split")
    };
    let hex_project::Created::Clip(tail) = editor
        .execute(Command::from(hex_project::ClipCommand::SplitClip {
            clip: right,
            frame: 200_000,
        }))
        .unwrap()
    else {
        panic!("second split")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::EditClips {
            clips: vec![tail],
            edit: hex_project::ClipEdit::Delete,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            clip, right,
        ])))
        .unwrap();
    assert!(!asset_requires_resident_processing(editor.project(), asset));
}

#[cfg(feature = "recovery-checkpoint-test-support")]
#[test]
fn test_checkpoint_gate_releases_registration_and_rejects_unentered_release() {
    let path = PathBuf::from("hex-test-checkpoint-gate-registration");
    let first = hold_next_checkpoint(path.clone()).unwrap();
    assert!(hold_next_checkpoint(path.clone()).is_err());
    drop(first);
    let second = hold_next_checkpoint(path.clone()).unwrap();
    assert!(second.release().is_err());
    assert!(hold_next_checkpoint(path).is_ok());
}

#[test]
fn prepared_checkpoint_keeps_snapshot_and_journal_custody_when_moved() {
    let directory = scratch();
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("untitled.hex-journal");
    let mut session = Session::new(48_000, 8, 1024).unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first".into(),
        }))
        .unwrap();
    let expected = project_for_save(&session, None).unwrap();
    let mut journal = None;
    let checkpoint = PreparedCheckpoint::capture(&RecoveryContext {
        session: &session,
        base: None,
        document: None,
        untitled: &path,
        journal: &mut journal,
        generation: 1,
    })
    .unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "later".into(),
        }))
        .unwrap();
    let mut journal = std::thread::spawn(move || {
        checkpoint.publish(&mut journal).unwrap();
        journal
    })
    .join()
    .unwrap();
    assert_eq!(hex_storage::load_journal(&path).unwrap(), *expected);
    let checkpoint = PreparedCheckpoint::capture(&RecoveryContext {
        session: &session,
        base: None,
        document: None,
        untitled: &path,
        journal: &mut journal,
        generation: 1,
    })
    .unwrap();
    let external = b"external journal contents";
    std::fs::write(&path, external).unwrap();
    assert!(
        std::thread::spawn(move || checkpoint.publish(&mut journal))
            .join()
            .unwrap()
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), external);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn captured_save_image_moves_to_worker_and_keeps_its_original_revision() {
    let mut session = Session::new(48_000, 8, 1024).unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "first".into(),
        }))
        .unwrap();
    let original_arc = session.project_arc();
    let expected = project_for_save(&session, None).unwrap();
    assert!(Arc::ptr_eq(&original_arc, &expected));
    let image = SaveImage::capture(&session, None).unwrap();
    session
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "later".into(),
        }))
        .unwrap();
    let materialized = std::thread::spawn(move || image.materialize())
        .join()
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&materialized, &original_arc));
    assert_eq!(*materialized, *expected);
    assert_eq!(
        hex_storage::encode(&materialized).unwrap(),
        hex_storage::encode(&expected).unwrap()
    );
    assert_ne!(*materialized, *session.project());
}

#[test]
fn verified_streaming_device_original_guard_includes_frozen_tracks() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "synth".into(),
        }))
        .unwrap()
    else {
        panic!("track fixture");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::FreezeTrack {
            track,
            path: PathBuf::from("frozen.wav"),
            start: 64,
            duration: 256,
            frames: 256,
        }))
        .unwrap();
    let asset = editor
        .project()
        .track(track)
        .unwrap()
        .frozen()
        .unwrap()
        .asset;
    assert!(asset_used_as_clip_or_freeze(editor.project(), asset));
}

#[test]
fn captured_save_image_keeps_sparse_overrides_aligned_and_rejects_bad_inventory() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let base = crate::test_temp::unique_path("save-inventory");
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    for i in 0..8 {
        let name = format!("sample-{i}.wav");
        let path = if i % 3 == 1 {
            base.join("external").join(name)
        } else {
            PathBuf::from(name)
        };
        paths.push(base.join(&path));
        let Created::Imported { asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path,
                sample_rate: 48_000,
                frames: 8,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        ids.push(asset);
    }
    let project = editor
        .project()
        .clone()
        .with_offline_assets(ids.iter().copied())
        .unwrap();
    let session = Session::from_loaded(project, 8, 1024, Vec::new()).unwrap();
    let capture = || SaveImage::capture(&session, Some(&base)).unwrap();
    let saved = capture().materialize().unwrap();
    for (id, path) in ids.into_iter().zip(paths) {
        assert_eq!(saved.asset(id).unwrap().path(), path);
    }
    let mut bad = capture();
    bad.asset_overrides[0].id = session.project().peek_next_asset_id().unwrap();
    assert!(bad.materialize().is_err());
}

#[test]
fn captured_save_image_rebases_relative_offline_media_without_changing_session() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "source".into(),
            path: "samples/source.wav".into(),
            sample_rate: 48_000,
            frames: 8,
        }))
        .unwrap()
    else {
        panic!("audio fixture");
    };
    let project = editor
        .project()
        .clone()
        .with_offline_assets([asset])
        .unwrap();
    let session = Session::from_loaded(project, 8, 1024, Vec::new()).unwrap();
    assert!(SaveImage::capture(&session, None).is_err());
    let base = crate::test_temp::unique_path("hex-save-image-test");
    let image = SaveImage::capture(&session, Some(&base)).unwrap();
    let mut snapshot = session.project().snapshot();
    snapshot.assets[0].path = base.join("samples/source.wav");
    let expected = Project::from_snapshot(snapshot).unwrap();
    let materialized = std::thread::spawn(move || image.materialize())
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(
        *materialized,
        expected.clone().with_offline_assets([asset]).unwrap()
    );
    assert_eq!(
        hex_storage::encode(&materialized).unwrap(),
        hex_storage::encode(&expected).unwrap()
    );
    assert_eq!(
        session.project().asset(asset).unwrap().path(),
        Path::new("samples/source.wav")
    );
    assert_eq!(session.project().offline_assets().count(), 1);
}

fn scratch() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "hex-untitled-claim-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Regression for #3948: each instance gets its own untitled slot in a
/// freshly created recovery directory, starting with the historical name.
#[test]
fn concurrent_claims_create_the_directory_and_never_share_a_slot() {
    let root = scratch();
    let directory = root.join("recovery");
    let first = claim_untitled_slot_in(&directory).unwrap();
    let second = claim_untitled_slot_in(&directory).unwrap();
    assert_eq!(first.path(), directory.join("untitled.hex-journal"));
    assert_eq!(second.path(), directory.join("untitled-2.hex-journal"));
    drop((first, second));
    let _ = std::fs::remove_dir_all(root);
}

fn leave(path: &Path, rate: u32) {
    hex_storage::Journal::open_empty(path.to_path_buf())
        .unwrap()
        .checkpoint(&Project::new(rate).unwrap())
        .unwrap();
}

/// Regression for #4575: one launch offers every unowned untitled
/// leftover, never a live instance's slot, and recovering a foreign slot
/// sets it aside so it is not offered again.
#[test]
fn launch_offers_every_unowned_leftover_and_sets_recovered_foreign_slots_aside() {
    let root = scratch();
    let directory = root.join("recovery");
    let live = claim_untitled_slot_in(&directory).unwrap();
    leave(live.path(), 48_000);
    let slot = |index| hex_storage::untitled_slot_path(&directory, index);
    leave(&slot(1), 44_100);
    leave(&slot(2), 96_000);
    std::fs::write(slot(3), b"not a journal").unwrap();
    let own = claim_untitled_slot_in(&directory).unwrap();
    assert_eq!(own.path(), slot(1), "own slot adopts the first leftover");

    let found = untitled_leftovers(own.path());
    let journals: Vec<_> = found.iter().map(|found| found.journal.clone()).collect();
    assert_eq!(journals, [slot(1), slot(2)]);
    assert!(found[0].foreign.is_none());
    assert!(
        matches!(found[0].recover_source(), Ok(ProjectSource::Journal(path)) if path == slot(1))
    );
    let Ok(ProjectSource::Journal(kept)) = found[1].recover_source() else {
        panic!("foreign leftover opens its kept copy");
    };
    assert!(!slot(2).exists(), "no longer offered");
    assert_eq!(
        hex_storage::load_journal(&kept).unwrap(),
        Project::new(96_000).unwrap()
    );
    assert_eq!(std::fs::read(slot(3)).unwrap(), b"not a journal");
    assert_eq!(
        hex_storage::load_journal(live.path()).unwrap(),
        Project::new(48_000).unwrap(),
        "live slot untouched"
    );
    drop(found);
    let again: Vec<_> = untitled_leftovers(own.path())
        .into_iter()
        .map(|found| found.journal)
        .collect();
    assert_eq!(again, [slot(1)]);
    drop((live, own));
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn symbolic_recovery_directory_is_refused_without_following_it() {
    let root = scratch();
    std::fs::create_dir(&root).unwrap();
    let target = root.join("elsewhere");
    std::fs::create_dir(&target).unwrap();
    let directory = root.join("recovery");
    std::os::unix::fs::symlink(&target, &directory).unwrap();
    let error = claim_untitled_slot_in(&directory).unwrap_err();
    assert_eq!(error, "recovery directory must be a real directory");
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn user_home_directory_prefers_nonempty_home_and_uses_userprofile_on_windows() {
    use std::ffi::OsString;
    assert_eq!(
        user_home_directory_from(
            Some(OsString::from("/explicit-home")),
            Some(OsString::from("C:\\Users\\profile")),
        ),
        Some(PathBuf::from("/explicit-home"))
    );
    assert_eq!(user_home_directory_from(None, None), None);
    assert_eq!(
        user_home_directory_from(Some(OsString::new()), Some(OsString::new())),
        None
    );
    let fallback = user_home_directory_from(
        Some(OsString::new()),
        Some(OsString::from("C:\\Users\\hex")),
    );
    if cfg!(windows) {
        assert_eq!(fallback, Some(PathBuf::from("C:\\Users\\hex")));
        assert_eq!(
            user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
            Some(PathBuf::from("C:\\Users\\hex"))
        );
        let path = untitled_recovery_path().expect("windows user profile resolves recovery");
        assert!(path.ends_with("untitled.hex-journal"));
    } else {
        assert_eq!(fallback, None);
        assert_eq!(
            user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
            None
        );
    }
}

#[test]
fn untitled_recovery_path_uses_portable_app_support_dir() {
    let home = Path::new("/tmp/hex-home");
    let path = untitled_recovery_path_from(home);
    assert_eq!(
        path,
        hex_preferences::app_support_dir_from(home)
            .join("recovery")
            .join("untitled.hex-journal")
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        path,
        home.join("Library/Application Support/hex/recovery/untitled.hex-journal")
    );
}

#[cfg(unix)]
#[test]
fn stale_recovery_offer_refuses_replacement_with_restored_modified_time() {
    let root = scratch();
    let slot = claim_untitled_slot_in(&root).unwrap();
    let path = slot.path();
    leave(path, 48_000);
    let offer = super::leftover_recovery(path, None).unwrap();
    let before = std::fs::metadata(path).unwrap();
    std::fs::rename(path, root.join("old")).unwrap();
    leave(path, 44_100);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    assert_eq!(std::fs::metadata(path).unwrap().len(), before.len());
    assert!(!offer.unchanged());
    assert!(offer.recover_source().is_err());
    assert!(offer.discard().is_err());
    let fresh = super::leftover_recovery(path, None).unwrap();
    assert!(fresh.recover_source().is_ok());
    assert_eq!(
        hex_storage::load_journal(path).unwrap().sample_rate(),
        44_100
    );
    drop(slot);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn recovery_combines_disjoint_groups_before_choosing_file_backing() {
    use hex_project::{ClipCommand, Created};
    let span = hex_project::MAX_AUDIO_DOMAIN_FRAMES;
    let limit = hex_engine::audio_transform::source_window_staging_frames() / 2;
    let count = limit / span + 1;
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let mut apply = |cmd: ClipCommand| editor.execute(Command::from(cmd)).unwrap();
    let Created::Imported { clip, asset, .. } = apply(ClipCommand::ImportAudioTrack {
        name: "stem".into(),
        path: "stem.wav".into(),
        sample_rate: 48000,
        frames: count * span,
    }) else {
        panic!("import")
    };
    let mut first = clip;
    for i in 0..count {
        let Created::Clip(second) = apply(ClipCommand::SplitClip {
            clip: first,
            frame: i * span + span / 2,
        }) else {
            panic!("split")
        };
        let next = if i + 1 < count {
            let Created::Clip(next) = apply(ClipCommand::SplitClip {
                clip: second,
                frame: (i + 1) * span,
            }) else {
                panic!("split group boundary")
            };
            Some(next)
        } else {
            None
        };
        apply(ClipCommand::GroupClips(vec![first, second]));
        if let Some(next) = next {
            first = next;
        }
    }
    let project = editor.project();
    assert!(
        hex_engine::audio_transform::assets_with_unbounded_source_windows(project).contains(&asset)
    );
    assert!(
        asset_requires_resident_processing(project, asset),
        "all groups must share one asset allowance"
    );
}
