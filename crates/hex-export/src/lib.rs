//! # Purpose
//! Render fixed-block Arrangement and stem exports in a selected
//! [`ExportFormat`] (dithered PCM16 WAV by default, packed PCM24 WAV, float32
//! WAV, or lossless 16/24-bit FLAC), with optional target sample-rate
//! conversion, explicit opt-in peak or loudness normalization, bounded float32
//! source bounces and resident source publication, explicit publication custody
//! and ordinary prepared runtime custody.
//!
//! PCM16 and PCM24 WAV files use the canonical 44-byte header (16-byte `fmt `,
//! format tag 1).
//! Float32 WAV files use `WAVE_FORMAT_IEEE_FLOAT` (tag 3) with the 18-byte `fmt `
//! chunk (`cbSize` = 0) and the `fact` chunk the RIFF specification requires for
//! non-PCM data, giving a 58-byte header. FLAC files use RFC 9639 streaming
//! frames via `hex-media::FlacStreamWriter`. Integer exports count samples beyond
//! full scale that quantisation clamps; see [`ExportReport::clipped_samples`].
//! 16-bit quantisation (`Pcm16`, `Flac16`) applies deterministic TPDF dither and
//! keeps exact digital silence at zero; see the private `dither` module.
//!
//! # Dependencies
//! Uses `hex-dsp` for shared true-peak FIR math, `hex-engine` and `hex-media`
//! for rendering, `sha2` for export fingerprints, and `rustix` for platform file
//! operations. Callers supply the exact prepared revision and matching ordinary
//! device resources or a private offline source scope.
//!
//! # Does not own
//! Does not edit projects, resolve missing media, apply unrequested loudness changes or overwrite
//! an existing destination implicitly.

use hex_engine::native_device_resources::PreparedDeviceResources;
use hex_engine::{PreparedRevision, Project, Renderer, SessionPlayback, SessionPlaybackCommand};
use std::{
    error::Error,
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

const FRAMES_PER_BLOCK: usize = 256;
/// Byte length of the stereo PCM16 WAV header written by Arrangement and stem export.
pub const PCM16_WAV_HEADER_BYTES: u64 = 44;
/// Byte length of the stereo float32 WAV header (18-byte `fmt `, `fact`, `data`)
/// written by bounces and resident source publication.
pub const FLOAT32_WAV_HEADER_BYTES: u64 = 58;
/// Buffered file I/O window per WAV/FLAC export writer (128 KiB).
///
/// Reduces `write(2)` syscall traffic 16x over the previous 8 KiB buffer while
/// remaining bounded in `control_storage_allowance` (at most 8 MiB across the
/// 64-stem cap).
const IO_BUFFER_BYTES: usize = 128 * 1024;
const MAX_TEMP_ATTEMPTS: usize = 16;
static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

mod bounce;
mod controlled;
mod dither;
mod encoding;
#[cfg(test)]
mod external_hardware_tests;
mod format;
#[cfg(test)]
mod publication_tests;
mod staging;
#[cfg(test)]
pub(crate) mod test_temp;
#[cfg(test)]
mod tests;
mod wav_pipeline;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use encoding::write_fault;
pub(crate) use encoding::{map_flac_encode_error, write_header_encoded};
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(crate) use staging::after_exchange_hook;
#[cfg(all(test, unix))]
pub(crate) use staging::is_unsupported_directory_sync;
#[cfg(test)]
pub(crate) use staging::publish;
pub(crate) use staging::{
    StagedRenderSpec, preflight_destination, publish_encoded,
    publish_encoded_preflighted_with_gain, publish_new,
};
#[cfg(unix)]
pub(crate) use staging::{sync_directory, sync_parent_directory};
#[cfg(test)]
#[path = "../../hex-engine/examples/support/latency_fixture.rs"]
mod latency_fixture;
pub use bounce::{
    BounceSpec, ForeignBounceRenderer, MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS,
    render_arrangement_bounce_new, render_arrangement_bounce_with_foreign,
    render_arrangement_bounce_with_pages, render_bounce_new,
    render_bounce_new_with_device_resources,
};
pub use format::{ExportFormat, FLAC_HEADER_BYTES};

/// Minimum supported sample rate (Hz) for export resampling and FLAC output.
pub(crate) const MIN_EXPORT_SAMPLE_RATE: u32 = 8_000;
/// Maximum supported sample rate (Hz) for export resampling and FLAC output.
pub(crate) const MAX_EXPORT_SAMPLE_RATE: u32 = 192_000;

#[inline]
pub(crate) fn is_supported_export_sample_rate(sample_rate: u32) -> bool {
    (MIN_EXPORT_SAMPLE_RATE..=MAX_EXPORT_SAMPLE_RATE).contains(&sample_rate)
}
mod pages;
pub use pages::PreparedExportPages;
mod post;
pub use post::{AppliedGain, ExportNormalization, ExportOptions, measure_integrated_lufs};
mod resident_source;
pub use resident_source::publish_resident_source_new;
mod publication;
mod stale_temporary;
mod stems;
mod wave_pool;
pub use controlled::{
    BOUNCE_PREVIEW_BINS, BounceItemProgress, BounceItemState, BounceWaveform, ExportControl,
    ExportJobSpec, ExportProgress, ExportSignal, ForeignLinearExportSpec,
    render_linear_main_with_foreign, render_prepared_controlled,
    render_prepared_controlled_with_device_resources,
    render_prepared_with_device_resources_and_policy, render_prepared_with_foreign,
    render_prepared_with_options, render_prepared_with_pages_and_policy,
};
pub use controlled::{
    MAX_EXPORT_PREROLL_SECONDS, control_storage_allowance, control_storage_allowance_for_format,
    controlled_frame_count, max_export_preroll_frames, render_control_sampler_with_policy,
    render_prepared_with_policy,
};
pub use publication::{OverwriteConsent, Publication};
pub use stale_temporary::{
    AbandonedExportKind, AbandonedExportStage, discard_verified_export_stage,
    inspect_abandoned_export_stages,
};
pub use stems::{
    Stem, filename as stem_file_name, render_stems_new, render_stems_new_with_device_resources,
};

#[derive(Clone, Debug, PartialEq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub frames: u64,
    pub data_bytes: u64,
    /// Individual channel samples outside [-1.0, 1.0] that integer
    /// quantisation clamped to full scale. Float32 output preserves overs
    /// unclamped and always reports zero.
    pub clipped_samples: u64,
    /// The displaced file retained after confirmed replacement, if any.
    pub recovery_path: Option<PathBuf>,
    /// Unremoved staging pathname retained after non-renaming create-new
    /// publication (`fclonefileat` or descriptor-bound exclusive copy), when
    /// applicable. Callers must instruct inspection without claiming its
    /// current entry still has the original staging identity (`#8119`/`#8120`).
    pub retained_stage: Option<PathBuf>,
    /// Exact linear gain applied by opt-in export normalization (`1.0` when off
    /// or when normalizing digital silence).
    pub applied_gain_linear: f64,
    /// Exact gain in dB applied by opt-in export normalization (`0.0` when off
    /// or when normalizing digital silence).
    pub applied_gain_db: f64,
}

#[derive(Debug)]
pub enum ExportError {
    Cancelled,
    /// Publication failed after staging. The pathname was not removed; another
    /// process may have moved or replaced it, so it must be inspected first.
    StagingRetained {
        path: PathBuf,
        cause: Box<ExportError>,
    },
    /// Independent offline source preparation/verification failed before publication.
    Media(String),
    /// Exchange committed, but displaced identity changed in the publication
    /// race. Preserve both paths; do not blindly roll back over another writer.
    PublicationConflict {
        path: PathBuf,
        recovery_path: PathBuf,
    },
    /// Copy failed after exclusive destination creation. The current pathname
    /// may contain a partial export or a file substituted by another writer.
    IncompleteDestination {
        path: PathBuf,
        source: io::Error,
    },
    Invalid(&'static str),
    Render(hex_engine::Invalid),
    SessionRender(hex_engine::SessionPlaybackError),
    Io {
        operation: &'static str,
        source: io::Error,
    },
    /// The destination was published successfully, but a durability step failed.
    PublishedButNotDurable {
        path: PathBuf,
        recovery_path: Option<PathBuf>,
        retained_stage: Option<PathBuf>,
        operation: &'static str,
        source: io::Error,
    },
}

impl ExportError {
    /// The original failure, including when a staging path is reported with it.
    pub fn original_failure(&self) -> &Self {
        let mut error = self;
        while let Self::StagingRetained { cause, .. } = error {
            error = cause;
        }
        error
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StagingRetained { path, cause } => write!(
                f,
                "{cause}; inspect the staging path at {} before removing anything",
                path.display()
            ),
            Self::PublicationConflict {
                path,
                recovery_path,
            } => write!(
                f,
                "export publication raced at {}; inspect the retained file at {}",
                path.display(),
                recovery_path.display()
            ),
            Self::IncompleteDestination { path, source } => write!(
                f,
                "could not complete the wav copy: {source}; the destination path at {} may contain a partial export or another file; inspect it before removing anything",
                path.display()
            ),
            Self::Cancelled => write!(f, "export cancelled"),
            Self::Media(reason) => write!(f, "could not prepare export media: {reason}"),
            Self::Invalid(reason) => write!(f, "invalid wav export: {reason}"),
            Self::Render(source) => write!(f, "could not render wav: {source}"),
            Self::SessionRender(source) => write!(f, "could not render wav: {source}"),
            Self::Io { operation, source } => match source.kind() {
                io::ErrorKind::ReadOnlyFilesystem => write!(
                    f,
                    "cannot export to a read-only location; choose a writable folder, such as your user folder or documents"
                ),
                io::ErrorKind::PermissionDenied => write!(
                    f,
                    "cannot write to this location; choose a folder you have permission to write to"
                ),
                _ => write!(f, "could not {operation}: {source}"),
            },
            Self::PublishedButNotDurable {
                path,
                recovery_path,
                retained_stage,
                operation,
                source,
            } => {
                write!(
                    f,
                    "wav was published at {} but could not {operation}: {source}",
                    path.display()
                )?;
                if let Some(recovery_path) = recovery_path {
                    write!(f, "; previous file is at {}", recovery_path.display())?;
                }
                if let Some(retained_stage) = retained_stage {
                    write!(
                        f,
                        "; inspect the staging path at {} before removing anything",
                        retained_stage.display()
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl Error for ExportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::StagingRetained { cause, .. } => Some(cause.as_ref()),
            Self::Io { source, .. }
            | Self::IncompleteDestination { source, .. }
            | Self::PublishedButNotDurable { source, .. } => Some(source),
            Self::Render(source) => Some(source),
            Self::SessionRender(source) => Some(source),
            Self::Invalid(_)
            | Self::Cancelled
            | Self::Media(_)
            | Self::PublicationConflict { .. } => None,
        }
    }
}

pub(crate) const EXTERNAL_HARDWARE_EXPORT_ERROR: &str =
    "external hardware device requires real-time export or freeze";

pub(crate) fn reject_active_external_hardware(
    revision: &PreparedRevision,
) -> Result<(), ExportError> {
    if revision.has_active_external_hardware_devices() {
        return Err(ExportError::Invalid(EXTERNAL_HARDWARE_EXPORT_ERROR));
    }
    Ok(())
}

/// Render a linear arrangement range and publish it without replacing an existing path.
///
/// Empty ranges create a valid 44-byte WAV, matching the CLI's prior export behavior.
/// The destination becomes visible at the successful same-directory hard link. Errors
/// after that point report `PublishedButNotDurable` and never remove the destination.
pub fn render_new(
    path: &Path,
    project: &Project,
    start: u64,
    frames: u64,
) -> Result<ExportReport, ExportError> {
    if project.has_active_external_hardware_devices() {
        return Err(ExportError::Invalid(EXTERNAL_HARDWARE_EXPORT_ERROR));
    }
    let end = start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    let latency = if frames == 0 {
        0
    } else {
        project.main_latency_frames()
    };
    end.checked_add(u64::from(latency))
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    publish_new(path, project.sample_rate(), start, frames, || {
        let mut renderer = Renderer::new(project);
        renderer.seek(start);
        renderer.play();
        let mut renderer = LinearBlockRenderer(renderer);
        discard_latency(&mut renderer, latency)?;
        Ok(renderer)
    })
}

/// Render a prepared linear Arrangement range through shared SessionPlayback
/// and publish it without replacing an existing path. The captured prepared
/// revision is used directly; no project clone or recompilation occurs here.
pub fn render_prepared_new(
    path: &Path,
    revision: Arc<PreparedRevision>,
    start: u64,
    frames: u64,
) -> Result<ExportReport, ExportError> {
    reject_active_external_hardware(&revision)?;
    if start != 0 && revision.has_arrangement_mutable_instruments() {
        return Err(ExportError::Invalid(
            "nonzero range start with a mutable arrangement instrument is unsupported",
        ));
    }
    let sample_rate = revision.arrangement().sample_rate();
    let latency = if frames == 0 {
        0
    } else {
        revision.arrangement().main_latency_frames()
    };
    let end = start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    end.checked_add(u64::from(latency))
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    publish_new(path, sample_rate, start, frames, || {
        let mut playback = SessionPlayback::new_linear_arrangement_export(revision)
            .map_err(ExportError::SessionRender)?;
        playback
            .apply(SessionPlaybackCommand::Seek(start))
            .map_err(ExportError::SessionRender)?;
        playback
            .apply(SessionPlaybackCommand::Play)
            .map_err(ExportError::SessionRender)?;
        playback.enable_offline_direct_commit();
        let wave = wave_pool::OfflineWaveExecutor::for_playback(&playback, frames);
        let mut renderer = PreparedBlockRenderer {
            playback: Box::new(playback),
            wave,
        };
        discard_latency(&mut renderer, latency)?;
        Ok(renderer)
    })
}

/// Ordinary registered-resource export with the default source-length/startup-latency trimming
/// policy. Nonzero stateful starts reconstruct bounded history before that same trim. The caller
/// pins and admits the exact resource set for this synchronous control operation; no live input
/// or Session route history is captured. Controlled Main ranges use the same latency discard.
/// Use the existing export worker's 8 MiB control stack for stateful construction.
pub fn render_prepared_new_with_device_resources(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: &PreparedDeviceResources,
    start: u64,
    frames: u64,
) -> Result<ExportReport, ExportError> {
    reject_active_external_hardware(&revision)?;
    let sample_rate = revision.arrangement().sample_rate();
    let latency = if frames == 0 {
        0
    } else {
        revision.arrangement().main_latency_frames()
    };
    let end = start
        .checked_add(frames)
        .ok_or(ExportError::Invalid("frame range overflows"))?;
    end.checked_add(u64::from(latency))
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    let rendered_frames = frames
        .checked_add(u64::from(latency))
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    publish_new(path, sample_rate, start, frames, || {
        let playback = controlled::prepare_runtime(
            revision,
            Some(resources),
            start,
            rendered_frames,
            &ExportControl::default(),
        )?;
        let wave = wave_pool::OfflineWaveExecutor::for_playback(&playback, rendered_frames);
        let mut renderer = PreparedBlockRenderer { playback, wave };
        discard_latency(&mut renderer, latency)?;
        Ok(renderer)
    })
}

fn discard_latency(renderer: &mut impl BlockRenderer, latency: u32) -> Result<(), ExportError> {
    let mut remaining = u64::from(latency);
    let mut block = [[0.0; 2]; FRAMES_PER_BLOCK];
    while remaining > 0 {
        let count = remaining.min(FRAMES_PER_BLOCK as u64) as usize;
        renderer.render_block(&mut block[..count])?;
        remaining -= count as u64;
    }
    Ok(())
}

pub(crate) struct BufferedFrames<'a> {
    pub(crate) frames: &'a [hex_engine::Frame],
    pub(crate) gain: f64,
    pub(crate) control: &'a ExportControl,
}

pub(crate) trait BlockRenderer {
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError>;
    fn before_publication(&mut self) -> Result<(), ExportError> {
        Ok(())
    }
    /// Optional zero-copy access to an already-rendered contiguous frame slice
    /// with an optional deferred linear gain to fuse directly into encoding.
    fn buffered_frames(&self) -> Option<BufferedFrames<'_>> {
        None
    }
}

impl<R: BlockRenderer> BlockRenderer for Box<R> {
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        (**self).render_block(frames)
    }
    fn before_publication(&mut self) -> Result<(), ExportError> {
        (**self).before_publication()
    }
    fn buffered_frames(&self) -> Option<BufferedFrames<'_>> {
        (**self).buffered_frames()
    }
}

/// Publish an original-rate float WAV from a bounded control-side frame reader.
/// Uses the same create-new custody and cancellation frontier as other exports.
pub fn write_float_wav_new(
    path: &Path,
    sample_rate: u32,
    frames: u64,
    cancel: &AtomicBool,
    read: impl FnMut(&mut [hex_engine::Frame]) -> Result<(), ExportError>,
) -> Result<ExportReport, ExportError> {
    publish_encoded(
        path,
        sample_rate,
        0,
        frames,
        &Publication::CreateNew,
        ExportFormat::Float32,
        || Ok(CopiedPcm { cancel, read }),
    )
}

/// Publish a project-owned bounce mix with the same cancellation cleanup as
/// the arrangement bounce renderer.
pub fn write_float_bounce_wav_new(
    path: &Path,
    sample_rate: u32,
    frames: u64,
    cancel: &AtomicBool,
    read: impl FnMut(&mut [hex_engine::Frame]) -> Result<(), ExportError>,
) -> Result<ExportReport, ExportError> {
    staging::publish_bounce(path, sample_rate, 0, frames, || {
        Ok(CopiedPcm { cancel, read })
    })
}

struct CopiedPcm<'a, F> {
    cancel: &'a AtomicBool,
    read: F,
}
impl<F> BlockRenderer for CopiedPcm<'_, F>
where
    F: FnMut(&mut [hex_engine::Frame]) -> Result<(), ExportError>,
{
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        self.before_publication()?;
        (self.read)(frames)
    }
    fn before_publication(&mut self) -> Result<(), ExportError> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        Ok(())
    }
}

struct LinearBlockRenderer<'a>(Renderer<'a>);

impl BlockRenderer for LinearBlockRenderer<'_> {
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        self.0.render(frames).map_err(ExportError::Render)
    }
}

struct PreparedBlockRenderer {
    playback: Box<SessionPlayback>,
    wave: Option<wave_pool::OfflineWaveExecutor>,
}

impl BlockRenderer for PreparedBlockRenderer {
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        if let Some(wave) = self.wave.as_mut() {
            self.playback
                .render_with_wave_executor(frames, wave)
                .map_err(ExportError::SessionRender)
        } else {
            self.playback
                .render(frames)
                .map_err(ExportError::SessionRender)
        }
    }
}
