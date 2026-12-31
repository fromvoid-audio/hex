use super::super::musical_time::GridLine;
use super::super::waveform::button;
use super::*;
use crate::theme;
use gpui::{Div, div, prelude::*, px, rgb};
use hex_project::GainInterpolation;
use std::rc::Rc;

use super::paint_plot::{PlotTarget, Surface, plot};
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
            shortcut!(
                "click curve to add · drag a point · ",
                cmd,
                " for free beat placement"
            )
            .into()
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
            surface: Surface::Detail,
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
                surface: Surface::Preview,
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
                .child(theme::text(format!("preview · {label}"))),
        ),
    )
}

pub(in crate::editor) fn row(
    view: &mut EditorView,
    state: &ViewState,
    track: TrackId,
    viewport: Viewport,
    grid: Rc<[GridLine]>,
    cx: &mut Context<EditorView>,
) -> Option<Div> {
    if !view.volume_lane_visible(track) {
        return None;
    }
    let curve = plot(
        view,
        state,
        PlotTarget {
            track_id: track,
            viewport,
            grid,
            surface: Surface::Lane,
        },
        cx,
    )?;
    let border = rgb(theme::color_in(&*cx, theme::PaletteRole::Border));
    let label = if state.project.track(track)?.gain_lane().spans().is_empty() {
        "volume"
    } else {
        "volume · recorded touch · read-only"
    };
    Some(
        div()
            .w_full()
            .h(px(super::super::device_automation::LANE_HEIGHT))
            .flex_shrink_0()
            .flex()
            .border_t_1()
            .border_color(border)
            .bg(rgb(theme::color_in(&*cx, theme::PaletteRole::Surface)))
            .child(
                curve
                    .cursor(gpui::CursorStyle::Crosshair)
                    .block_mouse_except_scroll(),
            )
            .child(
                div()
                    .w(px(view.track_header_width()))
                    .flex_shrink_0()
                    .h_full()
                    .border_l_1()
                    .border_color(border)
                    .px(px(3.0))
                    .text_xs()
                    .child(theme::text(label)),
            ),
    )
}
