use super::*;
use crate::service::missing_media::{MediaUsage, missing_media_report, offline_media_report};
use crate::service::service_tests::{TestDir, wav_mono};
use crate::service::{Event, ProjectSource, Request, Service};
use hex_project::ReferenceSlot;
use std::collections::BTreeMap;

fn wav_mono_at_rate(rate: u32, samples: &[i16]) -> Vec<u8> {
    let data_bytes = u32::try_from(samples.len() * 2).unwrap();
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .expect("worker response")
}

#[test]
fn import_reference_track_undo_redo_and_asset_reuse() {
    let dir = TestDir::new();
    let ref_path = dir.0.join("Master_Ref.wav");
    let pcm: Vec<i16> = (0..4_410)
        .map(|i| ((i as f32 * 0.1).sin() * 16_000.0) as i16)
        .collect();
    std::fs::write(&ref_path, wav_mono_at_rate(44_100, &pcm)).unwrap();

    let service = Service::new(48_000, 32, 1_000_000).unwrap();
    let _ = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let imported = run(
        &service,
        Request::ImportReferenceTrack {
            path: ref_path.clone(),
        },
    );
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let reference = imported
        .state
        .project
        .reference_track()
        .expect("reference track set");
    assert_eq!(reference.name, "Master_Ref");
    let asset = imported
        .state
        .project
        .asset(reference.asset)
        .expect("reference asset registered");
    assert_eq!(asset.source_sample_rate(), 44_100);
    assert_eq!(asset.source_frames(), 4_410);
    assert_eq!(asset.conversion_version(), SINC_CONVERSION_V2);
    assert!(asset.source_fingerprint().is_some());
    assert_eq!(imported.state.project.assets().count(), 1);

    // Re-importing the exact same unchanged file reuses the existing asset.
    let reused = run(
        &service,
        Request::ImportReferenceTrack {
            path: ref_path.clone(),
        },
    );
    assert!(reused.error.is_none(), "{:?}", reused.error);
    assert_eq!(reused.state.project.assets().count(), 1);
    assert_eq!(
        reused.state.project.reference_track().unwrap().asset,
        asset.id()
    );

    // A reference uses its own player. Ordinary history must not reopen the
    // document just because there is no corresponding clip playback binding.
    let gain = run(
        &service,
        Request::Edit(Command::from(TrackCommand::SetReferenceGain {
            gain_millidb: -3000,
        })),
    );
    assert!(gain.error.is_none());
    for (request, expected) in [
        (Request::Undo, 0),
        (Request::Redo, -3000),
        (Request::Undo, 0),
    ] {
        let event = run(&service, request);
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(!event.project_replaced);
        assert_eq!(
            event.state.project.reference_track().unwrap().gain_millidb,
            expected
        );
    }

    // Undo removes the reference track cleanly; redo restores it.
    let undone = run(&service, Request::Undo);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert!(undone.state.project.reference_track().is_none());

    let redone = run(&service, Request::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert_eq!(
        redone.state.project.reference_track().unwrap().name,
        "Master_Ref"
    );

    // Missing/nonexistent file fails cleanly without disturbing existing reference track.
    let missing = run(
        &service,
        Request::ImportReferenceTrack {
            path: dir.0.join("does_not_exist.wav"),
        },
    );
    assert!(missing.error.is_some());
    assert_eq!(
        missing.state.project.reference_track().unwrap().name,
        "Master_Ref"
    );
}

#[test]
fn save_reopen_missing_media_and_relink_reference_track() {
    let dir = TestDir::new();
    let media_dir = dir.0.join("media");
    std::fs::create_dir_all(&media_dir).unwrap();
    let ref_path = media_dir.join("Album_Mix.wav");
    std::fs::write(&ref_path, wav_mono(&[0, 8_192, -8_192, 16_384, -16_384, 0])).unwrap();
    let project_path = dir.0.join("session.hex");

    let service = Service::new(48_000, 32, 1_000_000).unwrap();
    let _ = service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    let imported = run(
        &service,
        Request::ImportReferenceTrack {
            path: ref_path.clone(),
        },
    );
    assert!(imported.error.is_none(), "{:?}", imported.error);

    let slot_saved = run(
        &service,
        Request::Edit(Command::from(TrackCommand::SetReferenceSlot {
            index: 1,
            slot: Some(ReferenceSlot {
                start_frame: 1,
                end_frame: Some(5),
                loop_enabled: true,
                label: "chorus".into(),
            }),
        })),
    );
    assert!(slot_saved.error.is_none(), "{:?}", slot_saved.error);

    let saved = run(&service, Request::SaveNew(project_path.clone()));
    assert!(saved.error.is_none(), "{:?}", saved.error);

    // Reopen while file is present -> online and cue slot preserved.
    let reopened = run(&service, Request::Open(project_path.clone()));
    assert!(reopened.error.is_none(), "{:?}", reopened.error);
    let reopened_ref = reopened
        .state
        .project
        .reference_track()
        .expect("reference track restored");
    assert_eq!(reopened_ref.name, "Album_Mix");
    assert_eq!(
        reopened_ref.slots[1].as_ref().map(|s| s.label.as_str()),
        Some("chorus")
    );
    assert_eq!(reopened.state.project.offline_assets().count(), 0);

    // Move reference audio -> missing_media_report reports MediaUsage::ReferenceTrack.
    let moved_path = dir.0.join("relocated_album_mix.wav");
    std::fs::rename(&ref_path, &moved_path).unwrap();
    let report = missing_media_report(&ProjectSource::Saved(project_path.clone())).unwrap();
    assert_eq!(report.len(), 1);
    assert_eq!(
        report[0].usages,
        vec![MediaUsage::ReferenceTrack {
            name: "Album_Mix".into()
        }]
    );
    assert_eq!(report[0].usages[0].describe(), "Album_Mix · reference");

    // Reopen offline -> offline_media_report surfaces reference track -> RelinkMedia restores it.
    let offline_open = run(&service, Request::Open(project_path.clone()));
    assert!(offline_open.error.is_none(), "{:?}", offline_open.error);
    let offline_rows = offline_media_report(&offline_open.state.project, Some(&dir.0));
    assert_eq!(offline_rows.len(), 1);
    let missing_id = offline_rows[0].asset;
    assert!(offline_open.state.project.asset_offline(missing_id));

    let relinked = run(
        &service,
        Request::RelinkMedia(BTreeMap::from([(missing_id, moved_path.clone())])),
    );
    assert!(relinked.error.is_none(), "{:?}", relinked.error);
    assert!(!relinked.state.project.asset_offline(missing_id));
    assert_eq!(
        relinked
            .state
            .project
            .asset(missing_id)
            .unwrap()
            .path()
            .canonicalize()
            .unwrap(),
        moved_path.canonicalize().unwrap()
    );
}

#[test]
fn load_reference_audio_resamples_computes_peaks_and_honors_cancel() {
    let dir = TestDir::new();
    let path = dir.0.join("tone_44k1.wav");
    let pcm: Vec<i16> = (0..4_410)
        .map(|i| if i < 2_205 { 16_384 } else { -8_192 })
        .collect();
    std::fs::write(&path, wav_mono_at_rate(44_100, &pcm)).unwrap();

    // Cancelled flag stops promptly.
    let cancelled = AtomicBool::new(true);
    let err = load_reference_audio(&path, 48_000, &cancelled).unwrap_err();
    assert!(err.contains("cancelled"), "{err}");

    // The waveform and playback PCM share the resampled frame clock.
    let cancel = AtomicBool::new(false);
    let loaded = load_reference_audio(&path, 48_000, &cancel).unwrap();
    assert_eq!(loaded.sample_rate, 48_000);
    assert_eq!(loaded.audio.sample_rate(), 48_000);
    assert_eq!(loaded.total_frames, loaded.audio.frames().len() as u64);
    assert_eq!(loaded.total_frames, 4_800);
    assert_eq!(
        loaded.waveform.bins().len(),
        4_800,
        "short references retain sample detail"
    );
    let first = loaded.waveform.peaks_for_frames(1200, 1201).unwrap()[0];
    let second = loaded.waveform.peaks_for_frames(3600, 3601).unwrap()[0];
    assert!((first.max - 0.5).abs() < 0.05);
    assert!((second.min + 0.25).abs() < 0.05);
    assert_eq!(
        loaded.waveform.bounded_samples(2398..2402, 4).unwrap(),
        &loaded.audio.frames()[2398..2402]
    );
}

#[test]
fn reference_audio_lufs_measurement_ranges_and_gain_match_math() {
    let dir = TestDir::new();
    let rate = 48_000_u32;

    // Calibrated 1 kHz sine at amplitude 0.1 (~-20 dBFS -> ~-20.04 LUFS).
    let sine_path = dir.0.join("calibrated_1k.wav");
    let pcm: Vec<i16> = (0..rate as usize)
        .map(|i| {
            let s = (std::f64::consts::TAU * 1_000.0 * i as f64 / f64::from(rate)).sin() * 0.1;
            (s * f64::from(i16::MAX)).round() as i16
        })
        .collect();
    std::fs::write(&sine_path, wav_mono_at_rate(rate, &pcm)).unwrap();

    let loaded = load_reference_audio(&sine_path, rate, &AtomicBool::new(false)).unwrap();
    let lufs = loaded.integrated_lufs.expect("calibrated sine LUFS");
    assert!(
        (f64::from(lufs) - (-20.04)).abs() < 0.2,
        "expected ~-20.04 LUFS, got {lufs}"
    );

    // Silent WAV yields None.
    let silent_path = dir.0.join("silence.wav");
    std::fs::write(&silent_path, wav_mono_at_rate(rate, &vec![0_i16; 24_000])).unwrap();
    let silent = load_reference_audio(&silent_path, rate, &AtomicBool::new(false)).unwrap();
    assert_eq!(silent.integrated_lufs, None);

    // Sub-range measurement distinguishes loud chorus half from quiet intro half.
    let mut frames = Vec::with_capacity(rate as usize * 2);
    for i in 0..rate as usize {
        let s = (std::f64::consts::TAU * 1_000.0 * i as f64 / f64::from(rate)).sin() as f32 * 0.05;
        frames.push([s, s]);
    }
    for i in 0..rate as usize {
        let s = (std::f64::consts::TAU * 1_000.0 * i as f64 / f64::from(rate)).sin() as f32 * 0.5;
        frames.push([s, s]);
    }
    let audio = Audio::new(rate, frames).unwrap();
    let quiet_lufs = measure_reference_range_lufs(&audio, 0, u64::from(rate)).unwrap();
    let loud_lufs = measure_reference_range_lufs(&audio, u64::from(rate), 0).unwrap();
    assert!(
        ((loud_lufs - quiet_lufs) - 20.0).abs() < 0.3,
        "expected ~20 dB difference between 0.05 and 0.5 amplitude (quiet={quiet_lufs}, loud={loud_lufs})"
    );
    assert_eq!(measure_reference_range_lufs(&audio, 1000, 1000), None);
    assert_eq!(measure_reference_range_lufs(&audio, 2000, 1000), None);

    // Gain-match calculation: exact match, clamping at -24/+12 dB, and invalid guards.
    assert_eq!(compute_lufs_match_gain_millidb(-14.0, -8.5), Some(-5_500));
    assert_eq!(compute_lufs_match_gain_millidb(-10.0, -16.25), Some(6_250));
    assert_eq!(
        compute_lufs_match_gain_millidb(-36.0, -6.0),
        Some(REFERENCE_GAIN_MIN_MILLIDB)
    );
    assert_eq!(
        compute_lufs_match_gain_millidb(-4.0, -24.0),
        Some(REFERENCE_GAIN_MAX_MILLIDB)
    );
    assert_eq!(compute_lufs_match_gain_millidb(f32::NAN, -14.0), None);
    assert_eq!(compute_lufs_match_gain_millidb(-14.0, f32::INFINITY), None);
    assert_eq!(compute_lufs_match_gain_millidb(-75.0, -14.0), None);
    assert_eq!(compute_lufs_match_gain_millidb(-14.0, -75.0), None);
}

#[test]
fn reference_zoom_separates_adjacent_transients_inside_one_overview_bin() {
    let dir = TestDir::new();
    let path = dir.0.join("transients.wav");
    let mut pcm = vec![0; 2 * waveform::MAX_BINS];
    let start = waveform::MAX_BINS;
    pcm[start] = 16384;
    pcm[start + 1] = -8192;
    std::fs::write(&path, wav_mono_at_rate(48_000, &pcm)).unwrap();
    let loaded = load_reference_audio(&path, 48_000, &AtomicBool::new(false)).unwrap();
    let wave = loaded.waveform;
    let wide = wave.peaks_for_frames(0, pcm.len()).unwrap()[0];
    assert_eq!((wide.min, wide.max), (-0.25, 0.5));
    let detail = wave.bounded_samples(start..start + 2, 2).unwrap();
    assert_eq!(detail, &[[0.5; 2], [-0.25; 2]]);
}

#[test]
fn replacing_reference_keeps_soloed_duplicate_history_in_place() {
    let dir = TestDir::new();
    let service = Service::new(48_000, 32, 1_000_000).unwrap();
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap();
    for (name, sample) in [("first.wav", 400), ("second.wav", 800)] {
        let path = dir.0.join(name);
        std::fs::write(&path, wav_mono_at_rate(48_000, &[sample; 256])).unwrap();
        let event = run(&service, Request::ImportReferenceTrack { path });
        assert!(event.error.is_none(), "{:?}", event.error);
    }
    let edit = |command| {
        let event = run(&service, Request::Edit(command));
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(!event.project_replaced);
        event
    };
    let added = edit(Command::from(hex_project::MidiCommand::AddMidiTrack {
        name: "lead".into(),
    }));
    assert_eq!(added.state.project.assets().count(), 2);
    let track = added.state.project.tracks().last().unwrap().id();
    edit(Command::from(TrackCommand::ToggleSolo {
        track,
        exclusive: true,
    }));
    let duplicated = edit(Command::from(TrackCommand::DuplicateTracks {
        tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
        without_clips: false,
    }));
    let copy = duplicated.state.project.tracks().last().unwrap().id();
    assert_ne!(copy, track);
    for (request, present) in [(Request::Undo, false), (Request::Redo, true)] {
        let event = run(&service, request);
        assert!(event.error.is_none(), "{:?}", event.error);
        assert!(
            !event.project_replaced,
            "ordinary history reopened the document"
        );
        assert_eq!(event.state.project.track(copy).is_some(), present);
        assert!(event.state.project.track(track).unwrap().soloed());
    }
    for id in [track, copy] {
        let event = edit(Command::from(TrackCommand::ToggleSolo {
            track: id,
            exclusive: true,
        }));
        assert!(!event.state.project.track(id).unwrap().soloed());
    }
}
