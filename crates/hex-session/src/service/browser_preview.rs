//! Browser preview preparation on control/background threads: bounded source
//! decoding, source-rate waveform summaries for drag feedback and output-rate
//! conversion for audition.
//!
//! One [`PreviewSources`] handle is shared by the browser's waveform and
//! resident-fallback jobs. It shares decoded PCM through a small least-recently-
//! used cache keyed by path and source file identity. Concurrent
//! resident requests for a path wait for the same in-flight decode. A cold-load
//! request that exceeds the source or converted frame budget leaves cached PCM
//! intact. For resident ADPCM the decoder validates the encoded blocks and can
//! refuse the converted length before allocating any stereo PCM. For the last such resident
//! refusal, only its validated timing, path and file identity survive. A later
//! request can check its output budget without decoding again. Waiters retry at their own
//! output rate. Incremental fixed-frame WAV audition uses [`PreviewWindowSource`] and can open a
//! separate descriptor while waveform preparation is still running. The
//! waveform never resamples: its bins summarise the source at its own rate and
//! span the converted playback length. Each retained PCM source also keeps its
//! most recently prepared waveform at one project rate, bounded by the same
//! four entries and 4,096 requested peak bins per waveform.
//!
//! Every job takes a cooperative cancellation flag. Resident decoding polls it every
//! 16 KiB read and 65,536 PCM frames, conversion every 65,536 output frames and
//! a waiter every [`LOADING_POLL`], so a superseded job stops within that
//! bounded work and reports [`PreviewFailure::Cancelled`]. Waveform peak scanning
//! also polls at most every 65,536 frames, including for an already cached source.
//! A cancelled or failed decode caches nothing. Window reads check before and
//! after their bounded read and conversion; an individual OS read can still block.
//!
//! Does not own audition playback, publication to the audio callback or the
//! browser's request sequencing; `hex-ui` decides which job is current.
use crate::resident_import::{IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT, explain_decode_limit};
use hex_engine::Audio;
use hex_media::{
    ImportError, Limits, PreviewPcm, ResampleLimits, ResampleVersion, SourceFileIdentity,
    waveform::{Waveform, summarize_preview},
};
use std::{
    collections::VecDeque,
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod window;
pub use window::{BROWSER_PREVIEW_WINDOW_FRAMES, PreviewWindowSource};

// Browser audition is independent of canonical resident-import admission. Bound
// encoded input to 512 MiB and each decoded/converted stereo buffer to 256 MiB.
// Source and converted PCM can coexist during conversion (512 MiB total);
// resident decoding can temporarily hold encoded bytes alongside source PCM.
const BROWSER_PREVIEW_FILE_LIMIT: usize = 512 * 1024 * 1024;
const BROWSER_PREVIEW_FRAME_LIMIT: usize = 32 * 1024 * 1024;
const BROWSER_PREVIEW_BINS: usize = 4096;
/// Decoded sources retained for reuse; the oldest is evicted first.
const SOURCE_CACHE_ENTRIES: usize = 4;
/// Retained decoded PCM across all entries: one maximum-length preview source.
const SOURCE_CACHE_BYTES: usize = BROWSER_PREVIEW_FRAME_LIMIT * std::mem::size_of::<[f32; 2]>();
/// Longest a request waiting on another job's decode goes between cancel checks.
const LOADING_POLL: Duration = Duration::from_millis(10);

/// Bounded audio metadata prepared away from the UI for browser drag feedback.
#[derive(Clone, Debug)]
pub struct AudioPreview {
    pub playback_frames: u64,
    pub sample_rate: u32,
    pub waveform: Arc<Waveform>,
}

/// Why a preview job produced no result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewFailure {
    /// The caller's cancellation flag was observed; nothing was cached.
    Cancelled,
    /// The opened file no longer matches its observed path or identity.
    SourceChanged,
    /// The fixed-frame source exceeds the shared decoded frame budget.
    SourceFrameLimit,
    /// Converted audio exceeds the frame budget shared by windowed and resident playback.
    OutputFrameLimit,
    /// A lowercase, user-presentable explanation.
    Failed(String),
}

impl PreviewFailure {
    fn from_import(error: ImportError) -> Self {
        match error {
            ImportError::LimitExceeded("source frames" | "decoded frames") => {
                Self::SourceFrameLimit
            }
            ImportError::LimitExceeded("output frames") => Self::OutputFrameLimit,
            ImportError::Cancelled => Self::Cancelled,
            ImportError::SourceChanged => Self::SourceChanged,
            other => Self::Failed(hex_storage::text::lowercase_outside_verbatim(
                &other.to_string(),
            )),
        }
    }
}

impl fmt::Display for PreviewFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("sample preview cancelled"),
            Self::SourceChanged => {
                f.write_str("audio file changed while preparing preview · retry")
            }
            Self::SourceFrameLimit => ImportError::LimitExceeded("decoded frames").fmt(f),
            Self::OutputFrameLimit => ImportError::LimitExceeded("output frames").fmt(f),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// Shared, bounded decoded-source cache for one browser's preview jobs.
/// Cloning shares the cache. Its lock is held only for bookkeeping, never
/// while decoding, and is never taken by the audio callback.
#[derive(Clone, Default)]
pub struct PreviewSources {
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    cache: Mutex<Cache>,
    /// Signalled whenever an in-flight decode finishes, successfully or not.
    loaded: Condvar,
}

#[derive(Default)]
struct Cache {
    /// Most recently used first.
    entries: VecDeque<Entry>,
    refused_source: Option<RefusedSource>,
    /// Paths with a decode in flight; at most one decode per path.
    loading: Vec<PathBuf>,
    #[cfg(test)]
    decodes: usize,
    #[cfg(test)]
    waiting: Option<std::sync::mpsc::Sender<()>>,
}

struct RefusedSource {
    path: PathBuf,
    identity: SourceFileIdentity,
    frames: u64,
    rate: u32,
}

struct Entry {
    path: PathBuf,
    identity: SourceFileIdentity,
    audio: Audio,
    waveform: Option<AudioPreview>,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.audio
            .pcm_capacity_frames()
            .saturating_mul(std::mem::size_of::<[f32; 2]>())
    }
}

/// RAII guard ensuring an in-flight `cache.loading` path is removed and all
/// waiting threads are woken even if decoding returns early or unwinds.
struct LoadingGuard<'a> {
    sources: &'a PreviewSources,
    path: PathBuf,
    active: bool,
}

impl<'a> LoadingGuard<'a> {
    fn new(sources: &'a PreviewSources, path: PathBuf) -> Self {
        Self {
            sources,
            path,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for LoadingGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut cache = self.sources.lock();
        cache.loading.retain(|loading| loading != &self.path);
        drop(cache);
        self.sources.shared.loaded.notify_all();
    }
}

impl PreviewSources {
    /// Mark `cancel` and wake any threads waiting on an in-flight decode so
    /// cancelled waiters exit promptly rather than sleeping until `LOADING_POLL`.
    pub fn cancel_and_wake(&self, cancel: &AtomicBool) {
        cancel.store(true, Ordering::Release);
        let _guard = self.lock();
        drop(_guard);
        self.shared.loaded.notify_all();
    }

    /// Wake any threads waiting on an in-flight decode after a caller has set
    /// a cancellation flag.
    pub fn notify_cancel(&self) {
        let _guard = self.lock();
        drop(_guard);
        self.shared.loaded.notify_all();
    }
    /// Waveform metadata for drag feedback without sample-rate conversion: the
    /// source-rate peak summary, spanning the converted playback length at
    /// `project_sample_rate`.
    pub fn prepare_waveform(
        &self,
        path: impl AsRef<Path>,
        project_sample_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<AudioPreview, PreviewFailure> {
        let path = path.as_ref();
        let source = self.source(path, project_sample_rate, cancel)?;
        if let Some(preview) = self
            .lock()
            .entry_for_source(path, &source)
            .and_then(|entry| entry.waveform.as_ref())
            .filter(|preview| preview.sample_rate == project_sample_rate)
            .cloned()
        {
            return if cancel.load(Ordering::Relaxed) {
                Err(PreviewFailure::Cancelled)
            } else {
                Ok(preview)
            };
        }
        let preview = waveform_from_source(&source, project_sample_rate, cancel)?;
        // A replacement may have been decoded while we scanned. Publish only to
        // the same PCM owner and release the old summary after unlocking.
        let retired = self
            .lock()
            .entry_for_source(path, &source)
            .and_then(|entry| entry.waveform.replace(preview.clone()));
        drop(retired);
        Ok(preview)
    }

    /// Finite stereo PCM at the actual output rate for a browser one-shot.
    /// Supports streamable (fixed-frame) WAV files up to 512 MiB, with at most
    /// 33,554,432 frames both before and after conversion (256 MiB per stereo
    /// f32 buffer); import can stream those when a source reservation is
    /// available. Resident-only WAV encodings such as ADPCM keep the resident
    /// import caps. Other resource constraints can still refuse an import.
    /// Never truncates a source.
    pub fn prepare_playback(
        &self,
        path: impl AsRef<Path>,
        output_sample_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<Audio, PreviewFailure> {
        let source = self.source(path.as_ref(), output_sample_rate, cancel)?;
        Self::prepare_resident_playback(&source, output_sample_rate, cancel)
    }

    /// Prepare audition PCM from a captured resident source without reopening
    /// its path. Applies the same output-rate conversion and bounds as file audition.
    pub fn prepare_resident_playback(
        source: &Audio,
        output_sample_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<Audio, PreviewFailure> {
        hex_media::resample_cancellable(
            source,
            output_sample_rate,
            ResampleLimits {
                max_source_frames: BROWSER_PREVIEW_FRAME_LIMIT,
                max_output_frames: BROWSER_PREVIEW_FRAME_LIMIT,
            },
            ResampleVersion::V1,
            cancel,
        )
        .map_err(PreviewFailure::from_import)
    }

    /// Decoded source PCM, from the cache when the file is unchanged.
    fn source(
        &self,
        path: &Path,
        output_rate: u32,
        cancel: &AtomicBool,
    ) -> Result<Audio, PreviewFailure> {
        let mut loading_guard = loop {
            if cancel.load(Ordering::Acquire) {
                return Err(PreviewFailure::Cancelled);
            }
            // Never stat under the shared lock. A failed stat leaves the
            // actual error to the decoder.
            let identity = SourceFileIdentity::observe(path).ok().flatten();
            let mut cache = self.lock();
            if cancel.load(Ordering::Acquire) {
                return Err(PreviewFailure::Cancelled);
            }
            if let Some(audio) = identity.and_then(|identity| cache.take_hit(path, identity)) {
                return Ok(audio);
            }
            if let Some(source) = &cache.refused_source
                && source.path == path
                && Some(source.identity) == identity
                && let Some(refusal) =
                    preview_frame_refusal(source.frames, source.rate, output_rate)
            {
                return Err(refusal);
            }
            if !cache.loading.iter().any(|loading| loading == path) {
                let path_buf = path.to_path_buf();
                cache.loading.push(path_buf.clone());
                #[cfg(test)]
                {
                    cache.decodes += 1;
                }
                break LoadingGuard::new(self, path_buf);
            }
            #[cfg(test)]
            if let Some(signal) = cache.waiting.take() {
                let _ = signal.send(());
            }
            // Poll cancellation while loading, then observe the path afresh.
            // A newly cached decode can already belong to a replaced file.
            while cache.loading.iter().any(|loading| loading == path) {
                if cancel.load(Ordering::Acquire) {
                    return Err(PreviewFailure::Cancelled);
                }
                cache = self
                    .shared
                    .loaded
                    .wait_timeout(cache, LOADING_POLL)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        };
        let mut refused_source = None;
        let decoded =
            decode_preview_source(path, output_rate, cancel).and_then(|(result, identity)| {
                match result {
                    PreviewPcm::Decoded(audio) => Ok((audio, identity)),
                    PreviewPcm::OutputFrameLimit {
                        source_frames,
                        sample_rate,
                    } => {
                        refused_source = identity.map(|identity| RefusedSource {
                            path: path.to_path_buf(),
                            identity,
                            frames: source_frames,
                            rate: sample_rate,
                        });
                        Err(PreviewFailure::OutputFrameLimit)
                    }
                }
            });
        let mut cache = self.lock();
        if let Some(source) = refused_source {
            cache.refused_source = Some(source);
        }
        cache.loading.retain(|loading| loading != path);
        loading_guard.disarm();
        let mut retired = Vec::new();
        if let Ok((audio, Some(identity))) = &decoded {
            retired = cache.insert(
                Entry {
                    path: path.to_path_buf(),
                    identity: *identity,
                    audio: audio.clone(),
                    waveform: None,
                },
                SOURCE_CACHE_BYTES,
            );
        }
        drop(cache);
        self.shared.loaded.notify_all();
        drop(retired);
        decoded.map(|(audio, _)| audio)
    }

    #[cfg(test)]
    pub(super) fn decode_count(&self) -> usize {
        self.lock().decodes
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        // Bookkeeping stays consistent at every unlock, so a poisoned lock
        // (impossible without a panic elsewhere) is still usable.
        self.shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Post-decode waveform work shares the job's cancellation flag.
fn waveform_from_source(
    source: &Audio,
    project_sample_rate: u32,
    cancel: &AtomicBool,
) -> Result<AudioPreview, PreviewFailure> {
    let source_frames = u64::try_from(source.frames().len())
        .map_err(|_| PreviewFailure::Failed("source frame count exceeds range".into()))?;
    let playback_frames = hex_project::converted_frame_count(
        source_frames,
        source.sample_rate(),
        project_sample_rate,
    )
    .map_err(|error| PreviewFailure::Failed(error.0.into()))?;
    // The same refusal audition conversion applies to its output buffer.
    let playback_len = usize::try_from(playback_frames)
        .ok()
        .filter(|frames| *frames <= BROWSER_PREVIEW_FRAME_LIMIT)
        .ok_or_else(|| PreviewFailure::from_import(ImportError::LimitExceeded("output frames")))?;
    let waveform = summarize_preview(source, playback_len, BROWSER_PREVIEW_BINS, cancel)
        .map_err(PreviewFailure::from_import)?;
    Ok(AudioPreview {
        playback_frames,
        sample_rate: project_sample_rate,
        waveform: Arc::new(waveform),
    })
}

impl Cache {
    fn entry_for_source(&mut self, path: &Path, source: &Audio) -> Option<&mut Entry> {
        self.entries
            .iter_mut()
            .find(|entry| entry.path == path && entry.audio.shares_pcm_with(source))
    }

    fn take_hit(&mut self, path: &Path, identity: SourceFileIdentity) -> Option<Audio> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.path == path && entry.identity == identity)?;
        let entry = self.entries.remove(index)?;
        let audio = entry.audio.clone();
        self.entries.push_front(entry);
        Some(audio)
    }

    /// Return displaced audio so the caller can release large allocations
    /// after unlocking and waking waiters.
    fn insert(&mut self, entry: Entry, budget: usize) -> Vec<Entry> {
        let mut retired = Vec::new();
        if let Some(index) = self.entries.iter().position(|e| e.path == entry.path)
            && let Some(old) = self.entries.remove(index)
        {
            retired.push(old);
        }
        if entry.bytes() > budget {
            retired.push(entry);
            return retired;
        }
        self.entries.push_front(entry);
        let mut bytes: usize = self.entries.iter().map(Entry::bytes).sum();
        while self.entries.len() > SOURCE_CACHE_ENTRIES || bytes > budget {
            let Some(evicted) = self.entries.pop_back() else {
                break;
            };
            bytes -= evicted.bytes();
            retired.push(evicted);
        }
        retired
    }
}

/// Decode under the browser limits: streamable WAV up to the preview caps,
/// anything else under the resident import caps. Returns the decoded file's
/// identity for caching; `None` when the platform reports no mtime.
fn decode_preview_source(
    path: &Path,
    output_rate: u32,
    cancel: &AtomicBool,
) -> Result<(PreviewPcm, Option<SourceFileIdentity>), PreviewFailure> {
    if super::LibraryItemKind::from_path(path).is_some() {
        let identity = SourceFileIdentity::observe(path).map_err(PreviewFailure::from_import)?;
        let (rate, frames) = hex_storage::library_item::preview(path)
            .map_err(|e| PreviewFailure::Failed(e.to_string()))?;
        if cancel.load(Ordering::Acquire) {
            return Err(PreviewFailure::Cancelled);
        }
        if SourceFileIdentity::observe(path).map_err(PreviewFailure::from_import)? != identity {
            return Err(PreviewFailure::SourceChanged);
        }
        let audio = Audio::new(rate, frames).map_err(|e| PreviewFailure::Failed(e.to_string()))?;
        return Ok((PreviewPcm::Decoded(audio), identity));
    }
    // This probe reads only the header. A failed probe takes the resident path.
    let probe = hex_media::WavFrameReader::open(
        path,
        hex_media::WavReaderLimits::new(u64::MAX, u64::MAX, 32, 0),
    )
    .ok();
    decode_probed_source(path, probe, output_rate, cancel)
}

fn preview_frame_refusal(
    source_frames: u64,
    source_rate: u32,
    output_rate: u32,
) -> Option<PreviewFailure> {
    if source_frames > BROWSER_PREVIEW_FRAME_LIMIT as u64 {
        return Some(PreviewFailure::SourceFrameLimit);
    }
    hex_project::converted_frame_count(source_frames, source_rate, output_rate)
        .is_ok_and(|frames| frames > BROWSER_PREVIEW_FRAME_LIMIT as u64)
        .then_some(PreviewFailure::OutputFrameLimit)
}

/// Decode after the fixed-frame probe, refusing a file replaced since probing.
pub(super) fn decode_probed_source(
    path: &Path,
    probe: Option<hex_media::WavFrameReader>,
    output_rate: u32,
    cancel: &AtomicBool,
) -> Result<(PreviewPcm, Option<SourceFileIdentity>), PreviewFailure> {
    let decode = |limits| {
        hex_media::decode_audio_file_for_preview(
            path,
            limits,
            output_rate,
            BROWSER_PREVIEW_FRAME_LIMIT as u64,
            cancel,
        )
    };
    let Some(reader) = probe else {
        return decode(Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT))
            .map_err(|error| PreviewFailure::from_import(explain_decode_limit(error)));
    };
    if let Some(refusal) =
        preview_frame_refusal(reader.source_frames(), reader.sample_rate(), output_rate)
    {
        if cancel.load(Ordering::Relaxed) {
            return Err(PreviewFailure::Cancelled);
        }
        let identity = SourceFileIdentity::observe(path).map_err(PreviewFailure::from_import)?;
        if !reader.matches_file_identity(identity) {
            return Err(PreviewFailure::SourceChanged);
        }
        // Preserve the decoder's input-byte refusal for an oversized container.
        if identity.is_some_and(|id| id.len() <= BROWSER_PREVIEW_FILE_LIMIT as u64) {
            return Err(refusal);
        }
    }
    let (result, identity) = decode(Limits::new(
        BROWSER_PREVIEW_FILE_LIMIT,
        BROWSER_PREVIEW_FRAME_LIMIT,
    ))
    .map_err(PreviewFailure::from_import)?;
    if !reader.matches_file_identity(identity) {
        return Err(PreviewFailure::SourceChanged);
    }
    Ok((result, identity))
}

#[cfg(test)]
mod tests;
