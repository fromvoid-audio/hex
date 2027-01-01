//! A mute or solo that arrives during a save runs first. The save stops before
//! it writes anything, waits here and starts again from the new state.
use super::*;
use std::sync::atomic::AtomicUsize;

/// Restarts before a save runs to the end even while switches wait.
const RESTART_LIMIT: u32 = 32;

/// Counts the submitted mutes and solos the worker has not admitted yet.
#[derive(Clone, Default)]
pub(super) struct WaitingSwitches(Arc<AtomicUsize>);

/// One waiting switch. Dropping it ends the wait.
pub(super) struct WaitingSwitch(Arc<AtomicUsize>);

impl WaitingSwitches {
    pub(super) fn ticket(&self, request: &Request) -> Option<WaitingSwitch> {
        is_switch(request).then(|| {
            self.0.fetch_add(1, Ordering::AcqRel);
            WaitingSwitch(Arc::clone(&self.0))
        })
    }
    fn any(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }
}

impl Drop for WaitingSwitch {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Lets waiting switches interrupt one save attempt until it starts writing.
#[derive(Clone)]
pub(super) struct Preemption {
    waiting: WaitingSwitches,
    /// Set once the attempt has seen a waiting switch. The attempt then ends
    /// even if that switch could not be queued.
    stopped: Arc<AtomicBool>,
    writing: Arc<AtomicBool>,
}

impl Preemption {
    pub(super) fn requested(&self) -> bool {
        if self.writing.load(Ordering::Acquire) {
            return false;
        }
        if self.waiting.any() {
            self.stopped.store(true, Ordering::Release);
        }
        self.stopped.load(Ordering::Acquire)
    }
    /// After this succeeds, nothing can postpone the attempt.
    pub(super) fn start_writing(&self) -> Result<(), String> {
        if self.requested() {
            return Err("save postponed".into());
        }
        self.writing.store(true, Ordering::Release);
        Ok(())
    }
}

/// The save waiting to restart, and what must follow it in submission order.
#[derive(Default)]
pub(super) struct PostponedSave {
    pub(super) waiting: WaitingSwitches,
    save: Option<QueuedRequest>,
    /// The first request that may not overtake the save.
    behind: Option<QueuedRequest>,
    /// Ordered completions of the requests that overtook the save.
    owed: usize,
    restarts: u32,
}

impl PostponedSave {
    pub(super) fn preemption(&self) -> Option<Preemption> {
        (self.behind.is_none() && self.restarts < RESTART_LIMIT).then(|| Preemption {
            waiting: self.waiting.clone(),
            stopped: Arc::default(),
            writing: Arc::default(),
        })
    }

    pub(super) fn hold(&mut self, save: QueuedRequest) {
        self.restarts += 1;
        self.save = Some(save);
    }

    /// The next request while a save waits, or the one it kept back.
    pub(super) fn next(
        &mut self,
        mut receive: impl FnMut() -> Option<QueuedRequest>,
    ) -> Option<QueuedRequest> {
        if self.save.is_some()
            && self.behind.is_none()
            && let Some(mut queued) = receive()
        {
            if is_switch(&queued.request)
                || matches!(queued.request, Request::PrepareComputerKeyboard { .. })
            {
                queued.suppress_request_complete = true;
                self.owed += 1;
                return Some(queued);
            }
            // The editor does not count these replies in submission order.
            if matches!(
                queued.request,
                Request::QueryPluginParameters(_) | Request::QueryPluginParameterConversion(_)
            ) {
                return Some(queued);
            }
            self.behind = Some(queued);
        }
        self.save.take().or_else(|| self.behind.take())
    }

    /// Completions to deliver after the current request, once no save waits.
    pub(super) fn take_owed(&mut self) -> usize {
        if self.save.is_some() {
            return 0;
        }
        self.restarts = 0;
        std::mem::take(&mut self.owed)
    }
}

fn is_switch(request: &Request) -> bool {
    matches!(request, Request::Edit(command) if worker::is_track_switch(command))
}

/// A copy to run again, for saves that a switch may postpone.
pub(super) fn repeatable(request: &Request) -> Option<Request> {
    Some(match request {
        Request::SaveNew(path) => Request::SaveNew(path.clone()),
        Request::SaveVersion(target) => Request::SaveVersion(target.clone()),
        Request::CollectSamples(target) => Request::CollectSamples(target.clone()),
        Request::SaveProjectAs {
            path,
            include_bpm,
            extension_added,
        } => Request::SaveProjectAs {
            path: path.clone(),
            include_bpm: *include_bpm,
            extension_added: *extension_added,
        },
        Request::SaveCurrent => Request::SaveCurrent,
        Request::SaveCurrentWithFormatUpgrade {
            project_generation,
            path,
        } => Request::SaveCurrentWithFormatUpgrade {
            project_generation: *project_generation,
            path: path.clone(),
        },
        _ => return None,
    })
}
