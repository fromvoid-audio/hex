//! Explicit ownership of one acquired advisory lock, retaining its stable inode.
use super::{LOCK_MAGIC, basename, parent};
use crate::{JournalChange, StorageError};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    path::Path,
};

pub(super) struct SlotLock {
    file: File,
    held: bool,
}

/// Stable sibling for the journal's advisory lock.
pub fn journal_lock_path(path: &Path) -> Result<std::path::PathBuf, StorageError> {
    Ok(parent(path).join(format!("{}.lock", basename(path)?)))
}

pub(super) fn lock_slot(path: &Path) -> Result<SlotLock, StorageError> {
    acquire_with(path, |_| Ok(()), SlotLock::unlock)
}

pub(super) fn acquire_with(
    path: &Path,
    acquired: impl FnOnce(&File) -> io::Result<()>,
    release: impl FnOnce(&File) -> io::Result<()>,
) -> Result<SlotLock, StorageError> {
    let lock = journal_lock_path(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(&lock) {
        Ok(file) => file,
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(StorageError::Invalid(
                "journal lock must be a regular non-symbolic file",
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(StorageError::Invalid(
            "journal lock must be a regular non-symbolic file",
        ));
    }
    fs2::FileExt::try_lock_exclusive(&file)?;
    // Never release a lock this operation did not successfully acquire.
    let mut guard = SlotLock { file, held: true };
    let validation = (|| {
        acquired(&guard.file)?;
        let locked_meta = guard.file.metadata()?;
        if !locked_meta.is_file() || !matches!(locked_meta.len(), 0 | 16) {
            return Err(StorageError::Invalid(
                "journal lock must be a regular non-symbolic file",
            ));
        }
        let current = std::fs::symlink_metadata(&lock)?;
        if current.file_type().is_symlink() || !current.is_file() {
            return Err(StorageError::Invalid(
                "journal lock must be a regular non-symbolic file",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if locked_meta.dev() != current.dev() || locked_meta.ino() != current.ino() {
                return Err(StorageError::Invalid(
                    "journal lock must be a regular non-symbolic file",
                ));
            }
        }
        if locked_meta.len() == 16 {
            let mut magic = [0; 8];
            guard.file.read_exact(&mut magic)?;
            if &magic != LOCK_MAGIC {
                return Err(StorageError::Invalid(
                    "unrecognized journal generation lock",
                ));
            }
        }
        Ok(())
    })();
    match validation {
        Ok(()) => Ok(guard),
        Err(error) => guard.finish_with(path, JournalChange::Unchanged, Err(error), release),
    }
}

impl SlotLock {
    pub(super) fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }
    pub(super) fn unlock(file: &File) -> io::Result<()> {
        fs2::FileExt::unlock(file)
    }

    pub(super) fn finish_with<T>(
        mut self,
        path: &Path,
        change: JournalChange,
        result: Result<T, StorageError>,
        release: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<T, StorageError> {
        match release(&self.file) {
            Ok(()) => {
                self.held = false;
                result
            }
            Err(source) => Err(StorageError::JournalLockRelease {
                path: path.to_path_buf(),
                change,
                operation_error: result.err().map(Box::new),
                source,
            }),
        }
    }
}

impl Drop for SlotLock {
    fn drop(&mut self) {
        if self.held {
            // Unwinding or checked-release failure: best effort only, never unlink.
            let _ = Self::unlock(&self.file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn slot_lock_refuses_symlinks_and_directories_via_nofollow_open() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.hex");
        let lock_path = journal_lock_path(&target).unwrap();

        let decoy = dir.path().join("decoy.txt");
        std::fs::write(&decoy, b"untouched").unwrap();
        std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
        assert!(matches!(lock_slot(&target), Err(StorageError::Invalid(_))));
        assert_eq!(std::fs::read(&decoy).unwrap(), b"untouched");

        std::fs::remove_file(&lock_path).unwrap();
        std::fs::create_dir(&lock_path).unwrap();
        assert!(lock_slot(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn slot_lock_rejects_replaced_inode_and_invalid_length_post_lock() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("song.hex");
        let lock_path = journal_lock_path(&target).unwrap();

        // Replace the lock file inode after opening/locking via the test hook.
        let replaced = acquire_with(
            &target,
            |_| {
                std::fs::remove_file(&lock_path)?;
                std::fs::write(&lock_path, b"")
            },
            SlotLock::unlock,
        );
        assert!(matches!(replaced, Err(StorageError::Invalid(_))));

        // Invalid non-0/non-16 length is rejected post-lock.
        std::fs::write(&lock_path, b"12345").unwrap();
        assert!(matches!(lock_slot(&target), Err(StorageError::Invalid(_))));
    }
}
