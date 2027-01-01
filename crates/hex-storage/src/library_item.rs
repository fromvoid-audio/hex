//! Both versions start with a 16-byte header (magic, rate and frame count)
//! and up to four seconds of stereo PCM16. All integers are little-endian.
//! HEXTRK01 and legacy HEXCLP01 end in a project with adjacent samples.
//! HEXCLP02 adds u32 document length and u32 overview bin count, then
//! stereo [min, max] f32 bins, the project and fingerprinted originals.
//! Plain audio bins cover the source. Edited bins cover the prepared clip.
//! Only the metadata is subject to the project size
//! limit. Opening never rewrites older items. Other versions are refused.
mod embedded;
pub use embedded::{Token, sample_name};
const PACKED: &[u8; 8] = b"HEXCLP02";
use crate::{FileToken, StorageError, StorageError::Invalid};
use hex_project::Project;
use std::{
    io::{Read, Write},
    path::{Component, Path},
};

const HEADER: usize = 16;
pub const MAX_OVERVIEW_BINS: usize = 4096;
pub type StereoBin = [[f32; 2]; 2];

fn valid_bin(bin: &StereoBin) -> bool {
    bin.iter()
        .all(|[low, high]| low.is_finite() && high.is_finite() && low <= high)
}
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
                    "invalid library sample reference · save a fresh copy",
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
    let packed = kind == Kind::Clip && magic == *PACKED;
    if (!packed && magic != *kind.magic())
        || !hex_lattice_contract::is_supported_device_sample_rate(rate)
        || frames > rate * PREVIEW_SECONDS
        || (!packed && len > crate::MAX_PROJECT_DOCUMENT_BYTES as u64)
        || len <= HEADER as u64 + u64::from(frames) * 4
    {
        return Err(INVALID);
    }
    Ok((kind, rate, frames as usize * 4))
}

/// Publish once, after all media has been collected. An empty preview is
/// permitted for silent material such as a device-only track.
pub fn save_new(path: &Path, project: &Project, frames: &[[f32; 2]]) -> Result<(), StorageError> {
    let parent = path.parent().ok_or(INVALID)?;
    prepare_new(
        path,
        project,
        frames,
        &[],
        |relative| Ok(parent.join(relative)),
        || false,
    )?
    .publish()
}

/// Stage the complete item before sealing the caller's cancellation control.
/// Clip paths identify originals through the resolver. Tracks use collected media.
pub fn prepare_new<'a>(
    path: &'a Path,
    project: &Project,
    frames: &[[f32; 2]],
    overview: &[StereoBin],
    source: impl Fn(&Path) -> Result<std::path::PathBuf, StorageError>,
    cancelled: impl Fn() -> bool,
) -> Result<Prepared<'a>, StorageError> {
    let kind = Kind::from_path(path).ok_or(INVALID)?;
    kind.validate(project)?;
    let rate = project.sample_rate();
    if frames.len() > (rate * PREVIEW_SECONDS) as usize {
        return Err(Invalid("library preview too long"));
    }
    let mut prefix = Vec::with_capacity(HEADER + frames.len() * 4);
    prefix.extend(if kind == Kind::Clip {
        PACKED
    } else {
        kind.magic()
    });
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
    if kind == Kind::Clip {
        if overview.len() > MAX_OVERVIEW_BINS || !overview.iter().all(valid_bin) {
            return Err(INVALID);
        }
        stage.write_all(&(document.len() as u32).to_le_bytes())?;
        stage.write_all(&(overview.len() as u32).to_le_bytes())?;
        let mut bins = Vec::with_capacity(overview.len() * 16);
        for value in overview.iter().flatten().flatten() {
            bins.extend(value.to_le_bytes());
        }
        stage.write_all(&bins)?;
    }
    stage.write_all(&document)?;
    if kind == Kind::Clip {
        for (relative, expected) in embedded::samples(project)? {
            let path = source(&relative)?;
            let (mut file, meta) = crate::open_regular_nofollow(&path)?;
            if meta.len() != expected.byte_len() {
                return Err(INVALID);
            }
            embedded::copy_verified(&mut file, &mut stage, expected, &cancelled)?;
            if !crate::files::read_still_current(&path, &file, &meta)? {
                return Err(INVALID);
            }
        }
    }
    stage.as_file().sync_all()?;
    Ok(Prepared {
        stage,
        path,
        parent,
    })
}

pub struct Prepared<'a> {
    stage: tempfile::NamedTempFile,
    path: &'a Path,
    parent: &'a Path,
}

impl Prepared<'_> {
    pub fn publish(self) -> Result<(), StorageError> {
        let Self {
            stage,
            path,
            parent,
        } = self;
        stage.persist_noclobber(path).map_err(|err| err.error)?;
        crate::sync_directory(parent).map_err(|source| StorageError::PublishedButNotDurable {
            path: path.to_owned(),
            operation: "sync library folder",
            source,
        })
    }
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

/// Decode only the editable prefix. Verify embedded media with the token
/// before copying or importing, never by falling back to adjacent samples.
pub fn load_with_token(path: &Path) -> Result<(Project, Token), StorageError> {
    let (mut file, meta) = crate::open_regular_nofollow(path)?;
    let mut bytes = vec![0; HEADER];
    file.read_exact(&mut bytes)?;
    let (kind, rate, size) = header(path, &bytes, meta.len())?;
    let packed = &bytes[..8] == PACKED;
    let mut offset = HEADER + size + if packed { 8 } else { 0 };
    bytes.resize(offset, 0);
    file.read_exact(&mut bytes[HEADER..])?;
    let mut overview = Vec::new();
    let length = if packed {
        let length = u32::from_le_bytes(
            bytes[offset - 8..offset - 4]
                .try_into()
                .map_err(|_| INVALID)?,
        ) as usize;
        let count =
            u32::from_le_bytes(bytes[offset - 4..].try_into().map_err(|_| INVALID)?) as usize;
        if count > MAX_OVERVIEW_BINS {
            return Err(INVALID);
        }
        bytes.resize(offset + count * 16, 0);
        file.read_exact(&mut bytes[offset..])?;
        let mut data = &bytes[offset..];
        for _ in 0..count {
            let mut bin = [[0.; 2]; 2];
            for value in bin.iter_mut().flatten() {
                let mut raw = [0; 4];
                data.read_exact(&mut raw)?;
                *value = f32::from_le_bytes(raw);
            }
            if !valid_bin(&bin) {
                return Err(INVALID);
            }
            overview.push(bin);
        }
        offset = bytes.len();
        length
    } else {
        meta.len() as usize - offset
    };
    if length > crate::MAX_PROJECT_DOCUMENT_BYTES - HEADER - size
        || (offset + length) as u64 > meta.len()
    {
        return Err(INVALID);
    }
    bytes.try_reserve_exact(length).map_err(|_| INVALID)?;
    bytes.resize(offset + length, 0);
    file.read_exact(&mut bytes[offset..])?;
    if !crate::files::read_still_current(path, &file, &meta)? {
        return Err(INVALID);
    }
    let decoded = crate::decode_with_metadata(&bytes[offset..])?;
    if decoded.project.sample_rate() != rate {
        return Err(INVALID);
    }
    kind.validate(&decoded.project)?;
    let prefix = FileToken::from_decoded(bytes.into(), 0, decoded.version, decoded.capabilities);
    let token = if packed {
        Token::new(prefix, &decoded.project, meta.len(), overview)?
    } else {
        prefix.into()
    };
    Ok((decoded.project, token))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, test_temp::TempDir};
    use std::fs;

    #[test]
    fn embedded_clip_rejects_bad_lengths_changed_media_and_interrupted_saves() {
        use hex_project::{AssetFingerprint, ClipCommand, Command, Editor};
        use sha2::{Digest, Sha256};
        let dir = TempDir::new("packed-clip");
        let path = dir.join("hit.hexclip");
        let bytes = b"original sample";
        let expected =
            AssetFingerprint::new(bytes.len() as u64, Sha256::digest(bytes).into()).unwrap();
        let relative = Path::new("samples").join(sample_name(Path::new("hit.wav"), expected));
        let sample = dir.join(&relative);
        fs::create_dir(dir.join("samples")).unwrap();
        let mut editor = Editor::new(Project::new(48000).unwrap(), 4).unwrap();
        editor
            .execute(Command::from(ClipCommand::ImportAudioTrack {
                path: relative,
                name: "hit".into(),
                sample_rate: 48000,
                frames: 4,
            }))
            .unwrap();
        let id = editor.project().assets().next().unwrap().id();
        let project = editor
            .project()
            .clone()
            .with_asset_fingerprints([(id, expected)])
            .unwrap();
        fs::write(&sample, b"tampered sample").unwrap();
        assert!(save_new(&path, &project, &[]).is_err());
        fs::write(&sample, bytes).unwrap();
        assert!(prepare_new(&path, &project, &[], &[], |_| Ok(sample.clone()), || true).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        save_new(&path, &project, &[]).unwrap();
        let original = fs::read(&path).unwrap();
        assert!(save_new(&path, &project, &[]).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        let (loaded, token) = load_with_token(&path).unwrap();
        assert_eq!(loaded, project);
        token.check_unchanged(&path).unwrap();
        for length in [0_u32, u32::MAX] {
            let mut bad = original.clone();
            bad[HEADER..HEADER + 4].copy_from_slice(&length.to_le_bytes());
            fs::write(&path, bad).unwrap();
            assert!(load_with_token(&path).is_err());
        }
        fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(load_with_token(&path).is_err());
        let mut extra = original.clone();
        extra.push(0);
        fs::write(&path, extra).unwrap();
        assert!(load_with_token(&path).is_err());
        fs::write(&path, original).unwrap();
        fs::write(&sample, b"do not replace").unwrap();
        assert!(token.restore(&path, Some(dir.path()), || false).is_err());
        assert_eq!(fs::read(sample).unwrap(), b"do not replace");
    }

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
