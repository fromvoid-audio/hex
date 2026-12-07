//! Ordinary stream I/O worker loop coordinating page rendering, scalar jobs, and granular loans.
mod catalog;
pub(crate) mod granular;
mod reader_pool;
mod render;
pub(crate) mod scalar;
mod signal;
#[cfg(test)]
pub(crate) mod tests;

use catalog::{PITCH_SCRATCH_FRAMES, build_catalog_with_progress, verified_membership};
#[cfg(test)]
use catalog::{Source, build_catalog, preparation_data_bound};
pub(crate) use catalog::{preparation_data_bound_with_scalar_sources, validate_finite_source};
pub(crate) use reader_pool::MAX_OPEN_STREAM_READERS;
pub(crate) use render::map_import_error;
use render::{
    RenderScratch, flush_held_failures, flush_held_pages, hold_failure, map_pitch_error,
    render_page,
};
use scalar::ScalarJob;
use signal::IdleBackoff;
pub(crate) use signal::{WorkerExit, WorkerQueues, WorkerSignal};

use crate::{
    endpoint::{PageBuffer, PageRequest, ScalarPayload},
    types::{
        PageKey, ScalarSourceDefinition, SourceDefinition, StreamConfig, StreamFailure,
        StreamFailureKind, VerifiedCatalog,
    },
};
use hex_engine::{StreamResourceKey, StreamedSourceMetadata};
use rtrb::{Producer, PushError};
#[cfg(test)]
use std::time::Duration;
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    thread,
};

/// Bounded scalar backing count decoupled from the PCM page pool so a single
/// streamed automation lane never allocates 16.5 MiB across 1,024 PCM pages.
pub(crate) fn scalar_backing_count(page_buffers: usize, scalar_sources: usize) -> usize {
    if scalar_sources == 0 {
        0
    } else {
        scalar_sources.saturating_mul(8).max(8).min(page_buffers)
    }
}

#[cfg(test)]
// Observe actual worker publication/holding without exposing a production API.
// The gate also honors Stop, so a failed test cannot strand a paused worker.
pub(crate) struct TestWorkerHooks {
    pub(crate) read_gate: Option<TestReadGate>,
    pub(crate) entered: SyncSender<()>,
    pub(crate) release: std::sync::mpsc::Receiver<()>,
    pub(crate) publications: SyncSender<usize>,
    pub(crate) scalar_steps: Option<(
        SyncSender<hex_engine::ScalarSourceKey>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

#[cfg(test)]
pub(crate) struct TestReadGate {
    pub(crate) key: PageKey,
    pub(crate) after_checks: usize,
    failure_after_page_reads: Option<u32>,
    used: std::cell::Cell<bool>,
    pub(crate) entered: SyncSender<()>,
    pub(crate) release: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl TestReadGate {
    pub(crate) fn new(
        key: PageKey,
        after_checks: usize,
        entered: SyncSender<()>,
        release: std::sync::mpsc::Receiver<()>,
        failure_after_page_reads: Option<u32>,
    ) -> Self {
        Self {
            key,
            after_checks,
            entered,
            release,
            failure_after_page_reads,
            used: std::cell::Cell::new(false),
        }
    }

    fn wait(&self, stop: &AtomicBool) {
        self.used.set(true);
        if self.entered.try_send(()).is_err() {
            return;
        }
        while !stop.load(Ordering::Acquire) {
            match self.release.recv_timeout(Duration::from_millis(2)) {
                Ok(()) => return,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

#[cfg(test)]
impl TestWorkerHooks {
    fn before_scalar_step(&self, key: hex_engine::ScalarSourceKey, stop: &AtomicBool) -> bool {
        let Some((steps, release)) = &self.scalar_steps else {
            return true;
        };
        if steps.try_send(key).is_err() {
            return false;
        }
        while !stop.load(Ordering::Acquire) {
            match release.recv_timeout(Duration::from_millis(2)) {
                Ok(()) => return true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
        false
    }
    fn wait_for_release(&self, stop: &AtomicBool) -> bool {
        if self.entered.send(()).is_err() {
            return false;
        }
        while !stop.load(Ordering::Acquire) {
            match self.release.recv_timeout(Duration::from_millis(2)) {
                Ok(()) => return true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return false,
            }
        }
        false
    }
}

pub(crate) struct WorkerInit {
    pub(crate) config: StreamConfig,
    pub(crate) definitions: Vec<SourceDefinition>,
    pub(crate) scalar_definitions: Vec<ScalarSourceDefinition>,
    pub(crate) granular: Option<granular::PreparedGranular>,
    pub(crate) free_pages: Vec<Box<PageBuffer>>,
    pub(crate) free_scalar_backings: Vec<Box<ScalarPayload>>,
    pub(crate) queues: WorkerQueues,
    pub(crate) signal: Arc<WorkerSignal>,
    pub(crate) catalog_result: SyncSender<Result<VerifiedCatalog, StreamFailureKind>>,
    pub(crate) offline_consumer: Option<thread::Thread>,
    #[cfg(test)]
    pub(crate) test_hooks: Option<TestWorkerHooks>,
    #[cfg(feature = "test-support")]
    pub(crate) page_gate: Option<crate::test_support::PageGate>,
}

pub(crate) fn run_worker(init: WorkerInit) -> WorkerExit {
    let WorkerInit {
        config,
        definitions,
        mut scalar_definitions,
        granular,
        mut free_pages,
        mut free_scalar_backings,
        mut queues,
        signal,
        catalog_result,
        offline_consumer,
        #[cfg(test)]
        test_hooks,
        #[cfg(feature = "test-support")]
        mut page_gate,
    } = init;
    let stop = signal.stop_flag();
    let mut source_scratch = Vec::new();
    let scratch_ok = source_scratch
        .try_reserve_exact(config.source_scratch_frames)
        .is_ok();
    if scratch_ok {
        source_scratch.resize(config.source_scratch_frames, [0.0; 2]);
    }
    let mut pitch_scratch = Vec::new();
    let needs_pitch = definitions
        .iter()
        .any(|d| d.key.pitch().is_some() || d.repitch.is_some());
    let pitch_scratch_ok = !needs_pitch
        || (pitch_scratch
            .try_reserve_exact(PITCH_SCRATCH_FRAMES)
            .is_ok()
            && pitch_scratch.capacity() <= PITCH_SCRATCH_FRAMES);
    if needs_pitch && pitch_scratch_ok {
        pitch_scratch.resize(PITCH_SCRATCH_FRAMES, [0.0; 2]);
    }
    let mut held_pages = Vec::new();
    let mut held_failures = Vec::new();
    let held_ok = held_pages.try_reserve_exact(config.page_buffers).is_ok()
        && held_failures
            .try_reserve_exact(config.request_capacity.saturating_mul(2))
            .is_ok();
    let mut deferred_scalar = VecDeque::new();
    let deferred_ok = scalar_definitions.is_empty()
        || deferred_scalar
            .try_reserve_exact(config.request_capacity)
            .is_ok();
    let catalog = if scratch_ok && pitch_scratch_ok && held_ok && deferred_ok {
        build_catalog_with_progress(
            &config,
            definitions,
            &mut source_scratch,
            pitch_scratch.capacity(),
            stop,
            || {
                signal
                    .catalog_checks
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
        )
    } else {
        Err(StreamFailureKind::DecodeFailed)
    };
    scalar_definitions.sort_unstable_by_key(|definition| definition.metadata().key());
    if let Err(kind) = &catalog {
        let _ = catalog_result.send(Err(*kind));
        return Ok(free_pages);
    }
    let mut granular = match granular
        .map(|prepared| prepared.start(stop, Some(Arc::clone(&signal))))
        .transpose()
    {
        Ok(routing) => routing,
        Err(kind) => {
            let _ = catalog_result.send(Err(kind));
            return Ok(free_pages);
        }
    };
    let catalog_message = catalog.as_ref().map_or_else(
        |error| Err(*error),
        |(sources, _pool, footprint, data)| {
            let mut data = *data;
            data.free_page_handles =
                crate::AllocationData::of::<Box<PageBuffer>>(free_pages.capacity());
            data.held_page_handles =
                crate::AllocationData::of::<Box<PageBuffer>>(held_pages.capacity());
            data.held_failures =
                crate::AllocationData::of::<StreamFailure>(held_failures.capacity());
            data.scalar_deferred_keys =
                crate::AllocationData::of::<crate::ResourcePageKey>(deferred_scalar.capacity());
            data.scalar_deferred_inline = if scalar_definitions.is_empty() {
                0
            } else {
                std::mem::size_of::<VecDeque<crate::ResourcePageKey>>()
            };
            data.scalar_source_slots =
                crate::AllocationData::of::<ScalarSourceDefinition>(scalar_definitions.capacity());
            let mut catalog = verified_membership(
                sources,
                &scalar_definitions,
                granular.as_ref().map_or(&[], |routing| routing.metadata()),
                *footprint,
                data,
            )?;
            if let Some(routing) = &granular {
                catalog.data.granular = Some(routing.data());
                catalog.footprint.sources += routing.metadata().len();
                catalog.footprint.granular_data_bytes = routing
                    .data()
                    .bytes()
                    .ok_or(StreamFailureKind::CapacityExhausted)?;
            }
            Ok(catalog)
        },
    );
    if catalog_result.send(catalog_message).is_err() {
        return Ok(free_pages);
    }
    let (mut sources, mut reader_pool, _footprint, _data) = match catalog {
        Ok(sources) => sources,
        Err(_) => return Ok(free_pages),
    };
    #[cfg(test)]
    if test_hooks
        .as_ref()
        .is_some_and(|hooks| !hooks.wait_for_release(stop))
    {
        return Ok(free_pages);
    }
    // Catalog verification uses the ordinary priority. Once a live streaming
    // domain is admitted, its disk reads feed a real-time consumer. Offline
    // exports retain normal scheduling; platform denial changes no audio law.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if !sources.is_empty() && !config.wake_offline_consumer {
        let _ = qos_threads::set_current_thread(qos_threads::Qos::High);
    }
    let mut scalar_job: Option<ScalarJob> = None;
    let mut idle_backoff = IdleBackoff::new();
    let mut seen_epoch = signal.current_epoch();
    loop {
        let mut did_work = false;
        for _ in 0..config.return_capacity {
            let Ok(mut page) = queues.returns.pop() else {
                break;
            };
            if let Some(scalar) = page.scalar.take() {
                free_scalar_backings.push(scalar);
            }
            free_pages.push(page);
            did_work = true;
        }
        let held_pages_before = held_pages.len();
        let held_failures_before = held_failures.len();
        flush_held_pages(&mut held_pages, &mut queues.ready);
        flush_held_failures(&mut held_failures, &mut queues.failures);
        if held_pages.len() < held_pages_before || held_failures.len() < held_failures_before {
            did_work = true;
        }
        // Respect held-page and held-failure backpressure BEFORE polling
        // granular outcomes so `held_failures` cannot grow past its
        // pre-reserved `request_capacity * 2` bound under a full failure queue.
        if let Some(routing) = &mut granular {
            if held_pages.is_empty()
                && held_failures.is_empty()
                && poll_granular_outcomes(
                    routing,
                    config.page_buffers,
                    &mut queues.ready,
                    &mut queues.failures,
                    &mut held_pages,
                    &mut held_failures,
                    &mut free_pages,
                )
            {
                did_work = true;
            }
            if routing.faulted() {
                break;
            }
        }
        if let Some(consumer) = &offline_consumer
            && (queues.ready.slots() < config.ready_capacity
                || queues.failures.slots() < config.failure_capacity)
        {
            // A park token also covers a reply published just before the
            // control owner starts waiting. Live paths never register a waiter.
            consumer.unpark();
        }
        if stop.load(Ordering::Acquire) {
            while let Ok(mut page) = queues.returns.pop() {
                if let Some(scalar) = page.scalar.take() {
                    free_scalar_backings.push(scalar);
                }
                free_pages.push(page);
            }
            break;
        }
        if did_work {
            idle_backoff.record_activity();
        }
        if !held_pages.is_empty() || !held_failures.is_empty() {
            seen_epoch = idle_backoff.wait(&signal, seen_epoch, false);
            continue;
        }
        #[cfg(test)]
        if let Some(job) = &scalar_job
            && let (Some(hooks), StreamResourceKey::Scalar(key)) = (&test_hooks, job.key.source)
            && !hooks.before_scalar_step(key, stop)
        {
            break;
        }
        if let Some(mut job) = scalar_job.take() {
            idle_backoff.record_activity();
            let outcome = job.step(&mut scalar_definitions[job.source]);
            match outcome {
                Ok(false) => {
                    scalar_job = Some(job);
                    thread::yield_now();
                }
                Ok(true) => {
                    if let Err(PushError::Full(page)) = queues.ready.push(job.page) {
                        held_pages.push(page);
                    }
                }
                Err(kind) => {
                    job.page.key = None;
                    job.page.valid_frames = 0;
                    if let Some(scalar) = job.page.scalar.take() {
                        free_scalar_backings.push(scalar);
                    }
                    free_pages.push(job.page);
                    hold_failure(
                        StreamFailure {
                            key: job.key.source,
                            page_index: job.key.page_index,
                            kind,
                        },
                        &mut held_failures,
                        &mut queues.failures,
                    );
                }
            }
        }
        // One scalar quantum, then at most one request intake. PCM can progress
        // while a dense scalar page remains pending. Other scalar keys retain
        // FIFO order without consuming another page/cursor. Stop wins before I/O.
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !held_pages.is_empty() || !held_failures.is_empty() {
            continue;
        }
        let request = next_deferred_page(
            scalar_job.is_none(),
            &mut deferred_scalar,
            granular.as_mut(),
        )
        .map(PageRequest)
        .or_else(|| queues.requests.pop().ok());
        let Some(PageRequest(key)) = request else {
            if scalar_job.is_none() {
                let allow_indefinite_park = !granular
                    .as_ref()
                    .is_some_and(granular::GranularRouting::has_active_loans);
                seen_epoch = idle_backoff.wait(&signal, seen_epoch, allow_indefinite_park);
            }
            continue;
        };
        idle_backoff.record_activity();
        #[cfg(feature = "test-support")]
        let read_failure_after = if let Some(gate) = page_gate.take_if(|gate| {
            key.source == StreamResourceKey::Audio(gate.key.source)
                && key.page_index == gate.key.page_index
        }) {
            let failure = gate.read_failure_after;
            if !gate.wait(stop) {
                break;
            }
            failure
        } else {
            None
        };
        if matches!(key.source, StreamResourceKey::Scalar(_)) && scalar_job.is_some() {
            if deferred_scalar.len() < deferred_scalar.capacity() {
                deferred_scalar.push_back(key);
            } else {
                hold_failure(
                    StreamFailure {
                        key: key.source,
                        page_index: key.page_index,
                        kind: StreamFailureKind::CapacityExhausted,
                    },
                    &mut held_failures,
                    &mut queues.failures,
                );
            }
            continue;
        }
        if let StreamResourceKey::Audio(audio_key) = key.source
            && let Some(routing) = &mut granular
            && routing.contains(audio_key)
            && !routing.can_submit()
        {
            if !routing.defer_or_supersede(key, &mut held_failures, &mut queues.failures) {
                hold_failure(
                    StreamFailure {
                        key: key.source,
                        page_index: key.page_index,
                        kind: StreamFailureKind::CapacityExhausted,
                    },
                    &mut held_failures,
                    &mut queues.failures,
                );
            }
            continue;
        }
        // A fast consumer can send a returned buffer and its next request
        // after the loop's first drain. Recheck after acquiring the request.
        let Some(mut page) = free_pages.pop().or_else(|| {
            let mut returned = queues.returns.pop().ok()?;
            if let Some(scalar) = returned.scalar.take() {
                free_scalar_backings.push(scalar);
            }
            Some(returned)
        }) else {
            let failure = StreamFailure {
                key: key.source,
                page_index: key.page_index,
                kind: StreamFailureKind::CapacityExhausted,
            };
            hold_failure(failure, &mut held_failures, &mut queues.failures);
            continue;
        };
        if let StreamResourceKey::Scalar(scalar_key) = key.source {
            // Drain any returned scalar page so its decoupled backing is immediately reusable.
            if free_scalar_backings.is_empty() {
                while let Ok(mut returned) = queues.returns.pop() {
                    if let Some(scalar) = returned.scalar.take() {
                        free_scalar_backings.push(scalar);
                    }
                    free_pages.push(returned);
                }
            }
            match scalar_definitions
                .binary_search_by_key(&scalar_key, |definition| definition.metadata().key())
            {
                Ok(index) => {
                    let Some(scalar_payload) = free_scalar_backings.pop() else {
                        free_pages.push(page);
                        hold_failure(
                            StreamFailure {
                                key: key.source,
                                page_index: key.page_index,
                                kind: StreamFailureKind::CapacityExhausted,
                            },
                            &mut held_failures,
                            &mut queues.failures,
                        );
                        continue;
                    };
                    page.scalar = Some(scalar_payload);
                    match ScalarJob::begin(index, &mut scalar_definitions[index], key, page) {
                        Ok(job) => scalar_job = Some(job),
                        Err((mut page, kind)) => {
                            if let Some(scalar) = page.scalar.take() {
                                free_scalar_backings.push(scalar);
                            }
                            free_pages.push(page);
                            hold_failure(
                                StreamFailure {
                                    key: key.source,
                                    page_index: key.page_index,
                                    kind,
                                },
                                &mut held_failures,
                                &mut queues.failures,
                            );
                        }
                    }
                }
                Err(_) => {
                    free_pages.push(page);
                    hold_failure(
                        StreamFailure {
                            key: key.source,
                            page_index: key.page_index,
                            kind: StreamFailureKind::UnknownSource,
                        },
                        &mut held_failures,
                        &mut queues.failures,
                    );
                }
            }
            continue;
        }
        let StreamResourceKey::Audio(audio_key) = key.source else {
            continue;
        };
        if let Some(routing) = &mut granular
            && routing.contains(audio_key)
        {
            if let Err(page) = routing.submit(key, page) {
                free_pages.push(page);
                if !routing.push_deferred(key) {
                    hold_failure(
                        StreamFailure {
                            key: key.source,
                            page_index: key.page_index,
                            kind: StreamFailureKind::CapacityExhausted,
                        },
                        &mut held_failures,
                        &mut queues.failures,
                    );
                }
            }
            continue;
        }
        let Some(source_index) = sources
            .binary_search_by_key(&audio_key, |source| source.definition.key)
            .ok()
        else {
            free_pages.push(page);
            hold_failure(
                StreamFailure {
                    key: key.source,
                    page_index: key.page_index,
                    kind: StreamFailureKind::UnknownSource,
                },
                &mut held_failures,
                &mut queues.failures,
            );
            continue;
        };
        let source = &mut sources[source_index];
        let page_key = PageKey {
            source: audio_key,
            page_index: key.page_index,
        };
        let rendered = if let Some(result) = render::cached_page(source, page_key, &mut page, stop)
        {
            result
        } else {
            match reader_pool.reader_mut(source.asset_index, stop) {
                Ok(reader) => {
                    #[cfg(feature = "test-support")]
                    if let Some(after) = read_failure_after {
                        reader.fail_page_read_after(after);
                    }
                    let rendered = render_page(
                        source,
                        reader,
                        page_key,
                        &mut page,
                        RenderScratch {
                            source: &mut source_scratch,
                            pitch: &mut pitch_scratch,
                        },
                        stop,
                        #[cfg(test)]
                        test_hooks
                            .as_ref()
                            .and_then(|hooks| hooks.read_gate.as_ref()),
                    );
                    #[cfg(feature = "test-support")]
                    if read_failure_after.is_some() {
                        reader.clear_page_read_failure();
                    }
                    rendered
                }
                Err(kind) => Err(kind),
            }
        };
        match rendered {
            Ok(()) => {
                match queues.ready.push(page) {
                    Ok(()) => {}
                    Err(PushError::Full(page)) => held_pages.push(page),
                }
                #[cfg(test)]
                if let Some(hooks) = &test_hooks {
                    let _ = hooks.publications.send(held_pages.len());
                }
            }
            Err(kind) => {
                page.frames.fill([0.0; 2]);
                page.key = None;
                page.valid_frames = 0;
                free_pages.push(page);
                hold_failure(
                    StreamFailure {
                        key: key.source,
                        page_index: key.page_index,
                        kind,
                    },
                    &mut held_failures,
                    &mut queues.failures,
                );
            }
        }
    }
    // Stop may arrive during a scalar quantum, after the loop's initial
    // return drain. Reclaim every returned buffer on every loop exit before
    // destroying the worker queue; otherwise the original pair loses custody.
    while let Ok(page) = queues.returns.pop() {
        free_pages.push(page);
    }
    // All final descriptor/kernel and scratch destruction occurs after the
    // worker loop, and the caller joins this thread outside rendering.
    if let Some(job) = scalar_job.take() {
        free_pages.push(job.page);
    }
    if let Some(routing) = granular {
        routing.stop_into(&mut free_pages)?;
    }
    free_pages.append(&mut held_pages);
    drop(sources);
    drop(reader_pool);
    drop(source_scratch);
    Ok(free_pages)
}

fn next_deferred_page(
    scalar_available: bool,
    scalar: &mut VecDeque<crate::ResourcePageKey>,
    granular: Option<&mut granular::GranularRouting>,
) -> Option<crate::ResourcePageKey> {
    if scalar_available && let Some(page) = scalar.pop_front() {
        return Some(page);
    }
    granular
        .filter(|routing| routing.can_submit())
        .and_then(granular::GranularRouting::pop_deferred)
}

fn poll_granular_outcomes(
    routing: &mut granular::GranularRouting,
    limit: usize,
    ready: &mut Producer<Box<PageBuffer>>,
    failures: &mut Producer<StreamFailure>,
    held_pages: &mut Vec<Box<PageBuffer>>,
    held_failures: &mut Vec<StreamFailure>,
    free_pages: &mut Vec<Box<PageBuffer>>,
) -> bool {
    let mut did_work = false;
    for _ in 0..limit {
        if !held_pages.is_empty() || !held_failures.is_empty() {
            break;
        }
        let Some((mut page, status)) = routing.poll() else {
            break;
        };
        did_work = true;
        match status {
            Ok(()) => {
                if let Err(PushError::Full(page)) = ready.push(page) {
                    held_pages.push(page);
                    break;
                }
            }
            Err(kind) => {
                if let Some(key) = page.key {
                    hold_failure(
                        StreamFailure {
                            key: key.source,
                            page_index: key.page_index,
                            kind,
                        },
                        held_failures,
                        failures,
                    );
                }
                page.key = None;
                page.valid_frames = 0;
                free_pages.push(page);
                if !held_failures.is_empty() {
                    break;
                }
            }
        }
    }
    did_work
}
