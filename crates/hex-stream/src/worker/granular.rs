//! Pool-buffer loans to the dedicated granular worker, owned by the ordinary
//! stream worker. No callback endpoint or alternate publication path is created.
use super::*;
use crate::{
    AllocationData, GranularWorkerAllowance, GranularWorkerBank, GranularWorkerControl,
    GranularWorkerData, ResourcePageKey, StreamRuntimeError,
    granular::VerifiedGranularStepError,
    granular_checkpoint_cache::CheckpointCacheError,
    granular_page::GranularPageError,
    granular_seek::MAX_GRANULAR_PREROLL_FRAMES,
    granular_worker::{
        GranularWorkerError, GranularWorkerExitReason, GranularWorkerKey, GranularWorkerOutcome,
        GranularWorkerRequest, GranularWorkerResult, GranularWorkerSeek,
    },
};

/// Listed granular DATA retained beside the ordinary worker. Earlier source
/// preparation, caller PCM pool and opaque/native/thread costs remain separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GranularRuntimeData {
    pub worker: GranularWorkerData,
    pub metadata: AllocationData,
    pub loans: AllocationData,
    pub deferred_keys: AllocationData,
}
impl GranularRuntimeData {
    pub(crate) fn requested(
        bank: &GranularWorkerBank,
        config: StreamConfig,
    ) -> Result<Self, StreamRuntimeError> {
        if config.page_buffers < 3 {
            return Err(StreamRuntimeError::InvalidConfiguration);
        }
        let data = Self {
            worker: GranularWorkerControl::data_bound(bank, config.page_buffers)?,
            metadata: AllocationData::of::<StreamedSourceMetadata>(bank.metadata().len()),
            loans: AllocationData::of::<Loan>(config.page_buffers),
            deferred_keys: AllocationData::of::<ResourcePageKey>(config.request_capacity),
        };
        data.bytes()
            .ok_or(StreamRuntimeError::InvalidConfiguration)?;
        Ok(data)
    }
    pub fn bytes(self) -> Option<usize> {
        crate::footprint::sum([
            self.worker.bytes()?,
            self.metadata.bytes()?,
            self.loans.bytes()?,
            self.deferred_keys.bytes()?,
        ])
    }
}
struct Loan {
    key: GranularWorkerKey,
    pointer: usize,
    page: Box<PageBuffer>,
}
pub(crate) struct PreparedGranular {
    bank: GranularWorkerBank,
    capacity: usize,
    allowance: GranularWorkerAllowance,
    metadata: Vec<StreamedSourceMetadata>,
    loans: Vec<Loan>,
    deferred: VecDeque<ResourcePageKey>,
    loan_limit: usize,
    data: GranularRuntimeData,
    #[cfg(feature = "test-support")]
    pub(crate) gate: Option<crate::test_support::PageGate>,
}
impl PreparedGranular {
    pub(crate) fn new(
        bank: GranularWorkerBank,
        config: StreamConfig,
        allowance: GranularWorkerAllowance,
    ) -> Result<Self, StreamRuntimeError> {
        let requested = GranularRuntimeData::requested(&bank, config)?;
        let capacity = config.page_buffers;
        let worker = requested.worker;
        if worker.bytes().is_none_or(|n| n > allowance.max_data_bytes)
            || worker
                .shared_handle_bound()
                .is_none_or(|n| n > allowance.max_shared_handles)
        {
            return Err(StreamRuntimeError::InvalidConfiguration);
        }
        let mut metadata = Vec::new();
        metadata
            .try_reserve_exact(bank.metadata().len())
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        metadata.extend(bank.metadata().cloned());
        metadata.sort_unstable_by_key(StreamedSourceMetadata::key);
        let mut loans = Vec::new();
        loans
            .try_reserve_exact(config.page_buffers)
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        let mut deferred = VecDeque::new();
        deferred
            .try_reserve_exact(config.request_capacity)
            .map_err(|_| StreamRuntimeError::AllocationFailed)?;
        let data = GranularRuntimeData {
            worker,
            metadata: AllocationData::of::<StreamedSourceMetadata>(metadata.capacity()),
            loans: AllocationData::of::<Loan>(loans.capacity()),
            deferred_keys: AllocationData::of::<ResourcePageKey>(deferred.capacity()),
        };
        if data
            .bytes()
            .ok_or(StreamRuntimeError::InvalidConfiguration)?
            > requested
                .bytes()
                .ok_or(StreamRuntimeError::InvalidConfiguration)?
        {
            return Err(StreamRuntimeError::InvalidConfiguration);
        }
        Ok(Self {
            bank,
            capacity,
            allowance,
            metadata,
            loans,
            deferred,
            loan_limit: 1,
            data,
            #[cfg(feature = "test-support")]
            gate: None,
        })
    }
    pub(crate) fn bank(&self) -> &GranularWorkerBank {
        &self.bank
    }
    pub(crate) fn data(&self) -> GranularRuntimeData {
        self.data
    }
    pub(crate) fn metadata(&self) -> &[StreamedSourceMetadata] {
        &self.metadata
    }
    pub(crate) fn start(
        mut self,
        stop: &AtomicBool,
        parent_signal: Option<std::sync::Arc<crate::worker::WorkerSignal>>,
    ) -> Result<GranularRouting, StreamFailureKind> {
        self.bank.validate_for_catalog(stop)?;
        let control = GranularWorkerControl::try_start_inner(
            self.bank,
            self.capacity,
            self.allowance,
            parent_signal,
            #[cfg(feature = "test-support")]
            self.gate,
        )
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
        Ok(GranularRouting {
            control,
            metadata: self.metadata,
            loans: self.loans,
            deferred: self.deferred,
            loan_limit: self.loan_limit,
            data: self.data,
            fault: false,
        })
    }
}
pub(crate) struct GranularRouting {
    control: GranularWorkerControl,
    metadata: Vec<StreamedSourceMetadata>,
    loans: Vec<Loan>,
    deferred: VecDeque<ResourcePageKey>,
    loan_limit: usize,
    data: GranularRuntimeData,
    fault: bool,
}
impl GranularRouting {
    pub(crate) fn metadata(&self) -> &[StreamedSourceMetadata] {
        &self.metadata
    }
    pub(crate) fn data(&self) -> GranularRuntimeData {
        self.data
    }
    pub(crate) fn faulted(&self) -> bool {
        self.fault || self.control.worker_finished()
    }
    pub(crate) fn has_active_loans(&self) -> bool {
        !self.loans.is_empty()
    }
    pub(crate) fn can_submit(&self) -> bool {
        !self.faulted() && self.loans.len() < self.loan_limit
    }
    pub(crate) fn push_deferred(&mut self, key: ResourcePageKey) -> bool {
        if self.deferred.len() < self.deferred.capacity() {
            self.deferred.push_back(key);
            true
        } else {
            false
        }
    }
    pub(crate) fn pop_deferred(&mut self) -> Option<ResourcePageKey> {
        self.deferred.pop_front()
    }
    pub(crate) fn contains(&self, key: hex_engine::StreamSourceKey) -> bool {
        self.metadata
            .binary_search_by_key(&key, StreamedSourceMetadata::key)
            .is_ok()
    }

    /// Maximum forward page delta treated as sequential playback lookahead
    /// rather than a scrub/playhead jump.
    const SEQUENTIAL_LOOKAHEAD_PAGES: u64 = 4;

    /// Returns true if `incoming` represents a scrub or playhead jump away from
    /// an active in-flight loan for the same granular source.
    fn supersedes_active_loan(&self, incoming: ResourcePageKey) -> bool {
        let StreamResourceKey::Audio(audio_key) = incoming.source else {
            return false;
        };
        self.loans.iter().any(|loan| {
            loan.key.source == audio_key
                && (incoming.page_index < loan.key.page_index
                    || incoming.page_index
                        > loan
                            .key
                            .page_index
                            .saturating_add(Self::SEQUENTIAL_LOOKAHEAD_PAGES))
        })
    }

    /// Enqueue an incoming granular request while the granular worker is busy.
    /// When the incoming request jumps away from an active segmented replay for
    /// the same source (scrub/seek), advance the granular demand epoch via
    /// `GranularWorkerControl::supersede_on_control()`, cancel stale deferred
    /// entries for that source, and prioritize the new target at the front of
    /// `deferred` so it launches immediately once the cancelled loan unwinds.
    pub(crate) fn defer_or_supersede(
        &mut self,
        incoming: ResourcePageKey,
        held_failures: &mut Vec<StreamFailure>,
        failure_queue: &mut Producer<StreamFailure>,
    ) -> bool {
        if self.supersedes_active_loan(incoming) {
            let active_on_current_epoch = self
                .loans
                .iter()
                .any(|loan| loan.key.epoch == self.control.epoch());
            if active_on_current_epoch && self.control.supersede_on_control().is_err() {
                self.fault = true;
                return false;
            }
            // Cancel obsolete deferred pages for the jumped source so Endpoint's
            // pending table stays balanced and fresh demand runs first.
            let mut remaining = self.deferred.len();
            while remaining > 0 {
                remaining -= 1;
                if let Some(entry) = self.deferred.pop_front() {
                    if entry.source == incoming.source && entry != incoming {
                        hold_failure(
                            StreamFailure {
                                key: entry.source,
                                page_index: entry.page_index,
                                kind: StreamFailureKind::Cancelled,
                            },
                            held_failures,
                            failure_queue,
                        );
                    } else {
                        self.deferred.push_back(entry);
                    }
                }
            }
            if self.deferred.contains(&incoming) {
                return true;
            }
            if self.deferred.len() < self.deferred.capacity() {
                self.deferred.push_front(incoming);
                return true;
            }
            return false;
        }
        self.push_deferred(incoming)
    }

    #[cfg(test)]
    pub(crate) fn current_epoch(&self) -> u64 {
        self.control.epoch()
    }
    pub(crate) fn submit(
        &mut self,
        key: ResourcePageKey,
        mut page: Box<PageBuffer>,
    ) -> Result<(), Box<PageBuffer>> {
        let StreamResourceKey::Audio(source) = key.source else {
            return Err(page);
        };
        // One original buffer remains outside granular custody so the
        // ordinary worker can continue raw/scalar service during replay.
        if self.loans.len() >= self.loan_limit {
            return Err(page);
        }
        let frames = std::mem::take(&mut page.frames);
        let request = GranularWorkerRequest {
            key: GranularWorkerKey {
                source,
                page_index: key.page_index,
                epoch: self.control.epoch(),
                seek: GranularWorkerSeek::Segmented {
                    segment_frames: MAX_GRANULAR_PREROLL_FRAMES,
                },
            },
            frames,
        };
        let pointer = request.frames.as_ptr() as usize;
        let worker_key = request.key;
        match self.control.try_submit_on_control(request) {
            Ok(()) => {
                self.loans.push(Loan {
                    key: worker_key,
                    pointer,
                    page,
                });
                Ok(())
            }
            Err(request) => {
                page.frames = request.frames;
                Err(page)
            }
        }
    }
    pub(crate) fn poll(&mut self) -> Option<(Box<PageBuffer>, Result<(), StreamFailureKind>)> {
        let outcome = self.control.poll_on_control()?;
        let key = outcome.key;
        let (frames, valid, status) = match outcome.result {
            GranularWorkerResult::Ready(page) => {
                let valid = page.valid_frames;
                let matches = page.metadata.key() == key.source
                    && page.page_index == key.page_index
                    && valid > 0
                    && valid <= page.frames.len();
                (
                    page.frames,
                    valid,
                    if matches {
                        Ok(())
                    } else {
                        Err(StreamFailureKind::DecodeFailed)
                    },
                )
            }
            GranularWorkerResult::Cancelled { frames } => {
                (frames, 0, Err(StreamFailureKind::Cancelled))
            }
            GranularWorkerResult::Failed { frames, error } => (frames, 0, Err(map_error(error))),
        };
        let mut page = self.restore(key, frames)?;
        page.key = Some(ResourcePageKey {
            source: key.source.into(),
            page_index: key.page_index,
        });
        page.valid_frames = valid;
        Some((page, status))
    }
    fn restore(
        &mut self,
        key: GranularWorkerKey,
        frames: Box<[hex_engine::Frame]>,
    ) -> Option<Box<PageBuffer>> {
        let pointer = frames.as_ptr() as usize;
        let Some(index) = self
            .loans
            .iter()
            .position(|loan| loan.key == key && loan.pointer == pointer)
        else {
            self.fault = true;
            return None;
        };
        let mut page = self.loans.swap_remove(index).page;
        page.frames = frames;
        Some(page)
    }
    pub(crate) fn stop_into(
        mut self,
        free: &mut Vec<Box<PageBuffer>>,
    ) -> Result<(), StreamRuntimeError> {
        // The child joins before any original pool header is destroyed. The
        // parent worker returns all restored pages to the original pair's join.
        let mut stopped = self.control.shutdown_on_control()?;
        let mut returned = |key, frames: Box<[hex_engine::Frame]>| {
            let pointer = frames.as_ptr() as usize;
            if let Some(index) = self
                .loans
                .iter()
                .position(|loan| loan.key == key && loan.pointer == pointer)
            {
                let mut page = self.loans.swap_remove(index).page;
                page.frames = frames;
                page.key = None;
                page.valid_frames = 0;
                free.push(page);
            }
        };
        while let Ok(outcome) = stopped.results.pop() {
            let (key, frames) = outcome_frames(outcome);
            returned(key, frames);
        }
        if let Some(outcome) = stopped.worker.held.take() {
            let (key, frames) = outcome_frames(outcome);
            returned(key, frames);
        }
        if let Some(request) = stopped.worker.interrupted.take() {
            returned(request.key, request.frames);
        }
        while let Ok(request) = stopped.worker.queues.requests.pop() {
            returned(request.key, request.frames);
        }
        if self.fault
            || !self.loans.is_empty()
            || stopped.worker.reason != GranularWorkerExitReason::Stopped
        {
            return Err(StreamRuntimeError::PoolAccounting);
        }
        Ok(())
    }
}
fn outcome_frames(outcome: GranularWorkerOutcome) -> (GranularWorkerKey, Box<[hex_engine::Frame]>) {
    let frames = match outcome.result {
        GranularWorkerResult::Ready(page) => page.frames,
        GranularWorkerResult::Cancelled { frames }
        | GranularWorkerResult::Failed { frames, .. } => frames,
    };
    (outcome.key, frames)
}
fn map_error(error: GranularWorkerError) -> StreamFailureKind {
    match error {
        GranularWorkerError::UnknownSource => StreamFailureKind::UnknownSource,
        GranularWorkerError::Page(
            GranularPageError::Step(VerifiedGranularStepError::Source(kind))
            | GranularPageError::Cache(CheckpointCacheError::Seek(
                VerifiedGranularStepError::Source(kind),
            )),
        ) => kind,
        GranularWorkerError::Page(
            GranularPageError::Warp(error)
            | GranularPageError::Step(VerifiedGranularStepError::Warp(error))
            | GranularPageError::Cache(
                CheckpointCacheError::Warp(error)
                | CheckpointCacheError::Seek(VerifiedGranularStepError::Warp(error)),
            ),
        ) => super::map_pitch_error(error),
        _ => StreamFailureKind::DecodeFailed,
    }
}
