//! Real-time audio-callback half of the hardware loopback router.

mod process;

use super::device_io::HardwareLoopbackDeviceIo;
use super::pool::{BlockPool, HardwareAudioBlock, HardwareLoopbackShared, HardwareMidiMessage};
use super::types::{
    DECLICK_FRAMES, HardwareBlockOutcome, HardwareRouteError, HardwareRouteMode,
    HardwareRouteStatus, sanitize_finite, validate_gains,
};
use hex_lattice_contract::is_supported_device_sample_rate;
use rtrb::{Consumer, Producer, PushError};
use std::sync::{Arc, atomic::Ordering};

/// Callback ownership wrapper transferred to control without dropping any blocks.
pub struct RetiredLoopbackCallback {
    pub(in crate::hardware_routing) inner: HardwareLoopbackCallback,
}

/// Hardware I/O ownership wrapper transferred to control without dropping any blocks.
pub struct RetiredLoopbackDeviceIo {
    pub(in crate::hardware_routing) inner: HardwareLoopbackDeviceIo,
}

/// Real-time audio-callback half of the bounded hardware loopback bridge.
///
/// Performs zero heap allocations, zero frees, zero locks, and zero `HardwareAudioBlock`
/// drops across every lifecycle path.
pub struct HardwareLoopbackCallback {
    pub(in crate::hardware_routing) mode: HardwareRouteMode,
    pub(in crate::hardware_routing) sample_rate: u32,
    pub(in crate::hardware_routing) max_block_frames: usize,
    pub(in crate::hardware_routing) slot_capacity: usize,
    pub(in crate::hardware_routing) send_gain: f32,
    pub(in crate::hardware_routing) return_gain: f32,
    pub(in crate::hardware_routing) dry_wet: f32,
    pub(in crate::hardware_routing) status: HardwareRouteStatus,
    pub(in crate::hardware_routing) generation: u64,
    pub(in crate::hardware_routing) last_seen_control_gen: u64,
    pub(in crate::hardware_routing) last_seen_stop_epoch: u64,
    pub(in crate::hardware_routing) next_sequence: u64,
    pub(in crate::hardware_routing) wet_signal_engaged: bool,
    pub(in crate::hardware_routing) last_wet_frame: [f32; 2],
    pub(in crate::hardware_routing) declick_start_frame: [f32; 2],
    pub(in crate::hardware_routing) declick_remaining: usize,
    pub(in crate::hardware_routing) fade_in_from_frame: [f32; 2],
    pub(in crate::hardware_routing) fade_in_step: usize,
    pub(in crate::hardware_routing) active_notes: [u128; 16],
    pub(in crate::hardware_routing) pending_note_offs: [u128; 16],
    pub(in crate::hardware_routing) free_send: Consumer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) local_free_send: Box<[Option<Box<HardwareAudioBlock>>]>,
    pub(in crate::hardware_routing) local_free_send_len: usize,
    pub(in crate::hardware_routing) deferred_return: Box<[Option<Box<HardwareAudioBlock>>]>,
    pub(in crate::hardware_routing) deferred_return_len: usize,
    pub(in crate::hardware_routing) to_hardware: Producer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) from_hardware: Consumer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) free_return: Producer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) retire_to_control: Producer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) recycle_from_control: Consumer<Box<HardwareAudioBlock>>,
    pub(in crate::hardware_routing) shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackCallback {
    /// Current callback-side lifecycle status.
    pub const fn status(&self) -> HardwareRouteStatus {
        self.status
    }

    /// Active monotonic generation counter.
    pub const fn active_generation(&self) -> u64 {
        self.generation
    }

    /// Total active held MIDI notes across all 16 channels × 128 pitches.
    pub fn active_note_count(&self) -> usize {
        self.active_notes
            .iter()
            .map(|mask| mask.count_ones() as usize)
            .sum()
    }

    /// Total terminal Note-Off messages still pending cleanup across all 16 channels.
    pub fn pending_note_off_count(&self) -> usize {
        self.pending_note_offs
            .iter()
            .map(|mask| mask.count_ones() as usize)
            .sum()
    }

    /// True if `(channel, pitch)` (`channel` in `1..=16`, `pitch` in `0..=127`) is held.
    pub const fn has_active_note(&self, channel: u8, pitch: u8) -> bool {
        if channel < 1 || channel > 16 || pitch > 127 {
            return false;
        }
        (self.active_notes[(channel - 1) as usize] & (1u128 << pitch)) != 0
    }

    /// True while either fade-out de-click or fade-in crossfade is active.
    pub const fn is_declicking(&self) -> bool {
        self.declick_remaining > 0 || self.fade_in_step < DECLICK_FRAMES
    }

    /// Update linear send/return gains and dry/wet mix without allocation.
    pub fn set_gains(
        &mut self,
        send_gain: f32,
        return_gain: f32,
        dry_wet: f32,
    ) -> Result<(), HardwareRouteError> {
        validate_gains(send_gain, return_gain, dry_wet)?;
        self.send_gain = send_gain;
        self.return_gain = return_gain;
        self.dry_wet = dry_wet;
        Ok(())
    }

    /// Transfer callback ownership back to control without dropping any preallocated blocks.
    pub fn retire_for_control(self) -> RetiredLoopbackCallback {
        RetiredLoopbackCallback { inner: self }
    }

    /// Drain deterministic terminal Note-Off messages from `pending_note_offs` into `out`
    /// in ascending `(channel, pitch)` order. Only bits actually written to `out` are
    /// cleared, so no note-off is ever lost even if `out` is smaller than pending notes.
    pub fn drain_pending_note_offs(&mut self, out: &mut [HardwareMidiMessage]) -> usize {
        let mut written = 0usize;
        for (ch_idx, mask_slot) in self.pending_note_offs.iter_mut().enumerate() {
            let mut mask = *mask_slot;
            while mask != 0 && written < out.len() {
                let pitch = mask.trailing_zeros() as u8;
                out[written] = HardwareMidiMessage::NoteOff {
                    channel: (ch_idx as u8) + 1,
                    pitch,
                    velocity: 0,
                    sample_offset: 0,
                };
                written += 1;
                mask &= mask - 1;
            }
            *mask_slot = mask;
            if written >= out.len() {
                break;
            }
        }
        if written > 0 {
            self.shared
                .note_offs_emitted
                .fetch_add(written as u64, Ordering::Relaxed);
        }
        written
    }

    /// Trigger an immediate callback-side priority stop (identical semantics to control
    /// `request_stop`), latching all sounding notes into `pending_note_offs`, advancing
    /// generation, starting de-click fade-out, and draining cleanup Note-Offs into `out`.
    pub fn trigger_stop(&mut self, out_midi_cleanup: &mut [HardwareMidiMessage]) -> usize {
        self.engage_stop();
        self.drain_pending_note_offs(out_midi_cleanup)
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.shared
            .active_generation
            .store(self.generation, Ordering::Release);
    }

    fn latch_all_active_notes_for_cleanup(&mut self) {
        for ch in 0..16 {
            self.pending_note_offs[ch] |= self.active_notes[ch];
            self.active_notes[ch] = 0;
        }
    }

    fn start_fade_out(&mut self) {
        self.fade_in_step = DECLICK_FRAMES;
        if self.last_wet_frame[0] != 0.0 || self.last_wet_frame[1] != 0.0 {
            self.declick_start_frame = self.last_wet_frame;
            self.declick_remaining = DECLICK_FRAMES;
        } else {
            self.declick_start_frame = [0.0, 0.0];
            self.declick_remaining = 0;
        }
    }

    fn start_fade_in(&mut self) {
        self.declick_remaining = 0;
        self.fade_in_from_frame = self.last_wet_frame;
        self.fade_in_step = 0;
    }

    fn engage_stop(&mut self) {
        let was_engaged = self.wet_signal_engaged;
        self.status = HardwareRouteStatus::Stopped;
        self.shared
            .active_status
            .store(HardwareRouteStatus::Stopped as u8, Ordering::Release);
        self.bump_generation();
        self.latch_all_active_notes_for_cleanup();
        self.wet_signal_engaged = false;
        if was_engaged || self.last_wet_frame != [0.0, 0.0] {
            self.start_fade_out();
        }
        self.shared
            .priority_stops_handled
            .fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn pop_free_send_block(&mut self) -> Option<Box<HardwareAudioBlock>> {
        if self.local_free_send_len > 0 {
            self.local_free_send_len -= 1;
            return self.local_free_send[self.local_free_send_len].take();
        }
        self.free_send.pop().ok()
    }

    pub(super) fn stash_free_send_block(&mut self, block: Box<HardwareAudioBlock>) {
        if self.local_free_send_len < self.local_free_send.len() {
            self.local_free_send[self.local_free_send_len] = Some(block);
            self.local_free_send_len += 1;
        } else {
            // Unreachable under the conservation invariant (`cap` send blocks total).
            let _ = self.retire_to_control.push(block);
        }
    }

    fn stash_deferred_return_block(&mut self, block: Box<HardwareAudioBlock>) {
        if self.deferred_return_len < self.deferred_return.len() {
            self.deferred_return[self.deferred_return_len] = Some(block);
            self.deferred_return_len += 1;
        }
    }

    pub(super) fn recycle_return_block_or_defer(&mut self, block: Box<HardwareAudioBlock>) {
        if let Err(PushError::Full(block)) = self.free_return.push(block)
            && let Err(PushError::Full(block)) = self.retire_to_control.push(block)
        {
            // Retain on callback-owned preallocated slot so no Box<HardwareAudioBlock>
            // is ever dropped on the RT audio callback thread.
            self.stash_deferred_return_block(block);
        }
    }

    fn flush_deferred_return_blocks(&mut self) {
        let count = self.deferred_return_len;
        let mut keep = 0usize;
        for idx in 0..count {
            let Some(block) = self.deferred_return[idx].take() else {
                continue;
            };
            if let Err(PushError::Full(block)) = self.free_return.push(block)
                && let Err(PushError::Full(block)) = self.retire_to_control.push(block)
            {
                self.deferred_return[keep] = Some(block);
                keep += 1;
            }
        }
        self.deferred_return_len = keep;
    }

    fn reclaim_recycled_return_blocks(&mut self) {
        self.flush_deferred_return_blocks();
        let limit = self.slot_capacity * 2;
        for _ in 0..limit {
            let Ok(block) = self.recycle_from_control.pop() else {
                break;
            };
            match block.pool {
                BlockPool::Return => {
                    self.recycle_return_block_or_defer(block);
                }
                BlockPool::Send => {
                    self.stash_free_send_block(block);
                }
            }
        }
    }

    fn route_stale_return_block(&mut self, block: Box<HardwareAudioBlock>) {
        self.shared
            .stale_blocks_discarded
            .fetch_add(1, Ordering::Relaxed);
        if let Err(PushError::Full(block)) = self.retire_to_control.push(block)
            && let Err(PushError::Full(block)) = self.free_return.push(block)
        {
            // Never drop a Box<HardwareAudioBlock> on the audio callback thread.
            self.stash_deferred_return_block(block);
        }
    }

    fn sync_control_state(&mut self) -> bool {
        let stop_epoch = self.shared.priority_stop_epoch.load(Ordering::Acquire);
        let ctrl_gen = self.shared.control_generation.load(Ordering::Acquire);
        let desired =
            HardwareRouteStatus::from_u8(self.shared.desired_status.load(Ordering::Acquire));
        let expected_rate = self.shared.expected_sample_rate.load(Ordering::Acquire) as u32;
        if is_supported_device_sample_rate(expected_rate) {
            self.sample_rate = expected_rate;
        }

        if stop_epoch != self.last_seen_stop_epoch {
            self.last_seen_stop_epoch = stop_epoch;
            if desired == HardwareRouteStatus::Stopped {
                self.last_seen_control_gen = ctrl_gen;
            }
            self.engage_stop();
            return true;
        }

        if ctrl_gen != self.last_seen_control_gen || desired != self.status {
            let was_active = self.status == HardwareRouteStatus::Active;
            self.last_seen_control_gen = ctrl_gen;
            self.status = desired;
            self.shared
                .active_status
                .store(desired as u8, Ordering::Release);
            self.bump_generation();

            if desired != HardwareRouteStatus::Active {
                self.latch_all_active_notes_for_cleanup();
                self.wet_signal_engaged = false;
                if was_active || self.last_wet_frame != [0.0, 0.0] {
                    self.start_fade_out();
                }
            } else if !was_active {
                self.wet_signal_engaged = false;
            }
        }
        false
    }

    fn pop_fresh_return_block(&mut self) -> (Option<Box<HardwareAudioBlock>>, usize) {
        let mut stale_count = 0usize;
        for _ in 0..self.slot_capacity {
            let Ok(block) = self.from_hardware.pop() else {
                break;
            };
            if self.status != HardwareRouteStatus::Active || block.generation != self.generation {
                self.route_stale_return_block(block);
                stale_count += 1;
            } else {
                return (Some(block), stale_count);
            }
        }
        (None, stale_count)
    }

    #[inline]
    fn next_fade_out_wet_frame(&mut self) -> [f32; 2] {
        if self.declick_remaining == 0 {
            self.last_wet_frame = [0.0, 0.0];
            return [0.0, 0.0];
        }
        self.declick_remaining -= 1;
        let gain = (self.declick_remaining as f32) / (DECLICK_FRAMES as f32);
        let wet = [
            self.declick_start_frame[0] * gain,
            self.declick_start_frame[1] * gain,
        ];
        self.last_wet_frame = wet;
        wet
    }

    #[inline]
    fn apply_fade_in(&mut self, raw_wet: [f32; 2]) -> [f32; 2] {
        if self.fade_in_step >= DECLICK_FRAMES {
            self.last_wet_frame = raw_wet;
            return raw_wet;
        }
        self.fade_in_step += 1;
        let alpha = (self.fade_in_step as f32) / (DECLICK_FRAMES as f32);
        let wet = [
            self.fade_in_from_frame[0] * (1.0 - alpha) + raw_wet[0] * alpha,
            self.fade_in_from_frame[1] * (1.0 - alpha) + raw_wet[1] * alpha,
        ];
        self.last_wet_frame = wet;
        wet
    }

    #[inline]
    fn sanitize_return(&self, sample: f32) -> f32 {
        if sample.is_finite() {
            sample
        } else {
            self.shared
                .non_finite_return_samples
                .fetch_add(1, Ordering::Relaxed);
            0.0
        }
    }
}
