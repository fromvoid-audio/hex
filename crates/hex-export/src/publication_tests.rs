//! Unit tests for atomic publication custody, fault injection, recovery, and overwrite guards.
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::tests::{Constant, project};
use crate::tests::{TestDir, retained};
use crate::*;
use hex_engine::Frame;
use std::fs;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn failed_copy_preserves_a_substituted_destination() {
    let dir = TestDir::new();
    let target = dir.0.join("output.wav");
    let moved = dir.0.join("incomplete-output.wav");
    let moved_for_hook = moved.clone();
    let _volume = publication::simulate::volume(publication::simulate::Volume::NoAtomicCreate);
    let _fault = publication::simulate::fail_copy(publication::simulate::CopyFailure::Write);
    let _hook = after_exchange_hook::install(move |destination| {
        fs::rename(destination, &moved_for_hook).unwrap();
        fs::write(destination, b"unrelated user data").unwrap();
    });
    let result = publish_new(&target, 48_000, 0, 1, || Ok(Constant([0.0; 2])));
    assert_incomplete_copy(result, &target, "injected copy failure");
    assert_eq!(fs::read(moved).unwrap(), b"partial");
    assert_eq!(fs::read(&target).unwrap(), b"unrelated user data");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn failed_copy_reports_partial_destination_and_retained_stage() {
    let dir = TestDir::new();
    let target = dir.0.join("PartialOutput.wav");
    let _volume = publication::simulate::volume(publication::simulate::Volume::NoAtomicCreate);
    let _fault = publication::simulate::fail_copy(publication::simulate::CopyFailure::Write);
    let result = publish_new(&target, 48_000, 0, 1, || Ok(Constant([0.0; 2])));
    assert_incomplete_copy(result, &target, "injected copy failure");
    assert_eq!(fs::read(target).unwrap(), b"partial");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn failed_copy_sync_preserves_a_substituted_destination() {
    let dir = TestDir::new();
    let target = dir.0.join("output.wav");
    let moved = dir.0.join("completed-copy.wav");
    let moved_for_hook = moved.clone();
    let _volume = publication::simulate::volume(publication::simulate::Volume::NoAtomicCreate);
    let _fault = publication::simulate::fail_copy(publication::simulate::CopyFailure::Sync);
    let _hook = after_exchange_hook::install(move |destination| {
        fs::rename(destination, &moved_for_hook).unwrap();
        fs::write(destination, b"unrelated user data").unwrap();
    });
    let result = publish_new(&target, 48_000, 0, 1, || Ok(Constant([0.0; 2])));
    assert_incomplete_copy(result, &target, "injected sync failure");
    assert_eq!(&fs::read(moved).unwrap()[..4], b"RIFF");
    assert_eq!(fs::read(&target).unwrap(), b"unrelated user data");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_incomplete_copy(result: Result<ExportReport, ExportError>, target: &Path, message: &str) {
    let Err(ExportError::StagingRetained { path, cause }) = result else {
        panic!("failed copy must report a retained stage");
    };
    assert_eq!(&fs::read(path).unwrap()[..4], b"RIFF");
    let ExportError::IncompleteDestination { path, source } = *cause else {
        panic!("failed copy must report the destination and cause");
    };
    assert_eq!(path, target);
    assert_eq!(source.kind(), io::ErrorKind::Other);
    assert_eq!(source.to_string(), message);
}

#[test]
fn substituted_stage_survives_render_failure() {
    struct SubstitutingRenderer {
        dir: PathBuf,
    }
    impl BlockRenderer for SubstitutingRenderer {
        fn render_block(&mut self, _: &mut [Frame]) -> Result<(), ExportError> {
            let stage = fs::read_dir(&self.dir)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            fs::rename(&stage, self.dir.join("moved-stage")).unwrap();
            fs::write(&stage, b"unrelated user data").unwrap();
            Err(ExportError::Invalid("injected render failure"))
        }
    }
    let dir = TestDir::new();
    let target = dir.0.join("output.wav");
    let error = publish_new(&target, 48_000, 0, 1, || {
        Ok(SubstitutingRenderer { dir: dir.0.clone() })
    })
    .unwrap_err();
    let message = error.to_string();
    assert!(matches!(
        error.original_failure(),
        ExportError::Invalid("injected render failure")
    ));
    let ExportError::StagingRetained { path, cause } = error else {
        panic!("failure must report the staging path");
    };
    assert!(message.contains(&path.display().to_string()));
    assert!(message.contains("injected render failure"));
    assert!(matches!(
        *cause,
        ExportError::Invalid("injected render failure")
    ));
    assert_eq!(fs::read(&path).unwrap(), b"unrelated user data");
    assert!(dir.0.join("moved-stage").exists());
    assert!(!target.exists());
}

#[test]
fn render_failure_after_complete_blocks_preserves_destination_and_retains_staging() {
    struct FailingRenderer {
        calls: std::rc::Rc<std::cell::Cell<usize>>,
    }
    impl BlockRenderer for FailingRenderer {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            let calls = self.calls.get() + 1;
            self.calls.set(calls);
            if calls == 3 {
                return Err(ExportError::Invalid("injected render failure"));
            }
            frames.fill([0.25, -0.25]);
            Ok(())
        }
    }

    for replace in [false, true] {
        let dir = TestDir::new();
        let path = dir.0.join("output.wav");
        if replace {
            fs::write(&path, b"prior recording").unwrap();
        }
        let consent = Publication::confirmed_save(&path).unwrap();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let result = publish(
            &path,
            48_000,
            0,
            (3 * FRAMES_PER_BLOCK) as u64,
            &consent,
            || {
                Ok(FailingRenderer {
                    calls: calls.clone(),
                })
            },
        );
        let (_, cause) = retained(result.unwrap_err());
        assert!(matches!(
            cause,
            ExportError::Invalid("injected render failure")
        ));
        assert_eq!(calls.get(), 3);
        if replace {
            assert_eq!(fs::read(&path).unwrap(), b"prior recording");
        } else {
            assert!(!path.exists());
        }
        assert_eq!(
            fs::read_dir(&dir.0).unwrap().count(),
            1 + usize::from(replace)
        );
    }
}

#[test]
fn cancellation_and_late_collision_retain_staging_and_preserve_destination() {
    struct BoundaryRenderer {
        collision: Option<PathBuf>,
    }
    impl BlockRenderer for BoundaryRenderer {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.25, -0.25]);
            Ok(())
        }
        fn before_publication(&mut self) -> Result<(), ExportError> {
            if let Some(path) = &self.collision {
                fs::write(path, b"concurrent writer").unwrap();
                Ok(())
            } else {
                Err(ExportError::Cancelled)
            }
        }
    }
    let dir = TestDir::new();
    let path = dir.0.join("cancelled.wav");
    #[cfg(unix)]
    {
        let error = crate::staging::publish_bounce(&path, 48_000, 0, 257, || {
            Ok(BoundaryRenderer { collision: None })
        })
        .unwrap_err();
        assert!(matches!(error, ExportError::Cancelled));
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
    }
    let (_, cause) = retained(
        publish_new(&path, 48_000, 0, 257, || {
            Ok(BoundaryRenderer { collision: None })
        })
        .unwrap_err(),
    );
    assert!(matches!(cause, ExportError::Cancelled));
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    fs::write(&path, b"prior recording").unwrap();
    let consent = Publication::confirmed_save(&path).unwrap();
    let (_, cause) = retained(
        publish(&path, 48_000, 0, 257, &consent, || {
            Ok(BoundaryRenderer { collision: None })
        })
        .unwrap_err(),
    );
    assert!(matches!(cause, ExportError::Cancelled));
    assert_eq!(fs::read(&path).unwrap(), b"prior recording");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 3);
    fs::remove_file(&path).unwrap();
    let consent = Publication::confirmed_save(&path).unwrap();
    assert!(matches!(consent, Publication::CreateNew));
    let error = publish(&path, 48_000, 0, 257, &consent, || {
        Ok(BoundaryRenderer {
            collision: Some(path.clone()),
        })
    })
    .unwrap_err();
    let (_, cause) = retained(error);
    assert!(
        matches!(cause, ExportError::Io { source, .. } if source.kind() == io::ErrorKind::AlreadyExists)
    );
    assert_eq!(fs::read(&path).unwrap(), b"concurrent writer");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 4);
}

#[test]
fn changed_confirmed_destination_refuses_and_reports_staging() {
    struct ConcurrentEdit(PathBuf);
    impl BlockRenderer for ConcurrentEdit {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.0; 2]);
            Ok(())
        }
        fn before_publication(&mut self) -> Result<(), ExportError> {
            fs::write(&self.0, b"changed by another writer").unwrap();
            Ok(())
        }
    }
    let dir = TestDir::new();
    let target = dir.0.join("output.wav");
    fs::write(&target, b"original").unwrap();
    let consent = Publication::confirmed_save(&target).unwrap();
    let error = publish(&target, 48_000, 0, 1, &consent, || {
        Ok(ConcurrentEdit(target.clone()))
    })
    .unwrap_err();
    let (stage, cause) = retained(error);
    assert!(matches!(
        cause,
        ExportError::Invalid("confirmed overwrite destination changed")
    ));
    assert_eq!(fs::read(&target).unwrap(), b"changed by another writer");
    assert_eq!(&fs::read(stage).unwrap()[..4], b"RIFF");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn file_size_limit_retains_incomplete_stage_and_preserves_destination() {
    const CHILD: &str = "HEX_EXPORT_FILE_LIMIT_CHILD";
    if let Some(mode) = std::env::var_os(CHILD) {
        struct Silence;
        impl BlockRenderer for Silence {
            fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
                frames.fill([0.0; 2]);
                Ok(())
            }
        }
        let dir = TestDir::new();
        let target = dir.0.join("output.wav");
        let publication = if mode == "replace" {
            fs::write(&target, b"prior recording").unwrap();
            Publication::confirmed_save(&target).unwrap()
        } else {
            Publication::CreateNew
        };
        let error = publish(&target, 48_000, 0, 4096, &publication, || Ok(Silence)).unwrap_err();
        let (_, cause) = retained(error);
        assert!(matches!(cause, ExportError::Io { source, .. }
            if source.kind() == io::ErrorKind::FileTooLarge));
        if mode == "replace" {
            assert_eq!(fs::read(&target).unwrap(), b"prior recording");
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        } else {
            assert!(!target.exists());
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
        }
        return;
    }

    for mode in ["new", "replace"] {
        // The child inherits the limit and ignored SIGXFSZ; no process-wide
        // limit or signal handler is changed in the parent test runner.
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", "ulimit -f 1; trap '' XFSZ; exec \"$@\"", "_"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "publication_tests::file_size_limit_retains_incomplete_stage_and_preserves_destination",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode} child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

#[test]
fn destination_write_errors_explain_read_only_and_permission_failures() {
    for (kind, expected) in [
        (io::ErrorKind::ReadOnlyFilesystem, "read-only location"),
        (io::ErrorKind::PermissionDenied, "permission to write"),
    ] {
        let error = ExportError::Io {
            operation: "create an exclusive temporary file",
            source: io::Error::new(kind, "native filesystem refusal"),
        };
        assert!(error.to_string().contains(expected));
        assert!(error.to_string().contains("choose a"));
        assert!(!error.to_string().contains("temporary"));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn confirmed_export_preserves_same_inode_changed_destination_with_restored_mtime() {
    struct ConcurrentEdit {
        target: PathBuf,
        original_mtime: std::time::SystemTime,
    }
    impl BlockRenderer for ConcurrentEdit {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.0; 2]);
            Ok(())
        }
        fn before_publication(&mut self) -> Result<(), ExportError> {
            fs::write(&self.target, b"changed--content").unwrap();
            let file = OpenOptions::new().write(true).open(&self.target).unwrap();
            file.set_times(fs::FileTimes::new().set_modified(self.original_mtime))
                .unwrap();
            Ok(())
        }
    }

    let dir = TestDir::new();
    let target = dir.0.join("overwrite.wav");
    fs::write(&target, b"original-content").unwrap();
    let original_mtime = fs::metadata(&target).unwrap().modified().unwrap();
    let consent = Publication::confirmed_save(&target).unwrap();
    let error = publish(&target, 48_000, 0, 1, &consent, || {
        Ok(ConcurrentEdit {
            target: target.clone(),
            original_mtime,
        })
    })
    .expect_err("content-digest check must refuse same-inode mutation before exchange");
    let (stage, cause) = retained(error);
    assert!(matches!(
        cause,
        ExportError::Invalid("confirmed overwrite destination changed")
    ));
    assert_eq!(fs::read(&target).unwrap(), b"changed--content");
    assert_eq!(&fs::read(stage).unwrap()[..4], b"RIFF");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replacement_preserves_substitution_after_exchange() {
    let dir = TestDir::new();
    let target = dir.0.join("overwrite.wav");
    let moved = dir.0.join("displaced-by-other-writer.wav");
    fs::write(&target, b"prior recording").unwrap();
    let consent = Publication::confirmed_save(&target).unwrap();
    let moved_for_hook = moved.clone();
    let _hook = after_exchange_hook::install(move |stage| {
        fs::rename(stage, &moved_for_hook).unwrap();
        fs::write(stage, b"competing file").unwrap();
    });
    let result = publish(&target, 48_000, 0, 1, &consent, || Ok(Constant([0.0; 2])));
    let recovery = match result {
        Err(ExportError::PublicationConflict { recovery_path, .. }) => recovery_path,
        other => panic!("substitution must be reported: {other:?}"),
    };
    assert_eq!(fs::read(recovery).unwrap(), b"competing file");
    assert_eq!(fs::read(moved).unwrap(), b"prior recording");
    assert_eq!(&fs::read(target).unwrap()[..4], b"RIFF");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replacement_sync_failure_reports_retained_previous_file() {
    let dir = TestDir::new();
    let target = dir.0.join("overwrite.wav");
    fs::write(&target, b"prior recording").unwrap();
    let consent = Publication::confirmed_save(&target).unwrap();
    let _fault = after_exchange_hook::fail_sync();
    let result = publish(&target, 48_000, 0, 1, &consent, || Ok(Constant([0.0; 2])));
    let recovery = match result {
        Err(ExportError::PublishedButNotDurable {
            recovery_path: Some(path),
            ..
        }) => path,
        other => panic!("sync failure must report the previous file: {other:?}"),
    };
    assert_eq!(fs::read(recovery).unwrap(), b"prior recording");
    assert_eq!(&fs::read(target).unwrap()[..4], b"RIFF");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn confirmed_replacement_retains_prior_file_and_unexpected_external_race() {
    struct Silence;
    impl BlockRenderer for Silence {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.0; 2]);
            Ok(())
        }
    }
    let dir = TestDir::new();
    let target = dir.0.join("overwrite.wav");
    fs::write(&target, b"prior recording").unwrap();
    let consent = OverwriteConsent::inspect(&target).unwrap();
    let reads = publication::DIGEST_READS.with(|n| n.get());
    let report = publish(&target, 48000, 0, 1, &Publication::Replace(consent), || {
        Ok(Silence)
    })
    .unwrap();
    // Preflight, pre-exchange validation and one displaced-file check.
    assert_eq!(publication::DIGEST_READS.with(|n| n.get()) - reads, 3);
    let recovery = report.recovery_path.expect("report previous file");
    assert_eq!(fs::read(&recovery).unwrap(), b"prior recording");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
    assert_eq!(&fs::read(&target).unwrap()[..4], b"RIFF");
    let consent = OverwriteConsent::inspect(&target).unwrap();
    let stage = dir.0.join("stage.wav");
    fs::write(&stage, b"new staged export").unwrap();
    let error = publication::replace_staged(
        &stage,
        &fs::metadata(&stage).unwrap(),
        &target,
        &consent,
        || {
            let concurrent = dir.0.join("external.wav");
            fs::write(&concurrent, b"external changed recording").unwrap();
            fs::rename(concurrent, &target).unwrap();
        },
    )
    .unwrap_err();
    assert!(
        matches!(error,ExportError::PublicationConflict {path,recovery_path} if path==target && recovery_path==stage)
    );
    assert_eq!(fs::read(stage).unwrap(), b"external changed recording");
    assert_eq!(fs::read(target).unwrap(), b"new staged export");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn in_place_same_size_same_mtime_mutation_after_consent_is_detected_and_preserved() {
    let dir = TestDir::new();
    let target = dir.0.join("overwrite.wav");
    fs::write(&target, b"original-16bytes").unwrap();
    let original_mtime = fs::metadata(&target).unwrap().modified().unwrap();
    let consent = OverwriteConsent::inspect(&target).unwrap();

    // Mutate destination IN PLACE (same inode, identical 16-byte length,
    // and explicitly restored original mtime). Pre-exchange validation must
    // refuse without modifying the destination!
    let mut f = fs::OpenOptions::new().write(true).open(&target).unwrap();
    f.write_all(b"MUTATED!-16bytes").unwrap();
    f.set_modified(original_mtime).unwrap();
    drop(f);

    let refused = publish(
        &target,
        48_000,
        0,
        1,
        &Publication::Replace(consent.clone()),
        || Ok(Constant([0.0; 2])),
    )
    .expect_err("in-place same-size same-mtime mutation must be refused");
    assert!(refused.to_string().contains("changed"));
    assert_eq!(fs::read(&target).unwrap(), b"MUTATED!-16bytes");

    // Now test the same in-place mutation racing inside the exchange window:
    // `replace_staged` must report `PublicationConflict` with the mutated
    // bytes preserved intact at `recovery_path` and never deleted!
    let consent2 = OverwriteConsent::inspect(&target).unwrap();
    let mtime2 = fs::metadata(&target).unwrap().modified().unwrap();
    let stage = dir.0.join("stage.wav");
    fs::write(&stage, b"newly-rendered-wav").unwrap();
    let conflict = publication::replace_staged(
        &stage,
        &fs::metadata(&stage).unwrap(),
        &target,
        &consent2,
        || {
            let mut f = fs::OpenOptions::new().write(true).open(&target).unwrap();
            f.write_all(b"RACED!!!-16bytes").unwrap();
            f.set_modified(mtime2).unwrap();
        },
    )
    .expect_err("in-place same-size same-mtime race must report PublicationConflict");
    assert!(matches!(
        conflict,
        ExportError::PublicationConflict { path, recovery_path }
            if path == target && recovery_path == stage
    ));
    assert_eq!(fs::read(&stage).unwrap(), b"RACED!!!-16bytes");
    assert_eq!(fs::read(&target).unwrap(), b"newly-rendered-wav");
}

/// Regression for #4201: exFAT/FAT/SMB volumes refuse hard links, which
/// used to fail every create-new wav export.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn wav_export_publishes_on_volumes_without_hard_links_and_never_replaces() {
    use publication::simulate::{Volume, volume};
    let source = project(vec![[0.5, -0.5]; 2], 1.0);
    let reference_dir = TestDir::new();
    let reference = reference_dir.0.join("reference.wav");
    render_new(&reference, &source, 0, 2).unwrap();
    let expected = fs::read(&reference).unwrap();
    for capability in [
        Volume::NoHardLinks(rustix::io::Errno::NOTSUP.raw_os_error()),
        Volume::NoHardLinks(rustix::io::Errno::PERM.raw_os_error()),
        Volume::NoAtomicCreate,
    ] {
        let dir = TestDir::new();
        let _volume = volume(capability);
        let path = dir.0.join("usb.wav");
        let report = render_new(&path, &source, 0, 2).expect("export without hard links");
        assert_eq!(fs::read(&path).unwrap(), expected);
        match capability {
            Volume::NoAtomicCreate => {
                // Non-renaming publication (`fclonefileat` or copy fallback)
                // retains the staging path rather than unlinking by pathname
                // and reports it truthfully on `ExportReport::retained_stage`.
                let stage = report
                    .retained_stage
                    .expect("non-renaming create-new export must report retained_stage");
                assert!(stage.exists());
                assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
            }
            _ => {
                // Exclusive rename consumes staging cleanly with no leftover.
                assert_eq!(report.retained_stage, None);
                assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
            }
        }

        let staging = dir.0.join("staging");
        fs::write(&staging, b"newer").unwrap();
        let error = publication::publish_new(&staging, &path).unwrap_err();
        assert!(
            matches!(error, publication::NewPublicationError::BeforeCopy(error) if error.kind() == io::ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read(&path).unwrap(), expected);
        assert_eq!(fs::read(&staging).unwrap(), b"newer");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn other_link_failures_pass_through_without_fallback() {
    use publication::simulate::{Volume, volume};
    for errno in [rustix::io::Errno::ACCESS, rustix::io::Errno::NOSPC] {
        let dir = TestDir::new();
        let _volume = volume(Volume::NoHardLinks(errno.raw_os_error()));
        let staging = dir.0.join("stage.wav");
        let path = dir.0.join("refused.wav");
        fs::write(&staging, b"rendered").unwrap();
        let error = publication::publish_new(&staging, &path)
            .expect_err("link failure is reported without fallback");
        assert!(matches!(
            error,
            publication::NewPublicationError::BeforeCopy(source)
                if source.raw_os_error() == Some(errno.raw_os_error())
        ));
        assert!(!path.exists());
        assert_eq!(fs::read(&staging).unwrap(), b"rendered");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn create_new_substitution_before_and_after_publication_publishes_rendered_audio_and_preserves_foreign_files()
 {
    use publication::simulate::{Volume, volume};

    struct SwapStageBeforePublish {
        dir: PathBuf,
        swapped_stage: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>>,
        displaced: PathBuf,
    }
    impl BlockRenderer for SwapStageBeforePublish {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.5, -0.5]);
            Ok(())
        }
        fn before_publication(&mut self) -> Result<(), ExportError> {
            let stage = fs::read_dir(&self.dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(".hex-export-"))
                })
                .expect("active staging file");
            fs::rename(&stage, &self.displaced).unwrap();
            fs::write(&stage, b"foreign-substituted-before-publish").unwrap();
            *self.swapped_stage.lock().unwrap() = Some(stage);
            Ok(())
        }
    }

    // Case 1: Pre-publication staging substitution. Because `publish_new_from_file`
    // checks descriptor identity before exclusive rename and publishes directly
    // from the held descriptor (`fclonefileat` on APFS or descriptor-bound copy),
    // the rendered WAV is published intact, the foreign file at the staging
    // pathname survives untouched, and `report.retained_stage` names it.
    let dir = TestDir::new();
    let target = dir.0.join("Rendered.wav");
    let displaced = dir.0.join("displaced-original.tmp");
    let swapped = std::sync::Arc::new(std::sync::Mutex::new(None));
    let report = publish(&target, 48_000, 0, 2, &Publication::CreateNew, || {
        Ok(SwapStageBeforePublish {
            dir: dir.0.clone(),
            swapped_stage: std::sync::Arc::clone(&swapped),
            displaced: displaced.clone(),
        })
    })
    .expect("descriptor-bound publication succeeds despite staging swap");
    let stage_path = swapped.lock().unwrap().clone().expect("recorded stage");
    assert_eq!(report.retained_stage.as_deref(), Some(stage_path.as_path()));
    assert_eq!(
        fs::read(&stage_path).unwrap(),
        b"foreign-substituted-before-publish"
    );
    let published_bytes = fs::read(&target).unwrap();
    assert_eq!(&published_bytes[..4], b"RIFF");
    assert_eq!(published_bytes, fs::read(&displaced).unwrap());

    // Case 2: Post-publication sync failure on non-renaming volume retains
    // and reports `retained_stage` alongside `path`.
    let dir2 = TestDir::new();
    let target2 = dir2.0.join("CopyFallback.wav");
    let _vol = volume(Volume::NoAtomicCreate);
    let _fault = after_exchange_hook::fail_sync();
    let err = publish(&target2, 48_000, 0, 2, &Publication::CreateNew, || {
        Ok(Constant([0.25, -0.25]))
    })
    .expect_err("sync failure must report PublishedButNotDurable");
    match err {
        ExportError::PublishedButNotDurable {
            path,
            recovery_path: None,
            retained_stage: Some(stage),
            ..
        } => {
            assert_eq!(path, target2);
            assert!(stage.exists());
            assert_eq!(&fs::read(&target2).unwrap()[..4], b"RIFF");
        }
        other => panic!("expected PublishedButNotDurable with retained_stage, got {other:?}"),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn exclusive_directory_publication_refuses_even_empty_existing_directory_and_links() {
    let dir = TestDir::new();
    let stage = dir.0.join("stage");
    let target = dir.0.join("batch");
    fs::create_dir(&stage).unwrap();
    fs::create_dir(&target).unwrap();
    fs::write(stage.join("complete.wav"), b"complete").unwrap();
    assert!(publication::rename_exclusive(&stage, &target).is_err());
    assert!(stage.join("complete.wav").exists());
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    fs::remove_dir(&target).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&stage, &target).unwrap();
        assert!(publication::rename_exclusive(&stage, &target).is_err());
        assert!(OverwriteConsent::inspect(&target).is_err());
        fs::remove_file(&target).unwrap();
    }
    publication::rename_exclusive(&stage, &target).unwrap();
    assert!(!stage.exists());
    assert_eq!(fs::read(target.join("complete.wav")).unwrap(), b"complete");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn changed_render_never_replaces_a_confirmed_destination() {
    struct Change {
        dir: PathBuf,
        change: &'static str,
    }
    impl BlockRenderer for Change {
        fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
            frames.fill([0.25; 2]);
            Ok(())
        }
        fn before_publication(&mut self) -> Result<(), ExportError> {
            let stage = fs::read_dir(&self.dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with(".hex-export-")
                })
                .unwrap();
            let length = fs::metadata(&stage).unwrap().len();
            if self.change == "replace" {
                fs::rename(&stage, self.dir.join("moved")).unwrap();
                fs::write(&stage, vec![42; length as usize]).unwrap();
            } else if self.change == "rewrite" {
                fs::write(&stage, vec![42; length as usize]).unwrap();
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&stage)
                    .unwrap();
                file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000))
                    .unwrap();
            } else {
                fs::write(&stage, b"short").unwrap();
            }
            Ok(())
        }
    }
    for (existing, change) in [
        (true, "replace"),
        (true, "short"),
        (false, "short"),
        (true, "rewrite"),
        (false, "rewrite"),
    ] {
        let dir = TestDir::new();
        let target = dir.0.join("mix.wav");
        if existing {
            fs::write(&target, b"old").unwrap();
        }
        let policy = Publication::confirmed_save(&target).unwrap();
        let result = publish(&target, 48000, 0, 2, &policy, || {
            Ok(Change {
                dir: dir.0.clone(),
                change,
            })
        });
        assert!(result.is_err());
        if existing {
            assert_eq!(fs::read(&target).unwrap(), b"old");
        } else {
            assert!(!target.exists());
        }
    }
}

#[test]
fn digest_contents_retries_interrupted_reads_on_full_and_sampled_paths() {
    use std::io::{Read, Seek, SeekFrom};

    struct InterruptingReader {
        len: u64,
        pos: u64,
        interrupt_every: usize,
        calls: usize,
    }
    impl Read for InterruptingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls.is_multiple_of(self.interrupt_every) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "simulated EINTR",
                ));
            }
            if self.pos >= self.len {
                return Ok(0);
            }
            let remaining = (self.len - self.pos) as usize;
            let n = buf.len().min(remaining).min(1024);
            for (i, slot) in buf[..n].iter_mut().enumerate() {
                *slot = ((self.pos + i as u64) & 0xff) as u8;
            }
            self.pos += n as u64;
            Ok(n)
        }
    }
    impl Seek for InterruptingReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let next = match pos {
                SeekFrom::Start(offset) => offset,
                SeekFrom::End(delta) => self.len.saturating_add_signed(delta),
                SeekFrom::Current(delta) => self.pos.saturating_add_signed(delta),
            };
            self.pos = next;
            Ok(next)
        }
    }

    // Full-file digest path (<= 64 MiB)
    let mut clean_small = InterruptingReader {
        len: 4096,
        pos: 0,
        interrupt_every: usize::MAX,
        calls: 0,
    };
    let mut interrupted_small = InterruptingReader {
        len: 4096,
        pos: 0,
        interrupt_every: 2,
        calls: 0,
    };
    let expected_small = publication::digest_contents(&mut clean_small, 4096).unwrap();
    let actual_small = publication::digest_contents(&mut interrupted_small, 4096).unwrap();
    assert_eq!(actual_small, expected_small);

    // Sampled-window digest path (> 64 MiB)
    let big_len = 70 * 1024 * 1024_u64;
    let mut clean_big = InterruptingReader {
        len: big_len,
        pos: 0,
        interrupt_every: usize::MAX,
        calls: 0,
    };
    let mut interrupted_big = InterruptingReader {
        len: big_len,
        pos: 0,
        interrupt_every: 3,
        calls: 0,
    };
    let expected_big = publication::digest_contents(&mut clean_big, big_len).unwrap();
    let actual_big = publication::digest_contents(&mut interrupted_big, big_len).unwrap();
    assert_eq!(actual_big, expected_big);
}
