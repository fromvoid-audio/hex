use super::super::{Event, Request, Service};
use hex_export::ExportControl;
use hex_project::{BounceAdoption, BounceTarget, ClipId};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "hex-project-folder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cancelled_folder_save_reports_the_retained_staging_path() {
    use std::sync::{Arc, atomic::AtomicBool};
    let files = Files::new();
    let parent = files.0.join("Mixed Case");
    fs::create_dir(&parent).unwrap();
    let cancellation = super::RequestCancellation::new(
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicU64::new(0)),
        0,
    );
    let error = super::save_as(
        parent.join("Song.hex"),
        false,
        false,
        Arc::new(hex_project::Project::new(48_000).unwrap()),
        None,
        None,
        &cancellation,
    )
    .err()
    .expect("cancelled save");
    let entries: Vec<_> = fs::read_dir(&parent)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let [stage] = entries.as_slice() else {
        panic!("one retained staging folder")
    };
    let message = hex_storage::text::plain(&hex_storage::text::lowercase_outside_verbatim(&error));
    assert!(message.contains(&stage.to_string_lossy().to_string()));
    assert!(message.contains("staging path"));
    assert!(stage.join(".hex-project").is_file());
    assert!(!parent.join("Song").exists());
}

fn next(service: &Service) -> Event {
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap()
}

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = std::iter::from_fn(|| Some(next(service)))
        .find(|event| event.request_complete)
        .unwrap();
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

fn save_as(service: &Service, path: &Path) -> Event {
    run(
        service,
        Request::SaveProjectAs {
            include_bpm: false,
            path: path.to_path_buf(),
            extension_added: false,
        },
    )
}

#[test]
fn saved_project_keeps_export_copies_and_only_main_updates_the_preview() {
    use super::super::service_tests::{next_export_event, wav_mono};
    use hex_export::{ExportFormat, ExportSignal, Publication, Stem};
    let files = Files::new();
    let source = files.0.join("tone.wav");
    fs::write(&source, wav_mono(&[16000, -8000, 4000, 0])).unwrap();
    let service = Service::new(48000, 16, 64).unwrap();
    next(&service);
    let track = run(&service, Request::Import(source))
        .state
        .project
        .tracks()[0]
        .id();
    let id = hex_engine::OutputCaptureId::Track(track);
    let saved = save_as(&service, &files.0.join("Song.hex"));
    let root = saved
        .state
        .document_path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap();
    let exports = root.join("exports");
    let export = |path: &Path, signal, format, control| {
        let publication = Publication::confirmed_save(path).unwrap();
        run(
            &service,
            Request::ExportRange {
                path: path.to_owned(),
                start: 0,
                frames: Some(4),
                signal,
                control,
                format,
                publication,
                options: Default::default(),
            },
        );
        next_export_event(&service).result
    };
    let mix = files.0.join("mix.wav");
    export(
        &mix,
        ExportSignal::Main,
        ExportFormat::Pcm16,
        ExportControl::default(),
    )
    .unwrap();
    let original = fs::read(&mix).unwrap();
    assert_eq!(
        fs::read(exports.join("mix.wav")).expect("project mix copy"),
        original
    );
    let preview = || super::super::latest_project_mix(root).unwrap().unwrap();
    assert_eq!(preview(), exports.join("mix.wav"));
    let track = files.0.join("part.wav");
    export(
        &track,
        ExportSignal::CapturedMix(vec![id]),
        ExportFormat::Pcm24,
        ExportControl::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(exports.join("part.wav")).unwrap(),
        fs::read(&track).unwrap()
    );
    let stems = files.0.join("stems");
    export(
        &stems,
        ExportSignal::Stems(vec![Stem {
            id,
            name: "part".into(),
        }]),
        ExportFormat::Flac16,
        ExportControl::default(),
    )
    .unwrap();
    let name = fs::read_dir(&stems)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    assert_eq!(
        fs::read(exports.join("stems").join(&name)).unwrap(),
        fs::read(stems.join(name)).unwrap()
    );
    let cancelled = ExportControl::default();
    cancelled.cancel();
    assert!(
        export(
            &files.0.join("cancel.wav"),
            ExportSignal::Main,
            ExportFormat::Pcm16,
            cancelled
        )
        .is_err()
    );
    assert!(!exports.join("cancel.wav").exists());
    assert_eq!(preview(), exports.join("mix.wav"));
    export(
        &mix,
        ExportSignal::Main,
        ExportFormat::Pcm24,
        ExportControl::default(),
    )
    .unwrap();
    assert_eq!(fs::read(exports.join("mix.wav")).unwrap(), original);
    assert_ne!(preview(), exports.join("mix.wav"));
    assert_eq!(fs::read(preview()).unwrap(), fs::read(&mix).unwrap());
    let direct = exports.join("direct.flac");
    export(
        &direct,
        ExportSignal::Main,
        ExportFormat::Flac24,
        ExportControl::default(),
    )
    .unwrap();
    assert_eq!(preview(), direct);
    assert!(!exports.join("direct (2).flac").exists());
    let prior = fs::read(&direct).unwrap();
    let overwrite = export(
        &direct,
        ExportSignal::CapturedMix(vec![id]),
        ExportFormat::Flac24,
        ExportControl::default(),
    );
    assert!(overwrite.unwrap_err().message().contains("project preview"));
    assert_eq!(fs::read(preview()).unwrap(), prior);
}

#[test]
fn saved_project_keeps_published_export_when_local_copy_fails() {
    let files = Files::new();
    let source = files.0.join("tone.wav");
    fs::write(&source, super::super::service_tests::wav_mono(&[1000; 64])).unwrap();
    let service = Service::new(48000, 16, 128).unwrap();
    next(&service);
    run(&service, Request::Import(source));
    save_as(&service, &files.0.join("Song.hex"));
    let collision = files.0.join("Song/exports");
    fs::write(&collision, b"preserve").unwrap();
    let output = files.0.join("mix.wav");
    run(&service, Request::Export(output.clone()));
    let failure = super::super::service_tests::next_export_event(&service)
        .result
        .unwrap_err();
    assert_eq!(failure.published_report().unwrap().path, output);
    assert!(failure.message().contains("project export copy"));
    assert!(fs::metadata(&output).unwrap().len() > 44);
    assert_eq!(fs::read(collision).unwrap(), b"preserve");
}

fn bounce(service: &Service, clip: ClipId, revision: u64) -> Event {
    run(
        service,
        Request::BounceArrangement {
            project_generation: 0,
            revision,
            target: BounceTarget::Clips(vec![clip]),
            in_place: false,
            adoption: BounceAdoption::NewTracks,
            control: ExportControl::default(),
        },
    )
}

#[test]
fn collect_samples_keeps_same_named_sources_portable_across_saves() {
    let files = Files::new();
    let service = Service::with_recovery(
        48000,
        16,
        2_000_000,
        files.0.join("app/recovery/test.hex-journal"),
    )
    .unwrap();
    assert!(next(&service).error.is_none());
    let mut originals = Vec::new();
    for (folder, sample) in [("one", 8192), ("two", 4096)] {
        let dir = files.0.join(folder);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("kick.wav");
        let bytes = super::super::service_tests::wav_mono(&[sample; 64]);
        fs::write(&path, &bytes).unwrap();
        run(&service, Request::Import(path.clone()));
        originals.push((path, bytes));
    }
    let previous = save_as(&service, &files.0.join("Song.hex"))
        .state
        .document_path
        .clone()
        .unwrap();
    let prior = fs::read(&previous).unwrap();
    let root = previous.parent().unwrap();
    let missing = &originals[1].0;
    fs::remove_file(missing).unwrap();
    service
        .submit(Request::CollectSamples(Default::default()))
        .unwrap();
    let failed = next(&service);
    assert!(failed.error.is_some());
    assert_eq!(
        failed.state.document_path.as_deref(),
        Some(previous.as_path())
    );
    assert_eq!(fs::read(&previous).unwrap(), prior);
    assert!(!root.join("Song_b1.hex").exists());
    fs::write(missing, &originals[1].1).unwrap();
    let collected = run(&service, Request::CollectSamples(Default::default()))
        .state
        .document_path
        .clone()
        .unwrap();
    assert_ne!(previous, collected);
    assert_eq!(fs::read(&previous).unwrap(), prior);
    let image = hex_storage::load(&collected).unwrap();
    assert_eq!(image.assets().count(), 2);
    for (asset, (original, bytes)) in image.assets().zip(&originals) {
        assert!(asset.path().starts_with("samples"));
        assert_eq!(&fs::read(root.join(asset.path())).unwrap(), bytes);
        assert_eq!(&fs::read(original).unwrap(), bytes);
        fs::remove_file(original).unwrap();
    }
    run(&service, Request::SaveCurrent);
    let again = run(&service, Request::CollectSamples(Default::default()))
        .state
        .document_path
        .clone()
        .unwrap();
    assert_eq!(hex_storage::load(&again).unwrap(), image);
    let moved = files.0.join("Moved");
    fs::rename(root, &moved).unwrap();
    let reopened = run(
        &service,
        Request::Open(moved.join(again.file_name().unwrap())),
    );
    assert!(
        reopened
            .state
            .project
            .assets()
            .all(|asset| !reopened.state.project.asset_offline(asset.id()))
    );
}

#[test]
fn desktop_save_collects_before_and_after_bounces_and_reopens_a_moved_folder() {
    let files = Files::new();
    let service = Service::with_recovery(
        48_000,
        16,
        2_000_000,
        files.0.join("app/recovery/test.hex-journal"),
    )
    .unwrap();
    assert!(next(&service).error.is_none());
    let external = files.0.join("Library Sample.wav");
    let wav = super::super::service_tests::wav_mono(&[8192; 64]);
    fs::write(&external, &wav).unwrap();
    let imported = run(&service, Request::Import(external.clone()));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    let bounced = bounce(&service, clip, imported.state.revision);
    let original = bounced.state.project.assets().last().unwrap().path();
    assert_eq!(
        original.parent(),
        Some(files.0.join("app/media/bounces").as_path())
    );
    let original_bytes = fs::read(original).unwrap();

    let root = files.0.join("Song");
    let saved = root.join("Song.hex");
    let first = save_as(&service, &files.0.join("Song.hex"));
    assert_eq!(first.state.document_path.as_deref(), Some(saved.as_path()));
    assert!(root.join("samples").is_dir());
    assert!(!files.0.join("Song.hex").exists());
    assert_eq!(first.state.project, bounced.state.project);
    let on_disk = hex_storage::load(&saved).unwrap();
    for (asset, source) in on_disk.assets().zip([external.as_path(), original]) {
        assert_eq!(
            asset.source_fingerprint(),
            Some(hex_media::source_file_fingerprint(source, u64::MAX, || false).unwrap())
        );
    }
    let samples: Vec<_> = on_disk.assets().map(|asset| asset.path()).collect();
    assert_eq!(samples[0], external);
    assert_eq!(
        samples[1].parent(),
        Some(std::path::Path::new("samples/bounces"))
    );
    assert_eq!(fs::read(root.join(samples[1])).unwrap(), original_bytes);

    let collected = root.join(samples[1]);
    let refuse = |collected: &std::path::Path| {
        service
            .submit(Request::ExportRange {
                publication: hex_export::Publication::confirmed_save(collected).unwrap(),
                path: collected.to_owned(),
                start: 0,
                frames: Some(10),
                signal: hex_export::ExportSignal::Main,
                control: ExportControl::default(),
                format: hex_export::ExportFormat::Pcm16,
                options: hex_export::ExportOptions::default(),
            })
            .unwrap();
        next(&service);
        let refused = super::super::service_tests::next_export_event(&service);
        assert!(
            refused
                .result
                .unwrap_err()
                .message()
                .contains("saved project media")
        );
    };
    refuse(&collected);
    assert_eq!(fs::read(&collected).unwrap(), original_bytes);
    fs::remove_file(&collected).unwrap();
    refuse(&collected);
    assert!(!collected.exists());
    fs::write(&collected, &original_bytes).unwrap();

    // A newer on-disk project may name media absent from the live snapshot.
    let other = root.join("external-edit.wav");
    fs::write(&other, &wav).unwrap();
    let saved_bytes = fs::read(&saved).unwrap();
    let mut changed = hex_project::Editor::new(on_disk.clone(), 4).unwrap();
    changed
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::ImportAudioTrack {
                name: "external".into(),
                path: other.clone(),
                sample_rate: 48_000,
                frames: 64,
            },
        ))
        .unwrap();
    fs::write(&saved, hex_storage::encode(changed.project()).unwrap()).unwrap();
    refuse(&other);
    assert_eq!(fs::read(&other).unwrap(), wav);
    fs::write(&saved, saved_bytes).unwrap();

    let bounced_again = bounce(&service, clip, first.state.revision);
    let new_source = bounced_again.state.project.assets().last().unwrap().path();
    assert_eq!(
        new_source.parent(),
        Some(root.join("samples/bounces").as_path())
    );
    let recorded = super::sample_take_root(Some(&saved)).unwrap();
    assert_eq!(recorded, root.join("samples/recorded"));
    let take = recorded.join("take.wav");
    fs::write(&take, &wav).unwrap();
    run(&service, Request::Import(take));
    let current = run(&service, Request::SaveCurrent);
    assert_eq!(
        current.state.document_path.as_deref(),
        Some(saved.as_path())
    );
    let version = root.join("Song v2.hex");
    let updated = save_as(&service, &version);
    assert_eq!(
        updated.state.document_path.as_deref(),
        Some(version.as_path())
    );
    assert!(!root.join("Song v2").exists());
    save_as(&service, &saved);
    let moved = files.0.join("Moved Song");
    drop(service);
    fs::rename(&root, &moved).unwrap();
    fs::remove_file(original).unwrap();
    let service = Service::new(48_000, 16, 2_000_000).unwrap();
    assert!(next(&service).error.is_none());
    let opened = run(&service, Request::Open(moved.join("Song v2.hex")));
    assert_eq!(opened.state.project.assets().count(), 4);
    assert_eq!(opened.state.project.tracks().len(), 4);
    for asset in opened.state.project.assets().skip(1).take(2) {
        assert!(asset.path().starts_with("samples/bounces"));
        assert!(moved.join(asset.path()).is_file());
    }
    assert_eq!(
        fs::read(moved.join("samples/recorded/take.wav")).unwrap(),
        wav
    );
    let old_set = files.0.join("Existing.hex");
    run(&service, Request::SaveNew(old_set.clone()));
    assert!(old_set.is_file());
    assert!(!files.0.join("Existing").exists());
}

#[test]
fn save_as_after_renaming_an_open_project_keeps_local_media_on_repeated_saves() {
    let files = Files::new();
    let service = Service::with_recovery(
        48_000,
        16,
        2_000_000,
        files.0.join("app/recovery/test.hex-journal"),
    )
    .unwrap();
    assert!(next(&service).error.is_none());
    let external = files.0.join("Library Sample.wav");
    let wav = super::super::service_tests::wav_mono(&[8192; 64]);
    fs::write(&external, &wav).unwrap();
    let imported = run(&service, Request::Import(external.clone()));
    let root = files.0.join("Song");
    let saved = root.join("Song.hex");
    let first = save_as(&service, &files.0.join("Song.hex"));
    let clip = imported.state.project.tracks()[0].clips()[0].id();
    bounce(&service, clip, first.state.revision);
    run(&service, Request::SaveCurrent);

    run(&service, Request::Open(saved));
    let take = root.join("samples/bounces/Another Take.wav");
    fs::write(&take, &wav).unwrap();
    let added = run(&service, Request::Import(take));
    assert_eq!(added.state.project.assets().count(), 3);
    let renamed_root = files.0.join("Renamed Song");
    fs::rename(&root, &renamed_root).unwrap();
    fs::rename(
        renamed_root.join("Song.hex"),
        renamed_root.join("Finder Rename.hex"),
    )
    .unwrap();
    let renamed = renamed_root.join("Saved Rename.hex");
    save_as(&service, &renamed);
    for pass in 0..2 {
        let project = hex_storage::load(&renamed).unwrap();
        let paths: Vec<_> = project.assets().map(|asset| asset.path()).collect();
        assert_eq!(paths[0], external);
        for path in &paths[1..] {
            assert!(path.starts_with("samples/bounces"), "{path:?}");
            assert!(renamed_root.join(path).is_file(), "{path:?}");
        }
        if pass == 0 {
            run(&service, Request::SaveCurrent);
        }
    }
    let final_open = run(&service, Request::Open(renamed));
    assert_eq!(final_open.state.project.assets().count(), 3);
    assert_eq!(final_open.state.project.offline_assets().count(), 0);
}

#[test]
fn extension_added_collision_refuses_in_worker_and_preserves_verbatim_filename() {
    let files = Files::new();
    let target = files.0.join("MySong.hex");
    let existing = hex_project::Project::new(48_000).unwrap();
    hex_storage::save_new(&target, &existing).unwrap();
    let original_bytes = fs::read(&target).unwrap();

    let service = Service::new(48_000, 16, 2_000_000).unwrap();
    assert!(next(&service).error.is_none());

    // Simulate OS Save dialog returning `MySong` without extension so UI appended `.hex`.
    service
        .submit(Request::SaveProjectAs {
            include_bpm: false,
            path: target.clone(),
            extension_added: true,
        })
        .unwrap();
    let refused = next(&service);
    assert!(refused.save_complete);
    let raw_error = refused
        .error
        .as_deref()
        .expect("collision error when extension_added is true");
    let rendered =
        hex_storage::text::plain(&hex_storage::text::lowercase_outside_verbatim(raw_error));
    assert_eq!(
        rendered,
        "MySong.hex already exists · choose it by name to replace it"
    );
    assert_eq!(
        fs::read(&target).unwrap(),
        original_bytes,
        "refused save-as must not modify existing target bytes"
    );

    // Explicit replacement (`extension_added: false`) replaces the confirmed target cleanly.
    let replaced = save_as(&service, &target);
    assert_eq!(
        replaced.state.document_path.as_deref(),
        Some(target.as_path())
    );
}

#[test]
fn sample_classification_rechecks_markers_for_each_save_image() {
    let files = Files::new();
    let nested = files.0.join("samples/nested");
    fs::create_dir_all(&nested).unwrap();
    let media = nested.join("samples/take.wav");
    let classify = || super::GeneratedRoots::new(None).relative(&media);
    assert_eq!(classify().unwrap(), None);
    fs::write(files.0.join(".hex-project"), []).unwrap();
    assert_eq!(
        classify().unwrap(),
        Some(PathBuf::from("nested/samples/take.wav"))
    );
    let marker = nested.join(".hex-project");
    fs::write(&marker, []).unwrap();
    let mut roots = super::GeneratedRoots::new(None);
    for i in 0..32 {
        let name = format!("take-{i}.wav");
        assert_eq!(
            roots.relative(&media.with_file_name(&name)).unwrap(),
            Some(name.into())
        );
    }
    assert_eq!(roots.markers.len(), 1);
    fs::write(marker, b"invalid").unwrap();
    assert!(classify().is_err());
}

#[cfg(unix)]
#[test]
fn generated_roots_relative_collects_symlinked_take_paths() {
    use std::os::unix::fs::symlink;

    let files = Files::new();
    let real_app = files.0.join("real-support");
    let takes = real_app.join("sample-takes/take-01");
    fs::create_dir_all(&takes).unwrap();
    let real_wav = takes.join("take.wav");
    fs::write(&real_wav, b"wav").unwrap();

    let linked_app = files.0.join("link-support");
    symlink(&real_app, &linked_app).unwrap();
    let symlinked_wav = linked_app.join("sample-takes/take-01/take.wav");

    let mut roots = super::GeneratedRoots {
        markers: Default::default(),
        bounce: None,
        default_bounce: None,
        clips: None,
        default_clips: None,
        takes: Some(real_app.join("sample-takes").canonicalize().unwrap()),
    };
    assert_eq!(
        roots.relative(&symlinked_wav).unwrap(),
        Some(PathBuf::from("recorded/take-01/take.wav"))
    );
}

#[test]
fn slow_optional_media_read_does_not_hold_save_or_cancel_publication() {
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::Duration,
    };
    let files = Files::new();
    let source = files.0.join("long.wav");
    fs::write(&source, b"external audio").unwrap();
    let request = super::RequestCancellation::new(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        0,
    );
    let mut budget = super::FingerprintBudget::new(&request);
    let (sender, stalled) = std::sync::mpsc::sync_channel(1);
    budget.worker = Some(sender);
    budget.deadline = std::time::Instant::now() + Duration::from_millis(20);
    assert_eq!(budget.for_file(&source), None);
    let late = stalled.try_recv().unwrap();
    assert!(late.cancellation.is_cancelled());
    assert!(late.reply.send((0, None)).is_err());
    assert!(!request.is_cancelled());
    assert!(budget.for_file(&source.with_extension("other")).is_none());
    assert!(stalled.try_recv().is_err());
}

#[test]
fn stalled_media_lookup_releases_save_before_a_late_result_and_allows_retry() {
    use std::{
        sync::{Arc, mpsc},
        time::Duration,
    };
    let files = Files::new();
    let service = Service::new(48_000, 16, 2_000_000).unwrap();
    assert!(next(&service).error.is_none());
    let source = files.0.join("stem.wav");
    fs::write(&source, super::super::service_tests::wav_mono(&[8192; 64])).unwrap();
    let imported = run(&service, Request::Import(source.clone()));
    let pending = Arc::clone(&imported.state.project);
    let (release, stalled) = mpsc::sync_channel(1);
    let (finished, late) = mpsc::sync_channel(1);
    let result = super::Image::prepare_media(Duration::from_millis(20), move |deadline| {
        let _ = stalled.recv_timeout(crate::test_wait::HANG_BOUND);
        let image =
            super::Image::resolve_media(pending, None, Default::default(), None, None, deadline);
        let _ = finished.send(());
        image
    });
    assert!(matches!(result, Err(reason) if reason.contains("timed out")));
    let saved = save_as(&service, &files.0.join("retry.hex"));
    release.send(()).unwrap();
    late.recv_timeout(crate::test_wait::HANG_BOUND).unwrap();
    let reopened = hex_storage::load(saved.state.document_path.as_ref().unwrap()).unwrap();
    assert_eq!(reopened.assets().next().unwrap().path(), source);
    assert_eq!(reopened.tracks(), imported.state.project.tracks());
}

#[test]
fn numbered_save_rebinds_preserves_history_and_advances_past_newer_siblings() {
    let files = Files::new();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let root = files.0.join("Mix.v2");
    let first = root.join("Mix.v2_b1.hex");
    let saved = run(
        &service,
        Request::SaveVersion(crate::service::BuildTarget {
            chosen: Some(files.0.join("Mix.v2.hex")),
            ..Default::default()
        }),
    );
    assert_eq!(saved.state.document_path.as_ref(), Some(&first));
    let bytes = fs::read(&first).unwrap();
    let start = hex_storage::project_name::build_start(&first);
    run(
        &service,
        Request::Edit(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "take".into(),
            },
        )),
    );
    let second = run(&service, Request::SaveVersion(Default::default()));
    assert_eq!(second.state.document_path.as_ref(), Some(&first));
    assert!(second.state.can_undo && !second.state.unsaved);
    assert_ne!(fs::read(&first).unwrap(), bytes);
    assert!(!root.join("Mix.v2_b2.hex").exists());
    assert_eq!(
        run(&service, Request::Open(first.clone())).state.project,
        second.state.project
    );
    assert_eq!(hex_storage::project_name::build_start(&first), start);
    #[cfg(target_os = "macos")]
    assert!(start.is_some(), "local macOS build stamp was lost");
    if let Some(start) = start {
        let reopened = run(&service, Request::SaveVersion(Default::default()));
        assert_eq!(reopened.state.document_path.as_ref(), Some(&first));
        hex_storage::project_name::record_build_start(
            &first,
            start - std::time::Duration::from_secs(7200),
        );
        run(&service, Request::Open(first.clone()));
        let advanced = run(&service, Request::SaveVersion(Default::default()));
        assert_eq!(
            advanced.state.document_path,
            Some(root.join("Mix.v2_b2.hex"))
        );
        run(&service, Request::Open(first.clone()));
    }
    let bytes = fs::read(&first).unwrap();
    fs::write(root.join("Mix.v2_b10.hex"), b"reserved").unwrap();
    fs::write(root.join("Mix.v2_b99.wav"), b"unrelated").unwrap();
    let latest = run(&service, Request::SaveVersion(Default::default()));
    assert_eq!(
        latest.state.document_path.as_ref(),
        Some(&root.join("Mix.v2_b11.hex"))
    );
    assert_eq!(fs::read(root.join("Mix.v2_b10.hex")).unwrap(), b"reserved");
    fs::write(root.join("Mix.v2_b18446744073709551615.hex"), b"limit").unwrap();
    service
        .submit(Request::SaveVersion(Default::default()))
        .unwrap();
    let refused = next(&service);
    assert!(refused.error.is_some());
    assert_eq!(refused.state.document_path, latest.state.document_path);
    assert_eq!(fs::read(first).unwrap(), bytes);
}

#[test]
fn only_the_latest_build_is_reused_until_the_one_hour_boundary() {
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::{Duration, SystemTime},
    };
    let files = Files::new();
    let path = files.0.join("Take_b3.hex");
    let project = hex_project::Project::new(48_000).unwrap();
    let token = hex_storage::save_new_with_token(&path, &project).unwrap();
    let mut handle = super::DocumentHandle::bound(path, token, &project);
    let start = SystemTime::now();
    handle.build_start = Some(start);
    let cancel = super::RequestCancellation::new(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        0,
    );
    let reuse = |seconds| {
        super::reuse_build(&handle, start + Duration::from_secs(seconds), &cancel).unwrap()
    };
    assert!(reuse(3599));
    assert!(!reuse(3600));
    assert!(!reuse(7200));
    fs::write(files.0.join("Take_b4.hex"), b"reserved").unwrap();
    assert!(!reuse(1));
}

#[test]
fn save_as_with_a_manual_build_number_starts_a_fresh_hour() {
    let files = Files::new();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let initial = run(
        &service,
        Request::SaveVersion(crate::service::BuildTarget {
            chosen: Some(files.0.join("Song.hex")),
            ..Default::default()
        }),
    );
    let first = initial.state.document_path.as_ref().unwrap();
    let original = fs::read(first).unwrap();
    let manual = first.with_file_name("Song_b42.hex");
    save_as(&service, &manual);
    let saved = run(&service, Request::SaveVersion(Default::default()));
    assert_eq!(saved.state.document_path.as_ref(), Some(&manual));
    assert_eq!(fs::read(first).unwrap(), original);
    assert!(!first.with_file_name("Song_b43.hex").exists());

    // A confirmed overwrite must replace an expired timestamp as well.
    #[cfg(target_os = "macos")]
    {
        run(&service, Request::Open(first.clone()));
        hex_storage::project_name::record_build_start(&manual, std::time::UNIX_EPOCH);
        save_as(&service, &manual);
        run(&service, Request::Open(manual.clone()));
        let reopened = run(&service, Request::SaveVersion(Default::default()));
        assert_eq!(reopened.state.document_path.as_ref(), Some(&manual));
    }
}

#[test]
fn tempo_builds_keep_the_folder_title_and_sequence_across_tempo_changes() {
    use crate::service::BuildTarget;
    let files = Files::new();
    let service = Service::new(48_000, 16, 8_000_000).unwrap();
    next(&service);
    let set_tempo = |micro_bpm| {
        run(
            &service,
            Request::Edit(
                hex_project::TrackCommand::SetTempoPoint {
                    beat: hex_project::BeatTime::ZERO,
                    tempo: hex_project::Tempo::new(micro_bpm).unwrap(),
                }
                .into(),
            ),
        );
    };
    set_tempo(138_500_000);
    let initial = BuildTarget {
        chosen: Some(files.0.join("Studio_54.hex")),
        include_bpm: true,
    };
    let root = files.0.join("Studio_54_138_5");
    let first = root.join("Studio_54_138_5_b1.hex");
    let target = BuildTarget {
        chosen: None,
        include_bpm: true,
    };
    assert_eq!(
        run(&service, Request::SaveVersion(initial))
            .state
            .document_path
            .as_ref(),
        Some(&first)
    );
    let marker = hex_storage::project_name::build_bpm(&first);
    let original = std::fs::read(&first).unwrap();
    service
        .submit(Request::SaveProjectAs {
            path: root.join("Studio_54_b1.hex"),
            extension_added: false,
            include_bpm: true,
        })
        .unwrap();
    assert!(next(&service).error.is_some());
    assert_eq!(std::fs::read(&first).unwrap(), original);
    set_tempo(140_000_000);
    assert_eq!(
        run(&service, Request::SaveVersion(target.clone()))
            .state
            .document_path
            .as_ref(),
        Some(&first)
    );
    let second = root.join("Studio_54_140_b2.hex");
    assert_eq!(
        run(&service, Request::CollectSamples(target.clone()))
            .state
            .document_path
            .as_ref(),
        Some(&second)
    );
    assert_eq!(hex_storage::project_name::build_bpm(&first), marker);
    let next_number = if marker.is_some() {
        run(&service, Request::Open(first.clone()));
        let third = run(&service, Request::SaveVersion(target));
        assert_eq!(
            third.state.document_path.as_ref(),
            Some(&root.join("Studio_54_140_b3.hex"))
        );
        4
    } else {
        3
    };
    assert!(first.is_file() && second.is_file());
    let plain = run(&service, Request::CollectSamples(BuildTarget::default()));
    assert_eq!(
        plain.state.document_path.as_ref(),
        Some(&root.join(format!("Studio_54_b{next_number}.hex")))
    );
}

#[cfg(unix)]
#[test]
fn repeated_saves_reuse_only_unchanged_source_fingerprints() {
    use std::sync::{Arc, atomic::AtomicBool};
    let files = Files::new();
    let path = files.0.join("take.wav");
    fs::write(&path, b"aaaa").unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    let request = super::RequestCancellation::new(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        0,
    );
    let mut cache = super::SaveFingerprints::new();
    let mut read = || {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        super::FingerprintRead {
            path: path.clone(),
            limit: 4,
            cancellation: request.clone(),
            reply,
        }
        .run(&mut cache);
        let (charged, digest) = result.recv().unwrap();
        let digest = digest.unwrap();
        assert_eq!(
            digest,
            hex_media::source_file_fingerprint(&path, 4, || false).unwrap()
        );
        charged
    };
    assert_eq!(read(), 4);
    assert_eq!(read(), 0, "an unchanged save should not read PCM again");
    let other = files.0.join("replacement.wav");
    fs::write(&other, b"bbbb").unwrap();
    fs::File::options()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::rename(&other, &path).unwrap();
    assert_eq!(read(), 4);
    fs::write(&path, b"cccc").unwrap();
    assert_eq!(read(), 4);
    assert_eq!(read(), 0);
}

#[test]
fn a_save_waits_for_a_busy_fingerprint_reader_within_its_deadline() {
    use std::{sync::mpsc, time::Duration};
    let files = Files::new();
    let source = files.0.join("kick.wav");
    fs::write(&source, b"aaaa").unwrap();
    let request = super::RequestCancellation::new(
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        std::sync::Arc::new(AtomicU64::new(0)),
        0,
    );
    // Another save already occupies the only queued slot.
    let (sender, jobs) = mpsc::sync_channel(1);
    let (reply, _other) = mpsc::sync_channel(1);
    let read = super::FingerprintRead {
        path: source.clone(),
        limit: 4,
        cancellation: request.clone(),
        reply,
    };
    assert!(sender.try_send(read).is_ok());
    let mut budget = super::FingerprintBudget::new(&request);
    budget.worker = Some(sender);
    budget.deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
    let reader = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        let mut cache = Default::default();
        for job in jobs.iter().take(2) {
            job.run(&mut cache);
        }
    });
    assert_eq!(
        budget.for_file(&source),
        Some(hex_media::source_file_fingerprint(&source, 4, || false).unwrap())
    );
    reader.join().unwrap();
}
