//! Independent browser and take audition PCM on the existing output stream.
//! One incoming owner, two retirement slots and one latest control-side pending
//! owner bound memory and callback work. Windows use the same slots: at most
//! one active and one queued window, with at most one transition per callback.
//! A full input slot returns its owner to control; underflow or retirement
//! pressure leaves the remainder silent. Only control reclaims PCM.
//! A latest-value atomic controls preview gain independently of PCM custody.
//! Live changes slew over at most about 5 ms at the current sample rate.

mod callback;
mod control;
#[cfg(test)]
mod tests;

pub(crate) use callback::Callback;
pub use control::Control;

use hex_engine::{Audio, Invalid};
use rtrb::RingBuffer;
use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64},
};

/// Maximum PCM frames in a single window admitted to the preview callback.
pub const MAX_WINDOW_FRAMES: usize = 4096;

struct Preview {
    generation: u64,
    audio: Audio,
    position: usize,
    repeat: bool,
    sync_beats: Option<std::num::NonZeroU32>,
    window: Option<Window>,
}

#[derive(Clone, Copy)]
struct Window {
    start: usize,
    total: usize,
}

struct WindowAdmission {
    next: usize,
    total: usize,
}

/// A window can be retried unchanged when the input slot is occupied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRefusalReason {
    Full,
    Invalid,
}

/// Admission never transfers PCM ownership on refusal.
pub struct WindowRefusal {
    pub reason: WindowRefusalReason,
    pub audio: Audio,
}

impl std::fmt::Debug for WindowRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowRefusal")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for WindowRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.reason {
            WindowRefusalReason::Full => "sample preview window queue is full",
            WindowRefusalReason::Invalid => "invalid sample preview window",
        })
    }
}

impl std::error::Error for WindowRefusal {}

/// Submission is preparing until the callback actually consumes PCM. Completion
/// reports the last rendered frame, independently of PCM retirement pressure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Preparing,
    Playing,
    Finished,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// This generation mixed at least one frame, even if it finished between polls.
    /// Completion alone also covers a seek straight to EOF.
    pub started: bool,
    pub generation: u64,
    pub phase: Phase,
    /// Absolute frame within the complete decoded preview PCM.
    pub frame: u64,
    pub frames: u64,
}

/// A synchronous refusal retains the caller's exact PCM owner.
pub struct PublishRefusal {
    pub reason: Invalid,
    pub audio: Audio,
}

impl std::fmt::Debug for PublishRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublishRefusal")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for PublishRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(f)
    }
}

impl std::error::Error for PublishRefusal {}

pub(crate) fn channel(rate: u32) -> (Control, Callback) {
    let (incoming, consumer) = RingBuffer::new(1);
    let (returning, retired) = RingBuffer::new(2);
    let generation = Arc::new(AtomicU64::new(0));
    let fault_epoch = Arc::new(AtomicU64::new(0));
    let started = Arc::new(AtomicU64::new(0));
    let finished = Arc::new(AtomicU64::new(0));
    let position = Arc::new(AtomicU64::new(0));
    let target_gain = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
    (
        Control {
            incoming,
            retired,
            pending: None,
            windows: None,
            generation: generation.clone(),
            fault_epoch: fault_epoch.clone(),
            started: started.clone(),
            finished: finished.clone(),
            position: position.clone(),
            target_gain: target_gain.clone(),
            start: 0,
            frames: 0,
            rate,
            last_generation: 0,
            closing: false,
            status: None,
            #[cfg(test)]
            request_gate: None,
        },
        Callback {
            incoming: consumer,
            retired: returning,
            active: None,
            generation,
            fault_epoch,
            started,
            finished,
            position,
            target_gain,
            gain: 1.0,
            gain_step: 200.0 / rate as f32,
        },
    )
}

/// Fresh fixed channel payload quote; opaque allocator/OS costs are excluded.
pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<Preview>(1)?
        .checked_add(ChannelStorage::ring_bytes::<Preview>(2)?)?
        .checked_add(5 * std::mem::size_of::<AtomicU64>())?
        .checked_add(std::mem::size_of::<AtomicU32>())
}
