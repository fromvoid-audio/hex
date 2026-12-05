//! Content-verified random-access audio reads (WAV, RF64/BW64, AIFF/AIFC, FLAC) over captured raw-file pages.
use crate::file_identity::{check_metadata, open_source};
use crate::{ImportError, WavReaderLimits, aiff, flac, media, wav};
use hex_pcm::Frame;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

pub const VERIFIED_WAV_PAGE_BYTES: usize = 64 * 1024;
const PAGE_BYTES: usize = VERIFIED_WAV_PAGE_BYTES;
/// Chunk size (in 64 KiB pages) read per `read()`/`fstat()` cycle during initial
/// sequential verification (1 MiB). Keeps exact 64 KiB page digests and per-page
/// cancellation while cutting syscall overhead 16x on external/USB volumes.
const OPEN_READ_CHUNK_PAGES: usize = 16;
const FRAME_VISITOR_BATCH: usize = 4096;
const DIGEST_BYTES: usize = 32;
// Control-worker stack staging only; no retained reader/page/manifest growth.
const DECODE_BATCH_BYTES: usize = 8 * 1024;

/// Limits for verified sources. Manifest capacity is bounded independently of
/// source bytes and is checked before hashing begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedWavReaderLimits {
    pub reader: WavReaderLimits,
    pub max_manifest_bytes: usize,
}

impl VerifiedWavReaderLimits {
    pub const fn new(reader: WavReaderLimits, max_manifest_bytes: usize) -> Self {
        Self {
            reader,
            max_manifest_bytes,
        }
    }
}

/// Immutable result of one complete verification: the whole-file fingerprint,
/// ordered page digests and the file length/modification time they were
/// captured under. Clones share one digest allocation, so a holder that already
/// accounts for the owner DATA and [`Self::manifest_bytes`] can hand it to another reader without
/// a second copy.
#[derive(Clone, Debug)]
pub struct VerifiedWavManifest {
    facts: Arc<SharedManifest>,
}

// The proof describes the hashed content, never a pathname. Keep it out
// of identity comparisons. Later reads still verify every served page.
#[derive(Debug)]
struct SharedManifest {
    identity: ManifestFacts,
    finite: AtomicBool,
}

#[derive(Debug, PartialEq, Eq)]
struct ManifestFacts {
    file_len: u64,
    modified: SystemTime,
    fingerprint: [u8; DIGEST_BYTES],
    page_digests: Vec<[u8; DIGEST_BYTES]>,
}

impl PartialEq for VerifiedWavManifest {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.facts, &other.facts) || self.facts.identity == other.facts.identity
    }
}
impl Eq for VerifiedWavManifest {}

impl VerifiedWavManifest {
    /// Restore a prior, locally authenticated complete verification. The
    /// caller must establish the packet digest from a trusted local receipt and
    /// match the opened source's full metadata observation. A foreign sidecar
    /// alone is never sufficient. Served pages still check their SHA-256.
    pub fn from_local_analysis(
        identity: crate::SourceFileIdentity,
        fingerprint: [u8; DIGEST_BYTES],
        digests: &[u8],
        finite: bool,
        limits: VerifiedWavReaderLimits,
    ) -> Result<Self, ImportError> {
        let pages = page_count(identity.len())?;
        if identity.len() > limits.reader.max_file_bytes
            || digests.len() > limits.max_manifest_bytes
            || pages.checked_mul(DIGEST_BYTES) != Some(digests.len())
        {
            return Err(ImportError::LimitExceeded("invalid analysis page manifest"));
        }
        let mut page_digests = Vec::new();
        page_digests
            .try_reserve_exact(pages)
            .map_err(|_| ImportError::AllocationFailed)?;
        if page_digests
            .capacity()
            .checked_mul(DIGEST_BYTES)
            .is_none_or(|n| n > limits.max_manifest_bytes)
        {
            return Err(ImportError::LimitExceeded("analysis manifest allocation"));
        }
        for digest in digests.chunks_exact(DIGEST_BYTES) {
            let mut item = [0; DIGEST_BYTES];
            item.copy_from_slice(digest);
            page_digests.push(item);
        }
        if manifest_fingerprint(&page_digests) != fingerprint {
            return Err(ImportError::Invalid("inconsistent analysis fingerprint"));
        }
        Ok(Self {
            facts: Arc::new(SharedManifest {
                identity: ManifestFacts {
                    file_len: identity.len(),
                    modified: identity.modified(),
                    fingerprint,
                    page_digests,
                },
                finite: AtomicBool::new(finite),
            }),
        })
    }

    /// True only after a complete digest-checked finite float decode.
    pub fn has_finite_samples(&self) -> bool {
        self.facts.finite.load(Ordering::Relaxed)
    }

    /// Sized DATA in the shared manifest owner, excluding its digest backing
    /// and opaque Arc/allocator metadata. Count each actual owner or charge a
    /// conservative reservation per retained reader handle.
    pub const fn owner_payload_bytes() -> usize {
        std::mem::size_of::<SharedManifest>()
    }

    pub fn fingerprint(&self) -> &[u8; DIGEST_BYTES] {
        &self.facts.identity.fingerprint
    }
    pub fn file_len(&self) -> u64 {
        self.facts.identity.file_len
    }
    pub fn modified(&self) -> SystemTime {
        self.facts.identity.modified
    }
    pub fn page_digests(&self) -> &[[u8; DIGEST_BYTES]] {
        &self.facts.identity.page_digests
    }
    /// Allocated digest-vector payload, excluding allocator metadata.
    pub fn manifest_bytes(&self) -> usize {
        self.facts.identity.page_digests.capacity() * DIGEST_BYTES
    }
}

/// WAV reader backed by an ordered SHA-256 manifest of the opened descriptor.
/// Fingerprints are durable bytes; changing a library/backend must preserve
/// complete-file/page digests, rather than change source identities or schemas.
///
/// [`Self::open`] hashes the complete file once. It is not an atomic filesystem
/// snapshot: concurrent writes with restored metadata can produce a hybrid
/// manifest. [`Self::open_verified_with_cancel`] instead reuses a manifest from
/// an earlier complete open when the file's length and modification time still
/// match. It reads only the pages its header scan touches. Either way, every
/// later parser/data access verifies complete raw pages and serves the exact
/// verified page bytes from one fixed scratch buffer.
///
/// Residual risk of reuse: an edit that keeps the same length and modification
/// time is not seen at open. A page it changed fails as
/// [`ImportError::SourceChanged`] when that page is read, so changed bytes are
/// never served; pages never read are never checked.
pub struct VerifiedWavReader {
    file: File,
    file_pos: Option<u64>,
    path: PathBuf,
    layout: media::MediaLayout,
    flac_cursor: flac::FlacStreamCursor,
    max_window_frames: usize,
    manifest: VerifiedWavManifest,
    raw_page_reads: u64,
    #[cfg(feature = "test-support")]
    page_read_failure_after: Option<u32>,
    cached_page: Option<usize>,
    scratch: Box<[u8]>,
}

/// A control-side verification pass borrowing its reader. Dropping this value
/// does not certify coverage; `finish` must verify every remaining page.
pub struct VerifiedWavCoverage<'a> {
    decoded_prefix: u64,
    reader: &'a mut VerifiedWavReader,
    covered: Vec<u8>,
    failed: bool,
}

// Construct the page directly on the heap. Verified readers are opened and returned
// by value on small dispatch-worker stacks during waveform detail reads.
fn allocate_page_scratch() -> Result<Box<[u8]>, ImportError> {
    let mut page = Vec::new();
    page.try_reserve_exact(PAGE_BYTES)
        .map_err(|_| ImportError::AllocationFailed)?;
    page.resize(PAGE_BYTES, 0);
    Ok(page.into_boxed_slice())
}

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

        let mut float_scanner = if check_finite {
            match preliminary_layout {
                media::MediaLayout::Wav(wav_layout) if wav_layout.format.encoding == 3 => {
                    FloatFiniteScanner::new(
                        wav_layout.data_offset,
                        wav_layout.data_bytes,
                        wav_layout.format.bits_per_sample,
                        false,
                    )
                }
                media::MediaLayout::Aiff(aiff_layout)
                    if aiff_layout.format.encoding == crate::aiff::AiffEncoding::FloatBe =>
                {
                    FloatFiniteScanner::new(
                        aiff_layout.data_offset,
                        aiff_layout.data_bytes,
                        aiff_layout.format.bits_per_sample,
                        true,
                    )
                }
                _ => None,
            }
        } else {
            None
        };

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
        let fingerprint = manifest_fingerprint(&page_digests);
        let finite_verified = float_scanner
            .as_ref()
            .is_some_and(FloatFiniteScanner::is_complete_and_finite);
        let frames_visited_complete = frame_scanner.as_ref().is_some_and(|scanner| {
            scanner.is_complete() && (scanner.encoding() != 3 || finite_verified)
        });
        let manifest = VerifiedWavManifest {
            facts: Arc::new(SharedManifest {
                finite: AtomicBool::new(false),
                identity: ManifestFacts {
                    file_len: captured_len,
                    modified: captured_modified,
                    fingerprint,
                    page_digests,
                },
            }),
        };
        if let Some(layout) = verified_page0_layout {
            if layout != preliminary_layout {
                return Err(ImportError::SourceChanged);
            }
            layout.require_seekable()?;
            if layout.frames() > limits.reader.max_source_frames {
                return Err(ImportError::LimitExceeded("source frames"));
            }
            if finite_verified {
                manifest.facts.finite.store(true, Ordering::Relaxed);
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
            reader.manifest.facts.finite.store(true, Ordering::Relaxed);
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

    /// Lightweight metadata check verifying the opened file descriptor still
    /// matches the manifest's captured length and modification time without
    /// reading or hashing any audio pages from disk. Invalidates the cached
    /// raw page on mismatch.
    pub fn verify_metadata(&mut self) -> Result<(), ImportError> {
        let (captured_len, captured_modified) =
            (self.manifest.file_len(), self.manifest.modified());
        if let Err(error) = check_metadata(&self.file, captured_len, captured_modified) {
            self.cached_page = None;
            return Err(error);
        }
        Ok(())
    }

    /// The complete verification this reader serves pages under. Cloning it
    /// shares the digest allocation.
    pub fn manifest(&self) -> &VerifiedWavManifest {
        &self.manifest
    }

    /// Raw file pages this reader has read from disk since opening, including
    /// any complete-file hash. A read-cost diagnostic; pages served again from
    /// the one-page cache are not counted.
    pub fn raw_page_reads(&self) -> u64 {
        self.raw_page_reads
    }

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

    /// Inject one generic I/O error before the page read following this many
    /// successful raw page reads. Cached-page hits do not advance the plan.
    /// The inline, one-shot plan allocates nothing, changes no file bytes and
    /// never bypasses cancellation, metadata or digest validation. Only explicit
    /// test-support builds expose it; readers start with no injected failure.
    #[cfg(feature = "test-support")]
    pub fn fail_page_read_after(&mut self, successful_reads: u32) {
        self.page_read_failure_after = Some(successful_reads);
    }

    /// Discard an unused test-only read failure, allowing a caller to scope its
    /// plan to one request even when that request reads fewer raw pages.
    #[cfg(feature = "test-support")]
    pub fn clear_page_read_failure(&mut self) {
        self.page_read_failure_after = None;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn fingerprint(&self) -> &[u8; DIGEST_BYTES] {
        self.manifest.fingerprint()
    }

    /// Ordered SHA-256 digests for consecutive `VERIFIED_WAV_PAGE_BYTES` raw
    /// file pages. The final digest covers only the remaining file bytes.
    pub fn page_digests(&self) -> &[[u8; DIGEST_BYTES]] {
        self.manifest.page_digests()
    }

    /// Allocated digest-vector payload, excluding allocator metadata.
    pub fn page_manifest_bytes(&self) -> usize {
        self.manifest.manifest_bytes()
    }

    pub fn sample_rate(&self) -> u32 {
        self.layout.sample_rate()
    }

    pub const fn source_frames(&self) -> u64 {
        self.layout.frames()
    }

    pub const fn max_window_frames(&self) -> usize {
        self.max_window_frames
    }

    pub const fn channels(&self) -> u16 {
        2
    }

    pub const fn source_channels(&self) -> u16 {
        self.layout.source_channels()
    }

    pub const fn bits_per_sample(&self) -> u16 {
        self.layout.bits_per_sample()
    }

    pub const fn encoding(&self) -> u16 {
        self.layout.compat_encoding()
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
            for page in 0..verified.digests.len() {
                if verified
                    .accounting
                    .coverage
                    .as_ref()
                    .and_then(|seen| seen.get(page))
                    .copied()
                    != Some(1)
                {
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
            reader.manifest.facts.finite.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Derive a deterministic 32-byte manifest fingerprint from the verified page
/// digests in one pass (matching raw SHA-256 directly for single-page files,
/// and hashing the ordered 32-byte page digests for multi-page files so large
/// sources are hashed once instead of twice on open).
fn manifest_fingerprint(page_digests: &[[u8; DIGEST_BYTES]]) -> [u8; DIGEST_BYTES] {
    if page_digests.len() == 1 {
        return page_digests[0];
    }
    let mut hasher = Sha256::new();
    for digest in page_digests {
        hasher.update(digest);
    }
    hasher.finalize().into()
}

struct PageReadAccounting<'a> {
    reads: &'a mut u64,
    coverage: Option<&'a mut [u8]>,
}

/// Single-pass IEEE float finiteness scanner for verified WAV and AIFF-C opening.
/// Checks every sample byte within `[data_offset .. data_offset + data_bytes]`
/// as pages are read and hashed, including samples straddling 64 KiB boundaries.
struct FloatFiniteScanner {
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

    fn observe_page(&mut self, page_start: u64, page: &[u8]) {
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

    fn is_complete_and_finite(&self) -> bool {
        self.all_finite
            && self.carry_len == 0
            && self.checked_bytes == self.data_end.saturating_sub(self.data_start)
    }
}

/// Single-pass fixed-frame WAV decoder paired with the initial SHA-256 page
/// pass. Decodes contiguous frames directly via [`wav::decode_chunk_into`] in
/// bounded batches (`<= FRAME_VISITOR_BATCH`) and handles frames straddling
/// 64 KiB page boundaries via a 32-byte carry buffer.
struct WavFrameScanner {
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
    fn new(layout: wav::Layout) -> Option<Self> {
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

    fn encoding(&self) -> u16 {
        self.format.encoding
    }

    fn observe_page(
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

    fn is_complete(&self) -> bool {
        self.contiguous && self.carry_len == 0 && self.frames_visited == self.expected_frames
    }
}

struct VerifiedPageIo<'a> {
    file: &'a mut File,
    file_pos: &'a mut Option<u64>,
    digests: &'a [[u8; DIGEST_BYTES]],
    scratch: &'a mut [u8],
    cached_page: &'a mut Option<usize>,
}

struct VerifiedPageReader<'a> {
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
    fn new(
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

    fn load_page(&mut self, page: usize) -> io::Result<()> {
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
    fn decode_fixed_frames_into(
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

fn page_count(file_len: u64) -> Result<usize, ImportError> {
    let pages =
        file_len / PAGE_BYTES as u64 + u64::from(!file_len.is_multiple_of(PAGE_BYTES as u64));
    usize::try_from(pages).map_err(|_| ImportError::Invalid("verified page count overflow"))
}

fn page_start(page: usize) -> Result<u64, ImportError> {
    u64::try_from(page)
        .ok()
        .and_then(|index| index.checked_mul(PAGE_BYTES as u64))
        .ok_or(ImportError::Invalid("verified page offset overflow"))
}

fn page_len(file_len: u64, start: u64) -> Result<usize, ImportError> {
    if start >= file_len {
        return Err(ImportError::Invalid("verified page starts beyond file"));
    }
    usize::try_from((file_len - start).min(PAGE_BYTES as u64))
        .map_err(|_| ImportError::Invalid("verified page length overflow"))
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

fn map_io_error(error: io::Error) -> ImportError {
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

fn map_verified_error(error: ImportError) -> ImportError {
    match error {
        ImportError::Io(error) => map_io_error(error),
        other => other,
    }
}

/// Variable reader data, excluding its separately budgeted fixed-size page and
/// operating-system file state. This observation does not certify file lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedReaderDataLayout {
    pub path_capacity: usize,
    pub manifest_owner_payload_bytes: usize,
    pub manifest_capacity: usize,
    pub manifest_element_bytes: usize,
}
impl VerifiedWavReader {
    pub fn control_data_layout(&self) -> VerifiedReaderDataLayout {
        let Self {
            file: _,
            file_pos: _,
            path,
            layout: _,
            flac_cursor: _,
            max_window_frames: _,
            manifest,
            raw_page_reads: _,
            #[cfg(feature = "test-support")]
                page_read_failure_after: _,
            cached_page: _,
            scratch: _,
        } = self;
        VerifiedReaderDataLayout {
            path_capacity: path.capacity(),
            manifest_owner_payload_bytes: VerifiedWavManifest::owner_payload_bytes(),
            manifest_capacity: manifest.manifest_bytes() / DIGEST_BYTES,
            manifest_element_bytes: std::mem::size_of::<[u8; DIGEST_BYTES]>(),
        }
    }
}

#[cfg(test)]
#[path = "verified_stream_tests.rs"]
mod tests;
