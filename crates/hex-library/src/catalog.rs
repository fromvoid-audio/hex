//! Recursive, bounded sample discovery. All calls belong on control workers.
use crate::LibraryEntry;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize},
};

mod database;
mod directory;
mod fingerprint;
mod lookup;
mod query;
mod relocate;
mod scan;
mod tags;
#[cfg(test)]
mod taxonomy_tests;
#[cfg(test)]
mod tests;

pub use fingerprint::{FINGERPRINT_BLOCK, Fingerprint};
pub use hex_pcm::header::{AudioCodec, AudioHeaderMetadata, parse_audio_header};
pub use lookup::{CatalogMatch, MAX_CANDIDATES, MatchKind, MissingSample};
pub use scan::{scan_samples, scan_samples_with};

pub const MAX_SAMPLES: usize = 50_000;
pub const MAX_SCAN_ENTRIES: usize = 500_000;
pub const MAX_SCAN_DEPTH: usize = 64;
pub const MAX_DIRECTORIES: usize = 16_384;
const MAX_SCAN_DIAGNOSTICS: usize = 16;
/// Maximum distinct user tags attached to a single sample path or item key.
pub const MAX_TAGS_PER_SAMPLE: usize = 32;
/// Maximum UTF-8 byte length of a normalized user tag or collection name.
pub const MAX_TAG_BYTES: usize = 64;
/// Maximum distinct non-path browser items (devices, plugins) carrying tags.
pub const MAX_TAGGED_ITEMS: usize = 16_384;
/// Maximum UTF-8 byte length of a non-path browser item tag key.
pub const MAX_ITEM_KEY_BYTES: usize = 4_096;
/// Maximum persistent user collections stored in one sample catalog.
pub const MAX_COLLECTIONS: usize = 64;
pub(super) const MAX_PATH_BYTES: usize = 16_384;
pub(super) const MAX_CATALOG_BYTES: usize = 32 * 1024 * 1024;

/// A derived sample database with audio header metadata and persistent user tags/collections.
/// Original paths remain the import/preview identity.
#[derive(Clone, Debug, Default)]
pub struct SampleCatalog {
    entries: Vec<LibraryEntry>,
    /// Pre-folded lowercase paths parallel to `entries`, keeping interactive search
    /// keystrokes free of per-entry `PathBuf` lowercasing allocations.
    folded_paths: Vec<String>,
    /// File facts keyed by original path. Entries loaded from a version 1 cache
    /// have no record until the next scan inspects them.
    records: HashMap<PathBuf, SampleRecord>,
    /// Persistent lowercase user tags keyed by original sample/file/folder path.
    tags: HashMap<PathBuf, BTreeSet<String>>,
    /// Persistent lowercase user tags keyed by non-path browser item keys
    /// (such as native devices and VST3/CLAP plug-ins).
    item_tags: BTreeMap<String, BTreeSet<String>>,
    /// Derived inverted tag-count index (`normalized_tag -> tagged item count`) kept in sync
    /// with `tags` and `item_tags` for O(1) tag membership and `all_tags` lookups.
    tag_counts: HashMap<String, usize>,
    /// Persistent bounded hierarchical taxonomy (`tag -> optional parent tag`).
    tag_taxonomy: BTreeMap<String, Option<String>>,
    /// Derived inverted taxonomy adjacency (`parent_tag -> direct child tags`) kept in sync
    /// with `tag_taxonomy` for O(|subtree|) `tag_descendants` expansion.
    taxonomy_children: BTreeMap<String, Vec<String>>,
    /// Persistent named collections of original sample paths.
    collections: BTreeMap<String, BTreeSet<PathBuf>>,
}

impl PartialEq for SampleCatalog {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.records == other.records
            && self.tags == other.tags
            && self.item_tags == other.item_tags
            && self.tag_taxonomy == other.tag_taxonomy
            && self.collections == other.collections
    }
}

impl Eq for SampleCatalog {}

/// Facts recorded for one sample file when it was last scanned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SampleRecord {
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch; 0 when unavailable.
    pub modified_ns: u64,
    /// `None` when the file could not be read; such entries stay browseable.
    pub fingerprint: Option<Fingerprint>,
    /// Lightweight audio header facts captured during the single fingerprint read.
    pub audio: Option<AudioHeaderMetadata>,
    /// Whether lightweight audio header parsing was attempted for this record
    /// (`false` for legacy `hexsmp2` records so the next scan populates metadata).
    pub audio_inspected: bool,
}

/// Sort order for metadata-aware browser queries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogSort {
    #[default]
    NameAsc,
    NameDesc,
    DurationAsc,
    DurationDesc,
    SampleRateDesc,
    SampleRateAsc,
    BitDepthDesc,
    SizeDesc,
}

/// Structured query combining free-text search, user tags/collections, audio header
/// filters, and deterministic sort order. Structured and inline audio filters must
/// both match. Runs purely in memory with zero disk I/O.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogQuery<'a> {
    pub text: &'a str,
    pub source: Option<&'a Path>,
    pub tag: Option<&'a str>,
    /// Optional multi-group tag filter: OR within each non-empty group (expanding
    /// hierarchical descendants), AND across groups.
    pub tag_groups: &'a [Vec<String>],
    pub collection: Option<&'a str>,
    pub codec: Option<AudioCodec>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub min_duration_ms: Option<u64>,
    pub max_duration_ms: Option<u64>,
    pub sort: CatalogSort,
}

#[derive(Debug, Default)]
pub struct CatalogScan {
    pub catalog: SampleCatalog,
    /// Bounded per-folder errors; a failed folder does not hide other roots.
    pub errors: Vec<String>,
    pub truncated: bool,
    /// The scan stopped early on request; its catalog is partial and must not
    /// replace a complete one.
    pub cancelled: bool,
    /// Configured roots that no longer exist, in input order.
    pub missing_roots: Vec<PathBuf>,
    /// Configured root folders denied by OS permissions (`ErrorKind::PermissionDenied`).
    pub permission_denied_roots: Vec<PathBuf>,
    /// Nested subfolders skipped due to OS permission denial (bounded by `MAX_SCAN_DIAGNOSTICS`).
    pub permission_denied_subdirs: Vec<PathBuf>,
    /// Files fingerprinted by reading their contents during this scan.
    pub fingerprinted: usize,
    /// Files whose previous record was reused because size and mtime matched.
    pub reused: usize,
    /// Sample files that could not be inspected or read.
    pub unreadable: usize,
}

/// Optional inputs for an incremental, cancellable scan.
#[derive(Clone, Copy, Default)]
pub struct ScanControl<'a> {
    /// The last catalog; unchanged files (same size and mtime) reuse its records.
    pub previous: Option<&'a SampleCatalog>,
    /// Set from any thread to stop the scan at the next entry.
    pub cancel: Option<&'a AtomicBool>,
    /// Incremented once per inspected directory entry, for progress display.
    pub progress: Option<&'a AtomicUsize>,
    /// Optional user home directory used to skip OS-protected app media containers
    /// (such as `~/Music/Music`) during recursive subfolder traversal.
    pub home: Option<&'a Path>,
}

impl SampleCatalog {
    pub fn entries(&self) -> &[LibraryEntry] {
        &self.entries
    }

    pub fn record(&self, path: &Path) -> Option<&SampleRecord> {
        self.records.get(path)
    }

    pub fn audio_metadata(&self, path: &Path) -> Option<AudioHeaderMetadata> {
        self.records.get(path).and_then(|record| record.audio)
    }

    /// Discard cached records outside the current configured roots.
    pub fn retain_roots(&mut self, roots: &[PathBuf]) {
        let keep_entry = |entry: &LibraryEntry| {
            let keep = roots.iter().any(|root| entry.path.starts_with(root));
            if !keep {
                self.records.remove(&entry.path);
            }
            keep
        };
        if self.folded_paths.len() == self.entries.len() {
            let keep: Vec<bool> = self.entries.iter().map(keep_entry).collect();
            let mut keep_entries = keep.iter().copied();
            self.entries
                .retain(|_| keep_entries.next().unwrap_or(false));
            let mut keep_folded = keep.into_iter();
            self.folded_paths
                .retain(|_| keep_folded.next().unwrap_or(false));
        } else {
            self.entries.retain(keep_entry);
            self.rebuild_search_index();
        }
    }

    pub(super) fn rebuild_search_index(&mut self) {
        self.folded_paths.clear();
        self.folded_paths.reserve(self.entries.len());
        for entry in &self.entries {
            self.folded_paths.push(fold_path(&entry.path));
        }
    }
}

fn encoded_path_len(path: &Path) -> usize {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().len()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().count().saturating_mul(2)
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.to_string_lossy().len()
    }
}

pub(super) fn validate_sample_path(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("sample path must be absolute");
    }
    let len = encoded_path_len(path);
    if len == 0 || len > MAX_PATH_BYTES {
        return Err("sample path exceeds size limit");
    }
    Ok(())
}

pub(super) fn relocated_sample_path(new: &Path, relative: &Path) -> Result<PathBuf, &'static str> {
    let candidate = if relative.as_os_str().is_empty() {
        new.to_owned()
    } else {
        new.join(relative)
    };
    validate_sample_path(&candidate)?;
    Ok(candidate)
}

pub(super) fn validate_item_key(key: &str) -> Result<(), &'static str> {
    if key.is_empty() || key.len() > MAX_ITEM_KEY_BYTES {
        return Err("item key is empty or exceeds size limit");
    }
    if key.trim() != key || key.chars().any(char::is_control) {
        return Err("item key contains invalid whitespace or control characters");
    }
    Ok(())
}

pub(super) fn normalize_label(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("label must not be empty");
    }
    let normalized = trimmed.to_lowercase();
    if normalized.len() > MAX_TAG_BYTES {
        return Err("label exceeds 64 bytes");
    }
    if normalized.chars().any(char::is_control) {
        return Err("label must not contain control characters");
    }
    Ok(normalized)
}

fn fold_path(path: &Path) -> String {
    let lossy = path.to_string_lossy();
    if lossy.is_ascii() {
        lossy.to_ascii_lowercase()
    } else {
        lossy.to_lowercase()
    }
}
