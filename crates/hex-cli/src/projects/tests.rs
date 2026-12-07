use super::export::{
    ExportScopeArg, ParsedExportArgs, listen_for_stdin_cancel, parse_export_args, parse_format,
    resolve_export_signal,
};
use super::pages::{CliExportPages, CliStreamSource};
use super::paths::{refuse_protected_destination, stream_reader_limits};
use super::prepare::load_and_prepare_project;
use crate::{UsageError, test_temp::TestTempDir};
use hex_engine::{MediaPages, STREAM_PAGE_FRAMES, StreamSourceKey};
use hex_export::{
    ExportControl, ExportError, ExportFormat, ExportNormalization, ExportOptions,
    PreparedExportPages,
};
use hex_media::VerifiedWavReader;
use hex_project::{Command, Editor, Project};
use std::{ffi::OsString, fs, path::PathBuf, sync::atomic::AtomicBool};

fn os_args(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

fn temp_dir(tag: &str) -> TestTempDir {
    TestTempDir::new(&format!("hex-cli-unit-{tag}"))
}

fn mono_wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[test]
fn format_option_names_map_to_export_formats_and_refuse_unknown_names() {
    assert_eq!(parse_format("pcm16").unwrap(), ExportFormat::Pcm16);
    assert_eq!(parse_format("pcm24").unwrap(), ExportFormat::Pcm24);
    assert_eq!(parse_format("float32").unwrap(), ExportFormat::Float32);
    assert_eq!(parse_format("flac16").unwrap(), ExportFormat::Flac16);
    assert_eq!(parse_format("flac24").unwrap(), ExportFormat::Flac24);
    assert_eq!(parse_format("flac").unwrap(), ExportFormat::Flac24);
    for name in ["", "PCM24", "pcm32", "float64", "FLAC", "mp3"] {
        assert!(parse_format(name).is_err(), "{name}");
    }
}

#[test]
fn export_flag_parsing_accepts_valid_options_and_rejects_conflicts() {
    let args = os_args(&[
        "export-project",
        "song.hex",
        "out.flac",
        "100",
        "500",
        "--tracks=1,2",
        "--format=flac24",
        "--sample-rate=44100",
        "--normalize-lufs=-14.0",
        "--true-peak-ceiling=-1.0",
        "--overwrite",
    ]);
    let parsed = parse_export_args(&args).unwrap();
    assert_eq!(
        parsed,
        ParsedExportArgs {
            start: 100,
            end: 500,
            frames: 400,
            scope: Some(ExportScopeArg::Tracks(vec![1, 2])),
            overwrite: true,
            format: ExportFormat::Flac24,
            options: ExportOptions {
                target_sample_rate: Some(44_100),
                normalization: ExportNormalization::Loudness {
                    target_lufs: -14.0,
                    true_peak_ceiling_dbfs: Some(-1.0),
                },
            },
        }
    );

    // Peak + loudness are mutually exclusive; ceiling requires loudness; range must be ordered.
    for bad in [
        vec!["export-project", "a.hex", "b.wav", "50", "50"],
        vec!["export-project", "a.hex", "b.wav", "60", "50"],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--true-peak-ceiling=-1.0",
        ],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--normalize-peak=-1.0",
            "--normalize-lufs=-14.0",
        ],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--overwrite",
            "--overwrite",
        ],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--sample-rate=1000",
        ],
        vec!["export-project", "a.hex", "b.wav", "0", "10", "--bogus"],
    ] {
        assert!(parse_export_args(&os_args(&bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn cli_export_pages_enforces_lru_eviction_pinning_and_miss_detection() {
    let dir = temp_dir("pages");
    let wav_path = dir.join("three-pages.wav");
    let total_frames = STREAM_PAGE_FRAMES * 3;
    let mut samples = vec![0_i16; total_frames];
    samples[0] = 4_096;
    samples[STREAM_PAGE_FRAMES] = 8_192;
    samples[STREAM_PAGE_FRAMES * 2] = 16_384;
    fs::write(&wav_path, mono_wav_bytes(&samples, 48_000)).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let hex_project::Created::Imported { asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "pages".into(),
            path: wav_path.clone(),
            sample_rate: 48_000,
            frames: total_frames as u64,
        }))
        .unwrap()
    else {
        panic!("imported fixture");
    };
    let key = StreamSourceKey::new(1, asset);
    let reader = VerifiedWavReader::open(&wav_path, stream_reader_limits()).unwrap();
    let source = CliStreamSource {
        key,
        reader,
        plan: None,
        playback_frames: total_frames as u64,
        source_scratch: Vec::new(),
    };
    let mut pages = CliExportPages::with_capacity(vec![source], 2);

    // Pin two pages to fill capacity; a third simultaneous pin must fail cleanly.
    pages.load_and_pin(key, 0).unwrap();
    pages.load_and_pin(key, 1).unwrap();
    assert!(pages.load_and_pin(key, 2).is_err());
    assert_eq!(pages.page(key, 0).unwrap().frames[0][0], 4_096.0 / 32_768.0);
    assert_eq!(pages.page(key, 1).unwrap().frames[0][0], 8_192.0 / 32_768.0);

    // Unpin via complete_chunk, touch page 0 (making page 1 LRU), then load page 2 -> evicts page 1.
    pages.complete_chunk().unwrap();
    pages.load_and_pin(key, 0).unwrap();
    pages.load_and_pin(key, 2).unwrap();
    assert_eq!(pages.page(key, 0).unwrap().frames[0][0], 4_096.0 / 32_768.0);
    assert_eq!(
        pages.page(key, 2).unwrap().frames[0][0],
        16_384.0 / 32_768.0
    );
    assert!(pages.page(key, 1).is_none());
    // The page miss above must fail complete_chunk so partial output is never published.
    assert!(pages.complete_chunk().is_err());
}

#[test]
fn refuse_protected_destination_blocks_project_and_source_media() {
    let dir = temp_dir("protected");
    let media = dir.join("source.wav");
    let project_path = dir.join("song.hex");
    fs::write(&media, mono_wav_bytes(&[1000; 16], 48_000)).unwrap();
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "a".into(),
            path: PathBuf::from("source.wav"),
            sample_rate: 48_000,
            frames: 16,
        }))
        .unwrap();
    hex_storage::save_new(&project_path, editor.project()).unwrap();

    assert!(refuse_protected_destination(&project_path, editor.project(), &project_path).is_err());
    assert!(refuse_protected_destination(&project_path, editor.project(), &media).is_err());
    let alias = dir.join(".").join("source.wav");
    assert!(refuse_protected_destination(&project_path, editor.project(), &alias).is_err());
    let safe_output = dir.join("export.wav");
    assert!(refuse_protected_destination(&project_path, editor.project(), &safe_output).is_ok());
}

#[test]
fn stdin_cancel_listener_continues_across_blank_and_stray_lines() {
    let control = ExportControl::default();
    let input = std::io::Cursor::new(b"\n   \nhello\ntypo\ncancel\nignored\n");
    listen_for_stdin_cancel(input, &control);
    assert!(control.is_cancelled());

    let no_cancel = ExportControl::default();
    listen_for_stdin_cancel(std::io::Cursor::new(b"\nfoo\nbar\n"), &no_cancel);
    assert!(!no_cancel.is_cancelled());

    // Overlong stray line (> 256 bytes) must not split into a fake cancel,
    // and a real cancel on the following line still cancels cleanly.
    let mut long_input = vec![b'a'; 300];
    long_input.extend_from_slice(b"cancel\n");
    let split_guard = ExportControl::default();
    listen_for_stdin_cancel(std::io::Cursor::new(long_input.clone()), &split_guard);
    assert!(!split_guard.is_cancelled());

    long_input.extend_from_slice(b"cancel\n");
    let after_long = ExportControl::default();
    listen_for_stdin_cancel(std::io::Cursor::new(long_input), &after_long);
    assert!(after_long.is_cancelled());
}

#[test]
fn cli_export_pages_scales_past_64_simultaneous_pages_for_dense_projects() {
    let dir = temp_dir("dense-pages");
    let wav_path = dir.join("dense.wav");
    let samples = vec![4_096_i16; STREAM_PAGE_FRAMES];
    fs::write(&wav_path, mono_wav_bytes(&samples, 48_000)).unwrap();

    let track_count = 80_usize;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), track_count + 1).unwrap();
    let mut sources = Vec::with_capacity(track_count);
    let mut keys = Vec::with_capacity(track_count);
    for index in 0..track_count {
        let hex_project::Created::Imported { asset, .. } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("track-{index}"),
                path: wav_path.clone(),
                sample_rate: 48_000,
                frames: STREAM_PAGE_FRAMES as u64,
            }))
            .unwrap()
        else {
            panic!("imported fixture");
        };
        let key = StreamSourceKey::new(1, asset);
        let reader = VerifiedWavReader::open(&wav_path, stream_reader_limits()).unwrap();
        sources.push(CliStreamSource {
            key,
            reader,
            plan: None,
            playback_frames: STREAM_PAGE_FRAMES as u64,
            source_scratch: Vec::new(),
        });
        keys.push(key);
    }
    let mut pages = CliExportPages::new(sources);
    for &key in &keys {
        pages.load_and_pin(key, 0).unwrap();
    }
    for &key in &keys {
        let page = pages
            .page(key, 0)
            .expect("pinned dense page must be present");
        assert_eq!(page.frames[0][0], 4_096.0 / 32_768.0);
    }
    pages.complete_chunk().unwrap();
}

#[test]
fn cli_export_pages_streams_192khz_asset_into_8khz_project() {
    use hex_media::{ResampleKernel, ResamplePlan, ResampleVersion};

    let dir = temp_dir("high-ratio-downsample");
    let wav_path = dir.join("192k.wav");
    // 100_000 source frames at 192 kHz yields > 4_096 output frames at 8 kHz (24x ratio),
    // requiring a ~98_688-frame source window (> 65_536) for page 0.
    let source_frames = 100_000_usize;
    let samples = vec![8_192_i16; source_frames];
    fs::write(&wav_path, mono_wav_bytes(&samples, 192_000)).unwrap();

    let kernel = ResampleKernel::with_version(192_000, 8_000, ResampleVersion::V1).unwrap();
    let plan = ResamplePlan::with_kernel(
        kernel,
        source_frames as u64,
        source_frames as u64,
        source_frames as u64,
        STREAM_PAGE_FRAMES,
    )
    .unwrap();
    let playback_frames = plan.output_frames();
    assert!(playback_frames > STREAM_PAGE_FRAMES as u64);

    let mut editor = Editor::new(Project::new(8_000).unwrap(), 1).unwrap();
    let hex_project::Created::Imported { asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "192k".into(),
            path: wav_path.clone(),
            sample_rate: 8_000,
            frames: playback_frames,
        }))
        .unwrap()
    else {
        panic!("imported fixture");
    };
    let key = StreamSourceKey::new(1, asset);
    let reader = VerifiedWavReader::open(&wav_path, stream_reader_limits()).unwrap();
    let source = CliStreamSource {
        key,
        reader,
        plan: Some(plan),
        playback_frames,
        source_scratch: Vec::new(),
    };
    let mut pages = CliExportPages::new(vec![source]);
    pages.load_and_pin(key, 0).unwrap();
    let page = pages
        .page(key, 0)
        .expect("192 kHz -> 8 kHz page 0 must load within stream window limit");
    assert!((page.frames[STREAM_PAGE_FRAMES / 2][0] - 0.25).abs() < 1e-2);
    pages.complete_chunk().unwrap();
}

#[test]
fn export_scope_rejects_invalid_ids_as_usage_error_and_deduplicates_stems_with_return_control() {
    // Non-numeric / empty scope lists fail during arg parsing with UsageError (exit 2).
    for bad in [
        vec!["export-project", "a.hex", "b.wav", "0", "10", "--tracks="],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--tracks=1,abc",
        ],
        vec!["export-project", "a.hex", "b.wav", "0", "10", "--returns="],
        vec!["export-project", "a.hex", "b.wav", "0", "10", "--stems=xyz"],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--no-returns",
        ],
        vec![
            "export-project",
            "a.hex",
            "b.wav",
            "0",
            "10",
            "--tracks=1",
            "--no-returns",
        ],
    ] {
        let err = parse_export_args(&os_args(&bad)).unwrap_err();
        assert!(
            err.is::<UsageError>(),
            "expected UsageError for {bad:?}, got {err}"
        );
    }

    // Deduplication and explicit --no-returns control on --stems.
    let parsed_with_returns = parse_export_args(&os_args(&[
        "export-project",
        "a.hex",
        "b.wav",
        "0",
        "10",
        "--stems=1,1,2,1",
    ]))
    .unwrap();
    assert_eq!(
        parsed_with_returns.scope,
        Some(ExportScopeArg::Stems {
            track_ids: vec![1, 2],
            include_returns: true,
        })
    );

    let parsed_no_returns = parse_export_args(&os_args(&[
        "export-project",
        "a.hex",
        "b.wav",
        "0",
        "10",
        "--stems=1,1",
        "--no-returns",
    ]))
    .unwrap();
    assert_eq!(
        parsed_no_returns.scope,
        Some(ExportScopeArg::Stems {
            track_ids: vec![1],
            include_returns: false,
        })
    );

    // Unknown track/return IDs against a loaded project return UsageError (exit 2).
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Track(track_id) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "lead".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
            name: "verb".into(),
        }))
        .unwrap();

    for scope in [
        ExportScopeArg::Tracks(vec![999]),
        ExportScopeArg::Returns(vec![999]),
        ExportScopeArg::Stems {
            track_ids: vec![999],
            include_returns: true,
        },
    ] {
        let err = resolve_export_signal(editor.project(), Some(scope)).unwrap_err();
        assert!(
            err.is::<UsageError>(),
            "expected UsageError for unknown id, got {err}"
        );
    }

    let with_ret = resolve_export_signal(
        editor.project(),
        Some(ExportScopeArg::Stems {
            track_ids: vec![track_id.value()],
            include_returns: true,
        }),
    )
    .unwrap();
    let hex_export::ExportSignal::Stems(stems_with_ret) = with_ret else {
        panic!("expected stems");
    };
    assert_eq!(stems_with_ret.len(), 2);

    let without_ret = resolve_export_signal(
        editor.project(),
        Some(ExportScopeArg::Stems {
            track_ids: vec![track_id.value()],
            include_returns: false,
        }),
    )
    .unwrap();
    let hex_export::ExportSignal::Stems(stems_without_ret) = without_ret else {
        panic!("expected stems");
    };
    assert_eq!(stems_without_ret.len(), 1);
}

#[test]
fn load_and_prepare_honors_cancel_and_render_wav_protects_source() {
    let dir = temp_dir("cancel-and-import");
    let wav_path = dir.join("source.wav");
    let project_path = dir.join("song.hex");
    fs::write(&wav_path, mono_wav_bytes(&[1000; 32], 48_000)).unwrap();
    super::import_project(&wav_path, &project_path).unwrap();

    let cancelled = AtomicBool::new(true);
    let err = load_and_prepare_project(&project_path, &cancelled)
        .err()
        .expect("cancelled prepare must abort");
    assert!(
        err.downcast_ref::<ExportError>()
            .is_some_and(|e| matches!(e, ExportError::Cancelled)),
        "expected ExportError::Cancelled, got {err}"
    );

    // render-wav refuses to overwrite its own input source and succeeds for a fresh destination.
    assert!(crate::import::render(&wav_path, &wav_path).is_err());
    let output_wav = dir.join("rendered.wav");
    crate::import::render(&wav_path, &output_wav).unwrap();
    assert!(output_wav.is_file());
}

#[test]
fn load_and_prepare_promotes_source_gain_envelope_clips_to_resident() {
    let dir = temp_dir("source-gain-envelope");
    let wav_path = dir.join("env.wav");
    let project_path = dir.join("env-song.hex");
    fs::write(&wav_path, mono_wav_bytes(&[8_192; 128], 48_000)).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let hex_project::Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "env".into(),
            path: wav_path,
            sample_rate: 48_000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("expected imported clip");
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::SetAudioClipSourceGain {
                clip,
                points: vec![
                    hex_project::SourceGainPoint {
                        frame: 0,
                        gain_q16: 1 << 15, // 0.5
                    },
                    hex_project::SourceGainPoint {
                        frame: 64,
                        gain_q16: 1 << 16, // 1.0
                    },
                ],
            },
        ))
        .unwrap();
    hex_storage::save_new(&project_path, editor.project()).unwrap();

    let cancel = AtomicBool::new(false);
    let prepared = load_and_prepare_project(&project_path, &cancel)
        .expect("clip with source_gain envelope must prepare cleanly via resident promotion");
    assert_eq!(prepared.project.tracks().len(), 1);
}
