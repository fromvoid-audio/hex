//! Initial verification, manifest capture, and verified-manifest reopen for [`VerifiedWavReader`].

use super::{
    DIGEST_BYTES, FRAME_VISITOR_BATCH, OPEN_READ_CHUNK_PAGES, PAGE_BYTES, VerifiedWavManifest,
    VerifiedWavReader, VerifiedWavReaderLimits,
    manifest::{allocate_page_scratch, page_count, page_len, page_start},
    page_reader::{PageReadAccounting, VerifiedPageIo, VerifiedPageReader, map_verified_error},
    scanners::{FloatFiniteScanner, WavFrameScanner},
};
use crate::file_identity::{check_metadata, open_source};
use crate::{ImportError, flac, media};
use hex_pcm::Frame;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

impl VerifiedWavReader {
    pub fn open(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
    ) -> Result<Self, ImportError> {
        Self::open_with_cancel(path, limits, || false)
    }

    /// `cancelled` is checked before hashing each raw page. Returning true
    /// aborts before reading that page.
    pub fn open_with_cancel(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self, ImportError> {
        Self::open_with_progress(path, limits, cancelled, |_, _| {})
    }

    /// Control-side verification with completed and total raw page counts.
    pub fn open_with_progress(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, ImportError> {
        let (reader, _, _) = Self::open_with_progress_inner::<()>(
            path,
            limits,
            cancelled,
            progress,
            false,
            |_, _| Ok(None),
            |_, _| Ok(()),
        )?;
        Ok(reader)
    }

    /// Control-side verification that also checks IEEE float WAV payload
    /// finiteness during the single initial page-hashing pass. When every
    /// decoded float sample in the verified layout is finite, the returned
    /// manifest reports `has_finite_samples() == true` without requiring a
    /// second full-file read; non-finite samples leave `has_finite_samples()`
    /// false so callers retain their existing refusal path.
    pub fn open_verifying_finite_with_progress(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, ImportError> {
        let (reader, _, _) = Self::open_with_progress_inner::<()>(
            path,
            limits,
            cancelled,
            progress,
            true,
            |_, _| Ok(None),
            |_, _| Ok(()),
        )?;
        Ok(reader)
    }

    /// Control-side verification that checks IEEE float payload finiteness and
    /// streams decoded stereo `f32` source frames (`<= 4096` frames per call)
    /// to a caller-created visitor during the single initial SHA-256 pass on
    /// fixed-frame WAV files.
    ///
    /// `init_visitor` receives `(sample_rate, source_frames)` for WAV layouts
    /// before page reading begins; returning `Ok(None)` skips frame decoding.
    /// The returned boolean is `true` iff every source frame in the verified
    /// layout was visited in order and (for float WAVs) verified finite.
    pub fn open_verifying_finite_with_wav_frames<V>(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
        init_visitor: impl FnOnce(u32, u64) -> Result<Option<V>, ImportError>,
        visit_frames: impl FnMut(&mut V, &[Frame]) -> Result<(), ImportError>,
    ) -> Result<(Self, Option<V>, bool), ImportError> {
        Self::open_with_progress_inner(
            path,
            limits,
            cancelled,
            progress,
            true,
            init_visitor,
            visit_frames,
        )
    }

    fn open_with_progress_inner<V>(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        mut cancelled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
        check_finite: bool,
        init_visitor: impl FnOnce(u32, u64) -> Result<Option<V>, ImportError>,
        mut visit_frames: impl FnMut(&mut V, &[Frame]) -> Result<(), ImportError>,
    ) -> Result<(Self, Option<V>, bool), ImportError> {
        let path = path.as_ref().to_path_buf();
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let (mut file, before) = open_source(&path)?;
        let captured_len = before.len();
        if captured_len > limits.reader.max_file_bytes {
            return Err(ImportError::LimitExceeded("input bytes"));
        }
        let captured_modified = before.modified()?;
        let page_count = page_count(captured_len)?;
        let requested_manifest_bytes = page_count
            .checked_mul(DIGEST_BYTES)
            .ok_or(ImportError::Invalid("verified page manifest size overflow"))?;
        if requested_manifest_bytes > limits.max_manifest_bytes {
            return Err(ImportError::LimitExceeded("verified page manifest bytes"));
        }
        let preliminary_layout =
            media::scan(&mut file, captured_len, limits.reader.max_header_count)?;
        preliminary_layout.require_seekable()?;
        if preliminary_layout.frames() > limits.reader.max_source_frames {
            return Err(ImportError::LimitExceeded("source frames"));
        }
        check_metadata(&file, captured_len, captured_modified)?;
        let mut page_digests = Vec::new();
        page_digests
            .try_reserve_exact(page_count)
            .map_err(|_| ImportError::AllocationFailed)?;
        let allocated_manifest_bytes = page_digests
            .capacity()
            .checked_mul(DIGEST_BYTES)
            .ok_or(ImportError::Invalid("verified page manifest size overflow"))?;
        if allocated_manifest_bytes > limits.max_manifest_bytes {
            return Err(ImportError::LimitExceeded("verified page manifest bytes"));
        }

        let mut float_scanner = check_finite
            .then(|| FloatFiniteScanner::for_layout(&preliminary_layout))
            .flatten();

        let (mut visitor, mut frame_scanner, mut frame_buf) =
            if let media::MediaLayout::Wav(wav_layout) = preliminary_layout {
                let visitor = init_visitor(wav_layout.format.sample_rate, wav_layout.frames)?;
                if visitor.is_some() {
                    let scanner = WavFrameScanner::new(wav_layout);
                    let mut buf = Vec::new();
                    if scanner.is_some() && buf.try_reserve_exact(FRAME_VISITOR_BATCH).is_ok() {
                        buf.resize(FRAME_VISITOR_BATCH, [0.0; 2]);
                        (visitor, scanner, buf)
                    } else {
                        (None, None, Vec::new())
                    }
                } else {
                    (None, None, Vec::new())
                }
            } else {
                (None, None, Vec::new())
            };

        let mut scratch = allocate_page_scratch()?;
        let mut chunk_buf = Vec::new();
        let max_chunk_pages = if page_count > 1 {
            let target = page_count.min(OPEN_READ_CHUNK_PAGES);
            if chunk_buf.try_reserve_exact(target * PAGE_BYTES).is_ok() {
                chunk_buf.resize(target * PAGE_BYTES, 0);
                target
            } else {
                1
            }
        } else {
            1
        };

        let mut raw_page_reads = 0_u64;
        let mut verified_page0_layout: Option<media::MediaLayout> = None;
        file.seek(SeekFrom::Start(0))?;
        let mut file_pos = Some(0_u64);
        let mut page = 0_usize;
        while page < page_count {
            if cancelled() {
                return Err(ImportError::Cancelled);
            }
            let pages_in_chunk = (page_count - page).min(max_chunk_pages);
            let chunk_start = page_start(page)?;
            let chunk_len = usize::try_from(
                (captured_len - chunk_start)
                    .min(u64::try_from(pages_in_chunk * PAGE_BYTES).unwrap_or(u64::MAX)),
            )
            .map_err(|_| ImportError::Invalid("verified chunk length overflow"))?;
            let read_slice = if max_chunk_pages > 1 {
                &mut chunk_buf[..chunk_len]
            } else {
                &mut scratch[..chunk_len]
            };
            if file_pos != Some(chunk_start) {
                file.seek(SeekFrom::Start(chunk_start))?;
            }
            if let Err(error) = file.read_exact(read_slice) {
                return Err(if error.kind() == io::ErrorKind::UnexpectedEof {
                    ImportError::SourceChanged
                } else {
                    ImportError::Io(error)
                });
            }
            file_pos = chunk_start.checked_add(chunk_len as u64);
            check_metadata(&file, captured_len, captured_modified)?;

            for local in 0..pages_in_chunk {
                if local > 0 && cancelled() {
                    return Err(ImportError::Cancelled);
                }
                let p = page + local;
                let p_start = page_start(p)?;
                let p_len = page_len(captured_len, p_start)?;
                let offset = local * PAGE_BYTES;
                let page_bytes = &read_slice[offset..offset + p_len];
                raw_page_reads += 1;
                let page_digest: [u8; DIGEST_BYTES] = Sha256::digest(page_bytes).into();
                if p == 0 {
                    // Fast path: when all container headers fit in the first 64 KiB
                    // page (the overwhelming majority of audio files), verify the
                    // layout directly from the already-hashed page 0 bytes so
                    // `open_with_cancel` never re-reads or re-hashes page 0.
                    let mut cursor = io::Cursor::new(page_bytes);
                    if let Ok(layout) =
                        media::scan(&mut cursor, captured_len, limits.reader.max_header_count)
                    {
                        verified_page0_layout = Some(layout);
                    }
                }
                if let Some(scanner) = float_scanner.as_mut() {
                    scanner.observe_page(p_start, page_bytes);
                }
                if let (Some(scanner), Some(state)) = (frame_scanner.as_mut(), visitor.as_mut()) {
                    scanner.observe_page(p_start, page_bytes, &mut frame_buf, |frames| {
                        visit_frames(state, frames)
                    })?;
                }
                page_digests.push(page_digest);
                progress(p + 1, page_count);
            }
            page += pages_in_chunk;
        }
        check_metadata(&file, captured_len, captured_modified)?;
        let finite_verified = float_scanner
            .as_ref()
            .is_some_and(FloatFiniteScanner::is_complete_and_finite);
        let frames_visited_complete = frame_scanner.as_ref().is_some_and(|scanner| {
            scanner.is_complete() && (scanner.encoding() != 3 || finite_verified)
        });
        let manifest =
            VerifiedWavManifest::from_verified_pages(captured_len, captured_modified, page_digests);
        if let Some(layout) = verified_page0_layout {
            if layout != preliminary_layout {
                return Err(ImportError::SourceChanged);
            }
            layout.require_seekable()?;
            if layout.frames() > limits.reader.max_source_frames {
                return Err(ImportError::LimitExceeded("source frames"));
            }
            if finite_verified {
                manifest.mark_finite();
            }
            return Ok((
                Self {
                    file,
                    file_pos,
                    path,
                    layout,
                    flac_cursor: flac::FlacStreamCursor::default(),
                    max_window_frames: limits.reader.max_window_frames,
                    manifest,
                    raw_page_reads,
                    #[cfg(feature = "test-support")]
                    page_read_failure_after: None,
                    cached_page: None,
                    scratch,
                },
                visitor,
                frames_visited_complete,
            ));
        }
        let mut reader = Self::scan_verified(file, path, limits, manifest, scratch, cancelled)?;
        reader.raw_page_reads += raw_page_reads;
        if reader.layout != preliminary_layout {
            return Err(ImportError::SourceChanged);
        }
        if finite_verified {
            reader.manifest.mark_finite();
        }
        Ok((reader, visitor, frames_visited_complete))
    }

    /// Reopen a file under a manifest captured by an earlier complete open,
    /// without re-hashing it. The file must keep the manifest's exact length
    /// and modification time; otherwise this refuses with
    /// [`ImportError::SourceChanged`] and the caller re-verifies with a full
    /// [`Self::open_with_cancel`]. Only the header pages the layout scan
    /// touches are read, each verified against its digest; the current
    /// `limits` still bound the file, manifest and layout.
    pub fn open_verified_with_cancel(
        path: impl AsRef<Path>,
        limits: VerifiedWavReaderLimits,
        manifest: VerifiedWavManifest,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, ImportError> {
        let path = path.as_ref().to_path_buf();
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let (file, before) = open_source(&path)?;
        crate::file_identity::check_observation(&before, manifest.file_len(), manifest.modified())?;
        if manifest.file_len() > limits.reader.max_file_bytes {
            return Err(ImportError::LimitExceeded("input bytes"));
        }
        if manifest.manifest_bytes() > limits.max_manifest_bytes {
            return Err(ImportError::LimitExceeded("verified page manifest bytes"));
        }
        if page_count(manifest.file_len())? != manifest.page_digests().len() {
            return Err(ImportError::Invalid(
                "verified page manifest does not cover the file",
            ));
        }
        Self::scan_verified(
            file,
            path,
            limits,
            manifest,
            allocate_page_scratch()?,
            cancelled,
        )
    }

    /// Scan the layout through digest-verified pages and finish construction.
    fn scan_verified(
        mut file: File,
        path: PathBuf,
        limits: VerifiedWavReaderLimits,
        manifest: VerifiedWavManifest,
        mut scratch: Box<[u8]>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Self, ImportError> {
        let (captured_len, captured_modified) = (manifest.file_len(), manifest.modified());
        let mut cached_page = None;
        let mut file_pos = None;
        let mut raw_page_reads = 0_u64;
        #[cfg(feature = "test-support")]
        let mut page_read_failure_after = None;
        let layout = {
            check_metadata(&file, captured_len, captured_modified)?;
            let mut verified = VerifiedPageReader::new(
                VerifiedPageIo {
                    file: &mut file,
                    file_pos: &mut file_pos,
                    digests: manifest.page_digests(),
                    scratch: &mut scratch,
                    cached_page: &mut cached_page,
                },
                (captured_len, captured_modified),
                &mut cancelled,
                PageReadAccounting {
                    reads: &mut raw_page_reads,
                    coverage: None,
                },
                #[cfg(feature = "test-support")]
                &mut page_read_failure_after,
            );
            media::scan(&mut verified, captured_len, limits.reader.max_header_count)
                .map_err(map_verified_error)?
        };
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        check_metadata(&file, captured_len, captured_modified)?;
        layout.require_seekable()?;
        if layout.frames() > limits.reader.max_source_frames {
            return Err(ImportError::LimitExceeded("source frames"));
        }
        Ok(Self {
            file,
            file_pos,
            path,
            layout,
            flac_cursor: flac::FlacStreamCursor::default(),
            max_window_frames: limits.reader.max_window_frames,
            manifest,
            raw_page_reads,
            #[cfg(feature = "test-support")]
            page_read_failure_after: None,
            cached_page: None,
            scratch,
        })
    }
}
