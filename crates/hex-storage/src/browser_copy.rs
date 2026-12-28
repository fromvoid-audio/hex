//! Worker-only copies. Assemble one item privately and publish at an unused name.
use crate::{files::open_regular_nofollow, project_folder, publication};
use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

/// Duplicate beside the source or paste into another directory. A stale selection
/// must still have its expected type. Links and special files are never copied.
pub fn copy_browser_entry(source: &Path, directory: &Path, folder: bool) -> io::Result<PathBuf> {
    let name = source
        .file_name()
        .ok_or_else(|| io::Error::other("missing file name"))?;
    let kind = fs::symlink_metadata(source)?;
    let unchanged = if folder {
        kind.is_dir()
    } else {
        kind.is_file()
    };
    if !unchanged || !fs::symlink_metadata(directory)?.is_dir() {
        return Err(io::Error::other("file or folder changed"));
    }
    if folder
        && directory
            .canonicalize()?
            .starts_with(source.canonicalize()?)
    {
        return Err(io::Error::other("cannot copy a folder inside itself"));
    }
    let stage = tempfile::tempdir_in(directory)?;
    let entry = stage.path().join("entry");
    if folder {
        copy_tree(source, &entry)?;
    } else {
        copy_file(source, &entry)?;
    }
    for count in 0..=u32::MAX {
        let target = if count == 0 {
            directory.join(name)
        } else {
            directory.join(copy_name(Path::new(name), folder, count))
        };
        // The exclusive publication below also handles a concurrent creator.
        if target.try_exists()? {
            continue;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let result = publication::rename_exclusive(&entry, &target);
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = if folder {
            publication::rename_directory_exclusive(&entry, &target)
        } else {
            publication::publish_new(&entry, &target).map(|_| ())
        };
        match result {
            Ok(()) => return Ok(target),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no unused copy name"))
}

fn copy_name(name: &Path, folder: bool, count: u32) -> OsString {
    let mut stem = name.as_os_str().to_owned();
    let mut suffix = OsString::new();
    if !folder && let Some(extension) = name.extension() {
        stem = name.file_stem().unwrap_or_default().to_owned();
        if extension.eq_ignore_ascii_case("json")
            && let Some(ext) = Path::new(&stem).extension()
            && ext.eq_ignore_ascii_case("hex-device-preset")
        {
            suffix.push(".");
            suffix.push(ext);
            stem = Path::new(&stem).file_stem().unwrap_or_default().to_owned();
        }
        suffix.push(".");
        suffix.push(extension);
    }
    stem.push(" copy");
    if count > 1 {
        stem.push(format!(" {count}"));
    }
    stem.push(suffix);
    stem
}

fn copy_file(source: &Path, target: &Path) -> io::Result<()> {
    let (mut original, metadata) = open_regular_nofollow(source)?;
    let mut output = File::create_new(target)?;
    if io::copy(&mut original, &mut output)? != metadata.len() {
        return Err(io::Error::other("source changed while copying"));
    }
    output.sync_all()
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    let mut pending = vec![(source.to_owned(), target.to_owned())];
    while let Some((from, to)) = pending.pop() {
        if !fs::symlink_metadata(&from)?.is_dir() {
            return Err(io::Error::other("source folder changed"));
        }
        fs::create_dir(&to)?;
        for child in fs::read_dir(&from)? {
            let child = child?;
            let dest = to.join(child.file_name());
            let kind = child.file_type()?;
            if kind.is_dir() {
                pending.push((child.path(), dest));
            } else if kind.is_file() {
                copy_file(&child.path(), &dest)?;
            } else {
                return Err(io::Error::other("cannot copy links or special files"));
            }
        }
        if project_folder::is_root(&to)? {
            project_folder::record_root(&from, from.canonicalize()?, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_keep_extensions_and_never_clobber_existing_names() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();
        let file = directory.join("sound.hex-device-preset.json");
        fs::write(&file, b"source").unwrap();
        let first = directory.join("sound copy.hex-device-preset.json");
        fs::write(&first, b"keep").unwrap();
        let copy = copy_browser_entry(&file, directory, false).unwrap();
        assert_eq!(copy, directory.join("sound copy 2.hex-device-preset.json"));
        assert_eq!(fs::read(copy).unwrap(), b"source");
        assert_eq!(fs::read(first).unwrap(), b"keep");
        assert!(copy_browser_entry(&file, directory, true).is_err());
    }

    #[test]
    fn project_copy_records_its_prior_root_only_in_the_copy() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("kit.one");
        let project = folder.join("set");
        fs::create_dir_all(project.join("samples")).unwrap();
        fs::write(project.join(".hex-project"), []).unwrap();
        fs::write(project.join("samples/sound.wav"), b"audio").unwrap();
        assert!(copy_browser_entry(&folder, &project, true).is_err());
        let target = copy_browser_entry(&folder, temp.path(), true).unwrap();
        assert_eq!(target, temp.path().join("kit.one copy"));
        let history = ".hex-project-roots-v1.json";
        assert!(!project.join(history).exists());
        let roots: Vec<PathBuf> =
            serde_json::from_slice(&fs::read(target.join("set").join(history)).unwrap()).unwrap();
        assert!(roots.contains(&project.canonicalize().unwrap()));
        assert_eq!(
            fs::read(target.join("set/samples/sound.wav")).unwrap(),
            b"audio"
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_cannot_escape_the_source_or_leave_a_partial_copy() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("kit");
        fs::create_dir(&source).unwrap();
        std::os::unix::fs::symlink(temp.path(), source.join("loop")).unwrap();
        assert!(copy_browser_entry(&source, temp.path(), true).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }
}
