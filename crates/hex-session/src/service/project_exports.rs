//! Project-local copies run on the export worker after the requested publication.
//! A relative, atomically replaced pointer survives moving the whole project.
use super::{DocumentHandle, ExportFormat, ExportSignal};
use hex_storage::{open_regular_nofollow, project_folder, sync_directory};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;

const EXPORTS: &str = "exports";
const LATEST: &str = ".hex-latest";
const MAX_NAME: u64 = 255;

enum Output {
    Mix,
    Tracks,
    Stems(Vec<String>),
}

pub(super) struct ProjectCopy {
    root: PathBuf,
    identity: Arc<project_folder::RootIdentity>,
    output: Output,
    extension: &'static str,
}

impl ProjectCopy {
    pub(super) fn capture(
        document: &DocumentHandle,
        signal: &ExportSignal,
        format: ExportFormat,
    ) -> Option<Self> {
        let identity = document.root_identity.clone()?;
        let output = match signal {
            ExportSignal::Main => Output::Mix,
            ExportSignal::CapturedMix(_) => Output::Tracks,
            ExportSignal::Stems(stems) => Output::Stems(
                stems
                    .iter()
                    .map(|stem| hex_export::stem_file_name(stem, format))
                    .collect(),
            ),
        };
        Some(Self {
            root: document.path.parent()?.to_owned(),
            identity,
            output,
            extension: format.extension(),
        })
    }

    pub(super) fn store(self, source: &Path) -> io::Result<()> {
        if !self.identity.matches(&self.root)? || !project_folder::is_root(&self.root)? {
            return Err(io::Error::other("the original project folder has moved"));
        }
        let directory = self.root.join(EXPORTS);
        match fs::create_dir(&directory) {
            Ok(()) => sync_directory(&self.root)?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        real_directory(&directory)?;
        let in_place = source.parent().is_some_and(|parent| {
            parent == directory || hex_storage::same_existing_file(parent, &directory)
        });
        if let Output::Stems(names) = self.output {
            if !in_place && !hex_storage::same_existing_file(source, &directory) {
                real_directory(source)?;
                let folder = unique_destination(&directory, source.file_name(), "", |path| {
                    fs::create_dir(path)
                })?;
                for name in names {
                    let staged = stage_copy(&source.join(&name), &folder)?;
                    staged.persist_noclobber(folder.join(name))?;
                }
                sync_directory(&folder)?;
                sync_directory(&directory)?;
            }
            return Ok(());
        }
        let copy = if in_place {
            source.to_owned()
        } else {
            let mut staged = Some(stage_copy(source, &directory)?);
            let suffix = format!(".{}", self.extension);
            let path = unique_destination(&directory, source.file_stem(), &suffix, |path| {
                // Retry a collision with the same staged audio, without re-reading it.
                let file = staged
                    .take()
                    .ok_or_else(|| io::Error::other("export copy was already published"))?;
                match file.persist_noclobber(path) {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        staged = Some(error.file);
                        Err(error.error)
                    }
                }
            })?;
            sync_directory(&directory)?;
            path
        };
        if matches!(self.output, Output::Mix) {
            let name = copy
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|name| valid_name(name))
                .ok_or_else(|| io::Error::other("invalid project preview name"))?;
            let marker = directory.join(LATEST);
            // Never replace a directory, link or unrelated malformed record.
            read_marker(&marker)?;
            let mut next = NamedTempFile::new_in(&directory)?;
            next.write_all(name.as_bytes())?;
            next.as_file().sync_all()?;
            next.persist(marker)?;
            sync_directory(&directory)?;
        }
        Ok(())
    }
}

fn real_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other("expected a real export directory"))
    }
}

fn stage_copy(source: &Path, directory: &Path) -> io::Result<NamedTempFile> {
    let (mut input, before) = open_regular_nofollow(source)?;
    let mut staged = NamedTempFile::new_in(directory)?;
    let written = io::copy(
        &mut Read::by_ref(&mut input).take(before.len()),
        &mut staged,
    )?;
    let after = input.metadata()?;
    if written != before.len()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(io::Error::other("the exported audio changed while copying"));
    }
    staged.as_file().sync_all()?;
    Ok(staged)
}

fn unique_destination(
    directory: &Path,
    stem: Option<&std::ffi::OsStr>,
    extension: &str,
    mut publish: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let stem = stem
        .and_then(|s| s.to_str())
        .filter(|s| !s.starts_with('.') && !s.contains(['\\', ':']) && s.len() <= 220)
        .unwrap_or("export");
    for version in 1..=10_000 {
        let name = if version == 1 {
            format!("{stem}{extension}")
        } else {
            format!("{stem} ({version}){extension}")
        };
        let path = directory.join(name);
        match publish(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("no unused project export name"))
}

fn valid_name(name: &str) -> bool {
    let path = Path::new(name);
    name.len() <= MAX_NAME as usize
        && path.file_name() == Some(name.as_ref())
        && !name.contains(['/', '\\', ':'])
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav") || e.eq_ignore_ascii_case("flac"))
}

fn read_marker(marker: &Path) -> io::Result<Option<String>> {
    let (file, _) = match open_regular_nofollow(marker) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut name = String::new();
    file.take(MAX_NAME + 1).read_to_string(&mut name)?;
    if !valid_name(&name) {
        return Err(io::Error::other("invalid project preview reference"));
    }
    Ok(Some(name))
}

/// Resolve the last complete Main Mix on a background thread. Plain folders
/// and projects with no surviving preview have no audition source.
pub fn latest_project_mix(root: &Path) -> io::Result<Option<PathBuf>> {
    fn resolve(root: &Path) -> io::Result<Option<PathBuf>> {
        real_directory(root)?;
        if !project_folder::is_root(root)? {
            return Ok(None);
        }
        let directory = root.join(EXPORTS);
        real_directory(&directory)?;
        let Some(name) = read_marker(&directory.join(LATEST))? else {
            return Ok(None);
        };
        let path = directory.join(name);
        open_regular_nofollow(&path)?;
        Ok(Some(path))
    }
    match resolve(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_relative_bounded_and_confined_to_a_marked_project() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("song");
        let exports = root.join(EXPORTS);
        fs::create_dir_all(&exports).unwrap();
        let marker = exports.join(LATEST);
        fs::write(exports.join("mix.wav"), b"mix").unwrap();
        fs::write(&marker, "mix.wav").unwrap();
        assert_eq!(latest_project_mix(&root).unwrap(), None);
        fs::write(root.join(".hex-project"), []).unwrap();
        assert_eq!(
            latest_project_mix(&root).unwrap(),
            Some(exports.join("mix.wav"))
        );
        for invalid in ["../mix.wav", "/mix.wav", "folder\\mix.wav", "file.hex", ""] {
            fs::write(&marker, invalid).unwrap();
            assert!(latest_project_mix(&root).is_err());
        }
        fs::write(&marker, format!("{}.wav", "x".repeat(256))).unwrap();
        assert!(latest_project_mix(&root).is_err());
        fs::write(&marker, "missing.wav").unwrap();
        assert_eq!(latest_project_mix(&root).unwrap(), None);
        fs::write(&marker, "mix.wav").unwrap();
        let moved = temp.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        assert_eq!(
            latest_project_mix(&moved).unwrap(),
            Some(moved.join("exports/mix.wav"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn redirected_exports_cannot_receive_copies_or_supply_preview_audio() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("song");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(".hex-project"), []).unwrap();
        let mix = temp.path().join("mix.wav");
        fs::write(&mix, b"mix").unwrap();
        let identity = project_folder::RootIdentity::for_document(&root.join("song.hex"))
            .unwrap()
            .unwrap();
        let target = ProjectCopy {
            identity: Arc::new(identity),
            root: root.clone(),
            output: Output::Mix,
            extension: "wav",
        };
        symlink(temp.path(), root.join(EXPORTS)).unwrap();
        assert!(target.store(&mix).is_err());
        assert!(!temp.path().join(LATEST).exists());
        assert!(latest_project_mix(&root).is_err());
    }
}
