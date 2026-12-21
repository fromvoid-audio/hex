use crate::Invalid;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
const GIB: usize = 1 << 30;
pub(super) const RETAINED_LIMIT: usize = if usize::BITS > 32 {
    (4_u64 << 30) as usize
} else {
    GIB
};

// Leave headroom for originals, concurrent graphs, plug-ins and other apps.
// These are admission ceilings. No allocation is made until a buffer is needed.
fn retained_limit_for_ram(ram: u64) -> usize {
    (ram / 8).clamp(GIB as u64, RETAINED_LIMIT as u64) as usize
}

/// Process-wide derived PCM allowance. Query only on control threads.
/// Keep it stable while active, pending and retiring revisions share charges.
pub fn retained_audio_limit_bytes() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        let mut system = sysinfo::System::new();
        system.refresh_memory_specifics(sysinfo::MemoryRefreshKind::new().with_ram());
        retained_limit_for_ram(system.total_memory())
    })
}

#[derive(Debug)]
pub(super) struct Budget {
    used: AtomicUsize,
    limit: usize,
}
impl Budget {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            used: AtomicUsize::new(0),
            limit,
        }
    }
    pub(super) fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
    pub(super) fn reserve(self: &Arc<Self>, bytes: usize) -> Result<Reservation, Invalid> {
        self.used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= self.limit)
            })
            .map_err(|_| Invalid("derived audio exceeds the available retained-buffer budget"))?;
        Ok(Reservation {
            budget: Arc::clone(self),
            bytes,
        })
    }
}
#[derive(Debug)]
pub(crate) struct Reservation {
    budget: Arc<Budget>,
    bytes: usize,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
pub(super) fn production_budget() -> Arc<Budget> {
    static BUDGET: OnceLock<Arc<Budget>> = OnceLock::new();
    Arc::clone(BUDGET.get_or_init(|| Arc::new(Budget::new(retained_audio_limit_bytes()))))
}

#[test]
fn edit_memory_scales_without_preallocating_or_relaxing_live_owner_accounting() {
    const GIB: u64 = 1 << 30;
    for (ram, expected) in [(0, 1), (4, 1), (8, 1), (16, 2), (24, 3), (64, 4)] {
        let bytes = retained_limit_for_ram(ram * GIB);
        assert_eq!(bytes as u64, (expected * GIB).min(RETAINED_LIMIT as u64));
        let budget = Arc::new(Budget::new(bytes));
        let active = budget.reserve(bytes / 2).unwrap();
        let pending = budget.reserve(bytes / 2).unwrap();
        assert!(budget.reserve(1).is_err());
        drop(active);
        assert_eq!(budget.used(), bytes / 2);
        drop(pending);
        assert_eq!(budget.used(), 0);
    }
}
