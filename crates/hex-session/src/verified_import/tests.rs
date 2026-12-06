use super::*;

#[test]
fn verified_single_and_batch_new_tracks_use_sequential_track_n_names() {
    let dir = crate::test_temp::TempDir::new("verified-import-name");
    let a = dir.path().join("alpha.wav");
    let b = dir.path().join("beta.wav");
    let c = dir.path().join("gamma.wav");
    crate::write_mono_pcm16_wav(&a, 48_000, 16);
    crate::write_mono_pcm16_wav(&b, 48_000, 16);
    crate::write_mono_pcm16_wav(&c, 48_000, 16);

    let reservation = SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits {
            reader: hex_media::WavReaderLimits {
                max_file_bytes: 1 << 20,
                max_source_frames: 1 << 20,
                max_header_count: 32,
                max_window_frames: 4096,
            },
            max_manifest_bytes: 1024 * 1024,
        },
        max_retained_sources: 8,
        max_path_bytes: 1024 * 1024,
        max_manifest_bytes: 4 * 1024 * 1024,
    };
    let mut session = Session::new_with_audio_mode(
        48_000,
        8,
        8_000_000,
        DocumentAudioMode::VerifiedStreaming,
        Some(reservation),
    )
    .unwrap();

    let src_a = session.verify_import(a).unwrap();
    let (Created::Imported { track: t1, .. }, _) = session
        .import_verified_revision(
            src_a,
            VerifiedImportDestination::NewTrack {
                before: None,
                start: 0,
            },
            None,
        )
        .unwrap()
    else {
        panic!("expected verified single import");
    };
    assert_eq!(session.project().track(t1).unwrap().name(), "track 1");

    let src_b = session.verify_import(b).unwrap();
    let src_c = session
        .verify_import_with_pending(c, std::slice::from_ref(&src_b), || false)
        .unwrap();
    let expected = session.project().clone();
    let (created, _) = session
        .import_verified_batch_with(
            VerifiedBatchImport {
                sources: vec![src_b, src_c],
                destination: crate::import_batch::AudioBatchDestination::NewTracks {
                    before_track: None,
                    start: 0,
                },
                expected: &expected,
                previous: None,
                options: Default::default(),
            },
            || Ok(()),
            crate::import_batch::prepare_asset_free,
        )
        .unwrap();
    let Created::Imported { track: t2, .. } = created[0] else {
        panic!("expected second verified track");
    };
    let Created::Imported { track: t3, .. } = created[1] else {
        panic!("expected third verified track");
    };
    assert_eq!(session.project().track(t2).unwrap().name(), "track 2");
    assert_eq!(session.project().track(t3).unwrap().name(), "track 3");
}
