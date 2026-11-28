//! Open-addressed callback page cache, LRU list, victim selection, and buffer returns.

use super::*;

impl Endpoint {
    pub(super) fn cache_lookup(&self, key: impl Into<ResourcePageKey>) -> Option<usize> {
        let key = key.into();
        let mask = self.cache.len() - 1;
        let mut slot = page_slot(key, mask);
        for _ in 0..self.cache.len() {
            #[cfg(test)]
            self.cache_probe_count
                .set(self.cache_probe_count.get().saturating_add(1));
            match &self.cache[slot] {
                CacheSlot::Occupied { page, .. } if page.key == Some(key) => return Some(slot),
                CacheSlot::Occupied { .. } => slot = (slot + 1) & mask,
                CacheSlot::Empty => return None,
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn insert_ready(&mut self, page: Box<PageBuffer>) -> bool {
        self.insert_ready_with_mask(page, 0)
    }
    #[cfg(test)]
    pub(super) fn insert_ready_with_mask(
        &mut self,
        page: Box<PageBuffer>,
        pending_mask: u8,
    ) -> bool {
        self.insert_ready_with_mask_keeping(page, pending_mask, None)
    }
    pub(super) fn insert_ready_with_mask_keeping(
        &mut self,
        page: Box<PageBuffer>,
        pending_mask: u8,
        keep: Option<ResourcePageKey>,
    ) -> bool {
        let Some(key) = page.key else {
            self.stale_pages = self.stale_pages.saturating_add(1);
            self.return_buffer(page);
            return false;
        };
        if let Some(index) = self.cache_lookup(key) {
            // Installed pages retain their original owner. A pending-only page
            // has no receipt or borrowed consumer, so a strictly longer decode
            // may replace it only if it covers every existing pending role.
            let refuse = match &self.cache[index] {
                CacheSlot::Occupied {
                    page: old, pinned, ..
                } => {
                    let pending = *pinned & PENDING_PINS;
                    *pinned & INSTALLED_PINS != 0
                        || (pending != 0
                            && (page.valid_frames <= old.valid_frames
                                || pending_mask & pending != pending))
                }
                CacheSlot::Empty => true,
            };
            if refuse {
                self.return_buffer(page);
                return false;
            }
            let was_unpinned = matches!(self.cache[index], CacheSlot::Occupied { pinned: 0, .. });
            if was_unpinned {
                self.lru_unlink(index);
            }
            let old = std::mem::replace(
                &mut self.cache[index],
                CacheSlot::Occupied {
                    page,
                    pinned: pending_mask,
                    lru_prev: LRU_NONE,
                    lru_next: LRU_NONE,
                },
            );
            let mut merged_pinned = pending_mask;
            if let CacheSlot::Occupied { page, pinned, .. } = old {
                if let CacheSlot::Occupied {
                    pinned: current, ..
                } = &mut self.cache[index]
                {
                    *current |= pinned;
                    merged_pinned = *current;
                }
                self.return_buffer(page);
            }
            if merged_pinned == 0 {
                self.lru_push_mru(index);
            }
            return true;
        }
        if self.cache_count >= self.max_cached_pages {
            let victim = if let Some(keep) = keep {
                self.unpinned_victim_except(keep)
            } else {
                self.unpinned_victim()
            };
            let Some(index) = victim else {
                self.return_buffer(page);
                return false;
            };
            if let Some((page, _pinned)) = self.cache_remove(index) {
                self.return_buffer(page);
            }
        }
        let Some(index) = self.cache_insertion_slot(key) else {
            self.return_buffer(page);
            return false;
        };
        self.cache[index] = CacheSlot::Occupied {
            page,
            pinned: pending_mask,
            lru_prev: LRU_NONE,
            lru_next: LRU_NONE,
        };
        self.cache_count += 1;
        if pending_mask == 0 {
            self.lru_push_mru(index);
        }
        true
    }

    pub(super) fn lru_push_mru(&mut self, index: usize) {
        let idx = index as u16;
        let prev = self.unpinned_tail;
        if let CacheSlot::Occupied {
            lru_prev, lru_next, ..
        } = &mut self.cache[index]
        {
            *lru_prev = prev;
            *lru_next = LRU_NONE;
        }
        if prev != LRU_NONE {
            if let CacheSlot::Occupied { lru_next, .. } = &mut self.cache[usize::from(prev)] {
                *lru_next = idx;
            }
        } else {
            self.unpinned_head = idx;
        }
        self.unpinned_tail = idx;
        self.unpinned_count += 1;
    }

    pub(super) fn lru_unlink(&mut self, index: usize) {
        let (prev, next) = match &mut self.cache[index] {
            CacheSlot::Occupied {
                lru_prev, lru_next, ..
            } => {
                let pair = (*lru_prev, *lru_next);
                *lru_prev = LRU_NONE;
                *lru_next = LRU_NONE;
                pair
            }
            CacheSlot::Empty => return,
        };
        if prev != LRU_NONE {
            if let CacheSlot::Occupied { lru_next, .. } = &mut self.cache[usize::from(prev)] {
                *lru_next = next;
            }
        } else {
            self.unpinned_head = next;
        }
        if next != LRU_NONE {
            if let CacheSlot::Occupied { lru_prev, .. } = &mut self.cache[usize::from(next)] {
                *lru_prev = prev;
            }
        } else {
            self.unpinned_tail = prev;
        }
        self.unpinned_count = self.unpinned_count.saturating_sub(1);
    }

    pub(super) fn lru_touch(&mut self, index: usize) {
        if !matches!(self.cache[index], CacheSlot::Occupied { pinned: 0, .. })
            || self.unpinned_tail == index as u16
        {
            return;
        }
        self.lru_unlink(index);
        self.lru_push_mru(index);
    }

    pub(super) fn lru_relocate(&mut self, new_index: usize) {
        let (prev, next) = match self.cache[new_index] {
            CacheSlot::Occupied {
                pinned: 0,
                lru_prev,
                lru_next,
                ..
            } => (lru_prev, lru_next),
            _ => return,
        };
        let new_u16 = new_index as u16;
        if prev != LRU_NONE {
            if let CacheSlot::Occupied { lru_next, .. } = &mut self.cache[usize::from(prev)] {
                *lru_next = new_u16;
            }
        } else {
            self.unpinned_head = new_u16;
        }
        if next != LRU_NONE {
            if let CacheSlot::Occupied { lru_prev, .. } = &mut self.cache[usize::from(next)] {
                *lru_prev = new_u16;
            }
        } else {
            self.unpinned_tail = new_u16;
        }
    }

    pub(super) fn cache_remove(&mut self, index: usize) -> Option<(Box<PageBuffer>, u8)> {
        let mask = self.cache.len() - 1;
        if matches!(self.cache[index], CacheSlot::Occupied { pinned: 0, .. }) {
            self.lru_unlink(index);
        }
        let removed = std::mem::replace(&mut self.cache[index], CacheSlot::Empty);
        let CacheSlot::Occupied { page, pinned, .. } = removed else {
            return None;
        };
        self.cache_count = self.cache_count.saturating_sub(1);
        let mut hole = index;
        let mut scan = (hole + 1) & mask;
        for _ in 0..self.cache.len().saturating_sub(1) {
            let CacheSlot::Occupied {
                page: following, ..
            } = &self.cache[scan]
            else {
                break;
            };
            let Some(key) = following.key else {
                scan = (scan + 1) & mask;
                continue;
            };
            let home = page_slot(key, mask);
            if probe_distance(home, hole, mask) < probe_distance(home, scan, mask) {
                self.cache[hole] = std::mem::replace(&mut self.cache[scan], CacheSlot::Empty);
                self.lru_relocate(hole);
                hole = scan;
            }
            scan = (scan + 1) & mask;
        }
        Some((page, pinned))
    }

    pub(super) fn cache_insertion_slot(&self, key: impl Into<ResourcePageKey>) -> Option<usize> {
        let key = key.into();
        let mask = self.cache.len() - 1;
        let mut slot = page_slot(key, mask);
        for _ in 0..self.cache.len() {
            match &self.cache[slot] {
                CacheSlot::Occupied { .. } => slot = (slot + 1) & mask,
                CacheSlot::Empty => return Some(slot),
            }
        }
        None
    }

    pub(super) fn unpinned_victim(&mut self) -> Option<usize> {
        #[cfg(test)]
        self.victim_scan_count
            .set(self.victim_scan_count.get().saturating_add(1));
        (self.unpinned_head != LRU_NONE).then_some(usize::from(self.unpinned_head))
    }

    pub(super) fn return_buffer(&mut self, page: Box<PageBuffer>) {
        match self.return_tx.push(page) {
            Ok(()) => {}
            Err(PushError::Full(page)) => {
                self.held_returns.push(page);
            }
        }
    }

    pub(super) fn flush_held_returns(&mut self) {
        while !self.held_returns.is_empty() {
            let Some(page) = self.held_returns.pop() else {
                break;
            };
            match self.return_tx.push(page) {
                Ok(()) => {}
                Err(PushError::Full(page)) => {
                    self.held_returns.push(page);
                    break;
                }
            }
        }
    }
}
