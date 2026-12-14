//! Peak-only ordinary file display preparation on the existing control worker.
//! Exact globally phased conversion uses bounded scratch; no source PCM, reader,
//! native endpoint or fabricated fine-resolution samples enter the display cache.
use super::*;
use hex_media::{
    ResampleKernel, ResamplePlan, ResampleVersion,
    waveform::{PeakBuilder, Waveform},
};
const MAX_BINS: usize = hex_media::waveform::MAX_BINS;
const WINDOW: usize = 4096;
const MAX_SCRATCH: usize = 4096;
/// Minimum newly completed peak bins between live display preview publications
/// during background import reads (scales with `total_bins` to ~128 updates).
const LIVE_PEAK_BIN_STEP: usize = 8;

pub(super) struct PeakPublishThrottle {
    published_bins: usize,
}

impl PeakPublishThrottle {
    pub(super) fn new() -> Self {
        Self { published_bins: 0 }
    }

    pub(super) fn maybe_publish(
        &mut self,
        peaks: &PeakBuilder,
        publish: &mut dyn FnMut(&PeakBuilder),
    ) {
        let completed = peaks.completed_bins().len();
        let total = peaks.total_bins();
        let step = (total / 128).max(LIVE_PEAK_BIN_STEP);
        if completed > self.published_bins
            && (completed - self.published_bins >= step || completed == total)
        {
            self.published_bins = completed;
            publish(peaks);
        }
    }
}

pub(super) struct SinglePassOutput {
    pub(super) waveform: Arc<Waveform>,
    pub(super) playback_cache: Option<(
        hex_media::SourceFileIdentity,
        hex_storage::playback_cache::PlaybackCache,
    )>,
}

/// Single-pass peak + optional local playback-cache builder fed directly from
/// [`VerifiedWavReader::open_verifying_finite_with_wav_frames`] for
/// identity-rate WAV sources, eliminating the second full-file read.
pub(super) struct SinglePassWaveform {
    peaks: PeakBuilder,
    throttle: PeakPublishThrottle,
    cache: Option<(
        hex_media::SourceFileIdentity,
        hex_storage::playback_cache::PlaybackWriter,
    )>,
}

impl SinglePassWaveform {
    pub(super) fn new(
        frames: u64,
        project_rate: u32,
        conversion: u32,
        cache_identity: Option<hex_media::SourceFileIdentity>,
    ) -> Result<Option<Self>, hex_media::ImportError> {
        let Ok(frame_count) = usize::try_from(frames) else {
            return Ok(None);
        };
        let count = frame_count.min(MAX_BINS);
        if count == 0 {
            return Ok(None);
        }
        let peaks = PeakBuilder::new(frame_count, frame_count, count)
            .map_err(|_| hex_media::ImportError::AllocationFailed)?;
        let cache = cache_identity.and_then(|identity| {
            let key = hex_storage::playback_cache::PlaybackKey {
                fingerprint: [0; 32],
                frames,
                rate: project_rate,
                conversion,
            };
            hex_storage::playback_cache::PlaybackWriter::new(key).map(|writer| (identity, writer))
        });
        Ok(Some(Self {
            peaks,
            throttle: PeakPublishThrottle::new(),
            cache,
        }))
    }

    pub(super) fn observe(
        &mut self,
        frames: &[[f32; 2]],
        on_peaks: &mut dyn FnMut(&PeakBuilder),
    ) -> Result<(), hex_media::ImportError> {
        if let Some((_, writer)) = &mut self.cache
            && writer.append(frames).is_err()
        {
            self.cache = None;
        }
        self.peaks
            .observe(frames)
            .map_err(hex_media::ImportError::Invalid)?;
        self.throttle.maybe_publish(&self.peaks, on_peaks);
        Ok(())
    }

    pub(super) fn finish(
        self,
        path: &Path,
        fingerprint: [u8; 32],
    ) -> Result<SinglePassOutput, SessionError> {
        let waveform = Arc::new(self.peaks.finish()?);
        let playback_cache = if let Some((identity, writer)) = self.cache {
            if hex_media::SourceFileIdentity::observe(path)? != Some(identity) {
                return Err(hex_media::ImportError::SourceChanged.into());
            }
            writer
                .finish_with_fingerprint(fingerprint)
                .map(|cache| (identity, cache))
        } else {
            None
        };
        Ok(SinglePassOutput {
            waveform,
            playback_cache,
        })
    }
}
impl VerifiedAudioFile {
    /// A restored analysis already passed receipt and source validation. Recheck
    /// its durable identity before sharing the same waveform. Other sources
    /// require complete page verification against the new capture.
    pub(crate) fn reuse_waveform_on_control(
        &mut self,
        previous: &Self,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<bool, SessionError> {
        let Some(waveform) = previous
            .waveform
            .as_ref()
            .filter(|_| self.facts == previous.facts)
        else {
            return Ok(false);
        };
        let identity = hex_media::SourceFileIdentity::observe(self.path())?;
        if self.was_analysis_restored() && self.has_unchanged_durable_source_stamp() {
            if cancelled() {
                return Err(hex_media::ImportError::Cancelled.into());
            }
        } else {
            let mut reader = self.open_waveform_reader(&mut cancelled)?;
            reader
                .track_complete_verification(self.reader_limits().max_manifest_bytes)?
                .finish(&mut cancelled)?;
        }
        if hex_media::SourceFileIdentity::observe(self.path())? != identity {
            return Err(hex_media::ImportError::SourceChanged.into());
        }
        if let Some(cached) = previous
            .playback_cache()
            .filter(|(cached_identity, _)| Some(*cached_identity) == identity)
        {
            let _ = self.playback_cache.set(cached);
        }
        self.waveform = Some(Arc::clone(waveform));
        Ok(true)
    }
    pub(crate) fn cached_waveform(&self) -> Option<&Arc<Waveform>> {
        self.waveform.as_ref()
    }
    pub(super) fn open_waveform_reader(
        &self,
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<VerifiedWavReader, SessionError> {
        let reader = match VerifiedWavReader::open_verified_with_cancel(
            self.path(),
            self.reader_limits(),
            self.verified_manifest().clone(),
            &mut *cancelled,
        ) {
            Ok(reader) => reader,
            // An unchanged file may have a new mtime. Preserve the existing
            // complete fingerprint check before accepting it.
            Err(hex_media::ImportError::SourceChanged) => VerifiedWavReader::open_with_cancel(
                self.path(),
                self.reader_limits(),
                &mut *cancelled,
            )?,
            Err(error) => return Err(error.into()),
        };
        if reader.fingerprint() != self.fingerprint()
            || reader.sample_rate() != self.source_rate()
            || reader.source_frames() != self.source_frames()
        {
            return Err(SessionError::Invalid(
                "waveform file differs from captured source",
            ));
        }
        Ok(reader)
    }
    #[cfg(test)]
    pub(crate) fn prepare_waveform_on_control(
        &mut self,
        cancelled: impl FnMut() -> bool,
    ) -> Result<(), SessionError> {
        self.prepare_waveform_with_progress(false, cancelled, |_, _| {})
    }

    #[cfg(test)]
    pub(crate) fn prepare_waveform_with_progress(
        &mut self,
        dense: bool,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<(), SessionError> {
        self.prepare_waveform_with_progress_and_peaks(dense, cancelled, progress, |_| {})
    }

    pub(crate) fn prepare_waveform_with_progress_and_peaks(
        &mut self,
        dense: bool,
        mut cancelled: impl FnMut() -> bool,
        mut progress: impl FnMut(usize, usize),
        mut on_peaks: impl FnMut(&PeakBuilder),
    ) -> Result<(), SessionError> {
        let needs_cache =
            dense || self.source_rate() != self.project_rate() || separate_volume(self.path());
        if self.waveform.is_some() && (!needs_cache || self.playback_cache.get().is_some()) {
            return Ok(());
        }
        let identity = hex_media::SourceFileIdentity::observe(self.path())?;
        let mut reader = self.open_waveform_reader(&mut cancelled)?;
        let frames = usize::try_from(self.playback_frames())
            .map_err(|_| SessionError::Invalid("file waveform extent exceeds platform"))?;
        let count = frames.min(MAX_BINS);
        if count == 0 {
            return Err(SessionError::Invalid("empty file waveform"));
        }
        let kernel = ResampleKernel::with_version(
            self.source_rate(),
            self.project_rate(),
            ResampleVersion::for_conversion(self.conversion_version())?,
        )?;
        let plan = ResamplePlan::with_kernel(
            kernel,
            self.source_frames(),
            self.source_frames(),
            self.playback_frames(),
            WINDOW,
        )?;
        let scratch_count = reader.max_window_frames().min(MAX_SCRATCH);
        let mut coverage =
            reader.track_complete_verification(self.reader_limits().max_manifest_bytes)?;
        let mut scratch = Vec::new();
        scratch
            .try_reserve_exact(scratch_count)
            .map_err(|_| SessionError::Allocation)?;
        scratch.resize(scratch_count, [0.0; 2]);
        let mut output = [[0.0; 2]; WINDOW];
        // Reuse the exact converted frames instead of doing sinc conversion
        // or scattered external-volume reads on a playback deadline.
        let mut cache = identity.filter(|_| needs_cache).and_then(|identity| {
            let key = hex_storage::playback_cache::PlaybackKey {
                fingerprint: *self.fingerprint(),
                frames: self.playback_frames(),
                rate: self.project_rate(),
                conversion: self.conversion_version(),
            };
            hex_storage::playback_cache::PlaybackWriter::new(key).map(|writer| (identity, writer))
        });
        let mut peaks = PeakBuilder::new(frames, frames, count)?;
        let mut throttle = PeakPublishThrottle::new();
        // Decode contiguous bounded windows across peak-bin boundaries. Opening
        // a fresh verified read for each tiny bin repeatedly hashes the same raw
        // header/data pages; bin aggregation does not require that extra I/O.
        progress(0, frames);
        while peaks.processed() < frames {
            let cursor = peaks.processed();
            if cancelled() {
                return Err(SessionError::Invalid("file waveform preparation cancelled"));
            }
            let mut take = (frames - cursor).min(WINDOW);
            loop {
                let (first, last) = plan.required_source_range(cursor as u64, take)?;
                if last
                    .checked_sub(first)
                    .is_some_and(|count| count <= scratch_count as u64)
                {
                    break;
                }
                if take == 1 {
                    return Err(SessionError::Invalid(
                        "file waveform source window exceeds reservation",
                    ));
                }
                take /= 2;
            }
            plan.render_verified_coverage_window(
                &mut coverage,
                cursor as u64,
                &mut output[..take],
                &mut scratch,
            )?;
            if let Some((_, writer)) = &mut cache
                && writer.append(&output[..take]).is_err()
            {
                cache = None;
            }
            peaks
                .observe(&output[..take])
                .map_err(SessionError::Invalid)?;
            throttle.maybe_publish(&peaks, &mut on_peaks);
            progress(peaks.processed(), frames);
        }
        if cancelled() {
            return Err(SessionError::Invalid("file waveform preparation cancelled"));
        }
        coverage.finish(&mut cancelled)?;
        let waveform = peaks.finish()?;
        if hex_media::SourceFileIdentity::observe(self.path())? != identity {
            return Err(hex_media::ImportError::SourceChanged.into());
        }
        if let Some((identity, writer)) = cache
            && let Some(finished) = writer.finish()
        {
            let _ = self.playback_cache.set((identity, finished));
        }
        self.waveform = Some(Arc::new(waveform));
        Ok(())
    }
}

#[cfg(unix)]
pub(crate) fn separate_volume(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (
        std::fs::metadata(path),
        std::fs::metadata(std::env::temp_dir()),
    ) {
        (Ok(source), Ok(scratch)) => source.dev() != scratch.dev(),
        _ => false,
    }
}
#[cfg(not(unix))]
pub(crate) fn separate_volume(path: &Path) -> bool {
    path.components().next() != std::env::temp_dir().components().next()
}
