//! Directory identity and enumeration for a catalog scan.
use std::{
    borrow::Cow,
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};
#[cfg(target_os = "macos")]
use {
    rustix::{
        fd::OwnedFd,
        fs::{Dir as ReadDir, DirEntry, FileType, Mode, OFlags, getpath, open},
    },
    std::{
        ffi::OsString,
        os::unix::ffi::{OsStrExt, OsStringExt},
    },
};

#[cfg(not(target_os = "macos"))]
use std::fs::{DirEntry, ReadDir};

#[derive(Default)]
pub(super) struct Directory {
    #[cfg(target_os = "macos")]
    handle: Option<OwnedFd>,
}

impl Directory {
    pub(super) fn identify(path: &Path) -> io::Result<(PathBuf, Self)> {
        #[cfg(target_os = "macos")]
        {
            let handle = open_directory(path).ok();
            let identity = handle
                .as_ref()
                .and_then(|fd| getpath(fd).ok())
                .map(|name| PathBuf::from(OsString::from_vec(name.into_bytes())));
            // A directory can be identifiable even if we cannot read it. Keep
            // reporting enumeration failures at the applicable root or child.
            let identity = match identity {
                Some(identity) => identity,
                None => fs::canonicalize(path)?,
            };
            Ok((identity, Self { handle }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok((fs::canonicalize(path)?, Self::default()))
        }
    }

    pub(super) fn entries(self, path: &Path) -> io::Result<Entries> {
        #[cfg(target_os = "macos")]
        {
            let fd = match self.handle {
                Some(fd) => fd,
                None => open_directory(path)?,
            };
            Ok(Entries(ReadDir::new(fd)?))
        }
        #[cfg(not(target_os = "macos"))]
        {
            fs::read_dir(path).map(Entries)
        }
    }
}

#[cfg(target_os = "macos")]
fn open_directory(path: &Path) -> io::Result<OwnedFd> {
    Ok(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY,
        Mode::empty(),
    )?)
}

pub(super) struct Entries(ReadDir);
pub(super) struct Entry(DirEntry);

impl Iterator for Entries {
    type Item = io::Result<Entry>;
    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(target_os = "macos")]
        loop {
            match self.0.next()? {
                Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => continue,
                entry => return Some(entry.map(Entry).map_err(Into::into)),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Some(self.0.next()?.map(Entry))
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Directory,
    File,
    Other,
}

impl From<fs::FileType> for Kind {
    fn from(kind: fs::FileType) -> Self {
        if kind.is_dir() {
            Self::Directory
        } else if kind.is_file() {
            Self::File
        } else {
            Self::Other
        }
    }
}

impl Entry {
    pub(super) fn name(&self) -> Cow<'_, OsStr> {
        #[cfg(target_os = "macos")]
        {
            Cow::Borrowed(OsStr::from_bytes(self.0.file_name().to_bytes()))
        }
        #[cfg(not(target_os = "macos"))]
        {
            Cow::Owned(self.0.file_name())
        }
    }

    pub(super) fn kind(&self, _path: &Path) -> io::Result<Kind> {
        #[cfg(target_os = "macos")]
        {
            native_kind(self.0.file_type(), _path)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.0.file_type().map(Kind::from)
        }
    }
}

#[cfg(target_os = "macos")]
fn native_kind(kind: FileType, path: &Path) -> io::Result<Kind> {
    match kind {
        FileType::Directory => Ok(Kind::Directory),
        FileType::RegularFile => Ok(Kind::File),
        FileType::Unknown => fs::symlink_metadata(path).map(|metadata| metadata.file_type().into()),
        _ => Ok(Kind::Other),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::{collections::BTreeMap, os::unix::fs::symlink};

    fn inventory(opened: Directory, path: &Path) -> BTreeMap<OsString, Kind> {
        opened
            .entries(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.name();
                let kind = entry.kind(&path.join(&name)).unwrap();
                (name.into_owned(), kind)
            })
            .collect()
    }

    #[test]
    fn opened_alias_enumerates_the_identified_directory_and_preserves_native_names() {
        let temp = TestTempDir::new("hex-scan-directory");
        let folder = temp.join("actual");
        let alias = temp.join("alias");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(folder.join("kit")).unwrap();
        let wav = OsString::from("Kick-🔊.WAV");
        fs::write(folder.join(&wav), []).unwrap();
        symlink(&wav, folder.join("link")).unwrap();
        symlink(&folder, &alias).unwrap();
        let (identity, opened) = Directory::identify(&alias).unwrap();
        assert_eq!(identity, fs::canonicalize(&folder).unwrap());
        let expected = BTreeMap::from([
            (wav, Kind::File),
            ("kit".into(), Kind::Directory),
            ("link".into(), Kind::Other),
        ]);
        for (name, kind) in &expected {
            assert_eq!(
                native_kind(FileType::Unknown, &alias.join(name)).unwrap(),
                *kind
            );
        }
        let standard: BTreeMap<_, _> = fs::read_dir(&alias)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), Kind::from(entry.file_type().unwrap()))
            })
            .collect();
        assert_eq!(standard, expected);
        assert_eq!(inventory(Directory::default(), &alias), expected);
        assert_eq!(inventory(opened, &alias), expected);

        let (_, held) = Directory::identify(&alias).unwrap();
        let moved = temp.join("moved");
        fs::rename(&folder, &moved).unwrap();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("replacement.wav"), []).unwrap();
        let observed: Vec<_> = held
            .entries(&alias)
            .unwrap()
            .map(|entry| entry.unwrap().name().into_owned())
            .collect();
        assert_eq!(observed.len(), expected.len());
        assert!(observed.iter().all(|name| expected.contains_key(name)));
    }
}
