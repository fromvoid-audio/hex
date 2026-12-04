//! Header-only, advisory timing for control-side external file previews.
use crate::{ImportError, MAX_RESIDENT_HEADER_COUNT, file_identity, media};
use std::path::Path;

/// Source frames and sample rate, without decoding or requiring random access.
/// Import must independently validate the file and its payload before publication.
pub fn source_duration(path: &Path) -> Result<(u64, u32), ImportError> {
    source_duration_with_limits(path, u64::MAX, MAX_RESIDENT_HEADER_COUNT)
}

/// Inspect timing within the caller's encoded byte and container header limits.
/// A compressed WAV's frame count excludes padding in its final block.
pub fn source_duration_with_limits(
    path: &Path,
    max_file_bytes: u64,
    max_header_count: usize,
) -> Result<(u64, u32), ImportError> {
    let (mut file, before) = file_identity::open_source(path)?;
    if before.len() > max_file_bytes {
        return Err(ImportError::LimitExceeded("input bytes"));
    }
    let identity =
        file_identity::Observation::of(&before)
            .identity()
            .ok_or(ImportError::Invalid(
                "audio source has no modification time",
            ))?;
    let layout = media::scan(&mut file, identity.len(), max_header_count)?;
    if file_identity::Observation::of(&file.metadata()?).identity() != Some(identity) {
        return Err(ImportError::SourceChanged);
    }
    Ok((layout.frames(), layout.sample_rate()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_wav_timing_excludes_block_padding_and_bad_sources_fail() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in ["adpcm_ima_wav-1.wav", "adpcm_ms-2.wav"] {
            let path = fixtures.join(name);
            let len = path.metadata().unwrap().len();
            assert_eq!(source_duration(&path).unwrap(), (2200, 48_000));
            assert_eq!(
                source_duration_with_limits(&path, len, 64).unwrap(),
                (2200, 48_000)
            );
            assert!(matches!(
                source_duration_with_limits(&path, len - 1, 64),
                Err(ImportError::LimitExceeded("input bytes"))
            ));
            assert!(matches!(
                source_duration_with_limits(&path, len, 1),
                Err(ImportError::LimitExceeded("chunk headers"))
            ));
        }
        for name in ["README.md", "absent.wav", "."] {
            assert!(source_duration(&fixtures.join(name)).is_err());
        }
    }
}
