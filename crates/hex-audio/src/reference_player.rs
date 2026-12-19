//! Independent zero-allocation reference track player on the prepared output stream.
//!
//! One incoming owner, two retirement slots and one latest control-side pending
//! owner bound memory and callback work. Only control reclaims retired PCM.
//! Transport (play/pause, seek, loop bounds), gain trim and click-free A/B
//! monitor crossfade are controlled lock-free through a single shared atomic
//! block without blocking or allocating on the audio callback.

mod callback;
mod control;
mod monitor;
#[cfg(test)]
mod tests;

pub(crate) use callback::Callback;
pub use control::Control;
pub use monitor::MonitorBand;

use hex_engine::Audio;
use rtrb::RingBuffer;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64},
};

/// Maximum linear gain accepted for reference track trim (+12 dB ~= 3.981).
pub const MAX_REFERENCE_GAIN: f32 = 4.0;

pub(super) struct ReferenceMedia {
    pub(super) generation: u64,
    pub(super) audio: Arc<Audio>,
}

pub(super) struct Shared {
    pub(super) generation: AtomicU64,
    pub(super) fault_epoch: AtomicU64,
    pub(super) playing: AtomicBool,
    pub(super) play_epoch: AtomicU64,
    pub(super) eof_play_epoch: AtomicU64,
    monitor_band: AtomicU32,
    pub(super) monitor_reference: AtomicBool,
    pub(super) loop_seq: AtomicU64,
    pub(super) loop_enabled: AtomicBool,
    pub(super) loop_start: AtomicU64,
    pub(super) loop_end: AtomicU64,
    pub(super) seek_epoch: AtomicU64,
    pub(super) seek_frame: AtomicU64,
    pub(super) acked_seek_epoch: AtomicU64,
    pub(super) target_gain_bits: AtomicU32,
    pub(super) position: AtomicU64,
}

impl Shared {
    fn monitor_band(&self) -> MonitorBand {
        MonitorBand::ALL
            .get(self.monitor_band.load(std::sync::atomic::Ordering::Acquire) as usize)
            .copied()
            .unwrap_or_default()
    }

    fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            fault_epoch: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            play_epoch: AtomicU64::new(0),
            eof_play_epoch: AtomicU64::new(0),
            monitor_band: AtomicU32::new(MonitorBand::Full as u32),
            monitor_reference: AtomicBool::new(false),
            loop_seq: AtomicU64::new(0),
            loop_enabled: AtomicBool::new(false),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
            seek_epoch: AtomicU64::new(0),
            seek_frame: AtomicU64::new(0),
            acked_seek_epoch: AtomicU64::new(0),
            target_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            position: AtomicU64::new(0),
        }
    }
}

/// Control-side read-only snapshot of the reference track player state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snapshot {
    pub generation: u64,
    pub loaded: bool,
    pub playing: bool,
    pub monitor_band: MonitorBand,
    pub monitor_reference: bool,
    pub loop_enabled: bool,
    pub loop_start: u64,
    pub loop_end: u64,
    pub position: u64,
    pub total_frames: u64,
    pub gain: f32,
    pub sample_rate: u32,
    pub available: bool,
}

pub(crate) fn channel(rate: u32) -> (Control, Callback) {
    let (incoming, consumer) = RingBuffer::new(1);
    let (returning, retired) = RingBuffer::new(2);
    let shared = Arc::new(Shared::new());
    let rate_f = (rate as f32).max(1.0);
    // ~5 ms gain slew and A/B crossfade, ~3 ms discontinuity micro-fade.
    let five_ms_step = 200.0 / rate_f;
    let declick_step = 1.0 / (rate_f * 0.003).max(1.0);
    (
        Control {
            incoming,
            retired,
            pending: None,
            shared: shared.clone(),
            rate,
            last_generation: 0,
            total_frames: 0,
            loop_enabled: false,
            loop_start: 0,
            loop_end: 0,
            closing: false,
            status: None,
        },
        Callback {
            incoming: consumer,
            retired: returning,
            active: None,
            shared,
            position: 0,
            was_playing: false,
            acked_seek_epoch: 0,
            cached_loop_seq: 0,
            cached_loop_enabled: false,
            cached_loop_start: 0,
            cached_loop_end: 0,
            gain: 1.0,
            gain_step: five_ms_step,
            monitor: monitor::Monitor::new(rate),
            monitor_mix: 0.0,
            crossfade_step: five_ms_step,
            last_frame: [0.0; 2],
            fade_origin: [0.0; 2],
            discontinuity_fade: 0.0,
            declick_step,
        },
    )
}

/// Fresh fixed channel payload quote; opaque allocator/OS costs are excluded.
pub(crate) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    ChannelStorage::ring_bytes::<ReferenceMedia>(1)?
        .checked_add(ChannelStorage::ring_bytes::<ReferenceMedia>(2)?)?
        .checked_add(std::mem::size_of::<Shared>())
}
