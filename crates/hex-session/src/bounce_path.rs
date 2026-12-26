//! Track-derived destinations shared by project-owned WAV renderers.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

/// Allocate a batch suffix without publishing anything. The WAV exporter
/// owns create-new publication and refuses to replace an occupied destination.
pub(crate) struct BouncePaths {
    directory: PathBuf,
    job: String,
}

impl BouncePaths {
    pub(crate) fn new(directory: &Path) -> Result<Self, String> {
        fs::create_dir_all(directory)
            .map_err(|e| format!("could not create bounce folder: {e}"))?;
        let directory = fs::canonicalize(directory)
            .map_err(|e| format!("could not resolve bounce folder: {e}"))?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let process = std::process::id();
        let sequence = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            directory,
            job: format!("{nonce:x}-{process:x}-{sequence:x}"),
        })
    }

    pub(crate) fn wav(&self, track_name: &str, index: usize) -> PathBuf {
        let label = file_label(track_name);
        self.directory
            .join(format!("{label}-{}-{}.wav", self.job, index + 1))
    }
}

/// Prefer the authored name and make room for repeated collections. The
/// exporter still enforces create-new publication if another writer races.
pub(crate) fn sample_wav(directory: &Path, name: &str) -> Result<PathBuf, String> {
    available_path(directory, name, "wav")
}

pub(crate) fn available_path(
    directory: &Path,
    name: &str,
    extension: &str,
) -> Result<PathBuf, String> {
    let label = file_label(name);
    for number in 1..=1_000 {
        let path = if number == 1 {
            directory.join(format!("{label}.{extension}"))
        } else {
            directory.join(format!("{label} {number}.{extension}"))
        };
        match path.symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error.to_string()),
            Ok(_) => {}
        }
    }
    Err("no available sample name".into())
}

pub(crate) fn file_label(name: &str) -> String {
    let mut label = String::new();
    for c in name.chars() {
        let safe = if c.is_control()
            || matches!(
                c,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '.'
            ) {
            '_'
        } else {
            c
        };
        if label.len() + safe.len_utf8() > 64 {
            break;
        }
        label.push(safe);
    }
    let label = label.trim_matches([' ', '-', '_']);
    if label.is_empty() {
        "track".into()
    } else {
        label.into()
    }
}
