//! Reproducible `--release` benchmark for `hex-media` resident and streaming
//! WAV/AIFF PCM decode hot paths.
//!
//! Run with:
//! `cargo run --release -p hex-media --example profile_pcm_io`

use hex_media::{Limits, WavFrameReader, WavReaderLimits, decode_audio};
use std::{
    hint::black_box,
    time::{Duration, Instant},
};

const SAMPLE_RATE: u32 = 48_000;
const FRAMES: usize = 98_304; // ~2.05 s stereo @ 48 kHz
const WINDOW_FRAMES: usize = 16_384;

fn fnv1a_frames(frames: &[[f32; 2]]) -> u64 {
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

fn build_wav(encoding: u16, bits_per_sample: u16, payload: &[u8]) -> Vec<u8> {
    let channels: u16 = 2;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = SAMPLE_RATE * u32::from(block_align);
    let data_size = payload.len() as u32;
    let riff_size = 4 + (8 + 16) + (8 + data_size);
    let mut out = Vec::with_capacity((riff_size + 8) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&encoding.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn encode_ieee_extended_48000() -> [u8; 10] {
    // 48000 = 0xBB80 = 1.46484375 * 2^15 -> exp = 16383 + 15 = 16398 = 0x400E,
    // mantissa = 0xBB80 << (63 - 15) = 0xBB80_0000_0000_0000.
    let mut out = [0_u8; 10];
    out[0..2].copy_from_slice(&0x400E_u16.to_be_bytes());
    out[2..10].copy_from_slice(&0xBB80_0000_0000_0000_u64.to_be_bytes());
    out
}

fn build_aiff_24be(payload: &[u8]) -> Vec<u8> {
    let channels: u16 = 2;
    let bits: u16 = 24;
    let num_frames = FRAMES as u32;
    let comm_size: u32 = 18;
    let ssnd_size: u32 = 8 + payload.len() as u32;
    let form_size: u32 = 4 + (8 + comm_size) + (8 + ssnd_size);
    let mut out = Vec::with_capacity((form_size + 8) as usize);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&form_size.to_be_bytes());
    out.extend_from_slice(b"AIFF");
    out.extend_from_slice(b"COMM");
    out.extend_from_slice(&comm_size.to_be_bytes());
    out.extend_from_slice(&channels.to_be_bytes());
    out.extend_from_slice(&num_frames.to_be_bytes());
    out.extend_from_slice(&bits.to_be_bytes());
    out.extend_from_slice(&encode_ieee_extended_48000());
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&ssnd_size.to_be_bytes());
    out.extend_from_slice(&0_u32.to_be_bytes()); // offset
    out.extend_from_slice(&0_u32.to_be_bytes()); // block_size
    out.extend_from_slice(payload);
    out
}

fn bench<T>(
    name: &str,
    warmup: usize,
    iters: usize,
    mut run: impl FnMut() -> T,
    hash_fn: impl Fn(&T) -> u64,
) {
    for _ in 0..warmup {
        black_box(run());
    }
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    let mut last = None;
    for _ in 0..iters {
        let t0 = Instant::now();
        let out = run();
        let dt = t0.elapsed();
        black_box(&out);
        best = best.min(dt);
        total += dt;
        last = Some(out);
    }
    let hash = hash_fn(last.as_ref().expect("at least one iter"));
    let best_us = best.as_secs_f64() * 1e6;
    let avg_us = (total.as_secs_f64() * 1e6) / (iters as f64);
    println!("{name:<28} best={best_us:8.1} us  avg={avg_us:8.1} us  hash={hash:#018x}");
}

fn main() {
    println!("profile_pcm_io: sample_rate={SAMPLE_RATE} frames={FRAMES} window={WINDOW_FRAMES}");

    // Deterministic stereo signal.
    let mut pcm16 = Vec::with_capacity(FRAMES * 4);
    let mut pcm24_le = Vec::with_capacity(FRAMES * 6);
    let mut pcm24_be = Vec::with_capacity(FRAMES * 6);
    let mut f32_le = Vec::with_capacity(FRAMES * 8);
    let mut ulaw = Vec::with_capacity(FRAMES * 2);
    for i in 0..FRAMES {
        let t = i as f64 / f64::from(SAMPLE_RATE);
        let l = (t * 220.0 * std::f64::consts::TAU).sin() * 0.7;
        let r = (t * 330.0 * std::f64::consts::TAU).cos() * 0.65;
        let l16 = (l * 32_767.0).round() as i16;
        let r16 = (r * 32_767.0).round() as i16;
        pcm16.extend_from_slice(&l16.to_le_bytes());
        pcm16.extend_from_slice(&r16.to_le_bytes());

        let l24 = (l * 8_388_607.0).round() as i32;
        let r24 = (r * 8_388_607.0).round() as i32;
        let l24_le = l24.to_le_bytes();
        let r24_le = r24.to_le_bytes();
        pcm24_le.extend_from_slice(&l24_le[..3]);
        pcm24_le.extend_from_slice(&r24_le[..3]);
        pcm24_be.extend_from_slice(&[l24_le[2], l24_le[1], l24_le[0]]);
        pcm24_be.extend_from_slice(&[r24_le[2], r24_le[1], r24_le[0]]);

        f32_le.extend_from_slice(&(l as f32).to_le_bytes());
        f32_le.extend_from_slice(&(r as f32).to_le_bytes());

        ulaw.push(((i * 13) & 0xff) as u8);
        ulaw.push(((i * 29 + 7) & 0xff) as u8);
    }

    let wav16 = build_wav(1, 16, &pcm16);
    let wav24 = build_wav(1, 24, &pcm24_le);
    let wav_f32 = build_wav(3, 32, &f32_le);
    let wav_ulaw = build_wav(7, 8, &ulaw);
    let aiff24 = build_aiff_24be(&pcm24_be);
    let limits = Limits::new(64 * 1024 * 1024, FRAMES * 2);

    bench(
        "wav_16bit_stereo_decode",
        5,
        30,
        || decode_audio(&wav16, limits).expect("wav16"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "wav_24bit_stereo_decode",
        5,
        30,
        || decode_audio(&wav24, limits).expect("wav24"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "wav_f32_stereo_decode",
        5,
        30,
        || decode_audio(&wav_f32, limits).expect("wav_f32"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "wav_ulaw_stereo_decode",
        5,
        30,
        || decode_audio(&wav_ulaw, limits).expect("wav_ulaw"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "aiff_24bit_be_decode",
        5,
        30,
        || decode_audio(&aiff24, limits).expect("aiff24"),
        |audio| fnv1a_frames(audio.frames()),
    );

    // Streaming window benchmarks using temp files.
    let tmp_dir = std::env::temp_dir();
    let wav_path = tmp_dir.join(format!("hex_profile_wav24_{}.wav", std::process::id()));
    let aiff_path = tmp_dir.join(format!("hex_profile_aiff24_{}.aiff", std::process::id()));
    std::fs::write(&wav_path, &wav24).expect("write wav tmp");
    std::fs::write(&aiff_path, &aiff24).expect("write aiff tmp");

    let reader_limits =
        WavReaderLimits::new(64 * 1024 * 1024, FRAMES as u64 * 2, 1024, WINDOW_FRAMES);
    {
        let mut reader = WavFrameReader::open(&wav_path, reader_limits).expect("open wav");
        let mut all = vec![[0.0_f32; 2]; FRAMES];
        for _ in 0..5 {
            let mut pos = 0_usize;
            while pos < FRAMES {
                let end = (pos + WINDOW_FRAMES).min(FRAMES);
                let _ = reader
                    .read_frames_into(pos as u64, &mut all[pos..end])
                    .expect("read wav window");
                pos = end;
            }
            black_box(&all);
        }
        let mut best = Duration::MAX;
        let mut total = Duration::ZERO;
        for _ in 0..30 {
            let t0 = Instant::now();
            let mut pos = 0_usize;
            while pos < FRAMES {
                let end = (pos + WINDOW_FRAMES).min(FRAMES);
                let n = reader
                    .read_frames_into(pos as u64, &mut all[pos..end])
                    .expect("read wav window");
                assert_eq!(n, end - pos);
                pos = end;
            }
            let dt = t0.elapsed();
            black_box(&all);
            best = best.min(dt);
            total += dt;
        }
        let hash = fnv1a_frames(&all);
        println!(
            "{:<28} best={:8.1} us  avg={:8.1} us  hash={hash:#018x}",
            "stream_wav_24bit_windows",
            best.as_secs_f64() * 1e6,
            (total.as_secs_f64() * 1e6) / 30.0
        );
    }
    {
        let mut reader = WavFrameReader::open(&aiff_path, reader_limits).expect("open aiff");
        let mut all = vec![[0.0_f32; 2]; FRAMES];
        for _ in 0..5 {
            let mut pos = 0_usize;
            while pos < FRAMES {
                let end = (pos + WINDOW_FRAMES).min(FRAMES);
                let _ = reader
                    .read_frames_into(pos as u64, &mut all[pos..end])
                    .expect("read aiff window");
                pos = end;
            }
            black_box(&all);
        }
        let mut best = Duration::MAX;
        let mut total = Duration::ZERO;
        for _ in 0..30 {
            let t0 = Instant::now();
            let mut pos = 0_usize;
            while pos < FRAMES {
                let end = (pos + WINDOW_FRAMES).min(FRAMES);
                let n = reader
                    .read_frames_into(pos as u64, &mut all[pos..end])
                    .expect("read aiff window");
                assert_eq!(n, end - pos);
                pos = end;
            }
            let dt = t0.elapsed();
            black_box(&all);
            best = best.min(dt);
            total += dt;
        }
        let hash = fnv1a_frames(&all);
        println!(
            "{:<28} best={:8.1} us  avg={:8.1} us  hash={hash:#018x}",
            "stream_aiff_24bit_windows",
            best.as_secs_f64() * 1e6,
            (total.as_secs_f64() * 1e6) / 30.0
        );
    }

    let _ = std::fs::remove_file(&wav_path);
    let _ = std::fs::remove_file(&aiff_path);
}
