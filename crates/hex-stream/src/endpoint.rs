//! Bounded callback page cache over worker-owned fixed buffers.
//!
//! Requests carry copyable catalog-generation/source/page keys. Ready and return queues move
//! existing PageBuffer owners; stale completions return to the same pool without entering another
//! catalog generation. Full queues keep pages in reserved held slots. Pump/request work is
//! bounded, lookup borrows cached PCM, and callback paths neither allocate nor perform file I/O,
//! wait, log, join or finally drop a source/page owner. Control retires the endpoint only after
//! callback quiescence.
use crate::types::{PageKey, ResourcePageKey, StreamFailure};
use hex_engine::StreamResourceKey;
#[cfg(test)]
use hex_engine::{MediaPages, STREAM_PAGE_FRAMES, ScalarSourceKey, StreamSourceKey};
use rtrb::{Consumer, Producer, PushError};
#[cfg(test)]
use std::cell::Cell;

mod cache;
mod media_pages;
mod pending;
mod types;

use media_pages::{page_slot, probe_distance};
pub(crate) use types::{EndpointQueues, PageBuffer, PageRequest, ScalarPayload};

// Installed roles use bits 0–2, legacy pinning uses bit 3, and pending
// readiness roles use bits 4–6, and the current quantum uses bit 7.
// Legacy pins retain their replacement policy.
pub(crate) const RENDER_HOLD_PIN: u8 = 0b1000_0000;
const INSTALLED_PINS: u8 = 0b0000_0111 | RENDER_HOLD_PIN;
const PENDING_PINS: u8 = 0b0111_0000;

const LRU_NONE: u16 = u16::MAX;

enum CacheSlot {
    Empty,
    Occupied {
        page: Box<PageBuffer>,
        pinned: u8,
        /// Intrusive index-based doubly-linked LRU list for unpinned (`pinned == 0`)
        /// slots. Fits inside the existing 16-byte `CacheSlot` footprint so callback
        /// eviction and prefetch victim selection stay O(1) with zero extra DATA.
        lru_prev: u16,
        lru_next: u16,
    },
}

const PENDING_FLAG_PREFETCH: u8 = 0b0000_0001;
const PENDING_FLAG_DIRECT_DEMAND: u8 = 0b0000_0010;
/// Upper bound on concurrent speculative lookahead requests across distinct
/// active sources (aligned with `StreamConfig::initial().max_sources`).
/// Actual concurrency is further bounded by `sources.len()`, page-pool and
/// request-queue capacities and always yields to real demand.
const MAX_CONCURRENT_PREFETCHES: usize = 512;

#[derive(Clone, Copy)]
struct PendingEntry {
    key: ResourcePageKey,
    flags: u8,
    readiness_mask: u8,
}

impl PendingEntry {
    const fn is_prefetch(self) -> bool {
        self.flags & PENDING_FLAG_PREFETCH != 0
    }

    const fn has_direct_demand(self) -> bool {
        self.flags & PENDING_FLAG_DIRECT_DEMAND != 0
    }

    const fn is_demanded(self) -> bool {
        self.has_direct_demand() || self.readiness_mask != 0
    }

    const fn is_pure_prefetch(self) -> bool {
        self.is_prefetch() && !self.has_direct_demand() && self.readiness_mask == 0
    }
}

#[derive(Clone, Copy)]
enum PendingSlot {
    Empty,
    Occupied(PendingEntry),
}

pub(crate) struct Endpoint {
    cache: Vec<CacheSlot>,
    max_cached_pages: usize,
    cache_count: usize,
    unpinned_head: u16,
    unpinned_tail: u16,
    unpinned_count: usize,
    pending: Vec<PendingSlot>,
    pending_mask: usize,
    /// Total occupied `pending` slots (demand + speculative prefetch).
    pending_count: usize,
    /// Pending slots carrying real demand (direct or readiness); nonzero yields prefetch.
    demand_pending_count: usize,
    /// Dense control-preallocated list, with at most one in-flight key per source.
    prefetch_keys: Vec<ResourcePageKey>,
    outgoing_prefetch_revision: Option<(ResourcePageKey, u64)>,
    source_keys: Vec<StreamResourceKey>,
    request_tx: Producer<PageRequest>,
    ready_rx: Consumer<Box<PageBuffer>>,
    return_tx: Producer<Box<PageBuffer>>,
    failure_rx: Consumer<StreamFailure>,
    held_returns: Vec<Box<PageBuffer>>,
    misses: u64,
    queued_requests: u64,
    prefetched_requests: u64,
    coalesced_requests: u64,
    rejected_requests: u64,
    stale_pages: u64,
    #[cfg(test)]
    cache_probe_count: Cell<usize>,
    #[cfg(test)]
    pending_probe_count: Cell<usize>,
    #[cfg(test)]
    victim_scan_count: Cell<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndpointStats {
    pub misses: u64,
    pub queued_requests: u64,
    /// Lookahead requests attempted (`Endpoint::prefetch`); a subset of
    /// `queued_requests` when the queue accepted them.
    pub prefetched_requests: u64,
    pub coalesced_requests: u64,
    pub rejected_requests: u64,
    pub stale_pages: u64,
}

impl Endpoint {
    /// Control-only after worker join. Reserve for the entire actual pool before
    /// entering cleanup. Never destroy a page while collecting/conserving it.
    pub(crate) fn collect_disposal_pages(
        &mut self,
        output: &mut Vec<Box<PageBuffer>>,
    ) -> Option<(usize, usize)> {
        let mut ready = 0;
        while !self.ready_rx.is_empty() {
            if output.len() == output.capacity() {
                return None;
            }
            let page = self.ready_rx.pop().ok()?;
            output.push(page);
            ready += 1;
        }
        let mut held = 0;
        while !self.held_returns.is_empty() {
            if output.len() == output.capacity() {
                return None;
            }
            let page = self.held_returns.pop()?;
            output.push(page);
            held += 1;
        }
        Some((ready, held))
    }
    pub(crate) fn requested_data(
        cache_pages: usize,
        request_capacity: usize,
        source_count: usize,
    ) -> Option<crate::EndpointData> {
        let (cache_slots, pending_count) = Self::geometry(cache_pages, request_capacity)?;
        Some(crate::EndpointData {
            cache: crate::AllocationData::of::<CacheSlot>(cache_slots),
            pending: crate::AllocationData::of::<PendingSlot>(pending_count),
            prefetch_keys: crate::AllocationData::of::<ResourcePageKey>(
                source_count.min(MAX_CONCURRENT_PREFETCHES),
            ),
            source_keys: crate::AllocationData::of::<StreamResourceKey>(source_count),
            held_returns: crate::AllocationData::of::<Box<PageBuffer>>(cache_pages.checked_add(1)?),
        })
    }
    fn geometry(cache_pages: usize, request_capacity: usize) -> Option<(usize, usize)> {
        let cache = cache_pages
            .checked_sub(1)?
            .checked_next_power_of_two()?
            .checked_mul(2)?;
        if cache >= usize::from(LRU_NONE) {
            return None;
        }
        let pending = request_capacity
            .checked_mul(2)?
            .checked_next_power_of_two()?;
        Some((cache, pending))
    }
    pub(crate) fn new(
        cache_pages: usize,
        request_capacity: usize,
        sources: Vec<StreamResourceKey>,
        queues: EndpointQueues,
    ) -> Result<Self, ()> {
        let max_cached_pages = cache_pages.saturating_sub(1);
        let (cache_slots, pending_count) =
            Self::geometry(cache_pages, request_capacity).ok_or(())?;
        let mut cache = Vec::new();
        cache.try_reserve_exact(cache_slots).map_err(|_| ())?;
        cache.resize_with(cache_slots, || CacheSlot::Empty);
        let mut pending = Vec::new();
        pending.try_reserve_exact(pending_count).map_err(|_| ())?;
        pending.resize_with(pending_count, || PendingSlot::Empty);
        let mut prefetch_keys = Vec::new();
        prefetch_keys
            .try_reserve_exact(sources.len().min(MAX_CONCURRENT_PREFETCHES))
            .map_err(|_| ())?;
        let mut held_returns = Vec::new();
        held_returns
            .try_reserve_exact(cache_pages.checked_add(1).ok_or(())?)
            .map_err(|_| ())?;
        Ok(Self {
            cache,
            max_cached_pages,
            cache_count: 0,
            unpinned_head: LRU_NONE,
            unpinned_tail: LRU_NONE,
            unpinned_count: 0,
            pending,
            pending_mask: pending_count - 1,
            pending_count: 0,
            demand_pending_count: 0,
            prefetch_keys,
            outgoing_prefetch_revision: None,
            source_keys: sources,
            request_tx: queues.request_tx,
            ready_rx: queues.ready_rx,
            return_tx: queues.return_tx,
            failure_rx: queues.failure_rx,
            held_returns,
            misses: 0,
            queued_requests: 0,
            prefetched_requests: 0,
            coalesced_requests: 0,
            rejected_requests: 0,
            stale_pages: 0,
            #[cfg(test)]
            cache_probe_count: Cell::new(0),
            #[cfg(test)]
            pending_probe_count: Cell::new(0),
            #[cfg(test)]
            victim_scan_count: Cell::new(0),
        })
    }

    #[cfg(test)]
    pub(crate) fn test_speculative_request(&self, key: ResourcePageKey) -> bool {
        self.pending_entry(key)
            .is_some_and(PendingEntry::is_prefetch)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn test_coalesced_prefetch(&self, key: ResourcePageKey) -> bool {
        self.pending_entry(key)
            .is_some_and(|entry| entry.is_prefetch() && entry.readiness_mask != 0)
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn test_ready_page(&self, key: ResourcePageKey) -> bool {
        self.ready_rx.peek().is_ok_and(|page| page.key == Some(key))
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn test_next_failure(&self) -> Option<StreamFailure> {
        self.failure_rx.peek().ok().copied()
    }

    /// Reserve one extra pool buffer for a dedicated granular loan. Cache
    /// geometry/backing stays fixed; one ordinary turnover buffer remains free
    /// even with a held granular job and a full unpinned cache.
    pub(crate) fn reserve_granular_loan_on_control(&mut self) -> Result<(), ()> {
        let limit = self
            .max_cached_pages
            .checked_sub(1)
            .filter(|n| *n > 0)
            .ok_or(())?;
        self.max_cached_pages = limit;
        Ok(())
    }
    pub fn pump_ready(&mut self, limit: usize) -> usize {
        self.pump_ready_for_pending(limit, &[])
    }

    /// Install bounded ready pages while retaining any complete extent needed
    /// by an outstanding readiness intent. This is not a readiness receipt.
    pub(crate) fn pump_ready_for_pending(
        &mut self,
        limit: usize,
        pending: &[(u8, &[crate::StreamResourceExtent])],
    ) -> usize {
        self.flush_held_returns();
        let mut installed = 0;
        for _ in 0..limit {
            // Keep a speculative ready page out of the cache until the actual
            // readiness demand names it. While current demand is resident this
            // avoids evicting a page needed later in the same callback. If a
            // different demand is missing, release the speculative buffer so
            // the worker can service it rather than blocking behind lookahead.
            if !pending.is_empty()
                && self.cache_count >= self.max_cached_pages
                && let Some(key) = self.ready_rx.peek().ok().and_then(|page| page.key)
                && self.is_pure_pending_prefetch(key)
                && self.source_keys.binary_search(&key.source).is_ok()
                && !pending.iter().any(|(_, rows)| {
                    rows.binary_search_by_key(&(key.source, key.page_index), |row| {
                        (row.source, row.page_index)
                    })
                    .is_ok()
                })
            {
                let missing = pending
                    .iter()
                    .any(|(_, rows)| rows.iter().any(|row| !self.has_extent(*row)));
                if !missing && self.demand_pending_count == 0 {
                    if self.unpinned_count <= 2 {
                        if self.pending_count == 1 {
                            break;
                        }
                        if let Ok(page) = self.ready_rx.pop() {
                            self.pending_remove(key);
                            self.return_buffer(page);
                        }
                        continue;
                    }
                    // Ample unpinned LRU headroom: fall through and install the
                    // completed lookahead page so its pending slot clears and
                    // adaptive multi-page lookahead keeps advancing on a full cache.
                } else {
                    if let Ok(page) = self.ready_rx.pop() {
                        self.pending_remove(key);
                        self.return_buffer(page);
                    }
                    continue;
                }
            }
            let Ok(page) = self.ready_rx.pop() else { break };
            let Some(key) = page.key else {
                self.stale_pages = self.stale_pages.saturating_add(1);
                self.return_buffer(page);
                continue;
            };
            let removed = self.pending_remove(key);
            let prefetched = removed.is_some_and(PendingEntry::is_prefetch);
            let direct_demand = removed.is_some_and(PendingEntry::has_direct_demand);
            if self.source_keys.binary_search(&key.source).is_err() {
                self.stale_pages = self.stale_pages.saturating_add(1);
                self.return_buffer(page);
                continue;
            }
            let mut pending_mask = 0;
            for (mask, extents) in pending {
                if let Ok(index) = extents
                    .binary_search_by_key(&(key.source, key.page_index), |extent| {
                        (extent.source, extent.page_index)
                    })
                {
                    let extent = extents[index];
                    if extent.start < extent.end
                        && extent.end <= page.valid_frames
                        && page.valid_frames <= page.payload_len()
                    {
                        pending_mask |= mask;
                    }
                }
            }
            let keep =
                (prefetched && pending_mask == 0 && !direct_demand).then_some(ResourcePageKey {
                    source: key.source,
                    page_index: key.page_index.wrapping_sub(1),
                });
            if self.insert_ready_with_mask_keeping(page, pending_mask, keep) {
                installed += 1;
            }
        }
        self.flush_held_returns();
        installed
    }

    /// Protect already-installed complete extents while their set is pending.
    pub(crate) fn protect_present(&mut self, mask: u8, extents: &[crate::StreamResourceExtent]) {
        for extent in extents {
            let key = ResourcePageKey {
                source: extent.source,
                page_index: extent.page_index,
            };
            if let Some(index) = self.cache_lookup(key) {
                let mut became_pinned = false;
                if let CacheSlot::Occupied { page, pinned, .. } = &mut self.cache[index]
                    && extent.start < extent.end
                    && extent.end <= page.valid_frames
                    && page.valid_frames <= page.payload_len()
                {
                    let was_unpinned = *pinned == 0;
                    *pinned |= mask;
                    became_pinned = was_unpinned && *pinned != 0;
                }
                if became_pinned {
                    self.lru_unlink(index);
                }
            }
        }
    }

    /// Return only unprotected cache victims before requesting missing pages.
    /// The limit bounds evictions and all page ownership stays in the pool.
    pub(crate) fn reclaim_for_missing(&mut self, missing: usize, limit: usize) {
        let available = self.max_cached_pages.saturating_sub(self.cache_count);
        for _ in 0..missing.saturating_sub(available).min(limit) {
            let Some(index) = self.unpinned_victim() else {
                break;
            };
            if let Some((page, _)) = self.cache_remove(index) {
                self.return_buffer(page);
            }
        }
        self.flush_held_returns();
    }

    pub fn take_failures(&mut self, output: &mut [StreamFailure]) -> usize {
        let mut count = 0;
        for item in output {
            let Some(failure) = self.take_failure() else {
                break;
            };
            *item = failure;
            count += 1;
        }
        count
    }

    pub(crate) fn take_failure(&mut self) -> Option<StreamFailure> {
        self.take_failure_with_outgoing_revision()
            .map(|(failure, _)| failure)
    }

    pub(crate) fn take_failure_with_outgoing_revision(
        &mut self,
    ) -> Option<(StreamFailure, Option<u64>)> {
        let failure = self.failure_rx.pop().ok()?;
        let key = ResourcePageKey {
            source: failure.key,
            page_index: failure.page_index,
        };
        let revision = self
            .outgoing_prefetch_revision
            .filter(|(expected, _)| *expected == key)
            .map(|(_, revision)| revision);
        self.pending_remove(key);
        Some((failure, revision))
    }

    pub fn stats(&self) -> EndpointStats {
        EndpointStats {
            misses: self.misses,
            queued_requests: self.queued_requests,
            prefetched_requests: self.prefetched_requests,
            coalesced_requests: self.coalesced_requests,
            rejected_requests: self.rejected_requests,
            stale_pages: self.stale_pages,
        }
    }

    /// Pin all requested pages if every page is already resident. This is a
    /// control-side admission primitive for a future warmed-playback publisher.
    pub fn pin_pages(&mut self, keys: &[PageKey]) -> bool {
        if keys.iter().any(|key| self.cache_lookup(*key).is_none()) {
            return false;
        }
        for key in keys {
            if let Some(index) = self.cache_lookup(*key) {
                let mut became_pinned = false;
                if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                    let was_unpinned = *pinned == 0;
                    *pinned |= 8;
                    became_pinned = was_unpinned && *pinned != 0;
                }
                if became_pinned {
                    self.lru_unlink(index);
                }
            }
        }
        true
    }

    pub(crate) fn cache_capacity(&self) -> usize {
        self.max_cached_pages
    }
    pub(crate) fn has_extent(&self, extent: impl Into<crate::StreamResourceExtent>) -> bool {
        let extent = extent.into();
        let key = ResourcePageKey {
            source: extent.source,
            page_index: extent.page_index,
        };
        self.cache_lookup(key)
            .and_then(|index| self.cache.get(index))
            .is_some_and(|slot| {
                matches!(slot, CacheSlot::Occupied { page, .. }
                if page.key == Some(key) && extent.start < extent.end
                    && extent.end <= page.valid_frames && page.valid_frames <= page.payload_len())
            })
    }
    /// Clear `mask` only on the listed extents in O(K), returning any slot
    /// whose pin bitmask drops to zero to the unpinned MRU tail.
    pub(crate) fn clear_protection_for(
        &mut self,
        mask: u8,
        extents: &[crate::StreamResourceExtent],
    ) {
        for extent in extents {
            self.clear_protection_key(
                mask,
                ResourcePageKey {
                    source: extent.source,
                    page_index: extent.page_index,
                },
            );
        }
    }

    /// Clear `mask` only on extents in `old` that are not present in `keep`.
    /// Both slices must be strictly sorted by `(source, page_index)`.
    pub(crate) fn clear_protection_excluding_sorted(
        &mut self,
        mask: u8,
        old: &[crate::StreamResourceExtent],
        keep: &[crate::StreamResourceExtent],
    ) {
        let mut i = 0;
        let mut j = 0;
        while i < old.len() && j < keep.len() {
            let old_key = (old[i].source, old[i].page_index);
            let keep_key = (keep[j].source, keep[j].page_index);
            match old_key.cmp(&keep_key) {
                std::cmp::Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    self.clear_protection_key(
                        mask,
                        ResourcePageKey {
                            source: old[i].source,
                            page_index: old[i].page_index,
                        },
                    );
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    j += 1;
                }
            }
        }
        for extent in &old[i..] {
            self.clear_protection_key(
                mask,
                ResourcePageKey {
                    source: extent.source,
                    page_index: extent.page_index,
                },
            );
        }
    }

    /// Update `mask` from `old` to `new` in O(|old| + |new|) without scanning
    /// the cache table or disturbing unchanged pages. Both slices must be
    /// strictly sorted by `(source, page_index)`.
    pub(crate) fn replace_protection_sorted(
        &mut self,
        mask: u8,
        old: &[crate::StreamResourceExtent],
        new: &[crate::StreamResourceExtent],
    ) {
        let mut i = 0;
        let mut j = 0;
        while i < old.len() && j < new.len() {
            let old_key = (old[i].source, old[i].page_index);
            let new_key = (new[j].source, new[j].page_index);
            match old_key.cmp(&new_key) {
                std::cmp::Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    self.clear_protection_key(
                        mask,
                        ResourcePageKey {
                            source: old[i].source,
                            page_index: old[i].page_index,
                        },
                    );
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    self.set_protection_key(
                        mask,
                        ResourcePageKey {
                            source: new[j].source,
                            page_index: new[j].page_index,
                        },
                    );
                    j += 1;
                }
            }
        }
        for extent in &old[i..] {
            self.clear_protection_key(
                mask,
                ResourcePageKey {
                    source: extent.source,
                    page_index: extent.page_index,
                },
            );
        }
        for extent in &new[j..] {
            self.set_protection_key(
                mask,
                ResourcePageKey {
                    source: extent.source,
                    page_index: extent.page_index,
                },
            );
        }
    }

    fn clear_protection_key(&mut self, mask: u8, key: ResourcePageKey) {
        if let Some(index) = self.cache_lookup(key) {
            let mut became_unpinned = false;
            if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                let was_pinned = *pinned != 0;
                *pinned &= !mask;
                became_unpinned = was_pinned && *pinned == 0;
            }
            if became_unpinned {
                self.lru_push_mru(index);
            }
        }
    }

    fn set_protection_key(&mut self, mask: u8, key: ResourcePageKey) {
        if let Some(index) = self.cache_lookup(key) {
            let mut became_pinned = false;
            if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                let was_unpinned = *pinned == 0;
                *pinned |= mask;
                became_pinned = was_unpinned && *pinned != 0;
            }
            if became_pinned {
                self.lru_unlink(index);
            }
        }
    }

    /// The caller validates the entire extent set before this nonfallible role
    /// replacement. Other roles and legacy pins remain independent.
    #[cfg(test)]
    pub(crate) fn replace_protection(&mut self, mask: u8, extents: &[crate::StreamResourceExtent]) {
        self.replace_protection_union(mask, [extents]);
    }

    /// Rebuild one cache bit from the union of independently held extents.
    #[cfg(test)]
    pub(crate) fn replace_protection_union<const N: usize>(
        &mut self,
        mask: u8,
        extents: [&[crate::StreamResourceExtent]; N],
    ) {
        for index in 0..self.cache.len() {
            let mut became_unpinned = false;
            if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                let was_pinned = *pinned != 0;
                *pinned &= !mask;
                became_unpinned = was_pinned && *pinned == 0;
            }
            if became_unpinned {
                self.lru_push_mru(index);
            }
        }
        for extent in extents.into_iter().flatten() {
            if let Some(index) = self.cache_lookup(ResourcePageKey {
                source: extent.source,
                page_index: extent.page_index,
            }) {
                let mut became_pinned = false;
                if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                    let was_unpinned = *pinned == 0;
                    *pinned |= mask;
                    became_pinned = was_unpinned && *pinned != 0;
                }
                if became_pinned {
                    self.lru_unlink(index);
                }
            }
        }
    }
    pub fn unpin_all(&mut self) {
        for index in 0..self.cache.len() {
            let mut became_unpinned = false;
            if let CacheSlot::Occupied { pinned, .. } = &mut self.cache[index] {
                let was_pinned = *pinned != 0;
                *pinned &= !8;
                became_unpinned = was_pinned && *pinned == 0;
            }
            if became_unpinned {
                self.lru_push_mru(index);
            }
        }
    }

    pub(crate) fn return_cached_pages(&mut self) -> usize {
        let mut returned = 0;
        for index in 0..self.cache.len() {
            let slot = std::mem::replace(&mut self.cache[index], CacheSlot::Empty);
            if let CacheSlot::Occupied { page, .. } = slot {
                self.return_buffer(page);
                returned += 1;
            }
        }
        self.cache_count = 0;
        self.unpinned_head = LRU_NONE;
        self.unpinned_tail = LRU_NONE;
        self.unpinned_count = 0;
        self.flush_held_returns();
        returned
    }

    pub(crate) fn drop_held_returns_after_join(&mut self) -> usize {
        let count = self.held_returns.len();
        self.held_returns.clear();
        count
    }

    pub(crate) fn drain_ready_after_join(&mut self) -> usize {
        let mut count = 0;
        while let Ok(page) = self.ready_rx.pop() {
            drop(page);
            count += 1;
        }
        count
    }
}

#[cfg(test)]
mod prefetch_tests;

#[cfg(test)]
mod tests;
