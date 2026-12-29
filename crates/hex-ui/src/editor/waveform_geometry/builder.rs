//! Waveform geometry layout projection and path building.
use super::*;
mod columns;
pub(in crate::editor) use columns::build_waveform_geometry;

#[derive(Clone, Copy)]
pub(in crate::editor) struct WaveformLayout {
    pub(super) grid: WaveformGrid,
    pub(super) frames: u64,
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) point_count: usize,
}

impl WaveformLayout {
    pub(super) fn new(request: &WaveformGeometryRequest<'_>) -> Option<Self> {
        let width = f32::from(request.bounds.size.width);
        let height = f32::from(request.bounds.size.height);
        let grid = request.grid.unwrap_or(WaveformGrid {
            start: request.visible_start,
            end: request.visible_end,
            left: f32::from(request.bounds.origin.x),
            width,
            columns: request.columns,
            binned: false,
        });
        let frames = grid.end.checked_sub(grid.start)?;
        if frames == 0
            || grid.columns == 0
            || grid.columns > MAX_WAVEFORM_COLUMNS
            || !grid.left.is_finite()
            || !grid.width.is_finite()
            || grid.width <= 0.0
            || !height.is_finite()
            || height <= 0.0
        {
            return None;
        }
        // Keep a neighbor on each side for the clip's overflow mask to crop.
        let first = ((u128::from(request.visible_start.saturating_sub(grid.start))
            * grid.columns as u128)
            / u128::from(frames))
        .min(grid.columns as u128) as usize;
        let last = (u128::from(request.visible_end.saturating_sub(grid.start))
            * grid.columns as u128)
            .div_ceil(u128::from(frames))
            .min(grid.columns as u128) as usize;
        let first = first.saturating_sub(1);
        let last = last.saturating_add(1).min(grid.columns);
        let span = last.saturating_sub(first);
        // Binned mode uses 1 center vertex per bin (2 edge vertices only when a
        // tiny span has 1 bin so the filled band still has non-zero width).
        let point_count = if grid.binned && span == 1 { 2 } else { span };
        if point_count > MAX_WAVEFORM_ENVELOPE_POINTS {
            return None;
        }
        Some(Self {
            grid,
            frames,
            first,
            last,
            point_count,
        })
    }

    pub(super) fn all_columns_exact(self) -> bool {
        self.frames.div_ceil(self.grid.columns as u64) <= self.frame_detail_budget() as u64
    }

    pub(super) fn frame_detail_budget(self) -> usize {
        // Exact sample-by-sample fade/placement belongs to a close view.
        // This matches the ordinary waveform's small exact-read window.
        self.detail_budget().min(64)
    }

    pub(super) fn detail_budget(self) -> usize {
        (4_194_304 / self.grid.columns).min(4_096)
    }

    pub(super) fn exceeds_summary_resolution(self, waveform: &CachedWaveform) -> bool {
        let frames_per_col = self.frames as f64 / self.grid.columns.max(1) as f64;
        let summary_frames_per_bin =
            waveform.source_frames() as f64 / waveform.bins().len().max(1) as f64;
        frames_per_col < summary_frames_per_bin * 1.5 || frames_per_col <= 1.0
    }

    /// Exact bins survive a viewport's padded grid moving by one or more steps.
    /// The nonintegral fallback keeps its window-specific geometry key.
    pub(super) fn coarse_placement(self, bounds: Bounds<Pixels>) -> Option<CoarsePlacement> {
        let frames_per_bin = self.frames / self.grid.columns as u64;
        if frames_per_bin == 0
            || !self.frames.is_multiple_of(self.grid.columns as u64)
            || self.first >= self.last
        {
            return None;
        }
        let first_frame = self
            .grid
            .start
            .checked_add(frames_per_bin.checked_mul(self.first as u64)?)?;
        let pitch = self.grid.width / self.grid.columns as f32;
        let left = self.grid.left + self.first as f32 * self.grid.width / self.grid.columns as f32;
        let bins = self.last - self.first;
        if pitch <= 0.0
            || !pitch.is_finite()
            || !left.is_finite()
            || !(left + bins as f32 * pitch).is_finite()
            || !f32::from(bounds.origin.y).is_finite()
            || !f32::from(bounds.bottom()).is_finite()
        {
            return None;
        }
        Some(CoarsePlacement {
            key: WaveformPlacementKey::Coarse {
                first_frame,
                frames_per_bin,
                bins,
                pixel_pitch: pitch.to_bits(),
                detail_budget: self.detail_budget(),
            },
            pitch,
            offset: point(px(left), bounds.origin.y),
        })
    }
}

pub(in crate::editor) struct CoarsePlacement {
    pub(super) key: WaveformPlacementKey,
    pub(super) pitch: f32,
    pub(super) offset: Point<Pixels>,
}

#[cfg(test)]
pub(in crate::editor) fn prepare_waveform_geometry(
    waveform: &CachedWaveform,
    mapping: &WaveformMapping,
    visible_start: u64,
    visible_end: u64,
    bounds: Bounds<Pixels>,
    columns: usize,
    grid: Option<WaveformGrid>,
) -> Option<WaveformGeometry> {
    prepare_waveform_geometry_with_scale(
        waveform,
        &WaveformGeometryRequest {
            mapping,
            amplitude_scale: WaveformAmplitudeScale::default(),
            vertical_zoom: WaveformVerticalZoom::UNITY,
            visible_start,
            visible_end,
            bounds,
            scale: 1.0,
            columns,
            grid,
        },
    )
}

pub(in crate::editor) fn prepare_waveform_geometry_with_scale(
    waveform: &CachedWaveform,
    request: &WaveformGeometryRequest<'_>,
) -> Option<WaveformGeometry> {
    let overrange = if request.mapping.can_prove_overrange() {
        WaveformOverrange::Unavailable
    } else {
        WaveformOverrange::NotApplicable
    };
    build_waveform_geometry(
        waveform,
        request,
        WaveformLayout::new(request)?,
        None,
        overrange,
    )
}

const WAVEFORM_AMPLITUDE_RATIO: f32 = 0.47;

struct SampleTraceStyle {
    single_lane: bool,
    lane_count: usize,
    gain: f32,
    clip_fade: Option<(u64, u64, hex_project::ClipFade)>,
}

/// Try rendering deep close-zoom views (`>= 1.5` physical pixels per sample) as
/// a continuous per-sample polyline using exact retained PCM, avoiding blocky
/// sample-repeat stairsteps across multiple pixels.
fn try_build_sample_trace_geometry(
    waveform: &CachedWaveform,
    request: &WaveformGeometryRequest<'_>,
    layout: WaveformLayout,
    columns: &[[CachedPeak; 2]],
    overrange: &WaveformOverrange,
    overrange_input: &WaveformOverrange,
    style: SampleTraceStyle,
) -> Option<WaveformGeometry> {
    let SampleTraceStyle {
        single_lane,
        lane_count,
        gain,
        clip_fade,
    } = style;
    let WaveformLayout { grid, frames, .. } = layout;
    if grid.binned {
        return None;
    }
    if single_lane && !waveform.has_identical_channels() {
        return None;
    }
    let scale = request.scale.max(1.0);
    let pixels_per_sample = (grid.width * scale) / frames as f32;
    if !pixels_per_sample.is_finite() || pixels_per_sample < 1.5 || (grid.columns as u64) <= frames
    {
        return None;
    }
    let sample_start = request.visible_start.saturating_sub(1).max(grid.start);
    let sample_end = request.visible_end.saturating_add(1).min(grid.end);
    let sample_count = usize::try_from(sample_end.checked_sub(sample_start)?).ok()?;
    if !(2..=MAX_WAVEFORM_ENVELOPE_POINTS).contains(&sample_count) {
        return None;
    }
    // Collect exact per-frame stereo samples for supported direct mappings.
    let mut frames_pcm: Vec<(u64, [f32; 2])> = Vec::with_capacity(sample_count);
    let mut effective_gain = gain;
    let mut effective_fade = clip_fade;
    match request.mapping {
        WaveformMapping::Loop(_) | WaveformMapping::GainedSource { detail: true, .. }
            if matches!(request.mapping, WaveformMapping::Loop(_))
                || waveform.bins().len() == waveform.source_frames() =>
        {
            // The projected columns already include the shifted read, wraps,
            // gain and silence. At this zoom several columns share one frame.
            // Only join exact single values. A peak range still needs its envelope.
            effective_gain = 1.;
            for (index, pair) in columns.iter().enumerate() {
                let t = grid.start.saturating_add(fraction_u64(
                    frames,
                    layout.first + index,
                    grid.columns,
                ));
                if t < sample_start
                    || t >= sample_end
                    || frames_pcm
                        .last()
                        .is_some_and(|(previous, _)| *previous == t)
                {
                    continue;
                }
                if pair.iter().any(|peak| peak.min != peak.max) {
                    return None;
                }
                frames_pcm.push((t, pair.map(|peak| peak.min)));
            }
        }
        WaveformMapping::Source { timeline_origin }
        | WaveformMapping::GainedSource {
            timeline_origin, ..
        } => {
            let src_start = usize::try_from(sample_start.checked_sub(*timeline_origin)?).ok()?;
            let src_end = usize::try_from(sample_end.checked_sub(*timeline_origin)?).ok()?;
            let slice = waveform.bounded_samples(src_start..src_end, sample_count)?;
            for (i, &sample) in slice.iter().enumerate() {
                frames_pcm.push((sample_start + i as u64, sample));
            }
        }
        WaveformMapping::Prepared {
            timeline_origin,
            root_offset,
            ..
        } => {
            let translation = i128::from(*root_offset) - i128::from(*timeline_origin);
            let available = waveform.source_frames() as i128;
            let raw_start = i128::from(sample_start) + translation;
            let raw_end = i128::from(sample_end) + translation;
            let clamped_start = raw_start.clamp(0, available) as usize;
            let clamped_end = raw_end.clamp(0, available) as usize;
            let slice = if clamped_start < clamped_end {
                waveform.bounded_samples(clamped_start..clamped_end, sample_count)?
            } else {
                return None;
            };
            for offset in 0..sample_count {
                let t = sample_start + offset as u64;
                let idx = i128::from(t) + translation;
                let sample = if idx >= clamped_start as i128 && idx < clamped_end as i128 {
                    slice[(idx as usize) - clamped_start]
                } else {
                    [0.0, 0.0]
                };
                frames_pcm.push((t, sample));
            }
        }
        WaveformMapping::PreparedExact(exact) => {
            let clip_range = exact.clip_range();
            let translation = i128::from(exact.root_offset) - i128::from(exact.timeline_origin);
            let available = waveform.source_frames() as i128;
            let active_start = sample_start.max(clip_range.start);
            let active_end = sample_end.min(clip_range.end);
            let clamped_start =
                (i128::from(active_start) + translation).clamp(0, available) as usize;
            let clamped_end = (i128::from(active_end) + translation).clamp(0, available) as usize;
            let slice = if active_start < active_end && clamped_start < clamped_end {
                waveform.bounded_samples(clamped_start..clamped_end, sample_count)?
            } else {
                return None;
            };
            effective_gain = exact.gain().linear();
            effective_fade = None;
            for offset in 0..sample_count {
                let t = sample_start + offset as u64;
                let sample = if t >= active_start && t < active_end {
                    let idx = i128::from(t) + translation;
                    if idx >= clamped_start as i128 && idx < clamped_end as i128 {
                        slice[(idx as usize) - clamped_start]
                    } else {
                        [0.0, 0.0]
                    }
                } else {
                    [0.0, 0.0]
                };
                frames_pcm.push((t, sample));
            }
        }
        WaveformMapping::PreparedFade(fade) => {
            let clip_range = fade.clip_range();
            let translation = i128::from(fade.root_offset) - i128::from(fade.timeline_origin);
            let available = waveform.source_frames() as i128;
            let active_start = sample_start.max(clip_range.start);
            let active_end = sample_end.min(clip_range.end);
            let clamped_start =
                (i128::from(active_start) + translation).clamp(0, available) as usize;
            let clamped_end = (i128::from(active_end) + translation).clamp(0, available) as usize;
            let slice = if active_start < active_end && clamped_start < clamped_end {
                waveform.bounded_samples(clamped_start..clamped_end, sample_count)?
            } else {
                return None;
            };
            effective_gain = fade.gain().linear();
            effective_fade = (!fade.fade().is_neutral()).then_some((
                clip_range.start,
                clip_range.end,
                fade.fade(),
            ));
            for offset in 0..sample_count {
                let t = sample_start + offset as u64;
                let sample = if t >= active_start && t < active_end {
                    let idx = i128::from(t) + translation;
                    if idx >= clamped_start as i128 && idx < clamped_end as i128 {
                        slice[(idx as usize) - clamped_start]
                    } else {
                        [0.0, 0.0]
                    }
                } else {
                    [0.0, 0.0]
                };
                frames_pcm.push((t, sample));
            }
        }
        WaveformMapping::Clip {
            clip,
            timeline_origin,
            ..
        } => {
            if clip.audio_edit().is_some() {
                return None;
            }
            let runs = super::super::waveform_source::timeline_source_runs_at(
                clip,
                *timeline_origin,
                sample_start..sample_end,
                waveform.source_frames(),
                sample_count,
            )?;
            let mut cursor = sample_start;
            let mut has_any_pcm = false;
            for (timeline_run, source_run) in runs {
                while cursor < timeline_run.start {
                    frames_pcm.push((cursor, [0.0, 0.0]));
                    cursor += 1;
                }
                let slice = waveform.bounded_samples(source_run, sample_count)?;
                has_any_pcm = true;
                for (i, &sample) in slice.iter().enumerate() {
                    frames_pcm.push((timeline_run.start + i as u64, sample));
                }
                cursor = timeline_run.end;
            }
            if !has_any_pcm {
                return None;
            }
            while cursor < sample_end {
                frames_pcm.push((cursor, [0.0, 0.0]));
                cursor += 1;
            }
        }
        WaveformMapping::ClipDetail {
            clip,
            timeline_origin,
            window_start,
            total_source_frames,
            ..
        } => {
            if clip.audio_edit().is_some() {
                return None;
            }
            let window_start = usize::try_from(*window_start).ok()?;
            let runs = super::super::waveform_source::timeline_source_runs_at(
                clip,
                *timeline_origin,
                sample_start..sample_end,
                *total_source_frames,
                sample_count,
            )?;
            let mut cursor = sample_start;
            let mut has_any_pcm = false;
            for (timeline_run, source_run) in runs {
                while cursor < timeline_run.start {
                    frames_pcm.push((cursor, [0.0, 0.0]));
                    cursor += 1;
                }
                let local_start = source_run.start.checked_sub(window_start)?;
                let local_end = source_run.end.checked_sub(window_start)?;
                let slice = waveform.bounded_samples(local_start..local_end, sample_count)?;
                has_any_pcm = true;
                for (i, &sample) in slice.iter().enumerate() {
                    frames_pcm.push((timeline_run.start + i as u64, sample));
                }
                cursor = timeline_run.end;
            }
            if !has_any_pcm {
                return None;
            }
            while cursor < sample_end {
                frames_pcm.push((cursor, [0.0, 0.0]));
                cursor += 1;
            }
        }
        WaveformMapping::Frame {
            projection, clock, ..
        } => {
            if !projection.has_exact_pcm() {
                return None;
            }
            let window_start = projection.source_window_start();
            let frame_query = projection.query()?;
            let frame = clock.resolve(&frame_query)?;
            effective_gain = 1.0;
            effective_fade = None;
            for offset in 0..sample_count {
                let t = sample_start + offset as u64;
                let sample = match frame.sample(t).ok()? {
                    Some(sample) => {
                        let source =
                            usize::try_from(sample.source_frame().checked_sub(window_start)?)
                                .ok()?;
                        let pcm = waveform.bounded_samples(source..source.checked_add(1)?, 1)?;
                        sample.apply_to(*pcm.first()?)
                    }
                    None => [0.0, 0.0],
                };
                frames_pcm.push((t, sample));
            }
        }
        _ => return None,
    }
    if frames_pcm.len() < 2 {
        return None;
    }

    let bounds = request.bounds;
    let height = f32::from(bounds.size.height);
    let y = bounds.origin.y;
    let guide_left = bounds.origin.x;
    let guide_right = bounds.origin.x + bounds.size.width;
    let step_px = grid.width / frames as f32;
    let half_step = step_px * 0.5;
    let show_overrange =
        request.mapping.can_prove_overrange() && matches!(overrange, WaveformOverrange::Ready(_));

    let mut channels = Vec::with_capacity(lane_count);
    #[cfg(test)]
    let mut outlines = std::array::from_fn(|_| WaveformChannelGeometry {
        outline: Vec::new(),
    });
    for lane in 0..lane_count {
        let band_height = if single_lane { height } else { height * 0.5 };
        let band_top = band_height * lane as f32;
        let center = band_top + band_height * 0.5;
        let amplitude = (band_height * WAVEFORM_AMPLITUDE_RATIO).max(0.5);
        let mut points = Vec::with_capacity(frames_pcm.len());
        let mut overrange_spans = Vec::new();
        let (over_top, over_bottom) = peak_vertical_bounds(
            CachedPeak {
                min: -1.0,
                max: 1.0,
            },
            center,
            amplitude,
            request.amplitude_scale,
        );
        for &(t, raw_sample) in &frames_pcm {
            let fade_gain = match effective_fade {
                Some((clip_start, clip_end, fade)) => {
                    if t >= clip_start && t < clip_end {
                        fade.gain_at(t - clip_start)
                    } else {
                        0.0
                    }
                }
                None => 1.0,
            };
            let v = raw_sample[lane] * effective_gain * fade_gain;
            let (top, _) = peak_vertical_bounds_with_zoom(
                CachedPeak { min: v, max: v },
                center,
                amplitude,
                request.amplitude_scale,
                request.vertical_zoom,
            );
            let x = (f64::from(grid.left)
                + ((t - grid.start) as f64 + 0.5) / frames as f64 * f64::from(grid.width))
                as f32;
            points.push(point(px(x), y + px(top)));
            if show_overrange {
                if v > 1.0 {
                    overrange_spans.push([
                        point(px(x - half_step), y + px(over_top)),
                        point(px(x + half_step), y + px(over_top)),
                    ]);
                }
                if v < -1.0 {
                    overrange_spans.push([
                        point(px(x - half_step), y + px(over_bottom)),
                        point(px(x + half_step), y + px(over_bottom)),
                    ]);
                }
            }
        }
        let guide_y = y + px(center);
        let display = WaveformChannel::new(
            WaveformEnvelope {
                upper: &points,
                lower: &points,
                mode: WaveformEnvelopeMode::Trace,
                trace_width: px(1.0),
                centerline: (guide_right > guide_left).then_some(WaveformStroke {
                    points: [point(guide_left, guide_y), point(guide_right, guide_y)],
                    width: px(1.0),
                }),
            },
            std::iter::empty(),
        )?;
        let display = if !overrange_spans.is_empty() {
            display.with_overrange_markers(overrange_spans, px(1.0))?
        } else {
            display
        };
        channels.push(display);
        #[cfg(test)]
        {
            outlines[lane] = WaveformChannelGeometry {
                outline: points
                    .iter()
                    .copied()
                    .chain(points.iter().copied())
                    .collect(),
            };
        }
    }
    let display = if single_lane {
        hex_widgets::WaveformGeometry::mono(channels.into_iter().next()?)
    } else {
        hex_widgets::WaveformGeometry::stereo(channels.try_into().ok()?)
    };
    Some(WaveformGeometry {
        display,
        #[cfg(test)]
        overrange: overrange.clone(),
        overrange_input: overrange_input.clone(),
        #[cfg(test)]
        channels: outlines,
        columns: frames_pcm.len(),
    })
}
