//! Shared compact timeline presentation. Owners provide normalized positions,
//! authored labels and semantic states; this module owns no time conversion,
//! input, project commands or pending-edit custody.
use crate::theme;
use gpui::{Div, div, prelude::*, px, relative, rgb};

pub(super) const RULER_HEIGHT: f32 = 24.0;
pub(super) const LOOP_HEIGHT: f32 = 18.0;

pub(super) fn ruler_surface(theme: impl theme::ThemeSource) -> Div {
    let active_theme = theme.active_theme();
    div()
        .relative()
        .h(px(RULER_HEIGHT))
        .flex_shrink_0()
        .overflow_hidden()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .border_b_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
}

pub(super) fn ruler_tick(
    position: f32,
    label: impl AsRef<str>,
    style: theme::RulerTickStyle,
) -> Option<Div> {
    if !position.is_finite() || !(0.0..=1.0).contains(&position) {
        return None;
    }
    Some(
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(position))
            .flex()
            .items_center()
            .border_l_1()
            .border_color(rgb(style.tick))
            .pl_1()
            .when(position == 1.0, |tick| {
                tick.left_auto()
                    .right_0()
                    .border_l_0()
                    .border_r_1()
                    .pl_0()
                    .pr_1()
            })
            .pb(px(hex_widgets::TIME_POSITION_MARKER_HEIGHT))
            .text_size(px(style.font_size))
            .text_color(rgb(style.label))
            .child(theme::text(label)),
    )
}

pub(super) fn loop_surface(theme: impl theme::ThemeSource) -> Div {
    let active_theme = theme.active_theme();
    div()
        .relative()
        .h(px(LOOP_HEIGHT))
        .flex_shrink_0()
        .overflow_hidden()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Surface,
        )))
        .border_b_1()
        .border_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Border,
        )))
}

pub(super) enum ScopeMarkers {
    Arrangement,
    Audio,
    Midi,
}

/// Filled scope extent, clipped to the viewport. Endpoint selectors preserve
/// boundary geometry; input and resize hit targets remain with each consumer.
pub(super) fn loop_range(
    theme: impl theme::ThemeSource,
    start: f64,
    end: f64,
    enabled: bool,
    hovered: bool,
    following: bool,
    markers: ScopeMarkers,
) -> Option<Div> {
    if !start.is_finite() || !end.is_finite() || start >= end || end < 0.0 || start > 1.0 {
        return None;
    }
    let first = start.clamp(0.0, 1.0);
    let last = end.clamp(0.0, 1.0);
    let endpoints = match markers {
        ScopeMarkers::Arrangement => [
            "arrangement-loop-start-marker",
            "arrangement-loop-end-marker",
        ],
        ScopeMarkers::Audio => ["audio-loop-start-marker", "audio-loop-end-marker"],
        ScopeMarkers::Midi => ["midi-loop-start-marker", "midi-loop-end-marker"],
    };
    // Clip endpoints extend above and below the fill even when looping is off.
    let extension = if matches!(markers, ScopeMarkers::Arrangement) {
        0.0
    } else {
        2.0
    };
    let active_theme = theme.active_theme();
    let fill = theme::scope_bar_fill(active_theme, enabled, hovered);
    let mut rail = div()
        .debug_selector(|| "scope-range-fill".into())
        .absolute()
        .top(px(4.0))
        .h(px(9.0))
        .left(relative(first as f32))
        .w(relative((last - first) as f32))
        .bg(rgb(fill.color))
        .opacity(fill.opacity);
    for (is_start, position) in [(true, start), (false, end)] {
        if (0.0..=1.0).contains(&position) {
            // A zero-width intersection can still have a visible endpoint.
            // Keep its cap inside the viewport, including exactly zero/one.
            let align_left = if is_start {
                position < 1.0
            } else {
                position == 0.0
            };
            rail = rail.child(
                div()
                    .debug_selector(move || endpoints[usize::from(!is_start)].into())
                    .absolute()
                    .top(px(-extension))
                    .h(px(9.0 + 2.0 * extension))
                    .w(px(3.0))
                    .when(align_left, |d| d.left_0())
                    .when(!align_left, |d| d.right_0())
                    .when(extension > 0.0 || first == last, |d| d.bg(rgb(fill.color))),
            );
        }
    }
    Some(rail.when(following, |bar| {
        let mut fill = rgb(active_theme.color(theme::PaletteRole::Secondary));
        if hovered {
            let mut highlight = rgb(active_theme.color(theme::PaletteRole::Text));
            highlight.a = 0.28;
            fill = fill.blend(highlight);
        }
        bar.bg(fill).when((0.0..1.0).contains(&start), |bar| {
            bar.child(
                div().absolute().inset_0().overflow_hidden().child(
                    div()
                        .debug_selector(|| "scope-follow-play".into())
                        .absolute()
                        .left(px(1.0))
                        .top_0()
                        .size(px(9.0))
                        .child(
                            gpui::svg()
                                .path("icons/transport/play.svg")
                                .size_full()
                                .text_color(
                                    rgb(active_theme.color(theme::PaletteRole::Background)),
                                ),
                        ),
                ),
            )
        })
    }))
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::{ScopeMarkers, loop_range, ruler_tick};

    #[test]
    fn malformed_and_invisible_shared_strip_geometry_paints_no_false_boundary() {
        let active_theme = crate::theme::ActiveTheme::default();
        for (start, end) in [
            (f64::NAN, 1.0),
            (0.0, f64::INFINITY),
            (0.8, 0.2),
            (-2.0, -0.1),
            (1.1, 2.0),
        ] {
            for hovered in [false, true] {
                assert!(
                    loop_range(
                        active_theme,
                        start,
                        end,
                        true,
                        hovered,
                        false,
                        ScopeMarkers::Audio
                    )
                    .is_none()
                );
            }
        }
        for position in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
            assert!(
                ruler_tick(
                    position,
                    "authored",
                    crate::theme::plain_ruler_tick_style(active_theme)
                )
                .is_none()
            );
        }
    }
}
