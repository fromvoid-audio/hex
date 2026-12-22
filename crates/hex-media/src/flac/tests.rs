//! Deterministic RFC 9639 FLAC test fixture builder and unit/boundary tests.

use super::{
    FLAC_DEFAULT_BLOCK_SIZE, FlacStreamCursor, FlacStreamWriter,
    bitstream::{
        BitSource, SliceBitReader, StreamBitReader, crc16_slice, update_crc8, update_crc16,
    },
    decode::{reconstruct_mid_side, restore_fixed, restore_lpc},
    encode::FlacBitWriter,
    read_window, scan,
};
use crate::ImportError;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

/// Minimal RFC 9639 FLAC encoder for deterministic unit/streaming/relink tests.
pub(crate) fn encode_test_flac(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    block_size: usize,
    samples: &[Vec<i32>],
    include_seektable: bool,
    use_fixed_predictor: bool,
) -> Vec<u8> {
    assert!((1..=2).contains(&channels));
    assert_eq!(samples.len(), usize::from(channels));
    let total_samples = samples[0].len();
    assert!(total_samples > 0);
    assert!((16..=65_535).contains(&block_size));

    let mut frame_bytes = Vec::new();
    let mut seekpoints: Vec<(u64, u64, u16)> = Vec::new();
    let mut frame_idx = 0_u64;
    let mut offset = 0_usize;

    while offset < total_samples {
        let bs = (total_samples - offset).min(block_size);
        let stream_offset = frame_bytes.len() as u64;
        seekpoints.push((offset as u64, stream_offset, bs as u16));
        let frame = encode_test_frame(
            TestFrameSpec {
                sample_rate,
                channels,
                bits_per_sample,
                bs,
                frame_idx,
                sample_idx: offset as u64,
                variable_bs: bs != block_size,
                offset,
                use_fixed_predictor,
            },
            samples,
        );
        frame_bytes.extend_from_slice(&frame);
        offset += bs;
        frame_idx += 1;
    }

    let mut out = b"fLaC".to_vec();
    // STREAMINFO header
    let si_flag = if include_seektable { 0x00_u8 } else { 0x80_u8 };
    out.push(si_flag);
    out.extend_from_slice(&[0, 0, 34]);
    let min_bs = block_size.min(total_samples).max(16) as u16;
    let max_bs = block_size as u16;
    out.extend_from_slice(&min_bs.to_be_bytes());
    out.extend_from_slice(&max_bs.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // min/max frame size unknown
    let sr = sample_rate;
    let ch = u32::from(channels - 1);
    let bps = u32::from(bits_per_sample - 1);
    let total = total_samples as u64;
    out.push((sr >> 12) as u8);
    out.push(((sr >> 4) & 0xFF) as u8);
    out.push((((sr & 0x0F) << 4) | (ch << 1) | (bps >> 4)) as u8);
    out.push((((bps & 0x0F) << 4) as u8) | ((total >> 32) as u8 & 0x0F));
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&[0_u8; 16]); // MD5 = 0 (unset)

    if include_seektable {
        let st_len = (seekpoints.len() * 18) as u32;
        out.push(0x80 | 3);
        out.push(((st_len >> 16) & 0xFF) as u8);
        out.push(((st_len >> 8) & 0xFF) as u8);
        out.push((st_len & 0xFF) as u8);
        for (sample, off, count) in seekpoints {
            out.extend_from_slice(&sample.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
            out.extend_from_slice(&count.to_be_bytes());
        }
    }

    out.extend_from_slice(&frame_bytes);
    out
}

#[derive(Clone, Copy)]
struct TestFrameSpec {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    bs: usize,
    frame_idx: u64,
    sample_idx: u64,
    variable_bs: bool,
    offset: usize,
    use_fixed_predictor: bool,
}

fn encode_test_frame(spec: TestFrameSpec, samples: &[Vec<i32>]) -> Vec<u8> {
    let TestFrameSpec {
        sample_rate,
        channels,
        bits_per_sample,
        bs,
        frame_idx,
        sample_idx,
        variable_bs,
        offset,
        use_fixed_predictor,
    } = spec;
    struct BitWriter {
        bytes: Vec<u8>,
        cur: u8,
        bits: u8,
    }
    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur: 0,
                bits: 0,
            }
        }
        fn push_byte(&mut self, b: u8) {
            assert_eq!(self.bits, 0);
            self.bytes.push(b);
        }
        fn push_bits(&mut self, val: u64, mut n: u32) {
            while n > 0 {
                let space = 8 - u32::from(self.bits);
                let take = n.min(space);
                let shift = n - take;
                let chunk = ((val >> shift) & ((1_u64 << take) - 1)) as u8;
                self.cur = if take == 8 {
                    chunk
                } else {
                    (self.cur << take) | chunk
                };
                self.bits += take as u8;
                n -= take;
                if self.bits == 8 {
                    self.bytes.push(self.cur);
                    self.cur = 0;
                    self.bits = 0;
                }
            }
        }
        fn push_unary(&mut self, q: u32) {
            for _ in 0..q {
                self.push_bits(0, 1);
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

    let mut w = BitWriter::new();
    w.push_byte(0xFF);
    w.push_byte(if variable_bs { 0xF9 } else { 0xF8 });
    // bs_code = 7 (16-bit explicit block size - 1), sr_code = 0 (from STREAMINFO)
    w.push_byte(0x70);
    let ch_assign: u8 = if channels == 1 { 0 } else { 1 };
    w.push_byte(ch_assign << 4); // ss_code = 0 (from STREAMINFO)

    // UTF-8 coded number
    let num = if variable_bs { sample_idx } else { frame_idx };
    if num < 0x80 {
        w.push_byte(num as u8);
    } else if num < 0x800 {
        w.push_byte(0xC0 | ((num >> 6) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < 0x10000 {
        w.push_byte(0xE0 | ((num >> 12) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else {
        w.push_byte(0xF0 | ((num >> 18) as u8));
        w.push_byte(0x80 | (((num >> 12) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    }

    let bs_minus_1 = (bs - 1) as u16;
    w.push_byte((bs_minus_1 >> 8) as u8);
    w.push_byte((bs_minus_1 & 0xFF) as u8);
    let _ = sample_rate;

    let mut crc8 = 0_u8;
    for &b in &w.bytes {
        crc8 = update_crc8(crc8, b);
    }
    w.push_byte(crc8);

    let bps = u32::from(bits_per_sample);
    let mask = if bps == 32 {
        u32::MAX as u64
    } else {
        (1_u64 << bps) - 1
    };

    for channel in samples.iter().take(usize::from(channels)) {
        let slice = &channel[offset..offset + bs];
        if slice.iter().all(|&s| s == slice[0]) {
            // CONSTANT subframe
            w.push_bits(0, 8);
            w.push_bits((slice[0] as i64 as u64) & mask, bps);
        } else if use_fixed_predictor && bs >= 2 {
            // FIXED order 1 with Rice2 coding (param = 12)
            w.push_bits((9_u64) << 1, 8);
            w.push_bits((slice[0] as i64 as u64) & mask, bps);
            w.push_bits(1, 2); // Rice2
            w.push_bits(0, 4); // partition order 0 (1 partition)
            let param = 12_u32;
            w.push_bits(u64::from(param), 5);
            for i in 1..bs {
                let res = i64::from(slice[i]) - i64::from(slice[i - 1]);
                let folded = if res >= 0 {
                    (res as u64) << 1
                } else {
                    ((-res - 1) as u64) << 1 | 1
                };
                let q = (folded >> param) as u32;
                let r = folded & ((1_u64 << param) - 1);
                w.push_unary(q);
                w.push_bits(r, param);
            }
        } else {
            // VERBATIM subframe
            w.push_bits(1 << 1, 8);
            for &s in slice {
                w.push_bits((s as i64 as u64) & mask, bps);
            }
        }
    }

    w.align();
    let mut crc16 = 0_u16;
    for &b in &w.bytes {
        crc16 = update_crc16(crc16, b);
    }
    w.push_byte((crc16 >> 8) as u8);
    w.push_byte((crc16 & 0xFF) as u8);
    w.bytes
}

mod writer_tests {
    use super::*;
    use crate::{Limits, decode_audio};

    #[test]
    fn flac_stream_writer_round_trips_16_and_24_bit_multi_block_and_edge_cases() {
        for (bps, max_mag, tol) in [
            (16_u16, 32_767_i32, 1e-4_f32),
            (24_u16, 8_388_607_i32, 1e-6_f32),
        ] {
            // 5000 frames: block 0 (4096) with sine + constant, block 1 (904) with impulses (verbatim).
            let total = 5000_usize;
            let mut pcm = Vec::with_capacity(total);
            for i in 0..total {
                if i < 4096 {
                    let s = ((i as f64 * 0.05).sin() * (max_mag as f64 * 0.5)).round() as i32;
                    pcm.push([s, 0]);
                } else {
                    let s = if i % 2 == 0 {
                        max_mag / 2
                    } else {
                        -max_mag / 2
                    };
                    pcm.push([s, -s]);
                }
            }
            let mut bytes = Cursor::new(Vec::new());
            let mut writer =
                FlacStreamWriter::new(&mut bytes, 48_000, 2, bps, total as u64).unwrap();
            for chunk in pcm.chunks(257) {
                writer.write_stereo_frames(chunk).unwrap();
            }
            let (_, written_bytes) = writer.finish().unwrap();
            let bytes = bytes.into_inner();
            assert_eq!(written_bytes, bytes.len() as u64);

            let decoded = decode_audio(&bytes, Limits::new(4 * 1024 * 1024, 16_384)).unwrap();
            assert_eq!(decoded.sample_rate(), 48_000);
            assert_eq!(decoded.frames().len(), total);
            let scale = if bps == 16 {
                32_768.0_f32
            } else {
                8_388_608.0_f32
            };
            for (i, (&[l, r], &[el, er])) in decoded.frames().iter().zip(&pcm).enumerate() {
                assert!((l - (el as f32 / scale)).abs() <= tol, "bps={bps} L@{i}");
                assert!((r - (er as f32 / scale)).abs() <= tol, "bps={bps} R@{i}");
            }
        }

        // Small (< 16 samples) stream round-trips cleanly.
        let mut small = Cursor::new(Vec::new());
        let mut w = FlacStreamWriter::new(&mut small, 44_100, 2, 16, 3).unwrap();
        w.write_stereo_frames(&[[1000, -1000], [0, 0], [32_767, -32_767]])
            .unwrap();
        w.finish().unwrap();
        let small = small.into_inner();
        let decoded = decode_audio(&small, Limits::new(4096, 16)).unwrap();
        assert_eq!(decoded.sample_rate(), 44_100);
        assert_eq!(decoded.frames().len(), 3);
        assert_eq!(decoded.frames()[1], [0.0, 0.0]);

        // Invalid parameters are rejected cleanly.
        assert!(FlacStreamWriter::new(Cursor::new(Vec::new()), 1_000, 2, 16, 10).is_err());
        assert!(FlacStreamWriter::new(Cursor::new(Vec::new()), 48_000, 1, 16, 10).is_err());
        assert!(FlacStreamWriter::new(Cursor::new(Vec::new()), 48_000, 3, 16, 10).is_err());
        assert!(FlacStreamWriter::new(Cursor::new(Vec::new()), 48_000, 2, 32, 10).is_err());
        assert!(FlacStreamWriter::new(Cursor::new(Vec::new()), 48_000, 2, 16, 0).is_err());
    }

    #[test]
    fn flac_stream_writer_rejects_out_of_range_samples_and_matches_zero_frame_scan() {
        // 16-bit bounds: -32768..=32767. Rejects 32768 and -32769 without corrupting state.
        let mut buf16 = Cursor::new(Vec::new());
        let mut w16 = FlacStreamWriter::new(&mut buf16, 48_000, 2, 16, 4).unwrap();
        for bad in [[32_768, 0], [0, -32_769], [100_000, -100_000]] {
            assert!(matches!(
                w16.write_stereo_frames(&[bad]),
                Err(ImportError::Invalid(
                    "FLAC sample exceeds configured bit depth"
                ))
            ));
        }
        // After rejecting invalid samples, writing valid extreme 16-bit samples still round-trips.
        w16.write_stereo_frames(&[[-32_768, 32_767], [0, 0], [32_767, -32_768], [1, -1]])
            .unwrap();
        w16.finish().unwrap();
        let decoded16 = decode_audio(buf16.get_ref(), Limits::new(65_536, 16)).unwrap();
        assert_eq!(decoded16.frames().len(), 4);

        // 24-bit bounds: -8388608..=8388607. Rejects 8388608 and -8388609.
        let mut buf24 = Cursor::new(Vec::new());
        let mut w24 = FlacStreamWriter::new(&mut buf24, 48_000, 2, 24, 2).unwrap();
        for bad in [[8_388_608, 0], [0, -8_388_609]] {
            assert!(matches!(
                w24.write_stereo_frames(&[bad]),
                Err(ImportError::Invalid(
                    "FLAC sample exceeds configured bit depth"
                ))
            ));
        }
        w24.write_stereo_frames(&[[-8_388_608, 8_388_607], [0, 0]])
            .unwrap();
        w24.finish().unwrap();
        let decoded24 = decode_audio(buf24.get_ref(), Limits::new(65_536, 16)).unwrap();
        assert_eq!(decoded24.frames().len(), 2);

        // 0-frame contract consistency: both FlacStreamWriter::new and flac::scan reject 0-frame FLAC.
        assert!(matches!(
            FlacStreamWriter::new(Cursor::new(Vec::new()), 48_000, 2, 16, 0),
            Err(ImportError::Invalid(
                "FLAC encoder requires at least one sample"
            ))
        ));
        let mut zero_header = [0_u8; 42];
        zero_header[0..4].copy_from_slice(b"fLaC");
        zero_header[4] = 0x80;
        zero_header[7] = 34;
        zero_header[8..10].copy_from_slice(&16_u16.to_be_bytes());
        zero_header[10..12].copy_from_slice(&4096_u16.to_be_bytes());
        let sr = 48_000_u32;
        zero_header[18] = (sr >> 12) as u8;
        zero_header[19] = ((sr >> 4) & 0xFF) as u8;
        zero_header[20] = (((sr & 0x0F) << 4) | (1 << 1)) as u8;
        zero_header[21] = (15_u8) << 4;
        assert!(
            scan(
                &mut Cursor::new(&zero_header),
                zero_header.len() as u64,
                crate::MAX_RESIDENT_HEADER_COUNT,
            )
            .is_err()
        );
    }

    #[test]
    fn flac_stream_writer_emits_seektable_for_bounded_random_access_seek() {
        // 10 full 4096-frame blocks + 512 trailing frames = 41,472 frames (11 seekpoints).
        let total = 10 * FLAC_DEFAULT_BLOCK_SIZE + 512;
        let mut pcm = Vec::with_capacity(total);
        for i in 0..total {
            let l = ((i as f64 * 0.03).sin() * 20_000.0).round() as i32;
            let r = ((i as f64 * 0.07).cos() * 18_000.0).round() as i32;
            pcm.push([l, r]);
        }
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = FlacStreamWriter::new(&mut bytes, 48_000, 2, 16, total as u64).unwrap();
        writer.write_stereo_frames(&pcm).unwrap();
        let (_, written) = writer.finish().unwrap();
        let bytes = bytes.into_inner();
        assert_eq!(written, bytes.len() as u64);

        let mut scan_cursor = Cursor::new(bytes.as_slice());
        let layout = scan(
            &mut scan_cursor,
            bytes.len() as u64,
            crate::MAX_RESIDENT_HEADER_COUNT,
        )
        .unwrap();
        assert_eq!(layout.seektable.len(), 11);
        assert_eq!(layout.seektable[0].sample_number, 0);
        assert_eq!(layout.seektable[0].stream_offset, 0);
        assert_eq!(
            layout.seektable[9].sample_number,
            (9 * FLAC_DEFAULT_BLOCK_SIZE) as u64
        );
        assert!(layout.seektable[9].stream_offset > 0);
        assert_eq!(
            layout.seektable[10].sample_number,
            (10 * FLAC_DEFAULT_BLOCK_SIZE) as u64
        );
        assert_eq!(layout.seektable[10].frame_samples, 512);

        // Counting reader verifies seeking to frame 38,000 jumps via SEEKTABLE
        // directly to frame 9 (36,864) instead of reading the preceding 9 frames.
        struct CountingCursor<'a> {
            inner: Cursor<&'a [u8]>,
            bytes_read: usize,
        }
        impl Read for CountingCursor<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.bytes_read += n;
                Ok(n)
            }
        }
        impl Seek for CountingCursor<'_> {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.inner.seek(pos)
            }
        }
        let mut counting = CountingCursor {
            inner: Cursor::new(bytes.as_slice()),
            bytes_read: 0,
        };
        let mut stream_cursor = FlacStreamCursor::default();
        let mut out = [[0.0_f32; 2]; 256];
        let start_frame = 38_000_usize;
        let decoded = read_window(
            &mut counting,
            &layout,
            &mut stream_cursor,
            bytes.len() as u64,
            start_frame as u64,
            &mut out,
            || false,
        )
        .unwrap();
        assert_eq!(decoded, out.len());
        assert!(
            counting.bytes_read < bytes.len() / 4,
            "SEEKTABLE jump should read a small fraction of the file (read {} of {} bytes)",
            counting.bytes_read,
            bytes.len()
        );
        for (offset, &[l, r]) in out.iter().enumerate() {
            let [el, er] = pcm[start_frame + offset];
            assert!((l - (el as f32 / 32_768.0)).abs() <= 1e-4);
            assert!((r - (er as f32 / 32_768.0)).abs() <= 1e-4);
        }
    }

    #[test]
    fn mid_side_reconstruction_wraps_without_overflow_panic() {
        let mut ch0 = [i64::MAX, i64::MIN, i64::MAX / 2, 100];
        let mut ch1 = [i64::MAX, i64::MIN, i64::MAX, -5];
        reconstruct_mid_side(&mut ch0, &mut ch1);
        // Normal pair (mid=100, side=-5) -> left=98, right=103 (mid*2 + (-5) = 195 ->? wait: (200|1)=201, (201-5)>>1=98, (201+5)>>1=103)
        assert_eq!(ch0[3], 98);
        assert_eq!(ch1[3], 103);
    }

    #[test]
    fn crc_lookup_tables_match_bitwise_reference() {
        fn ref_crc8(mut crc: u8, byte: u8) -> u8 {
            crc ^= byte;
            for _ in 0..8 {
                crc = if (crc & 0x80) != 0 {
                    (crc << 1) ^ 0x07
                } else {
                    crc << 1
                };
            }
            crc
        }
        fn ref_crc16(mut crc: u16, byte: u8) -> u16 {
            crc ^= u16::from(byte) << 8;
            for _ in 0..8 {
                crc = if (crc & 0x8000) != 0 {
                    (crc << 1) ^ 0x8005
                } else {
                    crc << 1
                };
            }
            crc
        }
        let mut c8_lut = 0_u8;
        let mut c8_ref = 0_u8;
        let mut c16_lut = 0_u16;
        let mut c16_ref = 0_u16;
        for byte in 0..=255_u8 {
            c8_lut = update_crc8(c8_lut, byte);
            c8_ref = ref_crc8(c8_ref, byte);
            assert_eq!(c8_lut, c8_ref);
            c16_lut = update_crc16(c16_lut, byte);
            c16_ref = ref_crc16(c16_ref, byte);
            assert_eq!(c16_lut, c16_ref);
        }
    }

    #[test]
    fn read_window_rejects_frame_gap_and_reuses_scratch() {
        // Build a valid 2-frame variable-blocksize FLAC stream with a sample gap (0..16, then 32..48).
        let samples = vec![vec![1000_i32; 48], vec![-1000_i32; 48]];
        let mut flac = Vec::new();
        flac.extend_from_slice(b"fLaC");
        // Last metadata block (STREAMINFO, 34 bytes), total_samples = 48.
        flac.extend_from_slice(&[0x80, 0, 0, 34]);
        let mut si = [0_u8; 34];
        si[0..2].copy_from_slice(&16_u16.to_be_bytes());
        si[2..4].copy_from_slice(&16_u16.to_be_bytes());
        let sr = 48_000_u32;
        let ch = 1_u32; // stereo - 1
        let bps = 15_u32; // 16 - 1
        si[10] = (sr >> 12) as u8;
        si[11] = ((sr >> 4) & 0xFF) as u8;
        si[12] = (((sr & 0x0F) << 4) | (ch << 1) | (bps >> 4)) as u8;
        si[13] = ((bps & 0x0F) << 4) as u8;
        si[14..18].copy_from_slice(&48_u32.to_be_bytes());
        flac.extend_from_slice(&si);
        let frame0 = encode_test_frame(
            TestFrameSpec {
                sample_rate: 48_000,
                channels: 2,
                bits_per_sample: 16,
                bs: 16,
                frame_idx: 0,
                sample_idx: 0,
                variable_bs: true,
                offset: 0,
                use_fixed_predictor: false,
            },
            &samples,
        );
        let frame1_gap = encode_test_frame(
            TestFrameSpec {
                sample_rate: 48_000,
                channels: 2,
                bits_per_sample: 16,
                bs: 16,
                frame_idx: 1,
                sample_idx: 32,
                variable_bs: true,
                offset: 32,
                use_fixed_predictor: false,
            },
            &samples,
        );
        flac.extend_from_slice(&frame0);
        flac.extend_from_slice(&frame1_gap);

        let mut cursor = Cursor::new(flac.as_slice());
        let layout = scan(
            &mut cursor,
            flac.len() as u64,
            crate::MAX_RESIDENT_HEADER_COUNT,
        )
        .unwrap();
        let mut stream_cursor = FlacStreamCursor::default();
        let mut out = [[99.0_f32; 2]; 20];
        let err = read_window(
            &mut cursor,
            &layout,
            &mut stream_cursor,
            flac.len() as u64,
            16,
            &mut out,
            || false,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            ImportError::Invalid("FLAC frame stream has sample gap")
        ));

        // Verify scratch buffer reuse across consecutive valid streaming reads.
        let mut valid = Cursor::new(Vec::new());
        let mut writer = FlacStreamWriter::new(&mut valid, 48_000, 2, 16, 64).unwrap();
        writer.write_stereo_frames(&[[100, -100]; 64]).unwrap();
        writer.finish().unwrap();
        let valid = valid.into_inner();
        let mut cursor = Cursor::new(valid.as_slice());
        let layout = scan(
            &mut cursor,
            valid.len() as u64,
            crate::MAX_RESIDENT_HEADER_COUNT,
        )
        .unwrap();
        let mut stream_cursor = FlacStreamCursor::default();
        let mut buf = [[0.0_f32; 2]; 16];
        read_window(
            &mut cursor,
            &layout,
            &mut stream_cursor,
            valid.len() as u64,
            0,
            &mut buf,
            || false,
        )
        .unwrap();
        let ptr_ch0 = stream_cursor.scratch.as_ref().unwrap().ch0.as_ptr();
        let ptr_ch1 = stream_cursor.scratch.as_ref().unwrap().ch1.as_ptr();
        read_window(
            &mut cursor,
            &layout,
            &mut stream_cursor,
            valid.len() as u64,
            16,
            &mut buf,
            || false,
        )
        .unwrap();
        assert_eq!(
            stream_cursor.scratch.as_ref().unwrap().ch0.as_ptr(),
            ptr_ch0
        );
        assert_eq!(
            stream_cursor.scratch.as_ref().unwrap().ch1.as_ptr(),
            ptr_ch1
        );
    }

    #[test]
    fn scan_rejects_duplicate_and_misordered_seektable_and_metadata_storms() {
        let mut si = [0_u8; 34];
        si[0..2].copy_from_slice(&16_u16.to_be_bytes());
        si[2..4].copy_from_slice(&16_u16.to_be_bytes());
        let sr = 48_000_u32;
        let bps = 15_u32;
        si[10] = (sr >> 12) as u8;
        si[11] = ((sr >> 4) & 0xFF) as u8;
        si[12] = (((sr & 0x0F) << 4) | (bps >> 4)) as u8;
        si[13] = ((bps & 0x0F) << 4) as u8;
        si[14..18].copy_from_slice(&64_u32.to_be_bytes());

        // 1. Duplicate SEEKTABLE blocks.
        let mut dup = Vec::new();
        dup.extend_from_slice(b"fLaC");
        dup.extend_from_slice(&[0x00, 0, 0, 34]);
        dup.extend_from_slice(&si);
        dup.extend_from_slice(&[0x03, 0, 0, 18]);
        dup.extend_from_slice(&[0_u8; 18]);
        dup.extend_from_slice(&[0x83, 0, 0, 18]);
        dup.extend_from_slice(&[0_u8; 18]);
        dup.push(0xFF);
        assert!(matches!(
            scan(
                &mut Cursor::new(&dup),
                dup.len() as u64,
                crate::MAX_RESIDENT_HEADER_COUNT
            ),
            Err(ImportError::Invalid("duplicate FLAC SEEKTABLE block"))
        ));

        // 2. Placeholder before real seekpoint.
        let mut misordered = Vec::new();
        misordered.extend_from_slice(b"fLaC");
        misordered.extend_from_slice(&[0x00, 0, 0, 34]);
        misordered.extend_from_slice(&si);
        misordered.extend_from_slice(&[0x83, 0, 0, 36]);
        misordered.extend_from_slice(&u64::MAX.to_be_bytes());
        misordered.extend_from_slice(&[0_u8; 10]);
        misordered.extend_from_slice(&0_u64.to_be_bytes());
        misordered.extend_from_slice(&[0_u8; 10]);
        misordered.push(0xFF);
        assert!(matches!(
            scan(
                &mut Cursor::new(&misordered),
                misordered.len() as u64,
                crate::MAX_RESIDENT_HEADER_COUNT
            ),
            Err(ImportError::Invalid(
                "misordered FLAC SEEKTABLE placeholder"
            ))
        ));

        // 3. Empty FLAC metadata storm rejected by resident decode.
        let mut storm_flac = Vec::new();
        storm_flac.extend_from_slice(b"fLaC");
        storm_flac.extend_from_slice(&[0x00, 0, 0, 34]);
        storm_flac.extend_from_slice(&si);
        for _ in 0..=crate::MAX_RESIDENT_HEADER_COUNT {
            storm_flac.extend_from_slice(&[0x01, 0, 0, 0]); // empty PADDING block
        }
        storm_flac.extend_from_slice(&[0x81, 0, 0, 0]);
        storm_flac.push(0xFF);
        assert!(matches!(
            decode_audio(&storm_flac, Limits::new(1024 * 1024, 1024)),
            Err(ImportError::LimitExceeded("chunk headers"))
        ));

        // 4. Empty WAV JUNK chunk storm rejected by resident decode.
        let mut storm_wav = Vec::new();
        let chunk_count = crate::MAX_RESIDENT_HEADER_COUNT + 2;
        let payload_len = (4 + chunk_count * 8) as u32;
        storm_wav.extend_from_slice(b"RIFF");
        storm_wav.extend_from_slice(&payload_len.to_le_bytes());
        storm_wav.extend_from_slice(b"WAVE");
        for _ in 0..chunk_count {
            storm_wav.extend_from_slice(b"JUNK");
            storm_wav.extend_from_slice(&0_u32.to_le_bytes());
        }
        assert!(matches!(
            decode_audio(&storm_wav, Limits::new(1024 * 1024, 1024)),
            Err(ImportError::LimitExceeded("chunk headers"))
        ));

        // 5. Empty AIFF ANNO chunk storm rejected by resident decode.
        let mut storm_aiff = Vec::new();
        storm_aiff.extend_from_slice(b"FORM");
        storm_aiff.extend_from_slice(&payload_len.to_be_bytes());
        storm_aiff.extend_from_slice(b"AIFF");
        for _ in 0..chunk_count {
            storm_aiff.extend_from_slice(b"ANNO");
            storm_aiff.extend_from_slice(&0_u32.to_be_bytes());
        }
        assert!(matches!(
            decode_audio(&storm_aiff, Limits::new(1024 * 1024, 1024)),
            Err(ImportError::LimitExceeded("chunk headers"))
        ));
    }

    #[test]
    fn crc16_slice_matches_bytewise_across_lengths_and_seeds() {
        let mut data = Vec::with_capacity(260);
        let mut x = 0x9E37_79B9_u32;
        for _ in 0..260 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            data.push((x & 0xFF) as u8);
        }
        for seed in [0_u16, 0xFFFF, 0x1234, 0x8005] {
            for len in 0..=67 {
                let mut bytewise = seed;
                for &b in &data[..len] {
                    bytewise = update_crc16(bytewise, b);
                }
                assert_eq!(crc16_slice(seed, &data[..len]), bytewise, "len={len}");
            }
            let mut full_bytewise = seed;
            for &b in &data {
                full_bytewise = update_crc16(full_bytewise, b);
            }
            assert_eq!(crc16_slice(seed, &data), full_bytewise);
        }
    }

    #[test]
    fn bit_readers_and_writer_match_across_word_and_chunk_boundaries() {
        // Build a synthetic payload > 4096 bytes exercising:
        // - raw header bytes (CRC-8)
        // - unary runs spanning 0, 7, 8, 31, 32, 63, 64, 65, 130 zeros
        // - arbitrary read_bits widths 1..=33 + 64
        // - Rice partitions with param = 0, param = 5, param = 18 (crossing 4096-byte chunk boundary)
        // - non-zero padding rejection and trailing footer byte rewind after align_to_byte
        let mut payload = Vec::new();
        let header = [0xFF_u8, 0xF9, 0x70, 0x10, 0x00, 0x0F, 0xFF];
        let mut expected_crc8 = 0_u8;
        let unary_cases = [0_u32, 1, 7, 8, 31, 32, 63, 64, 65, 130];
        let bit_cases: [(u32, u64); 8] = [
            (1, 1),
            (3, 0b101),
            (7, 0x5A),
            (16, 0xBEEF),
            (24, 0xAB_CDEF),
            (33, 0x1_55AA_33CC),
            (64, 0x0123_4567_89AB_CDEF),
            (5, 0b10011),
        ];
        let rice0: Vec<i64> = (-20..=20).collect();
        let rice5: Vec<i64> = (0..1800)
            .map(|i| {
                let v = ((i * 73) % 900) as i64 - 450;
                if i == 777 { 5000 } else { v } // forces slow-path long unary q > 64
            })
            .collect();
        let rice18: Vec<i64> = (0..1200)
            .map(|i| ((i * 19_123) % 1_200_000) as i64 - 600_000)
            .collect();

        {
            let mut w = FlacBitWriter::new(&mut payload);
            for &b in &header {
                w.push_byte(b);
                expected_crc8 = update_crc8(expected_crc8, b);
            }
            for &u in &unary_cases {
                w.push_unary(u);
            }
            for &(n, val) in &bit_cases {
                w.push_bits(val, n);
            }
            for (param, samples) in [(0_u32, &rice0), (5, &rice5), (18, &rice18)] {
                let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
                for &s in samples {
                    let folded = ((s << 1) ^ (s >> 63)) as u64;
                    w.push_rice((folded >> param) as u32, folded & rem_mask, param);
                }
            }
            w.align();
        }
        assert!(
            payload.len() > 4096,
            "test stream should cross StreamBitReader's 4096-byte chunk boundary"
        );
        let expected_crc16 = crc16_slice(0, &payload);
        let body_len = payload.len();
        payload.push((expected_crc16 >> 8) as u8);
        payload.push((expected_crc16 & 0xFF) as u8);
        // Trailing next-frame sentinel bytes that must NOT be consumed or hashed into crc16.
        payload.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x11, 0x22, 0x33, 0x44]);

        let verify_reader = |r: &mut dyn BitSource| {
            for &b in &header {
                assert_eq!(r.read_byte_raw().unwrap(), b);
            }
            assert_eq!(r.crc8(), expected_crc8);
            for &u in &unary_cases {
                assert_eq!(r.read_unary().unwrap(), u);
            }
            for &(n, val) in &bit_cases {
                assert_eq!(r.read_bits(n).unwrap(), val);
            }
            let mut got0 = vec![0_i64; rice0.len()];
            let mut got5 = vec![0_i64; rice5.len()];
            let mut got18 = vec![0_i64; rice18.len()];
            r.decode_rice_samples(0, &mut got0).unwrap();
            r.decode_rice_samples(5, &mut got5).unwrap();
            r.decode_rice_samples(18, &mut got18).unwrap();
            assert_eq!(got0, rice0);
            assert_eq!(got5, rice5);
            assert_eq!(got18, rice18);
            r.align_to_byte().unwrap();
            assert_eq!(r.crc16(), expected_crc16);
            let hi = u16::from(r.read_byte_raw().unwrap());
            let lo = u16::from(r.read_byte_raw().unwrap());
            assert_eq!((hi << 8) | lo, expected_crc16);
        };

        let mut slice_reader = SliceBitReader::new(&payload);
        verify_reader(&mut slice_reader);
        assert_eq!(slice_reader.bytes_consumed(), body_len + 2);

        let mut cursor = Cursor::new(payload.as_slice());
        let mut stream_reader = StreamBitReader::new(&mut cursor, payload.len() as u64);
        verify_reader(&mut stream_reader);
        assert_eq!(stream_reader.bytes_consumed(), (body_len + 2) as u64);

        // Non-zero padding bits must be rejected even when trailing full bytes are prefetched.
        let bad_pad = [0b1010_0001_u8, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77];
        let mut sr = SliceBitReader::new(&bad_pad);
        assert_eq!(sr.read_bits(4).unwrap(), 0b1010);
        assert!(matches!(
            sr.align_to_byte(),
            Err(ImportError::Invalid("non-zero FLAC frame padding bits"))
        ));
        let mut c2 = Cursor::new(bad_pad.as_slice());
        let mut str_r = StreamBitReader::new(&mut c2, bad_pad.len() as u64);
        assert_eq!(str_r.read_bits(4).unwrap(), 0b1010);
        assert!(matches!(
            str_r.align_to_byte(),
            Err(ImportError::Invalid("non-zero FLAC frame padding bits"))
        ));
    }

    #[test]
    fn restore_fixed_and_lpc_match_naive_reference_including_wrapping() {
        let base = [
            12_i64,
            -7,
            305,
            -1024,
            55,
            -9999,
            42,
            100_000,
            i64::MAX / 4,
            i64::MIN / 4,
            17,
            -33,
            8192,
            -4096,
            99,
            -1,
            2345,
            -6789,
            0,
            1,
            -1,
            777,
        ];
        for order in 0..=4 {
            let mut got = base;
            let mut expected = base;
            restore_fixed(order, &mut got);
            match order {
                0 => {}
                1 => {
                    for i in 1..expected.len() {
                        expected[i] = expected[i].wrapping_add(expected[i - 1]);
                    }
                }
                2 => {
                    for i in 2..expected.len() {
                        let p = 2_i64
                            .wrapping_mul(expected[i - 1])
                            .wrapping_sub(expected[i - 2]);
                        expected[i] = expected[i].wrapping_add(p);
                    }
                }
                3 => {
                    for i in 3..expected.len() {
                        let p = 3_i64
                            .wrapping_mul(expected[i - 1])
                            .wrapping_sub(3_i64.wrapping_mul(expected[i - 2]))
                            .wrapping_add(expected[i - 3]);
                        expected[i] = expected[i].wrapping_add(p);
                    }
                }
                4 => {
                    for i in 4..expected.len() {
                        let p = 4_i64
                            .wrapping_mul(expected[i - 1])
                            .wrapping_sub(6_i64.wrapping_mul(expected[i - 2]))
                            .wrapping_add(4_i64.wrapping_mul(expected[i - 3]))
                            .wrapping_sub(expected[i - 4]);
                        expected[i] = expected[i].wrapping_add(p);
                    }
                }
                _ => {}
            }
            assert_eq!(got, expected, "fixed order={order}");
        }

        let coeffs = [
            1400_i64, -520, 180, -60, 32, -16, 12, -8, 6, -4, 3, -1, 5, -2, 7, -3,
        ];
        for order in 1..=16 {
            let mut got = base;
            let mut expected = base;
            restore_lpc(order, &coeffs[..order], 10, &mut got);
            for i in order..expected.len() {
                let mut sum = 0_i64;
                for j in 0..order {
                    sum = sum.wrapping_add(coeffs[j].wrapping_mul(expected[i - 1 - j]));
                }
                expected[i] = expected[i].wrapping_add(sum >> 10);
            }
            assert_eq!(got, expected, "lpc order={order}");
        }
    }

    #[test]
    fn push_rice_slice_fast_matches_scalar_and_round_trips_both_bit_readers() {
        for param in [0_u32, 1, 5, 14, 24] {
            let max_q = 63 - param;
            let max_folded = ((u64::from(max_q) + 1) << param) - 1;
            let mut folded: Vec<u64> = (0..137_u64)
                .map(|i| {
                    if i == 17 {
                        // Exercise the exact `q + 1 + param == 64` boundary.
                        max_folded
                    } else {
                        (i * 97 + 13) % (max_folded + 1)
                    }
                })
                .collect();
            folded[0] = 0;
            let narrow: Vec<u32> = folded.iter().map(|&v| u32::try_from(v).unwrap()).collect();
            let samples: Vec<i64> = folded
                .iter()
                .map(|&f| ((f >> 1) as i64) ^ -((f & 1) as i64))
                .collect();
            let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
            let total_rice_bits: u64 = folded
                .iter()
                .map(|&f| (f >> param) + 1 + u64::from(param))
                .sum();
            for prefix_bits in [0_u32, 1, 7, 13, 31, 32, 57, 63] {
                let prefix_val = if prefix_bits == 0 {
                    0
                } else {
                    0xA5A5_5A5A_1234_5678_u64 & ((1_u64 << prefix_bits) - 1)
                };
                let mut fast_bytes = Vec::new();
                {
                    let mut w = FlacBitWriter::new(&mut fast_bytes);
                    w.push_bits(prefix_val, prefix_bits);
                    w.push_rice_slice_fast(&narrow, param, total_rice_bits);
                    w.align();
                }
                let mut ref_bytes = Vec::new();
                {
                    let mut w = FlacBitWriter::new(&mut ref_bytes);
                    w.push_bits(prefix_val, prefix_bits);
                    for &f in &folded {
                        w.push_rice((f >> param) as u32, f & rem_mask, param);
                    }
                    w.align();
                }
                assert_eq!(
                    fast_bytes, ref_bytes,
                    "param={param} prefix_bits={prefix_bits}"
                );

                // Round-trip through both SliceBitReader and StreamBitReader.
                let mut slice_reader = SliceBitReader::new(&fast_bytes);
                assert_eq!(slice_reader.read_bits(prefix_bits).unwrap(), prefix_val);
                let mut out_slice = vec![0_i64; samples.len()];
                slice_reader
                    .decode_rice_samples(param, &mut out_slice)
                    .unwrap();
                slice_reader.align_to_byte().unwrap();
                assert_eq!(out_slice, samples, "slice decode param={param}");

                let mut cursor = std::io::Cursor::new(&fast_bytes);
                let mut stream_reader = StreamBitReader::new(&mut cursor, fast_bytes.len() as u64);
                assert_eq!(stream_reader.read_bits(prefix_bits).unwrap(), prefix_val);
                let mut out_stream = vec![0_i64; samples.len()];
                stream_reader
                    .decode_rice_samples(param, &mut out_stream)
                    .unwrap();
                stream_reader.align_to_byte().unwrap();
                assert_eq!(out_stream, samples, "stream decode param={param}");
            }
        }
    }
}

#[test]
fn verbatim_matches_bitwise_output_at_every_channel_offset() {
    for bps in [16, 24] {
        let limit = 1 << (bps - 1);
        let samples = [-limit, -1, 0, 12345, limit - 1];
        for offset in 0..64 {
            let encode = |batched| {
                let mut bytes = Vec::new();
                let mut w = FlacBitWriter::new(&mut bytes);
                w.push_bits(0x1234_5678_9abc_def0, offset);
                if batched {
                    w.push_verbatim(&samples, bps);
                } else {
                    w.push_bits(2, 8);
                    for sample in samples {
                        w.push_bits(sample as u64, bps);
                    }
                }
                w.push_bits(5, 3);
                w.align();
                bytes
            };
            assert_eq!(encode(true), encode(false));
        }
    }
}

#[test]
fn reordered_checksummed_frames_fail_import_and_random_access() {
    for min_block in [16_u16, 32] {
        let mut bytes = encode_test_flac(48_000, 1, 16, 32, &[vec![7; 64]], false, false);
        bytes[8..10].copy_from_slice(&min_block.to_be_bytes());
        super::decode(&bytes, 64, 64, &crate::NOT_CANCELLED).unwrap();
        let len = bytes.len() as u64;
        let layout = scan(
            &mut Cursor::new(&bytes),
            len,
            crate::MAX_RESIDENT_HEADER_COUNT,
        )
        .unwrap();
        let frames = &mut bytes[layout.first_frame_offset as usize..];
        frames.rotate_left(frames.len() / 2);
        assert!(matches!(
            super::decode(&bytes, 64, 64, &crate::NOT_CANCELLED),
            Err(ImportError::Invalid("FLAC frame stream has sample gap"))
        ));
        // Starting at sample 32 used to mask the initial gap.
        assert!(matches!(
            read_window(
                &mut Cursor::new(&bytes),
                &layout,
                &mut FlacStreamCursor::default(),
                len,
                32,
                &mut [[0.0; 2]; 1],
                || false
            ),
            Err(ImportError::Invalid("FLAC frame stream has sample gap"))
        ));
    }
}

#[test]
fn overlapping_windows_without_seektable_do_not_rescan_the_prefix() {
    let samples: Vec<i32> = (0..1024).collect();
    let bytes = encode_test_flac(48_000, 1, 16, 16, &[samples], false, false);
    let len = bytes.len() as u64;
    let mut reader = Cursor::new(&bytes);
    let layout = scan(&mut reader, len, crate::MAX_RESIDENT_HEADER_COUNT).unwrap();
    let mut cursor = FlacStreamCursor::default();
    let mut blocks = 0;
    for start in (0..60).map(|i| i * 16).chain([0]) {
        let mut out = [[0.0; 2]; 35];
        let count = read_window(
            &mut reader,
            &layout,
            &mut cursor,
            len,
            start,
            &mut out,
            || {
                blocks += 1;
                false
            },
        )
        .unwrap();
        assert_eq!(count, out.len());
        for (i, frame) in out.iter().enumerate() {
            assert_eq!(*frame, [(start + i as u64) as f32 / 32768.0; 2]);
        }
    }
    assert!(blocks <= 61 * 4, "decoded {blocks} FLAC blocks");
}

struct CountedInput<'a> {
    data: Cursor<&'a [u8]>,
    cap: usize,
    seeks: usize,
    read: usize,
    calls: usize,
}
impl Read for CountedInput<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let size = out.len().min(self.cap);
        let n = self.data.read(&mut out[..size])?;
        self.read += n;
        self.calls += 1;
        Ok(n)
    }
}
impl Seek for CountedInput<'_> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.seeks += 1;
        self.data.seek(at)
    }
}
#[test]
fn contiguous_flac_blocks_share_read_ahead_and_reset_checksums() {
    let samples: Vec<i32> = (0..4097).collect();
    let bytes = encode_test_flac(48_000, 1, 16, 32, &[samples], false, false);
    let len = bytes.len() as u64;
    let layout = scan(
        &mut Cursor::new(&bytes),
        len,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )
    .unwrap();
    for cap in [13, 4096] {
        let mut reader = CountedInput {
            calls: 0,
            data: Cursor::new(&bytes),
            cap,
            seeks: 0,
            read: 0,
        };
        let mut out = vec![[0.0; 2]; 4097];
        read_window(
            &mut reader,
            &layout,
            &mut FlacStreamCursor::default(),
            len,
            0,
            &mut out,
            || false,
        )
        .unwrap();
        assert_eq!(reader.seeks, 1);
        assert_eq!(reader.read as u64, len - layout.first_frame_offset);
        for (i, frame) in out.iter().enumerate() {
            assert_eq!(*frame, [i as f32 / 32768.0; 2]);
        }
    }
}

#[test]
fn short_mono_flac_allocates_only_actual_samples_and_rejects_larger_blocks() {
    let bytes = encode_test_flac(48_000, 1, 16, 4096, &[vec![7; 32]], false, false);
    let len = bytes.len() as u64;
    let mut reader = Cursor::new(&bytes);
    let mut layout = scan(&mut reader, len, crate::MAX_RESIDENT_HEADER_COUNT).unwrap();
    let mut cursor = FlacStreamCursor::default();
    let mut out = [[0.0; 2]; 32];
    read_window(&mut reader, &layout, &mut cursor, len, 0, &mut out, || {
        false
    })
    .unwrap();
    let scratch = cursor.scratch.as_ref().unwrap();
    assert_eq!(scratch.ch0.len(), 32);
    assert_eq!(scratch.ch1.capacity(), 0);
    assert!(out.iter().all(|frame| *frame == [7.0 / 32768.0; 2]));
    layout.total_samples = 16;
    assert!(matches!(
        read_window(
            &mut reader,
            &layout,
            &mut FlacStreamCursor::default(),
            len,
            0,
            &mut out,
            || false
        ),
        Err(ImportError::Invalid("FLAC block size exceeds STREAMINFO"))
    ));
}

#[test]
fn restored_samples_must_fit_before_playback_or_import() {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for bps in [4, 16, 24, 32] {
        let max = ((1_i64 << (bps - 1)) - 1) as i32;
        let min = -max - 1;
        let bytes = encode_test_flac(
            48_000,
            2,
            bps,
            16,
            &[vec![min, min + 1], vec![max, max - 1]],
            false,
            true,
        );
        super::decode(&bytes, 2, 2, &cancel).unwrap();
    }
    for samples in [
        vec![vec![32767, 32768]],
        vec![vec![-32768, -32769], vec![0, 0]],
        vec![vec![0, 0], vec![32767, 32768]],
    ] {
        let bytes = encode_test_flac(48_000, samples.len() as u16, 16, 16, &samples, false, true);
        assert!(matches!(
            super::decode(&bytes, 2, 2, &cancel),
            Err(ImportError::Invalid(
                "FLAC sample exceeds declared bit depth"
            ))
        ));
        let mut reader = Cursor::new(&bytes);
        let len = bytes.len() as u64;
        let layout = scan(&mut reader, len, crate::MAX_RESIDENT_HEADER_COUNT).unwrap();
        let mut output = [[0.0; 2]; 2];
        assert!(
            read_window(
                &mut reader,
                &layout,
                &mut FlacStreamCursor::default(),
                len,
                0,
                &mut output,
                || false
            )
            .is_err()
        );
        assert_eq!(output, [[0.0; 2]; 2]);
    }
}

#[test]
fn seek_table_batches_bound_reads_and_validate_across_boundaries() {
    for count in [257, 4096] {
        let mut bytes = encode_test_flac(48_000, 1, 16, 16, &[vec![0; count * 16]], true, false);
        let len = bytes.len() as u64;
        for cap in [usize::MAX, 13] {
            let mut reader = CountedInput {
                data: Cursor::new(&bytes),
                cap,
                seeks: 0,
                read: 0,
                calls: 0,
            };
            let layout = scan(&mut reader, len, crate::MAX_RESIDENT_HEADER_COUNT).unwrap();
            assert_eq!(layout.seektable.len(), count);
            assert_eq!(
                layout.seektable[count - 1].sample_number,
                ((count - 1) * 16) as u64
            );
            assert_eq!(reader.read as u64, layout.first_frame_offset);
            if cap == usize::MAX {
                assert!(reader.calls <= 4 + count.div_ceil(256));
            }
        }
        // STREAMINFO is followed by the table header and 18-byte entries.
        let edge = 46 + 255 * 18;
        bytes[edge..edge + 8].copy_from_slice(&u64::MAX.to_be_bytes());
        assert!(matches!(
            scan(
                &mut Cursor::new(&bytes),
                len,
                crate::MAX_RESIDENT_HEADER_COUNT
            ),
            Err(ImportError::Invalid(
                "misordered FLAC SEEKTABLE placeholder"
            ))
        ));
    }
}

#[test]
fn oversized_seek_table_keeps_cold_tail_reads_local() {
    let count = 2 * super::MAX_SEEKPOINTS;
    let mut samples = vec![0; count * 16];
    samples[count * 16 - 1] = 8192;
    let mut bytes = encode_test_flac(48_000, 1, 16, 16, &[samples], true, false);
    let len = bytes.len() as u64;
    let mut reader = CountedInput {
        data: Cursor::new(&bytes),
        cap: usize::MAX,
        seeks: 0,
        read: 0,
        calls: 0,
    };
    let layout = scan(&mut reader, len, crate::MAX_RESIDENT_HEADER_COUNT).unwrap();
    assert_eq!(layout.seektable.len(), super::MAX_SEEKPOINTS);
    assert_eq!(reader.read as u64, layout.first_frame_offset);
    assert!(reader.calls <= 4 + count.div_ceil(256));
    reader.read = 0;
    let mut blocks = 0;
    let mut out = [[0.0; 2]];
    read_window(
        &mut reader,
        &layout,
        &mut FlacStreamCursor::default(),
        len,
        layout.total_samples - 1,
        &mut out,
        || {
            blocks += 1;
            false
        },
    )
    .unwrap();
    assert_eq!(out, [[0.25; 2]]);
    assert!(
        blocks <= 2 && reader.read <= 128,
        "{blocks} blocks, {} bytes",
        reader.read
    );

    // Check ordering even for points omitted from the retained index.
    let last = 46 + (count - 1) * 18;
    bytes[last..last + 8].fill(0);
    assert!(matches!(
        scan(
            &mut Cursor::new(&bytes),
            len,
            crate::MAX_RESIDENT_HEADER_COUNT
        ),
        Err(ImportError::Invalid("unsorted FLAC SEEKTABLE"))
    ));

    // Padding alone must not thin the usable first half.
    let padding = 46 + super::MAX_SEEKPOINTS * 18;
    bytes[padding..layout.first_frame_offset as usize].fill(0xff);
    let padded = scan(
        &mut Cursor::new(&bytes),
        len,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )
    .unwrap();
    assert_eq!(padded.seektable.len(), super::MAX_SEEKPOINTS);
}
