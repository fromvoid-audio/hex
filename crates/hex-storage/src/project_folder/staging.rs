//! Descriptor-anchored staging custody and exclusive publication helpers.

use super::NEXT_STAGE;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::samples::{check_cancelled, copy_sample, open_regular_sample, same_bytes};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::{MARKER, SAMPLES};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::{ReplaceWarning, SaveNewOutcome, StorageError, publication};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use hex_project::Project;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs::{self, File};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io::Write;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::fd::OwnedFd;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Component;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
};

/// Pinned `(device, inode)` identity of an acquired project staging directory.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageIdentity {
    pub device: u64,
    pub inode: u64,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) struct StageCustody {
    pub(super) parent_fd: OwnedFd,
    pub(super) stage_fd: OwnedFd,
    pub(super) stage_name: String,
    pub(super) identity: StageIdentity,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
trait IntoStatU64 {
    fn into_stat_u64(self) -> u64;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl IntoStatU64 for u64 {
    fn into_stat_u64(self) -> u64 {
        self
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl IntoStatU64 for u32 {
    fn into_stat_u64(self) -> u64 {
        u64::from(self)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl IntoStatU64 for i32 {
    fn into_stat_u64(self) -> u64 {
        i64::from(self).cast_unsigned()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn stat_identity(stat: &rustix::fs::Stat) -> StageIdentity {
    StageIdentity {
        device: stat.st_dev.into_stat_u64(),
        inode: stat.st_ino.into_stat_u64(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn reserve_stage_at(parent: &Path) -> io::Result<(OwnedFd, String, PathBuf)> {
    use rustix::fs::{Mode, OFlags};
    // Canonicalize the parent directory so Save As works into legitimate
    // symlinked parent directories (such as `/tmp` or symlinked external
    // volumes) while keeping `O_NOFOLLOW` on the reserved stage and inner entries.
    let canonical_parent = fs::canonicalize(parent)?;
    let parent_fd = crate::files::retry_eintr(|| {
        rustix::fs::openat(
            rustix::fs::CWD,
            &canonical_parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(io::Error::from)?;
    let dir_mode = Mode::from_bits_truncate(0o700);
    for _ in 0..32 {
        let serial = NEXT_STAGE.fetch_add(1, Relaxed);
        let stage_name = format!(".hex-project-{}-{serial}", std::process::id());
        match crate::files::retry_eintr(|| {
            rustix::fs::mkdirat(&parent_fd, stage_name.as_str(), dir_mode)
        }) {
            Ok(()) => {
                let staging = parent.join(&stage_name);
                return Ok((parent_fd, stage_name, staging));
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io::Error::from(error)),
        }
    }
    Err(io::Error::other(
        "could not reserve a project staging folder",
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn verify_dir_fd_empty(stage_fd: &OwnedFd) -> Result<(), StorageError> {
    use rustix::fs::{Dir, Mode, OFlags};
    let scan_fd = crate::files::retry_eintr(|| {
        rustix::fs::openat(
            stage_fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(io::Error::from)?;
    let mut dir = Dir::new(scan_fd).map_err(io::Error::from)?;
    for entry in dir.by_ref() {
        let entry = entry.map_err(io::Error::from)?;
        let bytes = entry.file_name().to_bytes();
        if bytes != b"." && bytes != b".." {
            return Err(StorageError::Invalid(
                "project staging directory is not empty; refusing initialization to preserve existing contents",
            ));
        }
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn initialize_stage_at(
    parent_fd: OwnedFd,
    stage_name: String,
    _staging: PathBuf,
) -> Result<StageCustody, StorageError> {
    use rustix::fs::{Mode, OFlags};
    let stage_fd = crate::files::retry_eintr(|| {
        rustix::fs::openat(
            &parent_fd,
            stage_name.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(io::Error::from)?;
    let stat = rustix::fs::fstat(&stage_fd).map_err(io::Error::from)?;
    let identity = stat_identity(&stat);
    // Reject any non-empty directory substituted between `mkdirat` and `openat`
    // before writing `.hex-project` or `samples/`.
    verify_dir_fd_empty(&stage_fd)?;
    let marker_fd = crate::files::retry_eintr(|| {
        rustix::fs::openat(
            &stage_fd,
            MARKER,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
    })
    .map_err(io::Error::from)?;
    File::from(marker_fd).sync_all()?;
    crate::files::retry_eintr(|| {
        rustix::fs::mkdirat(&stage_fd, SAMPLES, Mode::from_bits_truncate(0o700))
    })
    .map_err(io::Error::from)?;
    crate::files::retry_eintr(|| rustix::fs::fsync(&stage_fd)).map_err(io::Error::from)?;
    Ok(StageCustody {
        parent_fd,
        stage_fd,
        stage_name,
        identity,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_sample_directory_at(stage_fd: &OwnedFd, subpath: &Path) -> io::Result<OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let mut current = crate::files::retry_eintr(|| {
        rustix::fs::openat(
            stage_fd,
            SAMPLES,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
    })
    .map_err(io::Error::from)?;
    let dir_mode = Mode::from_bits_truncate(0o700);
    for component in subpath.components() {
        let Component::Normal(component) = component else {
            return Err(io::Error::other("invalid project sample path"));
        };
        match crate::files::retry_eintr(|| rustix::fs::mkdirat(&current, component, dir_mode)) {
            Ok(()) => crate::files::retry_eintr(|| rustix::fs::fsync(&current))
                .map_err(io::Error::from)?,
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io::Error::from(error)),
        }
        current = crate::files::retry_eintr(|| {
            rustix::fs::openat(
                &current,
                component,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
        })
        .map_err(io::Error::from)?;
    }
    Ok(current)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn collect_sample_at(
    stage_fd: &OwnedFd,
    relative: &Path,
    source: &Path,
    cancelled: impl Fn() -> bool,
) -> Result<(), StorageError> {
    use rustix::fs::{Mode, OFlags};
    let name = relative
        .file_name()
        .ok_or(StorageError::Invalid("project sample needs a filename"))?;
    let parent = relative
        .parent()
        .ok_or(StorageError::Invalid("project sample needs a parent"))?;
    let dir_fd = open_sample_directory_at(stage_fd, parent)?;
    let source_meta = fs::symlink_metadata(source)?;
    if source_meta.file_type().is_symlink() || !source_meta.is_file() {
        return Err(StorageError::Invalid(
            "generated sample is not a regular file",
        ));
    }
    let mut input = open_regular_sample(source)?;
    let len = input.metadata()?.len();
    match crate::files::retry_eintr(|| {
        rustix::fs::openat(
            &dir_fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
    }) {
        Ok(existing_fd) => {
            let existing_file = File::from(existing_fd);
            let existing_meta = existing_file.metadata()?;
            if existing_meta.is_file()
                && existing_meta.len() == len
                && same_bytes(&mut input, existing_file, &cancelled)?
            {
                return Ok(());
            }
            return Err(StorageError::Invalid(
                "project sample name is already in use",
            ));
        }
        Err(rustix::io::Errno::NOENT) => {}
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::ISDIR) => {
            return Err(StorageError::Invalid(
                "project sample name is already in use",
            ));
        }
        Err(error) => return Err(io::Error::from(error).into()),
    }
    let mut staged = None;
    for _ in 0..32 {
        let serial = NEXT_STAGE.fetch_add(1, Relaxed);
        let temp_name = format!(".hex-r-{}-{serial}", std::process::id());
        match crate::files::retry_eintr(|| {
            rustix::fs::openat(
                &dir_fd,
                temp_name.as_str(),
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )
        }) {
            Ok(fd) => {
                staged = Some((temp_name, File::from(fd)));
                break;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
    let (temp_name, mut file) = staged.ok_or(StorageError::Invalid(
        "could not reserve sample staging filename",
    ))?;
    copy_sample(&input, &mut file, &cancelled)?;
    file.sync_all()?;
    check_cancelled(&cancelled)?;
    let _published = publication::publish_new_isolated_at(&dir_fd, &mut file, &temp_name, name)?;
    drop(file);
    crate::files::retry_eintr(|| rustix::fs::fsync(&dir_fd)).map_err(io::Error::from)?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn save_document_at(
    stage_fd: &OwnedFd,
    final_path: &Path,
    doc_name: &std::ffi::OsStr,
    project: &Project,
) -> Result<SaveNewOutcome, StorageError> {
    use rustix::fs::{Mode, OFlags};
    if crate::project_name::check(final_path).is_err() {
        return Err(StorageError::Invalid(
            "project name is too long to keep recovery files beside it; choose a shorter name",
        ));
    }
    let bytes = crate::encode(project)?;
    let mut staged = None;
    for _ in 0..32 {
        let serial = NEXT_STAGE.fetch_add(1, Relaxed);
        let temp_name = format!(".hex-pending-{}-{serial}", std::process::id());
        match crate::files::retry_eintr(|| {
            rustix::fs::openat(
                stage_fd,
                temp_name.as_str(),
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_bits_truncate(0o600),
            )
        }) {
            Ok(fd) => {
                staged = Some((temp_name, File::from(fd)));
                break;
            }
            Err(rustix::io::Errno::EXIST) => {}
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
    let (temp_name, mut file) = staged.ok_or(StorageError::Invalid(
        "could not reserve project temporary file",
    ))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let published =
        publication::publish_new_isolated_at(stage_fd, &mut file, &temp_name, doc_name)?;
    drop(file);
    let retained_stage = published
        .staging_remains()
        .then(|| PathBuf::from(&temp_name));
    let warning = crate::files::retry_eintr(|| rustix::fs::fsync(stage_fd))
        .map_err(io::Error::from)
        .err()
        .map(|source| ReplaceWarning {
            operation: "synchronize the project staging directory",
            source,
        });
    Ok(SaveNewOutcome {
        path: final_path.to_path_buf(),
        token: crate::files::FileToken::from_encoded(bytes.into(), project),
        warning,
        retained_stage,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn verify_stage_entry_identity(custody: &StageCustody) -> Result<(), StorageError> {
    use rustix::fs::{AtFlags, FileType};
    let stat = crate::files::retry_eintr(|| {
        rustix::fs::statat(
            &custody.parent_fd,
            custody.stage_name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
    })
    .map_err(io::Error::from)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory
        || stat_identity(&stat) != custody.identity
    {
        return Err(StorageError::Invalid(
            "project staging directory identity changed; refusing publication to preserve unrelated contents",
        ));
    }
    Ok(())
}

#[cfg(any(test, not(any(target_os = "linux", target_os = "macos"))))]
pub(super) fn reserve_stage(parent: &Path) -> io::Result<PathBuf> {
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    for _ in 0..32 {
        let serial = NEXT_STAGE.fetch_add(1, Relaxed);
        let stage = parent.join(format!(".hex-project-{}-{serial}", std::process::id()));
        match builder.create(&stage) {
            Ok(()) => return Ok(stage),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(
        "could not reserve a project staging folder",
    ))
}
