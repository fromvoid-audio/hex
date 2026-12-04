//! Resident file decoding under the browser's converted playback length limit.
use crate::{ImportError, Limits, SourceFileIdentity, media, wav, with_source_bytes};
use hex_engine::Audio;
use std::{path::Path, sync::atomic::AtomicBool};

/// Original-rate audio, or validated timing when the converted result cannot fit.
#[derive(Debug)]
pub enum PreviewPcm {
    Decoded(Audio),
    OutputFrameLimit {
        source_frames: u64,
        sample_rate: u32,
    },
}

#[derive(Clone, Copy)]
pub(super) struct OutputLimit {
    rate: u32,
    frames: u64,
}

impl OutputLimit {
    pub(super) fn refusal(self, source_frames: u64, sample_rate: u32) -> Option<PreviewPcm> {
        hex_project::converted_frame_count(source_frames, sample_rate, self.rate)
            .is_ok_and(|frames| frames > self.frames)
            .then_some(PreviewPcm::OutputFrameLimit {
                source_frames,
                sample_rate,
            })
    }
}

/// Read a complete file under the hard source limits. For resident ADPCM,
/// validate every encoded block before refusing the converted length without
/// reserving PCM. Both outcomes refer to the same checked file identity.
pub fn decode_audio_file_for_preview(
    path: &Path,
    limits: Limits,
    output_rate: u32,
    max_output_frames: u64,
    cancel: &AtomicBool,
) -> Result<(PreviewPcm, Option<SourceFileIdentity>), ImportError> {
    let limit = OutputLimit {
        rate: output_rate,
        frames: max_output_frames,
    };
    with_source_bytes(path, limits, cancel, |bytes| {
        if matches!(bytes.get(..4), Some(b"RIFF" | b"RF64" | b"BW64")) {
            wav::decode_for_preview(bytes, limits.max_frames, limit, cancel)
        } else {
            let (audio, rate, frames) =
                media::decode(bytes, limits.max_frames, limits.max_frames, cancel)?;
            Ok(limit
                .refusal(frames as u64, rate)
                .unwrap_or(PreviewPcm::Decoded(audio)))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempFile;
    use std::{fs, path::PathBuf};

    #[test]
    fn validated_duration_refusal_keeps_identity_and_invalid_block_errors() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let cancel = AtomicBool::new(false);
        for (name, header_field, invalid, message) in [
            (
                "adpcm_ima_wav-1.wav",
                2,
                89,
                "invalid ima adpcm block header",
            ),
            (
                "adpcm_ms-2.wav",
                1,
                255,
                "invalid microsoft adpcm predictor",
            ),
        ] {
            let mut bytes = fs::read(fixtures.join(name)).unwrap();
            let path = TestTempFile::write("preview-adpcm", ".wav", &bytes);
            let limits = Limits::new(bytes.len(), 2_200);
            let decode =
                |limit| decode_audio_file_for_preview(&path, limits, 96_000, limit, &cancel);
            let (refusal, identity) = decode(4_399).unwrap();
            assert!(matches!(
                refusal,
                PreviewPcm::OutputFrameLimit {
                    source_frames: 2_200,
                    sample_rate: 48_000
                }
            ));
            assert_eq!(identity, SourceFileIdentity::observe(&path).unwrap());
            let (PreviewPcm::Decoded(audio), _) = decode(4_400).unwrap() else {
                panic!("exact fit must decode")
            };
            assert_eq!(
                audio.frames(),
                crate::decode_audio(&bytes, limits).unwrap().frames()
            );

            let layout =
                wav::scan(&mut std::io::Cursor::new(&bytes), bytes.len() as u64, 32).unwrap();
            let final_header =
                (layout.data_offset + layout.data_bytes) as usize - layout.format.block_align;
            bytes[final_header + header_field] = invalid;
            fs::write(&path, bytes).unwrap();
            assert!(
                matches!(decode(4_399), Err(ImportError::Invalid(reason)) if reason == message)
            );
        }
    }
}
