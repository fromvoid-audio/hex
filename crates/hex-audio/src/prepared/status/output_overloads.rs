//! Nonfatal device notifications are independent of measured render deadlines.
//! Only the native error callback writes. No polling or trace subscription is required.
use super::Status;
use crate::callback_clock::{CallbackClock, checked_elapsed_ns};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::Duration;

#[derive(Default)]
struct Slot {
    number: AtomicU64,
    time_ns: AtomicU64,
}

pub(super) struct History {
    clock: CallbackClock,
    slots: [Slot; 8],
}

impl History {
    pub(super) fn new() -> Self {
        Self {
            clock: CallbackClock::prewarm_monotonic(),
            slots: Default::default(),
        }
    }

    fn slot(&self, number: u64) -> &Slot {
        &self.slots[number as usize % self.slots.len()]
    }
}

impl Status {
    pub(crate) fn record_output_xrun(&self) {
        self.record_xrun_at(self.overloads.clock.try_now_ns());
    }

    fn record_xrun_at(&self, time_ns: Option<u64>) {
        let Some(number) = self.output_xrun_count().checked_add(1) else {
            return;
        };
        // As with the CPU miss ring, invalidate before reuse and publish the
        // new sequence last. Readers can skip a racing overwrite without retry.
        let slot = self.overloads.slot(number);
        slot.number.store(0, SeqCst);
        slot.time_ns.store(time_ns.unwrap_or(u64::MAX), SeqCst);
        slot.number.store(number, SeqCst);
        self.output_xruns.store(number, SeqCst);
    }

    /// Backend overload notifications for this output, independent of meter resets.
    pub fn output_xrun_count(&self) -> u64 {
        self.output_xruns.load(SeqCst)
    }

    /// Newest notification numbers and monotonic ages at query time, up to the
    /// sampled count. Missing clock readings have no age. Overwritten slots are omitted.
    pub fn recent_output_xruns(&self, total: u64) -> impl Iterator<Item = (u64, Option<Duration>)> {
        self.recent_xruns_at(total, self.overloads.clock.try_now_ns())
    }

    fn recent_xruns_at(
        &self,
        total: u64,
        now: Option<u64>,
    ) -> impl Iterator<Item = (u64, Option<Duration>)> {
        (0..total.min(self.overloads.slots.len() as u64)).filter_map(move |offset| {
            let number = total - offset;
            let slot = self.overloads.slot(number);
            if slot.number.load(SeqCst) != number {
                return None;
            }
            let time = slot.time_ns.load(SeqCst);
            let age = checked_elapsed_ns((time != u64::MAX).then_some(time), now)
                .map(Duration::from_nanos);
            (slot.number.load(SeqCst) == number).then_some((number, age))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_retained_notifications_have_ages_for_their_own_output() {
        let status = Status::default();
        for n in 1..=8 {
            status.record_xrun_at(Some(n * 1_000_000));
        }
        let before_wrap = status.output_xrun_count();
        status.record_xrun_at(None);
        status.reset_callback_max_ns();
        let total = status.output_xrun_count();
        assert_eq!(total, 9);
        let recent: Vec<_> = status.recent_xruns_at(total, Some(11_000_000)).collect();
        assert_eq!(recent.len(), 8);
        assert_eq!(recent[0], (9, None));
        assert_eq!(recent[1], (8, Some(Duration::from_millis(3))));
        assert_eq!(recent[7], (2, Some(Duration::from_millis(9))));
        let older: Vec<_> = status
            .recent_output_xruns(before_wrap)
            .map(|(n, _)| n)
            .collect();
        assert_eq!(older, [8, 7, 6, 5, 4, 3, 2]);
        assert_eq!(Status::default().output_xrun_count(), 0);
    }
}
