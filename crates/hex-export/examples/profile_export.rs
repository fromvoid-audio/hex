//! Reproducible `--release` benchmark for `hex-export` post-processing
//! (ITU-R BS.1770-4 LUFS, 4x oversampled true-peak ceiling, peak/loudness
//! normalization) and WAV/FLAC block encoding.
//!
//! Run:
//!   cargo run --release -p hex-export --example profile_export

use hex_devices::SineTable;
use hex_engine::{Audio, Clip, Frame, PreparedRevision, Project, Track};
use hex_export::{
    ExportControl, ExportFormat, ExportJobSpec, ExportNormalization, ExportOptions, ExportSignal,
    Publication, measure_integrated_lufs, render_new, render_prepared_with_options,
};
use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

const SAMPLE_RATE: u32 = 48_000;
const DURATION_SECONDS: usize = 30;
const FRAMES: usize = SAMPLE_RATE as usize * DURATION_SECONDS;

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Dense multi-tone signal staying near full scale throughout (worst case for
/// true-peak envelope pruning: nearly every tile sits near peak amplitude).
fn dense_signal(frames: usize) -> Vec<Frame> {
    (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(SAMPLE_RATE);
            let l = 0.48 * (2.0 * PI * 997.0 * t).sin()
                + 0.34 * (2.0 * PI * 6_000.0 * t + 0.3).sin()
                + 0.14 * (2.0 * PI * 11_750.0 * t + 1.1).sin();
            let r = 0.46 * (2.0 * PI * 1_231.0 * t + 0.4).sin()
                + 0.36 * (2.0 * PI * 5_500.0 * t + 0.9).sin()
                + 0.14 * (2.0 * PI * 12_000.0 * t + 0.7).sin();
            [l as f32, r as f32]
        })
        .collect()
}

/// Dynamic music-like signal: mostly -18..-12 dBFS body with brief percussion
/// transients peaking near -0.5 dBFS (realistic loudness + true-peak workload).
fn dynamic_signal(frames: usize) -> Vec<Frame> {
    (0..frames)
        .map(|i| {
            let t = i as f64 / f64::from(SAMPLE_RATE);
            // Quiet body (~ -16 dBFS)
            let body_l =
                0.14 * (2.0 * PI * 220.0 * t).sin() + 0.08 * (2.0 * PI * 660.0 * t + 0.2).sin();
            let body_r = 0.13 * (2.0 * PI * 277.18 * t + 0.5).sin()
                + 0.07 * (2.0 * PI * 830.6 * t + 0.9).sin();
            // Brief transient burst every 2 seconds (~12 ms decay)
            let beat_pos = i % (SAMPLE_RATE as usize * 2);
            let env = if beat_pos < 600 {
                (-((beat_pos as f64) / 140.0)).exp()
            } else {
                0.0
            };
            let hit = env
                * (0.65 * (2.0 * PI * 1_800.0 * t).sin()
                    + 0.30 * (2.0 * PI * 9_600.0 * t + 0.4).sin());
            [(body_l + hit) as f32, (body_r + hit * 0.95) as f32]
        })
        .collect()
}

fn prepare_revision_from_frames(frames: Vec<Frame>) -> Arc<PreparedRevision> {
    let duration = frames.len() as u64;
    let audio = Audio::new(SAMPLE_RATE, frames).expect("audio");
    let project = hex_project::Project::new(SAMPLE_RATE).expect("project");
    let mut editor = hex_project::Editor::new(project, 1).expect("editor");
    let hex_project::Created::Track(track_id) = editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "bench".into(),
            },
        ))
        .expect("add track")
    else {
        panic!("expected track");
    };
    let hex_project::Created::Asset(asset_id) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: PathBuf::from("bench.wav"),
                sample_rate: SAMPLE_RATE,
                frames: duration,
            },
        ))
        .expect("add asset")
    else {
        panic!("expected asset");
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::PlaceClip {
                track: track_id,
                asset: asset_id,
                start: 0,
                duration,
                source_offset: 0,
                source_length: duration,
                looping: false,
            },
        ))
        .expect("place clip");
    let mut sources = BTreeMap::new();
    sources.insert(asset_id, audio);
    Arc::new(
        PreparedRevision::prepare(editor.project(), &sources, Arc::new(SineTable::new()), None)
            .expect("prepare revision"),
    )
}

fn linear_project_from_frames(frames: Vec<Frame>) -> Project {
    let duration = frames.len() as u64;
    let audio = Audio::new(SAMPLE_RATE, frames).expect("audio");
    let clip = Clip::new(audio, 0, duration, false).expect("clip");
    let track = Track::new(vec![clip], 1.0, false).expect("track");
    Project::new(SAMPLE_RATE, vec![track]).expect("project")
}

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("hex-export-bench-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create bench dir");
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bench<F: FnMut(usize)>(name: &str, warmup: usize, iters: usize, hash: u64, mut f: F) {
    for i in 0..warmup {
        f(i);
    }
    let mut best_us = f64::INFINITY;
    let mut total_us = 0.0;
    for i in 0..iters {
        let t0 = Instant::now();
        f(warmup + i);
        let us = t0.elapsed().as_secs_f64() * 1e6;
        if us < best_us {
            best_us = us;
        }
        total_us += us;
    }
    let avg_us = total_us / iters as f64;
    println!("{name:<30} avg={avg_us:9.1} us  best={best_us:9.1} us  hash={hash:#018x}");
}

fn main() {
    let dir = TempDir::new();
    let dense = dense_signal(FRAMES);
    let dynamic = dynamic_signal(FRAMES);
    let dense_rev = prepare_revision_from_frames(dense.clone());
    let dynamic_rev = prepare_revision_from_frames(dynamic.clone());
    let dense_linear = linear_project_from_frames(dense.clone());

    println!(
        "hex-export profile (sample_rate={SAMPLE_RATE}, frames={FRAMES} [{DURATION_SECONDS}s stereo])"
    );

    // 1. Standalone BS.1770-4 LUFS measurement (pure CPU, no disk I/O)
    let lufs_val = measure_integrated_lufs(&dense, SAMPLE_RATE, &ExportControl::default())
        .expect("lufs")
        .expect("some lufs");
    bench("lufs_dense_30s", 2, 10, lufs_val.to_bits(), |_| {
        let v =
            measure_integrated_lufs(&dense, SAMPLE_RATE, &ExportControl::default()).expect("lufs");
        black_box(v);
    });

    // 2. Loudness + 4x True-Peak ceiling normalization (dense: worst-case 0% L1 skip)
    let loudness_opts = ExportOptions {
        target_sample_rate: None,
        normalization: ExportNormalization::Loudness {
            target_lufs: -14.0,
            true_peak_ceiling_dbfs: Some(-1.0),
        },
    };
    let verify_dense_path = dir.0.join("verify_loudness_dense.wav");
    let report = render_prepared_with_options(
        ExportJobSpec {
            path: &verify_dense_path,
            revision: Arc::clone(&dense_rev),
            resources: None,
            start: 0,
            frames: FRAMES as u64,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        loudness_opts,
        None,
    )
    .expect("loudness dense");
    let dense_hash = fnv1a_bytes(&fs::read(&verify_dense_path).expect("read"))
        ^ report.applied_gain_linear.to_bits();
    let _ = fs::remove_file(&verify_dense_path);
    bench("loudness_tp_dense_30s", 1, 5, dense_hash, |i| {
        let path = dir.0.join(format!("ld_{i}.wav"));
        let r = render_prepared_with_options(
            ExportJobSpec {
                path: &path,
                revision: Arc::clone(&dense_rev),
                resources: None,
                start: 0,
                frames: FRAMES as u64,
                signal: ExportSignal::Main,
                format: ExportFormat::Pcm16,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            loudness_opts,
            None,
        )
        .expect("loudness dense");
        black_box(r);
        let _ = fs::remove_file(&path);
    });

    // 3. Loudness + 4x True-Peak ceiling normalization (dynamic: realistic music)
    let verify_dyn_path = dir.0.join("verify_loudness_dynamic.wav");
    let report = render_prepared_with_options(
        ExportJobSpec {
            path: &verify_dyn_path,
            revision: Arc::clone(&dynamic_rev),
            resources: None,
            start: 0,
            frames: FRAMES as u64,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        loudness_opts,
        None,
    )
    .expect("loudness dynamic");
    let dyn_hash = fnv1a_bytes(&fs::read(&verify_dyn_path).expect("read"))
        ^ report.applied_gain_linear.to_bits();
    let _ = fs::remove_file(&verify_dyn_path);
    bench("loudness_tp_dynamic_30s", 1, 5, dyn_hash, |i| {
        let path = dir.0.join(format!("ldyn_{i}.wav"));
        let r = render_prepared_with_options(
            ExportJobSpec {
                path: &path,
                revision: Arc::clone(&dynamic_rev),
                resources: None,
                start: 0,
                frames: FRAMES as u64,
                signal: ExportSignal::Main,
                format: ExportFormat::Pcm16,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            loudness_opts,
            None,
        )
        .expect("loudness dynamic");
        black_box(r);
        let _ = fs::remove_file(&path);
    });

    // 4. Peak normalization (peak scan + gain pass + PCM16 encode)
    let peak_opts = ExportOptions {
        target_sample_rate: None,
        normalization: ExportNormalization::Peak { target_dbfs: -1.0 },
    };
    let verify_peak_path = dir.0.join("verify_peak.wav");
    let report = render_prepared_with_options(
        ExportJobSpec {
            path: &verify_peak_path,
            revision: Arc::clone(&dense_rev),
            resources: None,
            start: 0,
            frames: FRAMES as u64,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        },
        peak_opts,
        None,
    )
    .expect("peak norm");
    let peak_hash = fnv1a_bytes(&fs::read(&verify_peak_path).expect("read"))
        ^ report.applied_gain_linear.to_bits();
    let _ = fs::remove_file(&verify_peak_path);
    bench("peak_norm_30s", 1, 5, peak_hash, |i| {
        let path = dir.0.join(format!("pk_{i}.wav"));
        let r = render_prepared_with_options(
            ExportJobSpec {
                path: &path,
                revision: Arc::clone(&dense_rev),
                resources: None,
                start: 0,
                frames: FRAMES as u64,
                signal: ExportSignal::Main,
                format: ExportFormat::Pcm16,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            peak_opts,
            None,
        )
        .expect("peak norm");
        black_box(r);
        let _ = fs::remove_file(&path);
    });

    // 5. Direct PCM16 / PCM24 / Float32 WAV encoding (streaming, identity options)
    for (label, fmt) in [
        ("wav_pcm16_30s", ExportFormat::Pcm16),
        ("wav_pcm24_30s", ExportFormat::Pcm24),
        ("wav_float32_30s", ExportFormat::Float32),
    ] {
        let vpath = dir.0.join(format!("v_{label}.wav"));
        render_prepared_with_options(
            ExportJobSpec {
                path: &vpath,
                revision: Arc::clone(&dense_rev),
                resources: None,
                start: 0,
                frames: FRAMES as u64,
                signal: ExportSignal::Main,
                format: fmt,
                control: &ExportControl::default(),
                publication: &Publication::CreateNew,
            },
            ExportOptions::default(),
            None,
        )
        .expect("wav export");
        let hash = fnv1a_bytes(&fs::read(&vpath).expect("read"));
        let _ = fs::remove_file(&vpath);
        bench(label, 1, 6, hash, |i| {
            let path = dir.0.join(format!("{label}_{i}.wav"));
            let r = render_prepared_with_options(
                ExportJobSpec {
                    path: &path,
                    revision: Arc::clone(&dense_rev),
                    resources: None,
                    start: 0,
                    frames: FRAMES as u64,
                    signal: ExportSignal::Main,
                    format: fmt,
                    control: &ExportControl::default(),
                    publication: &Publication::CreateNew,
                },
                ExportOptions::default(),
                None,
            )
            .expect("wav export");
            black_box(r);
            let _ = fs::remove_file(&path);
        });
    }

    // 6. Linear render_new baseline (PCM16)
    let vlin = dir.0.join("v_lin.wav");
    render_new(&vlin, &dense_linear, 0, FRAMES as u64).expect("render_new");
    let lin_hash = fnv1a_bytes(&fs::read(&vlin).expect("read"));
    let _ = fs::remove_file(&vlin);
    bench("linear_pcm16_30s", 1, 5, lin_hash, |i| {
        let path = dir.0.join(format!("lin_{i}.wav"));
        let r = render_new(&path, &dense_linear, 0, FRAMES as u64).expect("render_new");
        black_box(r);
        let _ = fs::remove_file(&path);
    });
}
