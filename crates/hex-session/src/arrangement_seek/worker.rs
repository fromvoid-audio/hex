//! Dedicated bounded Arrangement seek worker, mailbox, and retirement loop.

use super::prepare::{prepare, prepare_resident};
use super::types::{
    ArrangementSeekMode, ArrangementSeekResult, ArrangementSeekSpec, ArrangementSeekSubmitError,
    SEEK_WORKER_STACK_BYTES,
};
use hex_engine::{
    ArrangementPrerollError, native_device_resources::PreparedDeviceResources, playback::Playback,
};
use std::{
    io,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

type Preparer =
    dyn Fn(ArrangementSeekSpec, &AtomicBool) -> Result<Playback, ArrangementPrerollError> + Send;

pub(super) struct Work {
    request_id: u64,
    spec: ArrangementSeekSpec,
    resident: Option<ResidentWork>,
}
pub(super) struct ResidentWork {
    pub(super) job: u64,
    pub(super) resources: PreparedDeviceResources,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) files: Option<(
        crate::service::ResidentFileSet,
        crate::service::ResidentFileSeekPreparer,
    )>,
}
/// Existing pending/running/ready/retired slots plus the worker's bounded local destruction.
/// Canonical native dispatch must retain at most this many actual anchored jobs.
pub(crate) const MAX_RESIDENT_SEEK_JOBS: usize = 5;

pub(super) struct Running {
    request_id: u64,
    cancelled: Arc<AtomicBool>,
}

pub(super) struct Mailbox {
    next_request_id: Option<u64>,
    pub(super) latest_request_id: Option<u64>,
    pub(super) pending: Option<Work>,
    pub(super) running: Option<Running>,
    pub(super) ready: Option<ArrangementSeekResult>,
    pub(super) retired: Option<ArrangementSeekResult>,
    ready_job: Option<u64>,
    retired_job: Option<u64>,
    completed: [Option<u64>; MAX_RESIDENT_SEEK_JOBS],
    completion_overflow: bool,
    shutdown: bool,
    #[cfg(test)]
    pub(super) test_pause_drain: bool,
    #[cfg(test)]
    pub(super) last_result_drop_thread: Option<thread::ThreadId>,
}

pub(super) struct Shared {
    pub(super) mailbox: Mutex<Mailbox>,
    pub(super) wake: Condvar,
}

/// Dedicated seek worker, independent of canonical edit and export workers.
/// At most one request is running, one newer request is pending, and one result
/// is ready. Under the normal path it constructs one candidate at a time; the
/// fixed ready/retired slots may briefly own two completed candidates while a
/// stale result is reclaimed on the worker before pending preparation begins.
pub struct ArrangementSeekWorker {
    pub(super) shared: Arc<Shared>,
    pub(super) worker: Option<JoinHandle<()>>,
}

impl ArrangementSeekWorker {
    pub fn new() -> io::Result<Self> {
        Self::with_preparer(prepare)
    }

    pub(super) fn with_preparer(
        preparer: impl Fn(ArrangementSeekSpec, &AtomicBool) -> Result<Playback, ArrangementPrerollError>
        + Send
        + 'static,
    ) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            mailbox: Mutex::new(Mailbox {
                next_request_id: Some(1),
                latest_request_id: None,
                pending: None,
                running: None,
                ready: None,
                retired: None,
                ready_job: None,
                retired_job: None,
                completed: [None; MAX_RESIDENT_SEEK_JOBS],
                completion_overflow: false,
                shutdown: false,
                #[cfg(test)]
                test_pause_drain: false,
                #[cfg(test)]
                last_result_drop_thread: None,
            }),
            wake: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let preparer: Box<Preparer> = Box::new(preparer);
        let worker = thread::Builder::new()
            .name("hex-arrangement-seek".into())
            .stack_size(SEEK_WORKER_STACK_BYTES)
            .spawn(move || run_worker(thread_shared, preparer))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    /// Admit without waiting for preroll. This replaces pending work and
    /// invalidates any ready result. Replaced pending request metadata and its
    /// prepared-revision handle are dropped by the submitter after unlocking;
    /// unread runtime results are reclaimed by the worker outside the lock.
    pub fn submit(&self, spec: ArrangementSeekSpec) -> Result<u64, ArrangementSeekSubmitError> {
        self.submit_work(spec, None)
    }

    /// Same bounded worker and slots as headless seeks, with an actual same-scope capture.
    /// Refusal destroys only the unaccepted capture on the caller; accepted jobs retain their
    /// canonical anchor until a returned owner transfer or genuine post-drop completion.
    pub(crate) fn submit_resident(
        &self,
        spec: ArrangementSeekSpec,
        job: u64,
        resources: PreparedDeviceResources,
        cancelled: Arc<AtomicBool>,
        files: Option<(
            crate::service::ResidentFileSet,
            crate::service::ResidentFileSeekPreparer,
        )>,
    ) -> Result<u64, ArrangementSeekSubmitError> {
        self.submit_work(
            spec,
            Some(ResidentWork {
                job,
                resources,
                cancelled,
                files,
            }),
        )
    }

    fn submit_work(
        &self,
        spec: ArrangementSeekSpec,
        resident: Option<ResidentWork>,
    ) -> Result<u64, ArrangementSeekSubmitError> {
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox.shutdown || mailbox.completion_overflow {
            return Err(ArrangementSeekSubmitError::Closed);
        }
        if mailbox.retired.is_some() {
            return Err(ArrangementSeekSubmitError::RetirementPending);
        }
        let Some(request_id) = mailbox.next_request_id else {
            return Err(ArrangementSeekSubmitError::RequestIdsExhausted);
        };
        mailbox.next_request_id = request_id.checked_add(1);
        mailbox.latest_request_id = Some(request_id);
        if let Some(running) = mailbox.running.as_ref() {
            running.cancelled.store(true, Ordering::Release);
        }
        let old_pending = mailbox.pending.replace(Work {
            request_id,
            spec,
            resident,
        });
        if mailbox.retired.is_none() {
            mailbox.retired = mailbox.ready.take();
            mailbox.retired_job = mailbox.ready_job.take();
        }
        drop(mailbox);
        drop_work(&self.shared, old_pending);
        self.shared.wake.notify_one();
        Ok(request_id)
    }

    /// Invalidate all admitted work. Pending request metadata and its prepared
    /// revision handle are reclaimed by the caller after unlocking; unread
    /// runtime results are reclaimed by the worker outside the lock. A running
    /// bounded preroll observes cancellation at its next render-block boundary.
    pub fn invalidate(&self) {
        let mut mailbox = lock(&self.shared.mailbox);
        mailbox.latest_request_id = None;
        if let Some(running) = mailbox.running.as_ref() {
            running.cancelled.store(true, Ordering::Release);
        }
        let pending = mailbox.pending.take();
        if mailbox.retired.is_none() {
            mailbox.retired = mailbox.ready.take();
            mailbox.retired_job = mailbox.ready_job.take();
        }
        drop(mailbox);
        drop_work(&self.shared, pending);
        self.shared.wake.notify_one();
    }

    /// Consume a completed result without waiting.
    pub fn try_result(&self) -> Option<ArrangementSeekResult> {
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox.ready_job.is_none()
            && mailbox
                .ready
                .as_ref()
                .is_some_and(|result| mailbox.latest_request_id == Some(result.request_id))
        {
            mailbox.ready.take()
        } else {
            None
        }
    }

    /// Native results never pass through the public UI-owned Playback result endpoint.
    pub(crate) fn try_resident_result(&self) -> Option<(u64, ArrangementSeekResult)> {
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox
            .ready
            .as_ref()
            .is_none_or(|result| mailbox.latest_request_id != Some(result.request_id))
        {
            return None;
        }
        let job = mailbox.ready_job?;
        let result = mailbox.ready.take()?;
        mailbox.ready_job = None;
        Some((job, result))
    }
    /// Completion is written only after every payload/result owner physically drops. Neither
    /// cancellation nor running=None is evidence of released resource capacity.
    pub(crate) fn try_resident_completion(&self) -> Option<u64> {
        lock(&self.shared.mailbox)
            .completed
            .iter_mut()
            .find_map(Option::take)
    }
    /// Only the canonical worker may join this native-owned worker on teardown. The UI-owned
    /// headless worker keeps its existing nonjoining Drop behavior.
    pub(crate) fn shutdown_and_join_on_control(mut self) {
        self.request_shutdown();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    fn request_shutdown(&self) {
        let mut mailbox = lock(&self.shared.mailbox);
        mailbox.shutdown = true;
        mailbox.latest_request_id = None;
        if let Some(running) = mailbox.running.as_ref() {
            running.cancelled.store(true, Ordering::Release);
        }
        drop(mailbox);
        self.shared.wake.notify_one();
    }

    /// Return a UI-stale candidate to the worker's bounded retirement slot.
    /// The result is returned unchanged when the slot is occupied or the
    /// worker is shutting down, so the caller can retain ownership and retry.
    #[allow(clippy::result_large_err)] // Preserve the candidate intact on backpressure.
    pub fn retire_result(
        &self,
        result: ArrangementSeekResult,
    ) -> Result<(), ArrangementSeekResult> {
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox.shutdown || mailbox.retired.is_some() {
            return Err(result);
        }
        mailbox.retired = Some(result);
        drop(mailbox);
        self.shared.wake.notify_one();
        Ok(())
    }

    /// Return a UI-held result during owner teardown. Prefer the normal
    /// retirement slot; if it is occupied, use the ready slot only when empty.
    /// The worker's shutdown path drains both slots on its own thread.
    #[allow(clippy::result_large_err)] // The result remains intact if both bounded slots are occupied.
    pub fn retire_result_for_shutdown(
        &self,
        result: ArrangementSeekResult,
    ) -> Result<(), ArrangementSeekResult> {
        let mut mailbox = lock(&self.shared.mailbox);
        if mailbox.shutdown {
            return Err(result);
        }
        if mailbox.retired.is_none() {
            mailbox.retired = Some(result);
        } else if mailbox.ready.is_none() {
            mailbox.ready = Some(result);
        } else {
            return Err(result);
        }
        drop(mailbox);
        self.shared.wake.notify_one();
        Ok(())
    }
}

impl Drop for ArrangementSeekWorker {
    fn drop(&mut self) {
        self.request_shutdown();
    }
}

fn finish_drop(shared: &Shared, job: Option<u64>) {
    if let Some(job) = job {
        let mut mailbox = lock(&shared.mailbox);
        if let Some(slot) = mailbox.completed.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(job);
        } else {
            // Canonical admission bounds live jobs to the fixed completion capacity. A broken
            // caller contract fails closed; only joining teardown can release remaining anchors.
            mailbox.completion_overflow = true;
        }
    }
}
fn drop_work(shared: &Shared, work: Option<Work>) {
    let job = work
        .as_ref()
        .and_then(|work| work.resident.as_ref().map(|r| r.job));
    drop(work);
    finish_drop(shared, job);
}
fn drop_result(shared: &Shared, result: Option<ArrangementSeekResult>, job: Option<u64>) {
    drop(result);
    finish_drop(shared, job);
}

fn run_worker(shared: Arc<Shared>, preparer: Box<Preparer>) {
    'worker: loop {
        let work = {
            let mut mailbox = lock(&shared.mailbox);
            loop {
                if mailbox.shutdown {
                    let pending = mailbox.pending.take();
                    let ready = mailbox.ready.take();
                    let retired = mailbox.retired.take();
                    let ready_job = mailbox.ready_job.take();
                    let retired_job = mailbox.retired_job.take();
                    #[cfg(test)]
                    if ready.is_some() || retired.is_some() {
                        mailbox.last_result_drop_thread = Some(thread::current().id());
                    }
                    drop(mailbox);
                    drop_work(&shared, pending);
                    drop_result(&shared, ready, ready_job);
                    drop_result(&shared, retired, retired_job);
                    return;
                }
                #[cfg(test)]
                if mailbox.test_pause_drain {
                    mailbox = wait(&shared.wake, mailbox);
                    continue;
                }
                if let Some(retired) = mailbox.retired.take() {
                    let job = mailbox.retired_job.take();
                    #[cfg(test)]
                    {
                        mailbox.last_result_drop_thread = Some(thread::current().id());
                    }
                    drop(mailbox);
                    drop_result(&shared, Some(retired), job);
                    continue 'worker;
                }
                if mailbox
                    .ready
                    .as_ref()
                    .is_some_and(|ready| mailbox.latest_request_id != Some(ready.request_id))
                {
                    let stale_ready = mailbox.ready.take();
                    let job = mailbox.ready_job.take();
                    #[cfg(test)]
                    {
                        mailbox.last_result_drop_thread = Some(thread::current().id());
                    }
                    drop(mailbox);
                    drop_result(&shared, stale_ready, job);
                    continue 'worker;
                }
                if let Some(work) = mailbox.pending.take() {
                    let cancelled = work.resident.as_ref().map_or_else(
                        || Arc::new(AtomicBool::new(false)),
                        |r| Arc::clone(&r.cancelled),
                    );
                    mailbox.running = Some(Running {
                        request_id: work.request_id,
                        cancelled: Arc::clone(&cancelled),
                    });
                    break (work, cancelled);
                }
                mailbox = wait(&shared.wake, mailbox);
            }
        };

        let (mut work, cancelled) = work;
        let job = work.resident.as_ref().map(|r| r.job);
        let result = if work.spec.note_chase == hex_engine::NoteChase::Off
            && !matches!(
                work.spec.mode,
                ArrangementSeekMode::Interactive | ArrangementSeekMode::SectionLoop(_)
            ) {
            Err(ArrangementPrerollError::Playback(
                hex_engine::SessionPlaybackError::MutableInstrumentDiagnostic(
                    "note chase off requires ordinary interactive playback",
                ),
            ))
        } else if let Some(resident) = work.resident.take() {
            prepare_resident(&work.spec, resident, &cancelled)
        } else {
            preparer(work.spec.clone(), &cancelled)
        };
        let result = ArrangementSeekResult {
            note_chase: work.spec.note_chase,
            request_id: work.request_id,
            mode: work.spec.mode,
            generation: work.spec.generation,
            revision: work.spec.revision,
            prepared_revision: Arc::clone(&work.spec.prepared_revision),
            destination_frame: work.spec.destination_frame,
            work_budget_frames: work.spec.work_budget_frames,
            start_playing: work.spec.start_playing,
            result,
        };
        let request_id = work.request_id;
        drop(work);
        let mut mailbox = lock(&shared.mailbox);
        if mailbox
            .running
            .as_ref()
            .is_some_and(|running| running.request_id == request_id)
        {
            mailbox.running = None;
        }
        let accepted = !mailbox.shutdown
            && mailbox.latest_request_id == Some(request_id)
            && !cancelled.load(Ordering::Acquire);
        if accepted {
            let superseded = mailbox.ready.replace(result);
            let superseded_job = std::mem::replace(&mut mailbox.ready_job, job);
            drop(mailbox);
            drop_result(&shared, superseded, superseded_job);
        } else {
            drop(mailbox);
            drop_result(&shared, Some(result), job);
        }
    }
}

pub(super) fn lock(mutex: &Mutex<Mailbox>) -> MutexGuard<'_, Mailbox> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn wait<'a>(wake: &Condvar, mailbox: MutexGuard<'a, Mailbox>) -> MutexGuard<'a, Mailbox> {
    wake.wait(mailbox)
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
