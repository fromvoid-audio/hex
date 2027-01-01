//! Visible-lane composition and pointer projection; canonical edits stay on the
//! worker. Outer track list geometry includes lane space, never stretches clips.
mod drag;
mod geometry;
mod plot;
mod pointer;
mod windows;

use super::*;
use crate::editor::viewport::Viewport;
use crate::theme;
use gpui::{Bounds, Div, MouseButton, MouseDownEvent, canvas, div, prelude::*, px, rgb};

#[cfg(test)]
pub(super) use geometry::point_position;
pub(super) use geometry::pointer_beat;
pub(in crate::editor) use geometry::{SNAP_HOVER_RADIUS, paint_snap_feedback};
#[cfg(all(test, not(feature = "ui-test-support")))]
pub(super) use geometry::{curve_insertion, curve_segment_hit, pointer_value};
use plot::plot;
pub(in crate::editor) use windows::reconcile_visible_windows;
use windows::store_visible_window;
pub(super) use windows::visible_lane_window;

fn lane_button(
    theme: impl theme::ThemeSource,
    label: &'static str,
    tooltip: &'static str,
    id: SharedString,
) -> gpui::Stateful<Div> {
    hex_widgets::action(theme::text(label), theme::action_style(theme))
        .id(id)
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Help,
                description: tooltip.into(),
            })
            .into()
        })
}

pub(super) fn reenable_lane_button(
    theme: impl theme::ThemeSource,
    id: SharedString,
) -> gpui::Stateful<Div> {
    let warm = theme::color_in(&theme, theme::PaletteRole::WarmAccent);
    let fg = theme::readable_text(
        warm,
        theme::color_in(&theme, theme::PaletteRole::Background),
    );
    let style = theme::action_style(&theme).with_state_colors(warm, fg);
    let selector = id.to_string();
    hex_widgets::action(theme::text("↻"), style)
        .id(id)
        .debug_selector(move || selector.clone())
        .px(px(4.0))
        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
        .tooltip(|_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control("re-enable automation"),
                description: "automation overridden · click to re-enable this lane".into(),
            })
            .into()
        })
}

/// Names the bold line in a group's lane: what plays once the tracks inside
/// have changed the control.
fn final_curve_key(
    theme: impl theme::ThemeSource,
    tracks: usize,
    target: Target,
) -> gpui::Stateful<Div> {
    let plural = if tracks == 1 { "" } else { "s" };
    div()
        .id(SharedString::from(format!(
            "automation-final-{}-{}",
            target.device.value(),
            target.key()
        )))
        .debug_selector(move || {
            format!("automation-final-{}-{}", target.device.value(), target.key())
        })
        .flex()
        .items_center()
        .gap(px(4.0))
        .ml(px(6.0))
        .min_w_0()
        .child(
            div()
                .w(px(12.0))
                .h(px(2.5))
                .flex_shrink_0()
                .bg(rgb(theme::color_in(&theme, theme::PaletteRole::Secondary))),
        )
        .child(
            div()
                .truncate()
                .text_color(rgb(theme::color_in(&theme, theme::PaletteRole::Muted)))
                .child(theme::text(format!("final · {tracks} track{plural}"))),
        )
        .tooltip(|_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control("final curve"),
                description: "bold: what plays · thin: this group's own curve · shade: what the tracks inside change".into(),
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
    if !view.tracks.automation_view.enabled {
        return None;
    }
    let entry = view
        .tracks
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

pub(in crate::editor) fn rows(
    view: &mut EditorView,
    state: &ViewState,
    owner: Owner,
    viewport: Viewport,
    cx: &mut Context<EditorView>,
) -> Div {
    if !view.tracks.automation_view.enabled {
        return div();
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let count = view
        .tracks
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
        .tracks
        .automation_view
        .devices
        .windows
        .iter()
        .find(|(key, _)| *key == owner)
        .map(|(_, range)| range.clone())
        .unwrap_or(0..count.min(8));
    let rendered_range = range.clone();
    let entries: Vec<_> = view
        .tracks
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
                                &mut view.tracks.automation_view.devices.windows,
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
        let lanes = &view.tracks.automation_view.devices;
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
        let tracks = if target.inside.is_none() {
            state
                .project
                .tracks_automating(target.device, target.kind)
                .count()
        } else {
            0
        };
        let header = div()
            .w(px(view.track_header_width()))
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .px(px(3.0))
            .text_xs()
            .border_l_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .child(div().truncate().h(px(22.0)).child(theme::text(name)))
            .child(
                div()
                    .flex()
                    .gap(px(2.0))
                    .when(overridden, |buttons| {
                        buttons.child(
                            reenable_lane_button(
                                active_theme,
                                gpui::SharedString::from(format!(
                                    "automation-reenable-{}-{}",
                                    target.device.value(),
                                    target.key()
                                )),
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.reenable_device_automation(Some(target), cx);
                                },
                            )),
                        )
                    })
                    .child(
                        lane_button(
                            active_theme,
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
                            active_theme,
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
                    )
                    .when(tracks > 0, |buttons| {
                        buttons.child(final_curve_key(active_theme, tracks, target))
                    }),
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
                .border_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                )))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Surface,
                )))
                .child(plot(view, state, entry, viewport, false, cx))
                .child(header),
        );
    }
    body
}

pub(super) fn recorded_spans(
    project: &Project,
    target: Target,
) -> &[hex_project::DeviceAutomationTouchSpan] {
    target
        .identity_current(project, target.generation)
        .and_then(|_| target.lane(project))
        .map_or(&[], |lane| lane.touch.as_slice())
}
