//! Preallocated wave task slot and per-stage arrival delay metadata.

use super::{
    DeviceContractError, MAX_WAVE_STAGES, NativeRuntimeChain, WAVE_MAX_FRAMES, WaveClockWindow,
    WaveStageClock, WaveUniformClock, uniform_clock::WaveUniformStageClock,
};
use crate::Frame;

/// Per-stage arrival delays for compensated wave tasks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaveStageArrival {
    pub input_delay: u32,
    pub output_delay: u32,
}

/// Borrowed descriptor specifying how to populate a preallocated [`WaveTaskSlot`].
pub struct WaveSlotSpec<'a> {
    pub owner_index: usize,
    pub chain: NativeRuntimeChain,
    pub frame_offset: usize,
    pub stage_start: usize,
    pub stage_end: usize,
    pub compensated: bool,
    pub stage_arrivals: &'a [WaveStageArrival],
}

/// Preallocated wave task slot owning a stereo audio scratch buffer and a temporarily
/// moved `NativeRuntimeChain`. Moves safely across threads without heap allocation.
pub struct WaveTaskSlot {
    pub owner_index: usize,
    pub chain: NativeRuntimeChain,
    pub buffer: Box<[Frame]>,
    pub frames: usize,
    pub frame_offset: usize,
    pub stage_start: usize,
    pub stage_end: usize,
    pub compensated: bool,
    pub stage_arrivals: [WaveStageArrival; MAX_WAVE_STAGES],
    pub error: Option<DeviceContractError>,
}

impl WaveTaskSlot {
    /// Allocate an idle task slot on the control thread sized for `WAVE_MAX_FRAMES`.
    pub fn new_idle() -> Self {
        Self::new_idle_with_frames(WAVE_MAX_FRAMES)
    }

    /// Allocate an idle task slot on the control thread sized for `max_frames`.
    pub fn new_idle_with_frames(max_frames: usize) -> Self {
        Self {
            owner_index: 0,
            chain: NativeRuntimeChain::empty(),
            buffer: vec![[0.0; 2]; max_frames.max(1)].into_boxed_slice(),
            frames: 0,
            frame_offset: 0,
            stage_start: 0,
            stage_end: 0,
            compensated: false,
            stage_arrivals: [WaveStageArrival::default(); MAX_WAVE_STAGES],
            error: None,
        }
    }

    /// Populate this preallocated slot with a task without allocating.
    pub fn load(&mut self, audio: &[Frame], spec: WaveSlotSpec<'_>) {
        self.buffer[..audio.len()].copy_from_slice(audio);
        self.load_in_place(audio.len(), spec);
    }

    /// Populate this preallocated slot's metadata after the caller has already
    /// written `frames` stereo samples directly into `self.buffer[..frames]`.
    pub fn load_in_place(&mut self, frames: usize, spec: WaveSlotSpec<'_>) {
        self.owner_index = spec.owner_index;
        self.chain = spec.chain;
        self.chain
            .exclude_wave_work(spec.stage_start..spec.stage_end);
        self.frames = frames;
        self.frame_offset = spec.frame_offset;
        self.stage_start = spec.stage_start;
        self.stage_end = spec.stage_end;
        self.compensated = spec.compensated;
        if spec.compensated {
            let count = spec.stage_arrivals.len().min(MAX_WAVE_STAGES);
            self.stage_arrivals[..count].copy_from_slice(&spec.stage_arrivals[..count]);
        }
        self.error = None;
    }

    /// Execute this task's native processor stages against a compact uniform clock.
    pub fn run_uniform(&mut self, clock: &WaveUniformClock) {
        if self.stage_start >= self.stage_end || self.frames == 0 {
            return;
        }
        let frames = &mut self.buffer[..self.frames];
        let mut ignore_observer = |_, _, _, _, _, _: &[Frame]| {};
        if !self.compensated {
            let stage_clock = WaveUniformStageClock {
                uniform: clock,
                delay: 0,
            };
            let result = self.chain.process_range_tapped_with_context(
                self.stage_start..self.stage_end,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&stage_clock),
                    Some(&stage_clock),
                )
                .with_foreign(&mut hex_lattice::foreign::RefuseForeign),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
            }
            return;
        }
        for (offset, stage) in (self.stage_start..self.stage_end).enumerate() {
            let arrival = self.stage_arrivals[offset];
            let mut process = |uniform: &WaveUniformClock, start: usize, audio: &mut [Frame]| {
                let input_clock = WaveUniformStageClock {
                    uniform,
                    delay: arrival.input_delay,
                };
                let output_clock = WaveUniformStageClock {
                    uniform,
                    delay: arrival.output_delay,
                };
                self.chain.process_range_tapped_with_context(
                    stage..stage + 1,
                    audio,
                    hex_lattice::StageProcessContext::new(
                        self.frame_offset
                            .checked_add(start)
                            .ok_or(DeviceContractError::InvalidDescriptor)?,
                        Some(&input_clock),
                        Some(&output_clock),
                    )
                    .with_foreign(&mut hex_lattice::foreign::RefuseForeign),
                    &mut ignore_observer,
                )
            };
            if clock.uniform_history.is_none() && arrival.output_delay != 0 {
                // Match inline pre-roll: process even missing origins to advance DSP,
                // then silence unavailable output before the next stage consumes it.
                let mut start = 0;
                for boundary in [
                    arrival.input_delay as usize,
                    arrival.output_delay as usize,
                    frames.len(),
                ] {
                    let end = boundary.min(frames.len());
                    if start >= end {
                        continue;
                    }
                    let sub = clock.startup_window(start);
                    if let Err(err) = process(&sub, start, &mut frames[start..end]) {
                        self.error = Some(err);
                        return;
                    }
                    if start < arrival.output_delay as usize {
                        frames[start..end].fill([0.0; 2]);
                    }
                    start = end;
                }
            } else if let Err(err) = process(clock, 0, frames) {
                self.error = Some(err);
                return;
            }
        }
    }

    /// Execute this task's native processor stages against the shared wave clock.
    pub fn run(&mut self, clock: &WaveClockWindow) {
        if let Some(uniform) = clock.uniform_clock() {
            self.run_uniform(&uniform);
            return;
        }
        if self.stage_start >= self.stage_end || self.frames == 0 {
            return;
        }
        let frames = &mut self.buffer[..self.frames];
        let external = clock.external_automation();
        let mut ignore_observer = |_, _, _, _, _, _: &[Frame]| {};
        if !self.compensated {
            let stage_clock = WaveStageClock {
                window: clock,
                delay: 0,
            };
            let result = self.chain.process_range_tapped_with_context(
                self.stage_start..self.stage_end,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&stage_clock),
                    Some(&stage_clock),
                )
                .with_foreign(&mut hex_lattice::foreign::RefuseForeign)
                .with_external(external),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
            }
            return;
        }
        for (offset, stage) in (self.stage_start..self.stage_end).enumerate() {
            let arrival = self.stage_arrivals[offset];
            let input_clock = WaveStageClock {
                window: clock,
                delay: arrival.input_delay,
            };
            let output_clock = WaveStageClock {
                window: clock,
                delay: arrival.output_delay,
            };
            let result = self.chain.process_range_tapped_with_context(
                stage..stage + 1,
                frames,
                hex_lattice::StageProcessContext::new(
                    self.frame_offset,
                    Some(&input_clock),
                    Some(&output_clock),
                )
                .with_foreign(&mut hex_lattice::foreign::RefuseForeign)
                .with_external(external),
                &mut ignore_observer,
            );
            if let Err(err) = result {
                self.error = Some(err);
                return;
            }
        }
    }

    /// Reclaim the moved chain and copy processed frames into `audio_out`.
    pub fn take_result(
        &mut self,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let count = self.frames.min(audio_out.len());
        audio_out[..count].copy_from_slice(&self.buffer[..count]);
        let chain = std::mem::replace(&mut self.chain, NativeRuntimeChain::empty());
        let error = self.error.take();
        self.frames = 0;
        self.stage_start = 0;
        self.stage_end = 0;
        (self.owner_index, chain, error)
    }

    /// Reclaim the moved chain while letting `consume` process completed frames
    /// directly inside `self.buffer[..count]`, avoiding an intermediate copy.
    /// When the task recorded an error, `consume` is skipped.
    pub fn take_result_in_place(
        &mut self,
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let count = self.frames;
        let chain = std::mem::replace(&mut self.chain, NativeRuntimeChain::empty());
        let error = self.error.take();
        if error.is_none() && count > 0 {
            consume(&mut self.buffer[..count]);
        }
        self.frames = 0;
        self.stage_start = 0;
        self.stage_end = 0;
        (self.owner_index, chain, error)
    }
}
