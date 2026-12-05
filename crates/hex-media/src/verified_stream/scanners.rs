//! Single-pass float finiteness and fixed-frame WAV scanners paired with initial hashing.

use crate::{ImportError, aiff, media, wav};
use hex_pcm::Frame;

/// Single-pass IEEE float finiteness scanner for verified WAV and AIFF-C opening.
/// Checks every sample byte within `[data_offset .. data_offset + data_bytes]`
/// as pages are read and hashed, including samples straddling 64 KiB boundaries.
pub(super) struct FloatFiniteScanner {
    data_start: u64,
    data_end: u64,
    sample_bytes: usize,
    big_endian: bool,
    checked_bytes: u64,
    carry: [u8; 8],
    carry_len: usize,
    all_finite: bool,
}

impl FloatFiniteScanner {
    pub(super) fn for_layout(layout: &media::MediaLayout) -> Option<Self> {
        match layout {
            media::MediaLayout::Wav(wav_layout) if wav_layout.format.encoding == 3 => Self::new(
                wav_layout.data_offset,
                wav_layout.data_bytes,
                wav_layout.format.bits_per_sample,
                false,
            ),
            media::MediaLayout::Aiff(aiff_layout)
                if aiff_layout.format.encoding == aiff::AiffEncoding::FloatBe =>
            {
                Self::new(
                    aiff_layout.data_offset,
                    aiff_layout.data_bytes,
                    aiff_layout.format.bits_per_sample,
                    true,
                )
            }
            _ => None,
        }
    }

    fn new(
        data_offset: u64,
        data_bytes: u64,
        bits_per_sample: u16,
        big_endian: bool,
    ) -> Option<Self> {
        let sample_bytes = match bits_per_sample {
            32 => 4,
            64 => 8,
            _ => return None,
        };
        if !data_bytes.is_multiple_of(sample_bytes as u64) {
            return None;
        }
        let data_end = data_offset.checked_add(data_bytes)?;
        Some(Self {
            data_start: data_offset,
            data_end,
            sample_bytes,
            big_endian,
            checked_bytes: 0,
            carry: [0; 8],
            carry_len: 0,
            all_finite: true,
        })
    }

    pub(super) fn observe_page(&mut self, page_start: u64, page: &[u8]) {
        if !self.all_finite {
            return;
        }
        let Some(page_end) = page_start.checked_add(page.len() as u64) else {
            self.all_finite = false;
            return;
        };
        let overlap_start = page_start.max(self.data_start);
        let overlap_end = page_end.min(self.data_end);
        if overlap_start >= overlap_end {
            return;
        }
        let Some(expected_pos) = self.data_start.checked_add(self.checked_bytes) else {
            self.all_finite = false;
            return;
        };
        if overlap_start != expected_pos {
            self.all_finite = false;
            return;
        }
        let start_idx = (overlap_start - page_start) as usize;
        let end_idx = (overlap_end - page_start) as usize;
        let mut slice = &page[start_idx..end_idx];
        self.checked_bytes = self.checked_bytes.saturating_add(slice.len() as u64);

        if self.carry_len > 0 {
            let need = self.sample_bytes - self.carry_len;
            if slice.len() < need {
                self.carry[self.carry_len..self.carry_len + slice.len()].copy_from_slice(slice);
                self.carry_len += slice.len();
                return;
            }
            self.carry[self.carry_len..self.sample_bytes].copy_from_slice(&slice[..need]);
            self.carry_len = 0;
            slice = &slice[need..];
            if !self.sample_is_finite(&self.carry[..self.sample_bytes]) {
                self.all_finite = false;
                return;
            }
        }

        if self.sample_bytes == 4 {
            let mut chunks = slice.chunks_exact(32);
            if self.big_endian {
                for chunk in &mut chunks {
                    let mut bad = 0_u32;
                    for offset in [0, 4, 8, 12, 16, 20, 24, 28] {
                        let bits = u32::from_be_bytes([
                            chunk[offset],
                            chunk[offset + 1],
                            chunk[offset + 2],
                            chunk[offset + 3],
                        ]);
                        bad |= (bits & 0x7fff_ffff).wrapping_add(0x0080_0000);
                    }
                    if (bad & 0x8000_0000) != 0 {
                        self.all_finite = false;
                        return;
                    }
                }
            } else {
                for chunk in &mut chunks {
                    let mut bad = 0_u32;
                    for offset in [0, 4, 8, 12, 16, 20, 24, 28] {
                        let bits = u32::from_le_bytes([
                            chunk[offset],
                            chunk[offset + 1],
                            chunk[offset + 2],
                            chunk[offset + 3],
                        ]);
                        // Adding 0x0080_0000 to `(bits & 0x7fff_ffff)` sets bit 31 iff
                        // exponent == 0xff (NaN or +/-Inf), with zero branches.
                        bad |= (bits & 0x7fff_ffff).wrapping_add(0x0080_0000);
                    }
                    if (bad & 0x8000_0000) != 0 {
                        self.all_finite = false;
                        return;
                    }
                }
            }
            let mut singles = chunks.remainder().chunks_exact(4);
            for bytes in &mut singles {
                if !self.sample_is_finite(bytes) {
                    self.all_finite = false;
                    return;
                }
            }
            let rem = singles.remainder();
            if !rem.is_empty() {
                self.carry[..rem.len()].copy_from_slice(rem);
                self.carry_len = rem.len();
            }
        } else {
            let mut singles = slice.chunks_exact(8);
            for bytes in &mut singles {
                if !self.sample_is_finite(bytes) {
                    self.all_finite = false;
                    return;
                }
            }
            let rem = singles.remainder();
            if !rem.is_empty() {
                self.carry[..rem.len()].copy_from_slice(rem);
                self.carry_len = rem.len();
            }
        }
    }

    #[inline]
    fn sample_is_finite(&self, bytes: &[u8]) -> bool {
        if self.sample_bytes == 4 {
            let raw = [bytes[0], bytes[1], bytes[2], bytes[3]];
            let bits = if self.big_endian {
                u32::from_be_bytes(raw)
            } else {
                u32::from_le_bytes(raw)
            };
            (bits & 0x7f80_0000) != 0x7f80_0000
        } else {
            let raw = [
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ];
            let value = if self.big_endian {
                f64::from_be_bytes(raw)
            } else {
                f64::from_le_bytes(raw)
            };
            (value as f32).is_finite()
        }
    }

    pub(super) fn is_complete_and_finite(&self) -> bool {
        self.all_finite
            && self.carry_len == 0
            && self.checked_bytes == self.data_end.saturating_sub(self.data_start)
    }
}

/// Single-pass fixed-frame WAV decoder paired with the initial SHA-256 page
/// pass. Decodes contiguous frames directly via [`wav::decode_chunk_into`] in
/// bounded batches (`<= FRAME_VISITOR_BATCH`) and handles frames straddling
/// 64 KiB page boundaries via a 32-byte carry buffer.
pub(super) struct WavFrameScanner {
    format: wav::Format,
    data_start: u64,
    data_end: u64,
    expected_frames: u64,
    consumed_bytes: u64,
    frames_visited: u64,
    carry: [u8; 32],
    carry_len: usize,
    contiguous: bool,
}

impl WavFrameScanner {
    pub(super) fn new(layout: wav::Layout) -> Option<Self> {
        let block_align = layout.format.block_align;
        if block_align == 0 || block_align > 32 {
            return None;
        }
        let expected_bytes = layout.frames.checked_mul(block_align as u64)?;
        if expected_bytes != layout.data_bytes {
            return None;
        }
        let data_end = layout.data_offset.checked_add(layout.data_bytes)?;
        Some(Self {
            format: layout.format,
            data_start: layout.data_offset,
            data_end,
            expected_frames: layout.frames,
            consumed_bytes: 0,
            frames_visited: 0,
            carry: [0; 32],
            carry_len: 0,
            contiguous: true,
        })
    }

    pub(super) fn encoding(&self) -> u16 {
        self.format.encoding
    }

    pub(super) fn observe_page(
        &mut self,
        page_start: u64,
        page: &[u8],
        frame_buf: &mut [Frame],
        mut visit_frames: impl FnMut(&[Frame]) -> Result<(), ImportError>,
    ) -> Result<(), ImportError> {
        if !self.contiguous || frame_buf.is_empty() {
            return Ok(());
        }
        let Some(page_end) = page_start.checked_add(page.len() as u64) else {
            self.contiguous = false;
            return Ok(());
        };
        let overlap_start = page_start.max(self.data_start);
        let overlap_end = page_end.min(self.data_end);
        if overlap_start >= overlap_end {
            return Ok(());
        }
        let Some(expected_pos) = self.data_start.checked_add(self.consumed_bytes) else {
            self.contiguous = false;
            return Ok(());
        };
        if overlap_start != expected_pos {
            self.contiguous = false;
            return Ok(());
        }
        let start_idx = (overlap_start - page_start) as usize;
        let end_idx = (overlap_end - page_start) as usize;
        let mut slice = &page[start_idx..end_idx];
        self.consumed_bytes = self.consumed_bytes.saturating_add(slice.len() as u64);

        let block_align = self.format.block_align;
        if self.carry_len > 0 {
            let need = block_align - self.carry_len;
            if slice.len() < need {
                self.carry[self.carry_len..self.carry_len + slice.len()].copy_from_slice(slice);
                self.carry_len += slice.len();
                return Ok(());
            }
            self.carry[self.carry_len..block_align].copy_from_slice(&slice[..need]);
            self.carry_len = 0;
            slice = &slice[need..];
            if wav::decode_chunk_into(&self.carry[..block_align], self.format, &mut frame_buf[..1])
                .is_err()
            {
                self.contiguous = false;
                return Ok(());
            }
            visit_frames(&frame_buf[..1])?;
            self.frames_visited = self.frames_visited.saturating_add(1);
        }

        while slice.len() >= block_align {
            let batch_frames = (slice.len() / block_align).min(frame_buf.len());
            let byte_len = batch_frames * block_align;
            if wav::decode_chunk_into(
                &slice[..byte_len],
                self.format,
                &mut frame_buf[..batch_frames],
            )
            .is_err()
            {
                self.contiguous = false;
                return Ok(());
            }
            visit_frames(&frame_buf[..batch_frames])?;
            self.frames_visited = self.frames_visited.saturating_add(batch_frames as u64);
            slice = &slice[byte_len..];
        }
        if !slice.is_empty() {
            self.carry[..slice.len()].copy_from_slice(slice);
            self.carry_len = slice.len();
        }
        Ok(())
    }

    pub(super) fn is_complete(&self) -> bool {
        self.contiguous && self.carry_len == 0 && self.frames_visited == self.expected_frames
    }
}
