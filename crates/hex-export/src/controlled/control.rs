//! Export cancellation, progress accounting, storage allowance, and range sizing.
use super::*;

/// Maximum offline causal preroll duration permitted for a single export or
/// bounce job (1 hour). Interactive seek retains its smaller engine budget;
/// offline renders also seek past dead leading silence before this check.
pub const MAX_EXPORT_PREROLL_SECONDS: u64 = 3_600;

/// Maximum offline causal preroll frames for `sample_rate`.
pub fn max_export_preroll_frames(sample_rate: u32) -> u64 {
    u64::from(sample_rate).saturating_mul(MAX_EXPORT_PREROLL_SECONDS)
}

/// A cancellation/progress handle belonging to one admitted job. Never reuse it.
#[derive(Clone, Debug, Default)]
pub struct ExportControl {
    pub(super) state: Arc<AtomicU8>,
    pub(super) claimed: Arc<AtomicBool>,
    pub(super) processed: Arc<AtomicU64>,
    pub(super) total: Arc<AtomicU64>,
    pub(super) bounce_units: Arc<AtomicU64>,
    pub(super) bounce_item: Option<BounceItem>,
}

const BOUNCE_PROGRESS_UNITS: u64 = 10_000;

#[derive(Clone, Debug)]
pub(super) struct BounceItem {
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

    /// Scope the frame counters to one output within a serial or parallel bounce
    /// job. The stop/adoption fence stays shared and each item contributes its
    /// own monotonic share to the parent progress bar.
    pub fn for_bounce_item(&self, index: usize, count: usize) -> Result<Self, ExportError> {
        if index >= count || count > BOUNCE_PROGRESS_UNITS as usize {
            return Err(ExportError::Invalid("invalid bounce progress item"));
        }
        let unit = |i: usize| i as u64 * BOUNCE_PROGRESS_UNITS / count as u64;
        Ok(Self {
            state: Arc::clone(&self.state),
            claimed: Arc::clone(&self.claimed),
            bounce_units: Arc::clone(&self.bounce_units),
            bounce_item: Some(BounceItem {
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
            let prev = item
                .reported_units
                .fetch_max(item.share_units, Ordering::AcqRel);
            if item.share_units > prev {
                self.bounce_units
                    .fetch_add(item.share_units - prev, Ordering::Release);
            }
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
            let units = item
                .share_units
                .saturating_sub(1)
                .saturating_mul(processed.min(total))
                .checked_div(total)
                .unwrap_or(0);
            let prev = item.reported_units.fetch_max(units, Ordering::AcqRel);
            if units > prev {
                self.bounce_units.fetch_add(units - prev, Ordering::Release);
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
