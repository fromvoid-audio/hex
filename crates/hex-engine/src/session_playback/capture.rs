//! Bounded control plans and borrowed, transactional canonical output buffers.
#[cfg(feature = "instrument-test-support")]
pub(super) mod window_probe;

use super::{SessionPlayback, SessionPlaybackError};
use crate::{Frame, PreparedRevision};
use hex_project::{ReturnId, TrackId};
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// Selection bound, independent of the number of retained historical owners.
pub const MAX_OUTPUT_CAPTURES: usize = hex_project::MAX_TRACKS + hex_project::MAX_RETURN_TRACKS;
/// Maximum complete transaction length; internal DSP chunks remain 256 frames.
pub const MAX_OUTPUT_CAPTURE_FRAMES: usize = 16_384;

/// An original canonical owner, never a current track/bus array index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OutputCaptureId {
    Track(TrackId),
    Return(ReturnId),
}

/// Actual direct post-device/post-fader Track or Return output, PreMain bus
/// sum before serial Main processing, or Main including Returns and master gain.
/// Monitor-only audio is outside this tap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectSignal {
    Track(u64),
    Return(ReturnId),
    /// Exact pre-Main bus sum immediately before Main's serial device chain,
    /// pass delay, and master gain/pan, tagged with Main's serial latency in frames.
    PreMain {
        main_latency_frames: u32,
    },
    Master,
    /// This runtime cannot supply the requested current canonical owners.
    Unavailable,
}

/// Speculative synchronous samples. Publish only after complete rendering and
/// final caller output/context validation. Real-time observers must not allocate,
/// block, panic, retain the borrow or destroy an owner.
pub type ProjectSignalObserver<'observer> =
    dyn for<'frames> FnMut(ProjectSignal, usize, &'frames [Frame]) + 'observer;

/// Speculative contiguous Arrangement clock span, in output-frame coordinates.
pub type ProjectTimingObserver<'observer> =
    dyn FnMut(usize, u64, usize, &crate::PreparedTempoMap) + 'observer;

/// A live take borrows a reserved silent route or its exact playing clip.
/// The callback provides dry audio or the isolated generator,
/// never a post-fader mix. Use the performance clock across nested render splits.
/// Implementations must be bounded and nonblocking. Rendering may be retried
/// at the same clock position after a rejected speculative block.
pub trait RecordedTrackSource {
    fn track(&self) -> u64;
    fn is_instrument(&self) -> bool;
    /// Exact half-open performance interval in which the recorded audio
    /// replaces an Auto feed. The capture prefix and live input do not count.
    fn audio_playback_window(&self) -> Option<std::ops::Range<u64>> {
        None
    }
    /// An overdub stays attached to the original launch, even when the
    /// same clip is triggered again in a later scene.
    fn overdub_target(&self) -> Option<(hex_project::ClipId, crate::SessionMidiOrigin)> {
        None
    }
    /// Confirmed occurrences with an acknowledged end or completed pass.
    fn midi_loop(&self) -> Option<crate::midi_capture::replay::Scheduled<'_>> {
        None
    }
    fn render(&self, performance_frame: u64, dry: &mut [Frame], timing: &dyn crate::MidiTiming);
}

/// Maximum simultaneous borrowed loop owners. Control checks the same
/// limit before reserving independent recording destinations.
pub const MAX_RECORDED_TRACKS: usize = 16;

#[derive(Clone, Copy)]
pub(super) enum RecordedTracks<'a> {
    Single(&'a dyn RecordedTrackSource),
    Set(&'a [&'a dyn RecordedTrackSource]),
}

impl<'a> RecordedTracks<'a> {
    pub(super) fn all(&self) -> &[&'a dyn RecordedTrackSource] {
        match self {
            Self::Single(take) => std::slice::from_ref(take),
            Self::Set(takes) => takes,
        }
    }

    pub(super) fn get(self, track: u64) -> Option<&'a dyn RecordedTrackSource> {
        self.all()
            .iter()
            .copied()
            .find(|take| take.track() == track)
    }

    pub(super) fn instrument(self) -> Option<u64> {
        self.all()
            .iter()
            .find(|take| take.is_instrument())
            .map(|take| take.track())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TapPurpose {
    Capture,
    Timing,
    MonitorObservation,
}

/// Borrowed, bounded live selection. Unlike the offline capture plan, this does
/// not change scheduling or restrict loops/Session launches. Each owner list
/// must be sorted by ascending ID with no duplicates. Callers validate owners
/// against the active source. Track and Return spans can overlap within an
/// owner (for example a detached effect tail) and must be summed.
pub struct ProjectOutputTap<'a, 'observer> {
    recorded: Option<RecordedTracks<'a>>,
    tracks: &'a [u64],
    returns: &'a [ReturnId],
    observer: &'a mut ProjectSignalObserver<'observer>,
    timing: Option<&'a mut ProjectTimingObserver<'observer>>,
    purpose: TapPurpose,
    // Callback-relative start of the current render part. Nested playback
    // splits add their offsets and restore the enclosing part afterward.
    part_offset: usize,
}
impl<'a, 'observer> ProjectOutputTap<'a, 'observer> {
    /// Attach the take to the same render transaction as its capture clock.
    pub fn with_recorded_source(mut self, source: &'a dyn RecordedTrackSource) -> Self {
        self.recorded = Some(RecordedTracks::Single(source));
        self
    }
    /// One dry source per track. Only one instrument can own the live
    /// keyboard, alongside independent audio loops. Reject the entire set
    /// before rendering if any destination is ambiguous.
    pub fn with_recorded_tracks(
        mut self,
        sources: &'a [&'a dyn RecordedTrackSource],
    ) -> Option<Self> {
        if sources.is_empty() || sources.len() > MAX_RECORDED_TRACKS {
            return None;
        }
        let mut instrument = false;
        for (index, take) in sources.iter().enumerate() {
            if (instrument && take.is_instrument())
                || sources[..index]
                    .iter()
                    .any(|other| other.track() == take.track())
            {
                return None;
            }
            instrument |= take.is_instrument();
        }
        self.recorded = Some(RecordedTracks::Set(sources));
        Some(self)
    }
    pub fn tracks(&self) -> &'a [u64] {
        self.tracks
    }
    pub fn returns(&self) -> &'a [ReturnId] {
        self.returns
    }
    /// Borrow every observer for one part of a physical callback. Both the
    /// signal and its timeline must use the same callback-relative offset.
    pub fn shifted(&mut self, offset: usize) -> ProjectOutputTap<'_, 'observer> {
        ProjectOutputTap {
            recorded: self.recorded,
            tracks: self.tracks,
            returns: self.returns,
            observer: &mut *self.observer,
            timing: self.timing.as_deref_mut(),
            purpose: self.purpose,
            part_offset: self.part_offset.saturating_add(offset),
        }
    }

    /// Forward a speculative borrowed span through a chunk-offset adapter.
    pub fn observe(&mut self, signal: ProjectSignal, offset: usize, frames: &[Frame]) {
        if !self.is_timing_only() || signal == ProjectSignal::Unavailable {
            (self.observer)(signal, self.part_offset.saturating_add(offset), frames);
        }
    }
    pub fn new(
        tracks: &'a [u64],
        observer: &'a mut ProjectSignalObserver<'observer>,
    ) -> Option<Self> {
        Self::with_returns(tracks, &[], observer)
    }

    /// Observe selected Track and Return outputs as well as Main.
    pub fn with_returns(
        tracks: &'a [u64],
        returns: &'a [ReturnId],
        observer: &'a mut ProjectSignalObserver<'observer>,
    ) -> Option<Self> {
        (tracks.len() <= hex_project::MAX_TRACKS
            && tracks.iter().all(|id| *id != 0)
            && tracks.windows(2).all(|pair| pair[0] < pair[1])
            && returns.len() <= hex_project::MAX_RETURN_TRACKS
            && returns.windows(2).all(|pair| pair[0] < pair[1]))
        .then_some(Self {
            recorded: None,
            tracks,
            returns,
            observer,
            timing: None,
            purpose: TapPurpose::Capture,
            part_offset: 0,
        })
    }
    /// Observe transport timing and availability without exposing any PCM.
    /// All observations remain speculative until the complete callback succeeds.
    pub fn timing_only(
        timing: &'a mut ProjectTimingObserver<'observer>,
        observer: &'a mut ProjectSignalObserver<'observer>,
    ) -> Self {
        Self {
            recorded: None,
            tracks: &[],
            returns: &[],
            observer,
            timing: Some(timing),
            purpose: TapPurpose::Timing,
            part_offset: 0,
        }
    }
    /// Whether this tap is structurally unable to publish project PCM.
    pub fn is_timing_only(&self) -> bool {
        self.purpose == TapPurpose::Timing
    }
    /// The caller observes the monitored mix for display only. Recording
    /// that mix is a separate admission decision to avoid input feedback.
    pub fn with_monitor_observation(mut self) -> Self {
        if self.purpose == TapPurpose::Capture {
            self.purpose = TapPurpose::MonitorObservation;
        }
        self
    }
    pub(crate) fn captures_pcm(&self) -> bool {
        self.purpose == TapPurpose::Capture
    }
    /// Observe the playing transport alongside PCM. Stopped output has no clock.
    pub fn with_timing(mut self, timing: &'a mut ProjectTimingObserver<'observer>) -> Self {
        self.timing = Some(timing);
        self
    }
    pub(crate) fn replace_part_offset(&mut self, offset: usize) -> usize {
        std::mem::replace(&mut self.part_offset, offset)
    }
    pub(crate) fn part_offset(&self) -> usize {
        self.part_offset
    }
    pub(crate) fn main(&mut self, frames: &[Frame]) {
        if !self.is_timing_only() {
            (self.observer)(ProjectSignal::Master, self.part_offset, frames);
        }
    }
    pub(crate) fn unavailable(&mut self) {
        (self.observer)(ProjectSignal::Unavailable, 0, &[]);
    }
}

pub(super) trait CaptureSink {
    fn recorded_tracks(&self) -> Option<RecordedTracks<'_>> {
        None
    }

    /// Only peak meters may omit identical repetitions of a complete track
    /// mix. Recording and observation sinks need every frame by default.
    fn peaks_only(&self) -> bool {
        false
    }

    fn selects(&self, id: OutputCaptureId) -> bool;
    fn add(
        &mut self,
        id: OutputCaptureId,
        offset: usize,
        frames: &[Frame],
    ) -> Result<(), SessionPlaybackError>;
    /// The compensated graph can supply its current owner slot as a lookup
    /// hint. Historical tails use stable IDs alone.
    fn add_prepared_frame(
        &mut self,
        _owner: crate::signal_graph::Owner,
        id: OutputCaptureId,
        offset: usize,
        frame: Frame,
    ) -> Result<(), SessionPlaybackError> {
        self.add(id, offset, &[frame])
    }
    fn observes_timing(&self) -> bool {
        false
    }
    fn timing(
        &mut self,
        _offset: usize,
        _start: u64,
        _frames: usize,
        _map: &crate::PreparedTempoMap,
    ) {
    }
    /// Observe the exact pre-Main bus sum right before Main's serial device
    /// chain, pass delay, and master gain/pan run on it.
    fn pre_main(&mut self, _offset: usize, _frames: &[Frame], _main_latency_frames: u32) {}
    fn commit(&mut self, _frames: usize) {}
    fn invalidate(&mut self) {}
}
impl CaptureSink for ProjectOutputTap<'_, '_> {
    fn recorded_tracks(&self) -> Option<RecordedTracks<'_>> {
        self.recorded
    }

    fn observes_timing(&self) -> bool {
        self.timing.is_some()
    }
    fn timing(&mut self, offset: usize, start: u64, frames: usize, map: &crate::PreparedTempoMap) {
        if let Some(observer) = self.timing.as_mut() {
            observer(self.part_offset.saturating_add(offset), start, frames, map);
        }
    }
    fn selects(&self, id: OutputCaptureId) -> bool {
        match id {
            OutputCaptureId::Track(id) => self.tracks.binary_search(&id.value()).is_ok(),
            OutputCaptureId::Return(id) => self.returns.binary_search(&id).is_ok(),
        }
    }
    fn add(
        &mut self,
        id: OutputCaptureId,
        offset: usize,
        frames: &[Frame],
    ) -> Result<(), SessionPlaybackError> {
        if self.selects(id) {
            let signal = match id {
                OutputCaptureId::Track(id) => ProjectSignal::Track(id.value()),
                OutputCaptureId::Return(id) => ProjectSignal::Return(id),
            };
            (self.observer)(signal, self.part_offset.saturating_add(offset), frames);
        }
        Ok(())
    }
    fn pre_main(&mut self, offset: usize, frames: &[Frame], main_latency_frames: u32) {
        if !self.is_timing_only() {
            (self.observer)(
                ProjectSignal::PreMain {
                    main_latency_frames,
                },
                self.part_offset.saturating_add(offset),
                frames,
            );
        }
    }
}

impl CaptureSink for OutputCapture<'_, '_> {
    fn selects(&self, id: OutputCaptureId) -> bool {
        OutputCapture::selects(self, id)
    }
    fn add(
        &mut self,
        id: OutputCaptureId,
        offset: usize,
        frames: &[Frame],
    ) -> Result<(), SessionPlaybackError> {
        OutputCapture::add(self, id, offset, frames)
    }
    fn commit(&mut self, frames: usize) {
        OutputCapture::commit(self, frames);
    }
    fn invalidate(&mut self) {
        OutputCapture::invalidate(self);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputCaptureError {
    UnsupportedRuntime,
    TooManyOutputs,
    DuplicateOwner,
    MissingOwner,
    StalePlan,
    InsufficientCapacity,
    Allocation,
    GenerationExhausted,
}

impl OutputCaptureError {
    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::UnsupportedRuntime => {
                "output capture requires an arrangement-only cut without transport loops or pending launches"
            }
            Self::TooManyOutputs => "output capture selection exceeds its bound",
            Self::DuplicateOwner => "output capture owner is duplicated",
            Self::MissingOwner => "output capture owner is not retained by this runtime",
            Self::StalePlan => "output capture plan belongs to another runtime generation",
            Self::InsufficientCapacity => "output capture buffers have insufficient capacity",
            Self::Allocation => "could not reserve output capture plan storage",
            Self::GenerationExhausted => "output capture runtime generation exhausted",
        }
    }
}

impl fmt::Display for OutputCaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for OutputCaptureError {}

// Only construction on control touches this counter; render never does.
static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);
pub(super) fn next_runtime() -> Result<u64, SessionPlaybackError> {
    NEXT_RUNTIME
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| SessionPlaybackError::Capture(OutputCaptureError::GenerationExhausted))
}

// Short linear searches outperform indirect binary lookups for small batches.
const LINEAR_OWNER_LIMIT: usize = 96;

#[derive(Debug)]
struct OwnerSlot {
    output: u16,
    route: Option<u16>,
}

/// Built on control against one exact runtime, after any history inheritance.
/// Request order is buffer order. Retired-only IDs are explicitly selectable
/// while represented by that runtime's retained owner registry. Publication
/// requires a new plan, even when the prepared revision Arc is unchanged.
#[derive(Debug)]
pub struct OutputCapturePlan {
    revision: Arc<PreparedRevision>,
    runtime: u64,
    epoch: u64,
    ids: Vec<OutputCaptureId>,
    by_id: Vec<OwnerSlot>,
    frame_capacity: usize,
}

impl OutputCapturePlan {
    fn index(&self, id: OutputCaptureId) -> Option<usize> {
        if self.by_id.is_empty() {
            return self.ids.iter().position(|selected| *selected == id);
        }
        self.by_id
            .binary_search_by_key(&id, |entry| self.ids[usize::from(entry.output)])
            .ok()
            .map(|i| usize::from(self.by_id[i].output))
    }

    fn owners_present(&self, runtime: &SessionPlayback) -> bool {
        if self.by_id.is_empty() {
            return self.ids.iter().all(|id| runtime.has_capture_owner(*id));
        }
        self.by_id.iter().all(|entry| {
            let id = self.ids[usize::from(entry.output)];
            // A hint never replaces identity validation. Retired owners
            // must still have a live release or tail in this runtime.
            entry
                .route
                .and_then(|i| runtime.route_state.routes.get(usize::from(i)))
                .is_some_and(|r| OutputCaptureId::Track(r.id) == id)
                || runtime.has_capture_owner(id)
        })
    }

    pub fn ids(&self) -> &[OutputCaptureId] {
        &self.ids
    }
    pub fn frame_capacity(&self) -> usize {
        self.frame_capacity
    }

    /// Upper bound used before control-side allocation. Both vectors
    /// refuse capacities above MAX_OUTPUT_CAPTURES.
    pub const fn maximum_storage_bytes(outputs: usize) -> usize {
        let index = if outputs > LINEAR_OWNER_LIMIT {
            std::mem::size_of::<OwnerSlot>()
        } else {
            0
        };
        std::mem::size_of::<Self>()
            + MAX_OUTPUT_CAPTURES * (std::mem::size_of::<OutputCaptureId>() + index)
    }

    /// Actual owned plan headers/capacity, excluding the shared revision.
    pub fn storage_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.capacity() * std::mem::size_of::<OutputCaptureId>()
            + self.by_id.capacity() * std::mem::size_of::<OwnerSlot>()
    }
}

/// Borrowed preallocated stereo frames, one slice per plan ID. Only the prefix
/// `valid_frames()` is committed, and only after the entire render succeeds.
/// Every refusal invalidates the entire view and clears within the fixed output
/// and frame bounds. Oversized invalid views never cause an unbounded scan.
pub struct OutputCapture<'a, 'samples> {
    pub(super) plan: &'a OutputCapturePlan,
    outputs: &'a mut [&'samples mut [Frame]],
    valid_frames: usize,
}

impl<'a, 'samples> OutputCapture<'a, 'samples> {
    pub fn new(plan: &'a OutputCapturePlan, outputs: &'a mut [&'samples mut [Frame]]) -> Self {
        Self {
            plan,
            outputs,
            valid_frames: 0,
        }
    }
    pub fn valid_frames(&self) -> usize {
        self.valid_frames
    }
    pub fn output(&self, index: usize) -> Option<&[Frame]> {
        self.outputs
            .get(index)
            .and_then(|frames| frames.get(..self.valid_frames))
    }
    pub(super) fn invalidate(&mut self) {
        self.valid_frames = 0;
        for output in self.outputs.iter_mut().take(MAX_OUTPUT_CAPTURES) {
            let end = output.len().min(MAX_OUTPUT_CAPTURE_FRAMES);
            output[..end].fill([0.0; 2]);
        }
    }
    /// Called only after validation; successful work scales with the block,
    /// while refusal retains the bounded full-slice cleanup above.
    pub(super) fn begin(&mut self, frames: usize) {
        self.valid_frames = 0;
        for output in self.outputs.iter_mut() {
            output[..frames].fill([0.0; 2]);
        }
    }
    pub(super) fn commit(&mut self, frames: usize) {
        self.valid_frames = frames;
    }
    pub(super) fn validate(
        &self,
        runtime: &SessionPlayback,
        frames: usize,
    ) -> Result<(), OutputCaptureError> {
        if !runtime.capture_cut_supported() {
            return Err(OutputCaptureError::UnsupportedRuntime);
        }
        if self.plan.runtime != runtime.capture_gain.capture_runtime
            || self.plan.epoch != runtime.capture_gain.capture_epoch
            || !Arc::ptr_eq(&self.plan.revision, &runtime.revision)
        {
            return Err(OutputCaptureError::StalePlan);
        }
        if frames > self.plan.frame_capacity
            || self.outputs.len() != self.plan.ids.len()
            || self
                .outputs
                .iter()
                .any(|output| output.len() < frames || output.len() > MAX_OUTPUT_CAPTURE_FRAMES)
        {
            return Err(OutputCaptureError::InsufficientCapacity);
        }
        if !self.plan.owners_present(runtime) {
            return Err(OutputCaptureError::MissingOwner);
        }
        Ok(())
    }
    pub(super) fn selects(&self, id: OutputCaptureId) -> bool {
        self.plan.index(id).is_some()
    }
    pub(super) fn add(
        &mut self,
        id: OutputCaptureId,
        offset: usize,
        frames: &[Frame],
    ) -> Result<(), SessionPlaybackError> {
        let Some(index) = self.plan.index(id) else {
            return Ok(());
        };
        let end = offset
            .checked_add(frames.len())
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let destination = self
            .outputs
            .get_mut(index)
            .and_then(|output| output.get_mut(offset..end))
            .ok_or(SessionPlaybackError::Capture(
                OutputCaptureError::InsufficientCapacity,
            ))?;
        for (destination, source) in destination.iter_mut().zip(frames) {
            destination[0] += source[0];
            destination[1] += source[1];
        }
        Ok(())
    }
}

impl SessionPlayback {
    /// No callback plan building. Unknown and duplicate keys fail before allocation.
    pub fn output_capture_plan(
        &self,
        ids: &[OutputCaptureId],
        frame_capacity: usize,
    ) -> Result<OutputCapturePlan, OutputCaptureError> {
        if !self.capture_cut_supported() {
            return Err(OutputCaptureError::UnsupportedRuntime);
        }
        if frame_capacity == 0 || frame_capacity > MAX_OUTPUT_CAPTURE_FRAMES {
            return Err(OutputCaptureError::InsufficientCapacity);
        }
        if ids.len() > MAX_OUTPUT_CAPTURES {
            return Err(OutputCaptureError::TooManyOutputs);
        }
        for (index, id) in ids.iter().enumerate() {
            if ids[..index].contains(id) {
                return Err(OutputCaptureError::DuplicateOwner);
            }
            if !self.has_capture_owner(*id) {
                return Err(OutputCaptureError::MissingOwner);
            }
        }
        let mut selected = Vec::new();
        selected
            .try_reserve_exact(ids.len())
            .map_err(|_| OutputCaptureError::Allocation)?;
        if selected.capacity() > MAX_OUTPUT_CAPTURES {
            return Err(OutputCaptureError::TooManyOutputs);
        }
        selected.extend_from_slice(ids);
        // Keep small selections allocation-free beyond their request vector.
        let mut by_id = Vec::new();
        if ids.len() > LINEAR_OWNER_LIMIT {
            const { assert!(MAX_OUTPUT_CAPTURES <= u16::MAX as usize) };
            by_id
                .try_reserve_exact(ids.len())
                .map_err(|_| OutputCaptureError::Allocation)?;
            if by_id.capacity() > MAX_OUTPUT_CAPTURES {
                return Err(OutputCaptureError::TooManyOutputs);
            }
            for (index, id) in ids.iter().enumerate() {
                let route = match id {
                    OutputCaptureId::Track(track) => self
                        .route_state
                        .routes
                        .iter()
                        .position(|r| r.id == *track)
                        .and_then(|i| u16::try_from(i).ok()),
                    OutputCaptureId::Return(_) => None,
                };
                by_id.push(OwnerSlot {
                    output: index as u16,
                    route,
                });
            }
            by_id.sort_unstable_by_key(|entry| ids[usize::from(entry.output)]);
        }
        Ok(OutputCapturePlan {
            revision: Arc::clone(&self.revision),
            runtime: self.capture_gain.capture_runtime,
            epoch: self.capture_gain.capture_epoch,
            ids: selected,
            by_id,
            frame_capacity,
        })
    }
    fn has_capture_owner(&self, id: OutputCaptureId) -> bool {
        match id {
            OutputCaptureId::Track(id) => {
                self.route_state.routes.iter().any(|route| route.id == id)
                    || self.route_state.releases.iter().any(|release| {
                        release.location.tail_group().is_none()
                            && release
                                .source_origin
                                .map_or(release.track_id, |origin| origin.receiver)
                                == id
                    })
                    || self
                        .tails
                        .groups
                        .iter()
                        .zip(&self.tails.track_ids)
                        .enumerate()
                        .any(|(index, (group, owner))| {
                            *owner == Some(id)
                                && group.as_ref().is_some_and(|chain| {
                                    !chain.is_empty()
                                        || self.route_state.releases.iter().any(|release| {
                                            release.location.tail_group().map(usize::from)
                                                == Some(index)
                                        })
                                        || self
                                            .tails
                                            .mutable_instruments
                                            .get(index)
                                            .and_then(Option::as_ref)
                                            .is_some_and(|tail| !tail.committed_is_quiescent())
                                })
                        })
            }
            OutputCaptureId::Return(id) => {
                self.revision
                    .arrangement()
                    .return_buses()
                    .iter()
                    .any(|bus| bus.id == id)
                    || self
                        .return_effect_tails
                        .slots()
                        .iter()
                        .flatten()
                        .any(|tail| tail.return_id() == Some(id))
            }
        }
    }

    // An explicit control-side cut in the existing canonical runtime. No
    // conversion, history reset or alternate scheduler is introduced.
    fn capture_cut_supported(&self) -> bool {
        (self.handoff_policy.linear_arrangement_export
            || !self.loop_region().is_some_and(|region| region.enabled()))
            && self.route_state.routes.iter().all(|route| {
                route.owner == super::RouteOwner::Arrangement && route.pending.is_none()
            })
    }
}
