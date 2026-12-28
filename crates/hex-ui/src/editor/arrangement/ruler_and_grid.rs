//! Arrangement timeline ruler, beat/bar grid canvas, and vertical loop/edit guides.
use super::bounds_or_leading_buffer_contains;
use crate::editor::edit_cursor::TimelineHoverSurface;
use crate::editor::scrub::RulerClick;
use crate::editor::viewport::Viewport;
use crate::editor::{EditorView, ViewState};
use crate::theme;
use gpui::{
    App, Bounds, Context, Div, Entity, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, ScrollWheelEvent, Window, canvas, div, point, prelude::*, px, relative, rgb,
};

pub(in crate::editor) const ARRANGEMENT_RULER_HEIGHT: f32 = 19.0;
pub(in crate::editor) const ARRANGEMENT_RULER_CONTROL_HEIGHT: f32 = 16.0;
pub(in crate::editor) const ELAPSED_ROW_HEIGHT: f32 = 7.0;
/// The ruler below Main has the beats of the top ruler without its seconds.
pub(in crate::editor) const BOTTOM_RULER_HEIGHT: f32 =
    ARRANGEMENT_RULER_HEIGHT - ELAPSED_ROW_HEIGHT;
const ELAPSED_FONT_SIZE: f32 = 6.0;

// Keep the grid mark at its frame, but never show a partial time or bar number.
// Ioskeley Mono advances 0.6 em per glyph. The tick and inset take 1 + 4 px.
fn fitting_label(label: &str, remaining: f32, font_size: f32) -> &str {
    let width = 5.0 + label.chars().count() as f32 * font_size * 0.6;
    if width <= remaining { label } else { "" }
}

/// Beat and bar numbers at one height, shared by the rulers above and below.
fn beat_labels(
    theme: theme::ActiveTheme,
    viewport: Viewport,
    ticks: &[crate::editor::musical_time::RulerTick],
    width: f32,
    selector: &'static str,
    tick_selector: &'static str,
) -> Div {
    div()
        .debug_selector(move || selector.into())
        .relative()
        .flex_1()
        .min_h_0()
        .children(ticks.iter().filter_map(|tick| {
            let x = viewport.fraction(tick.frame)?;
            let frame = tick.frame;
            let style = theme::ruler_tick_style(
                theme,
                tick.emphasis,
                tick.meter_marker,
                tick.fragmentary_bar,
            );
            let label = fitting_label(&tick.label, (1.0 - x) * width, style.font_size);
            crate::editor::timeline_strip::ruler_tick(x, label, style).map(|tick_view| {
                tick_view
                    .when(label.is_empty(), |tick| tick.pl_0())
                    .pb_0()
                    .line_height(px(style.font_size))
                    .debug_selector(move || format!("{tick_selector}-{frame}"))
            })
        }))
}

fn zoom_on_ruler_wheel(
    entity: &Entity<EditorView>,
    event: &ScrollWheelEvent,
    bounds: Bounds<Pixels>,
    cx: &mut App,
) {
    if !bounds_or_leading_buffer_contains(bounds, event.position) {
        return;
    }
    let delta_y = -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
    if !delta_y.is_finite() || delta_y == 0.0 || entity.read(cx).has_blocking_overlay() {
        return;
    }
    cx.stop_propagation();
    entity.update(cx, |view, cx| {
        if view.zoom_timeline_wheel_at(
            event.position.x,
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            delta_y,
        ) {
            cx.notify();
        }
    });
}

impl EditorView {
    /// Resolve clicks on release so a drag can still select time or scrub.
    fn press_timeline_ruler(
        &mut self,
        event: &MouseDownEvent,
        beats: bool,
        viewport: Viewport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(bounds) = self.timeline_ruler_bounds() else {
            return false;
        };
        let x = f32::from(event.position.x);
        let free = event.modifiers.secondary();
        let started = if event.modifiers.alt {
            self.begin_ruler_locked_play_start_drag(
                event.position,
                event.modifiers,
                viewport,
                bounds,
                cx,
            )
        } else {
            let click = if event.click_count == 2 {
                RulerClick::Launch
            } else {
                RulerClick::PlaceCursor
            };
            (beats
                && self.prepare_ruler_time_selection(x, f32::from(event.position.y), free, click))
                || self.begin_scrub(x, viewport, bounds, free, click)
        };
        if started {
            self.focus.focus(window);
            cx.notify();
        }
        started
    }

    fn ruler_launch_marker(
        &self,
        viewport: Viewport,
        width: f32,
        theme: theme::ActiveTheme,
        selector: &'static str,
    ) -> Option<Div> {
        let x = viewport.fraction(self.queued_ruler_launch()?)?;
        // Keep the 9 px play glyph inside the ruler even at the last frame.
        let inset = (9.0 - (1.0 - x) * width).max(0.0);
        Some(
            div()
                .absolute()
                .left(relative(x))
                .ml(px(-inset))
                .bottom(px(1.0))
                .child(crate::editor::arrangement_seek::launch_triangle(
                    true,
                    selector,
                    Some((
                        theme::color_in(theme, theme::PaletteRole::Primary),
                        "ruler-launch-outline",
                    )),
                )),
        )
    }

    /// The beats of the top ruler again, directly below Main. Moves and
    /// releases belong to the shared range, seek and play-start gestures, so
    /// this only starts them.
    pub(super) fn bottom_beat_ruler(
        &self,
        viewport: Viewport,
        ruler_ticks: &[crate::editor::musical_time::RulerTick],
        ruler_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let entity = cx.entity();
        let pointer = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let down = entity.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase.bubble()
                        && event.button == MouseButton::Left
                        && bounds_or_leading_buffer_contains(bounds, event.position)
                        && down.update(cx, |view, cx| {
                            view.press_timeline_ruler(event, true, viewport, window, cx)
                        })
                    {
                        cx.stop_propagation();
                    }
                });
                let hover = entity.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if !phase.capture() {
                        return;
                    }
                    hover.update(cx, |view, cx| {
                        let surface = TimelineHoverSurface::BottomRuler;
                        let changed = if event.pressed_button.is_none()
                            && bounds_or_leading_buffer_contains(bounds, event.position)
                        {
                            view.update_timeline_cursor_hover(
                                surface,
                                event.position,
                                bounds,
                                event.modifiers.secondary(),
                            )
                        } else {
                            view.clear_timeline_cursor_hover(Some(surface))
                        };
                        if changed {
                            cx.notify();
                        }
                    });
                });
                let wheel = entity.clone();
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                    if phase.capture() {
                        zoom_on_ruler_wheel(&wheel, event, bounds, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        let cells = div()
            .id("bottom-beat-ruler")
            .debug_selector(|| "bottom-beat-ruler".into())
            .relative()
            .h_full()
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .cursor_pointer()
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Help,
                    description: "click to place cursor · double-click to play · drag to select time on every track".into(),
                })
                .into()
            })
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .child(beat_labels(
                        active_theme,
                        viewport,
                        ruler_ticks,
                        ruler_width,
                        "bottom-beat-row",
                        "bottom-ruler-tick",
                    )),
            )
            .child(pointer)
            .children(self.timeline_cursor_hover_overlay(
                TimelineHoverSurface::BottomRuler,
                viewport,
                active_theme,
            ))
            .children(self.ruler_launch_marker(
                viewport, ruler_width, active_theme, "bottom-ruler-launch-pulse",
            ));
        crate::editor::timeline_strip::ruler_surface(active_theme)
            .h(px(BOTTOM_RULER_HEIGHT))
            .debug_selector(|| "arrangement-bottom-ruler".into())
            .flex()
            .child(cells)
            .child(
                div()
                    .w(px(self.track_header_width()))
                    .h_full()
                    .flex_shrink_0(),
            )
    }

    pub(super) fn ruler(
        &self,
        state: &ViewState,
        ruler_ticks: &[crate::editor::musical_time::RulerTick],
        ruler_width: f32,
        clip_move_guide: Option<u64>,
        clip_editor_start: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let viewport = self.visible_viewport(state.timeline_frames);
        let elapsed_style = theme::RulerTickStyle {
            font_size: ELAPSED_FONT_SIZE,
            ..theme::plain_ruler_tick_style(active_theme)
        };
        let elapsed = div()
            .debug_selector(|| "arrangement-elapsed-row".into())
            .relative()
            .h(px(ELAPSED_ROW_HEIGHT))
            .flex_shrink_0()
            .border_b_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .children(
                crate::editor::elapsed_time::ruler_ticks(
                    state.project.sample_rate(),
                    viewport,
                    ruler_width,
                )
                .into_iter()
                .filter_map(|tick| {
                    let x = viewport.fraction(tick.frame)?;
                    let label =
                        fitting_label(&tick.label, (1.0 - x) * ruler_width, ELAPSED_FONT_SIZE);
                    crate::editor::timeline_strip::ruler_tick(x, label, elapsed_style).map(
                        |tick_view| {
                            tick_view
                                .when(label.is_empty(), |tick| tick.pl_0())
                                .pb_0()
                                .line_height(px(ELAPSED_FONT_SIZE))
                                .debug_selector(move || {
                                    format!("elapsed-ruler-tick-{}", tick.frame)
                                })
                        },
                    )
                }),
            );
        let beats = beat_labels(
            active_theme,
            viewport,
            ruler_ticks,
            ruler_width,
            "arrangement-beat-row",
            "ruler-tick",
        );
        let labels = div()
            .overflow_hidden()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .children([elapsed, beats]);
        let entity = cx.entity();
        let seek_viewport = viewport;
        let cells = div()
            .id("timeline-ruler")
            .debug_selector(|| "timeline-ruler".to_owned())
            .relative()
            .h_full()
            .flex()
            .flex_1()
            .min_w_0()
            .cursor_pointer()
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Help,
                    description: shortcut!(
                        "click to place cursor · double-click to play · drag beats to select time on every track · \
                         drag seconds to scrub · ",
                        option,
                        "-click or drag to lock play start · hold ",
                        cmd,
                        " to invert snap"
                    )
                    .into(),
                })
                .into()
            })
            .children([labels])
            .children([canvas(
                {
                    let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                    move |bounds, window, _| {
                        if let Ok(mut slots) = slots.try_borrow_mut() {
                            slots.arrangement_ruler_bounds = Some(bounds);
                            slots.arrangement_ruler_clip = Some(window.content_mask().bounds);
                        }
                    }
                },
                move |bounds, _, window, cx| {
                    entity.update(cx, |view, cx| {
                        if view.cancel_locked_play_start_drag_on_ruler_change(bounds) {
                            cx.defer_in(window, |_, _, cx| cx.notify());
                        }
                        view.update_scrub_geometry(bounds);
                    });
                    let mouse_entity = entity.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        // The first click can paint a lockable cursor under the
                        // pointer. Give the second press to the ruler first.
                        let launch = event.click_count == 2 && !event.modifiers.alt;
                        if phase.capture() != launch
                            || event.button != MouseButton::Left
                            || !bounds_or_leading_buffer_contains(bounds, event.position)
                        {
                            return;
                        }
                        let started = mouse_entity.update(cx, |view, cx| {
                            let beats =
                                f32::from(event.position.y - bounds.origin.y) >= ELAPSED_ROW_HEIGHT;
                            view.press_timeline_ruler(event, beats, seek_viewport, window, cx)
                        });
                        if started {
                            cx.stop_propagation();
                        }
                    });
                    let move_entity = entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if !phase.capture() {
                            return;
                        }
                        let changed = move_entity.update(cx, |view, cx| {
                            if view.locked_play_start_drag_active() {
                                let changed = if event.pressed_button == Some(MouseButton::Left) {
                                    view.update_locked_play_start_drag(
                                        event.position,
                                        event.modifiers.secondary(),
                                    )
                                } else {
                                    view.cancel_locked_play_start_drag()
                                };
                                if changed {
                                    cx.notify();
                                }
                                return true;
                            }
                            let (handled, notify) =
                                if event.pressed_button == Some(MouseButton::Left) {
                                    let changed = view.update_scrub(
                                        f32::from(event.position.x),
                                        event.modifiers.secondary(),
                                        false,
                                    );
                                    (changed, changed)
                                } else {
                                    let scrub_lost = view.lose_scrub_pointer();
                                    let hover_changed = if event.pressed_button.is_none()
                                        && bounds_or_leading_buffer_contains(bounds, event.position)
                                    {
                                        view.update_timeline_cursor_hover(
                                            TimelineHoverSurface::Ruler,
                                            event.position,
                                            bounds,
                                            event.modifiers.secondary(),
                                        )
                                    } else {
                                        view.clear_timeline_cursor_hover(Some(
                                            TimelineHoverSurface::Ruler,
                                        ))
                                    };
                                    (scrub_lost, scrub_lost || hover_changed)
                                };
                            if notify {
                                cx.notify();
                            }
                            handled
                        });
                        if changed {
                            cx.stop_propagation();
                        }
                    });
                    let up_entity = entity.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                        if !phase.capture() || event.button != MouseButton::Left {
                            return;
                        }
                        if up_entity.update(cx, |view, cx| {
                            if view.locked_play_start_drag_active() {
                                if view
                                    .finish_locked_play_start_drag(event.position, event.modifiers)
                                {
                                    cx.notify();
                                }
                                return true;
                            }
                            let changed = view.update_scrub(
                                f32::from(event.position.x),
                                event.modifiers.secondary(),
                                true,
                            );
                            if changed {
                                cx.notify();
                            }
                            changed
                        }) {
                            cx.stop_propagation();
                        }
                    });
                    let wheel_entity = entity.clone();
                    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                        if phase.capture() {
                            zoom_on_ruler_wheel(&wheel_entity, event, bounds, cx);
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()])
            .children(self.timeline_cursor_hover_overlay(
                TimelineHoverSurface::Ruler,
                viewport,
                active_theme,
            ))
            .children(self.edit_cursor_markers(
                viewport,
                hex_widgets::TimeMarkerEdge::Top,
                clip_move_guide,
                clip_editor_start,
                cx,
            ))
            .children(self.ruler_launch_marker(
                viewport, ruler_width, active_theme, "ruler-launch-pulse",
            ));
        crate::editor::timeline_strip::ruler_surface(active_theme)
            .h(px(ARRANGEMENT_RULER_HEIGHT))
            .debug_selector(|| "arrangement-time-ruler".into())
            .flex()
            .items_center()
            .child(cells)
            .children([self.time_controls(cx)])
    }
}

pub(super) fn vertical_timeline_guide(
    name: &'static str,
    position: f32,
    color: u32,
    width: f32,
) -> Div {
    div()
        .debug_selector(move || name.into())
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(width))
        .when(position == 1.0, |d| d.right_0())
        .when(position != 1.0, |d| d.left(relative(position)))
        .bg(rgb(color))
}

pub(super) fn loop_guides(
    theme: impl theme::ThemeSource,
    state: &ViewState,
    view: &EditorView,
    viewport: Viewport,
    header_width: f32,
) -> Div {
    let region = crate::editor::loop_rail::displayed_region(view, state);
    let mut layer = div()
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right(px(header_width));
    if let Some(region) = region
        && let Some(end) = viewport.end()
        && viewport.length > 0
    {
        let color = theme::color_in(
            theme,
            if region.enabled() {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            },
        );
        for (frame, name) in [
            (region.start(), "loop-guide-start"),
            (region.end(), "loop-guide-end"),
        ] {
            if (viewport.start..=end).contains(&frame) {
                let position = (frame - viewport.start) as f64 / viewport.length as f64;
                layer =
                    layer.children([vertical_timeline_guide(name, position as f32, color, 1.0)
                        .opacity(if region.enabled() { 0.94 } else { 0.62 })]);
            }
        }
    }
    layer
}

#[derive(Clone, Copy)]
pub(super) struct ArrangementGridData<'a> {
    pub(super) bands: &'a [crate::editor::musical_time::GridBand],
    pub(super) lines: &'a [crate::editor::musical_time::GridLine],
    pub(super) ruler_ticks: &'a [crate::editor::musical_time::RulerTick],
}

fn paint_timeline_grid_canvas(
    grid: ArrangementGridData<'_>,
    section_tints: &[crate::editor::arrangement_focus::FocusedSectionTint],
    viewport: crate::editor::viewport::Viewport,
    scale: f32,
) -> impl IntoElement + use<> {
    let bands: std::rc::Rc<[crate::editor::musical_time::GridBand]> = std::rc::Rc::from(grid.bands);
    let lines: std::rc::Rc<[crate::editor::musical_time::GridLine]> = std::rc::Rc::from(grid.lines);
    let ruler_ticks: std::rc::Rc<[crate::editor::musical_time::RulerTick]> =
        std::rc::Rc::from(grid.ruler_ticks);
    let section_tints: std::rc::Rc<[crate::editor::arrangement_focus::FocusedSectionTint]> =
        std::rc::Rc::from(section_tints);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let active_theme = theme::ActiveTheme::get(cx);
            let Some(viewport_end) = viewport.end() else {
                return;
            };
            let width = f32::from(bounds.size.width);
            if viewport.length == 0 || !width.is_finite() || width <= 0.0 {
                return;
            }
            let paint = |window: &mut Window| {
                let lane_left = f64::from(bounds.left());
                let lane_w = f64::from(width);
                let phys_scale = f64::from(scale.max(1.0));
                let snap = |v: f64| ((v * phys_scale).round() / phys_scale) as f32;
                for band in bands.iter() {
                    let start = band.start_frame.max(viewport.start);
                    let end = band.end_frame.min(viewport_end);
                    if start >= end {
                        continue;
                    }
                    let left_frac = (start - viewport.start) as f64 / viewport.length as f64;
                    let right_frac = (end - viewport.start) as f64 / viewport.length as f64;
                    let left_px = snap(lane_left + left_frac * lane_w);
                    let right_px = snap(lane_left + right_frac * lane_w);
                    let rect = gpui::Bounds::new(
                        point(px(left_px), bounds.top()),
                        gpui::size(px((right_px - left_px).max(0.0)), bounds.size.height),
                    );
                    if !rect.is_empty() {
                        window.paint_quad(gpui::fill(
                            rect,
                            rgb(theme::time_grid_band_color(active_theme, band.alternate)),
                        ));
                    }
                    #[cfg(feature = "ui-test-support")]
                    window.record_debug_bounds(
                        format!("arrangement-grid-band-{}", band.start_frame),
                        rect,
                    );
                }
                for tint in section_tints.iter() {
                    let start = tint.start_frame.max(viewport.start);
                    let end = tint.end_frame.min(viewport_end);
                    if start >= end {
                        continue;
                    }
                    let left_frac = (start - viewport.start) as f64 / viewport.length as f64;
                    let right_frac = (end - viewport.start) as f64 / viewport.length as f64;
                    let left_px = snap(lane_left + left_frac * lane_w);
                    let right_px = snap(lane_left + right_frac * lane_w);
                    let rect = gpui::Bounds::new(
                        point(px(left_px), bounds.top()),
                        gpui::size(px((right_px - left_px).max(0.0)), bounds.size.height),
                    );
                    if !rect.is_empty() {
                        let fill = gpui::Hsla::from(rgb(theme::section_focus_background_tint(
                            active_theme,
                            tint.color,
                        )))
                        .alpha(theme::SECTION_FOCUS_BACKGROUND_TINT_OPACITY);
                        window.paint_quad(gpui::fill(rect, fill));
                        #[cfg(feature = "ui-test-support")]
                        window.record_debug_bounds(
                            format!("arrangement-focus-tint-{}", tint.id.value()),
                            rect,
                        );
                    }
                }
                let mut paint_line = |frame: u64, emphasis, meter_marker: bool| {
                    let Some(offset) = frame.checked_sub(viewport.start) else {
                        return;
                    };
                    if offset > viewport.length {
                        return;
                    }
                    let position = (offset as f64 / viewport.length as f64).clamp(0.0, 1.0);
                    let x = snap(lane_left + position * lane_w);
                    let style = theme::grid_line_style(active_theme, emphasis, meter_marker, scale);
                    let rect = gpui::Bounds::new(
                        point(px(x), bounds.top()),
                        gpui::size(px(style.width), bounds.size.height),
                    );
                    window.paint_quad(gpui::fill(rect, style.color));
                    #[cfg(feature = "ui-test-support")]
                    window.record_debug_bounds(format!("arrangement-grid-line-{frame}"), rect);
                };
                for line in lines.iter() {
                    paint_line(line.frame, line.emphasis, line.meter_marker);
                }
                if !lines.is_empty() {
                    for tick in ruler_ticks.iter() {
                        if lines
                            .binary_search_by_key(&tick.frame, |line| line.frame)
                            .is_err()
                        {
                            paint_line(tick.frame, tick.emphasis, tick.meter_marker);
                        }
                    }
                }
            };
            let mask = window.content_mask().bounds;
            let clipped = bounds.intersect(&mask);
            let reserved = clipped.scale(window.scale_factor());
            if !clipped.is_empty()
                && !reserved.is_empty()
                && [
                    reserved.left(),
                    reserved.right(),
                    reserved.top(),
                    reserved.bottom(),
                ]
                .into_iter()
                .all(|edge| f64::from(edge).is_finite())
            {
                window.paint_layer(bounds, paint);
            } else {
                paint(window);
            }
        },
    )
    .absolute()
    .inset_0()
}

pub(super) fn timeline_grid_layer(
    grid: ArrangementGridData<'_>,
    section_tints: &[crate::editor::arrangement_focus::FocusedSectionTint],
    viewport: crate::editor::viewport::Viewport,
    header_width: f32,
    scale: f32,
) -> Div {
    div()
        .debug_selector(|| "arrangement-grid".to_owned())
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right(px(header_width))
        .child(paint_timeline_grid_canvas(
            grid,
            section_tints,
            viewport,
            scale,
        ))
}

pub(super) fn main_track_grid_layer(
    grid: ArrangementGridData<'_>,
    viewport: Viewport,
    scale: f32,
) -> Div {
    div()
        .debug_selector(|| "main-track-grid".to_owned())
        .absolute()
        .inset_0()
        .child(paint_timeline_grid_canvas(grid, &[], viewport, scale))
}
