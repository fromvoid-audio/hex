//! File and folder operations issued by the browser's control worker.
use std::{
    collections::HashSet,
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

/// Check the entire selection before moving it. If an exclusive rename races
/// another writer, reverse completed moves without replacing any new files.
pub fn move_files(
    moves: &[(PathBuf, PathBuf)],
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<()> {
    check_unreferenced_files(moves.iter().map(|(source, _)| source.as_path()), protected)?;
    let mut targets = HashSet::new();
    for (_, destination) in moves {
        if !targets.insert(destination) || destination.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    for (index, (source, destination)) in moves.iter().enumerate() {
        if let Err(error) = rename_exclusive(source, destination.clone()) {
            let mut restored = true;
            for (previous, moved) in moves[..index].iter().rev() {
                restored &= rename_exclusive(moved, previous.clone()).is_ok();
            }
            return Err(if restored {
                error
            } else {
                io::Error::other("some files moved · check both folders before trying again")
            });
        }
    }
    Ok(())
}

/// Move or rename a real folder. Never merge with an existing directory.
pub fn rename_folder(
    source: &Path,
    destination: PathBuf,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    let root = check_unreferenced_folder(source, protected)?;
    let parent = destination
        .parent()
        .filter(|_| destination.file_name().is_some())
        .ok_or_else(|| io::Error::other("choose a destination folder"))?;
    if parent.canonicalize()?.starts_with(root) {
        return Err(io::Error::other("cannot move a folder inside itself"));
    }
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
) -> io::Result<PathBuf> {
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
    Ok(root)
}

/// Ask the system to trash this folder. Never fall back to permanent deletion.
pub fn trash_folder(source: &Path, protected: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
    check_unreferenced_folder(source, protected)?;
    trash(source)
}

/// Move a regular file to the system trash unless the open document uses it.
pub fn trash_file(source: &Path, protected: impl IntoIterator<Item = PathBuf>) -> io::Result<()> {
    check_unreferenced_file(source, protected)?;
    trash(source)
}

fn trash(source: &Path) -> io::Result<()> {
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
            .env("HEX_TRASH_ENTRY", path)
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference='Stop'; Add-Type -AssemblyName Microsoft.VisualBasic; if ([System.IO.Directory]::Exists($env:HEX_TRASH_ENTRY)) { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($env:HEX_TRASH_ENTRY, 'OnlyErrorDialogs', 'SendToRecycleBin', 'ThrowException') } else { [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($env:HEX_TRASH_ENTRY, 'OnlyErrorDialogs', 'SendToRecycleBin', 'ThrowException') }"])
            .output()
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let result: io::Result<std::process::Output> = Err(io::ErrorKind::Unsupported.into());
    if result.is_ok_and(|out| out.status.success()) {
        Ok(())
    } else {
        Err(io::Error::other(
            "could not move the item to the system trash",
        ))
    }
}

/// Check browser mutations against the open project's file references on a worker.
pub fn check_unreferenced_file(
    source: &Path,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<()> {
    check_unreferenced_files([source], protected)
}

fn check_unreferenced_files<'a>(
    sources: impl IntoIterator<Item = &'a Path>,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<()> {
    let mut protected = protected.into_iter().peekable();
    let mut entries = HashSet::new();
    for source in sources {
        if !fs::symlink_metadata(source)?.is_file() {
            return Err(io::Error::other("source is no longer a regular file"));
        }
        if protected.peek().is_some() {
            entries.insert(source.to_owned());
            entries.insert(fs::canonicalize(source)?);
        }
    }
    // Resolve each project reference once even when dragging many samples.
    if protected.any(|reference| {
        entries.contains(&reference)
            || fs::canonicalize(reference).is_ok_and(|path| entries.contains(&path))
    }) {
        return Err(io::Error::other("the open project uses this file"));
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;

    #[test]
    fn a_failed_batch_restores_preceding_files_and_keeps_protected_files() {
        let root = TestTempDir::new("hex-browser-file-batch");
        let first = root.join("first.wav");
        let second = root.join("second.wav");
        fs::write(&first, b"one").unwrap();
        fs::write(&second, b"two").unwrap();
        let moves = [
            (first.clone(), root.join("new.wav")),
            (second.clone(), root.join("missing/new.wav")),
        ];
        assert!(move_files(&moves, [second.clone()]).is_err());
        assert!(move_files(&moves, []).is_err());
        assert_eq!(fs::read(first).unwrap(), b"one");
        assert_eq!(fs::read(second).unwrap(), b"two");
        assert!(!root.join("new.wav").exists());
    }

    #[test]
    fn folder_move_preserves_contents_and_rejects_children_and_collisions() {
        let root = TestTempDir::new("hex-browser-folder-move");
        let source = root.join("kit");
        let target = root.join("destination");
        fs::create_dir_all(source.join("sub")).unwrap();
        fs::create_dir_all(target.join("kit")).unwrap();
        fs::write(source.join("sample.wav"), b"beat").unwrap();
        let alias = root.join("link");
        std::os::unix::fs::symlink(source.join("sub"), &alias).unwrap();
        assert!(rename_folder(&source, alias.join("kit"), []).is_err());
        assert_eq!(
            rename_folder(&source, target.join("kit"), [])
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_dir(target.join("kit")).unwrap();
        assert!(rename_folder(&source, target.join("kit"), [source.join("sample.wav")]).is_err());
        rename_folder(&source, target.join("kit"), []).unwrap();
        assert_eq!(fs::read(target.join("kit/sample.wav")).unwrap(), b"beat");
    }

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
        assert!(trash_file(&media, [media.clone()]).is_err());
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
