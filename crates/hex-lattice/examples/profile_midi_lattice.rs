//! Reproducible `--release` benchmark for `BoundedFutureMidiQueue` and
//! `MidiRackRuntime` real-time callback hot paths.
//!
//! Run with:
//! `cargo run --release -p hex-lattice --example profile_midi_lattice`

use std::hint::black_box;
use std::num::NonZeroU64;
use std::time::Instant;

use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, midi_processor::BoundedFutureMidiQueue,
    midi_processor::DueMidiEvent, midi_processor::FUTURE_MIDI_EVENT_QUEUE_CAPACITY,
    midi_processor::FutureMidiTime, midi_processor::NativeMidiProcessorLimits,
    midi_processor::NativeMidiProcessorRuntimePair, midi_processor::ScheduledMidiKind,
    midi_rack::MIDI_RACK_MAX_ACTIVE_OCCURRENCES, midi_rack::MIDI_RACK_MAX_INPUT_EVENTS,
    midi_rack::MIDI_RACK_MAX_OUTPUT_EVENTS, midi_rack::MIDI_RACK_MAX_WORK_UNITS,
    midi_rack::PreparedMidiRack,
};

const SAMPLE_RATE: u32 = 48_000;
const BLOCK_FRAMES: usize = 256;
const MICRO_BPM: u32 = 120_000_000;
const WARMUP_ITERS: usize = 4_000;
const MEASURE_ITERS: usize = 40_000;
const ROUNDS: usize = 7;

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
        NativeInstrumentEvent::NotePressure {
            frame_offset,
            occurrence_id,
            value,
        } => {
            hash = fnv1a_u64(hash, 4);
            hash = fnv1a_u64(hash, frame_offset as u64);
            hash = fnv1a_u64(hash, occurrence_id.get());
            fnv1a_u64(hash, u64::from(value))
        }
        _ => fnv1a_u64(hash, 9),
    }
}

fn hash_due(mut hash: u64, due: DueMidiEvent) -> u64 {
    hash = fnv1a_u64(hash, due.frame_offset as u64);
    hash = fnv1a_u64(hash, due.sequence);
    hash_event(hash, due.into_native_event())
}

fn bench<F: FnMut() -> u64>(name: &str, mut f: F) {
    for _ in 0..WARMUP_ITERS {
        black_box(f());
    }
    let mut best_ns = f64::INFINITY;
    let mut sum_ns = 0.0_f64;
    let mut final_hash = 0_u64;
    for _ in 0..ROUNDS {
        let start = Instant::now();
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for _ in 0..MEASURE_ITERS {
            h = fnv1a_u64(h, f());
        }
        let elapsed = start.elapsed().as_nanos() as f64 / MEASURE_ITERS as f64;
        if elapsed < best_ns {
            best_ns = elapsed;
        }
        sum_ns += elapsed;
        final_hash = black_box(h);
    }
    let avg_ns = sum_ns / ROUNDS as f64;
    println!("{name:<28} best={best_ns:8.1} ns/op  avg={avg_ns:8.1} ns/op  hash={final_hash:016x}");
}

fn make_dry_rack_pair() -> NativeMidiProcessorRuntimePair {
    let rack = PreparedMidiRack::new(
        NonZeroU64::new(1).expect("nonzero"),
        [
            NonZeroU64::new(10).expect("nonzero"),
            NonZeroU64::new(20).expect("nonzero"),
        ],
        [false, false],
        [None, None],
    )
    .expect("valid dry rack");
    let limits = NativeMidiProcessorLimits {
        max_pair_bytes: 512 * 1024,
        max_input_events_per_block: MIDI_RACK_MAX_INPUT_EVENTS,
        max_output_events_per_block: MIDI_RACK_MAX_OUTPUT_EVENTS,
        max_active_occurrences: MIDI_RACK_MAX_ACTIVE_OCCURRENCES,
        max_work_units_per_block: MIDI_RACK_MAX_WORK_UNITS,
    };
    NativeMidiProcessorRuntimePair::new(&rack, limits).expect("valid pair")
}

fn main() {
    println!(
        "profile_midi_lattice: sample_rate={SAMPLE_RATE} block_frames={BLOCK_FRAMES} queue_bytes={} iters={MEASURE_ITERS} rounds={ROUNDS}",
        std::mem::size_of::<BoundedFutureMidiQueue>()
    );

    // 1. Idle queue poll (`is_empty`, `pending_count`, `count_due`, `drain_due`).
    {
        let mut q = BoundedFutureMidiQueue::default();
        let clock = LinearClock { start_frame: 0 };
        let mut due_buf = [DueMidiEvent {
            frame_offset: 0,
            sequence: 0,
            kind: ScheduledMidiKind::NoteOff { occurrence_id: 1 },
        }; FUTURE_MIDI_EVENT_QUEUE_CAPACITY];
        bench("queue_idle_poll", || {
            let empty = q.is_empty();
            let pending = q.pending_count();
            let due = q.count_due(BLOCK_FRAMES, Some(&clock)).unwrap_or(0);
            let drained = q
                .drain_due(BLOCK_FRAMES, Some(&clock), &mut due_buf)
                .unwrap_or(0);
            ((empty as u64) << 16) ^ (pending as u64) ^ ((due as u64) << 8) ^ (drained as u64)
        });
    }

    // 2. Active queue cycle: schedule 4 NoteOffs, poll 8 future blocks, drain due block, reset.
    {
        let mut q = BoundedFutureMidiQueue::default();
        let mut due_buf = [DueMidiEvent {
            frame_offset: 0,
            sequence: 0,
            kind: ScheduledMidiKind::NoteOff { occurrence_id: 1 },
        }; FUTURE_MIDI_EVENT_QUEUE_CAPACITY];
        bench("queue_active_4n_cycle", || {
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            let start_clock = LinearClock { start_frame: 0 };
            for i in 0..4_u64 {
                let _ = q.schedule(
                    FutureMidiTime::PerformanceFrame(BLOCK_FRAMES as u64 * 8 + i * 16),
                    ScheduledMidiKind::NoteOff {
                        occurrence_id: 100 + i,
                    },
                    Some(&start_clock),
                );
            }
            for blk in 0..8_u64 {
                let clk = LinearClock {
                    start_frame: blk * BLOCK_FRAMES as u64,
                };
                let c = q.count_due(BLOCK_FRAMES, Some(&clk)).unwrap_or(0);
                h = fnv1a_u64(h, c as u64);
            }
            let due_clk = LinearClock {
                start_frame: 8 * BLOCK_FRAMES as u64,
            };
            let n = q
                .drain_due(BLOCK_FRAMES, Some(&due_clk), &mut due_buf)
                .unwrap_or(0);
            for &ev in &due_buf[..n] {
                h = hash_due(h, ev);
            }
            q.reset();
            h
        });
    }

    // 3. MidiRack idle block (`begin_block` + `process_block(&[])` + `commit_block`).
    {
        let mut pair = make_dry_rack_pair();
        let mut out = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; MIDI_RACK_MAX_OUTPUT_EVENTS];
        let clock = LinearClock { start_frame: 0 };
        bench("midi_rack_idle_block", || {
            pair.begin_block();
            let written = pair
                .process_block(&[], BLOCK_FRAMES, &mut out, Some(&clock))
                .unwrap_or(0);
            pair.commit_block();
            written as u64
        });
    }

    // 4. MidiRack active 4-note chord (NoteOn block + 2 idle blocks + NoteOff block).
    {
        let mut pair = make_dry_rack_pair();
        let mut out = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; MIDI_RACK_MAX_OUTPUT_EVENTS];
        let clock = LinearClock { start_frame: 0 };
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
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 3,
                pitch: 67,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 4,
                pitch: 71,
                velocity: 100,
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
        bench("midi_rack_active_4v_4blk", || {
            let mut h = 0xcbf2_9ce4_8422_2325_u64;
            pair.begin_block();
            let w1 = pair
                .process_block(&note_ons, BLOCK_FRAMES, &mut out, Some(&clock))
                .unwrap_or(0);
            pair.commit_block();
            for &ev in &out[..w1] {
                h = hash_event(h, ev);
            }
            for _ in 0..2 {
                pair.begin_block();
                let wi = pair
                    .process_block(&[], BLOCK_FRAMES, &mut out, Some(&clock))
                    .unwrap_or(0);
                pair.commit_block();
                h = fnv1a_u64(h, wi as u64);
            }
            pair.begin_block();
            let w2 = pair
                .process_block(&note_offs, BLOCK_FRAMES, &mut out, Some(&clock))
                .unwrap_or(0);
            pair.commit_block();
            for &ev in &out[..w2] {
                h = hash_event(h, ev);
            }
            h
        });
    }
}
