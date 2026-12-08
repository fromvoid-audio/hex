//! Bounded background analysis/playback-cache persistence and warming lane.
//!
//! Project open never blocks on rebuilding a missing `prepared-v1` playback cache
//! when `.hex-analysis` already restored the verified page manifest and waveform
//! peaks, nor on writing `.hex-analysis` / `prepared-v1` persistence files. This
//! lane runs those best-effort disk operations off the session worker, yields
//! immediately when a new open begins (`cancel_active`), and joins cleanly on drop.
use crate::VerifiedAudioFile;
use std::{
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
};

/// Upper bound on queued background cache tasks per project open.
const MAX_WARM_TASKS: usize = 512;

/// Best-effort cache maintenance item deferred off the `Request::Open*` critical path.
pub(in crate::service) enum DeferredCacheTask {
    /// Persist a freshly verified source's `.hex-analysis` sidecar, receipt, and
    /// any already-built `PlaybackCache` into `prepared-v1`.
    PublishAnalysis(VerifiedAudioFile),
    /// Warm a missing `prepared-v1` playback cache for a source whose `.hex-analysis`
    /// manifest and waveform already hit during open, then persist it.
    WarmPlaybackCache {
        source: VerifiedAudioFile,
        dense: bool,
    },
}

struct SharedState {
    pending: Vec<DeferredCacheTask>,
    stop: bool,
}

pub(in crate::service) struct CacheWarmer {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    dir_override: Option<PathBuf>,
    thread: Option<JoinHandle<()>>,
}

impl CacheWarmer {
    pub(in crate::service) fn new(shutdown: Arc<AtomicBool>) -> Self {
        Self::with_dir(shutdown, None)
    }

    fn with_dir(shutdown: Arc<AtomicBool>, dir_override: Option<PathBuf>) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(SharedState {
                    pending: Vec::new(),
                    stop: false,
                }),
                Condvar::new(),
            )),
            generation: Arc::new(AtomicU64::new(0)),
            shutdown,
            dir_override,
            thread: None,
        }
    }

    /// Cancel any in-flight warming work and discard queued tasks so an active
    /// `Request::Open*` does not compete for disk I/O with stale background tasks.
    pub(in crate::service) fn cancel_active(&self) {
        if let Ok(mut guard) = self.shared.0.lock() {
            self.generation.fetch_add(1, Ordering::AcqRel);
            guard.pending.clear();
        } else {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Replace any pending warming batch with `tasks`. Spawns the single
    /// background worker lazily on the first non-empty batch.
    pub(in crate::service) fn replace_batch(&mut self, mut tasks: Vec<DeferredCacheTask>) {
        self.cancel_active();
        if tasks.is_empty() || self.shutdown.load(Ordering::Acquire) {
            return;
        }
        tasks.truncate(MAX_WARM_TASKS);
        if self.thread.is_none() {
            let shared = Arc::clone(&self.shared);
            let generation = Arc::clone(&self.generation);
            let shutdown = Arc::clone(&self.shutdown);
            let dir_override = self.dir_override.clone();
            match thread::Builder::new()
                .name("hex-cache-warm".into())
                .spawn(move || run_warmer(shared, generation, shutdown, dir_override))
            {
                Ok(handle) => self.thread = Some(handle),
                Err(_) => return,
            }
        }
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            guard.pending = tasks;
            cvar.notify_one();
        }
    }
}

impl Drop for CacheWarmer {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        if let Ok(mut guard) = lock.lock() {
            self.generation.fetch_add(1, Ordering::AcqRel);
            guard.pending.clear();
            guard.stop = true;
            cvar.notify_all();
        } else {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_warmer(
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    generation: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    dir_override: Option<PathBuf>,
) {
    let (lock, cvar) = &*shared;
    loop {
        let (batch, expected_gen) = {
            let Ok(mut guard) = lock.lock() else {
                return;
            };
            while guard.pending.is_empty() && !guard.stop && !shutdown.load(Ordering::Acquire) {
                match cvar.wait(guard) {
                    Ok(next) => guard = next,
                    Err(_) => return,
                }
            }
            if guard.stop || shutdown.load(Ordering::Acquire) {
                return;
            }
            let tasks = std::mem::take(&mut guard.pending);
            let current_gen = generation.load(Ordering::Acquire);
            (tasks, current_gen)
        };
        let Some(dir) = dir_override
            .clone()
            .or_else(hex_storage::wav_analysis::cache_directory)
        else {
            continue;
        };
        let cancelled = || {
            shutdown.load(Ordering::Acquire) || generation.load(Ordering::Acquire) != expected_gen
        };
        for task in batch {
            if cancelled() {
                break;
            }
            match task {
                DeferredCacheTask::PublishAnalysis(source) => {
                    let _ = source.publish_analysis(&dir, cancelled);
                }
                DeferredCacheTask::WarmPlaybackCache { mut source, dense } => {
                    if source
                        .prepare_waveform_with_progress_and_peaks(
                            dense,
                            cancelled,
                            |_, _| {},
                            |_| {},
                        )
                        .is_ok()
                        && !cancelled()
                    {
                        let _ = source.publish_analysis(&dir, cancelled);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_media::{VerifiedWavReaderLimits, WavReaderLimits};
    use std::time::{Duration, Instant};

    #[test]
    fn warmer_publishes_analysis_and_warms_missing_playback_cache_in_background() {
        let temp = crate::test_temp::TempDir::new("cache-warmer");
        let wav = temp.join("stem.wav");
        let cache_dir = temp.join("cache");
        crate::write_mono_pcm16_wav(&wav, 48_000, 4096);

        let limits = VerifiedWavReaderLimits::new(
            WavReaderLimits::new(1 << 20, 100_000, 20, 4096),
            64 * 1024,
        );
        let source = VerifiedAudioFile::inspect_with_waveform_inner(
            wav.clone(),
            crate::audio_sources::VerifiedAudioInspectOptions {
                project_rate: 48_000,
                conversion: None,
                limits,
                prepare_waveform: true,
                dense: false,
            },
            || false,
            |_, _| {},
        )
        .expect("inspect");
        assert!(source.needs_analysis_publish());

        let shutdown = Arc::new(AtomicBool::new(false));
        let mut warmer = CacheWarmer::with_dir(Arc::clone(&shutdown), Some(cache_dir.clone()));
        warmer.replace_batch(vec![DeferredCacheTask::PublishAnalysis(source)]);

        // Wait until `.hex-analysis` is published by the background thread.
        let deadline = Instant::now() + Duration::from_secs(3);
        let restored = loop {
            if let Some(loaded) =
                VerifiedAudioFile::load_analysis(&cache_dir, &wav, 48_000, None, limits, || false)
            {
                break loaded;
            }
            assert!(Instant::now() < deadline, "warmer did not publish analysis");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(restored.was_analysis_restored());
        assert!(restored.playback_cache().is_none());
        assert!(restored.needs_background_playback_cache(true));

        // Now warm the missing `prepared-v1` playback cache in the background (dense=true).
        // Retain a clone (modeling `Session::verified_sources`) to verify that warming
        // attaches the playback cache directly to the live session handle without reopen.
        let session_handle = restored.clone();
        warmer.replace_batch(vec![DeferredCacheTask::WarmPlaybackCache {
            source: restored,
            dense: true,
        }]);
        #[cfg(target_os = "macos")]
        {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if session_handle.playback_cache().is_some()
                    && let Some(reopened) = VerifiedAudioFile::load_analysis(
                        &cache_dir,
                        &wav,
                        48_000,
                        None,
                        limits,
                        || false,
                    )
                    && reopened.playback_cache().is_some()
                {
                    assert!(!session_handle.needs_background_playback_cache(true));
                    assert!(!reopened.needs_analysis_publish());
                    assert!(!reopened.needs_background_playback_cache(true));
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "warmer did not populate prepared-v1 playback cache"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = session_handle;
        drop(warmer);
    }

    #[test]
    fn cancel_active_preempts_pending_tasks_and_drops_cleanly() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut warmer = CacheWarmer::new(Arc::clone(&shutdown));
        warmer.cancel_active();
        assert_eq!(warmer.generation.load(Ordering::Acquire), 1);
        warmer.replace_batch(Vec::new());
        assert!(warmer.thread.is_none(), "empty batch must not spawn thread");
        drop(warmer);
    }
}
