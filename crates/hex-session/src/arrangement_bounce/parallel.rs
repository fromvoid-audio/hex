//! Bounded-concurrency parallel bounce execution and post-render media prep.
//!
//! Renders independent bounce items across a bounded worker pool (up to CPU
//! core count, capped at 16) using Longest-Processing-Time-First scheduling so
//! heavy tracks start immediately and do not form a tail straggler. Preparation
//! stays on the Session coordinator thread so `&mut dyn WorkerAudioSink` and
//! live VST3 host boundaries remain single-threaded, with automatic backpressure
//! when concurrent in-flight workers reach memory or plugin capacity.
//!
//! Each rendered WAV is decoded into resident PCM when it fits within the
//! per-file resident caps and remaining resident frame budget, or verified as a
//! streamed `VerifiedAudioFile` (with single-pass waveform extraction and
//! analysis caching) on the same worker thread when it overflows resident limits.
use crate::{
    DocumentAudioMode, PreparedImport, Session, SourcePlanReservation, VerifiedAudioFile,
    resident_import::{IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT},
};
use hex_project::{BounceFile, BounceTarget, BounceTrack, Project};
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

/// Upper bound on concurrent bounce render/verify workers.
const MAX_PARALLEL_BOUNCE_WORKERS: usize = 16;

/// Prepared media for one rendered bounce file: either resident PCM or a
/// content-verified file-backed streamed source.
pub(crate) enum PreparedBounceMedia {
    Resident(PreparedImport),
    Verified(VerifiedAudioFile),
}

/// Prepared isolated runtime and its accounted control/engine runtime bytes.
pub(crate) struct PreparedBounceWork<R> {
    pub(crate) runtime: R,
    pub(crate) runtime_bytes: usize,
}

/// Preparation failure distinguishing transient saturation from fatal refusal.
pub(crate) enum PrepareBounceError {
    /// Transient capacity saturation (e.g. concurrent runtime/plugin budget)
    /// while other workers are in flight; waiting for an in-flight item to
    /// finish and release its resources allows preparation to succeed.
    Backpressure(String),
    Fatal(String),
}

impl PrepareBounceError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Backpressure(message) | Self::Fatal(message) => message,
        }
    }
}

pub(crate) fn worker_count_for(items: usize) -> usize {
    if items <= 1 {
        return 1;
    }
    let cores = thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    // Leave CPU headroom for the real-time audio callback, disk stream worker,
    // and UI thread while bouncing in parallel during live playback.
    let budget = if cores >= 4 { cores - 2 } else { cores };
    budget.clamp(1, MAX_PARALLEL_BOUNCE_WORKERS).min(items)
}

/// Prepare media for one newly rendered float32 WAV: resident PCM if it fits
/// per-file caps and the remaining resident frame budget; otherwise verified
/// streamed `VerifiedAudioFile` when the session has a source reservation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_bounce_media(
    path: &Path,
    frames: u64,
    sample_rate: u32,
    audio_mode: DocumentAudioMode,
    source_reservation: Option<SourcePlanReservation>,
    dense: bool,
    remaining_resident_frames: &AtomicU64,
    cancelled: &(impl Fn() -> bool + Sync),
) -> Result<PreparedBounceMedia, String> {
    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let file_bytes = fs::metadata(path)
        .map_err(|e| format!("could not inspect rendered bounce wav: {e}"))?
        .len();
    let fits_resident_file = audio_mode == DocumentAudioMode::Resident
        && file_bytes <= IMPORT_FILE_LIMIT as u64
        && frames <= IMPORT_FRAME_LIMIT as u64;
    if fits_resident_file && try_reserve_resident_frames(remaining_resident_frames, frames) {
        let decoded = hex_media::decode_wav_file(
            path,
            hex_media::Limits::new(IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT),
        )
        .map_err(|e| e.to_string())?;
        let prepared = PreparedImport::new(decoded).map_err(|e| e.to_string())?;
        let actual = prepared.retained_pcm_frames().map_err(|e| e.to_string())?;
        let extra = actual.saturating_sub(frames);
        if extra == 0 || try_reserve_resident_frames(remaining_resident_frames, extra) {
            return Ok(PreparedBounceMedia::Resident(prepared));
        }
        // Decoded Vec capacity exceeded remaining resident headroom: refund and
        // spill this output into a content-verified streamed source instead.
        remaining_resident_frames.fetch_add(frames, Ordering::AcqRel);
        drop(prepared);
    }
    if let Some(reservation) = source_reservation {
        let want_waveform = audio_mode == DocumentAudioMode::Resident;
        let source = VerifiedAudioFile::inspect_with_waveform_and_peaks(
            path.to_path_buf(),
            sample_rate,
            None,
            reservation.reader,
            want_waveform,
            dense,
            cancelled,
            |_, _| {},
            &mut |_: &hex_media::waveform::PeakBuilder| {},
        )
        .map_err(|e| e.to_string())?;
        if let Some(dir) = hex_storage::wav_analysis::cache_directory() {
            let _ = source.publish_analysis(&dir, cancelled);
        }
        return Ok(PreparedBounceMedia::Verified(source));
    }
    Err("bounce exceeds resident frame limit".into())
}

fn try_reserve_resident_frames(remaining: &AtomicU64, frames: u64) -> bool {
    remaining
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |available| {
            available.checked_sub(frames)
        })
        .is_ok()
}

struct WorkerTask<'a, R> {
    index: usize,
    path: PathBuf,
    source: Project,
    runtime: R,
    runtime_bytes: usize,
    item: &'a BounceTrack,
    item_control: hex_export::ExportControl,
}

struct WorkerDone {
    index: usize,
    runtime_bytes: usize,
    published: Option<PathBuf>,
    outcome: Result<(PreparedBounceMedia, BounceFile), String>,
}

/// Render and prepare every planned bounce item across a bounded worker pool,
/// returning outputs in canonical `plan` order. Every published path (even from
/// partial runs that fail or cancel) is appended to `published` for cleanup.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_bounce_plan<R: Send>(
    session: &Session,
    target: &BounceTarget,
    in_place: bool,
    plan: &[BounceTrack],
    paths: &[PathBuf],
    control: &hex_export::ExportControl,
    resident_frame_budget: Option<u64>,
    published: &mut Vec<PathBuf>,
    mut prepare: impl FnMut(
        &Session,
        &Project,
        &BounceTrack,
        u64,
        usize,
    ) -> Result<PreparedBounceWork<R>, PrepareBounceError>,
    render: &(
         impl Fn(
        &Path,
        R,
        &Project,
        &BounceTrack,
        bool,
        &hex_export::ExportControl,
    ) -> Result<u64, String>
         + Sync
     ),
) -> Result<(Vec<PreparedBounceMedia>, Vec<BounceFile>), String> {
    let tails = target.includes_tails();
    let sample_rate = session.project().sample_rate();
    let audio_mode = session.audio_mode();
    let source_reservation = session.source_plan_reservation();
    let used_resident = session.resident_frames.saturating_add(
        session
            .native_assets
            .capacity_frames()
            .map_err(|_| "resident native frame budget overflows".to_owned())?,
    );
    let session_headroom = session.max_resident_frames.saturating_sub(used_resident);
    let initial_resident_budget = match resident_frame_budget {
        Some(budget) => budget.min(session_headroom),
        None => session_headroom,
    };
    let remaining_resident_frames = AtomicU64::new(initial_resident_budget);
    // Keep dense playback caching aligned with verified_import's 48-file ceiling.
    let dense = session.verified_sources.len().saturating_add(plan.len()) >= 48;
    let shutdown = &session.shutdown;
    let cancelled = || control.is_cancelled() || shutdown.load(Ordering::Acquire);

    // Validate each item's individual frame + tail allowance against the format
    // cap. Without a streaming reservation, also preflight that the guaranteed
    // minimum frame spans fit in the remaining resident budget (actual rendered
    // tail frames are checked dynamically via `try_reserve_resident_frames` and
    // final adoption).
    let mut min_required = 0_u64;
    for item in plan {
        let _ = item_maximum_frames(item, tails, sample_rate)?;
        if source_reservation.is_none() {
            min_required = min_required
                .checked_add(item.end - item.start)
                .filter(|total| *total <= initial_resident_budget)
                .ok_or("bounce exceeds resident frame limit")?;
        }
    }

    if !plan.is_empty() {
        control
            .prepare_bounce_items(plan.len())
            .map_err(|e| e.to_string())?;
    }
    let workers = worker_count_for(plan.len());
    if workers <= 1 {
        let mut media_out = Vec::with_capacity(plan.len());
        let mut files_out = Vec::with_capacity(plan.len());
        for (index, (item, path)) in plan.iter().zip(paths).enumerate() {
            if cancelled() {
                return Err("bounce cancelled".into());
            }
            let item_control = control
                .for_bounce_item(index, plan.len())
                .map_err(|e| e.to_string())?;
            let source = super::isolated(session.project(), target, item, in_place)?;
            let retained_resident = initial_resident_budget
                .saturating_sub(remaining_resident_frames.load(Ordering::Acquire));
            let work = prepare(session, &source, item, retained_resident, 0)
                .map_err(PrepareBounceError::into_message)?;
            let frames = render(path, work.runtime, &source, item, tails, &item_control)?;
            published.push(path.clone());
            let media = prepare_bounce_media(
                path,
                frames,
                sample_rate,
                audio_mode,
                source_reservation,
                dense,
                &remaining_resident_frames,
                &cancelled,
            )?;
            item_control.finish_bounce_item();
            media_out.push(media);
            files_out.push(BounceFile {
                source: item.source,
                track: item.track,
                start: item.start,
                frames,
                path: path.clone(),
            });
        }
        if cancelled() {
            return Err("bounce cancelled".into());
        }
        return Ok((media_out, files_out));
    }

    // Longest-Processing-Time-First scheduling: start the longest tracks first
    // so heavy tracks overlap with short tracks instead of straggling at the end.
    let mut order: Vec<usize> = (0..plan.len()).collect();
    order.sort_by(|&a, &b| {
        let dur_a = plan[a].end.saturating_sub(plan[a].start);
        let dur_b = plan[b].end.saturating_sub(plan[b].start);
        dur_b.cmp(&dur_a).then_with(|| a.cmp(&b))
    });

    let mut results: Vec<Option<(PreparedBounceMedia, BounceFile)>> =
        (0..plan.len()).map(|_| None).collect();
    let mut first_error: Option<String> = None;

    let queue: Mutex<(VecDeque<WorkerTask<'_, R>>, bool)> = Mutex::new((VecDeque::new(), false));
    let cvar = Condvar::new();
    let abort = AtomicBool::new(false);
    let worker_cancelled = || cancelled() || abort.load(Ordering::Acquire);

    thread::scope(|scope| {
        let (done_tx, done_rx) = mpsc::channel::<WorkerDone>();
        let mut spawned_workers = 0_usize;
        for worker_idx in 0..workers {
            let queue = &queue;
            let cvar = &cvar;
            let done_tx = done_tx.clone();
            let remaining_resident_frames = &remaining_resident_frames;
            let worker_cancelled = &worker_cancelled;
            let spawn_result = thread::Builder::new()
                .name(format!("hex-bounce-{worker_idx}"))
                .spawn_scoped(scope, move || {
                    loop {
                        let task = {
                            let mut guard = queue.lock().unwrap_or_else(|p| p.into_inner());
                            loop {
                                if let Some(task) = guard.0.pop_front() {
                                    break Some(task);
                                }
                                if guard.1 {
                                    break None;
                                }
                                guard = cvar.wait(guard).unwrap_or_else(|p| p.into_inner());
                            }
                        };
                        let Some(task) = task else {
                            break;
                        };
                        let WorkerTask {
                            index,
                            path,
                            source,
                            runtime,
                            runtime_bytes,
                            item,
                            item_control,
                        } = task;
                        let render_result =
                            render(&path, runtime, &source, item, tails, &item_control);
                        // `runtime` is already dropped before media verification/decode.
                        let (published_path, outcome) = match render_result {
                            Ok(frames) => {
                                let media_result = prepare_bounce_media(
                                    &path,
                                    frames,
                                    sample_rate,
                                    audio_mode,
                                    source_reservation,
                                    dense,
                                    remaining_resident_frames,
                                    worker_cancelled,
                                );
                                match media_result {
                                    Ok(media) => {
                                        item_control.finish_bounce_item();
                                        (
                                            Some(path.clone()),
                                            Ok((
                                                media,
                                                BounceFile {
                                                    source: item.source,
                                                    track: item.track,
                                                    start: item.start,
                                                    frames,
                                                    path,
                                                },
                                            )),
                                        )
                                    }
                                    Err(err) => (Some(path), Err(err)),
                                }
                            }
                            Err(err) => (None, Err(err)),
                        };
                        let _ = done_tx.send(WorkerDone {
                            index,
                            runtime_bytes,
                            published: published_path,
                            outcome,
                        });
                    }
                });
            if spawn_result.is_err() {
                // If thread spawn fails after at least one worker spawned,
                // continue with the workers we have; if zero spawned, abort.
                if spawned_workers == 0 {
                    first_error = Some("could not spawn bounce worker thread".into());
                    break;
                }
                break;
            }
            spawned_workers += 1;
        }
        // Drop coordinator's sender clone so `done_rx` unblocks if all workers exit.
        drop(done_tx);

        let mut next_pos = 0_usize;
        let mut in_flight = 0_usize;
        let mut in_flight_bytes = 0_usize;
        let max_concurrency = effective_max_concurrency(spawned_workers);

        while (next_pos < order.len() && first_error.is_none() && !cancelled()) || in_flight > 0 {
            while in_flight < max_concurrency
                && next_pos < order.len()
                && first_error.is_none()
                && !cancelled()
            {
                let index = order[next_pos];
                let item = &plan[index];
                let source = match super::isolated(session.project(), target, item, in_place) {
                    Ok(source) => source,
                    Err(error) => {
                        first_error = Some(error);
                        break;
                    }
                };
                let retained_resident = initial_resident_budget
                    .saturating_sub(remaining_resident_frames.load(Ordering::Acquire));
                match prepare(session, &source, item, retained_resident, in_flight_bytes) {
                    Ok(work) => {
                        let item_control = match control.for_bounce_item(index, plan.len()) {
                            Ok(c) => c,
                            Err(e) => {
                                first_error = Some(e.to_string());
                                break;
                            }
                        };
                        in_flight += 1;
                        in_flight_bytes = in_flight_bytes.saturating_add(work.runtime_bytes);
                        next_pos += 1;
                        let mut guard = queue.lock().unwrap_or_else(|p| p.into_inner());
                        guard.0.push_back(WorkerTask {
                            index,
                            path: paths[index].clone(),
                            source,
                            runtime: work.runtime,
                            runtime_bytes: work.runtime_bytes,
                            item,
                            item_control,
                        });
                        drop(guard);
                        cvar.notify_one();
                    }
                    Err(PrepareBounceError::Backpressure(_)) if in_flight > 0 => {
                        // Saturated by concurrent in-flight workers: wait for one
                        // to finish and free resources, then retry this item.
                        break;
                    }
                    Err(error) => {
                        first_error = Some(error.into_message());
                        break;
                    }
                }
            }
            if first_error.is_some() {
                abort.store(true, Ordering::Release);
                control.cancel();
            }
            if in_flight == 0 {
                break;
            }
            match done_rx.recv() {
                Ok(done) => {
                    in_flight -= 1;
                    in_flight_bytes = in_flight_bytes.saturating_sub(done.runtime_bytes);
                    if let Some(path) = done.published {
                        published.push(path);
                    }
                    match done.outcome {
                        Ok(pair) => results[done.index] = Some(pair),
                        Err(error) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                                abort.store(true, Ordering::Release);
                                control.cancel();
                            }
                        }
                    }
                }
                Err(_) => {
                    if first_error.is_none() {
                        first_error = Some("bounce worker exited unexpectedly".into());
                    }
                    break;
                }
            }
        }
        {
            let mut guard = queue.lock().unwrap_or_else(|p| p.into_inner());
            guard.1 = true;
        }
        cvar.notify_all();
    });

    if let Some(error) = first_error {
        return Err(error);
    }
    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let mut media_out = Vec::with_capacity(plan.len());
    let mut files_out = Vec::with_capacity(plan.len());
    for entry in results {
        let Some((media, file)) = entry else {
            return Err("bounce output is incomplete".into());
        };
        media_out.push(media);
        files_out.push(file);
    }
    Ok((media_out, files_out))
}

fn effective_max_concurrency(spawned_workers: usize) -> usize {
    spawned_workers
}

fn item_maximum_frames(item: &BounceTrack, tails: bool, sample_rate: u32) -> Result<u64, String> {
    (item.end - item.start)
        .checked_add(if tails {
            u64::from(sample_rate)
                .checked_mul(hex_export::MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS)
                .ok_or("bounce tail budget overflows")?
        } else {
            0
        })
        .filter(|n| *n <= hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES)
        .ok_or_else(|| "bounce including tail allowance exceeds its frame budget".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_worker_spawn_bounds_concurrency_to_spawned_workers() {
        assert_eq!(effective_max_concurrency(0), 0);
        assert_eq!(effective_max_concurrency(2), 2);
        // Simulate partial spawn (2 of 4 requested workers) and verify
        // in-flight scheduling stays bounded to the live worker count.
        let requested_workers = 4_usize;
        let mut spawned_workers = 0_usize;
        for worker_idx in 0..requested_workers {
            let spawn_ok = worker_idx < 2;
            if !spawn_ok {
                break;
            }
            spawned_workers += 1;
        }
        let max_concurrency = effective_max_concurrency(spawned_workers);
        assert_eq!(max_concurrency, 2);
        assert!(max_concurrency < requested_workers);
    }
}
