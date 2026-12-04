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
    let (file, metadata) = file_identity::open_source(path)?;
    if metadata.len() > max_file_bytes {
        return Err(ImportError::LimitExceeded("input bytes"));
    }
    read_open_duration(
        path,
        file,
        file_identity::Observation::of(&metadata),
        max_header_count,
    )
}

fn read_open_duration(
    path: &Path,
    mut file: std::fs::File,
    before: file_identity::Observation,
    max_header_count: usize,
) -> Result<(u64, u32), ImportError> {
    let identity = before.identity().ok_or(ImportError::Invalid(
        "audio source has no modification time",
    ))?;
    let layout = media::scan(&mut file, identity.len(), max_header_count)?;
    // The open handle can remain unchanged while a link or its parent is replaced.
    before.confirm_path(path)?;
    Ok((layout.frames(), layout.sample_rate()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rebound_audio_link_cannot_publish_the_old_handles_duration() {
        use std::{fs, os::unix::fs::symlink};
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let dir = crate::test_temp::TestTempDir::new("hex-duration-link");
        let path = dir.join("sample.wav");
        symlink(fixtures.join("adpcm_ms-2.wav"), &path).unwrap();
        assert_eq!(source_duration(&path).unwrap(), (2_200, 48_000));
        let (file, before) = file_identity::open_source(&path).unwrap();
        let replacement = dir.join("replacement.wav");
        symlink(fixtures.join("alaw.wav"), &replacement).unwrap();
        fs::rename(replacement, &path).unwrap();
        assert!(matches!(
            read_open_duration(&path, file, file_identity::Observation::of(&before), 64),
            Err(ImportError::SourceChanged)
        ));
        assert_eq!(source_duration(&path).unwrap(), (256, 48_000));
    }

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
