//! Safe sample directory traversal, immutable sample collection, and streaming I/O helpers.

use super::SAMPLES;
use crate::{StorageError, files, publication, replacement};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
};

// Generated takes can span gigabytes. Amortize reads without relying on
// timestamps as proof of content equality.
const SAMPLE_IO_BYTES: usize = 128 * 1024;

/// Create the real subdirectories of a project sample path. Reject symlinks
/// and traversal so collecting or generating samples cannot escape the root.
pub fn sample_directory(root: &Path, subpath: &Path) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in Path::new(SAMPLES).components().chain(subpath.components()) {
        let Component::Normal(component) = component else {
            return Err(io::Error::other("invalid project sample path"));
        };
        let parent = path.clone();
        path.push(component);
        match fs::create_dir(&path) {
            Ok(()) => sync_directory(&parent)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(&path)?.is_dir() {
                    return Err(io::Error::other(
                        "project sample folder is not a real directory",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

// A file can change between inspection and open. A pipe with no writer
// would otherwise stall the save worker before it can check cancellation.
pub(super) fn open_regular_sample(path: &Path) -> Result<File, StorageError> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let file = {
        use rustix::fs::{Mode, OFlags};
        File::from(
            rustix::fs::open(
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io::Error::from)?,
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(StorageError::Invalid(
            "generated sample is not a regular file",
        ));
    }
    Ok(file)
}

/// Place immutable generated audio in the project without replacing another
/// sample. A repeated save can reuse an exact copy. Stream through a sibling
/// staging file so failure leaves any existing sample intact.
pub fn collect_sample(
    root: &Path,
    relative: &Path,
    source: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<(), StorageError> {
    let name = relative
        .file_name()
        .ok_or(StorageError::Invalid("project sample needs a filename"))?;
    let parent = relative
        .parent()
        .ok_or(StorageError::Invalid("project sample needs a parent"))?;
    let directory = sample_directory(root, parent)?;
    let target = directory.join(name);
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(StorageError::Invalid(
            "generated sample is not a regular file",
        ));
    }
    if target == source {
        check_cancelled(&cancelled)?;
        return Ok(());
    }
    let mut input = open_regular_sample(source)?;
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() && meta.len() == input.metadata()?.len() => {
            if same_bytes(&mut input, open_regular_sample(&target)?, &cancelled)? {
                return Ok(());
            }
            return Err(StorageError::Invalid(
                "project sample name is already in use",
            ));
        }
        Ok(_) => {
            return Err(StorageError::Invalid(
                "project sample name is already in use",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut temporary = replacement::prepare_temp_with(&directory, None, |file| {
        copy_sample(&input, file, &cancelled)
    })?;
    check_cancelled(&cancelled)?;
    let mut staged = open_regular_sample(&temporary.path)?;
    let published =
        publication::publish_new_isolated_from_file(&mut staged, &temporary.path, &target)?;
    drop(staged);
    // Disarm Drop cleanup: exclusive rename already consumed the staging name,
    // and non-consuming modes retain an isolated stage rather than unlinking
    // by pathname.
    temporary.disarm();
    let _ = published;
    files::finish_publication(&temporary.path, &target).map_err(|(_, error)| error.into())
}

fn verify_sample_unchanged(file: &File, before: &fs::Metadata) -> io::Result<()> {
    let after = file.metadata()?;
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        (before.ctime(), before.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = false;
    if changed || before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(io::Error::other("generated sample changed while saving"));
    }
    Ok(())
}

pub(super) fn copy_sample(
    input: &File,
    file: &mut File,
    cancelled: &impl Fn() -> bool,
) -> io::Result<()> {
    let before = input.metadata()?;
    let mut reader = BufReader::with_capacity(SAMPLE_IO_BYTES, input.take(before.len()));
    loop {
        check_cancelled(cancelled)?;
        let bytes = reader.fill_buf()?;
        if bytes.is_empty() {
            break;
        }
        file.write_all(bytes)?;
        let count = bytes.len();
        reader.consume(count);
    }
    if reader.into_inner().limit() != 0 {
        return Err(io::Error::other("generated sample changed while saving"));
    }
    verify_sample_unchanged(input, &before)
}

pub(super) fn same_bytes(a: &mut File, b: File, cancelled: &impl Fn() -> bool) -> io::Result<bool> {
    let left = a.metadata()?;
    let right = b.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Both descriptors are live, so the same device/inode proves
        // identical contents even when the paths differ.
        if left.is_file() && left.dev() == right.dev() && left.ino() == right.ino() {
            check_cancelled(cancelled)?;
            verify_sample_unchanged(a, &left)?;
            return Ok(true);
        }
    }
    let mut a = BufReader::with_capacity(SAMPLE_IO_BYTES, a.take(left.len()));
    let mut b = BufReader::with_capacity(SAMPLE_IO_BYTES, b.take(right.len()));
    loop {
        check_cancelled(cancelled)?;
        let a_buf = a.fill_buf()?;
        let b_buf = b.fill_buf()?;
        let len = a_buf.len().min(b_buf.len());
        if len == 0 {
            let equal = a_buf.is_empty() && b_buf.is_empty();
            verify_sample_unchanged(a.get_ref().get_ref(), &left)?;
            verify_sample_unchanged(b.get_ref().get_ref(), &right)?;
            return Ok(equal && a.get_ref().limit() == 0 && b.get_ref().limit() == 0);
        }
        if a_buf[..len] != b_buf[..len] {
            return Ok(false);
        }
        a.consume(len);
        b.consume(len);
    }
}

pub(super) fn check_cancelled(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(io::Error::other("project save cancelled"))
    } else {
        Ok(())
    }
}

pub(super) fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
