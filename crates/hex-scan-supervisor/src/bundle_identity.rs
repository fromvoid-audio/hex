//! Bounded filesystem snapshots for explicitly trusted factory discovery.
//! Hashes identify bytes, not authenticity or protection from malicious races.
use crate::{
    common::{digest_hex, hash},
    macho::{self, Image},
    validation::Error as ValidationError,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_INFO_BYTES: u64 = 64 * 1024;
const EXECUTABLE_READ_BYTES: usize = 64 * 1024;

/// Symlink-safe regular-file `stat` fingerprint shared by `hex-plugin-catalog`
/// and `hex-plugin-host` to verify unchanged plugin bundles without following
/// symlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStatFingerprint {
    pub dev: u64,
    pub ino: u64,
    pub len: u64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
}

impl FileStatFingerprint {
    /// Capture metadata for a regular, non-symlink file via `symlink_metadata`.
    #[cfg(unix)]
    pub fn capture_regular_no_symlink(path: &Path) -> Option<Self> {
        let meta = fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return None;
        }
        Some(Self::from_metadata(&meta))
    }

    #[cfg(unix)]
    fn from_metadata(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            len: meta.len(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    #[cfg(not(unix))]
    pub fn capture_regular_no_symlink(_path: &Path) -> Option<Self> {
        None
    }
}

/// Verify that `supplied_path` is a non-symlink directory whose canonical path
/// matches `expected_canonical`.
pub fn canonical_bundle_dir_no_symlink(
    supplied_path: &Path,
    expected_canonical: &Path,
) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(supplied_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    let current = fs::canonicalize(supplied_path).ok()?;
    (current == expected_canonical).then_some(current)
}

/// Capture a symlink-safe [`FileStatFingerprint`] for a relative path beneath
/// `root`, rejecting any non-normal or symlinked intermediate component.
pub fn stat_relative_member(root: &Path, relative: &str) -> Option<FileStatFingerprint> {
    if relative.is_empty() || relative.contains('\0') {
        return None;
    }
    let mut path = root.to_path_buf();
    let components: Vec<_> = Path::new(relative).components().collect();
    if components.is_empty() || components.len() > 32 {
        return None;
    }
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(segment) = component else {
            return None;
        };
        path.push(segment);
        let is_last = index + 1 == components.len();
        if is_last {
            return FileStatFingerprint::capture_regular_no_symlink(&path);
        }
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return None;
        }
    }
    None
}

/// Successful selected-module revalidation uses a returned canonical path
/// and one checked relative path, or just the executable path. File payload
/// scratch is separate and only one file is read at a time. OS/allocator
/// internals and error backing are not guessed as DATA bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRevalidationStorageBound {
    pub data_bytes: usize,
    pub file_data_bytes: usize,
    pub file_reader_lifetime_bound: usize,
    pub canonicalization_lifetime_bound: usize,
}

/// One regular-file snapshot. Its returned Vec has exactly the observed
/// payload capacity, no greater than `maximum`. Allocator overhead is opaque;
/// this is not an RSS bound or a complete native-construction resource quote.
/// Changed opened-file size, growth and truncation refuse rather than resizing.
pub fn read_file(path: &Path, maximum: u64) -> Result<Vec<u8>, ValidationError> {
    read_file_between(path, maximum, || {})
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_readonly_nofollow(path: &Path) -> std::io::Result<fs::File> {
    use rustix::fs::{Mode, OFlags, open};
    loop {
        match open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => return Ok(fs::File::from(fd)),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_readonly_nofollow(path: &Path) -> std::io::Result<fs::File> {
    fs::File::open(path)
}

#[cfg(unix)]
fn same_file_identity(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    opened.is_file()
        && opened.len() == before.len()
        && opened.dev() == before.dev()
        && opened.ino() == before.ino()
}

#[cfg(not(unix))]
fn same_file_identity(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    opened.is_file() && opened.len() == before.len()
}

fn read_file_between(
    path: &Path,
    maximum: u64,
    after_metadata: impl FnOnce(),
) -> Result<Vec<u8>, ValidationError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| ValidationError::Io {
        context: "file metadata failed",
        source,
    })?;
    if !metadata.is_file() || metadata.len() > maximum {
        return Err("nonregular or oversized discovery input".into());
    }
    after_metadata();
    let file = open_readonly_nofollow(path).map_err(|source| ValidationError::Io {
        context: "discovery input open failed",
        source,
    })?;
    let opened = file.metadata().map_err(|source| ValidationError::Io {
        context: "opened discovery metadata failed",
        source,
    })?;
    if !same_file_identity(&metadata, &opened) {
        return Err("discovery input changed while opening".into());
    }
    read_snapshot(file, opened.len(), maximum)
}
fn read_snapshot(
    mut input: impl Read,
    length: u64,
    maximum: u64,
) -> Result<Vec<u8>, ValidationError> {
    if length > maximum {
        return Err("oversized discovery input".into());
    }
    let length = usize::try_from(length).map_err(|_| "discovery input length overflow")?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| "discovery input allocation refused")?;
    if bytes.capacity() != length {
        return Err("discovery input allocation bound differs".into());
    }
    bytes.resize(length, 0);
    input
        .read_exact(&mut bytes)
        .map_err(|source| ValidationError::Io {
            context: "discovery input read failed",
            source,
        })?;
    // Probe without appending/reserving: EOF must not trigger read_to_end's
    // geometric spare-capacity growth, even when the snapshot fills its Vec.
    let mut extra = [0];
    match input.read_exact(&mut extra) {
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Ok(bytes),
        Ok(()) => Err("discovery input grew during snapshot".into()),
        Err(error) => Err(ValidationError::Io {
            context: "discovery input end read failed",
            source: error,
        }),
    }
}

pub fn relative_file(root: &Path, relative: &str) -> Result<PathBuf, ValidationError> {
    if relative.is_empty() || relative.len() > MAX_PATH_BYTES || relative.contains('\0') {
        return Err("discovery relative path bound refused".into());
    }
    let components = Path::new(relative).components();
    let depth = components.clone().take(33).count();
    if depth == 0 || depth > 32 {
        return Err("discovery path depth refused".into());
    }
    if components
        .clone()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("discovery path must stay inside its selected bundle".into());
    }
    let capacity =
        relative_path_capacity(root, relative).ok_or("discovery path allocation bound overflow")?;
    let mut path = std::ffi::OsString::new();
    path.try_reserve_exact(capacity)
        .map_err(|_| "discovery path allocation refused")?;
    if path.capacity() != capacity {
        return Err("discovery path allocation bound differs".into());
    }
    path.push(root);
    for (index, component) in components.enumerate() {
        let Component::Normal(name) = component else {
            return Err("discovery path must stay inside its selected bundle".into());
        };
        let bytes = path.as_encoded_bytes();
        if bytes
            .last()
            .is_some_and(|&byte| !std::path::is_separator(char::from(byte)))
        {
            path.push(std::path::MAIN_SEPARATOR_STR);
        }
        path.push(name);
        if path.capacity() != capacity {
            return Err("discovery path exceeded its allocation bound".into());
        }
        let metadata =
            fs::symlink_metadata(Path::new(&path)).map_err(|source| ValidationError::Io {
                context: "bundle member metadata failed",
                source,
            })?;
        if metadata.file_type().is_symlink()
            || (index + 1 != depth && !metadata.is_dir())
            || (index + 1 == depth && !metadata.is_file())
        {
            return Err("linked or nonregular bundle member refused".into());
        }
    }
    Ok(PathBuf::from(path))
}

fn relative_path_capacity(root: &Path, relative: &str) -> Option<usize> {
    if root.as_os_str().len() > MAX_PATH_BYTES || relative.len() > MAX_PATH_BYTES {
        return None;
    }
    root.as_os_str()
        .len()
        .checked_add(1)?
        .checked_add(relative.len())
}

fn canonical_bundle_path(path: &Path) -> Result<PathBuf, ValidationError> {
    let original = path.to_str().ok_or("bundle path encoding unsupported")?;
    if original.len() > MAX_PATH_BYTES || path.extension().and_then(|v| v.to_str()) != Some("vst3")
    {
        return Err("one explicit .vst3 bundle path required".into());
    }
    let metadata = fs::symlink_metadata(path).map_err(|source| ValidationError::Io {
        context: "bundle missing",
        source,
    })?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("selected bundle must be a nonlinked directory".into());
    }
    let canonical = path.canonicalize().map_err(|source| ValidationError::Io {
        context: "bundle path failed",
        source,
    })?;
    if canonical.to_str().is_none_or(|v| v.len() > MAX_PATH_BYTES)
        || canonical.capacity() > MAX_PATH_BYTES
    {
        return Err("canonical bundle path encoding or size refused".into());
    }
    Ok(canonical)
}

pub fn hash_matches(bytes: &[u8], expected: &str) -> bool {
    digest_matches(Sha256::digest(bytes).into(), expected)
}

fn digest_matches(digest: [u8; 32], expected: &str) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut actual = [0_u8; 64];
    for (index, byte) in digest.into_iter().enumerate() {
        actual[index * 2] = HEX[usize::from(byte >> 4)];
        actual[index * 2 + 1] = HEX[usize::from(byte & 15)];
    }
    expected.as_bytes() == actual
}

// Catalog verification and host inspection run on separate workers in one process.
// Cache only a digest read from an opened executable, never supplied metadata.
// Full revalidation and the isolated child always read the file independently.
#[derive(Clone, Copy)]
enum Inspection {
    Full,
    Catalog,
    Host,
}

#[cfg(unix)]
mod catalog_reads {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    struct Entry {
        path: PathBuf,
        fingerprint: FileStatFingerprint,
        digest: [u8; 32],
    }

    static ENTRIES: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

    pub(super) fn lookup(path: &Path, metadata: &fs::Metadata) -> Option<[u8; 32]> {
        let fingerprint = FileStatFingerprint::from_metadata(metadata);
        ENTRIES
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|e| e.path == path && e.fingerprint == fingerprint)
            .map(|e| e.digest)
    }

    pub(super) fn record(path: &Path, metadata: &fs::Metadata, digest: [u8; 32]) {
        let Ok(mut entries) = ENTRIES.lock() else {
            return;
        };
        entries.retain(|e| e.path != path);
        if entries.len() >= 512 {
            entries.pop_front();
        }
        entries.push_back(Entry {
            path: path.to_owned(),
            fingerprint: FileStatFingerprint::from_metadata(metadata),
            digest,
        });
    }
}

/// Inspect the opened Mach-O and identify its bytes. Only host inspection can
/// reuse a catalog digest. Full reads stop at the opened length even during append.
fn module_identity(
    path: &Path,
    inspection: Inspection,
) -> Result<(Image, [u8; 32], fs::Metadata), ValidationError> {
    let path_metadata = || {
        fs::symlink_metadata(path).map_err(|source| ValidationError::Io {
            context: "executable metadata failed",
            source,
        })
    };
    let before = path_metadata()?;
    if !before.is_file() {
        return Err("nonregular or linked executable".into());
    }
    let mut file = open_readonly_nofollow(path).map_err(|source| ValidationError::Io {
        context: "executable open failed",
        source,
    })?;
    let opened_metadata = |file: &fs::File| {
        file.metadata().map_err(|source| ValidationError::Io {
            context: "opened executable metadata failed",
            source,
        })
    };
    if !same_executable(&before, &opened_metadata(&file)?) {
        return Err("executable changed while opening".into());
    }
    let image = macho::inspect_file(&file, before.len())?;
    #[cfg(not(unix))]
    {
        // Positioned reads on Windows can advance the synchronous file offset.
        use std::io::{Seek, SeekFrom};
        file.seek(SeekFrom::Start(0))
            .map_err(|source| ValidationError::Io {
                context: "executable rewind failed",
                source,
            })?;
    }
    let cached = match inspection {
        #[cfg(unix)]
        Inspection::Host => catalog_reads::lookup(path, &before),
        _ => None,
    };
    let digest = if let Some(digest) = cached {
        digest
    } else {
        #[cfg(test)]
        FULL_READS.set(FULL_READS.get() + 1);
        hash_executable(&mut file, before.len())?
    };
    if !same_executable(&before, &opened_metadata(&file)?)
        || !same_executable(&before, &path_metadata()?)
    {
        return Err("executable changed during validation".into());
    }
    Ok((image, digest, before))
}

#[cfg(unix)]
fn same_executable(before: &fs::Metadata, current: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    current.is_file()
        && before.dev() == current.dev()
        && before.ino() == current.ino()
        && before.len() == current.len()
        && (before.mtime(), before.mtime_nsec()) == (current.mtime(), current.mtime_nsec())
        && (before.ctime(), before.ctime_nsec()) == (current.ctime(), current.ctime_nsec())
}

#[cfg(not(unix))]
fn same_executable(before: &fs::Metadata, current: &fs::Metadata) -> bool {
    let same_modified = match (before.modified(), current.modified()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    };
    #[cfg(windows)]
    let same_windows_metadata = {
        use std::os::windows::fs::MetadataExt;
        before.creation_time() == current.creation_time()
            && before.last_write_time() == current.last_write_time()
            && before.file_attributes() == current.file_attributes()
    };
    #[cfg(not(windows))]
    let same_windows_metadata = true;
    current.is_file() && before.len() == current.len() && same_modified && same_windows_metadata
}

#[cfg(test)]
thread_local! { static FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

fn hash_executable(mut file: impl Read, mut remaining: u64) -> Result<[u8; 32], ValidationError> {
    let mut digest = Sha256::new();
    let mut block = [0; EXECUTABLE_READ_BYTES];
    let read_error = |source| ValidationError::Io {
        context: "executable read failed",
        source,
    };
    while remaining > 0 {
        let count = remaining.min(block.len() as u64) as usize;
        file.read_exact(&mut block[..count]).map_err(read_error)?;
        digest.update(&block[..count]);
        remaining -= count as u64;
    }
    match file.read_exact(&mut block[..1]) {
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            Ok(digest.finalize().into())
        }
        Ok(()) => Err("executable grew during validation".into()),
        Err(error) => Err(read_error(error)),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub supplied_path: PathBuf,
    pub canonical_path: PathBuf,
    pub info_sha256: String,
}

impl Bundle {
    pub fn inspect(path: &Path) -> Result<Self, String> {
        let canonical_path = canonical_bundle_path(path)?;
        let info = relative_file(&canonical_path, "Contents/Info.plist")?;
        Ok(Self {
            supplied_path: path.to_path_buf(),
            canonical_path,
            info_sha256: hash(&read_file(&info, MAX_INFO_BYTES)?),
        })
    }

    pub fn unchanged(&self) -> Result<(), ValidationError> {
        let current = canonical_bundle_path(&self.supplied_path)?;
        if current != self.canonical_path {
            return Err("selected bundle identity changed".into());
        }
        let info = relative_file(&current, "Contents/Info.plist")?;
        let bytes = read_file(&info, MAX_INFO_BYTES)?;
        if !hash_matches(&bytes, &self.info_sha256) {
            return Err("selected bundle identity changed".into());
        }
        Ok(())
    }

    /// Fully verify the catalog entry and retain the observed binary digest for host inspection.
    pub fn verify_catalog_executable(&self, expected: &Executable) -> Result<(), ValidationError> {
        self.verify_executable(expected, Inspection::Catalog)
    }

    /// Reopen the selected files and inspect the image, reusing only an unchanged catalog read.
    pub fn admit_for_host(&self, executable: &str) -> Result<Executable, String> {
        self.inspect_executable(executable, Inspection::Host)
    }

    pub fn admit(&self, executable: &str) -> Result<Executable, String> {
        self.inspect_executable(executable, Inspection::Full)
    }

    fn inspect_executable(
        &self,
        executable: &str,
        inspection: Inspection,
    ) -> Result<Executable, String> {
        self.unchanged()?;
        if !executable.starts_with("Contents/MacOS/") {
            return Err("native bundle executable location refused".into());
        }
        let path = relative_file(&self.canonical_path, executable)?;
        let (image, digest, _) = module_identity(&path, inspection)?;
        Ok(Executable {
            relative_path: executable.to_owned(),
            sha256: digest_hex(digest),
            image,
        })
    }

    pub fn executable_unchanged(&self, expected: &Executable) -> Result<(), ValidationError> {
        self.verify_executable(expected, Inspection::Full)
    }

    fn verify_executable(
        &self,
        expected: &Executable,
        inspection: Inspection,
    ) -> Result<(), ValidationError> {
        self.unchanged()?;
        if !expected.relative_path.starts_with("Contents/MacOS/") {
            return Err("native bundle executable location refused".into());
        }
        let path = relative_file(&self.canonical_path, &expected.relative_path)?;
        let (image, digest, metadata) = module_identity(&path, inspection)?;
        if image != expected.image || !digest_matches(digest, &expected.sha256) {
            return Err("selected executable changed".into());
        }
        if matches!(inspection, Inspection::Catalog) {
            #[cfg(unix)]
            catalog_reads::record(&path, &metadata, digest);
            #[cfg(not(unix))]
            let _ = metadata;
        }
        Ok(())
    }
    /// Bound the actual successful revalidator's path DATA before it runs.
    /// Incoming Bundle/Executable backing belongs to the caller; diagnostics,
    /// initial inspection and opaque OS/allocator internals remain separate.
    pub fn revalidation_storage_bound(
        &self,
        executable: &Executable,
    ) -> Option<SourceRevalidationStorageBound> {
        if self.supplied_path.as_os_str().len() > MAX_PATH_BYTES {
            return None;
        }
        let info = MAX_PATH_BYTES.checked_add(relative_path_capacity(
            &self.canonical_path,
            "Contents/Info.plist",
        )?)?;
        let module = relative_path_capacity(&self.canonical_path, &executable.relative_path)?;
        Some(SourceRevalidationStorageBound {
            data_bytes: info.max(module),
            file_data_bytes: usize::try_from(MAX_INFO_BYTES)
                .ok()?
                .max(EXECUTABLE_READ_BYTES),
            file_reader_lifetime_bound: 1,
            canonicalization_lifetime_bound: 1,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    pub relative_path: String,
    pub sha256: String,
    pub image: Image,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::MAX_BINARY;

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            let path = crate::test_temp::unique_path("hex-native-snapshot", "");
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn file_snapshot_capacity_is_the_observed_length_without_geometric_growth() {
        let directory = Directory::new();
        let path = directory.0.join("input");
        for length in [0, 1, 4097, 16_384] {
            let expected = vec![0x5a; length];
            fs::write(&path, &expected).unwrap();
            let snapshot = read_file(&path, MAX_BINARY).unwrap();
            assert_eq!(snapshot, expected);
            assert_eq!(
                snapshot.capacity(),
                length,
                "snapshot payload capacity must be explicit"
            );
        }
    }

    #[test]
    fn snapshot_reader_refuses_growth_truncation_limits_and_preserves_read_errors() {
        use std::io::{self, Cursor};
        for (bytes, length, maximum) in [(&b"abc"[..], 2, 3), (&b"ab"[..], 3, 3)] {
            assert!(read_snapshot(Cursor::new(bytes), length, maximum).is_err());
        }
        struct NeverRead;
        impl Read for NeverRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                panic!("invalid bound must refuse before reading");
            }
        }
        assert!(read_snapshot(NeverRead, 5, 4).is_err());
        assert!(read_snapshot(NeverRead, u64::MAX, u64::MAX).is_err());
        struct ProbeFailure(Cursor<&'static [u8]>);
        impl Read for ProbeFailure {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                if self.0.position() == 3 {
                    return Err(io::Error::other("original end read refusal"));
                }
                self.0.read(output)
            }
        }
        let error = read_snapshot(ProbeFailure(Cursor::new(b"abc")), 3, 3).unwrap_err();
        assert!(error.to_string().contains("original end read refusal"));
        assert!(matches!(
            error,
            ValidationError::Io {
                context: "discovery input end read failed",
                ..
            }
        ));
        assert!(std::error::Error::source(&error).is_some());
        let missing = read_file(&Directory::new().0.join("absent"), MAX_BINARY).unwrap_err();
        let ValidationError::Io { context, source } = missing else {
            panic!("original metadata I/O failure");
        };
        assert_eq!(context, "file metadata failed");
        assert_eq!(source.kind(), io::ErrorKind::NotFound);
        assert!(source.raw_os_error().is_some());
        struct Interrupted(bool, Cursor<&'static [u8]>);
        impl Read for Interrupted {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.1.read(output)
            }
        }
        assert_eq!(
            read_snapshot(Interrupted(false, Cursor::new(b"abc")), 3, 3).unwrap(),
            b"abc"
        );
        assert_eq!(
            read_snapshot(Cursor::new(&b""[..]), 0, 0)
                .unwrap()
                .capacity(),
            0
        );
    }

    #[test]
    fn file_snapshot_refuses_nonregular_oversized_and_changed_opened_inputs() {
        let directory = Directory::new();
        assert!(read_file(&directory.0, MAX_BINARY).is_err());
        let path = directory.0.join("input");
        fs::write(&path, b"ab").unwrap();
        let result = read_file_between(&path, MAX_BINARY, || {
            fs::write(&path, b"abc").unwrap();
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("changed while opening")
        );
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_BINARY).unwrap();
        let maximum = read_file(&path, MAX_BINARY).unwrap();
        assert_eq!(maximum.len(), MAX_BINARY as usize);
        assert_eq!(maximum.capacity(), MAX_BINARY as usize);
        drop(maximum);
        file.set_len(MAX_BINARY + 1).unwrap();
        assert!(read_file(&path, MAX_BINARY).is_err());
        #[cfg(unix)]
        {
            file.set_len(1).unwrap(); // The target itself is valid; refusal must be for the link.
            assert!(read_file(&path, MAX_BINARY).is_ok());
            let linked = directory.0.join("linked");
            std::os::unix::fs::symlink(&path, &linked).unwrap();
            assert!(read_file(&linked, MAX_BINARY).is_err());
        }
    }

    #[test]
    fn paths_cannot_escape_the_selected_bundle() {
        for path in [
            "../outside",
            "/tmp/outside",
            "Contents/../../outside",
            "",
            "x\0y",
        ] {
            assert!(relative_file(Path::new("."), path).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn host_reuses_catalog_read_only_for_an_unchanged_file() {
        let directory = Directory::new();
        let root = directory.0.join("verified.vst3");
        fs::create_dir_all(root.join("Contents/MacOS")).unwrap();
        fs::write(root.join("Contents/Info.plist"), b"info").unwrap();
        let relative = "Contents/MacOS/fixture";
        let path = root.join(relative);
        let mut bytes: Vec<u8> = [0xfeed_facf_u32, 0x0100_000c, 0, 8, 1, 8, 0, 0, 0, 8]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        bytes.resize(4096, 0);
        fs::write(&path, &bytes).unwrap();
        let bundle = Bundle::inspect(&root).unwrap();
        let expected = bundle.admit_for_host(relative).unwrap();
        let mut wrong = expected.clone();
        wrong.sha256.clear();
        assert!(bundle.verify_catalog_executable(&wrong).is_err());
        let cold = FULL_READS.get();
        assert_eq!(bundle.admit_for_host(relative).unwrap(), expected);
        assert_eq!(FULL_READS.get(), cold + 1);
        bundle.verify_catalog_executable(&expected).unwrap();
        let reads = FULL_READS.get();
        assert_eq!(bundle.admit_for_host(relative).unwrap(), expected);
        assert_eq!(FULL_READS.get(), reads);
        bundle.executable_unchanged(&expected).unwrap();
        assert_eq!(FULL_READS.get(), reads + 1);
        bytes[2048] = 1;
        let replacement = root.join("replacement");
        fs::write(&replacement, &bytes).unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_ne!(bundle.admit_for_host(relative).unwrap(), expected);
        assert_eq!(FULL_READS.get(), reads + 2);
        fs::rename(&path, &replacement).unwrap();
        std::os::unix::fs::symlink(&replacement, &path).unwrap();
        assert!(bundle.admit_for_host(relative).is_err());
    }

    #[test]
    fn source_revalidation_preserves_identity_errors_and_declared_path_capacity() {
        let directory = Directory::new();
        let root = directory.0.join("original-é.vst3");
        fs::create_dir_all(root.join("Contents/MacOS")).unwrap();
        let info = root.join("Contents/Info.plist");
        fs::write(&info, b"original info").unwrap();
        // Structural Mach-O fixture only; no executable/SDK code is run.
        let image: Vec<u8> = [0xfeed_facf_u32, 0x0100_000c, 0, 8, 1, 8, 0, 0, 0, 8]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        let executable = root.join("Contents/MacOS/fixture");
        fs::write(&executable, &image).unwrap();
        let bundle = Bundle::inspect(&root).unwrap();
        let selected = bundle.admit("Contents/MacOS/fixture").unwrap();
        let bound = bundle.revalidation_storage_bound(&selected).unwrap();
        assert!(bound.data_bytes >= MAX_PATH_BYTES);
        assert_eq!(bound.file_data_bytes, 64 * 1024);
        bundle.executable_unchanged(&selected).unwrap();
        let path = relative_file(&bundle.canonical_path, &selected.relative_path).unwrap();
        assert_eq!(
            path.capacity(),
            bundle.canonical_path.as_os_str().len() + 1 + selected.relative_path.len()
        );
        fs::write(&info, b"changed info").unwrap();
        assert!(
            bundle
                .executable_unchanged(&selected)
                .unwrap_err()
                .to_string()
                .contains("bundle identity changed")
        );
        fs::write(&info, b"original info").unwrap();
        let mut changed = image.clone();
        changed.push(0);
        fs::write(&executable, changed).unwrap();
        assert!(
            bundle
                .executable_unchanged(&selected)
                .unwrap_err()
                .to_string()
                .contains("executable changed")
        );
        fs::write(&executable, b"not mach-o").unwrap();
        assert!(
            bundle
                .executable_unchanged(&selected)
                .unwrap_err()
                .to_string()
                .contains("unsupported mach-o container")
        );
    }

    #[test]
    fn modules_above_the_helper_cap_keep_complete_identity() {
        use std::io::{Seek, SeekFrom, Write};

        let directory = Directory::new();
        let root = directory.0.join("large.vst3");
        fs::create_dir_all(root.join("Contents/MacOS")).unwrap();
        fs::write(root.join("Contents/Info.plist"), b"original info").unwrap();
        let relative = "Contents/MacOS/fixture";
        let path = root.join(relative);
        let mut file = fs::File::create(&path).unwrap();
        for word in [0xfeed_facf_u32, 0x0100_000c, 0, 8, 1, 8, 0, 0, 0, 8] {
            file.write_all(&word.to_le_bytes()).unwrap();
        }
        file.set_len(MAX_BINARY + 1).unwrap();

        let bundle = Bundle::inspect(&root).unwrap();
        let admitted = bundle.admit(relative).unwrap();
        assert_eq!(admitted.image, Image::ThinArm64);
        assert_eq!(
            admitted.sha256,
            "a7ccfe023d597d6466118938338738b3b9fa2a6de6ba2ddf4eff00cefdb1002b"
        );
        bundle.executable_unchanged(&admitted).unwrap();

        file.seek(SeekFrom::Start(MAX_BINARY)).unwrap();
        file.write_all(&[1]).unwrap();
        assert!(matches!(
            bundle.executable_unchanged(&admitted),
            Err(ValidationError::Invalid("selected executable changed"))
        ));
    }

    #[test]
    fn executable_hash_refuses_growth_and_truncation() {
        assert!(hash_executable(&b"ab"[..], 1).is_err());
        assert!(hash_executable(&b"a"[..], 2).is_err());
    }

    #[test]
    fn relative_path_depth_boundary_and_links_keep_their_refusal() {
        let directory = Directory::new();
        let mut full = directory.0.clone();
        let mut relative = String::new();
        for _ in 0..31 {
            full.push("d");
            fs::create_dir(&full).unwrap();
            relative.push_str("d/");
        }
        full.push("leaf");
        fs::write(&full, b"original").unwrap();
        relative.push_str("leaf");
        assert_eq!(relative_file(&directory.0, &relative).unwrap(), full);
        assert!(
            relative_file(&directory.0, &format!("d/{relative}"))
                .unwrap_err()
                .to_string()
                .contains("depth refused")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&full, directory.0.join("linked")).unwrap();
            assert!(
                relative_file(&directory.0, "linked")
                    .unwrap_err()
                    .to_string()
                    .contains("linked or nonregular")
            );
        }
    }
}
