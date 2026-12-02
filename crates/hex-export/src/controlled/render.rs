//! Controlled prepared-revision export job specifications and standard render entrypoints.
use super::*;

/// Complete description of a controlled prepared-revision export job.
pub struct ExportJobSpec<'a> {
    pub path: &'a Path,
    pub revision: Arc<PreparedRevision>,
    pub resources: Option<&'a PreparedDeviceResources>,
    pub start: u64,
    pub frames: u64,
    pub signal: ExportSignal,
    pub format: ExportFormat,
    pub control: &'a ExportControl,
    pub publication: &'a Publication,
}

/// Complete description of a linear Main export through caller-owned foreign processors.
pub struct ForeignLinearExportSpec<'a> {
    pub path: &'a Path,
    pub revision: Arc<PreparedRevision>,
    pub resources: Option<&'a PreparedDeviceResources>,
    pub start: u64,
    pub frames: u64,
    pub format: ExportFormat,
    pub control: &'a ExportControl,
    pub publication: &'a Publication,
}

/// Render a selected half-open frame range to a new dithered PCM16 WAV. Stateful history
/// is reconstructed from zero without Seek, in cancellable 256-frame blocks.
/// Preroll has the existing bounded engine work ceiling. Authored Arrangement
/// source loops render on the linear timeline without transport wrapping.
/// No live/Session history is captured.
pub fn render_prepared_controlled(
    path: &Path,
    revision: Arc<PreparedRevision>,
    start: u64,
    frames: u64,
    signal: ExportSignal,
    control: &ExportControl,
) -> Result<ExportReport, ExportError> {
    render_prepared_with_policy(ExportJobSpec {
        path,
        revision,
        resources: None,
        start,
        frames,
        signal,
        format: ExportFormat::Pcm16,
        control,
        publication: &Publication::CreateNew,
    })
}

/// Controlled range export under an explicit publication policy.
///
/// Main output is latency-compensated: file frame 0 is timeline
/// frame `start` and the file holds exactly `frames` frames. History is
/// reconstructed causally, then `frames + main latency` frames render and the
/// first `main latency` output frames are discarded, so compensation consumes
/// preroll rather than audio. Captured mixes and stems keep their causal
/// pre-Main capture timing. `format` selects the WAV sample format of the file
/// or of every stem file in a batch.
pub fn render_prepared_with_policy(spec: ExportJobSpec<'_>) -> Result<ExportReport, ExportError> {
    render_prepared_using(spec)
}

/// Causal range export through exact ordinary resource scopes. Preroll, selected outputs,
/// cancellation and publication match the resource-free controlled path. The caller owns and
/// admits the borrowed source set until this synchronous operation and runtime destruction end.
pub fn render_prepared_controlled_with_device_resources(
    path: &Path,
    revision: Arc<PreparedRevision>,
    resources: &PreparedDeviceResources,
    start: u64,
    frames: u64,
    signal: ExportSignal,
    control: &ExportControl,
) -> Result<ExportReport, ExportError> {
    render_prepared_using(ExportJobSpec {
        path,
        revision,
        resources: Some(resources),
        start,
        frames,
        signal,
        format: ExportFormat::Pcm16,
        control,
        publication: &Publication::CreateNew,
    })
}

/// The same ordinary resource range with existing explicit overwrite consent semantics.
pub fn render_prepared_with_device_resources_and_policy<'a>(
    mut spec: ExportJobSpec<'a>,
    resources: &'a PreparedDeviceResources,
) -> Result<ExportReport, ExportError> {
    spec.resources = Some(resources);
    render_prepared_using(spec)
}

fn render_prepared_using(spec: ExportJobSpec<'_>) -> Result<ExportReport, ExportError> {
    render_prepared_using_pages(spec, None)
}

/// Linear export with caller-owned, independently verified offline pages.
/// Optional ordinary resources borrow the exact admitted compiler scope; page
/// preparation does not create or replace those leases. Preparation covers
/// preroll and every output/capture/stem chunk. A miss or
/// failed final verification refuses ordinary publication; no resident fallback.
pub fn render_prepared_with_pages_and_policy(
    spec: ExportJobSpec<'_>,
    pages: &mut dyn PreparedExportPages,
) -> Result<ExportReport, ExportError> {
    render_prepared_using_pages(spec, Some(pages))
}

/// Controlled range export with explicit post-processing [`ExportOptions`]
/// (optional deterministic windowed-sinc target sample-rate conversion and
/// explicit opt-in peak or LUFS loudness normalization) and optional verified
/// offline pages.
///
/// When `options` is identity (no rate change and normalization off), rendering
/// streams directly to the staged WAV or FLAC output with zero extra buffering.
/// When target SRC or normalization is requested, the compensated Arrangement
/// output is rendered in cancellable blocks, resampled via `hex-media` V2 SRC,
/// normalized with the exact applied gain reported on [`ExportReport`], and
/// published atomically under the same [`Publication`] policy.
pub fn render_prepared_with_options(
    spec: ExportJobSpec<'_>,
    options: ExportOptions,
    mut pages: Option<&mut dyn PreparedExportPages>,
) -> Result<ExportReport, ExportError> {
    options.validate()?;
    let source_rate = spec.revision.arrangement().sample_rate();
    if options.is_identity(source_rate) {
        return render_prepared_using_pages(spec, pages);
    }
    let ExportJobSpec {
        path,
        revision,
        resources,
        start,
        frames,
        signal,
        format,
        control,
        publication,
    } = spec;
    if matches!(signal, ExportSignal::Stems(_)) {
        return Err(ExportError::Invalid(
            "stem batch export does not support target sample-rate conversion or normalization",
        ));
    }
    preflight_destination(path, publication)?;
    let target_rate = options.target_sample_rate.unwrap_or(source_rate);
    let source_frame_count = usize::try_from(frames)
        .ok()
        .filter(|&count| count <= crate::post::MAX_POST_PROCESSED_FRAMES)
        .ok_or(ExportError::Invalid(
            "post-processed export frame count exceeds bounded limit",
        ))?;

    control.check()?;
    let conversion = crate::post::plan_export_conversion(source_rate, target_rate, frames)?;
    control.claim()?;
    let latency = main_compensation(&revision, &signal, frames);
    let rendered_frames = compensated_frames(start, frames, latency)?;

    let playback = prepare_runtime_with_pages(
        revision,
        resources,
        start,
        rendered_frames,
        control,
        pages.as_deref_mut(),
    )?;
    let (plan, buffers) = match signal {
        ExportSignal::Main => (None, Vec::new()),
        ExportSignal::CapturedMix(ids) => {
            if ids.is_empty() {
                return Err(ExportError::Invalid("export output selection is empty"));
            }
            let plan = playback
                .output_capture_plan(&ids, FRAMES_PER_BLOCK)
                .map_err(|_| ExportError::Invalid("invalid export output selection"))?;
            let mut buffers = Vec::new();
            buffers
                .try_reserve_exact(ids.len())
                .map_err(|_| ExportError::Invalid("could not reserve export capture buffers"))?;
            for _ in &ids {
                buffers.push([[0.0; 2]; FRAMES_PER_BLOCK]);
            }
            (Some(plan), buffers)
        }
        ExportSignal::Stems(_) => {
            return Err(ExportError::Invalid(
                "stem batch export does not support target sample-rate conversion or normalization",
            ));
        }
    };
    let wave = crate::wave_pool::OfflineWaveExecutor::for_playback(&playback, rendered_frames);
    let mut renderer = ControlledRenderer {
        playback,
        wave,
        sources: None,
        pages,
        plan,
        buffers,
        control: control.clone(),
    };
    // Buffered export always makes a final encoding pass, even at unity
    // gain. Budget it and any conversion before rendering can appear complete.
    control.add_total(
        conversion
            .as_ref()
            .map_or(frames, |plan| plan.output_frames() * 2),
    );
    discard_latency(&mut renderer, latency)?;

    let mut rendered_peak = 0.0_f32;
    let rendered = crate::post::fill_pcm(source_frame_count, control, |_, chunk| {
        renderer.render_block(chunk)?;
        rendered_peak = rendered_peak.max(crate::post::scan_finite_peak(chunk)?);
        Ok(())
    })?;
    if let Some(pages) = renderer.pages.as_deref_mut() {
        pages.finish(control)?;
    }
    // Release the playback graph and join its workers before reserving converted PCM.
    drop(renderer);
    control.check()?;

    // Perform deterministic windowed-sinc target SRC if requested, polling live cancellation.
    let (processed, precomputed_peak) = if let Some(plan) = conversion {
        // Conversion can change the peak. Reduce freshly written samples
        // while the window is hot, avoiding a later full scan.
        let mut peak =
            (!matches!(options.normalization, crate::ExportNormalization::Off)).then_some(0.0_f32);
        let processed = crate::post::resample_export_frames(plan, rendered, control, |window| {
            if let Some(value) = peak.as_mut() {
                *value = value.max(crate::post::scan_finite_peak(window)?);
            }
            Ok(())
        })?;
        (processed, peak)
    } else {
        (rendered, Some(rendered_peak))
    };
    control.check()?;

    // Compute explicit opt-in peak or LUFS normalization gain; linear scaling is
    // fused directly into L1-resident buffered encoding chunks to avoid a full
    // extra in-place read/write pass over the output buffer.
    let applied_gain = crate::post::compute_normalization_gain_with_peak(
        &processed,
        target_rate,
        options.normalization,
        precomputed_peak,
        control,
    )?;
    control.check()?;

    let output_frames = processed.len() as u64;
    let output_start = if target_rate == source_rate { start } else { 0 };
    publish_encoded_with_gain(
        path,
        target_rate,
        output_start,
        output_frames,
        publication,
        format,
        applied_gain,
        || {
            Ok(BufferedExportRenderer {
                frames: processed,
                offset: 0,
                gain: applied_gain.linear,
                control: control.clone(),
            })
        },
    )
}

struct BufferedExportRenderer {
    frames: Vec<Frame>,
    offset: usize,
    gain: f64,
    control: ExportControl,
}

impl BlockRenderer for BufferedExportRenderer {
    fn render_block(&mut self, out: &mut [Frame]) -> Result<(), ExportError> {
        self.control.check()?;
        let end = self
            .offset
            .checked_add(out.len())
            .filter(|&end| end <= self.frames.len())
            .ok_or(ExportError::Invalid("buffered export underrun"))?;
        if self.gain != 1.0 {
            crate::post::apply_gain_into(&self.frames[self.offset..end], out, self.gain);
        } else {
            out.copy_from_slice(&self.frames[self.offset..end]);
        }
        self.control.advance(out.len());
        self.offset = end;
        Ok(())
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        self.control.begin_publication()
    }

    fn buffered_frames(&self) -> Option<crate::BufferedFrames<'_>> {
        Some(crate::BufferedFrames {
            frames: &self.frames,
            gain: self.gain,
            control: &self.control,
        })
    }
}
