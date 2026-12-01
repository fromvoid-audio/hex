//! Stereo WAV and FLAC sample formats and per-sample encoding shared by every writer.
//!
//! - [`ExportFormat::Pcm16`]: 16-bit PCM WAV (tag 1, block align 4) with the
//!   deterministic TPDF dither of the private `dither` module.
//! - [`ExportFormat::Pcm24`]: packed 24-bit PCM WAV (tag 1, block align 6). Samples
//!   are scaled to `±8_388_607` in `f64` and rounded to nearest without dither.
//!   Decision (#4572): the render is `f32`, whose 24-bit mantissa already sets
//!   its own noise floor near the 24-bit LSB (about -144 dBFS), so TPDF at that
//!   level would add noise without decorrelating anything audible. Rounding keeps
//!   exact digital silence at zero and every sample within half an LSB.
//! - [`ExportFormat::Float32`]: IEEE float WAV (tag 3) with the 18-byte `fmt ` and
//!   `fact` chunks; samples are written bit-exactly and overs are preserved.
//! - [`ExportFormat::Flac16`]: 16-bit lossless FLAC using the exact same
//!   deterministic TPDF dither (and digital-silence preservation) as `Pcm16`.
//! - [`ExportFormat::Flac24`]: 24-bit lossless FLAC using the exact same
//!   symmetric rounding (and digital-silence preservation) as `Pcm24`.
//!
//! Integer formats clamp samples beyond full scale and count each clamped
//! channel sample; float output never clips.

use crate::dither::Pcm16Quantiser;
use crate::{ExportError, FLOAT32_WAV_HEADER_BYTES, PCM16_WAV_HEADER_BYTES};
use hex_engine::Frame;

/// Full-scale PCM24 magnitude used by the symmetric quantiser.
const PCM24_FULL_SCALE: f64 = 8_388_607.0;
/// Largest stereo WAV frame in any format (float32), in bytes.
pub(crate) const MAX_FRAME_BYTES: usize = 8;
/// Byte length of the FLAC `fLaC` marker plus 34-byte `STREAMINFO` block.
pub const FLAC_HEADER_BYTES: u64 = 42;

/// Sample and container format of an exported stereo file. The default is
/// dithered PCM16 WAV, matching every export written before formats were selectable.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ExportFormat {
    /// 16-bit PCM WAV with deterministic TPDF dither.
    #[default]
    Pcm16,
    /// Packed 24-bit PCM WAV, rounded without dither.
    Pcm24,
    /// 32-bit IEEE float WAV; overs are preserved and never counted as clipped.
    Float32,
    /// 16-bit lossless FLAC with deterministic TPDF dither.
    Flac16,
    /// 24-bit lossless FLAC, rounded without dither.
    Flac24,
}

impl ExportFormat {
    /// Every selectable format, in presentation order.
    pub const ALL: [Self; 5] = [
        Self::Pcm16,
        Self::Pcm24,
        Self::Float32,
        Self::Flac16,
        Self::Flac24,
    ];

    /// Whether this format writes a FLAC container instead of RIFF WAV.
    pub const fn is_flac(self) -> bool {
        matches!(self, Self::Flac16 | Self::Flac24)
    }

    /// Canonical lowercase file extension without leading dot.
    pub const fn extension(self) -> &'static str {
        if self.is_flac() { "flac" } else { "wav" }
    }

    /// Bits per channel sample.
    pub const fn bits_per_sample(self) -> u16 {
        match self {
            Self::Pcm16 | Self::Flac16 => 16,
            Self::Pcm24 | Self::Flac24 => 24,
            Self::Float32 => 32,
        }
    }

    /// Uncompressed bytes per channel sample.
    pub const fn sample_bytes(self) -> u32 {
        match self {
            Self::Pcm16 | Self::Flac16 => 2,
            Self::Pcm24 | Self::Flac24 => 3,
            Self::Float32 => 4,
        }
    }

    /// Uncompressed bytes per stereo frame (the WAV block align).
    pub const fn frame_bytes(self) -> u32 {
        self.sample_bytes() * 2
    }

    /// Byte length of the leading container header before audio data.
    pub const fn header_bytes(self) -> u64 {
        match self {
            Self::Pcm16 | Self::Pcm24 => PCM16_WAV_HEADER_BYTES,
            Self::Float32 => FLOAT32_WAV_HEADER_BYTES,
            Self::Flac16 | Self::Flac24 => FLAC_HEADER_BYTES,
        }
    }

    /// Bytes counted by the RIFF size field before the sample data (WAV only).
    pub(crate) const fn riff_overhead(self) -> u32 {
        self.header_bytes() as u32 - 8
    }

    /// WAV `fmt ` format tag: 1 for integer PCM, 3 for IEEE float.
    pub(crate) const fn format_tag(self) -> u16 {
        match self {
            Self::Pcm16 | Self::Pcm24 | Self::Flac16 | Self::Flac24 => 1,
            Self::Float32 => 3,
        }
    }

    /// Whether quantisation clamps overs (and so reports clipped samples).
    pub const fn is_integer(self) -> bool {
        !matches!(self, Self::Float32)
    }
}

/// Branchless exponent-carry finiteness, nonzero, all-nonzero, and in-range
/// (`|sample| <= 1.0`) scan over stereo frames.
///
/// For any IEEE-754 `f32`, `(bits & 0x7f80_0000).wrapping_add(0x0080_0000) & 0x8000_0000`
/// is nonzero iff all 8 exponent bits are set (`NaN` or `±Inf`), independent of
/// CPU FTZ/DAZ mode. Returns `(all_finite, any_nonzero, all_nonzero, no_overs)`.
#[inline]
fn scan_frames_flags(frames: &[Frame]) -> (bool, bool, bool, bool) {
    const EXP_MASK: u32 = 0x7f80_0000;
    const EXP_LSB: u32 = 0x0080_0000;
    const SIGN_BIT: u32 = 0x8000_0000;
    const MAG_MASK: u32 = 0x7fff_ffff;
    const ONE_BITS: u32 = 0x3f80_0000;
    let samples = frames.as_flattened();
    let (chunks, rem) = samples.as_chunks::<16>();
    let mut bad = [0_u32; 16];
    let mut nz = [0_u32; 16];
    let mut has_zero = [0_u32; 16];
    let mut has_over = [0_u32; 16];
    for chunk in chunks {
        for i in 0..16 {
            let bits = chunk[i].to_bits();
            let mag = bits & MAG_MASK;
            bad[i] |= (bits & EXP_MASK).wrapping_add(EXP_LSB);
            nz[i] |= mag;
            has_zero[i] |= u32::from(mag == 0);
            has_over[i] |= u32::from(mag > ONE_BITS);
        }
    }
    let mut bad_acc = 0_u32;
    let mut nz_acc = 0_u32;
    let mut zero_acc = 0_u32;
    let mut over_acc = 0_u32;
    for i in 0..16 {
        bad_acc |= bad[i];
        nz_acc |= nz[i];
        zero_acc |= has_zero[i];
        over_acc |= has_over[i];
    }
    for &sample in rem {
        let bits = sample.to_bits();
        let mag = bits & MAG_MASK;
        bad_acc |= (bits & EXP_MASK).wrapping_add(EXP_LSB);
        nz_acc |= mag;
        zero_acc |= u32::from(mag == 0);
        over_acc |= u32::from(mag > ONE_BITS);
    }
    (
        (bad_acc & SIGN_BIT) == 0,
        nz_acc != 0,
        zero_acc == 0,
        over_acc == 0,
    )
}

#[inline(always)]
fn fill_tpdf_offsets_array<const N: usize>(dither: Pcm16Quantiser, mut pos: u64) -> [f32; N] {
    let mut dst = [0.0_f32; N];
    let (chunks, rem) = dst.as_chunks_mut::<4>();
    for chunk in chunks {
        let p0 = pos;
        let p1 = pos.wrapping_add(1);
        let p2 = pos.wrapping_add(2);
        let p3 = pos.wrapping_add(3);
        pos = pos.wrapping_add(4);
        chunk[0] = dither.tpdf_offset(p0);
        chunk[1] = dither.tpdf_offset(p1);
        chunk[2] = dither.tpdf_offset(p2);
        chunk[3] = dither.tpdf_offset(p3);
    }
    for slot in rem {
        *slot = dither.tpdf_offset(pos);
        pos = pos.wrapping_add(1);
    }
    dst
}

#[inline(never)]
fn fill_tpdf_offsets_slice(dither: Pcm16Quantiser, mut pos: u64, dst: &mut [f32]) {
    let (chunks, rem) = dst.as_chunks_mut::<4>();
    for chunk in chunks {
        let p0 = pos;
        let p1 = pos.wrapping_add(1);
        let p2 = pos.wrapping_add(2);
        let p3 = pos.wrapping_add(3);
        pos = pos.wrapping_add(4);
        chunk[0] = dither.tpdf_offset(p0);
        chunk[1] = dither.tpdf_offset(p1);
        chunk[2] = dither.tpdf_offset(p2);
        chunk[3] = dither.tpdf_offset(p3);
    }
    for slot in rem {
        *slot = dither.tpdf_offset(pos);
        pos = pos.wrapping_add(1);
    }
}

// Inputs are pre-validated finite by `scan_frames_flags`; `.min().max()` maps
// directly to branchless NEON `fminnm.4s`/`fmaxnm.4s`.
#[allow(clippy::manual_clamp)]
#[inline(never)]
fn quantise_pcm16_nonzero_in_range(samples: &[f32], offsets: &[f32], out: &mut [u8]) {
    let n = samples.len().min(offsets.len()).min(out.len() / 2);
    let samples = &samples[..n];
    let offsets = &offsets[..n];
    let (out_chunks, _) = out[..n * 2].as_chunks_mut::<2>();
    for ((&sample, &dither), dst) in samples.iter().zip(offsets).zip(out_chunks) {
        let scaled = sample * 32_767.0 + dither;
        let rounded = scaled.round().min(32_767.0).max(-32_767.0);
        let q = (rounded as i32) as i16;
        *dst = q.to_le_bytes();
    }
}

#[allow(clippy::manual_clamp)]
#[inline(never)]
fn quantise_pcm16_nonzero_chunk(samples: &[f32], offsets: &[f32], out: &mut [u8]) -> u64 {
    let n = samples.len().min(offsets.len()).min(out.len() / 2);
    let samples = &samples[..n];
    let offsets = &offsets[..n];
    let (out_chunks, _) = out[..n * 2].as_chunks_mut::<2>();
    let mut clipped = 0_u64;
    for ((&sample, &dither), dst) in samples.iter().zip(offsets).zip(out_chunks) {
        let over = sample.abs() > 1.0;
        let clamped = sample.min(1.0).max(-1.0);
        let scaled = clamped * 32_767.0 + dither;
        let rounded = scaled.round().min(32_767.0).max(-32_767.0);
        let q = (rounded as i32) as i16;
        clipped += u64::from(over);
        *dst = q.to_le_bytes();
    }
    clipped
}

#[inline(never)]
fn encode_pcm16_wav_block(
    dither: Pcm16Quantiser,
    frames: &[Frame],
    start: u64,
    out: &mut [u8],
    any_nonzero: bool,
    all_nonzero: bool,
    no_overs: bool,
) -> u64 {
    let n = frames.len().min(out.len() / 4);
    let frames = &frames[..n];
    let out = &mut out[..n * 4];
    if !any_nonzero {
        out.fill(0);
        return 0;
    }
    if all_nonzero {
        const CHUNK_SAMPLES: usize = 64;
        let samples = frames.as_flattened();
        let (s_chunks, s_rem) = samples.as_chunks::<CHUNK_SAMPLES>();
        let (o_chunks, o_rem) = out.as_chunks_mut::<{ CHUNK_SAMPLES * 2 }>();
        let mut clipped = 0_u64;
        let mut pos = start.wrapping_mul(2);
        if no_overs {
            for (s_chunk, o_chunk) in s_chunks.iter().zip(o_chunks.iter_mut()) {
                let offsets = fill_tpdf_offsets_array::<CHUNK_SAMPLES>(dither, pos);
                quantise_pcm16_nonzero_in_range(s_chunk, &offsets, o_chunk);
                pos = pos.wrapping_add(CHUNK_SAMPLES as u64);
            }
            if !s_rem.is_empty() {
                let mut offsets = [0.0_f32; CHUNK_SAMPLES];
                fill_tpdf_offsets_slice(dither, pos, &mut offsets[..s_rem.len()]);
                quantise_pcm16_nonzero_in_range(s_rem, &offsets[..s_rem.len()], o_rem);
            }
            return 0;
        }
        for (s_chunk, o_chunk) in s_chunks.iter().zip(o_chunks.iter_mut()) {
            let offsets = fill_tpdf_offsets_array::<CHUNK_SAMPLES>(dither, pos);
            clipped += quantise_pcm16_nonzero_chunk(s_chunk, &offsets, o_chunk);
            pos = pos.wrapping_add(CHUNK_SAMPLES as u64);
        }
        if !s_rem.is_empty() {
            let mut offsets = [0.0_f32; CHUNK_SAMPLES];
            fill_tpdf_offsets_slice(dither, pos, &mut offsets[..s_rem.len()]);
            clipped += quantise_pcm16_nonzero_chunk(s_rem, &offsets[..s_rem.len()], o_rem);
        }
        return clipped;
    }
    let (chunks, _) = out.as_chunks_mut::<4>();
    let mut clipped = 0_u64;
    let mut pos = start.wrapping_mul(2);
    for (&[left, right], dst) in frames.iter().zip(chunks) {
        let (ql, ol) = if left == 0.0 {
            (0_i16, false)
        } else {
            Pcm16Quantiser::quantise_finite_with_offset(left, dither.tpdf_offset(pos))
        };
        let (qr, or) = if right == 0.0 {
            (0_i16, false)
        } else {
            Pcm16Quantiser::quantise_finite_with_offset(
                right,
                dither.tpdf_offset(pos.wrapping_add(1)),
            )
        };
        pos = pos.wrapping_add(2);
        clipped += u64::from(ol) + u64::from(or);
        let packed = u32::from(ql as u16) | (u32::from(qr as u16) << 16);
        *dst = packed.to_le_bytes();
    }
    clipped
}

#[inline(never)]
fn encode_pcm24_wav_block(frames: &[Frame], out: &mut [u8]) -> u64 {
    let mut clipped = 0_u64;
    let (chunks, _) = out.as_chunks_mut::<6>();
    for (&[left, right], dst) in frames.iter().zip(chunks) {
        let (ql, ol) = quantise_pcm24(left);
        let (qr, or) = quantise_pcm24(right);
        clipped += u64::from(ol) + u64::from(or);
        let l = ql.to_le_bytes();
        let r = qr.to_le_bytes();
        *dst = [l[0], l[1], l[2], r[0], r[1], r[2]];
    }
    clipped
}

#[inline(never)]
fn encode_float32_wav_block(frames: &[Frame], out: &mut [u8]) {
    let (chunks, _) = out.as_chunks_mut::<8>();
    for (&[left, right], dst) in frames.iter().zip(chunks) {
        let l = left.to_le_bytes();
        let r = right.to_le_bytes();
        *dst = [l[0], l[1], l[2], l[3], r[0], r[1], r[2], r[3]];
    }
}

/// Encode a block of stereo frames into packed WAV bytes (`out.len() == frames.len() * format.frame_bytes()`),
/// returning the clipped channel-sample count or `ExportError::Invalid` on any non-finite sample.
/// Format dispatch is hoisted outside the inner frame loop for fixed-width chunk encoding.
pub(crate) fn encode_wav_block(
    format: ExportFormat,
    dither: Pcm16Quantiser,
    frames: &[Frame],
    start: u64,
    out: &mut [u8],
) -> Result<u64, ExportError> {
    let (all_finite, any_nonzero, all_nonzero, no_overs) = scan_frames_flags(frames);
    if !all_finite {
        return Err(ExportError::Invalid("render produced a non-finite sample"));
    }
    match format {
        ExportFormat::Float32 => {
            encode_float32_wav_block(frames, out);
            Ok(0)
        }
        ExportFormat::Pcm16 | ExportFormat::Flac16 => Ok(encode_pcm16_wav_block(
            dither,
            frames,
            start,
            out,
            any_nonzero,
            all_nonzero,
            no_overs,
        )),
        ExportFormat::Pcm24 | ExportFormat::Flac24 => Ok(encode_pcm24_wav_block(frames, out)),
    }
}

/// Quantise a block of stereo frames to signed `i32` integer PCM for streaming FLAC,
/// returning the clipped channel-sample count or `ExportError::Invalid` on any non-finite sample.
pub(crate) fn quantise_integer_block(
    format: ExportFormat,
    dither: Pcm16Quantiser,
    frames: &[Frame],
    start: u64,
    out: &mut [[i32; 2]],
) -> Result<u64, ExportError> {
    let (all_finite, any_nonzero, _, _) = scan_frames_flags(frames);
    if !all_finite {
        return Err(ExportError::Invalid("render produced a non-finite sample"));
    }
    match format {
        ExportFormat::Pcm16 | ExportFormat::Flac16 => {
            if !any_nonzero {
                let n = frames.len().min(out.len());
                out[..n].fill([0, 0]);
                return Ok(0);
            }
            let mut clipped = 0_u64;
            let mut pos = start.wrapping_mul(2);
            for (&[left, right], dst) in frames.iter().zip(out) {
                let d0 = dither.tpdf_offset(pos);
                let d1 = dither.tpdf_offset(pos.wrapping_add(1));
                pos = pos.wrapping_add(2);
                let (ql, ol) = Pcm16Quantiser::quantise_finite_with_offset(left, d0);
                let (qr, or) = Pcm16Quantiser::quantise_finite_with_offset(right, d1);
                clipped += u64::from(ol) + u64::from(or);
                *dst = [i32::from(ql), i32::from(qr)];
            }
            Ok(clipped)
        }
        ExportFormat::Pcm24 | ExportFormat::Flac24 => {
            let mut clipped = 0_u64;
            for (&[left, right], dst) in frames.iter().zip(out) {
                let (ql, ol) = quantise_pcm24(left);
                let (qr, or) = quantise_pcm24(right);
                clipped += u64::from(ol) + u64::from(or);
                *dst = [ql, qr];
            }
            Ok(clipped)
        }
        ExportFormat::Float32 => {
            out.fill([0, 0]);
            Ok(0)
        }
    }
}

/// Quantise one finite sample to signed integer PCM (`i32`) for any integer
/// format (`Pcm16`, `Pcm24`, `Flac16`, `Flac24`), returning `(sample, clipped)`.
/// `frame` is the absolute timeline frame that anchors 16-bit TPDF dither.
#[cfg(test)]
pub(crate) fn quantise_integer_sample(
    format: ExportFormat,
    dither: Pcm16Quantiser,
    sample: f32,
    frame: u64,
    channel: usize,
) -> (i32, bool) {
    match format {
        ExportFormat::Pcm16 | ExportFormat::Flac16 => {
            let (pcm, over) = dither.quantise(sample, frame, channel);
            (i32::from(pcm), over)
        }
        ExportFormat::Pcm24 | ExportFormat::Flac24 => quantise_pcm24(sample),
        ExportFormat::Float32 => (0, false),
    }
}

/// Encode one finite WAV sample into `out` (exactly [`ExportFormat::sample_bytes`]
/// long), returning whether an integer format clamped an over. `frame` is the
/// absolute timeline frame that anchors PCM16 dither.
#[cfg(test)]
pub(crate) fn encode_sample(
    format: ExportFormat,
    dither: Pcm16Quantiser,
    sample: f32,
    frame: u64,
    channel: usize,
    out: &mut [u8],
) -> bool {
    match format {
        ExportFormat::Pcm16 | ExportFormat::Flac16 => {
            let (pcm, over) = dither.quantise(sample, frame, channel);
            out.copy_from_slice(&pcm.to_le_bytes());
            over
        }
        ExportFormat::Pcm24 | ExportFormat::Flac24 => {
            let (pcm, over) = quantise_pcm24(sample);
            out.copy_from_slice(&pcm.to_le_bytes()[..3]);
            over
        }
        ExportFormat::Float32 => {
            out.copy_from_slice(&sample.to_le_bytes());
            false
        }
    }
}

/// Round one finite sample to symmetric 24-bit PCM, reporting a clamped over.
#[inline]
fn quantise_pcm24(sample: f32) -> (i32, bool) {
    let over = sample.abs() > 1.0;
    let scaled = (f64::from(sample.clamp(-1.0, 1.0)) * PCM24_FULL_SCALE).round();
    (scaled as i32, over)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(format: ExportFormat, sample: f32) -> (Vec<u8>, bool) {
        let mut out = vec![0; format.sample_bytes() as usize];
        let over = encode_sample(format, Pcm16Quantiser::main(), sample, 7, 1, &mut out);
        (out, over)
    }

    fn pcm24(bytes: &[u8]) -> i32 {
        i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8
    }

    #[test]
    fn pcm24_rounds_within_half_an_lsb_and_keeps_silence_exact() {
        assert_eq!(encode(ExportFormat::Pcm24, 0.0), (vec![0, 0, 0], false));
        assert_eq!(
            quantise_integer_sample(ExportFormat::Flac24, Pcm16Quantiser::main(), 0.0, 7, 1),
            (0, false)
        );
        assert_eq!(
            quantise_integer_sample(ExportFormat::Flac16, Pcm16Quantiser::main(), 0.0, 7, 1),
            (0, false)
        );
        for sample in [1e-7_f32, -0.25, 0.123_456_79, -0.999_999, 0.5] {
            let (bytes, over) = encode(ExportFormat::Pcm24, sample);
            let error = f64::from(pcm24(&bytes)) - f64::from(sample) * PCM24_FULL_SCALE;
            assert!(error.abs() <= 0.5, "{sample}: {error}");
            assert!(!over);
        }
        // One LSB survives rather than flushing to zero.
        let (bytes, _) = encode(ExportFormat::Pcm24, 1.0 / 8_388_607.0);
        assert_eq!(pcm24(&bytes), 1);
    }

    #[test]
    fn integer_formats_clamp_and_count_overs_but_float_keeps_them() {
        for format in [
            ExportFormat::Pcm16,
            ExportFormat::Pcm24,
            ExportFormat::Flac16,
            ExportFormat::Flac24,
        ] {
            let (high, over) = encode(format, 1.5);
            assert!(over, "{format:?}");
            let (low, under) = encode(format, -1.5);
            assert!(under, "{format:?}");
            assert!(!encode(format, 1.0).1, "full scale is not an over");
            if matches!(format, ExportFormat::Pcm24 | ExportFormat::Flac24) {
                assert_eq!((pcm24(&high), pcm24(&low)), (8_388_607, -8_388_607));
            } else {
                let value = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]);
                assert_eq!((value(&high), value(&low)), (32_767, -32_767));
            }
        }
        assert_eq!(
            encode(ExportFormat::Float32, 1.5),
            (1.5_f32.to_le_bytes().to_vec(), false)
        );
        assert!(!ExportFormat::Float32.is_integer());
    }

    #[test]
    fn frame_layout_and_default_match_the_container_contract() {
        assert_eq!(ExportFormat::default(), ExportFormat::Pcm16);
        let layout: Vec<_> = ExportFormat::ALL
            .iter()
            .map(|format| {
                (
                    format.frame_bytes(),
                    format.header_bytes(),
                    format.format_tag(),
                    format.extension(),
                    format.is_flac(),
                )
            })
            .collect();
        assert_eq!(
            layout,
            [
                (4, 44, 1, "wav", false),
                (6, 44, 1, "wav", false),
                (8, 58, 3, "wav", false),
                (4, 42, 1, "flac", true),
                (6, 42, 1, "flac", true),
            ]
        );
        assert!(
            ExportFormat::ALL
                .iter()
                .all(|f| f.frame_bytes() as usize <= MAX_FRAME_BYTES)
        );
    }

    #[test]
    fn pcm16_block_encoders_match_scalar_oracle_across_all_subpaths_and_edges() {
        let dither = Pcm16Quantiser::main();
        let start = 12_345_u64;

        let build_case = |len: usize, kind: u8| -> Vec<Frame> {
            (0..len)
                .map(|i| {
                    let phase = (i as f32 * 0.137).sin();
                    match kind {
                        // All zero (including -0.0).
                        0 => [if i % 2 == 0 { 0.0 } else { -0.0 }, 0.0],
                        // All nonzero, strictly in [-1.0, 1.0].
                        1 => {
                            let l = if phase == 0.0 { 1e-6 } else { phase * 0.99 };
                            let r = if i == 0 {
                                1.0
                            } else if i == 1 {
                                -1.0
                            } else {
                                (phase * 0.75 + 0.1).clamp(-1.0, 1.0)
                            };
                            [l, if r == 0.0 { -1e-6 } else { r }]
                        }
                        // All nonzero with overs > 1.0 and < -1.0.
                        2 => {
                            let l = if i % 7 == 0 {
                                1.25
                            } else {
                                0.5 + 0.001 * i as f32
                            };
                            let r = if i % 11 == 0 {
                                -1.4
                            } else {
                                -0.3 - 0.001 * i as f32
                            };
                            [l, r]
                        }
                        // Mixed zeros, subnormals, in-range, and overs.
                        _ => match i % 5 {
                            0 => [0.0, -0.0],
                            1 => [f32::from_bits(1), -f32::from_bits(1)],
                            2 => [1.000_001, -1.000_001],
                            3 => [0.0, 0.42],
                            _ => [-0.88, 0.0],
                        },
                    }
                })
                .collect()
        };

        for len in [0usize, 1, 3, 15, 16, 31, 32, 33, 63, 64, 65, 256] {
            for kind in 0..4 {
                let frames = build_case(len, kind);
                let mut expected_bytes = vec![0_u8; len * 4];
                let mut expected_ints = vec![[0_i32; 2]; len];
                let mut expected_clipped = 0_u64;
                for (i, &[l, r]) in frames.iter().enumerate() {
                    let frame_idx = start + i as u64;
                    let (ql, ol) = dither.quantise(l, frame_idx, 0);
                    let (qr, or) = dither.quantise(r, frame_idx, 1);
                    expected_clipped += u64::from(ol) + u64::from(or);
                    expected_bytes[i * 4..i * 4 + 2].copy_from_slice(&ql.to_le_bytes());
                    expected_bytes[i * 4 + 2..i * 4 + 4].copy_from_slice(&qr.to_le_bytes());
                    expected_ints[i] = [i32::from(ql), i32::from(qr)];
                }

                let mut actual_bytes = vec![0xaa_u8; len * 4];
                let actual_clipped = encode_wav_block(
                    ExportFormat::Pcm16,
                    dither,
                    &frames,
                    start,
                    &mut actual_bytes,
                )
                .expect("finite frames");
                assert_eq!(
                    actual_clipped, expected_clipped,
                    "wav clipped mismatch len={len} kind={kind}"
                );
                assert_eq!(
                    actual_bytes, expected_bytes,
                    "wav bytes mismatch len={len} kind={kind}"
                );

                let mut actual_ints = vec![[99_i32; 2]; len];
                let actual_int_clipped = quantise_integer_block(
                    ExportFormat::Flac16,
                    dither,
                    &frames,
                    start,
                    &mut actual_ints,
                )
                .expect("finite frames");
                assert_eq!(
                    actual_int_clipped, expected_clipped,
                    "flac clipped mismatch len={len} kind={kind}"
                );
                assert_eq!(
                    actual_ints, expected_ints,
                    "flac ints mismatch len={len} kind={kind}"
                );
            }
        }

        // Non-finite samples must be rejected in both 16-wide chunk and remainder lanes.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for pos in [0usize, 7, 8, 17] {
                let mut frames = vec![[0.25_f32, -0.25_f32]; 19];
                frames[pos][pos % 2] = bad;
                let mut out = vec![0_u8; frames.len() * 4];
                assert!(
                    encode_wav_block(ExportFormat::Pcm16, dither, &frames, start, &mut out)
                        .is_err(),
                    "must reject {bad:?} at frame {pos}"
                );
                let mut ints = vec![[0_i32; 2]; frames.len()];
                assert!(
                    quantise_integer_block(ExportFormat::Flac16, dither, &frames, start, &mut ints)
                        .is_err(),
                    "must reject {bad:?} at frame {pos}"
                );
            }
        }
    }
}
