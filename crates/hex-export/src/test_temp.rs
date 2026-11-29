//! Test-only temporary directory and file guards.
//!
//! Paths are keyed by `(pid, process_start_nanos, AtomicU64)` so parallel or
//! repeated test runs cannot collide even when timestamps tie or OS PIDs are
//! reused, and RAII `Drop` guards ensure test artifacts are removed even if a
//! test panics.

use std::{
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

fn process_epoch_nanos() -> u128 {
    static START: OnceLock<u128> = OnceLock::new();
    *START.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    })
}

/// Return a process- and call-unique path under `std::env::temp_dir()` without
/// creating anything on disk.
pub(crate) fn unique_path(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "{tag}-{}-{}-{seq}",
        std::process::id(),
        process_epoch_nanos(),
    ))
}

/// Owned temporary directory that removes itself recursively on drop.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// Create a fresh, unique temporary directory under `std::env::temp_dir()`.
    pub(crate) fn new(tag: &str) -> Self {
        let path = unique_path(tag);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Owned temporary file path that removes itself on drop if it exists.
pub(crate) struct TempFile(PathBuf);

impl TempFile {
    /// Reserve a unique temporary file path (without creating it yet) that will
    /// be deleted when the guard drops.
    pub(crate) fn new(tag: &str, extension: &str) -> Self {
        let mut name = unique_path(tag).into_os_string();
        if !extension.is_empty() {
            name.push(".");
            name.push(extension);
        }
        Self(PathBuf::from(name))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_and_file_are_unique_and_cleaned_up_on_drop() {
        let dir_a = TempDir::new("hex-export-test-temp-dir");
        let dir_b = TempDir::new("hex-export-test-temp-dir");
        assert_ne!(dir_a.path(), dir_b.path());
        let path_a = dir_a.path().to_path_buf();
        let path_b = dir_b.path().to_path_buf();
        assert!(path_a.is_dir());
        assert!(path_b.is_dir());
        drop(dir_a);
        drop(dir_b);
        assert!(!path_a.exists());
        assert!(!path_b.exists());

        let file = TempFile::new("hex-export-test-temp-file", "wav");
        let file_path = file.path().to_path_buf();
        std::fs::write(&file_path, b"ok").unwrap();
        assert!(file_path.is_file());
        drop(file);
        assert!(!file_path.exists());
    }
}
