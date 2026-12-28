//! All sibling versions share one bounded history of former project roots.
//! Record the current root before the exclusive move so a failed move or crash
//! cannot strand a moved folder without its history. A self-entry is inert.
use super::is_root;
use hex_project::Project;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::fs;
use std::{
    collections::BTreeSet,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

const HISTORY: &str = ".hex-project-roots-v1.json";
const LIMIT: u64 = 65_536;

fn history(root: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let file = match crate::files::open_regular_nofollow(&root.join(HISTORY)) {
        Ok((file, _)) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    let invalid = || io::Error::other("invalid project folder history");
    if bytes.len() > LIMIT as usize {
        return Err(invalid());
    }
    let roots: BTreeSet<PathBuf> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if roots
        .iter()
        .any(|path| !path.is_absolute() || path.file_name().is_none())
    {
        return Err(invalid());
    }
    Ok(roots)
}

/// Move or rename a closed marked folder without replacing an existing entry.
/// Call on a control worker with the open document and all active media paths.
pub fn rename(
    source: &Path,
    destination: PathBuf,
    protected: impl IntoIterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (source, destination, protected);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "exclusive folder rename is unavailable",
        ))
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        if source.file_name().is_none()
            || destination.file_name().is_none()
            || !fs::symlink_metadata(source)?.is_dir()
            || !is_root(source)?
        {
            return Err(io::Error::other("choose a marked hex project folder"));
        }
        let root = source.canonicalize()?;
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::other("choose a destination folder"))?
            .canonicalize()?;
        if parent.starts_with(&root) {
            return Err(io::Error::other("cannot move a project inside itself"));
        }
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(&parent)?.dev() != fs::metadata(&root)?.dev() {
            return Err(io::ErrorKind::CrossesDevices.into());
        }
        for path in protected {
            if path.starts_with(source) || path.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
                return Err(io::Error::other("the open project uses this folder"));
            }
        }
        if destination.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        record_root(source, root, source)?;
        renameat_with(CWD, source, CWD, &destination, RenameFlags::NOREPLACE)?;
        Ok(destination)
    }
}

/// For copies, update only the private staging tree, leaving the original intact.
pub(crate) fn record_root(source: &Path, root: PathBuf, target: &Path) -> io::Result<()> {
    let mut roots = history(target)?;
    roots.insert(std::path::absolute(source)?);
    roots.insert(root);
    let bytes = serde_json::to_vec(&roots)?;
    if bytes.len() > LIMIT as usize {
        return Err(io::Error::other("project folder history is full"));
    }
    let mut temp = tempfile::NamedTempFile::new_in(target)?;
    io::Write::write_all(&mut temp, &bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(target.join(HISTORY))?;
    Ok(())
}

/// Keep raw decoding and file tokens byte-exact. Only path-aware opens can
/// rebase legacy absolute paths. Never guess from a basename or search outside
/// the folder. Ordinary relative references need no history.
pub(crate) fn resolve(document: &Path, project: Project) -> io::Result<Project> {
    let Some(root) = document.parent() else {
        return Ok(project);
    };
    if !project.assets().any(|a| a.path().is_absolute())
        || !root.join(HISTORY).exists()
        || !is_root(root)?
    {
        return Ok(project);
    }
    let roots = history(root)?;
    let mut paths = Vec::new();
    for asset in project.assets() {
        let path = asset.path();
        let Some(relative) = path
            .ancestors()
            .find(|parent| roots.contains(*parent))
            .and_then(|parent| path.strip_prefix(parent).ok())
        else {
            continue;
        };
        if relative.file_name().is_some()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            && !path.try_exists()?
            && root.join(relative).is_file()
        {
            paths.push((asset.id(), relative.to_owned()));
        }
    }
    project.with_asset_paths(paths).map_err(io::Error::other)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use hex_project::{ClipCommand, Command, Editor};

    #[test]
    fn refuses_unmarked_folders_and_preserves_unreadable_history() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("old");
        let new = temp.path().join("new");
        fs::create_dir(&old).unwrap();
        assert!(rename(&old, new.clone(), []).is_err());
        fs::write(old.join(super::super::MARKER), []).unwrap();
        fs::write(old.join(HISTORY), b"unrecognized").unwrap();
        assert!(rename(&old, new.clone(), []).is_err());
        assert_eq!(fs::read(old.join(HISTORY)).unwrap(), b"unrecognized");
        assert!(!new.exists());
    }

    #[test]
    fn versions_share_rename_history_without_rewriting_documents() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let old = base.join("song");
        let intermediate = base.join("mix");
        let new = base.join("releases/final");
        fs::create_dir(base.join("releases")).unwrap();
        fs::create_dir_all(old.join("samples/kit")).unwrap();
        fs::write(old.join(super::super::MARKER), []).unwrap();
        let relative = Path::new("samples/kit/kick.wav");
        fs::write(old.join(relative), b"local").unwrap();
        let external = base.join("kick.wav");
        fs::write(&external, b"external").unwrap();
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        for path in [old.join(relative), relative.into(), external.clone()] {
            editor
                .execute(Command::from(ClipCommand::ImportAudioTrack {
                    path,
                    name: "kick".into(),
                    sample_rate: 48_000,
                    frames: 48_000,
                }))
                .unwrap();
        }
        let bytes = crate::encode(editor.project()).unwrap();
        for name in ["song.hex", "song_b1.hex"] {
            fs::write(old.join(name), &bytes).unwrap();
        }
        assert!(rename(&old, intermediate.clone(), [old.join(relative)]).is_err());
        assert!(rename(&old, intermediate.clone(), [old.join("song.hex")]).is_err());
        fs::create_dir(&new).unwrap();
        assert_eq!(
            rename(&old, new.clone(), []).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_dir(&new).unwrap();
        rename(&old, intermediate.clone(), []).unwrap();
        let history_before = fs::read(intermediate.join(HISTORY)).unwrap();
        assert!(rename(&intermediate, intermediate.join("samples/child"), []).is_err());
        assert_eq!(
            fs::read(intermediate.join(HISTORY)).unwrap(),
            history_before
        );
        rename(&intermediate, new.clone(), []).unwrap();
        for name in ["song.hex", "song_b1.hex"] {
            let path = new.join(name);
            let (project, token) = crate::load_with_token(&path).unwrap();
            assert!(token.matches_slice(&bytes));
            assert_eq!(project, crate::load(&path).unwrap());
            let paths: Vec<_> = project.assets().map(|a| new.join(a.path())).collect();
            assert_eq!(
                paths,
                [new.join(relative), new.join(relative), external.clone()]
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }
}
