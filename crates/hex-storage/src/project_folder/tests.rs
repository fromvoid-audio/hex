use super::*;

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let path = staging::reserve_stage(&std::env::temp_dir()).unwrap();
        Self(path)
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn staged_collection_refuses_a_pipe_without_waiting_for_a_writer() {
    let files = Files::new();
    let Destination::Folder(folder) =
        Destination::prepare(files.0.join("Song.hex"), false).unwrap()
    else {
        panic!("expected staged project");
    };
    let source = files.0.join("take.wav");
    fs::write(&source, b"sample").unwrap();
    let occupied = folder.root().join(SAMPLES).join("take.wav");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&occupied)
            .status()
            .unwrap()
            .success()
    );
    let (done, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        assert!(samples::open_regular_sample(&occupied).is_err());
        assert!(matches!(
            folder.collect_sample(Path::new("take.wav"), &source, || false),
            Err(StorageError::Invalid(
                "project sample name is already in use"
            ))
        ));
        done.send(()).unwrap();
    });
    result
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("sample collection must not block");
    worker.join().unwrap();
}

#[test]
fn collecting_in_place_requires_a_regular_sample_and_respects_cancellation() {
    let files = Files::new();
    let root = &files.0;
    let rel = Path::new("recorded/take.wav");
    let target = root.join("samples").join(rel);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    assert!(collect_sample(root, rel, &target, || false).is_err());
    fs::create_dir(&target).unwrap();
    assert!(collect_sample(root, rel, &target, || false).is_err());
    fs::remove_dir(&target).unwrap();
    fs::write(&target, b"sample").unwrap();
    assert!(collect_sample(root, rel, &target, || true).is_err());
    collect_sample(root, rel, &target, || false).unwrap();
    #[cfg(unix)]
    {
        let alias = root.join("alias.wav");
        fs::hard_link(&target, &alias).unwrap();
        collect_sample(root, rel, &alias, || false).unwrap();
        assert!(collect_sample(root, rel, &alias, || true).is_err());
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink(&alias, &target).unwrap();
        assert!(collect_sample(root, rel, &target, || false).is_err());
    }
}

#[test]
fn new_folder_publishes_complete_set_and_accepts_sibling_sets() {
    let files = Files::new();
    let chosen = files.0.join("My Set.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen.clone(), false).unwrap() else {
        panic!("a new set should reserve a folder");
    };
    let original = files.0.join("original.wav");
    fs::write(&original, b"sample bytes").unwrap();
    collect_sample(
        folder.root(),
        Path::new("bounces/audio.wav"),
        &original,
        || false,
    )
    .unwrap();
    assert!(!chosen.exists());
    assert!(!files.0.join("My Set").exists());
    let project = Project::new(48_000).unwrap();
    let saved = folder.publish(&project, || false).unwrap();
    let root = files.0.join("My Set");
    assert_eq!(saved.path, root.join("My Set.hex"));
    assert_eq!(crate::load(&saved.path).unwrap(), project);
    assert_eq!(
        fs::read(root.join("samples/bounces/audio.wav")).unwrap(),
        b"sample bytes"
    );
    let version = root.join("Version 2.hex");
    assert!(matches!(
        Destination::prepare(version.clone(), false).unwrap(),
        Destination::File(path) if path == version
    ));
    assert!(Destination::prepare(chosen, false).is_err());
}

#[test]
fn replaced_staging_path_does_not_delete_other_files_on_drop() {
    let files = Files::new();
    let Destination::Folder(folder) =
        Destination::prepare(files.0.join("Song.hex"), false).unwrap()
    else {
        panic!("expected a new folder");
    };
    let stage = folder.root().to_path_buf();
    let original_stage = files.0.join("original-stage");
    fs::rename(&stage, &original_stage).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("other-work"), b"preserve me").unwrap();
    drop(folder);
    assert_eq!(fs::read(stage.join("other-work")).unwrap(), b"preserve me");
    assert!(original_stage.join(MARKER).exists());
}

#[test]
fn failed_stage_initialization_preserves_existing_marker_and_reports_path() {
    let files = Files::new();
    let mut stage = None;
    let result = Destination::prepare_with_hook(files.0.join("Song.hex"), false, |path| {
        stage = Some(path.to_path_buf());
        fs::write(path.join(MARKER), b"other work").unwrap();
    });
    let error = result.err().expect("occupied marker must fail");
    let stage = stage.expect("staging folder reserved");
    assert_eq!(fs::read(stage.join(MARKER)).unwrap(), b"other work");
    assert!(
        error
            .to_string()
            .contains(&stage.to_string_lossy().to_string())
    );
    assert!(!files.0.join("Song").exists());
}

#[test]
fn a_folder_race_never_replaces_the_existing_destination() {
    let files = Files::new();
    let chosen = files.0.join("Song.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen, false).unwrap() else {
        panic!("expected a new folder");
    };
    let stage = folder.root().to_path_buf();
    let occupied = files.0.join("Song");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("existing"), b"keep").unwrap();
    let error = folder
        .publish(&Project::new(48_000).unwrap(), || false)
        .expect_err("occupied destination must fail");
    assert!(
        error
            .to_string()
            .contains(&stage.to_string_lossy().to_string())
    );
    assert!(stage.join("Song.hex").is_file());
    assert_eq!(fs::read(occupied.join("existing")).unwrap(), b"keep");
    assert!(!occupied.join("Song.hex").exists());

    let chosen = files.0.join("Cancelled.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen, false).unwrap() else {
        panic!("expected a new folder");
    };
    let stage = folder.root().to_path_buf();
    let error = folder
        .publish(&Project::new(48_000).unwrap(), || true)
        .expect_err("cancelled save must fail");
    assert!(
        error
            .to_string()
            .contains(&stage.to_string_lossy().to_string())
    );
    assert!(stage.join("Cancelled.hex").is_file());
    assert!(!files.0.join("Cancelled").exists());
}

#[cfg(unix)]
#[test]
fn derived_path_must_fit_even_when_the_chosen_filename_fits() {
    let files = Files::new();
    let mut parent = files.0.clone();
    let parent_length = libc::PATH_MAX as usize - 200;
    while parent.as_os_str().len() < parent_length {
        let count = (parent_length - parent.as_os_str().len() - 1).min(100);
        parent.push("p".repeat(count.max(1)));
        fs::create_dir(&parent).unwrap();
    }
    let chosen = parent.join(format!("{}.hex", "x".repeat(120)));
    assert!(chosen.as_os_str().len() < libc::PATH_MAX as usize);
    let error = Destination::prepare(chosen, false).err().unwrap();
    assert!(error.to_string().contains("project folder"), "{error}");
    assert!(fs::read_dir(parent).unwrap().next().is_none());
}

#[test]
fn growing_sample_during_collection_or_comparison_cannot_be_accepted() {
    let files = Files::new();
    let source = files.0.join("original.wav");
    let root = files.0.join("project");
    fs::create_dir(&root).unwrap();
    let name = Path::new("recorded/take.wav");
    let target = root.join(SAMPLES).join(name);
    for exists in [false, true] {
        fs::write(&source, b"same").unwrap();
        if exists {
            collect_sample(&root, name, &source, || false).unwrap();
        }
        let calls = std::cell::Cell::new(0);
        let result = collect_sample(&root, name, &source, || {
            calls.set(calls.get() + 1);
            if calls.get() == 2 {
                fs::write(&source, b"same plus new bytes").unwrap();
            }
            false
        });
        assert!(result.is_err());
        assert_eq!(target.exists(), exists);
        if exists {
            assert_eq!(fs::read(&target).unwrap(), b"same");
        }
    }
}

#[test]
fn collection_reuses_exact_bytes_and_refuses_collisions_and_cancelled_copies() {
    let files = Files::new();
    let source = files.0.join("original.wav");
    let name = Path::new("recorded/take.wav");
    let root = files.0.join("project");
    fs::create_dir(&root).unwrap();
    fs::write(&source, b"same").unwrap();
    assert!(collect_sample(&root, name, &source, || true).is_err());
    assert!(!root.join(SAMPLES).join(name).exists());
    for _ in 0..2 {
        collect_sample(&root, name, &source, || false).unwrap();
    }
    fs::write(&source, b"new!").unwrap();
    assert!(collect_sample(&root, name, &source, || false).is_err());
    assert_eq!(fs::read(root.join(SAMPLES).join(name)).unwrap(), b"same");
    assert!(collect_sample(&root, Path::new("../escape.wav"), &source, || false).is_err());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn substituted_nonempty_dir_symlink_or_file_between_mkdir_and_open_is_never_modified() {
    // 1. Non-empty unrelated directory swapped into the reserved staging pathname.
    let files = Files::new();
    let foreign_dir = files.0.join("foreign-dir");
    fs::create_dir(&foreign_dir).unwrap();
    fs::write(foreign_dir.join("keep.txt"), b"unrelated user data").unwrap();
    let displaced = files.0.join("displaced-stage");
    let mut stage_path = None;
    let error = Destination::prepare_with_hook(files.0.join("Song.hex"), false, |stage| {
        stage_path = Some(stage.to_path_buf());
        fs::rename(stage, &displaced).unwrap();
        fs::rename(&foreign_dir, stage).unwrap();
    })
    .err()
    .expect("substituted non-empty directory must be refused");
    let stage_path = stage_path.expect("stage reserved");
    assert!(
        error
            .to_string()
            .contains(&stage_path.to_string_lossy().to_string())
    );
    assert_eq!(
        fs::read(stage_path.join("keep.txt")).unwrap(),
        b"unrelated user data"
    );
    assert!(!stage_path.join(MARKER).exists());
    assert!(!stage_path.join(SAMPLES).exists());
    assert!(!files.0.join("Song").exists());

    // 2. Symlink swapped into the reserved staging pathname must not be followed.
    let files = Files::new();
    let link_target = files.0.join("symlink-target");
    fs::create_dir(&link_target).unwrap();
    let displaced = files.0.join("displaced-stage");
    let error = Destination::prepare_with_hook(files.0.join("Link.hex"), false, |stage| {
        fs::rename(stage, &displaced).unwrap();
        std::os::unix::fs::symlink(&link_target, stage).unwrap();
    })
    .err()
    .expect("substituted symlink must be refused");
    assert!(!link_target.join(MARKER).exists());
    assert!(!link_target.join(SAMPLES).exists());
    assert!(error.to_string().contains(".hex-project-"));

    // 3. Regular file swapped into the reserved staging pathname must remain intact.
    let files = Files::new();
    let regular = files.0.join("regular-file");
    fs::write(&regular, b"do not touch").unwrap();
    let displaced = files.0.join("displaced-stage");
    let mut stage_path = None;
    let error = Destination::prepare_with_hook(files.0.join("File.hex"), false, |stage| {
        stage_path = Some(stage.to_path_buf());
        fs::rename(stage, &displaced).unwrap();
        fs::rename(&regular, stage).unwrap();
    })
    .err()
    .expect("substituted regular file must be refused");
    let stage_path = stage_path.expect("stage reserved");
    assert_eq!(fs::read(&stage_path).unwrap(), b"do not touch");
    assert!(
        error
            .to_string()
            .contains(&stage_path.to_string_lossy().to_string())
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn substituted_stage_before_publish_refuses_and_preserves_both_directories() {
    let files = Files::new();
    let chosen = files.0.join("Guarded.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen, false).unwrap() else {
        panic!("expected new project folder");
    };
    let identity = folder.stage_identity();
    assert!(identity.inode > 0);
    let stage = folder.root().to_path_buf();
    let displaced = files.0.join("original-staged");
    fs::rename(&stage, &displaced).unwrap();
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("foreign.txt"), b"foreign bytes").unwrap();

    let error = folder
        .publish(&Project::new(48_000).unwrap(), || false)
        .expect_err("substituted stage identity must be refused before publication");
    assert!(
        error
            .to_string()
            .contains(&stage.to_string_lossy().to_string())
    );
    assert!(!files.0.join("Guarded").exists());
    assert_eq!(
        fs::read(stage.join("foreign.txt")).unwrap(),
        b"foreign bytes"
    );
    assert!(!stage.join("Guarded.hex").exists());
    assert!(displaced.join(MARKER).is_file());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn substitution_before_sample_collection_refuses_and_preserves_foreign_folder() {
    let files = Files::new();
    let chosen = files.0.join("Collected.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen, false).unwrap() else {
        panic!("expected new project folder");
    };
    let stage = folder.root().to_path_buf();
    let displaced = files.0.join("displaced-original");
    let source = files.0.join("take.wav");
    fs::write(&source, b"recorded-take-pcm").unwrap();

    // Adversarial swap before sample collection: replace stage path with a
    // foreign directory containing existing user media.
    fs::rename(&stage, &displaced).unwrap();
    fs::create_dir_all(stage.join(SAMPLES).join("recorded")).unwrap();
    fs::write(
        stage.join(SAMPLES).join("recorded/foreign.wav"),
        b"foreign-audio",
    )
    .unwrap();

    let error = folder
        .collect_sample(Path::new("recorded/take.wav"), &source, || false)
        .expect_err("substituted stage must refuse sample collection");
    assert!(error.to_string().contains("identity changed"));
    assert!(!stage.join(SAMPLES).join("recorded/take.wav").exists());
    assert_eq!(
        fs::read(stage.join(SAMPLES).join("recorded/foreign.wav")).unwrap(),
        b"foreign-audio"
    );
    assert!(displaced.join(MARKER).is_file());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn anchored_sample_collection_publish_and_cancellation_preserve_data() {
    let files = Files::new();
    let source = files.0.join("bounce.wav");
    fs::write(&source, b"bounced-wav-data").unwrap();

    // Normal Save As with generated media through anchored `NewFolder::collect_sample`.
    let chosen = files.0.join("Anchored.hex");
    let Destination::Folder(folder) = Destination::prepare(chosen, false).unwrap() else {
        panic!("expected new project folder");
    };
    folder
        .collect_sample(Path::new("bounces/bounce.wav"), &source, || false)
        .expect("anchored sample collection");
    // Repeated collection of identical bytes succeeds idempotently.
    folder
        .collect_sample(Path::new("bounces/bounce.wav"), &source, || false)
        .expect("idempotent anchored sample collection");
    // Path escape is rejected at the descriptor boundary.
    assert!(
        folder
            .collect_sample(Path::new("../escape.wav"), &source, || false)
            .is_err()
    );
    let project = Project::new(48_000).unwrap();
    let outcome = folder
        .publish(&project, || false)
        .expect("anchored publish");
    assert_eq!(outcome.path, files.0.join("Anchored/Anchored.hex"));
    assert_eq!(crate::load(&outcome.path).unwrap(), project);
    assert_eq!(
        fs::read(files.0.join("Anchored/samples/bounces/bounce.wav")).unwrap(),
        b"bounced-wav-data"
    );

    // Cancellation after anchored collection retains the stage and leaves
    // the target destination absent.
    let cancelled_target = files.0.join("Cancelled.hex");
    let Destination::Folder(folder2) = Destination::prepare(cancelled_target, false).unwrap()
    else {
        panic!("expected new project folder");
    };
    let stage2 = folder2.root().to_path_buf();
    folder2
        .collect_sample(Path::new("bounces/bounce.wav"), &source, || false)
        .expect("collect before cancel");
    let err = folder2
        .publish(&project, || true)
        .expect_err("cancelled publish must fail");
    assert!(err.to_string().contains("cancelled"));
    assert!(!files.0.join("Cancelled").exists());
    assert_eq!(
        fs::read(stage2.join("samples/bounces/bounce.wav")).unwrap(),
        b"bounced-wav-data"
    );
}

#[cfg(unix)]
#[test]
fn save_as_succeeds_through_symlinked_parent_directory() {
    let files = Files::new();
    let real_parent = files.0.join("real-projects");
    fs::create_dir(&real_parent).unwrap();
    let linked_parent = files.0.join("linked-projects");
    std::os::unix::fs::symlink(&real_parent, &linked_parent).unwrap();

    let target = linked_parent.join("SymlinkedParent.hex");
    let Destination::Folder(folder) = Destination::prepare(target, false).unwrap() else {
        panic!("expected new project folder");
    };
    let project = Project::new(48_000).unwrap();
    let outcome = folder
        .publish(&project, || false)
        .expect("save as through symlinked parent directory");
    assert_eq!(
        outcome.path,
        linked_parent.join("SymlinkedParent/SymlinkedParent.hex")
    );
    assert_eq!(crate::load(&outcome.path).unwrap(), project);
    assert!(
        real_parent
            .join("SymlinkedParent/SymlinkedParent.hex")
            .is_file()
    );
}

#[test]
fn version_in_marked_folder_never_replaces_a_competing_save() {
    let files = Files::new();
    fs::write(files.0.join(MARKER), []).unwrap();
    let version = files.0.join("Song_b1.hex");
    let Destination::File(path) =
        Destination::prepare_version(files.0.join("Song.hex"), &version).unwrap()
    else {
        panic!("version must share the existing project folder");
    };
    assert_eq!(path, version);
    fs::write(&version, b"concurrent save").unwrap();
    assert!(crate::save_new_with_outcome(path, &Project::new(48_000).unwrap()).is_err());
    assert_eq!(fs::read(version).unwrap(), b"concurrent save");
}

#[test]
fn recording_space_accepts_missing_subfolders_but_rejects_files_and_broken_links() {
    let files = Files::new();
    let root = files.0.join("unsaved").join("sample-takes");
    recording_space(&root).unwrap();
    assert!(!files.0.join("unsaved").exists());
    let occupied = files.0.join("take");
    fs::write(&occupied, b"preserve").unwrap();
    assert!(recording_space(&occupied).is_err());
    assert!(recording_space(&occupied.join("child")).is_err());
    assert_eq!(fs::read(&occupied).unwrap(), b"preserve");
    #[cfg(unix)]
    {
        let link = files.0.join("missing");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(recording_space(&link.join("child")).is_err());
    }
}
