//! Digest-verified `Read`/`Seek` raw-page adapter and I/O error translation.

use super::{DECODE_BATCH_BYTES, DIGEST_BYTES, PAGE_BYTES};
use crate::ImportError;
use crate::file_identity::check_metadata;
use hex_pcm::Frame;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    time::SystemTime,
};

pub(super) struct PageReadAccounting<'a> {
    pub(super) reads: &'a mut u64,
    pub(super) coverage: Option<&'a mut [u8]>,
}

pub(super) struct VerifiedPageIo<'a> {
    pub(super) file: &'a mut File,
    pub(super) file_pos: &'a mut Option<u64>,
    pub(super) digests: &'a [[u8; DIGEST_BYTES]],
    pub(super) scratch: &'a mut [u8],
    pub(super) cached_page: &'a mut Option<usize>,
}

pub(super) struct VerifiedPageReader<'a> {
    file: &'a mut File,
    file_pos: &'a mut Option<u64>,
    digests: &'a [[u8; DIGEST_BYTES]],
    scratch: &'a mut [u8],
    captured_len: u64,
    captured_modified: SystemTime,
    position: u64,
    cached_page: &'a mut Option<usize>,
    cancelled: &'a mut dyn FnMut() -> bool,
    accounting: PageReadAccounting<'a>,
    #[cfg(feature = "test-support")]
    page_read_failure_after: &'a mut Option<u32>,
}

impl<'a> VerifiedPageReader<'a> {
    pub(super) fn new(
        io: VerifiedPageIo<'a>,
        (captured_len, captured_modified): (u64, SystemTime),
        cancelled: &'a mut dyn FnMut() -> bool,
        accounting: PageReadAccounting<'a>,
        #[cfg(feature = "test-support")] page_read_failure_after: &'a mut Option<u32>,
    ) -> Self {
        Self {
            file: io.file,
            file_pos: io.file_pos,
            digests: io.digests,
            scratch: io.scratch,
            captured_len,
            captured_modified,
            position: 0,
            cached_page: io.cached_page,
            cancelled,
            accounting,
            #[cfg(feature = "test-support")]
            page_read_failure_after,
        }
    }

    pub(super) fn page_count(&self) -> usize {
        self.digests.len()
    }

    pub(super) fn page_covered(&self, page: usize) -> bool {
        self.accounting
            .coverage
            .as_ref()
            .and_then(|seen| seen.get(page))
            .copied()
            == Some(1)
    }

    pub(super) fn load_page(&mut self, page: usize) -> io::Result<()> {
        if (self.cancelled)() {
            return Err(cancelled_io());
        }
        if *self.cached_page == Some(page) {
            if let Some(coverage) = self.accounting.coverage.as_deref_mut() {
                *coverage.get_mut(page).ok_or_else(source_changed_io)? = 1;
            }
            return Ok(());
        }
        *self.cached_page = None;
        let expected = self.digests.get(page).ok_or_else(source_changed_io)?;
        let page_start = u64::try_from(page)
            .ok()
            .and_then(|index| index.checked_mul(PAGE_BYTES as u64))
            .ok_or_else(source_changed_io)?;
        let length = usize::try_from((self.captured_len - page_start).min(PAGE_BYTES as u64))
            .map_err(|_| source_changed_io())?;
        if *self.file_pos != Some(page_start) {
            *self.file_pos = None;
            self.file.seek(SeekFrom::Start(page_start))?;
        }
        #[cfg(feature = "test-support")]
        if *self.page_read_failure_after == Some(0) {
            *self.page_read_failure_after = None;
            return Err(io::ErrorKind::Other.into());
        }
        *self.file_pos = None;
        if let Err(error) = self.file.read_exact(&mut self.scratch[..length]) {
            return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
                source_changed_io()
            } else {
                error
            });
        }
        *self.file_pos = page_start.checked_add(length as u64);
        #[cfg(feature = "test-support")]
        if let Some(remaining) = self.page_read_failure_after.as_mut() {
            // Zero was consumed above; only a successful raw read advances it.
            *remaining -= 1;
        }
        *self.accounting.reads += 1;
        check_metadata(self.file, self.captured_len, self.captured_modified)
            .map_err(import_to_io)?;
        let actual: [u8; DIGEST_BYTES] = Sha256::digest(&self.scratch[..length]).into();
        if actual != *expected {
            return Err(source_changed_io());
        }
        if let Some(coverage) = self.accounting.coverage.as_deref_mut() {
            *coverage.get_mut(page).ok_or_else(source_changed_io)? = 1;
        }
        *self.cached_page = Some(page);
        Ok(())
    }

    /// Decode fixed-size PCM/float frames directly from verified raw page slices,
    /// avoiding the 8 KiB intermediate copy for contiguous frames while keeping
    /// the exact cancellation check cadence and straddling-frame boundary safety.
    pub(super) fn decode_fixed_frames_into(
        &mut self,
        block_align: usize,
        mut destinations: &mut [Frame],
        mut decode_chunk: impl FnMut(&[u8], &mut [Frame]) -> Result<(), ImportError>,
    ) -> Result<(), ImportError> {
        let frames_per_batch = DECODE_BATCH_BYTES
            .checked_div(block_align)
            .filter(|count| *count > 0)
            .ok_or(ImportError::Invalid(
                "decoder batch cannot hold a complete frame",
            ))?;
        let mut straddle = [0_u8; 32];
        if block_align > straddle.len() {
            return Err(ImportError::Invalid("unsupported frame alignment"));
        }
        while !destinations.is_empty() {
            let page = usize::try_from(self.position / PAGE_BYTES as u64)
                .map_err(|_| ImportError::SourceChanged)?;
            self.load_page(page).map_err(map_io_error)?;
            let within_page = usize::try_from(self.position % PAGE_BYTES as u64)
                .map_err(|_| ImportError::SourceChanged)?;
            let page_size = usize::try_from(
                (self.captured_len - page as u64 * PAGE_BYTES as u64).min(PAGE_BYTES as u64),
            )
            .map_err(|_| ImportError::SourceChanged)?;
            let avail = page_size.saturating_sub(within_page);
            if avail >= block_align {
                let batch_frames = (avail / block_align)
                    .min(destinations.len())
                    .min(frames_per_batch);
                let byte_count = batch_frames
                    .checked_mul(block_align)
                    .ok_or(ImportError::Invalid("decoded batch byte count overflow"))?;
                let (dst_chunk, rest) = destinations.split_at_mut(batch_frames);
                decode_chunk(
                    &self.scratch[within_page..within_page + byte_count],
                    dst_chunk,
                )?;
                self.position = self
                    .position
                    .checked_add(byte_count as u64)
                    .ok_or(ImportError::SourceChanged)?;
                destinations = rest;
            } else {
                let bytes = &mut straddle[..block_align];
                self.read_exact(bytes).map_err(map_io_error)?;
                let (dst_one, rest) = destinations.split_at_mut(1);
                decode_chunk(bytes, dst_one)?;
                destinations = rest;
            }
        }
        Ok(())
    }
}

impl Read for VerifiedPageReader<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.position >= self.captured_len {
            return Ok(0);
        }
        let mut copied = 0_usize;
        while copied < output.len() && self.position < self.captured_len {
            let page = usize::try_from(self.position / PAGE_BYTES as u64)
                .map_err(|_| source_changed_io())?;
            self.load_page(page)?;
            let within_page = usize::try_from(self.position % PAGE_BYTES as u64)
                .map_err(|_| source_changed_io())?;
            let page_size = usize::try_from(
                (self.captured_len - page as u64 * PAGE_BYTES as u64).min(PAGE_BYTES as u64),
            )
            .map_err(|_| source_changed_io())?;
            let count = (output.len() - copied).min(page_size - within_page);
            output[copied..copied + count]
                .copy_from_slice(&self.scratch[within_page..within_page + count]);
            copied += count;
            self.position = self
                .position
                .checked_add(count as u64)
                .ok_or_else(source_changed_io)?;
        }
        Ok(copied)
    }
}

impl Seek for VerifiedPageReader<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let next = match position {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.captured_len.checked_add_signed(offset),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "verified seek overflow"))?;
        self.position = next;
        Ok(next)
    }
}

fn source_changed_io() -> io::Error {
    io::Error::other(SourceChangedIo)
}

fn cancelled_io() -> io::Error {
    io::Error::other(CancelledIo)
}

#[derive(Debug)]
struct SourceChangedIo;

impl std::fmt::Display for SourceChangedIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("verified source page changed")
    }
}

impl std::error::Error for SourceChangedIo {}

#[derive(Debug)]
struct CancelledIo;

impl std::fmt::Display for CancelledIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("verified source operation cancelled")
    }
}

impl std::error::Error for CancelledIo {}

fn import_to_io(error: ImportError) -> io::Error {
    match error {
        ImportError::SourceChanged => source_changed_io(),
        ImportError::Cancelled => cancelled_io(),
        ImportError::Io(error) => error,
        other => io::Error::other(other),
    }
}

pub(super) fn map_io_error(error: io::Error) -> ImportError {
    if error
        .get_ref()
        .is_some_and(|source| source.is::<SourceChangedIo>())
    {
        ImportError::SourceChanged
    } else if error
        .get_ref()
        .is_some_and(|source| source.is::<CancelledIo>())
    {
        ImportError::Cancelled
    } else {
        ImportError::Io(error)
    }
}

pub(super) fn map_verified_error(error: ImportError) -> ImportError {
    match error {
        ImportError::Io(error) => map_io_error(error),
        other => other,
    }
}
