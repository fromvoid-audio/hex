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

/// Classify a block by its smallest and largest IEEE magnitude. Ignoring
/// the sign treats both zeros alike, and non-finite encodings outrank
/// every finite value. The minimum distinguishes mixed silence for TPDF.
#[inline]
fn scan_frames_flags(frames: &[Frame]) -> (bool, bool, bool, bool) {
    let (min, max) = frames
        .as_flattened()
        .iter()
        .fold((u32::MAX, 0_u32), |(min, max), sample| {
            let mag = sample.to_bits() & 0x7fff_ffff;
            (min.min(mag), max.max(mag))
        });
    (
        max < f32::INFINITY.to_bits(),
        max != 0,
        min != 0,
        max <= 1.0_f32.to_bits(),
    )
}

// Inputs are pre-validated finite and nonzero by `scan_frames_flags`; `.min().max()`
// maps directly to branchless NEON `fminnm.4s`/`fmaxnm.4s`. Keeping TPDF offsets
// in registers eliminates the 2 KiB stack buffer (and its per-block `bzero`) and
// avoids store-to-load forwarding stalls while emitting `uzp1.8h`/`xtn.4h` stores.
#[inline(never)]
fn encode_pcm16_nonzero_in_range(
    dither: Pcm16Quantiser,
    samples: &[f32],
    mut pos: u64,
    out: &mut [u8],
) {
    let (s_chunks, s_rem) = samples.as_chunks::<8>();
    let (o_chunks, o_rem) = out.as_chunks_mut::<16>();
    for (s, dst) in s_chunks.iter().zip(o_chunks) {
        let d0 = dither.tpdf_offsets_4(pos);
        let d1 = dither.tpdf_offsets_4(pos.wrapping_add(4));
        pos = pos.wrapping_add(8);
        let (o2, _) = dst.as_chunks_mut::<2>();
        for i in 0..4 {
            let rounded = Pcm16Quantiser::round_in_range(s[i], d0[i]);
            o2[i] = (rounded as i16).to_le_bytes();
        }
        for i in 0..4 {
            let rounded = Pcm16Quantiser::round_in_range(s[i + 4], d1[i]);
            o2[i + 4] = (rounded as i16).to_le_bytes();
        }
    }
    let (o_rem_chunks, _) = o_rem.as_chunks_mut::<2>();
    for (&sample, dst) in s_rem.iter().zip(o_rem_chunks) {
        let d = dither.tpdf_offset(pos);
        pos = pos.wrapping_add(1);
        let rounded = Pcm16Quantiser::round_in_range(sample, d);
        *dst = (rounded as i16).to_le_bytes();
    }
}

#[allow(clippy::manual_clamp)]
#[inline(never)]
fn encode_pcm16_nonzero_chunk(
    dither: Pcm16Quantiser,
    samples: &[f32],
    mut pos: u64,
    out: &mut [u8],
) -> u64 {
    let (s_chunks, s_rem) = samples.as_chunks::<4>();
    let (o_chunks, o_rem) = out.as_chunks_mut::<8>();
    let mut clipped = 0_u64;
    for (s, dst) in s_chunks.iter().zip(o_chunks) {
        let d = dither.tpdf_offsets_4(pos);
        pos = pos.wrapping_add(4);
        let (o2, _) = dst.as_chunks_mut::<2>();
        for i in 0..4 {
            let sample = s[i];
            let over = sample.abs() > 1.0;
            let clamped = sample.min(1.0).max(-1.0);
            let rounded = Pcm16Quantiser::round_in_range(clamped, d[i]);
            clipped += u64::from(over);
            o2[i] = (rounded as i16).to_le_bytes();
        }
    }
    let (o_rem_chunks, _) = o_rem.as_chunks_mut::<2>();
    for (&sample, dst) in s_rem.iter().zip(o_rem_chunks) {
        let d = dither.tpdf_offset(pos);
        pos = pos.wrapping_add(1);
        let over = sample.abs() > 1.0;
        let clamped = sample.min(1.0).max(-1.0);
        let rounded = Pcm16Quantiser::round_in_range(clamped, d);
        clipped += u64::from(over);
        *dst = (rounded as i16).to_le_bytes();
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
    if !any_nonzero {
        out.fill(0);
        return 0;
    }
    if all_nonzero {
        let samples = frames.as_flattened();
        let pos = start.wrapping_mul(2);
        return if no_overs {
            encode_pcm16_nonzero_in_range(dither, samples, pos, out);
            0
        } else {
            encode_pcm16_nonzero_chunk(dither, samples, pos, out)
        };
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
fn encode_pcm24_in_range(frames: &[Frame], out: &mut [u8]) {
    let (f_chunks, f_rem) = frames.as_chunks::<4>();
    let (o_chunks, o_rem) = out.as_chunks_mut::<24>();
    for (fc, oc) in f_chunks.iter().zip(o_chunks) {
        let mut q = [0_i32; 8];
        for i in 0..4 {
            q[i * 2] = round_pcm24(fc[i][0]);
            q[i * 2 + 1] = round_pcm24(fc[i][1]);
        }
        let (o6, _) = oc.as_chunks_mut::<6>();
        for i in 0..4 {
            let l = q[i * 2].to_le_bytes();
            let r = q[i * 2 + 1].to_le_bytes();
            o6[i] = [l[0], l[1], l[2], r[0], r[1], r[2]];
        }
    }
    let (o_rem_chunks, _) = o_rem.as_chunks_mut::<6>();
    for (&[left, right], dst) in f_rem.iter().zip(o_rem_chunks) {
        let ql = round_pcm24(left);
        let qr = round_pcm24(right);
        let l = ql.to_le_bytes();
        let r = qr.to_le_bytes();
        *dst = [l[0], l[1], l[2], r[0], r[1], r[2]];
    }
}

#[allow(clippy::manual_clamp)]
#[inline(never)]
fn encode_pcm24_clamped(frames: &[Frame], out: &mut [u8]) -> u64 {
    let mut clipped = 0_u64;
    let (chunks, _) = out.as_chunks_mut::<6>();
    for (&[left, right], dst) in frames.iter().zip(chunks) {
        let ol = left.abs() > 1.0;
        let or = right.abs() > 1.0;
        let ql = round_pcm24(left.min(1.0).max(-1.0));
        let qr = round_pcm24(right.min(1.0).max(-1.0));
        clipped += u64::from(ol) + u64::from(or);
        let l = ql.to_le_bytes();
        let r = qr.to_le_bytes();
        *dst = [l[0], l[1], l[2], r[0], r[1], r[2]];
    }
    clipped
}

#[inline(never)]
fn encode_pcm24_wav_block(
    frames: &[Frame],
    out: &mut [u8],
    any_nonzero: bool,
    no_overs: bool,
) -> u64 {
    if !any_nonzero {
        out.fill(0);
        return 0;
    }
    if no_overs {
        encode_pcm24_in_range(frames, out);
        0
    } else {
        encode_pcm24_clamped(frames, out)
    }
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
    if frames.len().checked_mul(format.frame_bytes() as usize) != Some(out.len()) {
        return Err(ExportError::Invalid("incorrect PCM block size"));
    }
    match format {
        ExportFormat::Float32 => {
            crate::post::scan_finite_peak(frames)?;
            encode_float32_wav_block(frames, out);
            Ok(0)
        }
        ExportFormat::Pcm16 | ExportFormat::Flac16 => {
            let (all_finite, any_nonzero, all_nonzero, no_overs) = scan_frames_flags(frames);
            if !all_finite {
                return Err(ExportError::Invalid("render produced a non-finite sample"));
            }
            Ok(encode_pcm16_wav_block(
                dither,
                frames,
                start,
                out,
                any_nonzero,
                all_nonzero,
                no_overs,
            ))
        }
        ExportFormat::Pcm24 | ExportFormat::Flac24 => {
            let (all_finite, any_nonzero, _, no_overs) = scan_frames_flags(frames);
            if !all_finite {
                return Err(ExportError::Invalid("render produced a non-finite sample"));
            }
            Ok(encode_pcm24_wav_block(frames, out, any_nonzero, no_overs))
        }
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
    if out.len() != frames.len() {
        return Err(ExportError::Invalid("incorrect PCM block size"));
    }
    let (all_finite, any_nonzero, all_nonzero, no_overs) = scan_frames_flags(frames);
    if !all_finite {
        return Err(ExportError::Invalid("render produced a non-finite sample"));
    }
    if !any_nonzero && format.is_integer() {
        out.fill([0, 0]);
        return Ok(0);
    }
    match format {
        ExportFormat::Pcm24 | ExportFormat::Flac24 if no_overs => {
            for (sample, dst) in frames.as_flattened().iter().zip(out.as_flattened_mut()) {
                *dst = round_pcm24(*sample);
            }
            Ok(0)
        }
        ExportFormat::Pcm16 | ExportFormat::Flac16 if no_overs && all_nonzero => {
            let mut pos = start.wrapping_mul(2);
            let (groups, rem) = frames.as_flattened().as_chunks::<4>();
            let (slots, rest) = out.as_flattened_mut().as_chunks_mut::<4>();
            for (group, slot) in groups.iter().zip(slots) {
                let offsets = dither.tpdf_offsets_4(pos);
                for i in 0..4 {
                    slot[i] = Pcm16Quantiser::round_in_range(group[i], offsets[i]);
                }
                pos = pos.wrapping_add(4);
            }
            for (&sample, slot) in rem.iter().zip(rest) {
                *slot = Pcm16Quantiser::round_in_range(sample, dither.tpdf_offset(pos));
                pos = pos.wrapping_add(1);
            }
            Ok(0)
        }
        ExportFormat::Pcm16 | ExportFormat::Flac16 => {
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
        ExportFormat::Float32 => Err(ExportError::Invalid("expected integer PCM format")),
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

/// The caller guarantees a finite sample in the symmetric full-scale range.
#[inline]
fn round_pcm24(sample: f32) -> i32 {
    (f64::from(sample) * PCM24_FULL_SCALE).round() as i32
}

/// Round one finite sample to symmetric 24-bit PCM, reporting a clamped over.
#[inline]
fn quantise_pcm24(sample: f32) -> (i32, bool) {
    let over = sample.abs() > 1.0;
    (round_pcm24(sample.clamp(-1.0, 1.0)), over)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac24_block_rounds_symmetrically_and_counts_only_overs() {
        let mut out = [[123; 2]; 3];
        for (amplitude, clipped) in [(0.0, 0), (1.0, 0), (2.0, 2)] {
            let half = if amplitude == 0.0 { 0.0 } else { 0.5 };
            let frames = [[half, -half], [0.0, -0.0], [amplitude, -amplitude]];
            let count = quantise_integer_block(
                ExportFormat::Flac24,
                Pcm16Quantiser::main(),
                &frames,
                11,
                &mut out,
            )
            .unwrap();
            assert_eq!(count, clipped);
            if amplitude == 0.0 {
                assert_eq!(out, [[0; 2]; 3]);
            } else {
                assert_eq!(
                    out,
                    [[4_194_304, -4_194_304], [0, 0], [8_388_607, -8_388_607]]
                );
            }
        }
    }

    #[test]
    fn invalid_block_layout_leaves_output_untouched() {
        let frames = [[0.5, -0.5]; 2];
        let dither = Pcm16Quantiser::main();
        for format in [
            ExportFormat::Float32,
            ExportFormat::Pcm16,
            ExportFormat::Pcm24,
        ] {
            let bytes = frames.len() * format.frame_bytes() as usize;
            for size in [bytes - 1, bytes + 1] {
                let mut out = vec![99; size];
                assert!(encode_wav_block(format, dither, &frames, 0, &mut out).is_err());
                assert!(out.iter().all(|&v| v == 99));
            }
        }
        for (format, size) in [
            (ExportFormat::Flac16, 1),
            (ExportFormat::Flac24, 3),
            (ExportFormat::Float32, 2),
        ] {
            let mut out = [[99; 2]; 3];
            assert!(quantise_integer_block(format, dither, &frames, 0, &mut out[..size]).is_err());
            assert_eq!(out, [[99; 2]; 3]);
        }
    }

    #[test]
    fn block_flags_match_scalar_sample_classification() {
        assert_eq!(scan_frames_flags(&[]), (true, false, true, true));
        for base in [0.0, 0.5] {
            for x in [
                -0.0,
                -f32::from_bits(1),
                1.0,
                -1.001,
                f32::INFINITY,
                f32::from_bits(0xff80_0001),
            ] {
                for i in [0, 7, 8, 16] {
                    let mut frames = [[base; 2]; 17];
                    frames[i][i % 2] = x;
                    let samples = frames.as_flattened();
                    assert_eq!(
                        scan_frames_flags(&frames),
                        (
                            samples.iter().all(|v| v.is_finite()),
                            samples.iter().any(|v| *v != 0.0),
                            samples.iter().all(|v| *v != 0.0),
                            samples.iter().all(|v| v.abs() <= 1.0),
                        )
                    );
                }
            }
        }
    }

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

    #[test]
    fn pcm24_and_float32_block_encoders_match_scalar_oracle_across_subpaths() {
        let dither = Pcm16Quantiser::main();
        let build_case = |len: usize, kind: u8| -> Vec<Frame> {
            (0..len)
                .map(|i| match kind {
                    // Digital silence (including -0.0).
                    0 => [if i % 2 == 0 { 0.0 } else { -0.0 }, 0.0],
                    // In-range non-zero including ±1.0 and subnormals.
                    1 => match i % 5 {
                        0 => [1.0, -1.0],
                        1 => [f32::from_bits(1), -f32::from_bits(1)],
                        _ => {
                            let s = ((i as f32) * 0.29).sin() * 0.99;
                            let t = ((i as f32) * 0.43).cos() * 0.87;
                            [s, t]
                        }
                    },
                    // Contains overs beyond ±1.0.
                    _ => {
                        let l = if i % 4 == 0 { 1.35 } else { -0.5 };
                        let r = if i % 6 == 0 { -1.25 } else { 0.75 };
                        [l, r]
                    }
                })
                .collect()
        };

        for len in [0usize, 1, 3, 4, 5, 15, 16, 17, 65] {
            for kind in 0..3 {
                let frames = build_case(len, kind);

                // PCM24 byte-for-byte & clipped-count oracle check.
                let mut exp24 = vec![0_u8; len * 6];
                let mut exp_clipped = 0_u64;
                for (i, &[l, r]) in frames.iter().enumerate() {
                    let ol = encode_sample(
                        ExportFormat::Pcm24,
                        dither,
                        l,
                        i as u64,
                        0,
                        &mut exp24[i * 6..i * 6 + 3],
                    );
                    let or = encode_sample(
                        ExportFormat::Pcm24,
                        dither,
                        r,
                        i as u64,
                        1,
                        &mut exp24[i * 6 + 3..i * 6 + 6],
                    );
                    exp_clipped += u64::from(ol) + u64::from(or);
                }
                let mut act24 = vec![0x5a_u8; len * 6];
                let act_clipped =
                    encode_wav_block(ExportFormat::Pcm24, dither, &frames, 0, &mut act24)
                        .expect("finite pcm24");
                assert_eq!(
                    act_clipped, exp_clipped,
                    "pcm24 clipped len={len} kind={kind}"
                );
                assert_eq!(act24, exp24, "pcm24 bytes len={len} kind={kind}");

                // Float32 byte-for-byte oracle check (preserves overs without clipping).
                let mut exp32 = vec![0_u8; len * 8];
                for (i, &[l, r]) in frames.iter().enumerate() {
                    exp32[i * 8..i * 8 + 4].copy_from_slice(&l.to_le_bytes());
                    exp32[i * 8 + 4..i * 8 + 8].copy_from_slice(&r.to_le_bytes());
                }
                let mut act32 = vec![0x5a_u8; len * 8];
                let act32_clipped =
                    encode_wav_block(ExportFormat::Float32, dither, &frames, 0, &mut act32)
                        .expect("finite float32");
                assert_eq!(act32_clipped, 0);
                assert_eq!(act32, exp32, "float32 bytes len={len} kind={kind}");
            }
        }

        // Non-finite rejection across 16-wide chunk and remainder lanes for both formats.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for pos in [0usize, 7, 8, 17] {
                let mut frames = vec![[0.25_f32, -0.25_f32]; 19];
                frames[pos][pos % 2] = bad;
                let mut out24 = vec![0_u8; frames.len() * 6];
                let mut out32 = vec![0_u8; frames.len() * 8];
                assert!(
                    encode_wav_block(ExportFormat::Pcm24, dither, &frames, 0, &mut out24).is_err(),
                    "pcm24 must reject {bad:?} at {pos}"
                );
                assert!(
                    encode_wav_block(ExportFormat::Float32, dither, &frames, 0, &mut out32)
                        .is_err(),
                    "float32 must reject {bad:?} at {pos}"
                );
            }
        }
    }
}
