//! SHA-256 page manifest, reader limits, and raw page geometry helpers.

use super::{DIGEST_BYTES, PAGE_BYTES};
use crate::{ImportError, WavReaderLimits};
use sha2::{Digest, Sha256};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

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

    pub(super) fn from_verified_pages(
        file_len: u64,
        modified: SystemTime,
        page_digests: Vec<[u8; DIGEST_BYTES]>,
    ) -> Self {
        let fingerprint = manifest_fingerprint(&page_digests);
        Self {
            facts: Arc::new(SharedManifest {
                finite: AtomicBool::new(false),
                identity: ManifestFacts {
                    file_len,
                    modified,
                    fingerprint,
                    page_digests,
                },
            }),
        }
    }

    pub(super) fn mark_finite(&self) {
        self.facts.finite.store(true, Ordering::Relaxed);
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

/// Derive a deterministic 32-byte manifest fingerprint from the verified page
/// digests in one pass (matching raw SHA-256 directly for single-page files,
/// and hashing the ordered 32-byte page digests for multi-page files so large
/// sources are hashed once instead of twice on open).
pub(super) fn manifest_fingerprint(page_digests: &[[u8; DIGEST_BYTES]]) -> [u8; DIGEST_BYTES] {
    if page_digests.len() == 1 {
        return page_digests[0];
    }
    let mut hasher = Sha256::new();
    for digest in page_digests {
        hasher.update(digest);
    }
    hasher.finalize().into()
}

// Construct the page directly on the heap. Verified readers are opened and returned
// by value on small dispatch-worker stacks during waveform detail reads.
pub(super) fn allocate_page_scratch() -> Result<Box<[u8]>, ImportError> {
    let mut page = Vec::new();
    page.try_reserve_exact(PAGE_BYTES)
        .map_err(|_| ImportError::AllocationFailed)?;
    page.resize(PAGE_BYTES, 0);
    Ok(page.into_boxed_slice())
}

pub(super) fn page_count(file_len: u64) -> Result<usize, ImportError> {
    let pages =
        file_len / PAGE_BYTES as u64 + u64::from(!file_len.is_multiple_of(PAGE_BYTES as u64));
    usize::try_from(pages).map_err(|_| ImportError::Invalid("verified page count overflow"))
}

pub(super) fn page_start(page: usize) -> Result<u64, ImportError> {
    u64::try_from(page)
        .ok()
        .and_then(|index| index.checked_mul(PAGE_BYTES as u64))
        .ok_or(ImportError::Invalid("verified page offset overflow"))
}

pub(super) fn page_len(file_len: u64, start: u64) -> Result<usize, ImportError> {
    if start >= file_len {
        return Err(ImportError::Invalid("verified page starts beyond file"));
    }
    usize::try_from((file_len - start).min(PAGE_BYTES as u64))
        .map_err(|_| ImportError::Invalid("verified page length overflow"))
}
