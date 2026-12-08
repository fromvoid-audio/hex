//! Active-note ledger, bounded transient-release retry state, and deterministic cleanup.
use super::protocol::{
    EncodedMidiMessage, OUTPUT_MAX_EVENTS_PER_DRAIN, OutputBackend, OutputSendError,
};
use std::time::{Duration, Instant};

pub(super) const OUTPUT_RELEASE_RETRY_INTERVAL: Duration = Duration::from_millis(5);
const OUTPUT_MAX_RELEASE_RETRIES: u8 = 3;
const CHANNEL_COUNT: usize = 16;
const PITCH_COUNT: usize = 128;

/// Fixed-size active-note and sustain-pedal tracker owned solely by the output
/// worker thread for deterministic terminal cleanup (zero heap allocation).
pub(super) struct ActiveNoteLedger {
    counts: [u8; CHANNEL_COUNT * PITCH_COUNT],
    sustain_held: [bool; CHANNEL_COUNT],
    active_channels: u16,
}

impl Default for ActiveNoteLedger {
    fn default() -> Self {
        Self {
            counts: [0; CHANNEL_COUNT * PITCH_COUNT],
            sustain_held: [false; CHANNEL_COUNT],
            active_channels: 0,
        }
    }
}

impl ActiveNoteLedger {
    pub(super) fn observe_sent(&mut self, msg: EncodedMidiMessage) {
        if msg.len < 3 {
            return;
        }
        let status = msg.bytes[0];
        let channel = usize::from(status & 0x0f);
        let d1 = msg.bytes[1];
        let d2 = msg.bytes[2];
        if d1 > 127 || d2 > 127 {
            return;
        }
        let row = channel * PITCH_COUNT;
        match status & 0xf0 {
            0x90 if d2 != 0 => {
                let count = &mut self.counts[row + usize::from(d1)];
                *count = count.saturating_add(1);
                self.active_channels |= 1_u16 << channel;
            }
            0x80 | 0x90 => {
                let count = &mut self.counts[row + usize::from(d1)];
                *count = count.saturating_sub(1);
            }
            0xb0 if d1 == 64 => {
                if d2 >= 64 {
                    self.sustain_held[channel] = true;
                    self.active_channels |= 1_u16 << channel;
                } else {
                    self.sustain_held[channel] = false;
                }
            }
            0xb0 if matches!(d1, 120 | 123..=127) => {
                self.counts[row..row + PITCH_COUNT].fill(0);
            }
            0xb0 if d1 == 121 => {
                self.sustain_held[channel] = false;
            }
            _ => {}
        }
    }

    pub(super) fn clear(&mut self) {
        self.counts.fill(0);
        self.sustain_held.fill(false);
        self.active_channels = 0;
    }

    pub(super) fn collect_cleanup(&self, mut emit: impl FnMut(EncodedMidiMessage)) {
        for channel in 0..CHANNEL_COUNT {
            let row = channel * PITCH_COUNT;
            let mut channel_had_notes = false;
            for pitch in 0..PITCH_COUNT {
                if self.counts[row + pitch] != 0 {
                    channel_had_notes = true;
                    emit(EncodedMidiMessage {
                        bytes: [0x80 | (channel as u8), pitch as u8, 0],
                        len: 3,
                    });
                }
            }
            let had_sustain = self.sustain_held[channel];
            if had_sustain {
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 64, 0],
                    len: 3,
                });
            }
            if channel_had_notes || had_sustain || (self.active_channels & (1_u16 << channel) != 0)
            {
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 123, 0],
                    len: 3,
                });
                emit(EncodedMidiMessage {
                    bytes: [0xb0 | (channel as u8), 120, 0],
                    len: 3,
                });
            }
        }
    }
}

fn is_release_or_cleanup(msg: EncodedMidiMessage) -> bool {
    if msg.len < 3 {
        return false;
    }
    let status = msg.bytes[0] & 0xf0;
    let d1 = msg.bytes[1];
    let d2 = msg.bytes[2];
    match status {
        0x80 => true,
        0x90 => d2 == 0,
        0xb0 => (d1 == 64 && d2 < 64) || matches!(d1, 120 | 123..=127),
        _ => false,
    }
}

pub(super) struct ActiveOutput<E> {
    pub(super) activation: u64,
    pub(super) endpoint: E,
    pub(super) ledger: ActiveNoteLedger,
    pending_releases: Vec<(u64, EncodedMidiMessage)>,
    release_retries_left: u8,
    cleanup_retries_left: u8,
    pub(super) next_retry_at: Option<Instant>,
}

impl<E> ActiveOutput<E> {
    pub(super) fn new(activation: u64, endpoint: E) -> Self {
        Self {
            activation,
            endpoint,
            ledger: ActiveNoteLedger::default(),
            pending_releases: Vec::new(),
            release_retries_left: 0,
            cleanup_retries_left: 0,
            next_retry_at: None,
        }
    }

    pub(super) fn has_pending_retry(&self) -> bool {
        (self.cleanup_retries_left > 0)
            || (!self.pending_releases.is_empty() && self.release_retries_left > 0)
    }

    pub(super) fn clear_pending_retries(&mut self) {
        self.pending_releases.clear();
        self.release_retries_left = 0;
        self.cleanup_retries_left = 0;
        self.next_retry_at = None;
    }

    pub(super) fn schedule_unsent_releases(&mut self, unsent: &[(u64, EncodedMidiMessage)]) {
        let mut added = false;
        for &(ts, msg) in unsent {
            if is_release_or_cleanup(msg)
                && self.pending_releases.len() < OUTPUT_MAX_EVENTS_PER_DRAIN
            {
                self.pending_releases.push((ts, msg));
                added = true;
            }
        }
        if added {
            self.release_retries_left = OUTPUT_MAX_RELEASE_RETRIES;
            self.next_retry_at = Some(Instant::now() + OUTPUT_RELEASE_RETRY_INTERVAL);
        }
    }
}

pub(super) enum CleanupOutcome {
    Done,
    Transient,
    Disconnected(String),
}

pub(super) fn emit_cleanup<B: OutputBackend>(
    backend: &mut B,
    active: &mut ActiveOutput<B::Endpoint>,
    batch: &mut Vec<(u64, EncodedMidiMessage)>,
    allow_retry: bool,
) -> CleanupOutcome {
    active.pending_releases.clear();
    active.release_retries_left = 0;
    batch.clear();
    active.ledger.collect_cleanup(|msg| {
        batch.push((0, msg));
    });
    if batch.is_empty() {
        active.cleanup_retries_left = 0;
        active.next_retry_at = None;
        return CleanupOutcome::Done;
    }
    let outcome = match backend.send_batch(&mut active.endpoint, batch) {
        Ok(()) => {
            active.ledger.clear();
            active.cleanup_retries_left = 0;
            active.next_retry_at = None;
            CleanupOutcome::Done
        }
        Err((sent, OutputSendError::Disconnected(reason))) => {
            let delivered_end = sent.min(batch.len());
            for &(_, message) in &batch[..delivered_end] {
                active.ledger.observe_sent(message);
            }
            active.clear_pending_retries();
            CleanupOutcome::Disconnected(reason)
        }
        Err((sent, OutputSendError::Transient(_))) => {
            // Confirm only the delivered prefix and preserve the remaining
            // ledger entries so a bounded retry (or subsequent Stop/Disconnect)
            // still releases hardware notes.
            let delivered_end = sent.min(batch.len());
            for &(_, message) in &batch[..delivered_end] {
                active.ledger.observe_sent(message);
            }
            if allow_retry {
                active.cleanup_retries_left = OUTPUT_MAX_RELEASE_RETRIES;
                active.next_retry_at = Some(Instant::now() + OUTPUT_RELEASE_RETRY_INTERVAL);
            } else {
                active.cleanup_retries_left = 0;
                active.next_retry_at = None;
            }
            CleanupOutcome::Transient
        }
    };
    batch.clear();
    outcome
}

pub(super) fn flush_pending_retries<B: OutputBackend>(
    backend: &mut B,
    active: &mut ActiveOutput<B::Endpoint>,
    batch: &mut Vec<(u64, EncodedMidiMessage)>,
) -> Option<String> {
    if !active.has_pending_retry() {
        return None;
    }
    if active
        .next_retry_at
        .is_some_and(|deadline| Instant::now() < deadline)
    {
        return None;
    }
    if active.cleanup_retries_left > 0 {
        let remaining_after = active.cleanup_retries_left.saturating_sub(1);
        match emit_cleanup(backend, active, batch, false) {
            CleanupOutcome::Done => return None,
            CleanupOutcome::Disconnected(reason) => return Some(reason),
            CleanupOutcome::Transient => {
                active.cleanup_retries_left = remaining_after;
                active.next_retry_at =
                    (remaining_after > 0).then(|| Instant::now() + OUTPUT_RELEASE_RETRY_INTERVAL);
                return None;
            }
        }
    }
    if !active.pending_releases.is_empty() && active.release_retries_left > 0 {
        active.release_retries_left = active.release_retries_left.saturating_sub(1);
        match backend.send_batch(&mut active.endpoint, &active.pending_releases) {
            Ok(()) => {
                for &(_, message) in &active.pending_releases {
                    active.ledger.observe_sent(message);
                }
                active.pending_releases.clear();
                active.release_retries_left = 0;
                active.next_retry_at = None;
            }
            Err((sent, OutputSendError::Disconnected(reason))) => {
                let delivered_end = sent.min(active.pending_releases.len());
                for &(_, message) in &active.pending_releases[..delivered_end] {
                    active.ledger.observe_sent(message);
                }
                active.clear_pending_retries();
                return Some(reason);
            }
            Err((sent, OutputSendError::Transient(_))) => {
                let delivered_end = sent.min(active.pending_releases.len());
                for &(_, message) in &active.pending_releases[..delivered_end] {
                    active.ledger.observe_sent(message);
                }
                active.pending_releases.drain(..delivered_end);
                if active.pending_releases.is_empty() || active.release_retries_left == 0 {
                    active.pending_releases.clear();
                    active.release_retries_left = 0;
                    active.next_retry_at = None;
                } else {
                    active.next_retry_at = Some(Instant::now() + OUTPUT_RELEASE_RETRY_INTERVAL);
                }
            }
        }
    }
    None
}
