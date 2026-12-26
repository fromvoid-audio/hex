//! Version 1 of standalone clips and tracks. A 16-byte header identifies the
//! kind, project rate and preview frame count (little-endian u32). Up to four
//! seconds of interleaved stereo PCM16 precede a canonical project document.
//! Audition needs only the prefix, even if the media library is offline.
//! Other container versions are refused. Project migrations stay in the
//! ordinary decoder, and opening never rewrites either file.
use crate::{FileToken, StorageError, StorageError::Invalid};
use hex_project::Project;
use std::{
    io::{Read, Write},
    path::{Component, Path},
};

const HEADER: usize = 16;
pub const PREVIEW_SECONDS: u32 = 4;
const INVALID: StorageError =
    Invalid("invalid or unsupported library file · save a fresh copy from the original project");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Clip,
    Track,
}

impl Kind {
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        [Self::Clip, Self::Track]
            .into_iter()
            .find(|k| extension.eq_ignore_ascii_case(k.extension()))
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Clip => "hexclip",
            Self::Track => "hextrack",
        }
    }

    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Clip => b"HEXCLP01",
            Self::Track => b"HEXTRK01",
        }
    }

    fn validate(self, project: &Project) -> Result<(), StorageError> {
        let root = project.tracks().first().ok_or(INVALID)?;
        let hierarchy = project.track_hierarchy().map_err(|_| INVALID)?;
        if hierarchy.rows().first().ok_or(INVALID)?.subtree_range().end != project.tracks().len()
            || (self == Self::Clip
                && (root.is_group()
                    || !project.session_cells().is_empty()
                    || root.clips().len() + root.midi_clips().len() != 1))
        {
            return Err(INVALID);
        }
        for asset in project.assets() {
            let mut parts = asset.path().components();
            if parts.next() != Some(Component::Normal(crate::project_folder::SAMPLES.as_ref()))
                || !matches!(parts.next(), Some(Component::Normal(_)))
                || parts.next().is_some()
                || asset.source_fingerprint().is_none()
            {
                return Err(Invalid(
                    "library media must be collected in the adjacent samples folder",
                ));
            }
        }
        Ok(())
    }
}

fn header(path: &Path, mut bytes: &[u8], len: u64) -> Result<(Kind, u32, usize), StorageError> {
    let kind = Kind::from_path(path).ok_or(INVALID)?;
    let mut magic = [0; 8];
    let mut rate = [0; 4];
    let mut frames = [0; 4];
    bytes.read_exact(&mut magic)?;
    bytes.read_exact(&mut rate)?;
    bytes.read_exact(&mut frames)?;
    let rate = u32::from_le_bytes(rate);
    let frames = u32::from_le_bytes(frames);
    if magic != *kind.magic()
        || !hex_lattice_contract::is_supported_device_sample_rate(rate)
        || frames > rate * PREVIEW_SECONDS
        || len > crate::MAX_PROJECT_DOCUMENT_BYTES as u64
        || len <= HEADER as u64 + u64::from(frames) * 4
    {
        return Err(INVALID);
    }
    Ok((kind, rate, frames as usize * 4))
}

/// Publish once, after all media has been collected. An empty preview is
/// permitted for silent material such as a device-only track.
pub fn save_new(path: &Path, project: &Project, frames: &[[f32; 2]]) -> Result<(), StorageError> {
    let kind = Kind::from_path(path).ok_or(INVALID)?;
    kind.validate(project)?;
    let rate = project.sample_rate();
    if frames.len() > (rate * PREVIEW_SECONDS) as usize {
        return Err(Invalid("library preview too long"));
    }
    let mut prefix = Vec::with_capacity(HEADER + frames.len() * 4);
    prefix.extend(kind.magic());
    prefix.extend(rate.to_le_bytes());
    prefix.extend((frames.len() as u32).to_le_bytes());
    for sample in frames.iter().flatten() {
        if !sample.is_finite() {
            return Err(Invalid("invalid sample in library preview"));
        }
        prefix.extend(((sample.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes());
    }
    let document = crate::encode(project)?;
    if document.len() + prefix.len() > crate::MAX_PROJECT_DOCUMENT_BYTES {
        return Err(Invalid("library item too large · save a smaller selection"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(&prefix)?;
    stage.write_all(&document)?;
    stage.as_file().sync_all()?;
    stage.persist_noclobber(path).map_err(|err| err.error)?;
    crate::sync_directory(parent).map_err(|source| StorageError::PublishedButNotDurable {
        path: path.to_owned(),
        operation: "sync library folder",
        source,
    })
}

/// Reads no device states, notes or sample files.
pub fn preview(path: &Path) -> Result<(u32, Vec<[f32; 2]>), StorageError> {
    let (mut file, meta) = crate::open_regular_nofollow(path)?;
    let mut bytes = [0; HEADER];
    file.read_exact(&mut bytes)?;
    let (_, rate, size) = header(path, &bytes, meta.len())?;
    if size == 0 {
        return Err(Invalid("this library item has no preview"));
    }
    let mut pcm = vec![0; size];
    file.read_exact(&mut pcm)?;
    let frames = pcm
        .chunks_exact(4)
        .map(|p| {
            [
                f32::from(i16::from_le_bytes([p[0], p[1]])) / 32767.,
                f32::from(i16::from_le_bytes([p[2], p[3]])) / 32767.,
            ]
        })
        .collect();
    Ok((rate, frames))
}

/// The token protects both the preview and the exact project bytes. Paths
/// remain relative to the file's parent so the whole library can move.
pub fn load_with_token(path: &Path) -> Result<(Project, FileToken), StorageError> {
    let bytes = crate::files::read_document_nofollow(path)?;
    let (kind, rate, size) = header(path, &bytes, bytes.len() as u64)?;
    let decoded = crate::decode_with_metadata(&bytes[HEADER + size..])?;
    if decoded.project.sample_rate() != rate {
        return Err(INVALID);
    }
    kind.validate(&decoded.project)?;
    let token = FileToken::from_decoded(bytes.into(), 0, decoded.version, decoded.capabilities);
    Ok((decoded.project, token))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, test_temp::TempDir};
    use std::fs;

    #[test]
    fn library_item_stores_an_independent_preview_and_protects_the_destination() {
        let dir = TempDir::new("library");
        let path = dir.join("sound.hextrack");
        let mut editor = hex_project::Editor::new(Project::new(48000).unwrap(), 4).unwrap();
        editor
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack { name: "pad".into() },
            ))
            .unwrap();
        let project = editor.project();
        let preview = [[0.5_f32, -0.5], [0.25, 0.75]];
        save_new(&path, project, &preview).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], b"HEXTRK01", "missing standalone file header");
        assert!(bytes.len() > crate::encode(project).unwrap().len() + preview.len() * 4);
        let (loaded, token) = load_with_token(&path).unwrap();
        assert_eq!(&loaded, project);
        token.check_unchanged(&path).unwrap();
        assert!(save_new(&path, project, &[]).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(save_new(&dir.join("empty.hexclip"), project, &[]).is_err());
        let mut damaged = bytes.clone();
        damaged[HEADER + 8] = 0;
        fs::write(&path, &damaged).unwrap();
        assert!(token.check_unchanged(&path).is_err());
        assert!(load_with_token(&path).is_err());
        let (rate, actual) = super::preview(&path).unwrap();
        assert_eq!(rate, 48000);
        assert_eq!(actual.len(), preview.len());
        for (a, b) in actual.iter().flatten().zip(preview.iter().flatten()) {
            assert!((a - b).abs() <= 1.0 / 32767.);
        }
        for index in [0, 11, 15] {
            let mut invalid = bytes.clone();
            invalid[index] = 255;
            fs::write(&path, invalid).unwrap();
            assert!(super::preview(&path).is_err());
            assert!(load_with_token(&path).is_err());
        }
        for length in [0, 15, 16, 24] {
            fs::write(&path, &bytes[..length]).unwrap();
            assert!(super::preview(&path).is_err());
            assert!(load_with_token(&path).is_err());
        }
    }
}
