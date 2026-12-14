//! Bounded recursive directory scanner with TCC exclusion, symlink protection, and incremental reuse.
use super::{
    CatalogScan, Fingerprint, MAX_CATALOG_BYTES, MAX_DIRECTORIES, MAX_PATH_BYTES, MAX_SAMPLES,
    MAX_SCAN_DEPTH, MAX_SCAN_DIAGNOSTICS, MAX_SCAN_ENTRIES, SampleRecord, ScanControl, directory,
};
use crate::{EntryKind, LibraryEntry, display_name, is_hidden, is_wav, sort_entries};
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::atomic::Ordering as AtomicOrdering,
};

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
    let roots_to_scan = &roots[..roots.len().min(MAX_DIRECTORIES)];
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
            truncated: roots.len() > MAX_DIRECTORIES,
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
        result.catalog.item_tags = previous.item_tags.clone();
        result.catalog.tag_counts = previous.tag_counts.clone();
        result.catalog.tag_taxonomy = previous.tag_taxonomy.clone();
        result.catalog.taxonomy_children = previous.taxonomy_children.clone();
        result.catalog.collections = previous.collections.clone();
    }
    sort_entries(&mut result.catalog.entries, true);
    result.catalog.rebuild_search_index();
    result
}

pub(super) struct Walk<'a> {
    pub(super) control: ScanControl<'a>,
    pub(super) home_media: Option<[PathBuf; 2]>,
    pub(super) selected_roots: Option<BTreeSet<PathBuf>>,
    pub(super) deferred_roots: VecDeque<DeferredRoot>,
    pub(super) visited: BTreeSet<PathBuf>,
    pub(super) inspected: usize,
    pub(super) path_bytes: usize,
    pub(super) result: CatalogScan,
}

pub(super) enum VisitSource<'a> {
    Root,
    Child(&'a directory::Entry, &'a directory::Entries),
    Deferred(PathBuf, directory::Directory),
}

pub(super) struct DeferredRoot {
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
            if bucket.len() < MAX_SCAN_DIAGNOSTICS
                && !bucket.iter().any(|existing| existing == path)
            {
                bucket.push(path.to_path_buf());
            }
            return;
        }
        if self.result.errors.len() < MAX_SCAN_DIAGNOSTICS {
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

    pub(super) fn visit_deferred_roots(&mut self) {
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

    pub(super) fn visit(&mut self, directory: &Path, depth: usize, source: VisitSource<'_>) {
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
            // Bound open handles for wide trees. Remaining selected folders
            // will be visited directly by the outer root loop.
            if self.deferred_roots.len() >= MAX_SCAN_DEPTH {
                return;
            }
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

    pub(super) fn add_sample(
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
