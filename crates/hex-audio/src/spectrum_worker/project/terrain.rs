//! Optional control-side master history fed after the existing capture handoff.
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

const CAPACITY: usize = 32_768;
type Frame = [f32; 2];

struct Pending {
    generation: u64,
    next: Option<u64>,
    gap: bool,
    samples: Vec<Frame>,
}

type SharedBatch = Mutex<Pending>;

/// A single, display-owned subscription. Dropping it stops copying samples.
/// No subscription or sample buffer is owned by the realtime callback.
pub struct TerrainTap(Arc<SharedBatch>);

#[derive(Default)]
pub(super) struct TerrainSender(OnceLock<Mutex<Weak<SharedBatch>>>);

impl TerrainSender {
    pub fn subscribe(&self, generation: u64) -> TerrainTap {
        // Some platforms allocate the native mutex on first use. Both locks
        // must be initialized by the subscriber before the worker sees them.
        let shared = Arc::new(Mutex::new(Pending {
            generation,
            next: None,
            gap: false,
            samples: Vec::new(),
        }));
        shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .samples
            .reserve_exact(CAPACITY);
        let slot = self.0.get_or_init(|| {
            let slot = Mutex::new(Weak::new());
            drop(slot.lock().unwrap_or_else(PoisonError::into_inner));
            slot
        });
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&shared);
        TerrainTap(shared)
    }

    pub fn push(&self, generation: u64, sequence: u64, master: &[Frame]) {
        let Some(shared) = self
            .0
            .get()
            .and_then(|slot| slot.try_lock().ok()?.upgrade())
        else {
            return;
        };
        // Never delay analysis. The next sequence exposes a missed packet.
        let Ok(mut pending) = shared.try_lock() else {
            return;
        };
        if generation != pending.generation {
            return;
        }
        if pending.next != Some(sequence) || pending.samples.len() + master.len() > CAPACITY {
            pending.samples.clear();
            pending.gap = true;
        }
        pending.next = sequence.checked_add(1);
        pending.samples.extend_from_slice(master);
    }
}

impl TerrainTap {
    /// Replace the previous batch. True means the first frame starts a new
    /// history after subscription, a capture gap or consumer overrun.
    pub fn drain(&self, destination: &mut Vec<Frame>) -> bool {
        destination.clear();
        if destination.capacity() < CAPACITY {
            destination.reserve_exact(CAPACITY);
        }
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::swap(destination, &mut pending.samples);
        std::mem::take(&mut pending.gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "allocation-probe")]
    #[test]
    fn first_worker_packet_needs_no_setup_with_or_without_a_subscriber() {
        let sender = TerrainSender::default();
        let input = [[0.5, -0.5]; 128];
        let inactive = allocation_counter::measure(|| sender.push(3, 0, &input));
        let tap = sender.subscribe(3);
        let first = allocation_counter::measure(|| sender.push(3, 0, &input));
        let mut received = Vec::new();
        assert!(tap.drain(&mut received));
        assert_eq!(received, input);
        for info in [inactive, first] {
            assert_eq!(
                (
                    info.count_total,
                    info.bytes_total,
                    info.count_current,
                    info.bytes_current
                ),
                (0, 0, 0, 0)
            );
        }
    }

    #[test]
    fn only_a_continuous_suffix_from_the_subscribed_project_is_visible() {
        let sender = TerrainSender::default();
        let receiver = sender.subscribe(3);
        let mut data = Vec::new();
        let frame = [0.25, -0.75];
        sender.push(3, 5, &[frame; 20]);
        sender.push(3, 6, &[frame; 64]);
        assert!(receiver.drain(&mut data));
        assert_eq!(data, [frame; 84]);
        sender.push(3, 7, &[frame]);
        assert!(!receiver.drain(&mut data));
        assert_eq!(data, [frame]);
        sender.push(3, 9, &[frame; 4]);
        assert!(receiver.drain(&mut data));
        for n in 10..=10 + CAPACITY / 256 {
            sender.push(3, n as u64, &[frame; 256]);
        }
        assert!(receiver.drain(&mut data));
        assert_eq!(data.len(), 256);
        sender.push(4, 150, &[frame]);
        receiver.drain(&mut data);
        assert!(data.is_empty());
        drop(receiver);
        assert!(sender.0.get().unwrap().lock().unwrap().upgrade().is_none());
    }
}
