//! Pending page-request table, demand queuing, prefetching, and fade prewarming.

use super::*;

impl Endpoint {
    pub(super) fn pending_slot_index(&self, key: ResourcePageKey) -> Option<usize> {
        let mut slot = page_slot(key, self.pending_mask);
        for _ in 0..self.pending.len() {
            #[cfg(test)]
            self.pending_probe_count
                .set(self.pending_probe_count.get().saturating_add(1));
            match self.pending[slot] {
                PendingSlot::Occupied(entry) if entry.key == key => return Some(slot),
                PendingSlot::Occupied(_) => slot = (slot + 1) & self.pending_mask,
                PendingSlot::Empty => return None,
            }
        }
        None
    }

    pub(super) fn pending_entry(&self, key: ResourcePageKey) -> Option<PendingEntry> {
        let slot = self.pending_slot_index(key)?;
        match self.pending[slot] {
            PendingSlot::Occupied(entry) => Some(entry),
            PendingSlot::Empty => None,
        }
    }

    pub(crate) fn is_pending_prefetch(&self, key: ResourcePageKey) -> bool {
        self.pending_entry(key)
            .is_some_and(PendingEntry::is_prefetch)
    }

    pub(crate) fn can_accept_prefetch(&self) -> bool {
        self.demand_pending_count == 0
            && self.prefetch_keys.len() < MAX_CONCURRENT_PREFETCHES
            && self.prefetch_keys.len() < self.prefetch_keys.capacity()
    }

    pub(super) fn is_pure_pending_prefetch(&self, key: ResourcePageKey) -> bool {
        self.pending_entry(key)
            .is_some_and(PendingEntry::is_pure_prefetch)
    }

    pub(super) fn remove_prefetch_key(&mut self, key: ResourcePageKey) {
        if self
            .outgoing_prefetch_revision
            .is_some_and(|(expected, _)| expected == key)
        {
            self.outgoing_prefetch_revision = None;
        }
        if let Some(index) = self
            .prefetch_keys
            .iter()
            .position(|pending| *pending == key)
        {
            self.prefetch_keys.swap_remove(index);
        }
    }

    pub(super) fn pending_remove(
        &mut self,
        key: impl Into<ResourcePageKey>,
    ) -> Option<PendingEntry> {
        let key = key.into();
        let mut slot = page_slot(key, self.pending_mask);
        for _ in 0..self.pending.len() {
            #[cfg(test)]
            self.pending_probe_count
                .set(self.pending_probe_count.get().saturating_add(1));
            match self.pending[slot] {
                PendingSlot::Occupied(entry) if entry.key == key => {
                    self.pending[slot] = PendingSlot::Empty;
                    self.pending_count = self.pending_count.saturating_sub(1);
                    if entry.is_demanded() {
                        self.demand_pending_count = self.demand_pending_count.saturating_sub(1);
                    }
                    if entry.is_prefetch() {
                        self.remove_prefetch_key(key);
                    }
                    self.pending_shift_delete(slot);
                    return Some(entry);
                }
                PendingSlot::Occupied(_) => slot = (slot + 1) & self.pending_mask,
                PendingSlot::Empty => return None,
            }
        }
        None
    }

    pub(super) fn pending_shift_delete(&mut self, mut hole: usize) {
        let mut scan = (hole + 1) & self.pending_mask;
        for _ in 0..self.pending.len().saturating_sub(1) {
            let PendingSlot::Occupied(entry) = self.pending[scan] else {
                break;
            };
            let home = page_slot(entry.key, self.pending_mask);
            if probe_distance(home, hole, self.pending_mask)
                < probe_distance(home, scan, self.pending_mask)
            {
                self.pending[hole] = PendingSlot::Occupied(entry);
                self.pending[scan] = PendingSlot::Empty;
                hole = scan;
            }
            scan = (scan + 1) & self.pending_mask;
        }
    }

    pub(super) fn queue_demand(&mut self, key: ResourcePageKey) {
        self.queue_demand_inner(key, true, 0);
    }

    pub(crate) fn queue_readiness_demand(&mut self, key: ResourcePageKey, mask: u8) {
        if mask == 0 {
            return;
        }
        self.queue_demand_inner(key, false, mask);
    }

    pub(crate) fn cancel_readiness_demand(&mut self, mask: u8) {
        if self.pending_count == 0 || mask == 0 {
            return;
        }
        for slot in &mut self.pending {
            if let PendingSlot::Occupied(entry) = slot
                && entry.readiness_mask & mask != 0
            {
                let was_demanded = entry.is_demanded();
                entry.readiness_mask &= !mask;
                if was_demanded && !entry.is_demanded() {
                    self.demand_pending_count = self.demand_pending_count.saturating_sub(1);
                }
            }
        }
    }

    fn committed_buffers(&self) -> usize {
        self.cache_count
            .saturating_add(self.held_returns.len())
            .saturating_add(self.pending_count)
    }

    fn drain_ready_pure_prefetches(&mut self) {
        let mut released = false;
        while let Ok(ready) = self.ready_rx.peek() {
            let Some(prefetched) = ready.key else {
                break;
            };
            if !self.is_pure_pending_prefetch(prefetched) {
                break;
            }
            let Ok(page) = self.ready_rx.pop() else {
                break;
            };
            // Return already decoded speculative pages before the worker
            // observes a different demand for the reserved turnover buffer.
            self.pending_remove(prefetched);
            self.return_buffer(page);
            released = true;
        }
        if released {
            self.flush_held_returns();
        }
    }

    /// Queue missing pages from `keys` without exceeding the worker's available
    /// page-pool buffers. Already-cached keys are skipped, and already-pending
    /// keys (such as speculative prefetches) are promoted to direct demand in
    /// place at zero buffer cost. When all pool buffers are committed, unpinned
    /// LRU cache victims are returned to the worker before queuing each missing
    /// demand; queuing stops once no unpinned victim or queue slot remains so
    /// the worker never hits `CapacityExhausted`.
    pub fn request_pages_bounded(&mut self, keys: &[crate::PageKey]) -> bool {
        self.flush_held_returns();
        // Promote already-pending keys first so speculative prefetches needed
        // by this chunk are kept instead of being drained as unused lookahead.
        for &page_key in keys {
            let key = ResourcePageKey::from(page_key);
            if self.cache_lookup(key).is_none() && self.pending_slot_index(key).is_some() {
                let _ = self.queue_request_with(
                    key,
                    PendingEntry {
                        key,
                        flags: PENDING_FLAG_DIRECT_DEMAND,
                        readiness_mask: 0,
                    },
                );
            }
        }
        let pool_buffers = self.max_cached_pages.saturating_add(1);
        let mut requested = false;
        for &page_key in keys {
            let key = ResourcePageKey::from(page_key);
            if self.cache_lookup(key).is_some() || self.pending_slot_index(key).is_some() {
                continue;
            }
            if self.source_keys.binary_search(&key.source).is_err() {
                self.rejected_requests = self.rejected_requests.saturating_add(1);
                continue;
            }
            if self.request_tx.slots() == 0 || self.pending_count >= self.pending.len() {
                break;
            }
            if !self.prefetch_keys.is_empty() {
                self.drain_ready_pure_prefetches();
            }
            while self.committed_buffers() >= pool_buffers {
                if !self.held_returns.is_empty() || self.return_tx.slots() == 0 {
                    break;
                }
                let Some(victim) = self.unpinned_victim() else {
                    break;
                };
                let Some((page, _)) = self.cache_remove(victim) else {
                    break;
                };
                self.return_buffer(page);
                self.flush_held_returns();
            }
            if self.committed_buffers() >= pool_buffers {
                break;
            }
            if self.queue_request_with(
                key,
                PendingEntry {
                    key,
                    flags: PENDING_FLAG_DIRECT_DEMAND,
                    readiness_mask: 0,
                },
            ) {
                requested = true;
            }
        }
        requested
    }

    pub(super) fn queue_demand_inner(&mut self, key: ResourcePageKey, direct: bool, mask: u8) {
        if !self.prefetch_keys.is_empty()
            && self.source_keys.binary_search(&key.source).is_ok()
            && self.cache_lookup(key).is_none()
            && !self.is_pending_prefetch(key)
        {
            self.drain_ready_pure_prefetches();
        }
        self.queue_request_with(
            key,
            PendingEntry {
                key,
                flags: if direct {
                    PENDING_FLAG_DIRECT_DEMAND
                } else {
                    0
                },
                readiness_mask: mask,
            },
        );
    }

    pub(super) fn queue_request_with(&mut self, key: ResourcePageKey, entry: PendingEntry) -> bool {
        if self.source_keys.binary_search(&key.source).is_err() {
            self.rejected_requests = self.rejected_requests.saturating_add(1);
            return false;
        }
        let mut first_available = None;
        let mut slot = page_slot(key, self.pending_mask);
        for _ in 0..self.pending.len() {
            #[cfg(test)]
            self.pending_probe_count
                .set(self.pending_probe_count.get().saturating_add(1));
            match &mut self.pending[slot] {
                PendingSlot::Occupied(found) if found.key == key => {
                    if !entry.is_prefetch() {
                        let was_demanded = found.is_demanded();
                        if entry.has_direct_demand() {
                            found.flags |= PENDING_FLAG_DIRECT_DEMAND;
                        }
                        found.readiness_mask |= entry.readiness_mask;
                        if !was_demanded && found.is_demanded() {
                            self.demand_pending_count = self.demand_pending_count.saturating_add(1);
                        }
                    }
                    self.coalesced_requests = self.coalesced_requests.saturating_add(1);
                    return false;
                }
                PendingSlot::Occupied(_) => slot = (slot + 1) & self.pending_mask,
                PendingSlot::Empty => {
                    first_available.get_or_insert(slot);
                    break;
                }
            }
        }
        let Some(slot) = first_available else {
            self.rejected_requests = self.rejected_requests.saturating_add(1);
            return false;
        };
        match self.request_tx.push(PageRequest(key)) {
            Ok(()) => {
                self.pending[slot] = PendingSlot::Occupied(entry);
                self.pending_count += 1;
                if entry.is_demanded() {
                    self.demand_pending_count += 1;
                }
                if entry.is_prefetch() {
                    // prefetch checks bounded capacity before issuing the request.
                    self.prefetch_keys.push(key);
                }
                self.queued_requests = self.queued_requests.saturating_add(1);
                true
            }
            Err(PushError::Full(_)) => {
                self.rejected_requests = self.rejected_requests.saturating_add(1);
                false
            }
        }
    }

    /// Speculatively request `page_index` ahead of the playhead, which is
    /// reading `page_index - 1` of the same source.
    ///
    /// Lookahead contract: yields whenever any real demand request is pending,
    /// allows at most one speculative prefetch per distinct source, and stays
    /// strictly within configured page-pool and request-queue capacities (never
    /// filling the bounded request queue or exhausting worker page buffers).
    /// Skips pages already cached or pending and unknown sources (without
    /// counting a rejection). The first speculative prefetch uses the reserved
    /// worker turnover buffer without evicting resident pages; additional
    /// concurrent multi-source prefetches reclaim dead unpinned cache pages
    /// only when free turnover buffers are otherwise committed and never evict
    /// pinned or currently reading pages.
    pub(crate) fn prefetch(&mut self, key: impl Into<ResourcePageKey>) {
        let key = key.into();
        if !self.can_accept_prefetch() {
            return;
        }
        if let Some(slot) = self.cache_lookup(key) {
            self.lru_touch(slot);
            return;
        }
        if self.is_pending_prefetch(key) || self.source_keys.binary_search(&key.source).is_err() {
            return;
        }
        // At most one concurrent speculative prefetch per source (also skips
        // duplicate requests for the same key).
        if self
            .prefetch_keys
            .iter()
            .any(|pending| pending.source == key.source)
        {
            return;
        }
        // Reserve request-queue and hash-table headroom for real demand once at
        // least one speculative prefetch is already in flight.
        let min_request_slots = if self.pending_count == 0 { 1 } else { 2 };
        if self.request_tx.slots() < min_request_slots
            || (self.pending_count + 1).saturating_mul(2) > self.pending.len()
        {
            return;
        }
        let pool_buffers = self.max_cached_pages.saturating_add(1);
        if self.committed_buffers() >= pool_buffers {
            // The first speculative prefetch always uses the reserved turnover
            // buffer without evicting. Additional concurrent sources in a full
            // cache may reclaim one dead unpinned non-reading page if return_tx
            // can deliver it to the worker immediately.
            if self.pending_count == 0
                || !self.held_returns.is_empty()
                || self.return_tx.slots() == 0
            {
                return;
            }
            let Some(victim) = self.unpinned_victim_for_prefetch(key) else {
                return;
            };
            let Some((page, _)) = self.cache_remove(victim) else {
                return;
            };
            self.return_buffer(page);
            self.flush_held_returns();
        } else if self.cache_count.saturating_add(self.pending_count) >= self.max_cached_pages {
            let needed = self
                .cache_count
                .saturating_add(self.pending_count)
                .saturating_add(1)
                .saturating_sub(self.max_cached_pages);
            if !self.has_unpinned_victims_for_prefetch(key, needed) {
                return;
            }
        }
        self.prefetched_requests = self.prefetched_requests.saturating_add(1);
        self.queue_request_with(
            key,
            PendingEntry {
                key,
                flags: PENDING_FLAG_PREFETCH,
                readiness_mask: 0,
            },
        );
    }

    pub(super) fn is_prefetch_reading_page(
        &self,
        candidate: ResourcePageKey,
        incoming: ResourcePageKey,
    ) -> bool {
        let incoming_reading = ResourcePageKey {
            source: incoming.source,
            page_index: incoming.page_index.wrapping_sub(1),
        };
        if candidate == incoming_reading {
            return true;
        }
        if self.prefetch_keys.is_empty() {
            return false;
        }
        self.is_pending_prefetch(ResourcePageKey {
            source: candidate.source,
            page_index: candidate.page_index.wrapping_add(1),
        })
    }

    pub(super) fn unpinned_victim_for_prefetch(&self, incoming: ResourcePageKey) -> Option<usize> {
        let mut cursor = self.unpinned_head;
        while cursor != LRU_NONE {
            let index = usize::from(cursor);
            #[cfg(test)]
            self.victim_scan_count
                .set(self.victim_scan_count.get().saturating_add(1));
            let CacheSlot::Occupied {
                page,
                pinned: 0,
                lru_next,
                ..
            } = &self.cache[index]
            else {
                break;
            };
            if page
                .key
                .is_some_and(|candidate| !self.is_prefetch_reading_page(candidate, incoming))
            {
                return Some(index);
            }
            cursor = *lru_next;
        }
        None
    }

    pub(super) fn has_unpinned_victims_for_prefetch(
        &self,
        incoming: ResourcePageKey,
        needed: usize,
    ) -> bool {
        if needed == 0 {
            return true;
        }
        if self.unpinned_count < needed {
            return false;
        }
        // At most `1 + prefetch_keys.len()` cached pages can be reading pages for
        // active/incoming prefetches; if unpinned headroom exceeds that, we have
        // enough victims in O(1) without touching a single cache slot.
        let max_reading = self.prefetch_keys.len().saturating_add(1);
        if self.unpinned_count.saturating_sub(max_reading) >= needed {
            return true;
        }
        let mut found = 0usize;
        let mut cursor = self.unpinned_head;
        while cursor != LRU_NONE {
            let index = usize::from(cursor);
            #[cfg(test)]
            self.victim_scan_count
                .set(self.victim_scan_count.get().saturating_add(1));
            let CacheSlot::Occupied {
                page,
                pinned: 0,
                lru_next,
                ..
            } = &self.cache[index]
            else {
                break;
            };
            if page
                .key
                .is_some_and(|candidate| !self.is_prefetch_reading_page(candidate, incoming))
            {
                found += 1;
                if found >= needed {
                    return true;
                }
            }
            cursor = *lru_next;
        }
        false
    }

    /// Service one exact lookahead. The complete current window must be pinned
    /// before a caller offers additional retained extents to make one vacancy.
    pub(crate) fn prewarm_fade_extent(
        &mut self,
        extent: crate::StreamResourceExtent,
        retained: Option<&[&[crate::StreamResourceExtent]]>,
        revision: u64,
    ) -> bool {
        let key = ResourcePageKey {
            source: extent.source,
            page_index: extent.page_index,
        };
        let ready = self.is_pending_prefetch(key)
            && self.ready_rx.peek().is_ok_and(|page| page.key == Some(key));
        if (!ready && self.demand_pending_count != 0)
            || (self.cache_count >= self.max_cached_pages
                && retained.is_none_or(|extents| !self.reclaim_fade_victim(extents)))
        {
            return false;
        }
        if ready {
            self.pump_ready(1);
            return self.has_extent(extent);
        }
        let was_pending = self.is_pending_prefetch(key);
        self.prefetch(key);
        if !was_pending && self.is_pending_prefetch(key) {
            self.outgoing_prefetch_revision = Some((key, revision));
        }
        false
    }

    pub(super) fn reclaim_fade_victim(
        &mut self,
        retained: &[&[crate::StreamResourceExtent]],
    ) -> bool {
        let mut victim = None;
        let mut cursor = self.unpinned_head;
        while cursor != LRU_NONE {
            let index = usize::from(cursor);
            let CacheSlot::Occupied {
                page,
                pinned: 0,
                lru_next,
                ..
            } = &self.cache[index]
            else {
                break;
            };
            if page.key.is_some_and(|key| {
                !retained.iter().any(|extents| {
                    extents
                        .binary_search_by_key(&(key.source, key.page_index), |extent| {
                            (extent.source, extent.page_index)
                        })
                        .is_ok()
                })
            }) {
                victim = Some(index);
                break;
            }
            cursor = *lru_next;
        }
        let Some(index) = victim else { return false };
        let Some((page, _)) = self.cache_remove(index) else {
            return false;
        };
        self.return_buffer(page);
        self.flush_held_returns();
        true
    }

    pub(super) fn unpinned_victim_except(&self, keep: ResourcePageKey) -> Option<usize> {
        let mut cursor = self.unpinned_head;
        while cursor != LRU_NONE {
            let index = usize::from(cursor);
            #[cfg(test)]
            self.victim_scan_count
                .set(self.victim_scan_count.get().saturating_add(1));
            let CacheSlot::Occupied {
                page,
                pinned: 0,
                lru_next,
                ..
            } = &self.cache[index]
            else {
                break;
            };
            if page.key != Some(keep) {
                return Some(index);
            }
            cursor = *lru_next;
        }
        None
    }
}
