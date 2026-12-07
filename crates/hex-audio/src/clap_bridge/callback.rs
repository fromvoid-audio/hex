//! Real-time audio-callback half of the CLAP bridge.

use super::endpoint::{ActiveEndpoint, SubmittedBlockMeta};
use super::types::{
    CLAP_BRIDGE_DECLICK_FRAMES, ClapBlockBuffers, ClapBlockOutcome, ClapBridgeOutputEvents,
    ClapLatencyReport, ClapResponseStatus, TransportEvent, validate_input_events,
    validate_output_events,
};
use hex_lattice_contract::is_supported_device_sample_rate;
use hex_plugin_host::clap::{CLAP_MAX_BLOCK_FRAMES, ClapInputEvent, ClapSessionError};
use rtrb::{Consumer, Producer, PushError};
use std::sync::atomic::Ordering;

/// Realtime audio-callback half of the CLAP bridge.
///
/// Every method on this type performs zero allocations, zero deallocations, zero locks,
/// zero blocking IPC waits, and zero slot/endpoint drops.
pub struct ClapBridgeCallback {
    pub(super) active: Box<ActiveEndpoint>,
    pub(super) replacement_in: Consumer<Box<ActiveEndpoint>>,
    pub(super) retired_out: Producer<Box<ActiveEndpoint>>,
    pub(super) deferred_retired: Option<Box<ActiveEndpoint>>,
    pub(super) last_out: [f32; 2],
    pub(super) declick_from: [f32; 2],
    pub(super) declick_remaining: usize,
    pub(super) fade_in_on_next_valid: bool,
}

/// Quiescent callback half moved back to control for off-callback destruction.
///
/// Constructing this via [`ClapBridgeCallback::retire_for_control`] performs zero
/// allocations and zero drops on the audio callback thread.
pub struct ClapBridgeRetiredCallback {
    pub(super) callback: ClapBridgeCallback,
}

impl ClapBridgeCallback {
    /// Active generation epoch currently fenced on the callback.
    pub fn active_generation(&self) -> u64 {
        self.active.generation
    }

    /// Truthful fixed buffering latency for the active generation.
    pub fn latency_report(&self) -> ClapLatencyReport {
        self.active.latency
    }

    /// Current callback sample clock position.
    pub fn sample_position(&self) -> u64 {
        self.active.sample_position
    }

    /// Current active sample rate (Hz).
    pub fn sample_rate(&self) -> u32 {
        self.active.current_sample_rate
    }

    /// Remaining finite tail frames in [`ClapDrainLedger`].
    pub fn remaining_tail_frames(&self) -> u32 {
        self.active.drain_ledger.remaining_tail_frames()
    }

    /// Returns `true` if a discontinuity is latched awaiting free queue capacity.
    pub fn has_pending_discontinuity(&self) -> bool {
        self.active.pending_discontinuity.is_some()
    }

    /// Returns `true` if the active generation has latched a fail-closed fault.
    pub fn is_faulted(&self) -> bool {
        self.active.faulted
    }

    /// Move the quiescent callback half into a control-owned retirement carrier without
    /// dropping any slots, rings, or endpoints on the audio callback thread.
    pub fn retire_for_control(self) -> ClapBridgeRetiredCallback {
        ClapBridgeRetiredCallback { callback: self }
    }

    /// Process one audio quantum strictly without allocating, freeing, locking, or blocking.
    pub fn process_block(
        &mut self,
        buffers: ClapBlockBuffers<'_>,
        transport_event: TransportEvent,
    ) -> ClapBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        self.poll_live_replacement();
        self.active.reclaim_recycled_slots();
        buffers.out_events.clear();

        let frames = buffers.in_left.len();
        if frames == 0
            || frames > self.active.config.max_block_frames
            || buffers.in_right.len() != frames
            || buffers.out_left.len() != frames
            || buffers.out_right.len() != frames
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            let safe_len = buffers.out_left.len().min(buffers.out_right.len());
            self.write_silence_with_declick(
                &mut buffers.out_left[..safe_len],
                &mut buffers.out_right[..safe_len],
            );
            buffers.out_left[safe_len..].fill(0.0);
            buffers.out_right[safe_len..].fill(0.0);
            return self.make_outcome(0, ClapResponseStatus::Crashed, 0, 0);
        }

        if buffers
            .in_left
            .iter()
            .chain(buffers.in_right.iter())
            .any(|sample| !sample.is_finite())
            || !validate_input_events(buffers.in_events, frames)
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
        }

        match transport_event {
            TransportEvent::Continue => {
                if self.active.stopped || self.active.paused {
                    self.active.stopped = false;
                    self.active.paused = false;
                    self.active.drain_ledger.reset();
                    self.active.draining_tail = false;
                    self.active.drain_exhausted = false;
                    self.active.drain_declick_engaged = false;
                    self.active.primed_for_gen = false;
                    self.active.submitted.clear();
                    self.active.clear_output_fifo();
                } else if self.active.draining_tail
                    && self
                        .active
                        .drain_ledger
                        .record_block(false, frames as u32)
                        .is_err()
                {
                    // Negative re-trigger control: refusing normal audio mid-drain without a
                    // transport discontinuity preserves ClapDrainLedger ordering invariants.
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                    return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
                }
            }
            TransportEvent::Stop => {
                self.active.sample_position = 0;
                self.active.stopped = true;
                self.active.paused = false;
                self.active
                    .advance_generation_for_discontinuity(TransportEvent::Stop);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::Pause => {
                self.active.paused = true;
                self.active
                    .advance_generation_for_discontinuity(TransportEvent::Pause);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::Seek { target_sample } | TransportEvent::LoopWrap { target_sample } => {
                self.active.sample_position = target_sample;
                self.active.stopped = false;
                self.active.paused = false;
                self.active
                    .advance_generation_for_discontinuity(transport_event);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            TransportEvent::SampleRateChanged { new_rate } => {
                if !is_supported_device_sample_rate(new_rate) {
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                    return self.make_outcome(frames, ClapResponseStatus::Crashed, 0, 0);
                }
                self.active.current_sample_rate = new_rate;
                self.active
                    .advance_generation_for_discontinuity(transport_event);
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
        }

        if self.active.faulted {
            let stale = self.active.drain_stale_only();
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, self.active.last_fault_status, stale, 0);
        }

        if self.active.stopped || self.active.paused {
            let stale = self.active.drain_stale_only();
            if self.active.faulted {
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                return self.make_outcome(frames, self.active.last_fault_status, stale, 0);
            }
            self.active.try_send_discontinuity_marker();
            self.write_silence_with_declick(buffers.out_left, buffers.out_right);
            return self.make_outcome(frames, ClapResponseStatus::Ok, stale, 0);
        }

        // Phase 1: Receive any expected worker output for the previous quantum.
        let (mut status, mut stale_discarded) = self.receive_expected_output(
            frames,
            buffers.out_left,
            buffers.out_right,
            buffers.out_events,
            false,
        );

        // Opportunistically drain already-completed worker slots whenever the output
        // FIFO and event FIFO have headroom so shrinking block sizes never starve
        // `free_slots` while completed frames wait in `from_worker`.
        if !self.active.faulted {
            let (extra_stale, fault) = self.drain_ready_worker_slots_into_fifo();
            stale_discarded += extra_stale;
            if let Some(fault_status) = fault {
                self.active.clear_output_fifo();
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(buffers.out_left, buffers.out_right);
                buffers.out_events.clear();
                return self.make_outcome(frames, fault_status, stale_discarded, 0);
            }
        }

        // Phase 2: Submit the current block to the off-callback worker (if still healthy).
        if !self.active.faulted {
            if self.submit_audio_block(
                frames,
                buffers.in_left,
                buffers.in_right,
                buffers.in_events,
                false,
            ) {
                let _ = self.active.drain_ledger.record_block(false, frames as u32);
                self.active.sample_position =
                    self.active.sample_position.saturating_add(frames as u64);
            } else {
                self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
                if status == ClapResponseStatus::Ok {
                    status = ClapResponseStatus::Underrun;
                }
            }
        }

        let output_event_count = buffers.out_events.len();
        self.make_outcome(frames, status, stale_discarded, output_event_count)
    }

    /// Advance explicit finite tail draining governed by [`ClapDrainLedger`].
    ///
    /// Submits zeroed PCM and zero input events with `drain = true` until the bounded tail
    /// budget is exhausted, then fails closed to de-clicked silence.
    pub fn process_tail_drain_block(
        &mut self,
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_events: &mut ClapBridgeOutputEvents,
    ) -> ClapBlockOutcome {
        let _rt_guard = hex_lattice_contract::enter_realtime_callback();
        self.poll_live_replacement();
        self.active.reclaim_recycled_slots();
        out_events.clear();

        let frames = out_left.len();
        if frames == 0 || frames > self.active.config.max_block_frames || out_right.len() != frames
        {
            self.active.record_fault(ClapResponseStatus::Crashed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            let safe_len = out_left.len().min(out_right.len());
            self.write_silence_with_declick(&mut out_left[..safe_len], &mut out_right[..safe_len]);
            out_left[safe_len..].fill(0.0);
            out_right[safe_len..].fill(0.0);
            return self.make_outcome(0, ClapResponseStatus::Crashed, 0, 0);
        }

        if self.active.faulted {
            let stale = self.active.drain_stale_only();
            self.write_silence_with_declick(out_left, out_right);
            return self.make_outcome(frames, self.active.last_fault_status, stale, 0);
        }

        let (mut status, mut stale_discarded) =
            self.receive_expected_output(frames, out_left, out_right, out_events, true);

        if !self.active.faulted {
            let (extra_stale, fault) = self.drain_ready_worker_slots_into_fifo();
            stale_discarded += extra_stale;
            if let Some(fault_status) = fault {
                self.active.clear_output_fifo();
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(out_left, out_right);
                out_events.clear();
                return self.make_outcome(frames, fault_status, stale_discarded, 0);
            }
        }

        if !self.active.faulted {
            match self.active.drain_ledger.record_block(true, frames as u32) {
                Ok(()) => {
                    self.active.draining_tail = true;
                    let silence = [0.0f32; CLAP_MAX_BLOCK_FRAMES];
                    if self.submit_audio_block(
                        frames,
                        &silence[..frames],
                        &silence[..frames],
                        &[],
                        true,
                    ) {
                        self.active.sample_position =
                            self.active.sample_position.saturating_add(frames as u64);
                    } else {
                        self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
                        if status == ClapResponseStatus::Ok {
                            status = ClapResponseStatus::Underrun;
                        }
                    }
                }
                Err(ClapSessionError::DrainCeilingExceeded) => {
                    self.active.draining_tail = true;
                    self.active.drain_exhausted = true;
                    if status == ClapResponseStatus::Ok && out_events.is_empty() {
                        status = ClapResponseStatus::TailDrain;
                    }
                }
                Err(_) => {
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(out_left, out_right);
                    return self.make_outcome(
                        frames,
                        ClapResponseStatus::Crashed,
                        stale_discarded,
                        0,
                    );
                }
            }
        }

        let output_event_count = out_events.len();
        self.make_outcome(frames, status, stale_discarded, output_event_count)
    }

    fn poll_live_replacement(&mut self) {
        if let Some(deferred) = self.deferred_retired.take()
            && let Err(PushError::Full(deferred)) = self.retired_out.push(deferred)
        {
            self.deferred_retired = Some(deferred);
            return;
        }
        if self.retired_out.slots() == 0 {
            return;
        }
        if let Ok(next) = self.replacement_in.pop() {
            let old = std::mem::replace(&mut self.active, next);
            if let Err(PushError::Full(old)) = self.retired_out.push(old) {
                self.deferred_retired = Some(old);
            }
            self.engage_declick();
            self.fade_in_on_next_valid = true;
        }
    }

    fn receive_expected_output(
        &mut self,
        frames: usize,
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_events: &mut ClapBridgeOutputEvents,
        draining_call: bool,
    ) -> (ClapResponseStatus, usize) {
        let mut stale_discarded = 0usize;
        let mut worker_underrun = false;

        while self.active.out_fifo_len < frames {
            let Some(expected) = self.active.submitted.pop() else {
                break;
            };
            let mut matched = false;
            for _ in 0..self.active.slot_capacity {
                let Ok(slot) = self.active.from_worker.pop() else {
                    break;
                };
                if slot.response.generation != self.active.generation {
                    stale_discarded += 1;
                    self.active
                        .shared
                        .stale_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    self.active.route_stale_slot(slot);
                    continue;
                }
                if slot.response.frame_count == 0 {
                    // Control-only discontinuity marker returning from worker.
                    let status = slot.response.status;
                    self.active.push_free_slot(slot);
                    if matches!(
                        status,
                        ClapResponseStatus::Timeout | ClapResponseStatus::Crashed
                    ) {
                        self.active.clear_output_fifo();
                        self.active.record_fault(status);
                        self.engage_declick();
                        self.fade_in_on_next_valid = true;
                        self.write_silence_with_declick(out_left, out_right);
                        return (status, stale_discarded);
                    }
                    continue;
                }
                if slot.response.sequence < expected.sequence {
                    // Late response from a previously missed quantum; discard without replay.
                    stale_discarded += 1;
                    self.active
                        .shared
                        .stale_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    self.active.route_stale_slot(slot);
                    continue;
                }
                if slot.response.sequence > expected.sequence
                    || slot.response.sample_position != expected.sample_position
                    || slot.response.frame_count != expected.frame_count
                    || slot.response.frame_count > self.active.config.max_block_frames
                {
                    self.active.push_free_slot(slot);
                    self.active.clear_output_fifo();
                    self.active.record_fault(ClapResponseStatus::Crashed);
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                    self.write_silence_with_declick(out_left, out_right);
                    return (ClapResponseStatus::Crashed, stale_discarded);
                }

                match slot.response.status {
                    ClapResponseStatus::Ok | ClapResponseStatus::TailDrain => {
                        let n = slot.response.frame_count;
                        let valid_pcm = slot.response.left[..n]
                            .iter()
                            .chain(slot.response.right[..n].iter())
                            .all(|sample| sample.is_finite());
                        let valid_events = validate_output_events(&slot.response.events, n);
                        if !valid_pcm || !valid_events {
                            self.active.push_free_slot(slot);
                            self.active.clear_output_fifo();
                            self.active.record_fault(ClapResponseStatus::Crashed);
                            self.engage_declick();
                            self.fade_in_on_next_valid = true;
                            self.write_silence_with_declick(out_left, out_right);
                            return (ClapResponseStatus::Crashed, stale_discarded);
                        }
                        let status = slot.response.status;
                        let pushed = self.active.push_output_fifo(
                            &slot.response.left[..n],
                            &slot.response.right[..n],
                            &slot.response.events,
                            status,
                        );
                        self.active.push_free_slot(slot);
                        if !pushed {
                            self.active.clear_output_fifo();
                            self.active.record_fault(ClapResponseStatus::Crashed);
                            self.engage_declick();
                            self.fade_in_on_next_valid = true;
                            self.write_silence_with_declick(out_left, out_right);
                            return (ClapResponseStatus::Crashed, stale_discarded);
                        }
                        self.active
                            .shared
                            .blocks_completed
                            .fetch_add(1, Ordering::Relaxed);
                        matched = true;
                        break;
                    }
                    ClapResponseStatus::Timeout | ClapResponseStatus::Crashed => {
                        let fault_status = slot.response.status;
                        self.active.push_free_slot(slot);
                        self.active.clear_output_fifo();
                        self.active.record_fault(fault_status);
                        self.engage_declick();
                        self.fade_in_on_next_valid = true;
                        self.write_silence_with_declick(out_left, out_right);
                        return (fault_status, stale_discarded);
                    }
                    ClapResponseStatus::StaleGeneration => {
                        stale_discarded += 1;
                        self.active
                            .shared
                            .stale_dropped
                            .fetch_add(1, Ordering::Relaxed);
                        self.active.route_stale_slot(slot);
                    }
                    ClapResponseStatus::Underrun => {
                        self.active.push_free_slot(slot);
                        break;
                    }
                }
            }
            if !matched {
                worker_underrun = true;
                break;
            }
        }

        if self.active.out_fifo_len >= frames {
            if self.fade_in_on_next_valid {
                self.engage_declick();
                self.fade_in_on_next_valid = false;
            }
            self.drain_output_fifo_into(frames, out_left, out_right, out_events);
            return (self.active.out_fifo_last_status, stale_discarded);
        }

        if !worker_underrun {
            stale_discarded += self.active.drain_stale_only();
            if self.active.faulted {
                self.active.clear_output_fifo();
                self.engage_declick();
                self.fade_in_on_next_valid = true;
                self.write_silence_with_declick(out_left, out_right);
                return (self.active.last_fault_status, stale_discarded);
            }
        }

        let tail_exhausted = draining_call
            && self.active.draining_tail
            && (self.active.drain_exhausted
                || self.active.drain_ledger.remaining_tail_frames() == 0);

        let have = self.active.out_fifo_len;
        if have > 0 {
            if self.fade_in_on_next_valid {
                self.engage_declick();
                self.fade_in_on_next_valid = false;
            }
            self.drain_output_fifo_into(
                have,
                &mut out_left[..have],
                &mut out_right[..have],
                out_events,
            );
            if tail_exhausted && !worker_underrun {
                if !self.active.drain_declick_engaged {
                    self.active.drain_declick_engaged = true;
                    self.engage_declick();
                    self.fade_in_on_next_valid = true;
                }
                self.write_silence_with_declick(&mut out_left[have..], &mut out_right[have..]);
                return (ClapResponseStatus::TailDrain, stale_discarded);
            }
            self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            self.write_silence_with_declick(&mut out_left[have..], &mut out_right[have..]);
            return (ClapResponseStatus::Underrun, stale_discarded);
        }

        if tail_exhausted && !worker_underrun {
            if !self.active.drain_declick_engaged {
                self.active.drain_declick_engaged = true;
                self.engage_declick();
                self.fade_in_on_next_valid = true;
            }
            self.write_silence_with_declick(out_left, out_right);
            return (ClapResponseStatus::TailDrain, stale_discarded);
        }

        if worker_underrun || (self.active.primed_for_gen && !draining_call) {
            self.active.shared.underruns.fetch_add(1, Ordering::Relaxed);
            self.engage_declick();
            self.fade_in_on_next_valid = true;
            self.write_silence_with_declick(out_left, out_right);
            return (ClapResponseStatus::Underrun, stale_discarded);
        }

        // Truthful 1-quantum prime latency on the first block of a generation.
        self.write_silence_with_declick(out_left, out_right);
        (ClapResponseStatus::Ok, stale_discarded)
    }

    fn drain_output_fifo_into(
        &mut self,
        count: usize,
        out_left: &mut [f32],
        out_right: &mut [f32],
        out_events: &mut ClapBridgeOutputEvents,
    ) {
        let cap = self.active.out_fifo_left.len();
        if cap == 0 || count == 0 {
            return;
        }
        let head = self.active.out_fifo_head;
        let first = count.min(cap - head);
        let declick_from = self.declick_from;
        let mut declick_remaining = self.declick_remaining;
        let mut last_out = self.last_out;
        Self::copy_segment_with_declick(
            &self.active.out_fifo_left[head..head + first],
            &self.active.out_fifo_right[head..head + first],
            &mut out_left[..first],
            &mut out_right[..first],
            declick_from,
            &mut declick_remaining,
            &mut last_out,
        );
        if first < count {
            let rem = count - first;
            Self::copy_segment_with_declick(
                &self.active.out_fifo_left[..rem],
                &self.active.out_fifo_right[..rem],
                &mut out_left[first..count],
                &mut out_right[first..count],
                declick_from,
                &mut declick_remaining,
                &mut last_out,
            );
        }
        self.declick_remaining = declick_remaining;
        self.last_out = last_out;
        self.active.out_fifo_head = (head + count) % cap;
        self.active.out_fifo_len -= count;
        self.active.pop_output_fifo_events(count, out_events);
    }

    /// Non-blocking opportunistic drain of already-completed worker slots into
    /// `out_fifo` whenever both PCM and output-event headroom allow.
    fn drain_ready_worker_slots_into_fifo(&mut self) -> (usize, Option<ClapResponseStatus>) {
        let mut stale_discarded = 0usize;
        for _ in 0..self.active.slot_capacity {
            let Ok(peeked) = self.active.from_worker.peek() else {
                break;
            };
            let gen_mismatch = peeked.response.generation != self.active.generation;
            let control_only = !gen_mismatch && peeked.response.frame_count == 0;
            if gen_mismatch {
                let Ok(slot) = self.active.from_worker.pop() else {
                    break;
                };
                stale_discarded += 1;
                self.active
                    .shared
                    .stale_dropped
                    .fetch_add(1, Ordering::Relaxed);
                self.active.route_stale_slot(slot);
                continue;
            }
            if control_only {
                let Ok(slot) = self.active.from_worker.pop() else {
                    break;
                };
                let status = slot.response.status;
                self.active.push_free_slot(slot);
                if matches!(
                    status,
                    ClapResponseStatus::Timeout | ClapResponseStatus::Crashed
                ) {
                    self.active.record_fault(status);
                    return (stale_discarded, Some(status));
                }
                continue;
            }
            let Some(expected) = self.active.submitted.peek() else {
                break;
            };
            if peeked.response.sequence < expected.sequence {
                let Ok(slot) = self.active.from_worker.pop() else {
                    break;
                };
                stale_discarded += 1;
                self.active
                    .shared
                    .stale_dropped
                    .fetch_add(1, Ordering::Relaxed);
                self.active.route_stale_slot(slot);
                continue;
            }
            if matches!(
                peeked.response.status,
                ClapResponseStatus::Ok | ClapResponseStatus::TailDrain
            ) && peeked.response.sequence == expected.sequence
                && peeked.response.sample_position == expected.sample_position
                && peeked.response.frame_count == expected.frame_count
                && (peeked.response.frame_count > self.active.out_fifo_frame_headroom()
                    || peeked.response.events.len() > self.active.out_fifo_event_headroom())
            {
                // Keep the completed slot in `from_worker` until `out_fifo` drains enough
                // PCM/event headroom so neither frames nor events are dropped.
                break;
            }
            let Ok(slot) = self.active.from_worker.pop() else {
                break;
            };
            let _ = self.active.submitted.pop();
            if slot.response.sequence > expected.sequence
                || slot.response.sample_position != expected.sample_position
                || slot.response.frame_count != expected.frame_count
                || slot.response.frame_count > self.active.config.max_block_frames
            {
                self.active.push_free_slot(slot);
                self.active.record_fault(ClapResponseStatus::Crashed);
                return (stale_discarded, Some(ClapResponseStatus::Crashed));
            }
            match slot.response.status {
                ClapResponseStatus::Ok | ClapResponseStatus::TailDrain => {
                    let n = slot.response.frame_count;
                    let valid_pcm = slot.response.left[..n]
                        .iter()
                        .chain(slot.response.right[..n].iter())
                        .all(|sample| sample.is_finite());
                    let valid_events = validate_output_events(&slot.response.events, n);
                    if !valid_pcm || !valid_events {
                        self.active.push_free_slot(slot);
                        self.active.record_fault(ClapResponseStatus::Crashed);
                        return (stale_discarded, Some(ClapResponseStatus::Crashed));
                    }
                    let status = slot.response.status;
                    let pushed = self.active.push_output_fifo(
                        &slot.response.left[..n],
                        &slot.response.right[..n],
                        &slot.response.events,
                        status,
                    );
                    self.active.push_free_slot(slot);
                    if !pushed {
                        self.active.record_fault(ClapResponseStatus::Crashed);
                        return (stale_discarded, Some(ClapResponseStatus::Crashed));
                    }
                    self.active
                        .shared
                        .blocks_completed
                        .fetch_add(1, Ordering::Relaxed);
                }
                ClapResponseStatus::Timeout | ClapResponseStatus::Crashed => {
                    let fault_status = slot.response.status;
                    self.active.push_free_slot(slot);
                    self.active.record_fault(fault_status);
                    return (stale_discarded, Some(fault_status));
                }
                ClapResponseStatus::StaleGeneration => {
                    stale_discarded += 1;
                    self.active
                        .shared
                        .stale_dropped
                        .fetch_add(1, Ordering::Relaxed);
                    self.active.route_stale_slot(slot);
                }
                ClapResponseStatus::Underrun => {
                    self.active.push_free_slot(slot);
                    break;
                }
            }
        }
        (stale_discarded, None)
    }

    fn submit_audio_block(
        &mut self,
        frames: usize,
        in_left: &[f32],
        in_right: &[f32],
        in_events: &[ClapInputEvent],
        drain: bool,
    ) -> bool {
        if self.active.to_worker.is_full() || self.active.submitted.is_full() {
            return false;
        }
        let Some(mut slot) = self.active.pop_free_slot() else {
            return false;
        };
        let sequence = self.active.next_sequence;
        let transport_event = self
            .active
            .pending_discontinuity
            .take()
            .unwrap_or(TransportEvent::Continue);

        slot.request.generation = self.active.generation;
        slot.request.sequence = sequence;
        slot.request.sample_position = self.active.sample_position;
        slot.request.frame_count = frames;
        slot.request.sample_rate = self.active.current_sample_rate;
        slot.request.transport_event = transport_event;
        slot.request.drain = drain;
        slot.request.left[..frames].copy_from_slice(&in_left[..frames]);
        slot.request.right[..frames].copy_from_slice(&in_right[..frames]);
        let _ = slot.request.events.copy_from_slice(in_events);
        slot.response.clear_header();

        match self.active.to_worker.push(slot) {
            Ok(()) => {
                self.active.next_sequence = self.active.next_sequence.saturating_add(1);
                let _ = self.active.submitted.push(SubmittedBlockMeta {
                    sequence,
                    sample_position: self.active.sample_position,
                    frame_count: frames,
                });
                self.active.primed_for_gen = true;
                self.active
                    .shared
                    .blocks_submitted
                    .fetch_add(1, Ordering::Relaxed);
                self.active.shared.signal_work_on_callback();
                true
            }
            Err(PushError::Full(slot)) => {
                if transport_event.is_discontinuity() {
                    self.active.pending_discontinuity = Some(transport_event);
                }
                self.active.push_free_slot(slot);
                false
            }
        }
    }

    fn engage_declick(&mut self) {
        self.declick_from = self.last_out;
        self.declick_remaining = CLAP_BRIDGE_DECLICK_FRAMES;
    }

    fn write_silence_with_declick(&mut self, out_left: &mut [f32], out_right: &mut [f32]) {
        for (l, r) in out_left.iter_mut().zip(out_right.iter_mut()) {
            if self.declick_remaining > 0 {
                let step = CLAP_BRIDGE_DECLICK_FRAMES - self.declick_remaining;
                let fade = (CLAP_BRIDGE_DECLICK_FRAMES - step - 1) as f32
                    / CLAP_BRIDGE_DECLICK_FRAMES as f32;
                let out_l = self.declick_from[0] * fade;
                let out_r = self.declick_from[1] * fade;
                *l = out_l;
                *r = out_r;
                self.last_out = [out_l, out_r];
                self.declick_remaining -= 1;
            } else {
                *l = 0.0;
                *r = 0.0;
                self.last_out = [0.0, 0.0];
            }
        }
    }

    fn copy_segment_with_declick(
        src_left: &[f32],
        src_right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
        declick_from: [f32; 2],
        declick_remaining: &mut usize,
        last_out: &mut [f32; 2],
    ) {
        for (((&sl, &sr), dl), dr) in src_left
            .iter()
            .zip(src_right.iter())
            .zip(out_left.iter_mut())
            .zip(out_right.iter_mut())
        {
            if *declick_remaining > 0 {
                let step = CLAP_BRIDGE_DECLICK_FRAMES - *declick_remaining;
                let t = (step + 1) as f32 / CLAP_BRIDGE_DECLICK_FRAMES as f32;
                let inv = 1.0 - t;
                let out_l = declick_from[0] * inv + sl * t;
                let out_r = declick_from[1] * inv + sr * t;
                *dl = out_l;
                *dr = out_r;
                *last_out = [out_l, out_r];
                *declick_remaining -= 1;
            } else {
                *dl = sl;
                *dr = sr;
                *last_out = [sl, sr];
            }
        }
    }

    fn make_outcome(
        &self,
        frame_count: usize,
        status: ClapResponseStatus,
        stale_discarded_in_block: usize,
        output_event_count: usize,
    ) -> ClapBlockOutcome {
        ClapBlockOutcome {
            generation: self.active.generation,
            sequence: self.active.next_sequence.saturating_sub(1),
            sample_position: self.active.sample_position,
            frame_count,
            status,
            declick_active: self.declick_remaining > 0,
            faulted: self.active.faulted,
            drain_remaining_frames: self.active.drain_ledger.remaining_tail_frames(),
            stale_discarded_in_block,
            output_event_count,
        }
    }
}
