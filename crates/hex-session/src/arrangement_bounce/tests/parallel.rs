//! Parallel multi-track in-place bounce, streamed spill, backpressure, and cancellation tests.
use super::*;
use hex_project::TrackSelectionIds;
use std::sync::atomic::{AtomicUsize, Ordering};

fn streaming_reservation(max_sources: usize) -> crate::SourcePlanReservation {
    crate::SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits {
            reader: hex_media::WavReaderLimits {
                max_file_bytes: crate::MAX_STREAMED_FILE_BYTES,
                max_source_frames: crate::MAX_STREAMED_SOURCE_FRAMES,
                max_header_count: 32,
                max_window_frames: 4096,
            },
            max_manifest_bytes: 1024 * 1024,
        },
        max_retained_sources: max_sources,
        max_path_bytes: 1024 * 1024,
        max_manifest_bytes: 8 * 1024 * 1024,
    }
    .validate()
    .unwrap()
}

fn add_midi_note_track(session: &mut Session, name: &str, pitch: u8, start_beat: u64) -> TrackId {
    let Created::Track(track) = session
        .command(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: name.into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("midi track")
    };
    let Created::Clip(clip) = session
        .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: BeatTime::from_quarters(start_beat).unwrap(),
            length: BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("midi clip")
    };
    session
        .command(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_raw(BeatTime::ONE.raw() / 4),
            pitch,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    track
}

#[test]
fn parallel_multi_track_in_place_bounce_preserves_pcm_skips_empty_and_undoes_atomically() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 4_000_000).unwrap();
    let mut ordinary_tracks = Vec::new();
    for i in 0..6 {
        ordinary_tracks.push(add_midi_note_track(
            &mut session,
            &format!("synth-{i}"),
            60 + i as u8,
            0,
        ));
    }
    // Add an empty track with a device that should stay untouched when skipped.
    let Created::Track(empty_track) = session
        .command(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "empty".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("empty")
    };
    // Add a group with one child track.
    let grouped_child = add_midi_note_track(&mut session, "child", 72, 0);
    let Created::Track(group) = session
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[grouped_child]).unwrap(),
            name: "bus".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };

    // Capture reference mix before bouncing in place.
    let live_before = pcm(session.compile_prepared_revision(None).unwrap(), 4_800);
    let before = session.project().snapshot();
    let all_tracks: Vec<_> = session
        .project()
        .tracks()
        .iter()
        .map(hex_project::Track::id)
        .collect();
    let control = hex_export::ExportControl::default();
    let (_, prepared) = session
        .bounce_arrangement(
            BounceTarget::Tracks(all_tracks),
            true,
            &folder.0,
            &control,
            None,
        )
        .unwrap();
    let bounce_root = folder.0.canonicalize().unwrap();
    let expected_tracks = ordinary_tracks.iter().copied().chain([group]);
    let mut published = std::collections::BTreeSet::new();
    for track in expected_tracks {
        let row = session.project().track(track).unwrap();
        let asset = session.project().asset(row.clips()[0].asset()).unwrap();
        assert_eq!(asset.path().parent(), Some(bounce_root.as_path()));
        assert!(
            asset
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(row.name())
        );
        assert!(published.insert(asset.path()));
    }
    assert_eq!(control.bounce_fraction(), 1.0);
    // Every planned item reached Done with full authored-span fill and captured audible peaks.
    for index in 0..5 {
        let item = control.bounce_item_progress(index);
        assert_eq!(item.state, hex_export::BounceItemState::Done);
        assert_eq!(item.fraction, 1.0);
        assert_eq!(item.fill_fraction, 1.0);
        let preview = control.bounce_item_waveform(index).unwrap();
        assert_eq!(preview.bins.len(), preview.total_bins);
        assert_eq!(preview.total_bins, hex_export::BOUNCE_PREVIEW_BINS);
        assert!(
            preview
                .bins
                .iter()
                .flatten()
                .any(|peak| peak.min < 0. || peak.max > 0.),
            "item {index} should capture non-zero preview peaks"
        );
    }

    // Every non-empty ordinary track is now flattened to one audio clip with no instrument.
    for &track in &ordinary_tracks {
        let row = session.project().track(track).unwrap();
        assert_eq!(row.clips().len(), 1);
        assert!(row.midi_clips().is_empty());
        assert!(row.instrument().is_none());
    }
    // Skipped empty track kept its instrument untouched.
    assert!(
        session
            .project()
            .track(empty_track)
            .unwrap()
            .instrument()
            .is_some()
    );
    // Group collapsed in place into a single ordinary track with the bounced clip;
    // its child was removed.
    assert!(session.project().track(grouped_child).is_none());
    let collapsed = session.project().track(group).unwrap();
    assert!(!collapsed.is_group());
    assert_eq!(collapsed.clips().len(), 1);

    // Full mix after bouncing all tracks in place matches live mix before bounce.
    let live_after = pcm(prepared, 4_800);
    for (i, (a, b)) in live_before.iter().zip(&live_after).enumerate() {
        assert!(
            (a[0] - b[0]).abs() <= 1e-5 && (a[1] - b[1]).abs() <= 1e-5,
            "frame {i} mismatch: before={a:?} after={b:?}"
        );
    }

    // One atomic Undo restores every track; Redo re-applies.
    assert!(session.editor.next_history_requires_stopped_bounce(false));
    assert!(session.undo());
    assert_eq!(session.project().snapshot().tracks, before.tracks);
    assert!(session.redo());
    for &track in &ordinary_tracks {
        assert!(
            session
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .is_none()
        );
    }
}

#[test]
fn multi_track_bounce_spills_past_resident_budget_into_verified_streamed_sources() {
    let folder = Folder::new();
    // Resident budget fits at most ~2 tracks of 4,000 frames; the remaining tracks
    // must automatically spill to content-verified streamed VerifiedAudioFiles.
    let mut session = Session::new_with_audio_mode(
        8_000,
        32,
        10_000,
        DocumentAudioMode::Resident,
        Some(streaming_reservation(64)),
    )
    .unwrap();
    let mut tracks = Vec::new();
    for i in 0..6 {
        tracks.push(add_midi_note_track(
            &mut session,
            &format!("spill-{i}"),
            60 + i as u8,
            0,
        ));
    }
    let before = session.project().snapshot();
    let control = hex_export::ExportControl::default();
    let (_, _) = session
        .bounce_arrangement(
            BounceTarget::Tracks(tracks.clone()),
            true,
            &folder.0,
            &control,
            None,
        )
        .unwrap();
    assert_eq!(control.bounce_fraction(), 1.0);
    // Every planned item reached Done with full authored-span fill and captured audible peaks.
    for index in 0..5 {
        let item = control.bounce_item_progress(index);
        assert_eq!(item.state, hex_export::BounceItemState::Done);
        assert_eq!(item.fraction, 1.0);
        assert_eq!(item.fill_fraction, 1.0);
        let preview = control.bounce_item_waveform(index).unwrap();
        assert_eq!(preview.bins.len(), preview.total_bins);
        assert_eq!(preview.total_bins, hex_export::BOUNCE_PREVIEW_BINS);
        assert!(
            preview
                .bins
                .iter()
                .flatten()
                .any(|peak| peak.min < 0. || peak.max > 0.),
            "item {index} should capture non-zero preview peaks"
        );
    }
    assert!(
        session.resident_frames <= session.max_resident_frames,
        "resident frames {} must stay within {}",
        session.resident_frames,
        session.max_resident_frames
    );
    assert!(
        !session.verified_sources.is_empty(),
        "overflowing bounced tracks must be adopted as verified streamed sources"
    );
    // Every verified bounced track has a precomputed waveform summary.
    for verified in session.verified_sources.values() {
        assert!(verified.cached_waveform().is_some());
    }
    // Every bounced track's asset is bound in either resident media or verified_sources.
    for &track in &tracks {
        let clip = &session.project().track(track).unwrap().clips()[0];
        assert!(
            session.media.contains_key(&clip.asset())
                || session.verified_sources.contains_key(&clip.asset())
        );
    }
    assert!(session.undo());
    assert_eq!(session.project().snapshot().tracks, before.tracks);
    assert!(session.redo());
}

#[test]
fn parallel_bounce_backpressure_throttles_concurrency_and_still_succeeds() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 4_000_000).unwrap();
    let mut tracks = Vec::new();
    for i in 0..6 {
        tracks.push(add_midi_note_track(
            &mut session,
            &format!("bp-{i}"),
            60 + i as u8,
            0,
        ));
    }
    let backpressure_hits = AtomicUsize::new(0);
    let target = BounceTarget::Tracks(tracks.clone());
    let captured = target.clone();
    let control = hex_export::ExportControl::default();
    session
        .bounce_arrangement_parallel_with_spec(
            ParallelBounceSpec {
                target,
                in_place: true,
                directory: &folder.0,
                control: &control,
                resident_frame_budget: None,
            },
            |session, project, _, _, in_flight_bytes| {
                // Simulate tight capacity: only 1 item may be in flight at a time.
                if in_flight_bytes > 0 {
                    backpressure_hits.fetch_add(1, Ordering::Relaxed);
                    return Err(PrepareBounceError::Backpressure(
                        "simulated transient capacity saturation".into(),
                    ));
                }
                let waveforms = std::cell::RefCell::new(
                    session
                        .audio_clip_waveforms()
                        .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
                );
                crate::prepare_with_waveforms(
                    project,
                    &session.media_bank(),
                    session.sine_table(),
                    None,
                    &session.audio_transforms,
                    &waveforms,
                )
                .map(|prepared| PreparedBounceWork {
                    runtime: Arc::new(prepared),
                    runtime_bytes: 1024,
                })
                .map_err(|e| PrepareBounceError::Fatal(e.to_string()))
            },
            |path, revision, _, item, tails, control| {
                hex_export::render_arrangement_bounce_new(hex_export::BounceSpec {
                    path,
                    revision,
                    resources: None,
                    start: item.start,
                    frames: item.end - item.start,
                    include_tails: tails,
                    control,
                })
                .map(|report| report.frames)
                .map_err(|e| e.to_string())
            },
            |session, prepared, files| {
                session
                    .adopt_arrangement_bounce_with(
                        BounceAdoptionInput {
                            target: captured,
                            in_place: true,
                            adoption: hex_project::BounceAdoption::NewTracks,
                            files,
                            prepared,
                            previous: None,
                            auto_color_group_tracks: false,
                        },
                        |input| crate::import_batch::prepare_asset_free(input, &mut || Ok(())),
                    )
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
        )
        .unwrap();
    if crate::arrangement_bounce::parallel::worker_count_for(tracks.len()) > 1 {
        assert!(backpressure_hits.load(Ordering::Relaxed) > 0);
    }
    for &track in &tracks {
        assert_eq!(session.project().track(track).unwrap().clips().len(), 1);
        assert!(
            session
                .project()
                .track(track)
                .unwrap()
                .instrument()
                .is_none()
        );
    }
}

#[test]
fn parallel_bounce_cancellation_cleans_up_published_files_and_preserves_project() {
    let folder = Folder::new();
    let unrelated = folder.0.join("existing.wav");
    fs::write(&unrelated, b"existing audio").unwrap();
    let mut session = Session::new(8_000, 32, 4_000_000).unwrap();
    let mut tracks = Vec::new();
    for i in 0..6 {
        tracks.push(add_midi_note_track(
            &mut session,
            &format!("cancel-{i}"),
            60 + i as u8,
            0,
        ));
    }
    let before = session.project().snapshot();
    let rendered = AtomicUsize::new(0);
    let control = hex_export::ExportControl::default();
    let target = BounceTarget::Tracks(tracks);
    let result: Result<(), String> = session.bounce_arrangement_parallel_with_spec(
        ParallelBounceSpec {
            target,
            in_place: true,
            directory: &folder.0,
            control: &control,
            resident_frame_budget: None,
        },
        |session, project, _, _, _| {
            let waveforms = std::cell::RefCell::new(
                session
                    .audio_clip_waveforms()
                    .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
            );
            crate::prepare_with_waveforms(
                project,
                &session.media_bank(),
                session.sine_table(),
                None,
                &session.audio_transforms,
                &waveforms,
            )
            .map(|prepared| PreparedBounceWork {
                runtime: Arc::new(prepared),
                runtime_bytes: 0,
            })
            .map_err(|e| PrepareBounceError::Fatal(e.to_string()))
        },
        |path, revision, _, item, tails, item_control| {
            let report = hex_export::render_arrangement_bounce_new(hex_export::BounceSpec {
                path,
                revision,
                resources: None,
                start: item.start,
                frames: item.end - item.start,
                include_tails: tails,
                control: item_control,
            })
            .map_err(|e| e.to_string())?;
            if rendered.fetch_add(1, Ordering::AcqRel) == 0 {
                control.cancel();
            }
            Ok(report.frames)
        },
        |_, _, _| panic!("cancelled bounce must not adopt"),
    );
    assert!(result.is_err());
    assert_eq!(session.project().snapshot(), before);
    // All outputs from the cancelled batch are gone. Earlier files survived.
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
    assert_eq!(fs::read(unrelated).unwrap(), b"existing audio");
}

#[test]
fn parallel_bounce_honors_explicit_resident_frame_budget_and_spills_to_verified() {
    let folder = Folder::new();
    let mut session = Session::new_with_audio_mode(
        8_000,
        32,
        4_000_000,
        DocumentAudioMode::Resident,
        Some(streaming_reservation(64)),
    )
    .unwrap();
    let mut tracks = Vec::new();
    for i in 0..4 {
        tracks.push(add_midi_note_track(
            &mut session,
            &format!("spill-budget-{i}"),
            60 + i as u8,
            0,
        ));
    }
    let target = BounceTarget::Tracks(tracks.clone());
    let captured = target.clone();
    let control = hex_export::ExportControl::default();
    session
        .bounce_arrangement_parallel_with_spec(
            ParallelBounceSpec {
                target,
                in_place: true,
                directory: &folder.0,
                control: &control,
                resident_frame_budget: Some(0),
            },
            |session, project, _, _, _| {
                let waveforms = std::cell::RefCell::new(
                    session
                        .audio_clip_waveforms()
                        .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
                );
                crate::prepare_with_waveforms(
                    project,
                    &session.media_bank(),
                    session.sine_table(),
                    None,
                    &session.audio_transforms,
                    &waveforms,
                )
                .map(|prepared| PreparedBounceWork {
                    runtime: Arc::new(prepared),
                    runtime_bytes: 0,
                })
                .map_err(|e| PrepareBounceError::Fatal(e.to_string()))
            },
            |path, revision, _, item, tails, control| {
                hex_export::render_arrangement_bounce_new(hex_export::BounceSpec {
                    path,
                    revision,
                    resources: None,
                    start: item.start,
                    frames: item.end - item.start,
                    include_tails: tails,
                    control,
                })
                .map(|report| report.frames)
                .map_err(|e| e.to_string())
            },
            |session, prepared, files| {
                session
                    .adopt_arrangement_bounce_with(
                        BounceAdoptionInput {
                            target: captured,
                            in_place: true,
                            adoption: hex_project::BounceAdoption::NewTracks,
                            files,
                            prepared,
                            previous: None,
                            auto_color_group_tracks: false,
                        },
                        |input| crate::import_batch::prepare_asset_free(input, &mut || Ok(())),
                    )
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
        )
        .unwrap();
    assert_eq!(session.resident_frames(), 0);
    assert_eq!(session.verified_sources.len(), tracks.len());
    for &track in &tracks {
        assert_eq!(session.project().track(track).unwrap().clips().len(), 1);
    }
}

#[test]
fn bounce_in_place_ignores_input_monitoring_in_and_preserves_audio() {
    let folder = Folder::new();
    let mut session = Session::new(8_000, 32, 4_000_000).unwrap();
    let auto_track = add_midi_note_track(&mut session, "monitor-auto", 64, 0);
    let in_track = add_midi_note_track(&mut session, "monitor-in", 64, 0);
    session
        .command(Command::from(
            hex_project::RoutingCommand::SetTrackInputMonitoring {
                track: in_track,
                mode: hex_project::InputMonitoring::In,
            },
        ))
        .unwrap();
    assert_eq!(
        session
            .project()
            .track(in_track)
            .unwrap()
            .input_monitoring(),
        hex_project::InputMonitoring::In
    );

    let control = hex_export::ExportControl::default();
    session
        .bounce_arrangement(
            BounceTarget::Tracks(vec![auto_track, in_track]),
            true,
            &folder.0,
            &control,
            None,
        )
        .unwrap();

    let auto_asset = session.project().track(auto_track).unwrap().clips()[0].asset();
    let in_asset = session.project().track(in_track).unwrap().clips()[0].asset();
    let auto_pcm = session.audio(auto_asset).unwrap().frames();
    let in_pcm = session.audio(in_asset).unwrap().frames();
    assert!(
        in_pcm.iter().flatten().any(|s| s.abs() > 1e-4),
        "track with InputMonitoring::In must bounce its clip/instrument audio rather than digital silence"
    );
    assert_eq!(auto_pcm, in_pcm);
}
