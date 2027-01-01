//! Gain automation lane canvas plot rendering and hit overlays.
use super::super::musical_time::GridLine;
use super::*;
use crate::editor::device_automation::group::{self, Lane};
use crate::theme;
use gpui::{
    Bounds, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, canvas,
    div, fill, point as gpui_point, prelude::*, px, rgb, size,
};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Surface {
    Detail,
    Preview,
    Lane,
}

pub(super) struct PlotTarget {
    pub(super) track_id: TrackId,
    pub(super) viewport: Viewport,
    pub(super) grid: Rc<[GridLine]>,
    pub(super) surface: Surface,
}

/// Same prepared curve and draft/command owner as the detail editor. Only visible
/// authored points are cloned; offscreen track rows are not mounted.
pub(super) fn plot(
    view: &mut EditorView,
    state: &ViewState,
    target: PlotTarget,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let PlotTarget {
        track_id,
        viewport,
        grid,
        surface,
    } = target;
    let inline = surface != Surface::Detail;
    let track = state.project.track(track_id)?;
    let lane = Lane::Volume(track_id);
    let selection = &view.tracks.automation_view.devices.group;
    let selected_range = if inline { selection.range(lane) } else { None };
    let multi = selection.multiple();
    let owned = view.tracks.gain_lane.track == Some(track_id);
    let selected_beats = if owned {
        view.tracks.gain_lane.effective_selected()
    } else {
        Vec::new()
    };
    let draft = view.tracks.gain_lane.display_draft(track_id);
    let group_points = view
        .tracks
        .gain_lane
        .display_group_points(track_id)
        .or_else(|| {
            view.tracks
                .automation_view
                .devices
                .group
                .volume_points(track_id)
        })
        .map(|pts| pts.to_vec());
    let active_snap = view
        .tracks
        .gain_lane
        .draft
        .filter(|d| d.track == track_id)
        .and_then(|d| d.snap.map(|snap| (snap, d.point)))
        .or_else(|| {
            view.tracks
                .gain_lane
                .group_draft
                .as_ref()
                .filter(|d| d.track == track_id)
                .and_then(|d| {
                    let dragged = d
                        .preview
                        .iter()
                        .copied()
                        .find(|pt| pt.beat == d.primary_after)
                        .unwrap_or(d.grabbed);
                    d.snap.map(|snap| (snap, dragged))
                })
        });
    let snap_active = active_snap.is_some();
    let active_marquee = view
        .tracks
        .gain_lane
        .marquee
        .as_ref()
        .filter(|m| m.track == track_id && (m.explicit || m.marquee.crossed_threshold()))
        .map(|m| m.marquee);
    let generation = view.project_generation;
    let revision = state.revision;
    let preview = state.gain_preview.clone();
    let loop_region = state.project.loop_region();
    let static_gain = view.live_track_gain_display(track_id, track.gain());
    let unautomated = track.gain_envelope().is_empty() && track.gain_lane().spans().is_empty();
    let points_source = group_points.as_deref().unwrap_or(track.gain_envelope());
    let first = points_source.partition_point(|p| {
        state
            .project
            .tempo_map()
            .beat_to_frame(p.beat)
            .is_ok_and(|f| f < viewport.start)
    });
    let last = points_source.partition_point(|p| {
        state
            .project
            .tempo_map()
            .beat_to_frame(p.beat)
            .is_ok_and(|f| f <= viewport.end().unwrap_or(viewport.start))
    });
    let points = points_source[first..last].to_vec();
    let entity = cx.entity();
    let visible = first..last;
    let plot = div()
        .id((if surface == Surface::Lane { "volume-lane" } else { "gain-plot" }, track_id.value()))
        .debug_selector(move || match surface {
            Surface::Preview => format!("arrangement-automation-plot-{}", track_id.value()),
            Surface::Lane => format!("arrangement-volume-lane-{}", track_id.value()),
            Surface::Detail => "gain-lane-plot".into(),
        })
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .when(snap_active, |plot| plot.cursor(gpui::CursorStyle::Hidden))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds: Bounds<gpui::Pixels>, _, window, cx| {
                    let active_theme = theme::ActiveTheme::get(cx);
                    let rect = [
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    ];
                    if rect[2] <= 0.0 || rect[3] <= 0.0 {
                        return;
                    }
                    let scale = window.scale_factor();
                    for line in grid.iter() {
                        if let Some(x) = viewport.fraction(line.frame) {
                            let style = theme::grid_line_style(
                                active_theme,
                                line.emphasis,
                                line.meter_marker,
                                scale,
                            );
                            window.paint_quad(fill(
                                Bounds::new(
                                    gpui_point(px(rect[0] + rect[2] * x), px(rect[1])),
                                    size(px(style.width), px(rect[3])),
                                ),
                                style.color,
                            ));
                        }
                    }
                    if let Ok(preview) = &preview {
                        let y = |gain: f32| rect[1] + rect[3] * (1.0 - gain_display_position(gain));
                        let mut vertices = Vec::new();
                        if let Some(end) = viewport.end() {
                            let scale = window.scale_factor();
                            let present =
                                preview.visit_segments(track_id, viewport.start, end, |segment| {
                                    if let (Some(start), Some(end)) = (
                                        viewport.fraction(segment.start_frame),
                                        viewport.fraction(segment.end_frame),
                                    ) {
                                        let x0 = rect[0] + start * rect[2];
                                        let x1 = rect[0] + end * rect[2];
                                        vertices.push((x0, y(segment.start_gain)));
                                        super::super::device_automation::plot_geometry::sample_curved_segment(
                                            (x0, segment.start_gain),
                                            (x1, segment.end_gain),
                                            super::super::device_automation::plot_geometry::CurvePlotContext {
                                                vis_left: rect[0],
                                                vis_right: rect[0] + rect[2],
                                                scale,
                                            },
                                            y,
                                            |x, y| vertices.push((x, y)),
                                        );
                                        vertices.push((x1, y(segment.end_gain)));
                                    }
                                });
                            if !present {
                                let static_y = y(static_gain);
                                let color = rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::Secondary,
                                ));
                                for (dash_x, dash_w) in
                                    super::super::device_automation::plot_geometry::dashed_baseline_segments(
                                        rect[0],
                                        rect[0] + rect[2],
                                        rect[0],
                                        rect[2],
                                    )
                                {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            gpui_point(px(dash_x), px(static_y - 0.5)),
                                            size(px(dash_w), px(1.0)),
                                        ),
                                        color,
                                    ));
                                }
                            }
                        }
                        if !vertices.is_empty() {
                            let mut path = PathBuilder::stroke(px(1.0));
                            for (index, (x, y)) in vertices.into_iter().enumerate() {
                                let p = gpui_point(px(x), px(y));
                                if index == 0 {
                                    path.move_to(p)
                                } else {
                                    path.line_to(p)
                                }
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(
                                    path,
                                    rgb(theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Secondary,
                                    )),
                                );
                            }
                        }
                    }
                    let view = entity.read(cx);
                    if view.project_generation == generation
                        && let Some(end) = viewport.end()
                    {
                        let point = |frame, gain| {
                            let x = viewport.fraction(frame).unwrap_or_default();
                            gpui_point(
                                px(rect[0] + rect[2] * x),
                                px(rect[1] + rect[3] * (1.0 - gain_display_position(gain))),
                            )
                        };
                        let color = rgb(0xffffff);
                        let mut path = PathBuilder::stroke(px(1.5));
                        let mut has_segments = false;
                        let tip = view.visit_gain_recording_preview(
                            track_id,
                            revision,
                            loop_region,
                            |(start, start_gain), (finish, end_gain)| {
                                if start <= finish && finish >= viewport.start && start <= end {
                                    let from = point(start.max(viewport.start), start_gain);
                                    let to = point(finish.min(end), end_gain);
                                    if from != to {
                                        path.move_to(from);
                                        path.line_to(to);
                                        has_segments = true;
                                    }
                                }
                            },
                        );
                        if has_segments && let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                        if let Some((frame, gain)) =
                            tip.filter(|(frame, _)| viewport.fraction(*frame).is_some())
                        {
                            let tip = point(frame, gain);
                            window.paint_quad(fill(
                                Bounds::new(
                                    gpui_point(tip.x - px(2.0), tip.y - px(2.0)),
                                    size(px(4.0), px(4.0)),
                                ),
                                color,
                            ));
                        }
                    }
                    if !inline && let Some(marquee) = active_marquee {
                        marquee.paint(
                            bounds,
                            theme::color_in(active_theme, theme::PaletteRole::Primary),
                            window,
                        );
                    }
                    let hit_bounds = super::super::arrangement::clip_timeline_hit_bounds(
                        bounds,
                        window.content_mask().bounds,
                    );
                    if inline {
                        let view = entity.read(cx);
                        let group = &view.tracks.automation_view.devices.group;
                        group.register(lane, hit_bounds);
                        let x = |beat| {
                            let tempo = view.state.as_ref()?.project.tempo_map();
                            let frame = tempo.beat_to_frame(beat).ok()?;
                            let offset = (frame as f64 - viewport.start as f64)
                                / viewport.length.max(1) as f64;
                            Some(rect[0] + offset as f32 * rect[2])
                        };
                        if let Some((a, b)) = selected_range.and_then(|(a, b)| x(a).zip(x(b))) {
                            group::paint_band(bounds, a, b, active_theme, window);
                            if view.tracks.gain_lane.marquee.is_none()
                                && (!view.tracks.automation_view.devices.pointer_active() || group.dragging())
                            {
                                group.paint_handles(lane, bounds, [a, b], window, entity.entity_id(), active_theme);
                            }
                        }
                    }
                    let mouse = window.mouse_position();
                    let hovered = hit_bounds.contains(&mouse);
                    if hovered {
                        let view = entity.read(cx);
                        let lane = &view.tracks.gain_lane;
                        if !lane.pointer_is_active() && lane.pending.is_none() && !view.edit_pending()
                            && let Some(state) = view.state.as_ref().filter(|s| s.revision == revision)
                            && let Some(track) = state.project.track(track_id)
                            && let Some(points) = track.gain_envelope().get(visible.clone())
                            && let Some((_, [x, y])) = super::pointer::node_hit(
                                state, points, viewport, rect, [mouse.x.into(), mouse.y.into()],
                                lane.selected.filter(|_| owned),
                            )
                        {
                            window.paint_quad(fill(
                                Bounds::new(gpui_point(px(x - 4.5), px(y - 4.5)), size(px(9.), px(9.))),
                                rgb(theme::color_in(active_theme, theme::PaletteRole::Primary)),
                            ));
                        }
                    }
                    let down = entity.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture()
                            || event.button != MouseButton::Left
                            || !super::super::arrangement::bounds_or_leading_buffer_contains(
                                hit_bounds,
                                event.position,
                            )
                        {
                            return;
                        }
                        let accepted = down.update(cx, |view, cx| {
                            if view.project_generation != generation
                                || view
                                    .state
                                    .as_ref()
                                    .is_none_or(|state| state.revision != revision)
                                || (!inline && view.tracks.gain_lane.track != Some(track_id))
                                || (inline
                                    && (!view.tracks.automation_view.enabled
                                        || !view.arrangement_view_change_available(cx)))
                            {
                                return false;
                            }
                            if !view.gain_action_admitted(cx) {
                                return false;
                            }
                            if inline && !view.edit_pending()
                                && view.begin_group_transform(lane, viewport, rect, event, window, cx)
                            {
                                return true;
                            }
                            let Some(state) = view.state.clone() else {
                                return false;
                            };
                            if inline {
                                let changed = view.tracks.gain_lane.track != Some(track_id);
                                // The foreground lane owns its target; choosing a curve
                                // must not change the retained background clip selection.
                                view.focus.focus(window);
                                view.tracks.gain_lane.track = Some(track_id);
                                view.tracks.gain_lane.plot_width = rect[2];
                                if changed {
                                    view.tracks.gain_lane.clear_selection();
                                    view.tracks.gain_lane.gain = None;
                                    view.tracks.gain_lane.error = None;
                                }
                            }
                            let started =
                                view.start_gain_pointer(&state, viewport, rect, event, inline, cx);
                            if started {
                                view.clear_device_node_selection();
                            }
                            if started && inline && view.tracks.gain_lane.marquee.is_some() {
                                let grid = view
                                    .timeline_nav.snap_grid
                                    .with_platform_modifier(event.modifiers.secondary());
                                if let Some(frame) = super::super::seek::pointer_to_frame(
                                    f32::from(event.position.x),
                                    rect[0],
                                    rect[2],
                                    viewport,
                                )
                                .and_then(|raw| state.project.tempo_map().frame_to_beat(raw).ok())
                                .and_then(|beat| {
                                    grid.snap_beat(&state.project, beat, viewport, rect[2])
                                })
                                .and_then(|beat| state.project.tempo_map().beat_to_frame(beat).ok())
                                {
                                    view.place_automation_edit_cursor(frame);
                                }
                            }
                            started
                        });
                        if accepted {
                            cx.stop_propagation();
                            window.refresh();
                        }
                    });
                    let moved = entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase.capture() && (hovered || hit_bounds.contains(&event.position)) {
                            window.refresh();
                        }
                        if !phase.capture() || event.pressed_button != Some(MouseButton::Left) {
                            return;
                        }
                        if moved.update(cx, |view, cx| {
                            let owns_pointer = view
                                .tracks.gain_lane
                                .draft
                                .is_some_and(|d| d.track == track_id)
                                || view
                                    .tracks.gain_lane
                                    .group_draft
                                    .as_ref()
                                    .is_some_and(|d| d.track == track_id)
                                || view
                                    .tracks.gain_lane
                                    .marquee
                                    .as_ref()
                                    .is_some_and(|m| m.track == track_id);
                            if !owns_pointer {
                                return false;
                            }
                            let changed = view.move_gain_pointer(
                                [f32::from(event.position.x), f32::from(event.position.y)],
                                event.modifiers.secondary(),
                            );
                            if changed {
                                cx.notify();
                            }
                            changed
                        }) {
                            cx.stop_propagation();
                            window.refresh();
                        }
                    });
                    let up = entity.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if !phase.capture() || event.button != MouseButton::Left {
                            return;
                        }
                        if up.update(cx, |view, cx| {
                            let owns_pointer = view
                                .tracks.gain_lane
                                .draft
                                .is_some_and(|d| d.pointer.is_some() && d.track == track_id)
                                || view
                                    .tracks.gain_lane
                                    .group_draft
                                    .as_ref()
                                    .is_some_and(|d| d.track == track_id)
                                || view
                                    .tracks.gain_lane
                                    .marquee
                                    .as_ref()
                                    .is_some_and(|m| m.track == track_id);
                            if !owns_pointer {
                                return false;
                            }
                            let finished = view.finish_gain_pointer(
                                [f32::from(event.position.x), f32::from(event.position.y)],
                                event.modifiers.secondary(),
                            );
                            if finished {
                                cx.notify();
                            }
                            finished
                        }) {
                            cx.stop_propagation();
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        );
    let markers = points
        .iter()
        .filter(|p| draft.is_none_or(|d| d.from != Some(p.beat)))
        .chain(draft.iter().map(|draft| &draft.point))
        .filter_map(|p| {
            let frame = state.project.tempo_map().beat_to_frame(p.beat).ok()?;
            let x = viewport.fraction(frame)?;
            let beat = p.beat.raw();
            let plot_theme = theme::ActiveTheme::get(cx);
            Some(
                div()
                    .absolute()
                    .left(gpui::relative(x))
                    .top(gpui::relative(1.0 - gain_display_position(p.gain)))
                    .ml(px(-3.5))
                    .mt(px(-3.5))
                    .size(px(7.0))
                    .debug_selector(move || match surface {
                        Surface::Lane => format!("volume-lane-point-{}-{beat}", track_id.value()),
                        _ => format!("gain-point-{}-{beat}", track_id.value()),
                    })
                    .border_1()
                    .border_color(rgb(theme::color_in(
                        plot_theme,
                        theme::PaletteRole::Surface,
                    )))
                    .bg(rgb(theme::color_in(
                        plot_theme,
                        if draft.is_some_and(|d| d.point.beat == p.beat)
                            || (group_points.is_some()
                                && selected_beats.binary_search(&p.beat).is_ok())
                        {
                            theme::PaletteRole::Primary
                        } else if selected_beats.binary_search(&p.beat).is_ok()
                            || multi
                                && selected_range.is_some_and(|(a, b)| a <= p.beat && p.beat < b)
                        {
                            theme::PaletteRole::Secondary
                        } else {
                            theme::PaletteRole::Text
                        },
                    ))),
            )
        });
    let plot = plot
        .when(unautomated, |plot| {
            plot.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .h(px(0.0))
                    .top(gpui::relative(
                        1.0 - gain_display_position(static_gain).clamp(0.0, 1.0),
                    ))
                    .debug_selector(move || format!("gain-dotted-{}-{inline}", track_id.value())),
            )
        })
        .children(markers)
        .when_some(active_snap, |plot, (snap, dragged_point)| {
            let dragged_x_fraction = state
                .project
                .tempo_map()
                .beat_to_frame(dragged_point.beat)
                .ok()
                .and_then(|frame| viewport.fraction(frame));
            let dragged_y_fraction = 1.0 - gain_display_position(dragged_point.gain);
            plot.child(
                canvas(
                    |_, _, _| (),
                    move |bounds: Bounds<gpui::Pixels>, _, window, cx| {
                        let rect = [
                            f32::from(bounds.origin.x),
                            f32::from(bounds.origin.y),
                            f32::from(bounds.size.width),
                            f32::from(bounds.size.height),
                        ];
                        let dragged_pos = dragged_x_fraction.map(|xf| {
                            [
                                rect[0] + xf * rect[2],
                                rect[1] + rect[3] * dragged_y_fraction,
                            ]
                        });
                        super::super::device_automation::paint_snap_feedback(
                            bounds,
                            snap.cursor,
                            dragged_pos,
                            snap.target.map(|hovered| hovered.position),
                            window,
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
        });
    Some(plot)
}
