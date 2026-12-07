//! Bounded parallel verification pool for file-backed assets during `Request::Open*`.
//!
//! Uses `std::thread::scope` with a tight worker cap (`<= 8` on the scratch/local
//! volume, `<= 4` on separate/external volumes, `1` inline when `items.len() <= 1`)
//! so all threads join deterministically before return, cooperative cancellation
//! stops sibling workers immediately, and post-pass reservation/error checks stay
//! 100% deterministic in asset order.
use super::*;
use crate::VerifiedAudioFile;
use crate::verified_import::{VerifyFileContext, verify_verified_audio_file};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
};

const MAX_LOCAL_WORKERS: usize = 8;
const MAX_EXTERNAL_WORKERS: usize = 4;

pub(super) struct ParallelVerifyItem<'a> {
    pub(super) conversion: u32,
    pub(super) path: PathBuf,
    pub(super) previous: Option<&'a VerifiedAudioFile>,
    pub(super) dense: bool,
}

pub(super) struct ParallelVerifyConfig<'a> {
    pub(super) project_rate: u32,
    pub(super) want_waveform: bool,
    pub(super) defer_cache_work: bool,
    pub(super) allow_adpcm_fallback: bool,
    pub(super) reservation: SourcePlanReservation,
    pub(super) shutdown: &'a AtomicBool,
    pub(super) progress: Option<&'a open_progress::ProjectOpenGuard>,
}

fn verify_worker_count(item_count: usize, separate_volume: bool, available_cpus: usize) -> usize {
    if item_count <= 1 {
        return item_count;
    }
    let cap = if separate_volume {
        MAX_EXTERNAL_WORKERS
    } else {
        MAX_LOCAL_WORKERS
    };
    available_cpus.max(1).min(cap).min(item_count)
}

fn is_adpcm_resident_only(error: &SessionError) -> bool {
    matches!(
        error,
        SessionError::Media(hex_media::ImportError::Invalid(
            "adpcm is supported by resident import only",
        ))
    )
}

fn is_verify_cancelled(error: &SessionError) -> bool {
    matches!(
        error,
        SessionError::Media(hex_media::ImportError::Cancelled)
            | SessionError::Invalid("file source import cancelled")
    )
}

pub(super) enum ParallelVerifyOutcome {
    Verified(VerifiedAudioFile),
    Failed(SessionError),
    /// Stopped early because a sibling asset in the same batch hit a fatal
    /// verification error; carries that deterministic first sibling failure so
    /// callers never misreport an internal abort as user cancellation.
    AbortedBySibling(String),
    Cancelled,
}

enum SlotOutcome {
    Verified(VerifiedAudioFile),
    Failed(SessionError),
    SiblingAborted,
    Cancelled,
}

fn percent_for(done: usize, total: usize) -> u8 {
    if total == 0 {
        0
    } else {
        ((u128::from(done as u64) * 100) / u128::from(total as u64)).min(100) as u8
    }
}

/// Verify all `items` using a bounded thread scope and return one outcome per
/// input item in exact input order.
pub(super) fn verify_assets_in_parallel<'a>(
    items: &[ParallelVerifyItem<'a>],
    config: ParallelVerifyConfig<'a>,
) -> Vec<ParallelVerifyOutcome> {
    if items.is_empty() {
        return Vec::new();
    }
    let separate_volume = items
        .first()
        .is_some_and(|item| crate::audio_sources::separate_volume(&item.path));
    let available_cpus = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1);
    let worker_count = verify_worker_count(items.len(), separate_volume, available_cpus);
    let slots: Vec<Mutex<Option<SlotOutcome>>> =
        (0..items.len()).map(|_| Mutex::new(None)).collect();
    let next_index = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let remaining_manifest = AtomicUsize::new(config.reservation.max_manifest_bytes);
    let worker_percents: Vec<AtomicU8> = (0..worker_count).map(|_| AtomicU8::new(0)).collect();
    let external_cancelled = || {
        config.progress.map_or_else(
            || config.shutdown.load(Ordering::Acquire),
            |guard| guard.is_cancelled(config.shutdown),
        )
    };

    let run_worker = |worker_id: usize| {
        let worker_cancelled = || abort.load(Ordering::Acquire) || external_cancelled();
        loop {
            if worker_cancelled() {
                break;
            }
            let idx = next_index.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(idx) else {
                break;
            };
            let remaining = remaining_manifest.load(Ordering::Acquire);
            let outcome = if remaining == 0 {
                Err(SessionError::Invalid(
                    "source manifest metadata limit reached",
                ))
            } else {
                let mut limits = config.reservation.reader;
                limits.max_manifest_bytes = limits.max_manifest_bytes.min(remaining);
                verify_verified_audio_file(
                    VerifyFileContext {
                        path: item.path.clone(),
                        project_rate: config.project_rate,
                        conversion: Some(item.conversion),
                        limits,
                        want_waveform: config.want_waveform,
                        dense: item.dense,
                        defer_cache_work: config.defer_cache_work,
                        previous: item.previous,
                        shutdown: config.shutdown,
                    },
                    &worker_cancelled,
                    |_, done, total| {
                        let pct = percent_for(done, total);
                        worker_percents[worker_id].store(pct, Ordering::Relaxed);
                        if let Some(guard) = config.progress {
                            let peak = worker_percents
                                .iter()
                                .map(|slot| slot.load(Ordering::Relaxed))
                                .max()
                                .unwrap_or(0);
                            guard.set_active_file_percent(peak);
                        }
                    },
                    |_| {},
                )
            };
            worker_percents[worker_id].store(0, Ordering::Relaxed);
            let slot_outcome = match outcome {
                Ok(source) => {
                    let _ = remaining_manifest.fetch_update(
                        Ordering::AcqRel,
                        Ordering::Acquire,
                        |cur| Some(cur.saturating_sub(source.manifest_bytes())),
                    );
                    if let Some(guard) = config.progress {
                        guard.record_completed_file();
                    }
                    SlotOutcome::Verified(source)
                }
                Err(err) if is_verify_cancelled(&err) => {
                    if external_cancelled() {
                        SlotOutcome::Cancelled
                    } else {
                        SlotOutcome::SiblingAborted
                    }
                }
                Err(err) => {
                    if !(config.allow_adpcm_fallback && is_adpcm_resident_only(&err)) {
                        abort.store(true, Ordering::Release);
                    }
                    SlotOutcome::Failed(err)
                }
            };
            if let Ok(mut slot) = slots[idx].lock() {
                *slot = Some(slot_outcome);
            }
        }
    };

    std::thread::scope(|scope| {
        for worker_id in 1..worker_count {
            let _ = std::thread::Builder::new()
                .name(format!("hex-open-verify-{worker_id}"))
                .spawn_scoped(scope, move || run_worker(worker_id));
        }
        // Run worker 0 inline so single-item opens spawn zero threads and
        // multi-item opens always make progress even if OS thread spawn fails.
        run_worker(0);
    });

    let raw: Vec<Option<SlotOutcome>> = slots
        .into_iter()
        .map(|slot| slot.into_inner().ok().flatten())
        .collect();
    let first_abort_error = raw.iter().find_map(|slot| match slot {
        Some(SlotOutcome::Failed(err))
            if !(config.allow_adpcm_fallback && is_adpcm_resident_only(err)) =>
        {
            Some(err.to_string())
        }
        _ => None,
    });
    let cancelled_now = external_cancelled();
    raw.into_iter()
        .map(|slot| match slot {
            Some(SlotOutcome::Verified(source)) => ParallelVerifyOutcome::Verified(source),
            Some(SlotOutcome::Failed(err)) => ParallelVerifyOutcome::Failed(err),
            Some(SlotOutcome::Cancelled) => ParallelVerifyOutcome::Cancelled,
            Some(SlotOutcome::SiblingAborted) | None => {
                if cancelled_now {
                    ParallelVerifyOutcome::Cancelled
                } else if let Some(msg) = first_abort_error.as_ref() {
                    ParallelVerifyOutcome::AbortedBySibling(msg.clone())
                } else {
                    ParallelVerifyOutcome::Cancelled
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourcePlanReservation;
    use hex_media::{VerifiedWavReaderLimits, WavReaderLimits};

    #[test]
    fn worker_count_caps_by_volume_kind_and_item_count() {
        assert_eq!(verify_worker_count(0, false, 16), 0);
        assert_eq!(verify_worker_count(1, false, 16), 1);
        assert_eq!(verify_worker_count(3, false, 16), 3);
        assert_eq!(verify_worker_count(100, false, 16), MAX_LOCAL_WORKERS);
        assert_eq!(verify_worker_count(100, true, 16), MAX_EXTERNAL_WORKERS);
        assert_eq!(verify_worker_count(100, false, 2), 2);
        assert_eq!(verify_worker_count(100, true, 0), 1);
    }

    #[test]
    fn parallel_verify_preserves_asset_order_and_updates_progress_across_multiple_files() {
        let dir = crate::test_temp::TempDir::new("parallel-verify");
        let mut paths = Vec::new();
        for i in 0..8 {
            let wav = dir.join(format!("stem_{i}.wav"));
            crate::write_mono_pcm16_wav(&wav, 48_000, 1024 + (i as u32) * 128);
            paths.push(wav);
        }
        let items: Vec<ParallelVerifyItem<'_>> = paths
            .iter()
            .enumerate()
            .map(|(idx, path)| ParallelVerifyItem {
                conversion: hex_project::IDENTITY_CONVERSION,
                path: path.clone(),
                previous: None,
                dense: idx >= 48,
            })
            .collect();

        let reservation = SourcePlanReservation {
            max_retained_sources: 32,
            max_path_bytes: 64 * 1024,
            max_manifest_bytes: 1024 * 1024,
            reader: VerifiedWavReaderLimits::new(
                WavReaderLimits::new(1 << 24, 1 << 22, 64, 4096),
                256 * 1024,
            ),
        };
        let shutdown = AtomicBool::new(false);
        let tracker = Arc::new(open_progress::ProjectOpenTracker::new(
            client::WakeHook::default(),
        ));
        let token = tracker.reserve_token();
        tracker.record_submitted(token);
        let guard = tracker.begin(Some(token), &shutdown).expect("begin");
        guard.begin_media_verification(items.len());

        let results = verify_assets_in_parallel(
            &items,
            ParallelVerifyConfig {
                project_rate: 48_000,
                want_waveform: true,
                defer_cache_work: true,
                allow_adpcm_fallback: true,
                reservation,
                shutdown: &shutdown,
                progress: Some(&guard),
            },
        );
        assert_eq!(results.len(), 8);
        for (i, outcome) in results.into_iter().enumerate() {
            let ParallelVerifyOutcome::Verified(source) = outcome else {
                panic!("expected verified source at slot {i}");
            };
            assert_eq!(source.path(), paths[i].as_path());
            assert_eq!(source.source_frames(), 1024 + (i as u64) * 128);
            assert!(source.cached_waveform().is_some());
        }
        assert_eq!(tracker.snapshot().completed_files, 8);
    }

    #[test]
    fn parallel_verify_stops_promptly_when_cancelled() {
        let dir = crate::test_temp::TempDir::new("parallel-verify-cancel");
        let mut paths = Vec::new();
        for i in 0..4 {
            let wav = dir.join(format!("stem_{i}.wav"));
            crate::write_mono_pcm16_wav(&wav, 48_000, 1024);
            paths.push(wav);
        }
        let items: Vec<ParallelVerifyItem<'_>> = paths
            .iter()
            .map(|path| ParallelVerifyItem {
                conversion: hex_project::IDENTITY_CONVERSION,
                path: path.clone(),
                previous: None,
                dense: false,
            })
            .collect();
        let reservation = SourcePlanReservation {
            max_retained_sources: 32,
            max_path_bytes: 64 * 1024,
            max_manifest_bytes: 1024 * 1024,
            reader: VerifiedWavReaderLimits::new(
                WavReaderLimits::new(1 << 24, 1 << 22, 64, 4096),
                256 * 1024,
            ),
        };
        let shutdown = AtomicBool::new(true);
        let results = verify_assets_in_parallel(
            &items,
            ParallelVerifyConfig {
                project_rate: 48_000,
                want_waveform: true,
                defer_cache_work: true,
                allow_adpcm_fallback: true,
                reservation,
                shutdown: &shutdown,
                progress: None,
            },
        );
        assert_eq!(results.len(), 4);
        assert!(
            results
                .iter()
                .all(|outcome| matches!(outcome, ParallelVerifyOutcome::Cancelled))
        );
    }

    #[test]
    fn parallel_verify_preserves_root_cause_error_on_sibling_abort() {
        let dir = crate::test_temp::TempDir::new("parallel-verify-sibling-abort");
        let valid = dir.join("valid_large.wav");
        crate::write_mono_pcm16_wav(&valid, 48_000, 48_000 * 4);
        let missing = dir.join("missing.wav");
        let mut items = Vec::new();
        // Put larger valid files before and after a fast-failing missing asset so
        // sibling workers either get interrupted mid-verify or never start.
        for _ in 0..3 {
            items.push(ParallelVerifyItem {
                conversion: hex_project::IDENTITY_CONVERSION,
                path: valid.clone(),
                previous: None,
                dense: false,
            });
        }
        items.push(ParallelVerifyItem {
            conversion: hex_project::IDENTITY_CONVERSION,
            path: missing.clone(),
            previous: None,
            dense: false,
        });
        for _ in 0..8 {
            items.push(ParallelVerifyItem {
                conversion: hex_project::IDENTITY_CONVERSION,
                path: valid.clone(),
                previous: None,
                dense: false,
            });
        }
        let reservation = SourcePlanReservation {
            max_retained_sources: 32,
            max_path_bytes: 64 * 1024,
            max_manifest_bytes: 1024 * 1024,
            reader: VerifiedWavReaderLimits::new(
                WavReaderLimits::new(1 << 24, 1 << 22, 64, 4096),
                256 * 1024,
            ),
        };
        let shutdown = AtomicBool::new(false);
        let results = verify_assets_in_parallel(
            &items,
            ParallelVerifyConfig {
                project_rate: 48_000,
                want_waveform: true,
                defer_cache_work: true,
                allow_adpcm_fallback: false,
                reservation,
                shutdown: &shutdown,
                progress: None,
            },
        );
        assert_eq!(results.len(), items.len());
        let first_error = results
            .iter()
            .find_map(|outcome| match outcome {
                ParallelVerifyOutcome::Verified(_) => None,
                ParallelVerifyOutcome::Failed(err) => Some(err.to_string()),
                ParallelVerifyOutcome::AbortedBySibling(msg) => Some(msg.clone()),
                ParallelVerifyOutcome::Cancelled => {
                    panic!("sibling abort must not surface as external cancellation")
                }
            })
            .expect("missing asset must fail batch");
        assert!(
            !first_error.contains("cancelled"),
            "expected real missing-file error, got: {first_error}"
        );
    }
}
