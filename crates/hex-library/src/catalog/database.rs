//! Versioned, bounded, native-path derived cache, atomically replaced on success.
//!
//! Version 5 (`hexsmp5`) extends version 4 (`hexsmp4`, which added the bounded
//! hierarchical tag taxonomy on top of `hexsmp3`'s [`AudioHeaderMetadata`],
//! path tags, and named collections) with non-path browser item tags (for
//! native devices and VST3/CLAP plug-ins).
//! Version 1 (`hexsmp1`), version 2 (`hexsmp2`), version 3 (`hexsmp3`), and
//! version 4 (`hexsmp4`) caches migrate cleanly on load; saves emit `hexsmp5`
//! when non-path item tags are present, `hexsmp4` when only a tag taxonomy is
//! present, and `hexsmp3` when both are empty. Newer or malformed formats are
//! strictly refused without clobbering disk bytes;
//! [`SampleCatalog::preserve_corrupt`] moves refused bytes aside for diagnosis.
use super::{
    AudioCodec, AudioHeaderMetadata, Fingerprint, MAX_CATALOG_BYTES, MAX_COLLECTIONS,
    MAX_ITEM_KEY_BYTES, MAX_PATH_BYTES, MAX_SAMPLES, MAX_TAG_BYTES, MAX_TAGGED_ITEMS,
    MAX_TAGS_PER_SAMPLE, SampleCatalog, SampleRecord, normalize_label, validate_item_key,
};
use crate::{EntryKind, LibraryEntry, is_wav, sort_entries};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

mod codec;
use codec::{
    BufferedSink, CatalogSink, CompareSink, CountingSink, encode_path, read_item_key, read_label,
    read_path, read_record, read_u16, read_u32, write_item_key, write_label, write_path,
    write_record,
};

#[cfg(unix)]
const PLATFORM: u8 = b'u';
#[cfg(windows)]
const PLATFORM: u8 = b'w';
#[cfg(not(any(unix, windows)))]
const PLATFORM: u8 = b't';
const MAGIC_V1: [u8; 8] = *b"hexsmp1\0";
const MAGIC_V2: [u8; 8] = *b"hexsmp2\0";
const MAGIC_V3: [u8; 8] = *b"hexsmp3\0";
const MAGIC_V4: [u8; 8] = *b"hexsmp4\0";
const MAGIC_V5: [u8; 8] = *b"hexsmp5\0";
const NO_RECORD: u8 = 0;
const RECORD_UNREADABLE: u8 = 1;
const RECORD_FINGERPRINTED: u8 = 2;
const RECORD_FINGERPRINTED_WITH_AUDIO: u8 = 3;
const TEMPORARY_ATTEMPTS: usize = 32;

type TaggedPath<'a> = (Cow<'a, [u8]>, &'a Path, &'a BTreeSet<String>);

fn magic(base: [u8; 8]) -> [u8; 8] {
    let mut magic = base;
    magic[7] = PLATFORM;
    magic
}
static NEXT: AtomicU64 = AtomicU64::new(0);
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid sample database; refresh to rebuild",
    )
}

fn open_regular_no_follow(path: &Path) -> io::Result<File> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|errno| {
            if errno == rustix::io::Errno::LOOP {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "sample database path must not be a symlink",
                )
            } else {
                io::Error::from(errno)
            }
        })?;
        let file = File::from(fd);
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "sample database path is a directory",
            ));
        }
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database path must be a regular file",
            ));
        }
        Ok(file)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let meta = fs::symlink_metadata(path)?;
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::IsADirectory,
                "sample database path is a directory",
            ));
        }
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database path must not be a symlink",
            ));
        }
        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database path must be a regular file",
            ));
        }
        let file = File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database path must be a regular file",
            ));
        }
        Ok(file)
    }
}

fn reject_symlink_destination(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sample database path must not be a symlink",
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn open_parent_dir_no_follow(parent: &Path) -> io::Result<File> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|errno| {
            if errno == rustix::io::Errno::LOOP
                || (errno == rustix::io::Errno::NOTDIR
                    && fs::symlink_metadata(parent).is_ok_and(|meta| meta.file_type().is_symlink()))
            {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "sample database parent directory must not be a symlink",
                )
            } else {
                io::Error::from(errno)
            }
        })?;
        Ok(File::from(fd))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let meta = fs::symlink_metadata(parent)?;
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sample database parent directory must not be a symlink",
            ));
        }
        if !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "sample database parent path is not a directory",
            ));
        }
        File::open(parent)
    }
}

impl SampleCatalog {
    pub fn load(path: &Path) -> io::Result<Self> {
        let file = match open_regular_no_follow(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() > MAX_CATALOG_BYTES as u64 {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        file.take(MAX_CATALOG_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err(invalid());
        }
        let mut reader = bytes.as_slice();
        let mut found = [0; 8];
        reader.read_exact(&mut found)?;
        let version = if found == magic(MAGIC_V5) {
            5
        } else if found == magic(MAGIC_V4) {
            4
        } else if found == magic(MAGIC_V3) {
            3
        } else if found == magic(MAGIC_V2) {
            2
        } else if found == magic(MAGIC_V1) {
            1
        } else {
            return Err(invalid());
        };
        let count = read_u32(&mut reader)? as usize;
        if count > MAX_SAMPLES {
            return Err(invalid());
        }
        let mut entries = Vec::with_capacity(bounded_entry_capacity(count, reader.len(), version));
        let mut records = HashMap::new();
        let mut seen = BTreeSet::new();
        for _ in 0..count {
            let path = read_path(&mut reader)?;
            if !path.is_absolute() || !is_wav(path.extension()) || !seen.insert(path.clone()) {
                return Err(invalid());
            }
            let name = path
                .file_name()
                .ok_or_else(invalid)?
                .to_string_lossy()
                .into_owned();
            if version >= 2
                && let Some(record) = read_record(&mut reader, version)?
            {
                records.insert(path.clone(), record);
            }
            entries.push(LibraryEntry {
                name,
                path,
                kind: EntryKind::WaveAudio,
            });
        }
        let mut tags: HashMap<PathBuf, BTreeSet<String>> = HashMap::new();
        let mut item_tags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut tag_taxonomy: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut collections: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
        if version >= 3 {
            let tag_paths = read_u32(&mut reader)? as usize;
            if tag_paths > MAX_SAMPLES {
                return Err(invalid());
            }
            for _ in 0..tag_paths {
                let path = read_path(&mut reader)?;
                if !path.is_absolute() || tags.contains_key(&path) {
                    return Err(invalid());
                }
                let tag_count = usize::from(read_u16(&mut reader)?);
                if tag_count == 0 || tag_count > MAX_TAGS_PER_SAMPLE {
                    return Err(invalid());
                }
                let mut set = BTreeSet::new();
                for _ in 0..tag_count {
                    let label = read_label(&mut reader)?;
                    if !set.insert(label) {
                        return Err(invalid());
                    }
                }
                tags.insert(path, set);
            }
            let collection_count = read_u32(&mut reader)? as usize;
            if collection_count > MAX_COLLECTIONS {
                return Err(invalid());
            }
            for _ in 0..collection_count {
                let name = read_label(&mut reader)?;
                if collections.contains_key(&name) {
                    return Err(invalid());
                }
                let member_count = read_u32(&mut reader)? as usize;
                if member_count > MAX_SAMPLES {
                    return Err(invalid());
                }
                let mut members = BTreeSet::new();
                for _ in 0..member_count {
                    let path = read_path(&mut reader)?;
                    if !path.is_absolute() || !members.insert(path) {
                        return Err(invalid());
                    }
                }
                collections.insert(name, members);
            }
        }
        if version >= 4 {
            let taxonomy_count = read_u32(&mut reader)? as usize;
            if taxonomy_count > crate::boundary::MAX_TAXONOMY_TAGS {
                return Err(invalid());
            }
            for _ in 0..taxonomy_count {
                let name = read_label(&mut reader)?;
                if tag_taxonomy.contains_key(&name) {
                    return Err(invalid());
                }
                let mut has_parent = [0u8; 1];
                reader.read_exact(&mut has_parent)?;
                let parent = match has_parent[0] {
                    0 => None,
                    1 => Some(read_label(&mut reader)?),
                    _ => return Err(invalid()),
                };
                tag_taxonomy.insert(name, parent);
            }
            validate_taxonomy_map(&tag_taxonomy).map_err(|_| invalid())?;
        }
        if version >= 5 {
            let item_count = read_u32(&mut reader)? as usize;
            if item_count > MAX_TAGGED_ITEMS {
                return Err(invalid());
            }
            for _ in 0..item_count {
                let key = read_item_key(&mut reader)?;
                if item_tags.contains_key(&key) {
                    return Err(invalid());
                }
                let tag_count = usize::from(read_u16(&mut reader)?);
                if tag_count == 0 || tag_count > MAX_TAGS_PER_SAMPLE {
                    return Err(invalid());
                }
                let mut set = BTreeSet::new();
                for _ in 0..tag_count {
                    let label = read_label(&mut reader)?;
                    if !set.insert(label) {
                        return Err(invalid());
                    }
                }
                item_tags.insert(key, set);
            }
        }
        if !reader.is_empty() {
            return Err(invalid());
        }
        // Name queries traverse entries in either direction without sorting.
        sort_entries(&mut entries, true);
        let mut catalog = Self {
            entries,
            folded_paths: Vec::new(),
            records,
            tags,
            item_tags,
            tag_counts: HashMap::new(),
            tag_taxonomy,
            taxonomy_children: BTreeMap::new(),
            collections,
        };
        catalog.rebuild_search_index();
        catalog.rebuild_tag_indexes();
        Ok(catalog)
    }

    /// This is a disposable index, never a project or user preferences file.
    /// A failed write leaves the previous complete cache intact.
    ///
    /// Returns `Ok(false)` without writing, syncing or touching the file's
    /// modification time when `path` already holds exactly these encoded bytes,
    /// so periodic rescans of an unchanged library cost no durable writes.
    /// Comparison streams against a fixed-size stack buffer without allocating
    /// full-catalog encode/read buffers in memory.
    pub fn save(&self, path: &Path) -> io::Result<bool> {
        if self.entries.len() > MAX_SAMPLES
            || self.tags.len() > MAX_SAMPLES
            || self.item_tags.len() > MAX_TAGGED_ITEMS
            || self.collections.len() > MAX_COLLECTIONS
        {
            return Err(invalid());
        }
        // Write user tags in deterministic path order so identical state produces identical bytes.
        let mut sorted_tags: Vec<_> = self
            .tags
            .iter()
            .filter(|(_, set)| !set.is_empty())
            .map(|(path, set)| (encode_path(path), path.as_path(), set))
            .collect();
        sorted_tags.sort_by(|a, b| a.0.cmp(&b.0));

        match open_regular_no_follow(path) {
            Ok(file) => {
                if let Ok(metadata) = file.metadata()
                    && metadata.is_file()
                    && metadata.len() <= MAX_CATALOG_BYTES as u64
                {
                    let mut compare = CompareSink::new(file, metadata.len());
                    self.encode_catalog(&sorted_tags, &mut compare)?;
                    if compare.is_exact_match() {
                        return Ok(false);
                    }
                } else {
                    let mut validator = CountingSink::default();
                    self.encode_catalog(&sorted_tags, &mut validator)?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut validator = CountingSink::default();
                self.encode_catalog(&sorted_tags, &mut validator)?;
            }
            Err(error) => return Err(error),
        }

        let name = path.file_name().ok_or_else(invalid)?;
        let parent = normalized_parent(path);
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        let parent_dir = open_parent_dir_no_follow(parent)?;
        let (temporary, file) = create_temporary(parent, name, &NEXT)?;
        let result = (|| {
            let mut sink = BufferedSink::new(file);
            self.encode_catalog(&sorted_tags, &mut sink)?;
            let file = sink.into_inner()?;
            file.sync_all()?;
            drop(file);
            reject_symlink_destination(path)?;
            fs::rename(&temporary, path)?;
            #[cfg(unix)]
            parent_dir.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result.map(|()| true)
    }

    fn encode_catalog<S: CatalogSink>(
        &self,
        sorted_tags: &[TaggedPath<'_>],
        sink: &mut S,
    ) -> io::Result<()> {
        let has_item_tags = self.item_tags.values().any(|set| !set.is_empty());
        let has_taxonomy = !self.tag_taxonomy.is_empty();
        if has_item_tags || has_taxonomy {
            validate_taxonomy_map(&self.tag_taxonomy).map_err(|_| invalid())?;
        }
        if has_item_tags {
            sink.write_bytes(&magic(MAGIC_V5))?;
        } else if has_taxonomy {
            sink.write_bytes(&magic(MAGIC_V4))?;
        } else {
            sink.write_bytes(&magic(MAGIC_V3))?;
        }
        sink.write_bytes(&(self.entries.len() as u32).to_le_bytes())?;
        for entry in &self.entries {
            write_path(sink, &entry.path)?;
            write_record(sink, self.records.get(&entry.path))?;
        }
        sink.write_bytes(&(sorted_tags.len() as u32).to_le_bytes())?;
        for (raw_path, path, set) in sorted_tags {
            if !path.is_absolute()
                || raw_path.is_empty()
                || raw_path.len() > MAX_PATH_BYTES
                || set.len() > MAX_TAGS_PER_SAMPLE
            {
                return Err(invalid());
            }
            sink.write_bytes(&(raw_path.len() as u32).to_le_bytes())?;
            sink.write_bytes(raw_path)?;
            sink.write_bytes(&(set.len() as u16).to_le_bytes())?;
            for tag in *set {
                write_label(sink, tag)?;
            }
        }
        // Write user collections (BTreeMap + BTreeSet are already deterministically sorted).
        sink.write_bytes(&(self.collections.len() as u32).to_le_bytes())?;
        for (name, members) in &self.collections {
            if members.len() > MAX_SAMPLES {
                return Err(invalid());
            }
            write_label(sink, name)?;
            sink.write_bytes(&(members.len() as u32).to_le_bytes())?;
            for member in members {
                write_path(sink, member)?;
            }
        }
        if has_item_tags || has_taxonomy {
            sink.write_bytes(&(self.tag_taxonomy.len() as u32).to_le_bytes())?;
            for (name, parent) in &self.tag_taxonomy {
                write_label(sink, name)?;
                match parent {
                    None => sink.write_bytes(&[0])?,
                    Some(parent_name) => {
                        sink.write_bytes(&[1])?;
                        write_label(sink, parent_name)?;
                    }
                }
            }
        }
        if has_item_tags {
            let non_empty: Vec<_> = self
                .item_tags
                .iter()
                .filter(|(_, set)| !set.is_empty())
                .collect();
            sink.write_bytes(&(non_empty.len() as u32).to_le_bytes())?;
            for (key, set) in non_empty {
                if set.len() > MAX_TAGS_PER_SAMPLE {
                    return Err(invalid());
                }
                write_item_key(sink, key)?;
                sink.write_bytes(&(set.len() as u16).to_le_bytes())?;
                for tag in set {
                    write_label(sink, tag)?;
                }
            }
        }
        Ok(())
    }
}

pub(super) fn validate_taxonomy_map(
    map: &BTreeMap<String, Option<String>>,
) -> Result<(), &'static str> {
    if map.len() > crate::boundary::MAX_TAXONOMY_TAGS {
        return Err("taxonomy tag limit reached");
    }
    for (name, parent) in map {
        let mut cursor = parent.as_deref();
        let mut depth = 1_usize;
        let mut seen = BTreeSet::from([name.as_str()]);
        while let Some(node) = cursor {
            if !map.contains_key(node) {
                return Err("parent tag does not exist");
            }
            if !seen.insert(node) {
                return Err("tag hierarchy cannot contain a cycle");
            }
            if depth > crate::boundary::MAX_TAXONOMY_DEPTH {
                return Err("tag hierarchy depth limit reached");
            }
            cursor = map.get(node).and_then(|p| p.as_deref());
            depth += 1;
        }
    }
    Ok(())
}

/// Cap speculative `Vec::with_capacity` against remaining encoded bytes so a
/// truncated catalog claiming `MAX_SAMPLES` entries cannot trigger a multi-MiB
/// allocation before hitting EOF.
///
/// Minimum valid encoded entry size: 4-byte `u32` path length + shortest valid
/// absolute `.wav` path (`/a.wav` = 6 bytes) = 10 bytes (v1), plus at least a
/// 1-byte record-presence marker in v2+ = 11 bytes.
fn bounded_entry_capacity(count: usize, remaining_bytes: usize, version: u8) -> usize {
    let min_entry_bytes = if version >= 2 { 11 } else { 10 };
    count.min(remaining_bytes / min_entry_bytes)
}

fn normalized_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn create_temporary(
    parent: &Path,
    name: &std::ffi::OsStr,
    counter: &AtomicU64,
) -> io::Result<(std::path::PathBuf, File)> {
    for _ in 0..TEMPORARY_ATTEMPTS {
        let mut pending = OsString::from(".");
        pending.push(name);
        pending.push(format!(
            ".{}-{}.pending",
            std::process::id(),
            counter.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = parent.join(pending);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary sample database file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::path::PathBuf;

    struct TempDir(TestTempDir);
    impl TempDir {
        fn new(label: &str) -> Self {
            Self(TestTempDir::new(&format!("hex-library-db-{label}")))
        }
    }

    struct CwdGuard(PathBuf);
    impl CwdGuard {
        fn enter(dir: &Path) -> Self {
            let previous = std::env::current_dir().unwrap();
            std::env::set_current_dir(dir).unwrap();
            Self(previous)
        }
    }
    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    #[test]
    fn unordered_legacy_cache_restores_name_and_path_order_before_search() {
        use crate::catalog::{CatalogQuery, CatalogSort};

        let dir = TempDir::new("legacy-order");
        let ordered = [
            "beta.wav",
            "a/Kick.wav",
            "b/Kick.wav",
            "c/kick.wav",
            "écho.wav",
        ]
        .map(|name| dir.0.join(name));
        let mut bytes = magic(MAGIC_V1).to_vec();
        bytes.extend_from_slice(&(ordered.len() as u32).to_le_bytes());
        for i in [3, 0, 4, 2, 1] {
            let path = encode_path(&ordered[i]);
            bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&path);
        }
        let source = dir.0.join("legacy.db");
        fs::write(&source, &bytes).unwrap();
        let catalog = SampleCatalog::load(&source).unwrap();
        let paths = |sort| {
            catalog
                .query(&CatalogQuery {
                    sort,
                    ..Default::default()
                })
                .into_iter()
                .map(|entry| entry.path)
                .collect::<Vec<_>>()
        };
        assert_eq!(paths(CatalogSort::NameAsc), ordered);
        assert!(paths(CatalogSort::NameDesc).iter().eq(ordered.iter().rev()));
        let current = dir.0.join("current.db");
        catalog.save(&current).unwrap();
        assert_eq!(SampleCatalog::load(&current).unwrap(), catalog);
        assert_eq!(fs::read(source).unwrap(), bytes);
    }

    #[test]
    fn load_caps_preallocation_for_truncated_entry_count() {
        assert_eq!(bounded_entry_capacity(MAX_SAMPLES, 0, 4), 0);
        assert_eq!(bounded_entry_capacity(MAX_SAMPLES, 22, 4), 2);
        assert_eq!(bounded_entry_capacity(MAX_SAMPLES, 20, 1), 2);
        assert_eq!(bounded_entry_capacity(5, 1024, 4), 5);

        let dir = TempDir::new("truncated-count");
        let db = dir.0.join("truncated.db");
        let mut bytes = magic(MAGIC_V4).to_vec();
        bytes.extend_from_slice(&(MAX_SAMPLES as u32).to_le_bytes());
        fs::write(&db, &bytes).unwrap();
        let err = SampleCatalog::load(&db)
            .expect_err("truncated catalog claiming MAX_SAMPLES entries must fail");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn save_normalizes_bare_relative_filename_parent() {
        assert_eq!(normalized_parent(Path::new("samples.db")), Path::new("."));
        assert_eq!(
            normalized_parent(Path::new("/tmp/hex/samples.db")),
            Path::new("/tmp/hex")
        );
        let dir = TempDir::new("bare-relative");
        let _cwd = CwdGuard::enter(&dir.0);
        let catalog = SampleCatalog::default();
        assert!(catalog.save(Path::new("samples.db")).unwrap());
        let loaded = SampleCatalog::load(Path::new("samples.db")).unwrap();
        assert_eq!(loaded.entries.len(), 0);
    }

    #[test]
    fn save_retries_past_preexisting_pending_file_collision() {
        let dir = TempDir::new("pending-collision");
        let db = dir.0.join("samples.db");
        let name = db.file_name().unwrap();
        let counter = AtomicU64::new(0);
        let colliding = dir
            .0
            .join(format!(".samples.db.{}-0.pending", std::process::id()));
        fs::write(&colliding, b"stale").unwrap();
        let (allocated, file) = create_temporary(&dir.0, name, &counter).unwrap();
        drop(file);
        assert_ne!(allocated, colliding);
        assert_eq!(fs::read(&colliding).unwrap(), b"stale");
        let _ = fs::remove_file(allocated);

        // Also exercise SampleCatalog::save directly when the next sequence slots collide.
        let base = NEXT.load(Ordering::Relaxed);
        let mut stale_files = Vec::new();
        for offset in 0..4 {
            let path = dir.0.join(format!(
                ".samples.db.{}-{}.pending",
                std::process::id(),
                base + offset
            ));
            fs::write(&path, b"preexisting").unwrap();
            stale_files.push(path);
        }
        let catalog = SampleCatalog::default();
        assert!(catalog.save(&db).unwrap());
        assert_eq!(SampleCatalog::load(&db).unwrap().entries.len(), 0);
        for path in &stale_files {
            assert_eq!(fs::read(path).unwrap(), b"preexisting");
        }
    }

    #[cfg(unix)]
    #[test]
    fn save_refuses_symlink_destinations_and_symlink_parent_without_modifying_targets() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("symlink-destination");
        let real_db = dir.0.join("real.db");
        let mut original = SampleCatalog::default();
        original.define_tag("drums", None).unwrap();
        assert!(original.save(&real_db).unwrap());
        let original_bytes = fs::read(&real_db).unwrap();

        let mut updated = SampleCatalog::default();
        updated.define_tag("bass", None).unwrap();

        // 1. Symlink pointing to an existing file must be refused without touching target or link.
        let live_link = dir.0.join("live-link.db");
        symlink(&real_db, &live_link).unwrap();
        let err = updated
            .save(&live_link)
            .expect_err("save must refuse symlink pointing to a regular file");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(
            fs::symlink_metadata(&live_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "refused symlink destination must remain intact"
        );
        assert_eq!(
            fs::read(&real_db).unwrap(),
            original_bytes,
            "symlink target must remain unmodified"
        );

        // 2. Dangling symlink destination must also be refused without creating target or replacing link.
        let missing_target = dir.0.join("nonexistent-target.db");
        let dangling_link = dir.0.join("dangling-link.db");
        symlink(&missing_target, &dangling_link).unwrap();
        let err = updated
            .save(&dangling_link)
            .expect_err("save must refuse dangling symlink destination");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(
            fs::symlink_metadata(&dangling_link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "refused dangling symlink must remain intact"
        );
        assert!(
            !missing_target.exists(),
            "dangling symlink target must not be created"
        );

        // 3. Symlinked parent directory must be refused before publishing or syncing.
        let real_parent = dir.0.join("real-parent");
        fs::create_dir_all(&real_parent).unwrap();
        let link_parent = dir.0.join("link-parent");
        symlink(&real_parent, &link_parent).unwrap();
        let err = updated
            .save(&link_parent.join("samples.db"))
            .expect_err("save must refuse symlinked parent directory");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(
            !real_parent.join("samples.db").exists(),
            "target inside symlinked parent must not be created"
        );

        // 4. Saving to a regular file inside a regular directory succeeds normally.
        let normal_db = real_parent.join("samples.db");
        assert!(updated.save(&normal_db).unwrap());
        assert!(!updated.save(&normal_db).unwrap());
        assert_eq!(SampleCatalog::load(&normal_db).unwrap(), updated);
    }
}
