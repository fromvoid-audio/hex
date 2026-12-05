use super::super::musical_time::GridLine;
use super::super::waveform::button;
use super::*;
use crate::theme;
use gpui::{
    Bounds, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, canvas,
    div, fill, point as gpui_point, prelude::*, px, rgb, size,
};
use hex_project::GainInterpolation;
use std::rc::Rc;

pub(in crate::editor) fn view(
    view: &mut EditorView,
    state: &ViewState,
    viewport: Viewport,
    width: f32,
    grid: Rc<[GridLine]>,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let active_theme = theme::ActiveTheme::get(cx);
    if view.tracks.automation_view.enabled {
        return None;
    }
    view.tracks.gain_lane.plot_width = width;
    let track_id = view.tracks.gain_lane.track?;
    let track = state.project.track(track_id)?;
    let point = view.gain_point();
    let draft = view.tracks.gain_lane.draft;
    let local_numeric = [&view.tracks.gain_lane.gain]
        .into_iter()
        .flatten()
        .any(|binding| {
            binding.entity.read(cx).is_editing() || binding.entity.read(cx).is_interacting()
        });
    let mut controls = div()
        .h(px(22.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap_1()
        .overflow_hidden()
        .child(
            button(
                active_theme,
                "‹",
                "previous authored point · includes coincident frames",
                ("gain-point-prev", track_id.value()),
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.cycle_gain_point(false, cx);
                cx.notify();
            })),
        )
        .child(
            button(
                active_theme,
                "›",
                "next authored point · includes coincident frames",
                ("gain-point-next", track_id.value()),
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.cycle_gain_point(true, cx);
                cx.notify();
            })),
        )
        .child(
            button(
                active_theme,
                "+",
                "add or upsert point at arrangement cursor",
                ("gain-point-add", track_id.value()),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                if !view.gain_action_admitted(cx) {
                    cx.notify();
                    return;
                }
                if let Some(state) = view.state.as_ref().cloned() {
                    let frame = view.cursor_position();
                    if let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) {
                        let viewport = view.visible_viewport(state.timeline_frames);
                        if let Some(beat) = view.timeline_nav.snap_grid.snap_beat(
                            &state.project,
                            beat,
                            viewport,
                            view.tracks.gain_lane.plot_width,
                        ) {
                            let Some(gain) = preview_gain(&state, track_id, frame) else {
                                view.tracks.gain_lane.error =
                                    Some("gain preview unavailable · point was not added".into());
                                cx.notify();
                                return;
                            };
                            let point = GainPoint {
                                incoming_gain: None,
                                beat,
                                gain,
                                outgoing: if view.tracks.automation_view.step_mode {
                                    GainInterpolation::Step
                                } else {
                                    GainInterpolation::Linear
                                },
                            };
                            if view.begin_gain_draft(None, point) {
                                view.finish_gain_draft();
                            }
                        }
                    }
                }
                cx.notify();
            })),
        );
    controls = controls.child(super::super::gain_recording::controls(view, track_id, cx));
    if let Some(point) = point {
        let control = controls::numeric(view, cx);
        controls = controls.child(control);
        for (label, mode) in [
            ("step", GainInterpolation::Step),
            ("linear", GainInterpolation::Linear),
        ] {
            controls = controls.child(
                button(
                    active_theme,
                    label,
                    "point outgoing interpolation",
                    (
                        "gain-mode",
                        if mode == GainInterpolation::Step {
                            0
                        } else {
                            1
                        },
                    ),
                )
                .w(px(if mode == GainInterpolation::Step {
                    34.0
                } else {
                    46.0
                }))
                .text_color(rgb(theme::color_in(
                    active_theme,
                    if point.outgoing == mode {
                        theme::PaletteRole::Secondary
                    } else {
                        theme::PaletteRole::Muted
                    },
                )))
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.gain_action_admitted(cx)
                        && view.begin_gain_draft(
                            Some(point.beat),
                            GainPoint {
                                outgoing: mode,
                                ..point
                            },
                        )
                    {
                        view.finish_gain_draft();
                    }
                    cx.notify();
                })),
            );
        }
        controls = controls.child(
            button(
                active_theme,
                "−",
                "remove selected authored point(s)",
                ("gain-point-remove", track_id.value()),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.delete_selected_gain_points(cx);
                cx.notify();
            })),
        );
    }
    controls = controls
        .child(
            button(
                active_theme,
                "clear",
                "clear lane · restore static gain fallback",
                ("gain-lane-clear", track_id.value()),
            )
            .w(px(38.0))
            .on_click(cx.listener(|view, _, _, cx| {
                view.gain_edit(GainLaneEdit::Clear, cx);
                cx.notify();
            })),
        )
        .child(div().flex_1().min_w_0())
        .child(
            button(
                active_theme,
                "×",
                "close gain lane · cancel local draft",
                ("gain-lane-close", track_id.value()),
            )
            .on_click(cx.listener(|view, _, _, cx| {
                view.cancel_gain_draft(cx);
                view.tracks.gain_lane.track = None;
                cx.notify();
            })),
        );
    let label = presentation(
        view.tracks.gain_lane.error.as_deref(),
        draft.is_some() || local_numeric,
        view.edit_pending(),
        state.revision,
        view.audio_pub.applied_project_revision,
    );
    let details = point
        .and_then(|point| {
            let frame = state.project.tempo_map().beat_to_frame(point.beat).ok()?;
            let position = state.project.meter_map().position(point.beat).ok()?;
            Some(format!(
                "beat {:.6} · frame {} · {}.{} · raw {}",
                point.beat.raw() as f64 / BeatTime::ONE.raw() as f64,
                frame,
                position.bar(),
                position.beat(),
                point.beat.raw()
            ))
        })
        .unwrap_or_else(|| {
            "click curve to add · drag a point · cmd for free beat placement".into()
        });
    let display_gain = view.live_track_gain_display(track_id, track.gain());
    let title = format!(
        "gain · {} · {} · static fallback {:.0}%",
        hex_session::service::text::verbatim(track.name()),
        if track.gain_envelope().is_empty() && track.gain_lane().spans().is_empty() {
            "static"
        } else {
            "automation owns gain"
        },
        display_gain * 100.0
    );
    let plot = plot(
        view,
        state,
        PlotTarget {
            track_id,
            viewport,
            grid,
            inline: false,
        },
        cx,
    )?;
    let details_tooltip = details.clone();
    let details = div()
        .id("gain-point-readout")
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::waveform::ClipTooltip {
                kind: crate::tooltips::Kind::Identification,
                name: details_tooltip.clone(),
            })
            .into()
        })
        .w(px(view.track_header_width()))
        .flex_shrink_0()
        .text_xs()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(div().h(px(18.0)).truncate().child(theme::text(details)))
        .child(div().h(px(18.0)).truncate().child(theme::text(format!(
                "cursor frame {} · prepared {}",
                view.cursor_position(),
                preview_gain(state, track_id, view.cursor_position())
                    .map(|gain| format!("{:.2}%", gain * 100.0))
                    .unwrap_or_else(|| "unavailable".into())
            ))));
    let unavailable = state
        .gain_preview
        .as_ref()
        .err()
        .map(|reason| format!("preview unavailable · {}", reason.0));
    Some(
        div()
            .id("gain-lane")
            .debug_selector(|| "gain-lane".into())
            .h(px(96.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .border_t_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )))
            .child(
                div()
                    .h(px(18.0))
                    .text_xs()
                    .truncate()
                    .child(theme::text(title)),
            )
            .child(controls)
            .child(div().h(px(36.0)).flex().child(plot).child(details))
            .child(
                div()
                    .h(px(18.0))
                    .text_xs()
                    .truncate()
                    .child(theme::text(unavailable.unwrap_or(label))),
            ),
    )
}

struct PlotTarget {
    track_id: TrackId,
    viewport: Viewport,
    grid: Rc<[GridLine]>,
    inline: bool,
}

/// Same prepared curve and draft/command owner as the detail editor. Only visible
/// authored points are cloned; offscreen track rows are not mounted.
fn plot(
    view: &mut EditorView,
    state: &ViewState,
    target: PlotTarget,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let PlotTarget {
        track_id,
        viewport,
        grid,
        inline,
    } = target;
    let track = state.project.track(track_id)?;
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
    let plot = div()
        .id(("gain-plot", track_id.value()))
        .debug_selector(move || {
            if inline {
                format!("arrangement-automation-plot-{}", track_id.value())
            } else {
                "gain-lane-plot".into()
            }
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
                    let border = rgb(theme::color_in(active_theme, theme::PaletteRole::Border));
                    for line in grid.iter() {
                        if let Some(x) = viewport.fraction(line.frame) {
                            window.paint_quad(fill(
                                Bounds::new(
                                    gpui_point(px(rect[0] + rect[2] * x), px(rect[1])),
                                    size(px(1.0), px(rect[3])),
                                ),
                                border,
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
                                                split_canonical: None,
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
                    if let Some(marquee) = active_marquee {
                        marquee.paint(
                            bounds,
                            theme::color_in(active_theme, theme::PaletteRole::Primary),
                            window,
                        );
                    }
                    let down = entity.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if !phase.capture()
                            || event.button != MouseButton::Left
                            || !super::super::arrangement::bounds_or_leading_buffer_contains(
                                bounds,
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
                                view.start_gain_pointer(&state, viewport, rect, event, cx);
                            if started && inline && view.tracks.gain_lane.marquee.is_some() {
                                let grid = view
                                    .timeline_nav.snap_grid
                                    .with_platform_modifier(event.modifiers.platform);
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
                                event.modifiers.platform,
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
                                event.modifiers.platform,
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
                    .ml(px(-3.0))
                    .mt(px(-3.0))
                    .size(px(6.0))
                    .debug_selector(move || format!("gain-point-{}-{beat}", track_id.value()))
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
                        } else if selected_beats.binary_search(&p.beat).is_ok() {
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

pub(in crate::editor) fn inline(
    view: &mut EditorView,
    state: &ViewState,
    track: TrackId,
    viewport: Viewport,
    grid: Rc<[GridLine]>,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Stateful<Div>> {
    let source = state.project.track(track)?;
    let snap_active = view
        .tracks
        .gain_lane
        .draft
        .is_some_and(|d| d.track == track && d.snap.is_some())
        || view
            .tracks
            .gain_lane
            .group_draft
            .as_ref()
            .is_some_and(|d| d.track == track && d.snap.is_some());
    let label = if let Err(reason) = &state.gain_preview {
        format!("gain · preview unavailable · {}", reason.0)
    } else if view.tracks.gain_lane.track == Some(track) {
        view.tracks.gain_lane.error.clone().unwrap_or_else(|| {
            if view.tracks.gain_lane.pending.is_some() {
                "gain · applying"
            } else if view.tracks.gain_lane.draft.is_some() {
                "gain · draft · not applied"
            } else if !source.gain_lane().spans().is_empty() {
                "gain · recorded touch · read-only"
            } else {
                "gain"
            }
            .into()
        })
    } else if !source.gain_lane().spans().is_empty() {
        "gain · recorded touch · read-only".into()
    } else {
        "gain".into()
    };
    Some(
        plot(
            view,
            state,
            PlotTarget {
                track_id: track,
                viewport,
                grid,
                inline: true,
            },
            cx,
        )?
        .absolute()
        .inset_0()
        .block_mouse_except_scroll()
        .cursor(if snap_active {
            gpui::CursorStyle::Hidden
        } else {
            gpui::CursorStyle::Crosshair
        })
        .child(
            div()
                .absolute()
                .top_0()
                .left(px(3.0))
                .right_0()
                .text_size(px(9.0))
                .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Text)))
                .truncate()
                .child(theme::text(label)),
        ),
    )
}
