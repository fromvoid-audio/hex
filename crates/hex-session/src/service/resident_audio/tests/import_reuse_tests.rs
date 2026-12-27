//! The resident-publication import path reuses an unchanged resident file
//! without decoding it and decodes a changed file as a new asset.
use super::*;
use crate::service::import_reuse_tests::DecodeCount;
use crate::service::service_tests::{TestDir, wav_mono};
use std::fs;

fn import_service() -> Service {
    let retained = hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES * 2;
    Service::with_audio_sink_and_native_reservation(
        16,
        8_000_000,
        None,
        fixture_sink(),
        crate::ResidentNativeReservation {
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: 512,
                handle_rows: 64,
                root_rows: 64,
                max_retained_bytes: retained,
                max_construction_peak_bytes: retained
                    + hex_engine::MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            },
            max_scan_frames: 1024,
        },
    )
    .unwrap()
}

#[test]
fn resident_publication_reuses_an_unchanged_file_and_decodes_a_changed_one() {
    let directory = TestDir::new();
    let path = directory.0.join("hit.wav");
    let decodes = DecodeCount::new(&path);
    fs::write(&path, wav_mono(&[2_000, -2_000, 4_000])).unwrap();
    let service = import_service();
    let run = |request| {
        service.submit(request).unwrap();
        let event = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let _ = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let imported = run(Request::Import(path.clone()));
    let track = imported.state.project.tracks()[0].id();
    assert_eq!(decodes.get(), 1);

    let reused = run(Request::ImportToTrack {
        path: path.clone(),
        track,
        start: 10,
    });
    assert_eq!(reused.state.project.assets().count(), 1);
    assert_eq!(decodes.get(), 1);
    assert_eq!(reused.state.project.track(track).unwrap().clips().len(), 2);
    let undone = run(Request::Undo);
    // Undo keeps the id allocator's high-water mark, so compare content.
    assert_eq!(
        undone.state.project.tracks(),
        imported.state.project.tracks()
    );
    assert!(
        undone
            .state
            .project
            .assets()
            .eq(imported.state.project.assets())
    );

    fs::write(&path, wav_mono(&[1_000; 5])).unwrap();
    let decoded = run(Request::Import(path));
    assert_eq!(decodes.get(), 2);
    let frames = decoded
        .state
        .project
        .assets()
        .map(|asset| asset.source_frames())
        .collect::<Vec<_>>();
    assert_eq!(frames, [3, 5]);
}

#[test]
fn resident_publication_captures_new_track_gain_and_reuses_media() {
    let directory = TestDir::new();
    let path = directory.0.join("gain.wav");
    let decodes = DecodeCount::new(&path);
    fs::write(&path, wav_mono(&[2000, -2000, 4000])).unwrap();
    let service = import_service();
    let _ = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let submit = |gain| {
        service
            .submit(Request::ImportToNewTrackWithGain {
                path: path.clone(),
                before_track: None,
                start: 0,
                gain,
            })
            .unwrap();
        let event = service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap();
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    let first = submit(0.25);
    assert_eq!(first.state.project.tracks()[0].gain(), 0.25);
    assert_eq!(decodes.get(), 1);
    let second = submit(0.5);
    assert_eq!(second.state.project.tracks()[1].gain(), 0.5);
    assert_eq!(second.state.project.assets().count(), 1);
    assert_eq!(decodes.get(), 1);
    service.submit(Request::Undo).unwrap();
    let undone = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert_eq!(undone.state.project.tracks(), first.state.project.tracks());
}

#[test]
fn resident_replacement_reuses_the_original_after_importing_a_new_file() {
    use crate::service::service_tests::next_event;
    let service = import_service();
    next_event(&service);
    let dir = TestDir::new();
    let first = dir.0.join("original.wav");
    let other = dir.0.join("alternate.wav");
    fs::write(&first, wav_mono(&[500; 64])).unwrap();
    fs::write(&other, wav_mono(&[-200; 128])).unwrap();
    let decodes = DecodeCount::new(&first);
    let run = |request| {
        service.submit(request).unwrap();
        let event = next_event(&service);
        assert!(event.error.is_none(), "{:?}", event.error);
        event.state
    };
    let initial = run(Request::Import(first.clone()));
    let source = &initial.project.tracks()[0].clips()[0];
    let choice = |revision, expected_asset, path| Request::ReplaceClipSampleFile {
        project_generation: 0,
        revision,
        clip: source.id(),
        event: None,
        expected_asset,
        path,
    };
    let changed = run(choice(initial.revision, source.asset(), other));
    let asset = changed.project.clip(source.id()).unwrap().asset();
    assert_ne!(asset, source.asset());
    let restored = run(choice(changed.revision, asset, first));
    assert_eq!(restored.project.clip(source.id()).unwrap(), source);
    assert_eq!(restored.project.assets().count(), 2);
    assert_eq!(decodes.get(), 1);
}

#[test]
fn normalize_publishes_to_the_resident_sink_once_and_preserves_history() {
    let dir = TestDir::new();
    let path = dir.0.join("quiet.wav");
    let bytes = wav_mono(&[1, -2, 3, -4]);
    fs::write(&path, &bytes).unwrap();
    fs::write(dir.0.join(".hex-project"), []).unwrap();
    let service = import_service();
    let next = || {
        service
            .events
            .recv_timeout(crate::test_wait::HANG_BOUND)
            .unwrap()
    };
    let run = |request| {
        service.submit(request).unwrap();
        let event = next();
        assert!(event.error.is_none(), "{:?}", event.error);
        event
    };
    next();
    run(Request::Import(path.clone()));
    let file = dir.0.join("quiet.hex");
    let original = run(Request::SaveNew(file));
    let before = &original.state.project.tracks()[0].clips()[0];
    let request = || Request::NormalizeAudio {
        project_generation: 0,
        revision: original.state.revision,
        targets: vec![hex_project::NormalizeTarget {
            clip: before.id(),
            event: None,
        }],
    };
    let rendered = run(request());
    assert_eq!(rendered.state.revision, original.state.revision + 1);
    let clip = rendered.state.project.clip(before.id()).unwrap();
    assert_ne!(clip.asset(), before.asset());
    assert_eq!(clip.gain().millidb(), 0);
    let output = rendered.state.project.asset(clip.asset()).unwrap().path();
    assert!(output.starts_with(dir.0.canonicalize().unwrap()));
    let sample =
        hex_media::decode_wav_file(output, hex_media::Limits::new(1_000_000, 256)).unwrap();
    assert_eq!(
        sample.audio().frames(),
        &[[0.25; 2], [-0.5; 2], [0.75; 2], [-1.; 2]]
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    service.submit(request()).unwrap();
    let stale = next();
    assert!(stale.error.unwrap().contains("project changed"));
    assert_eq!(stale.state.revision, rendered.state.revision);
    assert_eq!(
        run(Request::Undo).state.project.clip(before.id()),
        Some(before)
    );
    assert_eq!(
        run(Request::Redo).state.project.clip(before.id()),
        Some(clip)
    );
}
