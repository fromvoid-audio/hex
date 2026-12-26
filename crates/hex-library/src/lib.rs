//! # Purpose
//! Own bounded folder listings and a persistent derived sample-discovery catalog while preserving
//! original paths.
//!
//! # Dependencies
//! Filesystem/catalog work runs on control workers. Exclusive moves and nonblocking sample opens use rustix
//! on macOS and Linux. macOS catalog scans also use it to identify and enumerate open directories.
//!
//! # Does not own
//! Does not decode audio, mutate projects, navigate UI or perform callback work. Catalog records
//! do not establish media readiness or source custody.

pub mod boundary;
pub mod catalog;
pub mod file_move;

use std::{
    borrow::Cow,
    cmp::Ordering,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
};

/// Maximum entries returned after stable sorting.
pub const MAX_RETAINED_ENTRIES: usize = 2_048;
/// Maximum directory entries inspected in a single scan.
pub const MAX_ENUMERATED_ENTRIES: usize = 8_192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    WaveAudio,
    Project,
    DevicePreset,
    DevicePackage,
    LibraryItem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryEntry {
    /// Original filesystem display name. Presentation code decides its casing.
    pub name: String,
    /// Original path, kept intact for later import/open operations.
    pub path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryListing {
    pub directory: PathBuf,
    pub entries: Vec<LibraryEntry>,
    pub enumerated_entries: usize,
    pub truncated: bool,
}

#[derive(Debug)]
pub enum ScanError {
    ReadDirectory { path: PathBuf, source: io::Error },
    ReadEntry { path: PathBuf, source: io::Error },
    ReadFileType { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadDirectory { path, source } => {
                write!(f, "could not read {}: {source}", path.display())
            }
            Self::ReadEntry { path, source } => {
                write!(
                    f,
                    "could not inspect an entry in {}: {source}",
                    path.display()
                )
            }
            Self::ReadFileType { path, source } => {
                write!(f, "could not inspect {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for ScanError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReadDirectory { source, .. }
            | Self::ReadEntry { source, .. }
            | Self::ReadFileType { source, .. } => Some(source),
        }
    }
}

impl ScanError {
    /// True when the OS denied read access (`ErrorKind::PermissionDenied`, e.g. macOS TCC `EPERM`).
    pub fn is_permission_denied(&self) -> bool {
        let source = match self {
            Self::ReadDirectory { source, .. }
            | Self::ReadEntry { source, .. }
            | Self::ReadFileType { source, .. } => source,
        };
        source.kind() == io::ErrorKind::PermissionDenied
    }

    /// Short display text that never rewrites or exposes the original path.
    pub fn user_message(&self) -> &'static str {
        let source = match self {
            Self::ReadDirectory { source, .. }
            | Self::ReadEntry { source, .. }
            | Self::ReadFileType { source, .. } => source,
        };
        match source.kind() {
            io::ErrorKind::NotFound => "folder no longer exists",
            io::ErrorKind::PermissionDenied => "folder access denied",
            _ => match self {
                Self::ReadDirectory { .. } => "could not read folder",
                Self::ReadEntry { .. } => "could not finish folder listing",
                Self::ReadFileType { .. } => "could not inspect folder item",
            },
        }
    }
}

/// Enumerates one folder without recursing and returns directories, supported
/// audio files (`.wav`, `.rf64`, `.bw64`, `.aif`, `.aiff`, `.aifc`, `.flac`),
/// Hex projects (`.hex`), device packages (`.hexdevice`), and device presets
/// (`.hexchain`, `.hexpreset` or legacy `.hex-device-preset.json`).
///
/// Hidden entries are excluded. Enumeration stops after [`MAX_ENUMERATED_ENTRIES`];
/// retained entries are sorted case-insensitively with directories first, then
/// capped at [`MAX_RETAINED_ENTRIES`].
pub fn scan_directory(directory: impl AsRef<Path>) -> Result<DirectoryListing, ScanError> {
    let directory = directory.as_ref().to_path_buf();
    let read_dir = fs::read_dir(&directory).map_err(|source| ScanError::ReadDirectory {
        path: directory.clone(),
        source,
    })?;
    let mut entries = Vec::new();
    let mut enumerated_entries = 0;
    let mut iterator = read_dir;

    while enumerated_entries < MAX_ENUMERATED_ENTRIES {
        let Some(item) = iterator.next() else {
            break;
        };
        let item = item.map_err(|source| ScanError::ReadEntry {
            path: directory.clone(),
            source,
        })?;
        enumerated_entries += 1;
        let name = item.file_name();
        if is_hidden(&name) {
            continue;
        }
        let file_type = item.file_type().map_err(|source| ScanError::ReadFileType {
            path: item.path(),
            source,
        })?;
        let extension = Path::new(&name).extension();
        let kind = if file_type.is_dir() {
            EntryKind::Directory
        } else if file_type.is_file() && is_supported_audio_extension(extension) {
            EntryKind::WaveAudio
        } else if file_type.is_file()
            && extension.is_some_and(|ext| {
                ext.eq_ignore_ascii_case("hexclip") || ext.eq_ignore_ascii_case("hextrack")
            })
        {
            EntryKind::LibraryItem
        } else if file_type.is_file() && is_project(extension) {
            EntryKind::Project
        } else if file_type.is_file()
            && extension.is_some_and(|ext| ext.eq_ignore_ascii_case("hexdevice"))
        {
            EntryKind::DevicePackage
        } else if file_type.is_file()
            && (extension.is_some_and(|ext| {
                ext.eq_ignore_ascii_case("hexpreset") || ext.eq_ignore_ascii_case("hexchain")
            }) || name
                .as_encoded_bytes()
                .ends_with(b".hex-device-preset.json"))
        {
            EntryKind::DevicePreset
        } else {
            continue;
        };
        entries.push(LibraryEntry {
            name: display_name(name),
            path: item.path(),
            kind,
        });
    }

    sort_first_entries(&mut entries, MAX_RETAINED_ENTRIES, false);
    let enumeration_truncated = if enumerated_entries == MAX_ENUMERATED_ENTRIES {
        iterator
            .next()
            .transpose()
            .map_err(|source| ScanError::ReadEntry {
                path: directory.clone(),
                source,
            })?
            .is_some()
    } else {
        false
    };
    let truncated = entries.len() > MAX_RETAINED_ENTRIES || enumeration_truncated;
    entries.truncate(MAX_RETAINED_ENTRIES);
    entries.shrink_to(MAX_RETAINED_ENTRIES);
    Ok(DirectoryListing {
        directory,
        entries,
        enumerated_entries,
        truncated,
    })
}

fn is_hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

fn display_name(name: OsString) -> String {
    name.into_string()
        .unwrap_or_else(|name| name.to_string_lossy().into_owned())
}

/// Supported audio file extensions recognized by folder scans and the sample catalog.
pub fn is_supported_audio_extension(extension: Option<&OsStr>) -> bool {
    extension.is_some_and(|ext| {
        ext.eq_ignore_ascii_case("wav")
            || ext.eq_ignore_ascii_case("rf64")
            || ext.eq_ignore_ascii_case("bw64")
            || ext.eq_ignore_ascii_case("aif")
            || ext.eq_ignore_ascii_case("aiff")
            || ext.eq_ignore_ascii_case("aifc")
            || ext.eq_ignore_ascii_case("flac")
    })
}

fn is_wav(extension: Option<&OsStr>) -> bool {
    is_supported_audio_extension(extension)
}

fn is_project(extension: Option<&OsStr>) -> bool {
    extension.is_some_and(|extension| extension.eq_ignore_ascii_case("hex"))
}

/// Fold display names once, leaving original names and native paths untouched.
/// `with_path` adds the catalog's native-path tie break; folder ties retain input order.
fn sort_entries(entries: &mut [LibraryEntry], with_path: bool) {
    sort_first_entries(entries, entries.len(), with_path);
}

/// Put the first `limit` entries of the full stable ordering at the front.
/// Folder scans discard the remaining suffix. Catalogs retain every entry.
fn sort_first_entries(entries: &mut [LibraryEntry], limit: usize, with_path: bool) {
    type Key<'a> = (u8, Cow<'a, str>, usize);
    if limit == 0 || entries.len() < 2 {
        return;
    }
    let rank = |kind| match kind {
        EntryKind::Directory => 0_u8,
        EntryKind::WaveAudio
        | EntryKind::Project
        | EntryKind::DevicePreset
        | EntryKind::LibraryItem
        | EntryKind::DevicePackage => 1,
    };
    let mut keys: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let name = &entry.name;
            let folded = if name
                .bytes()
                .all(|b| b.is_ascii() && !b.is_ascii_uppercase())
            {
                Cow::Borrowed(name.as_str())
            } else {
                Cow::Owned(name.to_lowercase())
            };
            (rank(entry.kind), folded, index)
        })
        .collect();
    let compare = |a: &Key, b: &Key| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| entries[a.2].name.cmp(&entries[b.2].name))
            .then_with(|| {
                if with_path {
                    entries[a.2].path.cmp(&entries[b.2].path)
                } else {
                    Ordering::Equal
                }
            })
            .then_with(|| a.2.cmp(&b.2))
    };
    if keys.len() > limit {
        if keys.is_sorted_by(|a, b| compare(a, b).is_le()) {
            return;
        }
        if keys.is_sorted_by(|a, b| compare(a, b).is_ge()) {
            drop(keys);
            entries.reverse();
            return;
        }
        // The original index breaks every tie, including across the cutoff.
        keys.select_nth_unstable_by(limit, compare);
        keys.truncate(limit);
    }
    keys.sort_by(compare);
    // Release the borrowed names before moving entries into their sorted slots.
    let mut order: Vec<_> = keys.into_iter().map(|(_, _, index)| index).collect();
    // Swaps displace earlier originals;
    // their processed indices redirect to the slot now containing that original.
    // Following those redirects always reaches an unprocessed slot in bounds.
    for i in 0..order.len() {
        let mut index = order[i];
        while index < i {
            index = order[index];
        }
        order[i] = index;
        entries.swap(i, index);
    }
}

#[cfg(test)]
pub(crate) mod test_temp;

#[cfg(test)]
mod tests {
    use super::{EntryKind, MAX_ENUMERATED_ENTRIES, MAX_RETAINED_ENTRIES, scan_directory};
    use crate::test_temp::TestTempDir;
    use std::fs;

    #[cfg(unix)]
    #[test]
    fn native_filename_filters_preserve_ascii_rules_around_non_utf8_bytes() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

        let name = OsStr::from_bytes(b"MiX\xff.WaV");
        assert!(!super::is_hidden(name));
        assert!(super::is_supported_audio_extension(
            Path::new(name).extension()
        ));
        assert_eq!(super::display_name(name.to_owned()), "MiX�.WaV");
        assert!(super::is_hidden(OsStr::from_bytes(b".\xff.WaV")));
        assert!(!super::is_supported_audio_extension(Some(
            OsStr::from_bytes(b"wa\xff")
        )));
        assert!(!super::is_project(Some(OsStr::from_bytes(b"he\xff"))));
    }

    struct Fixture(TestTempDir);

    impl Fixture {
        fn new() -> Self {
            Self(TestTempDir::new("hex-library-test"))
        }
        fn file(&self, name: &str) {
            fs::write(self.0.join(name), []).expect("write fixture file");
        }
        fn directory(&self, name: &str) {
            fs::create_dir(self.0.join(name)).expect("create fixture folder");
        }
    }

    #[test]
    fn lists_case_preserved_wav_names_and_folders_first_in_stable_order() {
        let fixture = Fixture::new();
        fixture.directory("zFolder");
        fixture.directory("Alpha");
        fixture.file("mixB.WAV");
        fixture.file("mixA.wav");
        fixture.file("notes.txt");
        fixture.file("notes.json");
        fixture.file("warm.hex-device-preset.json");
        fixture.file("wide.hexpreset");
        fixture.file("zoo.HEXCHAIN");
        fixture.file("zz.hexdevice");
        fixture.file("My Set.HEX");
        fixture.file(".hidden.wav");

        let listing = scan_directory(&fixture.0).expect("scan");
        assert_eq!(
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            [
                "Alpha",
                "zFolder",
                "mixA.wav",
                "mixB.WAV",
                "My Set.HEX",
                "warm.hex-device-preset.json",
                "wide.hexpreset",
                "zoo.HEXCHAIN",
                "zz.hexdevice",
            ]
        );
        assert_eq!(listing.entries[0].kind, EntryKind::Directory);
        assert_eq!(listing.entries[2].kind, EntryKind::WaveAudio);
        assert_eq!(listing.entries[5].kind, EntryKind::DevicePreset);
        assert_eq!(listing.entries[6].kind, EntryKind::DevicePreset);
        assert_eq!(listing.entries[7].kind, EntryKind::DevicePreset);
        assert_eq!(listing.entries[8].kind, EntryKind::DevicePackage);
        assert_eq!(listing.entries[3].path, fixture.0.join("mixB.WAV"));
    }

    #[test]
    fn lists_editable_clips_and_tracks_with_their_original_paths() {
        let f = Fixture::new();
        f.file("pad.HEXCLIP");
        f.file("drums.hextrack");
        let files = scan_directory(&f.0).unwrap().entries;
        assert_eq!(
            files.iter().map(|e| &e.path).collect::<Vec<_>>(),
            [&f.0.join("drums.hextrack"), &f.0.join("pad.HEXCLIP")]
        );
    }

    #[test]
    fn reports_missing_and_denied_directory_errors() {
        let missing = TestTempDir::path_only("hex-library-missing");
        let error = scan_directory(&missing).expect_err("missing folder must fail");
        assert!(error.to_string().contains("could not read"));
        assert_eq!(error.user_message(), "folder no longer exists");
        assert!(!error.is_permission_denied());

        let denied = super::ScanError::ReadDirectory {
            path: missing.to_path_buf(),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        };
        assert!(denied.is_permission_denied());
        assert_eq!(denied.user_message(), "folder access denied");
    }

    #[test]
    fn caps_enumeration_and_keeps_listing_bounds() {
        let fixture = Fixture::new();
        for index in 0..MAX_RETAINED_ENTRIES {
            fixture.file(&format!("{index:04}.wav"));
        }
        let exact = scan_directory(&fixture.0).unwrap();
        assert_eq!(exact.entries.len(), MAX_RETAINED_ENTRIES);
        assert!(!exact.truncated);

        fixture.file("extra.wav");
        let retained = scan_directory(&fixture.0).unwrap();
        assert_eq!(retained.enumerated_entries, MAX_RETAINED_ENTRIES + 1);
        assert!(retained.truncated);
        assert_eq!(retained.entries, exact.entries);
        assert!(retained.entries.capacity() <= MAX_RETAINED_ENTRIES);

        // Hidden entries count towards enumeration without triggering the
        // retained-row limit, so only iterator lookahead can flag overflow.
        fs::rename(fixture.0.join("extra.wav"), fixture.0.join(".extra")).unwrap();
        for index in MAX_RETAINED_ENTRIES + 1..MAX_ENUMERATED_ENTRIES {
            fixture.file(&format!(".{index}"));
        }
        let full = scan_directory(&fixture.0).unwrap();
        assert_eq!(full.enumerated_entries, MAX_ENUMERATED_ENTRIES);
        assert!(!full.truncated);
        assert_eq!(full.entries, exact.entries);

        fixture.file(".overflow");
        let capped = scan_directory(&fixture.0).unwrap();
        assert_eq!(capped.enumerated_entries, MAX_ENUMERATED_ENTRIES);
        assert!(capped.truncated);

        // Whichever entry is skipped, a full page of audio must now fit.
        fs::rename(fixture.0.join(".extra"), fixture.0.join("extra.wav")).unwrap();
        let both = scan_directory(&fixture.0).unwrap();
        assert_eq!(both.enumerated_entries, MAX_ENUMERATED_ENTRIES);
        assert!(both.truncated);
        assert_eq!(both.entries.len(), MAX_RETAINED_ENTRIES);
        assert!(both.entries.capacity() <= MAX_RETAINED_ENTRIES);
    }

    #[test]
    fn discovers_rf64_bw64_aiff_aifc_and_flac_alongside_wav_and_hex() {
        let fixture = Fixture::new();
        fixture.file("a.wav");
        fixture.file("b.RF64");
        fixture.file("c.bw64");
        fixture.file("d.aif");
        fixture.file("e.AIFF");
        fixture.file("f.aifc");
        fixture.file("g.FLAC");
        fixture.file("h.hex");
        fixture.file("ignore.txt");

        let listing = scan_directory(&fixture.0).expect("scan");
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "a.wav", "b.RF64", "c.bw64", "d.aif", "e.AIFF", "f.aifc", "g.FLAC", "h.hex"
            ]
        );
        for entry in &listing.entries[..7] {
            assert_eq!(entry.kind, EntryKind::WaveAudio);
        }
        assert_eq!(listing.entries[7].kind, EntryKind::Project);
    }
}
