//! Recursive, bounded sample discovery. All calls belong on control workers.
use crate::{
    DirectoryListing, EntryKind, LibraryEntry, MAX_RETAINED_ENTRIES, display_name, is_hidden,
    is_wav, sort_entries,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering},
};

mod database;
mod directory;
mod fingerprint;
mod header;
mod lookup;
#[cfg(test)]
mod taxonomy_tests;
#[cfg(test)]
mod tests;

pub use fingerprint::{FINGERPRINT_BLOCK, Fingerprint};
pub use header::{AudioCodec, AudioHeaderMetadata, parse_audio_header};
pub use lookup::{CatalogMatch, MAX_CANDIDATES, MatchKind, MissingSample};

pub const MAX_SAMPLES: usize = 50_000;
pub const MAX_SCAN_ENTRIES: usize = 500_000;
pub const MAX_SCAN_DEPTH: usize = 64;
pub const MAX_DIRECTORIES: usize = 16_384;
pub const MAX_ROOTS: usize = 16;
/// Maximum distinct user tags attached to a single sample path.
pub const MAX_TAGS_PER_SAMPLE: usize = 32;
/// Maximum UTF-8 byte length of a normalized user tag or collection name.
pub const MAX_TAG_BYTES: usize = 64;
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
    /// Persistent lowercase user tags keyed by original sample path.
    tags: HashMap<PathBuf, BTreeSet<String>>,
    /// Persistent bounded hierarchical taxonomy (`tag -> optional parent tag`).
    tag_taxonomy: BTreeMap<String, Option<String>>,
    /// Persistent named collections of original sample paths.
    collections: BTreeMap<String, BTreeSet<PathBuf>>,
}

impl PartialEq for SampleCatalog {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.records == other.records
            && self.tags == other.tags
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
    /// Nested subfolders skipped due to OS permission denial (bounded by `MAX_ROOTS`).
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

    /// Attach a normalized lowercase tag to `path`. Returns `Ok(true)` if newly added.
    pub fn add_tag(&mut self, path: &Path, tag: &str) -> Result<bool, &'static str> {
        validate_sample_path(path)?;
        let normalized = normalize_label(tag)?;
        if let Some(set) = self.tags.get_mut(path) {
            if set.contains(&normalized) {
                return Ok(false);
            }
            if set.len() >= MAX_TAGS_PER_SAMPLE {
                return Err("sample tag limit reached");
            }
            return Ok(set.insert(normalized));
        }
        if self.tags.len() >= MAX_SAMPLES {
            return Err("tagged sample limit reached");
        }
        let mut set = BTreeSet::new();
        set.insert(normalized);
        self.tags.insert(path.to_path_buf(), set);
        Ok(true)
    }

    /// Remove a tag from `path`. Returns `true` if the tag was present.
    pub fn remove_tag(&mut self, path: &Path, tag: &str) -> bool {
        let Ok(normalized) = normalize_label(tag) else {
            return false;
        };
        let removed = self
            .tags
            .get_mut(path)
            .is_some_and(|set| set.remove(&normalized));
        if self.tags.get(path).is_some_and(BTreeSet::is_empty) {
            self.tags.remove(path);
        }
        removed
    }

    /// Sorted tags attached to `path`.
    pub fn tags_for(&self, path: &Path) -> Option<&BTreeSet<String>> {
        self.tags.get(path)
    }

    /// All distinct tags currently defined in the taxonomy or attached to samples,
    /// sorted lexicographically.
    pub fn all_tags(&self) -> Vec<String> {
        let distinct: HashSet<_> = self
            .tag_taxonomy
            .keys()
            .chain(self.tags.values().flatten())
            .collect();
        let mut names: Vec<_> = distinct.into_iter().cloned().collect();
        names.sort_unstable();
        names
    }

    pub(crate) fn contains_normalized_tag(&self, name: &str) -> bool {
        self.tag_taxonomy.contains_key(name) || self.tags.values().any(|tags| tags.contains(name))
    }

    /// Persistent hierarchical tag taxonomy (`tag_name -> Option<parent_tag_name>`).
    pub fn tag_taxonomy(&self) -> &BTreeMap<String, Option<String>> {
        &self.tag_taxonomy
    }

    /// Expand `tag` to include itself plus all descendant tags in the hierarchy.
    pub fn tag_descendants(&self, tag: &str) -> BTreeSet<String> {
        let Ok(root) = normalize_label(tag) else {
            return BTreeSet::new();
        };
        if !self.tag_taxonomy.contains_key(&root)
            || !self
                .tag_taxonomy
                .values()
                .any(|parent| parent.as_deref() == Some(&root))
        {
            return BTreeSet::from([root]);
        }
        let mut out = BTreeSet::from([root.clone()]);
        for (name, parent) in &self.tag_taxonomy {
            let ancestors = std::iter::successors(parent.as_deref(), |parent| {
                self.tag_taxonomy.get(*parent).and_then(Option::as_deref)
            });
            if ancestors
                .take(crate::boundary::MAX_TAXONOMY_DEPTH)
                .any(|p| p == root)
            {
                out.insert(name.clone());
            }
        }
        out
    }

    /// Define or re-parent a tag in the persistent hierarchical taxonomy.
    /// Rejects empty/oversized labels, missing parents, cycles, and depth > 8.
    pub fn define_tag(&mut self, name: &str, parent: Option<&str>) -> Result<bool, &'static str> {
        let normalized = normalize_label(name)?;
        let normalized_parent = match parent {
            Some(p) => Some(normalize_label(p)?),
            None => None,
        };
        if let Some(ref parent_name) = normalized_parent {
            if parent_name == &normalized {
                return Err("tag cannot be its own parent");
            }
            if !self.tag_taxonomy.contains_key(parent_name) {
                return Err("parent tag does not exist");
            }
            // Check ancestry for cycles and depth ceiling.
            let mut cursor = Some(parent_name.as_str());
            let mut depth = 1_usize;
            let mut seen = BTreeSet::from([normalized.as_str()]);
            while let Some(node) = cursor {
                if !seen.insert(node) {
                    return Err("tag hierarchy cannot contain a cycle");
                }
                if depth > crate::boundary::MAX_TAXONOMY_DEPTH {
                    return Err("tag hierarchy depth limit reached");
                }
                cursor = self.tag_taxonomy.get(node).and_then(|p| p.as_deref());
                depth += 1;
            }
        }
        if !self.tag_taxonomy.contains_key(&normalized)
            && self.tag_taxonomy.len() >= crate::boundary::MAX_TAXONOMY_TAGS
        {
            return Err("taxonomy tag limit reached");
        }
        if self.tag_taxonomy.get(&normalized) == Some(&normalized_parent) {
            return Ok(false);
        }
        // A new leaf has no descendants. Moving an existing tag can push an
        // otherwise valid child's subtree past the database's depth limit.
        if let Some(previous) = self
            .tag_taxonomy
            .insert(normalized.clone(), normalized_parent)
            && let Err(error) = database::validate_taxonomy_map(&self.tag_taxonomy)
        {
            self.tag_taxonomy.insert(normalized, previous);
            return Err(error);
        }
        Ok(true)
    }

    /// Rename a tag across the taxonomy, child parent links, and all sample assignments.
    pub fn rename_tag(&mut self, old: &str, new: &str) -> Result<bool, &'static str> {
        let old_norm = normalize_label(old)?;
        let new_norm = normalize_label(new)?;
        if old_norm == new_norm {
            return Ok(false);
        }
        if !self.contains_normalized_tag(&old_norm) {
            return Err("tag does not exist");
        }
        if self.tag_taxonomy.contains_key(&new_norm) {
            return Err("destination tag already exists");
        }
        if let Some(parent) = self.tag_taxonomy.remove(&old_norm) {
            self.tag_taxonomy.insert(new_norm.clone(), parent);
            for p in self.tag_taxonomy.values_mut() {
                if p.as_deref() == Some(old_norm.as_str()) {
                    *p = Some(new_norm.clone());
                }
            }
        }
        for set in self.tags.values_mut() {
            if set.remove(&old_norm) {
                set.insert(new_norm.clone());
            }
        }
        Ok(true)
    }

    /// Merge `source` tag into `target`, moving sample assignments and re-parenting
    /// children while rejecting cycles into descendants.
    pub fn merge_tag(&mut self, source: &str, target: &str) -> Result<bool, &'static str> {
        let src = normalize_label(source)?;
        let dst = normalize_label(target)?;
        if src == dst {
            return Err("cannot merge a tag into itself");
        }
        if self.tag_descendants(&src).contains(&dst) {
            return Err("cannot merge a tag into its own descendant");
        }
        let mut taxonomy = self.tag_taxonomy.clone();
        taxonomy.remove(&src);
        taxonomy.entry(dst.clone()).or_insert(None);
        for parent in taxonomy.values_mut() {
            if parent.as_deref() == Some(src.as_str()) {
                *parent = Some(dst.clone());
            }
        }
        database::validate_taxonomy_map(&taxonomy)?;
        self.tag_taxonomy = taxonomy;
        for set in self.tags.values_mut() {
            if set.remove(&src) && set.len() < MAX_TAGS_PER_SAMPLE {
                set.insert(dst.clone());
            }
        }
        Ok(true)
    }

    /// Delete `name` from the taxonomy (promoting children to grandparent) and
    /// remove it from every sample assignment.
    pub fn delete_tag(&mut self, name: &str) -> bool {
        let Ok(norm) = normalize_label(name) else {
            return false;
        };
        let mut removed = false;
        if let Some(grandparent) = self.tag_taxonomy.remove(&norm) {
            removed = true;
            for parent in self.tag_taxonomy.values_mut() {
                if parent.as_deref() == Some(norm.as_str()) {
                    *parent = grandparent.clone();
                }
            }
        }
        self.tags.retain(|_, set| {
            if set.remove(&norm) {
                removed = true;
            }
            !set.is_empty()
        });
        removed
    }

    /// Rename a persistent collection without losing its members.
    pub fn rename_collection(&mut self, old: &str, new: &str) -> Result<bool, &'static str> {
        let old_norm = normalize_label(old)?;
        let new_norm = normalize_label(new)?;
        if old_norm == new_norm {
            return Ok(false);
        }
        if !self.collections.contains_key(&old_norm) {
            return Err("collection does not exist");
        }
        if self.collections.contains_key(&new_norm) {
            return Err("collection name already exists");
        }
        if let Some(members) = self.collections.remove(&old_norm) {
            self.collections.insert(new_norm, members);
        }
        Ok(true)
    }

    /// Create an empty named user collection. Returns `Ok(true)` if newly created.
    pub fn create_collection(&mut self, name: &str) -> Result<bool, &'static str> {
        let normalized = normalize_label(name)?;
        if self.collections.contains_key(&normalized) {
            return Ok(false);
        }
        if self.collections.len() >= MAX_COLLECTIONS {
            return Err("collection limit reached");
        }
        self.collections.insert(normalized, BTreeSet::new());
        Ok(true)
    }

    /// Delete a named collection. Returns `true` if it existed.
    pub fn delete_collection(&mut self, name: &str) -> bool {
        let Ok(normalized) = normalize_label(name) else {
            return false;
        };
        self.collections.remove(&normalized).is_some()
    }

    /// Add a sample path to a collection (creating the collection if bounded room exists).
    pub fn add_to_collection(
        &mut self,
        collection: &str,
        path: &Path,
    ) -> Result<bool, &'static str> {
        validate_sample_path(path)?;
        let normalized = normalize_label(collection)?;
        if !self.collections.contains_key(&normalized) {
            if self.collections.len() >= MAX_COLLECTIONS {
                return Err("collection limit reached");
            }
            self.collections.insert(normalized.clone(), BTreeSet::new());
        }
        let members = self
            .collections
            .get_mut(&normalized)
            .ok_or("collection is missing")?;
        if members.contains(path) {
            return Ok(false);
        }
        if members.len() >= MAX_SAMPLES {
            return Err("collection member limit reached");
        }
        Ok(members.insert(path.to_path_buf()))
    }

    /// Remove a sample path from a collection. Returns `true` if it was present.
    pub fn remove_from_collection(&mut self, collection: &str, path: &Path) -> bool {
        let Ok(normalized) = normalize_label(collection) else {
            return false;
        };
        self.collections
            .get_mut(&normalized)
            .is_some_and(|members| members.remove(path))
    }

    /// Sorted names of all persistent collections.
    pub fn collections(&self) -> Vec<String> {
        self.collections.keys().cloned().collect()
    }

    /// Member paths belonging to `collection`.
    pub fn collection_members(&self, collection: &str) -> Option<&BTreeSet<PathBuf>> {
        let normalized = normalize_label(collection).ok()?;
        self.collections.get(&normalized)
    }

    /// Sorted collection names that contain `path`.
    pub fn collections_for(&self, path: &Path) -> Vec<String> {
        self.collections
            .iter()
            .filter(|(_, members)| members.contains(path))
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Re-key records, tags, and collections under `old` to the same relative paths
    /// under `new` after a place was relocated, so a later incremental scan can reuse
    /// fingerprints of moved files whose size and mtime are unchanged. Paths outside `old` stay.
    pub fn relocate_root(&mut self, old: &Path, new: &Path) {
        if old == new || !old.is_absolute() || !new.is_absolute() {
            return;
        }
        self.relocate_entries(|path| remap_under_root(path, old, new));
        let mut moved_tags = Vec::new();
        self.tags.retain(|path, tags| {
            if tags.is_empty() {
                return false;
            }
            let Some(next) = remap_under_root(path, old, new) else {
                return true;
            };
            moved_tags.push((next, std::mem::take(tags)));
            false
        });
        for (path, tags) in moved_tags {
            self.merge_relocated_tags(path, tags);
        }
        for members in self.collections.values_mut() {
            let remapped: BTreeSet<PathBuf> = members
                .iter()
                .map(|path| remap_under_root(path, old, new).unwrap_or_else(|| path.clone()))
                .collect();
            *members = remapped;
        }
    }

    /// Relocate exactly one file after a name-preserving filesystem move. Missing samples
    /// with a shared path prefix retain their original tags and collections.
    pub fn relocate_file(&mut self, source: &Path, destination: &Path) {
        if source == destination
            || !source.is_absolute()
            || source.file_name().is_none()
            || source.file_name() != destination.file_name()
            || validate_sample_path(destination).is_err()
        {
            return;
        }
        self.relocate_entries(|path| (path == source).then(|| destination.to_owned()));
        if let Some(tags) = self.tags.remove(source) {
            self.merge_relocated_tags(destination.to_owned(), tags);
        }
        for members in self.collections.values_mut() {
            if members.remove(source) {
                members.insert(destination.to_owned());
            }
        }
    }

    fn merge_relocated_tags(&mut self, path: PathBuf, incoming: BTreeSet<String>) {
        // Keep destination assignments first. Incoming tags fill any free slots in order.
        let target = self.tags.entry(path).or_default();
        for tag in incoming {
            if target.len() >= MAX_TAGS_PER_SAMPLE {
                break;
            }
            target.insert(tag);
        }
    }

    fn relocate_entries(&mut self, remap: impl Fn(&Path) -> Option<PathBuf>) {
        let mut seen_destinations = HashMap::new();
        // A destination can also be another entry's original path.
        let mut moved_records = Vec::new();
        for entry in &mut self.entries {
            let Some(path) = remap(&entry.path) else {
                continue;
            };
            if let Some(record) = self.records.remove(&entry.path) {
                moved_records.push((path.clone(), record));
            }
            seen_destinations.insert(path.clone(), false);
            if let Some(name) = path.file_name()
                && entry.path.file_name() != Some(name)
            {
                entry.name = name.to_string_lossy().into_owned();
            }
            entry.path = path;
        }
        self.records.extend(moved_records);
        if !seen_destinations.is_empty() {
            // Only a relocation destination can be newly duplicated. Keep its first
            // entry in the original order, including when a record is absent.
            self.entries.retain(|entry| {
                seen_destinations
                    .get_mut(&entry.path)
                    .is_none_or(|seen| !std::mem::replace(seen, true))
            });
            sort_entries(&mut self.entries, true);
            self.rebuild_search_index();
        } else if self.folded_paths.len() != self.entries.len() {
            self.rebuild_search_index();
        }
    }

    /// Combine global sample matches with a bounded current-folder snapshot.
    /// Original-path identity deduplicates WAVs present in both sources while
    /// retaining current-folder WAVs outside configured sample roots. This does
    /// not enumerate files or recursively search projects.
    pub fn search_with_listing(
        &self,
        query: &str,
        listing: Option<&DirectoryListing>,
    ) -> Vec<LibraryEntry> {
        self.search_with_listing_in(query, None, listing)
    }

    /// The same indexed/current-folder composition scoped to one active Place.
    pub fn search_with_listing_in(
        &self,
        query: &str,
        source: Option<&Path>,
        listing: Option<&DirectoryListing>,
    ) -> Vec<LibraryEntry> {
        let lowered = query.to_lowercase();
        let parsed = parse_query_tokens(&lowered);
        if parsed.impossible {
            return Vec::new();
        }
        let inline_tag_sets = self.expand_inline_tags(&parsed);
        let mut entries = self.query_parsed(
            &CatalogQuery {
                text: query,
                source,
                ..CatalogQuery::default()
            },
            &parsed,
            &inline_tag_sets,
        );
        let mut folded = String::new();
        if let Some(listing) = listing {
            let collection_set = match parsed.inline_collection {
                Some(name) => match self.collections.get(name) {
                    Some(members) => Some(members),
                    None => return entries,
                },
                None => None,
            };
            let need_tags =
                !inline_tag_sets.is_empty() || (source.is_some() && !parsed.text_terms.is_empty());
            let need_audio = parsed.inline_rate.is_some()
                || parsed.inline_codec.is_some()
                || parsed.inline_channels.is_some();
            let folder_matches = listing
                .entries
                .iter()
                .take(MAX_RETAINED_ENTRIES)
                .filter(|entry| source.is_none_or(|root| entry.path.starts_with(root)))
                .filter(|entry| {
                    if let Some(members) = collection_set
                        && !members.contains(&entry.path)
                    {
                        return false;
                    }
                    let entry_tags = if need_tags {
                        self.tags.get(&entry.path)
                    } else {
                        None
                    };
                    if !matches_tag_groups(entry_tags, &inline_tag_sets) {
                        return false;
                    }
                    let matched = if source.is_some() {
                        matches_path_or_tags(
                            &entry.path,
                            entry_tags,
                            &parsed.text_terms,
                            &mut folded,
                        )
                    } else {
                        matches_name_terms(&entry.name, &parsed.text_terms, &mut folded)
                    };
                    matched
                        && (!need_audio
                            || matches_audio_filters(
                                self.audio_metadata(&entry.path),
                                parsed.inline_codec,
                                parsed.inline_rate,
                                parsed.inline_channels,
                                None,
                                None,
                            ))
                });
            let mut extra = HashMap::new();
            for entry in folder_matches {
                extra.entry(entry.path.as_path()).or_insert(entry);
            }
            for entry in &entries {
                if extra.is_empty() {
                    break;
                }
                extra.remove(entry.path.as_path());
            }
            if !extra.is_empty() {
                entries.extend(extra.into_values().cloned());
                sort_entries(&mut entries, true);
            }
        }
        entries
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

    /// Match all whitespace-separated terms against original path/name, user tags,
    /// and inline metadata tokens (`tag:`, `col:`, `rate:`, `ch:`, `codec:`).
    pub fn filtered(&self, query: &str, source: Option<&Path>) -> Vec<LibraryEntry> {
        self.query(&CatalogQuery {
            text: query,
            source,
            ..CatalogQuery::default()
        })
    }

    /// Execute a metadata-aware, tag/collection-aware query with deterministic sorting.
    /// Operates purely in memory over indexed catalog state with zero disk I/O.
    pub fn query(&self, q: &CatalogQuery<'_>) -> Vec<LibraryEntry> {
        let lowered = q.text.to_lowercase();
        let parsed = parse_query_tokens(&lowered);
        if parsed.impossible {
            return Vec::new();
        }
        self.query_parsed(q, &parsed, &self.expand_inline_tags(&parsed))
    }

    fn expand_inline_tags(&self, parsed: &ParsedQuery<'_>) -> Vec<BTreeSet<String>> {
        parsed
            .inline_tags
            .iter()
            .map(|tag| self.tag_descendants(tag))
            .collect()
    }

    fn query_parsed(
        &self,
        q: &CatalogQuery<'_>,
        parsed: &ParsedQuery<'_>,
        inline_tag_sets: &[BTreeSet<String>],
    ) -> Vec<LibraryEntry> {
        let required_tag_set = match q.tag {
            Some(tag) => match normalize_label(tag) {
                Ok(normalized) => Some(self.tag_descendants(&normalized)),
                Err(_) => return Vec::new(),
            },
            None => None,
        };
        let mut required_groups: Vec<BTreeSet<String>> = Vec::new();
        for group in q.tag_groups {
            if group.is_empty() {
                continue;
            }
            let mut expanded = BTreeSet::new();
            for raw in group {
                let Ok(norm) = normalize_label(raw) else {
                    return Vec::new();
                };
                expanded.extend(self.tag_descendants(&norm));
            }
            required_groups.push(expanded);
        }
        let explicit_collection = match q.collection {
            Some(collection) => match normalize_label(collection) {
                Ok(normalized) => Some(normalized),
                Err(_) => return Vec::new(),
            },
            None => None,
        };
        if filters_conflict(explicit_collection.as_deref(), parsed.inline_collection)
            || filters_conflict(q.codec, parsed.inline_codec)
            || filters_conflict(q.sample_rate, parsed.inline_rate)
            || filters_conflict(q.channels, parsed.inline_channels)
        {
            return Vec::new();
        }
        let required_collection =
            explicit_collection.or_else(|| parsed.inline_collection.map(str::to_owned));
        let collection_set = match required_collection.as_deref() {
            Some(name) => match self.collections.get(name) {
                Some(members) => Some(members),
                None => return Vec::new(),
            },
            None => None,
        };
        let required_rate = q.sample_rate.or(parsed.inline_rate);
        let required_channels = q.channels.or(parsed.inline_channels);
        let required_codec = q.codec.or(parsed.inline_codec);

        let has_tag_predicates = required_tag_set.is_some()
            || !required_groups.is_empty()
            || !inline_tag_sets.is_empty();
        if self.tags.is_empty() && has_tag_predicates {
            return Vec::new();
        }
        let need_tags =
            !self.tags.is_empty() && (has_tag_predicates || !parsed.text_terms.is_empty());
        let need_audio_filter = required_codec.is_some()
            || required_rate.is_some()
            || required_channels.is_some()
            || q.min_duration_ms.is_some()
            || q.max_duration_ms.is_some();
        let sort_needs_record = !matches!(q.sort, CatalogSort::NameAsc | CatalogSort::NameDesc);
        let has_pre_folded = self.folded_paths.len() == self.entries.len();

        let mut folded_scratch = String::new();
        if !sort_needs_record {
            let mut results = Vec::new();
            for (idx, entry) in self.entries.iter().enumerate() {
                if !q.source.is_none_or(|source| entry.path.starts_with(source)) {
                    continue;
                }
                if let Some(members) = collection_set
                    && !members.contains(&entry.path)
                {
                    continue;
                }
                let entry_tags = if need_tags {
                    self.tags.get(&entry.path)
                } else {
                    None
                };
                if let Some(ref allowed) = required_tag_set
                    && !entry_tags.is_some_and(|set| set.iter().any(|t| allowed.contains(t)))
                {
                    continue;
                }
                if !matches_tag_groups(entry_tags, &required_groups)
                    || !matches_tag_groups(entry_tags, inline_tag_sets)
                {
                    continue;
                }
                if !parsed.text_terms.is_empty() {
                    let matched = if has_pre_folded {
                        matches_folded_path_or_tags(
                            &self.folded_paths[idx],
                            entry_tags,
                            &parsed.text_terms,
                        )
                    } else {
                        matches_path_or_tags(
                            &entry.path,
                            entry_tags,
                            &parsed.text_terms,
                            &mut folded_scratch,
                        )
                    };
                    if !matched {
                        continue;
                    }
                }
                if need_audio_filter {
                    let audio = self.records.get(&entry.path).and_then(|r| r.audio);
                    if !matches_audio_filters(
                        audio,
                        required_codec,
                        required_rate,
                        required_channels,
                        q.min_duration_ms,
                        q.max_duration_ms,
                    ) {
                        continue;
                    }
                }
                results.push(entry.clone());
            }
            if q.sort == CatalogSort::NameDesc {
                results.reverse();
            }
            return results;
        }

        // Pre-project one sort key per matching entry (Schwartzian transform) so
        // sorting performs zero `HashMap<PathBuf, _>` lookups inside the comparator.
        let mut keyed: Vec<(u64, usize)> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !q.source.is_none_or(|source| entry.path.starts_with(source)) {
                continue;
            }
            if let Some(members) = collection_set
                && !members.contains(&entry.path)
            {
                continue;
            }
            let entry_tags = if need_tags {
                self.tags.get(&entry.path)
            } else {
                None
            };
            if let Some(ref allowed) = required_tag_set
                && !entry_tags.is_some_and(|set| set.iter().any(|t| allowed.contains(t)))
            {
                continue;
            }
            if !matches_tag_groups(entry_tags, &required_groups)
                || !matches_tag_groups(entry_tags, inline_tag_sets)
            {
                continue;
            }
            if !parsed.text_terms.is_empty() {
                let matched = if has_pre_folded {
                    matches_folded_path_or_tags(
                        &self.folded_paths[idx],
                        entry_tags,
                        &parsed.text_terms,
                    )
                } else {
                    matches_path_or_tags(
                        &entry.path,
                        entry_tags,
                        &parsed.text_terms,
                        &mut folded_scratch,
                    )
                };
                if !matched {
                    continue;
                }
            }
            let record = self.records.get(&entry.path);
            let audio = record.and_then(|r| r.audio);
            if need_audio_filter
                && !matches_audio_filters(
                    audio,
                    required_codec,
                    required_rate,
                    required_channels,
                    q.min_duration_ms,
                    q.max_duration_ms,
                )
            {
                continue;
            }
            keyed.push((metadata_sort_key(q.sort, record, audio), idx));
        }

        keyed.sort_by(|&(ka, ia), &(kb, ib)| {
            ka.cmp(&kb)
                .then_with(|| self.entries[ia].path.cmp(&self.entries[ib].path))
        });
        keyed
            .into_iter()
            .map(|(_, idx)| self.entries[idx].clone())
            .collect()
    }
}

fn matches_tag_groups(assigned: Option<&BTreeSet<String>>, groups: &[BTreeSet<String>]) -> bool {
    groups
        .iter()
        .all(|allowed| assigned.is_some_and(|tags| tags.iter().any(|tag| allowed.contains(tag))))
}

fn filters_conflict<T: PartialEq>(explicit: Option<T>, inline: Option<T>) -> bool {
    matches!((explicit, inline), (Some(a), Some(b)) if a != b)
}

fn matches_audio_filters(
    audio: Option<AudioHeaderMetadata>,
    required_codec: Option<AudioCodec>,
    required_rate: Option<u32>,
    required_channels: Option<u16>,
    min_duration_ms: Option<u64>,
    max_duration_ms: Option<u64>,
) -> bool {
    if let Some(codec) = required_codec
        && audio.is_none_or(|m| m.codec != codec)
    {
        return false;
    }
    if let Some(rate) = required_rate
        && audio.is_none_or(|m| m.sample_rate != rate)
    {
        return false;
    }
    if let Some(ch) = required_channels
        && audio.is_none_or(|m| m.channels != ch)
    {
        return false;
    }
    if let Some(min_ms) = min_duration_ms
        && audio.is_none_or(|m| m.duration_ms() < min_ms)
    {
        return false;
    }
    if let Some(max_ms) = max_duration_ms
        && audio.is_none_or(|m| m.duration_ms() > max_ms)
    {
        return false;
    }
    true
}

fn metadata_sort_key(
    sort: CatalogSort,
    record: Option<&SampleRecord>,
    audio: Option<AudioHeaderMetadata>,
) -> u64 {
    match sort {
        CatalogSort::DurationAsc => audio.map_or(u64::MAX, |m| m.duration_ms()),
        CatalogSort::DurationDesc => u64::MAX - audio.map_or(0, |m| m.duration_ms()),
        CatalogSort::SampleRateDesc => u64::MAX - u64::from(audio.map_or(0, |m| m.sample_rate)),
        CatalogSort::SampleRateAsc => u64::from(audio.map_or(u32::MAX, |m| m.sample_rate)),
        CatalogSort::BitDepthDesc => u64::MAX - u64::from(audio.map_or(0, |m| m.bit_depth)),
        CatalogSort::SizeDesc => u64::MAX - record.map_or(0, |r| r.size),
        CatalogSort::NameAsc | CatalogSort::NameDesc => 0,
    }
}

struct ParsedQuery<'a> {
    text_terms: Vec<&'a str>,
    inline_tags: Vec<&'a str>,
    inline_collection: Option<&'a str>,
    inline_rate: Option<u32>,
    inline_channels: Option<u16>,
    inline_codec: Option<AudioCodec>,
    impossible: bool,
}

fn parse_query_tokens(lowered: &str) -> ParsedQuery<'_> {
    let mut parsed = ParsedQuery {
        text_terms: Vec::new(),
        inline_tags: Vec::new(),
        inline_collection: None,
        inline_rate: None,
        inline_channels: None,
        inline_codec: None,
        impossible: false,
    };
    for token in lowered.split_whitespace() {
        if let Some(val) = token.strip_prefix("tag:") {
            if !val.is_empty() {
                if normalize_label(val).is_ok() {
                    parsed.inline_tags.push(val);
                } else {
                    parsed.impossible = true;
                }
            }
        } else if let Some(val) = token.strip_prefix("col:") {
            if !val.is_empty() {
                if normalize_label(val).is_err()
                    || parsed
                        .inline_collection
                        .is_some_and(|existing| existing != val)
                {
                    parsed.impossible = true;
                } else {
                    parsed.inline_collection = Some(val);
                }
            }
        } else if let Some(val) = token.strip_prefix("rate:") {
            if let Ok(sr) = val.parse::<u32>() {
                if parsed.inline_rate.is_some_and(|existing| existing != sr) {
                    parsed.impossible = true;
                } else {
                    parsed.inline_rate = Some(sr);
                }
            } else {
                parsed.impossible = true;
            }
        } else if let Some(val) = token.strip_prefix("ch:") {
            if let Ok(ch) = val.parse::<u16>() {
                if parsed
                    .inline_channels
                    .is_some_and(|existing| existing != ch)
                {
                    parsed.impossible = true;
                } else {
                    parsed.inline_channels = Some(ch);
                }
            } else {
                parsed.impossible = true;
            }
        } else if let Some(val) = token.strip_prefix("codec:") {
            if let Some(codec) = AudioCodec::from_token(val) {
                if parsed
                    .inline_codec
                    .is_some_and(|existing| existing != codec)
                {
                    parsed.impossible = true;
                } else {
                    parsed.inline_codec = Some(codec);
                }
            } else {
                parsed.impossible = true;
            }
        } else {
            parsed.text_terms.push(token);
        }
    }
    parsed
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

fn validate_sample_path(path: &Path) -> Result<(), &'static str> {
    if !path.is_absolute() {
        return Err("sample path must be absolute");
    }
    let len = encoded_path_len(path);
    if len == 0 || len > MAX_PATH_BYTES {
        return Err("sample path exceeds size limit");
    }
    Ok(())
}

fn remap_under_root(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    relocated_sample_path(new, path.strip_prefix(old).ok()?).ok()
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

fn matches_folded_path_or_tags(
    folded_path: &str,
    tags: Option<&BTreeSet<String>>,
    terms: &[&str],
) -> bool {
    terms.iter().all(|term| {
        folded_path.contains(term)
            || tags.is_some_and(|set| set.iter().any(|tag| tag.contains(term)))
    })
}

fn matches_path_or_tags(
    path: &Path,
    tags: Option<&BTreeSet<String>>,
    terms: &[&str],
    folded: &mut String,
) -> bool {
    if terms.is_empty() {
        return true;
    }
    let path_str = path.to_string_lossy();
    let lowered = lowercase_into(&path_str, folded);
    matches_folded_path_or_tags(lowered, tags, terms)
}

fn matches_name_terms(name: &str, terms: &[&str], folded: &mut String) -> bool {
    if terms.is_empty() {
        return true;
    }
    let lowered = lowercase_into(name, folded);
    terms.iter().all(|term| lowered.contains(term))
}

/// Reuse query-local ASCII capacity. Full Unicode lowering stays with `str` so
/// contextual mappings (such as final Greek sigma) retain existing search semantics.
fn lowercase_into<'a>(value: &str, folded: &'a mut String) -> &'a str {
    if value.is_ascii() {
        folded.clear();
        folded.push_str(value);
        folded.make_ascii_lowercase();
    } else {
        *folded = value.to_lowercase();
    }
    folded.as_str()
}

/// Scan Music and explicitly added places, skipping hidden entries and directory
/// symlinks. Canonical directory identities prevent overlapping roots from repeating
/// work. The supplied paths, including non-UTF8 names, are preserved in results.
pub fn scan_samples(roots: &[PathBuf]) -> CatalogScan {
    scan_samples_with(roots, ScanControl::default())
}

/// [`scan_samples`] with incremental reuse, cancellation and progress. Sample
/// files are opened read-only; nothing under a root is created, moved or changed.
pub fn scan_samples_with(roots: &[PathBuf], control: ScanControl<'_>) -> CatalogScan {
    let home_media = control.home.map(|home| {
        let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_owned());
        ["Music", "Movies"].map(|name| {
            let path = home.join(name);
            fs::canonicalize(&path).unwrap_or(path)
        })
    });
    let roots_to_scan = &roots[..roots.len().min(MAX_ROOTS)];
    let selected_roots = (roots_to_scan.len() > 1).then(|| {
        roots_to_scan
            .iter()
            .take_while(|_| {
                !control
                    .cancel
                    .is_some_and(|flag| flag.load(AtomicOrdering::Relaxed))
            })
            .filter(|root| root.is_absolute())
            .filter_map(|root| fs::canonicalize(root).ok())
            .collect()
    });
    let mut walk = Walk {
        control,
        home_media,
        selected_roots,
        deferred_roots: VecDeque::new(),
        visited: BTreeSet::new(),
        inspected: 0,
        path_bytes: 0,
        result: CatalogScan {
            truncated: roots.len() > MAX_ROOTS,
            ..CatalogScan::default()
        },
    };
    for root in roots_to_scan {
        if walk.cancelled() {
            break;
        }
        if !root.is_absolute() {
            walk.report(
                root,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "sample folders must be absolute paths",
                ),
                0,
            );
            continue;
        }
        if matches!(fs::symlink_metadata(root), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            walk.result.missing_roots.push(root.clone());
        }
        walk.visit(root, 0, VisitSource::Root);
        walk.visit_deferred_roots();
    }
    let mut result = walk.result;
    if let Some(previous) = control.previous {
        result.catalog.tags = previous.tags.clone();
        result.catalog.tag_taxonomy = previous.tag_taxonomy.clone();
        result.catalog.collections = previous.collections.clone();
    }
    sort_entries(&mut result.catalog.entries, true);
    result.catalog.rebuild_search_index();
    result
}

struct Walk<'a> {
    control: ScanControl<'a>,
    home_media: Option<[PathBuf; 2]>,
    selected_roots: Option<BTreeSet<PathBuf>>,
    deferred_roots: VecDeque<DeferredRoot>,
    visited: BTreeSet<PathBuf>,
    inspected: usize,
    path_bytes: usize,
    result: CatalogScan,
}

enum VisitSource<'a> {
    Root,
    Child(&'a directory::Entry, &'a directory::Entries),
    Deferred(PathBuf, directory::Directory),
}

struct DeferredRoot {
    display: PathBuf,
    identity: PathBuf,
    opened: directory::Directory,
}

impl Walk<'_> {
    fn cancelled(&mut self) -> bool {
        if !self.result.cancelled
            && self
                .control
                .cancel
                .is_some_and(|cancel| cancel.load(AtomicOrdering::Relaxed))
        {
            self.result.cancelled = true;
        }
        self.result.cancelled
    }

    fn full(&mut self) -> bool {
        if self.inspected >= MAX_SCAN_ENTRIES || self.result.catalog.entries.len() >= MAX_SAMPLES {
            self.result.truncated = true;
            return true;
        }
        false
    }

    fn report(&mut self, path: &Path, error: std::io::Error, depth: usize) {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            let bucket = if depth == 0 {
                &mut self.result.permission_denied_roots
            } else {
                &mut self.result.permission_denied_subdirs
            };
            if bucket.len() < MAX_ROOTS && !bucket.iter().any(|existing| existing == path) {
                bucket.push(path.to_path_buf());
            }
            return;
        }
        if self.result.errors.len() < MAX_ROOTS {
            self.result
                .errors
                .push(format!("could not scan {}: {error}", path.display()));
        }
    }

    fn protected_media_children(&self, parent: &Path, identity: &Path) -> &'static [&'static str] {
        let Some([music, movies]) = &self.home_media else {
            return &[];
        };
        let matches = |name: &str, resolved: &Path| {
            identity == resolved
                || (parent.file_name() == Some(std::ffi::OsStr::new(name))
                    && parent.parent() == self.control.home)
        };
        if matches("Music", music) {
            &["Music", "Podcasts", "TV"]
        } else if matches("Movies", movies) {
            &["TV"]
        } else {
            &[]
        }
    }

    fn is_protected_subdir(name: &std::ffi::OsStr, media_children: &[&str]) -> bool {
        const BUNDLE_EXTENSIONS: &[&str] = &[
            "musiclibrary",
            "photoslibrary",
            "tvlibrary",
            "photolibrary",
            "app",
            "framework",
            "bundle",
            "vst",
            "vst3",
            "component",
            "kext",
            "dsym",
            "xcarchive",
        ];
        Path::new(name).extension().is_some_and(|ext| {
            BUNDLE_EXTENSIONS
                .iter()
                .any(|kind| ext.eq_ignore_ascii_case(kind))
        }) || media_children
            .iter()
            .any(|child| name.eq_ignore_ascii_case(child))
    }

    fn visit_deferred_roots(&mut self) {
        while let Some(root) = self.deferred_roots.pop_front() {
            if self.cancelled() {
                break;
            }
            self.visit(
                &root.display,
                0,
                VisitSource::Deferred(root.identity, root.opened),
            );
        }
    }

    fn visit(&mut self, directory: &Path, depth: usize, source: VisitSource<'_>) {
        if self.full() {
            return;
        }
        let beyond_limit = depth > MAX_SCAN_DEPTH;
        if beyond_limit && self.selected_roots.is_none() {
            self.result.truncated = true;
            return;
        }
        let identified = match source {
            VisitSource::Root => directory::Directory::identify(directory).map(Some),
            VisitSource::Child(entry, parent) => entry.open_child(parent, directory),
            VisitSource::Deferred(identity, opened) => opened.resume(identity, directory).map(Some),
        };
        let (identity, opened) = match identified {
            Ok(Some(directory)) => directory,
            Ok(None) => return,
            Err(_) if beyond_limit => {
                self.result.truncated = true;
                return;
            }
            Err(error) => {
                self.report(directory, error, depth);
                return;
            }
        };
        // Start an explicitly chosen nested folder at its own depth zero. Deferring
        // preserves the first discovered path spelling and bounds the call stack.
        if self
            .selected_roots
            .as_mut()
            .is_some_and(|roots| roots.remove(&identity))
            && depth > 0
        {
            self.deferred_roots.push_back(DeferredRoot {
                display: directory.to_path_buf(),
                identity,
                opened,
            });
            return;
        }
        if beyond_limit {
            self.result.truncated |= !self.visited.contains(&identity);
            return;
        }
        let identity_bytes = identity.as_os_str().as_encoded_bytes().len();
        if self.visited.len() >= MAX_DIRECTORIES
            || identity_bytes > MAX_PATH_BYTES
            || self.path_bytes + identity_bytes > MAX_CATALOG_BYTES / 2
        {
            self.result.truncated = true;
            return;
        }
        let media_children = self.protected_media_children(directory, &identity);
        if !self.visited.insert(identity) {
            return;
        }
        self.path_bytes += identity_bytes;
        let mut items = match opened.entries(directory) {
            Ok(items) => items,
            Err(error) => {
                self.report(directory, error, depth);
                return;
            }
        };
        while let Some(item) = items.next() {
            if self.cancelled() || self.full() {
                break;
            }
            self.inspected += 1;
            if let Some(progress) = self.control.progress {
                progress.fetch_add(1, AtomicOrdering::Relaxed);
            }
            let item = match item {
                Ok(item) => item,
                Err(error) => {
                    self.report(directory, error, depth);
                    continue;
                }
            };
            let file_name = item.name();
            if is_hidden(&file_name) {
                continue;
            }
            let kind = match item.kind(&items) {
                Ok(kind) => kind,
                Err(error) => {
                    self.report(&directory.join(&file_name), error, depth + 1);
                    continue;
                }
            };
            match kind {
                directory::Kind::Directory
                    if !Self::is_protected_subdir(&file_name, media_children) =>
                {
                    self.visit(
                        &directory.join(&file_name),
                        depth + 1,
                        VisitSource::Child(&item, &items),
                    );
                }
                directory::Kind::File if is_wav(Path::new(&file_name).extension()) => {
                    self.add_sample(directory.join(&file_name), file_name, &item, &items);
                }
                _ => {}
            }
        }
    }

    fn add_sample(
        &mut self,
        path: PathBuf,
        name: std::borrow::Cow<'_, std::ffi::OsStr>,
        entry: &directory::Entry,
        parent: &directory::Entries,
    ) {
        let path_bytes = path.as_os_str().as_encoded_bytes().len();
        if path_bytes > MAX_PATH_BYTES || self.path_bytes + path_bytes > MAX_CATALOG_BYTES / 2 {
            self.result.truncated = true;
            return;
        }
        // Keep unreadable WAVs visible, but skip a confirmed replacement symlink or special file.
        let Some(sample) = entry.sample(parent, &path).transpose() else {
            return;
        };
        self.path_bytes += path_bytes;
        if let Some(record) = self.record(&path, sample) {
            self.result.catalog.records.insert(path.clone(), record);
        }
        self.result.catalog.entries.push(LibraryEntry {
            name: display_name(name.into_owned()),
            path,
            kind: EntryKind::WaveAudio,
        });
    }

    /// Reuse a readable file's previous record when size and mtime match; otherwise
    /// fingerprint the file. Unreadable files stay listed without a fingerprint.
    fn record(
        &mut self,
        path: &Path,
        sample: std::io::Result<directory::SampleFile>,
    ) -> Option<SampleRecord> {
        let Ok(directory::SampleFile {
            file,
            size,
            modified_ns,
        }) = sample
        else {
            self.result.unreadable += 1;
            return None;
        };
        if let Some(previous) = self
            .control
            .previous
            .and_then(|catalog| catalog.records.get(path))
            && file.is_some()
            && previous.size == size
            && previous.modified_ns == modified_ns
            && modified_ns != 0
            && previous.fingerprint.is_some()
            && previous.audio_inspected
        {
            self.result.reused += 1;
            return Some(*previous);
        }
        let inspected = file.and_then(|mut file| Fingerprint::inspect_reader(&mut file, size).ok());
        let (fingerprint, audio, audio_inspected) = match inspected {
            Some((fingerprint, audio)) => {
                self.result.fingerprinted += 1;
                (Some(fingerprint), audio, true)
            }
            None => {
                self.result.unreadable += 1;
                (None, None, false)
            }
        };
        Some(SampleRecord {
            size,
            modified_ns,
            fingerprint,
            audio,
            audio_inspected,
        })
    }
}
#[cfg(test)]
mod profile_test;
