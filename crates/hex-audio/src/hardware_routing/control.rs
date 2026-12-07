//! Control-thread hardware route management, disconnects, and off-callback reclamation.

use super::admission::HardwareRouteAdmission;
use super::callback::{RetiredLoopbackCallback, RetiredLoopbackDeviceIo};
use super::pool::{BlockPool, HardwareAudioBlock, HardwareLoopbackShared};
use super::types::{
    HardwareEndpointDescriptor, HardwareLoopbackDiagnostics, HardwareRetirementReport,
    HardwareRouteError, HardwareRouteIdentity, HardwareRouteStatus,
};
use rtrb::{Consumer, Producer};
use std::sync::{Arc, atomic::Ordering};

/// Control-thread owner for endpoint admission, disconnect/reconnect/rate-change
/// transitions, priority `Stop`, retirement recycling, and final block reclamation.
pub struct HardwareLoopbackControl {
    pub(super) identity: HardwareRouteIdentity,
    pub(super) sample_rate: u32,
    pub(super) slot_capacity: usize,
    pub(super) retire_from_callback: Consumer<Box<HardwareAudioBlock>>,
    pub(super) recycle_to_callback: Producer<Box<HardwareAudioBlock>>,
    pub(super) shared: Arc<HardwareLoopbackShared>,
}

impl HardwareLoopbackControl {
    /// Authored hardware route identity (always preserved across faults and disconnects).
    pub fn identity(&self) -> &HardwareRouteIdentity {
        &self.identity
    }

    /// Expected session sample rate currently configured on control.
    pub const fn expected_sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Preallocated slot capacity per direction (`2 * slot_capacity` total blocks).
    pub const fn slot_capacity(&self) -> usize {
        self.slot_capacity
    }

    /// Current control-desired lifecycle status.
    pub fn desired_status(&self) -> HardwareRouteStatus {
        HardwareRouteStatus::from_u8(self.shared.desired_status.load(Ordering::Acquire))
    }

    /// Last callback-observed lifecycle status.
    pub fn observed_status(&self) -> HardwareRouteStatus {
        HardwareRouteStatus::from_u8(self.shared.active_status.load(Ordering::Acquire))
    }

    /// Lock-free diagnostic snapshot.
    pub fn diagnostics(&self) -> HardwareLoopbackDiagnostics {
        self.shared.snapshot()
    }

    fn bump_control_generation(&self) -> Result<u64, HardwareRouteError> {
        let prev = self
            .shared
            .control_generation
            .fetch_add(1, Ordering::AcqRel);
        prev.checked_add(1)
            .ok_or(HardwareRouteError::GenerationExhausted)
    }

    /// Re-evaluate the preserved saved route identity against active discovered audio
    /// endpoints (and optional MIDI port IDs for External Instrument mode).
    ///
    /// On success, transitions atomically to [`HardwareRouteStatus::Active`] and advances
    /// the control generation. On refusal, preserves [`Self::identity`] untouched and
    /// transitions to the exact failure status (`FeedbackBlocked`, `RateMismatch`,
    /// `Disconnected`, or `Unavailable`).
    pub fn evaluate_endpoints(
        &mut self,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        match HardwareRouteAdmission::admit_identity(
            &self.identity,
            session_sample_rate,
            discovered_audio,
            discovered_midi_ports,
        ) {
            Ok(admission) => {
                self.sample_rate = session_sample_rate;
                self.shared
                    .expected_sample_rate
                    .store(u64::from(session_sample_rate), Ordering::Release);
                self.shared
                    .desired_status
                    .store(HardwareRouteStatus::Active as u8, Ordering::Release);
                let _ = self.bump_control_generation();
                Ok(admission)
            }
            Err(error) => {
                let failure_status = match &error {
                    HardwareRouteError::FeedbackGuardBlocked { .. } => {
                        HardwareRouteStatus::FeedbackBlocked
                    }
                    HardwareRouteError::SampleRateMismatch { .. } => {
                        HardwareRouteStatus::RateMismatch
                    }
                    HardwareRouteError::EndpointMissing { .. }
                    | HardwareRouteError::ChannelPairOutOfRange { .. } => {
                        HardwareRouteStatus::Disconnected
                    }
                    _ => HardwareRouteStatus::Unavailable,
                };
                self.shared
                    .desired_status
                    .store(failure_status as u8, Ordering::Release);
                let _ = self.bump_control_generation();
                Err(error)
            }
        }
    }

    /// Immediately mark the hardware endpoint disconnected while preserving saved port IDs.
    pub fn notify_disconnected(&mut self) {
        self.shared
            .desired_status
            .store(HardwareRouteStatus::Disconnected as u8, Ordering::Release);
        let _ = self.bump_control_generation();
    }

    /// Notify a session sample-rate change and re-verify the preserved hardware route.
    pub fn notify_rate_changed(
        &mut self,
        new_session_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.evaluate_endpoints(new_session_rate, discovered_audio, discovered_midi_ports)
    }

    /// Update the feedback-guard policy and re-verify the preserved hardware route.
    pub fn set_feedback_guard(
        &mut self,
        enabled: bool,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.identity.feedback_guard_enabled = enabled;
        self.evaluate_endpoints(session_sample_rate, discovered_audio, None)
    }

    /// Latch priority `Stop` atomically. Always succeeds even when `to_hardware` is full.
    pub fn request_stop(&self) {
        self.shared
            .desired_status
            .store(HardwareRouteStatus::Stopped as u8, Ordering::Release);
        self.shared
            .priority_stop_epoch
            .fetch_add(1, Ordering::AcqRel);
    }

    /// Re-admit and resume playback cleanly after `Stop` or disconnect.
    pub fn reconnect(
        &mut self,
        session_sample_rate: u32,
        discovered_audio: &[HardwareEndpointDescriptor],
        discovered_midi_ports: Option<&[&str]>,
    ) -> Result<HardwareRouteAdmission, HardwareRouteError> {
        self.evaluate_endpoints(session_sample_rate, discovered_audio, discovered_midi_ports)
    }

    /// Pump stale return blocks out of `retire_to_control` and recycle them back to the
    /// callback's `free_return` pool so long-running sessions never starve return slots.
    pub fn pump_retired_to_callback(&mut self) -> usize {
        let mut recycled = 0usize;
        while !self.recycle_to_callback.is_full() {
            let Ok(block) = self.retire_from_callback.pop() else {
                break;
            };
            if self.recycle_to_callback.push(block).is_ok() {
                recycled += 1;
            } else {
                break;
            }
        }
        recycled
    }

    /// Drain every bounded ring and reclaim 100% of owned preallocated blocks strictly on
    /// the control thread after callback and hardware I/O quiescence.
    pub fn reclaim(
        mut self,
        mut retired_callback: RetiredLoopbackCallback,
        mut retired_device: RetiredLoopbackDeviceIo,
    ) -> HardwareRetirementReport {
        let mut reclaimed_send_blocks = 0usize;
        let mut reclaimed_return_blocks = 0usize;

        let mut count_and_drop = |block: Box<HardwareAudioBlock>| {
            match block.pool {
                BlockPool::Send => reclaimed_send_blocks += 1,
                BlockPool::Return => reclaimed_return_blocks += 1,
            }
            drop(block);
        };

        while let Ok(block) = retired_callback.inner.free_send.pop() {
            count_and_drop(block);
        }
        for slot in &mut retired_callback.inner.local_free_send {
            if let Some(block) = slot.take() {
                count_and_drop(block);
            }
        }
        for slot in &mut retired_callback.inner.deferred_return {
            if let Some(block) = slot.take() {
                count_and_drop(block);
            }
        }
        while let Ok(block) = retired_device.inner.to_hardware.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_callback.inner.from_hardware.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_device.inner.free_return.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = self.retire_from_callback.pop() {
            count_and_drop(block);
        }
        while let Ok(block) = retired_callback.inner.recycle_from_control.pop() {
            count_and_drop(block);
        }

        drop(retired_callback);
        drop(retired_device);
        drop(self);

        HardwareRetirementReport {
            reclaimed_send_blocks,
            reclaimed_return_blocks,
            total_reclaimed_blocks: reclaimed_send_blocks + reclaimed_return_blocks,
        }
    }
}
