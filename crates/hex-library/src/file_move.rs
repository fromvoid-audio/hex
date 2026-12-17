//! Single-file moves issued by the browser's control worker.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Move a regular file into an existing directory, preserving its native name.
/// Refuse the directory entry used by an open document or media reference,
/// including a reference through a symbolic link. A separately named hard link
/// can move without removing the referenced entry. All filesystem checks run on
/// the control worker. An exclusive rename preserves both paths on collision.
pub fn move_file(
    source: &Path,
    directory: &Path,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("missing file name"))?;
    move_file_to(source, directory.join(name), protected)
}

/// Move or rename one regular file to an exact path with the same protection
/// and no-replacement guarantees as [`move_file`].
pub fn move_file_to(
    source: &Path,
    destination: PathBuf,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    check_unreferenced_file(source, protected)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, source, CWD, &destination, RenameFlags::NOREPLACE)?;
        Ok(destination)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "exclusive move to {} is unsupported on this platform",
                destination.display()
            ),
        ))
    }
}

/// Check browser mutations against the open project's file references on a worker.
pub fn check_unreferenced_file(
    source: &Path,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<()> {
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(io::Error::other("source is no longer a regular file"));
    }
    let mut protected = protected.into_iter().peekable();
    if protected.peek().is_some() {
        let source_entry = fs::canonicalize(source)?;
        if protected.any(|reference| {
            reference == source
                || fs::canonicalize(reference).is_ok_and(|entry| entry == source_entry)
        }) {
            return Err(io::Error::other("the open project uses this file"));
        }
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;

    #[test]
    fn protects_referenced_entries_through_links_and_allows_separate_hard_links() {
        let root = TestTempDir::new("hex-browser-protected-file-move");
        let source = root.join("Source.WAV");
        let reference = root.join("project-media.wav");
        let separate = root.join("separate.wav");
        let folder = root.join("kits");
        fs::create_dir(&folder).unwrap();
        fs::write(&source, b"original").unwrap();
        std::os::unix::fs::symlink(&source, &reference).unwrap();
        fs::hard_link(&source, &separate).unwrap();
        let error = move_file(&source, &folder, [reference.clone()]).unwrap_err();
        assert_eq!(error.to_string(), "the open project uses this file");
        assert!(!folder.join("Source.WAV").exists());
        assert_eq!(fs::read(&reference).unwrap(), b"original");
        assert_eq!(
            move_file(&separate, &folder, [reference.clone()]).unwrap(),
            folder.join("separate.wav")
        );
        assert_eq!(fs::read(reference).unwrap(), b"original");
    }

    #[test]
    fn moves_the_original_name_and_refuses_to_replace_other_entries() {
        let root = TestTempDir::new("hex-browser-file-move");
        let source = root.join("Kick.WAV");
        let folder = root.join("kits");
        let destination = folder.join("Kick.WAV");
        fs::create_dir(&folder).unwrap();
        fs::write(&source, b"one").unwrap();
        assert_eq!(move_file(&source, &folder, []).unwrap(), destination);
        assert!(!source.exists());
        fs::write(&source, b"two").unwrap();
        assert_eq!(
            move_file(&source, &folder, []).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"two");
        assert_eq!(fs::read(destination).unwrap(), b"one");
        assert!(move_file(&folder, &root, []).is_err());
    }
}
