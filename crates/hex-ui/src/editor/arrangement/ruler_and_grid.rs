//! Arrangement timeline ruler, beat/bar grid canvas, and vertical loop/edit guides.
use super::bounds_or_leading_buffer_contains;
use crate::editor::viewport::Viewport;
use crate::editor::{EditorView, ViewState};
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollWheelEvent,
    Window, canvas, div, point, prelude::*, px, relative, rgb,
};

pub(in crate::editor) const ARRANGEMENT_RULER_HEIGHT: f32 = 19.0;
pub(in crate::editor) const ARRANGEMENT_RULER_CONTROL_HEIGHT: f32 = 16.0;
pub(in crate::editor) const ELAPSED_ROW_HEIGHT: f32 = 7.0;
const ELAPSED_FONT_SIZE: f32 = 6.0;
const BEAT_FONT_SIZE: f32 = 10.0;

// Keep the grid mark at its frame, but never show a partial time or bar number.
// Ioskeley Mono advances 0.6 em per glyph. The tick and inset take 1 + 4 px.
fn fitting_label(label: &str, remaining: f32, font_size: f32) -> &str {
    let width = 5.0 + label.chars().count() as f32 * font_size * 0.6;
    if width <= remaining { label } else { "" }
}

impl EditorView {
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
                    crate::editor::timeline_strip::ruler_tick(
                        active_theme,
                        x,
                        label,
                        false,
                        false,
                        false,
                    )
                    .map(|tick_view| {
                        tick_view
                            .when(label.is_empty(), |tick| tick.pl_0())
                            .pb_0()
                            .text_size(px(ELAPSED_FONT_SIZE))
                            .line_height(px(ELAPSED_FONT_SIZE))
                            .debug_selector(move || format!("elapsed-ruler-tick-{}", tick.frame))
                    })
                }),
            );
        let beats = div()
            .debug_selector(|| "arrangement-beat-row".into())
            .relative()
            .flex_1()
            .min_h_0()
            .children(ruler_ticks.iter().filter_map(|tick| {
                let x = viewport.fraction(tick.frame)?;
                let label = fitting_label(&tick.label, (1.0 - x) * ruler_width, BEAT_FONT_SIZE);
                crate::editor::timeline_strip::ruler_tick(
                    active_theme,
                    x,
                    label,
                    tick.bar_start,
                    tick.meter_marker,
                    tick.fragmentary_bar,
                )
                .map(|tick_view| {
                    tick_view
                        .when(label.is_empty(), |tick| tick.pl_0())
                        .pb_0()
                        .text_size(px(BEAT_FONT_SIZE))
                        .line_height(px(BEAT_FONT_SIZE))
                        .debug_selector(move || format!("ruler-tick-{}", tick.frame))
                })
            }));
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
                    description:
                        "drag to seek · option-click or drag to lock play start · hold cmd to invert snap"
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
                        if !phase.bubble()
                            || event.button != MouseButton::Left
                            || !bounds_or_leading_buffer_contains(bounds, event.position)
                        {
                            return;
                        }
                        let started = mouse_entity.update(cx, |view, cx| {
                            if event.modifiers.alt {
                                if view.begin_ruler_locked_play_start_drag(
                                    event.position,
                                    event.modifiers,
                                    seek_viewport,
                                    bounds,
                                    cx,
                                ) {
                                    view.focus.focus(window);
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            } else if view.begin_scrub(
                                f32::from(event.position.x),
                                seek_viewport,
                                bounds,
                                event.modifiers.platform,
                            ) {
                                view.focus.focus(window);
                                cx.notify();
                                true
                            } else {
                                false
                            }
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
                                        event.modifiers.platform,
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
                                        event.modifiers.platform,
                                        false,
                                    );
                                    (changed, changed)
                                } else {
                                    let scrub_lost = view.lose_scrub_pointer();
                                    let hover_changed = if event.pressed_button.is_none()
                                        && bounds_or_leading_buffer_contains(bounds, event.position)
                                    {
                                        view.update_timeline_cursor_hover(
                                            crate::editor::edit_cursor::TimelineHoverSurface::Ruler,
                                            event.position,
                                            bounds,
                                            event.modifiers.platform,
                                        )
                                    } else {
                                        view.clear_timeline_cursor_hover(Some(
                                            crate::editor::edit_cursor::TimelineHoverSurface::Ruler,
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
                                event.modifiers.platform,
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
                        if !phase.capture()
                            || !bounds_or_leading_buffer_contains(bounds, event.position)
                        {
                            return;
                        }
                        let delta_y = -f32::from(event.physical_delta().pixel_delta(px(80.0)).y);
                        if !delta_y.is_finite() || delta_y == 0.0 {
                            return;
                        }
                        let view = wheel_entity.read(cx);
                        if view.has_blocking_overlay() {
                            return;
                        }
                        cx.stop_propagation();
                        wheel_entity.update(cx, |view, cx| {
                            if view.has_blocking_overlay() {
                                return;
                            }
                            if view.zoom_timeline_wheel_at(
                                event.position.x,
                                f32::from(bounds.origin.x),
                                f32::from(bounds.size.width),
                                delta_y,
                            ) {
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .right_0()])
            .children(self.arrangement_focus_tints().iter().filter_map(|tint| {
                let start = tint.start_frame.max(viewport.start);
                let end = tint.end_frame.min(viewport.end()?);
                if end <= start { return None; }
                Some(div()
                    .debug_selector(|| "scene-filter-line".into())
                    .absolute().bottom_0()
                    .left(relative((start - viewport.start) as f32 / viewport.length as f32))
                    .w(relative((end - start) as f32 / viewport.length as f32))
                    .h(px(4.0))
                    .bg(rgb(theme::element_colors(active_theme, tint.color).accent)))
            }))
            .children(self.timeline_cursor_hover_overlay(
                crate::editor::edit_cursor::TimelineHoverSurface::Ruler,
                viewport,
                active_theme,
            ))
            .children(self.edit_cursor_markers(
                viewport,
                hex_widgets::TimeMarkerEdge::Top,
                clip_move_guide,
                clip_editor_start,
                cx,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridLineTier {
    Major,
    Secondary,
    Minor,
}

fn grid_line_tier(
    bar_start: bool,
    meter_marker: bool,
    is_ruler_tick: bool,
    has_sub_bar_lines: bool,
    ruler_is_bars_only: bool,
) -> GridLineTier {
    if meter_marker || (bar_start && (is_ruler_tick || !ruler_is_bars_only)) {
        GridLineTier::Major
    } else if is_ruler_tick || (bar_start && has_sub_bar_lines) {
        GridLineTier::Secondary
    } else {
        GridLineTier::Minor
    }
}

fn grid_line_width(tier: GridLineTier, scale: f32) -> f32 {
    let phys = scale.max(1.0);
    let pixels = match tier {
        GridLineTier::Major => {
            if phys >= 2.0 {
                3.0
            } else {
                2.0
            }
        }
        GridLineTier::Secondary => {
            if phys >= 2.0 {
                2.0
            } else {
                1.0
            }
        }
        GridLineTier::Minor => 1.0,
    };
    pixels / phys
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
                let primary = gpui::Hsla::from(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Primary,
                )));
                let border = gpui::Hsla::from(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                )));
                let has_sub_bar_lines = lines.iter().any(|line| !line.bar_start);
                let ruler_is_bars_only =
                    !ruler_ticks.is_empty() && ruler_ticks.iter().all(|tick| tick.bar_start);
                let mut paint_line =
                    |frame: u64, bar_start: bool, meter_marker: bool, is_ruler_tick: bool| {
                        let Some(offset) = frame.checked_sub(viewport.start) else {
                            return;
                        };
                        if offset > viewport.length {
                            return;
                        }
                        let position = (offset as f64 / viewport.length as f64).clamp(0.0, 1.0);
                        let x = snap(lane_left + position * lane_w);
                        let tier = grid_line_tier(
                            bar_start,
                            meter_marker,
                            is_ruler_tick,
                            has_sub_bar_lines,
                            ruler_is_bars_only,
                        );
                        let line_width = grid_line_width(tier, scale);
                        let rect = gpui::Bounds::new(
                            point(px(x), bounds.top()),
                            gpui::size(px(line_width), bounds.size.height),
                        );
                        let color = if meter_marker {
                            primary.opacity(0.55)
                        } else {
                            match tier {
                                GridLineTier::Major => border,
                                GridLineTier::Secondary => border.opacity(0.85),
                                GridLineTier::Minor => border.opacity(0.55),
                            }
                        };
                        window.paint_quad(gpui::fill(rect, color));
                        #[cfg(feature = "ui-test-support")]
                        window.record_debug_bounds(format!("arrangement-grid-line-{frame}"), rect);
                    };
                for line in lines.iter() {
                    let ruler_match = ruler_ticks
                        .binary_search_by_key(&line.frame, |tick| tick.frame)
                        .ok()
                        .map(|index| &ruler_ticks[index]);
                    let bar_start =
                        line.bar_start || ruler_match.is_some_and(|tick| tick.bar_start);
                    let meter_marker =
                        line.meter_marker || ruler_match.is_some_and(|tick| tick.meter_marker);
                    paint_line(line.frame, bar_start, meter_marker, ruler_match.is_some());
                }
                if !lines.is_empty() {
                    for tick in ruler_ticks.iter() {
                        if lines
                            .binary_search_by_key(&tick.frame, |line| line.frame)
                            .is_err()
                        {
                            paint_line(tick.frame, tick.bar_start, tick.meter_marker, true);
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

#[cfg(test)]
mod tests {
    use super::{GridLineTier, grid_line_tier, grid_line_width};

    #[test]
    fn grid_line_tier_distinguishes_bars_ruler_ticks_and_subdivisions() {
        // Sub-bar zoom (16th grid with ruler ticks on bars & beats):
        assert_eq!(
            grid_line_tier(true, false, true, true, false),
            GridLineTier::Major
        );
        assert_eq!(
            grid_line_tier(true, false, false, true, false),
            GridLineTier::Major
        );
        assert_eq!(
            grid_line_tier(false, false, true, true, false),
            GridLineTier::Secondary
        );
        assert_eq!(
            grid_line_tier(false, false, false, true, false),
            GridLineTier::Minor
        );
        // Zoomed-out with sub-bar grid (half-bars) and multi-bar ruler ticks:
        assert_eq!(
            grid_line_tier(true, false, true, true, true),
            GridLineTier::Major
        );
        assert_eq!(
            grid_line_tier(true, false, false, true, true),
            GridLineTier::Secondary
        );
        assert_eq!(
            grid_line_tier(false, false, false, true, true),
            GridLineTier::Minor
        );
        // Far multi-bar zoom (all grid lines are bars; ruler marks every 4th bar):
        assert_eq!(
            grid_line_tier(true, false, true, false, true),
            GridLineTier::Major
        );
        assert_eq!(
            grid_line_tier(true, false, false, false, true),
            GridLineTier::Minor
        );
        // Meter markers always use Major emphasis:
        assert_eq!(
            grid_line_tier(false, true, false, true, false),
            GridLineTier::Major
        );
    }

    #[test]
    fn grid_line_widths_increase_monotonically_across_tiers() {
        for scale in [1.0, 2.0] {
            let minor = grid_line_width(GridLineTier::Minor, scale);
            let secondary = grid_line_width(GridLineTier::Secondary, scale);
            let major = grid_line_width(GridLineTier::Major, scale);
            assert!(major > secondary || (scale < 2.0 && major > minor));
            assert!(secondary >= minor);
            assert!(major > minor);
        }
        assert_eq!(grid_line_width(GridLineTier::Minor, 2.0), 0.5);
        assert_eq!(grid_line_width(GridLineTier::Secondary, 2.0), 1.0);
        assert_eq!(grid_line_width(GridLineTier::Major, 2.0), 1.5);
    }
}
