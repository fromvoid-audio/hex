//! User tag assignments, hierarchical tag taxonomy, and derived inverted indexes.
use super::{
    MAX_SAMPLES, MAX_TAGGED_ITEMS, MAX_TAGS_PER_SAMPLE, SampleCatalog, database, normalize_label,
    validate_item_key, validate_sample_path,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::Path,
};

impl SampleCatalog {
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
            let inserted = set.insert(normalized.clone());
            if inserted {
                self.increment_tag_count(&normalized);
            }
            return Ok(inserted);
        }
        if self.tags.len() >= MAX_SAMPLES {
            return Err("tagged sample limit reached");
        }
        let mut set = BTreeSet::new();
        set.insert(normalized.clone());
        self.tags.insert(path.to_path_buf(), set);
        self.increment_tag_count(&normalized);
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
        if removed {
            self.decrement_tag_count(&normalized);
        }
        if self.tags.get(path).is_some_and(BTreeSet::is_empty) {
            self.tags.remove(path);
        }
        removed
    }

    /// Sorted tags attached to `path`.
    pub fn tags_for(&self, path: &Path) -> Option<&BTreeSet<String>> {
        self.tags.get(path)
    }

    /// Attach a normalized lowercase tag to a non-path browser item key (such as a
    /// native device or VST3/CLAP plug-in). Returns `Ok(true)` if newly added.
    pub fn add_item_tag(&mut self, key: &str, tag: &str) -> Result<bool, &'static str> {
        validate_item_key(key)?;
        let normalized = normalize_label(tag)?;
        if let Some(set) = self.item_tags.get_mut(key) {
            if set.contains(&normalized) {
                return Ok(false);
            }
            if set.len() >= MAX_TAGS_PER_SAMPLE {
                return Err("item tag limit reached");
            }
            let inserted = set.insert(normalized.clone());
            if inserted {
                self.increment_tag_count(&normalized);
            }
            return Ok(inserted);
        }
        if self.item_tags.len() >= MAX_TAGGED_ITEMS {
            return Err("tagged item limit reached");
        }
        let mut set = BTreeSet::new();
        set.insert(normalized.clone());
        self.item_tags.insert(key.to_owned(), set);
        self.increment_tag_count(&normalized);
        Ok(true)
    }

    /// Remove a tag from a non-path browser item key. Returns `true` if present.
    pub fn remove_item_tag(&mut self, key: &str, tag: &str) -> bool {
        let Ok(normalized) = normalize_label(tag) else {
            return false;
        };
        let removed = self
            .item_tags
            .get_mut(key)
            .is_some_and(|set| set.remove(&normalized));
        if removed {
            self.decrement_tag_count(&normalized);
        }
        if self.item_tags.get(key).is_some_and(BTreeSet::is_empty) {
            self.item_tags.remove(key);
        }
        removed
    }

    /// Sorted tags attached to a non-path browser item key.
    pub fn tags_for_item(&self, key: &str) -> Option<&BTreeSet<String>> {
        self.item_tags.get(key)
    }

    /// All non-path browser items that currently have at least one tag.
    pub fn tagged_items(&self) -> &BTreeMap<String, BTreeSet<String>> {
        &self.item_tags
    }

    /// All distinct tags currently defined in the taxonomy or attached to samples,
    /// sorted lexicographically.
    pub fn all_tags(&self) -> Vec<String> {
        let distinct: HashSet<_> = self
            .tag_taxonomy
            .keys()
            .chain(self.tag_counts.keys())
            .collect();
        let mut names: Vec<_> = distinct.into_iter().cloned().collect();
        names.sort_unstable();
        names
    }

    pub(crate) fn contains_normalized_tag(&self, name: &str) -> bool {
        self.tag_taxonomy.contains_key(name) || self.tag_counts.contains_key(name)
    }

    /// Persistent hierarchical tag taxonomy (`tag_name -> Option<parent_tag_name>`).
    pub fn tag_taxonomy(&self) -> &BTreeMap<String, Option<String>> {
        &self.tag_taxonomy
    }

    /// Expand `tag` to include itself plus all descendant tags in the hierarchy
    /// using the inverted parent->children adjacency index.
    pub fn tag_descendants(&self, tag: &str) -> BTreeSet<String> {
        let Ok(root) = normalize_label(tag) else {
            return BTreeSet::new();
        };
        let mut out = BTreeSet::from([root.clone()]);
        let Some(initial_children) = self.taxonomy_children.get(&root) else {
            return out;
        };
        let mut queue: VecDeque<(&str, usize)> = initial_children
            .iter()
            .map(|child| (child.as_str(), 1))
            .collect();
        while let Some((node, depth)) = queue.pop_front() {
            if depth > crate::boundary::MAX_TAXONOMY_DEPTH {
                continue;
            }
            if out.insert(node.to_owned())
                && depth < crate::boundary::MAX_TAXONOMY_DEPTH
                && let Some(children) = self.taxonomy_children.get(node)
            {
                for child in children {
                    queue.push_back((child.as_str(), depth + 1));
                }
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
        let mut promote_parent = false;
        if let Some(ref parent_name) = normalized_parent {
            if parent_name == &normalized {
                return Err("tag cannot be its own parent");
            }
            if !self.tag_taxonomy.contains_key(parent_name) {
                if self.tag_counts.contains_key(parent_name) {
                    promote_parent = true;
                } else {
                    return Err("parent tag does not exist");
                }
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
        let needed_slots =
            usize::from(!self.tag_taxonomy.contains_key(&normalized)) + usize::from(promote_parent);
        if self.tag_taxonomy.len() + needed_slots > crate::boundary::MAX_TAXONOMY_TAGS {
            return Err("taxonomy tag limit reached");
        }
        if !promote_parent && self.tag_taxonomy.get(&normalized) == Some(&normalized_parent) {
            return Ok(false);
        }
        if let Some(ref parent_name) = normalized_parent
            && promote_parent
        {
            self.tag_taxonomy.insert(parent_name.clone(), None);
        }
        // A new leaf has no descendants. Moving an existing tag can push an
        // otherwise valid child's subtree past the database's depth limit.
        if let Some(previous) = self
            .tag_taxonomy
            .insert(normalized.clone(), normalized_parent.clone())
            && let Err(error) = database::validate_taxonomy_map(&self.tag_taxonomy)
        {
            self.tag_taxonomy.insert(normalized, previous);
            if promote_parent && let Some(ref parent_name) = normalized_parent {
                self.tag_taxonomy.remove(parent_name);
            }
            return Err(error);
        }
        self.rebuild_taxonomy_children();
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
        if self.contains_normalized_tag(&new_norm) {
            return Err("destination tag already exists");
        }
        if let Some(parent) = self.tag_taxonomy.remove(&old_norm) {
            self.tag_taxonomy.insert(new_norm.clone(), parent);
            for p in self.tag_taxonomy.values_mut() {
                if p.as_deref() == Some(old_norm.as_str()) {
                    *p = Some(new_norm.clone());
                }
            }
            self.rebuild_taxonomy_children();
        }
        self.tag_counts.remove(&old_norm);
        let mut added_new = 0_usize;
        for set in self.tags.values_mut().chain(self.item_tags.values_mut()) {
            if set.remove(&old_norm) && set.insert(new_norm.clone()) {
                added_new += 1;
            }
        }
        if added_new > 0 {
            *self.tag_counts.entry(new_norm).or_insert(0) += added_new;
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
        self.rebuild_taxonomy_children();
        self.tag_counts.remove(&src);
        let mut added_dst = 0_usize;
        for set in self.tags.values_mut().chain(self.item_tags.values_mut()) {
            if set.remove(&src) && set.len() < MAX_TAGS_PER_SAMPLE && set.insert(dst.clone()) {
                added_dst += 1;
            }
        }
        if added_dst > 0 {
            *self.tag_counts.entry(dst).or_insert(0) += added_dst;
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
            self.rebuild_taxonomy_children();
        }
        if self.tag_counts.remove(&norm).is_some() {
            removed = true;
        }
        self.tags.retain(|_, set| {
            if set.remove(&norm) {
                removed = true;
            }
            !set.is_empty()
        });
        self.item_tags.retain(|_, set| {
            if set.remove(&norm) {
                removed = true;
            }
            !set.is_empty()
        });
        removed
    }

    pub(super) fn increment_tag_count(&mut self, tag: &str) {
        if let Some(count) = self.tag_counts.get_mut(tag) {
            *count += 1;
        } else {
            self.tag_counts.insert(tag.to_owned(), 1);
        }
    }

    pub(super) fn decrement_tag_count(&mut self, tag: &str) {
        if let Some(count) = self.tag_counts.get_mut(tag) {
            if *count <= 1 {
                self.tag_counts.remove(tag);
            } else {
                *count -= 1;
            }
        }
    }

    pub(super) fn rebuild_taxonomy_children(&mut self) {
        self.taxonomy_children.clear();
        for (name, parent) in &self.tag_taxonomy {
            if let Some(parent_name) = parent {
                self.taxonomy_children
                    .entry(parent_name.clone())
                    .or_default()
                    .push(name.clone());
            }
        }
    }

    pub(super) fn rebuild_tag_indexes(&mut self) {
        self.tag_counts.clear();
        for set in self.tags.values().chain(self.item_tags.values()) {
            for tag in set {
                if let Some(count) = self.tag_counts.get_mut(tag) {
                    *count += 1;
                } else {
                    self.tag_counts.insert(tag.clone(), 1);
                }
            }
        }
        self.rebuild_taxonomy_children();
    }
}

#[cfg(test)]
mod rename_tag_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn rename_tag_rejects_collision_with_sample_assigned_tag() {
        let mut catalog = SampleCatalog::default();
        // Assign two sample tags directly (neither is registered in `tag_taxonomy`).
        catalog.add_tag(Path::new("/tmp/a.wav"), "drums").unwrap();
        catalog.add_tag(Path::new("/tmp/b.wav"), "perc").unwrap();
        assert_eq!(
            catalog.rename_tag("drums", "perc"),
            Err("destination tag already exists")
        );
        // Existing sample tags remain untouched and unmerged.
        assert!(
            catalog
                .tags_for(Path::new("/tmp/a.wav"))
                .unwrap()
                .contains("drums")
        );
        assert!(
            catalog
                .tags_for(Path::new("/tmp/b.wav"))
                .unwrap()
                .contains("perc")
        );
        assert!(
            !catalog
                .tags_for(Path::new("/tmp/a.wav"))
                .unwrap()
                .contains("perc")
        );
    }
}
