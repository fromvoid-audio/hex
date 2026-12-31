//! One stopped start can publish its applied clock before it spends a frame.
//! Ordinary Play and rolling captures never request this hold.
use crate::prepared::*;

#[derive(Default)]
pub(super) struct Start {
    ticket: u64,
    epoch: u64,
    remaining: u64,
}

impl Status {
    pub(in crate::prepared) fn release_console_start(&self, ticket: u64) {
        let _ = self
            .console_start
            .compare_exchange(ticket, 0, AcqRel, Acquire);
    }
}

impl Callback {
    /// Admission and Stop run before every quantum, including during a hold.
    /// A vanished client can never suppress output indefinitely. Five seconds
    /// of device time is the maximum preparation window, without a wall clock
    /// read on the callback. A late input must then use the running grid.
    pub(super) fn hold_recording_start(&mut self, frames: usize) -> bool {
        let status = self.transport.status();
        let ticket = status.console_start.load(Acquire);
        if ticket == 0 {
            return false;
        }
        let consumed = status.consumed_command.load(Acquire);
        if consumed < ticket {
            return false;
        }
        let playing = matches!(self.scheduled_transport(), Some((_, _, true)));
        let epoch = status.transport_epoch.load(Acquire);
        let start = &mut self.recording_start;
        if start.ticket != ticket {
            *start = Start {
                ticket,
                epoch,
                remaining: 5 * u64::from(self.transport.rate()),
            };
        }
        // A timing-only reader must receive output timestamps before its
        // physical input can start. Its punch still waits for input readiness.
        let ready = self.capture.sample_recording().selection().is_some()
            || self.capture.midi_recording().target().is_some();
        if ready
            || !playing
            || start.epoch != epoch
            || consumed != ticket
            || status.closing.load(Acquire)
            || self.custody.transport_fade().is_some()
            || self.plugins.output_transport().is_some()
            || start.remaining == 0
        {
            status.release_console_start(ticket);
            return false;
        }
        start.remaining = start.remaining.saturating_sub(frames as u64);
        true
    }
}
