//! Candidate cleanup scheduling and control-side stream/native retirement.

use super::open::{LifecycleMessage, service};
use super::{
    AudioLifecycleFailure, CompletedStreamHandle, LIFECYCLE_STATUS, LifecycleStatus,
    RETIREMENT_PROGRESS, Retirement, SERVICE, SPECTRUM_SHUTDOWN_FAILURES, quarantine_retirement,
};
use cpal::traits::StreamTrait;
use std::time::Duration;

pub(crate) fn prepare_candidate_cleanup() -> Result<(), String> {
    service().map(|_| ())
}
pub(crate) fn request_candidate_cleanup(root: &crate::candidate_custody::CandidateRoot) {
    if !root.needs_cleanup_request() {
        return;
    }
    // UI/Drop polling must never lazily initialize a thread/executor. Native
    // enablement prepared this exact sender before any backend exposure.
    let Some(Ok(sender)) = SERVICE.get() else {
        return;
    };
    root.schedule(|root| sender.try_send(LifecycleMessage::Cleanup(root)).is_ok());
}

/// Maximum consecutive `stream.pause()` failures before quarantining the stream
/// so an unplugged or invalidated OS audio handle cannot deadlock the process-wide
/// `hex-audio-lifecycle` worker thread forever (`#15283`).
pub(super) const MAX_STREAM_PAUSE_RETRIES: u32 = 8;

/// Persistent execution state retains the first unwind payload, and never
/// invokes a destructor again after a terminal failure.
#[derive(Default)]
pub(super) struct RetirementProgress {
    pub(super) failed: bool,
    pub(super) first_panic: Option<Box<dyn std::any::Any + Send>>,
    pub(super) stream_pause_failures: u32,
}
impl RetirementProgress {
    pub(super) fn advance(
        &mut self,
        status: &LifecycleStatus,
        tick: impl FnOnce() -> Result<bool, ()>,
    ) -> bool {
        if self.failed {
            return false;
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(tick)) {
            Ok(Ok(complete)) => return complete,
            Ok(Err(())) => {}
            Err(payload) => self.first_panic = Some(payload),
        }
        self.failed = true;
        status.fail(AudioLifecycleFailure::Retirement);
        false
    }

    pub(super) fn record_stream_pause_failure(
        &mut self,
        status: &LifecycleStatus,
        max_retries: u32,
    ) {
        if self.failed {
            return;
        }
        self.stream_pause_failures = self.stream_pause_failures.saturating_add(1);
        if self.stream_pause_failures >= max_retries {
            self.failed = true;
            status.fail(AudioLifecycleFailure::Retirement);
        }
    }
}
pub(super) fn retire_prepared_output(mut retirement: Retirement) {
    // The existing execution slot retains all owners and the first panic. No
    // new worker, registry or destructor retry is introduced by observation.
    let mut progress = RetirementProgress::default();
    let mut retry_delay = Duration::from_millis(5);
    loop {
        let seen = RETIREMENT_PROGRESS.snapshot();
        if progress.advance(&LIFECYCLE_STATUS, || retirement_tick(&mut retirement)) {
            return;
        }
        if !progress.failed && !retirement.stream_disposed {
            progress.record_stream_pause_failure(&LIFECYCLE_STATUS, MAX_STREAM_PAUSE_RETRIES);
        }
        if progress.failed {
            if let Some(native) = retirement.native.as_ref() {
                native.fail_retained_receipts();
            }
            // Genuine callback-custody violation: retain custody and its
            // exclusive lease in QUARANTINE to prevent UAF, then return so the
            // lifecycle lane does not spin in an infinite 250 ms sleep loop.
            quarantine_retirement(retirement);
            return;
        }
        // Transient backend pause refusal or pending quiescence: wait on the
        // retirement progress condvar with bounded backoff so control-side
        // teardown wakes immediately without latching a permanent failure.
        let delay = {
            #[cfg(feature = "worker-test-support")]
            if retirement.headless {
                Duration::from_millis(5)
            } else {
                retry_delay
            }
            #[cfg(not(feature = "worker-test-support"))]
            {
                retry_delay
            }
        };
        RETIREMENT_PROGRESS.wait_since(seen, delay);
        retry_delay = (retry_delay * 2).min(Duration::from_millis(250));
    }
}
pub(super) fn retirement_tick(retirement: &mut Retirement) -> Result<bool, ()> {
    #[cfg(feature = "worker-test-support")]
    if retirement.headless {
        return dispose_stream_and_native_on_control(
            &mut retirement.headless_backend,
            true,
            &mut retirement.stream_drop_pending,
            &mut retirement.stream_disposed,
            retirement.native.as_mut(),
            |_| Ok(()),
        );
    }
    if !dispose_stream_and_native_on_control(
        &mut retirement.stream,
        retirement.backend_exposed,
        &mut retirement.stream_drop_pending,
        &mut retirement.stream_disposed,
        retirement.native.as_mut(),
        |stream| stream.pause().map_err(|_| ()),
    )? {
        return Ok(false);
    }
    // Stream and native callback custody are now proved disposed (no UAF
    // hazard remains). An auxiliary spectrum worker panic is recoverable and
    // must not latch a process-lifetime audio lockout or hold the lease.
    if let Some(reaper) = retirement.spectrum_reaper.as_mut()
        && reaper.advance_shutdown_on_control().is_err()
    {
        SPECTRUM_SHUTDOWN_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    drop(retirement.spectrum_reaper.take());
    Ok(true)
}

// One matched retirement bundle owns both the actual stream handle and native
// terminal root. The witness is never exposed to callers or detached from this
// completed take/Drop frontier; a root cannot be reused for another incarnation.
pub(super) fn dispose_stream_and_native_on_control<S>(
    stream: &mut Option<S>,
    backend_exposed: bool,
    pending: &mut bool,
    disposed: &mut bool,
    native: Option<&mut crate::native_callback_owner::NativeRetirement>,
    pause: impl FnOnce(&S) -> Result<(), ()>,
) -> Result<bool, ()> {
    if !dispose_stream_on_control(stream, backend_exposed, pending, disposed, pause)? {
        return Ok(false);
    }
    if let Some(native) = native {
        return native.advance_after_stream_disposal(&CompletedStreamHandle {
            root: native.root().root_id(),
        });
    }
    Ok(true)
}
#[cfg(all(test, feature = "allocation-probe"))]
pub(crate) fn test_dispose_backend<S>(
    stream: &mut Option<S>,
    pending: &mut bool,
    disposed: &mut bool,
    native: &mut crate::native_callback_owner::NativeRetirement,
    pause: impl FnOnce(&S) -> Result<(), ()>,
) -> Result<bool, ()> {
    dispose_stream_and_native_on_control(stream, true, pending, disposed, Some(native), pause)
}

// Same physical owner frontier for legacy and prepared native output. A missing
// handle after backend exposure is unprovable stream retirement. Pre-stream
// construction failures stay unexposed and still require both callback guards
// to drop through NativeRetirement before releasing the exclusive output lease.
pub(super) fn dispose_stream_on_control<S>(
    stream: &mut Option<S>,
    backend_exposed: bool,
    pending: &mut bool,
    disposed: &mut bool,
    pause: impl FnOnce(&S) -> Result<(), ()>,
) -> Result<bool, ()> {
    if *pending {
        return Err(());
    }
    if *disposed {
        return Ok(true);
    }
    if let Some(stream) = stream.as_ref() {
        if pause(stream).is_err() {
            return Ok(false);
        }
    } else if backend_exposed {
        return Err(());
    }
    *pending = true;
    drop(stream.take());
    *disposed = true;
    *pending = false;
    Ok(true)
}
