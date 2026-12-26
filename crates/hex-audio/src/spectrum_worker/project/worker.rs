//! Project spectrum worker, incremental analysis core, channel constructor, and storage quote.

use super::super::{
    MAX_CAPTURE_FRAMES, SpectrumBallistics, SpectrumFrame, SpectrumKernel, SpectrumWindow,
    SpectrumWorkerError,
};
use super::capture::{LatestProjectSlot, ProjectDisplay, ProjectPacket};
use super::insight::{MainInsight, MainInsightAnalyzer};
use super::{
    MAX_PROJECT_CONTRIBUTION_FRAMES, MAX_PROJECT_LAYERS, MAX_PROJECT_PAYLOAD_BYTES,
    PROJECT_CAPTURE_QUEUE_CAPACITY, PROJECT_PACKET_OWNERS, ProjectCapture, ProjectReader,
    ProjectSelection, PublishedProjectSpectrum,
};
use crate::spectrum::FFT_SIZE;
use hex_engine::Frame;
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

pub(crate) struct ProjectWorker {
    pub(super) pending_return: Option<Box<ProjectPacket>>,
    consumer: Consumer<Box<ProjectPacket>>,
    pub(super) returned: Producer<Box<ProjectPacket>>,
    results: LatestProjectSlot,
    pub(super) core: ProjectCore,
    pool_bytes: usize,
}
impl ProjectWorker {
    pub(crate) fn poll(&mut self, now: Instant) -> usize {
        // A full return ring retains the same owner off callback and pauses
        // consumption. One retry per turn; EQ remains serviced by the shared loop.
        if let Some(packet) = self.pending_return.take()
            && let Err(rtrb::PushError::Full(packet)) = self.returned.push(packet)
        {
            self.pending_return = Some(packet);
            return 0;
        }
        let mut drained = 0;
        // Freeze the one aligned rolling window until its incremental analysis
        // completes. The fixed packet queue absorbs incoming capture; overload
        // consumes sequences and resets every layer rather than joining gaps.
        if self.core.pending.is_none() {
            while drained < MAX_PROJECT_BATCHES_PER_POLL {
                let Ok(packet) = self.consumer.pop() else {
                    break;
                };
                self.core.ingest(&packet);
                if self.core.captured_at.is_some() {
                    // Only accepted layer zero, before any audition routing.
                    self.results.terrain.push(
                        &packet.selection,
                        packet.sequence,
                        &packet.samples[..packet.frames],
                    );
                }
                if let Err(rtrb::PushError::Full(packet)) = self.returned.push(packet) {
                    self.pending_return = Some(packet);
                    self.core.clear_all();
                    return drained + 1;
                }
                drained += 1;
            }
        }
        let pending = self.core.pending.is_some();
        let mut analyzed = false;
        if let Some(result) = self.core.analyze_if_due(now) {
            if let Some(sequence) = self.core.sequence {
                self.results.terrain.publish(
                    sequence,
                    &result.selection,
                    &result.frames,
                    &self.core.route_delays,
                    self.core.main_latency_frames,
                );
            }
            *self
                .results
                .latest
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(result);
            analyzed = true;
        }
        // Report real analysis work so the shared loop does not sleep between
        // batches. Its next iteration services EQ before at most8 more stereo layers.
        drained.max(usize::from(
            pending || self.core.pending.is_some() || analyzed,
        ))
    }
    pub(crate) fn ring_identity(&self, capture: &ProjectCapture) -> Option<(usize, usize)> {
        let forward = self.consumer.buffer() as *const _ as usize;
        let returned = self.returned.buffer() as *const _ as usize;
        (forward == capture.producer.buffer() as *const _ as usize
            && returned == capture.returned.buffer() as *const _ as usize)
            .then_some((forward, returned))
    }
    pub(crate) fn storage(
        &self,
        capture: &ProjectCapture,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        self.storage_with_limit(capture, MAX_PROJECT_PAYLOAD_BYTES)
    }
    pub(super) fn storage_with_limit(
        &self,
        capture: &ProjectCapture,
        limit: usize,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        use crate::native_callback_owner::ChannelStorage;
        let Self {
            pending_return: _,
            consumer: _,
            returned,
            results: _,
            core,
            pool_bytes,
        } = self;
        self.ring_identity(capture)?;
        let storage = ChannelStorage::ring(capture.producer.buffer())?
            .plus(ChannelStorage::ring(returned.buffer())?)?
            .plus(ChannelStorage {
                data_bytes: std::mem::size_of_val(self)
                    .checked_add(*pool_bytes)?
                    .checked_add(core.heap_bytes()?)?
                    .checked_add(std::mem::size_of::<ProjectDisplay>())?
                    // One queued publication and one retained reader result. The
                    // latter used to be included inline in the client owner.
                    .checked_add(2 * std::mem::size_of::<[SpectrumFrame; MAX_PROJECT_LAYERS]>())?
                    .checked_add(2 * std::mem::size_of::<MainInsight>())?
                    .checked_add(2 * std::mem::size_of::<MainInsight>())?
                    .checked_add(2 * std::mem::size_of::<SpectrumFrame>())?,
                shared_groups: 1,
                shared_handles: 2,
            })?;
        (storage.data_bytes <= limit).then_some(storage)
    }
}

pub(super) struct ProjectCore {
    rate: u32,
    kernel: SpectrumKernel,
    windows: Box<[SpectrumWindow]>,
    ballistics: Box<[SpectrumBallistics]>,
    reference_window: SpectrumWindow,
    reference_ballistics: SpectrumBallistics,
    reference_insight: MainInsightAnalyzer,
    reference_filled: usize,
    reference_active: bool,
    insight: MainInsightAnalyzer,
    route_delays: [u32; super::MAX_PROJECT_TRACKS],
    main_latency_frames: u32,
    selection: Option<ProjectSelection>,
    pub(super) write: usize,
    pub(super) filled: usize,
    sequence: Option<u64>,
    revision: u64,
    captured_at: Option<Instant>,
    analyzed_at: Option<Instant>,
    envelope_at: Option<Instant>,
    dirty: bool,
    pub(super) pending: Option<PendingAnalysis>,
}
pub(super) const MAX_PROJECT_LAYERS_PER_POLL: usize = 8;
const MAX_PROJECT_BATCHES_PER_POLL: usize = 2;
pub(super) struct PendingAnalysis {
    selection: ProjectSelection,
    applied_revision: u64,
    captured_at: Instant,
    frames: Vec<SpectrumFrame>,
    pub(super) next_layer: usize,
    at: Instant,
    elapsed: Duration,
}
impl ProjectCore {
    fn clear(&mut self) {
        self.write = 0;
        self.filled = 0;
        self.clear_layers_from(0);
        self.clear_reference();
        self.captured_at = None;
        self.envelope_at = None;
        self.dirty = false;
        self.pending = None;
    }
    fn clear_layers_from(&mut self, first: usize) {
        for (window, ballistics) in self
            .windows
            .iter_mut()
            .zip(self.ballistics.iter_mut())
            .skip(first)
        {
            window.clear();
            ballistics.reset();
        }
    }
    fn clear_reference(&mut self) {
        self.reference_window.clear();
        self.reference_ballistics.reset();
        self.reference_insight.reset();
        self.reference_filled = 0;
        self.reference_active = false;
    }
    fn clear_all(&mut self) {
        self.clear();
        self.insight.reset();
    }
    fn ingest(&mut self, packet: &ProjectPacket) {
        let changed = self.selection != Some(packet.selection);
        let gap = self
            .sequence
            .and_then(|s| s.checked_add(1))
            .is_some_and(|s| s != packet.sequence);
        let large_gap = self
            .sequence
            .is_some_and(|s| packet.sequence.saturating_sub(s) > 8);
        let context_changed = self.selection.is_some_and(|s| {
            s.generation != packet.selection.generation
                || s.sample_rate_hz != packet.selection.sample_rate_hz
        });
        let tracks_changed = self
            .selection
            .is_some_and(|s| s.tracks() != packet.selection.tracks());
        if changed
            && !gap
            && self
                .selection
                .is_some_and(|s| s.same_stream(&packet.selection))
            && self.revision == packet.revision
            && self.captured_at.is_some_and(|at| {
                packet
                    .captured_at
                    .checked_duration_since(at)
                    .is_some_and(|age| age <= packet.selection.stale_after())
            })
        {
            // Layer zero and the reference still describe the same output stream.
            if tracks_changed {
                self.clear_layers_from(1);
                self.insight.clear_selected();
            }
        } else if changed || gap {
            self.clear();
            if context_changed || large_gap {
                self.insight.reset();
            } else if tracks_changed {
                self.insight.clear_selected();
            } else if gap {
                self.insight.clear_pending_overlay();
            }
        }
        self.sequence = Some(packet.sequence);
        if !packet.selection.active
            || packet.selection.sample_rate_hz != self.rate
            || packet.frames == 0
            || packet.frames > MAX_CAPTURE_FRAMES
            || packet.revision < packet.selection.activation_floor
        {
            self.clear_all();
            return;
        }
        for layer in 0..packet.selection.layer_count() {
            let input = &packet.samples
                [layer * MAX_CAPTURE_FRAMES..layer * MAX_CAPTURE_FRAMES + packet.frames];
            let Some(window) = self.windows.get_mut(layer) else {
                self.clear_all();
                return;
            };
            if window.push(input).is_err() {
                self.clear_all();
                return;
            }
        }
        if packet.reference_valid {
            let input = &packet.reference[..packet.frames];
            if self.reference_window.push(input).is_err()
                || !self.reference_insight.ingest(super::insight::InsightBlock {
                    generation: packet.selection.generation,
                    samples: &packet.reference,
                    layer_count: 1,
                    frames: packet.frames,
                    layer_stride: MAX_CAPTURE_FRAMES,
                    pre_main: None,
                    main_latency_frames: 0,
                    route_delays: &[],
                })
            {
                self.clear_reference();
            } else {
                self.reference_filled = (self.reference_filled + packet.frames).min(FFT_SIZE);
                self.reference_active = true;
            }
        } else if self.reference_active {
            self.clear_reference();
        }
        let route_delays = &packet.route_delays[..packet.selection.tracks().len()];
        let previous = &mut self.route_delays[..route_delays.len()];
        if self.main_latency_frames != packet.main_latency_frames || previous != route_delays {
            // Samples scheduled under the old route cannot be mixed into the new one.
            self.insight.clear_pending_overlay();
            self.main_latency_frames = packet.main_latency_frames;
            previous.copy_from_slice(route_delays);
        }
        if !self.insight.ingest(super::insight::InsightBlock {
            generation: packet.selection.generation,
            samples: &packet.samples,
            layer_count: packet.selection.layer_count(),
            frames: packet.frames,
            layer_stride: MAX_CAPTURE_FRAMES,
            pre_main: packet
                .pre_main_valid
                .then_some(&packet.pre_main[..packet.frames]),
            main_latency_frames: packet.main_latency_frames,
            route_delays,
        }) {
            self.clear_all();
            return;
        }
        self.selection = Some(packet.selection);
        self.write = (self.write + packet.frames) % FFT_SIZE;
        self.filled = (self.filled + packet.frames).min(FFT_SIZE);
        self.revision = packet.revision;
        self.captured_at = Some(packet.captured_at);
        self.dirty = true;
    }
    pub(super) fn analyze_if_due(&mut self, now: Instant) -> Option<PublishedProjectSpectrum> {
        if self.pending.is_none() {
            let selection = self.selection?;
            if self.filled < FFT_SIZE
                || !self.dirty
                || self.analyzed_at.is_some_and(|last| {
                    now.saturating_duration_since(last) < selection.analysis_interval()
                })
                || now
                    .checked_duration_since(self.captured_at?)
                    .is_none_or(|age| age > selection.stale_after())
            {
                return None;
            }
            let frames = project_frames(self.rate, selection.layer_count()).ok()?;
            self.pending = Some(PendingAnalysis {
                selection,
                applied_revision: self.revision,
                captured_at: self.captured_at?,
                frames,
                next_layer: 0,
                at: now,
                elapsed: self
                    .envelope_at
                    .map_or(Duration::ZERO, |at| now.saturating_duration_since(at)),
            });
            self.analyzed_at = Some(now);
            self.dirty = false;
        }
        let mut pending = self.pending.take()?;
        let layer_count = pending.selection.layer_count();
        let end = (pending.next_layer + MAX_PROJECT_LAYERS_PER_POLL).min(layer_count);
        for layer in pending.next_layer..end {
            let (Some(window), Some(ballistics)) =
                (self.windows.get(layer), self.ballistics.get_mut(layer))
            else {
                self.clear();
                return None;
            };
            if layer > 0 && !window.is_ready() {
                // Leave this new track silent until it has a complete window.
                continue;
            }
            let Ok(mut frame) = self.kernel.analyze(window) else {
                self.clear();
                return None;
            };
            if layer == 0 {
                self.insight.bass = window.bass_ready().then(|| self.kernel.bass_profile());
                self.insight.observe_spectrum(&frame.bins_dbfs);
            }
            ballistics.apply(&mut frame, pending.elapsed);
            if let Some(slot) = pending.frames.get_mut(layer) {
                *slot = frame;
            }
        }
        pending.next_layer = end;
        if end == layer_count {
            self.envelope_at = Some(pending.at);
            let reference_frame = if self.reference_active && self.reference_filled >= FFT_SIZE {
                self.kernel
                    .analyze(&self.reference_window)
                    .ok()
                    .map(|mut frame| {
                        self.reference_insight.bass = self
                            .reference_window
                            .bass_ready()
                            .then(|| self.kernel.bass_profile());
                        self.reference_insight.observe_spectrum(&frame.bins_dbfs);
                        self.reference_ballistics.apply(&mut frame, pending.elapsed);
                        Arc::new(frame)
                    })
            } else {
                None
            };
            let reference_insight = self
                .reference_active
                .then(|| Arc::new(self.reference_insight.snapshot()));
            let reference_lufs = reference_insight
                .as_deref()
                .and_then(|insight| insight.short_term_lufs);
            Some(PublishedProjectSpectrum {
                selection: pending.selection,
                applied_revision: pending.applied_revision,
                captured_at: pending.captured_at,
                processed_at: Instant::now(),
                frames: Arc::from(pending.frames),
                main_insight: Arc::new(self.insight.snapshot()),
                reference_frame,
                reference_insight,
                reference_lufs,
            })
        } else {
            self.pending = Some(pending);
            None
        }
    }
    fn heap_bytes(&self) -> Option<usize> {
        let Self {
            rate: _,
            kernel,
            windows,
            ballistics,
            reference_window,
            reference_ballistics: _,
            reference_insight,
            reference_filled: _,
            reference_active: _,
            insight,
            route_delays: _,
            main_latency_frames: _,
            selection: _,
            write: _,
            filled: _,
            sequence: _,
            revision: _,
            captured_at: _,
            analyzed_at: _,
            envelope_at: _,
            dirty: _,
            pending: _,
        } = self;
        windows
            .iter()
            .try_fold(std::mem::size_of_val(windows.as_ref()), |sum, window| {
                sum.checked_add(window.heap_data_bytes()?)
            })?
            .checked_add(reference_window.heap_data_bytes()?)?
            .checked_add(kernel.heap_data_bytes()?)?
            .checked_add(std::mem::size_of_val(ballistics.as_ref()))?
            .checked_add(insight.heap_bytes()?)?
            .checked_add(reference_insight.heap_bytes()?)?
            // Reserve the pending result payload even before analysis starts.
            .checked_add(std::mem::size_of::<[SpectrumFrame; MAX_PROJECT_LAYERS]>())
    }
}
fn project_frames(rate: u32, count: usize) -> Result<Vec<SpectrumFrame>, SpectrumWorkerError> {
    let count = count.min(MAX_PROJECT_LAYERS);
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(count)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    frames.resize(count, SpectrumFrame::silent(rate));
    Ok(frames)
}
fn zeroed_frames(count: usize) -> Result<Box<[Frame]>, SpectrumWorkerError> {
    let mut frames = Vec::new();
    frames
        .try_reserve_exact(count)
        .map_err(|_| SpectrumWorkerError::Allocation)?;
    frames.resize(count, [0.0; 2]);
    Ok(frames.into_boxed_slice())
}
pub(crate) fn channel(
    rate: u32,
) -> Result<(ProjectCapture, ProjectReader, ProjectWorker), SpectrumWorkerError> {
    channel_with_return_capacity(rate, PROJECT_PACKET_OWNERS)
}
pub(super) fn channel_with_return_capacity(
    rate: u32,
    return_capacity: usize,
) -> Result<(ProjectCapture, ProjectReader, ProjectWorker), SpectrumWorkerError> {
    let (producer, consumer) = RingBuffer::new(PROJECT_CAPTURE_QUEUE_CAPACITY);
    let (mut returned, free) = RingBuffer::new(return_capacity);
    let mut packet = None;
    let mut pool_bytes = 0usize;
    for index in 0..PROJECT_PACKET_OWNERS {
        let samples = zeroed_frames(MAX_PROJECT_LAYERS * MAX_CAPTURE_FRAMES)?;
        let pre_main = zeroed_frames(MAX_CAPTURE_FRAMES)?;
        let reference = zeroed_frames(MAX_CAPTURE_FRAMES)?;
        let owner = Box::new(ProjectPacket {
            selection: ProjectSelection::default(),
            sequence: 0,
            revision: 0,
            captured_at: Instant::now(),
            frames: 0,
            samples,
            pre_main,
            pre_main_valid: false,
            main_latency_frames: 0,
            route_delays: [0; super::MAX_PROJECT_TRACKS],
            reference,
            reference_valid: false,
        });
        pool_bytes = pool_bytes
            .checked_add(
                owner
                    .data_bytes()
                    .ok_or(SpectrumWorkerError::StorageOverflow)?,
            )
            .ok_or(SpectrumWorkerError::StorageOverflow)?;
        if index == 0 {
            packet = Some(owner);
        } else {
            returned
                .push(owner)
                .map_err(|_| SpectrumWorkerError::PoolCapacity)?;
        }
    }
    let results = Arc::new(ProjectDisplay::default());
    let receiver = Arc::clone(&results);
    let core = ProjectCore {
        rate,
        kernel: SpectrumKernel::new(rate)
            .map_err(|_| SpectrumWorkerError::InvalidSampleRate(rate))?,
        windows: {
            let mut windows = Vec::new();
            windows
                .try_reserve_exact(MAX_PROJECT_LAYERS)
                .map_err(|_| SpectrumWorkerError::Allocation)?;
            for _ in 0..MAX_PROJECT_LAYERS {
                windows.push(
                    SpectrumWindow::new(rate)
                        .map_err(|_| SpectrumWorkerError::InvalidSampleRate(rate))?,
                );
            }
            windows.into_boxed_slice()
        },
        ballistics: {
            let mut ballistics = Vec::new();
            ballistics
                .try_reserve_exact(MAX_PROJECT_LAYERS)
                .map_err(|_| SpectrumWorkerError::Allocation)?;
            ballistics.resize_with(MAX_PROJECT_LAYERS, SpectrumBallistics::default);
            ballistics.into_boxed_slice()
        },
        reference_window: SpectrumWindow::new(rate)
            .map_err(|_| SpectrumWorkerError::InvalidSampleRate(rate))?,
        reference_ballistics: SpectrumBallistics::default(),
        reference_insight: MainInsightAnalyzer::new_without_overlay(rate)?,
        reference_filled: 0,
        reference_active: false,
        insight: MainInsightAnalyzer::new(rate)?,
        route_delays: [0; super::MAX_PROJECT_TRACKS],
        main_latency_frames: 0,
        selection: None,
        write: 0,
        filled: 0,
        sequence: None,
        revision: 0,
        captured_at: None,
        analyzed_at: None,
        envelope_at: None,
        dirty: false,
        pending: None,
    };
    let capture = ProjectCapture {
        producer,
        returned: free,
        packet,
        selection: None,
        sequence: 0,
        exhausted: false,
        expected: 0,
        seen: [false; MAX_CAPTURE_FRAMES],
        valid: false,
        validated_revision: None,
        route_delays: [0; super::MAX_PROJECT_TRACKS],
        contribution_frames_left: MAX_PROJECT_CONTRIBUTION_FRAMES,
    };
    let worker = ProjectWorker {
        pending_return: None,
        consumer,
        returned,
        results,
        core,
        pool_bytes,
    };
    worker
        .storage(&capture)
        .ok_or(SpectrumWorkerError::StorageOverflow)?;
    let identity = worker
        .ring_identity(&capture)
        .ok_or(SpectrumWorkerError::StorageOverflow)?;
    Ok((
        capture,
        ProjectReader {
            results: receiver,
            latest: None,
            identity,
        },
        worker,
    ))
}

/// The normal native constructor's fixed packet pool, analysis and result data.
pub(in crate::spectrum_worker) fn constructor_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    let packet = MAX_PROJECT_LAYERS
        .checked_mul(MAX_CAPTURE_FRAMES)?
        .checked_add(MAX_CAPTURE_FRAMES)?
        .checked_add(MAX_CAPTURE_FRAMES)?
        .checked_mul(std::mem::size_of::<Frame>())?
        .checked_add(std::mem::size_of::<ProjectPacket>())?;
    let window =
        std::mem::size_of::<SpectrumWindow>().checked_add(SpectrumWindow::heap_storage_quote()?)?;
    let core = MAX_PROJECT_LAYERS
        .checked_mul(window)?
        .checked_add(SpectrumWindow::heap_storage_quote()?)?
        .checked_add(SpectrumKernel::heap_storage_quote()?)?
        .checked_add(MAX_PROJECT_LAYERS.checked_mul(std::mem::size_of::<SpectrumBallistics>())?)?
        .checked_add(MainInsightAnalyzer::heap_storage_quote()?)?
        .checked_add(MainInsightAnalyzer::heap_storage_quote_without_overlay()?)?
        .checked_add(std::mem::size_of::<[SpectrumFrame; MAX_PROJECT_LAYERS]>())?;
    let bytes = ChannelStorage::ring_bytes::<Box<ProjectPacket>>(PROJECT_CAPTURE_QUEUE_CAPACITY)?
        .checked_add(ChannelStorage::ring_bytes::<Box<ProjectPacket>>(
            PROJECT_PACKET_OWNERS,
        )?)?
        .checked_add(std::mem::size_of::<ProjectWorker>())?
        .checked_add(PROJECT_PACKET_OWNERS.checked_mul(packet)?)?
        .checked_add(core)?
        .checked_add(std::mem::size_of::<ProjectDisplay>())?
        .checked_add(
            2usize.checked_mul(std::mem::size_of::<[SpectrumFrame; MAX_PROJECT_LAYERS]>())?,
        )?
        .checked_add(2usize.checked_mul(std::mem::size_of::<MainInsight>())?)?
        .checked_add(2usize.checked_mul(std::mem::size_of::<MainInsight>())?)?
        .checked_add(2usize.checked_mul(std::mem::size_of::<SpectrumFrame>())?)?;
    (bytes <= MAX_PROJECT_PAYLOAD_BYTES).then_some(bytes)
}
