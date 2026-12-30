//! Control-prepared DAG latency plans and allocation-free transactional delays.
//!
//! Device latency is supplied by the actual prepared processors. Compensation
//! aligns shorter incoming paths; it cannot remove physical or causal latency.
//! Construction and destruction belong on control. Rendering only borrows these
//! fixed buffers, and commit/rollback copy the circular intervals actually touched.

use crate::Frame;
use std::{fmt, mem::size_of, num::NonZeroU64};

mod block_origins;
pub(crate) use block_origins::{IncomingStampSummary, OriginWindow};
mod delay;
mod plan;
mod uniform_stamps;
pub use delay::DelayPair;
pub use plan::{LatencyEdge, LatencyNode, LatencyPlan, PlannedEdge, PlannedNode};
pub(crate) use uniform_stamps::{IncomingStamps, UniformBeatFormula, UniformStampRun};
use uniform_stamps::{StampHistoryState, StampStorageMode};

pub const MAX_COMPENSATION_FRAMES: u32 = 65_536;
pub const MAX_COMPENSATION_BYTES: usize = 16 * 1024 * 1024;
// One serial node and edge per effect, in addition to the routing graph.
// Preparation reserves the actual topology, never these maxima.
pub const MAX_COMPENSATION_NODES: usize = hex_project::MAX_DEVICES + 4_096;
pub const MAX_COMPENSATION_EDGES: usize = hex_project::MAX_DEVICES + 16_384;

/// One graph's policy, including both committed and speculative storage.
/// The owner must separately charge coexistence of active/candidate/retained graphs.
#[derive(Clone, Copy, Debug)]
pub struct CompensationLimits {
    pub max_cumulative_frames: u32,
    pub max_storage_bytes: usize,
}

impl Default for CompensationLimits {
    fn default() -> Self {
        Self {
            max_cumulative_frames: MAX_COMPENSATION_FRAMES,
            max_storage_bytes: MAX_COMPENSATION_BYTES,
        }
    }
}

impl CompensationLimits {
    fn validate(self) -> Result<(), CompensationError> {
        if self.max_cumulative_frames > MAX_COMPENSATION_FRAMES
            || self.max_storage_bytes > MAX_COMPENSATION_BYTES
        {
            return Err(CompensationError::PolicyLimit);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompensationError {
    PolicyLimit,
    GraphLimit,
    DuplicateNode,
    DuplicateEdge,
    MissingNode,
    UnknownLatency,
    Cycle,
    ArithmeticOverflow,
    LatencyLimit,
    StorageLimit,
    Allocation,
    InvalidIndex,
    NonSerialInput,
    BufferLength,
    TransactionActive,
    TransactionInactive,
}

impl fmt::Display for CompensationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::PolicyLimit => "compensation policy exceeds the engine limit",
            Self::GraphLimit => "compensation graph exceeds the engine limit",
            Self::DuplicateNode => "compensation graph has a duplicate node",
            Self::DuplicateEdge => "compensation graph has a duplicate edge",
            Self::MissingNode => "compensation edge references a missing node",
            Self::UnknownLatency => "prepared processor latency is unknown",
            Self::Cycle => "compensation graph contains a cycle",
            Self::ArithmeticOverflow => "compensation arithmetic overflow",
            Self::LatencyLimit => "cumulative latency exceeds the compensation limit",
            Self::StorageLimit => "compensation storage exceeds its budget",
            Self::Allocation => "could not reserve compensation storage",
            Self::InvalidIndex => "compensation index is outside its prepared table",
            Self::NonSerialInput => {
                "a retained delay needs one undelayed input and a positive length"
            }
            Self::BufferLength => "compensation input and output lengths differ",
            Self::TransactionActive => "compensation transaction is already active",
            Self::TransactionInactive => "compensation transaction is not active",
        })
    }
}
impl std::error::Error for CompensationError {}

fn reserved<T>(count: usize) -> Result<Vec<T>, CompensationError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| CompensationError::Allocation)?;
    Ok(values)
}

fn vector_bytes<T>(values: &Vec<T>) -> Result<usize, CompensationError> {
    values
        .capacity()
        .checked_mul(size_of::<T>())
        .ok_or(CompensationError::ArithmeticOverflow)
}

fn add_bytes(a: usize, b: usize) -> Result<usize, CompensationError> {
    a.checked_add(b)
        .ok_or(CompensationError::ArithmeticOverflow)
}

fn requested_ring_bytes<T>(capacity: usize) -> Result<usize, CompensationError> {
    capacity
        .checked_mul(size_of::<T>())
        .and_then(|bytes| bytes.checked_mul(2))
        .ok_or(CompensationError::ArithmeticOverflow)
}

/// Original timeline identity carried through latency, including across loops.
/// Beat preserves exact Q32.32 quarter-note ticks; no project or runtime owner is retained.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportStamp {
    /// Arrangement frame-coordinate identity when this content entered the
    /// graph. History copies keep it with the exact original PCM and timing.
    pub authored_clock_epoch: Option<NonZeroU64>,
    /// Local source tempo; stays aligned with the same delayed content stamp.
    pub tempo_micro_bpm: Option<u32>,
    /// Exact source performance-frame identity, independent of loop position.
    pub performance_frame: u64,
    /// Actual host transport state when this source frame entered the graph.
    pub transport_is_running: bool,
    pub arrangement_frame: u64,
    pub loop_pass: u64,
    pub performance_beat_raw: u64,
    /// Loop-normalized Arrangement beat when representable in Q32.32.
    /// An unavailable beat does not invalidate the exact frame identity.
    pub arrangement_beat_raw: Option<u64>,
    /// Meter and active cycle at the same source origin as the audio.
    pub meter: Option<hex_project::Meter>,
    pub cycle_beats_raw: Option<(u64, u64)>,
}

/// O(1) transactional streak summary at the newest end of `CompensationRuntime::stamps`.
/// Enables O(1) steady-state warm-up and `OriginWindow` block queries without
/// scanning the ring buffer per device stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StampStreak {
    /// Newest consecutive running stamps in the current authored clock epoch.
    pub(crate) running_streak: u32,
    /// Newest consecutive stopped stamps in the current authored clock epoch.
    pub(crate) stopped_streak: u32,
    /// Consecutive stamps sharing `last_tempo` (clamped to ring capacity).
    pub(crate) constant_tempo_streak: u32,
    pub(crate) last_tempo: Option<u32>,
    /// Consecutive running stamps with `+1` arrangement and performance frames
    /// (clamped to ring capacity).
    pub(crate) contiguous_running_streak: u32,
    pub(crate) last_arr_frame: u64,
    pub(crate) last_perf_frame: u64,
    /// Consecutive stamps with `Some(arrangement_beat_raw)` non-decreasing
    /// (clamped to ring capacity).
    pub(crate) monotonic_arr_beat_streak: u32,
    pub(crate) last_arr_beat: u64,
}

impl StampStreak {
    #[inline]
    fn push_one(&mut self, stamp: &TransportStamp, cap: u32) {
        if stamp.transport_is_running {
            self.running_streak = self.running_streak.saturating_add(1);
            self.stopped_streak = 0;
            let contiguous = self.contiguous_running_streak > 0
                && self.last_arr_frame.checked_add(1) == Some(stamp.arrangement_frame)
                && self.last_perf_frame.checked_add(1) == Some(stamp.performance_frame);
            self.contiguous_running_streak = if contiguous {
                self.contiguous_running_streak.saturating_add(1).min(cap)
            } else {
                1_u32.min(cap)
            };
            self.last_arr_frame = stamp.arrangement_frame;
            self.last_perf_frame = stamp.performance_frame;
        } else {
            self.running_streak = 0;
            self.stopped_streak = self.stopped_streak.saturating_add(1);
            self.contiguous_running_streak = 0;
        }
        if let Some(tempo) = stamp.tempo_micro_bpm {
            self.constant_tempo_streak = if self.last_tempo == Some(tempo) {
                self.constant_tempo_streak.saturating_add(1).min(cap)
            } else {
                1_u32.min(cap)
            };
            self.last_tempo = Some(tempo);
        } else {
            self.constant_tempo_streak = 0;
            self.last_tempo = None;
        }
        if let Some(beat) = stamp.arrangement_beat_raw {
            let monotonic = self.monotonic_arr_beat_streak > 0 && beat >= self.last_arr_beat;
            self.monotonic_arr_beat_streak = if monotonic {
                self.monotonic_arr_beat_streak.saturating_add(1).min(cap)
            } else {
                1_u32.min(cap)
            };
            self.last_arr_beat = beat;
        } else {
            self.monotonic_arr_beat_streak = 0;
        }
    }

    #[inline]
    fn push_uniform_batch(
        &mut self,
        first: &TransportStamp,
        last: &TransportStamp,
        count: u32,
        summary: IncomingStampSummary,
        cap: u32,
    ) {
        if summary.transport_is_running {
            self.running_streak = self.running_streak.saturating_add(count);
            self.stopped_streak = 0;
        } else {
            self.running_streak = 0;
            self.stopped_streak = self.stopped_streak.saturating_add(count);
        }
        if summary.contiguous_running {
            let continues = self.contiguous_running_streak > 0
                && self.last_arr_frame.checked_add(1) == Some(first.arrangement_frame)
                && self.last_perf_frame.checked_add(1) == Some(first.performance_frame);
            self.contiguous_running_streak = if continues {
                self.contiguous_running_streak
                    .saturating_add(count)
                    .min(cap)
            } else {
                count.min(cap)
            };
            self.last_arr_frame = last.arrangement_frame;
            self.last_perf_frame = last.performance_frame;
        } else {
            self.contiguous_running_streak = 0;
        }
        if let Some(tempo) = summary.constant_tempo_micro_bpm {
            let continues = self.last_tempo == Some(tempo);
            self.constant_tempo_streak = if continues {
                self.constant_tempo_streak.saturating_add(count).min(cap)
            } else {
                count.min(cap)
            };
            self.last_tempo = Some(tempo);
        } else {
            self.constant_tempo_streak = 0;
            self.last_tempo = None;
        }
        if summary.monotonic_arr_beats
            && let (Some(first_beat), Some(last_beat)) =
                (first.arrangement_beat_raw, last.arrangement_beat_raw)
        {
            let continues = self.monotonic_arr_beat_streak > 0 && first_beat >= self.last_arr_beat;
            self.monotonic_arr_beat_streak = if continues {
                self.monotonic_arr_beat_streak
                    .saturating_add(count)
                    .min(cap)
            } else {
                count.min(cap)
            };
            self.last_arr_beat = last_beat;
        } else {
            self.monotonic_arr_beat_streak = 0;
        }
    }

    #[inline]
    fn push_uniform_run(&mut self, run: &UniformStampRun, cap: u32) {
        let Ok(count) = u32::try_from(run.len) else {
            return;
        };
        let first_arr = run.start_frame;
        let last_arr = run.start_frame + (run.len - 1) as u64;
        let first_perf = run.start_perf_frame;
        let last_perf = run.start_perf_frame + (run.len - 1) as u64;
        if run.transport_is_running {
            self.running_streak = self.running_streak.saturating_add(count);
            self.stopped_streak = 0;
            let continues = self.contiguous_running_streak > 0
                && self.last_arr_frame.checked_add(1) == Some(first_arr)
                && self.last_perf_frame.checked_add(1) == Some(first_perf);
            self.contiguous_running_streak = if continues {
                self.contiguous_running_streak
                    .saturating_add(count)
                    .min(cap)
            } else {
                count.min(cap)
            };
            self.last_arr_frame = last_arr;
            self.last_perf_frame = last_perf;
        } else {
            self.running_streak = 0;
            self.stopped_streak = self.stopped_streak.saturating_add(count);
            self.contiguous_running_streak = 0;
        }
        let continues_tempo = self.last_tempo == Some(run.tempo_micro_bpm);
        self.constant_tempo_streak = if continues_tempo {
            self.constant_tempo_streak.saturating_add(count).min(cap)
        } else {
            count.min(cap)
        };
        self.last_tempo = Some(run.tempo_micro_bpm);

        let first_beat = run.beats.beat_raw_at(0);
        let last_beat = run.beats.beat_raw_at(run.len - 1);
        let continues_beat = self.monotonic_arr_beat_streak > 0 && first_beat >= self.last_arr_beat;
        self.monotonic_arr_beat_streak = if continues_beat {
            self.monotonic_arr_beat_streak
                .saturating_add(count)
                .min(cap)
        } else {
            count.min(cap)
        };
        self.last_arr_beat = last_beat;
    }
}

/// One fixed prepared graph. Every edge uses the plan's stable-key sorted index.
/// A single transport history is sufficient because every branch shares the same
/// source clock. Append a stamp before rendering that frame, then query input or
/// output origins. `None` explicitly represents history before the current epoch.
#[derive(Debug)]
pub struct CompensationRuntime {
    plan: LatencyPlan,
    edges: Vec<DelayPair>,
    stamps: delay::RingPair<Option<TransportStamp>>,
    storage_bytes: usize,
    /// Transactional newest-end stamp streaks: `(committed, speculative)`.
    stamp_streak: (StampStreak, StampStreak),
    /// Transactional uniform-run stamp history overlay: `(committed, speculative)`.
    stamp_history: (StampHistoryState, StampHistoryState),
    transaction_active: bool,
    direct_commit: bool,
}

impl CompensationRuntime {
    /// Enable or disable direct-commit mode on all compensation delay edges
    /// and transport stamp history for non-rolling-back offline export renders.
    /// Disabling while no transaction is active resynchronizes shadow banks
    /// from `scratch` so transactional rollback remains exact.
    pub fn set_direct_commit(&mut self, enabled: bool) {
        if self.direct_commit && !enabled && !self.transaction_active {
            self.stamps.sync_committed_from_scratch();
        }
        self.direct_commit = enabled;
        for edge in &mut self.edges {
            edge.set_direct_commit(enabled);
        }
    }

    pub(crate) fn visit_owned_candidate_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        use crate::audio_storage::{Location, Owner};
        let Self {
            plan,
            edges,
            stamps,
            storage_bytes: _,
            stamp_streak: _,
            stamp_history: _,
            transaction_active,
            direct_commit: _,
        } = self;
        if *transaction_active {
            return Err(crate::AudioStorageError::SourceMismatch);
        }
        let count = || -> Result<usize, CompensationError> {
            let mut bytes = add_bytes(plan.storage_bytes()?, vector_bytes(edges)?)?;
            bytes = add_bytes(bytes, stamps.storage_bytes()?)?;
            for edge in edges {
                bytes = add_bytes(bytes, edge.owned_data_bytes()?)?;
            }
            Ok(bytes)
        };
        let bytes = count().map_err(|_| crate::AudioStorageError::Overflow)?;
        // All DATA belongs to this private constructor: immutable plan Vecs,
        // edge rows, each concrete ring pair and the one transport stamp pair.
        // No owning handle or borrowed device/provider is present.
        ledger.bytes(
            Owner::exclusive(self),
            Location("compensation-owned-data", 0),
            bytes,
        )
    }
    /// Fallible control-only construction. Budgets charge actual Vec capacities,
    /// including the edge table and immutable plan, rather than requested lengths.
    pub fn new(plan: LatencyPlan, limits: CompensationLimits) -> Result<Self, CompensationError> {
        limits.validate()?;
        if plan.max_latency_frames() > limits.max_cumulative_frames {
            return Err(CompensationError::LatencyLimit);
        }
        let mut edges = reserved(plan.edges().len())?;
        let mut storage_bytes = add_bytes(plan.storage_bytes()?, vector_bytes(&edges)?)?;
        let stamp_capacity = usize::try_from(plan.max_latency_frames())
            .map_err(|_| CompensationError::ArithmeticOverflow)?
            .checked_add(1)
            .ok_or(CompensationError::ArithmeticOverflow)?;
        let mut requested_bytes = add_bytes(
            storage_bytes,
            requested_ring_bytes::<Option<TransportStamp>>(stamp_capacity)?,
        )?;
        for edge in plan.edges() {
            requested_bytes = add_bytes(
                requested_bytes,
                requested_ring_bytes::<Frame>(edge.delay_frames as usize)?,
            )?;
        }
        if requested_bytes > limits.max_storage_bytes {
            return Err(CompensationError::StorageLimit);
        }
        let stamps = delay::RingPair::new(stamp_capacity)?;
        storage_bytes = add_bytes(storage_bytes, stamps.storage_bytes()?)?;
        if storage_bytes > limits.max_storage_bytes {
            return Err(CompensationError::StorageLimit);
        }
        for edge in plan.edges() {
            let pair = DelayPair::new(
                edge.delay_frames,
                CompensationLimits {
                    max_storage_bytes: limits.max_storage_bytes - storage_bytes,
                    ..limits
                },
            )?;
            storage_bytes = add_bytes(storage_bytes, pair.storage_bytes())?;
            if storage_bytes > limits.max_storage_bytes {
                return Err(CompensationError::StorageLimit);
            }
            edges.push(pair);
        }
        Ok(Self {
            plan,
            edges,
            stamps,
            storage_bytes,
            stamp_streak: (StampStreak::default(), StampStreak::default()),
            stamp_history: (StampHistoryState::default(), StampHistoryState::default()),
            transaction_active: false,
            direct_commit: false,
        })
    }

    pub fn plan(&self) -> &LatencyPlan {
        &self.plan
    }

    pub const fn storage_bytes(&self) -> usize {
        self.storage_bytes
    }

    pub const fn transaction_active(&self) -> bool {
        self.transaction_active
    }

    pub(crate) const fn stamp_streak(&self) -> &StampStreak {
        if self.transaction_active {
            &self.stamp_streak.1
        } else {
            &self.stamp_streak.0
        }
    }

    #[inline]
    const fn history_state(&self) -> &StampHistoryState {
        if self.transaction_active {
            &self.stamp_history.1
        } else {
            &self.stamp_history.0
        }
    }

    /// A hosted effect selects one automation program per segment. Keep
    /// delayed origins, but force clock subruns until the old epoch drains.
    pub(crate) fn begin_authored_clock_epoch(&mut self) {
        for streak in [&mut self.stamp_streak.0, &mut self.stamp_streak.1] {
            streak.running_streak = 0;
            streak.stopped_streak = 0;
        }
    }

    pub(crate) const fn running_stamp_streak(&self) -> u32 {
        self.stamp_streak().running_streak
    }

    pub(crate) const fn stopped_stamp_streak(&self) -> u32 {
        self.stamp_streak().stopped_streak
    }

    pub fn begin_transaction(&mut self) -> Result<(), CompensationError> {
        if self.transaction_active {
            return Err(CompensationError::TransactionActive);
        }
        for edge in &mut self.edges {
            edge.begin_transaction()?;
        }
        self.stamps.begin();
        self.stamp_streak.1 = self.stamp_streak.0;
        self.stamp_history.1 = self.stamp_history.0;
        self.transaction_active = true;
        Ok(())
    }

    /// Replace the entire history of one closed delay at a live cut. The
    /// slices follow playback order across the retiring dry ring's wrap.
    /// Other edges and the transport stamp history stay untouched.
    pub fn prime_edge_history(
        &mut self,
        edge_index: usize,
        first: &[Frame],
        last: &[Frame],
    ) -> Result<(), CompensationError> {
        if self.transaction_active {
            return Err(CompensationError::TransactionActive);
        }
        let edge = self
            .edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?;
        let frames = edge.delay_frames() as usize;
        if frames == 0 || first.len().checked_add(last.len()) != Some(frames) {
            return Err(CompensationError::BufferLength);
        }
        edge.begin_transaction()?;
        // Use the ordinary write path so silence, signed zero, direct commit
        // and rollback bookkeeping all agree with a normally filled ring.
        let mut scratch = [[0.0; 2]; 128];
        for chunk in first.chunks(128).chain(last.chunks(128)) {
            edge.process(chunk, &mut scratch[..chunk.len()])?;
        }
        edge.commit_transaction()
    }

    pub fn process_edge(
        &mut self,
        edge_index: usize,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        self.edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?
            .process(input, output)
    }

    pub fn process_edge_in_place(
        &mut self,
        edge_index: usize,
        frames: &mut [Frame],
    ) -> Result<(), CompensationError> {
        self.edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?
            .process_in_place(frames)
    }

    pub(crate) fn process_edge_add(
        &mut self,
        edge_index: usize,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        self.edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?
            .process_add(input, output)
    }

    pub(crate) fn process_edge_scaled_add(
        &mut self,
        edge_index: usize,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        self.edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?
            .process_scaled_add(input, gain, output)
    }

    pub(crate) fn process_edge_scaled_write(
        &mut self,
        edge_index: usize,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        self.edges
            .get_mut(edge_index)
            .ok_or(CompensationError::InvalidIndex)?
            .process_scaled_write(input, gain, output)
    }

    /// Silence is ordinary input and still advances pending ring samples.
    pub fn process_edge_silence(
        &mut self,
        edge_index: usize,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        output.fill([0.0; 2]);
        self.process_edge_in_place(edge_index, output)
    }
}

mod runtime_ops;

#[cfg(test)]
mod tests;
