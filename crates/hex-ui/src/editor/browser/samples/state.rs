//! In-memory sample browsing and catalog publication state.
use super::super::content;
use hex_library::{
    DirectoryListing, EntryKind, LibraryEntry,
    catalog::{AudioCodec, CatalogQuery, CatalogSort, SampleCatalog},
};
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize},
    },
    time::Duration,
};

/// The Samples listing model shared by row construction and its count label.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor::browser) enum ResultsMode {
    Hierarchy,
    Indexed,
}

impl ResultsMode {
    pub(super) fn count_label(self, count: usize, scan_progress: Option<usize>) -> String {
        let noun = match (self, count) {
            (Self::Hierarchy, 1) => "item",
            (Self::Hierarchy, _) => "items",
            (Self::Indexed, 1) => "sample",
            (Self::Indexed, _) => "samples",
        };
        match scan_progress {
            None => format!("{count} {noun}"),
            Some(0) => format!("{count} {noun} · scanning…"),
            Some(1) => format!("{count} {noun} · scanning · 1 entry checked"),
            Some(scanned) => format!("{count} {noun} · scanning · {scanned} entries checked"),
        }
    }
}

/// Predefined audio duration ranges for browser metadata filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor::browser) enum DurationFilter {
    Under1s,
    OneTo5s,
    FiveTo30s,
    Over30s,
}

impl DurationFilter {
    pub(in crate::editor::browser) const ALL: [Self; 4] =
        [Self::Under1s, Self::OneTo5s, Self::FiveTo30s, Self::Over30s];

    pub(in crate::editor::browser) const fn label(self) -> &'static str {
        match self {
            Self::Under1s => "< 1s",
            Self::OneTo5s => "1-5s",
            Self::FiveTo30s => "5-30s",
            Self::Over30s => "> 30s",
        }
    }

    pub(in crate::editor::browser) const fn selector_id(self) -> &'static str {
        match self {
            Self::Under1s => "under1s",
            Self::OneTo5s => "1to5s",
            Self::FiveTo30s => "5to30s",
            Self::Over30s => "over30s",
        }
    }

    /// Inclusive `(min_ms, max_ms)` bounds forwarded to `CatalogQuery`.
    pub(in crate::editor::browser) const fn bounds_ms(self) -> (Option<u64>, Option<u64>) {
        match self {
            Self::Under1s => (None, Some(999)),
            Self::OneTo5s => (Some(1_000), Some(5_000)),
            Self::FiveTo30s => (Some(5_001), Some(30_000)),
            Self::Over30s => (Some(30_001), None),
        }
    }
}

struct VisibleCache {
    query: String,
    source: Option<PathBuf>,
    directory: Option<PathBuf>,
    tag: Option<String>,
    collection: Option<String>,
    codec: Option<AudioCodec>,
    sample_rate: Option<u32>,
    channels: Option<u16>,
    duration: Option<DurationFilter>,
    sort: CatalogSort,
    entries: Arc<Vec<LibraryEntry>>,
}

/// Six built-in tag groups plus the dynamic `custom` group at index 6.
pub(in crate::editor::browser) const TAG_GROUP_COUNT: usize = 7;
pub(in crate::editor::browser) const CUSTOM_TAG_GROUP: usize = 6;

struct FolderCache {
    query: String,
    directory: Option<PathBuf>,
    projects_only: bool,
    tag_filter: Option<String>,
    tag_groups: [BTreeSet<String>; TAG_GROUP_COUNT],
    entries: Arc<Vec<LibraryEntry>>,
}

#[derive(Default)]
pub(in crate::editor::browser) struct SampleBrowser {
    pub(super) writes: super::persistence::CatalogWrites,
    pub(in crate::editor::browser) catalog: Arc<SampleCatalog>,
    /// The last accepted scan hit a library traversal or retention limit.
    pub(in crate::editor::browser) scan_limited: bool,
    /// Configured roots the last completed scan found missing.
    pub(in crate::editor::browser) missing_roots: BTreeSet<PathBuf>,
    /// Configured root folders denied by OS permissions in the last completed scan.
    pub(in crate::editor::browser) permission_denied_roots: Vec<PathBuf>,
    /// Nested subfolders skipped due to OS permission denial in the last completed scan.
    pub(in crate::editor::browser) permission_denied_subdirs: Vec<PathBuf>,
    /// Subfolder permission notice snapshot explicitly dismissed by the user.
    pub(in crate::editor::browser) dismissed_permission_subdirs: Vec<PathBuf>,
    /// Roots and cancel flag of the scan in flight; a root change cancels it.
    pub(super) scanning: Option<(Vec<PathBuf>, Arc<AtomicBool>)>,
    /// Entries inspected by the scan in flight.
    pub(super) progress: Arc<AtomicUsize>,
    pub(super) in_flight: bool,
    pub(super) pending: bool,
    /// The persisted catalog has loaded or its invalid bytes were preserved.
    pub(in crate::editor::browser) loaded: bool,
    /// Periodic rescan cadence; scans run on control workers, never the UI.
    pub(super) rescan: RescanBackoff,
    pub(in crate::editor::browser) status: Option<String>,
    /// Active browser tag/collection filters and sort order (evaluated purely in memory).
    pub(in crate::editor::browser) tag_filter: Option<String>,
    /// Selected tag chips per top tag-selector group (OR within group, AND across groups).
    /// Indices 0..6 are the built-in groups; index 6 is the dynamic `custom` group.
    active_tag_groups: [BTreeSet<String>; TAG_GROUP_COUNT],
    pub(in crate::editor::browser) collection_filter: Option<String>,
    pub(in crate::editor::browser) codec_filter: Option<AudioCodec>,
    pub(in crate::editor::browser) sample_rate_filter: Option<u32>,
    pub(in crate::editor::browser) channels_filter: Option<u16>,
    pub(in crate::editor::browser) duration_filter: Option<DurationFilter>,
    pub(in crate::editor::browser) sort: CatalogSort,
    /// Current catalog membership and availability, populated on demand.
    collection_counts: RefCell<BTreeMap<String, (usize, usize)>>,
    tag_names: OnceCell<Vec<String>>,
    visible: RefCell<Option<VisibleCache>>,
    folder_visible: RefCell<Option<FolderCache>>,
}

/// Shortest periodic rescan interval, used after a scan found a change.
const RESCAN_MIN: Duration = Duration::from_secs(30);
/// Longest interval reached while consecutive scans find nothing new.
const RESCAN_MAX: Duration = Duration::from_secs(300);

/// Polling cadence for library changes made outside hex. Each completed scan
/// that found no change doubles the wait up to [`RESCAN_MAX`]; a change resets
/// it to [`RESCAN_MIN`]. Place edits still rescan immediately. This bounds the
/// full-tree walk of an idle library to about twelve per hour instead of 120;
/// filesystem notifications would need a separate native-boundary decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RescanBackoff {
    pub(super) interval: Duration,
}

impl Default for RescanBackoff {
    fn default() -> Self {
        Self {
            interval: RESCAN_MIN,
        }
    }
}

impl RescanBackoff {
    pub(super) fn completed(&mut self, changed: bool) {
        self.interval = if changed {
            RESCAN_MIN
        } else {
            self.interval.saturating_mul(2).min(RESCAN_MAX)
        };
    }
}

impl SampleBrowser {
    pub(in crate::editor::browser) fn results_mode(&self, query: &str) -> ResultsMode {
        if query.is_empty() && !self.has_active_filters() {
            ResultsMode::Hierarchy
        } else {
            ResultsMode::Indexed
        }
    }

    pub(in crate::editor::browser) fn has_active_tags(&self) -> bool {
        self.tag_filter.is_some() || self.active_tag_groups.iter().any(|g| !g.is_empty())
    }

    pub(in crate::editor::browser) fn has_active_metadata_filters(&self) -> bool {
        self.codec_filter.is_some()
            || self.sample_rate_filter.is_some()
            || self.channels_filter.is_some()
            || self.duration_filter.is_some()
    }

    pub(in crate::editor::browser) fn active_metadata_and_sort_count(&self) -> usize {
        usize::from(self.codec_filter.is_some())
            + usize::from(self.sample_rate_filter.is_some())
            + usize::from(self.channels_filter.is_some())
            + usize::from(self.duration_filter.is_some())
            + usize::from(self.sort != CatalogSort::NameAsc)
    }

    pub(in crate::editor::browser) fn has_active_filters(&self) -> bool {
        self.has_active_tags()
            || self.has_active_metadata_filters()
            || self.sort != CatalogSort::NameAsc
    }

    pub(in crate::editor::browser) fn active_tag_count(&self) -> usize {
        self.active_tag_groups
            .iter()
            .map(BTreeSet::len)
            .sum::<usize>()
            + usize::from(self.tag_filter.is_some())
    }

    pub(in crate::editor::browser) fn active_filter_count(&self) -> usize {
        self.active_tag_count() + self.active_metadata_and_sort_count()
    }

    pub(in crate::editor::browser) fn toggle_codec_filter(&mut self, codec: AudioCodec) {
        self.codec_filter = if self.codec_filter == Some(codec) {
            None
        } else {
            Some(codec)
        };
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn toggle_sample_rate_filter(&mut self, rate: u32) {
        self.sample_rate_filter = if self.sample_rate_filter == Some(rate) {
            None
        } else {
            Some(rate)
        };
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn toggle_channels_filter(&mut self, channels: u16) {
        self.channels_filter = if self.channels_filter == Some(channels) {
            None
        } else {
            Some(channels)
        };
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn toggle_duration_filter(&mut self, duration: DurationFilter) {
        self.duration_filter = if self.duration_filter == Some(duration) {
            None
        } else {
            Some(duration)
        };
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn set_sort(&mut self, sort: CatalogSort) {
        if self.sort != sort {
            self.sort = sort;
            self.invalidate_visible();
        }
    }

    pub(in crate::editor::browser) fn clear_active_filters(&mut self) {
        self.tag_filter = None;
        for group in &mut self.active_tag_groups {
            group.clear();
        }
        self.codec_filter = None;
        self.sample_rate_filter = None;
        self.channels_filter = None;
        self.duration_filter = None;
        self.sort = CatalogSort::NameAsc;
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn group_tag_count(&self, group: usize) -> usize {
        self.active_tag_groups.get(group).map_or(0, BTreeSet::len)
    }

    pub(in crate::editor::browser) fn is_group_tag_active(&self, group: usize, tag: &str) -> bool {
        self.active_tag_groups
            .get(group)
            .is_some_and(|set| set.contains(tag))
    }

    pub(in crate::editor::browser) fn toggle_group_tag(&mut self, group: usize, tag: &str) {
        if let Some(set) = self.active_tag_groups.get_mut(group) {
            if !set.remove(tag) {
                set.insert(tag.to_owned());
            }
            self.invalidate_visible();
        }
    }

    #[cfg_attr(not(all(test, feature = "ui-test-support")), allow(dead_code))]
    pub(in crate::editor::browser) fn clear_active_tags(&mut self) {
        self.tag_filter = None;
        for group in &mut self.active_tag_groups {
            group.clear();
        }
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn rename_active_tag(&mut self, old: &str, new: &str) {
        if self.tag_filter.as_deref() == Some(old) {
            self.tag_filter = Some(new.to_owned());
        }
        for group in &mut self.active_tag_groups {
            if group.remove(old) {
                group.insert(new.to_owned());
            }
        }
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn remove_active_tag(&mut self, name: &str) {
        if self.tag_filter.as_deref() == Some(name) {
            self.tag_filter = None;
        }
        for group in &mut self.active_tag_groups {
            group.remove(name);
        }
        self.invalidate_visible();
    }

    pub(in crate::editor::browser) fn invalidate_visible(&self) {
        *self.visible.borrow_mut() = None;
        *self.folder_visible.borrow_mut() = None;
    }

    pub(in crate::editor::browser) fn has_content_filter(&self, query: &str) -> bool {
        content::has_content(&self.active_tag_groups[0], query)
    }

    pub(in crate::editor::browser) fn filter<'a>(&'a self, query: &'a str) -> content::Filter<'a> {
        content::Filter::new(&self.active_tag_groups, query)
    }

    pub(in crate::editor::browser) fn history_loading(&self) -> bool {
        self.in_flight || self.pending
    }

    pub(in crate::editor::browser) fn visible(&self, query: &str) -> Arc<Vec<LibraryEntry>> {
        self.visible_with_listing(query, None, None)
    }

    pub(in crate::editor::browser) fn visible_collection(
        &self,
        query: &str,
        collection: &str,
    ) -> Arc<Vec<LibraryEntry>> {
        let mut cache = self.visible.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.query == query
            && previous.source.is_none()
            && previous.directory.is_none()
            && previous.tag == self.tag_filter
            && previous.collection.as_deref() == Some(collection)
            && previous.codec == self.codec_filter
            && previous.sample_rate == self.sample_rate_filter
            && previous.channels == self.channels_filter
            && previous.duration == self.duration_filter
            && previous.sort == self.sort
        {
            return previous.entries.clone();
        }
        let (min_duration_ms, max_duration_ms) = self
            .duration_filter
            .map_or((None, None), DurationFilter::bounds_ms);
        let filter = self.filter(query);
        let entries = Arc::new(
            filter
                .groups("sample", None)
                .map_or_else(Vec::new, |groups| {
                    self.catalog.query(&CatalogQuery {
                        text: &filter.text,
                        source: None,
                        tag: self.tag_filter.as_deref(),
                        tag_groups: groups,
                        collection: Some(collection),
                        codec: self.codec_filter,
                        sample_rate: self.sample_rate_filter,
                        channels: self.channels_filter,
                        min_duration_ms,
                        max_duration_ms,
                        sort: self.sort,
                    })
                }),
        );
        *cache = Some(VisibleCache {
            query: query.to_owned(),
            source: None,
            directory: None,
            tag: self.tag_filter.clone(),
            collection: Some(collection.to_owned()),
            codec: self.codec_filter,
            sample_rate: self.sample_rate_filter,
            channels: self.channels_filter,
            duration: self.duration_filter,
            sort: self.sort,
            entries: entries.clone(),
        });
        entries
    }

    /// Returns `(available, missing)` sample counts for a named collection.
    pub(in crate::editor::browser) fn collection_counts(&self, collection: &str) -> (usize, usize) {
        let name = collection.trim().to_lowercase();
        if let Some(&counts) = self.collection_counts.borrow().get(&name) {
            return counts;
        }
        let Some(members) = self.catalog.collection_members(&name) else {
            return (0, 0);
        };
        let available = available_collection_members(self.catalog.entries(), members);
        let missing = members.len().saturating_sub(available);
        let counts = (available, missing);
        self.collection_counts.borrow_mut().insert(name, counts);
        counts
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor::browser) fn has_cached_collection_counts(&self, name: &str) -> bool {
        self.collection_counts.borrow().contains_key(name)
    }

    /// Global search passes no source filter and the current bounded listing.
    /// Samples passes its source filter and no folder listing.
    pub(in crate::editor::browser) fn visible_with_listing(
        &self,
        query: &str,
        source: Option<&std::path::Path>,
        listing: Option<&DirectoryListing>,
    ) -> Arc<Vec<LibraryEntry>> {
        let directory = listing.map(|listing| listing.directory.as_path());
        let mut cache = self.visible.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.query == query
            && previous.source.as_deref() == source
            && previous.directory.as_deref() == directory
            && previous.tag == self.tag_filter
            && previous.collection == self.collection_filter
            && previous.codec == self.codec_filter
            && previous.sample_rate == self.sample_rate_filter
            && previous.channels == self.channels_filter
            && previous.duration == self.duration_filter
            && previous.sort == self.sort
        {
            return previous.entries.clone();
        }
        let filter = self.filter(query);
        let has_content = filter.has_content();
        let filtered = self.has_active_filters() || self.collection_filter.is_some() || has_content;
        let entries = Arc::new(if listing.is_some() && !filtered {
            self.catalog.search_with_listing_in(query, source, listing)
        } else {
            let (min_duration_ms, max_duration_ms) = self
                .duration_filter
                .map_or((None, None), DurationFilter::bounds_ms);
            let mut matches = filter
                .groups("sample", None)
                .map_or_else(Vec::new, |groups| {
                    self.catalog.query(&CatalogQuery {
                        text: &filter.text,
                        source,
                        tag: self.tag_filter.as_deref(),
                        tag_groups: groups,
                        collection: self.collection_filter.as_deref(),
                        codec: self.codec_filter,
                        sample_rate: self.sample_rate_filter,
                        channels: self.channels_filter,
                        min_duration_ms,
                        max_duration_ms,
                        sort: self.sort,
                    })
                });
            // A Place listing can precede indexing, or be outside indexed roots.
            // Only indexed records can satisfy metadata and collection constraints.
            if self.collection_filter.is_none()
                && !self.has_active_metadata_filters()
                && !query.split_whitespace().any(|token| {
                    ["col:", "codec:", "ch:", "rate:"]
                        .iter()
                        .any(|key| token.starts_with(key))
                })
                && let Some(listing) = listing
            {
                let mut seen: HashSet<&std::path::Path> =
                    matches.iter().map(|entry| entry.path.as_path()).collect();
                let mut extra = Vec::new();
                for entry in &listing.entries {
                    if entry.kind == EntryKind::WaveAudio && !has_content {
                        continue;
                    }
                    if source.is_some_and(|root| !entry.path.starts_with(root)) {
                        continue;
                    }
                    if !seen.contains(entry.path.as_path())
                        && let Some(groups) = filter.groups(content::file(entry.kind), None)
                        && self.catalog.path_matches_query(
                            &entry.path,
                            &entry.name,
                            &filter.text,
                            self.tag_filter.as_deref(),
                            groups,
                        )
                    {
                        seen.insert(entry.path.as_path());
                        extra.push(entry.clone());
                    }
                }
                matches.extend(extra);
            }
            matches
        });
        *cache = Some(VisibleCache {
            query: query.to_owned(),
            source: source.map(PathBuf::from),
            directory: directory.map(PathBuf::from),
            tag: self.tag_filter.clone(),
            collection: self.collection_filter.clone(),
            codec: self.codec_filter,
            sample_rate: self.sample_rate_filter,
            channels: self.channels_filter,
            duration: self.duration_filter,
            sort: self.sort,
            entries: entries.clone(),
        });
        entries
    }

    pub(in crate::editor::browser) fn folder(
        &self,
        query: &str,
        listing: Option<&DirectoryListing>,
        projects_only: bool,
    ) -> Arc<Vec<LibraryEntry>> {
        let directory = listing.map(|listing| &listing.directory);
        let mut cache = self.folder_visible.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && previous.query == query
            && previous.directory.as_ref() == directory
            && previous.projects_only == projects_only
            && previous.tag_filter == self.tag_filter
            && previous.tag_groups == self.active_tag_groups
        {
            return previous.entries.clone();
        }
        let filter = self.filter(query);
        let has_tags = self.has_active_tags();
        let entries = Arc::new(
            listing
                .into_iter()
                .flat_map(|listing| listing.entries.iter())
                .filter(|entry| {
                    !projects_only
                        || matches!(entry.kind, EntryKind::Project | EntryKind::Directory)
                })
                .filter(|entry| {
                    if has_tags || query.contains("tag:") {
                        let Some(groups) = filter.groups(content::file(entry.kind), None) else {
                            return false;
                        };
                        self.catalog.path_matches_query(
                            &entry.path,
                            &entry.name,
                            &filter.text,
                            self.tag_filter.as_deref(),
                            groups,
                        )
                    } else {
                        query.is_empty()
                            || entry.name.to_lowercase().contains(query)
                            || self
                                .catalog
                                .tags_for(&entry.path)
                                .is_some_and(|tags| tags.iter().any(|t| t.contains(query)))
                    }
                })
                .cloned()
                .collect::<Vec<_>>(),
        );
        *cache = Some(FolderCache {
            query: query.into(),
            directory: directory.cloned(),
            projects_only,
            tag_filter: self.tag_filter.clone(),
            tag_groups: self.active_tag_groups.clone(),
            entries: entries.clone(),
        });
        entries
    }

    /// Folder contents can change without changing the path or query.
    pub(in crate::editor::browser) fn invalidate_listing(&self) {
        *self.folder_visible.borrow_mut() = None;
        let has_listing = self
            .visible
            .borrow()
            .as_ref()
            .is_some_and(|cache| cache.directory.is_some());
        if has_listing {
            *self.visible.borrow_mut() = None;
        }
    }

    pub(in crate::editor::browser) fn tag_names(&self) -> &[String] {
        self.tag_names.get_or_init(|| self.catalog.all_tags())
    }

    fn invalidate_catalog_metadata(&mut self) {
        self.collection_counts.get_mut().clear();
        self.tag_names.take();
    }

    /// Workers retain immutable versions while the editor can continue editing.
    pub(in crate::editor::browser) fn catalog_mut(&mut self) -> &mut SampleCatalog {
        self.invalidate_catalog_metadata();
        Arc::make_mut(&mut self.catalog)
    }

    pub(in crate::editor::browser) fn replace(&mut self, catalog: SampleCatalog) {
        self.catalog = Arc::new(catalog);
        self.invalidate_catalog_metadata();
        self.invalidate_visible();
    }
}

/// Catalog entries include files that have no cached audio metadata.
fn available_collection_members(entries: &[LibraryEntry], members: &BTreeSet<PathBuf>) -> usize {
    if members.len() <= 2 {
        return members
            .iter()
            .filter(|path| entries.iter().any(|entry| &entry.path == *path))
            .count();
    }
    // On a 25k-member collection, direct lookups win below roughly one
    // available entry per sixteen members. They also avoid a large allocation
    // when only a few of the library's original files remain.
    const SPARSE_LISTING_RATIO: usize = 16;
    if entries.len() <= members.len() / SPARSE_LISTING_RATIO {
        return entries
            .iter()
            .filter(|entry| members.contains(&entry.path))
            .count();
    }
    let members: HashSet<_> = members.iter().collect();
    entries
        .iter()
        .filter(|entry| members.contains(&entry.path))
        .count()
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod cache_tests {
    use super::*;

    #[test]
    fn collection_availability_uses_full_native_paths_across_listing_sizes() {
        let entries: Vec<_> = [
            "kits/Kick.wav",
            "other/Kick.wav",
            "fx/swell.wav",
            "perc/hat.wav",
        ]
        .map(|path| LibraryEntry {
            name: path.rsplit('/').next().unwrap().into(),
            path: PathBuf::from(path),
            kind: EntryKind::WaveAudio,
        })
        .into();
        let mut members = BTreeSet::new();
        assert_eq!(available_collection_members(&entries, &members), 0);
        members.insert(PathBuf::from("kits/kick.wav"));
        assert_eq!(available_collection_members(&entries, &members), 0);
        members.insert(entries[1].path.clone());
        assert_eq!(available_collection_members(&entries, &members), 1);
        members.insert(entries[3].path.clone());
        assert_eq!(available_collection_members(&entries, &members), 2);
        members.extend((0..32).map(|i| PathBuf::from(format!("missing/{i}.wav"))));
        assert_eq!(available_collection_members(&entries[..2], &members), 1);
        assert_eq!(available_collection_members(&[], &members), 0);
    }

    #[test]
    fn tag_names_follow_edits_and_replacement_without_relisting_an_unchanged_catalog() {
        let path = PathBuf::from("/sample-cache-fixture/kick.wav");
        let mut browser = SampleBrowser::default();
        browser.catalog_mut().add_tag(&path, "custom").unwrap();
        let first = browser.tag_names();
        assert_eq!(first, ["custom"]);
        assert!(std::ptr::eq(first, browser.tag_names()));
        browser.catalog_mut().remove_tag(&path, "custom");
        assert!(browser.tag_names().is_empty());
        let mut next = SampleCatalog::default();
        next.define_tag("scanned", None).unwrap();
        browser.replace(next);
        assert_eq!(browser.tag_names(), ["scanned"]);
    }

    #[test]
    fn scan_progress_counts_inspected_directory_entries_independently_of_matches() {
        assert_eq!(
            ResultsMode::Hierarchy.count_label(1, Some(0)),
            "1 item · scanning…"
        );
        assert_eq!(
            ResultsMode::Indexed.count_label(0, Some(1)),
            "0 samples · scanning · 1 entry checked"
        );
        assert_eq!(
            ResultsMode::Indexed.count_label(1, Some(2)),
            "1 sample · scanning · 2 entries checked"
        );
    }

    #[test]
    fn combined_results_reuse_cache_and_accept_republished_folder_contents() {
        let directory = PathBuf::from("/sample-cache-fixture");
        let mut listing = DirectoryListing {
            directory: directory.clone(),
            entries: vec![LibraryEntry {
                name: "utility.wav".into(),
                path: directory.join("utility.wav"),
                kind: EntryKind::WaveAudio,
            }],
            enumerated_entries: 1,
            truncated: false,
        };
        let browser = SampleBrowser::default();
        let first = browser.visible_with_listing("utility", None, Some(&listing));
        assert_eq!(first.len(), 1);
        assert!(Arc::ptr_eq(
            &first,
            &browser.visible_with_listing("utility", None, Some(&listing))
        ));
        listing.entries.push(LibraryEntry {
            name: "utility-new.wav".into(),
            path: directory.join("utility-new.wav"),
            kind: EntryKind::WaveAudio,
        });
        listing.enumerated_entries += 1;
        browser.invalidate_listing();
        let updated = browser.visible_with_listing("utility", None, Some(&listing));
        assert_eq!(updated.len(), 2);
        assert!(!Arc::ptr_eq(&first, &updated));
        assert!(browser.visible("utility").is_empty());
        assert_eq!(
            browser
                .visible_with_listing("utility", None, Some(&listing))
                .len(),
            2
        );
    }

    #[test]
    fn idle_library_rescans_back_off_and_a_change_restores_the_short_interval() {
        let mut rescan = RescanBackoff::default();
        assert_eq!(rescan.interval, RESCAN_MIN);
        let mut waits = Vec::new();
        for _ in 0..6 {
            rescan.completed(false);
            waits.push(rescan.interval.as_secs());
        }
        assert_eq!(waits, [60, 120, 240, 300, 300, 300]);
        rescan.completed(true);
        assert_eq!(rescan.interval, RESCAN_MIN);
    }
}
