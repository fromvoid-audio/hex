//! Bounded folder state, request custody, and projection; filesystem work stays in the browser worker.
use hex_library::{DirectoryListing, EntryKind, LibraryEntry, ScanError};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_NODES: usize = 64;
const MAX_ENTRIES: usize = 8_192;
const MAX_PATH_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor::browser) enum Files {
    All,
    Samples,
    Projects,
}

/// The visible folder state; loading and failure take priority over expansion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor::browser) enum Disclosure {
    Loading,
    Error,
    Expanded,
    Collapsed,
}

#[derive(Clone)]
pub(super) struct Request {
    epoch: u64,
    serial: u64,
    pub(super) path: PathBuf,
}

#[derive(Default)]
pub(super) struct Node {
    pub(super) listing: Option<DirectoryListing>,
    /// Sum of native path lengths admitted to this listing.
    path_bytes: usize,
    pub(super) error: Option<String>,
    pub(super) queued: bool,
    serial: u64,
}

struct Snapshot {
    base: Arc<Vec<LibraryEntry>>,
    entries: Arc<Vec<LibraryEntry>>,
    depths: HashMap<PathBuf, usize>,
    query: String,
    files: Files,
}

struct RootCache {
    roots: Vec<PathBuf>,
    entries: Arc<Vec<LibraryEntry>>,
}

struct Projection<'a> {
    terms: Vec<&'a str>,
    files: Files,
    entries: Vec<LibraryEntry>,
    depths: HashMap<PathBuf, usize>,
    seen: HashSet<&'a Path>,
}

#[derive(Default)]
pub(in crate::editor::browser) struct Tree {
    pub(super) nodes: HashMap<PathBuf, Node>,
    pub(super) expanded: HashSet<PathBuf>,
    queue: VecDeque<PathBuf>,
    in_flight: Option<Request>,
    #[cfg(test)]
    pub(super) test_scan_gate: Option<Arc<crate::editor::test_environment::CatalogSaveGate>>,
    epoch: u64,
    snapshot: RefCell<Option<Snapshot>>,
    root_cache: RefCell<Option<RootCache>>,
    next_serial: u64,
    pub(super) dirty: Cell<bool>,
    pub(in crate::editor::browser) status: Option<String>,
    #[cfg(test)]
    pub(in crate::editor::browser) requests_started: usize,
}

impl Tree {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor::browser) fn test_gate_next_scan(
        &mut self,
    ) -> Arc<crate::editor::test_environment::CatalogSaveGate> {
        assert!(self.test_scan_gate.is_none());
        let gate = Arc::new(crate::editor::test_environment::CatalogSaveGate::default());
        self.test_scan_gate = Some(gate.clone());
        gate
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor::browser) fn test_worker_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    pub(in crate::editor::browser) fn history_loading(&self) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|request| self.request_current(request))
            || !self.queue.is_empty()
            || self.dirty.get()
    }

    fn request_current(&self, request: &Request) -> bool {
        request.epoch == self.epoch
            && self.expanded.contains(&request.path)
            && self
                .nodes
                .get(&request.path)
                .is_some_and(|node| node.queued && node.serial == request.serial)
    }

    pub(in crate::editor::browser) fn history_loading_for(&self, entries: &[LibraryEntry]) -> bool {
        if self.dirty.get() {
            return true;
        }
        if !self.history_loading() {
            return false;
        }
        // A node stays queued from admission until its matching completion.
        // File rows and obsolete or collapsed requests cannot move the saved row.
        entries.iter().any(|entry| {
            entry.kind == EntryKind::Directory
                && self.nodes.get(&entry.path).is_some_and(|node| node.queued)
                && self.expanded.contains(&entry.path)
        })
    }

    pub(in crate::editor::browser) fn source_changed(&mut self) {
        self.dirty.set(true);
        self.status = None;
        self.epoch = self.epoch.saturating_add(1);
        self.queue.clear();
        for node in self.nodes.values_mut() {
            node.queued = false;
        }
        self.invalidate();
    }

    pub(in crate::editor::browser) fn roots(
        &self,
        mut roots: Vec<PathBuf>,
    ) -> Arc<Vec<LibraryEntry>> {
        roots.sort_by_key(|path| path.components().count());
        let mut distinct: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !distinct.iter().any(|parent| root.starts_with(parent)) {
                distinct.push(root);
            }
        }
        let mut cache = self.root_cache.borrow_mut();
        if cache
            .as_ref()
            .is_none_or(|previous| previous.roots != distinct)
        {
            let rows = Arc::new(
                distinct
                    .iter()
                    .map(|path| LibraryEntry {
                        name: path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into(),
                        path: path.clone(),
                        kind: EntryKind::Directory,
                    })
                    .collect(),
            );
            *cache = Some(RootCache {
                roots: distinct,
                entries: rows,
            });
            self.dirty.set(true);
            self.invalidate();
        }
        cache
            .as_ref()
            .map(|cached| cached.entries.clone())
            .unwrap_or_default()
    }

    fn invalidate(&self) {
        *self.snapshot.borrow_mut() = None;
    }

    pub(super) fn queue(&mut self, path: PathBuf) {
        if self.queue.len() >= MAX_NODES
            || self.nodes.len() >= MAX_NODES && !self.nodes.contains_key(&path)
        {
            self.status = Some("folder cache limit reached · collapse a folder or refresh".into());
            return;
        }
        if self.nodes.get(&path).is_some_and(|node| node.queued) {
            return;
        }
        let Some(serial) = self.next_serial.checked_add(1) else {
            self.status = Some("folder request counter exhausted".into());
            return;
        };
        self.next_serial = serial;
        let node = self.nodes.entry(path.clone()).or_default();
        node.serial = serial;
        node.queued = true;
        self.queue.push_back(path);
    }

    pub(super) fn next(&mut self) -> Option<Request> {
        if self.in_flight.is_some() {
            return None;
        }
        while let Some(path) = self.queue.pop_front() {
            if self.expanded.contains(&path) {
                #[cfg(test)]
                {
                    self.requests_started += 1;
                }
                let serial = self.nodes.get(&path).map_or(0, |node| node.serial);
                let request = Request {
                    epoch: self.epoch,
                    serial,
                    path,
                };
                self.in_flight = Some(request.clone());
                return Some(request);
            }
            if let Some(node) = self.nodes.get_mut(&path) {
                node.queued = false;
            }
        }
        None
    }

    /// Closing a branch releases its descendants; unrelated branches retain their state.
    pub(super) fn close(&mut self, path: &Path) {
        self.expanded.retain(|key| !key.starts_with(path));
        self.nodes.retain(|key, _| !key.starts_with(path));
        self.queue.retain(|key| !key.starts_with(path));
        self.status = None;
        self.invalidate();
    }

    pub(super) fn open(&mut self, path: PathBuf, keep_others: bool) {
        if !keep_others {
            // Keep the ancestors of this item open and close other branches.
            // Explicit Cmd-disclosure retains siblings.
            let closing: Vec<_> = self
                .expanded
                .iter()
                .filter(|other| !path.starts_with(other) && !other.starts_with(&path))
                .cloned()
                .collect();
            for other in closing {
                self.close(&other);
            }
        }
        if self.expanded.len() >= MAX_NODES && !self.expanded.contains(&path) {
            self.status = Some("folder expansion limit reached · collapse a folder".into());
            return;
        }
        self.expanded.insert(path.clone());
        if self
            .nodes
            .get(&path)
            .is_none_or(|node| node.listing.is_none() && node.error.is_none())
        {
            self.queue(path);
        }
        self.invalidate();
    }

    pub(super) fn complete(
        &mut self,
        request: Request,
        result: Result<DirectoryListing, ScanError>,
    ) {
        self.in_flight = None;
        self.dirty.set(true);
        if request.epoch != self.epoch
            || !self.expanded.contains(&request.path)
            || self
                .nodes
                .get(&request.path)
                .is_none_or(|node| !node.queued || node.serial != request.serial)
        {
            return;
        }
        let mut node = self.nodes.remove(&request.path).unwrap_or_default();
        node.queued = false;
        match result {
            Ok(mut listing) => {
                self.retire_missing_branches(&request.path, &listing.entries);
                let (used_rows, used_bytes) =
                    self.nodes.values().fold((0, 0), |(rows, bytes), node| {
                        let count = node
                            .listing
                            .as_ref()
                            .map_or(0, |listing| listing.entries.len());
                        (rows + count, bytes + node.path_bytes)
                    });
                let available_bytes = MAX_PATH_BYTES.saturating_sub(used_bytes);
                let mut remaining_bytes = available_bytes;
                let mut remaining_rows = MAX_ENTRIES.saturating_sub(used_rows);
                let before = listing.entries.len();
                listing.entries.retain(|entry| {
                    let length = entry.path.as_os_str().as_encoded_bytes().len();
                    if remaining_rows == 0
                        || length > 16_384
                        || length > remaining_bytes
                        || entry.path.parent() != Some(request.path.as_path())
                    {
                        return false;
                    }
                    remaining_bytes -= length;
                    remaining_rows -= 1;
                    true
                });
                if listing.entries.len() != before {
                    listing.truncated = true;
                    // Rows discarded at the shared tree limit can otherwise keep
                    // a full scan buffer alive, including for an empty folder.
                    if listing.entries.len() <= listing.entries.capacity() / 2 {
                        listing.entries.shrink_to_fit();
                    }
                }
                if listing.truncated {
                    self.status =
                        Some("folder tree capped · use a smaller folder or indexed search".into());
                }
                node.error = None;
                let reload: Vec<_> = listing
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.kind == EntryKind::Directory && self.expanded.contains(&entry.path)
                    })
                    .map(|entry| entry.path.clone())
                    .collect();
                node.path_bytes = available_bytes - remaining_bytes;
                node.listing = Some(listing);
                self.nodes.insert(request.path, node);
                for child in reload {
                    if !self.nodes.contains_key(&child) {
                        self.queue(child);
                    }
                }
            }
            Err(error) => {
                self.nodes
                    .retain(|path, _| !path.starts_with(&request.path));
                self.expanded
                    .retain(|path| *path == request.path || !path.starts_with(&request.path));
                node.path_bytes = 0;
                node.listing = None;
                node.error = Some(error.user_message().into());
                self.nodes.insert(request.path, node);
            }
        }
        self.invalidate();
    }

    /// Reconcile only the immediate branches represented by cached descendants.
    /// The folder listing can be much larger than the bounded expansion set.
    fn retire_missing_branches(&mut self, parent: &Path, entries: &[LibraryEntry]) {
        fn branch_name<'a>(parent: &Path, path: &'a Path) -> Option<&'a std::ffi::OsStr> {
            path.strip_prefix(parent).ok()?.iter().next()
        }
        let mut missing: HashSet<_> = self
            .nodes
            .keys()
            .chain(&self.expanded)
            .filter_map(|path| branch_name(parent, path))
            .collect();
        if missing.is_empty() {
            return;
        }
        for entry in entries {
            if entry.kind == EntryKind::Directory
                && entry.path.parent() == Some(parent)
                && let Some(name) = entry.path.file_name()
            {
                missing.remove(name);
                if missing.is_empty() {
                    return;
                }
            }
        }
        // Release the borrows of the tree before retiring its missing branches.
        let removed: HashSet<_> = missing.into_iter().map(ToOwned::to_owned).collect();
        let keep =
            |path: &Path| branch_name(parent, path).is_none_or(|name| !removed.contains(name));
        self.nodes.retain(|path, _| keep(path));
        self.expanded.retain(|path| keep(path));
    }

    pub(in crate::editor::browser) fn visible(
        &self,
        base: Arc<Vec<LibraryEntry>>,
        query: &str,
        files: Files,
    ) -> Arc<Vec<LibraryEntry>> {
        let mut cache = self.snapshot.borrow_mut();
        if let Some(previous) = cache.as_ref()
            && Arc::ptr_eq(&previous.base, &base)
            && previous.query == query
            && previous.files == files
        {
            return previous.entries.clone();
        }
        if self.expanded.is_empty()
            || !base.iter().any(|entry| {
                entry.kind == EntryKind::Directory && self.expanded.contains(&entry.path)
            })
        {
            let entries = base.clone();
            *cache = Some(Snapshot {
                base,
                entries: entries.clone(),
                depths: HashMap::new(),
                query: query.into(),
                files,
            });
            return entries;
        }
        let mut projection = Projection {
            terms: query.split_whitespace().collect(),
            files,
            entries: Vec::new(),
            depths: HashMap::new(),
            seen: HashSet::new(),
        };
        for entry in base.iter() {
            self.append(entry, 0, &mut projection);
        }
        let entries = Arc::new(projection.entries);
        *cache = Some(Snapshot {
            base: base.clone(),
            entries: entries.clone(),
            depths: projection.depths,
            query: query.into(),
            files,
        });
        entries
    }

    fn append<'a>(&'a self, entry: &'a LibraryEntry, depth: usize, output: &mut Projection<'a>) {
        if depth > MAX_DEPTH || !output.seen.insert(entry.path.as_path()) {
            return;
        }
        if depth > 0 {
            output.depths.insert(entry.path.clone(), depth);
        }
        output.entries.push(entry.clone());
        if entry.kind == EntryKind::Directory
            && self.expanded.contains(&entry.path)
            && let Some(listing) = self
                .nodes
                .get(&entry.path)
                .and_then(|node| node.listing.as_ref())
        {
            for child in &listing.entries {
                if child.kind != EntryKind::Directory
                    && match output.files {
                        Files::All => false,
                        Files::Projects => child.kind != EntryKind::Project,
                        Files::Samples => child.kind != EntryKind::WaveAudio,
                    }
                {
                    continue;
                }
                if !output.terms.is_empty() {
                    let path = child.path.to_string_lossy().to_lowercase();
                    if !output.terms.iter().all(|term| path.contains(term)) {
                        continue;
                    }
                }
                self.append(child, depth + 1, output);
            }
        }
    }

    pub(in crate::editor::browser) fn depth(&self, path: &Path) -> usize {
        self.snapshot
            .borrow()
            .as_ref()
            .and_then(|snapshot| snapshot.depths.get(path))
            .copied()
            .unwrap_or(0)
    }

    pub(in crate::editor::browser) fn disclosure(&self, path: &Path) -> Disclosure {
        match self.nodes.get(path) {
            Some(node) if node.queued => Disclosure::Loading,
            Some(node) if node.error.is_some() => Disclosure::Error,
            _ if self.expanded.contains(path) => Disclosure::Expanded,
            _ => Disclosure::Collapsed,
        }
    }

    /// List an already loaded folder again, keeping its rows until the result arrives.
    pub(super) fn reload(&mut self, path: &Path) {
        if self
            .nodes
            .get(path)
            .is_some_and(|node| node.listing.is_some() || node.error.is_some())
        {
            self.queue(path.to_owned());
        }
    }

    /// Why a settled folder cannot show a requested child. A loading or capped
    /// listing gives no answer: the child may still exist.
    pub(in crate::editor::browser) fn missing_child_reason(&self, path: &Path) -> Option<String> {
        let node = self.nodes.get(path).filter(|node| !node.queued)?;
        if let Some(error) = &node.error {
            return Some(error.clone());
        }
        node.listing
            .as_ref()
            .filter(|listing| !listing.truncated)
            .map(|_| "sample not found · it may be moved, deleted or in trash".into())
    }

    pub(in crate::editor::browser) fn error(&self, path: &Path) -> Option<&str> {
        self.nodes.get(path).and_then(|node| node.error.as_deref())
    }

    pub(super) fn refresh(&mut self) {
        // The rendered snapshot may be filtered or contain only indexed files.
        // Refresh the already-bounded expansion set, retaining cached rows until
        // each replacement arrives. Parents run first so removed branches retire
        // their queued descendants before those descendants can start.
        let mut expanded: Vec<_> = self.expanded.iter().cloned().collect();
        expanded.sort_by(|left, right| {
            left.components()
                .count()
                .cmp(&right.components().count())
                .then_with(|| left.cmp(right))
        });
        self.source_changed();
        self.status = None;
        for path in expanded {
            self.queue(path);
        }
    }
}

/// Outermost-to-innermost ancestor directories from `ancestor` down to
/// `target`'s parent, used to expand collapsed branches toward a target file.
pub(super) fn ancestor_chain(ancestor: &Path, target: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut current = target.parent();
    while let Some(dir) = current {
        if !dir.starts_with(ancestor) {
            break;
        }
        chain.push(dir.to_path_buf());
        if dir == ancestor {
            break;
        }
        current = dir.parent();
    }
    chain.reverse();
    chain
}

/// Collision-free element identity from native path bytes; display labels remain names only.
pub(in crate::editor::browser) fn row_id(path: &Path) -> String {
    const PREFIX: &str = "browser-path-";
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut id = String::with_capacity(PREFIX.len() + 2 * bytes.len());
    id.push_str(PREFIX);
    for &byte in bytes {
        id.push(char::from(HEX[usize::from(byte >> 4)]));
        id.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    id
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;
    fn entry(path: impl Into<PathBuf>, kind: EntryKind) -> LibraryEntry {
        let path = path.into();
        LibraryEntry {
            name: path.file_name().unwrap().to_string_lossy().into(),
            path,
            kind,
        }
    }
    fn listing(path: &Path, entries: Vec<LibraryEntry>) -> DirectoryListing {
        DirectoryListing {
            directory: path.into(),
            enumerated_entries: entries.len(),
            entries,
            truncated: false,
        }
    }

    #[test]
    fn a_rejected_folder_row_leaves_room_for_a_shorter_sample() {
        let mut tree = Tree::default();
        // 4,100 ordinary paths occupy all but 32 bytes of the 4 MiB tree.
        // Each supplied listing fits the folder scanner's 2,048-entry limit.
        for (bank, count, width) in [
            ("left", 2_048, 1_023),
            ("right", 2_048, 1_023),
            ("other", 4, 1_016),
        ] {
            let mut folder = PathBuf::from("/kits").join(bank);
            for _ in 0..4 {
                folder.push("a".repeat(200));
            }
            let pad = "s"
                .repeat(width - folder.as_os_str().as_encoded_bytes().len() - 1 - "0000.wav".len());
            let rows = (0..count)
                .map(|i| {
                    entry(
                        folder.join(format!("{pad}{i:04}.wav")),
                        EntryKind::WaveAudio,
                    )
                })
                .collect();
            tree.open(folder.clone(), true);
            let request = tree.next().unwrap();
            tree.complete(request, Ok(listing(&folder, rows)));
            assert!(!tree.nodes[&folder].listing.as_ref().unwrap().truncated);
        }
        let folder = PathBuf::from("/chosen");
        let short = folder.join("a.wav");
        let exact = folder.join("1234567.wav");
        assert_eq!(
            short.as_os_str().as_encoded_bytes().len() + exact.as_os_str().as_encoded_bytes().len(),
            32
        );
        tree.open(folder.clone(), true);
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(
                &folder,
                vec![
                    entry("/other/foreign.wav", EntryKind::WaveAudio),
                    entry(folder.join("long".repeat(30)), EntryKind::Directory),
                    entry(&short, EntryKind::WaveAudio),
                    entry(&exact, EntryKind::WaveAudio),
                    entry(folder.join("z.wav"), EntryKind::WaveAudio),
                ],
            )),
        );
        let base = Arc::new(vec![entry(&folder, EntryKind::Directory)]);
        let visible = tree.visible(base, "", Files::Samples);
        assert_eq!(
            visible
                .iter()
                .map(|row| row.path.as_path())
                .collect::<Vec<_>>(),
            [folder.as_path(), short.as_path(), exact.as_path()]
        );
        assert!(tree.nodes[&folder].listing.as_ref().unwrap().truncated);

        // A refresh replaces the previous charge; an error releases it entirely.
        tree.queue(folder.clone());
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(&folder, vec![entry(&exact, EntryKind::WaveAudio)])),
        );
        assert_eq!(
            tree.nodes[&folder].listing.as_ref().unwrap().entries.len(),
            1
        );
        tree.queue(folder.clone());
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Err(ScanError::ReadDirectory {
                path: folder.clone(),
                source: std::io::ErrorKind::NotFound.into(),
            }),
        );
        let peer = PathBuf::from("/peer");
        let sample = peer.join("s".repeat(26));
        assert_eq!(sample.as_os_str().as_encoded_bytes().len(), 32);
        tree.open(peer.clone(), true);
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(&peer, vec![entry(&sample, EntryKind::WaveAudio)])),
        );
        assert_eq!(
            tree.nodes[&peer].listing.as_ref().unwrap().entries[0].path,
            sample
        );
    }

    #[test]
    fn history_waits_only_for_visible_current_directory_requests() {
        let mut tree = Tree::default();
        let first = PathBuf::from("/kits/first");
        let later = PathBuf::from("/kits/later");
        let first_row = [entry(&first, EntryKind::Directory)];
        let later_row = [entry(&later, EntryKind::Directory)];
        tree.open(first.clone(), true);
        let obsolete = tree.next().unwrap();
        tree.open(later.clone(), true);
        assert!(tree.history_loading_for(&first_row));
        assert!(tree.history_loading_for(&later_row));
        assert!(!tree.history_loading_for(&[entry(&later, EntryKind::WaveAudio)]));

        tree.source_changed();
        assert!(tree.history_loading_for(&[]));
        tree.dirty.set(false);
        assert!(!tree.history_loading_for(&first_row));
        tree.queue(later.clone());
        assert!(!tree.history_loading_for(&first_row));
        assert!(tree.history_loading_for(&later_row));
        tree.complete(obsolete, Ok(listing(&first, Vec::new())));
        tree.dirty.set(false);
        let current = tree.next().unwrap();
        assert_eq!(current.path, later);
        assert!(tree.history_loading_for(&later_row));
        tree.close(&later);
        assert!(!tree.history_loading_for(&later_row));
    }

    #[test]
    fn late_collapse_reopen_and_source_results_cannot_replace_new_request() {
        let root = PathBuf::from("/tree");
        let mut tree = Tree::default();
        let base = tree.roots(vec![root.clone()]);
        assert_eq!(
            tree.requests_started, 0,
            "collapsed roots require no enumeration"
        );
        tree.open(root.clone(), false);
        let old = tree.next().unwrap();
        tree.close(&root);
        tree.open(root.clone(), false);
        assert!(
            tree.next().is_none(),
            "one worker even across collapse/reopen"
        );
        tree.complete(
            old,
            Ok(listing(
                &root,
                vec![entry(root.join("old.wav"), EntryKind::WaveAudio)],
            )),
        );
        assert_eq!(tree.visible(base.clone(), "", Files::All).len(), 1);
        let current = tree.next().unwrap();
        tree.complete(
            current,
            Ok(listing(
                &root,
                vec![entry(root.join("new.wav"), EntryKind::WaveAudio)],
            )),
        );
        assert_eq!(
            tree.visible(base.clone(), "", Files::All)[1].name,
            "new.wav"
        );
        tree.refresh();
        let old_source = tree.next().unwrap();
        tree.source_changed();
        tree.complete(
            old_source,
            Ok(listing(
                &root,
                vec![entry(root.join("stale.wav"), EntryKind::WaveAudio)],
            )),
        );
        assert_eq!(tree.visible(base, "", Files::All)[1].name, "new.wav");
    }

    #[cfg(unix)]
    #[test]
    fn refresh_prunes_only_descendants_of_missing_native_directory_names() {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        let root = PathBuf::from("/kits");
        let keep = root.join(OsString::from_vec(b"bank-\xff".to_vec()));
        let retire = root.join(OsString::from_vec(b"bank-\xfe".to_vec()));
        assert_eq!(keep.to_string_lossy(), retire.to_string_lossy());
        let sibling = PathBuf::from("/other");
        let mut tree = Tree::default();
        for (path, rows) in [
            (
                &root,
                vec![
                    entry(&keep, EntryKind::Directory),
                    entry(&retire, EntryKind::Directory),
                ],
            ),
            (
                &keep,
                vec![entry(keep.join("nested"), EntryKind::Directory)],
            ),
            (
                &retire,
                vec![entry(retire.join("nested"), EntryKind::Directory)],
            ),
            (&keep.join("nested"), vec![]),
            (&retire.join("nested"), vec![]),
            (&sibling, vec![]),
        ] {
            tree.open(path.clone(), true);
            let request = tree.next().unwrap();
            tree.complete(request, Ok(listing(path, rows)));
        }
        tree.refresh();
        let request = tree.next().unwrap();
        assert_eq!(request.path, root);
        tree.complete(
            request,
            Ok(listing(
                &root,
                vec![
                    entry(&keep, EntryKind::Directory),
                    entry(&retire, EntryKind::WaveAudio),
                    entry(
                        sibling.join(retire.file_name().unwrap()),
                        EntryKind::Directory,
                    ),
                ],
            )),
        );
        for path in [&keep, &keep.join("nested"), &sibling] {
            assert!(tree.nodes.contains_key(path) && tree.expanded.contains(path));
        }
        for path in [&retire, &retire.join("nested")] {
            assert!(!tree.nodes.contains_key(path) && !tree.expanded.contains(path));
        }
    }

    #[test]
    fn siblings_filter_refresh_error_and_same_names_keep_native_identity() {
        let root = PathBuf::from("/tree");
        let left = root.join("left");
        let right = root.join("right");
        let mut tree = Tree::default();
        let base = Arc::new(vec![
            entry(left.clone(), EntryKind::Directory),
            entry(right.clone(), EntryKind::Directory),
        ]);
        tree.open(left.clone(), false);
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(
                &left,
                vec![entry(left.join("kick.wav"), EntryKind::WaveAudio)],
            )),
        );
        tree.open(right.clone(), true);
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(
                &right,
                vec![entry(right.join("kick.wav"), EntryKind::WaveAudio)],
            )),
        );
        let rows = tree.visible(base.clone(), "", Files::All);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[1].name, rows[3].name);
        assert_ne!(row_id(&rows[1].path), row_id(&rows[3].path));
        assert!(Arc::ptr_eq(
            &rows,
            &tree.visible(base.clone(), "", Files::All)
        ));
        for query in ["left kick", "kick\u{2003}left"] {
            let filtered = tree.visible(base.clone(), query, Files::All);
            assert_eq!(filtered.len(), 3);
            assert_eq!(filtered[1].path, left.join("kick.wav"));
        }
        assert_eq!(tree.visible(base.clone(), " \t", Files::All), rows);
        assert_eq!(
            tree.visible(base.clone(), "", Files::Projects).len(),
            2,
            "Projects excludes WAV children"
        );
        tree.visible(base.clone(), "", Files::All);
        tree.refresh();
        assert_eq!(
            tree.visible(base.clone(), "", Files::All).len(),
            4,
            "refresh retains existing rows while work is real"
        );
        let request = tree.next().unwrap();
        let failed = request.path.clone();
        tree.complete(
            request,
            Err(ScanError::ReadDirectory {
                path: failed.clone(),
                source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            }),
        );
        let rows = tree.visible(base, "", Files::All);
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|row| row.kind == EntryKind::Directory || !row.path.starts_with(&failed))
        );
        assert_eq!(tree.error(&failed), Some("folder access denied"));
        assert_eq!(tree.disclosure(&failed), Disclosure::Error);
    }

    #[test]
    fn child_cache_budget_and_nonchild_refusal_are_explicit() {
        let mut tree = Tree::default();
        let mut roots = Vec::new();
        for i in 0..6 {
            let root = PathBuf::from(format!("/root{i}"));
            roots.push(root.clone());
            tree.open(root.clone(), true);
            let request = tree.next().unwrap();
            let mut entries: Vec<_> = (0..2048)
                .map(|j| entry(root.join(format!("{j}.wav")), EntryKind::WaveAudio))
                .collect();
            entries[0] = entry("/escape.wav", EntryKind::WaveAudio);
            tree.complete(request, Ok(listing(&root, entries)));
        }
        assert!(
            tree.nodes
                .values()
                .filter_map(|node| node.listing.as_ref())
                .map(|listing| listing.entries.len())
                .sum::<usize>()
                <= MAX_ENTRIES
        );
        for (root, expected) in [(0, 2047), (4, 4), (5, 0)] {
            let folder = tree.nodes[&roots[root]].listing.as_ref().unwrap();
            assert_eq!(folder.entries.len(), expected);
            assert!(
                folder.entries.capacity() <= expected * 2,
                "{expected} visible entries retained {} slots",
                folder.entries.capacity()
            );
        }
        let base = tree.roots(roots);
        let rows = tree.visible(base, "", Files::All);
        assert!(rows.iter().all(|row| row.path != Path::new("/escape.wav")));
        assert!(tree.status.is_some());
        let before = tree.nodes.len();
        tree.close(Path::new("/root0"));
        assert!(tree.nodes.len() < before);
        let empty = PathBuf::from("/root5");
        tree.queue(empty.clone());
        let next = tree.next().unwrap();
        tree.complete(
            next,
            Ok(listing(
                &empty,
                vec![entry(empty.join("restored.wav"), EntryKind::WaveAudio)],
            )),
        );
        assert_eq!(
            tree.nodes[&empty].listing.as_ref().unwrap().entries[0].name,
            "restored.wav"
        );
    }

    #[test]
    fn source_file_kind_filters_apply_to_inline_children_and_flat_snapshots_are_shared() {
        let root = PathBuf::from("/tree");
        let mut tree = Tree::default();
        let base = tree.roots(vec![root.clone()]);
        assert!(Arc::ptr_eq(
            &base,
            &tree.visible(base.clone(), "", Files::Samples)
        ));
        tree.open(root.clone(), false);
        let request = tree.next().unwrap();
        tree.complete(
            request,
            Ok(listing(
                &root,
                vec![
                    entry(root.join("kick.wav"), EntryKind::WaveAudio),
                    entry(root.join("song.hex"), EntryKind::Project),
                    entry(
                        root.join("bass.hex-device-preset.json"),
                        EntryKind::DevicePreset,
                    ),
                    entry(root.join("nested"), EntryKind::Directory),
                ],
            )),
        );
        let samples = tree.visible(base.clone(), "", Files::Samples);
        assert_eq!(samples.len(), 3);
        assert!(!samples.iter().any(|entry| entry.kind == EntryKind::Project));
        let projects = tree.visible(base.clone(), "", Files::Projects);
        assert_eq!(projects.len(), 3);
        assert!(
            !projects
                .iter()
                .any(|entry| entry.kind == EntryKind::WaveAudio)
        );
        assert_eq!(tree.visible(base, "", Files::All).len(), 5);
    }

    #[test]
    fn exhausted_request_identity_refuses_work_without_a_false_loading_state() {
        let root = PathBuf::from("/tree");
        let mut tree = Tree {
            next_serial: u64::MAX,
            ..Tree::default()
        };
        tree.open(root.clone(), false);
        assert!(tree.next().is_none());
        assert_eq!(tree.requests_started, 0);
        assert_ne!(tree.disclosure(&root), Disclosure::Loading);
        assert!(tree.status.as_ref().unwrap().contains("counter exhausted"));
    }

    #[cfg(unix)]
    #[test]
    fn native_non_utf8_paths_cannot_alias_element_identity() {
        use std::os::unix::ffi::OsStringExt;
        let first = PathBuf::from(std::ffi::OsString::from_vec(b"/root/\xff.wav".to_vec()));
        let second = PathBuf::from(std::ffi::OsString::from_vec(b"/root/\xfe.wav".to_vec()));
        assert_eq!(first.to_string_lossy(), second.to_string_lossy());
        assert_ne!(row_id(&first), row_id(&second));
    }

    #[test]
    fn ancestor_chain_orders_outermost_to_innermost_and_opening_closes_unrelated_branches() {
        let drums = PathBuf::from("/drums");
        let kicks = drums.join("kicks");
        let vintage = kicks.join("vintage");
        let snares = drums.join("snares");
        let kick = vintage.join("kick1.wav");
        assert_eq!(
            ancestor_chain(&kicks, &kick),
            vec![kicks.clone(), vintage.clone()]
        );
        assert_eq!(
            ancestor_chain(&drums, &kick),
            vec![drums.clone(), kicks.clone(), vintage.clone()]
        );
        assert_eq!(
            ancestor_chain(&kicks, &kicks.join("direct.wav")),
            vec![kicks.clone()]
        );
        assert!(ancestor_chain(&snares, &kick).is_empty());
        assert!(ancestor_chain(&kicks, &kicks).is_empty());

        let mut tree = Tree::default();
        let base = Arc::new(vec![
            entry(&kicks, EntryKind::Directory),
            entry(&snares, EntryKind::Directory),
        ]);
        tree.open(snares.clone(), false);
        let req = tree.next().unwrap();
        tree.complete(
            req,
            Ok(listing(
                &snares,
                vec![entry(snares.join("snare1.wav"), EntryKind::WaveAudio)],
            )),
        );
        assert!(tree.expanded.contains(&snares));

        for dir in ancestor_chain(&kicks, &kick) {
            tree.open(dir, false);
        }
        assert!(
            !tree.expanded.contains(&snares),
            "expanding a new random branch collapses unrelated sibling branches"
        );
        assert!(tree.expanded.contains(&kicks));
        assert!(tree.expanded.contains(&vintage));

        let req_kicks = tree.next().unwrap();
        assert_eq!(req_kicks.path, kicks);
        tree.complete(
            req_kicks,
            Ok(listing(&kicks, vec![entry(&vintage, EntryKind::Directory)])),
        );
        let req_vintage = tree.next().unwrap();
        assert_eq!(req_vintage.path, vintage);
        tree.complete(
            req_vintage,
            Ok(listing(&vintage, vec![entry(&kick, EntryKind::WaveAudio)])),
        );
        let rows = tree.visible(base, "", Files::All);
        assert_eq!(
            rows.iter()
                .map(|row| row.path.as_path())
                .collect::<Vec<_>>(),
            [
                kicks.as_path(),
                vintage.as_path(),
                kick.as_path(),
                snares.as_path(),
            ]
        );
    }
}
