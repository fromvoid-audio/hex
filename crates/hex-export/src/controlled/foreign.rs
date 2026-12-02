//! Foreign-plugin, paged-stream, and control-sampler export renderers.
use super::*;

/// Render Main, CapturedMix (solo-source / chosen-track), or Stems through
/// independently owned offline foreign processors and optional verified pages.
/// Plugins requiring real-time rendering refuse before touching destination files.
pub fn render_prepared_with_foreign(
    spec: ExportJobSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
    foreign: &mut dyn crate::ForeignBounceRenderer,
) -> Result<ExportReport, ExportError> {
    if foreign.requires_realtime_fallback() {
        return Err(ExportError::Invalid(
            "offline vst3 plugin requires real-time render fallback",
        ));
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
    match signal {
        ExportSignal::Main => render_linear_main_with_foreign(
            ForeignLinearExportSpec {
                path,
                revision,
                resources,
                start,
                frames,
                format,
                control,
                publication,
            },
            pages,
            foreign,
        ),
        ExportSignal::Stems(stems) => {
            if !matches!(publication, Publication::CreateNew) {
                return Err(ExportError::Invalid("stem batches require a new directory"));
            }
            super::stems::render_stems_using_pages_and_foreign(
                super::stems::StemBatchSpec {
                    path,
                    revision,
                    resources,
                    start,
                    frames,
                    stems: &stems,
                    format,
                    control,
                },
                pages,
                foreign,
            )
        }
        ExportSignal::CapturedMix(ids) => {
            if ids.is_empty() {
                return Err(ExportError::Invalid("export output selection is empty"));
            }
            let block_frames = foreign.max_block_frames().min(FRAMES_PER_BLOCK);
            if block_frames == 0 || frames == 0 {
                return Err(ExportError::Invalid(
                    "invalid foreign export block or range",
                ));
            }
            control.claim()?;
            let sample_rate = revision.arrangement().sample_rate();
            let rendered_frames = compensated_frames(start, frames, 0)?;
            publish_encoded(
                path,
                sample_rate,
                start,
                frames,
                publication,
                format,
                || {
                    let mut inputs = crate::bounce::RenderInputs {
                        pages,
                        foreign: Some(foreign),
                    };
                    let playback = prepare_runtime_with_inputs(
                        RuntimePrepSpec {
                            revision,
                            resources,
                            start,
                            frames: rendered_frames,
                            control,
                        },
                        foreign_linear_runtime,
                        || {},
                        &mut inputs,
                        block_frames,
                    )?;
                    let plan = playback
                        .output_capture_plan(&ids, block_frames)
                        .map_err(|_| ExportError::Invalid("invalid export output selection"))?;
                    let mut buffers = Vec::new();
                    buffers.try_reserve_exact(ids.len()).map_err(|_| {
                        ExportError::Invalid("could not reserve export capture buffers")
                    })?;
                    for _ in &ids {
                        buffers.push([[0.0; 2]; FRAMES_PER_BLOCK]);
                    }
                    Ok(ForeignCapturedRenderer {
                        playback,
                        inputs,
                        plan,
                        buffers,
                        block_frames,
                        control: control.clone(),
                    })
                },
            )
        }
    }
}

/// Render linear Main through independently owned offline processors and,
/// optionally, verified pages. Both owners finish before publication. Their
/// custody remains with the caller and failures abort the staged export.
pub fn render_linear_main_with_foreign(
    spec: ForeignLinearExportSpec<'_>,
    pages: Option<&mut dyn PreparedExportPages>,
    foreign: &mut dyn crate::ForeignBounceRenderer,
) -> Result<ExportReport, ExportError> {
    if foreign.requires_realtime_fallback() {
        return Err(ExportError::Invalid(
            "offline vst3 plugin requires real-time render fallback",
        ));
    }
    let ForeignLinearExportSpec {
        path,
        revision,
        resources,
        start,
        frames,
        format,
        control,
        publication,
    } = spec;
    let block_frames = foreign.max_block_frames().min(FRAMES_PER_BLOCK);
    if block_frames == 0 || frames == 0 {
        return Err(ExportError::Invalid(
            "invalid foreign export block or range",
        ));
    }
    control.claim()?;
    let sample_rate = revision.arrangement().sample_rate();
    let latency = main_compensation(&revision, &ExportSignal::Main, frames);
    let rendered_frames = compensated_frames(start, frames, latency)?;
    publish_encoded(
        path,
        sample_rate,
        start,
        frames,
        publication,
        format,
        || {
            let mut inputs = crate::bounce::RenderInputs {
                pages,
                foreign: Some(foreign),
            };
            let playback = prepare_runtime_with_inputs(
                RuntimePrepSpec {
                    revision,
                    resources,
                    start,
                    frames: rendered_frames,
                    control,
                },
                foreign_linear_runtime,
                || {},
                &mut inputs,
                block_frames,
            )?;
            let mut renderer = ForeignLinearRenderer {
                playback,
                inputs,
                block_frames,
                control: control.clone(),
            };
            discard_latency(&mut renderer, latency)?;
            Ok(renderer)
        },
    )
}

pub(crate) fn foreign_linear_runtime(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    _frames: u64,
) -> Result<SessionPlayback, hex_engine::SessionPlaybackError> {
    SessionPlayback::new_linear_arrangement_export_with_foreign(revision, resources)
}

struct ForeignCapturedRenderer<'p, 'pages, 'f> {
    playback: Box<SessionPlayback>,
    inputs: crate::bounce::RenderInputs<'p, 'pages, 'f>,
    plan: OutputCapturePlan,
    buffers: Vec<[Frame; FRAMES_PER_BLOCK]>,
    block_frames: usize,
    control: ExportControl,
}

impl BlockRenderer for ForeignCapturedRenderer<'_, '_, '_> {
    fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
        for chunk in frames.chunks_mut(self.block_frames) {
            self.control.check()?;
            let mut slices: Vec<&mut [Frame]> = self
                .buffers
                .iter_mut()
                .map(|buffer| &mut buffer[..chunk.len()])
                .collect();
            let mut capture = OutputCapture::new(&self.plan, &mut slices);
            if let Some(pages) = self.inputs.pages.as_deref_mut() {
                pages.prepare_chunk(&self.playback, chunk.len(), &self.control)?;
                let mut view = crate::pages::PageView(pages);
                let foreign = self
                    .inputs
                    .foreign
                    .as_deref_mut()
                    .ok_or(ExportError::Invalid("offline vst3 renderer unavailable"))?;
                foreign.render_block_with_capture(
                    &mut self.playback,
                    chunk,
                    Some(&mut view),
                    &mut capture,
                    &self.control,
                )?;
                pages.complete_chunk()?;
            } else {
                let foreign = self
                    .inputs
                    .foreign
                    .as_deref_mut()
                    .ok_or(ExportError::Invalid("offline vst3 renderer unavailable"))?;
                foreign.render_block_with_capture(
                    &mut self.playback,
                    chunk,
                    None,
                    &mut capture,
                    &self.control,
                )?;
            }
            chunk.fill([0.0; 2]);
            for index in 0..self.plan.ids().len() {
                let output = capture
                    .output(index)
                    .ok_or(ExportError::Invalid("export capture was not committed"))?;
                for (destination, source) in chunk.iter_mut().zip(output) {
                    destination[0] += source[0];
                    destination[1] += source[1];
                }
            }
            self.control.advance(chunk.len());
        }
        self.control.check()
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        if let Some(pages) = self.inputs.pages.as_deref_mut() {
            pages.finish(&self.control)?;
        }
        if let Some(foreign) = self.inputs.foreign.as_deref_mut() {
            foreign.finish(&self.control)?;
        }
        self.control.begin_publication()
    }
}

struct ForeignLinearRenderer<'p, 'pages, 'f> {
    playback: Box<SessionPlayback>,
    inputs: crate::bounce::RenderInputs<'p, 'pages, 'f>,
    block_frames: usize,
    control: ExportControl,
}

impl BlockRenderer for ForeignLinearRenderer<'_, '_, '_> {
    fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
        for chunk in frames.chunks_mut(self.block_frames) {
            self.control.check()?;
            self.inputs
                .render(&mut self.playback, chunk, &self.control)?;
            self.control.advance(chunk.len());
        }
        self.control.check()
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        if let Some(pages) = self.inputs.pages.as_deref_mut() {
            pages.finish(&self.control)?;
        }
        if let Some(foreign) = self.inputs.foreign.as_deref_mut() {
            foreign.finish(&self.control)?;
        }
        self.control.begin_publication()
    }
}

pub(super) fn render_prepared_using_pages(
    spec: ExportJobSpec<'_>,
    mut pages: Option<&mut dyn PreparedExportPages>,
) -> Result<ExportReport, ExportError> {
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
    if let ExportSignal::Stems(stems) = &signal {
        if !matches!(publication, Publication::CreateNew) {
            return Err(ExportError::Invalid("stem batches require a new directory"));
        }
        return super::stems::render_stems_using_pages(
            super::stems::StemBatchSpec {
                path,
                revision,
                resources,
                start,
                frames,
                stems,
                format,
                control,
            },
            pages,
        );
    }
    control.claim()?;
    let sample_rate = revision.arrangement().sample_rate();
    let latency = main_compensation(&revision, &signal, frames);
    let rendered_frames = compensated_frames(start, frames, latency)?;
    let prepare_renderer = || {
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
                buffers.try_reserve_exact(ids.len()).map_err(|_| {
                    ExportError::Invalid("could not reserve export capture buffers")
                })?;
                for _ in &ids {
                    buffers.push([[0.0; 2]; FRAMES_PER_BLOCK]);
                }
                (Some(plan), buffers)
            }
            ExportSignal::Stems(_) => {
                return Err(ExportError::Invalid("stem batches require batch rendering"));
            }
        };
        let wave = crate::wave_pool::OfflineWaveExecutor::for_playback(&playback, rendered_frames);
        let mut renderer = Box::new(ControlledRenderer {
            playback,
            wave,
            sources: None,
            pages,
            plan,
            buffers,
            control: control.clone(),
        });
        discard_latency(&mut *renderer, latency)?;
        Ok(renderer)
    };
    publish_encoded(
        path,
        sample_rate,
        start,
        frames,
        publication,
        format,
        prepare_renderer,
    )
}

/// Main latency to discard after causal preroll; captures keep causal timing.
pub(super) fn main_compensation(
    revision: &PreparedRevision,
    signal: &ExportSignal,
    frames: u64,
) -> u32 {
    if frames == 0 || !matches!(signal, ExportSignal::Main) {
        0
    } else {
        revision.arrangement().main_latency_frames()
    }
}

/// Frames rendered after preroll: the published span plus discarded latency.
pub(super) fn compensated_frames(
    start: u64,
    frames: u64,
    latency: u32,
) -> Result<u64, ExportError> {
    let rendered = frames
        .checked_add(u64::from(latency))
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    start
        .checked_add(rendered)
        .ok_or(ExportError::Invalid("compensated render range overflows"))?;
    Ok(rendered)
}

/// Explicit private-control source capability. Same publication, cancellation,
/// block renderer and SessionPlayback implementation as ordinary export.
pub fn render_control_sampler_with_policy(
    spec: ExportJobSpec<'_>,
    sources: hex_engine::native_device_resources::ControlSamplerSources,
) -> Result<ExportReport, ExportError> {
    let ExportJobSpec {
        path,
        revision,
        resources: _,
        start,
        frames,
        signal,
        format,
        control,
        publication,
    } = spec;
    if start != 0 || !matches!(signal, ExportSignal::Main) {
        return Err(ExportError::Invalid(
            "sampler supports frame-zero main export only",
        ));
    }
    control.claim()?;
    let latency = main_compensation(&revision, &signal, frames);
    control
        .total
        .store(compensated_frames(0, frames, latency)?, Ordering::Release);
    let sample_rate = revision.arrangement().sample_rate();
    publish_encoded(path, sample_rate, 0, frames, publication, format, || {
        control.check()?;
        let mut playback = SessionPlayback::new_control_sampler_export(revision, &sources)
            .map_err(ExportError::SessionRender)?;
        playback
            .apply(SessionPlaybackCommand::Play)
            .map_err(ExportError::SessionRender)?;
        playback.enable_offline_direct_commit();
        let mut renderer = Box::new(ControlledRenderer {
            playback: Box::new(playback),
            wave: None,
            sources: Some(sources),
            pages: None,
            plan: None,
            buffers: Vec::new(),
            control: control.clone(),
        });
        discard_latency(&mut *renderer, latency)?;
        Ok(renderer)
    })
}
