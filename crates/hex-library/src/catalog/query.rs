//! Pure in-memory catalog query parsing, filtering, sorting, and listing merge.
use super::{
    AudioCodec, AudioHeaderMetadata, CatalogQuery, CatalogSort, SampleCatalog, SampleRecord,
    normalize_label,
};
use crate::{DirectoryListing, LibraryEntry, MAX_RETAINED_ENTRIES, sort_entries};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

struct QueryPredicate<'a> {
    source: Option<&'a Path>,
    collection_set: Option<&'a BTreeSet<PathBuf>>,
    required_tag_set: Option<BTreeSet<String>>,
    required_groups: Vec<BTreeSet<String>>,
    inline_tag_sets: &'a [BTreeSet<String>],
    text_terms: &'a [&'a str],
    required_codec: Option<AudioCodec>,
    required_rate: Option<u32>,
    required_channels: Option<u16>,
    min_duration_ms: Option<u64>,
    max_duration_ms: Option<u64>,
    need_tags: bool,
    need_audio_filter: bool,
    has_pre_folded: bool,
}

impl SampleCatalog {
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

    /// Evaluate all query predicates for `self.entries[idx]`.
    /// Looks up `self.records` at most once (only when `load_record` or
    /// `predicate.need_audio_filter` requires it).
    fn matches_entry<'a>(
        &'a self,
        idx: usize,
        entry: &LibraryEntry,
        predicate: &QueryPredicate<'_>,
        load_record: bool,
        folded_scratch: &mut String,
    ) -> Option<Option<&'a SampleRecord>> {
        if !predicate
            .source
            .is_none_or(|source| entry.path.starts_with(source))
        {
            return None;
        }
        if let Some(members) = predicate.collection_set
            && !members.contains(&entry.path)
        {
            return None;
        }
        let entry_tags = if predicate.need_tags {
            self.tags.get(&entry.path)
        } else {
            None
        };
        if let Some(ref allowed) = predicate.required_tag_set
            && !entry_tags.is_some_and(|set| set.iter().any(|t| allowed.contains(t)))
        {
            return None;
        }
        if !matches_tag_groups(entry_tags, &predicate.required_groups)
            || !matches_tag_groups(entry_tags, predicate.inline_tag_sets)
        {
            return None;
        }
        if !predicate.text_terms.is_empty() {
            let matched = if predicate.has_pre_folded {
                matches_folded_path_or_tags(
                    &self.folded_paths[idx],
                    entry_tags,
                    predicate.text_terms,
                )
            } else {
                matches_path_or_tags(
                    &entry.path,
                    entry_tags,
                    predicate.text_terms,
                    folded_scratch,
                )
            };
            if !matched {
                return None;
            }
        }
        let record = if load_record || predicate.need_audio_filter {
            self.records.get(&entry.path)
        } else {
            None
        };
        if predicate.need_audio_filter
            && !matches_audio_filters(
                record.and_then(|r| r.audio),
                predicate.required_codec,
                predicate.required_rate,
                predicate.required_channels,
                predicate.min_duration_ms,
                predicate.max_duration_ms,
            )
        {
            return None;
        }
        Some(record)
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

        let predicate = QueryPredicate {
            source: q.source,
            collection_set,
            required_tag_set,
            required_groups,
            inline_tag_sets,
            text_terms: &parsed.text_terms,
            required_codec,
            required_rate,
            required_channels,
            min_duration_ms: q.min_duration_ms,
            max_duration_ms: q.max_duration_ms,
            need_tags,
            need_audio_filter,
            has_pre_folded,
        };

        let mut folded_scratch = String::new();
        if !sort_needs_record {
            let mut results = Vec::new();
            for (idx, entry) in self.entries.iter().enumerate() {
                if self
                    .matches_entry(idx, entry, &predicate, false, &mut folded_scratch)
                    .is_some()
                {
                    results.push(entry.clone());
                }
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
            if let Some(record) =
                self.matches_entry(idx, entry, &predicate, true, &mut folded_scratch)
            {
                let audio = record.and_then(|r| r.audio);
                keyed.push((metadata_sort_key(q.sort, record, audio), idx));
            }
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

    /// Evaluates tag filters (`tag`, `tag_groups`, and any inline `tag:` tokens in
    /// `text`) with hierarchical descendant expansion against `assigned` tags.
    pub fn matches_tag_filters(
        &self,
        assigned: Option<&BTreeSet<String>>,
        text: &str,
        tag: Option<&str>,
        tag_groups: &[Vec<String>],
    ) -> bool {
        let lowered = text.to_lowercase();
        let parsed = parse_query_tokens(&lowered);
        if parsed.impossible {
            return false;
        }
        self.matches_parsed_tags(assigned, &parsed, tag, tag_groups)
    }

    /// Evaluates whether a non-path browser item (`key`, e.g. native device or
    /// VST3/CLAP plug-in) matches free-text search terms (against `display_name`
    /// or assigned tags) and active tag filters (including `tag:` inline tokens
    /// and hierarchical descendant expansion).
    pub fn item_matches_query(
        &self,
        key: &str,
        display_name: &str,
        text: &str,
        tag: Option<&str>,
        tag_groups: &[Vec<String>],
    ) -> bool {
        self.assigned_matches_query(self.tags_for_item(key), display_name, text, tag, tag_groups)
    }

    /// Evaluates whether a path-backed browser item (folder, preset, package,
    /// project, or sample) matches free-text search terms (against `display_name`
    /// or assigned tags) and active tag filters.
    pub fn path_matches_query(
        &self,
        path: &Path,
        display_name: &str,
        text: &str,
        tag: Option<&str>,
        tag_groups: &[Vec<String>],
    ) -> bool {
        self.assigned_matches_query(self.tags_for(path), display_name, text, tag, tag_groups)
    }

    fn assigned_matches_query(
        &self,
        assigned: Option<&BTreeSet<String>>,
        display_name: &str,
        text: &str,
        tag: Option<&str>,
        tag_groups: &[Vec<String>],
    ) -> bool {
        let lowered = text.to_lowercase();
        let parsed = parse_query_tokens(&lowered);
        if parsed.impossible {
            return false;
        }
        if !self.matches_parsed_tags(assigned, &parsed, tag, tag_groups) {
            return false;
        }
        if parsed.text_terms.is_empty() {
            return true;
        }
        let mut folded = String::new();
        let folded_name = lowercase_into(display_name, &mut folded);
        matches_folded_path_or_tags(folded_name, assigned, &parsed.text_terms)
    }

    fn matches_parsed_tags(
        &self,
        assigned: Option<&BTreeSet<String>>,
        parsed: &ParsedQuery<'_>,
        tag: Option<&str>,
        tag_groups: &[Vec<String>],
    ) -> bool {
        if let Some(raw_tag) = tag {
            let Ok(normalized) = normalize_label(raw_tag) else {
                return false;
            };
            let allowed = self.tag_descendants(&normalized);
            if !assigned.is_some_and(|set| set.iter().any(|t| allowed.contains(t))) {
                return false;
            }
        }
        for group in tag_groups {
            if group.is_empty() {
                continue;
            }
            let mut expanded = BTreeSet::new();
            for raw in group {
                let Ok(norm) = normalize_label(raw) else {
                    return false;
                };
                expanded.extend(self.tag_descendants(&norm));
            }
            if !assigned.is_some_and(|set| set.iter().any(|t| expanded.contains(t))) {
                return false;
            }
        }
        let inline_sets = self.expand_inline_tags(parsed);
        matches_tag_groups(assigned, &inline_sets)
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
