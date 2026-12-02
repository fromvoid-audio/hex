//! Thread-free topological wave execution contract for independent native DSP chains.
//!
//! `hex-engine` owns graph wave partitioning and the `WaveExecutor` interface without
//! spawning OS threads or depending on audio I/O backends. `hex-audio` supplies the
//! bounded lock-free worker pool implementation (`AudioWorkerPool`), while
//! `SerialWaveExecutor` provides deterministic inline fallback and test verification.
//!
//! All task slots and audio buffers are preallocated once on control by the executor
//! implementation so callback rendering incurs zero heap allocations and never drops
//! processor chains on the audio thread.

mod clock;
mod serial;
mod slot;
mod uniform_clock;

#[cfg(test)]
mod tests;

use crate::Frame;
pub use clock::{WaveClockWindow, WaveDelayWindow, WaveStageClock, WaveStamp};
pub use hex_lattice::NativeRuntimeChain;
pub use hex_lattice_contract::DeviceContractError;
pub use serial::SerialWaveExecutor;
pub use slot::{WaveStageArrival, WaveTaskSlot};
pub use uniform_clock::WaveUniformClock;

/// Maximum stereo frame count processed in a single wave dispatch on the real-time path.
pub const WAVE_MAX_FRAMES: usize = 256;

/// Wide block width (in frames) supported by offline parallel wave executors
/// (such as `hex-export::OfflineWaveExecutor`) to amortize cross-core barriers,
/// PDC delay-line transactions, and per-block device setup over longer runs.
pub const OFFLINE_WIDE_WAVE_FRAMES: usize = 1024;

/// Maximum inline low-delay compensation lookback frames carried by a wave clock snapshot.
pub const WAVE_CLOCK_HISTORY_FRAMES: usize = 256;

/// Maximum distinct high-delay (`> WAVE_CLOCK_HISTORY_FRAMES`) history windows
/// carried per wave. Each window covers up to `WAVE_MAX_FRAMES` consecutive
/// history stamps at arbitrary PDC arrival delays (up to `MAX_COMPENSATION_FRAMES`),
/// allowing VST3 bridges (512+ frames), linear-phase EQs, and lookahead limiters
/// to run in parallel waves without copying the entire compensation ring.
pub const WAVE_CLOCK_HIGH_DELAY_WINDOWS: usize = 64;

/// Maximum independent chain tasks admitted in one topological wave.
pub const MAX_WAVE_TASKS: usize = 128;

/// Maximum per-stage arrival records carried by one wave task.
pub const MAX_WAVE_STAGES: usize = 32;

/// Minimum independent tasks required before fanning out across worker threads.
/// Smaller waves execute inline on the calling thread to avoid wakeup overhead.
pub const PARALLEL_WAVE_MIN_TASKS: usize = 4;

/// Bounded lock-free wave execution contract implemented by `hex-audio::AudioWorkerPool`
/// (and `SerialWaveExecutor` for deterministic single-threaded execution).
pub trait WaveExecutor {
    /// Number of background worker threads available (`0` executes inline).
    fn worker_count(&self) -> usize;

    /// Minimum independent tasks required before fanning out a wave across
    /// worker threads. Real-time executors default to `PARALLEL_WAVE_MIN_TASKS`
    /// (`4`); hot-spinning offline executors may override this down to `2`.
    fn min_parallel_tasks(&self) -> usize {
        PARALLEL_WAVE_MIN_TASKS
    }

    /// Borrow the preallocated mutable clock snapshot before staging tasks.
    /// Returns `None` if the executor is unavailable (caller runs serially).
    fn prepare_clock(&mut self) -> Option<&mut WaveClockWindow>;

    /// Stage one independent native chain task into a preallocated slot.
    /// Returns `Err(chain)` without dropping `chain` if capacity or bounds are exceeded.
    #[allow(clippy::too_many_arguments)]
    fn push_task(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        audio: &[Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
    ) -> Result<usize, NativeRuntimeChain>;

    /// Stage one independent native chain task by rendering its input audio
    /// directly into the preallocated slot buffer via `fill`, avoiding an
    /// intermediate scratch-to-slot copy when supported by the executor.
    ///
    /// Returning `false` from `fill` aborts staging and returns `Err(chain)`
    /// without consuming a slot. Executors that do not override this method
    /// fall back cleanly to `fallback` + `push_task`.
    #[allow(clippy::too_many_arguments)]
    fn stage_task_in_place(
        &mut self,
        owner_index: usize,
        chain: NativeRuntimeChain,
        fallback: &mut [Frame],
        frame_offset: usize,
        stage_start: usize,
        stage_end: usize,
        compensated: bool,
        stage_arrivals: &[WaveStageArrival],
        fill: &mut dyn FnMut(&mut [Frame]) -> bool,
    ) -> Result<usize, NativeRuntimeChain> {
        if !fill(fallback) {
            return Err(chain);
        }
        self.push_task(
            owner_index,
            chain,
            fallback,
            frame_offset,
            stage_start,
            stage_end,
            compensated,
            stage_arrivals,
        )
    }

    /// Execute all staged tasks (fanning out across workers when eligible) and wait
    /// for every task to complete before returning.
    fn execute_staged(&mut self);

    /// Reclaim the `slot`-th completed task's chain, processed audio, and optional error.
    fn reclaim_task(
        &mut self,
        slot: usize,
        audio_out: &mut [Frame],
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>);

    /// Reclaim the `slot`-th completed task while consuming its processed
    /// frames directly inside the executor's slot buffer via `consume`,
    /// avoiding an intermediate copy when supported by the executor.
    ///
    /// Executors that do not override this method fall back cleanly to
    /// `reclaim_task` into `fallback` followed by `consume(fallback)`.
    fn reclaim_task_in_place(
        &mut self,
        slot: usize,
        fallback: &mut [Frame],
        consume: &mut dyn FnMut(&mut [Frame]),
    ) -> (usize, NativeRuntimeChain, Option<DeviceContractError>) {
        let (owner, chain, err) = self.reclaim_task(slot, fallback);
        if err.is_none() && !fallback.is_empty() {
            consume(fallback);
        }
        (owner, chain, err)
    }

    /// Reset staged counters after all slots have been reclaimed.
    fn finish_wave(&mut self);

    /// Number of preallocated task slots available in a single wave.
    /// Returns `0` by default for executors that do not advertise multi-stage
    /// cross-block pipelining capacity.
    fn slot_capacity(&self) -> usize {
        0
    }

    /// Maximum frames accepted per staged task slot. Real-time executors
    /// default to `WAVE_MAX_FRAMES` (`256`); offline export executors may
    /// allocate wider slot buffers (e.g. `OFFLINE_WIDE_WAVE_FRAMES`) to
    /// amortize cross-core barriers across longer uniform blocks.
    fn max_wave_frames(&self) -> usize {
        WAVE_MAX_FRAMES
    }
}
