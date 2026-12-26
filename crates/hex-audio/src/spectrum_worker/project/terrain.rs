//! Optional control-side master history fed after the existing capture handoff.
use std::sync::{Arc, Mutex, Weak};

const CAPACITY: usize = 32_768;
type Frame = [f32; 2];

struct Pending {
    generation: u64,
    next: Option<u64>,
    gap: bool,
    samples: Vec<Frame>,
}

/// A single, display-owned subscription. Dropping it stops copying samples.
/// No subscription or sample buffer is owned by the realtime callback.
pub struct TerrainTap(Arc<Mutex<Pending>>);

#[derive(Default)]
pub(super) struct TerrainSender(Weak<Mutex<Pending>>);

impl TerrainSender {
    pub fn subscribe(&mut self, generation: u64) -> TerrainTap {
        let shared = Arc::new(Mutex::new(Pending {
            generation,
            next: None,
            gap: false,
            samples: Vec::with_capacity(CAPACITY),
        }));
        self.0 = Arc::downgrade(&shared);
        TerrainTap(shared)
    }

    pub fn push(&self, generation: u64, sequence: u64, master: &[Frame]) {
        let Some(shared) = self.0.upgrade() else {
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
        let mut pending = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::swap(destination, &mut pending.samples);
        std::mem::take(&mut pending.gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_continuous_suffix_from_the_subscribed_project_is_visible() {
        let mut sender = TerrainSender::default();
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
        assert!(sender.0.upgrade().is_none());
    }
}
