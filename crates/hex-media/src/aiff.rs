//! Bounded AIFF and AIFF-C (`FORM`/`AIFF`, `FORM`/`AIFC`) topology validation and decoding.
//!
//! Supports mono and stereo at 8–192 kHz:
//! - AIFF uncompressed / AIFC `NONE` / `twos`: big-endian signed PCM 8/16/24/32-bit
//! - AIFC `sowt`: little-endian signed PCM 8/16/24/32-bit
//! - AIFC `fl32` / `FL32`: big-endian IEEE 754 32-bit float
//! - AIFC `fl64` / `FL64`: big-endian IEEE 754 64-bit float
//! - AIFC `alaw` / `ALAW` and `ulaw` / `ULAW`: 8-bit ITU-T G.711 A-law / mu-law
//!
//! Unknown metadata chunks are skipped under `header_limit`. Truncated `SSND`
//! data reports [`ImportError::Truncated`] unless recovered explicitly.
use crate::{ImportError, WavTruncation, wav};
use hex_engine::Audio;
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    sync::atomic::AtomicBool,
};

const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AiffEncoding {
    PcmBe,
    PcmLe,
    FloatBe,
    Alaw,
    Ulaw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AiffFormat {
    pub(super) encoding: AiffEncoding,
    pub(super) channels: u16,
    pub(super) sample_rate: u32,
    pub(super) block_align: usize,
    pub(super) bits_per_sample: u16,
    pub(super) is_aifc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct AiffLayout {
    pub(super) format: AiffFormat,
    pub(super) data_offset: u64,
    pub(super) data_bytes: u64,
    pub(super) frames: u64,
}

impl AiffFormat {
    /// Numeric WAV-equivalent encoding code for caller diagnostics.
    pub(super) const fn compat_encoding(self) -> u16 {
        match self.encoding {
            AiffEncoding::PcmBe | AiffEncoding::PcmLe => 1,
            AiffEncoding::FloatBe => 3,
            AiffEncoding::Alaw => 6,
            AiffEncoding::Ulaw => 7,
        }
    }
}

/// Scans AIFF/AIFC chunk headers while seeking over payloads.
pub(super) fn scan<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header_limit: usize,
) -> Result<AiffLayout, ImportError> {
    match scan_recoverable(reader, file_len, header_limit)? {
        (layout, None) => Ok(layout),
        (_, Some(truncation)) => Err(ImportError::Truncated(truncation)),
    }
}

fn scan_recoverable<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header_limit: usize,
) -> Result<(AiffLayout, Option<WavTruncation>), ImportError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut container = [0_u8; 12];
    read_exact_invalid(reader, &mut container, "truncated FORM/AIFF header")?;
    if &container[..4] != b"FORM" {
        return Err(ImportError::Invalid("missing FORM/AIFF header"));
    }
    let is_aifc = match &container[8..12] {
        b"AIFF" => false,
        b"AIFC" => true,
        _ => return Err(ImportError::Invalid("missing AIFF/AIFC form type")),
    };
    let declared_form_end = u64::from(u32::from_be_bytes([
        container[4],
        container[5],
        container[6],
        container[7],
    ]))
    .checked_add(8)
    .ok_or(ImportError::Invalid("FORM size overflow"))?;
    if declared_form_end < 12 {
        return Err(ImportError::Invalid("FORM boundary exceeds input"));
    }
    let form_end = declared_form_end.min(file_len);
    let overrun = declared_form_end - form_end;

    let mut cursor = 12_u64;
    let mut header_count = 0_usize;
    let mut comm: Option<(AiffFormat, u64)> = None;
    let mut ssnd: Option<(u64, u64)> = None; // (audio_start, declared_audio_bytes)
    let mut missing_final_pad = false;
    let mut truncated_data = false;

    while cursor < form_end {
        header_count = header_count
            .checked_add(1)
            .ok_or(ImportError::LimitExceeded("chunk headers"))?;
        if header_count > header_limit {
            return Err(ImportError::LimitExceeded("chunk headers"));
        }
        let header_end = cursor
            .checked_add(8)
            .ok_or(ImportError::Invalid("chunk boundary overflow"))?;
        if header_end > form_end {
            return Err(ImportError::Invalid("truncated chunk header"));
        }
        reader.seek(SeekFrom::Start(cursor))?;
        let mut header = [0_u8; 8];
        read_exact_invalid(reader, &mut header, "truncated chunk header")?;
        let chunk_size = u64::from(u32::from_be_bytes([
            header[4], header[5], header[6], header[7],
        ]));
        let payload_start = header_end;
        let payload_end = payload_start
            .checked_add(chunk_size)
            .ok_or(ImportError::Invalid("chunk size overflow"))?;

        if payload_end > form_end {
            if overrun > 0 && &header[..4] == b"SSND" {
                if chunk_size < 8 || payload_start.checked_add(8).is_none_or(|e| e > file_len) {
                    return Err(ImportError::Invalid("truncated SSND header"));
                }
                let mut ssnd_hdr = [0_u8; 8];
                read_exact_invalid(reader, &mut ssnd_hdr, "truncated SSND header")?;
                let offset = u64::from(u32::from_be_bytes([
                    ssnd_hdr[0],
                    ssnd_hdr[1],
                    ssnd_hdr[2],
                    ssnd_hdr[3],
                ]));
                let audio_start = payload_start
                    .checked_add(8)
                    .and_then(|v| v.checked_add(offset))
                    .ok_or(ImportError::Invalid("SSND offset overflow"))?;
                let declared_audio = chunk_size
                    .checked_sub(8)
                    .and_then(|v| v.checked_sub(offset))
                    .ok_or(ImportError::Invalid("SSND offset exceeds chunk"))?;
                if audio_start > file_len {
                    return Err(ImportError::Invalid("truncated SSND data"));
                }
                if ssnd.replace((audio_start, declared_audio)).is_some() {
                    return Err(ImportError::Invalid("duplicate SSND chunk"));
                }
                truncated_data = true;
                break;
            }
            return Err(ImportError::Invalid("chunk exceeds FORM boundary"));
        }

        if &header[..4] == b"COMM" {
            if comm.is_some() {
                return Err(ImportError::Invalid("duplicate COMM chunk"));
            }
            let min_comm = if is_aifc { 22 } else { 18 };
            if chunk_size < min_comm {
                return Err(ImportError::Invalid("COMM chunk is too short"));
            }
            let mut buf = [0_u8; 22];
            let read_len = usize::try_from(chunk_size.min(22)).unwrap_or(22);
            read_exact_invalid(reader, &mut buf[..read_len], "truncated COMM chunk")?;
            comm = Some(parse_comm(&buf[..read_len], is_aifc)?);
        } else if &header[..4] == b"SSND" {
            if chunk_size < 8 {
                return Err(ImportError::Invalid("SSND chunk is shorter than 8 bytes"));
            }
            let mut ssnd_hdr = [0_u8; 8];
            read_exact_invalid(reader, &mut ssnd_hdr, "truncated SSND header")?;
            let offset = u64::from(u32::from_be_bytes([
                ssnd_hdr[0],
                ssnd_hdr[1],
                ssnd_hdr[2],
                ssnd_hdr[3],
            ]));
            let audio_start = payload_start
                .checked_add(8)
                .and_then(|v| v.checked_add(offset))
                .ok_or(ImportError::Invalid("SSND offset overflow"))?;
            let audio_bytes = chunk_size
                .checked_sub(8)
                .and_then(|v| v.checked_sub(offset))
                .ok_or(ImportError::Invalid("SSND offset exceeds chunk"))?;
            if ssnd.replace((audio_start, audio_bytes)).is_some() {
                return Err(ImportError::Invalid("duplicate SSND chunk"));
            }
        }

        let padding = chunk_size & 1;
        cursor = payload_end
            .checked_add(padding)
            .ok_or(ImportError::Invalid("chunk padding overflow"))?;
        if cursor > form_end {
            if payload_end == file_len && overrun <= 1 {
                missing_final_pad = true;
                break;
            }
            return Err(ImportError::Invalid("missing odd-chunk padding byte"));
        }
    }

    if overrun > 0 && !truncated_data && !(overrun == 1 && missing_final_pad) {
        return Err(ImportError::Invalid("FORM boundary exceeds input"));
    }

    let (format, comm_frames) = comm.ok_or(ImportError::Invalid("missing COMM chunk"))?;
    if comm_frames == 0 {
        return Err(ImportError::Invalid("AIFF has zero sample frames"));
    }
    let (data_offset, declared_ssnd_bytes) =
        ssnd.ok_or(ImportError::Invalid("missing SSND chunk"))?;
    let block_align = format.block_align as u64;
    let expected_audio_bytes = comm_frames
        .checked_mul(block_align)
        .ok_or(ImportError::Invalid("AIFF audio byte count overflow"))?;
    let present_bytes = if truncated_data {
        file_len
            .saturating_sub(data_offset)
            .min(expected_audio_bytes)
    } else {
        if declared_ssnd_bytes < expected_audio_bytes {
            // SSND shorter than COMM declares -> treat as truncation if frames remain
            declared_ssnd_bytes
        } else {
            expected_audio_bytes
        }
    };

    let partial_frame_bytes = present_bytes % block_align;
    let readable_bytes = present_bytes - partial_frame_bytes;
    let readable_frames = readable_bytes / block_align;

    let mut truncation = None;
    if truncated_data || present_bytes < expected_audio_bytes || partial_frame_bytes != 0 {
        if readable_frames == 0 {
            return Err(ImportError::Invalid(
                "truncated AIFF data has no complete frames",
            ));
        }
        truncation = Some(WavTruncation {
            readable_frames,
            missing_bytes: expected_audio_bytes.saturating_sub(present_bytes),
            partial_frame_bytes,
        });
    }
    if readable_bytes == 0 {
        return Err(ImportError::Invalid("AIFF audio data is empty"));
    }

    Ok((
        AiffLayout {
            format,
            data_offset,
            data_bytes: readable_bytes,
            frames: readable_frames,
        },
        truncation,
    ))
}

fn parse_comm(bytes: &[u8], is_aifc: bool) -> Result<(AiffFormat, u64), ImportError> {
    let channels = u16::from_be_bytes([bytes[0], bytes[1]]);
    let num_frames = u64::from(u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]));
    let sample_size = u16::from_be_bytes([bytes[6], bytes[7]]);
    let sample_rate = parse_ieee_extended_rate(&bytes[8..18])?;

    if channels != 1 && channels != 2 {
        return Err(ImportError::Invalid("only mono and stereo are supported"));
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(ImportError::Invalid(
            "sample rate is outside 8 kHz..192 kHz",
        ));
    }

    let (encoding, bits_per_sample) = if !is_aifc {
        if !matches!(sample_size, 8 | 16 | 24 | 32) {
            return Err(ImportError::Invalid("unsupported AIFF bit depth"));
        }
        (AiffEncoding::PcmBe, sample_size)
    } else {
        let comp: [u8; 4] = [bytes[18], bytes[19], bytes[20], bytes[21]];
        match &comp {
            b"NONE" | b"twos" => {
                if !matches!(sample_size, 8 | 16 | 24 | 32) {
                    return Err(ImportError::Invalid("unsupported AIFC PCM bit depth"));
                }
                (AiffEncoding::PcmBe, sample_size)
            }
            b"sowt" => {
                if !matches!(sample_size, 8 | 16 | 24 | 32) {
                    return Err(ImportError::Invalid("unsupported AIFC sowt bit depth"));
                }
                (AiffEncoding::PcmLe, sample_size)
            }
            b"fl32" | b"FL32" => (AiffEncoding::FloatBe, 32),
            b"fl64" | b"FL64" => (AiffEncoding::FloatBe, 64),
            b"alaw" | b"ALAW" => (AiffEncoding::Alaw, 8),
            b"ulaw" | b"ULAW" => (AiffEncoding::Ulaw, 8),
            _ => {
                return Err(ImportError::Invalid("unsupported AIFC compression type"));
            }
        }
    };

    let bytes_per_sample = usize::from(bits_per_sample / 8);
    let block_align = usize::from(channels)
        .checked_mul(bytes_per_sample)
        .ok_or(ImportError::Invalid("AIFF block alignment overflow"))?;

    Ok((
        AiffFormat {
            encoding,
            channels,
            sample_rate,
            block_align,
            bits_per_sample,
            is_aifc,
        },
        num_frames,
    ))
}

/// Exact integer sample rate parser for 80-bit big-endian IEEE 754 extended float.
pub(super) fn parse_ieee_extended_rate(bytes: &[u8]) -> Result<u32, ImportError> {
    if bytes.len() < 10 {
        return Err(ImportError::Invalid("truncated AIFF sample rate"));
    }
    let sign_exp = u16::from_be_bytes([bytes[0], bytes[1]]);
    let negative = (sign_exp & 0x8000) != 0;
    let exponent = i32::from(sign_exp & 0x7FFF);
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);
    if negative || exponent == 0 || exponent == 0x7FFF || mantissa == 0 {
        return Err(ImportError::Invalid("invalid AIFF sample rate"));
    }
    // Value is mantissa * 2^(exponent - 16383 - 63).
    let unbiased = exponent - 16383;
    if !(0..=20).contains(&unbiased) {
        return Err(ImportError::Invalid(
            "sample rate is outside 8 kHz..192 kHz",
        ));
    }
    let shift = 63 - unbiased as u32;
    let fractional_mask = if shift == 64 {
        u64::MAX
    } else {
        (1_u64 << shift) - 1
    };
    if (mantissa & fractional_mask) != 0 {
        return Err(ImportError::Invalid(
            "fractional AIFF sample rates are unsupported",
        ));
    }
    let rate = mantissa >> shift;
    u32::try_from(rate).map_err(|_| ImportError::Invalid("AIFF sample rate overflow"))
}

pub(super) fn decode(
    bytes: &[u8],
    max_frames: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    let mut cursor = Cursor::new(bytes);
    let (layout, truncation) = scan_recoverable(
        &mut cursor,
        bytes.len() as u64,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )?;
    let frame_count =
        usize::try_from(layout.frames).map_err(|_| ImportError::LimitExceeded("decoded frames"))?;
    if frame_count > max_frames {
        return Err(ImportError::LimitExceeded("decoded frames"));
    }
    let data = slice_data(bytes, layout)?;
    crate::cancelled(cancel)?;
    if let Some(truncation) = truncation {
        validate_samples(data, layout.format, cancel)?;
        return Err(ImportError::Truncated(truncation));
    }
    decode_samples(data, layout.format, frame_count, cancel)
}

pub(super) fn decode_recoverable(
    bytes: &[u8],
    max_frames: usize,
    cancel: &AtomicBool,
) -> Result<(wav::Decoded, Option<WavTruncation>), ImportError> {
    let mut cursor = Cursor::new(bytes);
    let (layout, truncation) = scan_recoverable(
        &mut cursor,
        bytes.len() as u64,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )?;
    let frame_count =
        usize::try_from(layout.frames).map_err(|_| ImportError::LimitExceeded("decoded frames"))?;
    if frame_count > max_frames {
        return Err(ImportError::LimitExceeded("decoded frames"));
    }
    let data = slice_data(bytes, layout)?;
    crate::cancelled(cancel)?;
    let decoded = decode_samples(data, layout.format, frame_count, cancel)?;
    Ok((decoded, truncation))
}

fn slice_data(bytes: &[u8], layout: AiffLayout) -> Result<&[u8], ImportError> {
    let start = usize::try_from(layout.data_offset)
        .map_err(|_| ImportError::Invalid("data offset exceeds address space"))?;
    let end = start
        .checked_add(
            usize::try_from(layout.data_bytes)
                .map_err(|_| ImportError::Invalid("data size exceeds address space"))?,
        )
        .ok_or(ImportError::Invalid("data range overflow"))?;
    bytes
        .get(start..end)
        .ok_or(ImportError::Invalid("SSND data exceeds input"))
}

fn validate_samples(
    data: &[u8],
    format: AiffFormat,
    cancel: &AtomicBool,
) -> Result<(), ImportError> {
    let chunk_bytes = format
        .block_align
        .saturating_mul(crate::CANCEL_CHECK_FRAMES);
    let needs_check = matches!(format.encoding, AiffEncoding::FloatBe);
    for chunk in data.chunks(chunk_bytes.max(1)) {
        crate::cancelled(cancel)?;
        if needs_check {
            for frame in chunk.chunks_exact(format.block_align) {
                let decoded = decode_frame(frame, format)?;
                if !decoded[0].is_finite() || !decoded[1].is_finite() {
                    return Err(ImportError::Invalid(
                        "decoded samples are not valid finite audio",
                    ));
                }
            }
        }
    }
    Ok(())
}

const INV_I8_SCALE: f32 = 1.0 / 128.0;
const INV_I16_SCALE: f32 = 1.0 / 32_768.0;
const INV_I24_SCALE: f32 = 1.0 / 8_388_608.0;
const INV_I32_SCALE: f32 = 1.0 / 2_147_483_648.0;

#[inline(always)]
fn sign_extend_24_be(b0: u8, b1: u8, b2: u8) -> i32 {
    let raw = (i32::from(b0) << 16) | (i32::from(b1) << 8) | i32::from(b2);
    (raw << 8) >> 8
}

#[inline(always)]
fn sign_extend_24_le(b0: u8, b1: u8, b2: u8) -> i32 {
    let raw = i32::from(b0) | (i32::from(b1) << 8) | (i32::from(b2) << 16);
    (raw << 8) >> 8
}

fn decode_samples(
    data: &[u8],
    format: AiffFormat,
    frame_count: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(frame_count)
        .map_err(|_| ImportError::AllocationFailed)?;
    let chunk_frames = crate::CANCEL_CHECK_FRAMES.max(1);
    let chunk_bytes = format.block_align.saturating_mul(chunk_frames).max(1);
    let mut stage = [[0.0_f32; 2]; 1024];
    for chunk in data.chunks(chunk_bytes) {
        crate::cancelled(cancel)?;
        let count = chunk.len() / format.block_align;
        let aligned = &chunk[..count * format.block_align];
        if frames.len().saturating_add(count) > frame_count {
            return Err(ImportError::Invalid("decoded frame count exceeds target"));
        }
        let stage_bytes = stage.len().saturating_mul(format.block_align).max(1);
        for sub in aligned.chunks(stage_bytes) {
            let sub_count = sub.len() / format.block_align;
            let dst = &mut stage[..sub_count];
            decode_chunk_into(sub, format, dst)?;
            frames.extend_from_slice(dst);
        }
    }
    let audio = Audio::new(format.sample_rate, frames)
        .map_err(|_| ImportError::Invalid("decoded samples are not valid finite audio"))?;
    Ok((audio, format.sample_rate, frame_count))
}

#[inline]
fn decode_pcm24_be_stereo(bytes: &[u8], out: &mut [[f32; 2]]) {
    for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(3)) {
        *dst = sign_extend_24_be(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
    }
}

/// Decodes a chunk of complete AIFF/AIFC frames into `out`, dispatching once on
/// `(encoding, bits_per_sample, channels)` for fixed-stride conversion.
pub(super) fn decode_chunk_into(
    bytes: &[u8],
    format: AiffFormat,
    out: &mut [[f32; 2]],
) -> Result<(), ImportError> {
    if bytes.len() != out.len().saturating_mul(format.block_align) {
        return Err(ImportError::Invalid("decoded batch byte count mismatch"));
    }
    match (format.encoding, format.bits_per_sample, format.channels) {
        (AiffEncoding::PcmBe, 16, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(2)) {
                *dst = i16::from_be_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
            }
        }
        (AiffEncoding::PcmBe, 16, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(2)) {
                let s = i16::from_be_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmLe, 16, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(2)) {
                *dst = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
            }
        }
        (AiffEncoding::PcmLe, 16, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(2)) {
                let s = i16::from_le_bytes([raw[0], raw[1]]) as f32 * INV_I16_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmBe, 24, 2) => decode_pcm24_be_stereo(bytes, out),
        (AiffEncoding::PcmBe, 24, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(3)) {
                let s = sign_extend_24_be(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmLe, 24, 2) => wav::decode_pcm24_le_stereo(bytes, out),
        (AiffEncoding::PcmLe, 24, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(3)) {
                let s = sign_extend_24_le(raw[0], raw[1], raw[2]) as f32 * INV_I24_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmBe, 32, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(4)) {
                *dst = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
            }
        }
        (AiffEncoding::PcmBe, 32, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let s = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmLe, 32, 2) => {
            for (dst, raw) in out.as_flattened_mut().iter_mut().zip(bytes.chunks_exact(4)) {
                *dst = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
            }
        }
        (AiffEncoding::PcmLe, 32, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let s = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 * INV_I32_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::FloatBe, 32, 2) => {
            let mut acc = [0_u32; 16];
            let samples = out.as_flattened_mut();
            let mut dst_chunks = samples.chunks_exact_mut(16);
            let mut src_chunks = bytes.chunks_exact(64);
            for (dst, raw) in dst_chunks.by_ref().zip(src_chunks.by_ref()) {
                for i in 0..16 {
                    let o = i * 4;
                    let bits = u32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
                    acc[i] |= wav::f32_non_finite_carry(bits);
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
                let bits = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= wav::f32_non_finite_carry(bits);
                *dst = f32::from_bits(bits);
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (AiffEncoding::FloatBe, 32, 1) => {
            let mut non_finite = 0_u32;
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(4)) {
                let bits = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
                non_finite |= wav::f32_non_finite_carry(bits);
                let s = f32::from_bits(bits);
                *dst = [s, s];
            }
            if (non_finite & 0x8000_0000) != 0 {
                return Err(ImportError::Invalid("float samples must be finite"));
            }
        }
        (AiffEncoding::FloatBe, 64, 2) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(16)) {
                let l = f64::from_be_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                let r = f64::from_be_bytes([
                    raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
                ]) as f32;
                if !l.is_finite() || !r.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [l, r];
            }
        }
        (AiffEncoding::FloatBe, 64, 1) => {
            for (dst, raw) in out.iter_mut().zip(bytes.chunks_exact(8)) {
                let s = f64::from_be_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]) as f32;
                if !s.is_finite() {
                    return Err(ImportError::Invalid("float samples must be finite"));
                }
                *dst = [s, s];
            }
        }
        (AiffEncoding::PcmBe | AiffEncoding::PcmLe, 8, 2) => {
            for (dst, &b) in out.as_flattened_mut().iter_mut().zip(bytes.iter()) {
                *dst = f32::from(b as i8) * INV_I8_SCALE;
            }
        }
        (AiffEncoding::PcmBe | AiffEncoding::PcmLe, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = f32::from(b as i8) * INV_I8_SCALE;
                *dst = [s, s];
            }
        }
        (AiffEncoding::Alaw, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [
                    wav::ALAW_LUT[usize::from(raw[0])],
                    wav::ALAW_LUT[usize::from(raw[1])],
                ];
                dst[1] = [
                    wav::ALAW_LUT[usize::from(raw[2])],
                    wav::ALAW_LUT[usize::from(raw[3])],
                ];
                dst[2] = [
                    wav::ALAW_LUT[usize::from(raw[4])],
                    wav::ALAW_LUT[usize::from(raw[5])],
                ];
                dst[3] = [
                    wav::ALAW_LUT[usize::from(raw[6])],
                    wav::ALAW_LUT[usize::from(raw[7])],
                ];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [
                    wav::ALAW_LUT[usize::from(raw[0])],
                    wav::ALAW_LUT[usize::from(raw[1])],
                ];
            }
        }
        (AiffEncoding::Alaw, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = wav::ALAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        (AiffEncoding::Ulaw, 8, 2) => {
            let mut out_quads = out.chunks_exact_mut(4);
            let mut in_blocks = bytes.chunks_exact(8);
            for (dst, raw) in out_quads.by_ref().zip(in_blocks.by_ref()) {
                dst[0] = [
                    wav::ULAW_LUT[usize::from(raw[0])],
                    wav::ULAW_LUT[usize::from(raw[1])],
                ];
                dst[1] = [
                    wav::ULAW_LUT[usize::from(raw[2])],
                    wav::ULAW_LUT[usize::from(raw[3])],
                ];
                dst[2] = [
                    wav::ULAW_LUT[usize::from(raw[4])],
                    wav::ULAW_LUT[usize::from(raw[5])],
                ];
                dst[3] = [
                    wav::ULAW_LUT[usize::from(raw[6])],
                    wav::ULAW_LUT[usize::from(raw[7])],
                ];
            }
            for (dst, raw) in out_quads
                .into_remainder()
                .iter_mut()
                .zip(in_blocks.remainder().chunks_exact(2))
            {
                *dst = [
                    wav::ULAW_LUT[usize::from(raw[0])],
                    wav::ULAW_LUT[usize::from(raw[1])],
                ];
            }
        }
        (AiffEncoding::Ulaw, 8, 1) => {
            for (dst, &b) in out.iter_mut().zip(bytes.iter()) {
                let s = wav::ULAW_LUT[usize::from(b)];
                *dst = [s, s];
            }
        }
        _ => return Err(ImportError::Invalid("unsupported AIFF sample encoding")),
    }
    Ok(())
}

pub(super) fn decode_frame(frame: &[u8], format: AiffFormat) -> Result<[f32; 2], ImportError> {
    let mut out = [[0.0_f32; 2]; 1];
    decode_chunk_into(frame, format, &mut out)?;
    Ok(out[0])
}

fn read_exact_invalid<R: Read>(
    reader: &mut R,
    bytes: &mut [u8],
    reason: &'static str,
) -> Result<(), ImportError> {
    match reader.read_exact(bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(ImportError::Invalid(reason))
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

#[cfg(test)]
pub(crate) fn encode_ieee_extended_rate(rate: u32) -> [u8; 10] {
    if rate == 0 {
        return [0; 10];
    }
    let lz = rate.leading_zeros();
    let exp = (16383 + (31 - lz)) as u16;
    let mantissa = u64::from(rate) << (32 + lz);
    let mut out = [0_u8; 10];
    out[0..2].copy_from_slice(&exp.to_be_bytes());
    out[2..10].copy_from_slice(&mantissa.to_be_bytes());
    out
}
