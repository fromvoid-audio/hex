//! Monotonic RAII temporary directories for `hex-library` unit tests.
//! Every instance gets a unique `pid + AtomicU64` path and cleans up on `Drop`,
//! including on test panics, preventing cross-test collisions and temp-dir leaks.
use std::{
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TestTempDir(PathBuf);

impl TestTempDir {
    fn unique_path(prefix: &str) -> PathBuf {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()))
    }

    /// Create a fresh, empty directory under `std::env::temp_dir()` with RAII cleanup.
    pub(crate) fn new(prefix: &str) -> Self {
        let path = Self::unique_path(prefix);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test temp dir");
        Self(path)
    }

    /// Reserve a unique non-existent path under `std::env::temp_dir()` with RAII cleanup
    /// in case the test creates files at that path.
    pub(crate) fn path_only(prefix: &str) -> Self {
        let path = Self::unique_path(prefix);
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn path_buf(&self) -> &PathBuf {
        &self.0
    }
}

impl Deref for TestTempDir {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TestTempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
