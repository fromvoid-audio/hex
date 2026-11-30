//! Monotonic, process-scoped RAII temporary paths for `hex-plugin-scan` unit tests.
//!
//! Paths include `(pid, process_start_nanos, AtomicU64)` so parallel tests and
//! back-to-back runs across PID reuse never collide, and `Drop` always removes
//! temporary files/directories even when an assertion fails or permissions were
//! tightened to read-only.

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

pub(crate) fn unique_path(prefix: &str, suffix: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}-{id}{suffix}",
        std::process::id(),
        process_start_nanos(),
    ))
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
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

    pub(crate) fn write(prefix: &str, suffix: &str, bytes: &[u8]) -> Self {
        let file = Self::new(prefix, suffix);
        std::fs::write(&file.0, bytes).expect("write test temp fixture");
        file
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
