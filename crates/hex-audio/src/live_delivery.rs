//! Fixed control credits and Copy delivery markers shared by live endpoints.
//! Terminal commands reserve independent slots for every concurrent target
//! plus two extra Release/Cancel slots beyond normal in-flight work.
pub(crate) const IN_FLIGHT: usize = 64;
pub(crate) const MAX_CONCURRENT_TARGETS: usize = hex_engine::MAX_CONCURRENT_MIXER_OVERRIDES;
pub(crate) const CAPACITY: usize = IN_FLIGHT + MAX_CONCURRENT_TARGETS + 2;
#[derive(Default)]
pub(crate) struct Credits(usize);
impl Credits {
    pub(crate) fn available(&self) -> bool {
        self.0 < IN_FLIGHT
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0 == 0
    }
    pub(crate) fn issued(&mut self) {
        self.0 += 1;
    }
    pub(crate) fn retired(&mut self) {
        self.0 = self.0.saturating_sub(1);
    }
}
pub(crate) struct Pending<R: Copy> {
    slots: [Option<(u64, R)>; CAPACITY],
    len: usize,
}
impl<R: Copy> Default for Pending<R> {
    fn default() -> Self {
        Self {
            slots: [None; CAPACITY],
            len: 0,
        }
    }
}
impl<R: Copy> Pending<R> {
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// Insert in stable ascending `due` order so heterogeneous latencies across
    /// concurrent targets never head-of-line block lower-latency receipts while
    /// preserving strict FIFO ordering for equal `due` frames.
    pub(crate) fn push(&mut self, due: u64, receipt: R) -> Result<(), R> {
        if self.len >= CAPACITY {
            return Err(receipt);
        }
        let mut insert_at = self.len;
        while insert_at > 0 {
            if let Some((prev_due, _)) = self.slots[insert_at - 1]
                && prev_due > due
            {
                insert_at -= 1;
            } else {
                break;
            }
        }
        if insert_at < self.len {
            self.slots.copy_within(insert_at..self.len, insert_at + 1);
        }
        self.slots[insert_at] = Some((due, receipt));
        self.len += 1;
        Ok(())
    }
    pub(crate) fn pop_due(&mut self, end: u64) -> Option<R> {
        if self.slots.first()?.as_ref()?.0 >= end {
            return None;
        }
        self.pop()
    }
    pub(crate) fn pop(&mut self) -> Option<R> {
        if self.len == 0 {
            return None;
        }
        let (_, receipt) = self.slots[0].take()?;
        self.slots.copy_within(1..self.len, 0);
        self.len -= 1;
        self.slots[self.len] = None;
        Some(receipt)
    }
    /// Remove every pending receipt satisfying `predicate` in FIFO order,
    /// invoking `on_removed` for each while compacting remaining entries inline.
    pub(crate) fn drain_matching(
        &mut self,
        mut predicate: impl FnMut(&R) -> bool,
        mut on_removed: impl FnMut(R),
    ) {
        let mut write = 0usize;
        for read in 0..self.len {
            let Some((due, receipt)) = self.slots[read].take() else {
                continue;
            };
            if predicate(&receipt) {
                on_removed(receipt);
            } else {
                self.slots[write] = Some((due, receipt));
                write += 1;
            }
        }
        self.len = write;
    }
}
