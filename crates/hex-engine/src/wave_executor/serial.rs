//! Deterministic single-threaded `WaveExecutor` implementation.

use super::{
    DeviceContractError, MAX_WAVE_STAGES, MAX_WAVE_TASKS, NativeRuntimeChain, WAVE_MAX_FRAMES,
    WaveClockWindow, WaveExecutor, WaveTaskSlot,
};
use crate::Frame;

/// Deterministic single-threaded `WaveExecutor` used for testing and serial fallback.
pub struct SerialWaveExecutor {
    clock: Box<WaveClockWindow>,
    slots: Vec<WaveTaskSlot>,
    max_frames: usize,
    staged: usize,
}

impl SerialWaveExecutor {
    /// Allocate a serial wave executor on control with `capacity` (`<= MAX_WAVE_TASKS`) slots.
    pub fn new(capacity: usize) -> Self {
        Self::with_max_frames(capacity, WAVE_MAX_FRAMES)
    }

    /// Allocate a serial wave executor with `capacity` slots sized for up to `max_frames` each.
    pub fn with_max_frames(capacity: usize, max_frames: usize) -> Self {
        let cap = capacity.min(MAX_WAVE_TASKS);
        let max_frames = max_frames.max(WAVE_MAX_FRAMES);
        let mut slots = Vec::with_capacity(cap);
        for _ in 0..cap {
            slots.push(WaveTaskSlot::new_idle_with_frames(max_frames));
        }
        Self {
            clock: WaveClockWindow::boxed_default(),
            slots,
            max_frames,
            staged: 0,
        }
    }
}

impl Default for SerialWaveExecutor {
    fn default() -> Self {
        Self::new(MAX_WAVE_TASKS)
    }
}

impl WaveExecutor for SerialWaveExecutor {
    fn worker_count(&self) -> usize {
        0
    }

    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow> {
        if self.staged != 0 {
            return None;
        }
        Some(&mut self.clock)
    }

    fn push_task(
        &mut self,
        audio: &[Frame],
        spec: super::WaveSlotSpec<'_>,
    ) -> Result<usize, NativeRuntimeChain> {
        if self.staged >= self.slots.len()
            || audio.len() > self.max_frames
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot = self.staged;
        self.slots[slot].load(audio, spec);
        self.staged += 1;
        Ok(slot)
    }

    fn stage_task_in_place(
        &mut self,
        fallback: &mut [Frame],
        spec: super::WaveSlotSpec<'_>,
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        let frames = fallback.len();
        if self.staged >= self.slots.len()
            || frames > self.max_frames
            || spec.stage_end.saturating_sub(spec.stage_start) > MAX_WAVE_STAGES
            || (spec.compensated
                && spec.stage_arrivals.len() < spec.stage_end.saturating_sub(spec.stage_start))
        {
            return Err(spec.chain);
        }
        let slot = self.staged;
        if !fill(&mut self.slots[slot].buffer[..frames]) {
            return Err(spec.chain);
        }
        self.slots[slot].load_in_place(frames, spec);
        self.staged += 1;
        Ok(slot)
    }

    fn execute_staged(&mut self) {
        let clock = &*self.clock;
        for slot in &mut self.slots[..self.staged] {
            slot.run(clock);
        }
    }

    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.slots[slot].take_result(audio_out)
    }

    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        _fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        self.slots[slot].take_result_in_place(consume)
    }

    fn finish_wave(&mut self) {
        self.staged = 0;
    }

    fn slot_capacity(&self) -> usize {
        self.slots.len()
    }

    fn max_wave_frames(&self) -> usize {
        self.max_frames
    }
}
