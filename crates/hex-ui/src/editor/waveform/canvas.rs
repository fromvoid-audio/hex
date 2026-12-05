//! Waveform canvas painting, buttons, and clip tooltip elements.
use super::*;

pub(in crate::editor) struct TimelineWaveformPaint<'a> {
    pub bounds: gpui::Bounds<gpui::Pixels>,
    pub waveform: &'a Arc<CachedWaveform>,
    pub mapping: &'a WaveformMapping,
    pub visible_start: u64,
    pub visible_end: u64,
    pub cache: &'a Rc<WaveformViewCache>,
    pub grid: Option<WaveformGrid>,
    pub ink: u32,
    pub active: bool,
}

/// Paint a cached timeline waveform directly into `bounds` inside a custom
/// canvas/element without wrapping it in extra `Div` or `canvas` nodes.
pub(in crate::editor) fn paint_timeline_waveform_cached(
    paint: TimelineWaveformPaint<'_>,
    window: &mut Window,
    theme: impl theme::ThemeSource,
) {
    let TimelineWaveformPaint {
        bounds,
        waveform,
        mapping,
        visible_start,
        visible_end,
        cache,
        grid,
        ink,
        active,
    } = paint;
    #[cfg(all(test, feature = "ui-test-support"))]
    if grid.is_some() && crate::editor::navigation_metrics::waveforms_suppressed() {
        return;
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    let _navigation_timer = crate::editor::navigation_metrics::Timer::start(
        crate::editor::navigation_metrics::Stage::WaveformProvider,
    );
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let scale = window.scale_factor();
    if visible_start >= visible_end
        || !width.is_finite()
        || width <= 0.0
        || !height.is_finite()
        || height <= 0.0
        || !scale.is_finite()
        || scale <= 0.0
    {
        return;
    }
    let active_theme = theme.active_theme();
    let colors = WaveformColors {
        waveform: ink,
        inactive: ink,
        centerline: theme::color_in(active_theme, theme::PaletteRole::Border),
        overrange: theme::color_in(active_theme, theme::PaletteRole::Error),
    };
    let columns = waveform_column_count(width, scale);
    let request = WaveformGeometryRequest {
        amplitude_scale: cache.amplitude_scale(),
        vertical_zoom: cache.vertical_zoom(),
        mapping,
        visible_start,
        visible_end,
        bounds,
        scale,
        columns,
        grid,
    };
    let geometry_for = |source: &Arc<CachedWaveform>, request: &WaveformGeometryRequest<'_>| {
        if matches!(
            request.mapping,
            WaveformMapping::Frame { .. } | WaveformMapping::MusicalEventFade { .. }
        ) {
            return cached_waveform_geometry(cache, source, request);
        }
        if let Some(geometry) = cached_waveform_geometry(cache, source, request) {
            return Some(geometry);
        }
        prepare_waveform_geometry_with_scale(source, request)
            .map(|geometry| (Arc::new(geometry), gpui::Point::default()))
    };
    let geometry = geometry_for(waveform, &request).or_else(|| {
        let fallback = match mapping {
            WaveformMapping::Frame { fallback, .. }
            | WaveformMapping::MusicalEventFade { fallback, .. } => fallback.as_ref()?,
            _ => return None,
        };
        geometry_for(
            &fallback.waveform,
            &WaveformGeometryRequest {
                mapping: &fallback.mapping,
                visible_start: fallback.visible.start,
                visible_end: fallback.visible.end,
                ..request
            },
        )
    });
    let Some((geometry, offset)) = geometry else {
        return;
    };
    let clipped = bounds.intersect(&window.content_mask().bounds);
    if clipped.is_empty() {
        return;
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    if let Ok(mut guard) = cache.try_borrow_mut() {
        guard.record_paint(bounds, clipped, &geometry, offset, colors);
    }
    window.with_content_mask(Some(gpui::ContentMask { bounds: clipped }), |window| {
        hex_widgets::paint_waveform_geometry_with_offset(
            geometry.as_ref().as_ref(),
            bounds,
            offset,
            colors,
            WaveformEmphasis::Uniform,
            theme::clip_detail_opacity(active),
            window,
        );
    });
}

pub(in crate::editor) struct WaveformCanvasSpec {
    pub waveform: Arc<CachedWaveform>,
    pub mapping: WaveformMapping,
    pub visible_start: u64,
    pub visible_end: u64,
    pub cache: Option<Rc<WaveformViewCache>>,
    pub grid: Option<WaveformGrid>,
    pub ink: u32,
    pub transient_fade: bool,
}

pub(in crate::editor) fn waveform_canvas(
    waveform: Arc<CachedWaveform>,
    mapping: WaveformMapping,
    visible_start: u64,
    visible_end: u64,
    cache: Option<Rc<WaveformViewCache>>,
    grid: Option<WaveformGrid>,
    ink: u32,
) -> Div {
    waveform_canvas_with_transient(WaveformCanvasSpec {
        waveform,
        mapping,
        visible_start,
        visible_end,
        cache,
        grid,
        ink,
        transient_fade: false,
    })
}

pub(in crate::editor) fn waveform_canvas_with_transient(spec: WaveformCanvasSpec) -> Div {
    let WaveformCanvasSpec {
        waveform,
        mapping,
        visible_start,
        visible_end,
        cache,
        grid,
        ink,
        transient_fade,
    } = spec;
    div().absolute().inset_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                #[cfg(all(test, feature = "ui-test-support"))]
                if grid.is_some() && crate::editor::navigation_metrics::waveforms_suppressed() {
                    // Keep the actual canvas/layout/clip controls in the diagnostic
                    // profile while excluding waveform preparation and submission.
                    return;
                }
                #[cfg(all(test, feature = "ui-test-support"))]
                let _navigation_timer = crate::editor::navigation_metrics::Timer::start(
                    crate::editor::navigation_metrics::Stage::WaveformProvider,
                );
                let width = f32::from(bounds.size.width);
                let height = f32::from(bounds.size.height);
                let scale = window.scale_factor();
                if visible_start >= visible_end
                    || !width.is_finite()
                    || width <= 0.0
                    || !height.is_finite()
                    || height <= 0.0
                    || !scale.is_finite()
                    || scale <= 0.0
                {
                    return;
                }
                let active_theme = theme::ActiveTheme::get(cx);
                let colors = WaveformColors {
                    waveform: ink,
                    inactive: ink,
                    centerline: theme::color_in(active_theme, theme::PaletteRole::Border),
                    overrange: theme::color_in(active_theme, theme::PaletteRole::Error),
                };
                let columns = waveform_column_count(width, scale);
                let request = WaveformGeometryRequest {
                    amplitude_scale: cache
                        .as_ref()
                        .map_or(WaveformAmplitudeScale::default(), |cache| {
                            cache.amplitude_scale()
                        }),
                    vertical_zoom: cache
                        .as_ref()
                        .map_or(WaveformVerticalZoom::UNITY, |cache| cache.vertical_zoom()),
                    mapping: &mapping,
                    visible_start,
                    visible_end,
                    bounds,
                    scale,
                    columns,
                    grid,
                };
                let geometry_for = |source, request: &WaveformGeometryRequest<'_>| {
                    if let Some(cache) = &cache {
                        if matches!(
                            request.mapping,
                            WaveformMapping::Frame { .. }
                                | WaveformMapping::MusicalEventFade { .. }
                        ) {
                            // A bounded amplitude query can refuse. Do not run it twice.
                            return cached_waveform_geometry_transient(
                                cache,
                                source,
                                request,
                                transient_fade,
                            );
                        }
                        if let Some(geometry) = cached_waveform_geometry_transient(
                            cache,
                            source,
                            request,
                            transient_fade,
                        ) {
                            return Some(geometry);
                        }
                    }
                    prepare_waveform_geometry_with_scale(source, request)
                        .map(|geometry| (Arc::new(geometry), gpui::Point::default()))
                };
                let geometry = geometry_for(&waveform, &request).or_else(|| {
                    let fallback = match &mapping {
                        WaveformMapping::Frame { fallback, .. }
                        | WaveformMapping::MusicalEventFade { fallback, .. } => {
                            fallback.as_ref()?
                        }
                        _ => return None,
                    };
                    geometry_for(
                        &fallback.waveform,
                        &WaveformGeometryRequest {
                            mapping: &fallback.mapping,
                            visible_start: fallback.visible.start,
                            visible_end: fallback.visible.end,
                            ..request
                        },
                    )
                });
                let Some((geometry, offset)) = geometry else {
                    return;
                };
                #[cfg(all(test, feature = "ui-test-support"))]
                if let Some(cache) = &cache
                    && let Ok(mut cache) = cache.try_borrow_mut()
                {
                    cache.record_paint(
                        bounds,
                        window.content_mask().bounds,
                        &geometry,
                        offset,
                        colors,
                    );
                }
                hex_widgets::paint_waveform_geometry_with_offset(
                    geometry.as_ref().as_ref(),
                    bounds,
                    offset,
                    colors,
                    WaveformEmphasis::Uniform,
                    1.0,
                    window,
                );
            },
        )
        .absolute()
        .inset_0(),
    )
}

pub(in crate::editor) fn button(
    theme: impl theme::ThemeSource,
    label: &'static str,
    tooltip: &'static str,
    id: (&'static str, u64),
) -> gpui::Stateful<Div> {
    button_surface(
        hex_widgets::action(theme::text(label), theme::action_style(theme)),
        tooltip,
        id,
    )
}

/// Tooltip/identity adapter; stateful callers resolve their hover colors before
/// the shared widget is built, rather than installing a second GPUI hover style.
pub(in crate::editor) fn toggle_button_with_style(
    label: &'static str,
    tooltip: &'static str,
    id: (&'static str, u64),
    style: hex_widgets::ActionStyle,
) -> gpui::Stateful<Div> {
    button_surface(
        hex_widgets::toggle_action(theme::text(label), style),
        tooltip,
        id,
    )
}

fn button_surface(
    surface: Div,
    tooltip: &'static str,
    id: (&'static str, u64),
) -> gpui::Stateful<Div> {
    surface
        .id(id)
        .w(px(19.0))
        .h(px(21.0))
        .text_xs()
        .tooltip(move |_, cx| {
            cx.new(|_| ClipTooltip {
                kind: crate::tooltips::Kind::Identification,
                name: tooltip.to_string(),
            })
            .into()
        })
}

pub(in crate::editor) struct ClipTooltip {
    pub(in crate::editor) kind: crate::tooltips::Kind,
    pub(in crate::editor) name: String,
}

impl Render for ClipTooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::tooltips::view(&self.kind, &self.name, cx)
    }
}
