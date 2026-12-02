//! Lifecycle-side shutdown and join owner for the background spectrum worker.

use super::{NativeSpectrumIdentity, SpectrumWorkerError};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReaperPhase {
    Ready,
    Pending,
    Complete,
    Failed,
}

/// Lifecycle-side worker shutdown owner. The stream owner must first pause and
/// drop the stream, which destroys its callback-held producer, then join here.
pub struct SpectrumReaper {
    pub(super) stop: Arc<AtomicBool>,
    pub(super) join: Option<JoinHandle<()>>,
    pub(super) native: Option<NativeSpectrumIdentity>,
    pub(super) phase: ReaperPhase,
    pub(super) first_panic: Option<Box<dyn std::any::Any + Send>>,
}

impl SpectrumReaper {
    /// Request exit without joining. Safe to use while retaining a quarantined
    /// stream and callback; all destruction still waits for successful pause.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Stop and join after the callback producer has been destroyed by stream
    /// disposal. The worker consumer and queue allocation are reclaimed here.
    pub fn shutdown_and_join(mut self) -> Result<(), SpectrumWorkerError> {
        self.advance_shutdown_on_control()
    }

    /// Persistent lifecycle seam. No owner take before Pending, no ordinary
    /// mutex is held, and a worker panic keeps its exact first payload here.
    pub(crate) fn advance_shutdown_on_control(&mut self) -> Result<(), SpectrumWorkerError> {
        self.request_stop();
        match self.phase {
            ReaperPhase::Complete => return Ok(()),
            ReaperPhase::Pending | ReaperPhase::Failed => {
                return Err(SpectrumWorkerError::ThreadPanicked);
            }
            ReaperPhase::Ready => {}
        }
        self.phase = ReaperPhase::Pending;
        let Some(join) = self.join.take() else {
            return Err(SpectrumWorkerError::ThreadPanicked);
        };
        match join.join() {
            Ok(()) => {
                self.phase = ReaperPhase::Complete;
                Ok(())
            }
            Err(payload) => {
                self.first_panic = Some(payload);
                self.phase = ReaperPhase::Failed;
                Err(SpectrumWorkerError::ThreadPanicked)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn failed_for_test() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(true)),
            join: None,
            native: None,
            phase: ReaperPhase::Failed,
            first_panic: None,
        }
    }
}

impl Drop for SpectrumReaper {
    fn drop(&mut self) {
        // Dropping the control handle requests worker exit but never joins it.
        // Owners needing lifecycle confirmation must call shutdown_and_join.
        self.stop.store(true, Ordering::Release);
    }
}
