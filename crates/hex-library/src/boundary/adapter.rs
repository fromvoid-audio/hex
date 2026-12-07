//! `LibraryBoundary` trait implementation for [`super::CatalogLibraryAdapter`].

use super::*;

impl LibraryBoundary for CatalogLibraryAdapter {
    fn revision(&self) -> LibraryRevision {
        self.revision
    }

    fn list_sources(&self) -> Vec<LibrarySource> {
        self.sources.clone()
    }

    fn list_tags(&self) -> Vec<TagDefinition> {
        self.tags.values().cloned().collect()
    }

    fn descendant_tags(&self, tag: TagId) -> Vec<TagId> {
        if !self.tags.contains_key(&tag) {
            return Vec::new();
        }
        let mut out = vec![tag];
        let mut frontier = vec![tag];
        let mut seen = BTreeSet::from([tag]);
        while let Some(current) = frontier.pop() {
            for def in self.tags.values() {
                if def.parent == Some(current) && seen.insert(def.id) {
                    out.push(def.id);
                    frontier.push(def.id);
                }
            }
        }
        out
    }

    fn page_items(&self, source: Option<SourceId>, page: PageRequest) -> Page<LibraryItemMeta> {
        let limit = page.limit.clamp(1, MAX_PAGE_LIMIT);
        let root_filter = source.and_then(|id| {
            self.sources
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.root.as_path())
        });
        if source.is_some() && root_filter.is_none() {
            return Page {
                items: Vec::new(),
                total: 0,
                offset: page.offset,
                revision: self.revision,
            };
        }
        let entries = self.catalog.entries();
        let (items, total) = if let Some(root) = root_filter {
            let range = page.offset..page.offset.saturating_add(limit);
            let mut items = Vec::new();
            let mut total = 0;
            for entry in entries.iter().filter(|entry| entry.path.starts_with(root)) {
                if range.contains(&total)
                    && let Some(item) = self.item_metadata(entry)
                {
                    items.push(item);
                }
                total += 1;
            }
            (items, total)
        } else {
            let items = entries
                .iter()
                .skip(page.offset)
                .take(limit)
                .filter_map(|entry| self.item_metadata(entry))
                .collect();
            (items, entries.len())
        };
        Page {
            items,
            total,
            offset: page.offset,
            revision: self.revision,
        }
    }

    fn execute(
        &mut self,
        envelope: LibraryCommandEnvelope,
    ) -> Result<LibraryCommandReceipt, LibraryBoundaryError> {
        if envelope.expected_revision != self.revision {
            return Err(LibraryBoundaryError::StaleRevision {
                expected: envelope.expected_revision,
                current: self.revision,
            });
        }
        let snapshot_catalog = self.catalog.clone();
        let snapshot_tags = self.tags.clone();
        let snapshot_names = self.tag_name_to_id.clone();
        let snapshot_item_revs = self.item_revisions.clone();
        let snapshot_next_id = self.next_id;
        let next_rev = self.revision.next();

        let outcome: Result<(Option<TagId>, bool), LibraryBoundaryError> =
            (|| match envelope.command {
                LibraryCommand::CreateTag { name, parent } => {
                    if self.tags.len() >= MAX_TAXONOMY_TAGS {
                        return Err(LibraryBoundaryError::LimitReached(
                            "taxonomy tag limit reached",
                        ));
                    }
                    let normalized = normalize_tag_input(&name)?;
                    if self.tag_name_to_id.contains_key(&normalized) {
                        return Err(LibraryBoundaryError::DuplicateTag(normalized));
                    }
                    self.tag_depth(parent)?;
                    let parent_name = parent
                        .and_then(|pid| self.tags.get(&pid))
                        .map(|p| p.name.clone());
                    self.catalog
                        .define_tag(&normalized, parent_name.as_deref())
                        .map_err(map_taxonomy_error)?;
                    let id = TagId(self.allocate_id());
                    self.tag_name_to_id.insert(normalized.clone(), id);
                    self.tags.insert(
                        id,
                        TagDefinition {
                            id,
                            name: normalized,
                            parent,
                        },
                    );
                    Ok((Some(id), true))
                }
                LibraryCommand::RenameTag { tag, name } => {
                    let Some(old_name) = self.tags.get(&tag).map(|t| t.name.clone()) else {
                        return Err(LibraryBoundaryError::UnknownTag(tag));
                    };
                    let normalized = normalize_tag_input(&name)?;
                    if old_name == normalized {
                        return Ok((None, false));
                    }
                    if self.tag_name_to_id.contains_key(&normalized) {
                        return Err(LibraryBoundaryError::DuplicateTag(normalized));
                    }
                    let affected: Vec<LibraryItemId> = self
                        .item_to_path
                        .iter()
                        .filter(|(_, p)| {
                            self.catalog
                                .tags_for(p)
                                .is_some_and(|s| s.contains(&old_name))
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    self.catalog
                        .rename_tag(&old_name, &normalized)
                        .map_err(LibraryBoundaryError::InvalidLabel)?;
                    self.tag_name_to_id.remove(&old_name);
                    self.tag_name_to_id.insert(normalized.clone(), tag);
                    if let Some(def) = self.tags.get_mut(&tag) {
                        def.name = normalized;
                    }
                    for item_id in affected {
                        self.item_revisions.insert(item_id, next_rev);
                    }
                    Ok((None, true))
                }
                LibraryCommand::MergeTag { source, target } => {
                    if source == target {
                        return Err(LibraryBoundaryError::CycleDetected);
                    }
                    let Some(source_name) = self.tags.get(&source).map(|t| t.name.clone()) else {
                        return Err(LibraryBoundaryError::UnknownTag(source));
                    };
                    let Some(target_name) = self.tags.get(&target).map(|t| t.name.clone()) else {
                        return Err(LibraryBoundaryError::UnknownTag(target));
                    };
                    let descendants = self.descendant_tags(source);
                    if descendants.contains(&target) {
                        return Err(LibraryBoundaryError::CycleDetected);
                    }
                    let affected: Vec<LibraryItemId> = self
                        .item_to_path
                        .iter()
                        .filter(|(_, p)| {
                            self.catalog
                                .tags_for(p)
                                .is_some_and(|s| s.contains(&source_name))
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    self.catalog
                        .merge_tag(&source_name, &target_name)
                        .map_err(map_taxonomy_error)?;
                    for item_id in affected {
                        self.item_revisions.insert(item_id, next_rev);
                    }
                    for def in self.tags.values_mut() {
                        if def.parent == Some(source) {
                            def.parent = Some(target);
                        }
                    }
                    self.tags.remove(&source);
                    self.tag_name_to_id.remove(&source_name);
                    Ok((None, true))
                }
                LibraryCommand::DeleteTag { tag } => {
                    let Some(def) = self.tags.get(&tag).cloned() else {
                        return Err(LibraryBoundaryError::UnknownTag(tag));
                    };
                    let affected: Vec<LibraryItemId> = self
                        .item_to_path
                        .iter()
                        .filter(|(_, p)| {
                            self.catalog
                                .tags_for(p)
                                .is_some_and(|s| s.contains(&def.name))
                        })
                        .map(|(id, _)| *id)
                        .collect();
                    self.catalog.delete_tag(&def.name);
                    for item_id in affected {
                        self.item_revisions.insert(item_id, next_rev);
                    }
                    for child in self.tags.values_mut() {
                        if child.parent == Some(tag) {
                            child.parent = def.parent;
                        }
                    }
                    self.tags.remove(&tag);
                    self.tag_name_to_id.remove(&def.name);
                    Ok((None, true))
                }
                LibraryCommand::AssignTag { item, tag } => {
                    let path = self
                        .item_to_path
                        .get(&item)
                        .cloned()
                        .ok_or(LibraryBoundaryError::UnknownItem(item))?;
                    let tag_name = self
                        .tags
                        .get(&tag)
                        .map(|t| t.name.clone())
                        .ok_or(LibraryBoundaryError::UnknownTag(tag))?;
                    let changed = self
                        .catalog
                        .add_tag(&path, &tag_name)
                        .map_err(LibraryBoundaryError::LimitReached)?;
                    if changed {
                        self.item_revisions.insert(item, next_rev);
                    }
                    Ok((None, changed))
                }
                LibraryCommand::RemoveTag { item, tag } => {
                    let path = self
                        .item_to_path
                        .get(&item)
                        .cloned()
                        .ok_or(LibraryBoundaryError::UnknownItem(item))?;
                    let tag_name = self
                        .tags
                        .get(&tag)
                        .map(|t| t.name.clone())
                        .ok_or(LibraryBoundaryError::UnknownTag(tag))?;
                    let changed = self.catalog.remove_tag(&path, &tag_name);
                    if changed {
                        self.retire_unassigned_tag(tag, &tag_name);
                        self.item_revisions.insert(item, next_rev);
                    }
                    Ok((None, changed))
                }
                LibraryCommand::BulkAssignTag { items, tag } => {
                    let tag_name = self
                        .tags
                        .get(&tag)
                        .map(|t| t.name.clone())
                        .ok_or(LibraryBoundaryError::UnknownTag(tag))?;
                    let mut paths = Vec::with_capacity(items.len());
                    for item in &items {
                        let path = self
                            .item_to_path
                            .get(item)
                            .cloned()
                            .ok_or(LibraryBoundaryError::UnknownItem(*item))?;
                        paths.push((*item, path));
                    }
                    let mut any_changed = false;
                    for (item, path) in paths {
                        let changed = self
                            .catalog
                            .add_tag(&path, &tag_name)
                            .map_err(LibraryBoundaryError::LimitReached)?;
                        if changed {
                            self.item_revisions.insert(item, next_rev);
                            any_changed = true;
                        }
                    }
                    Ok((None, any_changed))
                }
                LibraryCommand::BulkRemoveTag { items, tag } => {
                    let tag_name = self
                        .tags
                        .get(&tag)
                        .map(|t| t.name.clone())
                        .ok_or(LibraryBoundaryError::UnknownTag(tag))?;
                    let mut paths = Vec::with_capacity(items.len());
                    for item in &items {
                        let path = self
                            .item_to_path
                            .get(item)
                            .cloned()
                            .ok_or(LibraryBoundaryError::UnknownItem(*item))?;
                        paths.push((*item, path));
                    }
                    let mut any_changed = false;
                    for (item, path) in paths {
                        if self.catalog.remove_tag(&path, &tag_name) {
                            self.item_revisions.insert(item, next_rev);
                            any_changed = true;
                        }
                    }
                    if any_changed {
                        self.retire_unassigned_tag(tag, &tag_name);
                    }
                    Ok((None, any_changed))
                }
            })();

        let (created_tag, changed) = match outcome {
            Ok(result) => result,
            Err(err) => {
                self.catalog = snapshot_catalog;
                self.tags = snapshot_tags;
                self.tag_name_to_id = snapshot_names;
                self.item_revisions = snapshot_item_revs;
                self.next_id = snapshot_next_id;
                return Err(err);
            }
        };

        if changed {
            if let Err(err) = self.persist_if_backed(&self.catalog) {
                self.catalog = snapshot_catalog;
                self.tags = snapshot_tags;
                self.tag_name_to_id = snapshot_names;
                self.item_revisions = snapshot_item_revs;
                self.next_id = snapshot_next_id;
                return Err(err);
            }
            self.revision = next_rev;
        }
        Ok(LibraryCommandReceipt {
            committed_revision: self.revision,
            created_tag,
            changed,
        })
    }
}

fn map_taxonomy_error(reason: &'static str) -> LibraryBoundaryError {
    match reason {
        "tag hierarchy depth limit reached" => LibraryBoundaryError::DepthLimitExceeded,
        "taxonomy tag limit reached" => LibraryBoundaryError::LimitReached(reason),
        "tag hierarchy cannot contain a cycle"
        | "cannot merge a tag into itself"
        | "cannot merge a tag into its own descendant" => LibraryBoundaryError::CycleDetected,
        _ => LibraryBoundaryError::InvalidLabel(reason),
    }
}

fn normalize_tag_input(raw: &str) -> Result<String, LibraryBoundaryError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TAG_BYTES {
        return Err(LibraryBoundaryError::InvalidLabel(
            "tag label must be non-empty and within byte limit",
        ));
    }
    normalize_label(trimmed).map_err(LibraryBoundaryError::InvalidLabel)
}
