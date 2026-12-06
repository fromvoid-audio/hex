//! WAV sample-decoding lookup tables and PCM/float/A-law/mu-law chunk decoders.

use super::Format;
use crate::ImportError;
use hex_pcm::Audio;
use std::sync::atomic::AtomicBool;

const INV_I8_SCALE: f32 = 1.0 / 128.0;
const INV_I16_SCALE: f32 = 1.0 / 32_768.0;
const INV_I24_SCALE: f32 = 1.0 / 8_388_608.0;
const INV_I32_SCALE: f32 = 1.0 / 2_147_483_648.0;

const fn build_alaw_lut() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    let mut raw = 0_usize;
    while raw < 256 {
        let code = (raw as u8) ^ 0x55;
        let exponent = (code >> 4) & 7;
        let mut magnitude = ((code & 15) as i32) << 4;
        magnitude += if exponent == 0 { 8 } else { 0x108 };
        if exponent > 1 {
            magnitude <<= exponent - 1;
        }
        let signed = if code & 0x80 != 0 {
            magnitude
        } else {
            -magnitude
        };
        table[raw] = (signed as f32) * INV_I16_SCALE;
        raw += 1;
    }
    table
}

const fn build_ulaw_lut() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    let mut raw = 0_usize;
    while raw < 256 {
        let code = !(raw as u8);
        let magnitude = ((((code & 15) as i32) << 3) + 132) << ((code >> 4) & 7);
        let signed = if code & 0x80 != 0 {
            132 - magnitude
        } else {
            magnitude - 132
        };
        table[raw] = (signed as f32) * INV_I16_SCALE;
        raw += 1;
    }
    table
}

pub(crate) const ALAW_LUT: [f32; 256] = build_alaw_lut();
pub(crate) const ULAW_LUT: [f32; 256] = build_ulaw_lut();

pub(crate) fn decode_samples(
    data: &[u8],
    format: Format,
    frame_count: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    crate::media::decode_fixed_frames(
        data,
        format.sample_rate,
        format.block_align,
        frame_count,
        cancel,
        |chunk, out| decode_chunk_into(chunk, format, out),
    )
}

#[inline(always)]
fn sign_extend_24_le(b0: u8, b1: u8, b2: u8) -> i32 {
    let raw = i32::from(b0) | (i32::from(b1) << 8) | (i32::from(b2) << 16);
    (raw << 8) >> 8
}

#[inline(always)]
pub(crate) fn f32_non_finite_carry(bits: u32) -> u32 {
    (bits & 0x7f80_0000).wrapping_add(0x0080_0000)
}

#[inline]
pub(crate) fn decode_pcm24_le_stereo(bytes: &[u8], out: &mut [[f32; 2]]) {
    for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(3)) {
        *dst = sign_extend_24_le(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
    }
}

/// Decodes a chunk of complete WAV frames into `out`, dispatching once on
/// `(encoding, bits_per_sample, channels)` for fixed-stride conversion.
pub(crate) fn decode_chunk_into(
    bytes: &[u8],
    format: Format,
    out: &mut [[f32; 2]],
) -> Result<(), ImportError> {
    if bytes.len() != out.len().saturating_mul(format.block_align) {
        return Err(ImportError::Invalid("decoded batch byte count mismatch"));
    }
    match (format.encoding, format.bits_per_sample, format.channels) {
        (1, 16, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(2)) {
                *dst = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
            }
        }
        (1, 16, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(2)) {
                let s = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
                *dst = [s, s];
            }
        }
        (1, 24, 2) => decode_pcm24_le_stereo(bytes, out),
        (1, 24, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(3)) {
                let s = sign_extend_24_le(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
                *dst = [s, s];
            }
        }
        (1, 32, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(4)) {
                *dst = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
            }
        }
        (1, 32, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let s = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
                *dst = [s, s];
            }
        }
        (3, 32, 2) => {
            let mut acc = [0_u32; 16];
            let samples = out.as_flattened_mut();
            let mut dst_chunks = samples.chunks_exact_mut(16);
            let mut src_chunks = bytes.chunks_exact(64);
            for (dst, raw) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
                for i in 0..16 {
                    let o = i * 4;
                    let bits = u32::from_le_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                    acc[i] |= f32_non_finite_carry(bits);
                    dst[i] = f32::from_bits(bits);
                }
            }
            let mut non_finite = 0_u32;
            for lane in acc {
                non_finite |= lane;
            }
            for (dst, raw) in dst_chunks
                .into_remainder()
                .iter_mut()
                .zip(src_chunks.remainder().chunks_exact(4))
            {
                let bits = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= f32_non_finite_carry(bits);
                *dst = f32::from_bits(bits);
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (3, 32, 1) => {
            let mut non_finite = 0_u32;
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let bits = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= f32_non_finite_carry(bits);
                let s = f32::from_bits(bits);
                *dst = [s, s];
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (3, 64, 2) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(16)) {
                let l = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                let r = f64::from_le_bytes([
                    raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
                ]) as f32;
                if !l.is_finite() || !r.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [l, r];
            }
        }
        (3, 64, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(8)) {
                let s = f64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                if !s.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [s, s];
            }
        }
        (1, 8, 2) => {
            for (dst, &b) in out.as_flattened_mut().iter_mut().zip(bytes.iter()) {
                *dst = (f32::from(b) - 128.0) * INV_I8_SCALE;
            }
        }
        (1, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = (f32::from(b) - 128.0) * INV_I8_SCALE;
                *dst = [s, s];
            }
        }
        (6, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [ALAW_LUT[usize::from(raw[0])], ALAW_LUT[usize::from(raw[1])]];
                dst[1] = [ALAW_LUT[usize::from(raw[2])], ALAW_LUT[usize::from(raw[3])]];
                dst[2] = [ALAW_LUT[usize::from(raw[4])], ALAW_LUT[usize::from(raw[5])]];
                dst[3] = [ALAW_LUT[usize::from(raw[6])], ALAW_LUT[usize::from(raw[7])]];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [ALAW_LUT[usize::from(raw[0])], ALAW_LUT[usize::from(raw[1])]];
            }
        }
        (6, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = ALAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        (7, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [ULAW_LUT[usize::from(raw[0])], ULAW_LUT[usize::from(raw[1])]];
                dst[1] = [ULAW_LUT[usize::from(raw[2])], ULAW_LUT[usize::from(raw[3])]];
                dst[2] = [ULAW_LUT[usize::from(raw[4])], ULAW_LUT[usize::from(raw[5])]];
                dst[3] = [ULAW_LUT[usize::from(raw[6])], ULAW_LUT[usize::from(raw[7])]];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [ULAW_LUT[usize::from(raw[0])], ULAW_LUT[usize::from(raw[1])]];
            }
        }
        (7, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = ULAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        _ => {
            return Err(ImportError::Invalid(
                "sample encoding or bit depth is unsupported",
            ));
        }
    }
    Ok(())
}

pub(crate) fn decode_frame(frame: &[u8], format: Format) -> Result<[f32; 2], ImportError> {
    let mut out = [[0.0_f32; 2]; 1];
    decode_chunk_into(frame, format, &mut out)?;
    Ok(out[0])
}
