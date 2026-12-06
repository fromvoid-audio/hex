//! Neutral library identity and validated tag command/query boundary (#7420).
//!
//! Keeps stable item identity (`LibraryItemId`), monotonic content revision
//! (`LibraryRevision`), and filesystem location (`PathBuf`) distinct so Hex and
//! external library adapters share one narrow, validated contract without
//! competing tag databases or UI-owned metadata state.
use crate::catalog::{
    AudioHeaderMetadata, Fingerprint, MAX_TAG_BYTES, SampleCatalog, normalize_label,
    relocated_sample_path,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
};

mod adapter;

#[cfg(test)]
mod tests;

/// Maximum items returned per page query.
pub const MAX_PAGE_LIMIT: usize = 512;
/// Maximum distinct tags in a bounded hierarchical taxonomy.
pub const MAX_TAXONOMY_TAGS: usize = 1_024;
/// Maximum nesting depth of a tag hierarchy (root = 0).
pub const MAX_TAXONOMY_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LibraryItemId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TagId(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LibraryRevision(pub u64);

impl LibraryRevision {
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibrarySource {
    pub id: SourceId,
    pub root: PathBuf,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TagDefinition {
    pub id: TagId,
    pub name: String,
    pub parent: Option<TagId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryItemMeta {
    pub id: LibraryItemId,
    pub source_id: Option<SourceId>,
    pub path: PathBuf,
    pub name: String,
    pub revision: LibraryRevision,
    pub fingerprint: Option<Fingerprint>,
    pub audio: Option<AudioHeaderMetadata>,
    pub tags: Vec<TagId>,
    pub missing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    pub offset: usize,
    pub limit: usize,
}

impl PageRequest {
    pub fn new(offset: usize, limit: usize) -> Self {
        Self {
            offset,
            limit: limit.clamp(1, MAX_PAGE_LIMIT),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub offset: usize,
    pub revision: LibraryRevision,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryCommand {
    CreateTag {
        name: String,
        parent: Option<TagId>,
    },
    RenameTag {
        tag: TagId,
        name: String,
    },
    MergeTag {
        source: TagId,
        target: TagId,
    },
    DeleteTag {
        tag: TagId,
    },
    AssignTag {
        item: LibraryItemId,
        tag: TagId,
    },
    RemoveTag {
        item: LibraryItemId,
        tag: TagId,
    },
    BulkAssignTag {
        items: Vec<LibraryItemId>,
        tag: TagId,
    },
    BulkRemoveTag {
        items: Vec<LibraryItemId>,
        tag: TagId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryCommandEnvelope {
    pub expected_revision: LibraryRevision,
    pub command: LibraryCommand,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LibraryCommandReceipt {
    pub committed_revision: LibraryRevision,
    pub created_tag: Option<TagId>,
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryBoundaryError {
    StaleRevision {
        expected: LibraryRevision,
        current: LibraryRevision,
    },
    UnknownItem(LibraryItemId),
    UnknownTag(TagId),
    InvalidLabel(&'static str),
    DuplicateTag(String),
    ConflictingItemPath(PathBuf),
    CycleDetected,
    DepthLimitExceeded,
    LimitReached(&'static str),
    Storage(String),
}

impl std::fmt::Display for LibraryBoundaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StaleRevision { expected, current } => write!(
                f,
                "stale library revision: expected {}, current {}",
                expected.0, current.0
            ),
            Self::UnknownItem(id) => write!(f, "unknown library item {}", id.0),
            Self::UnknownTag(id) => write!(f, "unknown library tag {}", id.0),
            Self::InvalidLabel(msg) => f.write_str(msg),
            Self::DuplicateTag(name) => write!(f, "tag '{name}' already exists"),
            Self::ConflictingItemPath(path) => {
                write!(
                    f,
                    "distinct library items would share the path {}",
                    path.display()
                )
            }
            Self::CycleDetected => f.write_str("tag hierarchy cannot contain a cycle"),
            Self::DepthLimitExceeded => f.write_str("tag hierarchy depth limit reached"),
            Self::LimitReached(msg) => f.write_str(msg),
            Self::Storage(msg) => write!(f, "library storage failed: {msg}"),
        }
    }
}

impl std::error::Error for LibraryBoundaryError {}

/// Neutral query and validated mutation boundary over a sample/tag library.
pub trait LibraryBoundary {
    fn revision(&self) -> LibraryRevision;
    fn list_sources(&self) -> Vec<LibrarySource>;
    fn list_tags(&self) -> Vec<TagDefinition>;
    fn descendant_tags(&self, tag: TagId) -> Vec<TagId>;
    fn page_items(&self, source: Option<SourceId>, page: PageRequest) -> Page<LibraryItemMeta>;
    fn execute(
        &mut self,
        envelope: LibraryCommandEnvelope,
    ) -> Result<LibraryCommandReceipt, LibraryBoundaryError>;
}

/// Concrete neutral-boundary adapter reusing Hex's canonical [`SampleCatalog`]
/// without creating a second competing database.
#[derive(Clone, Debug)]
pub struct CatalogLibraryAdapter {
    catalog: SampleCatalog,
    backing_path: Option<PathBuf>,
    revision: LibraryRevision,
    next_id: u64,
    sources: Vec<LibrarySource>,
    path_to_item: HashMap<PathBuf, LibraryItemId>,
    item_to_path: BTreeMap<LibraryItemId, PathBuf>,
    item_revisions: HashMap<LibraryItemId, LibraryRevision>,
    tags: BTreeMap<TagId, TagDefinition>,
    tag_name_to_id: BTreeMap<String, TagId>,
}

impl CatalogLibraryAdapter {
    /// Construct a boundary adapter around an existing [`SampleCatalog`] and
    /// configured source roots, assigning stable neutral IDs to every known
    /// source, sample entry, and existing catalog tag.
    pub fn from_catalog(
        catalog: SampleCatalog,
        roots: &[PathBuf],
        backing_path: Option<PathBuf>,
    ) -> Self {
        let mut adapter = Self {
            catalog,
            backing_path,
            revision: LibraryRevision(1),
            next_id: 1,
            sources: Vec::new(),
            path_to_item: HashMap::new(),
            item_to_path: BTreeMap::new(),
            item_revisions: HashMap::new(),
            tags: BTreeMap::new(),
            tag_name_to_id: BTreeMap::new(),
        };
        for root in roots {
            let id = SourceId(adapter.allocate_id());
            let label = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| root.display().to_string());
            adapter.sources.push(LibrarySource {
                id,
                root: root.clone(),
                label,
            });
        }
        let paths: Vec<PathBuf> = adapter
            .catalog
            .entries()
            .iter()
            .map(|e| e.path.clone())
            .collect();
        for path in paths {
            let id = LibraryItemId(adapter.allocate_id());
            adapter.path_to_item.insert(path.clone(), id);
            adapter.item_to_path.insert(id, path);
            adapter.item_revisions.insert(id, adapter.revision);
        }
        let existing_tags = adapter.catalog.all_tags();
        for name in &existing_tags {
            let id = TagId(adapter.allocate_id());
            adapter.tag_name_to_id.insert(name.clone(), id);
            adapter.tags.insert(
                id,
                TagDefinition {
                    id,
                    name: name.clone(),
                    parent: None,
                },
            );
        }
        let parent_links: Vec<(TagId, TagId)> = adapter
            .catalog
            .tag_taxonomy()
            .iter()
            .filter_map(|(name, parent)| {
                let child_id = *adapter.tag_name_to_id.get(name)?;
                let parent_id = parent
                    .as_deref()
                    .and_then(|p| adapter.tag_name_to_id.get(p).copied())?;
                Some((child_id, parent_id))
            })
            .collect();
        for (child_id, parent_id) in parent_links {
            if let Some(def) = adapter.tags.get_mut(&child_id) {
                def.parent = Some(parent_id);
            }
        }
        adapter
    }

    pub fn catalog(&self) -> &SampleCatalog {
        &self.catalog
    }

    pub fn item_id_for_path(&self, path: &Path) -> Option<LibraryItemId> {
        self.path_to_item.get(path).copied()
    }

    pub fn tag_id_for_name(&self, name: &str) -> Option<TagId> {
        let normalized = normalize_label(name).ok()?;
        self.tag_name_to_id.get(&normalized).copied()
    }

    /// Relocate a source root while preserving every item's stable [`LibraryItemId`],
    /// tags, and records. An occupied item path refuses the move unless its
    /// current owner is also moving away.
    pub fn relocate_source(
        &mut self,
        source_id: SourceId,
        new_root: PathBuf,
    ) -> Result<LibraryRevision, LibraryBoundaryError> {
        let Some(source) = self.sources.iter().find(|s| s.id == source_id) else {
            return Err(LibraryBoundaryError::InvalidLabel(
                "library source does not exist",
            ));
        };
        let old_root = source.root.as_path();
        if old_root == new_root || !new_root.is_absolute() {
            return Err(LibraryBoundaryError::InvalidLabel(
                "relocated source root must be a distinct absolute path",
            ));
        }
        let next_rev = self.revision.next();
        let mut updated_p2i = HashMap::with_capacity(self.path_to_item.len());
        let mut updated_i2p = BTreeMap::new();
        let mut moved_items = Vec::new();
        for (item_id, old_path) in &self.item_to_path {
            let next_path = match old_path.strip_prefix(old_root) {
                Ok(relative) => {
                    moved_items.push(*item_id);
                    relocated_sample_path(&new_root, relative)
                        .map_err(LibraryBoundaryError::LimitReached)?
                }
                Err(_) => old_path.clone(),
            };
            if updated_p2i.insert(next_path.clone(), *item_id).is_some() {
                return Err(LibraryBoundaryError::ConflictingItemPath(next_path));
            }
            updated_i2p.insert(*item_id, next_path);
        }

        let mut catalog = self.catalog.clone();
        catalog.relocate_root(old_root, &new_root);
        self.persist_if_backed(&catalog)?;

        self.catalog = catalog;
        if let Some(source) = self
            .sources
            .iter_mut()
            .find(|source| source.id == source_id)
        {
            source.label = new_root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| new_root.display().to_string());
            source.root = new_root;
        }
        for item in moved_items {
            self.item_revisions.insert(item, next_rev);
        }
        self.path_to_item = updated_p2i;
        self.item_to_path = updated_i2p;
        self.revision = next_rev;
        Ok(self.revision)
    }

    fn retire_unassigned_tag(&mut self, tag: TagId, name: &str) {
        if !self.catalog.contains_normalized_tag(name) {
            self.tags.remove(&tag);
            self.tag_name_to_id.remove(name);
        }
    }

    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn tag_depth(&self, mut parent: Option<TagId>) -> Result<usize, LibraryBoundaryError> {
        let mut depth = 0_usize;
        let mut visited = BTreeSet::new();
        while let Some(id) = parent {
            if !visited.insert(id) {
                return Err(LibraryBoundaryError::CycleDetected);
            }
            depth += 1;
            if depth > MAX_TAXONOMY_DEPTH {
                return Err(LibraryBoundaryError::DepthLimitExceeded);
            }
            let Some(def) = self.tags.get(&id) else {
                return Err(LibraryBoundaryError::UnknownTag(id));
            };
            parent = def.parent;
        }
        Ok(depth)
    }

    fn persist_if_backed(&self, catalog: &SampleCatalog) -> Result<(), LibraryBoundaryError> {
        if let Some(path) = &self.backing_path {
            catalog
                .save(path)
                .map_err(|err| LibraryBoundaryError::Storage(err.to_string()))?;
        }
        Ok(())
    }

    fn item_metadata(&self, entry: &crate::LibraryEntry) -> Option<LibraryItemMeta> {
        let id = *self.path_to_item.get(&entry.path)?;
        let record = self.catalog.record(&entry.path);
        let tags = self
            .catalog
            .tags_for(&entry.path)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|n| self.tag_name_to_id.get(n).copied())
                    .collect()
            })
            .unwrap_or_default();
        Some(LibraryItemMeta {
            id,
            source_id: self.source_for_path(&entry.path),
            path: entry.path.clone(),
            name: entry.name.clone(),
            revision: self
                .item_revisions
                .get(&id)
                .copied()
                .unwrap_or(self.revision),
            fingerprint: record.and_then(|r| r.fingerprint),
            audio: record.and_then(|r| r.audio),
            tags,
            missing: !entry.path.is_file(),
        })
    }

    fn source_for_path(&self, path: &Path) -> Option<SourceId> {
        self.sources
            .iter()
            .find(|source| path.starts_with(&source.root))
            .map(|source| source.id)
    }
}
