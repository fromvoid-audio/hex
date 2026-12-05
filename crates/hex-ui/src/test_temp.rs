//! Monotonic RAII temporary path helpers for `hex-ui` tests.
//!
//! Keys every path by `(pid, process_start_nanos, monotonic_sequence)` and
//! cleans up on drop (restoring Unix `0o700` directory permissions when needed)
//! so parallel runs and panicked tests never collide or leak temporary files.

use std::{
    env, fs,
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

#[allow(dead_code)]
pub(crate) fn unique_path(prefix: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "{prefix}-{}-{}-{seq}",
        std::process::id(),
        process_start_nanos()
    ))
}

#[allow(dead_code)]
pub(crate) fn unique_file_path(prefix: &str, ext: &str) -> PathBuf {
    let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
    env::temp_dir().join(format!(
        "{prefix}-{}-{}-{seq}.{ext}",
        std::process::id(),
        process_start_nanos()
    ))
}

#[allow(dead_code)]
pub(crate) struct TestTempDir(PathBuf);

#[allow(dead_code)]
impl TestTempDir {
    pub(crate) fn new(prefix: &str) -> Self {
        let path = unique_path(prefix);
        fs::create_dir_all(&path).expect("create isolated test temp dir");
        Self(path)
    }

    pub(crate) fn uncreated(prefix: &str) -> Self {
        Self(unique_path(prefix))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn join(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.0.join(relative)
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

#[allow(dead_code)]
pub(crate) struct TestTempFile(PathBuf);

#[allow(dead_code)]
impl TestTempFile {
    pub(crate) fn new(prefix: &str, ext: &str) -> Self {
        Self(unique_file_path(prefix, ext))
    }

    pub(crate) fn path(&self) -> &Path {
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

#[cfg(test)]
pub(crate) fn write_silent_pcm16_wav(path: &std::path::Path, frames: u32) {
    let mut bytes = Vec::from(*b"RIFF");
    bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(frames * 2).to_le_bytes());
    bytes.resize(bytes.len() + frames as usize * 2, 0);
    std::fs::write(path, bytes).unwrap();
}
