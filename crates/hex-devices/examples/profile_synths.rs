//! Release microbenchmark for `hex.instrument.wavetable`, `hex.instrument.subtractive`,
//! `hex.instrument.multisample`, and `hex.instrument.fm4`.
//!
//! Run with:
//! `cargo run --release -p hex-devices --example profile_synths`

use hex_devices::fm4::device::FM4_DEFINITION;
use hex_devices::multisample::{
    KeyZoneSpec, MULTISAMPLE_DEFINITION, MultisampleState, ZoneOverlapPolicy,
};
use hex_devices::subtractive::SUBTRACTIVE_DEFINITION;
use hex_devices::wavetable::{WAVETABLE_DEFINITION, WavetableInterpolation, WavetableState};
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, EMPTY_DEVICE_RESOURCES, MutableInstrumentRuntime,
    NativeInstrumentDefinition, NativeInstrumentEvent, StereoFrame, TuningTable,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, NativeDeviceMetadata,
};
use std::f64::consts::TAU;
use std::hint::black_box;
use std::time::{Duration, Instant};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_SIZE: usize = 256;

fn fnv1a_frames(frames: &[StereoFrame]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &[l, r] in frames {
        for b in l.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        for b in r.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn bench_runtime(name: &str, warmup: usize, iters: usize, mut run: impl FnMut(&mut [StereoFrame])) {
    let mut buf = vec![[0.0_f32; 2]; BLOCK_SIZE];
    for _ in 0..warmup {
        run(&mut buf);
        black_box(&buf);
    }
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    for _ in 0..iters {
        let t0 = Instant::now();
        run(&mut buf);
        black_box(&buf);
        let dt = t0.elapsed();
        best = best.min(dt);
        total += dt;
    }
    let hash = fnv1a_frames(&buf);
    let best_ns = best.as_secs_f64() * 1e9;
    let avg_ns = (total.as_secs_f64() * 1e9) / (iters as f64);
    println!("{name:24} best={best_ns:8.1} ns/blk  avg={avg_ns:8.1} ns/blk  hash={hash:#018x}");
}

fn make_wavetable_runtime(
    table_pcm: &[StereoFrame],
    table_position: f32,
) -> (Box<dyn MutableInstrumentRuntime>, DeviceResourceView<'_>) {
    let slot = DeviceAssetSlot::new(1).expect("slot");
    let asset = DeviceAssetKey::new(42).expect("asset");
    let view = DeviceResourceView {
        slot,
        identity: DeviceResourceIdentity {
            asset,
            content: [7; 32],
            derivation_version: 1,
            derivation: [9; 32],
        },
        sample_rate: SAMPLE_RATE,
        pcm: DeviceResourcePcm::Stereo(table_pcm),
    };
    let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
    let tuning = TuningTable::default();
    let state = WavetableState {
        source: hex_devices::wavetable::WavetableSource::Asset(slot),
        frame_size: 256,
        table_position,
        gain: 1.0,
        attack_seconds: 0.002,
        release_seconds: 0.5,
        interpolation: WavetableInterpolation::CubicHermite,
        mix: Default::default(),
        voice_limit: 32,
    }
    .to_native_with_asset(DeviceAssetReference { slot, asset })
    .expect("wavetable state");
    let context = DevicePreparationContext {
        sample_rate: SAMPLE_RATE,
        tuning: &tuning,
        resources: &resources,
    };
    let prepared = WAVETABLE_DEFINITION
        .prepare_instrument(&state, &context)
        .expect("prepare wavetable");
    let factory = prepared
        .prepare_mutable_runtime()
        .expect("mutable runtime")
        .expect("some factory");
    (factory.create_runtime(), view)
}

fn make_subtractive_runtime() -> Box<dyn MutableInstrumentRuntime> {
    let tuning = TuningTable::default();
    let state = SUBTRACTIVE_DEFINITION
        .default_state()
        .expect("subtractive default");
    let context = DevicePreparationContext {
        sample_rate: SAMPLE_RATE,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = SUBTRACTIVE_DEFINITION
        .prepare_instrument(&state, &context)
        .expect("prepare subtractive");
    let factory = prepared
        .prepare_mutable_runtime()
        .expect("mutable runtime")
        .expect("some factory");
    factory.create_runtime()
}

fn trigger_voices(
    rt: &mut dyn MutableInstrumentRuntime,
    count: usize,
    pitch_bend: Option<i16>,
    resources: &dyn hex_lattice::DeviceResources,
) {
    let mut events = Vec::with_capacity(count + 1);
    for i in 0..count {
        events.push(NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: (i + 1) as u64,
            pitch: 48 + (i as u8 * 2) % 36,
            velocity: 100,
        });
    }
    if let Some(bend) = pitch_bend {
        events.push(NativeInstrumentEvent::PitchBend {
            frame_offset: 0,
            value: bend,
        });
    }
    let mut warm = [[0.0_f32; 2]; BLOCK_SIZE];
    rt.preflight_events(&events, BLOCK_SIZE, resources)
        .expect("preflight");
    rt.process_block(&events, &mut warm, resources);
}

fn main() {
    // 4 stereo wavetable frames of 256 samples each (1024 frames total).
    let mut table_pcm = Vec::with_capacity(256 * 4);
    for table in 0..4 {
        let harmonic = (table + 1) as f64;
        for i in 0..256 {
            let ph = TAU * (i as f64) / 256.0;
            let l = ((ph * harmonic).sin() * 0.7 + (ph * (harmonic + 1.0)).cos() * 0.2) as f32;
            let r = ((ph * harmonic).cos() * 0.7 + (ph * (harmonic + 2.0)).sin() * 0.2) as f32;
            table_pcm.push([l, r]);
        }
    }

    println!("Synth profile: {SAMPLE_RATE} Hz, {BLOCK_SIZE} frames/block");

    // 1. Wavetable benchmarks
    {
        let (mut rt, view) = make_wavetable_runtime(&table_pcm, 0.35);
        let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
        bench_runtime("wavetable_idle", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &resources).unwrap();
            rt.process_block(&[], buf, &resources);
        });
    }
    {
        let (mut rt, view) = make_wavetable_runtime(&table_pcm, 0.35);
        let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
        trigger_voices(rt.as_mut(), 4, None, &resources);
        bench_runtime("wavetable_4v_morph", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &resources).unwrap();
            rt.process_block(&[], buf, &resources);
        });
    }
    {
        let (mut rt, view) = make_wavetable_runtime(&table_pcm, 0.35);
        let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
        trigger_voices(rt.as_mut(), 16, None, &resources);
        bench_runtime("wavetable_16v_morph", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &resources).unwrap();
            rt.process_block(&[], buf, &resources);
        });
    }
    {
        let (mut rt, view) = make_wavetable_runtime(&table_pcm, 0.35);
        let resources = BorrowedDeviceResources(std::slice::from_ref(&view));
        trigger_voices(rt.as_mut(), 16, Some(4096), &resources);
        bench_runtime("wavetable_16v_bend", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &resources).unwrap();
            rt.process_block(&[], buf, &resources);
        });
    }

    // 2. Subtractive benchmarks
    {
        let mut rt = make_subtractive_runtime();
        bench_runtime("subtractive_idle", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_subtractive_runtime();
        trigger_voices(rt.as_mut(), 4, None, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("subtractive_4v_steady", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_subtractive_runtime();
        trigger_voices(rt.as_mut(), 16, None, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("subtractive_16v_steady", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_subtractive_runtime();
        trigger_voices(rt.as_mut(), 16, None, &EMPTY_DEVICE_RESOURCES);
        let note_offs: Vec<NativeInstrumentEvent> = (0..16)
            .map(|i| NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: (i + 1) as u64,
            })
            .collect();
        let mut warm = [[0.0_f32; 2]; BLOCK_SIZE];
        rt.preflight_events(&note_offs, BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        rt.process_block(&note_offs, &mut warm, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("subtractive_16v_release", 2, 10, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }

    // 3. Multisample benchmarks (4 stereo zones, 5 seconds per zone so voices stay active)
    let zone_frames = SAMPLE_RATE as usize * 5;
    let zone_pcms: Vec<Vec<StereoFrame>> = (0..4)
        .map(|z| {
            let freq = 220.0 * 2.0_f64.powf(z as f64 * 0.25);
            (0..zone_frames)
                .map(|i| {
                    let ph = TAU * freq * (i as f64) / f64::from(SAMPLE_RATE);
                    [ph.sin() as f32 * 0.5, ph.cos() as f32 * 0.5]
                })
                .collect()
        })
        .collect();
    let ms_views: Vec<DeviceResourceView<'_>> = zone_pcms
        .iter()
        .enumerate()
        .map(|(z, pcm)| DeviceResourceView {
            slot: DeviceAssetSlot::new((z + 1) as u32).expect("slot"),
            identity: DeviceResourceIdentity {
                asset: DeviceAssetKey::new((100 + z) as u64).expect("asset"),
                content: [(10 + z) as u8; 32],
                derivation_version: 1,
                derivation: [(20 + z) as u8; 32],
            },
            sample_rate: SAMPLE_RATE,
            pcm: DeviceResourcePcm::Stereo(pcm),
        })
        .collect();
    let ms_resources = BorrowedDeviceResources(&ms_views);
    let make_ms_runtime = || -> Box<dyn MutableInstrumentRuntime> {
        let zones: Vec<KeyZoneSpec> = (0..4)
            .map(|z| KeyZoneSpec {
                slot: DeviceAssetSlot::new((z + 1) as u32).expect("slot"),
                low_key: (z * 32) as u8,
                high_key: ((z + 1) * 32 - 1) as u8,
                low_velocity: 1,
                high_velocity: 127,
                root_key: (z * 32 + 16) as u8,
                detune_cents: 0.0,
                gain: 1.0,
                release_seconds: 0.5,
            })
            .collect();
        let refs: Vec<DeviceAssetReference> = (0..4)
            .map(|z| DeviceAssetReference {
                slot: DeviceAssetSlot::new((z + 1) as u32).expect("slot"),
                asset: DeviceAssetKey::new((100 + z) as u64).expect("asset"),
            })
            .collect();
        let state = MultisampleState {
            gain: 1.0,
            overlap_policy: ZoneOverlapPolicy::FirstMatch,
            voice_limit: 64,
            zones,
        }
        .to_native_with_assets(refs)
        .expect("multisample state");
        let tuning = TuningTable::default();
        let context = DevicePreparationContext {
            sample_rate: SAMPLE_RATE,
            tuning: &tuning,
            resources: &ms_resources,
        };
        MULTISAMPLE_DEFINITION
            .prepare_instrument(&state, &context)
            .expect("prepare multisample")
            .prepare_mutable_runtime()
            .expect("mutable runtime")
            .expect("some factory")
            .create_runtime()
    };
    {
        let mut rt = make_ms_runtime();
        bench_runtime("multisample_idle", 20, 400, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &ms_resources).unwrap();
            rt.process_block(&[], buf, &ms_resources);
        });
    }
    {
        let mut rt = make_ms_runtime();
        trigger_voices(rt.as_mut(), 4, None, &ms_resources);
        bench_runtime("multisample_4v", 20, 200, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &ms_resources).unwrap();
            rt.process_block(&[], buf, &ms_resources);
        });
    }
    {
        let mut rt = make_ms_runtime();
        trigger_voices(rt.as_mut(), 16, None, &ms_resources);
        bench_runtime("multisample_16v", 20, 200, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &ms_resources).unwrap();
            rt.process_block(&[], buf, &ms_resources);
        });
    }
    {
        let mut rt = make_ms_runtime();
        trigger_voices(rt.as_mut(), 16, Some(4096), &ms_resources);
        bench_runtime("multisample_16v_bend", 20, 200, |buf| {
            rt.preflight_events(&[], BLOCK_SIZE, &ms_resources).unwrap();
            rt.process_block(&[], buf, &ms_resources);
        });
    }

    // ---- FM4 ----
    let make_fm4_runtime = || -> Box<dyn MutableInstrumentRuntime> {
        let tuning = TuningTable::default();
        let state = FM4_DEFINITION.default_state().expect("fm4 default");
        let context = DevicePreparationContext {
            sample_rate: SAMPLE_RATE,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        FM4_DEFINITION
            .prepare_instrument(&state, &context)
            .expect("prepare fm4")
            .prepare_mutable_runtime()
            .expect("mutable runtime")
            .expect("some factory")
            .create_runtime()
    };
    {
        let mut rt = make_fm4_runtime();
        bench_runtime("fm4_idle", 20, 400, |buf| {
            buf.fill([0.0; 2]);
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let primary = make_fm4_runtime();
        let mut scratch = make_fm4_runtime();
        bench_runtime("fm4_idle_twin_block", 20, 400, |buf| {
            buf.fill([0.0; 2]);
            scratch.copy_history_from(primary.as_ref());
            scratch
                .preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            scratch.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_fm4_runtime();
        trigger_voices(rt.as_mut(), 4, None, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("fm4_4v_steady", 20, 200, |buf| {
            buf.fill([0.0; 2]);
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_fm4_runtime();
        trigger_voices(rt.as_mut(), 16, None, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("fm4_16v_steady", 20, 200, |buf| {
            buf.fill([0.0; 2]);
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
    {
        let mut rt = make_fm4_runtime();
        trigger_voices(rt.as_mut(), 16, Some(4096), &EMPTY_DEVICE_RESOURCES);
        let cc_timbre = [NativeInstrumentEvent::ControlChange {
            frame_offset: 0,
            cc: 74,
            value: 96,
        }];
        let mut scratch = vec![[0.0_f32; 2]; BLOCK_SIZE];
        rt.preflight_events(&cc_timbre, BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        rt.process_block(&cc_timbre, &mut scratch, &EMPTY_DEVICE_RESOURCES);
        bench_runtime("fm4_16v_bend_timbre", 20, 200, |buf| {
            buf.fill([0.0; 2]);
            rt.preflight_events(&[], BLOCK_SIZE, &EMPTY_DEVICE_RESOURCES)
                .unwrap();
            rt.process_block(&[], buf, &EMPTY_DEVICE_RESOURCES);
        });
    }
}
