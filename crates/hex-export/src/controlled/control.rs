//! Export cancellation, progress accounting, storage allowance, and range sizing.
use super::*;
use hex_media::waveform::Peak;
use std::sync::{
    OnceLock,
    atomic::{AtomicU16, AtomicU32, AtomicU64},
};

/// Maximum offline causal preroll duration permitted for a single export or
/// bounce job (1 hour). Interactive seek retains its smaller engine budget;
/// offline renders also seek past dead leading silence before this check.
pub const MAX_EXPORT_PREROLL_SECONDS: u64 = 3_600;

/// Maximum offline causal preroll frames for `sample_rate`.
pub fn max_export_preroll_frames(sample_rate: u32) -> u64 {
    u64::from(sample_rate).saturating_mul(MAX_EXPORT_PREROLL_SECONDS)
}

/// Maximum number of live waveform bins per output. Short clips use one per frame.
pub const BOUNCE_PREVIEW_BINS: usize = 1024;

/// Completed prefix of a single output, in authored time. The UI can request
/// this separately so polling a badge never copies or allocates waveform data.
pub struct BounceWaveform {
    pub total_bins: usize,
    pub bins: Arc<[[Peak; 2]]>,
    pub identical_channels: bool,
}

/// Live lifecycle phase of one planned bounce output.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BounceItemState {
    /// Planned and waiting for a parallel worker slot.
    Queued,
    /// Claimed by a worker and rendering or staging audio.
    Active,
    /// Rendered and verified/decoded; waiting for final atomic adoption.
    Done,
}

/// Snapshot of one bounce output's live progress.
#[derive(Clone, Debug, PartialEq)]
pub struct BounceItemProgress {
    pub state: BounceItemState,
    /// Overall item progress in `[0.0, 1.0]` (including preroll, tail, and staging).
    pub fraction: f32,
    /// Fraction of the authored clip span `[start, end)` rendered so far in `[0.0, 1.0]`.
    pub fill_fraction: f32,
}

impl BounceItemProgress {
    pub const fn queued() -> Self {
        Self {
            state: BounceItemState::Queued,
            fraction: 0.0,
            fill_fraction: 0.0,
        }
    }
}

/// A cancellation/progress handle belonging to one admitted job. Never reuse it.
#[derive(Clone, Debug, Default)]
pub struct ExportControl {
    pub(super) state: Arc<AtomicU8>,
    pub(super) claimed: Arc<AtomicBool>,
    pub(super) processed: Arc<AtomicU64>,
    pub(super) total: Arc<AtomicU64>,
    pub(super) bounce_units: Arc<AtomicU64>,
    pub(super) bounce_revision: Arc<AtomicU64>,
    pub(super) bounce_items: Arc<OnceLock<Box<[BounceItemSlot]>>>,
    pub(super) bounce_item: Option<BounceItem>,
}

const BOUNCE_PROGRESS_UNITS: u64 = 10_000;
const BOUNCE_ITEM_PROGRESS_UNITS: u16 = 10_000;

#[derive(Debug)]
pub(super) struct BounceItemSlot {
    /// 0 = queued, 1..=9_999 = active (1 = started, 9_999 = rendered/staging), 10_000 = done.
    progress_units: AtomicU16,
    /// Fraction of the authored clip span `[start, end)` rendered in `0..=10_000`.
    fill_units: AtomicU16,
    // One sequential writer per final output. Only complete bins become
    // visible through the release/acquire publication of completed_bins. Keep this count exact,
    // independent of rounded progress and the final staging notification.
    peaks: OnceLock<Box<[[ChannelPeak; 2]]>>,
    completed_bins: AtomicU16,
    stereo: AtomicBool,
}

#[derive(Debug)]
struct ChannelPeak {
    min: AtomicU32,
    max: AtomicU32,
}

impl ChannelPeak {
    fn new() -> Self {
        Self {
            min: AtomicU32::new(f32::INFINITY.to_bits()),
            max: AtomicU32::new(f32::NEG_INFINITY.to_bits()),
        }
    }

    fn read(&self) -> Peak {
        Peak {
            min: f32::from_bits(self.min.load(Ordering::Relaxed)),
            max: f32::from_bits(self.max.load(Ordering::Relaxed)),
        }
    }

    fn store(&self, peak: Peak) {
        self.min.store(peak.min.to_bits(), Ordering::Relaxed);
        self.max.store(peak.max.to_bits(), Ordering::Relaxed);
    }
}

impl BounceItemSlot {
    fn new() -> Self {
        Self {
            progress_units: AtomicU16::new(0),
            fill_units: AtomicU16::new(0),
            peaks: OnceLock::new(),
            completed_bins: AtomicU16::new(0),
            stereo: AtomicBool::new(false),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct BounceItem {
    index: usize,
    intermediate: bool,
    share_units: u64,
    reported_units: Arc<AtomicU64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExportProgress {
    /// Includes discarded preroll frames; completion is a separate job result.
    pub processed_frames: u64,
    pub total_frames: u64,
}

impl ExportControl {
    /// Returns false once publication has begun. That commit boundary cannot
    /// be undone by cancellation; the separate completion result is authoritative.
    pub fn cancel(&self) -> bool {
        match self
            .state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) | Err(1) => true,
            Err(_) => false,
        }
    }

    /// Identity comparison for an exact generated-media completion.
    pub fn same_job(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
    }

    /// True once this job has either been cancelled or sealed for publication
    /// (no longer cancellable).
    pub fn is_finished(&self) -> bool {
        self.state.load(Ordering::Acquire) != 0
    }

    pub fn progress(&self) -> ExportProgress {
        ExportProgress {
            processed_frames: self.processed.load(Ordering::Acquire),
            total_frames: self.total.load(Ordering::Acquire),
        }
    }

    /// Overall Arrangement bounce progress. Each output gets an equal share
    /// of the bar, filled by its rendered frames (including required preroll).
    /// An output's final step is reserved for staging and preparing its media.
    pub fn bounce_fraction(&self) -> f32 {
        self.bounce_units.load(Ordering::Acquire) as f32 / BOUNCE_PROGRESS_UNITS as f32
    }

    /// Monotonic revision bumped whenever overall or per-item bounce progress
    /// or preview peaks advance, enabling cheap single-load UI polling.
    pub fn bounce_progress_revision(&self) -> u64 {
        self.bounce_revision.load(Ordering::Acquire)
    }

    /// Pre-allocate progress slots for `count` outputs. Peak storage is lazy.
    /// Idempotent when called with the same count; rejects mismatched counts.
    pub fn prepare_bounce_items(&self, count: usize) -> Result<(), ExportError> {
        if count == 0 || count > BOUNCE_PROGRESS_UNITS as usize {
            return Err(ExportError::Invalid("invalid bounce progress item"));
        }
        let slots = self
            .bounce_items
            .get_or_init(|| (0..count).map(|_| BounceItemSlot::new()).collect());
        if slots.len() != count {
            return Err(ExportError::Invalid("bounce progress item count differs"));
        }
        Ok(())
    }

    /// Snapshot one bounce output's live state and progress.
    pub fn bounce_item_progress(&self, index: usize) -> BounceItemProgress {
        let Some(slot) = self.bounce_items.get().and_then(|slots| slots.get(index)) else {
            return BounceItemProgress::queued();
        };
        let units = slot.progress_units.load(Ordering::Acquire);
        let fill_units = slot.fill_units.load(Ordering::Acquire);
        let (state, fraction) = if units == 0 {
            (BounceItemState::Queued, 0.0)
        } else if units >= BOUNCE_ITEM_PROGRESS_UNITS {
            (BounceItemState::Done, 1.0)
        } else {
            (
                BounceItemState::Active,
                f32::from(units - 1) / f32::from(BOUNCE_ITEM_PROGRESS_UNITS - 1),
            )
        };
        let fill_units = if state == BounceItemState::Done {
            BOUNCE_ITEM_PROGRESS_UNITS
        } else {
            fill_units.min(BOUNCE_ITEM_PROGRESS_UNITS)
        };
        let fill_fraction = f32::from(fill_units) / f32::from(BOUNCE_ITEM_PROGRESS_UNITS);
        BounceItemProgress {
            state,
            fraction,
            fill_fraction,
        }
    }

    /// Scope the frame counters to one output within a serial or parallel bounce
    /// job. The stop/adoption fence stays shared and each item contributes its
    /// own monotonic share to the parent progress bar.
    pub fn for_bounce_item(&self, index: usize, count: usize) -> Result<Self, ExportError> {
        if index >= count || count > BOUNCE_PROGRESS_UNITS as usize {
            return Err(ExportError::Invalid("invalid bounce progress item"));
        }
        self.prepare_bounce_items(count)?;
        if let Some(slot) = self.bounce_items.get().and_then(|slots| slots.get(index))
            && slot.progress_units.fetch_max(1, Ordering::AcqRel) == 0
        {
            self.bounce_revision.fetch_add(1, Ordering::Release);
        }
        let unit = |i: usize| i as u64 * BOUNCE_PROGRESS_UNITS / count as u64;
        Ok(Self {
            state: Arc::clone(&self.state),
            claimed: Arc::clone(&self.claimed),
            bounce_units: Arc::clone(&self.bounce_units),
            bounce_revision: Arc::clone(&self.bounce_revision),
            bounce_items: Arc::clone(&self.bounce_items),
            bounce_item: Some(BounceItem {
                index,
                intermediate: false,
                share_units: unit(index + 1) - unit(index),
                reported_units: Arc::new(AtomicU64::new(0)),
            }),
            processed: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Fill the rest of this output's share once staging and media preparation
    /// succeed. The exact job terminal still owns final success or failure.
    pub fn finish_bounce_item(&self) {
        if let Some(item) = &self.bounce_item {
            let mut changed = false;
            let prev = item
                .reported_units
                .fetch_max(item.share_units, Ordering::AcqRel);
            if item.share_units > prev {
                self.bounce_units
                    .fetch_add(item.share_units - prev, Ordering::Release);
                changed = true;
            }
            if let Some(slot) = self
                .bounce_items
                .get()
                .and_then(|slots| slots.get(item.index))
            {
                let prev_fill = slot
                    .fill_units
                    .fetch_max(BOUNCE_ITEM_PROGRESS_UNITS, Ordering::AcqRel);
                let prev_prog = slot
                    .progress_units
                    .fetch_max(BOUNCE_ITEM_PROGRESS_UNITS, Ordering::AcqRel);
                if prev_fill < BOUNCE_ITEM_PROGRESS_UNITS || prev_prog < BOUNCE_ITEM_PROGRESS_UNITS
                {
                    changed = true;
                }
            }
            if changed {
                self.bounce_revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Scratch stems share progress and cancellation, but only their final
    /// aligned sum can publish waveform samples for the destination.
    pub fn intermediate_bounce(&self) -> Self {
        let mut stem = self.clone();
        if let Some(item) = &mut stem.bounce_item {
            item.intermediate = true;
        }
        stem
    }

    /// Read only completed bins. An unfinished bin may still be accumulating
    /// samples from subsequent render blocks.
    pub fn bounce_item_waveform(&self, index: usize) -> Option<BounceWaveform> {
        let slot = self.bounce_items.get()?.get(index)?;
        let count = usize::from(slot.completed_bins.load(Ordering::Acquire));
        let peaks = slot.peaks.get()?;
        if count == 0 {
            return None;
        }
        Some(BounceWaveform {
            total_bins: peaks.len(),
            bins: peaks[..count]
                .iter()
                .map(|bin| bin.each_ref().map(ChannelPeak::read))
                .collect(),
            identical_channels: !slot.stereo.load(Ordering::Relaxed),
        })
    }

    /// Supply consecutive, finite output blocks from one offline renderer.
    /// The authored span excludes tails. A scratch renderer must use
    /// [Self::intermediate_bounce] and report only the final sum here.
    pub fn record_bounce_preview(
        &self,
        rendered_before: u64,
        span_frames: u64,
        block: &[hex_engine::Frame],
    ) {
        if block.is_empty() || rendered_before >= span_frames {
            return;
        }
        let Some(item) = self.bounce_item.as_ref().filter(|item| !item.intermediate) else {
            return;
        };
        let Some(slot) = self
            .bounce_items
            .get()
            .and_then(|slots| slots.get(item.index))
        else {
            return;
        };
        let count = span_frames.min(BOUNCE_PREVIEW_BINS as u64) as usize;
        let peaks = slot.peaks.get_or_init(|| {
            (0..count)
                .map(|_| std::array::from_fn(|_| ChannelPeak::new()))
                .collect()
        });
        if peaks.len() != count {
            return;
        }
        let usable = (span_frames - rendered_before).min(block.len() as u64) as usize;
        let total = u128::from(span_frames);
        let bins = count as u128;
        let mut frame_pos = u128::from(rendered_before);
        let mut bin = ((frame_pos * bins) / total) as usize;
        let mut remaining = &block[..usable];
        let mut stereo = false;
        while !remaining.is_empty() {
            // Invert floor(frame * bins / total) once per run, including
            // when an output block starts or ends partway through a bin.
            let end = ((bin as u128 + 1) * total).div_ceil(bins);
            let len = (end - frame_pos).min(remaining.len() as u128) as usize;
            let (samples, rest) = remaining.split_at(len);
            let mut extrema = peaks[bin].each_ref().map(ChannelPeak::read);
            for frame in samples {
                stereo |= frame[0] != frame[1];
                for (peak, &sample) in extrema.iter_mut().zip(frame) {
                    let value = if sample.is_finite() { sample } else { 0.0 };
                    peak.min = peak.min.min(value);
                    peak.max = peak.max.max(value);
                }
            }
            for (dst, peak) in peaks[bin].iter().zip(extrema) {
                dst.store(peak);
            }
            frame_pos += len as u128;
            remaining = rest;
            bin += 1;
        }
        if stereo {
            slot.stereo.store(true, Ordering::Relaxed);
        }
        let fill_units = (frame_pos * u128::from(BOUNCE_ITEM_PROGRESS_UNITS) / total) as u16;
        let completed = (frame_pos * bins / total) as u16;
        let advanced = slot.completed_bins.fetch_max(completed, Ordering::AcqRel) < completed;
        if slot.fill_units.fetch_max(fill_units, Ordering::AcqRel) < fill_units || advanced {
            self.bounce_revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn check(&self) -> Result<(), ExportError> {
        if self.state.load(Ordering::Acquire) == 1 {
            Err(ExportError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(crate) fn claim(&self) -> Result<(), ExportError> {
        self.check()?;
        if self.claimed.swap(true, Ordering::AcqRel) {
            return Err(ExportError::Invalid(
                "export control belongs to another job",
            ));
        }
        Ok(())
    }

    pub(crate) fn add_total(&self, extra: u64) {
        if extra > 0 {
            self.total.fetch_add(extra, Ordering::Release);
        }
    }

    pub(crate) fn advance(&self, count: usize) {
        let processed = self.processed.fetch_add(count as u64, Ordering::Release) + count as u64;
        if let Some(item) = &self.bounce_item {
            let total = self.total.load(Ordering::Relaxed);
            let mut changed = false;
            let units = item
                .share_units
                .saturating_sub(1)
                .saturating_mul(processed.min(total))
                .checked_div(total)
                .unwrap_or(0);
            let prev = item.reported_units.fetch_max(units, Ordering::AcqRel);
            if units > prev {
                self.bounce_units.fetch_add(units - prev, Ordering::Release);
                changed = true;
            }
            let item_units = 1
                + (u64::from(BOUNCE_ITEM_PROGRESS_UNITS - 2)
                    .saturating_mul(processed.min(total))
                    .checked_div(total)
                    .unwrap_or(0)) as u16;
            if let Some(slot) = self
                .bounce_items
                .get()
                .and_then(|slots| slots.get(item.index))
                && item_units > slot.progress_units.fetch_max(item_units, Ordering::AcqRel)
            {
                changed = true;
            }
            if changed {
                self.bounce_revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Seal a prepared generated-media transaction immediately before its
    /// infallible adoption. Cancellation can no longer win after this boundary.
    pub fn seal_prepared_adoption(&self) -> Result<(), ExportError> {
        self.begin_publication()
    }

    pub(crate) fn begin_publication(&self) -> Result<(), ExportError> {
        match self
            .state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => Ok(()),
            Err(1) => Err(ExportError::Cancelled),
            Err(_) => Err(ExportError::Invalid("export control was already published")),
        }
    }
}

/// Explicit output scope. Capture sums exclude Main/master processing and keep
/// the full contributor graph, including unselected contributors to Returns.
#[derive(Clone, Debug)]
pub enum ExportSignal {
    Main,
    CapturedMix(Vec<OutputCaptureId>),
    Stems(Vec<super::Stem>),
}

/// Conservative control-worker export scratch, separate from the engine's checked linear
/// runtime allowance. Includes exporter block/IO buffers, bounded capture-plan/selection backing,
/// and actual caller-owned selection/name capacities plus the ordered stem references. Engine
/// runtime/source/factory payloads, paths, filesystem/platform storage and the control stack are
/// excluded: this is neither whole-graph allocation provenance nor a source-frame reservation.
/// Invalid counts/names and byte overflow refuse before the job captures/distributes resources.
pub fn control_storage_allowance(signal: Option<&ExportSignal>) -> Result<usize, ExportError> {
    storage_allowance(signal, None)
}

/// Reserve the selected encoder's working set for a known output range.
pub fn control_storage_allowance_for_format(
    signal: &ExportSignal,
    format: ExportFormat,
    frames: u64,
) -> Result<usize, ExportError> {
    storage_allowance(Some(signal), Some((format, frames)))
}

fn storage_allowance(
    signal: Option<&ExportSignal>,
    encoding: Option<(ExportFormat, u64)>,
) -> Result<usize, ExportError> {
    let overflow = || ExportError::Invalid("export scratch allowance overflows");
    let block = FRAMES_PER_BLOCK
        .checked_mul(std::mem::size_of::<Frame>())
        .ok_or_else(overflow)?;
    let encoded_block = FRAMES_PER_BLOCK * super::format::MAX_FRAME_BYTES;
    let mut bytes = block
        .checked_add(encoded_block)
        .and_then(|bytes| {
            bytes.checked_add(
                std::mem::size_of::<ControlledRenderer>()
                    - std::mem::size_of::<Box<SessionPlayback>>(),
            )
        })
        .and_then(|bytes| {
            bytes.checked_add(crate::wave_pool::OfflineWaveExecutor::max_storage_bytes())
        })
        .ok_or_else(overflow)?;
    // Five shared scalar controls; conservative Arc headers/alignment, never source payloads.
    bytes = bytes
        .checked_add(
            5 * (2 * std::mem::size_of::<usize>()
                + std::mem::size_of::<AtomicU64>()
                + std::mem::align_of::<AtomicU64>()
                - 1),
        )
        .ok_or_else(overflow)?;
    let (count, selection, stems) = match signal {
        None | Some(ExportSignal::Main) => (0, 0, None),
        Some(ExportSignal::CapturedMix(ids)) => {
            if ids.is_empty() || ids.len() > hex_engine::MAX_OUTPUT_CAPTURES {
                return Err(ExportError::Invalid(
                    "invalid export output selection count",
                ));
            }
            (
                ids.len(),
                ids.capacity()
                    .checked_mul(std::mem::size_of::<OutputCaptureId>())
                    .ok_or_else(overflow)?,
                None,
            )
        }
        Some(ExportSignal::Stems(stems)) => {
            if stems.is_empty()
                || stems.len() > hex_engine::MAX_OUTPUT_CAPTURES
                || stems.iter().any(|stem| stem.name.len() > 4096)
            {
                return Err(ExportError::Invalid("invalid stem selection count"));
            }
            let names = stems.iter().try_fold(0usize, |bytes, stem| {
                bytes.checked_add(stem.name.capacity()).ok_or_else(overflow)
            })?;
            let selection = stems
                .capacity()
                .checked_mul(std::mem::size_of::<super::Stem>())
                .and_then(|bytes| bytes.checked_add(names))
                .ok_or_else(overflow)?;
            (stems.len(), selection, Some(stems))
        }
    };
    bytes = bytes.checked_add(selection).ok_or_else(overflow)?;
    let (io, encoder) = if stems.is_some() {
        let wav = if crate::stems::pipelines_wav(
            count,
            encoding.map_or(u64::MAX, |(_, frames)| frames),
        ) {
            crate::wav_pipeline::max_stem_storage_bytes(count)
                + crate::wav_pipeline::STEM_PIPELINE_CHUNK_FRAMES * std::mem::size_of::<Frame>()
        } else {
            0
        };
        let flac = |frames| count * crate::stems::flac_storage_per_stem(frames);
        let encoder = match encoding {
            Some((format, frames)) if format.is_flac() => flac(frames),
            Some(_) => wav,
            None => wav.max(flac(u64::MAX)),
        };
        (crate::stems::pool_storage_bound(count, encoding), encoder)
    } else {
        // One Main WAV pipeline is larger than one stereo FLAC encoder.
        (
            IO_BUFFER_BYTES + std::mem::size_of::<BufWriter<File>>(),
            crate::wav_pipeline::max_main_storage_bytes(),
        )
    };
    bytes = bytes
        .checked_add(io)
        .and_then(|b| b.checked_add(encoder))
        .ok_or_else(overflow)?;
    if count != 0 {
        // The plan rejects capacity above this existing bound after try_reserve_exact. Its
        // shared revision is already pinned/accounted by the job, not copied into this quote.
        let plan = OutputCapturePlan::maximum_storage_bytes(count);
        let outputs = count
            .checked_mul(block + std::mem::size_of::<&mut [Frame]>())
            .ok_or_else(overflow)?;
        bytes = bytes
            .checked_add(plan)
            .and_then(|bytes| bytes.checked_add(outputs))
            .ok_or_else(overflow)?;
    }
    if stems.is_some() {
        let ordered = count
            .checked_mul(
                std::mem::size_of::<&super::Stem>() + std::mem::size_of::<OutputCaptureId>(),
            )
            .ok_or_else(overflow)?;
        // The encoded block budget above is reused for each stem.
        bytes = bytes.checked_add(ordered).ok_or_else(overflow)?;
    }
    Ok(bytes)
}

/// Resolve an optional range for the controlled renderer. Explicit spans remain
/// exact. Automatic ranges include declared finite residual tails on the
/// relevant signal paths and refuse unbounded or excessive drain. Main output is
/// latency-compensated (see [`render_prepared_with_policy`]), so its automatic
/// end is the causal Main end less Main latency, in timeline frames.
pub fn controlled_frame_count(
    project: &Project,
    start: u64,
    frames: Option<u64>,
    signal: &ExportSignal,
) -> Result<u64, ExportError> {
    let frames = match frames {
        Some(frames) => frames,
        None => {
            let end = match signal {
                ExportSignal::Main => project
                    .untrimmed_main_end_frame()
                    .map_err(|_| {
                        ExportError::Invalid(
                            "automatic main range is unbounded or invalid; choose an explicit range",
                        )
                    })?
                    .map(|end| end.saturating_sub(u64::from(project.main_latency_frames()))),
                ExportSignal::CapturedMix(ids) => {
                    if ids.len() > hex_engine::MAX_OUTPUT_CAPTURES {
                        return Err(ExportError::Invalid(
                            "invalid export output selection count",
                        ));
                    }
                    project.untrimmed_capture_end_frame(ids).map_err(|_| {
                        ExportError::Invalid(
                            "automatic capture range is unbounded or invalid; choose an explicit range",
                        )
                    })?
                }
                ExportSignal::Stems(stems) => {
                    if stems.len() > hex_engine::MAX_OUTPUT_CAPTURES {
                        return Err(ExportError::Invalid("invalid stem selection count"));
                    }
                    let mut ids = Vec::new();
                    ids.try_reserve_exact(stems.len())
                        .map_err(|_| ExportError::Invalid("could not reserve stem selection"))?;
                    ids.extend(stems.iter().map(|stem| stem.id));
                    project.untrimmed_capture_end_frame(&ids).map_err(|_| {
                        ExportError::Invalid(
                            "automatic stem range is unbounded or invalid; choose an explicit range",
                        )
                    })?
                }
            };
            end.unwrap_or(0).saturating_sub(start)
        }
    };
    if frames == 0 || start.checked_add(frames).is_none() {
        return Err(ExportError::Invalid("invalid export range"));
    }
    Ok(frames)
}
