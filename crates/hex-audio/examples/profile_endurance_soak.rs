//! Integrated 100-track endurance soak benchmark for M32 (#3721).
//!
//! Exercises an active 100-track mixed workload (25 verified streamed audio tracks +
//! 25 resident audio tracks + 50 MIDI/instrument tracks with native devices) at 48 kHz
//! across both 128-frame (`2666.67 us`) and 256-frame (`5333.33 us`) blocks using
//! `AudioWorkerPool` parallel wave execution and the real `hex-audio` prepared callback
//! publication, streaming, admission, fault-injection, and off-callback retirement paths.
//!
//! Headless benchmark only: no CPAL stream, physical device deadline, UI, or listening
//! acceptance is claimed.
//!
//! Run with:
//! `cargo run --release --locked -p hex-audio --features allocation-probe --example profile_endurance_soak`
//!
//! Append `-- --sweep` to also measure 64, 32 and 16 frames. These are exploratory
//! deadline measurements. All sizes enforce the same audio and custody checks.
//! Append `--workers 3` after the optional sweep flag to compare worker counts
//! on a fixed machine. The callback coordinator is separate from these workers.

use hex_audio::{
    AudioCandidateDomainReservation, AudioWorkerPool,
    prepared::{AdmittedPublishError, FreshRuntimeCancellationResult, PublicationPolicy},
    worker_fixture,
};
use hex_devices::SineTable;
use hex_engine::{
    Audio, AudioSourceContext, AudioStorageLedgerReservation, Frame, LaunchQuantization,
    PreparedRevision, STREAM_PAGE_FRAMES, SessionPlayback, SessionPlaybackCommand, StreamSourceKey,
    StreamedSourceMetadata,
    audio_transform::AudioTransformPreparation,
    compile::PreparedAudioSource,
    native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets},
    playback::{Playback, PlaybackCommand, PlaybackHandoffRejection},
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_media::{VerifiedWavReader, VerifiedWavReaderLimits, WavReaderLimits};
use hex_project::{AssetId, BeatTime, Command, Created, Editor, Project, SceneId, Tempo, TrackId};
use hex_stream::{
    PagePoolReport, SourceDefinition, StreamConfig, StreamReadinessReservation, StreamRuntime,
};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    hint::black_box,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Acquire},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SAMPLE_RATE: u32 = 48_000;
const STREAMED_TRACKS: usize = 25;
const RESIDENT_TRACKS: usize = 25;
const MIDI_TRACKS: usize = 50;
const TOTAL_TRACKS: usize = STREAMED_TRACKS + RESIDENT_TRACKS + MIDI_TRACKS;
const STREAM_PAGES: usize = 8;
const STREAM_FRAMES: usize = STREAM_PAGES * STREAM_PAGE_FRAMES; // 32_768 frames (~682.7 ms)
const LOOP_END_FRAMES: u64 = 16_384; // Wraps 4x in 512*128 blocks, 8x in 512*256 blocks
const WARMUP_BLOCKS: usize = 64;
const MEASURED_BLOCKS: usize = 512;
const PARITY_BLOCKS: usize = 16;
const PROJECT_GEN: u64 = 7;
const STREAM_GEN_A: u64 = 101;
const STREAM_GEN_B: u64 = 102;
const STORAGE_BUDGET_BYTES: usize = 256 * 1024 * 1024;

struct TempFixtureDir(PathBuf);

impl TempFixtureDir {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "hex-endurance-soak-{tag}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempFixtureDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct StreamedBank {
    metadata: Vec<(AssetId, StreamedSourceMetadata)>,
    definitions: Vec<SourceDefinition>,
}

struct BuiltWorkload {
    editor: Editor,
    streamed_tracks: Vec<TrackId>,
    resident_tracks: Vec<TrackId>,
    resident_audio: BTreeMap<AssetId, Audio>,
    midi_tracks: Vec<TrackId>,
    scene_a: SceneId,
    scene_b: SceneId,
    device_count: usize,
    stream_bank_a: StreamedBank,
    stream_bank_b: StreamedBank,
    all_resident_audio: BTreeMap<AssetId, Audio>,
    _fixture_dir: TempFixtureDir,
}

struct StorageSnapshot {
    old_bytes: usize,
    candidate_bytes: usize,
    retired_bytes: usize,
    candidate_after_bytes: usize,
    detached_tail_bytes: usize,
    playback_accounted_bytes: usize,
    resident_pcm_frames: u64,
}

struct ParityReport {
    block_frames: usize,
    blocks: usize,
    checksum: u64,
    peak_abs: f32,
    serial_mean_us: f64,
    parallel_mean_us: f64,
}

struct SoakReport {
    block_frames: usize,
    block_period_us: f64,
    workers: usize,
    measured_blocks: usize,
    audible_blocks: usize,
    buffering_blocks: usize,
    non_finite_samples: usize,
    pcm_checksum: u64,
    peak_abs: f32,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    max_us: f64,
    above_period: usize,
    above_period_events: Vec<(usize, f64, bool)>,
    playing_p99_us: f64,
    playing_max_us: f64,
    playing_above_period: usize,
    late_blocks: usize,
    max_backlog_us: f64,
    revisions_submitted: usize,
    revisions_applied: usize,
    faults_injected_and_recovered: usize,
    reclaim_calls_total_items: usize,
    unreturned_graphs_at_end: usize,
    domain_retained_bytes: usize,
    domain_peak_bytes: usize,
    domain_a_report: PagePoolReport,
    domain_b_report: PagePoolReport,
    wall_ms: f64,
}

fn hardware_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            && output.status.success()
            && let Ok(text) = String::from_utf8(output.stdout)
        {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn percentile_us(sorted_ns: &[u128], percent: usize) -> f64 {
    let idx = (sorted_ns.len() * percent).div_ceil(100).max(1) - 1;
    sorted_ns[idx] as f64 / 1_000.0
}

fn update_checksum(checksum: &mut u64, frames: &[Frame]) {
    for frame in frames {
        *checksum = checksum
            .wrapping_mul(0x0000_0100_0000_01b3)
            .wrapping_add(u64::from(frame[0].to_bits()));
        *checksum = checksum
            .wrapping_mul(0x0000_0100_0000_01b3)
            .wrapping_add(u64::from(frame[1].to_bits()));
    }
}

fn write_stereo_wav(
    path: &Path,
    frames: usize,
    seed: usize,
    harmonic_scale: f32,
) -> Result<Vec<Frame>, Box<dyn Error>> {
    let data_bytes = u32::try_from(frames * 4)?;
    let mut wav = Vec::with_capacity(44 + frames * 4);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2_u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 4).to_le_bytes());
    wav.extend_from_slice(&4_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    let mut decoded = Vec::with_capacity(frames);
    let freq_l = (110.0 + (seed as f32) * 13.7) * harmonic_scale;
    let freq_r = (113.5 + (seed as f32) * 15.1) * harmonic_scale;
    let two_pi = std::f32::consts::TAU;
    for n in 0..frames {
        let t = n as f32 / SAMPLE_RATE as f32;
        let l = (two_pi * freq_l * t).sin() * 0.035;
        let r = (two_pi * freq_r * t).cos() * 0.035;
        let l_i16 = (l * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        let r_i16 = (r * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
        wav.extend_from_slice(&l_i16.to_le_bytes());
        wav.extend_from_slice(&r_i16.to_le_bytes());
        decoded.push([f32::from(l_i16) / 32768.0, f32::from(r_i16) / 32768.0]);
    }
    fs::write(path, &wav)?;
    Ok(decoded)
}

fn wav_limits() -> VerifiedWavReaderLimits {
    VerifiedWavReaderLimits::new(
        WavReaderLimits::new(4 * 1024 * 1024, STREAM_FRAMES as u64, 128, 8192),
        4 * 1024 * 1024,
    )
}

fn native_effects_for_track(
    index: usize,
) -> Result<Vec<hex_lattice_contract::NativeDeviceState>, Box<dyn Error>> {
    // Rotate lightweight + realistic native devices across all 100 tracks so every
    // device family (Utility, Filter, Compressor, EQ8, Saturator) is exercised live
    // while keeping 100-track real-time callback headroom comfortable on 128/256 blocks.
    let states = match index % 5 {
        0 => vec![
            hex_devices::utility::UTILITY_DEFINITION.default_state()?,
            hex_devices::filter::DEFINITION.default_state()?,
        ],
        1 => vec![
            hex_devices::eq8::EQ8_DEFINITION.default_state()?,
            hex_devices::compressor::COMPRESSOR_DEFINITION.default_state()?,
        ],
        2 => vec![
            hex_devices::saturator::SATURATOR_DEFINITION.default_state()?,
            hex_devices::utility::UTILITY_DEFINITION.default_state()?,
        ],
        3 => vec![
            hex_devices::filter::DEFINITION.default_state()?,
            hex_devices::compressor::COMPRESSOR_DEFINITION.default_state()?,
        ],
        _ => vec![
            hex_devices::eq8::EQ8_DEFINITION.default_state()?,
            hex_devices::saturator::SATURATOR_DEFINITION.default_state()?,
        ],
    };
    Ok(states)
}

fn build_100_track_workload(tag: &str) -> Result<BuiltWorkload, Box<dyn Error>> {
    let fixture_dir = TempFixtureDir::new(tag)?;
    let limits = wav_limits();
    let mut editor = Editor::new(Project::new(SAMPLE_RATE)?, 128)?;

    let Created::Scene(scene_a) =
        editor.execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "soak scene a".into(),
        }))?
    else {
        return Err("expected scene a".into());
    };
    let Created::Scene(scene_b) =
        editor.execute(Command::from(hex_project::ClipCommand::AddScene {
            name: "soak scene b".into(),
        }))?
    else {
        return Err("expected scene b".into());
    };

    let mut streamed_tracks = Vec::with_capacity(STREAMED_TRACKS);
    let mut resident_tracks = Vec::with_capacity(RESIDENT_TRACKS);
    let mut resident_audio = BTreeMap::new();
    let mut all_resident_audio = BTreeMap::new();
    let mut midi_tracks = Vec::with_capacity(MIDI_TRACKS);
    let mut stream_meta_a = Vec::with_capacity(STREAMED_TRACKS);
    let mut stream_defs_a = Vec::with_capacity(STREAMED_TRACKS);
    let mut stream_meta_b = Vec::with_capacity(STREAMED_TRACKS);
    let mut stream_defs_b = Vec::with_capacity(STREAMED_TRACKS);
    let mut device_count = 0_usize;

    // 1. 25 streamed audio tracks (backed by verified WAV files for generation A & replacement B)
    for i in 0..STREAMED_TRACKS {
        let path_a = fixture_dir.0.join(format!("stream-a-{i:02}.wav"));
        let path_b = fixture_dir.0.join(format!("stream-b-{i:02}.wav"));
        let decoded_a = write_stereo_wav(&path_a, STREAM_FRAMES, i, 1.0)?;
        let _decoded_b = write_stereo_wav(&path_b, STREAM_FRAMES, i + 100, 1.25)?;

        let Created::Imported { track, asset, .. } =
            editor.execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: format!("stream audio {i:02}"),
                path: path_a.clone(),
                sample_rate: SAMPLE_RATE,
                frames: STREAM_FRAMES as u64,
            }))?
        else {
            return Err("expected imported streamed audio track".into());
        };
        all_resident_audio.insert(asset, Audio::new(SAMPLE_RATE, decoded_a)?);

        let fp_a = *VerifiedWavReader::open(&path_a, limits)?.fingerprint();
        let meta_a = StreamedSourceMetadata::new(
            StreamSourceKey::new(STREAM_GEN_A, asset),
            SAMPLE_RATE,
            SAMPLE_RATE,
            STREAM_FRAMES as u64,
            STREAM_FRAMES as u64,
            hex_project::IDENTITY_CONVERSION,
            fp_a,
        )?;
        stream_defs_a.push(SourceDefinition::new(path_a, meta_a.clone(), limits));
        stream_meta_a.push((asset, meta_a));

        let fp_b = *VerifiedWavReader::open(&path_b, limits)?.fingerprint();
        let meta_b = StreamedSourceMetadata::new(
            StreamSourceKey::new(STREAM_GEN_B, asset),
            SAMPLE_RATE,
            SAMPLE_RATE,
            STREAM_FRAMES as u64,
            STREAM_FRAMES as u64,
            hex_project::IDENTITY_CONVERSION,
            fp_b,
        )?;
        stream_defs_b.push(SourceDefinition::new(path_b, meta_b.clone(), limits));
        stream_meta_b.push((asset, meta_b));

        for state in native_effects_for_track(i)? {
            editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))?;
            device_count += 1;
        }
        streamed_tracks.push(track);
    }

    // 2. 25 resident audio tracks with native DSP chains
    for i in 0..RESIDENT_TRACKS {
        let track_idx = STREAMED_TRACKS + i;
        let Created::Imported { track, asset, .. } = editor.execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: format!("resident audio {i:02}"),
                path: format!("memory/resident-{i:02}.wav").into(),
                source_sample_rate: SAMPLE_RATE,
                source_frames: STREAM_FRAMES as u64,
                playback_frames: STREAM_FRAMES as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))?
        else {
            return Err("expected imported resident audio track".into());
        };
        let frames: Vec<Frame> = (0..STREAM_FRAMES)
            .map(|n| {
                let phase = n as f32 * (0.013 + (i as f32) * 0.0011);
                [phase.sin() * 0.03, (phase * 1.09).cos() * 0.03]
            })
            .collect();
        let audio = Audio::new(SAMPLE_RATE, frames)?;
        resident_audio.insert(asset, audio.clone());
        all_resident_audio.insert(asset, audio);

        for state in native_effects_for_track(track_idx)? {
            editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))?;
            device_count += 1;
        }
        resident_tracks.push(track);
    }

    // 3. 50 MIDI / instrument tracks with Arrangement clips, Session clips (scene A & B), and native effects
    for i in 0..MIDI_TRACKS {
        let track_idx = STREAMED_TRACKS + RESIDENT_TRACKS + i;
        let Created::Track(track) =
            editor.execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: format!("midi synth {i:02}"),
            }))?
        else {
            return Err("expected midi track".into());
        };
        editor.execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state()?,
            },
        ))?;
        device_count += 1;

        for state in native_effects_for_track(track_idx)? {
            editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))?;
            device_count += 1;
        }

        // Arrangement MIDI clip spanning 4 beats with staggered notes
        let Created::Clip(arr_clip) =
            editor.execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4)?,
            }))?
        else {
            return Err("expected arrangement midi clip".into());
        };
        let base_pitch = 36_u8 + (i % 48) as u8;
        editor.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: arr_clip,
            start: BeatTime::ZERO,
            duration: BeatTime::from_quarters(2)?,
            pitch: base_pitch,
            channel: 0,
            velocity: 72,
        }))?;
        editor.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
            clip: arr_clip,
            start: BeatTime::from_quarters(2)?,
            duration: BeatTime::from_quarters(2)?,
            pitch: base_pitch.saturating_add(7).min(108),
            channel: 0,
            velocity: 68,
        }))?;

        // Session clips on scene A and scene B for live Scene Launch transitions
        for (scene, pitch_offset) in [(scene_a, 4_u8), (scene_b, 12_u8)] {
            let Created::SessionClip(sess_clip) = editor.execute(Command::from(
                hex_project::ClipCommand::CreateSessionMidiClip {
                    track,
                    scene,
                    name: format!("sess {i:02} +{pitch_offset}"),
                    source_length: BeatTime::from_quarters(4)?,
                },
            ))?
            else {
                return Err("expected session midi clip".into());
            };
            editor.execute(Command::from(hex_project::MidiCommand::AddMidiNote {
                clip: sess_clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(4)?,
                pitch: base_pitch.saturating_add(pitch_offset).min(112),
                channel: 0,
                velocity: 64,
            }))?;
        }
        midi_tracks.push(track);
    }

    // Enable arrangement loop region so loop wraps exercise naturally throughout the soak
    editor.execute(Command::from(hex_project::TrackCommand::SetLoopRegion {
        start: 0,
        end: LOOP_END_FRAMES,
        enabled: true,
    }))?;

    if editor.project().tracks().len() != TOTAL_TRACKS {
        return Err(format!(
            "expected {TOTAL_TRACKS} tracks, got {}",
            editor.project().tracks().len()
        )
        .into());
    }

    Ok(BuiltWorkload {
        editor,
        streamed_tracks,
        resident_tracks,
        resident_audio,
        midi_tracks,
        scene_a,
        scene_b,
        device_count,
        stream_bank_a: StreamedBank {
            metadata: stream_meta_a,
            definitions: stream_defs_a,
        },
        stream_bank_b: StreamedBank {
            metadata: stream_meta_b,
            definitions: stream_defs_b,
        },
        all_resident_audio,
        _fixture_dir: fixture_dir,
    })
}

fn build_mixed_sources(
    resident: &BTreeMap<AssetId, Audio>,
    streamed: &[(AssetId, StreamedSourceMetadata)],
) -> BTreeMap<AssetId, PreparedAudioSource> {
    let mut sources = BTreeMap::new();
    for (&asset, audio) in resident {
        sources.insert(asset, PreparedAudioSource::Resident(audio.clone()));
    }
    for (asset, meta) in streamed {
        sources.insert(
            *asset,
            PreparedAudioSource::Streamed(Arc::new(meta.clone())),
        );
    }
    sources
}

fn prepare_mixed_playback(
    project: &Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    stream_generation: u64,
    sine_table: &Arc<SineTable>,
    store: &ResidentDeviceAssets,
    previous: Option<&PreparedRevision>,
) -> Result<(Arc<PreparedRevision>, Playback), Box<dyn Error>> {
    let cancel = AtomicBool::new(false);
    let resources =
        PreparedDeviceResources::prepare_on_control(store, project, STORAGE_BUDGET_BYTES, &cancel)
            .map_err(|err| format!("device resource preparation failed: {err:?}"))?;
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            project,
            sources,
            stream_generation,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::clone(sine_table),
                previous_session: previous.map(|rev| rev.session().as_ref()),
                transforms: &AudioTransformPreparation::default(),
                resources: &resources,
                max_scan_frames: STORAGE_BUDGET_BYTES as u64,
                cancel: &cancel,
            },
        )?,
    );
    let playback =
        Playback::try_from_prepared_with_device_resources(Arc::clone(&revision), &resources)?;
    Ok((revision, playback))
}

fn verify_serial_vs_parallel_parity(
    workload: &BuiltWorkload,
    sine_table: &Arc<SineTable>,
    block_frames: usize,
    workers: usize,
) -> Result<ParityReport, Box<dyn Error>> {
    let revision = Arc::new(PreparedRevision::prepare(
        workload.editor.project(),
        &workload.all_resident_audio,
        Arc::clone(sine_table),
        None,
    )?);

    let mut serial = SessionPlayback::new(Arc::clone(&revision))?;
    let mut parallel = SessionPlayback::new(Arc::clone(&revision))?;
    let mut pool = AudioWorkerPool::new(workers, SAMPLE_RATE)?;

    serial.apply(SessionPlaybackCommand::Play)?;
    parallel.apply(SessionPlaybackCommand::Play)?;

    let mut serial_buf = vec![[0.0_f32; 2]; block_frames];
    let mut parallel_buf = vec![[0.0_f32; 2]; block_frames];
    let mut checksum = 0xcbf2_9ce4_8422_2325_u64;
    let mut peak_abs = 0.0_f32;
    let mut serial_total_ns = 0_u128;
    let mut parallel_total_ns = 0_u128;

    for block_idx in 0..PARITY_BLOCKS {
        // Trigger a scene launch mid-way through parity check to verify MIDI + audio parity
        if block_idx == PARITY_BLOCKS / 2 {
            let launch = SessionPlaybackCommand::LaunchScene {
                scene: workload.scene_a,
                quantization: LaunchQuantization::Immediate,
            };
            serial.apply(launch)?;
            parallel.apply(launch)?;
        }

        let t0 = Instant::now();
        serial.render(&mut serial_buf)?;
        serial_total_ns += t0.elapsed().as_nanos();

        let t1 = Instant::now();
        parallel.render_with_wave_executor(&mut parallel_buf, &mut pool)?;
        parallel_total_ns += t1.elapsed().as_nanos();

        for (frame_idx, (s, p)) in serial_buf.iter().zip(parallel_buf.iter()).enumerate() {
            if !s[0].is_finite() || !s[1].is_finite() || !p[0].is_finite() || !p[1].is_finite() {
                return Err(format!(
                    "non-finite parity output at block={block_idx} frame={frame_idx}"
                )
                .into());
            }
            if s[0].to_bits() != p[0].to_bits() || s[1].to_bits() != p[1].to_bits() {
                return Err(format!(
                    "serial vs parallel mismatch at block={block_idx} frame={frame_idx}: serial={s:?} parallel={p:?}"
                )
                .into());
            }
            peak_abs = peak_abs.max(s[0].abs()).max(s[1].abs());
        }
        update_checksum(&mut checksum, &parallel_buf);
    }

    if peak_abs <= 1.0e-5 {
        return Err(format!("parity output unexpectedly silent (peak={peak_abs})").into());
    }

    Ok(ParityReport {
        block_frames,
        blocks: PARITY_BLOCKS,
        checksum,
        peak_abs,
        serial_mean_us: (serial_total_ns as f64 / PARITY_BLOCKS as f64) / 1_000.0,
        parallel_mean_us: (parallel_total_ns as f64 / PARITY_BLOCKS as f64) / 1_000.0,
    })
}

fn measure_accounted_storage_handoff(
    workload: &mut BuiltWorkload,
    sine_table: &Arc<SineTable>,
) -> Result<StorageSnapshot, Box<dyn Error>> {
    let old_rev = Arc::new(PreparedRevision::prepare(
        workload.editor.project(),
        &workload.all_resident_audio,
        Arc::clone(sine_table),
        None,
    )?);

    // Mutate one audio track's device chain (insert an extra filter) so handoff
    // exercises old/candidate/tail/retired ledger accounting on the 100-track graph.
    let target_track = workload.resident_tracks[0];
    workload
        .editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track: target_track,
            before: None,
            state: hex_devices::filter::DEFINITION.default_state()?,
        }))?;
    let cand_rev = Arc::new(PreparedRevision::prepare(
        workload.editor.project(),
        &workload.all_resident_audio,
        Arc::clone(sine_table),
        Some(old_rev.session()),
    )?);
    // Revert via undo so the soak starts from the clean canonical project
    if !workload.editor.undo() {
        return Err("failed to undo storage-probe edit".into());
    }

    let mut old_session = SessionPlayback::new(Arc::clone(&old_rev))?;
    old_session.apply(SessionPlaybackCommand::Play)?;
    let mut warmup = [[0.0_f32; 2]; 128];
    for _ in 0..4 {
        old_session.render(&mut warmup)?;
    }

    let mut candidate_session = SessionPlayback::new(Arc::clone(&cand_rev))?;
    let (old_bytes, _) = old_session
        .profile_runtime_storage_bytes()
        .ok_or("old session storage overflow")?;
    let (candidate_bytes, _) = candidate_session
        .profile_runtime_storage_bytes()
        .ok_or("candidate session storage overflow")?;

    candidate_session.try_inherit_state_from(&mut old_session)?;
    candidate_session.render(&mut warmup)?;

    let (retired_bytes, _) = old_session
        .profile_runtime_storage_bytes()
        .ok_or("retired session storage overflow")?;
    let (candidate_after_bytes, detached_tail_bytes) = candidate_session
        .profile_runtime_storage_bytes()
        .ok_or("candidate post-handoff storage overflow")?;

    let pb = Playback::try_from_prepared_with_session(Arc::clone(&old_rev))?;
    let playback_accounted_bytes = pb
        .accounted_session_runtime_bytes_on_control()
        .ok_or("playback accounted runtime bytes unavailable")?;
    let resident_pcm_frames = pb
        .resident_pcm_capacity_frames()
        .ok_or("resident pcm capacity unavailable")?;

    Ok(StorageSnapshot {
        old_bytes,
        candidate_bytes,
        retired_bytes,
        candidate_after_bytes,
        detached_tail_bytes,
        playback_accounted_bytes,
        resident_pcm_frames,
    })
}

fn measured_callback_render(
    backend: &mut worker_fixture::HeadlessBackend,
    block: &mut [Frame],
) -> Result<u128, Box<dyn Error>> {
    let t0 = Instant::now();
    let mut render_res = Ok(());
    let allocs = allocation_counter::measure(|| {
        render_res = backend.render(black_box(block));
    });
    let elapsed_ns = t0.elapsed().as_nanos();
    render_res?;
    if (
        allocs.count_total,
        allocs.bytes_total,
        allocs.count_current,
        allocs.bytes_current,
    ) != (0, 0, 0, 0)
    {
        return Err(format!("callback allocated or freed memory: {allocs:?}").into());
    }
    Ok(elapsed_ns)
}

#[derive(Clone, Copy)]
struct ExpectedRejection {
    revision: u64,
    reason: PlaybackHandoffRejection,
    deadline: usize,
}

impl ExpectedRejection {
    fn observed(
        self,
        step: usize,
        latest: Option<(u64, PlaybackHandoffRejection)>,
    ) -> Result<bool, Box<dyn Error>> {
        if latest == Some((self.revision, self.reason)) {
            return Ok(true);
        }
        // An inheriting publication can wait for the predecessor's pending stream window.
        if step < self.deadline && latest.is_none_or(|(id, _)| id < self.revision) {
            return Ok(false);
        }
        Err(format!(
            "step {step}: expected rejection {} {:?}, got {latest:?}",
            self.revision, self.reason
        )
        .into())
    }
}

fn run_endurance_soak_scenario(
    block_frames: usize,
    workers: usize,
    sine_table: &Arc<SineTable>,
) -> Result<SoakReport, Box<dyn Error>> {
    let mut workload = build_100_track_workload(&format!("b{block_frames}"))?;
    let store = ResidentDeviceAssets::default();

    // Start stream runtime A (initial 25 streamed tracks)
    let mut cfg_a = StreamConfig::with_pool_pages(STREAMED_TRACKS * 4 + 16);
    cfg_a.source_scratch_frames = 8192;
    let mut stream_a = StreamRuntime::new(cfg_a, workload.stream_bank_a.definitions.clone())?;
    stream_a.wait_until_ready(Duration::from_secs(30))?;
    let domain_a_pair = stream_a.split().map_err(|_| "stream_a split failed")?;

    // Start stream runtime B (replacement 25 streamed tracks)
    let mut cfg_b = StreamConfig::with_pool_pages(STREAMED_TRACKS * 4 + 16);
    cfg_b.source_scratch_frames = 8192;
    let mut stream_b = StreamRuntime::new(cfg_b, workload.stream_bank_b.definitions.clone())?;
    stream_b.wait_until_ready(Duration::from_secs(30))?;
    let domain_b_pair = stream_b.split().map_err(|_| "stream_b split failed")?;

    let (mut output, mut backend) =
        worker_fixture::open_after_retirement_with_worker_pool(SAMPLE_RATE, false, workers)?;

    let control = output
        .publication
        .control()
        .ok_or("missing publication control")?;
    control.configure_device_resource_publication_on_control(AudioStorageLedgerReservation {
        data_rows: 16_384,
        handle_rows: 16_384,
        root_rows: 512,
        max_retained_bytes: STORAGE_BUDGET_BYTES,
        max_construction_peak_bytes: STORAGE_BUDGET_BYTES,
    })?;
    control.configure_ordinary_streaming_on_control(
        AudioCandidateDomainReservation {
            max_retained_data_bytes: STORAGE_BUDGET_BYTES,
            max_construction_peak_data_bytes: STORAGE_BUDGET_BYTES,
        },
        STREAMED_TRACKS * 4,
        4 * 1024 * 1024,
    )?;

    let domain_a = control
        .register_audio_candidate_domain_with_readiness(
            domain_a_pair,
            StreamReadinessReservation {
                extents_per_role: STREAMED_TRACKS * 4,
            },
        )
        .map_err(|err| format!("register domain_a: {}", err.reason))?;
    let mut block = vec![[0.0_f32; 2]; block_frames];
    measured_callback_render(&mut backend, &mut block)?;

    let domain_b = control
        .register_audio_candidate_domain_with_readiness(
            domain_b_pair,
            StreamReadinessReservation {
                extents_per_role: STREAMED_TRACKS * 4,
            },
        )
        .map_err(|err| format!("register domain_b: {}", err.reason))?;
    measured_callback_render(&mut backend, &mut block)?;

    let domain_usage = control
        .audio_candidate_domain_usage()
        .ok_or("missing audio candidate domain usage")?;
    let domain_retained_bytes = domain_usage.retained_data_reservation;
    let domain_peak_bytes = domain_usage.construction_peak_data_reservation;

    let sources_a = build_mixed_sources(&workload.resident_audio, &workload.stream_bank_a.metadata);
    let sources_b = build_mixed_sources(&workload.resident_audio, &workload.stream_bank_b.metadata);

    let mut editor_revision = 1_u64;
    let mut active_stream_gen = STREAM_GEN_A;
    let (mut current_rev, initial_pb) = prepare_mixed_playback(
        workload.editor.project(),
        &sources_a,
        active_stream_gen,
        sine_table,
        &store,
        None,
    )?;

    let mut revisions_submitted = 0_usize;
    let mut revisions_applied = 0_usize;
    let mut last_applied_id;
    let mut faults_injected_and_recovered = 0_usize;
    let mut pending_rejection = None;
    let mut rejection_wait_blocks = 0;
    let mut reclaim_calls_total_items = 0_usize;

    let initial_id = control
        .publish_with_admission_and_source_on_control(
            initial_pb,
            PublicationPolicy::InheritRuntime,
            AudioSourceContext {
                project_generation: PROJECT_GEN,
                editor_revision,
            },
            |_| Ok::<_, ()>(()),
        )
        .map_err(|err| format!("initial publication: {err:?}"))?;
    revisions_submitted += 1;

    let mut client = output.take_client().ok_or("missing client")?;
    client
        .command(PlaybackCommand::Play)
        .map_err(|_| "play queue full")?;

    // Wait for initial streamed readiness (alloc-checked on every callback!)
    let ready_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if Instant::now() >= ready_deadline {
            return Err("timed out waiting for initial streamed readiness".into());
        }
        measured_callback_render(&mut backend, &mut block)?;
        let status = client.status().ok_or("status closed")?;
        if status.applied_revision.load(Acquire) == initial_id
            && status.performance_frame.load(Acquire) > 0
        {
            last_applied_id = initial_id;
            revisions_applied += 1;
            break;
        }
        thread::yield_now();
    }

    // Warmup blocks (still zero-alloc asserted!)
    for _ in 0..WARMUP_BLOCKS {
        measured_callback_render(&mut backend, &mut block)?;
    }

    let block_period_ns: u128 = (block_frames as u128) * 1_000_000_000 / u128::from(SAMPLE_RATE);
    let block_period_us = block_period_ns as f64 / 1_000.0;
    let mut durations_ns = Vec::with_capacity(MEASURED_BLOCKS);
    let mut playing_durations_ns = Vec::with_capacity(MEASURED_BLOCKS);
    let mut audible_blocks = 0_usize;
    let mut buffering_blocks = 0_usize;
    let mut non_finite_samples = 0_usize;
    let mut pcm_checksum = 0xcbf2_9ce4_8422_2325_u64;
    let mut peak_abs = 0.0_f32;
    let mut backlog_ns = 0_u128;
    let mut max_backlog_ns = 0_u128;
    let mut late_blocks = 0_usize;

    let mut above_period_events: Vec<(usize, f64, bool)> = Vec::new();
    let mut expected_applied = initial_id;
    let mut domain_a_retired = false;
    let mut domain_a_report: Option<PagePoolReport> = None;

    let soak_start = Instant::now();

    for step in 0..MEASURED_BLOCKS {
        // Reclaim any retired graphs/domains off-callback before scheduling next edit
        {
            let control = output
                .publication
                .control()
                .ok_or("missing publication control")?;
            reclaim_calls_total_items += control.reclaim();
            if domain_a_retired && domain_a_report.is_none() {
                domain_a_report = control.recover_audio_candidate_domain(domain_a);
            }
        }

        // Scheduled live mutations, transport transitions, Undo/Redo, source replacement, and faults
        match step {
            // 1. Live gain edit across audio + MIDI tracks
            40 => {
                workload.editor.execute(Command::from(
                    hex_project::TrackCommand::SetTrackGains {
                        gains: vec![
                            (workload.streamed_tracks[0], 0.72),
                            (workload.resident_tracks[0], 0.85),
                            (workload.midi_tracks[0], 0.65),
                        ],
                    },
                ))?;
                editor_revision += 1;
                let sources = if active_stream_gen == STREAM_GEN_A {
                    &sources_a
                } else {
                    &sources_b
                };
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    sources,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("gain edit publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
            }
            // 2. Live mute + solo edit
            88 => {
                workload
                    .editor
                    .execute(Command::from(hex_project::TrackCommand::Mute {
                        track: workload.resident_tracks[1],
                        muted: true,
                    }))?;
                workload
                    .editor
                    .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                        track: workload.streamed_tracks[2],
                        exclusive: false,
                    }))?;
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_a,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("mute/solo publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
            }
            // 3. Clear solo so full 100-track mix returns + live Scene Launch A
            128 => {
                workload
                    .editor
                    .execute(Command::from(hex_project::TrackCommand::ToggleSolo {
                        track: workload.streamed_tracks[2],
                        exclusive: false,
                    }))?;
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_a,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("unsolo publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
                client
                    .session_command_with_ticket(SessionPlaybackCommand::LaunchScene {
                        scene: workload.scene_a,
                        quantization: LaunchQuantization::Immediate,
                    })
                    .map_err(|_| "scene a launch queue full")?;
            }
            // 4. Live tempo change (120 -> 136 BPM)
            176 => {
                workload.editor.execute(Command::from(
                    hex_project::TrackCommand::SetProjectTempo {
                        tempo: Tempo::new(136_000_000)?,
                    },
                ))?;
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_a,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("tempo publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
            }
            // 5. Undo history step (reverts tempo change back to 120 BPM)
            224 => {
                if !workload.editor.undo() {
                    return Err("expected undo to succeed".into());
                }
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_a,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("undo publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
            }
            // 6. Redo history step (re-applies 136 BPM) + Scene Launch B
            264 => {
                if !workload.editor.redo() {
                    return Err("expected redo to succeed".into());
                }
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_a,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("redo publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
                client
                    .session_command_with_ticket(SessionPlaybackCommand::LaunchScene {
                        scene: workload.scene_b,
                        quantization: LaunchQuantization::Immediate,
                    })
                    .map_err(|_| "scene b launch queue full")?;
            }
            // 7. Live source replacement: swap all 25 streamed tracks from domain A -> domain B
            312 => {
                active_stream_gen = STREAM_GEN_B;
                editor_revision += 1;
                let (next_rev, pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_b,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                expected_applied = control
                    .publish_with_admission_and_source_on_control(
                        pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("source replacement publish: {err:?}"))?;
                current_rev = next_rev;
                revisions_submitted += 1;
            }
            // 8. Retire old stream domain A off-callback once domain B is active
            352 => {
                let wait_deadline = Instant::now() + Duration::from_secs(10);
                while client
                    .status()
                    .ok_or("status closed")?
                    .applied_revision
                    .load(Acquire)
                    != expected_applied
                {
                    if Instant::now() >= wait_deadline {
                        return Err(
                            "timed out waiting for domain_b activation before retiring domain_a"
                                .into(),
                        );
                    }
                    measured_callback_render(&mut backend, &mut block)?;
                    thread::yield_now();
                }
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                reclaim_calls_total_items += control.reclaim();
                if !control.retire_audio_candidate_domain(domain_a) {
                    return Err("failed to retire old stream domain_a".into());
                }
                domain_a_retired = true;
            }
            // 9. Controlled Fault 1 (admission refusal) & Fault 2 (cancelled conditional candidate)
            392 => {
                let (_, refused_pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_b,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                match control.publish_with_admission_and_source_on_control(
                    refused_pb,
                    PublicationPolicy::InheritRuntime,
                    AudioSourceContext {
                        project_generation: PROJECT_GEN,
                        editor_revision: editor_revision + 1,
                    },
                    |_| Err::<(), _>("injected admission refusal"),
                ) {
                    Err(AdmittedPublishError::Admission { .. }) => {
                        faults_injected_and_recovered += 1;
                    }
                    other => {
                        return Err(format!("expected admission refusal, got {other:?}").into());
                    }
                }

                // Fault 2: conditional fresh-runtime candidate cancelled before callback install
                let fence = control
                    .capture_fresh_runtime_fence()
                    .ok_or("missing fresh runtime fence")?;
                let (_, cancelled_pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_b,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let cancelled_rev = control
                    .publish_with_admission_and_source_on_control(
                        cancelled_pb,
                        PublicationPolicy::InstallFreshRuntimeIfUnchanged(fence),
                        AudioSourceContext {
                            project_generation: PROJECT_GEN,
                            editor_revision: editor_revision + 1,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("cancelled candidate publish: {err:?}"))?;
                revisions_submitted += 1;
                if control.cancel_fresh_runtime_publication(cancelled_rev)
                    != FreshRuntimeCancellationResult::Cancelled
                {
                    return Err("expected conditional publication cancellation".into());
                }
                pending_rejection = Some(ExpectedRejection {
                    revision: cancelled_rev,
                    reason: PlaybackHandoffRejection::FreshRuntimeCancelled,
                    deadline: step,
                });
            }
            // 10. Controlled Fault 3 (mismatched project generation rejected cleanly by callback)
            432 => {
                let (_, wrong_gen_pb) = prepare_mixed_playback(
                    workload.editor.project(),
                    &sources_b,
                    active_stream_gen,
                    sine_table,
                    &store,
                    Some(&current_rev),
                )?;
                let control = output
                    .publication
                    .control()
                    .ok_or("missing publication control")?;
                let rejected_rev = control
                    .publish_with_admission_and_source_on_control(
                        wrong_gen_pb,
                        PublicationPolicy::InheritRuntime,
                        AudioSourceContext {
                            project_generation: PROJECT_GEN + 99,
                            editor_revision: editor_revision + 1,
                        },
                        |_| Ok::<_, ()>(()),
                    )
                    .map_err(|err| format!("mismatched-gen candidate publish: {err:?}"))?;
                revisions_submitted += 1;
                pending_rejection = Some(ExpectedRejection {
                    revision: rejected_rev,
                    reason: PlaybackHandoffRejection::RuntimeFenceChanged,
                    deadline: 463, // Resolve before the next transport command.
                });
            }
            // 11. Live Pause -> Resume -> Seek transport round-trip
            464 => {
                client
                    .command(PlaybackCommand::Pause)
                    .map_err(|_| "pause queue full")?;
            }
            468 => {
                client
                    .command(PlaybackCommand::PlayFrom(2_048))
                    .map_err(|_| "play_from queue full")?;
            }
            _ => {}
        }

        let before_frame = client
            .status()
            .ok_or("status closed")?
            .performance_frame
            .load(Acquire);
        let elapsed_ns = measured_callback_render(&mut backend, &mut block)?;
        durations_ns.push(elapsed_ns);
        let is_playing = client
            .status()
            .ok_or("status closed")?
            .playing
            .load(Acquire);
        if is_playing {
            playing_durations_ns.push(elapsed_ns);
        }
        if elapsed_ns > block_period_ns {
            above_period_events.push((step, elapsed_ns as f64 / 1_000.0, is_playing));
        }

        // Track cumulative real-time backlog against block_period_ns
        backlog_ns = backlog_ns
            .saturating_add(elapsed_ns)
            .saturating_sub(block_period_ns);
        if backlog_ns > 0 {
            late_blocks += 1;
            max_backlog_ns = max_backlog_ns.max(backlog_ns);
        }

        let mut block_audible = false;
        for frame in &block {
            if !frame[0].is_finite() || !frame[1].is_finite() {
                non_finite_samples += 1;
            } else {
                let amp = frame[0].abs().max(frame[1].abs());
                peak_abs = peak_abs.max(amp);
                if amp > 1.0e-6 {
                    block_audible = true;
                }
            }
        }
        if block_audible {
            audible_blocks += 1;
        }
        update_checksum(&mut pcm_checksum, &block);

        let status = client.status().ok_or("status closed")?;
        let after_frame = status.performance_frame.load(Acquire);
        if after_frame == before_frame && status.playing.load(Acquire) {
            buffering_blocks += 1;
        }
        let applied_now = status.applied_revision.load(Acquire);
        if applied_now > last_applied_id {
            last_applied_id = applied_now;
            revisions_applied += 1;
        }

        if let Some(expected) = pending_rejection {
            if applied_now != expected_applied {
                return Err("fault injection unexpectedly replaced active revision".into());
            }
            if expected.observed(step, status.rejected_revision())? {
                pending_rejection = None;
                faults_injected_and_recovered += 1;
            } else {
                rejection_wait_blocks += 1;
                // When a pending stream window stalls playback, a tight retry
                // loop can exhaust every attempt in less than one audio period.
                // Pace only these retries, outside callback timing and probes.
                if is_playing && after_frame == before_frame && elapsed_ns < block_period_ns {
                    let remaining = u64::try_from(block_period_ns - elapsed_ns)?;
                    thread::sleep(Duration::from_nanos(remaining));
                }
            }
        }
    }

    let wall_ms = soak_start.elapsed().as_secs_f64() * 1_000.0;

    if client
        .status()
        .ok_or("status closed")?
        .applied_revision
        .load(Acquire)
        != expected_applied
    {
        return Err(format!(
            "final applied revision {} != expected {expected_applied}",
            client
                .status()
                .ok_or("status closed")?
                .applied_revision
                .load(Acquire)
        )
        .into());
    }
    if pending_rejection.is_some() || faults_injected_and_recovered != 3 {
        return Err("not all controlled faults resolved".into());
    }
    if rejection_wait_blocks > 0 {
        println!("streamed rejection block={block_frames} waited_blocks={rejection_wait_blocks}");
    }
    if non_finite_samples != 0 {
        return Err(format!("non-finite samples observed: {non_finite_samples}").into());
    }
    if audible_blocks < MEASURED_BLOCKS / 2 {
        return Err(format!(
            "too few audible blocks ({audible_blocks}/{MEASURED_BLOCKS}); peak={peak_abs}"
        )
        .into());
    }

    // Retire remaining domain B + clean shutdown under zero-alloc verification
    let control = output
        .publication
        .control()
        .ok_or("missing publication control")?;
    if !control.retire_audio_candidate_domain(domain_b) {
        return Err("failed to retire stream domain_b".into());
    }
    control.request_shutdown();

    let mut domain_b_report: Option<PagePoolReport> = None;
    let shutdown_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        measured_callback_render(&mut backend, &mut block)?;
        reclaim_calls_total_items += control.reclaim();
        if domain_a_report.is_none() {
            domain_a_report = control.recover_audio_candidate_domain(domain_a);
        }
        if domain_b_report.is_none() {
            domain_b_report = control.recover_audio_candidate_domain(domain_b);
        }
        let unreturned = control
            .unreturned_resident_graphs_on_control()
            .unwrap_or(usize::MAX);
        if domain_a_report.is_some() && domain_b_report.is_some() && unreturned == 0 {
            break;
        }
        if Instant::now() >= shutdown_deadline {
            return Err(format!(
                "shutdown timed out: domain_a={} domain_b={} unreturned={unreturned}",
                domain_a_report.is_some(),
                domain_b_report.is_some()
            )
            .into());
        }
        thread::yield_now();
    }

    let domain_a_report = domain_a_report.ok_or("missing domain_a report")?;
    let domain_b_report = domain_b_report.ok_or("missing domain_b report")?;
    for (name, report) in [("domain_a", domain_a_report), ("domain_b", domain_b_report)] {
        let accounted = report.queued_pages_reclaimed
            + report.held_return_pages_reclaimed
            + report.worker_pages_reclaimed;
        if !report.worker_joined || !report.accounting_complete || accounted != report.page_buffers
        {
            return Err(format!(
                "{name} incomplete retirement: joined={} complete={} pages={accounted}/{}",
                report.worker_joined, report.accounting_complete, report.page_buffers
            )
            .into());
        }
    }

    let unreturned_graphs_at_end = control
        .unreturned_resident_graphs_on_control()
        .ok_or("missing unreturned graph count")?;
    if unreturned_graphs_at_end != 0 {
        return Err(format!("leaked {unreturned_graphs_at_end} resident graphs").into());
    }

    client.close();
    backend.close();
    output.publication.close();
    drop(output);

    durations_ns.sort_unstable();
    playing_durations_ns.sort_unstable();
    let above_period = durations_ns
        .iter()
        .filter(|&&ns| ns > block_period_ns)
        .count();
    let playing_above_period = playing_durations_ns
        .iter()
        .filter(|&&ns| ns > block_period_ns)
        .count();

    Ok(SoakReport {
        block_frames,
        block_period_us,
        workers,
        measured_blocks: MEASURED_BLOCKS,
        audible_blocks,
        buffering_blocks,
        non_finite_samples,
        pcm_checksum,
        peak_abs,
        p50_us: percentile_us(&durations_ns, 50),
        p95_us: percentile_us(&durations_ns, 95),
        p99_us: percentile_us(&durations_ns, 99),
        max_us: durations_ns[durations_ns.len() - 1] as f64 / 1_000.0,
        above_period,
        above_period_events,
        playing_p99_us: percentile_us(&playing_durations_ns, 99),
        playing_max_us: playing_durations_ns[playing_durations_ns.len() - 1] as f64 / 1_000.0,
        playing_above_period,
        late_blocks,
        max_backlog_us: max_backlog_ns as f64 / 1_000.0,
        revisions_submitted,
        revisions_applied,
        faults_injected_and_recovered,
        reclaim_calls_total_items,
        unreturned_graphs_at_end,
        domain_retained_bytes,
        domain_peak_bytes,
        domain_a_report,
        domain_b_report,
        wall_ms,
    })
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1).peekable();
    let blocks: &[usize] = if args.next_if(|arg| arg == "--sweep").is_some() {
        &[128, 256, 64, 32, 16]
    } else {
        &[128, 256]
    };
    let cores = thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let max_workers = cores
        .saturating_sub(1)
        .min(hex_audio::worker_pool::MAX_WORKERS);
    let workers = match (args.next().as_deref(), args.next(), args.next()) {
        (None, None, None) => max_workers,
        (Some("--workers"), Some(count), None) => {
            let count = count.parse::<usize>()?;
            if count > max_workers {
                return Err(format!("worker count exceeds available maximum {max_workers}").into());
            }
            count
        }
        _ => return Err("usage: profile_endurance_soak [--sweep] [--workers N]".into()),
    };
    let hw = hardware_name();
    let sine_table = Arc::new(SineTable::new());

    // Build baseline workload for parity + accounted storage snapshot
    let mut probe_workload = build_100_track_workload("probe")?;
    let device_count = probe_workload.device_count;

    println!(
        "hex m32 #3721 100-track endurance soak: hardware={hw} cores={cores} workers={workers} dsp_threads={} rate={SAMPLE_RATE} tracks={TOTAL_TRACKS} (streamed_audio={STREAMED_TRACKS} resident_audio={RESIDENT_TRACKS} midi_instruments={MIDI_TRACKS}) native_devices={device_count} warmup_blocks={WARMUP_BLOCKS} measured_blocks={MEASURED_BLOCKS}",
        workers + 1
    );

    // 1. Accounted storage ledger snapshot (old / candidate / detached tails / retired)
    let storage = measure_accounted_storage_handoff(&mut probe_workload, &sine_table)?;
    println!(
        "accounted_memory: old_bytes={} candidate_bytes={} detached_tail_bytes={} candidate_after_handoff_bytes={} retired_bytes={} playback_accounted_bytes={} resident_pcm_frames={}",
        storage.old_bytes,
        storage.candidate_bytes,
        storage.detached_tail_bytes,
        storage.candidate_after_bytes,
        storage.retired_bytes,
        storage.playback_accounted_bytes,
        storage.resident_pcm_frames
    );

    // 2. Bit-exact serial vs parallel (AudioWorkerPool) parity
    for &block_frames in blocks {
        let parity =
            verify_serial_vs_parallel_parity(&probe_workload, &sine_table, block_frames, workers)?;
        println!(
            "parity block={}: blocks={} serial_vs_parallel_bit_exact=true checksum=0x{:016x} peak={:.5} serial_mean_us={:.2} parallel_mean_us={:.2} speedup={:.2}x",
            parity.block_frames,
            parity.blocks,
            parity.checksum,
            parity.peak_abs,
            parity.serial_mean_us,
            parity.parallel_mean_us,
            parity.serial_mean_us / parity.parallel_mean_us.max(0.001)
        );
    }
    drop(probe_workload);

    // 3. Full integrated 100-track endurance soak
    for &block_frames in blocks {
        let report = run_endurance_soak_scenario(block_frames, workers, &sine_table)?;
        let a_pages = report.domain_a_report.queued_pages_reclaimed
            + report.domain_a_report.held_return_pages_reclaimed
            + report.domain_a_report.worker_pages_reclaimed;
        let b_pages = report.domain_b_report.queued_pages_reclaimed
            + report.domain_b_report.held_return_pages_reclaimed
            + report.domain_b_report.worker_pages_reclaimed;
        println!(
            "soak block={} period_us={:.2} workers={} measured_blocks={} wall_ms={:.2} callback_allocs=(0,0,0,0) p50_us={:.2} p95_us={:.2} p99_us={:.2} max_us={:.2} above_period={} playing_p99_us={:.2} playing_max_us={:.2} playing_above_period={} above_period_events(step,us,playing)={:?} late_blocks={} max_backlog_us={:.2}",
            report.block_frames,
            report.block_period_us,
            report.workers,
            report.measured_blocks,
            report.wall_ms,
            report.p50_us,
            report.p95_us,
            report.p99_us,
            report.max_us,
            report.above_period,
            report.playing_p99_us,
            report.playing_max_us,
            report.playing_above_period,
            report.above_period_events,
            report.late_blocks,
            report.max_backlog_us,
        );
        println!(
            "soak_custody block={} revisions_submitted={} revisions_applied={} faults_recovered={} reclaimed_items={} unreturned_graphs={} stream_domain_retained_bytes={} stream_domain_peak_bytes={} domain_a_buffers={}/{} domain_b_buffers={}/{} shutdown_joined={} audible_blocks={} buffering_blocks={} non_finite={} peak={:.5} pcm_checksum=0x{:016x}",
            report.block_frames,
            report.revisions_submitted,
            report.revisions_applied,
            report.faults_injected_and_recovered,
            report.reclaim_calls_total_items,
            report.unreturned_graphs_at_end,
            report.domain_retained_bytes,
            report.domain_peak_bytes,
            a_pages,
            report.domain_a_report.page_buffers,
            b_pages,
            report.domain_b_report.page_buffers,
            report.domain_a_report.worker_joined && report.domain_b_report.worker_joined,
            report.audible_blocks,
            report.buffering_blocks,
            report.non_finite_samples,
            report.peak_abs,
            report.pcm_checksum,
        );
    }

    println!(
        "note: headless prepared callback + AudioWorkerPool + hex-stream soak; no CPAL stream, physical device deadline, UI, or listening acceptance is claimed"
    );
    Ok(())
}

#[test]
fn streamed_rejection_must_match_by_the_last_pre_transport_block() {
    use PlaybackHandoffRejection::{FreshRuntimeCancelled, RuntimeFenceChanged};
    let expected = ExpectedRejection {
        revision: 10,
        reason: RuntimeFenceChanged,
        deadline: 463,
    };
    let prior = Some((9, FreshRuntimeCancelled));
    assert!(!expected.observed(432, prior).unwrap());
    assert!(
        expected
            .observed(463, Some((10, RuntimeFenceChanged)))
            .unwrap()
    );
    assert!(expected.observed(463, prior).is_err());
    assert!(expected.observed(463, None).is_err());
    assert!(
        expected
            .observed(432, Some((10, FreshRuntimeCancelled)))
            .is_err()
    );
    assert!(
        expected
            .observed(432, Some((11, RuntimeFenceChanged)))
            .is_err()
    );
}
