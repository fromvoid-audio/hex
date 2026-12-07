//! Bounded hardware audio send/return loopback bridge and round-trip impulse calibrator
//! (`M30 #3487` / `#2689`).
//!
//! # Purpose
//! Own explicit hardware endpoint identity admission (`HardwareAudioPortRef` /
//! `HardwareMidiPortRef` matched strictly by exact `port_id` and `channel_pair`, never
//! positional array index), separate graph-PDC vs. measured round-trip vs. live-monitoring
//! latency accounting, bounded preallocated `rtrb` SPSC loopback rings (`free_send`,
//! `to_hardware`, `from_hardware`, `free_return`, `retire_to_control`), linear de-click
//! transitions, full-queue priority `Stop` with deterministic `[u128; 16]` MIDI note-off
//! cleanup, off-callback reclamation, and a zero-allocation callback round-trip impulse
//! calibrator.
//!
//! # Real-Time & Ownership Contract
//! - Zero heap allocations, zero deallocations, zero locks, zero blocking waits, and zero
//!   `Box<HardwareAudioBlock>` drops on the audio callback or hardware I/O threads.
//! - Preallocated `Box<HardwareAudioBlock>` blocks circulate strictly across bounded SPSC
//!   rings (`free_send` <-> `to_hardware` for send blocks; `free_return` <-> `from_hardware`
//!   -> `retire_to_control` / `recycle_to_callback` for return blocks).
//! - Stale-generation return blocks arriving after disconnect, rate change, feedback-guard
//!   engagement, or `Stop` are fenced by monotonic generation, routed to `retire_to_control`
//!   (or `free_return` if control has not pumped yet), never mixed into audio, and never
//!   dropped on callback.
//! - Priority `Stop` is latched atomically and remains effective even when `to_hardware` is
//!   completely full; every active External Instrument note in `[u128; 16]` moves into
//!   `pending_note_offs` and drains deterministically without dropping notes.
//! - Final block reclamation happens strictly on the control thread after callback and
//!   hardware I/O quiescence (`retire_for_control` -> `HardwareLoopbackControl::reclaim`).
//!
//! # Does not own
//! Does not open native CoreAudio/CPAL hardware streams, persist project files, implement

mod admission;
mod calibration;
mod callback;
mod control;
mod device_io;
mod pool;
#[cfg(test)]
mod tests;
mod types;

pub use admission::{HardwareLatencyAccounting, HardwareRouteAdmission};
pub use calibration::{
    HardwareLoopbackCalibrator, LoopbackCalibrationConfig, LoopbackCalibrationResult,
};
pub use callback::{HardwareLoopbackCallback, RetiredLoopbackCallback, RetiredLoopbackDeviceIo};
pub use control::HardwareLoopbackControl;
pub use device_io::HardwareLoopbackDeviceIo;
pub use pool::{HardwareAudioBlock, HardwareMidiBatch, HardwareMidiMessage};
pub use types::{
    DECLICK_FRAMES, DEFAULT_CALIBRATION_AMBIGUITY_RATIO, DEFAULT_CALIBRATION_CLIP_THRESHOLD,
    DEFAULT_CALIBRATION_IMPULSE_AMPLITUDE, DEFAULT_CALIBRATION_THRESHOLD,
    HARDWARE_LOOPBACK_MAX_BLOCK_FRAMES, HARDWARE_LOOPBACK_MAX_MIDI_PER_BLOCK,
    HARDWARE_LOOPBACK_MAX_SAMPLE_RATE, HARDWARE_LOOPBACK_MAX_SLOT_CAPACITY,
    HARDWARE_LOOPBACK_MIN_SAMPLE_RATE, HARDWARE_LOOPBACK_MIN_SLOT_CAPACITY, HardwareBlockOutcome,
    HardwareEndpointDescriptor, HardwareLoopbackConfig, HardwareLoopbackDiagnostics,
    HardwareRetirementReport, HardwareRouteError, HardwareRouteIdentity, HardwareRouteMode,
    HardwareRouteStatus, MAX_HARDWARE_LINEAR_GAIN, MAX_HARDWARE_STEREO_PAIRS,
};

use hex_lattice_contract::hardware_ports_alias;
use pool::{BlockPool, HardwareLoopbackShared};
use rtrb::RingBuffer;
use std::sync::{Arc, atomic::AtomicUsize};

/// Constructed trio of control, audio-callback, and hardware I/O endpoints sharing one
/// bounded preallocated block pool.
pub struct HardwareLoopbackPair {
    control: HardwareLoopbackControl,
    callback: HardwareLoopbackCallback,
    device_io: HardwareLoopbackDeviceIo,
}

impl HardwareLoopbackPair {
    /// Allocate and wire a bounded hardware loopback bridge strictly on control.
    pub fn new(config: HardwareLoopbackConfig) -> Result<Self, HardwareRouteError> {
        Self::new_with_drop_counter(config, None)
    }

    /// Allocate and wire a bounded hardware loopback bridge with an optional block
    /// drop counter for off-callback reclamation verification.
    pub fn new_with_drop_counter(
        config: HardwareLoopbackConfig,
        drop_counter: Option<Arc<AtomicUsize>>,
    ) -> Result<Self, HardwareRouteError> {
        config.validate()?;
        let cap = config.slot_capacity;
        let (mut free_send_tx, free_send_rx) = RingBuffer::new(cap);
        let (to_hardware_tx, to_hardware_rx) = RingBuffer::new(cap);
        let (from_hardware_tx, from_hardware_rx) = RingBuffer::new(cap);
        let (mut free_return_tx, free_return_rx) = RingBuffer::new(cap);
        let (retire_to_control_tx, retire_from_callback_rx) = RingBuffer::new(cap * 2);
        let (recycle_to_callback_tx, recycle_from_control_rx) = RingBuffer::new(cap * 2);

        for _ in 0..cap {
            let _ = free_send_tx.push(HardwareAudioBlock::new(
                BlockPool::Send,
                drop_counter.clone(),
            ));
            let _ = free_return_tx.push(HardwareAudioBlock::new(
                BlockPool::Return,
                drop_counter.clone(),
            ));
        }

        let effective_initial = if config.identity.mode == HardwareRouteMode::ExternalAudioEffect
            && config.identity.feedback_guard_enabled
            && hardware_ports_alias(&config.identity.send, &config.identity.return_port)
        {
            HardwareRouteStatus::FeedbackBlocked
        } else {
            config.initial_status
        };

        let shared = Arc::new(HardwareLoopbackShared::new(
            effective_initial,
            config.sample_rate,
        ));

        let control = HardwareLoopbackControl {
            identity: config.identity.clone(),
            sample_rate: config.sample_rate,
            slot_capacity: cap,
            retire_from_callback: retire_from_callback_rx,
            recycle_to_callback: recycle_to_callback_tx,
            shared: Arc::clone(&shared),
        };

        let callback = HardwareLoopbackCallback {
            mode: config.identity.mode,
            sample_rate: config.sample_rate,
            max_block_frames: config.max_block_frames,
            slot_capacity: cap,
            send_gain: config.send_gain,
            return_gain: config.return_gain,
            dry_wet: config.dry_wet,
            status: effective_initial,
            generation: 1,
            last_seen_control_gen: 1,
            last_seen_stop_epoch: 0,
            next_sequence: 1,
            wet_signal_engaged: false,
            last_wet_frame: [0.0, 0.0],
            declick_start_frame: [0.0, 0.0],
            declick_remaining: 0,
            fade_in_from_frame: [0.0, 0.0],
            fade_in_step: DECLICK_FRAMES,
            active_notes: [0u128; 16],
            pending_note_offs: [0u128; 16],
            free_send: free_send_rx,
            local_free_send: (0..cap)
                .map(|_| None)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            local_free_send_len: 0,
            deferred_return: (0..cap)
                .map(|_| None)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            deferred_return_len: 0,
            to_hardware: to_hardware_tx,
            from_hardware: from_hardware_rx,
            free_return: free_return_tx,
            retire_to_control: retire_to_control_tx,
            recycle_from_control: recycle_from_control_rx,
            shared: Arc::clone(&shared),
        };

        let device_io = HardwareLoopbackDeviceIo {
            free_send: free_send_tx,
            to_hardware: to_hardware_rx,
            from_hardware: from_hardware_tx,
            free_return: free_return_rx,
            shared,
        };

        Ok(Self {
            control,
            callback,
            device_io,
        })
    }

    /// Split into `(control, callback, device_io)` endpoints.
    pub fn split(
        self,
    ) -> (
        HardwareLoopbackControl,
        HardwareLoopbackCallback,
        HardwareLoopbackDeviceIo,
    ) {
        (self.control, self.callback, self.device_io)
    }
}
