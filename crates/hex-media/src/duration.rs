//! Header-only, advisory timing for control-side external file previews.
use crate::{ImportError, MAX_RESIDENT_HEADER_COUNT, file_identity, media};
use std::path::Path;

/// Source frames and sample rate, without decoding or requiring random access.
/// Import must independently validate the file and its payload before publication.
pub fn source_duration(path: &Path) -> Result<(u64, u32), ImportError> {
    let (mut file, before) = file_identity::open_source(path)?;
    let layout = media::scan(&mut file, before.len(), MAX_RESIDENT_HEADER_COUNT)?;
    file_identity::check_metadata(&file, before.len(), before.modified()?)?;
    Ok((layout.frames(), layout.sample_rate()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_wav_timing_excludes_block_padding_and_bad_sources_fail() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        for name in ["adpcm_ima_wav-1.wav", "adpcm_ms-2.wav"] {
            assert_eq!(
                source_duration(&fixtures.join(name)).unwrap(),
                (2200, 48_000)
            );
        }
        for name in ["README.md", "absent.wav", "."] {
            assert!(source_duration(&fixtures.join(name)).is_err());
        }
    }
}
