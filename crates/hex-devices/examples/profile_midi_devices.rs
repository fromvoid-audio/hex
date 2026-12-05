//! Reproducible `--release` benchmark for all 8 `hex-devices` native MIDI
//! processor runtimes through `NativeMidiProcessorRuntimePair`.
//!
//! Run with:
//! `cargo run --release -p hex-devices --example profile_midi_devices`

use std::hint::black_box;
use std::time::Instant;

use hex_devices::midi_arpeggiator::ARPEGGIATOR_DEFINITION;
use hex_devices::midi_cc_control::CC_CONTROL_DEFINITION;
use hex_devices::midi_chord::CHORD_DEFINITION;
use hex_devices::midi_note_length::NOTE_LENGTH_DEFINITION;
use hex_devices::midi_pitch::PITCH_DEFINITION;
use hex_devices::midi_random::RANDOM_DEFINITION;
use hex_devices::midi_scale::SCALE_DEFINITION;
use hex_devices::midi_velocity::VELOCITY_DEFINITION;
use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, midi_processor::NativeMidiProcessorDefinition,
    midi_processor::NativeMidiProcessorLimits, midi_processor::NativeMidiProcessorRuntimePair,
};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const MICRO_BPM: u32 = 120_000_000;
const WARMUP_ITERS: usize = 2_000;
const MEASURE_ITERS: usize = 10_000;
const ROUNDS: usize = 5;

struct LinearClock {
    start_frame: u64,
}

impl NativeInstrumentClock for LinearClock {
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        let frame = self.start_frame + offset as u64;
        let num = u128::from(frame) * u128::from(MICRO_BPM) * (1_u128 << 32);
        let den = u128::from(SAMPLE_RATE) * 60_000_000;
        Some((num / den) as u64)
    }

    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        Some(self.start_frame + offset as u64)
    }

    fn transport_is_running(&self) -> Option<bool> {
        Some(true)
    }
}

fn fnv1a_u64(mut hash: u64, value: u64) -> u64 {
    for byte in value.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn hash_event(mut hash: u64, ev: NativeInstrumentEvent) -> u64 {
    match ev {
        NativeInstrumentEvent::NoteOn {
            frame_offset,
            occurrence_id,
            pitch,
            velocity,
        } => {
            hash = fnv1a_u64(hash, 1);
            hash = fnv1a_u64(hash, frame_offset as u64);
            hash = fnv1a_u64(hash, occurrence_id);
            hash = fnv1a_u64(hash, u64::from(pitch));
            fnv1a_u64(hash, u64::from(velocity))
        }
        NativeInstrumentEvent::NoteOff {
            frame_offset,
            occurrence_id,
        } => {
            hash = fnv1a_u64(hash, 2);
            hash = fnv1a_u64(hash, frame_offset as u64);
            fnv1a_u64(hash, occurrence_id)
        }
        NativeInstrumentEvent::ControlChange {
            frame_offset,
            cc,
            value,
        } => {
            hash = fnv1a_u64(hash, 3);
            hash = fnv1a_u64(hash, frame_offset as u64);
            hash = fnv1a_u64(hash, u64::from(cc));
            fnv1a_u64(hash, u64::from(value))
        }
        NativeInstrumentEvent::PitchBend {
            frame_offset,
            value,
        } => {
            hash = fnv1a_u64(hash, 4);
            hash = fnv1a_u64(hash, frame_offset as u64);
            fnv1a_u64(hash, value as u16 as u64)
        }
        _ => fnv1a_u64(hash, 9),
    }
}

fn bench<F: FnMut() -> u64>(name: &str, iters: usize, mut f: F) {
    for _ in 0..WARMUP_ITERS.min(iters) {
        black_box(f());
    }
    let mut best_ns = f64::INFINITY;
    let mut sum_ns = 0.0_f64;
    let mut final_hash = 0_u64;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for _ in 0..iters {
            h = fnv1a_u64(h, f());
        }
        let elapsed = start.elapsed().as_nanos() as f64 / iters as f64;
        if elapsed < best_ns {
            best_ns = elapsed;
        }
        sum_ns += elapsed;
        final_hash = black_box(h);
    }
    let avg_ns = sum_ns / ROUNDS as f64;
    println!("{name:<28} best={best_ns:8.1} ns/op  avg={avg_ns:8.1} ns/op  hash={final_hash:016x}");
}

fn make_pair(def: &dyn NativeMidiProcessorDefinition) -> NativeMidiProcessorRuntimePair {
    let state = def.default_state().expect("default state");
    let prepared = def
        .prepare_midi_processor(&state, SAMPLE_RATE)
        .expect("prepare");
    let limits = NativeMidiProcessorLimits {
        max_pair_bytes: 512 * 1024,
        max_input_events_per_block: 512,
        max_output_events_per_block: 512,
        max_active_occurrences: 256,
        max_work_units_per_block: 4096,
    };
    NativeMidiProcessorRuntimePair::new(prepared.as_ref(), limits).expect("pair")
}

fn main() {
    println!(
        "profile_midi_devices: sample_rate={SAMPLE_RATE} block_frames={BLOCK_FRAMES} rounds={ROUNDS}"
    );

    let devices: [(&str, &dyn NativeMidiProcessorDefinition); 8] = [
        ("arpeggiator", &ARPEGGIATOR_DEFINITION),
        ("note_length", &NOTE_LENGTH_DEFINITION),
        ("chord", &CHORD_DEFINITION),
        ("pitch", &PITCH_DEFINITION),
        ("random", &RANDOM_DEFINITION),
        ("scale", &SCALE_DEFINITION),
        ("velocity", &VELOCITY_DEFINITION),
        ("cc_control", &CC_CONTROL_DEFINITION),
    ];

    let note_ons = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 2,
            pitch: 64,
            velocity: 96,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 3,
            pitch: 67,
            velocity: 92,
        },
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 4,
            pitch: 71,
            velocity: 88,
        },
    ];
    let note_offs = [
        NativeInstrumentEvent::NoteOff {
            frame_offset: 128,
            occurrence_id: 1,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 128,
            occurrence_id: 2,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 128,
            occurrence_id: 3,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 128,
            occurrence_id: 4,
        },
    ];

    let mut out = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }; 512];

    for (name, def) in devices {
        // 1. Idle block (`begin_block` + `process_block(&[])` + `commit_block`).
        let mut pair = make_pair(def);
        let clock = LinearClock { start_frame: 0 };
        // Settle any initial block-0 emission (e.g. CC Control initial values).
        pair.begin_block();
        let _ = pair.process_block(&[], BLOCK_FRAMES, &mut out, Some(&clock));
        pair.commit_block();
        let idle_label = format!("{name}_idle");
        bench(&idle_label, MEASURE_ITERS, || {
            pair.begin_block();
            let w = pair
                .process_block(&[], BLOCK_FRAMES, &mut out, Some(&clock))
                .unwrap_or(0);
            pair.commit_block();
            let mut h = w as u64;
            for &ev in &out[..w] {
                h = hash_event(h, ev);
            }
            h
        });

        // 2. Active cycle: 4-note chord NoteOn -> 32 advancing blocks -> NoteOff -> 4 drain blocks -> reset.
        let active_label = format!("{name}_active_38blk");
        let mut active_pair = make_pair(def);
        bench(&active_label, 500, || {
            active_pair.reset();
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            let mut frame = 0_u64;
            let clk0 = LinearClock { start_frame: frame };
            active_pair.begin_block();
            let w = active_pair
                .process_block(&note_ons, BLOCK_FRAMES, &mut out, Some(&clk0))
                .unwrap_or(0);
            active_pair.commit_block();
            for &ev in &out[..w] {
                h = hash_event(h, ev);
            }
            frame += BLOCK_FRAMES as u64;

            for _ in 0..32 {
                let clk = LinearClock { start_frame: frame };
                active_pair.begin_block();
                let w = active_pair
                    .process_block(&[], BLOCK_FRAMES, &mut out, Some(&clk))
                    .unwrap_or(0);
                active_pair.commit_block();
                for &ev in &out[..w] {
                    h = hash_event(h, ev);
                }
                frame += BLOCK_FRAMES as u64;
            }

            let clk_off = LinearClock { start_frame: frame };
            active_pair.begin_block();
            let w = active_pair
                .process_block(&note_offs, BLOCK_FRAMES, &mut out, Some(&clk_off))
                .unwrap_or(0);
            active_pair.commit_block();
            for &ev in &out[..w] {
                h = hash_event(h, ev);
            }
            frame += BLOCK_FRAMES as u64;

            for _ in 0..4 {
                let clk = LinearClock { start_frame: frame };
                active_pair.begin_block();
                let w = active_pair
                    .process_block(&[], BLOCK_FRAMES, &mut out, Some(&clk))
                    .unwrap_or(0);
                active_pair.commit_block();
                for &ev in &out[..w] {
                    h = hash_event(h, ev);
                }
                frame += BLOCK_FRAMES as u64;
            }
            h
        });
    }
}
