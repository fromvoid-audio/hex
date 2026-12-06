//! Reproducible `--release` benchmark baseline for M93 (#15337):
//! 1. Steady-state 256-frame callback rendering at 48 kHz across 1, 16, and 48 tracks
//!    with EQ `NodeSignalObserver` OFF vs ON under `AudioWorkerPool`.
//! 2. Repeated live EQ node drag graph handoffs (`try_inherit_runtime_in_control_context`)
//!    across 1, 16, and 48 tracks.
//!
//! Run with:
//! `cargo run --release -p hex-audio --example profile_eq_spectrum_and_handoff`
use hex_audio::{
    AudioWorkerPool, prepared,
    spectrum_worker::{SpectrumStamp, SpectrumTargetId, spawn_spectrum_worker},
};
use hex_devices::{
    SineTable,
    eq::{EQ_TYPE_ID, EqState, Node, NodeId},
};
use hex_engine::{
    Audio, Frame, PostNodeIdentity, PreparedRevision, ProcessorChainOwner, playback::Playback,
};
use hex_lattice_contract::NativeDeviceMetadata;
use hex_project::{Command, Created, DeviceId, Editor, Project, TrackId};
use std::{collections::BTreeMap, error::Error, hint::black_box, sync::Arc, time::Instant};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const BUDGET_NS: f64 = (BLOCK_FRAMES as f64 / SAMPLE_RATE as f64) * 1_000_000_000.0;
const WARMUP_BLOCKS: usize = 32;
const MEASURED_BLOCKS: usize = 256;
const HANDOFF_STEPS: usize = 64;
const SOURCE_FRAMES: usize = BLOCK_FRAMES * (WARMUP_BLOCKS + MEASURED_BLOCKS + HANDOFF_STEPS + 16);

struct Fixture {
    editor: Editor,
    media: BTreeMap<hex_project::AssetId, Audio>,
    sine: Arc<SineTable>,
    track0: TrackId,
    eq0: DeviceId,
    node0: NodeId,
}

fn build_fixture(track_count: usize) -> Result<Fixture, Box<dyn Error>> {
    let mut editor = Editor::new(Project::new(SAMPLE_RATE)?, 128)?;
    let mut media = BTreeMap::new();
    let mut track0 = None;
    let mut eq0 = None;
    let node0 = NodeId::new(1)?;

    for i in 0..track_count {
        let Created::Imported { track, asset, .. } = editor.execute(Command::from(
            hex_project::ClipCommand::ImportPreparedAudioTrack {
                name: format!("track-{i}"),
                path: format!("memory/track-{i}.wav").into(),
                source_sample_rate: SAMPLE_RATE,
                source_frames: SOURCE_FRAMES as u64,
                playback_frames: SOURCE_FRAMES as u64,
                conversion_version: hex_project::IDENTITY_CONVERSION,
            },
        ))?
        else {
            return Err("expected imported audio track".into());
        };
        let frames: Vec<Frame> = (0..SOURCE_FRAMES)
            .map(|n| {
                let phase = n as f32 * (0.011 + i as f32 * 0.0009);
                [phase.sin() * 0.04, (phase * 1.07).cos() * 0.04]
            })
            .collect();
        media.insert(asset, Audio::new(SAMPLE_RATE, frames)?);

        let mut eq_state = EqState::default();
        eq_state.add(Node::new(node0, 1_000.0, 3.0, 0)?)?;
        let Created::Device(eq_device) =
            editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: eq_state.encode()?,
            }))?
        else {
            return Err("expected eq device".into());
        };
        for state in [
            hex_devices::filter::DEFINITION.default_state()?,
            hex_devices::compressor::COMPRESSOR_DEFINITION.default_state()?,
        ] {
            editor.execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))?;
        }
        if i == 0 {
            track0 = Some(track);
            eq0 = Some(eq_device);
        }
    }

    // Add a Main limiter (introduces lookahead latency so compensated/pipelined
    // wave scheduling is exercised cleanly, matching real mix sessions).
    editor.execute(Command::from(
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state: hex_devices::limiter::DEFINITION.default_state()?,
        },
    ))?;

    Ok(Fixture {
        editor,
        media,
        sine: Arc::new(SineTable::new()),
        track0: track0.ok_or("missing track0")?,
        eq0: eq0.ok_or("missing eq0")?,
        node0,
    })
}

#[derive(Clone, Copy)]
struct TimingSummary {
    median: u64,
    p99: u64,
    max: u64,
}

fn summarize_ns(mut samples: Vec<u64>) -> TimingSummary {
    samples.sort_unstable();
    let median = samples[samples.len() / 2];
    let p99 = samples[(samples.len() * 99) / 100];
    let max = *samples.last().unwrap_or(&0);
    TimingSummary { median, p99, max }
}

fn measure_steady_state(
    revision: Arc<PreparedRevision>,
    track0: TrackId,
    eq0: DeviceId,
    observer_on: bool,
    workers: usize,
) -> Result<(TimingSummary, Vec<Frame>), Box<dyn Error>> {
    let initial_stamp = SpectrumStamp {
        target: SpectrumTargetId(0),
        generation: 0,
        sample_rate_hz: SAMPLE_RATE,
        applied_revision: 0,
    };
    let (capture, mut reader, reaper) = spawn_spectrum_worker(initial_stamp)?;
    let (mut control, mut callback) = prepared::channel_with_spectrum(SAMPLE_RATE, Some(capture))?;
    if workers > 0 {
        callback.attach_worker_pool_on_control(AudioWorkerPool::new(workers, SAMPLE_RATE)?);
    }
    let pub_rev = control
        .publish_with_policy_and_context_generation(
            Playback::try_from_prepared_with_session(revision)?,
            prepared::PublicationPolicy::InheritRuntime,
            1,
        )
        .map_err(|e| format!("publish failed: {e:?}"))?;
    control
        .command(hex_engine::PlaybackCommand::Play)
        .map_err(|e| format!("play failed: {e:?}"))?;
    if observer_on {
        control
            .spectrum_target
            .select(
                PostNodeIdentity::new(
                    ProcessorChainOwner::Track(track0.value()),
                    eq0.value(),
                    EQ_TYPE_ID,
                ),
                1,
                pub_rev,
                SAMPLE_RATE,
            )
            .map_err(|e| format!("select spectrum failed: {e:?}"))?;
    }

    let mut block = [[0.0_f32; 2]; BLOCK_FRAMES];
    let now = Instant::now();
    for _ in 0..WARMUP_BLOCKS {
        callback.begin_block();
        callback.render(&mut block)?;
        let _ = callback.finish_spectrum_block(now, true);
        let _ = reader.try_latest();
    }

    let mut samples_ns = Vec::with_capacity(MEASURED_BLOCKS);
    let mut last_block = Vec::new();
    for i in 0..MEASURED_BLOCKS {
        let start = Instant::now();
        callback.begin_block();
        callback.render(&mut block)?;
        let _ = callback.finish_spectrum_block(start, true);
        let elapsed_ns = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        samples_ns.push(elapsed_ns);
        let _ = reader.try_latest();
        if i + 1 == MEASURED_BLOCKS {
            last_block = block.to_vec();
        }
    }
    black_box(&block);
    drop(callback);
    drop(control);
    drop(reaper);
    Ok((summarize_ns(samples_ns), last_block))
}

fn measure_eq_drag_handoffs(
    fixture: &Fixture,
    workers: usize,
) -> Result<(TimingSummary, TimingSummary), Box<dyn Error>> {
    let base_rev = Arc::new(PreparedRevision::prepare(
        fixture.editor.project(),
        &fixture.media,
        Arc::clone(&fixture.sine),
        None,
    )?);
    let mut active = Playback::try_from_prepared_with_session(base_rev)?;
    active.apply(hex_engine::PlaybackCommand::Play);
    let mut pool = AudioWorkerPool::new(workers, SAMPLE_RATE)?;
    let mut block = [[0.0_f32; 2]; BLOCK_FRAMES];
    for _ in 0..WARMUP_BLOCKS {
        active.render_with_signal_observers_and_wave(&mut block, None, None, Some(&mut pool))?;
    }

    // Pre-compile all drag-step Playback candidates off-callback to isolate
    // audio-thread handoff + callback render cost.
    let mut candidates = Vec::with_capacity(HANDOFF_STEPS);
    for step in 0..HANDOFF_STEPS {
        let frac = step as f32 / (HANDOFF_STEPS - 1) as f32;
        let freq = 200.0 * (20.0_f32).powf(frac);
        let gain = -6.0 + 12.0 * frac;
        let mut eq = EqState::default();
        eq.add(Node::new(fixture.node0, freq, gain, 0)?)?;
        let preview = fixture
            .editor
            .project()
            .preview_device_edit(&Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: fixture.eq0,
                    state: eq.encode()?,
                },
            ))?;
        let rev = Arc::new(PreparedRevision::prepare(
            &preview,
            &fixture.media,
            Arc::clone(&fixture.sine),
            None,
        )?);
        candidates.push(Playback::try_from_prepared_with_session(rev)?);
    }

    let mut handoff_ns = Vec::with_capacity(HANDOFF_STEPS);
    let mut total_ns = Vec::with_capacity(HANDOFF_STEPS);
    for mut next in candidates {
        let start = Instant::now();
        next.try_inherit_runtime_in_control_context(&mut active, Some(1), Some(1))
            .map_err(|e| format!("handoff failed: {e:?}"))?;
        let after_handoff = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        active = next;
        active.render_with_signal_observers_and_wave(&mut block, None, None, Some(&mut pool))?;
        let total = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        handoff_ns.push(after_handoff);
        total_ns.push(total);
    }
    black_box(&block);
    Ok((summarize_ns(handoff_ns), summarize_ns(total_ns)))
}

fn measure_eq_drag_live_preview(
    fixture: &Fixture,
    workers: usize,
) -> Result<(TimingSummary, TimingSummary, u64), Box<dyn Error>> {
    use hex_audio::live_parameter_preview::Target;
    use hex_audio::prepared::{self, PublicationPolicy};
    use hex_devices::eq::NodeParameter;
    use hex_engine::{AudioSourceContext, PlaybackCommand, ProcessorChainOwner};
    use hex_lattice::{
        NativeTransientBatch, NativeTransientOperation, NativeTransientValue,
        ProcessorInstanceIdentity,
    };
    use hex_lattice_contract::ParameterValue;
    use std::sync::atomic::Ordering::Acquire;

    let base_rev = Arc::new(PreparedRevision::prepare(
        fixture.editor.project(),
        &fixture.media,
        Arc::clone(&fixture.sine),
        None,
    )?);
    let (mut control, mut callback) = prepared::channel_with_worker_pool(SAMPLE_RATE, workers)?;
    control.configure_device_resource_publication_on_control(
        hex_engine::AudioStorageLedgerReservation {
            data_rows: 1024,
            handle_rows: 512,
            root_rows: 256,
            max_retained_bytes: 64_000_000,
            max_construction_peak_bytes: 64_000_000,
        },
    )?;
    let context = AudioSourceContext {
        project_generation: 1,
        editor_revision: 1,
    };
    control
        .publish_with_admission_and_source_on_control(
            Playback::try_from_prepared_with_session(base_rev)?,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<(), ()>(()),
        )
        .map_err(|e| format!("publish failed: {e:?}"))?;
    control
        .command(PlaybackCommand::Play)
        .map_err(|e| format!("play command failed: {e:?}"))?;

    let mut block = [[0.0_f32; 2]; BLOCK_FRAMES];
    for _ in 0..WARMUP_BLOCKS {
        callback.begin_block();
        callback.render(&mut block)?;
    }
    let source = control
        .status
        .recording_source()
        .ok_or("active recording_source missing")?;
    let rev_before = control.status.applied_revision.load(Acquire);
    let target = Target {
        source,
        gesture_serial: 1,
    };
    let identity = ProcessorInstanceIdentity::new(
        ProcessorChainOwner::Track(fixture.track0.value()),
        fixture.eq0.value(),
    )?;
    let freq_id = fixture.node0.parameter(NodeParameter::Frequency)?;
    let gain_id = fixture.node0.parameter(NodeParameter::Gain)?;

    let mut update_ns = Vec::with_capacity(HANDOFF_STEPS);
    let mut total_ns = Vec::with_capacity(HANDOFF_STEPS);
    for step in 0..HANDOFF_STEPS {
        let frac = step as f32 / (HANDOFF_STEPS - 1) as f32;
        let freq = 200.0 * (20.0_f32).powf(frac);
        let gain = -6.0 + 12.0 * frac;
        let batch = NativeTransientBatch::try_from_slice(
            identity,
            &[
                NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: freq_id,
                    value: ParameterValue::Float(freq),
                }),
                NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: gain_id,
                    value: ParameterValue::Float(gain),
                }),
            ],
        )?;
        let start = Instant::now();
        control
            .live_parameter_preview
            .set(target, batch)
            .map_err(|r| format!("live preview set rejected: {r:?}"))?;
        let after_update = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        callback.begin_block();
        callback.render(&mut block)?;
        let total = start.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        update_ns.push(after_update);
        total_ns.push(total);
    }
    let rev_delta = control.status.applied_revision.load(Acquire) - rev_before;
    black_box(&block);
    Ok((summarize_ns(update_ns), summarize_ns(total_ns), rev_delta))
}

fn main() -> Result<(), Box<dyn Error>> {
    let allow_debug = std::env::args().any(|arg| arg == "--allow-debug");
    if cfg!(debug_assertions) && !allow_debug {
        return Err(
            "run this benchmark with --release (or pass --allow-debug for dev comparison)".into(),
        );
    }
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let workers = cores
        .saturating_sub(1)
        .min(hex_audio::worker_pool::MAX_WORKERS);
    println!(
        "m93_baseline={{\"rate\":{},\"block_frames\":{},\"budget_ns\":{:.0},\"warmup_blocks\":{},\"measured_blocks\":{},\"handoff_steps\":{},\"cores\":{},\"workers\":{},\"debug_assertions\":{}}}",
        SAMPLE_RATE,
        BLOCK_FRAMES,
        BUDGET_NS,
        WARMUP_BLOCKS,
        MEASURED_BLOCKS,
        HANDOFF_STEPS,
        cores,
        workers,
        cfg!(debug_assertions),
    );

    for tracks in [1_usize, 16, 48] {
        let fixture = build_fixture(tracks)?;
        let revision = Arc::new(PreparedRevision::prepare(
            fixture.editor.project(),
            &fixture.media,
            Arc::clone(&fixture.sine),
            None,
        )?);
        let (off, off_last) = measure_steady_state(
            Arc::clone(&revision),
            fixture.track0,
            fixture.eq0,
            false,
            workers,
        )?;
        let (on, on_last) = measure_steady_state(
            Arc::clone(&revision),
            fixture.track0,
            fixture.eq0,
            true,
            workers,
        )?;
        assert_eq!(
            off_last
                .iter()
                .map(|f| [f[0].to_bits(), f[1].to_bits()])
                .collect::<Vec<_>>(),
            on_last
                .iter()
                .map(|f| [f[0].to_bits(), f[1].to_bits()])
                .collect::<Vec<_>>(),
            "tracks={tracks}: observer=ON output must be bit-exact with observer=OFF"
        );
        let (ho, tot) = measure_eq_drag_handoffs(&fixture, workers)?;
        let (lp_upd, lp_tot, lp_rev_delta) = measure_eq_drag_live_preview(&fixture, workers)?;
        println!(
            "steady_state={{\"tracks\":{tracks},\"observer_off_ns\":{{\"median\":{},\"p99\":{},\"max\":{},\"budget_pct\":{:.2}}},\"observer_on_ns\":{{\"median\":{},\"p99\":{},\"max\":{},\"budget_pct\":{:.2}}},\"observer_slowdown_x\":{:.2}}}",
            off.median,
            off.p99,
            off.max,
            off.median as f64 * 100.0 / BUDGET_NS,
            on.median,
            on.p99,
            on.max,
            on.median as f64 * 100.0 / BUDGET_NS,
            on.median as f64 / off.median.max(1) as f64,
        );
        println!(
            "eq_drag_handoff={{\"tracks\":{tracks},\"handoff_ns\":{{\"median\":{},\"p99\":{},\"max\":{}}},\"handoff_plus_render_ns\":{{\"median\":{},\"p99\":{},\"max\":{},\"budget_pct\":{:.2}}}}}",
            ho.median,
            ho.p99,
            ho.max,
            tot.median,
            tot.p99,
            tot.max,
            tot.median as f64 * 100.0 / BUDGET_NS,
        );
        println!(
            "eq_drag_live_preview={{\"tracks\":{tracks},\"control_push_ns\":{{\"median\":{},\"p99\":{},\"max\":{}}},\"push_plus_render_ns\":{{\"median\":{},\"p99\":{},\"max\":{},\"budget_pct\":{:.2}}},\"applied_revision_delta\":{lp_rev_delta},\"speedup_x\":{:.2}}}",
            lp_upd.median,
            lp_upd.p99,
            lp_upd.max,
            lp_tot.median,
            lp_tot.p99,
            lp_tot.max,
            lp_tot.median as f64 * 100.0 / BUDGET_NS,
            tot.median as f64 / lp_tot.median.max(1) as f64,
        );
    }
    Ok(())
}
