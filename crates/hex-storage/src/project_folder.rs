//! Filesystem layout and publication for desktop project folders. The marker
//! distinguishes a project root from a general directory of standalone sets.
//! Project documents keep their existing encoding and relative asset paths.
//!
//! # Staging directory custody and platform boundaries (`#7972` / `#7683`)
//!
//! On macOS and Linux, [`Destination::prepare`] pins the parent directory with
//! `O_RDONLY | O_DIRECTORY | O_NOFOLLOW`, reserves a fresh sibling staging
//! directory via `mkdirat(parent_fd, stage_name, 0700)`, immediately opens that
//! entry with `openat(parent_fd, stage_name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW)`,
//! verifies via the opened descriptor that the directory is completely empty,
//! and creates `.hex-project` (`O_CREAT | O_EXCL | O_NOFOLLOW`) and `samples/`
//! strictly through that pinned directory descriptor while recording `(dev, ino)`.
//!
//! ## Verified platform limitation (macOS / POSIX)
//!
//! Neither macOS Darwin/XNU nor POSIX provides a single-syscall atomic
//! `mkdir`-and-return-descriptor primitive:
//! - `mkdir(2)` / `mkdirat(2)` return status `0`, not a file descriptor.
//! - `open(2)` / `openat(2)` with `O_CREAT | O_DIRECTORY` fail with `EINVAL` in
//!   XNU `bsd/vfs/vfs_vnops.c`, and `O_CREAT | O_EXCL` with `S_IFDIR` creates a
//!   regular file rather than a directory.
//! - Private `openbyid_np` requires a preexisting object ID that `mkdirat` does
//!   not return; advisory `flock(2)` and user `UF_IMMUTABLE` flags do not block
//!   a non-cooperating same-user process from renaming entries.
//!
//! Consequently, `mkdirat` followed by `openat` plus an emptiness check is
//! **not atomic** against a same-user process replacing the empty staging
//! directory with another *empty* directory in that window; this module does
//! not claim check-then-open or pre-rename `statat` is atomic. What this
//! boundary *does* guarantee:
//! - Symlinks, regular files, and non-empty unrelated directories substituted
//!   between `mkdirat` and `openat` are never acquired or modified.
//! - Initialization of `.hex-project` and `samples/`, generated sample
//!   collection via [`NewFolder::collect_sample`], and project document staging
//!   during [`NewFolder::publish`] occur strictly through the pinned `stage_fd`,
//!   never by re-traversing staging pathnames or following symbolic links.
//! - Before sample collection and before final folder publication,
//!   `statat(parent_fd, stage_name, AT_SYMLINK_NOFOLLOW)` verifies that the
//!   staging directory entry still matches the recorded `(dev, ino)` identity.
//!   Because macOS APFS rejects `renameat(stage_fd, ".", ...)` with `EINVAL`,
//!   no kernel-atomic fd-to-directory rename exists on macOS; `statat` plus
//!   `renameat_with(RENAME_EXCL)` narrows substitution without claiming
//!   atomicity across the final syscall window.
//! - Any failure or cancellation preserves the staging path untouched (never
//!   running `remove_dir_all`) and reports it via [`StageRetained`].
//! - Normal Save As with collected generated media (`samples/`) is preserved.
//! - On platforms without `openat`/`mkdirat` (e.g., Windows), staging falls
//!   back to path-based creation and [`publication::rename_directory_exclusive`].

mod rename;
mod samples;
mod staging;

pub use rename::rename;
pub(crate) use rename::{record_root, resolve};
pub use samples::{collect_sample, sample_directory};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use staging::StageIdentity;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use samples::sync_directory;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use staging::reserve_stage;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use staging::{
    StageCustody, collect_sample_at, initialize_stage_at, reserve_stage_at, save_document_at,
    verify_stage_entry_identity,
};

use crate::{ReplaceWarning, SaveNewOutcome, StorageError, publication};
use hex_project::Project;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use std::fs::OpenOptions;
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicU64,
};

const MARKER: &str = ".hex-project";
pub const SAMPLES: &str = "samples";
static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct StageRetained {
    path: PathBuf,
    source: StorageError,
}

impl fmt::Display for StageRetained {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} · staging path {} was not removed by hex · inspect it before using or removing it",
            self.source,
            crate::text::verbatim(self.path.display())
        )
    }
}

impl std::error::Error for StageRetained {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

fn stage_retained(path: PathBuf, source: StorageError) -> StorageError {
    StorageError::Io(io::Error::other(StageRetained { path, source }))
}

/// Available bytes on the recording volume. An untitled set's take folder
/// may not exist yet. Inspect its nearest existing directory without creating
/// anything or mistaking a broken link or an access failure for a missing leaf.
pub fn recording_space(root: &Path) -> io::Result<u64> {
    let path = std::path::absolute(root)?;
    for directory in path.ancestors() {
        match fs::symlink_metadata(directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
            Ok(_) if !fs::metadata(directory)?.is_dir() => {
                return Err(io::Error::other("recording folder is not a directory"));
            }
            Ok(_) => return fs2::available_space(directory),
        }
    }
    Err(io::Error::other("recording volume is unavailable"))
}

/// Return the marked parent of a project document, if it has one.
pub fn root_for_document(path: &Path) -> io::Result<Option<&Path>> {
    let Some(parent) = path.parent() else {
        return Ok(None);
    };
    Ok(is_root(parent)?.then_some(parent))
}

pub fn is_root(root: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(root.join(MARKER)) {
        Ok(meta) if meta.is_file() && meta.len() == 0 => Ok(true),
        Ok(_) => Err(io::Error::other("project folder marker is invalid")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Identity of the marked folder containing an open document. Keep the
/// directory handle across renames so saving can recognize the same folder
/// even after the document and its original path have both been renamed.
pub struct RootIdentity {
    #[cfg(unix)]
    directory: fs::File,
    #[cfg(windows)]
    directory: same_file::Handle,
}

impl RootIdentity {
    pub fn for_document(path: &Path) -> io::Result<Option<Self>> {
        let Some(root) = root_for_document(path)? else {
            return Ok(None);
        };
        #[cfg(unix)]
        return fs::File::open(root).map(|directory| Some(Self { directory }));
        #[cfg(windows)]
        return same_file::Handle::from_path(root).map(|directory| Some(Self { directory }));
        #[cfg(not(any(unix, windows)))]
        {
            let _ = root;
            Ok(None)
        }
    }

    pub fn matches(&self, root: &Path) -> io::Result<bool> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let original = self.directory.metadata()?;
            let candidate = fs::metadata(root)?;
            Ok(candidate.is_dir()
                && original.dev() == candidate.dev()
                && original.ino() == candidate.ino())
        }
        #[cfg(windows)]
        {
            Ok(self.directory == same_file::Handle::from_path(root)?)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = root;
            Ok(false)
        }
    }
}

pub enum Destination {
    File(PathBuf),
    Folder(NewFolder),
}

impl Destination {
    /// An exact existing file is the path the desktop confirmed replacing.
    /// All other names outside a marked folder reserve a new project folder.
    pub fn prepare(chosen: PathBuf, replace_existing: bool) -> Result<Self, StorageError> {
        Self::prepare_with_hook(chosen, replace_existing, |_| {})
    }

    fn prepare_with_hook(
        chosen: PathBuf,
        replace_existing: bool,
        after_reserve: impl FnOnce(&Path),
    ) -> Result<Self, StorageError> {
        Self::prepare_named(chosen, replace_existing, None, after_reserve)
    }

    /// Keep a new project folder's chosen name while numbering its document.
    /// Only the final filename is used, never a caller-provided parent.
    pub fn prepare_version(chosen: PathBuf, version: &Path) -> Result<Self, StorageError> {
        let name = version
            .file_name()
            .ok_or(StorageError::Invalid("missing version name"))?;
        Self::prepare_named(chosen, false, Some(name), |_| {})
    }

    fn prepare_named(
        chosen: PathBuf,
        replace_existing: bool,
        version: Option<&std::ffi::OsStr>,
        after_reserve: impl FnOnce(&Path),
    ) -> Result<Self, StorageError> {
        if replace_existing || root_for_document(&chosen)?.is_some() {
            return Ok(Self::File(match version {
                Some(name) => chosen.with_file_name(name),
                None => chosen,
            }));
        }
        match fs::symlink_metadata(&chosen) {
            Ok(_) => return Err(StorageError::Invalid("project destination already exists")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let parent = chosen.parent().ok_or(StorageError::Invalid(
            "project target needs a parent directory",
        ))?;
        let name = chosen
            .file_name()
            .ok_or(StorageError::Invalid("project target needs a filename"))?;
        let stem = chosen
            .file_stem()
            .ok_or(StorageError::Invalid("project target needs a name"))?;
        let root = parent.join(stem);
        match fs::symlink_metadata(&root) {
            Ok(_) => {
                return Err(StorageError::Invalid(
                    "project folder name already exists; open the folder in the save dialog or choose a new name",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let path = root.join(version.unwrap_or(name));
        let path_bytes = path.as_os_str().len();
        if path_bytes > crate::project_name::MAX_PROJECT_PATH_BYTES {
            return Err(StorageError::Invalid(
                "project folder path exceeds the 4096-byte limit",
            ));
        }
        #[cfg(unix)]
        if path_bytes >= libc::PATH_MAX as usize {
            return Err(StorageError::Invalid(
                "project folder would make the saved path too long; choose a shorter name or location",
            ));
        }
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let folder = {
            let (parent_fd, stage_name, staging) = reserve_stage_at(parent_dir)?;
            after_reserve(&staging);
            match initialize_stage_at(parent_fd, stage_name, staging.clone()) {
                Ok(custody) => NewFolder {
                    staging,
                    path,
                    custody,
                },
                Err(error) => return Err(stage_retained(staging, error)),
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let folder = {
            let folder = NewFolder {
                staging: reserve_stage(parent_dir)?,
                path,
            };
            let stage = folder.root();
            after_reserve(stage);
            let initialized = (|| {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(stage.join(MARKER))?
                    .sync_all()?;
                fs::create_dir(stage.join(SAMPLES))
            })();
            if let Err(error) = initialized {
                return Err(stage_retained(folder.staging, error.into()));
            }
            folder
        };
        Ok(Self::Folder(folder))
    }
}

/// A private sibling staging folder, published only after all files are ready.
/// Unpublished staging paths are retained because their contents or identity
/// may have changed; callers must report the path on pre-publication errors.
pub struct NewFolder {
    staging: PathBuf,
    path: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    custody: StageCustody,
}

impl NewFolder {
    pub fn root(&self) -> &Path {
        &self.staging
    }

    /// Return the pinned `(device, inode)` identity observed when the staging
    /// directory descriptor was acquired.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn stage_identity(&self) -> StageIdentity {
        self.custody.identity
    }

    /// Collect one generated sample into this staged project folder anchored
    /// strictly to the pinned staging directory descriptor (on macOS/Linux)
    /// without re-traversing the staging pathname.
    pub fn collect_sample(
        &self,
        relative: &Path,
        source: &Path,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), StorageError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            verify_stage_entry_identity(&self.custody)?;
            collect_sample_at(&self.custody.stage_fd, relative, source, cancelled)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            collect_sample(&self.staging, relative, source, cancelled)
        }
    }

    pub fn publish(
        self,
        project: &Project,
        cancelled: impl FnOnce() -> bool,
    ) -> Result<SaveNewOutcome, StorageError> {
        let NewFolder {
            staging,
            path,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            custody,
        } = self;
        let result = (|| {
            let name = path
                .file_name()
                .ok_or(StorageError::Invalid("project target needs a filename"))?;
            let root = path
                .parent()
                .ok_or(StorageError::Invalid("project target needs a folder"))?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let mut outcome = {
                verify_stage_entry_identity(&custody)?;
                save_document_at(&custody.stage_fd, &path, name, project)?
            };
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let mut outcome = {
                let stage = staging.as_path();
                crate::save_new_with_outcome(stage.join(name), project)?
            };
            // At this point the document is private. If its stage could not be
            // synchronized, leave the chosen destination absent.
            if let Some(warning) = outcome.warning.take() {
                return Err(warning.source.into());
            }
            if cancelled() {
                return Err(StorageError::Invalid("project save cancelled"));
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let root_name = root
                    .file_name()
                    .ok_or(StorageError::Invalid("project target needs a folder name"))?;
                // Pre-rename identity recheck narrows accidental substitution
                // without claiming `statat` + `renameat_with` is atomic against
                // a same-user process racing the final syscall window.
                verify_stage_entry_identity(&custody)?;
                publication::rename_directory_exclusive_at(
                    &custody.parent_fd,
                    custody.stage_name.as_str(),
                    root_name,
                )?;
                outcome.path = path.clone();
                if let Some(retained) = outcome.retained_stage.take()
                    && let Some(file_name) = retained.file_name()
                {
                    outcome.retained_stage = Some(root.join(file_name));
                }
                outcome.warning =
                    crate::files::retry_eintr(|| rustix::fs::fsync(&custody.parent_fd))
                        .map_err(io::Error::from)
                        .err()
                        .map(|source| ReplaceWarning {
                            operation: "synchronize the parent of the project folder",
                            source,
                        });
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let stage = staging.as_path();
                publication::rename_directory_exclusive(stage, root)?;
                outcome.path = path.clone();
                if let Some(retained) = outcome.retained_stage.take()
                    && let Some(file_name) = retained.file_name()
                {
                    outcome.retained_stage = Some(root.join(file_name));
                }
                outcome.warning = root
                    .parent()
                    .and_then(|parent| sync_directory(parent).err())
                    .map(|source| ReplaceWarning {
                        operation: "synchronize the parent of the project folder",
                        source,
                    });
            }
            Ok(outcome)
        })();
        result.map_err(|source| stage_retained(staging, source))
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
mod tests;
