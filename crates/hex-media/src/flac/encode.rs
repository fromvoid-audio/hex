//! Pure-Rust streaming RFC 9639 FLAC encoder for bounded control-side export.

use super::{
    FlacSeekPoint, MAX_BLOCK_SIZE, MAX_SAMPLE_RATE, MAX_SEEKPOINTS, MIN_SAMPLE_RATE,
    bitstream::{crc16_slice, update_crc8},
};
use crate::ImportError;
use std::io::{Seek, SeekFrom, Write};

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
    folded_scratch: Vec<u32>,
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

// STREAMINFO keeps its normal block size even when the whole stream
// fits within the final short block.
fn scratch_samples(total_samples: u64) -> usize {
    total_samples.min(FLAC_DEFAULT_BLOCK_SIZE as u64) as usize
}

fn frame_capacity(samples: usize, channels: u16, bits: u16) -> usize {
    samples * usize::from(channels) * usize::from(bits / 8) + 64
}

impl<W: Write + Seek> FlacStreamWriter<W> {
    /// Conservative owned storage for one stereo stream up to 24 bits.
    /// Includes the writer header but excludes its own backing storage.
    pub fn stereo_storage_bound(total_samples: u64) -> usize {
        let seeks = total_samples
            .div_ceil(FLAC_DEFAULT_BLOCK_SIZE as u64)
            .clamp(1, MAX_SEEKPOINTS as u64) as usize;
        let samples = scratch_samples(total_samples);
        std::mem::size_of::<Self>()
            + seeks * std::mem::size_of::<FlacSeekPoint>()
            + samples * (2 * std::mem::size_of::<i32>() + std::mem::size_of::<u32>())
            + frame_capacity(samples, 2, 24)
    }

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
        let samples = scratch_samples(total_samples);
        let mut left = Vec::new();
        left.try_reserve_exact(samples)
            .map_err(|_| ImportError::AllocationFailed)?;
        let mut right = Vec::new();
        if channels == 2 {
            right
                .try_reserve_exact(samples)
                .map_err(|_| ImportError::AllocationFailed)?;
        }
        let mut folded_scratch = Vec::new();
        folded_scratch
            .try_reserve_exact(samples)
            .map_err(|_| ImportError::AllocationFailed)?;
        let frame_cap = frame_capacity(samples, channels, bits_per_sample);
        let mut frame_buf = Vec::new();
        frame_buf
            .try_reserve_exact(frame_cap)
            .map_err(|_| ImportError::AllocationFailed)?;

        Ok(Self {
            writer,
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
        let all_in_range = match bps {
            16 => frames.iter().all(|&[l, r]| {
                ((l.wrapping_add(1 << 15) as u32) | (r.wrapping_add(1 << 15) as u32)) < (1 << 16)
            }),
            24 => frames.iter().all(|&[l, r]| {
                ((l.wrapping_add(1 << 23) as u32) | (r.wrapping_add(1 << 23) as u32)) < (1 << 24)
            }),
            _ => frames
                .iter()
                .all(|&[l, r]| sample_in_range(l, bps) && sample_in_range(r, bps)),
        };
        if !all_in_range {
            return Err(ImportError::Invalid(
                "FLAC sample exceeds configured bit depth",
            ));
        }
        let mut rest = frames;
        while !rest.is_empty() {
            let space = self.block_size - self.left.len();
            let take = space.min(rest.len());
            let (chunk, tail) = rest.split_at(take);
            let old_len = self.left.len();
            self.left.resize(old_len + take, 0);
            self.right.resize(old_len + take, 0);
            for ((dst_l, dst_r), &[l, r]) in self.left[old_len..]
                .iter_mut()
                .zip(&mut self.right[old_len..])
                .zip(chunk)
            {
                *dst_l = l;
                *dst_r = r;
            }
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
            FlacFrameSpec {
                channels: self.channels,
                bits_per_sample: self.bits_per_sample,
                sample_index,
            },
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

pub(super) struct FlacBitWriter<'a> {
    bytes: &'a mut Vec<u8>,
    /// Right-aligned bit accumulator (`0..64` active bits in LSBs).
    buf: u64,
    bits: u32,
}

impl<'a> FlacBitWriter<'a> {
    pub(super) fn new(bytes: &'a mut Vec<u8>) -> Self {
        Self {
            bytes,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    pub(super) fn push_byte(&mut self, b: u8) {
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
    pub(super) fn push_bits(&mut self, val: u64, n: u32) {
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
    pub(super) fn push_unary(&mut self, q: u32) {
        let mut remaining = q;
        while remaining >= 63 {
            self.push_bits_clean(0, 63);
            remaining -= 63;
        }
        self.push_bits_clean(1, remaining + 1);
    }

    #[inline]
    pub(super) fn push_rice(&mut self, q: u32, r: u64, param: u32) {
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

    /// Emit a slice of folded Rice residuals whose codes each fit within 64 bits
    /// (`max_q + 1 + param <= 64`) using register-resident bit accumulation and
    /// a single pre-sized output buffer to avoid per-word `Vec` growth checks.
    pub(super) fn push_rice_slice_fast(
        &mut self,
        folded: &[u32],
        param: u32,
        total_rice_bits: u64,
    ) {
        let total_bits = u64::from(self.bits).saturating_add(total_rice_bits);
        let flush_words = (total_bits / 64) as usize;
        let base_len = self.bytes.len();
        self.bytes.resize(base_len + flush_words * 8, 0);
        let mut word_slots = self.bytes[base_len..].chunks_exact_mut(8);
        let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
        let one_shifted = 1_u64 << param;
        let base_bits = 1 + param;
        let mut buf = self.buf;
        let mut bits = self.bits;
        for &f in folded {
            let q = f >> param;
            let r = u64::from(f) & rem_mask;
            let n = q + base_bits;
            let val = one_shifted | r;
            let total = bits + n;
            if total < 64 {
                buf = (buf << n) | val;
                bits = total;
            } else {
                let shift = total - 64;
                let fill = 64 - bits;
                let hi = if fill == 64 { 0 } else { buf << fill };
                let top = hi | (val >> shift);
                if let Some(slot) = word_slots.next() {
                    slot.copy_from_slice(&top.to_be_bytes());
                }
                bits = shift;
                buf = if shift == 0 {
                    0
                } else {
                    val & ((1_u64 << shift) - 1)
                };
            }
        }
        self.buf = buf;
        self.bits = bits;
    }

    pub(super) fn push_verbatim(&mut self, samples: &[i32], bps: u32) {
        self.push_bits(1 << 1, 8);
        // The preceding channel may end in the middle of a byte.
        if self.bits & 7 != 0 {
            for &sample in samples {
                self.push_bits(sample as u64, bps);
            }
            return;
        }
        self.align();
        let start = self.bytes.len();
        self.bytes
            .resize(start + samples.len() * (bps as usize / 8), 0);
        let output = &mut self.bytes[start..];
        if bps == 16 {
            for (dst, &sample) in output.chunks_exact_mut(2).zip(samples) {
                dst.copy_from_slice(&(sample as i16).to_be_bytes());
            }
        } else {
            debug_assert_eq!(bps, 24);
            for (dst, sample) in output.chunks_exact_mut(3).zip(samples) {
                dst.copy_from_slice(&sample.to_be_bytes()[1..]);
            }
        }
    }

    pub(super) fn align(&mut self) {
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
    folded_scratch: &mut Vec<u32>,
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
        let res_count = bs - 1;
        folded_scratch.resize(res_count, 0);
        let mut sum_folded: u64 = 0;
        // Input is validated signed PCM up to 24 bits. The difference
        // fits in 25 signed bits, the zigzag in 25 unsigned bits, and
        // the sum across at most 4,096 samples in 37 bits.
        for (dst, pair) in folded_scratch.iter_mut().zip(slice.windows(2)) {
            let res = pair[1] - pair[0];
            let folded = ((res << 1) ^ (res >> 31)) as u32;
            *dst = folded;
            sum_folded += u64::from(folded);
        }
        let avg = sum_folded / (res_count as u64);
        // Rice2 parameter in 0..=30 (31 is escape code).
        let param: u32 = if avg <= 1 {
            0
        } else {
            (63 - avg.leading_zeros()).min(30)
        };
        let verbatim_bits = 8_u64 + (bs as u64) * u64::from(bps);
        let rice_base_bits = (res_count as u64).saturating_mul(1_u64 + u64::from(param));
        let header_and_base_bits = 8_u64 + u64::from(bps) + 2 + 4 + 5 + rice_base_bits;
        // Quotient bits can only increase this minimum cost.
        if header_and_base_bits >= verbatim_bits {
            return w.push_verbatim(slice, bps);
        }
        let mut max_q = 0_u64;
        let mut sum_q = 0_u64;
        for &folded in folded_scratch.iter() {
            let q = u64::from(folded >> param);
            max_q = max_q.max(q);
            sum_q += q;
        }
        let feasible = max_q <= 512 && header_and_base_bits.saturating_add(sum_q) < verbatim_bits;
        if feasible {
            // FIXED order 1 (subframe type = 8 + 1 = 9) with Rice2 (coding method = 1), partition order 0
            w.push_bits(9_u64 << 1, 8);
            w.push_bits((slice[0] as i64 as u64) & mask, bps);
            w.push_bits(1, 2); // Rice2
            w.push_bits(0, 4); // partition order 0
            w.push_bits(u64::from(param), 5);
            if max_q.saturating_add(1).saturating_add(u64::from(param)) <= 64 {
                w.push_rice_slice_fast(folded_scratch, param, rice_base_bits.saturating_add(sum_q));
            } else {
                let rem_mask = if param == 0 { 0 } else { (1_u64 << param) - 1 };
                for &folded in folded_scratch.iter() {
                    let q = folded >> param;
                    let r = u64::from(folded) & rem_mask;
                    w.push_rice(q, r, param);
                }
            }
            return;
        }
    }

    w.push_verbatim(slice, bps);
}

#[derive(Clone, Copy)]
struct FlacFrameSpec {
    channels: u16,
    bits_per_sample: u16,
    sample_index: u64,
}

fn encode_flac_frame_into(
    out: &mut Vec<u8>,
    folded_scratch: &mut Vec<u32>,
    spec: FlacFrameSpec,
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
    let ch_assign: u8 = if spec.channels == 1 { 0 } else { 1 };
    w.push_byte(ch_assign << 4); // ss_code = 0 (from STREAMINFO)
    push_utf8_coded_number(&mut w, spec.sample_index)?;
    let bs_minus_1 = (bs - 1) as u16;
    w.push_byte((bs_minus_1 >> 8) as u8);
    w.push_byte((bs_minus_1 & 0xFF) as u8);

    let mut crc8 = 0_u8;
    for &b in w.bytes.iter() {
        crc8 = update_crc8(crc8, b);
    }
    w.push_byte(crc8);

    let bps = u32::from(spec.bits_per_sample);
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

#[cfg(test)]
#[test]
fn stereo_storage_bound_covers_encoder_backing() {
    type Writer = FlacStreamWriter<std::io::Cursor<Vec<u8>>>;
    for frames in [1, 257, 4095, 4096, 48000, (1_u64 << 36) - 1] {
        let mut writer =
            Writer::new(std::io::Cursor::new(Vec::new()), 48000, 2, 24, frames).unwrap();
        let block: Vec<_> = (0..frames.min(4096))
            .map(|i| {
                let a = ((i * 1_078_901) % 16_777_216) as i32 - 8_388_608;
                [a, !a]
            })
            .collect();
        writer.write_stereo_frames(&block).unwrap();
        if frames < FLAC_DEFAULT_BLOCK_SIZE as u64 {
            writer.flush_block().unwrap();
            assert_eq!(writer.left.capacity(), frames as usize);
        }
        let actual = std::mem::size_of::<Writer>()
            + writer.seekpoints.capacity() * std::mem::size_of::<FlacSeekPoint>()
            + (writer.left.capacity() + writer.right.capacity()) * std::mem::size_of::<i32>()
            + writer.folded_scratch.capacity() * std::mem::size_of::<u32>()
            + writer.frame_buf.capacity();
        assert!(actual <= Writer::stereo_storage_bound(frames));
    }
}
