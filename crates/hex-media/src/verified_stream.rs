//! Content-verified random-access audio reads (WAV, RF64/BW64, AIFF/AIFC, FLAC) over captured raw-file pages.

mod manifest;
mod open;
mod page_reader;
mod read;
mod scanners;

pub use self::manifest::{VerifiedWavManifest, VerifiedWavReaderLimits};
pub use self::read::VerifiedWavCoverage;

use crate::file_identity::check_metadata;
use crate::{ImportError, flac, media};
use std::{
    fs::File,
    path::{Path, PathBuf},
};

pub const VERIFIED_WAV_PAGE_BYTES: usize = 64 * 1024;
pub(super) const PAGE_BYTES: usize = VERIFIED_WAV_PAGE_BYTES;
/// Chunk size (in 64 KiB pages) read per `read()`/`fstat()` cycle during initial
/// sequential verification (1 MiB). Keeps exact 64 KiB page digests and per-page
/// cancellation while cutting syscall overhead 16x on external/USB volumes.
pub(super) const OPEN_READ_CHUNK_PAGES: usize = 16;
pub(super) const FRAME_VISITOR_BATCH: usize = 4096;
pub(super) const DIGEST_BYTES: usize = 32;
// Control-worker stack staging only; no retained reader/page/manifest growth.
pub(super) const DECODE_BATCH_BYTES: usize = 8 * 1024;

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
    pub(super) file: File,
    pub(super) file_pos: Option<u64>,
    pub(super) path: PathBuf,
    pub(super) layout: media::MediaLayout,
    pub(super) flac_cursor: flac::FlacStreamCursor,
    pub(super) max_window_frames: usize,
    pub(super) manifest: VerifiedWavManifest,
    pub(super) raw_page_reads: u64,
    #[cfg(feature = "test-support")]
    pub(super) page_read_failure_after: Option<u32>,
    pub(super) cached_page: Option<usize>,
    pub(super) scratch: Box<[u8]>,
}

impl VerifiedWavReader {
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

/// Variable reader data, excluding its separately budgeted fixed-size page and
/// operating-system file state. This observation does not certify file lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedReaderDataLayout {
    pub path_capacity: usize,
    pub manifest_owner_payload_bytes: usize,
    pub manifest_capacity: usize,
    pub manifest_element_bytes: usize,
}

#[cfg(test)]
#[path = "verified_stream_tests.rs"]
mod tests;
