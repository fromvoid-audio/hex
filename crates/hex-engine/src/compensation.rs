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
pub const MAX_COMPENSATION_NODES: usize = 4096;
pub const MAX_COMPENSATION_EDGES: usize = 16_384;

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
    /// Consecutive `transport_is_running` stamps at the newest end.
    pub(crate) running_streak: u32,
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
        } else {
            self.running_streak = 0;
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
        let first_frame = run.start_frame;
        let last_frame = run.start_frame + (run.len - 1) as u64;
        if run.transport_is_running {
            self.running_streak = self.running_streak.saturating_add(count);
            let continues = self.contiguous_running_streak > 0
                && self.last_arr_frame.checked_add(1) == Some(first_frame)
                && self.last_perf_frame.checked_add(1) == Some(first_frame);
            self.contiguous_running_streak = if continues {
                self.contiguous_running_streak
                    .saturating_add(count)
                    .min(cap)
            } else {
                count.min(cap)
            };
            self.last_arr_frame = last_frame;
            self.last_perf_frame = last_frame;
        } else {
            self.running_streak = 0;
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

    pub(crate) const fn running_stamp_streak(&self) -> u32 {
        self.stamp_streak().running_streak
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

    #[inline]
    fn demote_if_pure_uniform(&mut self) {
        if let StampStorageMode::PureUniform(cur) = self.stamp_history.1.mode {
            self.stamp_history.1.mode = StampStorageMode::RingWithBg(cur);
            self.stamps.reset_cursor_for_demotion();
        }
    }

    pub fn push_transport_stamp(&mut self, stamp: TransportStamp) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        let cap = self.stamps.capacity().min(u32::MAX as usize) as u32;
        self.stamp_streak.1.push_one(&stamp, cap);
        self.demote_if_pure_uniform();
        self.stamp_history.1.tail_run = None;
        self.stamps.push(Some(stamp));
        if self.stamps.valid_len() == self.stamps.capacity() {
            self.stamp_history.1.mode = StampStorageMode::Ring;
        }
        Ok(())
    }

    /// Push a slice of populated transport stamps in order, writing only the
    /// surviving ring tail when `stamps.len() > capacity` and updating streaks
    /// in O(1) when `summary` certifies uniform block properties.
    pub(crate) fn push_transport_stamps_batch(
        &mut self,
        stamps: &[Option<TransportStamp>],
        summary: Option<IncomingStampSummary>,
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if stamps.is_empty() {
            return Ok(());
        }
        let cap = self.stamps.capacity().min(u32::MAX as usize) as u32;
        if let Some(summary) = summary
            && let (Some(Some(first)), Some(Some(last))) = (stamps.first(), stamps.last())
            && let Ok(count) = u32::try_from(stamps.len())
        {
            self.stamp_streak
                .1
                .push_uniform_batch(first, last, count, summary, cap);
        } else {
            for slot in stamps {
                let stamp = slot.as_ref().ok_or(CompensationError::BufferLength)?;
                self.stamp_streak.1.push_one(stamp, cap);
            }
        }
        self.demote_if_pure_uniform();
        self.stamp_history.1.tail_run = None;
        self.stamps.push_slice(stamps);
        if self.stamps.valid_len() == self.stamps.capacity() {
            self.stamp_history.1.mode = StampStorageMode::Ring;
        }
        Ok(())
    }

    /// Push a compact uniform stamp run without materializing or copying into
    /// the backing `RingPair` once the full compensation horizon is uniform.
    pub(crate) fn push_uniform_transport_stamps(
        &mut self,
        run: UniformStampRun,
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if run.len == 0 {
            return Ok(());
        }
        let cap = self.stamps.capacity();
        let cap_u32 = cap.min(u32::MAX as usize) as u32;
        self.stamp_streak.1.push_uniform_run(&run, cap_u32);
        if cap == 0 {
            return Ok(());
        }
        if run.len >= cap {
            let full = run.tail(cap);
            self.stamp_history.1.mode = StampStorageMode::PureUniform(full);
            self.stamp_history.1.tail_run = Some(full);
            return Ok(());
        }
        match self.stamp_history.1.mode {
            StampStorageMode::PureUniform(mut cur) => {
                if cur.try_extend(&run, cap) {
                    self.stamp_history.1.mode = StampStorageMode::PureUniform(cur);
                    self.stamp_history.1.tail_run = Some(cur);
                    return Ok(());
                }
                self.stamp_history.1.mode = StampStorageMode::RingWithBg(cur);
                self.stamp_history.1.tail_run = Some(run);
                self.stamps.reset_cursor_for_demotion();
                for i in 0..run.len {
                    self.stamps.push(run.stamp(i));
                }
                if self.stamps.valid_len() == cap {
                    self.stamp_history.1.mode = StampStorageMode::Ring;
                }
            }
            StampStorageMode::Ring | StampStorageMode::RingWithBg(_) => {
                let updated_tail = match self.stamp_history.1.tail_run {
                    Some(mut prev) => {
                        if prev.try_extend(&run, cap) {
                            prev
                        } else {
                            run.tail(cap)
                        }
                    }
                    None => run.tail(cap),
                };
                self.stamp_history.1.tail_run = Some(updated_tail);
                if updated_tail.len == cap {
                    self.stamp_history.1.mode = StampStorageMode::PureUniform(updated_tail);
                    return Ok(());
                }
                for i in 0..run.len {
                    self.stamps.push(run.stamp(i));
                }
                if self.stamps.valid_len() == cap {
                    self.stamp_history.1.mode = StampStorageMode::Ring;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn push_incoming_stamps(
        &mut self,
        incoming: IncomingStamps<'_>,
        summary: Option<IncomingStampSummary>,
    ) -> Result<(), CompensationError> {
        match incoming {
            IncomingStamps::Uniform(run) => self.push_uniform_transport_stamps(run),
            IncomingStamps::Slice(slice) => self.push_transport_stamps_batch(slice, summary),
        }
    }

    #[inline]
    fn query_delay<R>(
        &self,
        delay_frames: u32,
        from_run: impl FnOnce(&UniformStampRun, usize) -> Option<R>,
        from_stamp: impl FnOnce(&TransportStamp) -> Option<R>,
    ) -> Option<R> {
        let delay = delay_frames as usize;
        match self.history_state().mode {
            StampStorageMode::PureUniform(ref run) => from_run(run, delay),
            StampStorageMode::Ring => self
                .stamps
                .at_delay_ref(delay)?
                .as_ref()
                .and_then(from_stamp),
            StampStorageMode::RingWithBg(ref bg) => {
                let ring_valid = self.stamps.valid_len();
                if delay < ring_valid {
                    self.stamps
                        .at_delay_ref(delay)?
                        .as_ref()
                        .and_then(from_stamp)
                } else if delay < self.stamps.capacity() {
                    from_run(bg, delay - ring_valid)
                } else {
                    None
                }
            }
        }
    }

    #[inline]
    pub(crate) fn pure_uniform_history(&self) -> Option<UniformStampRun> {
        match self.history_state().mode {
            StampStorageMode::PureUniform(run) => Some(run),
            _ => None,
        }
    }

    pub fn stamp_at_delay(&self, delay_frames: u32) -> Option<TransportStamp> {
        self.query_delay(
            delay_frames,
            |run, d| run.stamp_at_delay(d),
            |stamp| Some(*stamp),
        )
    }

    #[inline]
    pub(crate) fn meter_at_delay(&self, delay_frames: u32) -> Option<(u8, u8)> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some((run.meter.numerator(), run.meter.denominator())),
            |stamp| {
                let meter = stamp.meter?;
                Some((meter.numerator(), meter.denominator()))
            },
        )
    }

    #[inline]
    pub(crate) fn cycle_beats_raw_at_delay(&self, delay_frames: u32) -> Option<(u64, u64)> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.cycle_beats_raw).flatten(),
            |stamp| stamp.cycle_beats_raw,
        )
    }

    #[inline]
    pub(crate) fn performance_beat_raw_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.beat_raw_at_delay(d),
            |stamp| Some(stamp.performance_beat_raw),
        )
    }

    #[inline]
    pub(crate) fn arrangement_beat_raw_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.beat_raw_at_delay(d),
            |stamp| stamp.arrangement_beat_raw,
        )
    }

    #[inline]
    pub(crate) fn tempo_micro_bpm_at_delay(&self, delay_frames: u32) -> Option<u32> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.tempo_micro_bpm),
            |stamp| stamp.tempo_micro_bpm,
        )
    }

    #[inline]
    pub(crate) fn arrangement_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.frame_at_delay(d),
            |stamp| Some(stamp.arrangement_frame),
        )
    }

    #[inline]
    pub(crate) fn authored_clock_epoch_at_delay(&self, delay_frames: u32) -> Option<NonZeroU64> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.authored_clock_epoch).flatten(),
            |stamp| stamp.authored_clock_epoch,
        )
    }

    #[inline]
    pub(crate) fn running_arrangement_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some(stamp.arrangement_frame)
            },
        )
    }

    #[inline]
    pub(crate) fn running_performance_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some(stamp.performance_frame)
            },
        )
    }

    #[inline]
    pub(crate) fn loop_pass_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.loop_pass),
            |stamp| Some(stamp.loop_pass),
        )
    }

    #[inline]
    pub(crate) fn transport_is_running_at_delay(&self, delay_frames: u32) -> Option<bool> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.transport_is_running),
            |stamp| Some(stamp.transport_is_running),
        )
    }

    #[inline]
    pub(crate) fn running_frames_at_delay(&self, delay_frames: u32) -> Option<(u64, u64)> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d).map(|f| (f, f)))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some((stamp.arrangement_frame, stamp.performance_frame))
            },
        )
    }

    #[inline]
    pub(crate) fn arrangement_frame_and_running_at_delay(
        &self,
        delay_frames: u32,
    ) -> Option<(u64, bool)> {
        self.query_delay(
            delay_frames,
            |run, d| run.frame_at_delay(d).map(|f| (f, run.transport_is_running)),
            |stamp| Some((stamp.arrangement_frame, stamp.transport_is_running)),
        )
    }

    /// Oldest already-staged frame the input can still see after a compatible
    /// handoff. At the next render one new stamp is pushed before this read.
    pub(crate) fn oldest_pending_stage_clock(&self, input_delay: u32) -> Option<NonZeroU64> {
        let valid_len = match self.history_state().mode {
            StampStorageMode::PureUniform(run) => run.len,
            StampStorageMode::Ring => self.stamps.valid_len(),
            StampStorageMode::RingWithBg(bg) => {
                (self.stamps.valid_len() + bg.len).min(self.stamps.capacity())
            }
        };
        let index = valid_len.min(input_delay as usize).checked_sub(1)?;
        self.authored_clock_epoch_at_delay(index as u32)
    }

    /// Preview an upcoming stage's Arrangement frame before its stamp is pushed.
    /// The supplied incoming projection belongs to the same planned clock as
    /// the caller's eventual render. Historical stamps are read verbatim from
    /// this owner's current transactional history; no clock is rebased here.
    pub(crate) fn preview_stage_frame<E>(
        history: Option<&Self>,
        delay_frames: u32,
        upcoming_offset: u64,
        incoming: impl FnOnce(u64) -> Result<Option<u64>, E>,
    ) -> Result<Option<u64>, E> {
        let delay = u64::from(delay_frames);
        if upcoming_offset >= delay {
            incoming(upcoming_offset - delay)
        } else {
            Ok(history.and_then(|history| {
                history.arrangement_frame_at_delay((delay - upcoming_offset - 1) as u32)
            }))
        }
    }

    pub fn node_input_stamp(
        &self,
        node_index: usize,
    ) -> Result<Option<TransportStamp>, CompensationError> {
        let node = self
            .plan
            .nodes()
            .get(node_index)
            .ok_or(CompensationError::InvalidIndex)?;
        Ok(self.stamp_at_delay(node.input_arrival_frames))
    }

    pub fn node_output_stamp(
        &self,
        node_index: usize,
    ) -> Result<Option<TransportStamp>, CompensationError> {
        let node = self
            .plan
            .nodes()
            .get(node_index)
            .ok_or(CompensationError::InvalidIndex)?;
        Ok(self.stamp_at_delay(node.output_arrival_frames))
    }

    /// True once timeline history covers every output's cumulative latency.
    pub fn history_ready(&self) -> bool {
        self.arrangement_frame_at_delay(self.plan.max_latency_frames())
            .is_some()
    }

    pub fn commit_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        for edge in &mut self.edges {
            edge.commit_transaction()?;
        }
        if self.direct_commit {
            self.stamps.commit_direct();
        } else {
            self.stamps.commit();
        }
        self.stamp_streak.0 = self.stamp_streak.1;
        self.stamp_history.0 = self.stamp_history.1;
        self.transaction_active = false;
        Ok(())
    }

    pub fn rollback_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        for edge in &mut self.edges {
            edge.rollback_transaction()?;
        }
        self.stamps.rollback();
        self.stamp_streak.1 = self.stamp_streak.0;
        self.stamp_history.1 = self.stamp_history.0;
        self.transaction_active = false;
        Ok(())
    }

    pub(crate) fn latest_stamp(&self) -> Option<TransportStamp> {
        self.stamp_at_delay(0)
    }
    pub(crate) fn is_closed(&self) -> bool {
        !self.transaction_active
    }
    pub(crate) fn history_horizon(&self) -> u32 {
        self.plan.max_latency_frames()
    }
    pub(crate) fn edge_history_is_silent(&self, index: usize) -> bool {
        self.is_closed()
            && self
                .edges
                .get(index)
                .is_some_and(DelayPair::history_is_silent)
    }

    pub(crate) fn committed_main_pass_edge(
        &self,
        index: usize,
        latency: u32,
    ) -> Option<hex_lattice::MainPassDelay> {
        let edge = self.edges.get(index)?;
        if !self.is_closed() || edge.delay_frames() != latency {
            return None;
        }
        edge.committed_main_pass_delay()
    }

    /// Borrow a single fully committed alignment ring of exact `latency` frames.
    pub(crate) fn committed_main_pass_pcm_at(
        &self,
        index: usize,
        latency: u32,
    ) -> Option<(&[Frame], usize)> {
        if !self.is_closed() {
            return None;
        }
        let edge = self.edges.get(index)?;
        if edge.delay_frames() != latency {
            return None;
        }
        edge.committed_main_pass_pcm()
    }

    /// True when no committed routing edge holds PCM. Transport stamps do not
    /// affect signal quiescence. This visits only the bounded edge table.
    pub(crate) fn pcm_history_is_silent(&self) -> bool {
        self.is_closed() && self.edges.iter().all(DelayPair::history_is_silent)
    }
    pub(crate) fn can_copy_edge_history_from(
        &self,
        target: usize,
        source: &Self,
        origin: usize,
    ) -> bool {
        self.is_closed()
            && source.is_closed()
            && self
                .edges
                .get(target)
                .zip(source.edges.get(origin))
                .is_some_and(|(target, origin)| target.can_copy_history_from(origin))
    }
    pub(crate) fn copy_edge_history_from(
        &mut self,
        target: usize,
        source: &Self,
        origin: usize,
    ) -> Result<(), CompensationError> {
        if !self.can_copy_edge_history_from(target, source, origin) {
            return Err(CompensationError::InvalidIndex);
        }
        self.edges[target].copy_history_from(&source.edges[origin]);
        Ok(())
    }
    pub(crate) fn copy_stamp_history_from(
        &mut self,
        source: &Self,
    ) -> Result<(), CompensationError> {
        if !self.is_closed()
            || !source.is_closed()
            || self.stamps.capacity() < source.stamps.capacity()
        {
            return Err(CompensationError::StorageLimit);
        }
        let target_cap = self.stamps.capacity();
        let source_cap = source.stamps.capacity();
        match source.stamp_history.0.mode {
            StampStorageMode::Ring => {
                self.stamps
                    .copy_history_from_bank(&source.stamps, source.direct_commit);
                self.stamp_history = source.stamp_history;
            }
            StampStorageMode::PureUniform(run) => {
                self.stamps.reset();
                let state = if target_cap == source_cap {
                    StampHistoryState {
                        mode: StampStorageMode::PureUniform(run),
                        tail_run: Some(run),
                    }
                } else {
                    StampHistoryState {
                        mode: StampStorageMode::RingWithBg(run),
                        tail_run: Some(run),
                    }
                };
                self.stamp_history = (state, state);
            }
            StampStorageMode::RingWithBg(bg) => {
                self.stamps
                    .copy_history_from_bank(&source.stamps, source.direct_commit);
                let keep = source_cap.saturating_sub(source.stamps.valid_len());
                let trimmed = bg.tail(keep);
                let mode = if trimmed.len == 0 {
                    StampStorageMode::Ring
                } else {
                    StampStorageMode::RingWithBg(trimmed)
                };
                let state = StampHistoryState {
                    mode,
                    tail_run: source.stamp_history.0.tail_run,
                };
                self.stamp_history = (state, state);
            }
        }
        self.stamp_streak = source.stamp_streak;
        Ok(())
    }
    /// Discard both speculative and committed history at a transport epoch change.
    /// This bounded clear must be coordinated with the owner's DSP/clock reset.
    pub fn reset_epoch(&mut self) {
        for edge in &mut self.edges {
            edge.reset_epoch();
        }
        self.stamps.reset();
        self.stamp_streak = (StampStreak::default(), StampStreak::default());
        self.stamp_history = (StampHistoryState::default(), StampHistoryState::default());
        self.transaction_active = false;
    }
}

#[cfg(test)]
mod tests;
