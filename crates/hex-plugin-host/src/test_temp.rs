//! Monotonic, process-scoped RAII temporary directories for `hex-plugin-host` tests.
//!
//! Paths include `(pid, process_start_nanos, AtomicU64)` so parallel tests and
//! back-to-back runs across PID reuse never collide, and `Drop` always removes
//! the directory even when an assertion fails.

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

pub(crate) struct TestTempDir(PathBuf);

impl TestTempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        Self::new_with_suffix(prefix, "")
    }

    pub(crate) fn new_with_suffix(prefix: &str, suffix: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}-{id}{suffix}",
            std::process::id(),
            process_start_nanos(),
        ));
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
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
