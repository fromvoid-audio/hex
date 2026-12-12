//! Unit tests for controlled export progress, preroll, and cancellation.
use super::*;
use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
use hex_project::{Command, Created, Editor};

#[test]
fn bounce_progress_includes_frame_work_and_never_resets_between_outputs() {
    let job = ExportControl::default();
    let first = job.for_bounce_item(0, 2).unwrap();
    first.total.store(400, Ordering::Relaxed);
    first.advance(100);
    assert!((job.bounce_fraction() - 0.125).abs() < 0.0002);
    first.advance(300);
    assert!(job.bounce_fraction() < 0.5);
    first.finish_bounce_item();
    assert_eq!(job.bounce_fraction(), 0.5);

    let second = job.for_bounce_item(1, 2).unwrap();
    second.total.store(800, Ordering::Relaxed);
    assert_eq!(job.bounce_fraction(), 0.5);
    second.advance(400);
    assert!((job.bounce_fraction() - 0.75).abs() < 0.0002);
    assert!(job.cancel());
    assert!(second.is_cancelled());
    assert!(job.bounce_fraction() < 1.0);
}

#[test]
fn parallel_bounce_progress_sums_out_of_order_items_monotonically() {
    let job = ExportControl::default();
    let items: Vec<_> = (0..4)
        .map(|i| {
            let item = job.for_bounce_item(i, 4).unwrap();
            item.total.store(100, Ordering::Relaxed);
            item
        })
        .collect();
    // Advance the LAST item first: must NOT jump ahead to 75%!
    items[3].advance(50);
    assert!((job.bounce_fraction() - 0.125).abs() < 0.001);
    items[1].advance(100);
    items[1].finish_bounce_item();
    assert!((job.bounce_fraction() - 0.375).abs() < 0.001);
    for item in &items {
        item.finish_bounce_item();
    }
    assert_eq!(job.bounce_fraction(), 1.0);
    // Repeated finish_bounce_item is idempotent and never exceeds 1.0.
    items[0].finish_bounce_item();
    assert_eq!(job.bounce_fraction(), 1.0);
}

#[test]
fn per_item_bounce_progress_tracks_queued_active_peaks_and_done() {
    let job = ExportControl::default();
    job.prepare_bounce_items(3).unwrap();
    // Mismatched count is rejected.
    assert!(job.prepare_bounce_items(2).is_err());

    let rev0 = job.bounce_progress_revision();
    for i in 0..3 {
        let item = job.bounce_item_progress(i);
        assert_eq!(item.state, BounceItemState::Queued);
        assert_eq!(item.fraction, 0.0);
        assert_eq!(item.fill_fraction, 0.0);
        assert!(job.bounce_item_waveform(i).is_none());
    }

    // Starting item 2 out of order transitions only item 2 to Active and bumps revision.
    let second = job.for_bounce_item(2, 3).unwrap();
    let rev1 = job.bounce_progress_revision();
    assert!(rev1 > rev0);
    assert_eq!(job.bounce_item_progress(0).state, BounceItemState::Queued);
    assert_eq!(job.bounce_item_progress(2).state, BounceItemState::Active);

    // Recording preview blocks populates signed stereo peaks and advances fill_fraction.
    second.total.store(512, Ordering::Relaxed);
    let half_block = [[0.5_f32, -0.25_f32]; 256];
    second.record_bounce_preview(0, 512, &half_block);
    second.advance(256);
    let rev2 = job.bounce_progress_revision();
    assert!(rev2 > rev1);
    let mid = job.bounce_item_progress(2);
    assert_eq!(mid.state, BounceItemState::Active);
    assert!(mid.fraction > 0.4 && mid.fraction < 0.6);
    assert!((mid.fill_fraction - 0.5).abs() < 0.01);
    let waveform = job.bounce_item_waveform(2).unwrap();
    assert_eq!(waveform.total_bins, 512);
    assert_eq!(waveform.bins.len(), 256);
    assert!(!waveform.identical_channels);
    assert!(waveform.bins.iter().all(|bin| bin[0].min == 0.5
        && bin[0].max == 0.5
        && bin[1].min == -0.25
        && bin[1].max == -0.25));

    let short = job.for_bounce_item(0, 3).unwrap();
    let scratch = short.intermediate_bounce();
    scratch.record_bounce_preview(0, 64, &[[1., 0.]; 64]);
    assert!(job.bounce_item_waveform(0).is_none());
    assert_eq!(job.bounce_item_progress(0).fill_fraction, 0.);
    short.record_bounce_preview(0, 64, &[[-0.125; 2]; 32]);
    let preview = job.bounce_item_waveform(0).unwrap();
    assert_eq!(preview.bins.len(), 32);
    assert!(preview.identical_channels);
    assert!(
        preview
            .bins
            .iter()
            .flatten()
            .all(|peak| peak.min == -0.125 && peak.max == -0.125)
    );

    second.record_bounce_preview(256, 512, &half_block);
    // Finishing item 2 marks it Done (1.0) while item 1 stays Queued.
    second.finish_bounce_item();
    let done = job.bounce_item_progress(2);
    assert_eq!(done.state, BounceItemState::Done);
    assert_eq!(done.fraction, 1.0);
    assert_eq!(done.fill_fraction, 1.0);
    assert_eq!(job.bounce_item_waveform(2).unwrap().bins.len(), 512);
    assert_eq!(job.bounce_item_progress(1).state, BounceItemState::Queued);
}

#[test]
fn bounce_preview_matches_per_frame_peaks_at_unaligned_bin_boundaries() {
    let frames: Vec<_> = (0..4137)
        .map(|index| {
            if index % 57 == 0 {
                [f32::INFINITY, 0.0]
            } else if index % 63 == 0 {
                [f32::NAN, -0.75]
            } else {
                [(index % 97) as f32 / 96.0, -(index % 37) as f32 / 36.0]
            }
        })
        .collect();
    for (span, chunk) in [(256, 21), (257, 256), (1031, 119), (4127, 256)] {
        let job = ExportControl::default();
        let item = job.for_bounce_item(0, 1).unwrap();
        let count = span.min(BOUNCE_PREVIEW_BINS);
        let mut expected = vec![
            [hex_media::waveform::Peak {
                min: f32::INFINITY,
                max: f32::NEG_INFINITY
            }; 2];
            count
        ];
        for (index, block) in frames.chunks(chunk).enumerate() {
            let offset = index * chunk;
            item.record_bounce_preview(offset as u64, span as u64, block);
            for (i, pair) in block.iter().enumerate().take(span.saturating_sub(offset)) {
                let bin = (offset + i) * count / span;
                for (peak, &sample) in expected[bin].iter_mut().zip(pair) {
                    let sample = if sample.is_finite() { sample } else { 0. };
                    peak.min = peak.min.min(sample);
                    peak.max = peak.max.max(sample);
                }
            }
            let preview = job.bounce_item_waveform(0).unwrap();
            let rendered = (offset + block.len()).min(span);
            assert_eq!(preview.bins.len(), rendered * count / span);
            assert_eq!(&*preview.bins, &expected[..preview.bins.len()]);
        }
        assert_eq!(
            &*job.bounce_item_waveform(0).unwrap().bins,
            expected.as_slice()
        );
    }
}

#[test]
fn control_storage_quote_counts_owned_capacity_and_rejects_unbounded_selection() {
    let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "a".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let mut selected = Vec::with_capacity(8);
    selected.push(OutputCaptureId::Track(track));
    let narrow = ExportSignal::CapturedMix(vec![OutputCaptureId::Track(track)]);
    let wide = ExportSignal::CapturedMix(selected);
    assert!(
        control_storage_allowance(Some(&wide)).unwrap()
            > control_storage_allowance(Some(&narrow)).unwrap()
    );
    let mut name = String::with_capacity(8192);
    name.push('a');
    let mut owned = ExportSignal::Stems(vec![super::super::Stem {
        id: OutputCaptureId::Track(track),
        name,
    }]);
    let large = control_storage_allowance(Some(&owned)).unwrap();
    if let ExportSignal::Stems(stems) = &mut owned {
        stems[0].name.shrink_to_fit();
    }
    assert!(large > control_storage_allowance(Some(&owned)).unwrap());
    let many = ExportSignal::Stems(vec![
        super::super::Stem {
            id: OutputCaptureId::Track(track),
            name: String::new()
        };
        128
    ]);
    let quote =
        |format, frames| control_storage_allowance_for_format(&many, format, frames).unwrap();
    let wav = quote(ExportFormat::Pcm16, 48000);
    let short = quote(ExportFormat::Flac24, 48000);
    let long = quote(ExportFormat::Flac24, 1 << 30);
    assert!(wav < short && short < long);
    assert!(long <= control_storage_allowance(Some(&many)).unwrap());
    assert!(
        crate::wav_pipeline::max_main_storage_bytes()
            >= crate::stems::flac_storage_per_stem(u64::MAX)
    );
    assert!(control_storage_allowance(Some(&ExportSignal::CapturedMix(Vec::new()))).is_err());
    assert!(
        control_storage_allowance(Some(&ExportSignal::CapturedMix(vec![
            OutputCaptureId::Track(
                track
            );
            hex_engine::MAX_OUTPUT_CAPTURES
                + 1
        ])))
        .is_err()
    );
    assert!(
        control_storage_allowance(Some(&ExportSignal::Stems(vec![super::super::Stem {
            id: OutputCaptureId::Track(track),
            name: "x".repeat(4097),
        }])))
        .is_err()
    );
}

#[test]
fn shared_instrument_effect_range_matches_the_uninterrupted_export() {
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "source".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("source track")
    };
    let instrument = editor
        .project()
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    let filter = hex_engine::patch_native_device_parameter(
        &hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap(),
        ParameterId::from_static(11),
        ParameterValue::Bool(true),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertNestedDevice {
                parent: instrument,
                state: filter,
            },
        ))
        .unwrap();
    let Created::Clip(clip) = editor
        .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track,
            start: hex_project::BeatTime::ZERO,
            length: hex_project::BeatTime::ONE,
        }))
        .unwrap()
    else {
        panic!("note clip")
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::ONE,
            pitch: 62,
            channel: 0,
            velocity: 100,
        }))
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &Default::default(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let control = ExportControl::default();
    let mut full = prepare_runtime(Arc::clone(&revision), None, 0, 577, &control).unwrap();
    let mut prefix = [[0.0; 2]; 513];
    full.render(&mut prefix).unwrap();
    let mut expected = [[0.0; 2]; 64];
    full.render(&mut expected).unwrap();
    assert!(expected.iter().flatten().any(|sample| sample.abs() > 0.001));
    let mut range = prepare_runtime(revision, None, 513, 64, &control).unwrap();
    let mut actual = [[0.0; 2]; 64];
    range.render(&mut actual).unwrap();
    assert_eq!(actual, expected);
}

#[test]
fn preroll_progress_cancel_and_budget_refusal_never_return_partial_history() {
    let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "stateful".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let state = hex_engine::patch_native_device_parameter(
        &hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap(),
        ParameterId::from_static(11),
        ParameterValue::Bool(true),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    assert!(revision.arrangement_seek_requires_preroll());
    let control = ExportControl::default();
    let result = prepare_runtime_observed(Arc::clone(&revision), None, 513, 100, &control, || {
        control.cancel();
    });
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(
        control.progress(),
        ExportProgress {
            processed_frames: 256,
            total_frames: 613
        }
    );
    assert!(matches!(
        prepare_runtime(
            revision,
            None,
            max_export_preroll_frames(48_000) + 1,
            1,
            &ExportControl::default()
        ),
        Err(ExportError::Invalid(
            "export preroll exceeds its frame budget"
        ))
    ));
}

#[test]
fn late_clip_bounce_past_interactive_preroll_budget_skips_empty_leading_silence() {
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let start = hex_engine::MAX_ARRANGEMENT_PREROLL_FRAMES + 48_000;
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "late stateful".into(),
                before_track: None,
                start,
                path: "late-clip.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 640,
                playback_frames: 640,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("imported track")
    };
    let dc_filter = hex_engine::patch_native_device_parameter(
        &hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap(),
        ParameterId::from_static(11),
        ParameterValue::Bool(true),
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: dc_filter,
        }))
        .unwrap();
    let pcm_in: Vec<[f32; 2]> = (0..640)
        .map(|i| {
            let v = ((i as f32) * 0.05).sin() * 0.5 + 0.1;
            [v, -v * 0.5]
        })
        .collect();
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, pcm_in).unwrap(),
    )]);
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    assert!(revision.arrangement_export_requires_preroll());
    assert_eq!(revision.arrangement_earliest_content_frame(), Some(start));

    let dir = crate::test_temp::TempDir::new("hex-late-clip-bounce");
    let path = dir.join("late-bounce.wav");
    let control = ExportControl::default();
    let report = crate::render_arrangement_bounce_new(crate::BounceSpec {
        path: &path,
        revision: Arc::clone(&revision),
        resources: None,
        start,
        frames: 640,
        include_tails: false,
        control: &control,
    })
    .expect("late clip bounce must succeed without replaying empty leading silence");
    assert_eq!(report.frames, 640);
    assert_eq!(
        control.progress(),
        ExportProgress {
            processed_frames: 640,
            total_frames: 640,
        }
    );

    // Causal range starting after the clip onset replays only from `earliest`
    // (513 frames) rather than from frame 0 (> 8M frames) and matches direct
    // uninterrupted rendering from `earliest`.
    let range_control = ExportControl::default();
    let mut from_earliest = prepare_runtime(
        Arc::clone(&revision),
        None,
        start,
        640,
        &ExportControl::default(),
    )
    .unwrap();
    let mut prefix = [[0.0; 2]; 513];
    from_earliest.render(&mut prefix).unwrap();
    let mut expected = [[0.0; 2]; 64];
    from_earliest.render(&mut expected).unwrap();

    let mut late_range = prepare_runtime(revision, None, start + 513, 64, &range_control).unwrap();
    let mut actual = [[0.0; 2]; 64];
    late_range.render(&mut actual).unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        range_control.progress(),
        ExportProgress {
            processed_frames: 513,
            total_frames: 513 + 64,
        }
    );
}

#[test]
fn render_prepared_with_options_preflights_collision_before_rendering() {
    let dir = crate::test_temp::TempDir::new("hex-export-preflight-collision");
    let existing = dir.join("already-here.wav");
    std::fs::write(&existing, b"existing-user-audio").unwrap();

    let project = hex_project::Project::new(48_000).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let control = ExportControl::default();
    let err = render_prepared_with_options(
        ExportJobSpec {
            path: &existing,
            revision,
            resources: None,
            start: 0,
            frames: 48_000,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &control,
            publication: &Publication::CreateNew,
        },
        ExportOptions {
            target_sample_rate: Some(44_100),
            normalization: ExportNormalization::Peak { target_dbfs: -1.0 },
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Io { ref source, .. } if source.kind() == io::ErrorKind::AlreadyExists
    ));
    assert_eq!(control.progress().processed_frames, 0);
    assert_eq!(std::fs::read(&existing).unwrap(), b"existing-user-audio");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn render_prepared_with_options_overwrite_skips_duplicate_preflight_digest() {
    let dir = crate::test_temp::TempDir::new("hex-export-single-preflight");
    let target = dir.join("overwrite.wav");
    std::fs::write(&target, b"existing-user-audio").unwrap();
    let consent = crate::OverwriteConsent::inspect(&target).unwrap();

    let project = hex_project::Project::new(48_000).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let control = ExportControl::default();
    let reads_before = crate::publication::DIGEST_READS.with(|n| n.get());
    let _report = render_prepared_with_options(
        ExportJobSpec {
            path: &target,
            revision,
            resources: None,
            start: 0,
            frames: 512,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &control,
            publication: &Publication::Replace(consent),
        },
        ExportOptions {
            target_sample_rate: None,
            normalization: ExportNormalization::Peak { target_dbfs: -1.0 },
        },
        None,
    )
    .unwrap();
    let digest_reads = crate::publication::DIGEST_READS.with(|n| n.get()) - reads_before;
    assert_eq!(
        digest_reads, 3,
        "overwrite export with options must run 1 preflight + 2 publication digest checks, not 4"
    );
}

#[test]
fn captured_sum_preserves_addition_order_and_refuses_incomplete_channels() {
    let mut out = [[42.0; 2]; 2];
    let a = [[-0.0, 1e20], [0.5, 0.25]];
    let b = [[-0.0, -1e20], [1., -0.25]];
    let c = [[-0.0, 1.], [0.0, 0.75]];
    super::mix_outputs(
        &mut out,
        [Some(&a[..]), Some(&b[..]), Some(&c[..])].into_iter(),
    )
    .unwrap();
    assert_eq!(out, [[0., 1.], [1.5, 0.75]]);
    assert_eq!(out[0][0].to_bits(), 0);
    for bad in [None, Some(&a[..1])] {
        assert!(super::mix_outputs(&mut out, [bad].into_iter()).is_err());
        assert!(super::mix_outputs(&mut out, [Some(&a[..]), bad].into_iter()).is_err());
    }
    assert!(super::mix_outputs(&mut out, std::iter::empty()).is_err());
}

#[test]
fn late_clip_bounce_with_automated_delay_settles_before_onset_without_cold_slew() {
    use hex_lattice_contract::DeviceAutomationTarget;
    use hex_project::{AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime};

    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let start = 24_000_u64; // 0.5 s (1 beat at 120 BPM)
    let Created::Imported { track, asset, .. } = editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: "late automated delay".into(),
                before_track: None,
                start,
                path: "late-delay.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 512,
                playback_frames: 512,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))
        .unwrap()
    else {
        panic!("imported track")
    };
    let Created::Device(delay) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.delay"))
                .unwrap(),
        }))
        .unwrap()
    else {
        panic!("delay device")
    };
    // Automate dry/wet (parameter 3, default 0.35) to 0.0 across the entire timeline.
    // Without settling preroll before `start`, `hex.delay` starts cold at 0.35 and
    // slews over ~10 ms right across the clip onset instead of matching uninterrupted play.
    editor
        .execute(Command::from(
            hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                device: delay,
                target: DeviceAutomationTarget::Parameter(ParameterId::from_static(3)),
                points: vec![
                    AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.0).unwrap(),
                        outgoing: AutomationInterpolation::Linear,
                    },
                    AutomationPoint {
                        beat: BeatTime::from_quarters(4).unwrap(),
                        value: AutomationValue::new(0.0).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    },
                ],
            },
        ))
        .unwrap();
    let pcm_in: Vec<[f32; 2]> = (0..512)
        .map(|i| {
            let v = ((i as f32) * 0.08).sin() * 0.6;
            [v, -v * 0.75]
        })
        .collect();
    let media = std::collections::BTreeMap::from([(
        asset,
        hex_engine::Audio::new(48_000, pcm_in).unwrap(),
    )]);
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    assert!(revision.arrangement_requires_settling_preroll());

    // Reference: uninterrupted playback from frame 0 through start + 512.
    let mut reference = hex_engine::SessionPlayback::new(Arc::clone(&revision)).unwrap();
    reference
        .apply(hex_engine::SessionPlaybackCommand::Play)
        .unwrap();
    let mut prefix = vec![[0.0_f32; 2]; start as usize];
    for chunk in prefix.chunks_mut(256) {
        reference.render(chunk).unwrap();
    }
    let mut expected = [[0.0_f32; 2]; 512];
    for chunk in expected.chunks_mut(256) {
        reference.render(chunk).unwrap();
    }

    // Bounce preparation at `start` must settle the automated smoother before clip onset.
    let control = ExportControl::default();
    let mut prepared = prepare_runtime(revision, None, start, 512, &control).unwrap();
    let mut actual = [[0.0_f32; 2]; 512];
    for chunk in actual.chunks_mut(256) {
        prepared.render(chunk).unwrap();
    }
    for (i, (a, e)) in actual.iter().zip(&expected).enumerate() {
        assert!(
            (a[0] - e[0]).abs() < 1e-6 && (a[1] - e[1]).abs() < 1e-6,
            "frame {i} diverged: actual={a:?} expected={e:?}"
        );
    }
}

#[test]
fn late_start_nested_latent_group_bounce_primes_compensation_stamps_to_match_frame_zero() {
    let mut editor = Editor::new(hex_project::Project::new(8_000).unwrap(), 32).unwrap();
    let start: u64 = 4_000;
    let Created::Imported {
        track: child,
        asset,
        clip,
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "child".into(),
            path: "child.wav".into(),
            sample_rate: 8_000,
            frames: 256,
        }))
        .unwrap()
    else {
        panic!("imported child")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track: child,
            start,
        }))
        .unwrap();
    let Created::Track(inner) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[child]).unwrap(),
            name: "inner".into(),
        }))
        .unwrap()
    else {
        panic!("inner group")
    };
    let Created::Track(outer) = editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[inner]).unwrap(),
            name: "outer".into(),
        }))
        .unwrap()
    else {
        panic!("outer group")
    };
    let overdrive =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.overdrive"))
            .unwrap();
    for track in [inner, outer] {
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: overdrive.clone(),
            }))
            .unwrap();
    }
    let pcm_in = vec![[0.35_f32, -0.27_f32]; 256];
    let media =
        std::collections::BTreeMap::from([(asset, hex_engine::Audio::new(8_000, pcm_in).unwrap())]);
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &media,
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let latency = revision.arrangement().main_latency_frames() as usize;
    assert!(latency > 0);
    assert!(!revision.arrangement_requires_settling_preroll());

    // Reference: uninterrupted playback from frame 0, latency-aligned at `start`.
    let mut reference = hex_engine::SessionPlayback::new(Arc::clone(&revision)).unwrap();
    reference
        .apply(hex_engine::SessionPlaybackCommand::Play)
        .unwrap();
    let mut full = vec![[0.0_f32; 2]; start as usize + latency + 128];
    for chunk in full.chunks_mut(137) {
        reference.render(chunk).unwrap();
    }
    let expected = &full[start as usize + latency..];

    // Late-start bounce preparation at `start` must prime compensation stamps before content
    // onset so inner group FIR pre-ringing is not dropped before feeding outer overdrive.
    let control = ExportControl::default();
    let mut prepared =
        prepare_bounce_runtime(revision, None, start, 128 + latency as u64, &control, None)
            .unwrap();
    let mut discard = vec![[0.0_f32; 2]; latency];
    prepared.render(&mut discard).unwrap();
    let mut actual = vec![[0.0_f32; 2]; 128];
    prepared.render(&mut actual).unwrap();
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a[0] - e[0]).abs() <= 1e-7 && (a[1] - e[1]).abs() <= 1e-7,
            "frame {i} diverged: actual={a:?} expected={e:?}"
        );
    }
}
