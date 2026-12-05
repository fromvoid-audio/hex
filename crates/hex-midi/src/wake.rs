//! Shared control-side thread wake and adaptive idle-backoff primitives for
//! MIDI input pump and output worker threads.
//!
//! Uses `SeqCst` around the `parked` flag so Store-Load reordering on weakly
//! ordered architectures (such as ARM64) cannot lose a wakeup between a
//! notifier's state update and the worker's pre-park check. Real-time audio
//! callbacks and CoreMIDI Mach input callbacks never invoke [`WorkerWake`];
//! they communicate exclusively through lock-free SPSC rings and atomics.

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// Lock-free wake primitive shared between control/notification threads and one
/// parkable MIDI worker thread.
pub(crate) struct WorkerWake {
    parked: AtomicBool,
    thread: OnceLock<Thread>,
}

impl WorkerWake {
    pub(crate) fn new() -> Self {
        Self {
            parked: AtomicBool::new(false),
            thread: OnceLock::new(),
        }
    }

    pub(crate) fn register_current(&self) {
        let _ = self.thread.set(std::thread::current());
    }

    pub(crate) fn set_parked(&self, parked: bool) {
        self.parked.store(parked, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn is_parked(&self) -> bool {
        self.parked.load(Ordering::SeqCst)
    }

    pub(crate) fn unpark_if_parked(&self) {
        if self.parked.swap(false, Ordering::SeqCst)
            && let Some(thread) = self.thread.get()
        {
            thread.unpark();
        }
    }

    pub(crate) fn force_unpark(&self) {
        self.parked.store(false, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }
}

/// Stack-only adaptive park-timeout backoff for control-side MIDI consumer
/// threads polling wait-free, syscall-free real-time SPSC rings.
///
/// Stays in `active_poll` during recent activity (`< active_window`) for
/// sub-millisecond MIDI latency, then escalates monotonically along
/// `idle_schedule` when quiet to avoid flat `500 µs` (`2,000/sec`) idle wakeups.
pub(crate) struct IdleBackoff {
    active_window: Duration,
    active_poll: Duration,
    idle_schedule: &'static [Duration],
    last_activity: Instant,
    idle_step: usize,
}

impl IdleBackoff {
    pub(crate) fn new(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
    ) -> Self {
        Self::new_at(active_window, active_poll, idle_schedule, Instant::now())
    }

    pub(crate) fn new_at(
        active_window: Duration,
        active_poll: Duration,
        idle_schedule: &'static [Duration],
        now: Instant,
    ) -> Self {
        Self {
            active_window,
            active_poll,
            idle_schedule,
            last_activity: now,
            idle_step: 0,
        }
    }

    pub(crate) fn record_activity(&mut self) {
        self.record_activity_at(Instant::now());
    }

    pub(crate) fn record_activity_at(&mut self, now: Instant) {
        self.last_activity = now;
        self.idle_step = 0;
    }

    pub(crate) fn next_wait(&mut self) -> Duration {
        self.next_wait_at(Instant::now())
    }

    pub(crate) fn next_wait_at(&mut self, now: Instant) -> Duration {
        if now.saturating_duration_since(self.last_activity) < self.active_window
            || self.idle_schedule.is_empty()
        {
            self.idle_step = 0;
            return self.active_poll;
        }
        let idx = self.idle_step.min(self.idle_schedule.len() - 1);
        self.idle_step = (self.idle_step + 1).min(self.idle_schedule.len() - 1);
        self.idle_schedule[idx]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEDULE: &[Duration] = &[
        Duration::from_millis(1),
        Duration::from_millis(2),
        Duration::from_millis(4),
        Duration::from_millis(8),
        Duration::from_millis(50),
    ];

    #[test]
    fn idle_backoff_escalates_past_active_window_and_resets_on_activity() {
        let t0 = Instant::now();
        let mut backoff = IdleBackoff::new_at(
            Duration::from_millis(50),
            Duration::from_micros(500),
            SCHEDULE,
            t0,
        );

        // Within active window: stays at active_poll.
        assert_eq!(
            backoff.next_wait_at(t0 + Duration::from_millis(10)),
            Duration::from_micros(500)
        );
        assert_eq!(
            backoff.next_wait_at(t0 + Duration::from_millis(49)),
            Duration::from_micros(500)
        );

        // Once quiet past active_window: escalates monotonically and saturates.
        let idle = t0 + Duration::from_millis(50);
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(1));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(2));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(4));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(8));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(50));
        assert_eq!(backoff.next_wait_at(idle), Duration::from_millis(50));

        // Recording activity immediately restores sub-millisecond active polling.
        let resumed = idle + Duration::from_millis(200);
        backoff.record_activity_at(resumed);
        assert_eq!(
            backoff.next_wait_at(resumed + Duration::from_millis(5)),
            Duration::from_micros(500)
        );
    }
}
