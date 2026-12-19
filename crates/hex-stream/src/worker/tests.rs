use super::*;
use hex_engine::{StreamSourceKey, StreamedSourceMetadata};
use hex_media::{
    ResampleKernel, ResamplePlan, VerifiedWavReader, VerifiedWavReaderLimits, WavReaderLimits,
};
use hex_project::{Command, Created, Editor, IDENTITY_CONVERSION, Project};
use hex_warp::{PitchWindow, Resampler};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::Instant,
};

pub(crate) struct Fixture(pub(crate) PathBuf);

impl Fixture {
    pub(crate) fn pcm16() -> Self {
        Self::pcm16_frames(4096)
    }

    pub(crate) fn pcm16_frames(frames: u16) -> Self {
        Self::pcm_frames(frames, 16)
    }

    pub(crate) fn pcm32_frames(frames: u16) -> Self {
        Self::pcm_frames(frames, 32)
    }

    fn pcm_frames(frames: u16, bits: u16) -> Self {
        assert!(matches!(bits, 16 | 32));
        let block_align = bits / 8 * 2;
        let path = crate::test_temp::unique_path("hex-stream-cancel", ".wav");
        let data_bytes = u32::from(frames) * u32::from(block_align);
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36_u32 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&(48_000 * u32::from(block_align)).to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for index in 0..i16::try_from(frames).expect("bounded fixture frames") {
            if bits == 16 {
                wav.extend_from_slice(&index.to_le_bytes());
                wav.extend_from_slice(&(-index).to_le_bytes());
            } else {
                wav.extend_from_slice(&(i32::from(index) << 16).to_le_bytes());
                wav.extend_from_slice(&(-i32::from(index) << 16).to_le_bytes());
            }
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create fixture");
        file.write_all(&wav).expect("WAV fixture");
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn reservation_counts_distinct_conversion_laws_at_the_same_rates() {
    let mut editor = Editor::new(Project::new(44_100).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "conversion.wav".into(),
            sample_rate: 44_100,
            frames: 4096,
        }))
        .unwrap()
    else {
        panic!("asset fixture")
    };
    let frames = hex_project::converted_frame_count(4096, 44_100, 48_000).unwrap();
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
        1024 * 1024,
    );
    let definitions: Vec<_> = [
        hex_project::SINC_CONVERSION_V1,
        hex_project::SINC_CONVERSION_V2,
    ]
    .into_iter()
    .enumerate()
    .map(|(index, version)| {
        let metadata = StreamedSourceMetadata::new(
            StreamSourceKey::new(index as u64 + 1, asset),
            44_100,
            48_000,
            4096,
            frames,
            version,
            [0; 32],
        )
        .unwrap();
        SourceDefinition::new("conversion.wav".into(), metadata, limits)
    })
    .collect();
    let mut config = StreamConfig::initial();
    let required = [
        hex_media::ResampleVersion::V1,
        hex_media::ResampleVersion::V2,
    ]
    .into_iter()
    .map(|law| {
        ResampleKernel::with_version(44100, 48000, law)
            .unwrap()
            .table_payload_bytes()
    })
    .sum();
    config.max_kernel_table_bytes = required;
    assert!(preparation_data_bound(config, &definitions, definitions.capacity()).is_some());
    config.max_kernel_table_bytes -= 1;
    assert!(preparation_data_bound(config, &definitions, definitions.capacity()).is_none());
    // Three distinct conversions fit the default budget. Quoting 13 MiB
    // for each used to refuse this before the worker opened any media.
    let mixed: Vec<_> = [32000, 88200, 192000]
        .into_iter()
        .enumerate()
        .map(|(index, rate)| {
            let metadata = StreamedSourceMetadata::new(
                StreamSourceKey::new(index as u64 + 1, asset),
                rate,
                44100,
                4096,
                hex_project::converted_frame_count(4096, rate, 44100).unwrap(),
                hex_project::SINC_CONVERSION_V2,
                [0; 32],
            )
            .unwrap();
            SourceDefinition::new("rates.wav".into(), metadata, limits)
        })
        .collect();
    assert!(preparation_data_bound(StreamConfig::initial(), &mixed, mixed.capacity()).is_some());
}

#[test]
fn catalog_refuses_unadmitted_derived_sources_before_opening_a_raw_file() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "missing.wav".into(),
            sample_rate: 48_000,
            frames: 4096,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let raw = StreamedSourceMetadata::new(
        StreamSourceKey::new(96, asset),
        48_000,
        48_000,
        4096,
        4096,
        IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let map = hex_warp::TimeMap::new(
        vec![hex_warp::MapSegment {
            output_start: 0,
            output_end: 4096,
            source_start_q32: 0,
            source_end_q32: 4096_i128 << 32,
        }],
        4096,
    )
    .unwrap();
    let identity = hex_engine::RepitchStreamIdentity::new(&raw, &map, Resampler::V2).unwrap();
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
        1024 * 1024,
    );
    let region = hex_warp::SourceRegion::new(4096, 0, 4096, 0, false, vec![]).unwrap();
    let granular = raw
        .with_granular(
            &region,
            &map,
            hex_warp::Mode::Tones { grain_ms: 30 },
            0,
            Resampler::V2,
        )
        .unwrap();
    let mut definition = SourceDefinition::new("missing.wav".into(), raw, limits);
    definition.key = StreamSourceKey::repitch(identity);
    let config = StreamConfig::initial();
    let mut scratch = vec![[0.0; 2]; config.source_scratch_frames];
    assert!(matches!(
        build_catalog(
            &config,
            vec![definition],
            &mut scratch,
            0,
            &AtomicBool::new(false)
        ),
        Err(StreamFailureKind::UnknownSource)
    ));
    let granular_definition = SourceDefinition::new("missing.wav".into(), granular, limits);
    assert!(matches!(
        build_catalog(
            &config,
            vec![granular_definition],
            &mut scratch,
            0,
            &AtomicBool::new(false)
        ),
        Err(StreamFailureKind::UnknownSource)
    ));
}

#[test]
fn repitch_pages_match_resident_with_converted_source_and_distinct_extent() {
    for (project_rate, segmented) in [
        (48_000, false),
        (44_100, false),
        (48_000, true),
        (44_100, true),
    ] {
        let fixture = Fixture::pcm16();
        let limits = VerifiedWavReaderLimits::new(
            WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
            1024 * 1024,
        );
        let reader = VerifiedWavReader::open(&fixture.0, limits).unwrap();
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: fixture.0.clone(),
                sample_rate: 48_000,
                frames: 4096,
            }))
            .unwrap()
        else {
            panic!("asset fixture")
        };
        let input_frames = hex_project::converted_frame_count(4096, 48_000, project_rate).unwrap();
        let version = if project_rate == 48_000 {
            IDENTITY_CONVERSION
        } else {
            hex_project::SINC_CONVERSION_V2
        };
        let raw = StreamedSourceMetadata::new(
            StreamSourceKey::new(96, asset),
            48_000,
            project_rate,
            4096,
            input_frames,
            version,
            *reader.fingerprint(),
        )
        .unwrap();
        let output_frames = input_frames * 2;
        let segments = if segmented {
            let a = output_frames / 4;
            let b = output_frames / 2;
            let first = i128::from(input_frames) * (1_i128 << 32) / 4;
            let second = i128::from(input_frames) * 5 * (1_i128 << 32) / 8;
            vec![
                hex_warp::MapSegment {
                    output_start: 0,
                    output_end: a,
                    source_start_q32: 0,
                    source_end_q32: first,
                },
                hex_warp::MapSegment {
                    output_start: a,
                    output_end: b,
                    source_start_q32: first,
                    source_end_q32: second,
                },
                hex_warp::MapSegment {
                    output_start: b,
                    output_end: output_frames,
                    source_start_q32: second,
                    source_end_q32: i128::from(input_frames) << 32,
                },
            ]
        } else {
            vec![hex_warp::MapSegment {
                output_start: 0,
                output_end: output_frames,
                source_start_q32: 0,
                source_end_q32: i128::from(input_frames) << 32,
            }]
        };
        let map = hex_warp::TimeMap::new(segments, output_frames as usize).unwrap();
        let definition = SourceDefinition::new(fixture.0.clone(), raw, limits)
            .with_repitch(map.clone(), Resampler::V2)
            .unwrap();
        let key = definition.key;
        let config = StreamConfig::initial();
        let (bound, _) =
            preparation_data_bound(config, std::slice::from_ref(&definition), 1).unwrap();
        let mut source_scratch = vec![[0.0; 2]; config.source_scratch_frames];
        let mut pitch_scratch = vec![[0.0; 2]; PITCH_SCRATCH_FRAMES];
        let mut wrong_identity = definition.clone();
        wrong_identity.repitch.as_mut().unwrap().2 = Resampler::V1;
        assert!(matches!(
            build_catalog(
                &config,
                vec![wrong_identity],
                &mut source_scratch,
                pitch_scratch.len(),
                &AtomicBool::new(false)
            ),
            Err(StreamFailureKind::UnknownSource)
        ));
        let mut too_small = config;
        too_small.max_kernel_table_bytes = 0;
        assert!(preparation_data_bound(too_small, std::slice::from_ref(&definition), 1).is_none());
        assert!(matches!(
            build_catalog(
                &too_small,
                vec![definition.clone()],
                &mut source_scratch,
                pitch_scratch.len(),
                &AtomicBool::new(false)
            ),
            Err(StreamFailureKind::CapacityExhausted)
        ));
        let (mut sources, mut pool, _, data) = build_catalog(
            &config,
            vec![definition],
            &mut source_scratch,
            pitch_scratch.len(),
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(data.bytes().unwrap() <= bound);
        let source = &mut sources[0];
        let mut native = vec![[0.0; 2]; 4096];
        pool.reader_mut(source.asset_index, &AtomicBool::new(false))
            .unwrap()
            .read_frames_into_with_cancel(0, &mut native, || false)
            .unwrap();
        let mut converted = vec![[0.0; 2]; input_frames as usize];
        source
            .plan
            .render_window(0, &native, 0, &mut converted)
            .unwrap();
        let request = hex_warp::Request {
            attacks: &[],
            input: hex_warp::Input {
                frames: &converted,
                sample_rate: project_rate,
                region_start: 0,
                region_length: input_frames,
                phase: 0,
                looping: false,
                envelope: &[],
            },
            map: &map,
            output_frames: output_frames as usize,
            pitch_cents: 0,
            mode: hex_warp::Mode::RePitch,
        };
        let expected =
            hex_warp::render_with_resampler(&request, Resampler::V2, &mut || false).unwrap();
        for page_index in [1, 0] {
            let mut page = PageBuffer::new().unwrap();
            let reader = pool
                .reader_mut(source.asset_index, &AtomicBool::new(false))
                .unwrap();
            render_page(
                source,
                reader,
                PageKey {
                    source: key,
                    page_index,
                },
                &mut page,
                RenderScratch {
                    source: &mut source_scratch,
                    pitch: &mut pitch_scratch,
                },
                &AtomicBool::new(false),
                None,
            )
            .unwrap();
            let start = page_index as usize * hex_engine::STREAM_PAGE_FRAMES;
            assert_eq!(
                &page.frames[..page.valid_frames],
                &expected.frames[start..start + page.valid_frames]
            );
        }
    }
}

#[test]
fn pitched_worker_data_is_covered_by_its_preconstruction_bound() {
    let fixture = Fixture::pcm16();
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
        1024 * 1024,
    );
    let reader = VerifiedWavReader::open(&fixture.0, limits).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: fixture.0.clone(),
            sample_rate: 48_000,
            frames: 4096,
        }))
        .unwrap()
    else {
        panic!("asset fixture")
    };
    let raw = StreamedSourceMetadata::new(
        StreamSourceKey::new(96, asset),
        48_000,
        48_000,
        4096,
        4096,
        IDENTITY_CONVERSION,
        *reader.fingerprint(),
    )
    .unwrap();
    let pitched = raw
        .with_plain_pitch(700, hex_project::WarpResampler::V2)
        .unwrap();
    let definition = SourceDefinition::new(fixture.0.clone(), pitched, limits);
    let config = StreamConfig::initial();
    let (bound, _) = preparation_data_bound(config, std::slice::from_ref(&definition), 1).unwrap();
    let mut source_scratch = vec![[0.0; 2]; config.source_scratch_frames];
    let pitch_scratch = vec![[0.0; 2]; PITCH_SCRATCH_FRAMES];
    let (_, _, footprint, data) = build_catalog(
        &config,
        vec![definition],
        &mut source_scratch,
        pitch_scratch.capacity(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        data.pitch_scratch.bytes(),
        Some(PITCH_SCRATCH_FRAMES * std::mem::size_of::<[f32; 2]>())
    );
    assert_eq!(
        data.pitch_filter_weights,
        PitchWindow::filter_reservation_bytes(Resampler::V2)
    );
    assert_eq!(
        footprint.pitch_scratch_bytes,
        data.pitch_scratch.bytes().unwrap()
    );
    assert!(data.bytes().unwrap() <= bound);
}

#[test]
fn cancelled_page_read_returns_a_typed_failure_without_marking_the_page_ready() {
    let fixture = Fixture::pcm16();
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
        1024 * 1024,
    );
    let mut reader = VerifiedWavReader::open(&fixture.0, limits).expect("verified source");
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
    let asset = match editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "cancel-source.wav".into(),
            sample_rate: 48_000,
            frames: 4096,
        }))
        .expect("asset")
    {
        Created::Asset(asset) => asset,
        other => panic!("unexpected asset result: {other:?}"),
    };
    let key = StreamSourceKey::new(93, asset);
    let metadata = StreamedSourceMetadata::new(
        key,
        48_000,
        48_000,
        4096,
        4096,
        IDENTITY_CONVERSION,
        *reader.fingerprint(),
    )
    .expect("source metadata");
    let kernel = ResampleKernel::new(48_000, 48_000).expect("identity kernel");
    let plan = ResamplePlan::with_kernel(kernel, 4096, 4096, 4096, hex_engine::STREAM_PAGE_FRAMES)
        .expect("identity plan");
    let mut source = Source {
        playback_window: Default::default(),
        definition: SourceDefinition::new(fixture.0.clone(), metadata, limits),
        asset_index: 0,
        plan,
        pitch: None,
        repitch: None,
    };
    let key = PageKey {
        source: key,
        page_index: 0,
    };
    let mut page = PageBuffer::new().expect("page buffer");
    let mut scratch = vec![[0.0; 2]; 8192];
    let cancelled = AtomicBool::new(true);
    assert_eq!(
        render_page(
            &mut source,
            &mut reader,
            key,
            &mut page,
            RenderScratch {
                source: &mut scratch,
                pitch: &mut [],
            },
            &cancelled,
            None,
        ),
        Err(StreamFailureKind::Cancelled),
    );
    assert_eq!(page.key, None);
    assert_eq!(page.valid_frames, 0);
    assert!(page.frames.iter().all(|frame| *frame == [0.0; 2]));
}

#[test]
fn full_ready_queue_retains_page_ownership_until_drain() {
    let source = StreamSourceKey::new(94, {
        let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
        match editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "ready-queue-test.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            }))
            .expect("asset")
        {
            Created::Asset(asset) => asset,
            other => panic!("unexpected asset result: {other:?}"),
        }
    });
    let make_page = |index| {
        let mut page = PageBuffer::new().expect("page buffer");
        page.key = Some(
            PageKey {
                source,
                page_index: index,
            }
            .into(),
        );
        page.valid_frames = 1;
        page.frames[0] = [index as f32, -(index as f32)];
        page
    };
    let (mut ready, mut ready_rx) = rtrb::RingBuffer::new(1);
    assert!(ready.push(make_page(1)).is_ok());
    let mut held = vec![make_page(2), make_page(3)];
    let held_capacity = held.capacity();
    flush_held_pages(&mut held, &mut ready);
    assert_eq!(held.len(), 2);
    assert_eq!(held.capacity(), held_capacity);
    let queued = ready_rx.pop().expect("sentinel page");
    assert_eq!(
        queued.key,
        Some(
            PageKey {
                source,
                page_index: 1
            }
            .into()
        )
    );

    flush_held_pages(&mut held, &mut ready);
    assert_eq!(held.len(), 1);
    assert_eq!(held.capacity(), held_capacity);
    let first_recovered = ready_rx.pop().expect("first retained page");
    flush_held_pages(&mut held, &mut ready);
    assert!(held.is_empty());
    assert_eq!(held.capacity(), held_capacity);
    let second_recovered = ready_rx.pop().expect("second retained page");
    let mut recovered = [first_recovered, second_recovered];
    recovered.sort_by_key(|page| page.key.map(|key| key.page_index));
    assert_eq!(
        recovered[0].key,
        Some(
            PageKey {
                source,
                page_index: 2
            }
            .into()
        )
    );
    assert_eq!(
        recovered[1].key,
        Some(
            PageKey {
                source,
                page_index: 3
            }
            .into()
        )
    );
    assert_eq!(recovered[0].frames[0], [2.0, -2.0]);
    assert_eq!(recovered[1].frames[0], [3.0, -3.0]);
    assert!(ready_rx.pop().is_err());
}

#[test]
fn full_failure_queue_retains_copy_events_until_drain() {
    let key = StreamSourceKey::new(95, {
        let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
        match editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: "failure-queue-test.wav".into(),
                sample_rate: 48_000,
                frames: 4096,
            }))
            .expect("asset")
        {
            Created::Asset(asset) => asset,
            other => panic!("unexpected asset result: {other:?}"),
        }
    });
    let failures = [
        StreamFailure {
            key: key.into(),
            page_index: 1,
            kind: StreamFailureKind::SourceChanged,
        },
        StreamFailure {
            key: key.into(),
            page_index: 2,
            kind: StreamFailureKind::Cancelled,
        },
        StreamFailure {
            key: key.into(),
            page_index: 3,
            kind: StreamFailureKind::CapacityExhausted,
        },
    ];
    let (mut queue, mut queue_rx) = rtrb::RingBuffer::new(1);
    assert!(queue.push(failures[0]).is_ok());
    let mut held = vec![failures[1], failures[2]];
    let held_capacity = held.capacity();
    flush_held_failures(&mut held, &mut queue);
    assert_eq!(held, failures[1..]);
    assert_eq!(held.capacity(), held_capacity);
    assert_eq!(queue_rx.pop(), Ok(failures[0]));

    flush_held_failures(&mut held, &mut queue);
    assert_eq!(held.len(), 1);
    assert_eq!(held.capacity(), held_capacity);
    let first_recovered = queue_rx.pop().expect("first retained event");
    flush_held_failures(&mut held, &mut queue);
    assert!(held.is_empty());
    assert_eq!(held.capacity(), held_capacity);
    let second_recovered = queue_rx.pop().expect("second retained event");
    let mut recovered = [first_recovered, second_recovered];
    recovered.sort_by_key(|failure| failure.page_index);
    assert_eq!(recovered, failures[1..]);
    assert!(queue_rx.pop().is_err());
}

/// Catalog rebuild read cost: a pre-verified manifest reopens the source
/// from its header page; a changed file is refused rather than re-hashed.
#[test]
fn catalog_rebuild_reuses_a_captured_manifest_and_refuses_a_changed_file() {
    const FRAMES: u16 = 32_767; // The fixture maximum: three raw pages.
    let fixture = Fixture::pcm16_frames(FRAMES);
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, u64::from(FRAMES), 128, 8192),
        1024 * 1024,
    );
    let verified = VerifiedWavReader::open(&fixture.0, limits).expect("verified source");
    // Three hashed pages; header is verified inline on page 0 without re-reading.
    assert_eq!(verified.raw_page_reads(), 3);
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "rebuild-source.wav".into(),
            sample_rate: 48_000,
            frames: u64::from(FRAMES),
        }))
        .expect("asset")
    else {
        panic!("asset fixture");
    };
    let metadata = StreamedSourceMetadata::new(
        StreamSourceKey::new(95, asset),
        48_000,
        48_000,
        u64::from(FRAMES),
        u64::from(FRAMES),
        IDENTITY_CONVERSION,
        *verified.fingerprint(),
    )
    .expect("source metadata");
    let definition = || {
        SourceDefinition::new(fixture.0.clone(), metadata.clone(), limits)
            .with_verified_manifest(verified.manifest().clone())
    };
    let config = StreamConfig::initial();
    let mut scratch = vec![[0.0; 2]; config.source_scratch_frames];
    let stop = AtomicBool::new(false);
    let (sources, pool, _, data) =
        build_catalog(&config, vec![definition()], &mut scratch, 0, &stop).expect("rebuild");
    let manifest_data =
        verified.page_manifest_bytes() + hex_media::VerifiedWavManifest::owner_payload_bytes();
    assert_eq!(data.manifests, manifest_data);
    assert_eq!(
        pool.raw_page_reads(sources[0].asset_index),
        1,
        "an unchanged pre-verified source reads only its header page"
    );
    // Two readers may share immutable manifest DATA; reserve it per reader
    // rather than omitting the sized owner or inferring exclusive custody.
    let mut second = definition();
    second.metadata = StreamedSourceMetadata::new(
        StreamSourceKey::new(96, asset),
        48_000,
        48_000,
        u64::from(FRAMES),
        u64::from(FRAMES),
        IDENTITY_CONVERSION,
        *verified.fingerprint(),
    )
    .unwrap();
    second.key = second.metadata.key();
    let definitions = vec![definition(), second];
    let mut shared_config = config;
    shared_config.max_manifest_bytes = 2 * verified.page_manifest_bytes();
    let mut short = shared_config;
    short.max_manifest_bytes -= 1;
    assert!(matches!(
        build_catalog(&short, definitions.clone(), &mut scratch, 0, &stop),
        Err(StreamFailureKind::CapacityExhausted)
    ));
    let (bound, _) =
        preparation_data_bound(shared_config, &definitions, definitions.capacity()).unwrap();
    let (shared, shared_pool, footprint, data) =
        build_catalog(&shared_config, definitions, &mut scratch, 0, &stop).unwrap();
    assert_eq!(data.manifests, 2 * manifest_data);
    assert_eq!(footprint.manifest_bytes, 2 * verified.page_manifest_bytes());
    assert_eq!(shared[0].asset_index, shared[1].asset_index);
    assert_eq!(shared_pool.open_reader_count(), 1);
    assert!(std::ptr::eq(
        shared_pool.page_digests(shared[0].asset_index).as_ptr(),
        shared_pool.page_digests(shared[1].asset_index).as_ptr(),
    ));
    assert!(data.bytes().unwrap() <= bound);
    drop((shared, shared_pool));
    // Without a manifest the same rebuild hashes every page.
    let (sources, pool, _, _) = build_catalog(
        &config,
        vec![SourceDefinition::new(
            fixture.0.clone(),
            metadata.clone(),
            limits,
        )],
        &mut scratch,
        0,
        &stop,
    )
    .expect("full rebuild");
    assert_eq!(pool.raw_page_reads(sources[0].asset_index), 3);
    drop((sources, pool));
    // A touched but byte-identical file fails the identity check and is
    // re-hashed in full, which still matches the expected fingerprint.
    let mut file = OpenOptions::new()
        .write(true)
        .open(&fixture.0)
        .expect("open for mutation");
    let modified = file.metadata().unwrap().modified().unwrap();
    let touch = |file: &fs::File, seconds| {
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(modified + std::time::Duration::from_secs(seconds)),
        )
        .unwrap()
    };
    touch(&file, 5);
    let (sources, pool, _, _) = build_catalog(&config, vec![definition()], &mut scratch, 0, &stop)
        .expect("touched rebuild");
    assert_eq!(pool.raw_page_reads(sources[0].asset_index), 3);
    drop(pool);
    // A cached raw page keeps its exact conversion and source identity.
    let mut sources = sources;
    let source = &mut sources[0];
    let identity = hex_media::SourceFileIdentity::observe(&fixture.0)
        .unwrap()
        .unwrap();
    let key = PageKey {
        source: metadata.key(),
        page_index: 7,
    };
    let mut page = PageBuffer::new().unwrap();
    for rate in [44100, 48000] {
        let mut writer = hex_storage::playback_cache::PlaybackWriter::new(
            hex_storage::playback_cache::PlaybackKey {
                fingerprint: metadata.fingerprint(),
                frames: u64::from(FRAMES),
                rate,
                conversion: 0,
            },
        )
        .unwrap();
        let pcm = vec![[0.125, -0.25]; usize::from(FRAMES)];
        for chunk in pcm.chunks(4096) {
            writer.append(chunk).unwrap();
        }
        source.definition.playback_cache = Some((identity, writer.finish().unwrap()));
        let result = render::cached_page(source, key, &mut page, &stop);
        if rate == 44100 {
            assert_eq!(result, None);
        } else {
            assert_eq!(result, Some(Ok(())));
            assert_eq!(page.valid_frames, 4095);
            assert_eq!(page.frames[4094], pcm[0]);
            assert_eq!(page.frames[4095], [0.; 2]);
        }
    }
    // A content change on disk is refused.
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(100)).unwrap();
    file.write_all(&[0x55, 0x55]).unwrap();
    touch(&file, 10);
    assert_eq!(
        render::cached_page(source, key, &mut page, &stop),
        Some(Err(StreamFailureKind::SourceChanged))
    );
    assert!(matches!(
        build_catalog(&config, vec![definition()], &mut scratch, 0, &stop),
        Err(StreamFailureKind::SourceChanged)
    ));
}

#[test]
fn reader_pool_shares_derived_sources_and_caps_open_fds_below_macos_rlimit() {
    const DISTINCT_FILES: usize = 270;
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 4096, 128, 8192),
        1024 * 1024,
    );
    let mut fixtures = Vec::with_capacity(DISTINCT_FILES);
    let mut definitions = Vec::with_capacity(DISTINCT_FILES + 2);
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let mut first_raw = None;
    for index in 0..DISTINCT_FILES {
        let fixture = Fixture::pcm16_frames(64);
        let verified = VerifiedWavReader::open(&fixture.0, limits).unwrap();
        let Created::Asset(asset) = editor
            .execute(Command::from(hex_project::ClipCommand::AddAsset {
                path: format!("pool-{index}.wav").into(),
                sample_rate: 48_000,
                frames: 64,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let metadata = StreamedSourceMetadata::new(
            StreamSourceKey::new(index as u64 + 1, asset),
            48_000,
            48_000,
            64,
            64,
            IDENTITY_CONVERSION,
            *verified.fingerprint(),
        )
        .unwrap();
        let manifest = verified.manifest().clone();
        drop(verified);
        if index == 0 {
            first_raw = Some((fixture.0.clone(), metadata.clone(), manifest.clone()));
        }
        definitions.push(
            SourceDefinition::new(fixture.0.clone(), metadata, limits)
                .with_verified_manifest(manifest),
        );
        fixtures.push(fixture);
    }
    // Add two pitched derived clips of asset 0; they must share asset 0's
    // underlying ReaderPool entry rather than opening duplicate FDs.
    let (first_path, first_meta, first_manifest) = first_raw.unwrap();
    for cents in [200, -300] {
        let pitched = first_meta
            .with_plain_pitch(cents, hex_project::WarpResampler::V2)
            .unwrap();
        definitions.push(
            SourceDefinition::new(first_path.clone(), pitched, limits)
                .with_verified_manifest(first_manifest.clone()),
        );
    }

    let config = StreamConfig::initial();
    let mut scratch = vec![[0.0; 2]; config.source_scratch_frames];
    let mut pitch_scratch = vec![[0.0; 2]; PITCH_SCRATCH_FRAMES];
    let stop = AtomicBool::new(false);
    let (mut sources, mut pool, footprint, _) = build_catalog(
        &config,
        definitions,
        &mut scratch,
        pitch_scratch.capacity(),
        &stop,
    )
    .expect("270+ sources must build without hitting macOS RLIMIT_NOFILE = 256");

    assert_eq!(sources.len(), DISTINCT_FILES + 2);
    assert_eq!(pool.asset_count(), DISTINCT_FILES);
    assert!(
        pool.open_reader_count() <= MAX_OPEN_STREAM_READERS,
        "open readers {} exceeded cap {}",
        pool.open_reader_count(),
        MAX_OPEN_STREAM_READERS
    );
    assert_eq!(
        footprint.verified_reader_scratch_bytes,
        MAX_OPEN_STREAM_READERS * hex_media::VERIFIED_WAV_PAGE_BYTES
    );
    // Derived pitched clips of asset 0 share its exact AssetEntry.
    let asset0_sources: Vec<_> = sources
        .iter()
        .filter(|s| s.definition.path == first_path)
        .collect();
    assert_eq!(asset0_sources.len(), 3);
    assert_eq!(asset0_sources[0].asset_index, asset0_sources[1].asset_index);
    assert_eq!(asset0_sources[0].asset_index, asset0_sources[2].asset_index);

    // Rendering from an evicted early source reopens under its pinned
    // manifest while keeping open_reader_count strictly capped.
    let first_idx = sources
        .iter()
        .position(|s| s.definition.path == first_path && s.pitch.is_none())
        .unwrap();
    let key = sources[first_idx].definition.key;
    let mut page = PageBuffer::new().unwrap();
    let reader = pool
        .reader_mut(sources[first_idx].asset_index, &stop)
        .expect("reopen evicted source");
    render_page(
        &mut sources[first_idx],
        reader,
        PageKey {
            source: key,
            page_index: 0,
        },
        &mut page,
        RenderScratch {
            source: &mut scratch,
            pitch: &mut pitch_scratch,
        },
        &stop,
        None,
    )
    .expect("render reopened page");
    assert!(pool.open_reader_count() <= MAX_OPEN_STREAM_READERS);
    assert_eq!(page.valid_frames, 64);
    assert_eq!(page.frames[1], [1.0 / 32768.0, -1.0 / 32768.0]);
    drop((sources, pool, fixtures));
}

#[test]
fn held_failures_backpressure_blocks_granular_polling_and_preserves_capacity() {
    let fixture = Fixture::pcm16_frames(8192);
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 8192, 128, 8192),
        1024 * 1024,
    );
    let reader = VerifiedWavReader::open(&fixture.0, limits).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "granular-bp.wav".into(),
            sample_rate: 48_000,
            frames: 8192,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let raw = StreamedSourceMetadata::new(
        StreamSourceKey::new(120, asset),
        48_000,
        48_000,
        8192,
        8192,
        IDENTITY_CONVERSION,
        *reader.fingerprint(),
    )
    .unwrap();
    let region = hex_warp::SourceRegion::new(8192, 0, 8192, 0, false, vec![]).unwrap();
    let map = hex_warp::TimeMap::new(
        vec![hex_warp::MapSegment {
            output_start: 0,
            output_end: 8192,
            source_start_q32: 0,
            source_end_q32: 8192_i128 << 32,
        }],
        8192,
    )
    .unwrap();
    let root = hex_engine::audio_transform::StreamedGranularRoot::new_warped(
        &raw,
        region,
        map,
        hex_warp::Mode::Tones { grain_ms: 30 },
        0,
        Resampler::V2,
        Vec::new(),
    )
    .unwrap();
    let kernel = ResampleKernel::new(48_000, 48_000).unwrap();
    let plan = ResamplePlan::with_kernel(kernel, 8192, 8192, 8192, hex_engine::STREAM_PAGE_FRAMES)
        .unwrap();
    let granular_source = crate::VerifiedGranularSource::prepare_from_reader_on_control(
        raw,
        root,
        reader,
        plan,
        crate::GranularSourcePreparationLimits {
            source_scratch_frames: 8192,
            checkpoint_entries: 4,
            checkpoint_budget: 2 * 1024 * 1024,
            max_processing_bytes: 8 * 1024 * 1024,
            max_construction_peak_bytes: hex_warp::MAX_SCRATCH_BYTES * 3,
        },
        || false,
    )
    .unwrap();
    let gkey = granular_source.metadata().key();
    let bank = crate::GranularWorkerBank::try_new_on_control(
        vec![granular_source],
        crate::GranularBankAllowance {
            max_sources: 4,
            max_data_bytes: 32 * 1024 * 1024,
        },
    )
    .unwrap();
    let mut config = StreamConfig::with_pool_pages(4);
    config.request_capacity = 2;
    let allowance = crate::GranularWorkerAllowance {
        max_data_bytes: 64 * 1024 * 1024,
        max_shared_handles: 64,
    };
    let prepared = granular::PreparedGranular::new(bank, config, allowance).unwrap();
    let signal = Arc::new(WorkerSignal::new());
    let mut routing = prepared
        .start(&AtomicBool::new(false), Some(Arc::clone(&signal)))
        .unwrap();
    let before = signal.current_epoch();

    // Submit an out-of-range page (page_index 999) so the granular worker
    // produces a failure outcome.
    let page = PageBuffer::new().unwrap();
    let frames = page.frames.as_ptr();
    routing
        .submit(
            crate::ResourcePageKey {
                source: gkey.into(),
                page_index: 999,
            },
            page,
        )
        .ok()
        .expect("submit out-of-range granular page");
    // This worker is the only publisher. Its wake follows the result ring write.
    let deadline = Instant::now() + Duration::from_secs(2);
    while signal.current_epoch() == before {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("granular failure was not published");
        signal.wait_event(before, Some(remaining));
    }
    assert!(!routing.faulted());

    // Fill the failure queue and pre-populate `held_failures` to its exact
    // pre-reserved capacity; polling under backpressure must not poll
    // granular outcomes or grow `held_failures`.
    let (mut ready_tx, _ready_rx) = rtrb::RingBuffer::new(1);
    let (mut failure_tx, mut failure_rx) = rtrb::RingBuffer::new(1);
    let sentinel = StreamFailure {
        key: gkey.into(),
        page_index: 0,
        kind: StreamFailureKind::Cancelled,
    };
    failure_tx.push(sentinel).unwrap();
    let mut held_pages = Vec::with_capacity(4);
    let mut held_failures = Vec::new();
    held_failures.try_reserve_exact(1).unwrap();
    held_failures.push(sentinel);
    let reserved_cap = held_failures.capacity();
    let mut free_pages = Vec::with_capacity(4);

    // With `held_failures` non-empty, `poll_granular_outcomes` must return
    // false immediately without pulling the failure from `routing` or
    // growing `held_failures`.
    assert!(!poll_granular_outcomes(
        &mut routing,
        4,
        &mut ready_tx,
        &mut failure_tx,
        &mut held_pages,
        &mut held_failures,
        &mut free_pages,
    ));
    assert_eq!(held_failures.len(), 1);
    assert_eq!(held_failures.capacity(), reserved_cap);
    assert!(free_pages.is_empty());

    // Drain the backpressure; now polling retrieves the granular failure
    // and returns the loaned page cleanly.
    assert_eq!(failure_rx.pop(), Ok(sentinel));
    flush_held_failures(&mut held_failures, &mut failure_tx);
    assert!(held_failures.is_empty());
    assert_eq!(failure_rx.pop(), Ok(sentinel));
    assert!(poll_granular_outcomes(
        &mut routing,
        4,
        &mut ready_tx,
        &mut failure_tx,
        &mut held_pages,
        &mut held_failures,
        &mut free_pages,
    ));
    assert_eq!(
        failure_rx.pop(),
        Ok(StreamFailure {
            page_index: 999,
            kind: StreamFailureKind::DecodeFailed,
            ..sentinel
        })
    );
    assert!(failure_rx.is_empty());
    assert!(held_failures.is_empty());
    assert!(!routing.has_active_loans());
    assert_eq!(free_pages.len(), 1);
    routing.stop_into(&mut free_pages).unwrap();
    assert_eq!(free_pages.len(), 1);
    assert_eq!(free_pages[0].frames.as_ptr(), frames);
}

#[test]
fn granular_routing_supersedes_active_replay_on_seek_jump_but_keeps_lookahead() {
    let fixture = Fixture::pcm16_frames(32_767);
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 32_767, 128, 32_768),
        1024 * 1024,
    );
    let reader = VerifiedWavReader::open(&fixture.0, limits).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "granular-seek.wav".into(),
            sample_rate: 48_000,
            frames: 32_767,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let raw = StreamedSourceMetadata::new(
        StreamSourceKey::new(121, asset),
        48_000,
        48_000,
        32_767,
        32_767,
        IDENTITY_CONVERSION,
        *reader.fingerprint(),
    )
    .unwrap();
    let region = hex_warp::SourceRegion::new(32_767, 0, 32_767, 0, false, vec![]).unwrap();
    let map = hex_warp::TimeMap::new(
        vec![hex_warp::MapSegment {
            output_start: 0,
            output_end: 32_767,
            source_start_q32: 0,
            source_end_q32: 32_767_i128 << 32,
        }],
        32_767,
    )
    .unwrap();
    let root = hex_engine::audio_transform::StreamedGranularRoot::new_warped(
        &raw,
        region,
        map,
        hex_warp::Mode::Tones { grain_ms: 30 },
        0,
        Resampler::V2,
        Vec::new(),
    )
    .unwrap();
    let kernel = ResampleKernel::new(48_000, 48_000).unwrap();
    let plan = ResamplePlan::with_kernel(
        kernel,
        32_767,
        32_767,
        32_767,
        hex_engine::STREAM_PAGE_FRAMES,
    )
    .unwrap();
    let granular_source = crate::VerifiedGranularSource::prepare_from_reader_on_control(
        raw,
        root,
        reader,
        plan,
        crate::GranularSourcePreparationLimits {
            source_scratch_frames: 32_768,
            checkpoint_entries: 4,
            checkpoint_budget: 2 * 1024 * 1024,
            max_processing_bytes: 8 * 1024 * 1024,
            max_construction_peak_bytes: hex_warp::MAX_SCRATCH_BYTES * 3,
        },
        || false,
    )
    .unwrap();
    let gkey = granular_source.metadata().key();
    let bank = crate::GranularWorkerBank::try_new_on_control(
        vec![granular_source],
        crate::GranularBankAllowance {
            max_sources: 4,
            max_data_bytes: 32 * 1024 * 1024,
        },
    )
    .unwrap();
    let config = StreamConfig::with_pool_pages(4);
    let allowance = crate::GranularWorkerAllowance {
        max_data_bytes: 64 * 1024 * 1024,
        max_shared_handles: 64,
    };
    let prepared = granular::PreparedGranular::new(bank, config, allowance).unwrap();
    let mut routing = prepared.start(&AtomicBool::new(false), None).unwrap();
    assert_eq!(routing.current_epoch(), 1);

    // Start a segmented replay at page 6.
    let page = PageBuffer::new().unwrap();
    routing
        .submit(
            crate::ResourcePageKey {
                source: gkey.into(),
                page_index: 6,
            },
            page,
        )
        .ok()
        .expect("submit active page");
    assert!(!routing.can_submit());

    let (mut failure_tx, mut failure_rx) = rtrb::RingBuffer::new(8);
    let mut held_failures = Vec::with_capacity(8);

    // Sequential lookahead (+1) must NOT supersede the active loan.
    assert!(routing.defer_or_supersede(
        crate::ResourcePageKey {
            source: gkey.into(),
            page_index: 7,
        },
        &mut held_failures,
        &mut failure_tx,
    ));
    assert_eq!(routing.current_epoch(), 1);
    assert!(failure_rx.pop().is_err());

    // Jumping backward to page 0 (scrub/seek) MUST advance the demand epoch
    // via `supersede_on_control()`, cancel stale deferred page 7, and put
    // page 0 at the front of `deferred`.
    assert!(routing.defer_or_supersede(
        crate::ResourcePageKey {
            source: gkey.into(),
            page_index: 0,
        },
        &mut held_failures,
        &mut failure_tx,
    ));
    assert_eq!(routing.current_epoch(), 2);
    assert_eq!(
        failure_rx.pop(),
        Ok(StreamFailure {
            key: gkey.into(),
            page_index: 7,
            kind: StreamFailureKind::Cancelled,
        })
    );
    // The superseded active page 6 completes as Cancelled (never Ready).
    let deadline = Instant::now() + Duration::from_secs(2);
    let (reclaimed, status) = loop {
        if let Some(outcome) = routing.poll() {
            break outcome;
        }
        assert!(Instant::now() < deadline, "superseded loan did not cancel");
        std::thread::yield_now();
    };
    assert_eq!(status, Err(StreamFailureKind::Cancelled));
    // Both page classes can now run. Servicing the scalar page must leave
    // the jumped granular page in the FIFO for the next worker iteration.
    let scalar_key = crate::ResourcePageKey {
        source: hex_engine::ScalarSourceKey::new(1, 1, 1).unwrap().into(),
        page_index: 1,
    };
    let mut deferred_scalar = VecDeque::from([scalar_key]);
    assert_eq!(
        next_deferred_page(true, &mut deferred_scalar, Some(&mut routing)),
        Some(scalar_key)
    );
    assert_eq!(
        next_deferred_page(false, &mut deferred_scalar, Some(&mut routing)),
        Some(crate::ResourcePageKey {
            source: gkey.into(),
            page_index: 0
        })
    );
    let mut free_pages = vec![reclaimed];

    // Now submit the jumped target page 0 at epoch 2 and verify it completes Ready.
    let page0 = free_pages.pop().unwrap();
    routing
        .submit(
            crate::ResourcePageKey {
                source: gkey.into(),
                page_index: 0,
            },
            page0,
        )
        .ok()
        .expect("submit jumped page 0");
    let deadline = Instant::now() + Duration::from_secs(2);
    let (ready_page, ready_status) = loop {
        if let Some(outcome) = routing.poll() {
            break outcome;
        }
        assert!(Instant::now() < deadline, "jumped page 0 did not finish");
        std::thread::yield_now();
    };
    assert_eq!(ready_status, Ok(()));
    assert!(ready_page.valid_frames > 0);
    free_pages.push(ready_page);
    routing.stop_into(&mut free_pages).unwrap();
}

#[test]
fn idle_park_does_not_deadlock_active_granular_loans_or_held_outputs() {
    let signal = Arc::new(WorkerSignal::new());
    signal.set_idle_park(true);

    // 1. Bounded wait (`allow_indefinite_park = false`) must never park
    // indefinitely even when `idle_park` is set (protects held_pages/held_failures
    // and active granular loans).
    let mut backoff = signal::IdleBackoff::new();
    let seen = signal.current_epoch();
    let started = Instant::now();
    for _ in 0..10 {
        let _ = backoff.wait(&signal, seen, false);
    }
    assert!(
        started.elapsed() < Duration::from_millis(250),
        "bounded wait must return promptly even when idle_park is enabled"
    );

    // 2. Granular worker result publication wakes `parent_signal`, unblocking a
    // parent waiting on the condvar.
    let fixture = Fixture::pcm16_frames(32_767);
    let limits = VerifiedWavReaderLimits::new(
        WavReaderLimits::new(1024 * 1024, 32_767, 128, 32_768),
        1024 * 1024,
    );
    let reader = VerifiedWavReader::open(&fixture.0, limits).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "granular-wake.wav".into(),
            sample_rate: 48_000,
            frames: 32_767,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    let raw = StreamedSourceMetadata::new(
        StreamSourceKey::new(122, asset),
        48_000,
        48_000,
        32_767,
        32_767,
        IDENTITY_CONVERSION,
        *reader.fingerprint(),
    )
    .unwrap();
    let region = hex_warp::SourceRegion::new(32_767, 0, 32_767, 0, false, vec![]).unwrap();
    let map = hex_warp::TimeMap::new(
        vec![hex_warp::MapSegment {
            output_start: 0,
            output_end: 32_767,
            source_start_q32: 0,
            source_end_q32: 32_767_i128 << 32,
        }],
        32_767,
    )
    .unwrap();
    let root = hex_engine::audio_transform::StreamedGranularRoot::new_warped(
        &raw,
        region,
        map,
        hex_warp::Mode::Tones { grain_ms: 30 },
        0,
        Resampler::V2,
        Vec::new(),
    )
    .unwrap();
    let kernel = ResampleKernel::new(48_000, 48_000).unwrap();
    let plan = ResamplePlan::with_kernel(
        kernel,
        32_767,
        32_767,
        32_767,
        hex_engine::STREAM_PAGE_FRAMES,
    )
    .unwrap();
    let granular_source = crate::VerifiedGranularSource::prepare_from_reader_on_control(
        raw,
        root,
        reader,
        plan,
        crate::GranularSourcePreparationLimits {
            source_scratch_frames: 32_768,
            checkpoint_entries: 4,
            checkpoint_budget: 2 * 1024 * 1024,
            max_processing_bytes: 8 * 1024 * 1024,
            max_construction_peak_bytes: hex_warp::MAX_SCRATCH_BYTES * 3,
        },
        || false,
    )
    .unwrap();
    let gkey = granular_source.metadata().key();
    let bank = crate::GranularWorkerBank::try_new_on_control(
        vec![granular_source],
        crate::GranularBankAllowance {
            max_sources: 4,
            max_data_bytes: 32 * 1024 * 1024,
        },
    )
    .unwrap();
    let config = StreamConfig::with_pool_pages(4);
    let allowance = crate::GranularWorkerAllowance {
        max_data_bytes: 64 * 1024 * 1024,
        max_shared_handles: 64,
    };
    let prepared = granular::PreparedGranular::new(bank, config, allowance).unwrap();
    let mut routing = prepared
        .start(&AtomicBool::new(false), Some(Arc::clone(&signal)))
        .unwrap();

    let epoch_before = signal.current_epoch();
    let page = PageBuffer::new().unwrap();
    routing
        .submit(
            crate::ResourcePageKey {
                source: gkey.into(),
                page_index: 0,
            },
            page,
        )
        .ok()
        .expect("submit granular page");
    assert!(routing.has_active_loans());

    // Even an indefinite `wait_event(..., None)` under `idle_park = true` must
    // be woken immediately when the granular worker publishes the completed page.
    let epoch_after = signal.wait_event(epoch_before, None);
    assert_ne!(
        epoch_after, epoch_before,
        "granular worker result publication must wake parent WorkerSignal"
    );
    let (ready_page, ready_status) = routing.poll().expect("granular result ready after wake");
    assert_eq!(ready_status, Ok(()));
    assert!(!routing.has_active_loans());
    let mut free_pages = vec![ready_page];
    routing.stop_into(&mut free_pages).unwrap();
}
