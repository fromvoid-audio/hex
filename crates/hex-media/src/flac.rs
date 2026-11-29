//! Pure-Rust bounded RFC 9639 FLAC decoder and verified seekable frame reader.
//!
//! Supports mono and stereo at 8–192 kHz, 4–32 bits per sample, all four
//! subframe types (`CONSTANT`, `VERBATIM`, `FIXED` orders 0..=4, `LPC` orders
//! 1..=32), wasted bits, Rice / Rice2 entropy coding, independent and stereo
//! decorrelated (`left-side`, `right-side`, `mid-side`) channel assignments,
//! `SEEKTABLE` indexing, and CRC-8/CRC-16 frame integrity checks.
use crate::ImportError;
use hex_engine::{Audio, Frame};
use std::{
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    sync::atomic::AtomicBool,
};

const MIN_SAMPLE_RATE: u32 = 8_000;
const MAX_SAMPLE_RATE: u32 = 192_000;
const MAX_BLOCK_SIZE: usize = 65_535;
const MAX_SEEKPOINTS: usize = 4_096;
const MAX_SUBFRAME_ORDER: usize = 32;
/// Maximum raw byte read for a single FLAC frame (bounds malformed frames).
const MAX_FLAC_FRAME_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FlacSeekPoint {
    pub(super) sample_number: u64,
    pub(super) stream_offset: u64,
    pub(super) frame_samples: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FlacLayout {
    pub(super) min_block_size: u16,
    pub(super) max_block_size: u16,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) bits_per_sample: u16,
    pub(super) total_samples: u64,
    pub(super) first_frame_offset: u64,
    pub(super) seektable: Vec<FlacSeekPoint>,
}

/// Cached position and reusable decode buffers for streaming FLAC reads so
/// sequential reads continue in O(1) without rescanning from frame 0 or
/// re-allocating scratch buffers per window.
#[derive(Debug, Default)]
pub(super) struct FlacStreamCursor {
    pub(super) next_sample: u64,
    pub(super) next_offset: u64,
    pub(super) valid: bool,
    scratch: Option<FlacScratch>,
}

impl FlacStreamCursor {
    fn scratch_mut(&mut self, max_block_size: usize) -> Result<&mut FlacScratch, ImportError> {
        let needed = max_block_size.min(MAX_BLOCK_SIZE);
        let needs_alloc = self
            .scratch
            .as_ref()
            .is_none_or(|scratch| scratch.ch0.len() < needed || scratch.ch1.len() < needed);
        if needs_alloc {
            self.scratch = Some(FlacScratch::new(max_block_size)?);
        }
        self.scratch.as_mut().ok_or(ImportError::AllocationFailed)
    }
}

/// Scans `fLaC` header, mandatory `STREAMINFO`, and optional `SEEKTABLE`.
pub(super) fn scan<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header_limit: usize,
) -> Result<FlacLayout, ImportError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut magic = [0_u8; 4];
    read_exact_invalid(reader, &mut magic, "truncated FLAC magic")?;
    if &magic != b"fLaC" {
        return Err(ImportError::Invalid("missing fLaC header"));
    }

    let mut cursor = 4_u64;
    let mut block_count = 0_usize;
    let mut streaminfo: Option<(u16, u16, u32, u16, u16, u64)> = None;
    let mut seen_seektable = false;
    let mut seektable = Vec::new();

    loop {
        block_count = block_count
            .checked_add(1)
            .ok_or(ImportError::LimitExceeded("chunk headers"))?;
        if block_count > header_limit {
            return Err(ImportError::LimitExceeded("chunk headers"));
        }
        let header_end = cursor
            .checked_add(4)
            .ok_or(ImportError::Invalid("FLAC metadata offset overflow"))?;
        if header_end > file_len {
            return Err(ImportError::Invalid("truncated FLAC metadata block header"));
        }
        reader.seek(SeekFrom::Start(cursor))?;
        let mut hdr = [0_u8; 4];
        read_exact_invalid(reader, &mut hdr, "truncated FLAC metadata block header")?;
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        if block_type == 127 {
            return Err(ImportError::Invalid("invalid FLAC metadata block type 127"));
        }
        let length = (u64::from(hdr[1]) << 16) | (u64::from(hdr[2]) << 8) | u64::from(hdr[3]);
        let payload_end = header_end
            .checked_add(length)
            .ok_or(ImportError::Invalid("FLAC metadata length overflow"))?;
        if payload_end > file_len {
            return Err(ImportError::Invalid("FLAC metadata block exceeds file"));
        }

        if block_count == 1 {
            if block_type != 0 || length != 34 {
                return Err(ImportError::Invalid("missing or invalid FLAC STREAMINFO"));
            }
            let mut si = [0_u8; 34];
            read_exact_invalid(reader, &mut si, "truncated FLAC STREAMINFO")?;
            let min_bs = u16::from_be_bytes([si[0], si[1]]);
            let max_bs = u16::from_be_bytes([si[2], si[3]]);
            if min_bs < 16 || max_bs < min_bs {
                return Err(ImportError::Invalid("invalid FLAC block size bounds"));
            }
            let sample_rate =
                (u32::from(si[10]) << 12) | (u32::from(si[11]) << 4) | (u32::from(si[12]) >> 4);
            let channels = u16::from(((si[12] >> 1) & 0x07) + 1);
            let bits_per_sample = u16::from((((si[12] & 0x01) << 4) | (si[13] >> 4)) + 1);
            let total_samples = (u64::from(si[13] & 0x0F) << 32)
                | (u64::from(si[14]) << 24)
                | (u64::from(si[15]) << 16)
                | (u64::from(si[16]) << 8)
                | u64::from(si[17]);

            if channels != 1 && channels != 2 {
                return Err(ImportError::Invalid("only mono and stereo are supported"));
            }
            if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
                return Err(ImportError::Invalid(
                    "sample rate is outside 8 kHz..192 kHz",
                ));
            }
            if !(4..=32).contains(&bits_per_sample) {
                return Err(ImportError::Invalid("unsupported FLAC bit depth"));
            }
            if total_samples == 0 {
                return Err(ImportError::Invalid(
                    "FLAC stream with unknown total sample count is unsupported",
                ));
            }
            streaminfo = Some((
                min_bs,
                max_bs,
                sample_rate,
                channels,
                bits_per_sample,
                total_samples,
            ));
        } else if block_type == 0 {
            return Err(ImportError::Invalid("duplicate FLAC STREAMINFO block"));
        } else if block_type == 3 {
            if seen_seektable {
                return Err(ImportError::Invalid("duplicate FLAC SEEKTABLE block"));
            }
            seen_seektable = true;
            if !length.is_multiple_of(18) {
                return Err(ImportError::Invalid("invalid FLAC SEEKTABLE length"));
            }
            let count = usize::try_from(length / 18)
                .map_err(|_| ImportError::LimitExceeded("FLAC seektable"))?;
            let read_count = count.min(MAX_SEEKPOINTS);
            seektable
                .try_reserve(read_count)
                .map_err(|_| ImportError::AllocationFailed)?;
            let mut prev_sample: Option<u64> = None;
            let mut prev_offset: Option<u64> = None;
            let mut seen_placeholder = false;
            let mut entry = [0_u8; 18];
            for _ in 0..read_count {
                read_exact_invalid(reader, &mut entry, "truncated FLAC SEEKTABLE")?;
                let sample_number = u64::from_be_bytes([
                    entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
                ]);
                if sample_number == u64::MAX {
                    // Placeholder seekpoint; all subsequent seekpoints must also be placeholders.
                    seen_placeholder = true;
                    continue;
                }
                if seen_placeholder {
                    return Err(ImportError::Invalid(
                        "misordered FLAC SEEKTABLE placeholder",
                    ));
                }
                let stream_offset = u64::from_be_bytes([
                    entry[8], entry[9], entry[10], entry[11], entry[12], entry[13], entry[14],
                    entry[15],
                ]);
                let frame_samples = u16::from_be_bytes([entry[16], entry[17]]);
                if prev_sample.is_some_and(|prev| sample_number <= prev)
                    || prev_offset.is_some_and(|prev| stream_offset < prev)
                {
                    return Err(ImportError::Invalid("unsorted FLAC SEEKTABLE"));
                }
                prev_sample = Some(sample_number);
                prev_offset = Some(stream_offset);
                seektable.push(FlacSeekPoint {
                    sample_number,
                    stream_offset,
                    frame_samples,
                });
            }
        }

        cursor = payload_end;
        if is_last {
            break;
        }
    }

    let (min_block_size, max_block_size, sample_rate, channels, bits_per_sample, total_samples) =
        streaminfo.ok_or(ImportError::Invalid("missing FLAC STREAMINFO"))?;

    if cursor >= file_len {
        return Err(ImportError::Invalid("FLAC file contains no audio frames"));
    }

    Ok(FlacLayout {
        min_block_size,
        max_block_size,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
        first_frame_offset: cursor,
        seektable,
    })
}

/// Resident whole-file FLAC decode into stereo `f32`.
pub(super) fn decode(
    bytes: &[u8],
    max_frames: usize,
    cancel: &AtomicBool,
) -> Result<(Audio, u32, usize), ImportError> {
    let mut cursor = Cursor::new(bytes);
    let layout = scan(
        &mut cursor,
        bytes.len() as u64,
        crate::MAX_RESIDENT_HEADER_COUNT,
    )?;
    let frame_count = usize::try_from(layout.total_samples)
        .map_err(|_| ImportError::LimitExceeded("decoded frames"))?;
    if frame_count > max_frames {
        return Err(ImportError::LimitExceeded("decoded frames"));
    }

    let mut frames = Vec::new();
    frames
        .try_reserve_exact(frame_count)
        .map_err(|_| ImportError::AllocationFailed)?;

    let mut offset = usize::try_from(layout.first_frame_offset)
        .map_err(|_| ImportError::Invalid("FLAC offset exceeds address space"))?;
    let mut scratch = FlacScratch::new(usize::from(layout.max_block_size))?;
    let mut decoded_total = 0_u64;

    while decoded_total < layout.total_samples {
        crate::cancelled(cancel)?;
        if offset >= bytes.len() {
            return Err(ImportError::Invalid("truncated FLAC audio stream"));
        }
        let mut reader = SliceBitReader::new(&bytes[offset..]);
        let frame_info = decode_frame_into(&mut reader, &layout, &mut scratch)?;
        let consumed = reader.bytes_consumed();
        offset = offset
            .checked_add(consumed)
            .ok_or(ImportError::Invalid("FLAC frame offset overflow"))?;
        if frame_info.block_size == 0
            || decoded_total
                .checked_add(frame_info.block_size as u64)
                .is_none_or(|end| end > layout.total_samples)
        {
            return Err(ImportError::Invalid("FLAC frame count exceeds STREAMINFO"));
        }
        scratch.append_stereo_f32(
            &mut frames,
            frame_info.block_size,
            layout.channels,
            frame_info.bits_per_sample,
        );
        decoded_total += frame_info.block_size as u64;
    }

    let audio = Audio::new(layout.sample_rate, frames)
        .map_err(|_| ImportError::Invalid("decoded samples are not valid finite audio"))?;
    Ok((audio, layout.sample_rate, frame_count))
}

/// Random-access / streaming FLAC window read over any `Read + Seek` source
/// (including `VerifiedPageReader` so every raw page is SHA-256 verified).
pub(super) fn read_window<R: Read + Seek>(
    reader: &mut R,
    layout: &FlacLayout,
    stream_cursor: &mut FlacStreamCursor,
    file_len: u64,
    start_frame: u64,
    output: &mut [Frame],
    mut cancelled: impl FnMut() -> bool,
) -> Result<usize, ImportError> {
    if start_frame > layout.total_samples {
        return Err(ImportError::Invalid("window starts beyond source end"));
    }
    let available = layout.total_samples - start_frame;
    let requested = u64::try_from(output.len())
        .map_err(|_| ImportError::Invalid("requested frame count overflow"))?;
    let decode_count = usize::try_from(available.min(requested))
        .map_err(|_| ImportError::Invalid("window frame count exceeds address space"))?;
    if decode_count == 0 {
        return Ok(0);
    }
    let target_end = start_frame
        .checked_add(decode_count as u64)
        .ok_or(ImportError::Invalid("requested frame range overflow"))?;

    // Choose the best verified starting offset <= start_frame:
    // 1. Cached sequential cursor if it is <= start_frame (and closer than seektable)
    // 2. Latest SEEKTABLE entry <= start_frame
    // 3. first_frame_offset (sample 0)
    let mut pos_sample = 0_u64;
    let mut pos_offset = layout.first_frame_offset;

    if let Some(sp) = layout
        .seektable
        .iter()
        .rev()
        .find(|sp| sp.sample_number <= start_frame)
        && let Some(abs_offset) = layout.first_frame_offset.checked_add(sp.stream_offset)
        && abs_offset < file_len
    {
        pos_sample = sp.sample_number;
        pos_offset = abs_offset;
    }

    if stream_cursor.valid
        && stream_cursor.next_sample <= start_frame
        && stream_cursor.next_sample >= pos_sample
        && stream_cursor.next_offset < file_len
    {
        pos_sample = stream_cursor.next_sample;
        pos_offset = stream_cursor.next_offset;
    }

    let mut written = 0_usize;

    while written < decode_count {
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        if pos_offset >= file_len {
            return Err(ImportError::Invalid("truncated FLAC audio stream"));
        }
        reader.seek(SeekFrom::Start(pos_offset))?;
        let mut bit_reader = StreamBitReader::new(reader, file_len - pos_offset);
        let frame_info = {
            let scratch = stream_cursor.scratch_mut(usize::from(layout.max_block_size))?;
            decode_frame_into(&mut bit_reader, layout, scratch)?
        };
        let consumed = bit_reader.bytes_consumed();
        if consumed == 0 || frame_info.block_size == 0 {
            return Err(ImportError::Invalid("invalid zero-length FLAC frame"));
        }
        let frame_start = frame_info.sample_number.unwrap_or(pos_sample);
        let expected_pos = start_frame
            .checked_add(written as u64)
            .ok_or(ImportError::Invalid("requested frame range overflow"))?;
        if frame_start > expected_pos {
            stream_cursor.valid = false;
            return Err(ImportError::Invalid("FLAC frame stream has sample gap"));
        }
        let frame_end = frame_start
            .checked_add(frame_info.block_size as u64)
            .ok_or(ImportError::Invalid("FLAC sample position overflow"))?;
        if frame_end <= pos_sample {
            stream_cursor.valid = false;
            return Err(ImportError::Invalid(
                "FLAC frame sample position did not advance",
            ));
        }
        if frame_end > layout.total_samples {
            stream_cursor.valid = false;
            return Err(ImportError::Invalid("FLAC frame exceeds STREAMINFO"));
        }
        let next_offset = pos_offset
            .checked_add(consumed)
            .ok_or(ImportError::Invalid("FLAC offset overflow"))?;

        if frame_end > expected_pos && frame_start < target_end {
            let copy_start = expected_pos;
            let copy_end = target_end.min(frame_end);
            let local_start = (copy_start - frame_start) as usize;
            let local_len = (copy_end - copy_start) as usize;
            let dst_start = written;
            let scratch = stream_cursor.scratch_mut(usize::from(layout.max_block_size))?;
            scratch.write_stereo_f32(
                &mut output[dst_start..dst_start + local_len],
                local_start,
                layout.channels,
                frame_info.bits_per_sample,
            );
            written += local_len;
        }

        pos_sample = frame_end;
        pos_offset = next_offset;
        stream_cursor.next_sample = pos_sample;
        stream_cursor.next_offset = pos_offset;
        stream_cursor.valid = true;

        if frame_end >= target_end {
            break;
        }
    }

    if written != decode_count {
        stream_cursor.valid = false;
        return Err(ImportError::Invalid("truncated FLAC audio stream"));
    }

    Ok(decode_count)
}

// ---------------------------------------------------------------------------
// Core RFC 9639 Frame & Subframe Decoder
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct FlacScratch {
    ch0: Vec<i64>,
    ch1: Vec<i64>,
}

impl FlacScratch {
    fn new(max_block_size: usize) -> Result<Self, ImportError> {
        let cap = max_block_size.min(MAX_BLOCK_SIZE);
        let mut ch0 = Vec::new();
        ch0.try_reserve_exact(cap)
            .map_err(|_| ImportError::AllocationFailed)?;
        ch0.resize(cap, 0);
        let mut ch1 = Vec::new();
        ch1.try_reserve_exact(cap)
            .map_err(|_| ImportError::AllocationFailed)?;
        ch1.resize(cap, 0);
        Ok(Self { ch0, ch1 })
    }

    fn append_stereo_f32(&self, out: &mut Vec<Frame>, block_size: usize, channels: u16, bps: u16) {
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

    fn write_stereo_f32(&self, out: &mut [Frame], local_start: usize, channels: u16, bps: u16) {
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

struct DecodedFrameInfo {
    block_size: usize,
    bits_per_sample: u16,
    sample_number: Option<u64>,
}

trait BitSource {
    fn read_byte_raw(&mut self) -> Result<u8, ImportError>;
    fn read_bits(&mut self, n: u32) -> Result<u64, ImportError>;
    fn read_signed_bits(&mut self, n: u32) -> Result<i64, ImportError> {
        let raw = self.read_bits(n)?;
        Ok(sign_extend(raw, n))
    }
    fn read_unary(&mut self) -> Result<u32, ImportError>;
    fn decode_rice_samples(&mut self, param: u32, dst: &mut [i64]) -> Result<(), ImportError>;
    fn align_to_byte(&mut self) -> Result<(), ImportError>;
    fn crc8(&self) -> u8;
    fn crc16(&self) -> u16;
}

#[inline]
fn sign_extend(raw: u64, bits: u32) -> i64 {
    if bits == 0 {
        return 0;
    }
    if bits >= 64 {
        return raw as i64;
    }
    let shift = 64 - bits;
    ((raw << shift) as i64) >> shift
}

struct SliceBitReader<'a> {
    data: &'a [u8],
    limit: usize,
    pos: usize,
    /// Left-aligned bit buffer (MSB at bit 63); lower `64 - bits` bits are always zero.
    buf: u64,
    bits: u32,
    /// Frame header CRC-8; updated only by `read_byte_raw` (header/footer bytes).
    crc8: u8,
}

impl<'a> SliceBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            limit: data.len().min(MAX_FLAC_FRAME_BYTES),
            pos: 0,
            buf: 0,
            bits: 0,
            crc8: 0,
        }
    }

    fn bytes_consumed(&self) -> usize {
        self.pos
    }

    #[cold]
    fn eof_or_limit_error(&self) -> ImportError {
        if self.pos >= self.data.len() {
            ImportError::Invalid("truncated FLAC frame")
        } else {
            ImportError::LimitExceeded("FLAC frame bytes")
        }
    }

    #[inline]
    fn refill(&mut self) {
        if self.bits <= 32 && self.limit - self.pos >= 4 {
            let word = u32::from_be_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
            ]);
            self.buf |= u64::from(word) << (32 - self.bits);
            self.bits += 32;
            self.pos += 4;
            if self.bits <= 32 && self.limit - self.pos >= 4 {
                let word2 = u32::from_be_bytes([
                    self.data[self.pos],
                    self.data[self.pos + 1],
                    self.data[self.pos + 2],
                    self.data[self.pos + 3],
                ]);
                self.buf |= u64::from(word2) << (32 - self.bits);
                self.bits += 32;
                self.pos += 4;
            }
            return;
        }
        while self.bits <= 56 && self.pos < self.limit {
            self.buf |= u64::from(self.data[self.pos]) << (56 - self.bits);
            self.bits += 8;
            self.pos += 1;
        }
    }

    #[cold]
    fn read_bits_slow(&mut self, mut n: u32) -> Result<u64, ImportError> {
        let mut result = 0_u64;
        if self.bits > 0 {
            let take = self.bits;
            result = self.buf >> (64 - take);
            n -= take;
            self.buf = 0;
            self.bits = 0;
        }
        while n > 0 {
            self.refill();
            if self.bits == 0 {
                return Err(self.eof_or_limit_error());
            }
            let take = n.min(self.bits);
            let chunk = self.buf >> (64 - take);
            self.bits -= take;
            self.buf = if take == 64 { 0 } else { self.buf << take };
            result = if take == 64 {
                chunk
            } else {
                (result << take) | chunk
            };
            n -= take;
        }
        Ok(result)
    }
}

impl BitSource for SliceBitReader<'_> {
    #[inline]
    fn read_byte_raw(&mut self) -> Result<u8, ImportError> {
        debug_assert_eq!(self.bits, 0);
        if self.pos >= self.limit {
            return Err(self.eof_or_limit_error());
        }
        let b = self.data[self.pos];
        self.pos += 1;
        self.crc8 = update_crc8(self.crc8, b);
        Ok(b)
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u64, ImportError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bits >= n {
            let val = self.buf >> (64 - n);
            self.bits -= n;
            self.buf = if n == 64 { 0 } else { self.buf << n };
            return Ok(val);
        }
        self.read_bits_slow(n)
    }

    #[inline]
    fn read_unary(&mut self) -> Result<u32, ImportError> {
        let mut count = 0_u32;
        loop {
            if self.buf != 0 {
                let z = self.buf.leading_zeros();
                let consume = z + 1;
                self.bits -= consume;
                self.buf = if consume == 64 {
                    0
                } else {
                    self.buf << consume
                };
                count = count
                    .checked_add(z)
                    .ok_or(ImportError::Invalid("FLAC unary residual overflow"))?;
                if count > 1 << 20 {
                    return Err(ImportError::Invalid("FLAC unary residual exceeds bound"));
                }
                return Ok(count);
            }
            count = count
                .checked_add(self.bits)
                .ok_or(ImportError::Invalid("FLAC unary residual overflow"))?;
            if count > 1 << 20 {
                return Err(ImportError::Invalid("FLAC unary residual exceeds bound"));
            }
            self.bits = 0;
            self.refill();
            if self.bits == 0 {
                return Err(self.eof_or_limit_error());
            }
        }
    }

    fn decode_rice_samples(&mut self, param: u32, dst: &mut [i64]) -> Result<(), ImportError> {
        if self.bits == 0 {
            self.refill();
        }
        let mut buf = self.buf;
        let mut bits = self.bits;
        let mut pos = self.pos;
        let data = &self.data[..self.limit];
        let limit = data.len();

        if param == 0 {
            for slot in dst {
                if bits <= 32 && pos + 4 <= limit {
                    let word = u32::from_be_bytes([
                        data[pos],
                        data[pos + 1],
                        data[pos + 2],
                        data[pos + 3],
                    ]);
                    buf |= u64::from(word) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1;
                if total <= bits {
                    buf = if total == 64 { 0 } else { buf << total };
                    bits -= total;
                    let folded = u64::from(z);
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                } else {
                    self.buf = buf;
                    self.bits = bits;
                    self.pos = pos;
                    let folded = u64::from(self.read_unary()?);
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                    buf = self.buf;
                    bits = self.bits;
                    pos = self.pos;
                }
            }
        } else {
            let rem_shift = 64 - param;
            for slot in dst {
                if bits <= 32 && pos + 4 <= limit {
                    let word = u32::from_be_bytes([
                        data[pos],
                        data[pos + 1],
                        data[pos + 2],
                        data[pos + 3],
                    ]);
                    buf |= u64::from(word) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1 + param;
                if total <= bits {
                    let r = (buf << (z + 1)) >> rem_shift;
                    buf = if total == 64 { 0 } else { buf << total };
                    bits -= total;
                    let folded = (u64::from(z) << param) | r;
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                } else {
                    self.buf = buf;
                    self.bits = bits;
                    self.pos = pos;
                    let q = u64::from(self.read_unary()?);
                    let r = self.read_bits(param)?;
                    let folded = (q << param) | r;
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                    buf = self.buf;
                    bits = self.bits;
                    pos = self.pos;
                }
            }
        }
        self.buf = buf;
        self.bits = bits;
        self.pos = pos;
        Ok(())
    }

    fn align_to_byte(&mut self) -> Result<(), ImportError> {
        let rem = self.bits & 7;
        if rem > 0 {
            if (self.buf >> (64 - rem)) != 0 {
                return Err(ImportError::Invalid("non-zero FLAC frame padding bits"));
            }
            self.buf <<= rem;
            self.bits -= rem;
        }
        let whole_bytes = (self.bits >> 3) as usize;
        self.pos -= whole_bytes;
        self.buf = 0;
        self.bits = 0;
        Ok(())
    }

    fn crc8(&self) -> u8 {
        self.crc8
    }

    fn crc16(&self) -> u16 {
        debug_assert_eq!(self.bits, 0);
        crc16_slice(0, &self.data[..self.pos])
    }
}

struct StreamBitReader<'a, R: Read> {
    reader: &'a mut R,
    remaining: u64,
    consumed_before_chunk: u64,
    chunk: [u8; 4096],
    chunk_pos: usize,
    chunk_len: usize,
    chunk_crc_start: usize,
    /// Left-aligned bit buffer (MSB at bit 63); lower `64 - bits` bits are always zero.
    /// Invariant: `refill_chunk` is only called when `self.bits == 0`, so every unread
    /// whole byte in `buf` always lives in the current `chunk[0..chunk_pos]`.
    buf: u64,
    bits: u32,
    crc8: u8,
    crc16: u16,
}

impl<'a, R: Read> StreamBitReader<'a, R> {
    fn new(reader: &'a mut R, remaining: u64) -> Self {
        Self {
            reader,
            remaining,
            consumed_before_chunk: 0,
            chunk: [0_u8; 4096],
            chunk_pos: 0,
            chunk_len: 0,
            chunk_crc_start: 0,
            buf: 0,
            bits: 0,
            crc8: 0,
            crc16: 0,
        }
    }

    fn bytes_consumed(&self) -> u64 {
        debug_assert_eq!(self.bits, 0);
        self.consumed_before_chunk + self.chunk_pos as u64
    }

    #[inline]
    fn chunk_limit(&self) -> usize {
        let cap = (MAX_FLAC_FRAME_BYTES as u64).saturating_sub(self.consumed_before_chunk);
        self.chunk_len
            .min(usize::try_from(cap).unwrap_or(self.chunk_len))
    }

    fn refill_chunk(&mut self) -> Result<(), ImportError> {
        debug_assert_eq!(self.bits, 0);
        if self.consumed_before_chunk + self.chunk_pos as u64 >= MAX_FLAC_FRAME_BYTES as u64 {
            return Err(ImportError::LimitExceeded("FLAC frame bytes"));
        }
        if self.chunk_crc_start < self.chunk_pos {
            self.crc16 = crc16_slice(
                self.crc16,
                &self.chunk[self.chunk_crc_start..self.chunk_pos],
            );
        }
        self.consumed_before_chunk += self.chunk_pos as u64;
        self.chunk_pos = 0;
        self.chunk_crc_start = 0;
        self.chunk_len = 0;
        if self.remaining == 0 {
            return Err(ImportError::Invalid("truncated FLAC frame"));
        }
        let to_read = usize::try_from(self.remaining.min(self.chunk.len() as u64))
            .unwrap_or(self.chunk.len());
        let n = self.reader.read(&mut self.chunk[..to_read])?;
        if n == 0 {
            return Err(ImportError::Invalid("truncated FLAC frame"));
        }
        self.chunk_len = n;
        self.remaining -= n as u64;
        Ok(())
    }

    #[inline]
    fn refill_from_chunk(&mut self) {
        let limit = self.chunk_limit();
        if self.bits <= 32 && limit - self.chunk_pos >= 4 {
            let word = u32::from_be_bytes([
                self.chunk[self.chunk_pos],
                self.chunk[self.chunk_pos + 1],
                self.chunk[self.chunk_pos + 2],
                self.chunk[self.chunk_pos + 3],
            ]);
            self.buf |= u64::from(word) << (32 - self.bits);
            self.bits += 32;
            self.chunk_pos += 4;
            if self.bits <= 32 && limit - self.chunk_pos >= 4 {
                let word2 = u32::from_be_bytes([
                    self.chunk[self.chunk_pos],
                    self.chunk[self.chunk_pos + 1],
                    self.chunk[self.chunk_pos + 2],
                    self.chunk[self.chunk_pos + 3],
                ]);
                self.buf |= u64::from(word2) << (32 - self.bits);
                self.bits += 32;
                self.chunk_pos += 4;
            }
            return;
        }
        while self.bits <= 56 && self.chunk_pos < limit {
            self.buf |= u64::from(self.chunk[self.chunk_pos]) << (56 - self.bits);
            self.bits += 8;
            self.chunk_pos += 1;
        }
    }

    #[inline]
    fn refill_empty(&mut self) -> Result<(), ImportError> {
        debug_assert_eq!(self.bits, 0);
        self.refill_from_chunk();
        if self.bits == 0 {
            self.refill_chunk()?;
            self.refill_from_chunk();
        }
        Ok(())
    }

    #[cold]
    fn read_bits_slow(&mut self, mut n: u32) -> Result<u64, ImportError> {
        let mut result = 0_u64;
        if self.bits > 0 {
            let take = self.bits;
            result = self.buf >> (64 - take);
            n -= take;
            self.buf = 0;
            self.bits = 0;
        }
        while n > 0 {
            self.refill_empty()?;
            let take = n.min(self.bits);
            let chunk = self.buf >> (64 - take);
            self.bits -= take;
            self.buf = if take == 64 { 0 } else { self.buf << take };
            result = if take == 64 {
                chunk
            } else {
                (result << take) | chunk
            };
            n -= take;
        }
        Ok(result)
    }
}

impl<R: Read> BitSource for StreamBitReader<'_, R> {
    #[inline]
    fn read_byte_raw(&mut self) -> Result<u8, ImportError> {
        debug_assert_eq!(self.bits, 0);
        if self.consumed_before_chunk + self.chunk_pos as u64 >= MAX_FLAC_FRAME_BYTES as u64 {
            return Err(ImportError::LimitExceeded("FLAC frame bytes"));
        }
        if self.chunk_pos == self.chunk_len {
            self.refill_chunk()?;
        }
        let b = self.chunk[self.chunk_pos];
        self.chunk_pos += 1;
        self.crc8 = update_crc8(self.crc8, b);
        Ok(b)
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u64, ImportError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bits >= n {
            let val = self.buf >> (64 - n);
            self.bits -= n;
            self.buf = if n == 64 { 0 } else { self.buf << n };
            return Ok(val);
        }
        self.read_bits_slow(n)
    }

    #[inline]
    fn read_unary(&mut self) -> Result<u32, ImportError> {
        let mut count = 0_u32;
        loop {
            if self.buf != 0 {
                let z = self.buf.leading_zeros();
                let consume = z + 1;
                self.bits -= consume;
                self.buf = if consume == 64 {
                    0
                } else {
                    self.buf << consume
                };
                count = count
                    .checked_add(z)
                    .ok_or(ImportError::Invalid("FLAC unary residual overflow"))?;
                if count > 1 << 20 {
                    return Err(ImportError::Invalid("FLAC unary residual exceeds bound"));
                }
                return Ok(count);
            }
            count = count
                .checked_add(self.bits)
                .ok_or(ImportError::Invalid("FLAC unary residual overflow"))?;
            if count > 1 << 20 {
                return Err(ImportError::Invalid("FLAC unary residual exceeds bound"));
            }
            self.bits = 0;
            self.refill_empty()?;
        }
    }

    fn decode_rice_samples(&mut self, param: u32, dst: &mut [i64]) -> Result<(), ImportError> {
        if self.bits == 0 {
            self.refill_from_chunk();
        }
        let mut buf = self.buf;
        let mut bits = self.bits;
        let mut pos = self.chunk_pos;
        let mut limit = self.chunk_limit();

        if param == 0 {
            for slot in dst {
                if bits <= 32 && pos + 4 <= limit {
                    let word = u32::from_be_bytes([
                        self.chunk[pos],
                        self.chunk[pos + 1],
                        self.chunk[pos + 2],
                        self.chunk[pos + 3],
                    ]);
                    buf |= u64::from(word) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1;
                if total <= bits {
                    buf = if total == 64 { 0 } else { buf << total };
                    bits -= total;
                    let folded = u64::from(z);
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                } else {
                    self.buf = buf;
                    self.bits = bits;
                    self.chunk_pos = pos;
                    let folded = u64::from(self.read_unary()?);
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                    buf = self.buf;
                    bits = self.bits;
                    pos = self.chunk_pos;
                    limit = self.chunk_limit();
                }
            }
        } else {
            let rem_shift = 64 - param;
            for slot in dst {
                if bits <= 32 && pos + 4 <= limit {
                    let word = u32::from_be_bytes([
                        self.chunk[pos],
                        self.chunk[pos + 1],
                        self.chunk[pos + 2],
                        self.chunk[pos + 3],
                    ]);
                    buf |= u64::from(word) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1 + param;
                if total <= bits {
                    let r = (buf << (z + 1)) >> rem_shift;
                    buf = if total == 64 { 0 } else { buf << total };
                    bits -= total;
                    let folded = (u64::from(z) << param) | r;
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                } else {
                    self.buf = buf;
                    self.bits = bits;
                    self.chunk_pos = pos;
                    let q = u64::from(self.read_unary()?);
                    let r = self.read_bits(param)?;
                    let folded = (q << param) | r;
                    *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                    buf = self.buf;
                    bits = self.bits;
                    pos = self.chunk_pos;
                    limit = self.chunk_limit();
                }
            }
        }
        self.buf = buf;
        self.bits = bits;
        self.chunk_pos = pos;
        Ok(())
    }

    fn align_to_byte(&mut self) -> Result<(), ImportError> {
        let rem = self.bits & 7;
        if rem > 0 {
            if (self.buf >> (64 - rem)) != 0 {
                return Err(ImportError::Invalid("non-zero FLAC frame padding bits"));
            }
            self.buf <<= rem;
            self.bits -= rem;
        }
        let whole_bytes = (self.bits >> 3) as usize;
        self.chunk_pos -= whole_bytes;
        self.buf = 0;
        self.bits = 0;
        if self.chunk_crc_start < self.chunk_pos {
            self.crc16 = crc16_slice(
                self.crc16,
                &self.chunk[self.chunk_crc_start..self.chunk_pos],
            );
            self.chunk_crc_start = self.chunk_pos;
        }
        Ok(())
    }

    fn crc8(&self) -> u8 {
        self.crc8
    }

    fn crc16(&self) -> u16 {
        debug_assert_eq!(self.bits, 0);
        debug_assert_eq!(self.chunk_crc_start, self.chunk_pos);
        self.crc16
    }
}

fn decode_frame_into(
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
    if block_size == 0 || block_size > usize::from(layout.max_block_size) {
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

    bits.align_to_byte()?;
    let expected_crc16 = bits.crc16();
    let crc_hi = u16::from(bits.read_byte_raw()?);
    let crc_lo = u16::from(bits.read_byte_raw()?);
    let stored_crc16 = (crc_hi << 8) | crc_lo;
    if stored_crc16 != expected_crc16 {
        return Err(ImportError::Invalid("FLAC frame footer CRC-16 mismatch"));
    }

    let sample_number = if variable_block_size {
        Some(coded_num)
    } else if layout.min_block_size == layout.max_block_size {
        coded_num.checked_mul(u64::from(layout.min_block_size))
    } else {
        None
    };

    Ok(DecodedFrameInfo {
        block_size,
        bits_per_sample: frame_bps,
        sample_number,
    })
}

fn reconstruct_mid_side(ch0: &mut [i64], ch1: &mut [i64]) {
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

    if wasted > 0 {
        for sample in &mut out[..block_size] {
            *sample <<= wasted;
        }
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

fn restore_fixed(order: usize, out: &mut [i64]) {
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

fn restore_lpc(order: usize, coeffs: &[i64], shift: u32, out: &mut [i64]) {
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

fn read_utf8_u64(bits: &mut impl BitSource) -> Result<u64, ImportError> {
    let first = bits.read_byte_raw()?;
    if first & 0x80 == 0 {
        return Ok(u64::from(first));
    }
    let ones = first.leading_ones();
    if !(2..=7).contains(&ones) {
        return Err(ImportError::Invalid("invalid FLAC UTF-8 coded number"));
    }
    let mask = if ones == 7 {
        0
    } else {
        (1_u8 << (7 - ones)) - 1
    };
    let mut val = u64::from(first & mask);
    for _ in 1..ones {
        let cont = bits.read_byte_raw()?;
        if (cont & 0xC0) != 0x80 {
            return Err(ImportError::Invalid("invalid FLAC UTF-8 continuation byte"));
        }
        val = (val << 6) | u64::from(cont & 0x3F);
    }
    Ok(val)
}

const CRC8_TABLE: [u8; 256] = {
    let mut table = [0_u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// 4-way slicing-by-4 lookup tables for CRC-16/UMTS (polynomial `0x8005`, MSB-first).
/// `CRC16_TABLES[0]` is the standard 1-byte table; `CRC16_TABLES[k]` advances by `k` zero bytes.
const CRC16_TABLES: [[u16; 256]; 4] = {
    let mut tables = [[0_u16; 256]; 4];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1;
    while t < 4 {
        let mut idx = 0;
        while idx < 256 {
            let prev = tables[t - 1][idx];
            tables[t][idx] = (prev << 8) ^ tables[0][(prev >> 8) as usize];
            idx += 1;
        }
        t += 1;
    }
    tables
};

#[inline]
fn update_crc8(crc: u8, byte: u8) -> u8 {
    CRC8_TABLE[usize::from(crc ^ byte)]
}

#[inline]
fn update_crc16(crc: u16, byte: u8) -> u16 {
    (crc << 8) ^ CRC16_TABLES[0][usize::from(((crc >> 8) as u8) ^ byte)]
}

#[inline]
fn crc16_slice(mut crc: u16, bytes: &[u8]) -> u16 {
    let chunks = bytes.chunks_exact(4);
    let rem = chunks.remainder();
    for chunk in chunks {
        crc = CRC16_TABLES[3][usize::from(((crc >> 8) as u8) ^ chunk[0])]
            ^ CRC16_TABLES[2][usize::from((crc as u8) ^ chunk[1])]
            ^ CRC16_TABLES[1][usize::from(chunk[2])]
            ^ CRC16_TABLES[0][usize::from(chunk[3])];
    }
    for &byte in rem {
        crc = update_crc16(crc, byte);
    }
    crc
}

fn read_exact_invalid<R: Read>(
    reader: &mut R,
    bytes: &mut [u8],
    reason: &'static str,
) -> Result<(), ImportError> {
    match reader.read_exact(bytes) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Err(ImportError::Invalid(reason))
        }
        Err(error) => Err(ImportError::Io(error)),
    }
}

/// Default FLAC frame block size emitted by [`FlacStreamWriter`].
pub const FLAC_DEFAULT_BLOCK_SIZE: usize = 4096;

/// Pure-Rust streaming RFC 9639 FLAC encoder for bounded control-side export.
///
/// Writes a canonical `fLaC` marker, a 34-byte `STREAMINFO` block with exact
/// `total_samples`, a bounded RFC 9639 `SEEKTABLE` metadata block (patched in
/// [`Self::finish`] so re-imported Hex FLAC exports seek in O(1)/bounded frame
/// steps), and variable-blocksize frames (`0xF9` + 36-bit UTF-8 sample
/// position) with CRC-8/CRC-16 frame integrity checks. Each subframe picks the
/// smallest valid encoding among `CONSTANT`, `FIXED` order 1 (Rice2), and
/// `VERBATIM` so output is always lossless and never expands past verbatim.
pub struct FlacStreamWriter<W: Write + Seek> {
    writer: W,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    block_size: usize,
    total_samples: u64,
    written_samples: u64,
    bytes_written: u64,
    audio_bytes_written: u64,
    frames_written: u64,
    start_pos: u64,
    seektable_payload_pos: u64,
    seekpoint_slots: usize,
    seekpoint_stride_frames: u64,
    seekpoints: Vec<FlacSeekPoint>,
    left: Vec<i32>,
    right: Vec<i32>,
    folded_scratch: Vec<u64>,
    frame_buf: Vec<u8>,
}

#[inline]
fn sample_in_range(sample: i32, bits_per_sample: u16) -> bool {
    match bits_per_sample {
        16 => (i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&sample),
        24 => (-(1_i32 << 23)..=((1_i32 << 23) - 1)).contains(&sample),
        _ => false,
    }
}

impl<W: Write + Seek> FlacStreamWriter<W> {
    /// Start a new FLAC stream with exact known `total_samples` (must be >= 1
    /// to match `flac::scan`'s contract).
    pub fn new(
        mut writer: W,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        total_samples: u64,
    ) -> Result<Self, ImportError> {
        if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
            return Err(ImportError::Invalid("unsupported FLAC sample rate"));
        }
        if channels != 1 && channels != 2 {
            return Err(ImportError::Invalid(
                "FLAC encoder supports mono or stereo only",
            ));
        }
        if bits_per_sample != 16 && bits_per_sample != 24 {
            return Err(ImportError::Invalid(
                "FLAC encoder supports 16-bit or 24-bit PCM",
            ));
        }
        if total_samples == 0 {
            return Err(ImportError::Invalid(
                "FLAC encoder requires at least one sample",
            ));
        }
        if total_samples >= (1_u64 << 36) {
            return Err(ImportError::Invalid(
                "FLAC total samples exceeds 36-bit STREAMINFO limit",
            ));
        }
        let block_size = FLAC_DEFAULT_BLOCK_SIZE;
        let total_frames = total_samples.div_ceil(block_size as u64).max(1);
        let seekpoint_stride_frames = total_frames.div_ceil(MAX_SEEKPOINTS as u64).max(1);
        let seekpoint_slots = usize::try_from(total_frames.div_ceil(seekpoint_stride_frames))
            .map_err(|_| ImportError::LimitExceeded("FLAC seektable"))?
            .clamp(1, MAX_SEEKPOINTS);
        let seektable_len = seekpoint_slots
            .checked_mul(18)
            .ok_or(ImportError::LimitExceeded("FLAC seektable"))?;
        if seektable_len > 0x00FF_FFFF {
            return Err(ImportError::LimitExceeded("FLAC seektable"));
        }

        let start_pos = writer.stream_position()?;
        let mut header = [0_u8; 46];
        header[0..4].copy_from_slice(b"fLaC");
        // Non-last metadata block (0x00) | STREAMINFO (0), length = 34.
        header[4] = 0x00;
        header[5] = 0;
        header[6] = 0;
        header[7] = 34;
        let min_bs: u16 = 16;
        let max_bs: u16 = block_size as u16;
        header[8..10].copy_from_slice(&min_bs.to_be_bytes());
        header[10..12].copy_from_slice(&max_bs.to_be_bytes());
        // Min/max frame size unknown (0).
        let ch = u32::from(channels - 1);
        let bps = u32::from(bits_per_sample - 1);
        header[18] = (sample_rate >> 12) as u8;
        header[19] = ((sample_rate >> 4) & 0xFF) as u8;
        header[20] = (((sample_rate & 0x0F) << 4) | (ch << 1) | (bps >> 4)) as u8;
        header[21] = (((bps & 0x0F) << 4) as u8) | (((total_samples >> 32) & 0x0F) as u8);
        header[22..26].copy_from_slice(&(total_samples as u32).to_be_bytes());
        // Bytes 26..42 remain zero (MD5 unset).
        // Last metadata block (0x80) | SEEKTABLE (3), length = seekpoint_slots * 18.
        header[42] = 0x80 | 3;
        header[43] = ((seektable_len >> 16) & 0xFF) as u8;
        header[44] = ((seektable_len >> 8) & 0xFF) as u8;
        header[45] = (seektable_len & 0xFF) as u8;
        writer.write_all(&header)?;

        let seektable_payload_pos = start_pos
            .checked_add(header.len() as u64)
            .ok_or(ImportError::Invalid("FLAC header offset overflow"))?;
        let placeholder = [
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        for _ in 0..seekpoint_slots {
            writer.write_all(&placeholder)?;
        }
        let header_bytes = (header.len() as u64)
            .checked_add(seektable_len as u64)
            .ok_or(ImportError::Invalid("FLAC header byte count overflow"))?;

        let mut seekpoints = Vec::new();
        seekpoints
            .try_reserve_exact(seekpoint_slots)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut left = Vec::new();
        left.try_reserve_exact(block_size)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut right = Vec::new();
        if channels == 2 {
            right
                .try_reserve_exact(block_size)
                .map_err(|_| ImportError::AllocationFailed)?;
        }
        let mut folded_scratch = Vec::new();
        folded_scratch
            .try_reserve_exact(block_size)
            .map_err(|_| ImportError::AllocationFailed)?;
        let frame_cap = block_size
            .saturating_mul(usize::from(channels))
            .saturating_mul(usize::from(bits_per_sample / 8))
            .saturating_add(64);
        let mut frame_buf = Vec::new();
        frame_buf
            .try_reserve_exact(frame_cap)
            .map_err(|_| ImportError::AllocationFailed)?;

        Ok(Self {
            writer,
            sample_rate,
            channels,
            bits_per_sample,
            block_size,
            total_samples,
            written_samples: 0,
            bytes_written: header_bytes,
            audio_bytes_written: 0,
            frames_written: 0,
            start_pos,
            seektable_payload_pos,
            seekpoint_slots,
            seekpoint_stride_frames,
            seekpoints,
            left,
            right,
            folded_scratch,
            frame_buf,
        })
    }

    /// Total encoded bytes written to the underlying writer so far.
    pub const fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Write interleaved stereo integer samples (signed 16-bit or 24-bit values).
    /// Validates every sample against the configured `bits_per_sample` range
    /// before mutating writer state so out-of-range inputs are rejected cleanly.
    pub fn write_stereo_frames(&mut self, frames: &[[i32; 2]]) -> Result<(), ImportError> {
        if self.channels != 2 {
            return Err(ImportError::Invalid(
                "stereo write on non-stereo FLAC stream",
            ));
        }
        let count = u64::try_from(frames.len())
            .map_err(|_| ImportError::Invalid("FLAC frame count overflow"))?;
        let pending = self
            .written_samples
            .checked_add(self.left.len() as u64)
            .and_then(|n| n.checked_add(count))
            .ok_or(ImportError::Invalid("FLAC sample count overflow"))?;
        if pending > self.total_samples {
            return Err(ImportError::Invalid(
                "FLAC write exceeds declared STREAMINFO total",
            ));
        }
        let bps = self.bits_per_sample;
        for &[l, r] in frames {
            if !sample_in_range(l, bps) || !sample_in_range(r, bps) {
                return Err(ImportError::Invalid(
                    "FLAC sample exceeds configured bit depth",
                ));
            }
        }
        let mut rest = frames;
        while !rest.is_empty() {
            let space = self.block_size - self.left.len();
            let take = space.min(rest.len());
            let (chunk, tail) = rest.split_at(take);
            self.left.extend(chunk.iter().map(|&[l, _]| l));
            self.right.extend(chunk.iter().map(|&[_, r]| r));
            if self.left.len() == self.block_size {
                self.flush_block()?;
            }
            rest = tail;
        }
        Ok(())
    }

    /// Flush any remaining buffered samples, finalize the reserved `SEEKTABLE`,
    /// and verify that exact `total_samples` were written, returning the inner
    /// writer positioned at EOF and final total encoded byte count.
    pub fn finish(mut self) -> Result<(W, u64), ImportError> {
        if !self.left.is_empty() {
            self.flush_block()?;
        }
        if self.written_samples != self.total_samples {
            return Err(ImportError::Invalid(
                "FLAC stream finished before declared STREAMINFO total",
            ));
        }
        let end_pos = self
            .start_pos
            .checked_add(self.bytes_written)
            .ok_or(ImportError::Invalid("FLAC end offset overflow"))?;
        self.writer
            .seek(SeekFrom::Start(self.seektable_payload_pos))?;
        let mut entry = [0_u8; 18];
        for sp in &self.seekpoints {
            entry[0..8].copy_from_slice(&sp.sample_number.to_be_bytes());
            entry[8..16].copy_from_slice(&sp.stream_offset.to_be_bytes());
            entry[16..18].copy_from_slice(&sp.frame_samples.to_be_bytes());
            self.writer.write_all(&entry)?;
        }
        let placeholder = [
            0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        for _ in self.seekpoints.len()..self.seekpoint_slots {
            self.writer.write_all(&placeholder)?;
        }
        self.writer.seek(SeekFrom::Start(end_pos))?;
        Ok((self.writer, self.bytes_written))
    }

    fn flush_block(&mut self) -> Result<(), ImportError> {
        let bs = self.left.len();
        if bs == 0 {
            return Ok(());
        }
        let sample_index = self.written_samples;
        let frame_offset = self.audio_bytes_written;
        self.frame_buf.clear();
        encode_flac_frame_into(
            &mut self.frame_buf,
            &mut self.folded_scratch,
            self.sample_rate,
            self.channels,
            self.bits_per_sample,
            sample_index,
            &self.left,
            if self.channels == 2 {
                Some(&self.right)
            } else {
                None
            },
        )?;
        self.writer.write_all(&self.frame_buf)?;
        if self
            .frames_written
            .is_multiple_of(self.seekpoint_stride_frames)
            && self.seekpoints.len() < self.seekpoint_slots
        {
            self.seekpoints.push(FlacSeekPoint {
                sample_number: sample_index,
                stream_offset: frame_offset,
                frame_samples: bs as u16,
            });
        }
        let frame_len = self.frame_buf.len() as u64;
        self.audio_bytes_written = self
            .audio_bytes_written
            .checked_add(frame_len)
            .ok_or(ImportError::Invalid("FLAC byte count overflow"))?;
        self.bytes_written = self
            .bytes_written
            .checked_add(frame_len)
            .ok_or(ImportError::Invalid("FLAC byte count overflow"))?;
        self.written_samples = self
            .written_samples
            .checked_add(bs as u64)
            .ok_or(ImportError::Invalid("FLAC sample count overflow"))?;
        self.frames_written = self
            .frames_written
            .checked_add(1)
            .ok_or(ImportError::Invalid("FLAC frame count overflow"))?;
        self.left.clear();
        self.right.clear();
        Ok(())
    }
}

struct FlacBitWriter<'a> {
    bytes: &'a mut Vec<u8>,
    /// Right-aligned bit accumulator (`0..64` active bits in LSBs).
    buf: u64,
    bits: u32,
}

impl<'a> FlacBitWriter<'a> {
    fn new(bytes: &'a mut Vec<u8>) -> Self {
        Self {
            bytes,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn push_byte(&mut self, b: u8) {
        debug_assert_eq!(self.bits, 0);
        self.bytes.push(b);
    }

    #[inline]
    fn push_bits_clean(&mut self, val: u64, n: u32) {
        let total = self.bits + n;
        if total < 64 {
            self.buf = (self.buf << n) | val;
            self.bits = total;
        } else {
            let shift = total - 64;
            let fill = 64 - self.bits;
            let hi = if fill == 64 { 0 } else { self.buf << fill };
            let top = hi | (val >> shift);
            self.bytes.extend_from_slice(&top.to_be_bytes());
            self.bits = shift;
            self.buf = if shift == 0 {
                0
            } else {
                val & ((1_u64 << shift) - 1)
            };
        }
    }

    #[inline]
    fn push_bits(&mut self, val: u64, n: u32) {
        if n == 0 {
            return;
        }
        debug_assert!(n <= 64);
        let masked = if n == 64 {
            val
        } else {
            val & ((1_u64 << n) - 1)
        };
        self.push_bits_clean(masked, n);
    }

    #[inline]
    fn push_unary(&mut self, q: u32) {
        let mut remaining = q;
        while remaining >= 63 {
            self.push_bits_clean(0, 63);
            remaining -= 63;
        }
        self.push_bits_clean(1, remaining + 1);
    }

    #[inline]
    fn push_rice(&mut self, q: u32, r: u64, param: u32) {
        let total_bits = q.saturating_add(1).saturating_add(param);
        if total_bits <= 64 {
            let code = (1_u64 << param) | r;
            self.push_bits_clean(code, total_bits);
        } else {
            self.push_unary(q);
            if param > 0 {
                self.push_bits_clean(r, param);
            }
        }
    }

    fn align(&mut self) {
        if self.bits == 0 {
            return;
        }
        let rem = self.bits & 7;
        if rem > 0 {
            let pad = 8 - rem;
            self.buf <<= pad;
            self.bits += pad;
        }
        let byte_count = (self.bits >> 3) as usize;
        let shifted = if self.bits == 64 {
            self.buf
        } else {
            self.buf << (64 - self.bits)
        };
        let bytes = shifted.to_be_bytes();
        self.bytes.extend_from_slice(&bytes[..byte_count]);
        self.buf = 0;
        self.bits = 0;
    }
}

fn push_utf8_coded_number(w: &mut FlacBitWriter<'_>, num: u64) -> Result<(), ImportError> {
    if num < 0x80 {
        w.push_byte(num as u8);
    } else if num < 0x800 {
        w.push_byte(0xC0 | ((num >> 6) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < 0x10000 {
        w.push_byte(0xE0 | ((num >> 12) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < 0x20_0000 {
        w.push_byte(0xF0 | ((num >> 18) as u8));
        w.push_byte(0x80 | (((num >> 12) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < 0x400_0000 {
        w.push_byte(0xF8 | ((num >> 24) as u8));
        w.push_byte(0x80 | (((num >> 18) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 12) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < 0x8000_0000 {
        w.push_byte(0xFC | ((num >> 30) as u8));
        w.push_byte(0x80 | (((num >> 24) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 18) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 12) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else if num < (1_u64 << 36) {
        w.push_byte(0xFE);
        w.push_byte(0x80 | (((num >> 30) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 24) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 18) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 12) & 0x3F) as u8));
        w.push_byte(0x80 | (((num >> 6) & 0x3F) as u8));
        w.push_byte(0x80 | ((num & 0x3F) as u8));
    } else {
        return Err(ImportError::Invalid(
            "FLAC sample number exceeds 36-bit limit",
        ));
    }
    Ok(())
}

fn encode_subframe(
    w: &mut FlacBitWriter<'_>,
    folded_scratch: &mut Vec<u64>,
    slice: &[i32],
    bps: u32,
    mask: u64,
) {
    let bs = slice.len();
    if bs > 0 && slice.iter().all(|&s| s == slice[0]) {
        // CONSTANT subframe
        w.push_bits(0, 8);
        w.push_bits((slice[0] as i64 as u64) & mask, bps);
        return;
    }

    // Evaluate FIXED order 1 with Rice2 partition order 0 against VERBATIM.
    if bs >= 2 {
        folded_scratch.clear();
        let mut sum_folded: u64 = 0;
        let mut prev = i64::from(slice[0]);
        for &cur_i32 in &slice[1..] {
            let cur = i64::from(cur_i32);
            let res = cur - prev;
            prev = cur;
            let folded = ((res << 1) ^ (res >> 63)) as u64;
            folded_scratch.push(folded);
            sum_folded = sum_folded.saturating_add(folded);
        }
        let avg = sum_folded / ((bs - 1) as u64);
        // Rice2 parameter in 0..=30 (31 is escape code).
        let param: u32 = if avg <= 1 {
            0
        } else {
            (63 - avg.leading_zeros()).min(30)
        };
        let verbatim_bits = 8_u64 + (bs as u64) * u64::from(bps);
        let header_and_base_bits = 8_u64
            + u64::from(bps)
            + 2
            + 4
            + 5
            + ((bs - 1) as u64).saturating_mul(1_u64 + u64::from(param));
        let mut max_q = 0_u64;
        let mut sum_q = 0_u64;
        for &folded in folded_scratch.iter() {
            let q = folded >> param;
            max_q = max_q.max(q);
            sum_q = sum_q.saturating_add(q);
        }
        let feasible = max_q <= 512 && header_and_base_bits.saturating_add(sum_q) < verbatim_bits;
        if feasible {
            // FIXED order 1 (subframe type = 8 + 1 = 9) with Rice2 (coding method = 1), partition order 0
            w.push_bits(9_u64 << 1, 8);
            w.push_bits((slice[0] as i64 as u64) & mask, bps);
            w.push_bits(1, 2); // Rice2
            w.push_bits(0, 4); // partition order 0
            w.push_bits(u64::from(param), 5);
            let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
            for &folded in folded_scratch.iter() {
                let q = (folded >> param) as u32;
                let r = folded & rem_mask;
                w.push_rice(q, r, param);
            }
            return;
        }
    }

    // VERBATIM subframe
    w.push_bits(1 << 1, 8);
    for &s in slice {
        w.push_bits((s as i64 as u64) & mask, bps);
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_flac_frame_into(
    out: &mut Vec<u8>,
    folded_scratch: &mut Vec<u64>,
    _sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    sample_index: u64,
    left: &[i32],
    right: Option<&[i32]>,
) -> Result<(), ImportError> {
    let bs = left.len();
    if bs == 0 || bs > MAX_BLOCK_SIZE {
        return Err(ImportError::Invalid("invalid FLAC frame block size"));
    }
    let mut w = FlacBitWriter::new(out);
    // Sync code 0xFFF9: variable blocksize so sample_index is explicit per frame.
    w.push_byte(0xFF);
    w.push_byte(0xF9);
    // bs_code = 7 (16-bit explicit block size - 1), sr_code = 0 (from STREAMINFO)
    w.push_byte(0x70);
    let ch_assign: u8 = if channels == 1 { 0 } else { 1 };
    w.push_byte(ch_assign << 4); // ss_code = 0 (from STREAMINFO)
    push_utf8_coded_number(&mut w, sample_index)?;
    let bs_minus_1 = (bs - 1) as u16;
    w.push_byte((bs_minus_1 >> 8) as u8);
    w.push_byte((bs_minus_1 & 0xFF) as u8);

    let mut crc8 = 0_u8;
    for &b in w.bytes.iter() {
        crc8 = update_crc8(crc8, b);
    }
    w.push_byte(crc8);

    let bps = u32::from(bits_per_sample);
    let mask = if bps == 32 {
        u32::MAX as u64
    } else {
        (1_u64 << bps) - 1
    };

    encode_subframe(&mut w, folded_scratch, left, bps, mask);
    if let Some(right) = right {
        encode_subframe(&mut w, folded_scratch, right, bps, mask);
    }
    w.align();

    let crc16 = crc16_slice(0, w.bytes);
    w.push_byte((crc16 >> 8) as u8);
    w.push_byte((crc16 & 0xFF) as u8);
    Ok(())
}

/// Minimal RFC 9639 FLAC encoder for deterministic unit/streaming/relink tests.
#[cfg(test)]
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
            sample_rate,
            channels,
            bits_per_sample,
            bs,
            frame_idx,
            offset as u64,
            bs != block_size,
            samples,
            offset,
            use_fixed_predictor,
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
    let min_bs = (block_size.min(total_samples)) as u16;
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

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn encode_test_frame(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    bs: usize,
    frame_idx: u64,
    sample_idx: u64,
    variable_bs: bool,
    samples: &[Vec<i32>],
    offset: usize,
    use_fixed_predictor: bool,
) -> Vec<u8> {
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

#[cfg(test)]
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
        let frame0 = encode_test_frame(48_000, 2, 16, 16, 0, 0, true, &samples, 0, false);
        let frame1_gap = encode_test_frame(48_000, 2, 16, 16, 1, 32, true, &samples, 32, false);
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
}
