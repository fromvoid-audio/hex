//! HEXCLP02 stores one original per distinct relative path, sorted by path.
//! The canonical document supplies every length and digest. Never trust a
//! filename from a clip as a destination for an arbitrary file.
use super::{FileToken, INVALID, Invalid, Path, Project, Read, StorageError, Write};
use hex_project::AssetFingerprint;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs::File, io, path::PathBuf};
use tempfile::NamedTempFile;

type Samples = BTreeMap<PathBuf, AssetFingerprint>;

/// Keep portable, content-addressed names for both collected and embedded files.
pub fn sample_name(source: &Path, fingerprint: AssetFingerprint) -> String {
    use std::fmt::Write as _;
    let mut name = String::with_capacity(77);
    for byte in fingerprint.sha256() {
        let _ = write!(name, "{byte:02x}");
    }
    if let Some(ext) = source.extension().and_then(|e| e.to_str()).filter(|ext| {
        !ext.is_empty() && ext.len() <= 12 && ext.bytes().all(|c| c.is_ascii_alphanumeric())
    }) {
        name.push('.');
        name.push_str(&ext.to_ascii_lowercase());
    }
    name
}

pub(super) fn samples(project: &Project) -> Result<Samples, StorageError> {
    let mut samples = Samples::new();
    for asset in project.assets() {
        let fingerprint = asset.source_fingerprint().ok_or(INVALID)?;
        let name = sample_name(asset.path(), fingerprint);
        if asset.path() != Path::new(crate::project_folder::SAMPLES).join(name)
            || samples
                .insert(asset.path().to_owned(), fingerprint)
                .is_some_and(|old| old != fingerprint)
        {
            return Err(INVALID);
        }
    }
    Ok(samples)
}

pub(super) fn copy_verified(
    input: &mut File,
    mut output: impl Write,
    expected: AssetFingerprint,
    cancelled: &impl Fn() -> bool,
) -> Result<(), StorageError> {
    let mut hash = Sha256::new();
    let mut left = expected.byte_len();
    let mut buffer = [0; 32 * 1024];
    while left != 0 {
        if cancelled() {
            return Err(Invalid("library transfer cancelled"));
        }
        let count = left.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..count])?;
        hash.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
        left -= count as u64;
    }
    if <[u8; 32]>::from(hash.finalize()) != expected.sha256() {
        return Err(Invalid(
            "clip sample changed or damaged · save a fresh copy from the original project",
        ));
    }
    Ok(())
}

/// The prefix binds the preview and document. Embedded originals are verified
/// as they stream, so inspecting the clip never retains or reads large samples.
pub struct Token {
    prefix: FileToken,
    embedded: Option<Samples>,
    overview: Vec<super::StereoBin>,
}

impl From<FileToken> for Token {
    fn from(prefix: FileToken) -> Self {
        Self {
            prefix,
            embedded: None,
            overview: Vec::new(),
        }
    }
}

impl Token {
    pub(super) fn new(
        prefix: FileToken,
        project: &Project,
        length: u64,
        overview: Vec<super::StereoBin>,
    ) -> Result<Self, StorageError> {
        let samples = samples(project)?;
        let total = samples
            .values()
            .try_fold(prefix.byte_len() as u64, |sum, s| {
                sum.checked_add(s.byte_len())
            });
        if total != Some(length) {
            return Err(INVALID);
        }
        Ok(Self {
            prefix,
            embedded: Some(samples),
            overview,
        })
    }

    pub fn overview(&self) -> &[super::StereoBin] {
        &self.overview
    }

    pub fn is_embedded(&self) -> bool {
        self.embedded.is_some()
    }

    pub fn check_unchanged(&self, path: &Path) -> Result<(), StorageError> {
        self.restore(path, None, || false)
    }

    /// Check the entire file. When importing, stage verified originals in
    /// the receiving project and reuse only exact, immutable matches.
    pub fn restore(
        &self,
        path: &Path,
        root: Option<&Path>,
        cancelled: impl Fn() -> bool,
    ) -> Result<(), StorageError> {
        let Some(samples) = &self.embedded else {
            return self.prefix.check_unchanged(path);
        };
        let (mut file, meta) = crate::open_regular_nofollow(path)?;
        let size = self.prefix.byte_len();
        if !crate::files::matches_digest((&mut file).take(size as u64), size, self.prefix.sha256())?
        {
            return Err(INVALID);
        }
        for (relative, &expected) in samples {
            let Some(root) = root else {
                copy_verified(&mut file, io::sink(), expected, &cancelled)?;
                continue;
            };
            let directory = crate::project_folder::sample_directory(root, Path::new(""))?;
            let target = root.join(relative);
            if target.try_exists()? {
                copy_verified(&mut file, io::sink(), expected, &cancelled)?;
                let (mut existing, info) = crate::open_regular_nofollow(&target)?;
                if info.len() != expected.byte_len() {
                    return Err(Invalid("clip sample name is already in use"));
                }
                copy_verified(&mut existing, io::sink(), expected, &cancelled)?;
            } else {
                let mut stage = NamedTempFile::new_in(&directory)?;
                copy_verified(&mut file, &mut stage, expected, &cancelled)?;
                stage.as_file().sync_all()?;
                stage.persist_noclobber(target).map_err(|e| e.error)?;
                crate::sync_directory(&directory)?;
            }
        }
        if file.read(&mut [0])? != 0 || !crate::files::read_still_current(path, &file, &meta)? {
            return Err(INVALID);
        }
        Ok(())
    }
}
