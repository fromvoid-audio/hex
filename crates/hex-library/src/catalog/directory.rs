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
        if let Ok(opened) = open_directory(path).and_then(Self::from_handle) {
            return Ok(opened);
        }
        // Some folders can be identified but not enumerated. Keep reporting
        // access failures at enumeration, including for explicitly chosen roots.
        Ok((fs::canonicalize(path)?, Self::default()))
    }

    #[cfg(target_os = "macos")]
    fn from_handle(fd: OwnedFd) -> io::Result<(PathBuf, Self)> {
        let name = getpath(&fd)?;
        let identity = PathBuf::from(OsString::from_vec(name.into_bytes()));
        Ok((identity, Self { handle: Some(fd) }))
    }

    pub(super) fn resume(self, _identity: PathBuf, path: &Path) -> io::Result<(PathBuf, Self)> {
        #[cfg(target_os = "macos")]
        if self.handle.is_some() {
            return Ok((_identity, self));
        }
        // A path-only enumeration must refresh its identity before it reopens.
        Self::identify(path)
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

pub(super) struct SampleFile {
    pub file: Option<fs::File>,
    pub size: u64,
    pub modified_ns: u64,
}

impl SampleFile {
    fn from_metadata(file: Option<fs::File>, metadata: fs::Metadata) -> Self {
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| {
                u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
            });
        Self {
            file,
            size: metadata.len(),
            modified_ns,
        }
    }
}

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

    pub(super) fn kind(&self, _parent: &Entries) -> io::Result<Kind> {
        #[cfg(target_os = "macos")]
        {
            native_kind(self.0.file_type(), || self.stat(_parent))
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.0.file_type().map(Kind::from)
        }
    }

    /// Root aliases are explicit choices. Recursive children are admitted only
    /// as directories from their listed parent, without following a new link.
    pub(super) fn open_child(
        &self,
        _parent: &Entries,
        _path: &Path,
    ) -> io::Result<Option<(PathBuf, Directory)>> {
        #[cfg(target_os = "macos")]
        {
            use rustix::{fs::openat, io::Errno};
            let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY | OFlags::NOFOLLOW;
            match openat(_parent.0.fd()?, self.0.file_name(), flags, Mode::empty()) {
                Ok(fd) => Directory::from_handle(fd).map(Some),
                Err(Errno::NOTDIR | Errno::LOOP) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Directory::identify(_path).map(Some)
        }
    }

    #[cfg(target_os = "macos")]
    fn stat(&self, parent: &Entries) -> io::Result<rustix::fs::Stat> {
        use rustix::fs::{AtFlags, statat};
        Ok(statat(
            parent.0.fd()?,
            self.0.file_name(),
            AtFlags::SYMLINK_NOFOLLOW,
        )?)
    }

    /// The display path may have been redirected since enumeration. Use the
    /// listed parent for reads and for metadata when read access is denied.
    pub(super) fn sample(&self, _parent: &Entries, _path: &Path) -> io::Result<Option<SampleFile>> {
        #[cfg(target_os = "macos")]
        {
            if let Ok((file, metadata)) = super::fingerprint::open_sample_at(
                _parent.0.fd()?,
                self.0.file_name(),
                OFlags::NOFOLLOW,
            ) {
                return Ok(Some(SampleFile::from_metadata(Some(file), metadata)));
            }
            let stat = self.stat(_parent)?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return Ok(None);
            }
            let modified_ns = match (
                u64::try_from(stat.st_mtime),
                u32::try_from(stat.st_mtime_nsec),
            ) {
                (Ok(seconds), Ok(nanos)) if nanos < 1_000_000_000 => seconds
                    .saturating_mul(1_000_000_000)
                    .saturating_add(u64::from(nanos)),
                _ => 0,
            };
            Ok(Some(SampleFile {
                file: None,
                size: u64::try_from(stat.st_size).map_err(io::Error::other)?,
                modified_ns,
            }))
        }
        #[cfg(not(target_os = "macos"))]
        {
            match super::fingerprint::open_sample_file(_path) {
                Ok((file, metadata)) => Ok(Some(SampleFile::from_metadata(Some(file), metadata))),
                Err(_) => Ok(Some(SampleFile::from_metadata(None, self.0.metadata()?))),
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn native_kind(
    kind: FileType,
    stat: impl FnOnce() -> io::Result<rustix::fs::Stat>,
) -> io::Result<Kind> {
    let kind = if kind == FileType::Unknown {
        FileType::from_raw_mode(stat()?.st_mode)
    } else {
        kind
    };
    Ok(match kind {
        FileType::Directory => Kind::Directory,
        FileType::RegularFile => Kind::File,
        _ => Kind::Other,
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::{collections::BTreeMap, os::unix::fs::symlink};

    fn inventory(opened: Directory, path: &Path) -> BTreeMap<OsString, Kind> {
        let mut entries = opened.entries(path).unwrap();
        let mut result = BTreeMap::new();
        while let Some(entry) = entries.next() {
            let entry = entry.unwrap();
            let kind = entry.kind(&entries).unwrap();
            assert_eq!(
                native_kind(FileType::Unknown, || entry.stat(&entries)).unwrap(),
                kind
            );
            result.insert(entry.name().into_owned(), kind);
        }
        result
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
