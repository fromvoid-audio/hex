//! Named user collections and root/file relocation preserving records, tags, and collections.
use super::{
    MAX_COLLECTIONS, MAX_SAMPLES, MAX_TAGS_PER_SAMPLE, SampleCatalog, normalize_label,
    relocated_sample_path, validate_sample_path,
};
use crate::sort_entries;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

impl SampleCatalog {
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
            for tag in &tags {
                self.decrement_tag_count(tag);
            }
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
            for tag in &tags {
                self.decrement_tag_count(tag);
            }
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
        let mut inserted_tags = Vec::new();
        let target = self.tags.entry(path).or_default();
        for tag in incoming {
            if target.len() >= MAX_TAGS_PER_SAMPLE {
                break;
            }
            if target.insert(tag.clone()) {
                inserted_tags.push(tag);
            }
        }
        for tag in &inserted_tags {
            self.increment_tag_count(tag);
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
}

fn remap_under_root(path: &Path, old: &Path, new: &Path) -> Option<PathBuf> {
    relocated_sample_path(new, path.strip_prefix(old).ok()?).ok()
}
