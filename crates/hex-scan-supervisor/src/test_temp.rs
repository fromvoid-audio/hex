//! Monotonic RAII temporary directory and file helpers shared by plugin
//! scanner, catalog, worker, and host unit tests.
//!
//! Keys every path by `(pid, process_start_nanos, monotonic_sequence)` and
//! cleans up on drop (restoring Unix `0o700` directory permissions when needed)
//! so parallel runs and panicked tests never collide or leak temporary files.

use std::{
    env, fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);
static PROCESS_START_NANOS: OnceLock<u128> = OnceLock::new();

fn process_start_nanos() -> u128 {
    *PROCESS_START_NANOS.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    })
}

/// Generate a process- and sequence-unique path inside `std::env::temp_dir()`.
pub fn unique_path(prefix: &str, suffix: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "{prefix}-{}-{}-{seq}{suffix}",
        std::process::id(),
        process_start_nanos()
    ))
}

/// RAII temporary directory removed recursively on drop.
pub struct TestTempDir(PathBuf);

impl TestTempDir {
    pub fn new(prefix: &str) -> Self {
        Self::new_with_suffix(prefix, "")
    }

    pub fn new_with_suffix(prefix: &str, suffix: &str) -> Self {
        let path = unique_path(prefix, suffix);
        fs::create_dir_all(&path).expect("create isolated test temp dir");
        Self(path)
    }

    pub fn new_canonical(prefix: &str) -> Self {
        let path = unique_path(prefix, "");
        fs::create_dir_all(&path).expect("create isolated test temp dir");
        Self(path.canonicalize().expect("canonicalize test temp dir"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn path_buf(&self) -> &PathBuf {
        &self.0
    }

    pub fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
    }
}

impl Deref for TestTempDir {
    type Target = Path;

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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// RAII temporary file removed on drop.
pub struct TestTempFile(PathBuf);

impl TestTempFile {
    pub fn write(prefix: &str, suffix: &str, bytes: &[u8]) -> Self {
        let path = unique_path(prefix, suffix);
        fs::write(&path, bytes).expect("write isolated test temp file");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Deref for TestTempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<Path> for TestTempFile {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
