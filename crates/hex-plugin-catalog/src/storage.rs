//! Atomic current-format publication; invalid existing catalogs are preserved.
use crate::{Catalog, MAX_CATALOG_BYTES};
use hex_plugin_scan::macos::identity::read_file;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
static NEXT: AtomicU64 = AtomicU64::new(0);

fn plain(path: &Path) -> Result<(), String> {
    for member in path.ancestors() {
        match fs::symlink_metadata(member) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err("linked plugin catalog path refused".into());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("plugin catalog metadata failed: {e}")),
        }
    }
    Ok(())
}
impl Catalog {
    /// Background control worker only. Missing is empty; malformed is an error.
    pub fn load(path: &Path) -> Result<Self, String> {
        plain(path)?;
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("plugin catalog unavailable: {e}")),
            Ok(_) => {}
        }
        let data = read_file(path, MAX_CATALOG_BYTES as u64)?;
        let mut catalog: Self = serde_json::from_slice(&data)
            .map_err(|_| "invalid plugin catalog; existing file preserved")?;
        // Migration is in memory; the file changes only through a later update.
        catalog.migrate()?;
        catalog.validate()?;
        Ok(catalog)
    }
}

pub struct Publication {
    pub catalog: Catalog,
    /// A rename may have succeeded even if the final directory sync failed.
    pub warning: Option<String>,
}
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

const LOCK_RETRY_ATTEMPTS: usize = 6;
const LOCK_RETRY_BASE: std::time::Duration = std::time::Duration::from_millis(5);

pub(crate) fn lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn classify_lock_error(
    error: &std::io::Error,
    attempt: usize,
    attempts: usize,
) -> Result<(), String> {
    let contended = error.kind() == std::io::ErrorKind::WouldBlock
        || error.raw_os_error() == fs2::lock_contended_error().raw_os_error();
    if !contended {
        return Err(format!("plugin catalog lock failed: {error}"));
    }
    if attempt + 1 >= attempts {
        return Err("another window is updating the plugin catalog; retry".into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn classify_lock_error_for_test(
    error: &std::io::Error,
    attempt: usize,
    attempts: usize,
) -> Result<(), String> {
    classify_lock_error(error, attempt, attempts)
}

fn acquire_exclusive_lock(
    lock: &File,
    max_attempts: usize,
    base_delay: std::time::Duration,
) -> Result<(), String> {
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match fs2::FileExt::try_lock_exclusive(lock) {
            Ok(()) => return Ok(()),
            Err(error) => {
                classify_lock_error(&error, attempt, attempts)?;
                let shift = (attempt as u32).min(4);
                std::thread::sleep(base_delay.saturating_mul(1_u32 << shift));
            }
        }
    }
    Err("another window is updating the plugin catalog; retry".into())
}

#[cfg(unix)]
fn open_retry_eintr(
    path: &Path,
    flags: rustix::fs::OFlags,
    mode: rustix::fs::Mode,
) -> Result<rustix::fd::OwnedFd, rustix::io::Errno> {
    loop {
        match rustix::fs::open(path, flags, mode) {
            Ok(fd) => return Ok(fd),
            Err(rustix::io::Errno::INTR) => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
fn open_lock_file_nofollow(path: &Path) -> Result<File, String> {
    use rustix::fs::{Mode, OFlags};
    match open_retry_eintr(
        path,
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR | Mode::RGRP | Mode::ROTH,
    ) {
        Ok(fd) => Ok(File::from(fd)),
        Err(rustix::io::Errno::LOOP) => Err("linked plugin catalog path refused".into()),
        Err(err) => Err(format!(
            "plugin catalog lock unavailable: {}",
            std::io::Error::from(err)
        )),
    }
}

#[cfg(not(unix))]
fn open_lock_file_nofollow(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("plugin catalog lock unavailable: {e}"))
}

#[cfg(unix)]
fn open_directory_nofollow(path: &Path) -> std::io::Result<File> {
    use rustix::fs::{Mode, OFlags};
    open_retry_eintr(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
    .map_err(std::io::Error::from)
}

#[cfg(not(unix))]
fn open_directory_nofollow(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

/// One nonblocking writer reservation (with bounded retry on transient lock
/// contention), fresh read, mutation and atomic replace. The closure runs under
/// the catalog lock, never while foreign code executes.
pub fn update(
    path: &Path,
    change: impl FnOnce(&mut Catalog) -> Result<(), String>,
) -> Result<Publication, String> {
    plain(path)?;
    let directory = path.parent().ok_or("plugin catalog parent missing")?;
    fs::create_dir_all(directory).map_err(|e| format!("plugin catalog folder failed: {e}"))?;
    let lock_file_path = lock_path(path);
    plain(&lock_file_path)?;
    let lock = open_lock_file_nofollow(&lock_file_path)?;
    acquire_exclusive_lock(&lock, LOCK_RETRY_ATTEMPTS, LOCK_RETRY_BASE)?;
    let mut catalog = Catalog::load(path)?;
    change(&mut catalog)?;
    catalog.validate()?;
    let data = serde_json::to_vec(&catalog).map_err(|_| "plugin catalog encoding failed")?;
    if data.len() > MAX_CATALOG_BYTES {
        return Err("plugin catalog byte bound exceeded".into());
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("plugin catalog filename invalid")?;
    let mut pending = None;
    for _ in 0..8 {
        let temporary = directory.join(format!(
            ".{name}.{}-{}.pending",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => {
                pending = Some((Temporary(temporary), file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("plugin catalog temporary file failed: {e}")),
        }
    }
    let (temporary, mut file) = pending.ok_or("plugin catalog temporary file capacity exceeded")?;
    file.write_all(&data)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("plugin catalog write failed; previous file kept: {e}"))?;
    drop(file);
    fs::rename(&temporary.0, path)
        .map_err(|e| format!("plugin catalog publication failed; previous file kept: {e}"))?;
    let warning = open_directory_nofollow(directory)
        .and_then(|f| f.sync_all())
        .err()
        .map(|e| format!("plugin catalog replaced; durability unconfirmed: {e}"));
    Ok(Publication { catalog, warning })
}

#[cfg(all(test, unix))]
mod nofollow_tests {
    use super::*;

    #[test]
    fn lock_file_and_directory_opens_refuse_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "hex-plugin-catalog-nofollow-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&base).unwrap();
        let target_file = base.join("target.txt");
        fs::write(&target_file, b"ok").unwrap();
        let link_file = base.join("catalog.json.lock");
        std::os::unix::fs::symlink(&target_file, &link_file).unwrap();

        let lock_err = open_lock_file_nofollow(&link_file).unwrap_err();
        assert!(
            lock_err.contains("linked"),
            "expected symlink refusal, got: {lock_err}"
        );

        let real_dir = base.join("real_dir");
        fs::create_dir_all(&real_dir).unwrap();
        let link_dir = base.join("link_dir");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        assert!(
            open_directory_nofollow(&link_dir).is_err(),
            "directory sync open must refuse symlinked directories"
        );
        assert!(
            open_directory_nofollow(&target_file).is_err(),
            "directory sync open must refuse non-directory files"
        );
        assert!(open_directory_nofollow(&real_dir).is_ok());

        let _ = fs::remove_dir_all(&base);
    }
}
