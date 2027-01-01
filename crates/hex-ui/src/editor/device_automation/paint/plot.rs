//! Canvas plotting for device automation envelopes, transform boxes, and touch spans.
use super::super::*;
use super::geometry::{curve_insertion, curve_segment_hit, paint_snap_feedback, point_position};
use super::recorded_spans;
use crate::editor::viewport::Viewport;
use crate::theme;
use gpui::{
    Bounds, Div, MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, canvas, div, point,
    prelude::*, px, rgb, size,
};

pub(super) fn plot(
    view: &mut EditorView,
    state: &ViewState,
    mut entry: Entry,
    viewport: Viewport,
    main: bool,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let target = entry.target;
    // At minimum track height only eight pixels remain below the clip header.
    // Keep one pixel of padding there instead of consuming the entire range.
    let inset = if main
        && matches!(target.owner, Owner::Track(track)
        if view.track_body_height(track) <= crate::editor::track_layout::HEADER_ONLY_HEIGHT)
    {
        1.0
    } else {
        4.0
    };
    // The paint closure re-borrows the displayed lane at paint time, so render
    // neither copies nor traverses its points (#4097).
    let dotted = recorded_spans(&state.project, target).is_empty()
        && view
            .tracks
            .automation_view
            .devices
            .points_ref(&state.project, target)
            .is_empty();
    let project = state.project.clone();
    let revision = state.revision;
    let overridden = view.device_automation_read_selection(target)
        == Some(hex_project::AutomationReadSelection::Base);
    let active_theme = theme::ActiveTheme::get(cx);
    entry.base = view.live_device_automation_base(&entry);
    let base = entry.base;
    let base_display = entry.display_position(base);
    let entity = cx.entity();
    let label = entry.label.clone();
    let reenable_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>> =
        std::rc::Rc::new(std::cell::Cell::new(None));
    let reenable_bounds_hit = std::rc::Rc::clone(&reenable_bounds);
    div()
        .id(gpui::SharedString::from(format!(
            "automation-plot-{}-{}-{main}",
            target.device.value(),
            target.key()
        )))
        .debug_selector(move || {
            format!(
                "automation-plot-{}-{}-{main}",
                target.device.value(),
                target.key()
            )
        })
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .cursor(gpui::CursorStyle::Arrow)
        .child(
            canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, _, window, cx| {
                    // The shared value mapping insets its input by four pixels.
                    // Adjust only that input, leaving the hit mask at the actual bounds.
                    let extra = 4.0 - inset;
                    let rect = [
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y) - extra,
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height) + 2.0 * extra,
                    ];
                    if rect[2] <= 0.0 || rect[3] <= 0.0 {
                        return;
                    }
                    let hit_bounds = crate::editor::arrangement::clip_timeline_hit_bounds(
                        bounds,
                        window.content_mask().bounds,
                    );
                    let tempo = project.tempo_map();
                    let frame = |beat| tempo.beat_to_frame(beat).ok();
                    let x = |frame: u64| {
                        rect[0]
                            + ((frame as f64 - viewport.start as f64)
                                / viewport.length.max(1) as f64)
                                as f32
                                * rect[2]
                    };
                    let y = |value: f32| {
                        rect[1] + (1.0 - entry.display_position(value)) * (rect[3] - 8.0) + 4.0
                    };
                    let xy = |beat: BeatTime, value: f32| -> Option<Point<Pixels>> {
                        Some(point(px(x(frame(beat)?)), px(y(value))))
                    };
                    let active_theme = theme::ActiveTheme::get(cx);
                    let mut trace = PathBuilder::stroke(px(1.5));
                    let mut has_segments = false;
                    let end = viewport.end().unwrap_or(viewport.start);
                    if matches!(entry.metadata, EntryMetadata::Offset) {
                        // Where the group's control stays as it is.
                        window.paint_quad(gpui::fill(
                            Bounds::new(
                                point(bounds.origin.x, px(y(0.5) - 0.5)),
                                size(bounds.size.width, px(1.0)),
                            ),
                            rgb(theme::color_in(active_theme, theme::PaletteRole::Border)),
                        ));
                    }
                    let tip = entity.read(cx).visit_native_automation_preview(
                        &entry,
                        revision,
                        &project,
                        |(start, start_value), (finish, end_value)| {
                            if start <= finish && finish >= viewport.start && start <= end {
                                let from =
                                    point(px(x(start.max(viewport.start))), px(y(start_value)));
                                let to = point(px(x(finish.min(end))), px(y(end_value)));
                                if from != to {
                                    trace.move_to(from);
                                    trace.line_to(to);
                                    has_segments = true;
                                }
                            }
                        },
                    );
                    // The track paints its own tint behind the main overlay.
                    if !main && tip.is_some() {
                        let tint = gpui::Hsla::from(rgb(
                            active_theme.color(theme::PaletteRole::Recording)
                        ))
                        .opacity(crate::editor::automation_modes::WRITE_TINT_OPACITY);
                        window.paint_quad(gpui::fill(bounds, tint));
                    }
                    let overridden_live = entity.read(cx).device_automation_read_selection(target)
                        == Some(hex_project::AutomationReadSelection::Base);
                    let color: gpui::Hsla = if overridden_live {
                        gpui::Hsla::from(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .opacity(0.65)
                    } else {
                        rgb(theme::color_in(active_theme, theme::PaletteRole::Secondary)).into()
                    };
                    let highlight =
                        gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Primary)));
                    let outline = rgb(active_theme.color(theme::PaletteRole::Surface));
                    let paint_node = |window: &mut Window,
                                      position: Point<Pixels>,
                                      radius: Pixels,
                                      fill: gpui::Hsla| {
                        window.paint_quad(gpui::quad(
                            Bounds::new(
                                point(position.x - radius, position.y - radius),
                                size(radius * 2., radius * 2.),
                            ),
                            radius,
                            fill,
                            px(1.),
                            outline,
                            gpui::BorderStyle::Solid,
                        ));
                    };
                    let lanes = &entity.read(cx).tracks.automation_view.devices;
                    let lane = group::Lane::Device(target);
                    lanes.group.register(lane, hit_bounds);
                    let grouped = lanes.group.range(lane);
                    let all_points = lanes.points_ref(&project, target);
                    let active_transform = lanes
                        .transform_draft
                        .as_ref()
                        .filter(|draft| draft.target == target && draft.revision == revision);
                    let final_lane = lanes.final_lane(&project, target);
                    let project_points = |all_points: &[AutomationPoint],
                                          section: &std::ops::Range<u64>,
                                          selected: Option<&Selection>,
                                          scale: f32| {
                        let range = super::super::plot_geometry::visible_range(
                            all_points,
                            section.start,
                            section.end,
                            |point| frame(point.beat),
                        );
                        let first_index = range.start;
                        let points = all_points.get(range).unwrap_or_default();
                        let has_curved = points
                            .iter()
                            .any(|p| p.outgoing.curve_tension_millis() != 0);
                        if !has_curved {
                            super::super::plot_geometry::reduce(
                                points.iter().enumerate().filter_map(|(index, value)| {
                                    let position = xy(value.beat, value.value.get())?;
                                    Some(super::super::plot_geometry::PlotPoint {
                                        x: f32::from(position.x),
                                        y: f32::from(position.y),
                                        step: value.outgoing == AutomationInterpolation::Step,
                                        selected: grouped.is_some_and(|(start, end)| {
                                            start <= value.beat && value.beat < end
                                        }) || selected.is_some_and(|selected| {
                                            selected.contains(
                                                target,
                                                PointKey::at(all_points, first_index + index),
                                            )
                                        }),
                                    })
                                }),
                                entry.is_discrete(),
                                scale,
                            )
                        } else {
                            super::super::plot_geometry::reduce_curved(
                                points.iter().enumerate().filter_map(|(index, value)| {
                                    let position = xy(value.beat, value.value.get())?;
                                    let tension = match value.outgoing {
                                        AutomationInterpolation::Curve(t) => t,
                                        _ => hex_project::CurveTension::LINEAR,
                                    };
                                    Some(super::super::plot_geometry::CurvedPlotPoint {
                                        x: f32::from(position.x),
                                        y: f32::from(position.y),
                                        step: value.outgoing == AutomationInterpolation::Step,
                                        tension,
                                        selected: grouped.is_some_and(|(start, end)| {
                                            start <= value.beat && value.beat < end
                                        }) || selected.is_some_and(|selected| {
                                            selected.contains(
                                                target,
                                                PointKey::at(all_points, first_index + index),
                                            )
                                        }),
                                    })
                                }),
                                entry.is_discrete(),
                                super::super::plot_geometry::CurvePlotContext {
                                    vis_left: rect[0],
                                    vis_right: rect[0] + rect[2],
                                    scale,
                                },
                            )
                        }
                    };
                    // Both ends hold their value to the edges of the lane.
                    let edge_to_edge = |line: &[(f32, f32)]| {
                        super::super::plot_geometry::hold_ends(line, rect[0], rect[0] + rect[2])
                    };
                    let stroke = |line: &[(f32, f32)], width: f32| {
                        let mut path = PathBuilder::stroke(px(width));
                        let mut line = line.iter().map(|&(x, y)| point(px(x), px(y)));
                        if let Some(first) = line.next() {
                            path.move_to(first);
                        }
                        for next in line {
                            path.line_to(next);
                        }
                        path.build()
                    };
                    // With tracks inside changing this control, the bold line is what
                    // plays, the thin one stays editable, and the shade is the change.
                    if let Some(lane) = final_lane.as_deref() {
                        let section = viewport.start..viewport.end().unwrap_or(u64::MAX);
                        let accent = gpui::Hsla::from(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Secondary,
                        )));
                        let scale = window.scale_factor();
                        let heard =
                            edge_to_edge(&project_points(&lane.points, &section, None, scale).line);
                        let mut own =
                            edge_to_edge(&project_points(all_points, &section, None, scale).line);
                        if own.is_empty() {
                            own = vec![(rect[0], y(base)), (rect[0] + rect[2], y(base))];
                        }
                        if recorded_spans(&project, target).is_empty() {
                            let mut shade = PathBuilder::fill();
                            let outline = heard.iter().chain(own.iter().rev());
                            for (index, &(x, y)) in outline.enumerate() {
                                let vertex = point(px(x), px(y));
                                if index == 0 {
                                    shade.move_to(vertex);
                                } else {
                                    shade.line_to(vertex);
                                }
                            }
                            shade.close();
                            if let Ok(shade) = shade.build() {
                                window.paint_path(shade, accent.opacity(0.24));
                            }
                        }
                        if let Ok(path) = stroke(&heard, 2.5) {
                            window.paint_path(path, accent);
                        }
                        #[cfg(all(test, feature = "ui-test-support"))]
                        if let Some(&(first_x, first_y)) = heard.first() {
                            let mut extent =
                                Bounds::new(point(px(first_x), px(first_y)), size(px(0.), px(0.)));
                            for &(x, y) in &heard {
                                extent = extent
                                    .union(&Bounds::new(point(px(x), px(y)), size(px(0.), px(0.))));
                            }
                            window.record_debug_bounds("automation-final-curve", extent);
                        }
                    }
                    let line_color = if final_lane.is_some() {
                        color.opacity(0.55)
                    } else {
                        color
                    };
                    let paint_curve = |all_points: &[AutomationPoint],
                                       section: std::ops::Range<u64>,
                                       original: bool,
                                       window: &mut Window| {
                        let paths = project_points(
                            all_points,
                            &section,
                            lanes.selected.as_ref().filter(|_| !original),
                            window.scale_factor(),
                        );
                        if !paths.line.is_empty() {
                            if let Ok(path) = stroke(&edge_to_edge(&paths.line), 1.5) {
                                if original {
                                    window.paint_path(path, color.opacity(0.35));
                                    #[cfg(all(test, feature = "ui-test-support"))]
                                    if let Some(&(x, y)) = paths.line.first() {
                                        let mut extent =
                                            Bounds::new(point(px(x), px(y)), size(px(0.), px(0.)));
                                        for &(x, y) in &paths.line {
                                            extent = extent.union(&Bounds::new(
                                                point(px(x), px(y)),
                                                size(px(0.), px(0.)),
                                            ));
                                        }
                                        window.record_debug_bounds(
                                            "automation-original-curve",
                                            extent,
                                        );
                                    }
                                } else {
                                    window.paint_path(path, line_color);
                                }
                            }
                            if original {
                                return;
                            }
                            for &(x, y, selected) in &paths.markers {
                                let position = point(px(x), px(y));
                                if !bounds.contains(&position) {
                                    continue;
                                }
                                if selected {
                                    paint_node(window, position, px(4.), highlight);
                                } else {
                                    paint_node(window, position, px(3.5), color);
                                }
                            }
                        } else {
                            let y = y(base);
                            for (dash_x, dash_w) in
                                super::super::plot_geometry::dashed_baseline_segments(
                                    x(section.start),
                                    x(section.end),
                                    rect[0],
                                    rect[2],
                                )
                            {
                                window.paint_quad(gpui::fill(
                                    Bounds::new(
                                        point(px(dash_x), px(y - 0.5)),
                                        size(px(dash_w), px(1.0)),
                                    ),
                                    line_color,
                                ));
                            }
                        }
                    };
                    // Restrict the original stroke to the captured selection. The enclosing
                    // section mask still protects recorded spans and the visible lane.
                    let paint_base = |section: std::ops::Range<u64>, window: &mut Window| {
                        if let Some(draft) = active_transform {
                            let range = draft.original_range();
                            let original = draft.snapshot.initial_points();
                            if !original.is_empty()
                                && let (Some(start), Some(end)) =
                                    (frame(range.start), frame(range.end))
                            {
                                let start = start.max(section.start);
                                let end = end.min(section.end);
                                if start < end {
                                    let mask = Bounds::new(
                                        point(px(x(start)), bounds.origin.y),
                                        size(px(x(end) - x(start)), bounds.size.height),
                                    );
                                    window.with_content_mask(
                                        Some(gpui::ContentMask { bounds: mask }),
                                        |window| {
                                            paint_curve(original, start..end, true, window);
                                        },
                                    );
                                }
                            }
                        }
                        paint_curve(all_points, section, false, window);
                    };
                    let recorded = recorded_spans(&project, target);
                    let visible = viewport.start..viewport.end().unwrap_or(u64::MAX);
                    if recorded.is_empty() {
                        paint_base(visible, window);
                    } else {
                        super::super::plot_geometry::visible_sections(
                            recorded,
                            visible,
                            frame,
                            |section, span| {
                                let start = x(section.start);
                                let end = x(section.end);
                                if end <= start {
                                    return;
                                }
                                let clip = Bounds::new(
                                    point(px(start), bounds.origin.y),
                                    size(px(end - start), bounds.size.height),
                                );
                                window.with_content_mask(
                                    Some(gpui::ContentMask { bounds: clip }),
                                    |window| {
                                        let Some(span) = span else {
                                            paint_base(section, window);
                                            return;
                                        };
                                        let mut knots = super::super::plot_geometry::recorded_knots(
                                            span, section, frame,
                                        );
                                        let Some((at, value)) = knots.next() else {
                                            return;
                                        };
                                        let mut held = y(value.get());
                                        let mut path = PathBuilder::stroke(px(1.5));
                                        path.move_to(point(px(x(at)), px(held)));
                                        for (at, value) in knots {
                                            let at = px(x(at));
                                            path.line_to(point(at, px(held)));
                                            held = y(value.get());
                                            path.line_to(point(at, px(held)));
                                        }
                                        path.line_to(point(px(end), px(held)));
                                        if let Ok(path) = path.build() {
                                            window.paint_path(path, color);
                                        }
                                    },
                                );
                            },
                        );
                    }
                    let recording = rgb(0xffffff);
                    if has_segments && let Ok(path) = trace.build() {
                        window.paint_path(path, recording);
                    }
                    if let Some((frame, value)) =
                        tip.filter(|(frame, _)| viewport.fraction(*frame).is_some())
                    {
                        window.paint_quad(gpui::fill(
                            Bounds::new(
                                point(px(x(frame) - 2.0), px(y(value) - 2.0)),
                                size(px(4.0), px(4.0)),
                            ),
                            recording,
                        ));
                    }
                    {
                        let view = entity.read(cx);
                        let marquee = view.tracks.automation_view.devices.marquee.as_ref().filter(
                            |marquee| marquee.target == target && marquee.revision == revision,
                        );
                        let active_range = active_transform
                            .map(|draft| draft.active_range)
                            .or_else(|| lanes.range.filter(|range| range.target == target));
                        if let Some((start, end)) =
                            grouped.or_else(|| active_range.map(|r| (r.start, r.end)))
                            && let (Some(start), Some(end)) = (frame(start), frame(end))
                        {
                            group::paint_band(bounds, x(start), x(end), active_theme, window);
                            if lanes.marquee.is_none() && view.tracks.gain_lane.marquee.is_none() {
                                lanes.group.paint_handles(
                                    lane,
                                    bounds,
                                    [x(start), x(end)],
                                    window,
                                    entity.entity_id(),
                                    active_theme,
                                );
                            }
                        }
                        let mouse = window.mouse_position();
                        let pos = [f32::from(mouse.x), f32::from(mouse.y)];
                        let alt_held = window.modifiers().alt;
                        // Draw the eight transform handles around the selected time range.
                        let mut hovered_transform_handle = None;
                        if let Some(range) = active_range
                            && range.end > range.start
                            && !entry.is_discrete()
                            && recorded.is_empty()
                            && marquee.is_none()
                            && let (Some(start), Some(end)) = (frame(range.start), frame(range.end))
                            && let Some(box_geom) = match active_transform {
                                Some(draft) => draft.box_geometry(x(start), x(end), rect),
                                None => transform_box::BoxGeometry::resting(x(start), x(end), rect),
                            }
                        {
                            let primary: gpui::Hsla =
                                rgb(theme::color_in(active_theme, theme::PaletteRole::Primary))
                                    .into();
                            let surface: gpui::Hsla =
                                rgb(theme::color_in(active_theme, theme::PaletteRole::Surface))
                                    .into();
                            let border_color = if active_transform.is_some() {
                                primary
                            } else {
                                color
                            };
                            let mut cage = PathBuilder::stroke(px(1.0));
                            cage.move_to(point(px(box_geom.x_left), px(box_geom.y_top_left)));
                            cage.line_to(point(px(box_geom.x_right), px(box_geom.y_top_right)));
                            cage.line_to(point(px(box_geom.x_right), px(box_geom.y_bottom_right)));
                            cage.line_to(point(px(box_geom.x_left), px(box_geom.y_bottom_left)));
                            cage.line_to(point(px(box_geom.x_left), px(box_geom.y_top_left)));
                            if let Ok(cage) = cage.build() {
                                window.paint_path(cage, border_color);
                            }
                            let highlighted = if let Some(draft) = active_transform {
                                Some(draft.handle)
                            } else if hit_bounds.contains(&mouse)
                                && !alt_held
                                && !view.edit_pending()
                                && !lanes.pointer_active()
                                && lanes.pending.is_none()
                            {
                                hovered_transform_handle = box_geom.hit_test(pos, rect);
                                hovered_transform_handle
                            } else {
                                None
                            };
                            let show_center = box_geom.show_center_horizontal();
                            for handle in transform_box::Handle::ALL {
                                if !show_center
                                    && matches!(
                                        handle,
                                        transform_box::Handle::TopCenter
                                            | transform_box::Handle::BottomCenter
                                    )
                                {
                                    continue;
                                }
                                let [hx, hy] = box_geom.handle_position(handle);
                                if hx < rect[0] - transform_box::HANDLE_HALF_SIZE
                                    || hx > rect[0] + rect[2] + transform_box::HANDLE_HALF_SIZE
                                {
                                    continue;
                                }
                                let is_hot = highlighted == Some(handle);
                                let half = if is_hot {
                                    transform_box::HANDLE_HALF_SIZE + 0.5
                                } else {
                                    transform_box::HANDLE_HALF_SIZE
                                };
                                let quad_bounds = Bounds::new(
                                    point(px(hx - half), px(hy - half)),
                                    size(px(half * 2.0), px(half * 2.0)),
                                );
                                window.paint_quad(gpui::quad(
                                    quad_bounds,
                                    px(1.0),
                                    if is_hot { primary } else { surface },
                                    px(1.5),
                                    if is_hot { primary } else { color },
                                    gpui::BorderStyle::Solid,
                                ));
                            }
                        }
                        if hit_bounds.contains(&mouse)
                            && recorded.is_empty()
                            && !view.edit_pending()
                            && !lanes.pointer_active()
                            && lanes.pending.is_none()
                            && hovered_transform_handle.is_none()
                        {
                            if let Some(index) = super::geometry::node_hit(
                                &project, &entry, all_points, viewport, rect, pos,
                            ) && let Some([x, y]) =
                                point_position(&project, &entry, viewport, rect, &all_points[index])
                            {
                                paint_node(window, point(px(x), px(y)), px(4.5), highlight);
                            } else if alt_held {
                                if let Some((segment_index, position)) = curve_segment_hit(
                                    &project, &entry, all_points, viewport, rect, pos,
                                ) {
                                    let primary = rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Primary,
                                    ));
                                    if let (Some(left), Some(right)) = (
                                        all_points.get(segment_index),
                                        all_points.get(segment_index + 1),
                                    ) && let (Some(left_f), Some(right_f)) =
                                        (frame(left.beat), frame(right.beat))
                                    {
                                        let lx = x(left_f);
                                        let rx = x(right_f);
                                        let ly = y(left.value.get());
                                        let ry = y(right.value.get());
                                        let tension = match left.outgoing {
                                            AutomationInterpolation::Curve(t) => t,
                                            _ => hex_project::CurveTension::LINEAR,
                                        };
                                        let mut seg = PathBuilder::stroke(px(2.5));
                                        seg.move_to(point(px(lx), px(ly)));
                                        super::super::plot_geometry::sample_bend(
                                            (lx, ly),
                                            (rx, ry),
                                            tension,
                                            super::super::plot_geometry::CurvePlotContext {
                                                vis_left: rect[0],
                                                vis_right: rect[0] + rect[2],
                                                scale: window.scale_factor(),
                                            },
                                            |sx, sy| seg.line_to(point(px(sx), px(sy))),
                                        );
                                        seg.line_to(point(px(rx), px(ry)));
                                        if let Ok(seg) = seg.build() {
                                            window.paint_path(seg, primary);
                                        }
                                    }
                                    if bounds.contains(&position) {
                                        let radius = px(4.0);
                                        let ring = Bounds::new(
                                            point(position.x - radius, position.y - radius),
                                            size(radius * 2.0, radius * 2.0),
                                        );
                                        window.paint_quad(gpui::quad(
                                            ring,
                                            radius,
                                            gpui::transparent_black(),
                                            px(1.5),
                                            primary,
                                            gpui::BorderStyle::Solid,
                                        ));
                                    }
                                }
                            } else if all_points.len()
                                < hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE
                                && let Some(preview) = curve_insertion(
                                    &project,
                                    &entry,
                                    all_points,
                                    view.timeline_nav
                                        .snap_grid
                                        .with_platform_modifier(window.modifiers().secondary()),
                                    viewport,
                                    rect,
                                    pos,
                                )
                                && let Some(position) = xy(preview.beat, preview.value.get())
                                && bounds.contains(&position)
                            {
                                let radius = px(2.5);
                                let dot = Bounds::new(
                                    point(position.x - radius, position.y - radius),
                                    size(radius * 2.0, radius * 2.0),
                                );
                                window.paint_quad(gpui::fill(dot, color).corner_radii(radius));
                            }
                        }
                        let active_curve_draft = view
                            .tracks
                            .automation_view
                            .devices
                            .curve_draft
                            .as_ref()
                            .is_some_and(|draft| {
                                draft.target == target && draft.revision == revision
                            });
                        let active_draft = view
                            .tracks
                            .automation_view
                            .devices
                            .draft
                            .as_ref()
                            .filter(|draft| draft.target == target && draft.revision == revision);
                        let mut hide_cursor = false;
                        if let Some(draft) = active_draft
                            && let Some(snap) = draft.snap
                        {
                            let dragged_pos =
                                point_position(&project, &entry, viewport, rect, &draft.point);
                            hide_cursor = paint_snap_feedback(
                                bounds,
                                snap.cursor,
                                dragged_pos,
                                snap.target.map(|hovered| hovered.position),
                                window,
                                active_theme,
                            );
                        }
                        if (marquee.is_some()
                            || active_curve_draft
                            || active_transform.is_some()
                            || active_draft.is_some())
                            && view.project_generation == target.generation
                            && view.focus.is_focused(window)
                            && view.tracks.automation_view.enabled
                        {
                            window.renew_pointer_capture(
                                entity.entity_id(),
                                if let Some(draft) = active_transform {
                                    draft.handle.cursor()
                                } else if active_curve_draft {
                                    gpui::CursorStyle::ResizeUpDown
                                } else if hide_cursor {
                                    gpui::CursorStyle::Hidden
                                } else {
                                    gpui::CursorStyle::Arrow
                                },
                            );
                        }
                    }
                    let dragging = lanes.pointer_active();
                    let hovered = hit_bounds.contains(&window.mouse_position());
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                        if !dragging
                            && phase.capture()
                            && (hovered || hit_bounds.contains(&event.position))
                        {
                            window.refresh();
                        }
                    });
                    let owner = entity.clone();
                    let entry = entry.clone();
                    let generation = target.generation;
                    let reenable_bounds_hit = std::rc::Rc::clone(&reenable_bounds_hit);
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture() {
                            return;
                        }
                        if event.button == MouseButton::Left
                            && hit_bounds.contains(&event.position)
                            && reenable_bounds_hit
                                .get()
                                .is_some_and(|bounds| bounds.contains(&event.position))
                        {
                            owner.update(cx, |view, cx| {
                                view.reenable_device_automation(Some(target), cx);
                            });
                            cx.stop_propagation();
                            return;
                        }
                        if !crate::editor::arrangement::bounds_or_leading_buffer_contains(
                            hit_bounds,
                            event.position,
                        ) {
                            return;
                        }
                        if event.button == MouseButton::Right {
                            owner.update(cx, |view, cx| {
                                let Some(state) = view.state.as_ref().filter(|state| {
                                    state.revision == revision
                                        && generation == view.project_generation
                                }) else {
                                    return;
                                };
                                let lanes = &mut view.tracks.automation_view.devices;
                                if lanes.pointer_active()
                                    || lanes.pending.is_some()
                                    || lanes.read_pending.is_some()
                                {
                                    return;
                                }
                                let points = lanes.points_ref(&state.project, target);
                                let pos =
                                    [f32::from(event.position.x), f32::from(event.position.y)];
                                if let Some(index) = super::geometry::node_hit(
                                    &state.project,
                                    &entry,
                                    points,
                                    viewport,
                                    rect,
                                    pos,
                                ) {
                                    let key = PointKey::at(points, index);
                                    if !lanes
                                        .selected
                                        .as_ref()
                                        .is_some_and(|s| s.contains(target, key))
                                    {
                                        lanes.selected = Some(Selection::one(target, key));
                                        lanes.range = None;
                                        lanes.group.span = None;
                                    }
                                    view.focus.focus(window);
                                }
                                view.open_lane_options(target, event.position, main, window, cx)
                            });
                            cx.stop_propagation();
                            return;
                        }
                        if event.button != MouseButton::Left {
                            return;
                        }
                        let accepted = owner.update(cx, |view, cx| {
                            if generation != view.project_generation
                                || view
                                    .state
                                    .as_ref()
                                    .is_none_or(|state| state.revision != revision)
                            {
                                return false;
                            }
                            view.begin_device_automation_pointer(
                                &entry, viewport, rect, event, window, cx,
                            )
                        });
                        if accepted {
                            cx.stop_propagation();
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
        // Unpainted locator inside the same insets as the dotted stroke.
        .when(dotted, |plot| {
            plot.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(inset))
                    .bottom(px(inset))
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .h(px(0.0))
                            .top(gpui::relative(1.0 - base_display.clamp(0.0, 1.0)))
                            .debug_selector(move || {
                                format!(
                                    "automation-dotted-{}-{}-{main}",
                                    target.device.value(),
                                    target.key()
                                )
                            }),
                    ),
            )
        })
        .when(main, |plot| {
            let text: gpui::SharedString = if overridden {
                format!("preview · {label} · overridden").into()
            } else {
                format!("preview · {label}").into()
            };
            plot.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(3.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_xs()
                    .when(overridden, |row| {
                        let reenable_bounds = std::rc::Rc::clone(&reenable_bounds);
                        row.child(
                            super::reenable_lane_button(
                                active_theme,
                                gpui::SharedString::from(format!(
                                    "automation-reenable-{}-{}-main",
                                    target.device.value(),
                                    target.key()
                                )),
                            )
                            .relative()
                            .child(
                                canvas(
                                    move |bounds, _, _| {
                                        reenable_bounds.set(Some(bounds));
                                    },
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            ),
                        )
                    })
                    .child(theme::text(text)),
            )
        })
}
