//! Verified random-access frame decoding and complete-file coverage tracking.

use super::{
    VerifiedWavReader,
    page_reader::{
        PageReadAccounting, VerifiedPageIo, VerifiedPageReader, map_io_error, map_verified_error,
    },
};
use crate::file_identity::check_metadata;
use crate::{ImportError, aiff, flac, media, wav};
use hex_pcm::Frame;
use std::io::{Seek, SeekFrom};

/// A control-side verification pass borrowing its reader. Dropping this value
/// does not certify coverage; `finish` must verify every remaining page.
pub struct VerifiedWavCoverage<'a> {
    decoded_prefix: u64,
    reader: &'a mut VerifiedWavReader,
    covered: Vec<u8>,
    failed: bool,
}

impl VerifiedWavReader {
    /// Begin an opt-in complete-file pass. The caller admits at most
    /// `max_coverage_bytes` of tracker storage; the tracker borrows rather than
    /// extending the reader's retained heap ownership.
    pub fn track_complete_verification(
        &mut self,
        max_coverage_bytes: usize,
    ) -> Result<VerifiedWavCoverage<'_>, ImportError> {
        let count = self.manifest.page_digests().len();
        if count > max_coverage_bytes {
            return Err(ImportError::LimitExceeded("verified page coverage bytes"));
        }
        let mut covered = Vec::new();
        covered
            .try_reserve_exact(count)
            .map_err(|_| ImportError::AllocationFailed)?;
        if covered.capacity() > max_coverage_bytes {
            return Err(ImportError::LimitExceeded("verified page coverage bytes"));
        }
        covered.resize(count, 0);
        // Start a coverage pass with an empty page cache so every covered page
        // is verified from disk during this pass.
        self.cached_page = None;
        Ok(VerifiedWavCoverage {
            decoded_prefix: 0,
            reader: self,
            covered,
            failed: false,
        })
    }

    /// Decodes a bounded source window. EOF suffixes are zeroed; any failure
    /// clears the complete output, including samples decoded before the error.
    pub fn read_frames_into(
        &mut self,
        start_frame: u64,
        output: &mut [Frame],
    ) -> Result<usize, ImportError> {
        self.read_frames_into_with_cancel(start_frame, output, || false)
    }

    /// Cancellable read variant, checked by the page reader during header/data
    /// access and once more before success. Conversion stages at most 8 KiB of
    /// complete frames between reader checks, using fixed control-stack scratch.
    /// Hashes, captured metadata and full-output clearing retain their owners.
    pub fn read_frames_into_with_cancel(
        &mut self,
        start_frame: u64,
        output: &mut [Frame],
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<usize, ImportError> {
        let result = self.read_frames_inner(start_frame, output, &mut cancelled, None);
        match result {
            Ok(decoded) => {
                if decoded < output.len() {
                    output[decoded..].fill([0.0; 2]);
                }
                Ok(decoded)
            }
            Err(error) => {
                output.fill([0.0; 2]);
                Err(error)
            }
        }
    }

    pub fn read_frames(
        &mut self,
        start_frame: u64,
        frame_count: usize,
    ) -> Result<Vec<Frame>, ImportError> {
        if frame_count > self.max_window_frames {
            return Err(ImportError::LimitExceeded("decoded window frames"));
        }
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(frame_count)
            .map_err(|_| ImportError::AllocationFailed)?;
        frames.resize(frame_count, [0.0; 2]);
        self.read_frames_into(start_frame, &mut frames)?;
        Ok(frames)
    }

    fn read_frames_inner(
        &mut self,
        start_frame: u64,
        output: &mut [Frame],
        cancelled: &mut dyn FnMut() -> bool,
        coverage: Option<&mut [u8]>,
    ) -> Result<usize, ImportError> {
        if output.len() > self.max_window_frames {
            return Err(ImportError::LimitExceeded("decoded window frames"));
        }
        let requested = u64::try_from(output.len())
            .map_err(|_| ImportError::Invalid("requested frame count overflow"))?;
        start_frame
            .checked_add(requested)
            .ok_or(ImportError::Invalid("requested frame range overflow"))?;
        if start_frame > self.layout.frames() {
            return Err(ImportError::Invalid("window starts beyond source end"));
        }
        let (captured_len, captured_modified) =
            (self.manifest.file_len(), self.manifest.modified());
        if let Err(error) = check_metadata(&self.file, captured_len, captured_modified) {
            self.cached_page = None;
            return Err(error);
        }

        // Reuse the verified layout captured at open and retain the last
        // verified 64 KiB raw page in `self.scratch` across sequential reads
        // (guarded by the metadata check above). Share the caller's
        // cancellation closure across both raw page reads and FLAC frame
        // boundaries without overlapping mutable borrows.
        let cancel_cell = std::cell::RefCell::new(cancelled);
        let mut page_cancelled = || {
            cancel_cell
                .try_borrow_mut()
                .is_ok_and(|mut callback| (*callback)())
        };
        let layout = &self.layout;
        let decode_count = {
            let mut verified = VerifiedPageReader::new(
                VerifiedPageIo {
                    file: &mut self.file,
                    file_pos: &mut self.file_pos,
                    digests: self.manifest.page_digests(),
                    scratch: &mut self.scratch,
                    cached_page: &mut self.cached_page,
                },
                (captured_len, captured_modified),
                &mut page_cancelled,
                PageReadAccounting {
                    reads: &mut self.raw_page_reads,
                    coverage,
                },
                #[cfg(feature = "test-support")]
                &mut self.page_read_failure_after,
            );
            match layout {
                media::MediaLayout::Flac(flac_layout) => flac::read_window(
                    &mut verified,
                    flac_layout,
                    &mut self.flac_cursor,
                    captured_len,
                    start_frame,
                    output,
                    || {
                        cancel_cell
                            .try_borrow_mut()
                            .is_ok_and(|mut callback| (*callback)())
                    },
                )
                .map_err(map_verified_error)?,
                media::MediaLayout::Wav(wav_layout) => {
                    let available = wav_layout.frames - start_frame;
                    let decode_count = usize::try_from(available.min(requested)).map_err(|_| {
                        ImportError::Invalid("window frame count exceeds address space")
                    })?;
                    let block_align = wav_layout.format.block_align;
                    let byte_offset = start_frame
                        .checked_mul(block_align as u64)
                        .and_then(|offset| wav_layout.data_offset.checked_add(offset))
                        .ok_or(ImportError::Invalid("source byte offset overflow"))?;
                    verified
                        .seek(SeekFrom::Start(byte_offset))
                        .map_err(map_io_error)?;
                    let decoded_output = output
                        .get_mut(..decode_count)
                        .ok_or(ImportError::Invalid("decoded window exceeds output"))?;
                    verified.decode_fixed_frames_into(
                        block_align,
                        decoded_output,
                        |bytes, dst| wav::decode_chunk_into(bytes, wav_layout.format, dst),
                    )?;
                    decode_count
                }
                media::MediaLayout::Aiff(aiff_layout) => {
                    let available = aiff_layout.frames - start_frame;
                    let decode_count = usize::try_from(available.min(requested)).map_err(|_| {
                        ImportError::Invalid("window frame count exceeds address space")
                    })?;
                    let block_align = aiff_layout.format.block_align;
                    let byte_offset = start_frame
                        .checked_mul(block_align as u64)
                        .and_then(|offset| aiff_layout.data_offset.checked_add(offset))
                        .ok_or(ImportError::Invalid("source byte offset overflow"))?;
                    verified
                        .seek(SeekFrom::Start(byte_offset))
                        .map_err(map_io_error)?;
                    let decoded_output = output
                        .get_mut(..decode_count)
                        .ok_or(ImportError::Invalid("decoded window exceeds output"))?;
                    verified.decode_fixed_frames_into(
                        block_align,
                        decoded_output,
                        |bytes, dst| aiff::decode_chunk_into(bytes, aiff_layout.format, dst),
                    )?;
                    decode_count
                }
            }
        };
        if cancel_cell
            .try_borrow_mut()
            .is_ok_and(|mut callback| (*callback)())
        {
            return Err(ImportError::Cancelled);
        }
        Ok(decode_count)
    }
}

impl VerifiedWavCoverage<'_> {
    pub(crate) fn reader_metadata(&self) -> (u32, u64, usize) {
        (
            self.reader.sample_rate(),
            self.reader.source_frames(),
            self.reader.max_window_frames(),
        )
    }

    /// Decode under the captured manifest, recording only pages whose digest
    /// matched. On failure the entire caller buffer is cleared, as for ordinary reads.
    pub fn read_frames_into_with_cancel(
        &mut self,
        start_frame: u64,
        output: &mut [Frame],
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<usize, ImportError> {
        output.fill([0.0; 2]);
        if self.failed {
            return Err(ImportError::Invalid("complete verification pass failed"));
        }
        let result = self.reader.read_frames_inner(
            start_frame,
            output,
            &mut cancelled,
            Some(&mut self.covered),
        );
        if let Ok(count) = result
            && start_frame <= self.decoded_prefix
        {
            self.decoded_prefix = self
                .decoded_prefix
                .max(start_frame.saturating_add(count as u64));
        }
        if result.is_err() {
            output.fill([0.0; 2]);
            self.failed = true;
        }
        result
    }

    /// Verify every page not already read in this pass, including non-audio
    /// pages. Success establishes coverage over time, not an atomic snapshot.
    /// Failure consumes the pass; callers must start again for complete proof.
    pub fn finish(mut self, mut cancelled: impl FnMut() -> bool) -> Result<(), ImportError> {
        if self.failed {
            return Err(ImportError::Invalid("complete verification pass failed"));
        }
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let reader = &mut self.reader;
        let (len, modified) = (reader.manifest.file_len(), reader.manifest.modified());
        check_metadata(&reader.file, len, modified)?;
        {
            let mut verified = VerifiedPageReader::new(
                VerifiedPageIo {
                    file: &mut reader.file,
                    file_pos: &mut reader.file_pos,
                    digests: reader.manifest.page_digests(),
                    scratch: &mut reader.scratch,
                    cached_page: &mut reader.cached_page,
                },
                (len, modified),
                &mut cancelled,
                PageReadAccounting {
                    reads: &mut reader.raw_page_reads,
                    coverage: Some(&mut self.covered),
                },
                #[cfg(feature = "test-support")]
                &mut reader.page_read_failure_after,
            );
            for page in 0..verified.page_count() {
                if !verified.page_covered(page) {
                    verified.load_page(page).map_err(map_io_error)?;
                }
            }
        }
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        check_metadata(&reader.file, len, modified)?;
        // Float decoders refuse non-finite samples. Digest coverage alone
        // does not establish this: every audio frame must have been decoded.
        if reader.encoding() == 3 && self.decoded_prefix == reader.source_frames() {
            reader.manifest.mark_finite();
        }
        Ok(())
    }
}
