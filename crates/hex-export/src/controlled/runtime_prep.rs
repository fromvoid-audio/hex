//! Offline `SessionPlayback` runtime preparation, preroll, and controlled block rendering.
use super::*;

pub(crate) fn prepare_runtime(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    control: &ExportControl,
) -> Result<Box<SessionPlayback>, ExportError> {
    prepare_runtime_observed(revision, resources, start, frames, control, || {})
}

pub(crate) struct RuntimePrepSpec<'a> {
    pub(crate) revision: Arc<PreparedRevision>,
    pub(crate) resources: Option<&'a PreparedDeviceResources>,
    pub(crate) start: u64,
    pub(crate) frames: u64,
    pub(crate) control: &'a ExportControl,
}

pub(crate) fn prepare_runtime_with_foreign<'provider>(
    spec: RuntimePrepSpec<'_>,
    pages: Option<&mut (dyn PreparedExportPages + 'provider)>,
    foreign: &mut dyn crate::ForeignBounceRenderer,
    block_frames: usize,
) -> Result<Box<SessionPlayback>, ExportError> {
    let mut inputs = crate::bounce::RenderInputs {
        pages,
        foreign: Some(foreign),
    };
    prepare_runtime_with_inputs(
        spec,
        foreign_linear_runtime,
        || {},
        &mut inputs,
        block_frames,
    )
}

pub(crate) fn prepare_runtime_with_pages<'provider>(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    control: &ExportControl,
    pages: Option<&mut (dyn PreparedExportPages + 'provider)>,
) -> Result<Box<SessionPlayback>, ExportError> {
    let constructor: RuntimeConstructor = if resources.is_some() {
        resource_linear_runtime
    } else {
        legacy_linear_runtime
    };
    prepare_runtime_using_pages(
        RuntimePrepSpec {
            revision,
            resources,
            start,
            frames,
            control,
        },
        constructor,
        || {},
        pages,
    )
}

pub(super) fn prepare_runtime_observed(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    control: &ExportControl,
    after_block: impl FnMut(),
) -> Result<Box<SessionPlayback>, ExportError> {
    let constructor: RuntimeConstructor = if resources.is_some() {
        resource_linear_runtime
    } else {
        legacy_linear_runtime
    };
    prepare_runtime_using(
        RuntimePrepSpec {
            revision,
            resources,
            start,
            frames,
            control,
        },
        constructor,
        after_block,
    )
}

pub(crate) fn prepare_bounce_runtime<'provider>(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    control: &ExportControl,
    pages: Option<&mut (dyn PreparedExportPages + 'provider)>,
) -> Result<Box<SessionPlayback>, ExportError> {
    prepare_bounce_runtime_with_inputs(
        revision,
        resources,
        start,
        frames,
        control,
        &mut crate::bounce::RenderInputs {
            pages,
            foreign: None,
        },
        FRAMES_PER_BLOCK,
    )
}

pub(crate) fn prepare_bounce_runtime_with_inputs(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    start: u64,
    frames: u64,
    control: &ExportControl,
    inputs: &mut crate::bounce::RenderInputs<'_, '_, '_>,
    block_frames: usize,
) -> Result<Box<SessionPlayback>, ExportError> {
    let constructor: RuntimeConstructor = if inputs.foreign.is_some() {
        SessionPlayback::new_finite_arrangement_bounce_with_foreign
    } else {
        SessionPlayback::new_finite_arrangement_bounce
    };
    prepare_runtime_with_inputs(
        RuntimePrepSpec {
            revision,
            resources,
            start,
            frames,
            control,
        },
        constructor,
        || {},
        inputs,
        block_frames,
    )
}

type RuntimeConstructor = fn(
    Arc<PreparedRevision>,
    Option<&PreparedDeviceResources>,
    u64,
) -> Result<SessionPlayback, hex_engine::SessionPlaybackError>;

fn prepare_runtime_using(
    spec: RuntimePrepSpec<'_>,
    constructor: RuntimeConstructor,
    after_block: impl FnMut(),
) -> Result<Box<SessionPlayback>, ExportError> {
    prepare_runtime_using_pages(spec, constructor, after_block, None)
}

fn prepare_runtime_using_pages<'provider>(
    spec: RuntimePrepSpec<'_>,
    constructor: RuntimeConstructor,
    after_block: impl FnMut(),
    pages: Option<&mut (dyn PreparedExportPages + 'provider)>,
) -> Result<Box<SessionPlayback>, ExportError> {
    prepare_runtime_with_inputs(
        spec,
        constructor,
        after_block,
        &mut crate::bounce::RenderInputs {
            pages,
            foreign: None,
        },
        FRAMES_PER_BLOCK,
    )
}

pub(super) fn prepare_runtime_with_inputs(
    spec: RuntimePrepSpec<'_>,
    constructor: RuntimeConstructor,
    mut after_block: impl FnMut(),
    inputs: &mut crate::bounce::RenderInputs<'_, '_, '_>,
    block_frames: usize,
) -> Result<Box<SessionPlayback>, ExportError> {
    let RuntimePrepSpec {
        revision,
        resources,
        start,
        frames,
        control,
    } = spec;
    control.check()?;
    let latency = u64::from(revision.arrangement().main_latency_frames());
    let replay = start != 0
        && (latency != 0
            || if inputs.foreign.is_some() {
                revision.arrangement_bounce_requires_preroll()
            } else {
                revision.arrangement_export_requires_preroll()
            });
    // Skip dead leading silence before the earliest compiled clip or MIDI
    // event so late-timeline single-clip/track bounces do not render minutes of
    // silence or fail on the preroll ceiling. When automated, modulated, or
    // foreign devices are present, start a short settling window before the
    // earliest content onset so parameter smoothers reach their authored values
    // before audio arrives instead of slewing across the opening transient.
    // Latency-compensated graphs also need at least `main_latency_frames` of
    // silent lead-in so transport stamp rings fill before content arrives and
    // nested group faders do not drop opening linear-phase FIR pre-ringing.
    // Legacy control-sampler exports refuse nonzero Seek and continue replaying
    // from frame 0.
    let sample_rate = revision.arrangement().sample_rate();
    let settling_frames =
        if inputs.foreign.is_some() || revision.arrangement_requires_settling_preroll() {
            // 100 ms settles all built-in parameter ramps (Delay 10 ms,
            // Compressor 5 ms, Filter/AutoPan/Reverb/Chorus/Shifter) and
            // typical VST3 internal smoothers without bloating bounce time.
            u64::from(sample_rate) / 10
        } else {
            0
        };
    let preroll_lead = settling_frames.max(latency);
    let preroll_origin = if replay && !revision.requires_control_sampler_sources() {
        revision
            .arrangement_earliest_content_frame()
            .map_or(0, |earliest| {
                earliest.min(start).saturating_sub(preroll_lead)
            })
    } else {
        0
    };
    let preroll_frames = if replay {
        start.saturating_sub(preroll_origin)
    } else {
        0
    };
    let max_preroll = crate::max_export_preroll_frames(revision.arrangement().sample_rate());
    if preroll_frames > max_preroll {
        return Err(ExportError::Invalid(
            "export preroll exceeds its frame budget",
        ));
    }
    control.total.store(
        preroll_frames
            .checked_add(frames)
            .ok_or(ExportError::Invalid("frame range overflows"))?,
        Ordering::Release,
    );
    // Construct exactly once with the selected policy; source scope validation
    // stays in the engine, and factories mint leases only on this control thread.
    let mut playback =
        Box::new(constructor(revision, resources, frames).map_err(ExportError::SessionRender)?);
    if let Some(foreign) = inputs.foreign.as_deref_mut() {
        foreign.configure_playback(&mut playback)?;
    }
    let seek_to = if replay { preroll_origin } else { start };
    if seek_to != 0 {
        playback
            .apply(SessionPlaybackCommand::Seek(seek_to))
            .map_err(ExportError::SessionRender)?;
    }
    playback
        .apply(SessionPlaybackCommand::Play)
        .map_err(ExportError::SessionRender)?;
    playback.enable_offline_direct_commit();
    let mut remaining = preroll_frames;
    let mut block = [[0.0; 2]; FRAMES_PER_BLOCK];
    while remaining > 0 {
        control.check()?;
        let count = remaining.min(block_frames as u64) as usize;
        inputs.render(&mut playback, &mut block[..count], control)?;
        remaining -= count as u64;
        control.advance(count);
        after_block();
    }
    control.check()?;
    Ok(playback)
}

fn legacy_linear_runtime(
    revision: Arc<PreparedRevision>,
    _resources: Option<&PreparedDeviceResources>,
    _frames: u64,
) -> Result<SessionPlayback, hex_engine::SessionPlaybackError> {
    SessionPlayback::new_linear_arrangement_export(revision)
}
fn resource_linear_runtime(
    revision: Arc<PreparedRevision>,
    resources: Option<&PreparedDeviceResources>,
    _frames: u64,
) -> Result<SessionPlayback, hex_engine::SessionPlaybackError> {
    let resources = resources.ok_or(
        hex_engine::SessionPlaybackError::MutableInstrumentDiagnostic(
            "export device resources unavailable",
        ),
    )?;
    SessionPlayback::new_linear_arrangement_export_with_device_resources(revision, resources)
}

/// Only the committed prefix of a block is exposed by OutputCapture, so
/// short and full renders can share the same borrowed views for the whole job.
pub(super) fn capture_views<'pcm>(
    storage: &'pcm mut Vec<[Frame; FRAMES_PER_BLOCK]>,
    plan: &OutputCapturePlan,
) -> Result<Vec<&'pcm mut [Frame]>, ExportError> {
    let len = plan.ids().len();
    let reserve_error = |_| ExportError::Invalid("could not reserve export capture buffers");
    storage.try_reserve_exact(len).map_err(reserve_error)?;
    let mut views = Vec::new();
    views.try_reserve_exact(len).map_err(reserve_error)?;
    storage.resize(len, [[0.0; 2]; FRAMES_PER_BLOCK]);
    for buffer in storage {
        views.push(&mut buffer[..plan.frame_capacity()]);
    }
    Ok(views)
}

pub(super) struct ControlledRenderer<'a, 'pcm> {
    pub(super) playback: Box<SessionPlayback>,
    pub(super) wave: Option<crate::wave_pool::OfflineWaveExecutor>,
    pub(super) sources: Option<hex_engine::native_device_resources::ControlSamplerSources>,
    pub(super) pages: Option<&'a mut dyn PreparedExportPages>,
    pub(super) plan: Option<OutputCapturePlan>,
    pub(super) buffers: Vec<&'pcm mut [Frame]>,
    pub(super) control: ExportControl,
}

impl BlockRenderer for ControlledRenderer<'_, '_> {
    fn render_block(&mut self, frames: &mut [Frame]) -> Result<(), ExportError> {
        let needs_single_block_chunks =
            self.plan.is_some() || self.pages.is_some() || self.sources.is_some();
        if needs_single_block_chunks && frames.len() > FRAMES_PER_BLOCK {
            for sub in frames.chunks_mut(FRAMES_PER_BLOCK) {
                self.render_block(sub)?;
            }
            return Ok(());
        }
        self.control.check()?;
        if let Some(pages) = self.pages.as_deref_mut() {
            pages.prepare_chunk(&self.playback, frames.len(), &self.control)?;
        }
        let wave = self
            .wave
            .as_mut()
            .map(|pool| pool as &mut dyn hex_engine::WaveExecutor);
        if let Some(plan) = &self.plan {
            let mut capture = OutputCapture::new(plan, &mut self.buffers);
            if let Some(pages) = self.pages.as_deref_mut() {
                self.playback
                    .render_with_pages_capture_and_wave(
                        frames,
                        &mut crate::pages::PageView(pages),
                        &mut capture,
                        wave,
                    )
                    .map_err(ExportError::SessionRender)?;
            } else {
                self.playback
                    .render_with_capture_and_wave(frames, &mut capture, wave)
                    .map_err(ExportError::SessionRender)?;
            }
            mix_outputs(frames, (0..plan.ids().len()).map(|i| capture.output(i)))?;
        } else if let Some(sources) = self.sources.as_ref() {
            self.playback
                .render_control_sampler_export(frames, sources)
                .map_err(ExportError::SessionRender)?;
        } else if let Some(pages) = self.pages.as_deref_mut() {
            self.playback
                .render_with_pages_and_signal_observers_and_wave(
                    frames,
                    &mut crate::pages::PageView(pages),
                    None,
                    None,
                    wave,
                )
                .map_err(ExportError::SessionRender)?;
        } else if let Some(wave) = wave {
            self.playback
                .render_with_wave_executor(frames, wave)
                .map_err(ExportError::SessionRender)?;
        } else {
            self.playback
                .render(frames)
                .map_err(ExportError::SessionRender)?;
        }
        if let Some(pages) = self.pages.as_deref_mut() {
            pages.complete_chunk()?;
        }
        self.control.advance(frames.len());
        self.control.check()
    }

    fn before_publication(&mut self) -> Result<(), ExportError> {
        if let Some(pages) = self.pages.as_deref_mut() {
            pages.finish(&self.control)?;
        }
        self.control.begin_publication()
    }
}
