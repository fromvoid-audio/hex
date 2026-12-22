//! RFC 9639 FLAC frame, subframe, residual, and predictor restoration decoding.

use super::{
    FlacLayout, MAX_SUBFRAME_ORDER,
    bitstream::{BitSource, read_utf8_u64},
};
use crate::ImportError;
use hex_pcm::Frame;

#[derive(Debug)]
pub(super) struct FlacScratch {
    pub(super) ch0: Vec<i64>,
    pub(super) ch1: Vec<i64>,
}

impl FlacScratch {
    pub(super) fn new(layout: &FlacLayout) -> Result<Self, ImportError> {
        let cap = layout.block_capacity();
        let channel = || -> Result<Vec<i64>, ImportError> {
            let mut data = Vec::new();
            data.try_reserve_exact(cap)
                .map_err(|_| ImportError::AllocationFailed)?;
            data.resize(cap, 0);
            Ok(data)
        };
        Ok(Self {
            ch0: channel()?,
            ch1: if layout.channels == 2 {
                channel()?
            } else {
                Vec::new()
            },
        })
    }

    pub(super) fn append_stereo_f32(
        &self,
        out: &mut Vec<Frame>,
        block_size: usize,
        channels: u16,
        bps: u16,
    ) {
        let scale = sample_scale(bps);
        if channels == 1 {
            out.extend(self.ch0[..block_size].iter().map(|&s| {
                let v = (s as f64 * scale) as f32;
                [v, v]
            }));
        } else {
            out.extend(
                self.ch0[..block_size]
                    .iter()
                    .zip(&self.ch1[..block_size])
                    .map(|(&l, &r)| [(l as f64 * scale) as f32, (r as f64 * scale) as f32]),
            );
        }
    }

    pub(super) fn write_stereo_f32(
        &self,
        out: &mut [Frame],
        local_start: usize,
        channels: u16,
        bps: u16,
    ) {
        let scale = sample_scale(bps);
        let local_end = local_start + out.len();
        if channels == 1 {
            for (dst, &s) in out.iter_mut().zip(&self.ch0[local_start..local_end]) {
                let v = (s as f64 * scale) as f32;
                *dst = [v, v];
            }
        } else {
            for (dst, (&l, &r)) in out.iter_mut().zip(
                self.ch0[local_start..local_end]
                    .iter()
                    .zip(&self.ch1[local_start..local_end]),
            ) {
                *dst = [(l as f64 * scale) as f32, (r as f64 * scale) as f32];
            }
        }
    }
}

fn sample_scale(bps: u16) -> f64 {
    let shift = u32::from(bps.saturating_sub(1));
    1.0 / ((1_u64 << shift) as f64)
}

pub(super) struct DecodedFrameInfo {
    pub(super) block_size: usize,
    pub(super) bits_per_sample: u16,
    pub(super) sample_number: u64,
}

pub(super) fn decode_frame_into(
    bits: &mut impl BitSource,
    layout: &FlacLayout,
    scratch: &mut FlacScratch,
) -> Result<DecodedFrameInfo, ImportError> {
    let b0 = bits.read_byte_raw()?;
    let b1 = bits.read_byte_raw()?;
    if b0 != 0xFF || (b1 & 0xFE) != 0xF8 {
        return Err(ImportError::Invalid("invalid FLAC frame sync code"));
    }
    let variable_block_size = (b1 & 0x01) != 0;

    let b2 = bits.read_byte_raw()?;
    let bs_code = b2 >> 4;
    let sr_code = b2 & 0x0F;

    let b3 = bits.read_byte_raw()?;
    let ch_assign = b3 >> 4;
    let ss_code = (b3 >> 1) & 0x07;
    if (b3 & 0x01) != 0 {
        return Err(ImportError::Invalid("reserved FLAC frame header bit set"));
    }

    // UTF-8 coded frame or sample number
    let coded_num = read_utf8_u64(bits)?;

    let block_size: usize = match bs_code {
        0 => return Err(ImportError::Invalid("reserved FLAC block size code")),
        1 => 192,
        2..=5 => 576 << (bs_code - 2),
        6 => usize::from(bits.read_byte_raw()?) + 1,
        7 => {
            let hi = usize::from(bits.read_byte_raw()?);
            let lo = usize::from(bits.read_byte_raw()?);
            ((hi << 8) | lo) + 1
        }
        8..=15 => 256 << (bs_code - 8),
        _ => return Err(ImportError::Invalid("invalid FLAC block size code")),
    };
    if block_size == 0 || block_size > layout.block_capacity() {
        return Err(ImportError::Invalid("FLAC block size exceeds STREAMINFO"));
    }

    let frame_sample_rate: u32 = match sr_code {
        0 => layout.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => u32::from(bits.read_byte_raw()?) * 1_000,
        13 => {
            let hi = u32::from(bits.read_byte_raw()?);
            let lo = u32::from(bits.read_byte_raw()?);
            (hi << 8) | lo
        }
        14 => {
            let hi = u32::from(bits.read_byte_raw()?);
            let lo = u32::from(bits.read_byte_raw()?);
            ((hi << 8) | lo) * 10
        }
        _ => return Err(ImportError::Invalid("invalid FLAC sample rate code")),
    };
    if frame_sample_rate != layout.sample_rate {
        return Err(ImportError::Invalid(
            "FLAC frame sample rate differs from STREAMINFO",
        ));
    }

    let frame_bps: u16 = match ss_code {
        0 => layout.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err(ImportError::Invalid("reserved FLAC sample size code")),
    };
    if frame_bps != layout.bits_per_sample {
        return Err(ImportError::Invalid(
            "FLAC frame bit depth differs from STREAMINFO",
        ));
    }

    let expected_crc8 = bits.crc8();
    let stored_crc8 = bits.read_byte_raw()?;
    if stored_crc8 != expected_crc8 {
        return Err(ImportError::Invalid("FLAC frame header CRC-8 mismatch"));
    }

    // Channel assignment
    match (layout.channels, ch_assign) {
        (1, 0) => {
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch0[..block_size])?;
        }
        (2, 1) => {
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch0[..block_size])?;
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch1[..block_size])?;
        }
        (2, 8) => {
            // Left-side: ch0 = left (bps), ch1 = side = left - right (bps + 1)
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch0[..block_size])?;
            decode_subframe(
                bits,
                block_size,
                frame_bps + 1,
                &mut scratch.ch1[..block_size],
            )?;
            for (l, s) in scratch.ch0[..block_size]
                .iter()
                .zip(&mut scratch.ch1[..block_size])
            {
                *s = l.wrapping_sub(*s);
            }
        }
        (2, 9) => {
            // Right-side: ch0 = side = left - right (bps + 1), ch1 = right (bps)
            decode_subframe(
                bits,
                block_size,
                frame_bps + 1,
                &mut scratch.ch0[..block_size],
            )?;
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch1[..block_size])?;
            for (s, r) in scratch.ch0[..block_size]
                .iter_mut()
                .zip(&scratch.ch1[..block_size])
            {
                *s = s.wrapping_add(*r);
            }
        }
        (2, 10) => {
            // Mid-side: ch0 = mid (bps), ch1 = side (bps + 1)
            decode_subframe(bits, block_size, frame_bps, &mut scratch.ch0[..block_size])?;
            decode_subframe(
                bits,
                block_size,
                frame_bps + 1,
                &mut scratch.ch1[..block_size],
            )?;
            reconstruct_mid_side(
                &mut scratch.ch0[..block_size],
                &mut scratch.ch1[..block_size],
            );
        }
        _ => {
            return Err(ImportError::Invalid("unsupported FLAC channel assignment"));
        }
    }

    // Decorrelation can exceed the original width even when both
    // encoded channels fit. Only recheck channels that were reconstructed.
    if matches!(ch_assign, 9 | 10) {
        check_sample_width(&scratch.ch0[..block_size], frame_bps)?;
    }
    if matches!(ch_assign, 8 | 10) {
        check_sample_width(&scratch.ch1[..block_size], frame_bps)?;
    }

    bits.align_to_byte()?;
    let expected_crc16 = bits.crc16();
    let crc_hi = u16::from(bits.read_byte_raw()?);
    let crc_lo = u16::from(bits.read_byte_raw()?);
    let stored_crc16 = (crc_hi << 8) | crc_lo;
    if stored_crc16 != expected_crc16 {
        return Err(ImportError::Invalid("FLAC frame footer CRC-16 mismatch"));
    }

    let sample_number = if variable_block_size {
        coded_num
    } else {
        // Fixed frames are numbered by the nominal stride. A shorter final
        // block can lower the reported minimum without changing that stride.
        coded_num
            .checked_mul(u64::from(layout.max_block_size))
            .ok_or(ImportError::Invalid("FLAC sample position overflow"))?
    };

    Ok(DecodedFrameInfo {
        block_size,
        bits_per_sample: frame_bps,
        sample_number,
    })
}

pub(super) fn reconstruct_mid_side(ch0: &mut [i64], ch1: &mut [i64]) {
    for (left_mid, right_side) in ch0.iter_mut().zip(ch1.iter_mut()) {
        let side = *right_side;
        let mid = left_mid.wrapping_shl(1) | (side & 1);
        *left_mid = mid.wrapping_add(side) >> 1;
        *right_side = mid.wrapping_sub(side) >> 1;
    }
}

fn decode_subframe(
    bits: &mut impl BitSource,
    block_size: usize,
    mut bps: u16,
    out: &mut [i64],
) -> Result<(), ImportError> {
    let header = bits.read_bits(8)? as u8;
    if (header & 0x80) != 0 {
        return Err(ImportError::Invalid("invalid FLAC subframe padding bit"));
    }
    let subframe_type = (header >> 1) & 0x3F;
    let has_wasted = (header & 0x01) != 0;
    let wasted = if has_wasted {
        let k = bits.read_unary()? + 1;
        if k >= u32::from(bps) {
            return Err(ImportError::Invalid("FLAC wasted bits exceed sample width"));
        }
        bps -= k as u16;
        k
    } else {
        0
    };

    match subframe_type {
        0 => {
            // CONSTANT
            let value = bits.read_signed_bits(u32::from(bps))?;
            out[..block_size].fill(value);
        }
        1 => {
            // VERBATIM
            for sample in &mut out[..block_size] {
                *sample = bits.read_signed_bits(u32::from(bps))?;
            }
        }
        8..=12 => {
            // FIXED predictor, order 0..=4
            let order = usize::from(subframe_type - 8);
            if order > block_size {
                return Err(ImportError::Invalid("FLAC fixed order exceeds block size"));
            }
            for sample in &mut out[..order] {
                *sample = bits.read_signed_bits(u32::from(bps))?;
            }
            decode_residual(bits, block_size, order, out)?;
            restore_fixed(order, out);
        }
        32..=63 => {
            // LPC predictor, order 1..=32
            let order = usize::from(subframe_type - 31);
            if order > block_size || order > MAX_SUBFRAME_ORDER {
                return Err(ImportError::Invalid("FLAC LPC order exceeds block size"));
            }
            for sample in &mut out[..order] {
                *sample = bits.read_signed_bits(u32::from(bps))?;
            }
            let precision_raw = bits.read_bits(4)? as u32;
            if precision_raw == 15 {
                return Err(ImportError::Invalid("invalid FLAC LPC precision"));
            }
            let precision = precision_raw + 1;
            let shift = bits.read_signed_bits(5)?;
            if shift < 0 {
                return Err(ImportError::Invalid("negative FLAC LPC shift"));
            }
            let mut coeffs = [0_i64; MAX_SUBFRAME_ORDER];
            for coeff in &mut coeffs[..order] {
                *coeff = bits.read_signed_bits(precision)?;
            }
            decode_residual(bits, block_size, order, out)?;
            restore_lpc(order, &coeffs[..order], shift as u32, out);
        }
        _ => return Err(ImportError::Invalid("reserved FLAC subframe type")),
    }

    // Constant and verbatim values already came from signed bps-bit reads.
    // Check predictors before restoring wasted bits can discard high bits.
    if subframe_type > 1 {
        check_sample_width(&out[..block_size], bps)?;
    }
    if wasted > 0 {
        for sample in &mut out[..block_size] {
            *sample <<= wasted;
        }
    }
    Ok(())
}

fn check_sample_width(samples: &[i64], bps: u16) -> Result<(), ImportError> {
    let bound = 1_i64 << (bps - 1);
    if samples.iter().any(|s| !(-bound..bound).contains(s)) {
        return Err(ImportError::Invalid(
            "FLAC sample exceeds declared bit depth",
        ));
    }
    Ok(())
}

fn decode_residual(
    bits: &mut impl BitSource,
    block_size: usize,
    predictor_order: usize,
    out: &mut [i64],
) -> Result<(), ImportError> {
    let method = bits.read_bits(2)?;
    let (param_bits, escape_code) = match method {
        0 => (4_u32, 15_u32),
        1 => (5_u32, 31_u32),
        _ => return Err(ImportError::Invalid("reserved FLAC residual coding method")),
    };
    let partition_order = bits.read_bits(4)? as u32;
    let partitions = 1_usize << partition_order;
    if !block_size.is_multiple_of(partitions) {
        return Err(ImportError::Invalid(
            "FLAC block size not divisible by partition count",
        ));
    }
    let partition_samples = block_size / partitions;
    if partition_samples < predictor_order {
        return Err(ImportError::Invalid(
            "FLAC partition smaller than predictor order",
        ));
    }

    let mut idx = predictor_order;
    for part in 0..partitions {
        let count = if part == 0 {
            partition_samples - predictor_order
        } else {
            partition_samples
        };
        let param = bits.read_bits(param_bits)? as u32;
        if param == escape_code {
            let raw_bits = bits.read_bits(5)? as u32;
            if raw_bits == 0 {
                out[idx..idx + count].fill(0);
            } else {
                for slot in &mut out[idx..idx + count] {
                    *slot = bits.read_signed_bits(raw_bits)?;
                }
            }
            idx += count;
        } else {
            bits.decode_rice_samples(param, &mut out[idx..idx + count])?;
            idx += count;
        }
    }
    Ok(())
}

pub(super) fn restore_fixed(order: usize, out: &mut [i64]) {
    match order {
        0 => {}
        1 => {
            if out.len() <= 1 {
                return;
            }
            let mut prev = out[0];
            for slot in &mut out[1..] {
                prev = slot.wrapping_add(prev);
                *slot = prev;
            }
        }
        2 => {
            if out.len() <= 2 {
                return;
            }
            let mut p2 = out[0];
            let mut p1 = out[1];
            for slot in &mut out[2..] {
                let pred = 2_i64.wrapping_mul(p1).wrapping_sub(p2);
                let cur = slot.wrapping_add(pred);
                *slot = cur;
                p2 = p1;
                p1 = cur;
            }
        }
        3 => {
            if out.len() <= 3 {
                return;
            }
            let mut p3 = out[0];
            let mut p2 = out[1];
            let mut p1 = out[2];
            for slot in &mut out[3..] {
                let pred = 3_i64
                    .wrapping_mul(p1)
                    .wrapping_sub(3_i64.wrapping_mul(p2))
                    .wrapping_add(p3);
                let cur = slot.wrapping_add(pred);
                *slot = cur;
                p3 = p2;
                p2 = p1;
                p1 = cur;
            }
        }
        4 => {
            if out.len() <= 4 {
                return;
            }
            let mut p4 = out[0];
            let mut p3 = out[1];
            let mut p2 = out[2];
            let mut p1 = out[3];
            for slot in &mut out[4..] {
                let pred = 4_i64
                    .wrapping_mul(p1)
                    .wrapping_sub(6_i64.wrapping_mul(p2))
                    .wrapping_add(4_i64.wrapping_mul(p3))
                    .wrapping_sub(p4);
                let cur = slot.wrapping_add(pred);
                *slot = cur;
                p4 = p3;
                p3 = p2;
                p2 = p1;
                p1 = cur;
            }
        }
        _ => {}
    }
}

fn restore_lpc_const<const ORDER: usize>(coeffs: &[i64], shift: u32, out: &mut [i64]) {
    let mut rev = [0_i64; ORDER];
    for k in 0..ORDER {
        rev[k] = coeffs[ORDER - 1 - k];
    }
    for i in ORDER..out.len() {
        let window = &out[i - ORDER..i];
        let mut s0 = 0_i64;
        let mut s1 = 0_i64;
        let mut k = 0;
        while k + 1 < ORDER {
            s0 = s0.wrapping_add(rev[k].wrapping_mul(window[k]));
            s1 = s1.wrapping_add(rev[k + 1].wrapping_mul(window[k + 1]));
            k += 2;
        }
        let mut sum = s0.wrapping_add(s1);
        if k < ORDER {
            sum = sum.wrapping_add(rev[k].wrapping_mul(window[k]));
        }
        out[i] = out[i].wrapping_add(sum >> shift);
    }
}

pub(super) fn restore_lpc(order: usize, coeffs: &[i64], shift: u32, out: &mut [i64]) {
    if order == 0 || order > out.len() || order > MAX_SUBFRAME_ORDER {
        return;
    }
    match order {
        1 => restore_lpc_const::<1>(coeffs, shift, out),
        2 => restore_lpc_const::<2>(coeffs, shift, out),
        3 => restore_lpc_const::<3>(coeffs, shift, out),
        4 => restore_lpc_const::<4>(coeffs, shift, out),
        5 => restore_lpc_const::<5>(coeffs, shift, out),
        6 => restore_lpc_const::<6>(coeffs, shift, out),
        7 => restore_lpc_const::<7>(coeffs, shift, out),
        8 => restore_lpc_const::<8>(coeffs, shift, out),
        9 => restore_lpc_const::<9>(coeffs, shift, out),
        10 => restore_lpc_const::<10>(coeffs, shift, out),
        11 => restore_lpc_const::<11>(coeffs, shift, out),
        12 => restore_lpc_const::<12>(coeffs, shift, out),
        _ => {
            // Reverse coefficients so each dot product walks forward over a contiguous
            // slice `out[i - order..i]`. Wrapping two's-complement addition is
            // associative and commutative, so the sum is bit-for-bit identical.
            let mut rev = [0_i64; MAX_SUBFRAME_ORDER];
            for (dst, &src) in rev[..order].iter_mut().zip(coeffs[..order].iter().rev()) {
                *dst = src;
            }
            let rev_coeffs = &rev[..order];
            for i in order..out.len() {
                let window = &out[i - order..i];
                let mut sum = 0_i64;
                for (&c, &s) in rev_coeffs.iter().zip(window) {
                    sum = sum.wrapping_add(c.wrapping_mul(s));
                }
                out[i] = out[i].wrapping_add(sum >> shift);
            }
        }
    }
}
