//! Monotonic, process-scoped RAII temporary paths for `hex-desktop` tests.
//!
//! Paths include `(pid, process_start_nanos, AtomicU64)` so parallel tests and
//! back-to-back runs across PID reuse never collide, and `Drop` always removes
//! temporary files/directories even when an assertion fails.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static PROCESS_START_NANOS: OnceLock<u128> = OnceLock::new();
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn process_start_nanos() -> u128 {
    *PROCESS_START_NANOS.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    })
}

fn next_name(prefix: &str, suffix: &str) -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{}-{}-{id}{suffix}",
        std::process::id(),
        process_start_nanos(),
    )
}

#[allow(dead_code)]
pub(crate) fn unique_path(prefix: &str, suffix: &str) -> PathBuf {
    std::env::temp_dir().join(next_name(prefix, suffix))
}

#[allow(dead_code)]
pub(crate) struct TestTempDir(PathBuf);

#[allow(dead_code)]
impl TestTempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let path = unique_path(prefix, "");
        std::fs::create_dir_all(&path).expect("create test temp directory");
        Self(path)
    }

    pub(crate) fn new_canonical(prefix: &str) -> Self {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
        let path = base.join(next_name(prefix, ""));
        std::fs::create_dir(&path).expect("create canonical test temp directory");
        Self(path)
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
        self.0.as_path()
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(dead_code)]
pub(crate) struct TestTempFile(PathBuf);

#[allow(dead_code)]
impl TestTempFile {
    pub(crate) fn new(prefix: &str, suffix: &str) -> Self {
        Self(unique_path(prefix, suffix))
    }
}

impl Deref for TestTempFile {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TestTempFile {
    fn as_ref(&self) -> &Path {
        self.0.as_path()
    }
}

impl Drop for TestTempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
