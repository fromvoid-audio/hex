//! Monotonic RAII temporary directories for `hex-plugin-catalog` unit tests.

use std::{
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Guarded temporary directory removed automatically on drop.
pub(crate) struct TestTempDir(PathBuf);

impl TestTempDir {
    /// Create a uniquely named directory under `std::env::temp_dir()` and
    /// return its canonical physical path.
    pub(crate) fn new_canonical(prefix: &str) -> Self {
        let pid = std::process::id();
        for _ in 0..1024 {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{id}"));
            match fs::create_dir(&path) {
                Ok(()) => {
                    let canonical = path.canonicalize().expect("canonicalize temporary root");
                    return Self(canonical);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create temp dir {}: {err}", path.display()),
            }
        }
        panic!("exhausted unique temp dir attempts for prefix {prefix}");
    }

    pub(crate) fn path_buf(&self) -> &PathBuf {
        &self.0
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
