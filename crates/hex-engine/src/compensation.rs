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
pub use delay::DelayPair;
pub use plan::{LatencyEdge, LatencyNode, LatencyPlan, PlannedEdge, PlannedNode};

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
    transaction_active: bool,
}

impl CompensationRuntime {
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
            transaction_active,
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
            transaction_active: false,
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

    /// Silence is ordinary input and still advances pending ring samples.
    pub fn process_edge_silence(
        &mut self,
        edge_index: usize,
        output: &mut [Frame],
    ) -> Result<(), CompensationError> {
        output.fill([0.0; 2]);
        self.process_edge_in_place(edge_index, output)
    }

    pub fn push_transport_stamp(&mut self, stamp: TransportStamp) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        let cap = self.stamps.capacity().min(u32::MAX as usize) as u32;
        self.stamp_streak.1.push_one(&stamp, cap);
        self.stamps.push(Some(stamp));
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
            self.stamps.push_slice(stamps);
            return Ok(());
        }
        for slot in stamps {
            let stamp = slot.as_ref().ok_or(CompensationError::BufferLength)?;
            self.stamp_streak.1.push_one(stamp, cap);
        }
        self.stamps.push_slice(stamps);
        Ok(())
    }

    pub fn stamp_at_delay(&self, delay_frames: u32) -> Option<TransportStamp> {
        self.stamps.at_delay(delay_frames as usize).flatten()
    }

    pub(crate) fn stamp_at_delay_ref(&self, delay_frames: u32) -> Option<&TransportStamp> {
        self.stamps.at_delay_ref(delay_frames as usize)?.as_ref()
    }

    /// Oldest already-staged frame the input can still see after a compatible
    /// handoff. At the next render one new stamp is pushed before this read.
    pub(crate) fn oldest_pending_stage_clock(&self, input_delay: u32) -> Option<NonZeroU64> {
        let index = self
            .stamps
            .valid_len()
            .min(input_delay as usize)
            .checked_sub(1)?;
        self.stamps
            .at_delay_ref(index)?
            .as_ref()?
            .authored_clock_epoch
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
            Ok(history
                .and_then(|history| history.stamp_at_delay((delay - upcoming_offset - 1) as u32))
                .map(|stamp| stamp.arrangement_frame))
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
        self.stamp_at_delay(self.plan.max_latency_frames())
            .is_some()
    }

    pub fn commit_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        for edge in &mut self.edges {
            edge.commit_transaction()?;
        }
        self.stamps.commit();
        self.stamp_streak.0 = self.stamp_streak.1;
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
        self.stamps.copy_history_from(&source.stamps);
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
        self.transaction_active = false;
    }
}

#[cfg(test)]
mod tests;
