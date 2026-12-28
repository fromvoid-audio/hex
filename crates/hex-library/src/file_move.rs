//! File and folder operations issued by the browser's control worker.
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
    rename_exclusive(source, destination)
}

/// Rename a real folder in its parent. Never merge with an existing directory.
pub fn rename_folder(
    source: &Path,
    destination: PathBuf,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    if source.parent() != destination.parent() || destination.file_name().is_none() {
        return Err(io::Error::other("choose a name in the same folder"));
    }
    check_unreferenced_folder(source, protected)?;
    rename_exclusive(source, destination)
}

fn rename_exclusive(source: &Path, destination: PathBuf) -> io::Result<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        renameat_with(CWD, source, CWD, &destination, RenameFlags::NOREPLACE)?;
        Ok(destination)
    }
    #[cfg(windows)]
    if fs::symlink_metadata(source)?.is_dir() {
        // A directory rename on Windows cannot replace an existing directory.
        if destination.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(source, &destination)?;
        return Ok(destination);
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

/// Reject roots, symbolic links and folders containing a protected path.
/// Check both the path as referenced and its target through any links.
fn check_unreferenced_folder(
    source: &Path,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<()> {
    if source.file_name().is_none() || !fs::symlink_metadata(source)?.is_dir() {
        return Err(io::Error::other(
            "choose a folder, not a link or volume root",
        ));
    }
    let root = source.canonicalize()?;
    for path in protected {
        if path.starts_with(source) || path.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
            return Err(io::Error::other(
                "this folder is in use by the browser or open project",
            ));
        }
    }
    Ok(())
}

/// Ask the system to trash this folder. Never fall back to permanent deletion.
pub fn trash_folder(source: &Path, protected: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
    check_unreferenced_folder(source, protected)?;
    let path = std::path::absolute(source)?;
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("/usr/bin/trash")
        .arg(path)
        .output();
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("/usr/bin/gio")
        .args(["trash", "--"])
        .arg(path)
        .output();
    #[cfg(windows)]
    let result = {
        use std::os::windows::process::CommandExt;
        let system = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
        // Pass the path as data, never interpolate a file name into a command.
        std::process::Command::new(PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .creation_flags(0x08000000)
            .env("HEX_TRASH_DIRECTORY", path)
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($env:HEX_TRASH_DIRECTORY, 'OnlyErrorDialogs', 'SendToRecycleBin', 'ThrowException')"])
            .output()
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let result: io::Result<std::process::Output> = Err(io::ErrorKind::Unsupported.into());
    if result.is_ok_and(|out| out.status.success()) {
        Ok(())
    } else {
        Err(io::Error::other(
            "could not move the folder to the system trash",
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
    fn folder_edits_protect_references_and_preserve_contents_on_collision() {
        let root = TestTempDir::new("hex-browser-folder-edit");
        let source = root.join("kit");
        let target = root.join("beats");
        fs::create_dir(&source).unwrap();
        let media = source.join("kick.wav");
        fs::write(&media, b"beat").unwrap();
        let alias = root.join("sample.wav");
        std::os::unix::fs::symlink(&media, &alias).unwrap();
        assert!(check_unreferenced_folder(&source, [alias]).is_err());
        assert!(trash_folder(&source, [media.clone()]).is_err());
        assert!(rename_folder(&source, target.clone(), [media.clone()]).is_err());
        fs::create_dir(&target).unwrap();
        assert_eq!(
            rename_folder(&source, target.clone(), [])
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(media).unwrap(), b"beat");
        let link = root.join("link");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert!(check_unreferenced_folder(&link, []).is_err());
        let destination = root.join("drums");
        assert_eq!(
            rename_folder(&source, destination.clone(), []).unwrap(),
            destination
        );
        assert_eq!(fs::read(destination.join("kick.wav")).unwrap(), b"beat");
    }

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
