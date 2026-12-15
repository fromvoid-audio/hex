mod common;

use common::TestTempDir;
use hex_media::{Limits, decode_wav_file};
use hex_project::{Command, Created, Editor, Project};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Output},
};

struct TempDir(TestTempDir);

impl TempDir {
    fn new() -> Self {
        Self(TestTempDir::new("hex-cli-project-tests"))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&48_000_u32.to_le_bytes());
    out.extend_from_slice(&96_000_u32.to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn run(directory: &Path, args: &[&str]) -> Output {
    ProcessCommand::new(env!("CARGO_BIN_EXE_hex-cli"))
        .current_dir(directory)
        .args(args)
        .output()
        .expect("run hex-cli")
}

#[test]
fn explicit_cli_export_range_stems_and_overwrite_preserve_previous_file() {
    let directory = TempDir::new();
    fs::write(
        directory.path().join("source.wav"),
        wav(&[16384, 8192, -8192]),
    )
    .unwrap();
    assert!(
        run(
            &directory.0,
            &["import-project", "source.wav", "project.hex"]
        )
        .status
        .success()
    );
    let project = hex_storage::load(directory.path().join("project.hex")).unwrap();
    let id = project.tracks()[0].id().value();
    let scope = format!("--stems={id}");
    let stems = run(
        &directory.0,
        &["export-project", "project.hex", "batch", "1", "3", &scope],
    );
    assert!(
        stems.status.success(),
        "{}",
        String::from_utf8_lossy(&stems.stderr)
    );
    let entries: Vec<_> = fs::read_dir(directory.path().join("batch"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    let data = fs::read(&entries[0]).unwrap();
    assert_eq!(data.len(), 52);
    let stem_sample = i16::from_le_bytes([data[44], data[45]]);
    assert!(
        (i32::from(stem_sample) - 8192).abs() <= 1,
        "dithered {stem_sample}"
    );
    fs::write(directory.path().join("existing.wav"), b"old recording").unwrap();
    let refusal = run(
        &directory.0,
        &["export-project", "project.hex", "existing.wav", "1", "3"],
    );
    assert!(!refusal.status.success());
    assert_eq!(
        fs::read(directory.path().join("existing.wav")).unwrap(),
        b"old recording"
    );
    let replaced = run(
        &directory.0,
        &[
            "export-project",
            "project.hex",
            "existing.wav",
            "1",
            "3",
            "--overwrite",
        ],
    );
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    let text = String::from_utf8(replaced.stdout).unwrap();
    let retained = text
        .lines()
        .find_map(|line| line.strip_prefix("previous file preserved at "))
        .expect("confirmed overwrite reports the retained file");
    let retained = directory.path().join(retained);
    assert_eq!(fs::read(&retained).unwrap(), b"old recording");
    let staging: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".hex-export-")
        })
        .collect();
    assert_eq!(staging, vec![retained]);
    // Main and stem files carry independent ±1 LSB TPDF dither streams.
    let replaced = fs::read(directory.path().join("existing.wav")).unwrap();
    assert_eq!(replaced.len(), data.len());
    for (main, stem) in replaced[44..]
        .chunks_exact(2)
        .zip(data[44..].chunks_exact(2))
    {
        let (main, stem) = (
            i16::from_le_bytes([main[0], main[1]]),
            i16::from_le_bytes([stem[0], stem[1]]),
        );
        assert!(
            (i32::from(main) - i32::from(stem)).abs() <= 2,
            "{main} vs {stem}"
        );
    }
    assert!(
        !run(
            &directory.0,
            &["export-project", "project.hex", "refused.wav", "3", "1"]
        )
        .status
        .success()
    );
    assert!(!directory.path().join("refused.wav").exists());
}

fn valid_project_with_missing_media(path: &str) -> Project {
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 2).expect("editor");
    let name = editor.project().next_default_track_name(0);
    match editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name,
            path: path.into(),
            sample_rate: 48_000,
            frames: 3,
        }))
        .expect("metadata import")
    {
        Created::Imported { .. } => editor.project().clone(),
        result => panic!("unexpected result: {result:?}"),
    }
}

#[test]
fn imports_and_renders_project_with_case_preserved_media_path() {
    let directory = TempDir::new();
    let source = "Source-MiXeD.WAV";
    fs::write(directory.path().join(source), wav(&[-16_384, 0, 16_384]))
        .expect("write wav fixture");

    let imported = run(
        &directory.0,
        &["import-project", source, "Session-MiXeD.hex"],
    );
    assert!(
        imported.status.success(),
        "{}{}",
        String::from_utf8_lossy(&imported.stdout),
        String::from_utf8_lossy(&imported.stderr)
    );
    let project =
        hex_storage::load(directory.path().join("Session-MiXeD.hex")).expect("load saved project");
    assert_eq!(project.sample_rate(), 48_000);
    assert_eq!(project.tracks().len(), 1);
    assert_eq!(project.tracks()[0].name(), "track 1");
    assert_eq!(
        project.assets().next().expect("asset").path(),
        fs::canonicalize(directory.path())
            .expect("canonical test path")
            .join(source)
    );
    assert_eq!(project.tracks()[0].clips()[0].duration(), 3);

    let rendered = run(
        &directory.0,
        &["render-project", "Session-MiXeD.hex", "Rendered-MiXeD.WAV"],
    );
    assert!(
        rendered.status.success(),
        "{}{}",
        String::from_utf8_lossy(&rendered.stdout),
        String::from_utf8_lossy(&rendered.stderr)
    );
    let output = decode_wav_file(
        directory.path().join("Rendered-MiXeD.WAV"),
        Limits::new(4096, 32),
    )
    .expect("decode rendered wav");
    assert_eq!(output.sample_rate(), 48_000);
    assert_eq!(output.frames(), 3);
    let samples = output.audio().frames();
    assert!(samples[0][0] < -0.4);
    assert_eq!(samples[1], [0.0, 0.0]);
    assert!(samples[2][0] > 0.4);
}

#[test]
fn missing_referenced_media_fails_before_creating_output() {
    let directory = TempDir::new();
    let project = valid_project_with_missing_media("Missing-MiXeD.WAV");
    hex_storage::save_new(directory.path().join("Missing.hex"), &project)
        .expect("save project metadata");
    let output_path = directory.path().join("Should-Not-Exist.wav");
    let result = run(
        &directory.0,
        &["render-project", "Missing.hex", "Should-Not-Exist.wav"],
    );
    assert!(!result.status.success());
    assert!(!output_path.exists());
    let error = String::from_utf8_lossy(&result.stderr).to_ascii_lowercase();
    assert!(error.contains("no such file or directory"), "{error}");
}

#[test]
fn both_project_import_and_render_refuse_overwrites() {
    let directory = TempDir::new();
    fs::write(directory.path().join("Source.wav"), wav(&[8_192, -8_192]))
        .expect("write wav fixture");
    fs::write(directory.path().join("Existing.hex"), b"keep project")
        .expect("write existing project");
    let import = run(
        &directory.0,
        &["import-project", "Source.wav", "Existing.hex"],
    );
    assert!(!import.status.success());
    assert_eq!(
        fs::read(directory.path().join("Existing.hex")).expect("read target"),
        b"keep project"
    );

    let created = run(
        &directory.0,
        &["import-project", "Source.wav", "Project.hex"],
    );
    assert!(created.status.success());
    fs::write(directory.path().join("Existing.wav"), b"keep audio").expect("write existing output");
    let render = run(
        &directory.0,
        &["render-project", "Project.hex", "Existing.wav"],
    );
    assert!(!render.status.success());
    assert_eq!(
        fs::read(directory.path().join("Existing.wav")).expect("read target"),
        b"keep audio"
    );
}

#[test]
fn command_usage_errors_are_lowercase_and_write_no_output() {
    let directory = TempDir::new();
    let result = run(&directory.0, &["render-project"]);
    assert!(!result.status.success());
    assert!(
        fs::read_dir(directory.path())
            .expect("list dir")
            .next()
            .is_none()
    );
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("usage: hex-cli render-project"));
    assert!(
        error
            .to_lowercase()
            .contains("usage: hex-cli render-project")
    );
}

#[test]
fn renders_converted_source_at_project_rate_and_refuses_changed_source_shape() {
    let directory = TempDir::new();
    let source = directory.path().join("Source.wav");
    let samples: Vec<i16> = (0..480).map(|i| ((i % 80) as i16 - 40) * 400).collect();
    fs::write(&source, wav(&samples)).expect("source WAV");
    let mut editor = Editor::new(Project::new(44_100).expect("project"), 4).expect("editor");
    editor
        .execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: "converted".into(),
                path: "Source.wav".into(),
                source_sample_rate: 48_000,
                source_frames: 480,
                playback_frames: 441,
                conversion_version: hex_project::SINC_CONVERSION_V1,
            },
        ))
        .expect("converted metadata");
    hex_storage::save_new(directory.path().join("Converted.hex"), editor.project()).expect("save");
    let rendered = run(
        directory.path(),
        &["render-project", "Converted.hex", "Rendered.wav"],
    );
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let output = decode_wav_file(
        directory.path().join("Rendered.wav"),
        Limits::new(4096, 441),
    )
    .expect("output");
    assert_eq!(output.sample_rate(), 44_100);
    assert_eq!(output.frames(), 441);
    let input = decode_wav_file(&source, Limits::new(4096, 480)).expect("source");
    let reference = hex_media::resample(
        input.audio(),
        44_100,
        hex_media::ResampleLimits {
            max_source_frames: 480,
            max_output_frames: 441,
        },
    )
    .expect("conversion reference");
    for (rendered, reference) in output.audio().frames().iter().zip(reference.frames()) {
        for channel in 0..2 {
            // Decode scale (1 LSB) plus rounding and ±1 LSB TPDF dither (1.5 LSB).
            assert!((rendered[channel] - reference[channel]).abs() <= 2.6 / 32_768.0);
        }
    }
    fs::write(&source, wav(&samples[..479])).expect("changed source");
    let refused = run(
        directory.path(),
        &["render-project", "Converted.hex", "Refused.wav"],
    );
    assert!(!refused.status.success());
    assert!(!directory.path().join("Refused.wav").exists());
}

#[test]
fn recovers_prior_project_elsewhere_with_original_media_origin_even_without_target() {
    let directory = TempDir::new();
    let original = directory.path().join("Original-MiXeD");
    let elsewhere = directory.path().join("Elsewhere");
    fs::create_dir(&original).expect("original directory");
    fs::create_dir(&elsewhere).expect("other directory");
    let target = original.join("Session.hex");
    let prior = valid_project_with_missing_media("Media/Drum-MiXeD.WAV");
    hex_storage::save_new(&target, &prior).expect("initial project");
    let (_, token) = hex_storage::load_with_token(&target).expect("initial token");
    hex_storage::replace_existing(&target, &token, &Project::new(44_100).expect("new project"))
        .expect("replacement");
    let backup = hex_storage::recovery_path(&target).expect("recovery path");
    let target_bytes = fs::read(&target).expect("target bytes");
    let backup_bytes = fs::read(&backup).expect("backup bytes");
    for output in ["Recovered.hex", "After-Deletion.hex"] {
        let result = run(
            &elsewhere,
            &["recover-project", "../Original-MiXeD/Session.hex", output],
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let restored = hex_storage::load(elsewhere.join(output)).expect("restored project");
        assert_eq!(restored.sample_rate(), prior.sample_rate());
        assert_eq!(restored.tracks(), prior.tracks());
        let media = restored.assets().next().expect("retained media").path();
        assert_eq!(
            media,
            fs::canonicalize(&elsewhere)
                .expect("working directory")
                .join("../Original-MiXeD/Media/Drum-MiXeD.WAV")
        );
        assert!(
            !media.exists(),
            "missing media does not prevent metadata recovery"
        );
        assert_eq!(fs::read(&backup).expect("unchanged backup"), backup_bytes);
        if output == "Recovered.hex" {
            assert_eq!(fs::read(&target).expect("unchanged target"), target_bytes);
            fs::remove_file(&target).expect("remove own fixture target");
        }
    }
    assert!(!target.exists());
}

#[test]
fn recovery_refuses_collisions_and_unknown_backups_without_mutating_inputs() {
    let directory = TempDir::new();
    let target = directory.path().join("Session.hex");
    hex_storage::save_new(&target, &Project::new(48_000).expect("project")).expect("initial save");
    let (_, token) = hex_storage::load_with_token(&target).expect("token");
    hex_storage::replace_existing(
        &target,
        &token,
        &Project::new(44_100).expect("next project"),
    )
    .expect("replacement");
    let backup = hex_storage::recovery_path(&target).expect("recovery path");
    let original = fs::read(&target).expect("target bytes");
    let retained = fs::read(&backup).expect("backup bytes");
    fs::write(directory.path().join("Existing.hex"), b"keep this").expect("existing destination");
    let collision = run(
        directory.path(),
        &["recover-project", "Session.hex", "Existing.hex"],
    );
    assert!(!collision.status.success());
    assert_eq!(
        fs::read(directory.path().join("Existing.hex")).expect("destination"),
        b"keep this"
    );
    assert_eq!(fs::read(&backup).expect("backup"), retained);
    fs::write(&backup, b"unknown backup format").expect("malformed fixture");
    let malformed = run(
        directory.path(),
        &["recover-project", "Session.hex", "New.hex"],
    );
    assert!(!malformed.status.success());
    assert!(!directory.path().join("New.hex").exists());
    assert_eq!(fs::read(&backup).expect("backup"), b"unknown backup format");
    assert_eq!(fs::read(&target).expect("target"), original);
}

#[test]
fn persisted_balance_and_master_gain_reach_the_shared_wav_renderer() {
    let directory = TempDir::new();
    let source = directory.path().join("Stereo-Input.WAV");
    fs::write(&source, wav(&[-8192, 4096, 16384])).expect("input WAV");
    let mut editor = Editor::new(Project::new(48_000).expect("project"), 4).expect("editor");
    let Created::Imported { track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "mix".into(),
            path: "Stereo-Input.WAV".into(),
            sample_rate: 48_000,
            frames: 3,
        }))
        .expect("import metadata")
    else {
        panic!("import result")
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::Balance {
            track,
            balance: 0.5,
        }))
        .expect("balance");
    editor
        .execute(Command::from(hex_project::TrackCommand::MasterGain {
            gain: 1.5,
        }))
        .expect("master");
    hex_storage::save_new(directory.path().join("Mix.hex"), editor.project()).expect("save mix");
    let result = run(
        directory.path(),
        &["render-project", "Mix.hex", "Mixed.wav"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let rendered = decode_wav_file(directory.path().join("Mixed.wav"), Limits::new(4096, 3))
        .expect("rendered WAV");
    let expected = [[-0.1875, -0.375], [0.09375, 0.1875], [0.375, 0.75]];
    for (actual, expected) in rendered.audio().frames().iter().zip(expected) {
        for channel in 0..2 {
            assert!((actual[channel] - expected[channel]).abs() <= 1.0 / 32768.0);
        }
    }
    assert_eq!(rendered.frames(), 3);
}

#[test]
fn path_bearing_errors_keep_the_exact_mixed_case_path() {
    let directory = TempDir::new();
    let project = directory.path().join("MiXeD Case").join("Huge.HEX");
    fs::create_dir(project.parent().unwrap()).expect("mixed-case directory");
    fs::File::create(&project)
        .and_then(|file| file.set_len(1 << 30))
        .expect("sparse oversized project");
    let output = directory.path().join("Out.wav");
    let result = ProcessCommand::new(env!("CARGO_BIN_EXE_hex-cli"))
        .arg("render-project")
        .arg(&project)
        .arg(&output)
        .output()
        .expect("run cli");
    assert!(!result.status.success());
    let stderr = String::from_utf8(result.stderr).expect("utf-8 stderr");
    assert!(
        stderr.contains(project.to_str().expect("utf-8 path")),
        "{stderr}"
    );
    assert!(!output.exists());
}

/// Save the imported one-track project with a default reverb on its track, so
/// the automatic export range must include the reverb's declared finite tail.
fn reverb_tail_project(directory: &Path) -> (Project, PathBuf) {
    fs::write(directory.join("source.wav"), wav(&[16_384, -8_192, 4_096])).unwrap();
    assert!(
        run(directory, &["import-project", "source.wav", "dry.hex"])
            .status
            .success()
    );
    let mut editor = Editor::new(hex_storage::load(directory.join("dry.hex")).unwrap(), 4).unwrap();
    let track = editor.project().tracks()[0].id();
    let state = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
        "hex.reverb",
    ))
    .unwrap();
    let Created::Device(_) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap()
    else {
        panic!("reverb")
    };
    hex_storage::save_new(directory.join("tail.hex"), editor.project()).unwrap();
    (editor.project().clone(), directory.join("source.wav"))
}

#[test]
fn render_project_includes_effect_tail_and_matches_canonical_export_bytes() {
    let directory = TempDir::new();
    let (project, source) = reverb_tail_project(directory.path());
    let rendered = run(&directory.0, &["render-project", "tail.hex", "cli.wav"]);
    assert!(
        rendered.status.success(),
        "{}",
        String::from_utf8_lossy(&rendered.stderr)
    );

    // The UI's ExportRange { frames: None } path for an ordinary in-memory project.
    let media = decode_wav_file(&source, Limits::new(4096, 3)).unwrap();
    let asset = project.assets().next().unwrap().id();
    let bank = std::collections::BTreeMap::from([(asset, media.audio().clone())]);
    let prepared = std::sync::Arc::new(
        hex_engine::PreparedRevision::prepare(
            &project,
            &bank,
            std::sync::Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let signal = hex_export::ExportSignal::Main;
    let frames =
        hex_export::controlled_frame_count(prepared.arrangement(), 0, None, &signal).unwrap();
    assert!(frames > 3, "reverb tail must extend past the 3-frame clip");
    let canonical = directory.path().join("canonical.wav");
    hex_export::render_prepared_controlled(
        &canonical,
        prepared,
        0,
        frames,
        signal,
        &hex_export::ExportControl::default(),
    )
    .unwrap();

    let cli = fs::read(directory.path().join("cli.wav")).unwrap();
    assert_eq!(u64::try_from(cli.len() - 44).unwrap(), frames * 4);
    assert_eq!(cli, fs::read(canonical).unwrap());
}

#[test]
fn export_project_overwrite_publishes_to_an_absent_destination() {
    let directory = TempDir::new();
    fs::write(directory.path().join("source.wav"), wav(&[8_192, -8_192])).unwrap();
    assert!(
        run(
            &directory.0,
            &["import-project", "source.wav", "project.hex"]
        )
        .status
        .success()
    );
    let result = run(
        &directory.0,
        &[
            "export-project",
            "project.hex",
            "new.wav",
            "0",
            "2",
            "--overwrite",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read(directory.path().join("new.wav")).unwrap().len(),
        52
    );
}

#[test]
fn export_project_format_option_writes_pcm24_and_float32_that_decode_to_the_render() {
    let directory = TempDir::new();
    fs::write(
        directory.path().join("source.wav"),
        wav(&[16_384, 8_192, -8_192]),
    )
    .unwrap();
    assert!(
        run(
            &directory.0,
            &["import-project", "source.wav", "project.hex"]
        )
        .status
        .success()
    );
    let id = hex_storage::load(directory.path().join("project.hex"))
        .unwrap()
        .tracks()[0]
        .id()
        .value();
    let stems = format!("--stems={id}");
    let export = |destination: &str, extra: &[&str]| {
        let mut args = vec!["export-project", "project.hex", destination, "0", "3"];
        args.extend_from_slice(extra);
        let result = run(&directory.0, &args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    export("float.wav", &["--format=float32"]);
    export("pcm24.wav", &["--overwrite", "--format=pcm24"]);
    export("stems", &["--format=float32", &stems]);
    let decode = |path: PathBuf| {
        decode_wav_file(path, Limits::new(4096, 3))
            .expect("decode export")
            .audio()
            .frames()
            .to_vec()
    };
    let float = decode(directory.path().join("float.wav"));
    // Float output is bit-exact: the 16-bit source values pass through at unity.
    assert_eq!(float, [[0.5, 0.5], [0.25, 0.25], [-0.25, -0.25]]);
    let pcm24 = decode(directory.path().join("pcm24.wav"));
    for (packed, exact) in pcm24.iter().flatten().zip(float.iter().flatten()) {
        assert!(
            (packed - exact).abs() <= 1.0 / 8_388_608.0,
            "{packed} not within one 24-bit lsb of {exact}"
        );
    }
    assert_eq!(
        fs::read(directory.path().join("pcm24.wav")).unwrap().len(),
        44 + 3 * 6
    );
    let stem = fs::read_dir(directory.path().join("stems"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .next()
        .unwrap();
    assert_eq!(decode(stem), float, "stems honour the selected format");
    let refused = run(
        &directory.0,
        &[
            "export-project",
            "project.hex",
            "bad.wav",
            "0",
            "3",
            "--format=pcm8",
        ],
    );
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("unknown export format"));
    assert!(!directory.path().join("bad.wav").exists());
}

#[test]
fn render_and_export_load_nested_retained_audio_roots() {
    let directory = TempDir::new();
    let first_wav = directory.path().join("first.wav");
    let second_wav = directory.path().join("second.wav");
    fs::write(&first_wav, wav(&[16384, 16384])).unwrap();
    fs::write(&second_wav, wav(&[-8192, -8192])).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported {
        track,
        clip: first_clip,
        ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: first_wav,
            sample_rate: 48_000,
            frames: 2,
        }))
        .unwrap()
    else {
        panic!("expected imported first clip");
    };
    let Created::Imported {
        track: second_track,
        clip: second_clip,
        ..
    } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "other".into(),
            path: second_wav,
            sample_rate: 48_000,
            frames: 2,
        }))
        .unwrap()
    else {
        panic!("expected imported second clip");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip: second_clip,
            track,
            start: 2,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::TrackCommand::RemoveTrack(
            second_track,
        )))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            first_clip,
            second_clip,
        ])))
        .unwrap();
    let unique_assets: std::collections::BTreeSet<_> = editor.project().tracks()[0].clips()[0]
        .referenced_assets()
        .collect();
    assert_eq!(
        unique_assets.len(),
        2,
        "grouped clip should reference both primary and nested retained audio assets"
    );
    hex_storage::save_new(directory.path().join("grouped.hex"), editor.project()).unwrap();

    let rendered = run(
        directory.path(),
        &["render-project", "grouped.hex", "rendered.wav"],
    );
    assert!(
        rendered.status.success(),
        "render-project failed: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let rendered_pcm =
        decode_wav_file(directory.path().join("rendered.wav"), Limits::new(4096, 16))
            .expect("decode rendered wav")
            .audio()
            .frames()
            .to_vec();
    assert_eq!(rendered_pcm.len(), 4);
    assert!((rendered_pcm[0][0] - 0.5).abs() < 1e-3);
    assert!((rendered_pcm[2][0] - (-0.25)).abs() < 1e-3);

    let exported = run(
        directory.path(),
        &[
            "export-project",
            "grouped.hex",
            "exported.wav",
            "0",
            "4",
            "--format=float32",
        ],
    );
    assert!(
        exported.status.success(),
        "export-project failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let exported_pcm =
        decode_wav_file(directory.path().join("exported.wav"), Limits::new(4096, 16))
            .expect("decode exported wav")
            .audio()
            .frames()
            .to_vec();
    assert_eq!(
        exported_pcm,
        [[0.5, 0.5], [0.5, 0.5], [-0.25, -0.25], [-0.25, -0.25]]
    );
}

#[test]
fn render_and_export_support_device_referenced_sampler_projects() {
    let directory = TempDir::new();
    let sample_wav = directory.path().join("sampler.wav");
    fs::write(&sample_wav, wav(&[16_384; 2048])).unwrap();

    let sampler_type =
        hex_engine::native_device_catalog_for_class(hex_engine::NativeDeviceClass::Instrument)
            .expect("registered instrument catalog")
            .into_iter()
            .find(|entry| entry.name == "sampler")
            .expect("sampler is registered")
            .type_id;
    let empty_sampler = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Instrument,
        sampler_type,
    )
    .expect("empty sampler default");
    let (template, source_slot) =
        hex_engine::sampler_replacement_template_on_control(&empty_sampler, 2048)
            .expect("sampler replacement template");

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "sampler".into(),
        }))
        .unwrap()
    else {
        panic!("expected midi track");
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                destination: hex_project::InstrumentLoadDestination::Track {
                    track,
                    placement: hex_project::InstrumentLoadPlacement::First,
                },
                path: sample_wav,
                sample_rate: 48_000,
                frames: 2048,
                state: template,
                source_slot,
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
        panic!("expected midi clip");
    };
    editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip,
            channel: 0,
            pitch: 60,
            velocity: 127,
            start: hex_project::BeatTime::ZERO,
            duration: hex_project::BeatTime::from_ratio(1, 2).unwrap(),
        }))
        .unwrap();
    hex_storage::save_new(directory.path().join("sampler.hex"), editor.project()).unwrap();

    let rendered = run(
        directory.path(),
        &["render-project", "sampler.hex", "rendered-sampler.wav"],
    );
    assert!(
        rendered.status.success(),
        "render-project failed: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let rendered_audio = hex_media::decode_audio_file(
        directory.path().join("rendered-sampler.wav"),
        Limits::new(8 * 1024 * 1024, 100_000),
    )
    .expect("decode rendered sampler wav");
    assert!(
        rendered_audio
            .audio()
            .frames()
            .iter()
            .any(|&[l, r]| l.abs() > 0.05 || r.abs() > 0.05),
        "expected audible Sampler output from render-project"
    );

    let exported = run(
        directory.path(),
        &[
            "export-project",
            "sampler.hex",
            "exported-sampler.flac",
            "0",
            "4096",
            "--format=flac24",
            "--sample-rate=44100",
            "--normalize-peak=-1.0",
        ],
    );
    assert!(
        exported.status.success(),
        "export-project failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let stdout = String::from_utf8_lossy(&exported.stdout);
    assert!(
        stdout.contains("applied normalization gain:"),
        "expected applied normalization gain in stdout: {stdout}"
    );
    let exported_audio = hex_media::decode_audio_file(
        directory.path().join("exported-sampler.flac"),
        Limits::new(8 * 1024 * 1024, 100_000),
    )
    .expect("decode exported sampler flac");
    assert_eq!(exported_audio.sample_rate(), 44_100);
    let peak = exported_audio
        .audio()
        .frames()
        .iter()
        .flat_map(|f| [f[0].abs(), f[1].abs()])
        .fold(0.0_f32, f32::max);
    let expected_peak = 10.0_f64.powf(-1.0 / 20.0) as f32;
    assert!(
        (peak - expected_peak).abs() < 0.01,
        "peak {peak} vs expected {expected_peak}"
    );
}

#[test]
fn export_project_streams_multi_page_audio_and_supports_flac_and_lufs() {
    let directory = TempDir::new();
    // 10,000 samples spans 3 stream pages (4096 + 4096 + 1808).
    let samples: Vec<i16> = (0..10_000)
        .map(|i| {
            let phase = 2.0 * std::f64::consts::PI * 1000.0 * (i as f64) / 48_000.0;
            (phase.sin() * 8192.0) as i16
        })
        .collect();
    fs::write(directory.path().join("long.wav"), wav(&samples)).unwrap();
    assert!(
        run(
            directory.path(),
            &["import-project", "long.wav", "long.hex"]
        )
        .status
        .success()
    );

    let out = run(
        directory.path(),
        &[
            "export-project",
            "long.hex",
            "long.flac",
            "0",
            "10000",
            "--format=flac16",
            "--normalize-lufs=-14.0",
            "--true-peak-ceiling=-1.0",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let decoded = hex_media::decode_audio_file(
        directory.path().join("long.flac"),
        Limits::new(8 * 1024 * 1024, 32_768),
    )
    .expect("decode streamed flac");
    assert_eq!(decoded.sample_rate(), 48_000);
    assert_eq!(decoded.frames(), 10_000);
    assert!(
        decoded
            .audio()
            .frames()
            .iter()
            .skip(5000)
            .any(|&[l, _]| l.abs() > 0.1),
        "second and third streamed pages must carry audio"
    );
}

#[test]
fn export_project_overwrite_refuses_input_project_and_source_media_including_aliases() {
    let directory = TempDir::new();
    let media_dir = directory.path().join("media");
    fs::create_dir_all(&media_dir).unwrap();
    let source = media_dir.join("source.wav");
    let source_bytes = wav(&[16_384; 16]);
    fs::write(&source, &source_bytes).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: PathBuf::from("media/source.wav"),
            sample_rate: 48_000,
            frames: 16,
        }))
        .unwrap();
    let project_path = directory.path().join("input.hex");
    hex_storage::save_new(&project_path, editor.project()).unwrap();
    let project_bytes = fs::read(&project_path).unwrap();

    let source_hardlink = directory.path().join("source-hardlink.wav");
    fs::hard_link(&source, &source_hardlink).unwrap();
    let project_hardlink = directory.path().join("input-hardlink.hex");
    fs::hard_link(&project_path, &project_hardlink).unwrap();

    #[cfg(unix)]
    let (alias_dir, source_via_alias, project_via_alias) = {
        let alias_dir = TempDir::new();
        let linked = alias_dir.path().join("linked");
        std::os::unix::fs::symlink(directory.path(), &linked).unwrap();
        let src_alias = linked.join("media").join("source.wav");
        let prj_alias = linked.join("input.hex");
        (alias_dir, src_alias, prj_alias)
    };
    #[cfg(unix)]
    let _keep_alias_dir = alias_dir;

    let snapshot_entries = |dir: &Path| -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let root_entries_before = snapshot_entries(directory.path());
    let media_entries_before = snapshot_entries(&media_dir);

    let protected = vec![
        (project_path.to_string_lossy().into_owned(), "input project"),
        (
            project_hardlink.to_string_lossy().into_owned(),
            "input project",
        ),
        (source.to_string_lossy().into_owned(), "source media"),
        (
            source_hardlink.to_string_lossy().into_owned(),
            "source media",
        ),
    ];
    #[cfg(unix)]
    let protected = {
        let mut protected = protected;
        protected.push((
            project_via_alias.to_string_lossy().into_owned(),
            "input project",
        ));
        protected.push((
            source_via_alias.to_string_lossy().into_owned(),
            "source media",
        ));
        protected
    };

    for (destination, expected) in protected {
        let output = run(
            directory.path(),
            &[
                "export-project",
                "input.hex",
                &destination,
                "0",
                "16",
                "--overwrite",
            ],
        );
        assert!(
            !output.status.success(),
            "expected refusal for destination {destination}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "expected {expected:?} in stderr: {stderr}"
        );
    }

    assert_eq!(fs::read(&project_path).unwrap(), project_bytes);
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    assert_eq!(snapshot_entries(directory.path()), root_entries_before);
    assert_eq!(snapshot_entries(&media_dir), media_entries_before);

    // An unrelated existing WAV remains replaceable with --overwrite and keeps its recovery copy.
    let unrelated = directory.path().join("unrelated.wav");
    let unrelated_before = b"previous unrelated wav";
    fs::write(&unrelated, unrelated_before).unwrap();
    let output = run(
        directory.path(),
        &[
            "export-project",
            "input.hex",
            "unrelated.wav",
            "0",
            "16",
            "--overwrite",
        ],
    );
    assert!(
        output.status.success(),
        "expected unrelated overwrite to succeed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let recovery_line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("previous file preserved at "))
        .expect("expected recovery copy announcement in stdout");
    let recovery_path = directory.path().join(recovery_line.trim());
    assert_eq!(fs::read(&recovery_path).unwrap(), unrelated_before);
}

#[test]
fn render_and_export_arrangement_with_distinct_session_only_audio_asset_from_outside_project_dir() {
    let project_dir = TempDir::new();
    let caller_dir = TempDir::new();
    let media_dir = project_dir.path().join("media");
    fs::create_dir_all(&media_dir).unwrap();

    let arrangement_wav = media_dir.join("arrangement.wav");
    fs::write(&arrangement_wav, wav(&[12_000; 128])).unwrap();
    let session_wav = media_dir.join("session_only.wav");
    fs::write(&session_wav, wav(&[-6_000; 128])).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { track, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: PathBuf::from("media/arrangement.wav"),
            sample_rate: 48_000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("expected imported audio track");
    };
    let baseline_project = project_dir.path().join("without-session.hex");
    hex_storage::save_new(&baseline_project, editor.project()).unwrap();

    let Created::Asset(session_asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: PathBuf::from("media/session_only.wav"),
            sample_rate: 48_000,
            frames: 128,
        }))
        .unwrap()
    else {
        panic!("expected session asset");
    };
    let Created::Scene(scene) = editor
        .execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "scene 1".into(),
        }))
        .unwrap()
    else {
        panic!("expected created scene");
    };
    editor
        .execute(Command::from(
            hex_project::ClipCommand::CreateSessionAudioClip {
                track,
                scene,
                name: "session clip".into(),
                asset: session_asset,
                source_start: 0,
                source_end: 128,
            },
        ))
        .unwrap();
    let session_project = project_dir.path().join("with-session.hex");
    hex_storage::save_new(&session_project, editor.project()).unwrap();

    let baseline_str = baseline_project.to_string_lossy().into_owned();
    let session_str = session_project.to_string_lossy().into_owned();

    // Invoke both render-project and export-project from outside the project directory.
    let render_base = caller_dir.path().join("render-base.wav");
    let render_session = caller_dir.path().join("render-session.wav");
    let export_base = caller_dir.path().join("export-base.wav");
    let export_session = caller_dir.path().join("export-session.wav");

    for (args, label) in [
        (
            vec![
                "render-project",
                &baseline_str,
                render_base.to_str().unwrap(),
            ],
            "render-project without session cell",
        ),
        (
            vec![
                "render-project",
                &session_str,
                render_session.to_str().unwrap(),
            ],
            "render-project with session cell",
        ),
        (
            vec![
                "export-project",
                &baseline_str,
                export_base.to_str().unwrap(),
                "0",
                "128",
            ],
            "export-project without session cell",
        ),
        (
            vec![
                "export-project",
                &session_str,
                export_session.to_str().unwrap(),
                "0",
                "128",
            ],
            "export-project with session cell",
        ),
    ] {
        let output = run(caller_dir.path(), &args);
        assert!(
            output.status.success(),
            "{label} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert_eq!(
        fs::read(&render_base).unwrap(),
        fs::read(&render_session).unwrap()
    );
    assert_eq!(
        fs::read(&export_base).unwrap(),
        fs::read(&export_session).unwrap()
    );

    // Missing Arrangement media still fails clearly without publishing output.
    fs::remove_file(&arrangement_wav).unwrap();
    let missing_render = caller_dir.path().join("missing-render.wav");
    let missing_export = caller_dir.path().join("missing-export.wav");
    for args in [
        vec![
            "render-project",
            &session_str,
            missing_render.to_str().unwrap(),
        ],
        vec![
            "export-project",
            &session_str,
            missing_export.to_str().unwrap(),
            "0",
            "128",
        ],
    ] {
        let output = run(caller_dir.path(), &args);
        assert!(!output.status.success());
    }
    assert!(!missing_render.exists());
    assert!(!missing_export.exists());
}

#[test]
fn render_and_export_support_frozen_tracks() {
    let directory = TempDir::new();
    let frozen_wav = directory.path().join("frozen-track.wav");
    fs::write(&frozen_wav, wav(&[16_384, 16_384, -8_192, -8_192])).unwrap();

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "frozen-synth".into(),
        }))
        .unwrap()
    else {
        panic!("expected track");
    };
    editor
        .execute(Command::from(hex_project::TrackCommand::FreezeTrack {
            track,
            path: frozen_wav,
            start: 0,
            duration: 4,
            frames: 4,
        }))
        .unwrap();
    hex_storage::save_new(directory.path().join("frozen.hex"), editor.project()).unwrap();

    let rendered = run(
        directory.path(),
        &["render-project", "frozen.hex", "rendered-frozen.wav"],
    );
    assert!(
        rendered.status.success(),
        "render-project failed: {}",
        String::from_utf8_lossy(&rendered.stderr)
    );
    let rendered_pcm = decode_wav_file(
        directory.path().join("rendered-frozen.wav"),
        Limits::new(4096, 16),
    )
    .expect("decode rendered frozen wav")
    .audio()
    .frames()
    .to_vec();
    assert_eq!(rendered_pcm.len(), 4);
    assert!((rendered_pcm[0][0] - 0.5).abs() < 1e-3);
    assert!((rendered_pcm[2][0] - (-0.25)).abs() < 1e-3);

    let exported = run(
        directory.path(),
        &[
            "export-project",
            "frozen.hex",
            "exported-frozen.wav",
            "0",
            "4",
            "--format=float32",
        ],
    );
    assert!(
        exported.status.success(),
        "export-project failed: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let stdout = String::from_utf8_lossy(&exported.stdout);
    assert!(
        stdout.contains("48000 hz"),
        "expected lowercase hz: {stdout}"
    );
    let exported_pcm = decode_wav_file(
        directory.path().join("exported-frozen.wav"),
        Limits::new(4096, 16),
    )
    .expect("decode exported frozen wav")
    .audio()
    .frames()
    .to_vec();
    assert_eq!(
        exported_pcm,
        [[0.5, 0.5], [0.5, 0.5], [-0.25, -0.25], [-0.25, -0.25]]
    );
}
