//! `MediaPages` trait implementation, open-addressing hash helpers, and footprint accounting.

use super::{CacheSlot, Endpoint, PageBuffer, PendingSlot};
use crate::types::ResourcePageKey;
use hex_engine::{
    BorrowedMediaPage, BorrowedScalarPage, MediaPages, ScalarSourceKey, StreamResourceKey,
    StreamSourceKey,
};
use std::hash::{Hash, Hasher};

impl MediaPages for Endpoint {
    fn page(&mut self, key: StreamSourceKey, page_index: u64) -> Option<BorrowedMediaPage<'_>> {
        let key = ResourcePageKey {
            source: key.into(),
            page_index,
        };
        if let Some(slot) = self.cache_lookup(key) {
            self.lru_touch(slot);
            if let CacheSlot::Occupied { page, .. } = &self.cache[slot] {
                return Some(BorrowedMediaPage {
                    page_index,
                    frames: &page.frames[..page.valid_frames],
                });
            }
        }
        self.misses = self.misses.saturating_add(1);
        None
    }

    fn request_page(&mut self, key: StreamSourceKey, page_index: u64) {
        let key = ResourcePageKey {
            source: key.into(),
            page_index,
        };
        self.queue_demand(key);
    }

    fn prefetch_page(&mut self, key: StreamSourceKey, page_index: u64) {
        self.prefetch(ResourcePageKey {
            source: key.into(),
            page_index,
        });
    }
    fn scalar_page(
        &mut self,
        key: ScalarSourceKey,
        page_index: u64,
    ) -> Option<BorrowedScalarPage<'_>> {
        let resource = ResourcePageKey {
            source: key.into(),
            page_index,
        };
        if let Some(slot) = self.cache_lookup(resource) {
            self.lru_touch(slot);
            if let CacheSlot::Occupied { page, .. } = &self.cache[slot]
                && let Some(payload) = page.scalar.as_deref()
            {
                return Some(BorrowedScalarPage {
                    key,
                    page_index,
                    values: &payload.values[..page.valid_frames],
                    coverage: &payload.coverage[..page.valid_frames.div_ceil(64)],
                });
            }
        }
        self.misses = self.misses.saturating_add(1);
        None
    }
    fn request_scalar_page(&mut self, key: ScalarSourceKey, page_index: u64) {
        let key = ResourcePageKey {
            source: key.into(),
            page_index,
        };
        self.queue_demand(key);
    }
}

pub(super) fn probe_distance(home: usize, slot: usize, mask: usize) -> usize {
    slot.wrapping_sub(home) & mask
}

const FX_SEED: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
fn fx_mix(state: u64, word: u64) -> u64 {
    (state.rotate_left(5) ^ word).wrapping_mul(FX_SEED)
}

#[inline]
pub(super) fn page_slot(key: impl Into<ResourcePageKey>, mask: usize) -> usize {
    let key = key.into();
    struct FastHasher(u64);
    impl Hasher for FastHasher {
        #[inline]
        fn finish(&self) -> u64 {
            let mut h = self.0;
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            h
        }
        #[inline]
        fn write(&mut self, bytes: &[u8]) {
            let mut chunks = bytes.chunks_exact(8);
            for chunk in &mut chunks {
                let word = u64::from_ne_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                self.0 = fx_mix(self.0, word);
            }
            let rem = chunks.remainder();
            if !rem.is_empty() {
                let mut tail = 0_u64;
                for &byte in rem {
                    tail = (tail << 8) | u64::from(byte);
                }
                self.0 = fx_mix(self.0, tail);
            }
        }
        #[inline]
        fn write_u8(&mut self, i: u8) {
            self.0 = fx_mix(self.0, u64::from(i));
        }
        #[inline]
        fn write_u16(&mut self, i: u16) {
            self.0 = fx_mix(self.0, u64::from(i));
        }
        #[inline]
        fn write_u32(&mut self, i: u32) {
            self.0 = fx_mix(self.0, u64::from(i));
        }
        #[inline]
        fn write_u64(&mut self, i: u64) {
            self.0 = fx_mix(self.0, i);
        }
        #[inline]
        fn write_usize(&mut self, i: usize) {
            self.0 = fx_mix(self.0, i as u64);
        }
    }
    let mut hasher = FastHasher(0);
    key.hash(&mut hasher);
    hasher.finish() as usize & mask
}

impl Endpoint {
    pub(crate) fn data_footprint(&self) -> crate::EndpointData {
        let Self {
            cache,
            max_cached_pages: _,
            cache_count: _,
            unpinned_head: _,
            unpinned_tail: _,
            unpinned_count: _,
            pending,
            pending_mask: _,
            pending_count: _,
            demand_pending_count: _,
            prefetch_keys,
            outgoing_prefetch_revision: _,
            source_keys,
            request_tx: _,
            ready_rx: _,
            return_tx: _,
            failure_rx: _,
            held_returns,
            misses: _,
            queued_requests: _,
            prefetched_requests: _,
            coalesced_requests: _,
            rejected_requests: _,
            stale_pages: _,
            #[cfg(test)]
                cache_probe_count: _,
            #[cfg(test)]
                pending_probe_count: _,
            #[cfg(test)]
                victim_scan_count: _,
        } = self;
        crate::EndpointData {
            cache: crate::AllocationData::of::<CacheSlot>(cache.capacity()),
            pending: crate::AllocationData::of::<PendingSlot>(pending.capacity()),
            prefetch_keys: crate::AllocationData::of::<ResourcePageKey>(prefetch_keys.capacity()),
            source_keys: crate::AllocationData::of::<StreamResourceKey>(source_keys.capacity()),
            held_returns: crate::AllocationData::of::<Box<PageBuffer>>(held_returns.capacity()),
        }
    }
}
