//! Optional control-side master history fed after the existing capture handoff.
use super::{MAX_PROJECT_TRACKS, ProjectSelection};
use crate::spectrum::{FFT_SIZE, SpectrumFrame};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

const CAPACITY: usize = 32_768;
type Frame = [f32; 2];

struct Pending {
    generation: u64,
    next: Option<u64>,
    gap: bool,
    samples: Vec<Frame>,
    end: u64,
    token: u64,
    layers: Option<TerrainLayers>,
}

type SharedBatch = Mutex<Pending>;

/// A single, display-owned subscription. Dropping it stops copying samples.
/// No subscription or sample buffer is owned by the realtime callback.
pub struct TerrainTap(Arc<SharedBatch>);

/// The latest completed analysis of one selection. Frame storage is shared
/// with the project display, so a slow reader retains at most one result.
pub struct TerrainLayers {
    selection: ProjectSelection,
    frames: Arc<[SpectrumFrame]>,
    center: u64,
    route_delays: [u32; MAX_PROJECT_TRACKS],
}

impl TerrainLayers {
    /// Stable track ID, analysis center in master frames since the last gap,
    /// and the measured post-fader spectrum. A delayed center can be in flight.
    pub fn tracks(&self) -> impl Iterator<Item = (u64, u64, &SpectrumFrame)> {
        self.selection
            .tracks()
            .iter()
            .zip(self.frames.iter().skip(1))
            .zip(&self.route_delays)
            .map(|((&id, frame), &delay)| (id, self.center.saturating_add(u64::from(delay)), frame))
    }
}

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
            end: 0,
            token: 0,
            layers: None,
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

    fn subscriber(&self) -> Option<Arc<SharedBatch>> {
        self.0
            .get()
            .and_then(|slot| slot.try_lock().ok()?.upgrade())
    }

    pub fn publish(
        &self,
        sequence: u64,
        selection: &ProjectSelection,
        frames: &Arc<[SpectrumFrame]>,
        route_delays: &[u32; MAX_PROJECT_TRACKS],
        main_latency: u32,
    ) {
        if selection.tracks().is_empty() {
            return;
        }
        let Some(shared) = self.subscriber() else {
            return;
        };
        let Ok(mut pending) = shared.try_lock() else {
            return;
        };
        // A subscriber may have joined or missed a packet during analysis.
        if pending.generation != selection.generation
            || pending.token != selection.token
            || pending.next != sequence.checked_add(1)
            || pending.end < FFT_SIZE as u64
        {
            return;
        }
        pending.layers = Some(TerrainLayers {
            selection: *selection,
            frames: Arc::clone(frames),
            center: (pending.end - FFT_SIZE as u64 / 2).saturating_add(u64::from(main_latency)),
            route_delays: *route_delays,
        });
    }

    pub fn push(&self, selection: &ProjectSelection, sequence: u64, master: &[Frame]) {
        let Some(shared) = self.subscriber() else {
            return;
        };
        // Never delay analysis. The next sequence exposes a missed packet.
        let Ok(mut pending) = shared.try_lock() else {
            return;
        };
        if selection.generation != pending.generation {
            return;
        }
        if pending.next != Some(sequence) || pending.samples.len() + master.len() > CAPACITY {
            pending.samples.clear();
            pending.gap = true;
            pending.end = 0;
            pending.layers = None;
        }
        if pending.token != selection.token {
            pending.token = selection.token;
            pending.layers = None;
        }
        pending.end = pending.end.saturating_add(master.len() as u64);
        pending.next = sequence.checked_add(1);
        pending.samples.extend_from_slice(master);
    }
}

impl TerrainTap {
    /// Replace the previous batch. True means the first frame starts a new
    /// history after subscription, a capture gap or consumer overrun.
    pub fn drain(&self, destination: &mut Vec<Frame>) -> bool {
        self.drain_layers(destination).0
    }

    /// As with [Self::drain], also taking the newest measured selection once.
    pub fn drain_layers(&self, destination: &mut Vec<Frame>) -> (bool, Option<TerrainLayers>) {
        destination.clear();
        if destination.capacity() < CAPACITY {
            destination.reserve_exact(CAPACITY);
        }
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::swap(destination, &mut pending.samples);
        (std::mem::take(&mut pending.gap), pending.layers.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_follow_the_master_clock_and_never_cross_a_selection_or_gap() {
        let sender = TerrainSender::default();
        let tap = sender.subscribe(3);
        let mut data = Vec::new();
        let mut selection = ProjectSelection::new(&[2, 9], 3, 1, 48_000).unwrap();
        selection.token = 7;
        let mut bins = vec![SpectrumFrame::silent(48_000); 3];
        bins[1].bins_dbfs[32] = -12.0;
        bins[2].bins_dbfs[32] = -25.0;
        let frames = Arc::<[_]>::from(bins);
        let mut delays = [0; MAX_PROJECT_TRACKS];
        delays[1] = 50;
        let master = vec![[0.0; 2]; FFT_SIZE];
        let center = FFT_SIZE as u64 / 2 + 20;
        sender.push(&selection, 1, &master);
        sender.publish(1, &selection, &frames, &delays, 20);
        let (gap, layers) = tap.drain_layers(&mut data);
        assert!(gap);
        let layers = layers.expect("selected spectra should accompany the master");
        let measured: Vec<_> = layers
            .tracks()
            .map(|(id, time, frame)| (id, time, frame.bins_dbfs[32]))
            .collect();
        assert_eq!(measured, [(2, center, -12.0), (9, center + 50, -25.0)]);
        assert!(tap.drain_layers(&mut data).1.is_none());

        sender.push(&selection, 2, &master);
        sender.publish(2, &selection, &frames, &delays, 20);
        let mut changed = ProjectSelection::new(&[13], 3, 1, 48_000).unwrap();
        changed.token = 8;
        sender.push(&changed, 3, &master);
        sender.publish(2, &selection, &frames, &delays, 20);
        let (gap, layers) = tap.drain_layers(&mut data);
        assert!(!gap && layers.is_none());
        assert_eq!(data.len(), 2 * FFT_SIZE);

        sender.push(&selection, 4, &master);
        sender.publish(4, &selection, &frames, &delays, 20);
        sender.push(&selection, 6, &master[..128]);
        sender.publish(6, &selection, &frames, &delays, 20);
        let (gap, layers) = tap.drain_layers(&mut data);
        assert!(gap && layers.is_none());
        sender.push(&selection, 7, &master[128..]);
        sender.publish(7, &selection, &frames, &delays, 20);
        assert_eq!(
            tap.drain_layers(&mut data)
                .1
                .unwrap()
                .tracks()
                .next()
                .unwrap()
                .1,
            center
        );
    }

    #[cfg(feature = "allocation-probe")]
    #[test]
    fn handing_off_selected_frames_only_shares_the_existing_storage() {
        let selection = ProjectSelection::new(&[2], 3, 1, 48_000).unwrap();
        let sender = TerrainSender::default();
        let frames: Arc<[_]> = vec![SpectrumFrame::silent(48_000); 2].into();
        let publish = || sender.publish(0, &selection, &frames, &[0; MAX_PROJECT_TRACKS], 0);
        let inactive = allocation_counter::measure(publish);
        assert_eq!(Arc::strong_count(&frames), 1);
        let tap = sender.subscribe(3);
        sender.push(&selection, 0, &vec![[0.0; 2]; FFT_SIZE]);
        let active = allocation_counter::measure(publish);
        assert_eq!(Arc::strong_count(&frames), 2);
        drop(tap);
        assert_eq!(Arc::strong_count(&frames), 1);
        for info in [inactive, active] {
            assert_eq!((info.count_total, info.bytes_total), (0, 0));
        }
    }

    #[cfg(feature = "allocation-probe")]
    #[test]
    fn first_worker_packet_needs_no_setup_with_or_without_a_subscriber() {
        let selection = ProjectSelection::new(&[], 3, 1, 48_000).unwrap();
        let sender = TerrainSender::default();
        let input = [[0.5, -0.5]; 128];
        let inactive = allocation_counter::measure(|| sender.push(&selection, 0, &input));
        let tap = sender.subscribe(3);
        let first = allocation_counter::measure(|| sender.push(&selection, 0, &input));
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
        let selection = ProjectSelection::new(&[], 3, 1, 48_000).unwrap();
        let other = ProjectSelection::new(&[], 4, 1, 48_000).unwrap();
        let sender = TerrainSender::default();
        let receiver = sender.subscribe(3);
        let mut data = Vec::new();
        let frame = [0.25, -0.75];
        sender.push(&selection, 5, &[frame; 20]);
        sender.push(&selection, 6, &[frame; 64]);
        assert!(receiver.drain(&mut data));
        assert_eq!(data, [frame; 84]);
        sender.push(&selection, 7, &[frame]);
        assert!(!receiver.drain(&mut data));
        assert_eq!(data, [frame]);
        sender.push(&selection, 9, &[frame; 4]);
        assert!(receiver.drain(&mut data));
        for n in 10..=10 + CAPACITY / 256 {
            sender.push(&selection, n as u64, &[frame; 256]);
        }
        assert!(receiver.drain(&mut data));
        assert_eq!(data.len(), 256);
        sender.push(&other, 150, &[frame]);
        receiver.drain(&mut data);
        assert!(data.is_empty());
        drop(receiver);
        assert!(sender.0.get().unwrap().lock().unwrap().upgrade().is_none());
    }
}
