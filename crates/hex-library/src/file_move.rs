//! Single-file moves issued by the browser's control worker.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Move a regular file into an existing directory, preserving its native name.
/// An exclusive rename leaves both paths intact on collision or across volumes.
pub fn move_file(source: &Path, directory: &Path) -> io::Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("missing file name"))?;
    if !fs::symlink_metadata(source)?.is_file() {
        return Err(io::Error::other("source is no longer a regular file"));
    }
    let destination = directory.join(name);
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

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;

    #[test]
    fn moves_the_original_name_and_refuses_to_replace_other_entries() {
        let root = TestTempDir::new("hex-browser-file-move");
        let source = root.join("Kick.WAV");
        let folder = root.join("kits");
        let destination = folder.join("Kick.WAV");
        fs::create_dir(&folder).unwrap();
        fs::write(&source, b"one").unwrap();
        assert_eq!(move_file(&source, &folder).unwrap(), destination);
        assert!(!source.exists());
        fs::write(&source, b"two").unwrap();
        assert_eq!(
            move_file(&source, &folder).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&source).unwrap(), b"two");
        assert_eq!(fs::read(destination).unwrap(), b"one");
        assert!(move_file(&folder, &root).is_err());
    }
}
