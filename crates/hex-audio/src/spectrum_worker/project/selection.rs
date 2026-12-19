//! Project spectrum selection payload, atomic mailbox, and published frame slice.

use super::super::{ANALYSIS_INTERVAL, DISPLAY_STALE_AFTER, SpectrumFrame};
use super::{
    MAX_PROJECT_TRACKS, MainInsight, PROJECT_DISPLAY_STALE_AFTER, PROJECT_FAST_ANALYSIS_INTERVAL,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectSelection {
    pub token: u64,
    // Stable across track clicks, renewed after clear or output context change.
    pub(super) stream_token: u64,
    pub generation: u64,
    pub activation_floor: u64,
    pub sample_rate_hz: u32,
    pub(super) count: usize,
    pub(super) tracks: [u64; MAX_PROJECT_TRACKS],
    pub active: bool,
}
impl Default for ProjectSelection {
    fn default() -> Self {
        Self {
            token: 0,
            stream_token: 0,
            generation: 0,
            activation_floor: 0,
            sample_rate_hz: 0,
            count: 0,
            tracks: [0; MAX_PROJECT_TRACKS],
            active: false,
        }
    }
}
impl ProjectSelection {
    /// Validated control-side selection payload; the publisher assigns its
    /// nonwrapping token. This value is data, not a native ownership receipt.
    pub fn new(
        tracks: &[u64],
        generation: u64,
        floor: u64,
        rate: u32,
    ) -> Result<Self, &'static str> {
        if tracks.len() > MAX_PROJECT_TRACKS
            || tracks.contains(&0)
            || !tracks.windows(2).all(|p| p[0] < p[1])
            || floor == 0
            || !hex_lattice_contract::is_supported_device_sample_rate(rate)
        {
            return Err("invalid project spectrum selection");
        }
        let mut selection = Self {
            generation,
            activation_floor: floor,
            sample_rate_hz: rate,
            count: tracks.len(),
            active: true,
            ..Default::default()
        };
        selection.tracks[..tracks.len()].copy_from_slice(tracks);
        Ok(selection)
    }
    /// At most 60/30/10/5 Hz for up to 8/32/128/256 selected tracks. Every layer
    /// shares the same actual sample window; increasing selection never drops one.
    pub fn analysis_interval(&self) -> Duration {
        if self.count <= 8 {
            PROJECT_FAST_ANALYSIS_INTERVAL
        } else if self.count <= 32 {
            ANALYSIS_INTERVAL
        } else if self.count <= 128 {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(200)
        }
    }
    pub fn stale_after(&self) -> Duration {
        if self.count <= 32 {
            DISPLAY_STALE_AFTER
        } else if self.count <= 128 {
            Duration::from_millis(250)
        } else {
            PROJECT_DISPLAY_STALE_AFTER
        }
    }
    /// Same continuous master/reference capture. Selected layers still require
    /// the exact selection, including its publication token.
    pub(crate) fn same_stream(&self, other: &Self) -> bool {
        self.active
            && other.active
            && self.stream_token != 0
            && self.stream_token == other.stream_token
            && self.generation == other.generation
            && self.sample_rate_hz == other.sample_rate_hz
    }

    pub fn tracks(&self) -> &[u64] {
        &self.tracks[..self.count]
    }
    pub fn layer_count(&self) -> usize {
        self.count + 1
    }
}

/// One writer, bounded one-attempt readers; atomic fields avoid data races even
/// when a selection changes during a callback. Odd/changed snapshots refuse.
pub(crate) struct ProjectSelectionMailbox {
    pub(super) version: AtomicU64,
    stream_token: AtomicU64,
    generation: AtomicU64,
    floor: AtomicU64,
    rate: AtomicU32,
    count: AtomicUsize,
    tracks: [AtomicU64; MAX_PROJECT_TRACKS],
    active: AtomicBool,
}
impl Default for ProjectSelectionMailbox {
    fn default() -> Self {
        Self {
            version: AtomicU64::new(0),
            stream_token: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            floor: AtomicU64::new(0),
            rate: AtomicU32::new(0),
            count: AtomicUsize::new(0),
            tracks: std::array::from_fn(|_| AtomicU64::new(0)),
            active: AtomicBool::new(false),
        }
    }
}
impl ProjectSelectionMailbox {
    pub(crate) fn token(&self) -> u64 {
        self.version.load(SeqCst)
    }
    pub(crate) fn read(&self) -> Option<ProjectSelection> {
        self.read_using(|id| id.load(SeqCst))
    }
    // Generic load seam lets tests count actual atomic reads without adding
    // counters, storage or synchronization to the callback.
    pub(super) fn read_using(
        &self,
        mut load: impl FnMut(&AtomicU64) -> u64,
    ) -> Option<ProjectSelection> {
        let token = self.token();
        if token == 0 || !token.is_multiple_of(2) {
            return None;
        }
        let count = self.count.load(SeqCst);
        if count > MAX_PROJECT_TRACKS {
            return None;
        }
        let mut tracks = [0; MAX_PROJECT_TRACKS];
        for (target, source) in tracks[..count].iter_mut().zip(&self.tracks[..count]) {
            *target = load(source);
        }
        let selection = ProjectSelection {
            token,
            stream_token: self.stream_token.load(SeqCst),
            generation: self.generation.load(SeqCst),
            activation_floor: self.floor.load(SeqCst),
            sample_rate_hz: self.rate.load(SeqCst),
            count,
            tracks,
            active: self.active.load(SeqCst),
        };
        (self.token() == token).then_some(selection)
    }
    pub(crate) fn select(
        &self,
        tracks: &[u64],
        generation: u64,
        floor: u64,
        rate: u32,
    ) -> Result<ProjectSelection, &'static str> {
        if tracks.len() > MAX_PROJECT_TRACKS
            || tracks.contains(&0)
            || !tracks.windows(2).all(|p| p[0] < p[1])
            || floor == 0
            || !hex_lattice_contract::is_supported_device_sample_rate(rate)
        {
            return Err("invalid project spectrum selection");
        }
        let current = self
            .read()
            .filter(|s| s.active && s.generation == generation && s.sample_rate_hz == rate);
        if let Some(selection) = current
            && selection.tracks() == tracks
        {
            return Ok(selection);
        }
        let mut selection = ProjectSelection {
            stream_token: current.map_or(0, |s| s.stream_token),
            generation,
            activation_floor: floor,
            sample_rate_hz: rate,
            count: tracks.len(),
            active: true,
            ..Default::default()
        };
        selection.tracks[..tracks.len()].copy_from_slice(tracks);
        self.publish(selection)
    }
    pub(crate) fn clear(&self) -> Result<(), &'static str> {
        if self.read().is_some_and(|s| !s.active) {
            return Ok(());
        }
        self.publish(ProjectSelection::default()).map(|_| ())
    }
    fn publish(&self, mut selection: ProjectSelection) -> Result<ProjectSelection, &'static str> {
        let token = self.token();
        let Some(next) = token.checked_add(2).filter(|_| token.is_multiple_of(2)) else {
            if token >= u64::MAX - 1 {
                self.active.store(false, SeqCst);
                self.version.store(u64::MAX, SeqCst);
            }
            return Err("project spectrum selection exhausted");
        };
        self.version
            .compare_exchange(token, token + 1, SeqCst, SeqCst)
            .map_err(|_| "project spectrum selection busy")?;
        if selection.active && selection.stream_token == 0 {
            selection.stream_token = next;
        }
        self.stream_token.store(selection.stream_token, SeqCst);
        self.generation.store(selection.generation, SeqCst);
        self.floor.store(selection.activation_floor, SeqCst);
        self.rate.store(selection.sample_rate_hz, SeqCst);
        self.count.store(selection.count, SeqCst);
        for (to, from) in self.tracks.iter().zip(selection.tracks().iter().copied()) {
            to.store(from, SeqCst);
        }
        self.active.store(selection.active, SeqCst);
        selection.token = next;
        self.version.store(next, SeqCst);
        Ok(selection)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PublishedProjectSpectrum {
    pub selection: ProjectSelection,
    pub applied_revision: u64,
    pub captured_at: Instant,
    pub processed_at: Instant,
    /// Shared immutable slice sized to `selection.layer_count()` when produced
    /// by the worker, so steady-state reader clones never copy frame payloads.
    pub frames: Arc<[SpectrumFrame]>,
    /// Shared immutable Main multiband waveform history and stereo field snapshot.
    pub main_insight: Arc<MainInsight>,
    /// Shared immutable reference track spectrum frame when the reference player is active.
    pub reference_frame: Option<Arc<SpectrumFrame>>,
    /// Shared immutable reference track multiband waveform and stereo insight
    /// snapshot when the reference player is active.
    pub reference_insight: Option<Arc<MainInsight>>,
    /// Live ITU-R BS.1770-4 short-term LUFS of the reference player when active.
    pub reference_lufs: Option<f32>,
}
impl PublishedProjectSpectrum {
    /// Master first, followed by one independent layer per sorted selected ID.
    pub fn frames(&self) -> &[SpectrumFrame] {
        self.frames
            .get(..self.selection.layer_count())
            .unwrap_or(&self.frames)
    }
    /// Only master and reference data can bridge a pending track change.
    pub fn can_bridge_selection(&self, desired: &ProjectSelection, now: Instant) -> bool {
        self.selection.token != desired.token
            && self.selection.same_stream(desired)
            && self.is_fresh_at(now)
    }

    pub fn is_fresh_at(&self, now: Instant) -> bool {
        now.checked_duration_since(self.captured_at)
            .is_some_and(|age| age <= self.selection.stale_after())
    }
}
