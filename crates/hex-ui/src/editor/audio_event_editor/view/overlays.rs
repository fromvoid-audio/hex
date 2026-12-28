//! Grid, ruler, overlap highlights, time selection, cursor, playhead and bounds canvas overlays.

use super::super::*;
use super::{
    EVENT_HEADER_HEIGHT, EVENT_HEADER_LAST_ROW, EVENT_RULER_HEIGHT, EVENT_TOP, RenderFrame,
};
use crate::editor::{musical_time, playback_subviews, timeline_strip, tracks};
use crate::theme;
use gpui::{Context, Div, Stateful, canvas, div, prelude::*, px, relative, rgb};
use std::rc::Rc;

pub(super) struct GridLines {
    grid: Vec<musical_time::GridLine>,
    negative_grid: Vec<musical_time::signed::SignedGridLine>,
}

pub(super) fn add_grid_and_ruler(
    mut body: Stateful<Div>,
    view: &EditorView,
    frame: &RenderFrame<'_>,
    active_theme: theme::ActiveTheme,
    scale: f32,
) -> Option<(Stateful<Div>, GridLines)> {
    let grid = musical_time::grid_lines(
        &frame.state.project,
        frame.viewport,
        frame.width
            * (frame.viewport.length as f64 / frame.project_window.length.max(1) as f64) as f32,
        view.audio_detail.event.grid,
    );
    let negative_grid = musical_time::signed::negative_grid_lines(
        &frame.state.project,
        frame.project_window,
        frame.width,
        view.audio_detail.event.grid,
    );
    for line in &grid {
        let x = frame.project_window.fraction(i128::from(line.frame))? as f32;
        let style = theme::grid_line_style(active_theme, line.emphasis, line.meter_marker, scale);
        body = body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(x))
                .w(px(style.width))
                .bg(style.color),
        );
    }
    for line in &negative_grid {
        let x = frame.project_window.fraction(line.frame)? as f32;
        let style = theme::grid_line_style(active_theme, line.emphasis, false, scale);
        body = body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(x))
                .w(px(style.width))
                .bg(style.color),
        );
    }
    let mut ruler = timeline_strip::ruler_surface(active_theme)
        .debug_selector(|| "audio-events-time-ruler".into())
        .absolute()
        .top_0()
        .left_0()
        .right_0();
    for tick in musical_time::ruler_ticks(
        &frame.state.project,
        frame.viewport,
        frame.width
            * (frame.viewport.length as f64 / frame.project_window.length.max(1) as f64) as f32,
    ) {
        let x = frame.project_window.fraction(i128::from(tick.frame))? as f32;
        ruler = ruler.children(timeline_strip::ruler_tick(
            x,
            tick.label,
            theme::ruler_tick_style(
                active_theme,
                tick.emphasis,
                tick.meter_marker,
                tick.fragmentary_bar,
            ),
        ));
    }
    for tick in musical_time::signed::negative_ruler_ticks(
        &frame.state.project,
        frame.project_window,
        frame.width,
    ) {
        let x = frame.project_window.fraction(tick.frame)? as f32;
        ruler = ruler.children(timeline_strip::ruler_tick(
            x,
            tick.label,
            theme::ruler_tick_style(active_theme, tick.emphasis, false, false),
        ));
    }
    body = body.children([ruler]);
    Some((
        body,
        GridLines {
            grid,
            negative_grid,
        },
    ))
}

pub(super) fn add_foreground_overlays(
    mut body: Stateful<Div>,
    view: &EditorView,
    frame: &RenderFrame<'_>,
    grid_lines: GridLines,
    intersections: Vec<(u64, u64)>,
    render_window: &gpui::Window,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    let active_theme = theme::ActiveTheme::get(cx);
    // One bounded grid above the opaque event bodies, using the same light
    // painter as Arrangement. It has no hit handlers and retains edge cursors.
    if let Some(grid) = tracks::clip_grid_layer(
        active_theme,
        &grid_lines.grid,
        frame.viewport.start,
        frame.viewport.end()?,
    ) {
        let x = frame
            .project_window
            .fraction(i128::from(frame.viewport.start))? as f32;
        let length = frame.viewport.length as f64 / frame.project_window.length.max(1) as f64;
        body = body.child(
            div()
                .absolute()
                .top(px(25.0))
                .bottom(px(3.0))
                .left(relative(x))
                .w(relative(length as f32))
                .children([grid.debug_selector(|| "audio-event-musical-grid".into())]),
        );
    }
    for (index, line) in grid_lines.negative_grid.iter().enumerate() {
        let x = frame.project_window.fraction(line.frame)? as f32;
        body = body.child(
            div()
                .debug_selector(move || format!("audio-event-negative-grid-{index}"))
                .absolute()
                .top(px(25.0))
                .bottom(px(3.0))
                .left(relative(x))
                .w(px(if line.bar_start { 1.5 } else { 1.0 }))
                .bg(rgb(theme::clip_grid_line_color(active_theme)))
                .opacity(theme::clip_grid_line_opacity(line.emphasis, false)),
        );
    }
    let bounds_content = content_bounds(frame.root);
    for (index, (a, b)) in intersections.into_iter().enumerate() {
        let a = frame.frame_at(a.max(bounds_content.0))?;
        let b = frame.frame_at(b.min(bounds_content.1))?;
        if let Some((a, b)) = frame.root_window.intersect(a, b) {
            body = body.child(
                div()
                    .debug_selector(move || format!("audio-event-overlap-{index}"))
                    .absolute()
                    .top(px(25.0))
                    .bottom(px(3.0))
                    .left(relative(frame.frame_to_x(a)))
                    .w(relative((b - a) as f32 / frame.local.length.max(1) as f32))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                    .opacity(0.72),
            );
        }
    }
    let selected_range = match view
        .audio_detail
        .event
        .gesture
        .as_ref()
        .and_then(|g| g.operation.as_ref())
    {
        Some(AudioEventEdit::MoveRange {
            start,
            end,
            destination,
            ..
        }) => Some((*destination, *destination + (*end - *start))),
        _ => view.audio_detail.event.range,
    };
    let placed_range = frame
        .placement
        .zip(frame.operation)
        .and_then(|(preview, operation)| preview.range(operation));
    let selected_range = placed_range.or_else(|| {
        selected_range
            .and_then(|(a, b)| Some((frame.display_position(a)?, frame.display_position(b)?)))
    });
    if let Some((a, b)) = selected_range.filter(|(a, b)| a < b) {
        let a = frame.frame_at(a)?;
        let b = frame.frame_at(b)?;
        if let Some((a, b)) = frame.root_window.intersect(a, b) {
            body = body.child(
                div()
                    .debug_selector(|| "audio-event-time-selection".into())
                    .absolute()
                    .top(px(EVENT_RULER_HEIGHT))
                    .bottom_0()
                    .left(relative(frame.frame_to_x(a)))
                    .w(relative((b - a) as f32 / frame.local.length.max(1) as f32))
                    .bg(rgb(theme::time_selection_fill(active_theme)))
                    .opacity(theme::TIME_SELECTION_OPACITY)
                    .child(
                        div()
                            .id("audio-event-range-handle")
                            .absolute()
                            .top(px(EVENT_TOP - EVENT_RULER_HEIGHT))
                            .left_0()
                            .right_0()
                            .h(px(EVENT_HEADER_LAST_ROW))
                            .cursor(gpui::CursorStyle::OpenHand)
                            .group("audio-event-range-handle")
                            .child(
                                div()
                                    .debug_selector(|| "audio-event-range-handle".into())
                                    .w_full()
                                    .h(px(EVENT_HEADER_HEIGHT))
                                    .group_hover("audio-event-range-handle", move |style| {
                                        style.bg(rgb(active_theme.color(theme::PaletteRole::Text)))
                                    }),
                            ),
                    ),
            );
        }
    }
    let cursor = match placed_range {
        Some((start, _)) => frame.frame_at(start)?,
        None => frame.frame_at(
            frame.display_position(
                view.audio_detail
                    .event
                    .cursor
                    .min(frame.canonical_root.domain.clock.length()),
            )?,
        )?,
    };
    if frame.root_window.contains(i128::from(cursor)) {
        body = body.child(
            div()
                .debug_selector(|| "audio-event-cursor".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(frame.frame_to_x(cursor)))
                .w(px(1.0))
                .bg(rgb(active_theme.color(theme::PaletteRole::Primary))),
        );
    }
    body = body.children(view.audio_clip_end_marker(
        frame.root,
        frame.root_window,
        frame.placement.map_or(0, |p| p.origin_shift()),
        render_window,
        cx,
    ));
    body = body.children(view.audio_play_start_marker(
        frame.root,
        frame.root_window,
        frame.placement.map_or(0, |p| p.origin_shift()),
        render_window,
        cx,
    ));
    if view.uses_sibling_playback_overlay() {
        let slots = Rc::clone(&view.audio_pub.playback_subviews.slots);
        let color = active_theme.color(theme::PaletteRole::Secondary);
        body = body.child(
            canvas(
                move |bounds, window, _| {
                    if let Ok(mut slots) = slots.try_borrow_mut() {
                        slots.audio_detail_playhead =
                            Some(playback_subviews::AudioDetailPlayheadSlot {
                                selector: "audio-playback-position",
                                bounds,
                                clip_mask: window.content_mask().bounds,
                                color,
                                clamp_right_edge: false,
                            });
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0(),
        );
    } else if let Some(position) = view
        .audio_playhead_root_position()
        .and_then(|pos| frame.display_position(pos))
        .and_then(|pos| frame.frame_at(pos))
        .filter(|pos| frame.root_window.contains(i128::from(*pos)))
    {
        body = body.child(
            div()
                .debug_selector(|| "audio-playback-position".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(frame.frame_to_x(position)))
                .w(px(1.0))
                .bg(rgb(active_theme.color(theme::PaletteRole::Secondary))),
        );
    }
    let entity = cx.entity();
    body = body.child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                entity.update(cx, |view, cx| {
                    let changed = view.audio_detail.event.bounds != Some(bounds);
                    view.audio_detail.event.bounds = Some(bounds);
                    if changed {
                        view.audio_detail.event.gesture = None;
                        cx.notify();
                    }
                });
                // Existing geometry tracking above may end a stale gesture;
                // the lease witness itself only reads current held state.
                let view = entity.read(cx);
                view.renew_audio_pan(false, bounds, window, entity.entity_id());
                if let Some(gesture) = view.audio_detail.event.gesture.as_ref()
                    && view.audio_detail.focus.is_focused(window)
                {
                    window.renew_pointer_capture(
                        entity.entity_id(),
                        view.audio_event_pointer_cursor(gesture.kind),
                    );
                }
            },
        )
        .absolute()
        .inset_0(),
    );
    Some(body)
}
