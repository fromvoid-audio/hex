//! Bounded, cancellable whole-file identities for missing-media recovery.
use crate::{
    ImportError,
    file_identity::{Observation, open_source, stable_identity},
};
use hex_project::AssetFingerprint;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

/// Hash the exact bytes of a stable regular audio file without decoding it.
/// Callers own the work budget and check format and timing separately.
pub fn source_file_fingerprint(
    path: &Path,
    max_bytes: u64,
    cancelled: impl FnMut() -> bool,
) -> Result<AssetFingerprint, ImportError> {
    source_file_fingerprint_with_identity(path, max_bytes, cancelled).map(|(digest, _)| digest)
}

/// Return the observation from the same open handle that supplied the bytes.
/// This allows local save preparation to reuse the digest of unchanged media.
pub fn source_file_fingerprint_with_identity(
    path: &Path,
    max_bytes: u64,
    mut cancelled: impl FnMut() -> bool,
) -> Result<(AssetFingerprint, Option<crate::SourceFileIdentity>), ImportError> {
    if cancelled() {
        return Err(ImportError::Cancelled);
    }
    let (mut file, metadata) = open_source(path)?;
    let len = metadata.len();
    if len == 0 || len > max_bytes.min(AssetFingerprint::MAX_BYTE_LEN) {
        return Err(ImportError::LimitExceeded("audio source fingerprint bytes"));
    }
    let before = Observation::of(&metadata);
    let mut remaining = usize::try_from(len)
        .map_err(|_| ImportError::LimitExceeded("audio source fingerprint bytes"))?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    while remaining > 0 {
        if cancelled() {
            return Err(ImportError::Cancelled);
        }
        let count = buffer.len().min(remaining);
        let read = file.read(&mut buffer[..count])?;
        if read == 0 {
            return Err(ImportError::SourceChanged);
        }
        hash.update(&buffer[..read]);
        remaining -= read;
    }
    let identity = stable_identity(
        before,
        Observation::of(&file.metadata()?),
        usize::try_from(len).map_err(|_| ImportError::SourceChanged)?,
    )?;
    before.confirm_path(path)?;
    let digest = AssetFingerprint::new(len, hash.finalize().into())
        .map_err(|error| ImportError::Invalid(error.0))?;
    Ok((digest, identity))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempFile;

    #[test]
    fn exact_fingerprint_survives_rename_and_refuses_a_truncated_budget() {
        let path = TestTempFile::new("source-fingerprint", ".wav");
        let renamed = TestTempFile::new("renamed-fingerprint", ".wav");
        std::fs::write(&path, b"saved file bytes").unwrap();
        let fingerprint = source_file_fingerprint(path.as_ref(), 16, || false).unwrap();
        assert_eq!(fingerprint.byte_len(), 16);
        assert!(matches!(
            source_file_fingerprint(path.as_ref(), 15, || false),
            Err(ImportError::LimitExceeded(_))
        ));
        std::fs::rename(path.as_ref(), renamed.as_ref()).unwrap();
        assert_eq!(
            source_file_fingerprint(renamed.as_ref(), 16, || false).unwrap(),
            fingerprint
        );
        std::fs::write(&renamed, b"same length data").unwrap();
        assert_ne!(
            source_file_fingerprint(renamed.as_ref(), 16, || false).unwrap(),
            fingerprint
        );
    }
}
