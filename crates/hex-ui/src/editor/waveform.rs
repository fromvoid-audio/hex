use crate::theme;
use gpui::{Context, Div, Window, canvas, div, prelude::*, px};
use hex_project::Clip;
use hex_session::CachedWaveform;
use hex_widgets::{WaveformColors, WaveformEmphasis};
use std::{ops::Range, rc::Rc, sync::Arc};

use super::waveform_geometry::{
    WaveformGeometryRequest, WaveformMapping, WaveformViewCache, cached_waveform_geometry,
    cached_waveform_geometry_transient, prepare_waveform_geometry_with_scale,
};

pub(super) use super::waveform_columns::waveform_column_count;
pub(super) use super::waveform_geometry::WaveformGrid;
pub(super) use super::waveform_source::{
    SourceRanges, aggregate_peaks, aggregate_ranges, aggregate_ranges_with_detail,
    push_source_range, timeline_source_ranges_at,
};

mod canvas;
mod paint_geometry;
pub(super) use canvas::{
    ClipTooltip, TimelineWaveformPaint, WaveformCanvasSpec, button, paint_timeline_waveform_cached,
    toggle_button_with_style, waveform_canvas, waveform_canvas_with_transient,
};
pub(super) use paint_geometry::{
    WaveformAmplitudeScale, WaveformVerticalZoom, fade_domain_positions, fade_envelope_samples,
    fraction_u64, peak_vertical_bounds, peak_vertical_bounds_with_zoom,
    projected_fade_envelope_samples,
};

pub(super) fn paint_capture(
    wave: &hex_audio::sample_recording::TakeWaveform,
    view: Range<u64>,
    bounds: gpui::Bounds<gpui::Pixels>,
    window: &mut gpui::Window,
    active_theme: theme::ActiveTheme,
) {
    use gpui::{Bounds, fill, point, rgb, size};
    let columns = f32::from(bounds.size.width).ceil() as u64;
    let color = rgb(active_theme.color(theme::PaletteRole::Text));
    let center = bounds.center().y;
    let half = bounds.size.height * 0.45;
    for x in 0..columns {
        let start = view.start + x * (view.end - view.start) / columns;
        let end = view.start + ((x + 1) * (view.end - view.start)).div_ceil(columns);
        let Some([low, high]) = wave.extrema(start..end) else {
            break;
        };
        let top = center - half * high.clamp(-1.0, 1.0);
        let bottom = center - half * low.clamp(-1.0, 1.0);
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(x as f32), top),
                size(px(1.0), (bottom - top).max(px(1.0))),
            ),
            color,
        ));
    }
}

/// Same-revision accepted peaks and the original/prospective metadata view.
/// Trim retains its processing root or proves a silent frame prefix before
/// borrowing unchanged output. No decoding or DSP belongs here.
#[derive(Clone, Copy)]
pub(super) struct WaveformPreview<'a> {
    pub(super) original: &'a Clip,
    pub(super) preview: &'a Clip,
    pub(super) tempo: &'a hex_project::TempoMap,
    pub(super) asset: Option<&'a Arc<CachedWaveform>>,
    pub(super) prepared: Option<&'a hex_session::service::AudioClipWaveform>,
    pub(super) ink: u32,
}

/// Keep inactive clip peaks readable but subordinate to active material.
pub(super) fn clip_waveform_activity(body: Div, active: bool) -> Div {
    body.opacity(theme::clip_detail_opacity(active))
}

pub(super) fn preview_waveform_view_cached(
    project: &hex_project::Project,
    request: WaveformPreview<'_>,
    visible_start: u64,
    visible_end: u64,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
) -> Option<Div> {
    preview_waveform_view_cached_inner(project, request, visible_start, visible_end, cache, grid)
        .map(|body| clip_waveform_activity(body, request.preview.active()))
}

/// Place a canvas drawn for `part` inside a body that spans `visible`.
pub(super) fn waveform_part(visible: &Range<u64>, part: &Range<u64>, canvas: Div) -> Div {
    let width = (visible.end - visible.start) as f32;
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .left(gpui::relative((part.start - visible.start) as f32 / width))
        .right(gpui::relative((visible.end - part.end) as f32 / width))
        .overflow_hidden()
        .child(canvas)
}

/// A canonical silent prefix translates the accepted frame output unchanged.
/// Prove the exact model operation before borrowing peaks; a different root
/// cannot use this path. Work is bounded by one clip's event/point limits.
fn prefix_waveform_view(
    request: WaveformPreview<'_>,
    visible_start: u64,
    visible_end: u64,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
) -> Option<Div> {
    let WaveformPreview {
        original,
        preview,
        tempo,
        asset,
        prepared,
        ink,
    } = request;
    let source_end = original
        .source_offset()
        .checked_add(original.source_length())?;
    let asset_frames = asset.map_or(source_end, |wave| wave.source_frames() as u64);
    let origin = if let Some(old) = original.audio_edit() {
        if !matches!(old.domain.clock, hex_project::AudioDomainClock::Frames(_)) {
            return None;
        }
        let projection = hex_project::AudioViewProjection::new(original, tempo).ok()?;
        u64::try_from(projection.root_origin()).ok()?
    } else {
        original.start().checked_sub(original.source_offset())?
    };
    if preview.start() >= origin {
        return None;
    }
    let expected = original
        .preview_edge_trim_with_tempo(
            hex_project::TrimEdge::Left,
            preview.start(),
            asset_frames,
            tempo,
        )
        .ok()?;
    // Plain cached peaks are raw source samples, with fades painted separately.
    // Their existing lower-handle operation can borrow the same raw mapping.
    if &expected != preview
        && (original.audio_edit().is_some()
            || original
                .preview_fade_edge_trim(
                    hex_project::TrimEdge::Left,
                    preview.start(),
                    asset_frames,
                    tempo,
                )
                .ok()
                .as_ref()
                != Some(preview))
    {
        return None;
    }
    let rewound = original
        .preview_edge_trim_with_tempo(hex_project::TrimEdge::Left, origin, asset_frames, tempo)
        .ok()?;
    if rewound
        .audio_edit()
        .is_some_and(|edit| edit.placement.is_some())
    {
        // The original root, rewound to zero, already has the exact sounding
        // interval of the prefixed clip. Its finite gate excludes hidden PCM
        // after the Once cycle end even if the clip has a silent tail.
        return super::waveform_loop::loop_waveform_view(
            WaveformPreview {
                preview: &rewound,
                ..request
            },
            visible_start,
            visible_end,
            cache,
            grid,
        );
    }
    let (source, mapping) = if let Some(old) = original.audio_edit() {
        let (_, length, offset, _) = old.projected_domain(tempo).ok()?;
        let accepted = prepared?;
        if accepted.offset != offset
            || accepted.length != original.duration()
            || accepted.waveform.source_frames() as u64 != length
            || accepted.preview_root.is_some()
        {
            return None;
        }
        (
            Arc::clone(&accepted.waveform),
            WaveformMapping::Prepared {
                timeline_origin: origin,
                root_offset: 0,
                gain: preview.gain(),
            },
        )
    } else {
        let source = Arc::clone(asset?);
        (
            source,
            WaveformMapping::Clip {
                fade: Some(preview.retained_fade()),
                fade_bounds: Some((
                    preview.start(),
                    preview.start().saturating_add(preview.duration()),
                )),
                clip: rewound,
                timeline_origin: origin,
                gain: None,
            },
        )
    };
    Some(timeline_waveform_view_cached(
        source,
        mapping,
        visible_start,
        visible_end,
        cache,
        grid,
        ink,
    ))
}

/// An outer arrangement fade is applied after root processing. Its metadata
/// can change while the same immutable processing samples remain reusable.
pub(super) fn shares_audio_preview_root(
    before: &hex_project::AudioClipEdit,
    after: &hex_project::AudioClipEdit,
) -> bool {
    use hex_project::AudioClipFadeClock::Outer;
    Arc::ptr_eq(&before.domain, &after.domain)
        || (before.domain.fade_clock == Outer
            && after.domain.fade_clock == Outer
            && Arc::ptr_eq(&before.domain.content, &after.domain.content)
            && before.domain.looping == after.domain.looping
            && before.domain.source_phase == after.domain.source_phase)
}

fn preview_waveform_view_cached_inner(
    project: &hex_project::Project,
    request: WaveformPreview<'_>,
    visible_start: u64,
    visible_end: u64,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
) -> Option<Div> {
    let WaveformPreview {
        original,
        preview,
        tempo,
        asset,
        prepared,
        ink,
    } = request;
    if original.id() != preview.id() || original.asset() != preview.asset() {
        return None;
    }
    if let Some(edit) = preview.audio_edit() {
        let changed_root = original
            .audio_edit()
            .is_none_or(|old| !shares_audio_preview_root(old, edit));
        if changed_root
            && let Some(prefix) =
                prefix_waveform_view(request, visible_start, visible_end, Rc::clone(&cache), grid)
        {
            return Some(prefix);
        }
        // Placement sampling owns repeat wraps for both ordinary crop/loop
        // changes and canonical Shift-Warp root retiming.
        if edit.placement.is_some() {
            return super::waveform_loop::loop_waveform_view(
                request,
                visible_start,
                visible_end,
                cache,
                grid,
            );
        }
        if changed_root {
            return super::waveform_stretch::stretch_waveform_view(
                request,
                visible_start,
                visible_end,
                cache,
                grid,
            );
        }
        let old = original.audio_edit()?;
        // A crop shares the immutable full processing root. A changed root must
        // supply its own validated preview projection, never raw-asset peaks.
        if let (Some(before), Some(after)) = (old.content_view, edit.content_view) {
            let prepared = prepared?;
            if prepared.offset != 0
                || prepared.length != original.duration()
                || u64::try_from(prepared.waveform.source_frames()).ok()? != original.duration()
                || before.window.reversed != after.window.reversed
            {
                return None;
            }
            let a = hex_project::AudioViewProjection::new(original, tempo).ok()?;
            let b = hex_project::AudioViewProjection::new(preview, tempo).ok()?;
            // Retain accepted finite output. Never treat its already-directed
            // PCM peaks as the full forward processing root a second time.
            let same_base = before.base_view_start == after.base_view_start
                && before.base_view_end == after.base_view_end
                && before.base_placement == after.base_placement;
            let linear = before.base_placement.is_none() && after.base_placement.is_none();
            if !(same_base || linear) || a.root_origin() != b.root_origin() {
                return None;
            }
            let displacement = b.base_reference_start() - a.base_reference_start();
            let elapsed = if before.window.reversed {
                i128::from(before.window.end) - i128::from(after.window.end) - displacement
            } else {
                i128::from(after.window.start) + displacement - i128::from(before.window.start)
            };
            let current = |clip: &Clip, edit: &hex_project::AudioClipEdit| {
                edit.reference_start_raw()
                    .unwrap_or(i128::from(clip.start()))
            };
            if current(preview, edit) - current(original, old) != elapsed {
                return None;
            }
            let (timeline_origin, root_offset) = if elapsed >= 0 {
                let elapsed = u64::try_from(elapsed).ok()?;
                if elapsed >= before.window.length().ok()? {
                    return None;
                }
                (
                    preview.start(),
                    a.frame_at_elapsed(elapsed)
                        .ok()?
                        .checked_sub(original.start())?,
                )
            } else {
                (original.start(), 0)
            };
            // The accepted waveform ends at the clip's edges. Audio revealed by
            // dragging one outward comes from the clip's processing root.
            let accepted_end = original.start().checked_add(original.duration())?;
            let visible = visible_start..visible_end;
            let kept = visible_start.max(original.start())..visible_end.min(accepted_end);
            let mut body = div().absolute().inset_0();
            if !kept.is_empty() {
                let canvas = timeline_waveform_view_cached(
                    Arc::clone(&prepared.waveform),
                    WaveformMapping::Prepared {
                        timeline_origin,
                        root_offset,
                        gain: preview.gain(),
                    },
                    kept.start,
                    kept.end,
                    Rc::clone(&cache),
                    grid,
                    ink,
                );
                if kept == visible {
                    return Some(canvas);
                }
                body = body.child(waveform_part(&visible, &kept, canvas));
            }
            for revealed in [
                visible_start..visible_end.min(original.start()),
                visible_start.max(accepted_end)..visible_end,
            ] {
                if !revealed.is_empty()
                    && let Some(canvas) = super::waveform_loop::directed_root_waveform_view(
                        request,
                        revealed.clone(),
                        Rc::clone(&cache),
                        grid,
                    )
                {
                    body = body.child(waveform_part(&visible, &revealed, canvas));
                }
            }
            return Some(body);
        }
        if old.content_view.is_some() || edit.content_view.is_some() {
            return None;
        }
        // A contiguous split can play directly from the asset without a
        // prepared copy. Project the retained events and outer fade just
        // like the accepted lane, including the new crop offset.
        if prepared.is_none() && old.direct_frame_event_gain(original).is_some() {
            let waveform = asset?;
            let projection = super::waveform_frame::Projection::new(
                project, preview, waveform, None, None, None,
            )?;
            return Some(timeline_waveform_view_cached(
                Arc::clone(waveform),
                WaveformMapping::Frame {
                    projection: Arc::new(projection),
                    clock: super::waveform_frame::Clock::Arrangement,
                    fallback: None,
                },
                visible_start,
                visible_end,
                cache,
                grid,
                ink,
            ));
        }
        let (old_origin, old_length, old_offset, _) = old.projected_domain(tempo).ok()?;
        let (origin, length, offset, end) = edit.projected_domain(tempo).ok()?;
        let prepared = prepared?;
        if origin != old_origin
            || length != old_length
            || u64::try_from(prepared.waveform.source_frames()).ok()? != length
            || prepared.offset != old_offset
            || prepared.length != original.duration()
            || offset >= end
            || end > length
            || end - offset != preview.duration()
        {
            return None;
        }
        Some(timeline_waveform_view_cached(
            Arc::clone(&prepared.waveform),
            WaveformMapping::Prepared {
                timeline_origin: preview.start(),
                root_offset: offset,
                gain: preview.gain(),
            },
            visible_start,
            visible_end,
            cache,
            grid,
            ink,
        ))
    } else {
        if original.audio_edit().is_some() {
            return None;
        }
        Some(timeline_waveform_view_cached(
            Arc::clone(asset?),
            WaveformMapping::Clip {
                clip: preview.clone(),
                timeline_origin: preview.start(),
                gain: None,
                fade: Some(preview.retained_fade()),
                fade_bounds: None,
            },
            visible_start,
            visible_end,
            cache,
            grid,
            ink,
        ))
    }
}

pub(super) fn prepared_waveform_view_cached(
    prepared: &hex_session::service::AudioClipWaveform,
    clip: &Clip,
    gain: hex_project::ClipGain,
    cache: Rc<WaveformViewCache>,
    ink: u32,
) -> Div {
    clip_waveform_activity(
        waveform_canvas(
            Arc::clone(&prepared.waveform),
            WaveformMapping::Prepared {
                timeline_origin: clip.start(),
                root_offset: prepared.offset,
                gain,
            },
            clip.start(),
            clip.start() + clip.duration(),
            Some(cache),
            None,
            ink,
        ),
        clip.active(),
    )
}

/// Arrangement clips and both resize previews use the lane's stable lattice.
/// Other waveform consumers keep their own fitted source view.
pub(super) fn timeline_waveform_view_cached(
    waveform: Arc<CachedWaveform>,
    mapping: WaveformMapping,
    visible_start: u64,
    visible_end: u64,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
    ink: u32,
) -> Div {
    timeline_waveform_view_cached_transient(
        waveform,
        mapping,
        visible_start..visible_end,
        cache,
        grid,
        ink,
        false,
    )
}

pub(super) fn timeline_waveform_view_cached_transient(
    waveform: Arc<CachedWaveform>,
    mapping: WaveformMapping,
    visible: Range<u64>,
    cache: Rc<WaveformViewCache>,
    grid: Option<WaveformGrid>,
    ink: u32,
    transient_fade: bool,
) -> Div {
    waveform_canvas_with_transient(WaveformCanvasSpec {
        waveform,
        mapping,
        visible_start: visible.start,
        visible_end: visible.end,
        cache: Some(cache),
        grid,
        ink,
        transient_fade,
    })
}

pub(super) fn waveform_view_cached(
    waveform: &Arc<CachedWaveform>,
    clip: &Clip,
    visible: Range<u64>,
    gain: Option<f32>,
    cache: Rc<WaveformViewCache>,
    ink: u32,
) -> Div {
    clip_waveform_activity(
        waveform_canvas(
            Arc::clone(waveform),
            WaveformMapping::Clip {
                clip: clip.clone(),
                timeline_origin: clip.start(),
                gain,
                fade: None,
                fade_bounds: None,
            },
            visible.start,
            visible.end,
            Some(cache),
            None,
            ink,
        ),
        clip.active(),
    )
}

pub(super) fn waveform_source_segment_view(
    waveform: Arc<CachedWaveform>,
    timeline_origin: u64,
    visible_start: u64,
    visible_end: u64,
    ink: u32,
) -> Div {
    waveform_canvas(
        waveform,
        WaveformMapping::Source { timeline_origin },
        visible_start,
        visible_end,
        None,
        None,
        ink,
    )
}

pub(super) fn waveform_source_segment_view_cached(
    waveform: Arc<CachedWaveform>,
    timeline_origin: u64,
    visible_start: u64,
    visible_end: u64,
    cache: Rc<WaveformViewCache>,
    ink: u32,
) -> Div {
    waveform_canvas(
        waveform,
        WaveformMapping::Source { timeline_origin },
        visible_start,
        visible_end,
        Some(cache),
        None,
        ink,
    )
}

pub(super) fn waveform_source_segment_gain_view_cached(
    waveform: Arc<CachedWaveform>,
    timeline_origin: u64,
    visible: Range<u64>,
    gain: f32,
    detail: bool,
    cache: Rc<WaveformViewCache>,
    ink: u32,
) -> Div {
    waveform_canvas(
        waveform,
        WaveformMapping::GainedSource {
            timeline_origin,
            gain,
            detail,
        },
        visible.start,
        visible.end,
        Some(cache),
        None,
        ink,
    )
}

pub(super) fn waveform_summary_view(waveform: Arc<CachedWaveform>, ink: u32) -> Div {
    let end = u64::try_from(waveform.source_frames()).unwrap_or(u64::MAX);
    waveform_source_segment_view(waveform, 0, 0, end, ink)
}

pub(super) fn waveform_summary_view_cached(
    waveform: Arc<CachedWaveform>,
    cache: Rc<WaveformViewCache>,
    ink: u32,
) -> Div {
    let end = u64::try_from(waveform.source_frames()).unwrap_or(u64::MAX);
    waveform_source_segment_view_cached(waveform, 0, 0, end, cache, ink)
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use hex_widgets::waveform_plot;

    #[gpui::test]
    fn waveform_canvas_paints_full_clip_extent(cx: &mut gpui::TestAppContext) {
        use gpui::{IntoElement, div, point, size};
        use std::{cell::Cell, rc::Rc};

        let visual = cx.add_empty_window();
        for width in [8.0, 260.0] {
            let painted = Rc::new(Cell::new(None));
            let result = Rc::clone(&painted);
            visual.draw(
                point(px(0.0), px(0.0)),
                size(px(width), px(44.0)),
                |_, _| {
                    div()
                        .w(px(width))
                        .h(px(44.0))
                        .relative()
                        .children([waveform_plot(
                            move |paint| {
                                result.set(Some(paint.bounds));
                                None::<Rc<hex_widgets::WaveformGeometry>>
                            },
                            WaveformColors {
                                waveform: 0,
                                inactive: 0,
                                centerline: 0,
                                overrange: 0,
                            },
                            WaveformEmphasis::Uniform,
                        )])
                        .into_element()
                },
            );
            let bounds = painted.get().expect("waveform paint callback ran");
            assert_eq!(bounds.size, size(px(width), px(44.0)));
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "waveform_relocated_ui_test.rs"]
mod relocated_tests;

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "waveform_resize_ui_test.rs"]
mod resize_tests;

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "waveform_resize_coverage_ui_test.rs"]
mod resize_coverage_tests;

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "waveform_header_ui_test.rs"]
mod waveform_header_ui_test;
