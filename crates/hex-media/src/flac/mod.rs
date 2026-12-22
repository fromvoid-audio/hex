//! Pure-Rust bounded RFC 9639 FLAC decoder, streaming reader, and encoder.
//!
//! Owns container/metadata scanning (`scan`), whole-file `decode`, and streaming
//! `read_window` coordination while delegating bitstream/CRC primitives, frame/
//! subframe decoding, encoding, and test fixtures to cohesive sibling modules.

mod bitstream;
mod decode;
mod encode;
#[cfg(test)]
mod tests;

pub use encode::{FLAC_DEFAULT_BLOCK_SIZE, FlacStreamWriter};
#[cfg(test)]
pub(crate) use tests::encode_test_flac;

use self::{
    bitstream::{SliceBitReader, StreamBitReader},
    decode::{FlacScratch, decode_frame_into},
};
use crate::{ImportError, media::read_exact_invalid};
use hex_pcm::{Audio, Frame};
use std::{
    io::{Cursor, Read, Seek, SeekFrom},
    sync::atomic::AtomicBool,
};

const MIN_SAMPLE_RATE: u32 = crate::MIN_MEDIA_SAMPLE_RATE;
const MAX_SAMPLE_RATE: u32 = crate::MAX_MEDIA_SAMPLE_RATE;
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
    pub(super) max_block_size: u16,
    pub(super) sample_rate: u32,
    pub(super) channels: u16,
    pub(super) bits_per_sample: u16,
    pub(super) total_samples: u64,
    pub(super) first_frame_offset: u64,
    pub(super) seektable: Vec<FlacSeekPoint>,
}

impl FlacLayout {
    fn block_capacity(&self) -> usize {
        self.total_samples.min(u64::from(self.max_block_size)) as usize
    }
}

/// Cached position and reusable decode buffers for streaming FLAC reads so
/// sequential reads continue in O(1) without rescanning from frame 0 or
/// re-allocating scratch buffers per window.
#[derive(Debug, Default)]
pub(super) struct FlacStreamCursor {
    // (sample, byte offset) for the first and last blocks contributing
    // to the previous window and the block immediately following it.
    first: (u64, u64),
    last: (u64, u64),
    next: (u64, u64),
    pub(super) valid: bool,
    scratch: Option<FlacScratch>,
}

impl FlacStreamCursor {
    fn scratch_mut(&mut self, layout: &FlacLayout) -> Result<&mut FlacScratch, ImportError> {
        let needed = layout.block_capacity();
        let needs_alloc = self.scratch.as_ref().is_none_or(|scratch| {
            scratch.ch0.len() < needed || (layout.channels == 2 && scratch.ch1.len() < needed)
        });
        if needs_alloc {
            self.scratch = Some(FlacScratch::new(layout)?);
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
    let mut streaminfo: Option<(u16, u32, u16, u16, u64)> = None;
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
            let mut stride = 1;
            seektable
                .try_reserve(count.min(MAX_SEEKPOINTS))
                .map_err(|_| ImportError::AllocationFailed)?;
            let mut prev_sample: Option<u64> = None;
            let mut prev_offset: Option<u64> = None;
            let mut seen_placeholder = false;
            // Read whole entries together without consuming the next metadata
            // block or allocating a second table. Ordering spans all batches.
            let mut entries = [[0_u8; 18]; 256];
            for start in (0..count).step_by(entries.len()) {
                let size = (count - start).min(entries.len());
                let batch = &mut entries[..size];
                read_exact_invalid(reader, batch.as_flattened_mut(), "truncated FLAC SEEKTABLE")?;
                for (offset, entry) in batch.iter().enumerate() {
                    let sample_number = u64::from_be_bytes([
                        entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6],
                        entry[7],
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
                    // Thin only real points, so trailing placeholders never
                    // reduce seek coverage. Validate even the skipped entries.
                    if !(start + offset).is_multiple_of(stride) {
                        continue;
                    }
                    if seektable.len() == MAX_SEEKPOINTS {
                        for i in 0..MAX_SEEKPOINTS / 2 {
                            seektable[i] = seektable[2 * i];
                        }
                        seektable.truncate(MAX_SEEKPOINTS / 2);
                        stride *= 2;
                    }
                    seektable.push(FlacSeekPoint {
                        sample_number,
                        stream_offset,
                        frame_samples,
                    });
                }
            }
        }

        cursor = payload_end;
        if is_last {
            break;
        }
    }

    let (max_block_size, sample_rate, channels, bits_per_sample, total_samples) =
        streaminfo.ok_or(ImportError::Invalid("missing FLAC STREAMINFO"))?;

    if cursor >= file_len {
        return Err(ImportError::Invalid("FLAC file contains no audio frames"));
    }

    Ok(FlacLayout {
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
    pcm_frames: usize,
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

    if frame_count > pcm_frames {
        return Err(ImportError::LimitExceeded("pcm buffer frames"));
    }
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(frame_count)
        .map_err(|_| ImportError::AllocationFailed)?;

    let mut offset = usize::try_from(layout.first_frame_offset)
        .map_err(|_| ImportError::Invalid("FLAC offset exceeds address space"))?;
    let mut scratch = FlacScratch::new(&layout)?;
    let mut decoded_total = 0_u64;

    while decoded_total < layout.total_samples {
        crate::cancelled(cancel)?;
        if offset >= bytes.len() {
            return Err(ImportError::Invalid("truncated FLAC audio stream"));
        }
        let mut reader = SliceBitReader::new(&bytes[offset..]);
        let frame_info = decode_frame_into(&mut reader, &layout, &mut scratch)?;
        check_position(frame_info.sample_number, decoded_total)?;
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

    // Resume as close to the request as possible. Cache offsets only,
    // so overlapping source data still passes through the reader and CRCs.
    let mut pos_sample = 0;
    let mut pos_offset = layout.first_frame_offset;
    let upper = layout
        .seektable
        .partition_point(|sp| sp.sample_number <= start_frame);
    if let Some(sp) = layout.seektable[..upper].last()
        && let Some(abs_offset) = layout.first_frame_offset.checked_add(sp.stream_offset)
        && abs_offset < file_len
    {
        pos_sample = sp.sample_number;
        pos_offset = abs_offset;
    }
    if stream_cursor.valid {
        for (sample, offset) in [stream_cursor.first, stream_cursor.last, stream_cursor.next] {
            if sample >= pos_sample && sample <= start_frame && offset < file_len {
                pos_sample = sample;
                pos_offset = offset;
            }
        }
    }

    let mut written = 0_usize;

    if cancelled() {
        return Err(ImportError::Cancelled);
    }
    if pos_offset >= file_len {
        return Err(ImportError::Invalid("truncated FLAC audio stream"));
    }
    reader.seek(SeekFrom::Start(pos_offset))?;
    let mut bit_reader = StreamBitReader::new(reader, file_len - pos_offset);
    while written < decode_count {
        let frame_info = {
            let scratch = stream_cursor.scratch_mut(layout)?;
            decode_frame_into(&mut bit_reader, layout, scratch)?
        };
        let consumed = bit_reader.bytes_consumed();
        if consumed == 0 || frame_info.block_size == 0 {
            return Err(ImportError::Invalid("invalid zero-length FLAC frame"));
        }
        if let Err(error) = check_position(frame_info.sample_number, pos_sample) {
            stream_cursor.valid = false;
            return Err(error);
        }
        let frame_start = pos_sample;
        let expected_pos = start_frame + written as u64; // bounded by target_end
        let frame_end = frame_start
            .checked_add(frame_info.block_size as u64)
            .ok_or(ImportError::Invalid("FLAC sample position overflow"))?;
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
            let scratch = stream_cursor.scratch_mut(layout)?;
            scratch.write_stereo_f32(
                &mut output[dst_start..dst_start + local_len],
                local_start,
                layout.channels,
                frame_info.bits_per_sample,
            );
            if written == 0 {
                stream_cursor.first = (frame_start, pos_offset);
            }
            stream_cursor.last = (frame_start, pos_offset);
            stream_cursor.next = (frame_end, next_offset);
            stream_cursor.valid = true;
            written += local_len;
        }

        pos_sample = frame_end;
        pos_offset = next_offset;

        if frame_end >= target_end {
            break;
        }
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        if pos_offset >= file_len {
            return Err(ImportError::Invalid("truncated FLAC audio stream"));
        }
        bit_reader.next_frame();
    }

    if written != decode_count {
        stream_cursor.valid = false;
        return Err(ImportError::Invalid("truncated FLAC audio stream"));
    }

    Ok(decode_count)
}

// Valid checksums alone cannot distinguish reordered or repeated blocks.
fn check_position(sample: u64, expected: u64) -> Result<(), ImportError> {
    match sample.cmp(&expected) {
        std::cmp::Ordering::Greater => {
            Err(ImportError::Invalid("FLAC frame stream has sample gap"))
        }
        std::cmp::Ordering::Less => {
            Err(ImportError::Invalid("FLAC frame stream has sample overlap"))
        }
        std::cmp::Ordering::Equal => Ok(()),
    }
}
