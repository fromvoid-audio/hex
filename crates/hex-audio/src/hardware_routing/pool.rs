//! Fixed-capacity MIDI batches, preallocated audio blocks, and shared atomic diagnostics.

use super::types::{
    HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES, HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK,
    HardwareLoopbackDiagnostics, HardwareRouteStatus,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
};

pub(super) const SENTINEL_MIDI_MESSAGE: HardwareMidiMessage = HardwareMidiMessage::NoteOff {
    channel: 1,
    pitch: 0,
    velocity: 0,
    sample_offset: 0,
};

/// Bounded MIDI message carried across hardware instrument blocks and cleanup drains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HardwareMidiMessage {
    NoteOn {
        /// 1-based MIDI channel (`1..=16`).
        channel: u8,
        /// MIDI pitch (`0..=127`).
        pitch: u8,
        /// Velocity (`1..=127`; velocity `0` behaves as NoteOff per MIDI 1.0).
        velocity: u8,
        sample_offset: u32,
    },
    NoteOff {
        /// 1-based MIDI channel (`1..=16`).
        channel: u8,
        /// MIDI pitch (`0..=127`).
        pitch: u8,
        velocity: u8,
        sample_offset: u32,
    },
    ControlChange {
        channel: u8,
        controller: u8,
        value: u8,
        sample_offset: u32,
    },
    ProgramChange {
        channel: u8,
        program: u8,
        sample_offset: u32,
    },
}

/// Fixed-capacity inline MIDI event batch embedded inside [`HardwareAudioBlock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardwareMidiBatch {
    events: [HardwareMidiMessage; HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK],
    len: usize,
}

impl Default for HardwareMidiBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl HardwareMidiBatch {
    pub const fn new() -> Self {
        Self {
            events: [SENTINEL_MIDI_MESSAGE; HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK],
            len: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn push(&mut self, msg: HardwareMidiMessage) -> bool {
        if self.len >= HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK {
            return false;
        }
        self.events[self.len] = msg;
        self.len += 1;
        true
    }

    pub fn as_slice(&self) -> &[HardwareMidiMessage] {
        &self.events[..self.len]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlockPool {
    Send,
    Return,
}

/// Preallocated fixed-size stereo + MIDI hardware loopback block circulated across
/// bounded `rtrb` SPSC rings without heap allocations or callback drops.
pub struct HardwareAudioBlock {
    pub generation: u64,
    pub sequence: u64,
    pub sample_rate: u32,
    pub frame_count: usize,
    pub left: [f32; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
    pub right: [f32; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
    pub midi: HardwareMidiBatch,
    pub(super) pool: BlockPool,
    pub(super) drop_counter: Option<Arc<AtomicUsize>>,
}

impl HardwareAudioBlock {
    pub(super) fn new(pool: BlockPool, drop_counter: Option<Arc<AtomicUsize>>) -> Box<Self> {
        Box::new(Self {
            generation: 0,
            sequence: 0,
            sample_rate: 0,
            frame_count: 0,
            left: [0.0; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
            right: [0.0; HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES],
            midi: HardwareMidiBatch::new(),
            pool,
            drop_counter,
        })
    }

    /// Borrow the active left-channel frames (`0..frame_count`).
    pub fn left_slice(&self) -> &[f32] {
        &self.left[..self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES)]
    }

    /// Borrow the active right-channel frames (`0..frame_count`).
    pub fn right_slice(&self) -> &[f32] {
        &self.right[..self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES)]
    }

    /// Mutably borrow the active left-channel frames (`0..frame_count`).
    pub fn left_mut(&mut self) -> &mut [f32] {
        let len = self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        &mut self.left[..len]
    }

    /// Mutably borrow the active right-channel frames (`0..frame_count`).
    pub fn right_mut(&mut self) -> &mut [f32] {
        let len = self.frame_count.min(HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES);
        &mut self.right[..len]
    }
}

impl Drop for HardwareAudioBlock {
    fn drop(&mut self) {
        if let Some(counter) = &self.drop_counter {
            counter.fetch_add(1, Ordering::AcqRel);
        }
    }
}

pub(super) struct HardwareLoopbackShared {
    pub(super) desired_status: AtomicU8,
    pub(super) active_status: AtomicU8,
    pub(super) control_generation: AtomicU64,
    pub(super) active_generation: AtomicU64,
    pub(super) expected_sample_rate: AtomicU64,
    pub(super) priority_stop: AtomicBool,
    pub(super) blocks_sent: AtomicU64,
    pub(super) blocks_received: AtomicU64,
    pub(super) send_overruns: AtomicU64,
    pub(super) return_underruns: AtomicU64,
    pub(super) stale_blocks_discarded: AtomicU64,
    pub(super) non_finite_return_samples: AtomicU64,
    pub(super) priority_stops_handled: AtomicU64,
    pub(super) note_offs_emitted: AtomicU64,
    pub(super) malformed_midi_ignored: AtomicU64,
}

impl HardwareLoopbackShared {
    pub(super) fn new(initial_status: HardwareRouteStatus, sample_rate: u32) -> Self {
        Self {
            desired_status: AtomicU8::new(initial_status as u8),
            active_status: AtomicU8::new(initial_status as u8),
            control_generation: AtomicU64::new(1),
            active_generation: AtomicU64::new(1),
            expected_sample_rate: AtomicU64::new(u64::from(sample_rate)),
            priority_stop: AtomicBool::new(false),
            blocks_sent: AtomicU64::new(0),
            blocks_received: AtomicU64::new(0),
            send_overruns: AtomicU64::new(0),
            return_underruns: AtomicU64::new(0),
            stale_blocks_discarded: AtomicU64::new(0),
            non_finite_return_samples: AtomicU64::new(0),
            priority_stops_handled: AtomicU64::new(0),
            note_offs_emitted: AtomicU64::new(0),
            malformed_midi_ignored: AtomicU64::new(0),
        }
    }

    pub(super) fn snapshot(&self) -> HardwareLoopbackDiagnostics {
        HardwareLoopbackDiagnostics {
            active_generation: self.active_generation.load(Ordering::Acquire),
            status: HardwareRouteStatus::from_u8(self.active_status.load(Ordering::Acquire)),
            blocks_sent: self.blocks_sent.load(Ordering::Relaxed),
            blocks_received: self.blocks_received.load(Ordering::Relaxed),
            send_overruns: self.send_overruns.load(Ordering::Relaxed),
            return_underruns: self.return_underruns.load(Ordering::Relaxed),
            stale_blocks_discarded: self.stale_blocks_discarded.load(Ordering::Relaxed),
            non_finite_return_samples: self.non_finite_return_samples.load(Ordering::Relaxed),
            priority_stops_handled: self.priority_stops_handled.load(Ordering::Relaxed),
            note_offs_emitted: self.note_offs_emitted.load(Ordering::Relaxed),
            malformed_midi_ignored: self.malformed_midi_ignored.load(Ordering::Relaxed),
        }
    }
}
