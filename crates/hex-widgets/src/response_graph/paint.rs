//! GPUI rendering, static/dynamic curve painting, and pointer capture for `ResponseGraph`.
use super::*;

impl gpui::Render for ResponseGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI's blur subscription runs after installing the newly painted
        // focus path. Retire before paint too, so the first blurred frame does
        // not replay an icon belonging to the formerly focused graph.
        let focused = self.focus.is_focused(window);
        if self.creation_hint_was_focused && !focused {
            self.clear_creation_hint(cx);
            self.clear_curve_hover(cx);
            self.clear_spectrum_grab_pointer(cx);
        }
        self.creation_hint_was_focused = focused;
        self.cancel_unfocused_creation(window, cx);
        let analyzer_style = self.analyzer_style.unwrap_or(ResponseGraphAnalyzerStyle {
            input: self.style.muted,
            output: self.style.muted,
        });
        let circular_nodes = self.circular_nodes;
        let hovered_node = self.hovered_node;
        let curve_preview = self.curve_preview_paint_state();
        let grabbed_spectrum_peak = self.grabbed_spectrum_peak_index();
        let style = self.style;
        let has_axes = self.axes.is_some();
        let labels = if let Some(axes) = self.axes.as_ref() {
            let font = window.text_style().font();
            let cache_hit = self
                .axis_label_widths
                .as_ref()
                .is_some_and(|(cached_font, widths)| {
                    *cached_font == font && widths.len() == axes.horizontal.len()
                });
            if !cache_hit {
                let measured = axes.measure_horizontal_widths(font.clone(), style, window);
                #[cfg(test)]
                {
                    self.axis_label_shapes = self.axis_label_shapes.saturating_add(1);
                }
                self.axis_label_widths = Some((font, measured));
            }
            let measured = self
                .axis_label_widths
                .as_ref()
                .map(|(_, widths)| widths.as_slice())
                .unwrap_or(&[]);
            Some(axes.labels(&self.id, style, self.bounds, measured))
        } else {
            None
        };
        let band = self
            .marquee
            .as_ref()
            .filter(|press| press.active)
            .map(|press| press.band);
        let bounds_entity = cx.entity();
        if self.focus_blur.is_none() {
            let focus = self.focus.clone();
            self.focus_blur = Some(cx.on_blur(&focus, window, |graph, _, cx| graph.cancel(cx)));
        }
        div()
            .id(self.id.clone())
            .debug_selector(|| self.id.to_string())
            .relative()
            .w_full()
            .h_full()
            .track_focus(&self.focus)
            .key_context(if self.backspace_removal {
                "hex_response_graph hex_response_graph_remove"
            } else {
                "hex_response_graph"
            })
            .on_action(cx.listener(Self::cancel_pointer))
            .when(self.backspace_removal, |graph| {
                graph.on_action(cx.listener(Self::remove_selected))
            })
            .on_key_down(cx.listener(Self::key_down))
            .cursor(if self.drag.is_some() {
                CursorStyle::ResizeColumn
            } else if self.hovered_spectrum_peak().is_some()
                || self.grabbed_spectrum_peak_index().is_some()
            {
                CursorStyle::PointingHand
            } else if self.creation_hover.is_some() || self.marquee.is_some() {
                CursorStyle::Crosshair
            } else {
                CursorStyle::PointingHand
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(|graph, event: &MouseMoveEvent, _, cx| {
                graph.hover_spectrum_grab(event, cx);
                graph.hover_creation_hint(event, cx);
                graph.hover_curve_preview(event, cx);
                if graph.circular_nodes {
                    graph.node_hover_pointer = Some(event.position);
                    graph.refresh_node_hover(cx);
                }
            }))
            .on_modifiers_changed(cx.listener(
                |graph, event: &gpui::ModifiersChangedEvent, _, cx| {
                    graph.hover_modifiers_changed(event.modifiers, cx);
                },
            ))
            .on_hover(cx.listener(|graph, hovered: &bool, _, cx| {
                if !hovered {
                    graph.clear_creation_hint(cx);
                    graph.clear_curve_hover(cx);
                    graph.clear_spectrum_grab_pointer(cx);
                    graph.node_hover_pointer = None;
                    graph.refresh_node_hover(cx);
                }
            }))
            .on_scroll_wheel(cx.listener(|graph, event, window, cx| {
                graph.clear_creation_hint(cx);
                graph.clear_curve_hover(cx);
                graph.reset_spectrum_grab(cx);
                graph.scroll_wheel(event, window, cx);
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, app| {
                        let static_paths = bounds_entity.update(app, |graph, cx| {
                            let changed = graph.bounds.is_none_or(|old| old.size != bounds.size);
                            let moved = graph.bounds != Some(bounds);
                            graph.bounds = Some(bounds);
                            if moved {
                                graph.refresh_creation_hint(cx);
                                graph.refresh_curve_hover(cx);
                                graph.refresh_node_hover(cx);
                                graph.refresh_spectrum_grab_hover(cx);
                            }
                            if changed && graph.axes.is_some() {
                                cx.notify();
                            }
                            graph.ensure_static_paths(bounds)
                        });
                        if let Some(static_paths) = static_paths {
                            let graph = bounds_entity.read(app);
                            let effective = graph.spectrum_grab.paint_analyzers(
                                graph.model.analyzer.as_deref(),
                                graph.model.analyzer_peak.as_deref(),
                                analyzer_style,
                                style.accent,
                            );
                            paint_graph(
                                PaintGraphSpec {
                                    bounds,
                                    has_axes,
                                    static_paths: &static_paths,
                                    analyzer: effective.analyzer,
                                    input_analyzer: graph.model.input_analyzer.as_deref(),
                                    analyzer_peak: effective.peak,
                                    analyzer_style: effective.style,
                                    listening_ranges: &graph.listening_ranges,
                                    nodes: &graph.model.nodes,
                                    live: graph.live.as_ref(),
                                    highlights: &graph.highlights,
                                    circular_nodes,
                                    hovered_node,
                                    curve_preview,
                                    spectrum_peaks: graph.spectrum_grab.peaks(),
                                    hovered_spectrum_peak: graph.spectrum_grab.hovered_peak_index(),
                                    grabbed_spectrum_peak,
                                    style,
                                },
                                window,
                            );
                        }
                        if let Some(band) = band {
                            band.paint(axes::plot_bounds(bounds, has_axes), style.accent, window);
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .children(labels)
            .children(self.spectrum_grab_overlay_elements())
            .children(self.curve_preview_element())
            .children(self.creation_hint_element())
            .when(
                self.focus.tab_stop && self.focus.is_focused(window),
                |root| root.child(corner_markers(&self.id, style.focus_marker)),
            )
            .child(ResponseGraphCaptureElement {
                entity: cx.entity(),
            })
    }
}

struct PaintGraphSpec<'a> {
    bounds: Bounds<Pixels>,
    has_axes: bool,
    static_paths: &'a CachedStaticPaths,
    analyzer: Option<&'a [[f32; 2]]>,
    input_analyzer: Option<&'a [[f32; 2]]>,
    analyzer_peak: Option<&'a [[f32; 2]]>,
    analyzer_style: ResponseGraphAnalyzerStyle,
    listening_ranges: &'a [[f32; 2]],
    nodes: &'a [ResponseGraphNode],
    live: Option<&'a ResponseGraphLive>,
    highlights: &'a (Vec<u32>, u32),
    circular_nodes: bool,
    hovered_node: Option<u32>,
    curve_preview: Option<([f32; 2], bool)>,
    spectrum_peaks: &'a [[f32; 2]],
    hovered_spectrum_peak: Option<usize>,
    grabbed_spectrum_peak: Option<usize>,
    style: ControlStyle,
}

fn paint_graph(spec: PaintGraphSpec<'_>, window: &mut Window) {
    let PaintGraphSpec {
        bounds,
        has_axes,
        static_paths,
        analyzer,
        input_analyzer,
        analyzer_peak,
        analyzer_style,
        listening_ranges,
        nodes,
        live,
        highlights: (highlighted, highlight),
        circular_nodes,
        hovered_node,
        curve_preview,
        spectrum_peaks,
        hovered_spectrum_peak,
        grabbed_spectrum_peak,
        style,
    } = spec;
    let bounds = axes::plot_bounds(bounds, has_axes);
    let width = bounds.size.width;
    let height = bounds.size.height;
    if width <= px(0.0) || height <= px(0.0) {
        return;
    }
    let origin = bounds.origin;
    let plot = bounds;
    let spectra = [
        input_analyzer.map(|points| SpectrumLayer {
            points,
            peak: None,
            color: analyzer_style.input,
            stroke_width: spectrum_painter::SECONDARY_TRACE_WIDTH,
        }),
        analyzer.map(|points| SpectrumLayer {
            points,
            peak: analyzer_peak,
            color: analyzer_style.output,
            stroke_width: spectrum_painter::PRIMARY_TRACE_WIDTH,
        }),
    ]
    .into_iter()
    .flatten();
    spectrum_painter::paint(plot, spectra.clone(), SpectrumPass::Fill, window);
    if let Some(fill) = &static_paths.center_fill {
        let tint = gpui::Hsla::from(rgb(style.accent));
        window.paint_path(
            fill.clone(),
            tint.opacity(if live.is_some() { 0.06 } else { 0.14 }),
        );
    }
    if let Some(grid) = &static_paths.grid {
        window.paint_path(grid.clone(), rgb(style.rail));
    }
    spectrum_painter::paint(plot, spectra.clone(), SpectrumPass::Peak, window);
    spectrum_painter::paint(plot, spectra, SpectrumPass::Trace, window);
    if !listening_ranges.is_empty() {
        spectrum_painter::paint_passbands(
            plot,
            listening_ranges,
            listening_ranges.iter().flatten().copied(),
            rgb(style.accent).into(),
            window,
        );
    }
    for (path, color) in &static_paths.references {
        window.paint_path(path.clone(), *color);
    }
    if let Some(secondary) = &static_paths.secondary {
        window.paint_path(secondary.clone(), rgb(style.muted));
    }
    if let Some(primary) = &static_paths.primary {
        let color = gpui::Hsla::from(rgb(style.accent));
        window.paint_path(
            primary.clone(),
            color.opacity(if live.is_some() { 0.4 } else { 1.0 }),
        );
    }
    if let Some(live) = live
        && let Some(path) = build_curve_path(origin, width, height, &live.primary, px(1.15))
    {
        window.paint_path(path, rgb(live.color));
    }
    if let Some((position, grabbed)) = curve_preview {
        let center = point(
            origin.x + width * position[0],
            origin.y + height * (1.0 - position[1]),
        );
        window.paint_quad(curve_creation::curve_preview_quad(center, grabbed, style));
    }
    spectrum_grab::paint_frozen_peaks(
        plot,
        spectrum_peaks,
        hovered_spectrum_peak,
        grabbed_spectrum_peak,
        style,
        window,
    );
    for node in nodes {
        let center = point(
            origin.x + width * node.position[0],
            origin.y + height * (1.0 - node.position[1]),
        );
        let radius = px(if node.selected { 4.0 } else { 3.0 });
        if circular_nodes {
            window.paint_quad(circular_node_quad(
                center,
                radius,
                *node,
                hovered_node,
                style,
            ));
            continue;
        }
        let mut marker = PathBuilder::stroke(px(1.0));
        marker.move_to(point(center.x - radius, center.y));
        marker.line_to(point(center.x, center.y - radius));
        marker.line_to(point(center.x + radius, center.y));
        marker.line_to(point(center.x, center.y + radius));
        marker.line_to(point(center.x - radius, center.y));
        if let Ok(marker) = marker.build() {
            window.paint_path(marker, node_color(*node, style));
        }
    }
    let ring = |id: u32, center: Point<Pixels>, window: &mut Window| {
        if highlighted.binary_search(&id).is_ok() {
            let radius = px(7.0);
            window.paint_quad(quad(
                Bounds::new(
                    point(center.x - radius, center.y - radius),
                    size(radius * 2.0, radius * 2.0),
                ),
                radius,
                gpui::transparent_black(),
                px(1.5),
                rgb(*highlight),
                Default::default(),
            ));
        }
    };
    for node in nodes {
        let center = point(
            origin.x + width * node.position[0],
            origin.y + height * (1.0 - node.position[1]),
        );
        ring(node.id, center, window);
    }
    for node in live.iter().flat_map(|live| &live.nodes) {
        let radius = px(3.5);
        let center = point(
            origin.x + width * node.position[0],
            origin.y + height * (1.0 - node.position[1]),
        );
        ring(node.id, center, window);
        window.paint_quad(quad(
            Bounds::new(
                point(center.x - radius, center.y - radius),
                size(radius * 2.0, radius * 2.0),
            ),
            radius,
            rgb(node.color),
            px(0.0),
            gpui::transparent_black(),
            Default::default(),
        ));
    }
}

fn node_color(node: ResponseGraphNode, style: ControlStyle) -> gpui::Hsla {
    match node.accent {
        Some(accent) => {
            let color: gpui::Hsla = rgb(accent).into();
            color.opacity(if node.enabled { 1.0 } else { 0.55 })
        }
        None => rgb(if node.enabled {
            style.accent
        } else {
            style.muted
        })
        .into(),
    }
}

pub(super) fn circular_node_quad(
    center: Point<Pixels>,
    radius: Pixels,
    node: ResponseGraphNode,
    hovered_node: Option<u32>,
    style: ControlStyle,
) -> gpui::PaintQuad {
    let color = node_color(node, style);
    let fill = if node.selected || hovered_node == Some(node.id) {
        color
    } else {
        gpui::transparent_black()
    };
    quad(
        Bounds::new(
            point(center.x - radius, center.y - radius),
            size(radius * 2.0, radius * 2.0),
        ),
        radius,
        fill,
        px(1.0),
        color,
        Default::default(),
    )
}

pub(super) fn build_grid_path(
    origin: Point<Pixels>,
    width: Pixels,
    height: Pixels,
    axes: Option<&ResponseGraphAxes>,
) -> Option<gpui::Path<Pixels>> {
    let mut grid = PathBuilder::stroke(px(0.5));
    if let Some(axes) = axes {
        for (y, _) in &axes.vertical {
            let y = origin.y + height * (1.0 - y);
            grid.move_to(point(origin.x, y));
            grid.line_to(point(origin.x + width, y));
        }
        for (x, _) in &axes.horizontal {
            let x = origin.x + width * *x;
            grid.move_to(point(x, origin.y));
            grid.line_to(point(x, origin.y + height));
        }
    } else {
        for division in 1..4 {
            let y = origin.y + height * division as f32 / 4.0;
            grid.move_to(point(origin.x, y));
            grid.line_to(point(origin.x + width, y));
        }
        for division in 1..8 {
            let x = origin.x + width * division as f32 / 8.0;
            grid.move_to(point(x, origin.y));
            grid.line_to(point(x, origin.y + height));
        }
    }
    grid.build().ok()
}

pub(super) fn build_center_fill(
    plot: Bounds<Pixels>,
    points: &[[f32; 2]],
) -> Option<gpui::Path<Pixels>> {
    if points.iter().all(|p| p[1] == 0.5) {
        return None;
    }
    let x = |p: &[f32; 2]| plot.left() + plot.size.width * p[0];
    let baseline = plot.center().y;
    // The even-odd fill splits the lobes wherever the trace crosses the baseline.
    let mut path = PathBuilder::fill();
    path.move_to(point(x(points.first()?), baseline));
    for p in points {
        path.line_to(point(x(p), plot.top() + plot.size.height * (1. - p[1])));
    }
    path.line_to(point(x(points.last()?), baseline));
    path.close();
    path.build().ok()
}

pub(super) fn build_curve_path(
    origin: Point<Pixels>,
    width: Pixels,
    height: Pixels,
    points: &[[f32; 2]],
    stroke_width: Pixels,
) -> Option<gpui::Path<Pixels>> {
    let mut path = PathBuilder::stroke(stroke_width);
    for (index, [x, y]) in points.iter().enumerate() {
        let point = point(origin.x + width * *x, origin.y + height * (1.0 - *y));
        if index == 0 {
            path.move_to(point);
        } else {
            path.line_to(point);
        }
    }
    path.build().ok()
}

struct ResponseGraphCaptureElement {
    entity: Entity<ResponseGraph>,
}

impl IntoElement for ResponseGraphCaptureElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for ResponseGraphCaptureElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = px(0.0).into();
        style.size.height = px(0.0).into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let entity = self.entity.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase.capture() {
                entity.update(cx, |graph, cx| {
                    graph.clear_creation_hint(cx);
                    let keep_for_curve_grab = event.button == MouseButton::Left
                        && event.click_count == 1
                        && event.modifiers == Modifiers::default()
                        && graph
                            .plot_bounds()
                            .is_some_and(|plot| plot.contains(&event.position));
                    if !keep_for_curve_grab {
                        graph.clear_curve_hover(cx);
                    }
                });
            }
        });
        let graph = self.entity.read(cx);
        if (graph.press.is_some() || graph.drag.is_some() || graph.marquee.is_some())
            && graph.focus.is_focused(window)
        {
            window.renew_pointer_capture(
                self.entity.entity_id(),
                if graph.drag.is_some() {
                    CursorStyle::ResizeColumn
                } else if graph.marquee.is_some() {
                    CursorStyle::Crosshair
                } else {
                    CursorStyle::PointingHand
                },
            );
        }
        // This is ordinary hint cleanup only; actual pointer edits use the lease.
        let entity = self.entity.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase.capture() {
                entity.update(cx, |graph, cx| {
                    if event.pressed_button.is_some()
                        || graph
                            .plot_bounds()
                            .is_none_or(|plot| !plot.contains(&event.position))
                    {
                        graph.clear_creation_hint(cx);
                        graph.clear_curve_hover(cx);
                    }
                });
            }
        });
        let entity = self.entity.clone();
        window.on_mouse_event(move |event: &gpui::ScrollWheelEvent, phase, window, cx| {
            if phase.capture()
                && !event.is_momentum
                && matches!(
                    event.touch_phase,
                    gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled
                )
            {
                // Observe only the terminal. Normal hit-tested bubble routing
                // retains first refusal and other panels still receive Ended.
                entity.update(cx, |graph, cx| {
                    graph.observe_scroll_end(
                        matches!(event.touch_phase, gpui::TouchPhase::Cancelled),
                        window,
                        cx,
                    )
                });
            }
        });
    }
}
