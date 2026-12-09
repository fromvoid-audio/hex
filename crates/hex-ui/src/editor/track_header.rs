//! Shared Arrangement header presentation. Track and Return owners retain input,
//! resize, mixer and device behavior; this module owns only common visual geometry.
use crate::theme;
use gpui::{
    Bounds, Div, ElementId, PathBuilder, Pixels, Stateful, Window, canvas, div, fill, point,
    prelude::*, px, rgb, size,
};
use hex_project::TrackId;

pub(super) const NAME_HEIGHT: f32 = 18.0;

/// Diameter of the circular track-count badge shown on the right of group heads.
pub(super) const GROUP_COUNT_BADGE_DIAMETER: f32 = 14.0;

/// Lower-right chamfer size for group head name plates and per-depth right-edge
/// inset on grouped children. Matches `section_surface::CHAMFER`.
pub(super) const GROUP_CHAMFER: f32 = crate::section_surface::CHAMFER;

/// Minimum horizontal width preserved for the colored name plate before deep
/// nesting clamps additional right-edge background stripes.
const MIN_COLORED_NAME_PLATE_WIDTH: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NamePlateGroupCut {
    pub(super) right_inset: f32,
    pub(super) chamfer: f32,
}

/// Compute the right-edge straight cutout (`right_inset`) for grouped children
/// and lower-right diagonal chamfer (`chamfer`) for group heads so each group
/// head's chamfer joins flush with its children's vertical background stripe.
pub(super) fn name_plate_group_cut(
    width: f32,
    height: f32,
    group_depth: usize,
    is_group: bool,
) -> NamePlateGroupCut {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return NamePlateGroupCut {
            right_inset: 0.0,
            chamfer: 0.0,
        };
    }
    let max_inset = (width - MIN_COLORED_NAME_PLATE_WIDTH).max(0.0);
    let right_inset = (group_depth as f32 * GROUP_CHAMFER).min(max_inset);
    let remaining = (width - right_inset).max(0.0);
    let chamfer = if is_group {
        GROUP_CHAMFER
            .min(remaining / 2.0)
            .min(height / 2.0)
            .max(0.0)
    } else {
        0.0
    };
    NamePlateGroupCut {
        right_inset,
        chamfer,
    }
}

fn paint_name_plate_group_cut(
    bounds: Bounds<Pixels>,
    group_depth: usize,
    is_group: bool,
    cut_color: u32,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let cut = name_plate_group_cut(width, height, group_depth, is_group);
    if cut.right_inset > 0.0 {
        window.paint_quad(fill(
            Bounds::new(
                point(bounds.left() + px(width - cut.right_inset), bounds.top()),
                size(px(cut.right_inset), bounds.size.height),
            ),
            rgb(cut_color),
        ));
    }
    if cut.chamfer > 0.0 {
        let right = width - cut.right_inset;
        // Overlap the internal join into `right_inset` by one physical pixel so
        // antialiasing cannot leave a hairline seam on nested group heads.
        let overlap = if cut.right_inset > 0.0 {
            cut.right_inset.min(1.0 / window.scale_factor().max(1.0))
        } else {
            0.0
        };
        let at = |x, y| bounds.origin + point(px(x), px(y));
        let mut path = PathBuilder::fill();
        path.move_to(at(right, height - cut.chamfer));
        path.line_to(at(right + overlap, height - cut.chamfer));
        path.line_to(at(right + overlap, height));
        path.line_to(at(right - cut.chamfer, height));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(cut_color));
        }
    }
}

pub(super) fn surface(
    theme: impl theme::ThemeSource,
    id: impl Into<ElementId>,
    width: f32,
    height: f32,
    selected: bool,
    fill: Option<u32>,
) -> Stateful<Div> {
    let theme = theme.active_theme();
    let background = fill.unwrap_or_else(|| {
        theme::color_in(
            theme,
            if selected {
                theme::PaletteRole::Raised
            } else {
                theme::PaletteRole::Surface
            },
        )
    });
    let hover = fill.unwrap_or_else(|| theme::color_in(theme, theme::PaletteRole::Hover));
    div()
        .id(id.into())
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .relative()
        .pb(px(3.0))
        .justify_center()
        // 1px right border + 3px right padding keeps the meter column aligned
        // with main-track-header and the cached meter overlay (4px from right).
        .pl_1()
        .pr(px(3.0))
        .border_1()
        .border_color(rgb(theme::color_in(theme, theme::PaletteRole::Border)))
        .bg(rgb(background))
        .hover(move |style| style.bg(rgb(hover)))
}

pub(super) fn name(theme: impl theme::ThemeSource) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .min_w_0()
        .h(px(NAME_HEIGHT))
        .cursor_pointer()
        .truncate()
        .text_xs()
        .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Text)))
}

/// The name column fills its cell with the track color. Group heads chamfer
/// their lower-right corner in the UI background gray, and grouped children
/// continue that cut straight down along the right edge of their colored plate.
pub(super) fn name_plate(
    theme: impl theme::ThemeSource,
    track_id: TrackId,
    color: u32,
    group_depth: usize,
    is_group: bool,
) -> Div {
    let bg_gray = theme::color_in(theme, theme::PaletteRole::Background);
    let selector = format!("track-name-plate-{}", track_id.value());
    let plate = div()
        .absolute()
        .inset_0()
        .debug_selector(move || selector.clone())
        .bg(rgb(color));
    if !is_group && group_depth == 0 {
        return plate;
    }
    let cut_selector = if is_group {
        format!("track-group-chamfer-{}", track_id.value())
    } else {
        format!("track-group-cut-stripe-{}", track_id.value())
    };
    plate.child(
        div()
            .absolute()
            .inset_0()
            .debug_selector(move || cut_selector.clone())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        paint_name_plate_group_cut(bounds, group_depth, is_group, bg_gray, window);
                    },
                )
                .size_full(),
            ),
    )
}

/// Compact selection inset: its left edge is taller than its right edge.
/// Groups reserve this space even when unselected to keep the fold control stable.
pub(super) fn selection_marker(selector: String, visible: bool) -> Div {
    div()
        .w(px(4.5))
        .h(px(15.0))
        .mr(px(2.0))
        .flex_shrink_0()
        .debug_selector(move || selector.clone())
        .children(visible.then(|| {
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    let fill = theme::control_style(cx).rail;
                    let at = |x, y| bounds.origin + point(px(x), px(y));
                    let mut path = PathBuilder::fill();
                    path.move_to(at(0.0, 1.3));
                    path.curve_to(at(1.2, 0.5), at(0.0, 0.0));
                    path.line_to(at(3.8, 1.8));
                    path.curve_to(at(4.5, 2.8), at(4.5, 2.1));
                    path.line_to(at(4.5, 12.2));
                    path.curve_to(at(3.8, 13.2), at(4.5, 12.9));
                    path.line_to(at(1.2, 14.5));
                    path.curve_to(at(0.0, 13.7), at(0.0, 15.0));
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(fill));
                    }
                },
            )
            .size_full()
        }))
}

pub(super) fn group_track_count_tooltip(
    visible: usize,
    total: usize,
    limit: Option<u16>,
) -> String {
    match limit {
        None => {
            if visible < total {
                format!("{visible} of {total} tracks visible in group · double-click to set limit")
            } else if total == 1 {
                "1 track in group · double-click to set limit".to_owned()
            } else {
                format!("{total} tracks in group · double-click to set limit")
            }
        }
        Some(limit) => {
            let over = visible > usize::from(limit);
            if visible < total {
                if over {
                    format!(
                        "{visible} of {total} tracks visible in group (over limit {limit}) · double-click to edit limit"
                    )
                } else {
                    format!(
                        "{visible} of {total} tracks visible in group (limit {limit}) · double-click to edit limit"
                    )
                }
            } else if over {
                format!(
                    "{total} / {limit} tracks in group (over limit) · double-click to edit limit"
                )
            } else {
                format!("{total} / {limit} tracks in group · double-click to edit limit")
            }
        }
    }
}

/// Circular track-count badge aligned to the right edge of a group head's name
/// row. Expands horizontally into a pill for multi-digit counts while keeping a
/// crisp 14x14 circle for single digits. Turns red when `visible` exceeds the
/// optional visual warning `limit`.
pub(super) fn group_track_count_badge(
    theme: impl theme::ThemeSource,
    track_id: TrackId,
    visible: usize,
    total: usize,
    limit: Option<u16>,
) -> Stateful<Div> {
    let active_theme = theme.active_theme();
    let over_limit = limit.is_some_and(|max| visible > usize::from(max));
    let (background, text) = if over_limit {
        (
            theme::color_in(active_theme, theme::PaletteRole::Error),
            theme::color_in(active_theme, theme::PaletteRole::Background),
        )
    } else {
        (
            theme::color_in(active_theme, theme::PaletteRole::Background),
            theme::color_in(active_theme, theme::PaletteRole::Text),
        )
    };
    let tooltip = group_track_count_tooltip(visible, total, limit);
    div()
        .id(("group-track-count", track_id.value()))
        .debug_selector(move || format!("group-track-count-{}", track_id.value()))
        .h(px(GROUP_COUNT_BADGE_DIAMETER))
        .min_w(px(GROUP_COUNT_BADGE_DIAMETER))
        .px(px(3.0))
        .ml(px(3.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(rgb(background))
        .text_color(rgb(text))
        .text_size(px(9.0))
        .line_height(px(10.0))
        .whitespace_nowrap()
        .cursor_pointer()
        .tooltip(move |_, cx| {
            let description = tooltip.clone();
            cx.new(|_| crate::editor::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: description.into(),
            })
            .into()
        })
        .child(
            div()
                .debug_selector(move || {
                    format!("group-track-count-value-{}-{visible}", track_id.value())
                })
                .child(theme::text(visible.to_string())),
        )
}

pub(super) fn selection_outline(theme: impl theme::ThemeSource, selector: String) -> Div {
    div()
        .absolute()
        // Sit inside the surface's 1px border on all four edges.
        .inset_0()
        .border_1()
        .debug_selector(move || selector.clone())
        .border_color(rgb(theme::color_in(theme, theme::PaletteRole::Primary)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_plate_group_cut_aligns_group_chamfers_and_child_stripes() {
        // Regular top-level track: no chamfer and no right-edge cutout.
        assert_eq!(
            name_plate_group_cut(120.0, 44.0, 0, false),
            NamePlateGroupCut {
                right_inset: 0.0,
                chamfer: 0.0,
            }
        );

        // Top-level group head: lower-right chamfer matches child's depth-1 stripe.
        let group_head = name_plate_group_cut(120.0, 44.0, 0, true);
        let child = name_plate_group_cut(120.0, 44.0, 1, false);
        assert_eq!(group_head.right_inset, 0.0);
        assert_eq!(group_head.chamfer, GROUP_CHAMFER);
        assert_eq!(child.right_inset, group_head.chamfer);
        assert_eq!(child.chamfer, 0.0);

        // Nested group head continues outer stripe and adds its own chamfer for depth-2 children.
        let nested_group = name_plate_group_cut(120.0, 44.0, 1, true);
        let grandchild = name_plate_group_cut(120.0, 44.0, 2, false);
        assert_eq!(nested_group.right_inset, GROUP_CHAMFER);
        assert_eq!(nested_group.chamfer, GROUP_CHAMFER);
        assert_eq!(
            grandchild.right_inset,
            nested_group.right_inset + nested_group.chamfer
        );
        assert_eq!(grandchild.chamfer, 0.0);

        // Compact header height (22 px) retains full chamfer.
        assert_eq!(
            name_plate_group_cut(100.0, 22.0, 0, true).chamfer,
            GROUP_CHAMFER
        );

        // Narrow plates preserve minimum colored width and clamp non-finite/degenerate inputs.
        let cramped = name_plate_group_cut(30.0, 10.0, 8, true);
        assert_eq!(cramped.right_inset, 6.0);
        assert_eq!(cramped.chamfer, 5.0);
        for bad in [0.0, -4.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                name_plate_group_cut(bad, 44.0, 2, true),
                NamePlateGroupCut {
                    right_inset: 0.0,
                    chamfer: 0.0,
                }
            );
            assert_eq!(
                name_plate_group_cut(100.0, bad, 2, true),
                NamePlateGroupCut {
                    right_inset: 0.0,
                    chamfer: 0.0,
                }
            );
        }
    }

    #[test]
    fn group_track_count_tooltip_handles_singular_plural_empty_filtered_and_limits() {
        assert_eq!(
            group_track_count_tooltip(0, 0, None),
            "0 tracks in group · double-click to set limit"
        );
        assert_eq!(
            group_track_count_tooltip(1, 1, None),
            "1 track in group · double-click to set limit"
        );
        assert_eq!(
            group_track_count_tooltip(4, 4, None),
            "4 tracks in group · double-click to set limit"
        );
        assert_eq!(
            group_track_count_tooltip(1, 3, None),
            "1 of 3 tracks visible in group · double-click to set limit"
        );
        assert_eq!(
            group_track_count_tooltip(4, 4, Some(4)),
            "4 / 4 tracks in group · double-click to edit limit"
        );
        assert_eq!(
            group_track_count_tooltip(5, 5, Some(4)),
            "5 / 4 tracks in group (over limit) · double-click to edit limit"
        );
        assert_eq!(
            group_track_count_tooltip(2, 5, Some(4)),
            "2 of 5 tracks visible in group (limit 4) · double-click to edit limit"
        );
        assert_eq!(
            group_track_count_tooltip(5, 6, Some(4)),
            "5 of 6 tracks visible in group (over limit 4) · double-click to edit limit"
        );
    }
}
