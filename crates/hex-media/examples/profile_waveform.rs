//! Release microbenchmark for `hex-media` waveform summarization and range queries.
//!
//! Run with:
//! `cargo run --release -p hex-media --example profile_waveform`

use hex_engine::Audio;
use hex_media::waveform::{
    MAX_BINS, Peak, Repeat, Waveform, summarize, summarize_peaks, summarize_repeated,
};
use std::hint::black_box;
use std::time::{Duration, Instant};

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn hash_peaks(bins: &[[Peak; 2]]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for pair in bins {
        for p in pair {
            h = fnv1a_update(h, &p.min.to_bits().to_le_bytes());
            h = fnv1a_update(h, &p.max.to_bits().to_le_bytes());
        }
    }
    h
}

fn hash_waveform(wf: &Waveform) -> (u64, u64) {
    let peaks_hash = hash_peaks(wf.bins());
    let mut rms_h = 0xcbf2_9ce4_8422_2325_u64;
    let total = wf.source_frames();
    let step = (total / 64).max(1);
    for i in 0..64 {
        let start = (i * step).min(total.saturating_sub(1));
        let end = ((i + 1) * step).min(total).max(start + 1);
        if let Some(rms) = wf.rms_for_frames(start, end) {
            rms_h = fnv1a_update(rms_h, &rms[0].to_bits().to_le_bytes());
            rms_h = fnv1a_update(rms_h, &rms[1].to_bits().to_le_bytes());
        }
    }
    (peaks_hash, rms_h)
}

fn bench(name: &str, warmup: usize, iters: usize, mut run: impl FnMut() -> (u64, u64)) {
    for _ in 0..warmup {
        black_box(run());
    }
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    let mut last = (0_u64, 0_u64);
    for _ in 0..iters {
        let t0 = Instant::now();
        last = black_box(run());
        let dt = t0.elapsed();
        best = best.min(dt);
        total += dt;
    }
    let best_us = best.as_secs_f64() * 1e6;
    let avg_us = (total.as_secs_f64() * 1e6) / (iters as f64);
    println!(
        "{name:30} best={best_us:9.1} us  avg={avg_us:9.1} us  peaks={:#018x}  rms={:#018x}",
        last.0, last.1
    );
}

fn main() {
    // ~10 seconds of stereo 48 kHz audio (480,000 frames) with rich harmonic & transient content.
    let n_frames = 480_000_usize;
    let frames: Vec<[f32; 2]> = (0..n_frames)
        .map(|i| {
            let t = i as f32 * 0.0173;
            let l =
                (t.sin() * 0.6 + (t * 3.1).cos() * 0.25) + if i % 4099 == 0 { 0.35 } else { 0.0 };
            let r = ((t * 1.07).cos() * 0.55 - (t * 2.3).sin() * 0.3)
                - if i % 5003 == 0 { 0.4 } else { 0.0 };
            [l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]
        })
        .collect();
    let audio = Audio::new(48_000, frames).expect("audio");

    // 1. Resident summarize (4,096 bins over 480k frames)
    bench("summarize_480k_4096bins", 3, 25, || {
        let wf = summarize(&audio, 4_096).expect("summarize");
        hash_waveform(&wf)
    });

    // 2. High-res summarize_peaks (65,536 bins over 480k frames — stresses pyramid build)
    bench("summarize_peaks_480k_65k", 3, 20, || {
        let wf = summarize_peaks(&audio, MAX_BINS).expect("summarize_peaks");
        hash_waveform(&wf)
    });

    // 3. Repeated clip: 16,000-frame loop tiled to 8,000,000 frames, 1,024 bins (sub-period bins)
    let repeat_16k = Repeat {
        offset: 1_000,
        period: 16_000,
        phase: 333,
    };
    bench("summarize_repeat_8m_sub", 2, 10, || {
        let wf = summarize_repeated(&audio, repeat_16k, 8_000_000, 1_024).expect("repeat sub");
        hash_waveform(&wf)
    });

    // 4. Repeated clip: 4,800-frame (100 ms) loop tiled to 8,000,000 frames, 512 bins (multi-period bins)
    let repeat_4800 = Repeat {
        offset: 500,
        period: 4_800,
        phase: 111,
    };
    bench("summarize_repeat_8m_multi", 2, 10, || {
        let wf = summarize_repeated(&audio, repeat_4800, 8_000_000, 512).expect("repeat multi");
        hash_waveform(&wf)
    });

    // 5. UI query workload: 2,000 columns of bounded_exact_peaks_for_frames (hits exact_range boundaries)
    let wf_1k = summarize(&audio, 1_024).expect("wf 1k");
    bench("query_bounded_exact_2000cols", 5, 40, || {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for col in 0..2_000_usize {
            let left = col * 240;
            let right = left + 240;
            if let Some(p) = wf_1k.bounded_exact_peaks_for_frames(left, right, 240) {
                h = fnv1a_update(h, &p[0].min.to_bits().to_le_bytes());
                h = fnv1a_update(h, &p[0].max.to_bits().to_le_bytes());
                h = fnv1a_update(h, &p[1].min.to_bits().to_le_bytes());
                h = fnv1a_update(h, &p[1].max.to_bits().to_le_bytes());
            }
        }
        (h, 0)
    });

    // 6. UI query workload: 4,000 columns of rms_for_frames across 65,536-bin pyramid
    let wf_65k = summarize(&audio, MAX_BINS).expect("wf 65k");
    bench("query_rms_pyramid_4000cols", 5, 40, || {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for col in 0..4_000_usize {
            let left = col * 119;
            let right = (left + 3_777).min(n_frames);
            if let Some(rms) = wf_65k.rms_for_frames(left, right) {
                h = fnv1a_update(h, &rms[0].to_bits().to_le_bytes());
                h = fnv1a_update(h, &rms[1].to_bits().to_le_bytes());
            }
        }
        (0, h)
    });

    // 7. Deep zoom exact queries: 4,000 columns of 48-frame exact peaks + RMS
    bench("query_deep_zoom_4000cols", 5, 40, || {
        let mut ph = 0xcbf2_9ce4_8422_2325_u64;
        let mut rh = 0xcbf2_9ce4_8422_2325_u64;
        for col in 0..4_000_usize {
            let left = col * 117;
            let right = left + 48;
            if let Some(p) = wf_1k.peaks_for_frames(left, right) {
                ph = fnv1a_update(ph, &p[0].min.to_bits().to_le_bytes());
                ph = fnv1a_update(ph, &p[1].max.to_bits().to_le_bytes());
            }
            if let Some(rms) = wf_1k.rms_for_frames(left, right) {
                rh = fnv1a_update(rh, &rms[0].to_bits().to_le_bytes());
                rh = fnv1a_update(rh, &rms[1].to_bits().to_le_bytes());
            }
        }
        (ph, rh)
    });
}
