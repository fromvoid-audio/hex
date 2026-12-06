//! Platform-specific atomic file/directory publication primitives (clone, link, rename, exchange).

use super::super::*;
#[cfg(test)]
use super::simulate;
use super::{NewPublicationError, Published, verify_staging_matches_descriptor};
use std::io::{Seek, SeekFrom};

#[cfg(target_os = "macos")]
pub(super) fn clone_from_file(source: &File, destination: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(error) = simulate::clone_error() {
        return Err(error);
    }
    rustix::fs::fclonefileat(
        source,
        rustix::fs::CWD,
        destination,
        rustix::fs::CloneFlags::empty(),
    )
    .map_err(io::Error::from)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn clone_from_file(_: &File, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "descriptor clone is unsupported on this platform",
    ))
}

pub(super) fn clone_unsupported(error: &io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::io::Errno;
        if errno_in(
            error,
            &[
                Errno::NOTSUP,
                Errno::OPNOTSUPP,
                Errno::INVAL,
                Errno::NOSYS,
                Errno::XDEV,
            ],
        ) {
            return true;
        }
    }
    error.kind() == io::ErrorKind::Unsupported
}

/// Publish a complete, synced staging file at an absent `destination` bound to
/// the open rendered `source` descriptor, without creating a hard-link alias or
/// unlinking `staging` by pathname afterwards (`#8094` / `#8119`).
///
/// 1. If `staging` still resolves to `source`'s exact `(dev, ino)`, attempt an
///    exclusive no-replace rename (atomic, zero leftover staging file). Note:
///    check-then-rename is not kernel-atomic against a concurrent same-user
///    replacer in the final syscall window.
/// 2. If `staging` was substituted before publication or exclusive rename is
///    unsupported on the volume, publish directly from the held `source`
///    descriptor via macOS `fclonefileat` (atomic, no-replace, isolated CoW)
///    or descriptor-bound exclusive copy (`O_CREAT | O_EXCL`). Any foreign file
///    at `staging` survives untouched and the caller reports `retained_stage`.
pub(crate) fn publish_new_from_file(
    source: &mut File,
    staging: &Path,
    destination: &Path,
) -> Result<Published, NewPublicationError> {
    if verify_staging_matches_descriptor(source, staging).is_ok() {
        match exclusive_rename_step(staging, destination) {
            Ok(()) => return Ok(Published::Renamed),
            Err(error) if !rename_unsupported(&error) => return Err(error.into()),
            Err(_) => {}
        }
    }
    match clone_from_file(source, destination) {
        Ok(()) => return Ok(Published::Cloned),
        Err(error) if !clone_unsupported(&error) => return Err(error.into()),
        Err(_) => {}
    }
    copy_exclusive_from_file(source, destination)?;
    Ok(Published::Copied)
}

/// Publish a complete, synced staging file at an absent destination without
/// ever replacing an existing file. Tries, in order:
///
/// 1. A hard link (atomic; the staging name remains).
/// 2. On volumes without hard links (exFAT/FAT and many SMB shares report
///    `ENOTSUP` or `EPERM`), an exclusive no-replace rename (atomic; consumes
///    the staging name).
/// 3. When exclusive rename is also unsupported, an exclusively created,
///    written and synced copy. It is not atomic: a crash during the copy can
///    leave an incomplete *new* file, never a replaced one. On failure the
///    destination pathname is retained for inspection: another writer may
///    have replaced it after creation.
///
/// Every step refuses an existing destination with `AlreadyExists`; other
/// link failures (`EACCES`, `ENOSPC`, ...) propagate without fallback. This
/// mirrors hex-storage's create-new publication locally because the
/// dependency policy permits hex-export to depend only on hex-engine.
#[cfg_attr(not(any(test, windows)), allow(dead_code))]
pub(crate) fn publish_new(
    staging: &Path,
    destination: &Path,
) -> Result<Published, NewPublicationError> {
    match link(staging, destination) {
        Ok(()) => return Ok(Published::Linked),
        Err(error) if !link_unsupported(&error) => return Err(error.into()),
        Err(_) => {}
    }
    match exclusive_rename_step(staging, destination) {
        Ok(()) => Ok(Published::Renamed),
        Err(error) if rename_unsupported(&error) => {
            let mut source = File::open(staging)?;
            copy_exclusive_from_file(&mut source, destination)?;
            Ok(Published::Copied)
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn link(staging: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(error) = simulate::link_error() {
        return Err(error);
    }
    fs::hard_link(staging, destination)
}

pub(super) fn exclusive_rename_step(staging: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(test)]
    if let Some(error) = simulate::rename_error() {
        return Err(error);
    }
    rename_exclusive(staging, destination)
}

pub(super) fn copy_exclusive_from_file(
    source: &mut File,
    destination: &Path,
) -> Result<(), NewPublicationError> {
    source.seek(SeekFrom::Start(0))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        // Umask can only narrow the staging file's permissions.
        options.mode(source.metadata()?.permissions().mode() & 0o777);
    }
    let mut target = options.open(destination)?;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    let result = match simulate::copy_failure() {
        Some(simulate::CopyFailure::Write) => target.write_all(b"partial").and_then(|()| {
            super::after_exchange_hook::run(destination);
            Err(io::Error::other("injected copy failure"))
        }),
        Some(simulate::CopyFailure::Sync) => io::copy(source, &mut target).and_then(|_| {
            super::after_exchange_hook::run(destination);
            Err(io::Error::other("injected sync failure"))
        }),
        None => io::copy(source, &mut target).and_then(|_| target.sync_all()),
    };
    #[cfg(not(all(test, any(target_os = "linux", target_os = "macos"))))]
    let result = io::copy(source, &mut target).and_then(|_| target.sync_all());
    if let Err(error) = result {
        // Even an exclusively created pathname can have been replaced since
        // opening it. Preserve the current entry and report it for inspection.
        return Err(NewPublicationError::IncompleteCopy(error));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn errno_in(error: &io::Error, codes: &[rustix::io::Errno]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|raw| codes.iter().any(|code| code.raw_os_error() == raw))
}

pub(super) fn link_unsupported(error: &io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::io::Errno;
        if errno_in(
            error,
            &[Errno::NOTSUP, Errno::OPNOTSUPP, Errno::PERM, Errno::NOSYS],
        ) {
            return true;
        }
    }
    error.kind() == io::ErrorKind::Unsupported
}

pub(super) fn rename_unsupported(error: &io::Error) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::io::Errno;
        // Linux reports renameat2 flags a filesystem lacks as EINVAL.
        if errno_in(
            error,
            &[Errno::NOTSUP, Errno::OPNOTSUPP, Errno::INVAL, Errno::NOSYS],
        ) {
            return true;
        }
    }
    error.kind() == io::ErrorKind::Unsupported
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn rename_exclusive(source: &Path, destination: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn exchange(source: &Path, destination: &Path) -> io::Result<()> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        destination,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(io::Error::from)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn rename_exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic exclusive publication is unsupported on this platform",
    ))
}

/// Atomically claim an absent `destination` directory and publish `staging`'s
/// stem files without replacing any existing file or directory.
pub(crate) fn rename_directory_exclusive(staging: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        rename_exclusive(staging, destination)
    }
    #[cfg(windows)]
    {
        publish_directory_exclusive_windows(staging, destination)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (staging, destination);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic exclusive publication is unsupported on this platform",
        ))
    }
}

#[cfg(windows)]
fn publish_directory_exclusive_windows(staging: &Path, destination: &Path) -> io::Result<()> {
    const MAX_ENTRIES: usize = 4096;
    let meta = fs::symlink_metadata(staging)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staged stem batch must be a real directory",
        ));
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(staging)? {
        if files.len() >= MAX_ENTRIES {
            return Err(io::Error::other("staged stem batch entry bound exceeded"));
        }
        let entry = entry?;
        let path = entry.path();
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_symlink() || !kind.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staged stem batch must contain only regular files",
            ));
        }
        files.push(entry.file_name());
    }
    // `create_dir` atomically refuses any existing file, symlink, or directory.
    fs::create_dir(destination)?;
    let mut staged_to_unlink = Vec::with_capacity(files.len());
    for name in &files {
        let src = staging.join(name);
        let dst = destination.join(name);
        let published = publish_new(&src, &dst).map_err(|error| match error {
            NewPublicationError::BeforeCopy(e) | NewPublicationError::IncompleteCopy(e) => e,
        })?;
        if published.staging_remains() {
            staged_to_unlink.push(src);
        }
    }
    for path in staged_to_unlink {
        let _ = fs::remove_file(path);
    }
    let _ = fs::remove_dir(staging);
    Ok(())
}

#[cfg(windows)]
pub(crate) fn exchange(source: &Path, destination: &Path) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_BACKUP: AtomicU64 = AtomicU64::new(0);

    let src_meta = fs::symlink_metadata(source)?;
    let dst_meta = fs::symlink_metadata(destination)?;
    if src_meta.file_type().is_symlink()
        || !src_meta.is_file()
        || dst_meta.file_type().is_symlink()
        || !dst_meta.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "exchange requires two existing regular files",
        ));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut backup = None;
    for _ in 0..32 {
        let serial = NEXT_BACKUP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".hex-exchange-{}-{serial}.tmp", std::process::id()));
        match fs::hard_link(destination, &candidate) {
            Ok(()) => {
                backup = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let backup = backup.ok_or_else(|| {
        io::Error::other("could not reserve a sibling backup link for confirmed overwrite")
    })?;
    if let Err(error) = fs::rename(source, destination) {
        let _ = fs::remove_file(&backup);
        return Err(error);
    }
    if let Err(error) = fs::rename(&backup, source) {
        let _ = fs::remove_file(&backup);
        return Err(error);
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn exchange(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "atomic replacement is unsupported on this platform",
    ))
}
