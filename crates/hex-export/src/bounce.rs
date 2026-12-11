//! Bounded float WAV source bounce with source loops and create-new publication.
use super::*;
mod buffered;
mod streaming;

/// Bounces up to 262,144 frames (2 MiB of stereo float32 PCM, ~5.5 s at 48 kHz)
/// stage in memory before `publish_encoded`; longer bounces stream directly to a
/// temporary float32 WAV file with O(1) RAM and O(1) tail truncation.
const IN_MEMORY_BOUNCE_THRESHOLD_FRAMES: u64 = 262_144;

/// Maximum release tail after the selected clip span, in seconds. Session
/// preparation reserves the same allowance before rendering or adopting media.
/// Unfinished tails are truncated at this cap; exact-range bounces add no tail.
pub const MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS: u64 = 30;

/// Consecutive below-threshold silence required before ending an unbounded
/// foreign processor tail (`ForeignBounceRenderer::has_unbounded_tail`).
/// Preserves reverb decays and delay gaps up to 1 second while preventing
/// silent `kInfiniteTail` VST3 plugins from rendering the full 30-second cap.
const UNBOUNDED_FOREIGN_TAIL_SILENCE_SECONDS: u64 = 1;

// -80 dBFS peak per channel is a conservative offline trimming policy, not a
// runtime quiescence claim or a universal threshold of human hearing.
const BOUNCE_TAIL_SILENCE_PEAK: f32 = 0.0001;

#[cfg(all(test, feature = "instrument-test-support"))]
#[path = "bounce/partition_tests.rs"]
mod partition_tests;

/// Render an isolated source revision to lossless float32 PCM. Preroll chases
/// mutable instrument history at nonzero placements; no mix clamp/quantization.
/// Source loops retain phase; transport wrapping and Session commands are disabled.
/// Output is limited to `hex_engine::session_playback::MAX_FINITE_BOUNCE_FRAMES`.
pub fn render_bounce_new(
    path: &Path,
    revision: Arc<PreparedRevision>,
    start: u64,
    frames: u64,
    source_gain: f32,
) -> Result<ExportReport, ExportError> {
    render_bounce_using(path, revision, None, start, frames, source_gain)
}

/// Float32 source bounce through the ordinary scoped renderer and bounded preroll.
/// The caller supplies an isolated admitted revision and pins its exact resource set. No monitor
/// inputs are captured, and source gain remains a final unclamped float multiplication.
pub fn render_bounce_new_with_device_resources(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: &PreparedDeviceResources,
    start: u64,
    frames: u64,
    source_gain: f32,
) -> Result<ExportReport, ExportError> {
    render_bounce_using(path, revision, Some(resources), start, frames, source_gain)
}
fn render_bounce_using(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    source_gain: f32,
) -> Result<ExportReport, ExportError> {
    reject_active_external_hardware(&revision)?;
    if !source_gain.is_finite() || source_gain <= 0.0 {
        return Err(ExportError::Invalid("invalid bounce source gain"));
    }
    let rate = revision.arrangement().sample_rate();
    publish_encoded(
        path,
        rate,
        start,
        frames,
        &Publication::CreateNew,
        ExportFormat::Float32,
        || {
            let control = ExportControl::default();
            let playback = controlled::prepare_bounce_runtime(
                revision, resources, start, frames, &control, None,
            )?;
            Ok(BounceRenderer(playback, source_gain))
        },
    )
}
struct BounceRenderer(Box<SessionPlayback>, f32);
impl BlockRenderer for BounceRenderer {
    fn render_block(&mut self, frames: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        self.0.render(frames).map_err(ExportError::SessionRender)?;
        for frame in frames {
            for sample in frame {
                *sample *= self.1;
            }
        }
        Ok(())
    }
}

/// Complete description of an arrangement bounce job.
pub struct BounceSpec<'a> {
    pub path: &'a Path,
    pub revision: Arc<PreparedRevision>,
    pub resources: Option<&'a PreparedDeviceResources>,
    pub start: u64,
    pub frames: u64,
    pub include_tails: bool,
    pub control: &'a ExportControl,
}

/// Selected-track bounce, post-device and before the retained mixer. Exact
/// ranges discard causal preroll then write exactly `frames`; clip mode keeps
/// rendering actual releases until the isolated runtime is quiescent, up to
/// `MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS` after the selected span. A tail still
/// sounding at that cap is truncated with a short linear de-click fade-out
/// confined to the tail (leaving the selected span untouched) and published.
/// Final tail length ignores peaks at/below -80 dBFS in both channels, keeping
/// up to 50 ms after the last louder tail frame. The selected span and retained PCM
/// are unchanged. Render through quiescence or the cap before trimming, so a
/// quiet gap cannot hide a later audible echo; noise can still cost full rendering.
/// Discard the isolated output path's declared latency before capturing the
/// selected span. Tail completion also drains any pending compensation delay.
/// The control may cancel rendering/publication; the session seals it only at
/// the final model-adoption boundary, after all files are prepared.
pub fn render_arrangement_bounce_new(spec: BounceSpec<'_>) -> Result<ExportReport, ExportError> {
    render_arrangement_bounce_with_pages(spec, None)
}

/// As [`render_arrangement_bounce_new`], with an optional caller-owned offline
/// page provider for file-backed (streamed) sources. Each block is prepared
/// before any runtime mutation and completed after it, so a page miss fails the
/// job instead of rendering silence. `finish` runs after the last block and before
/// any publication; the provider's resources are its own and stay with the caller.
/// Without a provider, a streamed source refuses as before.
pub fn render_arrangement_bounce_with_pages(
    spec: BounceSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
) -> Result<ExportReport, ExportError> {
    render_arrangement_bounce_partitioned(
        spec,
        RenderInputs {
            pages,
            foreign: None,
        },
        FRAMES_PER_BLOCK,
    )
}

/// A private, independently prepared foreign processor set for one bounce.
/// The host owns its instances and confirms each complete render block. An
/// error aborts the job before its WAV or model edit can be published.
pub trait ForeignBounceRenderer {
    fn max_block_frames(&self) -> usize;
    /// Truthful opt-out for plugins that cannot render accurately offline and
    /// require a real-time render pass instead. Checked before staging output.
    fn requires_realtime_fallback(&self) -> bool {
        false
    }
    /// Optional control-side setup on the freshly constructed, stopped export
    /// `SessionPlayback` before `Seek`/`Play` and preroll begin (for example,
    /// installing validated `MultiOutputRouteTable` bindings for offline bounce).
    fn configure_playback(&mut self, _playback: &mut SessionPlayback) -> Result<(), ExportError> {
        Ok(())
    }
    /// True only after the declared finite tail allowance elapsed and the
    /// engine released its source gates. Unknown tails keep the finite cap.
    fn tail_is_drained(&self, _quiescent_source_frames: u64) -> bool {
        false
    }
    /// True when the processor declared an unbounded/infinite tail (for
    /// example VST3 `kInfiniteTail`), allowing the bounce loop to end early
    /// after sustained consecutive silence once the source is quiescent.
    fn has_unbounded_tail(&self) -> bool {
        false
    }
    /// Write both channels of every output frame on success.
    fn render_block(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        control: &ExportControl,
    ) -> Result<(), ExportError>;
    /// Render one block while capturing selected canonical track/return outputs
    /// (for solo-source / chosen-track bounce and multi-stem batch export).
    fn render_block_with_capture(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [hex_engine::Frame],
        pages: Option<&mut dyn hex_engine::MediaPages>,
        capture: &mut hex_engine::OutputCapture<'_, '_>,
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        let _ = (playback, output, pages, capture, control);
        Err(ExportError::Invalid(
            "foreign renderer does not support captured output export",
        ))
    }
    /// Complete the provider before WAV publication. Drop must also clean
    /// its private instance on cancellation or any earlier refusal.
    fn finish(&mut self, control: &ExportControl) -> Result<(), ExportError>;
}

/// Run the same finite bounce with a caller-owned offline processor set.
pub fn render_arrangement_bounce_with_foreign(
    spec: BounceSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
    foreign: &mut dyn ForeignBounceRenderer,
) -> Result<ExportReport, ExportError> {
    if foreign.requires_realtime_fallback() {
        return Err(ExportError::Invalid(
            "offline vst3 plugin requires real-time render fallback",
        ));
    }
    let block_frames = foreign.max_block_frames().min(FRAMES_PER_BLOCK);
    render_arrangement_bounce_partitioned(
        spec,
        RenderInputs {
            pages,
            foreign: Some(foreign),
        },
        block_frames,
    )
}

/// Page preparation and completion enclose the same capture for every writer.
pub(super) fn render_capture(
    playback: &mut SessionPlayback,
    output: &mut [hex_engine::Frame],
    capture: &mut hex_engine::OutputCapture<'_, '_>,
    pages: Option<&mut (dyn PreparedExportPages + '_)>,
    foreign: Option<&mut (dyn crate::ForeignBounceRenderer + '_)>,
    wave: Option<&mut dyn hex_engine::WaveExecutor>,
    control: &ExportControl,
) -> Result<(), ExportError> {
    if let Some(pages) = pages {
        pages.prepare_chunk(playback, output.len(), control)?;
        let mut view = crate::pages::PageView(pages);
        if let Some(provider) = foreign {
            provider.render_block_with_capture(
                playback,
                output,
                Some(&mut view),
                capture,
                control,
            )?;
        } else {
            playback
                .render_with_pages_capture_and_wave(output, &mut view, capture, wave)
                .map_err(ExportError::SessionRender)?;
        }
        pages.complete_chunk()?;
    } else if let Some(provider) = foreign {
        provider.render_block_with_capture(playback, output, None, capture, control)?;
    } else {
        playback
            .render_with_capture_and_wave(output, capture, wave)
            .map_err(ExportError::SessionRender)?;
    }
    // output(index) can return Some(empty) for an uncommitted block.
    if capture.valid_frames() != output.len() {
        return Err(ExportError::Invalid("incomplete export capture"));
    }
    Ok(())
}

pub(super) struct RenderInputs<'p, 'pages, 'f> {
    pub(super) pages: Option<&'p mut (dyn PreparedExportPages + 'pages)>,
    pub(super) foreign: Option<&'f mut dyn ForeignBounceRenderer>,
}
impl RenderInputs<'_, '_, '_> {
    pub(super) fn render(
        &mut self,
        playback: &mut SessionPlayback,
        output: &mut [hex_engine::Frame],
        control: &ExportControl,
    ) -> Result<(), ExportError> {
        // Scratch is reused across preroll and render blocks. A provider
        // that writes only part of it must not publish old channel samples.
        if self.foreign.is_some() {
            output.fill([f32::NAN; 2]);
        }
        if let Some(pages) = self.pages.as_deref_mut() {
            pages.prepare_chunk(playback, output.len(), control)?;
            let mut view = crate::pages::PageView(pages);
            if let Some(foreign) = self.foreign.as_deref_mut() {
                foreign.render_block(playback, output, Some(&mut view), control)?;
            } else {
                playback
                    .render_with_pages(output, &mut view)
                    .map_err(ExportError::SessionRender)?;
            }
            pages.complete_chunk()
        } else if let Some(foreign) = self.foreign.as_deref_mut() {
            foreign.render_block(playback, output, None, control)
        } else {
            playback.render(output).map_err(ExportError::SessionRender)
        }?;
        if self.foreign.is_some() && output.iter().flatten().any(|s| !s.is_finite()) {
            return Err(ExportError::Invalid(
                "incomplete or non-finite foreign render block",
            ));
        }
        Ok(())
    }
}

enum BounceSampleSink<'a> {
    InMemory(buffered::Samples<'a>),
    Streamed(streaming::StreamedFloat32Sink<'a>),
}

impl<'a> BounceSampleSink<'a> {
    fn new(
        path: &'a Path,
        rate: u32,
        frames: u64,
        maximum: u64,
        control: &'a ExportControl,
        in_memory_threshold: u64,
    ) -> Result<Self, ExportError> {
        if maximum <= in_memory_threshold {
            Ok(Self::InMemory(buffered::Samples::new(
                frames, maximum, control,
            )?))
        } else {
            Ok(Self::Streamed(streaming::StreamedFloat32Sink::new(
                path, rate, control,
            )?))
        }
    }

    fn len(&self) -> u64 {
        match self {
            Self::InMemory(audio) => audio.len() as u64,
            Self::Streamed(sink) => sink.len(),
        }
    }

    fn append(&mut self, block: &[hex_engine::Frame]) -> Result<(), ExportError> {
        match self {
            Self::InMemory(audio) => audio.append(block),
            Self::Streamed(sink) => sink.append(block),
        }
    }

    fn finish(
        self,
        path: &Path,
        rate: u32,
        start: u64,
        final_frames: u64,
        fade_out_frames: usize,
    ) -> Result<ExportReport, ExportError> {
        match self {
            Self::InMemory(mut audio) => {
                let end = usize::try_from(final_frames)
                    .map_err(|_| ExportError::Invalid("bounce sample offset overflows"))?;
                audio.truncate(end);
                audio.fade_out_tail(fade_out_frames);
                publish_encoded(
                    path,
                    rate,
                    start,
                    final_frames,
                    &Publication::CreateNew,
                    ExportFormat::Float32,
                    || Ok(audio),
                )
            }
            Self::Streamed(sink) => sink.finish_and_publish(final_frames, fade_out_frames),
        }
    }
}

fn render_arrangement_bounce_partitioned(
    spec: BounceSpec<'_>,
    inputs: RenderInputs<'_, '_, '_>,
    block_frames: usize,
) -> Result<ExportReport, ExportError> {
    render_arrangement_bounce_partitioned_with_threshold(
        spec,
        inputs,
        block_frames,
        IN_MEMORY_BOUNCE_THRESHOLD_FRAMES,
    )
}

fn render_arrangement_bounce_partitioned_with_threshold(
    spec: BounceSpec<'_>,
    mut inputs: RenderInputs<'_, '_, '_>,
    block_frames: usize,
    in_memory_threshold: u64,
) -> Result<ExportReport, ExportError> {
    reject_active_external_hardware(&spec.revision)?;
    let BounceSpec {
        path,
        revision,
        resources,
        start,
        frames,
        include_tails,
        control,
    } = spec;
    if block_frames == 0 || block_frames > FRAMES_PER_BLOCK {
        return Err(ExportError::Invalid("invalid bounce block size"));
    }
    control.check()?;
    let latency = u64::from(revision.arrangement().main_latency_frames());
    if frames == 0 || frames > hex_engine::session_playback::MAX_FINITE_BOUNCE_FRAMES {
        return Err(ExportError::Invalid("bounce exceeds its frame budget"));
    }
    let rate = revision.arrangement().sample_rate();
    let tail_budget = if include_tails {
        u64::from(rate)
            .checked_mul(MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS)
            .ok_or(ExportError::Invalid("bounce tail budget overflows"))?
    } else {
        0
    };
    let maximum = frames
        .checked_add(tail_budget)
        .filter(|n| *n <= hex_engine::session_playback::MAX_FINITE_BOUNCE_FRAMES)
        .ok_or(ExportError::Invalid(
            "bounce including tail allowance exceeds its frame budget",
        ))?;
    let rendered_maximum = maximum
        .checked_add(latency)
        .filter(|n| *n <= hex_engine::session_playback::MAX_FINITE_BOUNCE_FRAMES)
        .ok_or(ExportError::Invalid(
            "compensated bounce exceeds its frame budget",
        ))?;
    start
        .checked_add(rendered_maximum)
        .ok_or(ExportError::Invalid("compensated bounce range overflows"))?;
    // Reject collisions before expensive preroll or provider work. The
    // create-new writer still arbitrates races at publication.
    preflight_destination(path, &Publication::CreateNew)?;
    if inputs.pages.is_none()
        && inputs.foreign.is_none()
        && revision.arrangement().contains_streamed_sources()
    {
        return Err(ExportError::SessionRender(
            hex_engine::SessionPlaybackError::MediaPagesUnavailable,
        ));
    }
    let mut playback = controlled::prepare_bounce_runtime_with_inputs(
        revision,
        resources,
        start,
        rendered_maximum,
        control,
        &mut inputs,
        block_frames,
    )?;
    let mut block = [[0.0; 2]; FRAMES_PER_BLOCK];
    let mut remaining_latency = latency;
    while remaining_latency != 0 {
        control.check()?;
        let count = remaining_latency.min(block_frames as u64) as usize;
        inputs.render(&mut playback, &mut block[..count], control)?;
        if inputs.foreign.is_none() && block[..count].iter().flatten().any(|s| !s.is_finite()) {
            return Err(ExportError::Invalid("bounce produced a non-finite sample"));
        }
        remaining_latency -= count as u64;
        control.advance(count);
    }
    // The writer uses whole native blocks except at EOF. Keep smaller
    // provider partitions and fallible provider finalization ahead of
    // staging, so a provider error cannot leave an unpublished WAV.
    if !include_tails
        && inputs.foreign.is_none()
        && inputs.pages.is_none()
        && block_frames == FRAMES_PER_BLOCK
    {
        return publish_encoded(
            path,
            rate,
            start,
            frames,
            &Publication::CreateNew,
            ExportFormat::Float32,
            || {
                Ok(ExactResidentBounce {
                    playback,
                    control,
                    rendered: 0,
                    span_frames: frames,
                })
            },
        );
    }
    let mut audio =
        BounceSampleSink::new(path, rate, frames, maximum, control, in_memory_threshold)?;
    let unbounded_silence_hold =
        u64::from(rate).saturating_mul(UNBOUNDED_FOREIGN_TAIL_SILENCE_SECONDS);
    let mut rendered = 0_u64;
    let mut quiet_frames = 0_u64;
    let mut unbounded_silent_frames = 0_u64;
    let mut tail_quiescent = false;
    let mut quiet_source_at = None;
    let mut quiet_start = None;
    let mut last_audible_block_end = frames;
    let mut last_audible_end: Option<u64> = None;
    let stopped_quiescent = loop {
        control.check()?;
        let boundary = if rendered < frames { frames } else { maximum };
        let count = (boundary - rendered).min(block_frames as u64) as usize;
        if count != 0 {
            inputs.render(&mut playback, &mut block[..count], control)?;
            if inputs.foreign.is_none() && block[..count].iter().flatten().any(|s| !s.is_finite()) {
                return Err(ExportError::Invalid("bounce produced a non-finite sample"));
            }
            audio.append(&block[..count])?;
            control.record_bounce_preview(rendered, frames, &block[..count]);
            rendered += count as u64;
            control.advance(count);
        }
        if rendered >= frames && include_tails {
            // Tail trimming and provider quiescence need the same decision.
            // Search only this block and retain the exact exclusive end.
            let audible = if rendered > frames || inputs.foreign.is_some() {
                block[..count]
                    .iter()
                    .rposition(|frame| frame.iter().any(|s| s.abs() > BOUNCE_TAIL_SILENCE_PEAK))
            } else {
                None
            };
            if rendered > frames
                && let Some(last) = audible
            {
                last_audible_block_end = rendered;
                last_audible_end = Some(audio.len() - count as u64 + last as u64 + 1);
            }
            let was_quiescent = tail_quiescent;
            let source_quiescent = playback.arrangement_bounce_is_quiescent();
            if !source_quiescent {
                quiet_source_at = None;
                unbounded_silent_frames = 0;
            } else if rendered > frames {
                if audible.is_some() {
                    unbounded_silent_frames = 0;
                } else {
                    unbounded_silent_frames = unbounded_silent_frames.saturating_add(count as u64);
                }
            }
            tail_quiescent = source_quiescent
                && inputs.foreign.as_ref().is_none_or(|foreign| {
                    let since = rendered - *quiet_source_at.get_or_insert(rendered);
                    let drained = foreign.tail_is_drained(since)
                        || (foreign.has_unbounded_tail()
                            && since >= latency
                            && unbounded_silent_frames >= unbounded_silence_hold);
                    drained && audible.is_none()
                });
            if !tail_quiescent {
                quiet_start = None;
            } else if !was_quiescent {
                quiet_start = Some(rendered);
            }
            // Compensation edges can still hold samples after processors first
            // become idle. Drain a complete path latency after that observation.
            quiet_frames = if tail_quiescent && was_quiescent {
                quiet_frames.saturating_add(count as u64)
            } else {
                0
            };
        }
        let stopped_quiescent = include_tails && tail_quiescent && quiet_frames >= latency;
        if rendered == maximum || (rendered >= frames && (!include_tails || stopped_quiescent)) {
            break stopped_quiescent;
        }
    };
    drop(playback);
    // Verify and release the provider before anything is published.
    if let Some(foreign) = inputs.foreign {
        foreign.finish(control)?;
    }
    if let Some(pages) = inputs.pages {
        pages.finish(control)?;
    }
    let mut final_frames = rendered;
    if include_tails {
        // Extra latency-drain blocks only verify that hidden compensation
        // buffers are empty. Do not turn their silence into additional padding.
        let mut available = audio.len();
        if stopped_quiescent && let Some(start) = quiet_start {
            available = start.max(last_audible_block_end).min(rendered);
        }
        final_frames = if let Some(audible_end) = last_audible_end {
            // Round the 50 ms padding up to a whole frame, bounded by audio
            // already rendered. This never extends the original 30-second cap.
            let padding = u64::from(rate.div_ceil(20));
            audible_end.saturating_add(padding).min(available)
        } else {
            frames
        };
    }
    let fade_out_frames =
        if include_tails && !stopped_quiescent && rendered == maximum && final_frames > frames {
            let tail_frames = usize::try_from(final_frames - frames).unwrap_or(usize::MAX);
            // 5 ms linear de-click fade-out confined to the cap-truncated tail.
            let declick = ((u64::from(rate) * 5) / 1000).clamp(1, 512) as usize;
            declick.min(tail_frames)
        } else {
            0
        };
    audio.finish(path, rate, start, final_frames, fade_out_frames)
}

/// Exact resident ranges have a known WAV length and need no PCM staging.
struct ExactResidentBounce<'a> {
    playback: Box<SessionPlayback>,
    control: &'a ExportControl,
    rendered: u64,
    span_frames: u64,
}

impl BlockRenderer for ExactResidentBounce<'_> {
    fn render_block(&mut self, output: &mut [hex_engine::Frame]) -> Result<(), ExportError> {
        for block in output.chunks_mut(FRAMES_PER_BLOCK) {
            self.control.check()?;
            self.playback
                .render(block)
                .map_err(ExportError::SessionRender)?;
            if block.iter().flatten().any(|s| !s.is_finite()) {
                return Err(ExportError::Invalid("bounce produced a non-finite sample"));
            }
            self.control
                .record_bounce_preview(self.rendered, self.span_frames, block);
            self.rendered = self.rendered.saturating_add(block.len() as u64);
            self.control.advance(block.len());
        }
        Ok(())
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        self.control.check()
    }
}
