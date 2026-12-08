//! Bounded accumulator for delivery-confirmed Session route transitions.

use super::binding::{
    DeliveredRouteTransition, SessionPerformanceBinding, SessionPerformanceError,
};
use hex_engine::AppliedSessionRouteTransition;

/// Maximum number of delivered route transitions admitted in one finite
/// Session performance capture.
pub const MAX_SESSION_PERFORMANCE_EVENTS: usize = 4_096;

/// Bounded accumulator for delivery-confirmed Session route transitions over
/// one finite recording interval.
#[derive(Clone, Debug)]
pub struct SessionPerformanceCapture {
    pub(super) binding: SessionPerformanceBinding,
    pub(super) events: Vec<AppliedSessionRouteTransition>,
    last_performance_frame: Option<u64>,
    last_content_frame: Option<u64>,
    last_loop_pass: Option<u64>,
    pub(super) overflowed: bool,
    pub(super) cancelled: bool,
    pub(super) failure: Option<SessionPerformanceError>,
    pub(super) finished_end_frame: Option<u64>,
}

impl SessionPerformanceCapture {
    pub fn new(binding: SessionPerformanceBinding) -> Self {
        Self {
            binding,
            events: Vec::new(),
            last_performance_frame: None,
            last_content_frame: None,
            last_loop_pass: None,
            overflowed: false,
            cancelled: false,
            failure: None,
            finished_end_frame: None,
        }
    }

    pub fn binding(&self) -> &SessionPerformanceBinding {
        &self.binding
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    /// Record a batch of callback-delivered route transitions. Surfaces
    /// overflow, stale observations, and timing discontinuities explicitly.
    pub fn record_batch(
        &mut self,
        observations: &[DeliveredRouteTransition],
        batch_overflowed: bool,
    ) -> Result<(), SessionPerformanceError> {
        if self.cancelled {
            return Err(SessionPerformanceError::Cancelled);
        }
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.finished_end_frame.is_some() {
            return Err(SessionPerformanceError::AlreadyFinished);
        }
        if batch_overflowed {
            self.overflowed = true;
            return Err(SessionPerformanceError::Overflow);
        }
        for &obs in observations {
            if obs.output_identity != self.binding.output_identity
                || obs.audio_revision != self.binding.audio_revision
                || obs.control_generation != self.binding.control_generation
                || obs.transport_epoch != self.binding.transport_epoch
            {
                self.failure = Some(SessionPerformanceError::StaleObservation);
                return Err(SessionPerformanceError::StaleObservation);
            }
            let event = obs.transition;
            if event.performance_frame < self.binding.start_frame {
                self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                return Err(SessionPerformanceError::TimingDiscontinuity);
            }
            if self
                .last_performance_frame
                .is_some_and(|prev| event.performance_frame < prev)
            {
                self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                return Err(SessionPerformanceError::TimingDiscontinuity);
            }
            if let Some(region) = self.binding.loop_region {
                if self
                    .last_loop_pass
                    .is_some_and(|prev| event.loop_pass < prev)
                {
                    self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                    return Err(SessionPerformanceError::TimingDiscontinuity);
                }
                if event.loop_pass > 0
                    && (event.content_frame < region.start() || event.content_frame >= region.end())
                {
                    self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                    return Err(SessionPerformanceError::TimingDiscontinuity);
                }
            } else {
                // Linear mode: content frame must advance in lockstep with performance frame
                // (no pre-first-event or mid-recording seek jumps).
                if let (Some(prev_perf), Some(prev_content)) =
                    (self.last_performance_frame, self.last_content_frame)
                {
                    let delta = event.performance_frame - prev_perf;
                    if prev_content.checked_add(delta) != Some(event.content_frame) {
                        self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                        return Err(SessionPerformanceError::TimingDiscontinuity);
                    }
                } else if event.content_frame != event.performance_frame {
                    self.failure = Some(SessionPerformanceError::TimingDiscontinuity);
                    return Err(SessionPerformanceError::TimingDiscontinuity);
                }
            }
            self.last_performance_frame = Some(event.performance_frame);
            self.last_content_frame = Some(event.content_frame);
            self.last_loop_pass = Some(event.loop_pass);

            if !self.binding.tracks.contains(&event.track) {
                continue;
            }
            if self.events.len() >= MAX_SESSION_PERFORMANCE_EVENTS {
                self.overflowed = true;
                return Err(SessionPerformanceError::Overflow);
            }
            self.events.push(event);
        }
        Ok(())
    }

    /// Cancel capture so a subsequent commit refuses without mutating the project.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// Freeze the finite recording interval `[start_frame, end_frame)`.
    pub fn finish(&mut self, end_frame: u64) -> Result<(), SessionPerformanceError> {
        if self.cancelled {
            return Err(SessionPerformanceError::Cancelled);
        }
        if self.overflowed {
            return Err(SessionPerformanceError::Overflow);
        }
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.finished_end_frame.is_some() {
            return Err(SessionPerformanceError::AlreadyFinished);
        }
        if end_frame <= self.binding.start_frame {
            return Err(SessionPerformanceError::TimingDiscontinuity);
        }
        if self
            .last_performance_frame
            .is_some_and(|last| end_frame < last)
        {
            return Err(SessionPerformanceError::TimingDiscontinuity);
        }
        self.finished_end_frame = Some(end_frame);
        Ok(())
    }
}
