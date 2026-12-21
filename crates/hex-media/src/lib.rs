//! # Purpose
//! Own bounded control-side WAV, RF64/BW64, AIFF/AIFC, and FLAC decoding, FLAC stream
//! encoding, verified source readers, sample-rate conversion and waveform summaries.
//!
//! # Dependencies
//! Uses `hex-pcm` and `hex-project` data contracts and `sha2` for source verification.
//!
//! # Does not own
//! Does not edit projects, schedule device playback or open callback-owned files. Original-rate
//! source coordinates remain distinct from project-rate derivatives.
use hex_pcm::Audio;
use std::{
    fmt,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

mod adpcm;
mod aiff;
mod duration;
mod file_identity;
mod fingerprint;
mod flac;
mod media;
mod normalize;
pub use file_identity::SourceFileIdentity;
pub use fingerprint::{source_file_fingerprint, source_file_fingerprint_with_identity};
pub use media::{MediaFormat, detect_format};
pub use normalize::normalize_sample_file;
mod preview;
pub use preview::{PreviewPcm, decode_audio_file_for_preview};
mod resample;
mod resample_kernel;
mod stream;
mod verified_stream;
mod wav;

/// Maximum metadata/chunk headers scanned during resident WAV/AIFF/FLAC decode.
/// Bounds malformed empty-chunk/metadata storms without restricting real files.
pub(crate) const MAX_RESIDENT_HEADER_COUNT: usize = 4_096;
/// Minimum supported media sample rate (Hz) across WAV, AIFF, and SRC kernels.
pub(crate) const MIN_MEDIA_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported media sample rate (Hz) across WAV, AIFF, and SRC kernels.
pub(crate) const MAX_MEDIA_SAMPLE_RATE: u32 = 192_000;

#[inline]
pub(crate) fn is_supported_media_sample_rate(sample_rate: u32) -> bool {
    (MIN_MEDIA_SAMPLE_RATE..=MAX_MEDIA_SAMPLE_RATE).contains(&sample_rate)
}

#[cfg(test)]
mod codec_tests;

#[cfg(test)]
pub(crate) mod test_temp;

#[cfg(test)]
mod resample_stream_tests;

#[cfg(test)]
mod resample_plan_tests;

#[cfg(test)]
mod resample_quality_tests;

const READ_CHUNK_BYTES: usize = 16 * 1024;
/// Decoded PCM frames between cooperative cancellation checks.
const CANCEL_CHECK_FRAMES: usize = 64 * 1024;

/// Never-set flag for callers that do not offer cooperative cancellation.
static NOT_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Relaxed is sufficient: the flag carries no data, and a late observation
/// only costs one further bounded chunk of work.
fn cancelled(cancel: &AtomicBool) -> Result<(), ImportError> {
    if cancel.load(Ordering::Relaxed) {
        Err(ImportError::Cancelled)
    } else {
        Ok(())
    }
}

pub use duration::{source_duration, source_duration_with_limits};
pub use flac::{FLAC_DEFAULT_BLOCK_SIZE, FlacStreamWriter};
pub use resample::{
    ResampleLimits, ResamplePlan, resample, resample_cancellable, resample_with_progress,
    resample_with_version,
};
pub use resample_kernel::{
    ResampleKernel, ResampleKernelDataLayout, ResampleVersion, V2_STOPBAND_DB,
};
pub use stream::{WavFrameReader, WavReaderLimits};
pub use verified_stream::{
    VERIFIED_WAV_PAGE_BYTES, VerifiedReaderDataLayout, VerifiedWavCoverage, VerifiedWavManifest,
    VerifiedWavReader, VerifiedWavReaderLimits,
};

/// Caller-owned resource ceilings for a single import operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_file_bytes: usize,
    pub max_frames: usize,
}

impl Limits {
    pub const fn new(max_file_bytes: usize, max_frames: usize) -> Self {
        Self {
            max_file_bytes,
            max_frames,
        }
    }
}

/// Imported media retains the path spelling supplied by the caller.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    path: PathBuf,
    audio: Audio,
    sample_rate: u32,
    frames: usize,
    file_identity: Option<SourceFileIdentity>,
}

impl DecodedAudio {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn audio(&self) -> &Audio {
        &self.audio
    }

    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub const fn frames(&self) -> usize {
        self.frames
    }

    /// Consume this decoded audio handle into its raw owned fields without copying PCM.
    pub fn into_parts(self) -> (PathBuf, Audio, u32, usize, Option<SourceFileIdentity>) {
        (
            self.path,
            self.audio,
            self.sample_rate,
            self.frames,
            self.file_identity,
        )
    }

    /// Reconstruct a decoded audio handle from previously disassembled parts.
    pub fn from_parts(
        path: PathBuf,
        audio: Audio,
        sample_rate: u32,
        frames: usize,
        file_identity: Option<SourceFileIdentity>,
    ) -> Self {
        Self {
            path,
            audio,
            sample_rate,
            frames,
            file_identity,
        }
    }

    /// The decoded output is always stereo; mono input is duplicated.
    pub const fn channels(&self) -> u16 {
        2
    }

    /// Metadata identity of the file that was read, or `None` when
    /// the platform reports no modification time. In-memory only; never saved.
    pub const fn file_identity(&self) -> Option<SourceFileIdentity> {
        self.file_identity
    }

    pub fn into_audio(self) -> Audio {
        self.audio
    }
}

/// Readable extent of a WAV whose audio data is truncated or ends in a partial
/// frame. Such files are refused by default; [`recover_wav_file`] imports the
/// readable whole frames only after an explicit recovery choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavTruncation {
    /// Complete frames present in the file.
    pub readable_frames: u64,
    /// Declared data bytes absent before physical end of file.
    pub missing_bytes: u64,
    /// Bytes of a trailing incomplete frame that recovery discards.
    pub partial_frame_bytes: u64,
}

#[derive(Debug)]
pub enum ImportError {
    Io(io::Error),
    Invalid(&'static str),
    /// Fixed COMM fields only. Never include a path or the free-form compression name.
    UnsupportedAifc {
        codec: [u8; 4],
        sample_rate: u32,
        frames: u64,
    },
    /// Audio data is truncated or ends in a partial frame; readable frames remain.
    Truncated(WavTruncation),
    LimitExceeded(&'static str),
    AllocationFailed,
    SourceChanged,
    Cancelled,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "could not read media file: {error}"),
            Self::Invalid(reason) => write!(f, "invalid or unsupported media: {reason}"),
            Self::UnsupportedAifc {
                codec,
                sample_rate,
                frames,
            } => {
                f.write_str("unsupported aifc compression ")?;
                if codec.iter().all(u8::is_ascii_alphanumeric) {
                    for &byte in codec {
                        write!(f, "{}", char::from(byte))?;
                    }
                    f.write_str(" ")?;
                }
                write!(
                    f,
                    "(0x{:08x}, {sample_rate} hz, {frames} frames) · convert a copy to pcm wav",
                    u32::from_be_bytes(*codec)
                )
            }
            Self::Truncated(truncation) => write!(
                f,
                "wav audio data is incomplete ({} bytes missing, {} bytes of a partial frame); \
                 recover readable frames to import its {} complete frames",
                truncation.missing_bytes,
                truncation.partial_frame_bytes,
                truncation.readable_frames
            ),
            Self::LimitExceeded(reason) => write!(f, "media limit exceeded: {reason}"),
            Self::AllocationFailed => f.write_str("could not allocate media buffer"),
            Self::SourceChanged => f.write_str("source file changed while it was being read"),
            Self::Cancelled => f.write_str("media operation cancelled"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Invalid(_)
            | Self::UnsupportedAifc { .. }
            | Self::Truncated(_)
            | Self::LimitExceeded(_)
            | Self::AllocationFailed
            | Self::SourceChanged
            | Self::Cancelled => None,
        }
    }
}

impl From<io::Error> for ImportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Read and decode a WAV file, rejecting input above the caller's byte limit.
/// At most one sentinel byte beyond the limit is read to detect an oversized file.
/// Decoding reports [`ImportError::SourceChanged`] if the observed metadata
/// changes during the read or the byte count differs from the observed length.
/// See [`DecodedAudio::file_identity`].
pub fn decode_wav_file(
    path: impl AsRef<Path>,
    limits: Limits,
) -> Result<DecodedAudio, ImportError> {
    decode_wav_file_cancellable(path, limits, &NOT_CANCELLED)
}

/// [`decode_wav_file`] with cooperative cancellation for superseded control
/// work. `cancel` is polled before each 16 KiB read and every 65,536 decoded
/// PCM frames; once observed, the decode stops and reports
/// [`ImportError::Cancelled`]. Block-compressed (ADPCM) payloads are polled
/// before each window of whole blocks spanning at most 65,536 frames (one
/// block when a block is larger).
pub fn decode_wav_file_cancellable(
    path: impl AsRef<Path>,
    limits: Limits,
    cancel: &AtomicBool,
) -> Result<DecodedAudio, ImportError> {
    decode_audio_file_with_pcm_allowance(path, limits, limits.max_frames, cancel)
}

/// Decode a complete source only if its stereo PCM fits `pcm_frames`.
/// A truncated WAV or AIFF is still validated under the hard per-file limits
/// so a caller can offer explicit recovery without allocating a PCM buffer.
pub fn decode_audio_file_with_pcm_allowance(
    path: impl AsRef<Path>,
    limits: Limits,
    pcm_frames: usize,
    cancel: &AtomicBool,
) -> Result<DecodedAudio, ImportError> {
    let path = path.as_ref();
    let ((audio, sample_rate, frames), file_identity) =
        with_source_bytes(path, limits, cancel, |bytes| {
            media::decode(bytes, limits.max_frames, pcm_frames, cancel)
        })?;
    Ok(DecodedAudio {
        path: path.to_path_buf(),
        audio,
        sample_rate,
        frames,
        file_identity,
    })
}

fn with_source_bytes<T>(
    path: &Path,
    limits: Limits,
    cancel: &AtomicBool,
    decode: impl FnOnce(&[u8]) -> Result<T, ImportError>,
) -> Result<(T, Option<SourceFileIdentity>), ImportError> {
    cancelled(cancel)?;
    let (mut file, metadata) = file_identity::open_source(path)?;
    let before = file_identity::Observation::of(&metadata);
    let bytes = read_bounded(&mut file, metadata.len(), limits.max_file_bytes, cancel)?;
    let after = file_identity::Observation::of(&file.metadata()?);
    let identity = file_identity::stable_identity(before, after, bytes.len())?;
    let result = decode(&bytes)?;
    cancelled(cancel)?;
    before.confirm_path(path)?;
    Ok((result, identity))
}

/// Format-neutral alias for [`decode_wav_file`], supporting WAV, RF64/BW64, AIFF/AIFC, and FLAC.
pub fn decode_audio_file(
    path: impl AsRef<Path>,
    limits: Limits,
) -> Result<DecodedAudio, ImportError> {
    decode_wav_file(path, limits)
}

/// Format-neutral alias for [`decode_wav_file_cancellable`].
pub fn decode_audio_file_cancellable(
    path: impl AsRef<Path>,
    limits: Limits,
    cancel: &AtomicBool,
) -> Result<DecodedAudio, ImportError> {
    decode_wav_file_cancellable(path, limits, cancel)
}

/// Read and decode a WAV/RF64/AIFF/FLAC file, explicitly recovering the readable whole frames of
/// truncated or partial-frame audio data. Returns the truncation report when
/// frames were dropped so the caller can tell the user about the fidelity loss.
/// Malformed headers and block-compressed (ADPCM) truncation are still refused,
/// and the same file-identity check as [`decode_wav_file`] applies.
pub fn recover_wav_file(
    path: impl AsRef<Path>,
    limits: Limits,
) -> Result<(DecodedAudio, Option<WavTruncation>), ImportError> {
    let path = path.as_ref().to_path_buf();
    let (mut file, metadata) = file_identity::open_source(&path)?;
    let before = file_identity::Observation::of(&metadata);
    let bytes = read_bounded(
        &mut file,
        metadata.len(),
        limits.max_file_bytes,
        &NOT_CANCELLED,
    )?;
    let after = file_identity::Observation::of(&file.metadata()?);
    let file_identity = file_identity::stable_identity(before, after, bytes.len())?;
    let ((audio, sample_rate, frames), truncation) =
        media::decode_recoverable(&bytes, limits.max_frames, &NOT_CANCELLED)?;
    before.confirm_path(&path)?;
    Ok((
        DecodedAudio {
            path,
            audio,
            sample_rate,
            frames,
            file_identity,
        },
        truncation,
    ))
}

/// Decode an in-memory RIFF/WAVE, RF64/BW64, AIFF/AIFC, or FLAC file under caller-provided byte and frame limits.
pub fn decode_wav(bytes: &[u8], limits: Limits) -> Result<Audio, ImportError> {
    if bytes.len() > limits.max_file_bytes {
        return Err(ImportError::LimitExceeded("input bytes"));
    }
    media::decode(bytes, limits.max_frames, limits.max_frames, &NOT_CANCELLED)
        .map(|(audio, _, _)| audio)
}

/// Format-neutral alias for [`decode_wav`].
pub fn decode_audio(bytes: &[u8], limits: Limits) -> Result<Audio, ImportError> {
    decode_wav(bytes, limits)
}

fn read_bounded(
    reader: &mut impl Read,
    observed_len: u64,
    max_bytes: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, ImportError> {
    cancelled(cancel)?;
    let expected = usize::try_from(observed_len)
        .ok()
        .filter(|&size| size <= max_bytes)
        .ok_or(ImportError::LimitExceeded("input bytes"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(expected)
        .map_err(|_| ImportError::AllocationFailed)?;
    let mut filled = 0;
    let mut sentinel = [0];
    loop {
        cancelled(cancel)?;
        let dst = if filled == expected {
            &mut sentinel[..]
        } else {
            // Initialize only the next window, and finish any short read
            // before exposing more of the reservation.
            if filled == bytes.len() {
                bytes.resize(filled + (expected - filled).min(READ_CHUNK_BYTES), 0);
            }
            &mut bytes[filled..]
        };
        match reader.read(dst) {
            Ok(0) if filled == expected => return Ok(bytes),
            Ok(0) => return Err(ImportError::SourceChanged),
            Ok(_) if filled == expected => return Err(ImportError::SourceChanged),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits::new(4096, 32);

    #[test]
    fn resident_reads_refuse_oversize_up_front_and_stay_within_observed_length() {
        let data = [42; READ_CHUNK_BYTES + 5];
        let mut input = &data[..];
        let size = data.len() as u64;
        assert!(matches!(
            read_bounded(&mut input, size, 1, &NOT_CANCELLED),
            Err(ImportError::LimitExceeded("input bytes"))
        ));
        assert_eq!(input.len(), data.len());
        assert!(matches!(
            read_bounded(&mut input, 3, usize::MAX, &NOT_CANCELLED),
            Err(ImportError::SourceChanged)
        ));
        assert_eq!(input.len(), data.len() - 4);
        assert!(matches!(
            read_bounded(&mut input, size, usize::MAX, &NOT_CANCELLED),
            Err(ImportError::SourceChanged)
        ));
        let mut split = (&data[..7]).chain(&data[7..]);
        assert_eq!(
            read_bounded(&mut split, size, usize::MAX, &NOT_CANCELLED).unwrap(),
            data
        );
        assert!(matches!(
            read_bounded(&mut input, 0, 0, &AtomicBool::new(true)),
            Err(ImportError::Cancelled)
        ));
    }

    #[test]
    fn normalize_stereo_file_preserves_metadata_and_skips_full_scale() {
        let mut bytes = wav(1, 2, 16, &[0, 16, 0, 248]);
        push_chunk(&mut bytes, b"JUNK", b"keep me");
        let size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        let file = crate::test_temp::TestTempFile::write("normalize", ".wav", &bytes);
        assert!(normalize_sample_file(&file).unwrap());
        bytes[44..48].copy_from_slice(&[255, 127, 0, 192]);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(!normalize_sample_file(&file).unwrap());
    }

    #[test]
    fn normalize_leaves_invalid_and_silent_sources_intact() {
        for bytes in [
            wav(3, 1, 32, &f32::NAN.to_le_bytes()),
            vec![1, 2, 3],
            wav(1, 1, 8, &[128, 128]),
        ] {
            let file = crate::test_temp::TestTempFile::write("normalize", ".wav", &bytes);
            assert!(!matches!(normalize_sample_file(&file), Ok(true)));
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
        }
    }

    fn wav(encoding: u16, channels: u16, bits: u16, samples: &[u8]) -> Vec<u8> {
        let align = channels * (bits / 8);
        let rate = 48_000_u32 * u32::from(align);
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&encoding.to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&48_000_u32.to_le_bytes());
        fmt.extend_from_slice(&rate.to_le_bytes());
        fmt.extend_from_slice(&align.to_le_bytes());
        fmt.extend_from_slice(&bits.to_le_bytes());
        let mut chunks = Vec::new();
        push_chunk(&mut chunks, b"fmt ", &fmt);
        push_chunk(&mut chunks, b"data", samples);
        let riff_size = (4 + chunks.len()) as u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(&chunks);
        out
    }

    fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(id);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() & 1 == 1 {
            out.push(0);
        }
    }

    fn floats(audio: &Audio, frame_count: usize) -> Vec<hex_pcm::Frame> {
        audio.frames()[..frame_count].to_vec()
    }

    #[test]
    fn decodes_pcm16_stereo_and_duplicates_mono() {
        let stereo = wav(1, 2, 16, &[0, 128, 0, 64, 255, 127, 0, 192]);
        let audio = decode_wav(&stereo, LIMITS).expect("valid wav");
        let frames = floats(&audio, 2);
        assert_eq!(frames[0], [-1.0, 0.5]);
        assert_eq!(frames[1], [i16::MAX as f32 / 32768.0, -0.5]);

        let mono = wav(1, 1, 16, &[0, 64]);
        assert_eq!(
            floats(&decode_wav(&mono, LIMITS).expect("valid mono"), 1),
            [[0.5, 0.5]]
        );
    }

    #[test]
    fn decodes_pcm24_pcm32_and_float32() {
        let pcm24 = wav(1, 1, 24, &[0, 0, 0x80]);
        assert_eq!(
            floats(&decode_wav(&pcm24, LIMITS).expect("valid pcm24"), 1),
            [[-1.0, -1.0]]
        );
        let pcm32 = wav(1, 1, 32, &[0, 0, 0, 0x80]);
        assert_eq!(
            floats(&decode_wav(&pcm32, LIMITS).expect("valid pcm32"), 1),
            [[-1.0, -1.0]]
        );
        let float = wav(3, 2, 32, &[0, 0, 128, 63, 0, 0, 0, 191]);
        assert_eq!(
            floats(&decode_wav(&float, LIMITS).expect("valid float"), 1),
            [[1.0, -0.5]]
        );
    }

    #[test]
    fn accepts_unknown_odd_chunk_with_padding() {
        let mut file = wav(1, 1, 16, &[0, 64]);
        let chunks = file.split_off(12);
        let mut with_junk = Vec::new();
        push_chunk(&mut with_junk, b"JUNK", &[1, 2, 3]);
        with_junk.extend_from_slice(&chunks);
        let size = (4 + with_junk.len()) as u32;
        file[4..8].copy_from_slice(&size.to_le_bytes());
        file.extend_from_slice(&with_junk);
        assert_eq!(
            floats(&decode_wav(&file, LIMITS).expect("valid padded chunk"), 1),
            [[0.5, 0.5]]
        );
    }

    #[cfg(unix)]
    #[test]
    fn source_readers_accept_audio_links_but_never_wait_for_pipe_writers() {
        let dir = crate::test_temp::TestTempDir::new("hex-media-open");
        let real = dir.join("real.wav");
        let link = dir.join("link.wav");
        std::fs::write(&real, wav(1, 1, 16, &[0, 64])).unwrap();
        std::os::unix::fs::symlink(real, &link).unwrap();
        assert_eq!(decode_wav_file(&link, LIMITS).unwrap().path(), link);
        let reader = crate::WavReaderLimits::new(4096, 64, 64, 64);
        let verified = crate::VerifiedWavReaderLimits::new(reader, 4096);
        let pipe = dir.join("pipe.wav");
        assert!(matches!(
            crate::VerifiedWavReader::open_with_cancel(&pipe, verified, || true),
            Err(crate::ImportError::Cancelled)
        ));
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let (done, result) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            assert!(decode_wav_file(&pipe, LIMITS).is_err());
            assert!(crate::recover_wav_file(&pipe, LIMITS).is_err());
            assert!(crate::WavFrameReader::open(&pipe, reader).is_err());
            assert!(crate::VerifiedWavReader::open(&pipe, verified).is_err());
            done.send(()).unwrap();
        });
        result
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("media open must not block");
        worker.join().unwrap();
    }

    #[test]
    fn preserves_path_spelling_and_reports_decoded_metadata() {
        let bytes = wav(1, 1, 16, &[0, 64]);
        let path = crate::test_temp::TestTempFile::write("hex-media-MiXeD", ".wav", &bytes);
        let decoded = decode_wav_file(&path, LIMITS).expect("valid file");
        assert_eq!(decoded.path(), path.as_path());
        assert_eq!(decoded.sample_rate(), 48_000);
        assert_eq!(decoded.frames(), 1);
        assert_eq!(decoded.channels(), 2);
    }

    #[test]
    fn rejects_malformed_truncated_and_unsupported_inputs() {
        assert!(decode_wav(b"RIFF", LIMITS).is_err());
        let valid = wav(1, 1, 16, &[0, 64]);
        assert!(decode_wav(&valid[..valid.len() - 1], LIMITS).is_err());
        assert!(decode_wav(&wav(6, 1, 16, &[0, 0]), LIMITS).is_err());
        assert!(decode_wav(&wav(1, 1, 12, &[0]), LIMITS).is_err());
        assert!(decode_wav(&wav(1, 3, 16, &[0, 0, 0, 0, 0, 0]), LIMITS).is_err());
        assert!(decode_wav(&wav(3, 1, 32, &[0, 0, 192, 127]), LIMITS).is_err());

        let mut unsupported_rate = wav(1, 1, 16, &[0, 0]);
        unsupported_rate[24..28].copy_from_slice(&7_999_u32.to_le_bytes());
        unsupported_rate[28..32].copy_from_slice(&15_998_u32.to_le_bytes());
        assert!(decode_wav(&unsupported_rate, LIMITS).is_err());

        let mut missing_padding = b"RIFF".to_vec();
        missing_padding.extend_from_slice(&15_u32.to_le_bytes());
        missing_padding.extend_from_slice(b"WAVEJUNK");
        missing_padding.extend_from_slice(&3_u32.to_le_bytes());
        missing_padding.extend_from_slice(&[1, 2, 3]);
        assert!(decode_wav(&missing_padding, LIMITS).is_err());
    }

    #[test]
    fn enforces_input_and_frame_limits() {
        let valid = wav(1, 1, 16, &[0, 64, 0, 64]);
        assert!(matches!(
            decode_wav(&valid, Limits::new(valid.len() - 1, 32)),
            Err(ImportError::LimitExceeded("input bytes"))
        ));
        assert!(matches!(
            decode_wav(&valid, Limits::new(valid.len(), 1)),
            Err(ImportError::LimitExceeded("decoded frames"))
        ));
    }
}

pub mod waveform;
