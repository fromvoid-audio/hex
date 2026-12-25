//! Reproducible `--release` benchmark for `WavetableInstrumentRuntime`
//! audio-callback hot paths.
//!
//! Run:
//!   cargo run --release -p hex-devices --example profile_sample_synths

use hex_devices::wavetable::{WAVETABLE_DEFINITION, WavetableInterpolation, WavetableState};
use hex_lattice::{
    BorrowedDeviceResources, DevicePreparationContext, DeviceResourceIdentity, DeviceResourcePcm,
    DeviceResourceView, NativeInstrumentDefinition, NativeInstrumentEvent, StereoFrame,
    TuningTable,
};
use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};
use std::f64::consts::TAU;
use std::hint::black_box;
use std::time::Instant;

const SAMPLE_RATE: u32 = 48_000;
const BLOCK: usize = 256;

fn fnv1a_frames(frames: &[StereoFrame]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &[l, r] in frames {
        for b in l.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        for b in r.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn identity(asset: u64, tag: u8) -> DeviceResourceIdentity {
    DeviceResourceIdentity {
        asset: DeviceAssetKey::new(asset).unwrap(),
        content: [tag; 32],
        derivation_version: 1,
        derivation: [tag.wrapping_add(1); 32],
    }
}

fn bench<F: FnMut()>(name: &str, warmup: usize, iters: usize, hash: u64, mut f: F) {
    for _ in 0..warmup {
        f();
    }
    let mut best_ns = f64::INFINITY;
    let mut total_ns = 0.0;
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        let ns = t0.elapsed().as_nanos() as f64;
        if ns < best_ns {
            best_ns = ns;
        }
        total_ns += ns;
    }
    let avg_ns = total_ns / iters as f64;
    println!("{name:<28} avg={avg_ns:9.1} ns  best={best_ns:9.1} ns  hash={hash:#018x}");
}

fn main() {
    println!("hex-devices sample synths profile (sample_rate={SAMPLE_RATE}, block={BLOCK})");
    let tuning = TuningTable::default();

    // --- Wavetable fixtures ---
    let wt_slot = DeviceAssetSlot::new(1).unwrap();
    let wt_frame_size: usize = 256;
    let wt_tables: usize = 4;
    let mut wt_pcm: Vec<[f32; 2]> = Vec::with_capacity(wt_frame_size * wt_tables);
    for t in 0..wt_tables {
        let harm = (t + 1) as f64;
        for i in 0..wt_frame_size {
            let phase = TAU * (i as f64) / (wt_frame_size as f64);
            let l = (phase * harm).sin() * 0.5 + (phase * (harm + 1.0)).sin() * 0.25;
            let r = (phase * harm + 0.4).sin() * 0.5 + (phase * (harm + 2.0)).sin() * 0.25;
            wt_pcm.push([l as f32, r as f32]);
        }
    }
    let wt_view = DeviceResourceView {
        slot: wt_slot,
        identity: identity(100, 1),
        sample_rate: SAMPLE_RATE,
        pcm: DeviceResourcePcm::Stereo(&wt_pcm),
    };
    let wt_resources = BorrowedDeviceResources(std::slice::from_ref(&wt_view));
    let wt_ctx = DevicePreparationContext {
        sample_rate: SAMPLE_RATE,
        tuning: &tuning,
        resources: &wt_resources,
    };
    let wt_asset_ref = DeviceAssetReference {
        slot: wt_slot,
        asset: DeviceAssetKey::new(100).unwrap(),
    };

    let wt_prepare = |interp: WavetableInterpolation, pos: f32| {
        let state = WavetableState {
            source: hex_devices::wavetable::WavetableSource::Asset(wt_slot),
            frame_size: wt_frame_size as u16,
            table_position: pos,
            gain: 0.85,
            attack_seconds: 0.002,
            release_seconds: 0.05,
            interpolation: interp,
            mix: Default::default(),
            voice_limit: 16,
        }
        .to_native_with_asset(wt_asset_ref)
        .expect("wt state");
        let prepared = WAVETABLE_DEFINITION
            .prepare_instrument(&state, &wt_ctx)
            .expect("wt prepare");
        prepared
            .prepare_mutable_runtime()
            .expect("wt runtime")
            .expect("wt mutable")
            .create_runtime()
    };

    let chord_16: Vec<NativeInstrumentEvent> = (0..16_u64)
        .map(|k| NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: k + 1,
            pitch: (48 + k * 2) as u8,
            velocity: 100,
        })
        .collect();
    let burst_events: Vec<NativeInstrumentEvent> = {
        let mut ev = Vec::with_capacity(32);
        for k in 0..16_u64 {
            ev.push(NativeInstrumentEvent::NoteOn {
                frame_offset: (k as usize) * 8,
                occurrence_id: k + 1,
                pitch: (48 + k * 2) as u8,
                velocity: 100,
            });
            ev.push(NativeInstrumentEvent::NoteOff {
                frame_offset: (k as usize) * 8 + 4,
                occurrence_id: k + 1,
            });
        }
        ev.sort_by_key(|e| e.frame_offset());
        ev
    };

    // 1. Wavetable idle
    {
        let mut rt = wt_prepare(WavetableInterpolation::CubicHermite, 0.37);
        let mut out = [[0.0_f32; 2]; BLOCK];
        rt.process_block(&[], &mut out, &wt_resources);
        let hash = fnv1a_frames(&out);
        bench("wavetable_idle", 200, 10_000, hash, || {
            rt.process_block(&[], black_box(&mut out), &wt_resources);
            black_box(out[0]);
        });
    }

    // 2. Wavetable 16v stereo Linear (non-morphing sustain)
    {
        let mut rt = wt_prepare(WavetableInterpolation::Linear, 0.0);
        let mut out = [[0.0_f32; 2]; BLOCK];
        // Trigger 16 voices and advance past 2ms attack (~96 frames) into sustain
        rt.process_block(&chord_16, &mut out, &wt_resources);
        rt.process_block(&[], &mut out, &wt_resources);
        let hash = fnv1a_frames(&out);
        bench("wavetable_16v_linear", 200, 5_000, hash, || {
            rt.process_block(&[], black_box(&mut out), &wt_resources);
            black_box(out[0]);
        });
    }

    // 3. Wavetable 16v stereo CubicHermite + morphing sustain
    {
        let mut rt = wt_prepare(WavetableInterpolation::CubicHermite, 0.37);
        let mut out = [[0.0_f32; 2]; BLOCK];
        rt.process_block(&chord_16, &mut out, &wt_resources);
        rt.process_block(&[], &mut out, &wt_resources);
        let hash = fnv1a_frames(&out);
        bench("wavetable_16v_cubic_morph", 200, 5_000, hash, || {
            rt.process_block(&[], black_box(&mut out), &wt_resources);
            black_box(out[0]);
        });
    }

    // 4. Wavetable 32-event burst (NoteOn + NoteOff every block)
    {
        let mut rt = wt_prepare(WavetableInterpolation::Linear, 0.0);
        let mut out = [[0.0_f32; 2]; BLOCK];
        rt.process_block(&burst_events, &mut out, &wt_resources);
        let hash = fnv1a_frames(&out);
        let mut rt2 = wt_prepare(WavetableInterpolation::Linear, 0.0);
        bench("wavetable_event_burst", 50, 2_000, hash, || {
            rt2.reset();
            rt2.process_block(&burst_events, black_box(&mut out), &wt_resources);
            black_box(out[0]);
        });
    }
}
