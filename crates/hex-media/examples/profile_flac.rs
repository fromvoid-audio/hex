//! Microbenchmark for `hex-media` FLAC decode/encode hot paths.
//!
//! Run with:
//! `cargo run --release -p hex-media --example profile_flac`

use hex_media::{FlacStreamWriter, Limits, WavFrameReader, WavReaderLimits, decode_audio};
use std::{
    hint::black_box,
    io::Cursor,
    time::{Duration, Instant},
};

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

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

fn make_stereo_pcm(total: usize, max_mag: f64) -> Vec<[i32; 2]> {
    let mut pcm = Vec::with_capacity(total);
    for i in 0..total {
        let t = i as f64 / 48_000.0;
        let l = ((t * 220.0 * std::f64::consts::TAU).sin() * 0.5
            + (t * 554.37 * std::f64::consts::TAU).sin() * 0.25
            + (t * 1318.5 * std::f64::consts::TAU).sin() * 0.1)
            * max_mag;
        let r = ((t * 220.5 * std::f64::consts::TAU).cos() * 0.45
            + (t * 659.25 * std::f64::consts::TAU).sin() * 0.3
            + (t * 880.0 * std::f64::consts::TAU).cos() * 0.1)
            * max_mag;
        pcm.push([l.round() as i32, r.round() as i32]);
    }
    pcm
}

fn encode_pcm_flac(pcm: &[[i32; 2]], bps: u16) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::with_capacity(pcm.len() * 4));
    let mut writer = FlacStreamWriter::new(&mut cursor, 48_000, 2, bps, pcm.len() as u64)
        .expect("valid flac stream writer");
    writer.write_stereo_frames(pcm).expect("write frames");
    writer.finish().expect("finish flac");
    cursor.into_inner()
}

/// Build a valid RFC 9639 stereo FLAC using mid-side channel assignment and LPC order 12.
fn build_lpc12_mid_side_flac(pcm: &[[i32; 2]]) -> Vec<u8> {
    const BS: usize = 4096;
    const ORDER: usize = 12;
    const SHIFT: u32 = 10;
    // Simple stable 12-tap LP predictor coefficients (sum ~ 1024).
    const COEFFS: [i64; ORDER] = [1400, -520, 180, -60, 32, -16, 12, -8, 6, -4, 3, -1];

    fn crc8(bytes: &[u8]) -> u8 {
        let mut c = 0_u8;
        for &b in bytes {
            c ^= b;
            for _ in 0..8 {
                c = if (c & 0x80) != 0 {
                    (c << 1) ^ 0x07
                } else {
                    c << 1
                };
            }
        }
        c
    }

    fn crc16(bytes: &[u8]) -> u16 {
        let mut c = 0_u16;
        for &b in bytes {
            c ^= u16::from(b) << 8;
            for _ in 0..8 {
                c = if (c & 0x8000) != 0 {
                    (c << 1) ^ 0x8005
                } else {
                    c << 1
                };
            }
        }
        c
    }

    struct Bw {
        out: Vec<u8>,
        cur: u8,
        bits: u8,
    }
    impl Bw {
        fn push_bits(&mut self, val: u64, mut n: u32) {
            while n > 0 {
                let space = 8 - u32::from(self.bits);
                let take = n.min(space);
                let shift = n - take;
                let mask = if take == 64 {
                    u64::MAX
                } else {
                    (1_u64 << take) - 1
                };
                let chunk = ((val >> shift) & mask) as u8;
                self.cur = if take == 8 {
                    chunk
                } else {
                    (self.cur << take) | chunk
                };
                self.bits += take as u8;
                n -= take;
                if self.bits == 8 {
                    self.out.push(self.cur);
                    self.cur = 0;
                    self.bits = 0;
                }
            }
        }
        fn push_unary(&mut self, mut q: u32) {
            while q >= 32 {
                self.push_bits(0, 32);
                q -= 32;
            }
            if q > 0 {
                self.push_bits(0, q);
            }
            self.push_bits(1, 1);
        }
        fn align(&mut self) {
            if self.bits > 0 {
                let pad = 8 - u32::from(self.bits);
                self.push_bits(0, pad);
            }
        }
    }

    let total = pcm.len();
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0x80, 0, 0, 34]); // last metadata block: STREAMINFO
    out.extend_from_slice(&(BS as u16).to_be_bytes());
    out.extend_from_slice(&(BS as u16).to_be_bytes());
    out.extend_from_slice(&[0_u8; 6]);
    let sr = 48_000_u32;
    let ch = 1_u32;
    let bps = 15_u32; // 16-bit
    out.push((sr >> 12) as u8);
    out.push(((sr >> 4) & 0xFF) as u8);
    out.push((((sr & 0x0F) << 4) | (ch << 1) | (bps >> 4)) as u8);
    out.push((((bps & 0x0F) << 4) as u8) | (((total as u64 >> 32) & 0x0F) as u8));
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&[0_u8; 16]);

    let mut frame_idx = 0_u64;
    let mut offset = 0_usize;
    while offset < total {
        let bs = (total - offset).min(BS);
        let mut bw = Bw {
            out: Vec::with_capacity(bs * 4),
            cur: 0,
            bits: 0,
        };
        // Fixed blocksize, bs_code = 7 (16-bit explicit), sr = 0, ch_assign = 10 (mid-side), ss = 0
        bw.out.push(0xFF);
        bw.out.push(0xF8);
        bw.out.push(0x70);
        bw.out.push(10_u8 << 4);
        assert!(frame_idx < 0x80);
        bw.out.push(frame_idx as u8);
        let bs_m1 = (bs - 1) as u16;
        bw.out.push((bs_m1 >> 8) as u8);
        bw.out.push((bs_m1 & 0xFF) as u8);
        let c8 = crc8(&bw.out);
        bw.out.push(c8);

        let mut mid = Vec::with_capacity(bs);
        let mut side = Vec::with_capacity(bs);
        for &[l, r] in &pcm[offset..offset + bs] {
            let l64 = i64::from(l);
            let r64 = i64::from(r);
            mid.push((l64 + r64) >> 1);
            side.push(l64 - r64);
        }

        for (chan, ch_bps) in [(&mid, 16_u32), (&side, 17_u32)] {
            let mask = (1_u64 << ch_bps) - 1;
            // LPC order 12 -> subframe_type = 31 + 12 = 43
            bw.push_bits(43_u64 << 1, 8);
            for &s in &chan[..ORDER] {
                bw.push_bits((s as u64) & mask, ch_bps);
            }
            // precision = 12 bits -> raw = 11
            bw.push_bits(11, 4);
            bw.push_bits(u64::from(SHIFT), 5);
            for &c in &COEFFS {
                bw.push_bits((c as u64) & ((1_u64 << 12) - 1), 12);
            }
            // Residual: Rice2 (1), partition order 0 (1 partition)
            bw.push_bits(1, 2);
            bw.push_bits(0, 4);
            let mut residuals = Vec::with_capacity(bs - ORDER);
            let mut sum_folded = 0_u128;
            for i in ORDER..bs {
                let mut sum = 0_i64;
                for (j, &c) in COEFFS.iter().enumerate() {
                    sum = sum.wrapping_add(c.wrapping_mul(chan[i - 1 - j]));
                }
                let res = chan[i].wrapping_sub(sum >> SHIFT);
                let folded = ((res << 1) ^ (res >> 63)) as u64;
                residuals.push(folded);
                sum_folded += u128::from(folded);
            }
            let avg = (sum_folded / (residuals.len() as u128)) as u64;
            let param = if avg <= 1 {
                0
            } else {
                (63 - avg.leading_zeros()).min(30)
            };
            bw.push_bits(u64::from(param), 5);
            let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
            for folded in residuals {
                bw.push_unary((folded >> param) as u32);
                if param > 0 {
                    bw.push_bits(folded & rem_mask, param);
                }
            }
        }
        bw.align();
        let c16 = crc16(&bw.out);
        bw.out.push((c16 >> 8) as u8);
        bw.out.push((c16 & 0xFF) as u8);
        out.extend_from_slice(&bw.out);
        offset += bs;
        frame_idx += 1;
    }
    out
}

fn bench<T, F: FnMut() -> T, H: FnOnce(T) -> u64>(
    name: &str,
    warmup: usize,
    iters: usize,
    mut f: F,
    hash_fn: H,
) {
    for _ in 0..warmup {
        let _ = black_box(f());
    }
    let mut best = Duration::MAX;
    let mut total = Duration::ZERO;
    let mut last = None;
    for _ in 0..iters {
        let t0 = Instant::now();
        let val = black_box(f());
        let dt = t0.elapsed();
        best = best.min(dt);
        total += dt;
        last = Some(val);
    }
    let last_hash = last.map_or(0, hash_fn);
    let avg_us = (total.as_secs_f64() * 1e6) / (iters as f64);
    let best_us = best.as_secs_f64() * 1e6;
    println!("{name:26} best={best_us:8.1} us  avg={avg_us:8.1} us  hash={last_hash:#018x}");
}

fn main() {
    let total_frames = 4096 * 24; // 98,304 frames (~2.048s @ 48kHz stereo)
    let pcm16 = make_stereo_pcm(total_frames, 30_000.0);
    let pcm24 = make_stereo_pcm(total_frames, 7_500_000.0);

    let flac16 = encode_pcm_flac(&pcm16, 16);
    let flac24 = encode_pcm_flac(&pcm24, 24);
    let flac_lpc12 = build_lpc12_mid_side_flac(&pcm16);

    println!(
        "FLAC profile: {total_frames} frames (48 kHz stereo); sizes: 16b={} B, 24b={} B, lpc12={} B",
        flac16.len(),
        flac24.len(),
        flac_lpc12.len()
    );

    bench(
        "encode_16bit_fixed_rice",
        3,
        30,
        || encode_pcm_flac(&pcm16, 16),
        |bytes| fnv1a_bytes(&bytes),
    );
    bench(
        "encode_24bit_fixed_rice",
        3,
        30,
        || encode_pcm_flac(&pcm24, 24),
        |bytes| fnv1a_bytes(&bytes),
    );
    bench(
        "decode_16bit_fixed_rice",
        3,
        30,
        || decode_audio(&flac16, Limits::new(flac16.len() + 64, total_frames)).expect("decode 16"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "decode_24bit_fixed_rice",
        3,
        30,
        || decode_audio(&flac24, Limits::new(flac24.len() + 64, total_frames)).expect("decode 24"),
        |audio| fnv1a_frames(audio.frames()),
    );
    bench(
        "decode_16bit_lpc12_ms",
        3,
        30,
        || {
            decode_audio(
                &flac_lpc12,
                Limits::new(flac_lpc12.len() + 64, total_frames),
            )
            .expect("decode lpc12")
        },
        |audio| fnv1a_frames(audio.frames()),
    );

    // Streaming window read via WavFrameReader (exercises StreamBitReader + read_window)
    let tmp_path =
        std::env::temp_dir().join(format!("hex-profile-flac-{}.flac", std::process::id()));
    std::fs::write(&tmp_path, &flac24).expect("write temp flac");
    let limits = WavReaderLimits::new(
        flac24.len() as u64 + 64,
        total_frames as u64,
        16,
        total_frames,
    );
    bench(
        "stream_24bit_windows",
        2,
        20,
        || {
            let mut reader = WavFrameReader::open(&tmp_path, limits).expect("open reader");
            let mut all = vec![[0.0_f32; 2]; total_frames];
            let mut pos = 0_usize;
            while pos < total_frames {
                let end = (pos + 4096).min(total_frames);
                let n = reader
                    .read_frames_into(pos as u64, &mut all[pos..end])
                    .expect("read window");
                pos += n;
            }
            all
        },
        |all| fnv1a_frames(&all),
    );
    let _ = std::fs::remove_file(&tmp_path);
}
