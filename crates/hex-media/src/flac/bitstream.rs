//! RFC 9639 FLAC bitstream readers, UTF-8 frame/sample counters, and CRC-8/CRC-16 tables.

use super::MAX_FLAC_FRAME_BYTES;
use crate::ImportError;
use std::io::Read;

pub(super) trait BitSource {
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

pub(super) struct SliceBitReader<'a> {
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
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            limit: data.len().min(MAX_FLAC_FRAME_BYTES),
            pos: 0,
            buf: 0,
            bits: 0,
            crc8: 0,
        }
    }

    pub(super) fn bytes_consumed(&self) -> usize {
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
        if self.bits <= 32
            && let Some(chunk) = self.data[..self.limit]
                .get(self.pos..)
                .and_then(|s| s.first_chunk::<4>())
        {
            let word = u32::from_be_bytes(*chunk);
            self.buf |= u64::from(word) << (32 - self.bits);
            self.bits += 32;
            self.pos += 4;
            if self.bits <= 32
                && let Some(chunk2) = self.data[..self.limit]
                    .get(self.pos..)
                    .and_then(|s| s.first_chunk::<4>())
            {
                let word2 = u32::from_be_bytes(*chunk2);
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

        if param == 0 {
            for slot in dst {
                if bits <= 32
                    && let Some(chunk) = data.get(pos..).and_then(|s| s.first_chunk::<4>())
                {
                    buf |= u64::from(u32::from_be_bytes(*chunk)) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1;
                if total < bits {
                    buf <<= total;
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
                if bits <= 32
                    && let Some(chunk) = data.get(pos..).and_then(|s| s.first_chunk::<4>())
                {
                    buf |= u64::from(u32::from_be_bytes(*chunk)) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1 + param;
                if total < bits {
                    let after_z = buf << (z + 1);
                    let r = after_z >> rem_shift;
                    buf = after_z << param;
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

pub(super) struct StreamBitReader<'a, R: Read> {
    reader: &'a mut R,
    remaining: u64,
    // Exclusive per-frame byte limit, relative to the current buffered chunk.
    frame_limit: usize,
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
    pub(super) fn new(reader: &'a mut R, remaining: u64) -> Self {
        Self {
            reader,
            remaining,
            frame_limit: MAX_FLAC_FRAME_BYTES,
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

    pub(super) fn bytes_consumed(&self) -> u64 {
        debug_assert_eq!(self.bits, 0);
        (MAX_FLAC_FRAME_BYTES - (self.frame_limit - self.chunk_pos)) as u64
    }

    /// The footer was consumed and all buffered bits returned to the chunk.
    /// Preserve read-ahead but start fresh frame limits and checksums.
    pub(super) fn next_frame(&mut self) {
        debug_assert_eq!(self.bits, 0);
        self.frame_limit = self.chunk_pos + MAX_FLAC_FRAME_BYTES;
        self.chunk_crc_start = self.chunk_pos;
        self.crc8 = 0;
        self.crc16 = 0;
    }

    #[inline]
    fn chunk_limit(&self) -> usize {
        self.chunk_len.min(self.frame_limit)
    }

    fn refill_chunk(&mut self) -> Result<(), ImportError> {
        debug_assert_eq!(self.bits, 0);
        if self.chunk_pos >= self.frame_limit {
            return Err(ImportError::LimitExceeded("FLAC frame bytes"));
        }
        if self.chunk_crc_start < self.chunk_pos {
            self.crc16 = crc16_slice(
                self.crc16,
                &self.chunk[self.chunk_crc_start..self.chunk_pos],
            );
        }
        self.frame_limit -= self.chunk_pos;
        self.chunk_pos = 0;
        self.chunk_crc_start = 0;
        self.chunk_len = 0;
        if self.remaining == 0 {
            return Err(ImportError::Invalid("truncated FLAC frame"));
        }
        let to_read = usize::try_from(self.remaining.min(self.chunk.len() as u64))
            .unwrap_or(self.chunk.len());
        let n = loop {
            match self.reader.read(&mut self.chunk[..to_read]) {
                Ok(n) => break n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(ImportError::Io(error)),
            }
        };
        if n == 0 {
            return Err(ImportError::SourceChanged);
        }
        self.chunk_len = n;
        self.remaining -= n as u64;
        Ok(())
    }

    #[inline]
    fn refill_from_chunk(&mut self) {
        let limit = self.chunk_limit();
        if self.bits <= 32
            && let Some(chunk) = self.chunk[..limit]
                .get(self.chunk_pos..)
                .and_then(|s| s.first_chunk::<4>())
        {
            let word = u32::from_be_bytes(*chunk);
            self.buf |= u64::from(word) << (32 - self.bits);
            self.bits += 32;
            self.chunk_pos += 4;
            if self.bits <= 32
                && let Some(chunk2) = self.chunk[..limit]
                    .get(self.chunk_pos..)
                    .and_then(|s| s.first_chunk::<4>())
            {
                let word2 = u32::from_be_bytes(*chunk2);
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
        if self.chunk_pos >= self.frame_limit {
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
                if bits <= 32
                    && let Some(chunk) = self.chunk[..limit]
                        .get(pos..)
                        .and_then(|s| s.first_chunk::<4>())
                {
                    buf |= u64::from(u32::from_be_bytes(*chunk)) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1;
                if total < bits {
                    buf <<= total;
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
                if bits <= 32
                    && let Some(chunk) = self.chunk[..limit]
                        .get(pos..)
                        .and_then(|s| s.first_chunk::<4>())
                {
                    buf |= u64::from(u32::from_be_bytes(*chunk)) << (32 - bits);
                    bits += 32;
                    pos += 4;
                }
                let z = buf.leading_zeros();
                let total = z + 1 + param;
                if total < bits {
                    let after_z = buf << (z + 1);
                    let r = after_z >> rem_shift;
                    buf = after_z << param;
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

pub(super) fn read_utf8_u64(bits: &mut impl BitSource) -> Result<u64, ImportError> {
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

/// 8-way slicing-by-8 lookup tables for CRC-16/UMTS (polynomial `0x8005`, MSB-first).
/// `CRC16_TABLES[0]` is the standard 1-byte table; `CRC16_TABLES[k]` advances by `k` zero bytes.
const CRC16_TABLES: [[u16; 256]; 8] = {
    let mut tables = [[0_u16; 256]; 8];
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
    while t < 8 {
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
pub(super) fn update_crc8(crc: u8, byte: u8) -> u8 {
    CRC8_TABLE[usize::from(crc ^ byte)]
}

#[inline]
pub(super) fn update_crc16(crc: u16, byte: u8) -> u16 {
    (crc << 8) ^ CRC16_TABLES[0][usize::from(((crc >> 8) as u8) ^ byte)]
}

#[inline]
pub(super) fn crc16_slice(mut crc: u16, bytes: &[u8]) -> u16 {
    let chunks8 = bytes.chunks_exact(8);
    let rem8 = chunks8.remainder();
    for chunk in chunks8 {
        let lo = CRC16_TABLES[3][usize::from(chunk[4])]
            ^ CRC16_TABLES[2][usize::from(chunk[5])]
            ^ CRC16_TABLES[1][usize::from(chunk[6])]
            ^ CRC16_TABLES[0][usize::from(chunk[7])];
        let hi = CRC16_TABLES[7][usize::from(((crc >> 8) as u8) ^ chunk[0])]
            ^ CRC16_TABLES[6][usize::from((crc as u8) ^ chunk[1])]
            ^ CRC16_TABLES[5][usize::from(chunk[2])]
            ^ CRC16_TABLES[4][usize::from(chunk[3])];
        crc = hi ^ lo;
    }
    let chunks4 = rem8.chunks_exact(4);
    let rem = chunks4.remainder();
    for chunk in chunks4 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct InterruptedReader<'a> {
        data: &'a [u8],
        pos: usize,
        interrupt_next: bool,
    }

    impl Read for InterruptedReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "simulated EINTR",
                ));
            }
            if self.pos >= self.data.len() {
                return Ok(0);
            }
            self.interrupt_next = true;
            let n = buf.len().min(self.data.len() - self.pos).min(2);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn stream_bit_reader_retries_eintr_during_refill() {
        let payload = [0xA5_u8, 0x5A, 0x3C, 0xC3, 0xF0, 0x0F];
        let mut reader = InterruptedReader {
            data: &payload,
            pos: 0,
            interrupt_next: true,
        };
        let mut bits = StreamBitReader::new(&mut reader, payload.len() as u64);
        for &expected in &payload {
            assert_eq!(bits.read_bits(8).unwrap(), u64::from(expected));
        }
    }

    #[test]
    fn stream_bit_reader_maps_mid_read_eof_to_source_changed() {
        // Underlying reader has fewer bytes than `remaining` (file shrank mid-read).
        let payload = [0xAA_u8, 0x55];
        let mut reader = io::Cursor::new(&payload[..]);
        let mut bits = StreamBitReader::new(&mut reader, 8);
        assert_eq!(bits.read_bits(16).unwrap(), 0xAA55);
        assert!(matches!(bits.read_bits(8), Err(ImportError::SourceChanged)));

        // When `remaining` is genuinely exhausted, truncated frame stays Invalid.
        let mut exact_reader = io::Cursor::new(&payload[..]);
        let mut exact_bits = StreamBitReader::new(&mut exact_reader, 2);
        assert_eq!(exact_bits.read_bits(16).unwrap(), 0xAA55);
        assert!(matches!(
            exact_bits.read_bits(8),
            Err(ImportError::Invalid(_))
        ));
    }
}
