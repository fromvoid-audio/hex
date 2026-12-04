//! Visible-lane composition and pointer projection; canonical edits stay on the
//! worker. Outer track list geometry includes lane space, never stretches clips.
use super::super::viewport::Viewport;
use super::*;
use crate::theme;
use gpui::{
    Bounds, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, canvas,
    div, point, prelude::*, px, rgb, size,
};

fn lane_button(
    label: &'static str,
    tooltip: &'static str,
    id: SharedString,
) -> gpui::Stateful<Div> {
    hex_widgets::action(theme::text(label), theme::action_style())
        .id(id)
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Help,
                description: tooltip.into(),
            })
            .into()
        })
}

pub(in crate::editor) fn overlay(
    view: &mut EditorView,
    state: &ViewState,
    owner: Owner,
    viewport: Viewport,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    if !view.automation_view.enabled {
        return None;
    }
    let entry = view
        .automation_view
        .devices
        .main
        .iter()
        .find(|entry| entry.target.owner == owner)?
        .clone();
    Some(
        plot(view, state, entry, viewport, true, cx)
            .absolute()
            .inset_0(),
    )
}

pub(super) fn visible_lane_window(
    top: f32,
    mask_top: f32,
    mask_bottom: f32,
    count: usize,
) -> std::ops::Range<usize> {
    if count == 0 || !top.is_finite() || !mask_top.is_finite() || !mask_bottom.is_finite() {
        return 0..0;
    }
    let first = ((mask_top - top) / LANE_HEIGHT).floor().max(0.0) as usize;
    let end = ((mask_bottom - top) / LANE_HEIGHT).ceil().max(0.0) as usize;
    first.saturating_sub(1).min(count)..end.saturating_add(1).min(count)
}

/// Reconcile visible automation lane windows before GPUI's `List` borrows `track_scroll.list`.
pub(in crate::editor) fn reconcile_visible_windows(view: &mut EditorView) {
    if !view.automation_view.enabled || view.automation_view.devices.extra.is_empty() {
        return;
    }
    let Some(state) = view.state.as_ref() else {
        return;
    };
    let viewport = view.track_scroll.list.viewport_bounds();
    if f32::from(viewport.size.height) <= 0.0 {
        return;
    }
    let mask_top = f32::from(viewport.origin.y);
    let mask_bottom = f32::from(viewport.bottom());
    let mut updates = Vec::new();
    for (track_index, track) in state.project.tracks().iter().enumerate() {
        let track_id = track.id();
        let owner = Owner::Track(track_id);
        let count = view
            .automation_view
            .devices
            .extra
            .iter()
            .filter(|entry| entry.target.owner == owner)
            .count();
        if count == 0 {
            continue;
        }
        let Some(item_bounds) = view.track_scroll.list.bounds_for_item(track_index) else {
            continue;
        };
        let lanes_top = f32::from(item_bounds.origin.y) + view.track_body_height(track_id);
        updates.push((
            owner,
            visible_lane_window(lanes_top, mask_top, mask_bottom, count),
        ));
    }
    for (owner, visible) in updates {
        let _ = store_visible_window(&mut view.automation_view.devices.windows, owner, visible);
    }
}

fn store_visible_window(
    windows: &mut Vec<(Owner, std::ops::Range<usize>)>,
    owner: Owner,
    visible: std::ops::Range<usize>,
) -> bool {
    if let Some((_, old)) = windows.iter_mut().find(|(key, _)| *key == owner) {
        if *old != visible {
            *old = visible;
            return true;
        }
        false
    } else {
        windows.push((owner, visible));
        true
    }
}

pub(in crate::editor) fn rows(
    view: &mut EditorView,
    state: &ViewState,
    owner: Owner,
    viewport: Viewport,
    cx: &mut Context<EditorView>,
) -> Div {
    if !view.automation_view.enabled {
        return div();
    }
    let count = view
        .automation_view
        .devices
        .extra
        .iter()
        .filter(|entry| entry.target.owner == owner)
        .count();
    if count == 0 {
        return div();
    }
    let range = view
        .automation_view
        .devices
        .windows
        .iter()
        .find(|(key, _)| *key == owner)
        .map(|(_, range)| range.clone())
        .unwrap_or(0..count.min(8));
    let rendered_range = range.clone();
    let entries: Vec<_> = view
        .automation_view
        .devices
        .extra
        .iter()
        .filter(|entry| entry.target.owner == owner)
        .enumerate()
        .skip(range.start)
        .take(range.end.saturating_sub(range.start))
        .map(|(index, entry)| (index, entry.clone()))
        .collect();
    let entity = cx.entity().downgrade();
    let mut body = div()
        .w_full()
        .h(px(count as f32 * LANE_HEIGHT))
        .flex_shrink_0()
        .relative()
        .child(
            canvas(
                |_, _, _| (),
                move |bounds: Bounds<Pixels>, _, window, cx| {
                    let mask = window.content_mask().bounds;
                    let visible = visible_lane_window(
                        f32::from(bounds.origin.y),
                        f32::from(mask.origin.y),
                        f32::from(mask.bottom()),
                        count,
                    );
                    if visible == rendered_range {
                        return;
                    }
                    // Never mutate GPUI entity state or call `cx.notify()` inside
                    // paint; defer reconciliation until after the current frame.
                    let entity = entity.clone();
                    cx.defer(move |cx| {
                        let _ = entity.update(cx, |view, cx| {
                            if store_visible_window(
                                &mut view.automation_view.devices.windows,
                                owner,
                                visible,
                            ) {
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .absolute()
            .inset_0(),
        );
    for (index, entry) in entries {
        let target = entry.target;
        let live = view.live_device_automation_base(&entry);
        // Readout: the held point, else a single selected point, else the base.
        let lanes = &view.automation_view.devices;
        let value = lanes
            .draft
            .as_ref()
            .filter(|draft| draft.target == target)
            .map(|draft| draft.point)
            .or_else(|| {
                lanes
                    .selected
                    .as_ref()
                    .filter(|selected| selected.target == target)
                    .and_then(|selected| {
                        let [key] = selected.keys.as_slice() else {
                            return None;
                        };
                        let points = lanes.points_ref(&state.project, target);
                        let index = points.partition_point(|point| point.beat < key.beat)
                            + usize::from(key.second);
                        points
                            .get(index)
                            .copied()
                            .filter(|point| point.beat == key.beat)
                    })
            })
            .map_or(live, |point| point.value.get());
        let overridden = view.device_automation_read_selection(target)
            == Some(hex_project::AutomationReadSelection::Base);
        let name = format!(
            "{} · {}{}",
            entry.label,
            entry.format(value),
            if overridden { " · overridden" } else { "" }
        );
        let header = div()
            .w(px(view.track_header_width()))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .px(px(3.0))
            .text_xs()
            .border_l_1()
            .border_color(rgb(theme::color(theme::PaletteRole::Border)))
            .child(div().truncate().h(px(22.0)).child(theme::text(name)))
            .child(
                div()
                    .flex()
                    .gap(px(2.0))
                    .child(
                        lane_button(
                            "…",
                            "automation lane options",
                            gpui::SharedString::from(format!(
                                "automation-options-{}-{}",
                                target.device.value(),
                                target.key()
                            )),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                view.open_lane_options(target, event.position, false, window, cx);
                            }),
                        ),
                    )
                    .child(
                        lane_button(
                            "×",
                            "hide lane · keep automation",
                            gpui::SharedString::from(format!(
                                "automation-hide-{}-{}",
                                target.device.value(),
                                target.key()
                            )),
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.automation_menu_action(Action::Hide(target), window, cx)
                            },
                        )),
                    ),
            );
        body = body.child(
            div()
                .absolute()
                .top(px(index as f32 * LANE_HEIGHT))
                .w_full()
                .h(px(LANE_HEIGHT))
                .flex()
                .debug_selector(move || {
                    format!("automation-lane-{}-{}", target.device.value(), target.key())
                })
                .border_t_1()
                .border_color(rgb(theme::color(theme::PaletteRole::Border)))
                .bg(rgb(theme::color(theme::PaletteRole::Surface)))
                .child(plot(view, state, entry, viewport, false, cx))
                .child(header),
        );
    }
    body
}

fn recorded_spans(project: &Project, target: Target) -> &[hex_project::DeviceAutomationTouchSpan] {
    target
        .identity_current(project, target.generation)
        .and_then(|device| device.automation_target(target.kind))
        .map_or(&[], |lane| lane.touch.as_slice())
}

fn plot(
    view: &mut EditorView,
    state: &ViewState,
    mut entry: Entry,
    viewport: Viewport,
    main: bool,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let target = entry.target;
    // The paint closure re-borrows the displayed lane at paint time, so render
    // neither copies nor traverses its points (#4097).
    let dotted = recorded_spans(&state.project, target).is_empty()
        && view
            .automation_view
            .devices
            .points_ref(&state.project, target)
            .is_empty();
    let project = state.project.clone();
    let revision = state.revision;
    entry.base = view.live_device_automation_base(&entry);
    let base = entry.base;
    let base_display = entry.display_position(base);
    let entity = cx.entity();
    let label = entry.label.clone();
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
                    let rect = [
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    ];
                    if rect[2] <= 0.0 || rect[3] <= 0.0 {
                        return;
                    }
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
                    let color = rgb(theme::color(theme::PaletteRole::Secondary));
                    let lanes = &entity.read(cx).automation_view.devices;
                    let all_points = lanes.points_ref(&project, target);
                    let paint_base = |section: std::ops::Range<u64>, window: &mut Window| {
                        let range = super::plot_geometry::visible_range(
                            all_points,
                            section.start,
                            section.end,
                            |point| frame(point.beat),
                        );
                        let first_index = range.start;
                        let points = all_points.get(range).unwrap_or_default();
                        if !points.is_empty() {
                            let selected = lanes.selected.as_ref();
                            let has_curved = points
                                .iter()
                                .any(|p| matches!(p.outgoing, AutomationInterpolation::Curve(_)));
                            let paths = if entry.is_display_linear() && !has_curved {
                                super::plot_geometry::reduce(
                                    points.iter().enumerate().filter_map(|(index, value)| {
                                        let position = xy(value.beat, value.value.get())?;
                                        Some(super::plot_geometry::PlotPoint {
                                            x: f32::from(position.x),
                                            y: f32::from(position.y),
                                            step: value.outgoing == AutomationInterpolation::Step,
                                            selected: selected.is_some_and(|selected| {
                                                selected.contains(
                                                    target,
                                                    PointKey::at(all_points, first_index + index),
                                                )
                                            }),
                                        })
                                    }),
                                    entry.is_discrete(),
                                    window.scale_factor(),
                                )
                            } else {
                                super::plot_geometry::reduce_curved(
                                    points.iter().enumerate().filter_map(|(index, value)| {
                                        let canonical = value.value.get();
                                        let position = xy(value.beat, canonical)?;
                                        let tension = match value.outgoing {
                                            AutomationInterpolation::Curve(t) => t,
                                            _ => hex_project::CurveTension::LINEAR,
                                        };
                                        Some(super::plot_geometry::CurvedPlotPoint {
                                            x: f32::from(position.x),
                                            canonical,
                                            y: f32::from(position.y),
                                            step: value.outgoing == AutomationInterpolation::Step,
                                            tension,
                                            selected: selected.is_some_and(|selected| {
                                                selected.contains(
                                                    target,
                                                    PointKey::at(all_points, first_index + index),
                                                )
                                            }),
                                        })
                                    }),
                                    entry.is_discrete(),
                                    window.scale_factor(),
                                    rect[0],
                                    rect[0] + rect[2],
                                    entry.bipolar_zero_canonical(),
                                    y,
                                )
                            };
                            let mut path = PathBuilder::stroke(px(1.5));
                            if let Some(&(first_x, first_y)) = paths.line.first() {
                                if first_x > rect[0] {
                                    path.move_to(point(px(rect[0]), px(first_y)));
                                    path.line_to(point(px(first_x), px(first_y)));
                                } else {
                                    path.move_to(point(px(first_x), px(first_y)));
                                }
                                for &(x, y) in &paths.line[1..] {
                                    path.line_to(point(px(x), px(y)));
                                }
                                if let Some(&(last_x, last_y)) = paths.line.last()
                                    && last_x < rect[0] + rect[2]
                                {
                                    path.line_to(point(px(rect[0] + rect[2]), px(last_y)));
                                }
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color);
                            }
                            for &(x, y, selected) in &paths.markers {
                                let position = point(px(x), px(y));
                                if !bounds.contains(&position) {
                                    continue;
                                }
                                let thickness = if selected { 3.0 } else { 2.0 };
                                window.paint_quad(gpui::fill(
                                    Bounds::new(
                                        point(
                                            position.x - px(2.0),
                                            position.y - px(thickness * 0.5),
                                        ),
                                        size(px(4.0), px(thickness)),
                                    ),
                                    color,
                                ));
                            }
                        } else {
                            let y = y(base);
                            for (dash_x, dash_w) in super::plot_geometry::dashed_baseline_segments(
                                x(section.start),
                                x(section.end),
                                rect[0],
                                rect[2],
                            ) {
                                window.paint_quad(gpui::fill(
                                    Bounds::new(
                                        point(px(dash_x), px(y - 0.5)),
                                        size(px(dash_w), px(1.0)),
                                    ),
                                    color,
                                ));
                            }
                        }
                    };
                    let recorded = recorded_spans(&project, target);
                    let visible = viewport.start..viewport.end().unwrap_or(u64::MAX);
                    if recorded.is_empty() {
                        paint_base(visible, window);
                    } else {
                        super::plot_geometry::visible_sections(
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
                                        let mut knots = super::plot_geometry::recorded_knots(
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
                    {
                        let view = entity.read(cx);
                        let marquee =
                            view.automation_view
                                .devices
                                .marquee
                                .as_ref()
                                .filter(|marquee| {
                                    marquee.target == target && marquee.revision == revision
                                });
                        let active_transform = view
                            .automation_view
                            .devices
                            .transform_draft
                            .as_ref()
                            .filter(|draft| draft.target == target && draft.revision == revision);
                        let active_range = active_transform
                            .map(|draft| draft.active_range)
                            .or_else(|| lanes.range.filter(|range| range.target == target));
                        if let Some(range) = active_range
                            && let (Some(start), Some(end)) = (frame(range.start), frame(range.end))
                            && let Some(mut band) = hex_widgets::Marquee::new([x(start), rect[1]])
                        {
                            band.update([x(end), rect[1] + rect[3]]);
                            band.paint(bounds, theme::color(theme::PaletteRole::Secondary), window);
                        }
                        let mouse = window.mouse_position();
                        let pos = [f32::from(mouse.x), f32::from(mouse.y)];
                        let alt_held = window.modifiers().alt;
                        // Paint Ableton-style 8-handle transformation box over active time range.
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
                            let primary = rgb(theme::color(theme::PaletteRole::Primary));
                            let surface = rgb(theme::color(theme::PaletteRole::Surface));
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
                            } else if bounds.contains(&mouse)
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
                        if bounds.contains(&mouse)
                            && recorded.is_empty()
                            && !view.edit_pending()
                            && !lanes.pointer_active()
                            && lanes.pending.is_none()
                            && hovered_transform_handle.is_none()
                        {
                            if alt_held {
                                if let Some((segment_index, position)) = curve_segment_hit(
                                    &project, &entry, all_points, viewport, rect, pos,
                                ) {
                                    let primary = rgb(theme::color(theme::PaletteRole::Primary));
                                    if let (Some(left), Some(right)) = (
                                        all_points.get(segment_index),
                                        all_points.get(segment_index + 1),
                                    ) && let (Some(left_f), Some(right_f)) =
                                        (frame(left.beat), frame(right.beat))
                                    {
                                        let lx = x(left_f);
                                        let rx = x(right_f);
                                        let lc = left.value.get();
                                        let rc = right.value.get();
                                        let tension = match left.outgoing {
                                            AutomationInterpolation::Curve(t) => t,
                                            _ => hex_project::CurveTension::LINEAR,
                                        };
                                        let mut seg = PathBuilder::stroke(px(2.5));
                                        seg.move_to(point(px(lx), px(y(lc))));
                                        super::plot_geometry::sample_curved_segment_with_tension(
                                            lx,
                                            lc,
                                            rx,
                                            rc,
                                            tension,
                                            rect[0],
                                            rect[0] + rect[2],
                                            window.scale_factor(),
                                            entry.bipolar_zero_canonical(),
                                            y,
                                            |sx, sy| seg.line_to(point(px(sx), px(sy))),
                                        );
                                        seg.line_to(point(px(rx), px(y(rc))));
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
                                    view.snap_grid
                                        .with_platform_modifier(window.modifiers().platform),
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
                            .automation_view
                            .devices
                            .curve_draft
                            .as_ref()
                            .is_some_and(|draft| {
                                draft.target == target && draft.revision == revision
                            });
                        let active_draft =
                            view.automation_view.devices.draft.as_ref().filter(|draft| {
                                draft.target == target && draft.revision == revision
                            });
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
                            );
                        }
                        if (marquee.is_some()
                            || active_curve_draft
                            || active_transform.is_some()
                            || active_draft.is_some())
                            && view.project_generation == target.generation
                            && view.focus.is_focused(window)
                            && view.automation_view.enabled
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
                    let hovered = bounds.contains(&window.mouse_position());
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _| {
                        if phase.capture() && (hovered || bounds.contains(&event.position)) {
                            window.refresh();
                        }
                    });
                    let owner = entity.clone();
                    let entry = entry.clone();
                    let generation = target.generation;
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture()
                            || !super::super::arrangement::bounds_or_leading_buffer_contains(
                                bounds,
                                event.position,
                            )
                        {
                            return;
                        }
                        if event.button == MouseButton::Right {
                            owner.update(cx, |view, cx| {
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
        // Unpainted locator inside the same 4 px insets as the dotted stroke.
        .when(dotted, |plot| {
            plot.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(4.0))
                    .bottom(px(4.0))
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
            plot.child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(3.0))
                    .text_xs()
                    .child(theme::text(&label)),
            )
        })
}

impl EditorView {
    pub(super) fn open_lane_options(
        &mut self,
        target: Target,
        position: Point<Pixels>,
        main: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut actions = Vec::new();
        if self
            .state
            .as_ref()
            .is_some_and(|state| recorded_spans(&state.project, target).is_empty())
            && self
                .automation_view
                .devices
                .selected
                .as_ref()
                .is_some_and(|selected| selected.target == target)
            && self
                .automation_view
                .devices
                .entry(target)
                .is_some_and(|entry| !entry.is_discrete())
        {
            actions.push((
                "linear segment",
                Action::Shape(target, AutomationInterpolation::Linear),
            ));
            if let Ok(ease_in) = hex_project::CurveTension::from_millis(600) {
                actions.push((
                    "ease-in curve",
                    Action::Shape(target, AutomationInterpolation::Curve(ease_in)),
                ));
            }
            if let Ok(ease_out) = hex_project::CurveTension::from_millis(-600) {
                actions.push((
                    "ease-out curve",
                    Action::Shape(target, AutomationInterpolation::Curve(ease_out)),
                ));
            }
            actions.push((
                "step segment",
                Action::Shape(target, AutomationInterpolation::Step),
            ));
        }
        actions.extend(self.device_automation_read_action(target));
        if !main
            && self.device_panel.owner == Some(target.owner)
            && let Some(entry) = self.automation_view.devices.entry(target)
            && matches!(entry.metadata, EntryMetadata::HostGain)
        {
            actions.extend(self.native_automation_arm_action(entry));
        }
        actions.push(("clear automation", Action::Clear(target)));
        actions.push((
            "hide lane",
            if main {
                Action::HidePreview(target)
            } else {
                Action::Hide(target)
            },
        ));
        self.open_automation_menu(position, actions, window, cx);
    }

    fn begin_device_automation_pointer(
        &mut self,
        entry: &Entry,
        viewport: Viewport,
        rect: [f32; 4],
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target = entry.target;
        let lanes = &self.automation_view.devices;
        if self.edit_pending()
            || lanes.pending.is_some()
            || lanes.draft.is_some()
            || lanes.curve_draft.is_some()
            || lanes.transform_draft.is_some()
            || lanes.marquee.is_some()
            || !self.arrangement_view_change_available(cx)
        {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Some(device) = target.current(&state.project, self.project_generation) else {
            return false;
        };
        if device
            .automation_target(target.kind)
            .is_some_and(|lane| !lane.touch.is_empty())
        {
            self.error = Some("clear recorded automation before editing this lane".into());
            cx.notify();
            return false;
        }
        let points = lanes.points_ref(&state.project, target);
        let pos = [f32::from(event.position.x), f32::from(event.position.y)];
        let revision = state.revision;
        let previous = lanes.selected.clone();
        let previous_range = lanes.range;
        let grid = self
            .snap_grid
            .with_platform_modifier(event.modifiers.platform);
        let transform_hit = if !entry.is_discrete()
            && !event.modifiers.alt
            && let Some(range) = lanes
                .range
                .filter(|range| range.target == target && range.end > range.start)
            && let (Ok(start_f), Ok(end_f)) = (
                state.project.tempo_map().beat_to_frame(range.start),
                state.project.tempo_map().beat_to_frame(range.end),
            ) {
            let x_of = |frame: u64| {
                rect[0]
                    + ((frame as f64 - viewport.start as f64) / viewport.length.max(1) as f64)
                        as f32
                        * rect[2]
            };
            transform_box::BoxGeometry::resting(x_of(start_f), x_of(end_f), rect)
                .and_then(|geom| geom.hit_test(pos, rect))
                .map(|handle| (range, handle))
        } else {
            None
        };
        if let Some((range, handle)) = transform_hit {
            let Some(draft) = transform_box::TransformDraft::begin(
                target, revision, handle, range, entry, points, pos, viewport, rect,
            ) else {
                return false;
            };
            if !self.capture_device_automation_pointer(target, handle.cursor(), window, cx) {
                return false;
            }
            self.automation_view.devices.transform_draft = Some(draft);
            self.gain_lane.selected = None;
            self.focus.focus(window);
            cx.notify();
            return true;
        }
        let hit = points
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                let [x, y] = point_position(&state.project, entry, viewport, rect, value)?;
                let dx = (x - pos[0]).abs();
                let dy = (y - pos[1]).abs();
                (dx <= 6.0 && dy <= 6.0).then_some((index, dx * dx + dy * dy))
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(index, _)| index);
        if let Some(grabbed) = hit {
            if event.click_count == 2
                && !event.modifiers.shift
                && !event.modifiers.platform
                && !event.modifiers.alt
            {
                let mut next = points.to_vec();
                next.remove(grabbed);
                self.automation_view.devices.range = None;
                self.automation_view.devices.selected = None;
                self.commit_device_automation(target, next, cx);
                self.gain_lane.selected = None;
                self.focus.focus(window);
                cx.notify();
                return true;
            }
            let hit = points[grabbed];
            let initial_key = PointKey::at(points, grabbed);
            // Pressing a selected point (or Shift) moves the whole selection.
            let mut keys = previous
                .as_ref()
                .filter(|selected| selected.target == target)
                .map(|selected| selected.keys.clone())
                .unwrap_or_default();
            if !event.modifiers.shift && !keys.contains(&initial_key) {
                keys.clear();
            }
            keys.push(initial_key);
            let Some(selection) = Selection::new(target, keys) else {
                return false;
            };
            let (group, rest) =
                points.iter().copied().enumerate().partition(|(index, _)| {
                    selection.contains(target, PointKey::at(points, *index))
                });
            let collapse = !event.modifiers.shift && selection.keys.len() > 1;
            let points = points.to_vec();
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.automation_view.devices.range = None;
            self.automation_view.devices.selected = Some(selection);
            self.automation_view.devices.draft = Some(Draft {
                target,
                revision,
                points,
                group,
                rest,
                grabbed,
                initial_key,
                collapse,
                initial: hit,
                point: hit,
                viewport,
                rect,
                origin: pos,
                snap: None,
                snap_release_pos: None,
            });
        } else if event.modifiers.alt
            && let Some((segment_index, _)) =
                curve_segment_hit(&state.project, entry, points, viewport, rect, pos)
        {
            let initial_points = points.to_vec();
            if event.click_count == 2 {
                if initial_points[segment_index].outgoing != AutomationInterpolation::Linear {
                    let mut next = initial_points;
                    next[segment_index].outgoing = AutomationInterpolation::Linear;
                    self.commit_device_automation(target, next, cx);
                }
            } else {
                let start_val = initial_points[segment_index].value.get();
                let end_val = initial_points[segment_index + 1].value.get();
                let direction = if end_val > start_val { -1.0 } else { 1.0 };
                let plot_height = (rect[3] - 8.0).max(1.0);
                let segment_dy = (entry.display_position(end_val)
                    - entry.display_position(start_val))
                    * plot_height;
                let initial_tension_millis = initial_points[segment_index]
                    .outgoing
                    .curve_tension_millis();
                if !self.capture_device_automation_pointer(
                    target,
                    gpui::CursorStyle::ResizeUpDown,
                    window,
                    cx,
                ) {
                    return false;
                }
                self.automation_view.devices.range = None;
                self.automation_view.devices.curve_draft = Some(CurveDraft {
                    target,
                    revision,
                    segment_index,
                    points: initial_points.clone(),
                    initial_points,
                    initial_tension_millis,
                    direction,
                    origin_y: pos[1],
                    segment_dy,
                    lane_height: (rect[3] - 8.0).max(40.0),
                });
            }
        } else if let Some(mut value) =
            curve_insertion(&state.project, entry, points, grid, viewport, rect, pos)
        {
            if points.len() == hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
                return false;
            }
            let step_mode = self.automation_view.step_mode && !entry.is_discrete();
            if step_mode {
                value.outgoing = AutomationInterpolation::Step;
            }
            let index = points.partition_point(|point| point.beat < value.beat);
            let mut points = points.to_vec();
            if !entry.is_discrete()
                && let Some(prev_idx) = index.checked_sub(1)
                && points[prev_idx].beat < value.beat
            {
                if step_mode {
                    points[prev_idx].outgoing = AutomationInterpolation::Step;
                } else if points[prev_idx].outgoing == AutomationInterpolation::Step {
                    points[prev_idx].outgoing = AutomationInterpolation::Linear;
                }
            }
            points.insert(index, value);
            let initial_key = PointKey::at(&points, index);
            let rest = points
                .iter()
                .copied()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .collect();
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.automation_view.devices.range = None;
            self.automation_view.devices.selected = Some(Selection::one(target, initial_key));
            self.automation_view.devices.draft = Some(Draft {
                target,
                revision,
                points,
                group: vec![(index, value)],
                rest,
                grabbed: index,
                initial_key,
                collapse: false,
                initial: value,
                point: value,
                viewport,
                rect,
                origin: pos,
                snap: None,
                snap_release_pos: None,
            });
        } else {
            let Some(beat) = pointer_beat(&state.project, grid, viewport, rect, pos[0]) else {
                return false;
            };
            let cursor_frame = state.project.tempo_map().beat_to_frame(beat).ok();
            let base_cursor = self.interaction.edit_cursor;
            if !self.capture_device_automation_pointer(target, gpui::CursorStyle::Arrow, window, cx)
            {
                return false;
            }
            self.automation_view.devices.selected = None;
            self.automation_view.devices.range = Some(RangeSelection {
                target,
                start: beat,
                end: beat,
            });
            self.automation_view.devices.marquee = Some(MarqueeDraft {
                target,
                revision,
                anchor: beat,
                base: previous,
                base_range: previous_range,
                base_cursor,
                viewport,
                rect,
            });
            if let Some(frame) = cursor_frame {
                self.place_automation_edit_cursor(frame);
            }
        }
        self.gain_lane.selected = None;
        self.focus.focus(window);
        cx.notify();
        true
    }

    fn capture_device_automation_pointer(
        &mut self,
        target: Target,
        cursor: gpui::CursorStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            cursor,
            move |event, window, cx| {
                let moved = event.downcast_ref::<MouseMoveEvent>();
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|event| event.button == MouseButton::Left);
                let Some(position) = moved
                    .map(|event| event.position)
                    .or_else(|| released.map(|event| event.position))
                else {
                    return;
                };
                let free = moved
                    .map(|event| event.modifiers.platform)
                    .or_else(|| released.map(|event| event.modifiers.platform))
                    .unwrap_or(false);
                let fine = moved
                    .map(|event| event.modifiers.shift)
                    .or_else(|| released.map(|event| event.modifiers.shift))
                    .unwrap_or(false);
                let _ = owner.update(cx, |view, cx| {
                    if view.device_automation_pointer(
                        target,
                        [f32::from(position.x), f32::from(position.y)],
                        free,
                        fine,
                        released.is_some(),
                        cx,
                    ) {
                        cx.notify();
                        window.refresh();
                    }
                });
            },
            move |window, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    let lanes = &mut view.automation_view.devices;
                    let mut changed = false;
                    if lanes
                        .draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                    {
                        lanes.draft = None;
                        changed = true;
                    }
                    if lanes
                        .curve_draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                    {
                        lanes.curve_draft = None;
                        changed = true;
                    }
                    if lanes
                        .transform_draft
                        .as_ref()
                        .is_some_and(|draft| draft.target == target)
                        && let Some(draft) = lanes.transform_draft.take()
                    {
                        lanes.range = Some(draft.original_range());
                        changed = true;
                    }
                    if lanes
                        .marquee
                        .as_ref()
                        .is_some_and(|marquee| marquee.target == target)
                        && let Some(marquee) = lanes.marquee.take()
                    {
                        lanes.selected = marquee.base;
                        lanes.range = marquee.base_range;
                        view.interaction.edit_cursor = marquee.base_cursor;
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                        window.refresh();
                    }
                });
            },
            cx,
        )
    }

    /// Routes one captured move/release to the held point, curve, transform-box,
    /// or marquee drag.
    fn device_automation_pointer(
        &mut self,
        target: Target,
        pos: [f32; 2],
        free: bool,
        fine: bool,
        released: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let lanes = &self.automation_view.devices;
        if lanes
            .transform_draft
            .as_ref()
            .is_some_and(|draft| draft.target == target)
        {
            self.move_device_automation_transform(pos, free);
            if released && let Some(draft) = self.automation_view.devices.transform_draft.take() {
                let range = draft.active_range;
                self.automation_view.devices.range = Some(range);
                if draft.points != draft.snapshot.initial_points() {
                    self.commit_automation_range(range, draft.points, cx);
                }
            }
            return true;
        }
        if lanes
            .curve_draft
            .as_ref()
            .is_some_and(|draft| draft.target == target)
        {
            self.move_device_automation_curve(pos[1], fine);
            if released
                && let Some(draft) = self.automation_view.devices.curve_draft.take()
                && draft.points != draft.initial_points
            {
                self.commit_device_automation(draft.target, draft.points, cx);
            }
            return true;
        }
        if lanes
            .marquee
            .as_ref()
            .is_some_and(|marquee| marquee.target == target)
        {
            self.move_device_automation_marquee(pos[0], free);
            if released {
                self.automation_view.devices.marquee = None;
            }
            return true;
        }
        if lanes
            .draft
            .as_ref()
            .is_none_or(|draft| draft.target != target)
        {
            return false;
        }
        self.move_device_automation_pointer(pos, free);
        if released && let Some(draft) = self.automation_view.devices.draft.take() {
            if draft.collapse && draft.point == draft.initial {
                self.automation_view.devices.selected =
                    Some(Selection::one(target, draft.initial_key));
            }
            self.commit_device_automation(draft.target, draft.points, cx);
        }
        true
    }

    fn move_device_automation_transform(&mut self, pos: [f32; 2], free: bool) {
        if !pos[0].is_finite() || !pos[1].is_finite() {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let Some(target) = self
            .automation_view
            .devices
            .transform_draft
            .as_ref()
            .map(|draft| draft.target)
        else {
            return;
        };
        let Some(entry) = self.automation_view.devices.entry(target).cloned() else {
            return;
        };
        let grid = self.snap_grid.with_platform_modifier(free);
        let Some(draft) = self.automation_view.devices.transform_draft.as_mut() else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            let orig_range = draft.original_range();
            self.automation_view.devices.transform_draft = None;
            self.automation_view.devices.range = Some(orig_range);
            return;
        }
        if draft.handle.is_horizontal() {
            let clamped_x = pos[0].clamp(draft.rect[0], draft.rect[0] + draft.rect[2]);
            if let Some(beat) =
                pointer_beat(&state.project, grid, draft.viewport, draft.rect, clamped_x)
            {
                draft.update_horizontal(beat);
            }
        } else {
            draft.update_vertical(pos[1], &entry);
        }
        let active_range = draft.active_range;
        let points_snapshot = draft.points.clone();
        self.automation_view.devices.range = Some(active_range);
        self.automation_view.devices.selected = active_range.selection(&points_snapshot);
    }

    fn move_device_automation_curve(&mut self, y: f32, fine: bool) {
        if !y.is_finite() {
            return;
        }
        let Some(state) = &self.state else {
            return;
        };
        let Some(draft) = self.automation_view.devices.curve_draft.as_mut() else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            self.automation_view.devices.curve_draft = None;
            return;
        }
        let delta_up = draft.origin_y - y;
        let next_millis = if delta_up.abs() < 2.0 {
            draft.initial_tension_millis
        } else {
            let effective_up = delta_up.signum() * (delta_up.abs() - 2.0);
            let effective_span = draft
                .segment_dy
                .abs()
                .max(draft.lane_height.max(60.0) * 0.75);
            let base_millis_per_px = (2_000.0
                / (hex_project::CurveTension::MAX_BOW as f32 * effective_span))
                .clamp(8.0, 20.0);
            let millis_per_px = if fine {
                base_millis_per_px * 0.25
            } else {
                base_millis_per_px
            };
            let delta = (effective_up * draft.direction * millis_per_px).round() as i32;
            let raw = (i32::from(draft.initial_tension_millis) + delta).clamp(
                i32::from(hex_project::CurveTension::MIN_MILLIS),
                i32::from(hex_project::CurveTension::MAX_MILLIS),
            ) as i16;
            if raw.abs() <= 12 { 0 } else { raw }
        };
        let outgoing = if next_millis == 0 {
            AutomationInterpolation::Linear
        } else if let Ok(tension) = hex_project::CurveTension::from_millis(next_millis) {
            AutomationInterpolation::Curve(tension)
        } else {
            return;
        };
        if let Some(point) = draft.points.get_mut(draft.segment_index) {
            point.outgoing = outgoing;
        }
    }

    fn move_device_automation_marquee(&mut self, x: f32, free: bool) {
        let Some(state) = &self.state else {
            return;
        };
        let lanes = &mut self.automation_view.devices;
        let Some(marquee) = lanes.marquee.as_ref() else {
            return;
        };
        if marquee.revision != state.revision {
            return;
        }
        let grid = self.snap_grid.with_platform_modifier(free);
        let Some(current) = pointer_beat(
            &state.project,
            grid,
            marquee.viewport,
            marquee.rect,
            x.clamp(marquee.rect[0], marquee.rect[0] + marquee.rect[2]),
        ) else {
            return;
        };
        let range = RangeSelection {
            target: marquee.target,
            start: marquee.anchor.min(current),
            end: marquee.anchor.max(current),
        };
        let cursor_frame = state.project.tempo_map().beat_to_frame(range.start).ok();
        lanes.range = Some(range);
        lanes.selected = range.selection(lanes.points_ref(&state.project, range.target));
        if let Some(frame) = cursor_frame {
            self.place_automation_edit_cursor(frame);
        }
    }

    /// Enters vertical value-snap mode while a device automation point drag is active.
    pub(in crate::editor) fn begin_device_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        let Some(draft) = self.automation_view.devices.draft.as_mut() else {
            return false;
        };
        if draft.snap.is_some() {
            return true;
        }
        let cursor = if pos.iter().all(|v| v.is_finite()) {
            pos
        } else {
            draft.origin
        };
        draft.snap = Some(SnapState {
            locked_beat: draft.point.beat,
            cursor,
            target: None,
        });
        draft.snap_release_pos = None;
        self.move_device_automation_pointer(cursor, false);
        true
    }

    /// Exits vertical value-snap mode while preserving the snapped position until further drag motion.
    pub(in crate::editor) fn end_device_automation_snap(&mut self, pos: [f32; 2]) -> bool {
        let Some(draft) = self.automation_view.devices.draft.as_mut() else {
            return false;
        };
        let Some(snap) = draft.snap.take() else {
            return false;
        };
        draft.snap_release_pos = Some(if pos.iter().all(|v| v.is_finite()) {
            pos
        } else {
            snap.cursor
        });
        true
    }

    /// Moves the pressed point to the pointer and the rest of its group by the
    /// same beat/value delta. Two points may meet at a beat in their original
    /// order. A third point or a move before beat zero keeps the last preview.
    fn move_device_automation_pointer(&mut self, pos: [f32; 2], free: bool) {
        let Some(draft) = self.automation_view.devices.draft.as_ref() else {
            return;
        };
        let Some(state) = &self.state else {
            return;
        };
        if draft.revision != state.revision
            || draft
                .target
                .identity_current(&state.project, self.project_generation)
                .is_none()
        {
            self.automation_view.devices.draft = None;
            return;
        }
        let Some(entry) = self.automation_view.devices.entry(draft.target).cloned() else {
            return;
        };
        let point = if let Some(mut snap) = draft.snap {
            if pos.iter().all(|value| value.is_finite()) {
                snap.cursor = pos;
            }
            let hovered = draft
                .rest
                .iter()
                .filter_map(|&(_, other)| {
                    let other_pos =
                        point_position(&state.project, &entry, draft.viewport, draft.rect, &other)?;
                    let dx = other_pos[0] - snap.cursor[0];
                    let dy = other_pos[1] - snap.cursor[1];
                    let dist_sq = dx * dx + dy * dy;
                    (dist_sq <= SNAP_HOVER_RADIUS * SNAP_HOVER_RADIUS)
                        .then_some((other, other_pos, dist_sq))
                })
                .min_by(|a, b| a.2.total_cmp(&b.2))
                .map(|(point, position, _)| SnapTarget { point, position });
            snap.target = hovered;
            let outgoing = draft.initial.outgoing;
            if let Some(draft) = &mut self.automation_view.devices.draft {
                draft.snap = Some(snap);
            }
            let Some(hovered) = hovered else {
                return;
            };
            AutomationPoint {
                beat: snap.locked_beat,
                value: hovered.point.value,
                outgoing,
            }
        } else {
            if let Some(release_pos) = draft.snap_release_pos {
                if !pos.iter().all(|value| value.is_finite())
                    || (pos[0] - release_pos[0]).hypot(pos[1] - release_pos[1]) <= 2.0
                {
                    return;
                }
                if let Some(draft) = &mut self.automation_view.devices.draft {
                    draft.snap_release_pos = None;
                }
            }
            let Some(draft) = self.automation_view.devices.draft.as_ref() else {
                return;
            };
            let Some(mut point) = pointer_value(
                &state.project,
                &entry,
                self.snap_grid.with_platform_modifier(free),
                draft.viewport,
                draft.rect,
                pos,
            ) else {
                return;
            };
            if (pos[0] - draft.origin[0]).abs() < 2.0 {
                point.beat = draft.initial.beat;
            }
            if (pos[1] - draft.origin[1]).abs() < 2.0 {
                point.value = draft.initial.value;
            }
            point.outgoing = draft.initial.outgoing;
            point
        };
        let Some(draft) = self.automation_view.devices.draft.as_ref() else {
            return;
        };
        let beat_delta = i128::from(point.beat.raw()) - i128::from(draft.initial.beat.raw());
        let display_delta = entry.display_position(point.value.get())
            - entry.display_position(draft.initial.value.get());
        let mut candidate = Vec::with_capacity(draft.points.len());
        candidate.extend(
            draft
                .rest
                .iter()
                .map(|&(index, point)| (index, point, false)),
        );
        for &(index, original) in &draft.group {
            if index == draft.grabbed {
                candidate.push((index, point, true));
                continue;
            }
            let Some(beat) = u64::try_from(i128::from(original.beat.raw()) + beat_delta)
                .ok()
                .map(BeatTime::from_raw)
            else {
                return;
            };
            let value = if display_delta == 0.0 {
                original.value
            } else {
                let moved_display =
                    (entry.display_position(original.value.get()) + display_delta).clamp(0.0, 1.0);
                let Some(value) = entry
                    .canonical_from_display(moved_display)
                    .and_then(|value| entry.quantize(value))
                    .and_then(|value| AutomationValue::new(value).ok())
                else {
                    return;
                };
                value
            };
            candidate.push((
                index,
                AutomationPoint {
                    beat,
                    value,
                    outgoing: original.outgoing,
                },
                true,
            ));
        }
        candidate.sort_unstable_by_key(|(index, point, _)| (point.beat, *index));
        if candidate
            .windows(3)
            .any(|run| run[0].1.beat == run[2].1.beat)
        {
            return;
        }
        let points: Vec<_> = candidate.iter().map(|(_, point, _)| *point).collect();
        let keys = candidate
            .iter()
            .enumerate()
            .filter(|(_, (_, _, moved))| *moved)
            .map(|(index, _)| PointKey::at(&points, index))
            .collect();
        let target = draft.target;
        if let Some(draft) = &mut self.automation_view.devices.draft {
            draft.points = points;
            draft.point = point;
        }
        self.automation_view.devices.selected = Selection::new(target, keys);
    }
}

/// Hover radius in pixels for picking a target automation node in vertical snap mode.
pub(in crate::editor) const SNAP_HOVER_RADIUS: f32 = 12.0;

/// Paints vertical value-snap mode visuals (dashed alignment guide, hovered node
/// highlight ring, and circular snap cursor). Returns `true` when the circular
/// cursor was painted inside the lane bounds so the caller can hide the OS cursor.
pub(in crate::editor) fn paint_snap_feedback(
    bounds: Bounds<Pixels>,
    cursor: [f32; 2],
    dragged_position: Option<[f32; 2]>,
    target_position: Option<[f32; 2]>,
    window: &mut Window,
) -> bool {
    let primary = rgb(theme::color(theme::PaletteRole::Primary));
    let text = rgb(theme::color(theme::PaletteRole::Text));
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    let right = left + f32::from(bounds.size.width);
    let bottom = top + f32::from(bounds.size.height);
    if let Some(target_pos) = target_position {
        if let Some(drag_pos) = dragged_position {
            let x0 = drag_pos[0].min(target_pos[0]).max(left);
            let x1 = drag_pos[0].max(target_pos[0]).min(right);
            let y = target_pos[1];
            if x1 > x0 && y >= top && y <= bottom {
                let guide = gpui::Hsla::from(primary).opacity(0.55);
                let mut dash_x = x0;
                while dash_x < x1 {
                    let dash_w = (x1 - dash_x).min(4.0);
                    window.paint_quad(gpui::fill(
                        Bounds::new(point(px(dash_x), px(y - 0.5)), size(px(dash_w), px(1.0))),
                        guide,
                    ));
                    dash_x += 7.0;
                }
            }
        }
        let target_pt = point(px(target_pos[0]), px(target_pos[1]));
        if target_pos[0] >= left - 6.0
            && target_pos[0] <= right + 6.0
            && target_pos[1] >= top - 6.0
            && target_pos[1] <= bottom + 6.0
        {
            let outer = px(6.0);
            window.paint_quad(gpui::quad(
                Bounds::new(
                    point(target_pt.x - outer, target_pt.y - outer),
                    size(outer * 2.0, outer * 2.0),
                ),
                outer,
                gpui::Hsla::from(primary).opacity(0.22),
                px(1.5),
                primary,
                gpui::BorderStyle::Solid,
            ));
            let inner = px(2.5);
            window.paint_quad(
                gpui::fill(
                    Bounds::new(
                        point(target_pt.x - inner, target_pt.y - inner),
                        size(inner * 2.0, inner * 2.0),
                    ),
                    primary,
                )
                .corner_radii(inner),
            );
        }
    }
    if !cursor.iter().all(|v| v.is_finite()) {
        return false;
    }
    if cursor[0] < left - 6.0
        || cursor[0] > right + 6.0
        || cursor[1] < top - 6.0
        || cursor[1] > bottom + 6.0
    {
        return false;
    }
    let cursor_pt = point(px(cursor[0]), px(cursor[1]));
    let radius = px(4.5);
    let cursor_color = if target_position.is_some() {
        primary
    } else {
        text
    };
    window.paint_quad(gpui::quad(
        Bounds::new(
            point(cursor_pt.x - radius, cursor_pt.y - radius),
            size(radius * 2.0, radius * 2.0),
        ),
        radius,
        gpui::transparent_black(),
        px(1.5),
        cursor_color,
        gpui::BorderStyle::Solid,
    ));
    true
}

/// Pixel center of a painted point, or `None` outside the viewport.
pub(super) fn point_position(
    project: &Project,
    entry: &Entry,
    viewport: Viewport,
    rect: [f32; 4],
    point: &AutomationPoint,
) -> Option<[f32; 2]> {
    let x = viewport.fraction(project.tempo_map().beat_to_frame(point.beat).ok()?)?;
    Some([
        rect[0] + x * rect[2],
        rect[1] + (1.0 - entry.display_position(point.value.get())) * (rect[3] - 8.0) + 4.0,
    ])
}

fn pointer_beat(
    project: &Project,
    grid: super::super::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    x: f32,
) -> Option<BeatTime> {
    let frame = super::super::seek::pointer_to_frame(x, rect[0], rect[2], viewport)?;
    grid.snap_beat(
        project,
        project.tempo_map().frame_to_beat(frame).ok()?,
        viewport,
        rect[2],
    )
}

/// Closest point and squared 2D Euclidean distance from `pos` to one segment
/// `[left..right]` rendered through `entry.display_position`.
#[allow(clippy::too_many_arguments)]
fn closest_point_on_segment(
    left: &AutomationPoint,
    right: &AutomationPoint,
    entry: &Entry,
    lx: f32,
    rx: f32,
    rect: [f32; 4],
    pos: [f32; 2],
    max_dist: f32,
) -> Option<(f32, [f32; 2])> {
    let dx = rx - lx;
    if dx <= 0.0 || pos[0] < lx - max_dist || pos[0] > rx + max_dist {
        return None;
    }
    let y_of = |canonical: f32| {
        rect[1] + (1.0 - entry.display_position(canonical)) * (rect[3] - 8.0) + 4.0
    };
    let lc = f64::from(left.value.get());
    let rc = f64::from(right.value.get());
    let t_lo = ((pos[0] - max_dist - lx) / dx).clamp(0.0, 1.0);
    let t_hi = ((pos[0] + max_dist - lx) / dx).clamp(0.0, 1.0);
    const SAMPLES: usize = 16;
    let mut prev = [
        lx + dx * t_lo,
        y_of(left.outgoing.interpolate(lc, rc, f64::from(t_lo)) as f32),
    ];
    let mut best_d2 = f32::INFINITY;
    let mut best_pt = prev;
    let mut check_chord = |a: [f32; 2], b: [f32; 2]| {
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len2 = abx * abx + aby * aby;
        let u = if len2 > 1e-6 {
            (((pos[0] - a[0]) * abx + (pos[1] - a[1]) * aby) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cx = a[0] + abx * u;
        let cy = a[1] + aby * u;
        let d2 = (pos[0] - cx) * (pos[0] - cx) + (pos[1] - cy) * (pos[1] - cy);
        if d2 < best_d2 {
            best_d2 = d2;
            best_pt = [cx, cy];
        }
    };
    if (t_hi - t_lo) <= 1e-6 {
        check_chord(prev, prev);
    } else {
        for step in 1..=SAMPLES {
            let frac = step as f32 / SAMPLES as f32;
            let t = t_lo + (t_hi - t_lo) * frac;
            let curr = [
                lx + dx * t,
                y_of(left.outgoing.interpolate(lc, rc, f64::from(t)) as f32),
            ];
            check_chord(prev, curr);
            prev = curr;
        }
    }
    (best_d2 <= max_dist * max_dist).then_some((best_d2, best_pt))
}

/// Hit-test a bendable (non-discrete, non-Step, non-flat) segment between two
/// consecutive points for Option-drag C-curve tension editing using 2D Euclidean
/// distance so steep segments remain easy to grab.
pub(super) fn curve_segment_hit(
    project: &Project,
    entry: &Entry,
    points: &[AutomationPoint],
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<(usize, Point<Pixels>)> {
    const HIT_RADIUS: f32 = 10.0;
    if entry.is_discrete() || points.len() < 2 || rect[2] <= 0.0 || rect[3] <= 8.0 {
        return None;
    }
    let tempo = project.tempo_map();
    let to_frame = |beat| tempo.beat_to_frame(beat).ok();
    let x_of = |frame: u64| {
        rect[0]
            + ((frame as f64 - viewport.start as f64) / viewport.length.max(1) as f64) as f32
                * rect[2]
    };
    let frame = super::super::seek::pointer_to_frame(pos[0], rect[0], rect[2], viewport)?;
    let pivot = points.partition_point(|point| to_frame(point.beat).is_some_and(|f| f <= frame));
    let start_idx = pivot.saturating_sub(2);
    let end_idx = (pivot + 1).min(points.len().saturating_sub(1));
    let mut best: Option<(usize, f32, [f32; 2])> = None;
    for left_idx in start_idx..end_idx {
        let left = &points[left_idx];
        let right = &points[left_idx + 1];
        if left.beat >= right.beat
            || left.outgoing == AutomationInterpolation::Step
            || left.value == right.value
        {
            continue;
        }
        let (Some(lf), Some(rf)) = (to_frame(left.beat), to_frame(right.beat)) else {
            continue;
        };
        if let Some((d2, closest)) = closest_point_on_segment(
            left,
            right,
            entry,
            x_of(lf),
            x_of(rf),
            rect,
            pos,
            HIT_RADIUS,
        ) && best.is_none_or(|(_, best_d2, _)| d2 < best_d2)
        {
            best = Some((left_idx, d2, closest));
        }
    }
    best.map(|(idx, _, [cx, cy])| (idx, point(px(cx), px(cy))))
}

pub(super) fn curve_insertion(
    project: &Project,
    entry: &Entry,
    points: &[AutomationPoint],
    grid: super::super::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<AutomationPoint> {
    const INSERT_RADIUS: f32 = 5.0;
    let tempo = project.tempo_map();
    let to_frame = |beat| tempo.beat_to_frame(beat).ok();
    let frame = super::super::seek::pointer_to_frame(pos[0], rect[0], rect[2], viewport)?;
    let (at_pointer, _) = super::plot_geometry::value_at_frame(
        points,
        frame,
        to_frame,
        entry.is_discrete(),
        entry.base,
    )?;
    let y = rect[1] + (1.0 - entry.display_position(at_pointer)) * (rect[3] - 8.0) + 4.0;
    let mut hit_curve = (y - pos[1]).abs() <= INSERT_RADIUS;
    if !hit_curve && !entry.is_discrete() && points.len() >= 2 && rect[2] > 0.0 && rect[3] > 8.0 {
        let x_of = |f: u64| {
            rect[0]
                + ((f as f64 - viewport.start as f64) / viewport.length.max(1) as f64) as f32
                    * rect[2]
        };
        let pivot =
            points.partition_point(|point| to_frame(point.beat).is_some_and(|f| f <= frame));
        let start_idx = pivot.saturating_sub(2);
        let end_idx = (pivot + 1).min(points.len().saturating_sub(1));
        for left_idx in start_idx..end_idx {
            let left = &points[left_idx];
            let right = &points[left_idx + 1];
            if left.beat < right.beat
                && left.outgoing != AutomationInterpolation::Step
                && let (Some(lf), Some(rf)) = (to_frame(left.beat), to_frame(right.beat))
                && closest_point_on_segment(
                    left,
                    right,
                    entry,
                    x_of(lf),
                    x_of(rf),
                    rect,
                    pos,
                    INSERT_RADIUS,
                )
                .is_some()
            {
                hit_curve = true;
                break;
            }
        }
    }
    if !hit_curve {
        return None;
    }
    let beat = pointer_beat(project, grid, viewport, rect, pos[0])?;
    if points
        .binary_search_by_key(&beat, |point| point.beat)
        .is_ok()
    {
        return None;
    }
    let (value, outgoing) = super::plot_geometry::value_at_frame(
        points,
        to_frame(beat)?,
        to_frame,
        entry.is_discrete(),
        entry.base,
    )?;
    let outgoing = if entry.is_discrete() {
        AutomationInterpolation::Step
    } else if matches!(outgoing, AutomationInterpolation::Curve(_)) {
        outgoing
    } else {
        AutomationInterpolation::Linear
    };
    Some(AutomationPoint {
        beat,
        value: AutomationValue::new(entry.quantize(value)?).ok()?,
        outgoing,
    })
}

pub(super) fn pointer_value(
    project: &Project,
    entry: &Entry,
    grid: super::super::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<AutomationPoint> {
    if rect
        .iter()
        .chain(pos.iter())
        .any(|value| !value.is_finite())
        || rect[2] <= 0.0
        || rect[3] <= 8.0
    {
        return None;
    }
    let beat = pointer_beat(project, grid, viewport, rect, pos[0])?;
    let display = (1.0 - (pos[1] - rect[1] - 4.0) / (rect[3] - 8.0)).clamp(0.0, 1.0);
    let value = entry.quantize(entry.canonical_from_display(display)?)?;
    Some(AutomationPoint {
        beat,
        value: AutomationValue::new(value).ok()?,
        outgoing: AutomationInterpolation::Linear,
    })
}
