//! Shared section paint; owners retain input, selection and project custody.
use crate::theme;
use gpui::{
    Bounds, Div, PathBuilder, Pixels, Styled, Window, canvas, fill, point, prelude::*, px,
    relative, rgb, rgba, size,
};
use hex_project::{BeatTime, ElementColor, SectionId};

#[path = "section_surface/focus.rs"]
pub mod focus;

/// The gesture owner retains this display state until its edit is acknowledged.
#[derive(Clone, Copy, Default)]
pub struct Hover {
    pub held: [Option<SectionId>; 2],
    pub pointer: Option<BeatTime>,
}

impl Hover {
    pub fn contains(self, id: Option<SectionId>, start: BeatTime, end: BeatTime) -> bool {
        id.is_some_and(|id| self.held.contains(&Some(id)))
            || self
                .pointer
                .is_some_and(|beat| start <= beat && beat <= end)
    }
}

/// Visual and geometric inputs for [`surface`].
pub struct SectionSurfaceSpec {
    pub bounds: (f32, f32),
    pub pixel_width: f32,
    pub chamfer: f32,
    pub color: ElementColor,
    pub selected: bool,
    pub hovered: bool,
    pub focus_border: theme::SectionFocusBorder,
    pub coverage: Option<SectionCoverage>,
}

/// Main's section body and its opaque header share identity and hover colors.
pub fn surface(theme: impl theme::ThemeSource, spec: SectionSurfaceSpec) -> Div {
    let SectionSurfaceSpec {
        bounds: (left, width),
        pixel_width,
        chamfer,
        color,
        selected,
        hovered,
        focus_border,
        coverage,
    } = spec;
    let active_theme = theme.active_theme();
    let colors = theme::section_colors(active_theme, color, selected, hovered);
    let hover = theme::section_colors(active_theme, color, selected, true);
    let focus_outline = theme::section_focus_border_color(active_theme, focus_border)
        .map(|border| (border, theme::SECTION_FOCUS_HATCH.outline_device_px));
    hex_widgets::rectangle_surface(left, width, pixel_width)
        .border_0()
        .cursor(gpui::CursorStyle::Arrow)
        .text_color(rgb(colors.1))
        .hover(move |style| style.text_color(rgb(hover.1)))
        .text_xs()
        .child(
            canvas(
                move |bounds, window, _| {
                    let rects = fill_rects(bounds, chamfer)?;
                    if let Some(coverage) = coverage {
                        coverage.record(rects, window);
                    }
                    Some(rects)
                },
                move |bounds, rects, window, _| {
                    let Some(rects) = rects else {
                        return;
                    };
                    let over = hovered || bounds.contains(&window.mouse_position());
                    let colors = theme::section_colors(active_theme, color, selected, over);
                    let hover_outline =
                        over && focus_border != theme::SectionFocusBorder::SelectionOnly;
                    let outline = focus_outline
                        .or_else(|| (selected || hover_outline).then_some((colors.2, 1.0)));
                    paint_fills(bounds, chamfer, colors.0, outline, rects, window);
                },
            )
            .absolute()
            .inset_0(),
        )
}

/// A quiet marker body with an explicit stronger outline. Input/custody stay
/// with the host; this layer is retained with its exact released preview.
pub fn marker_only_overlay(color: ElementColor, chamfer: f32, selected: bool) -> Div {
    gpui::div().absolute().inset_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let (fill, outline) = theme::section_marker_only_colors(cx, color, selected);
                paint(bounds, chamfer, fill, None, window);
                paint_outline(
                    bounds,
                    chamfer,
                    outline,
                    theme::SECTION_MARKER_ONLY_OUTLINE_DEVICE_PX,
                    window,
                );
            },
        )
        .absolute()
        .inset_0(),
    )
}

/// Match device-chain insertion/replace feedback through its shared secondary
/// palette token and two-pixel insertion width. Hosts project original targets.
pub fn insertion_indicator(theme: impl theme::ThemeSource, left: f32) -> Div {
    gpui::div()
        .absolute()
        .left(relative(left))
        .top_0()
        .bottom_0()
        .w(px(2.0))
        .bg(rgb(theme::color_in(theme, theme::PaletteRole::Secondary)))
}
pub fn replacement_indicator(theme: impl theme::ThemeSource, left: f32, width: f32) -> Div {
    let color = theme::color_in(theme, theme::PaletteRole::Secondary);
    gpui::div()
        .absolute()
        .left(relative(left))
        .w(relative(width))
        .top_0()
        .bottom_0()
        .border_2()
        .border_color(rgb(color))
        .bg(rgba((color << 8) | 0x22))
}

/// Header height follows the host's lane minimum while sharing production paint.
pub fn header(
    theme: impl theme::ThemeSource,
    color: ElementColor,
    selected: bool,
    hovered: bool,
    minimum: f32,
) -> Div {
    let active_theme = theme.active_theme();
    let colors = theme::section_colors(active_theme, color, selected, hovered);
    let hover = theme::section_colors(active_theme, color, selected, true);
    hex_widgets::rectangle_body(0.0, minimum)
        .h(px(minimum))
        .min_h(px(minimum))
        .max_h(gpui::relative(1.0))
        .text_color(rgb(colors.1))
        .text_xs()
        .line_height(px(14.0))
        .px_1()
        .overflow_hidden()
        .hover(move |style| style.text_color(rgb(hover.1)))
}

pub use geometry::{CHAMFER, cut};
pub use hex_ui_model::section_geometry as geometry;
#[path = "section_surface/coverage.rs"]
mod coverage;
pub use coverage::SectionCoverage;

#[derive(Clone, Copy)]
struct SectionFillRects {
    upper: Bounds<Pixels>,
    lower_left: Option<Bounds<Pixels>>,
    cut: f32,
}

fn fill_rects(bounds: Bounds<Pixels>, requested: f32) -> Option<SectionFillRects> {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let cut = cut(width, height, requested);
    let upper = Bounds::new(bounds.origin, size(bounds.size.width, px(height - cut)));
    let lower_left = (cut > 0.0).then(|| {
        Bounds::new(
            point(bounds.left(), bounds.top() + px(height - cut)),
            size(
                px(geometry::miniature_right(width, height, cut, height)),
                px(cut),
            ),
        )
    });
    Some(SectionFillRects {
        upper,
        lower_left,
        cut,
    })
}

pub fn paint(
    bounds: Bounds<Pixels>,
    requested: f32,
    color: u32,
    outline: Option<u32>,
    window: &mut Window,
) {
    if let Some(rects) = fill_rects(bounds, requested) {
        paint_fills(
            bounds,
            requested,
            color,
            outline.map(|color| (color, 1.0)),
            rects,
            window,
        );
    }
}

fn paint_fills(
    bounds: Bounds<Pixels>,
    requested: f32,
    color: u32,
    outline: Option<(u32, f32)>,
    rects: SectionFillRects,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let cut = rects.cut;
    window.paint_quad(fill(rects.upper, rgb(color)));
    if let Some(lower_left) = rects.lower_left {
        window.paint_quad(fill(lower_left, rgb(color)));
        // Overlap only the internal joins by one physical pixel so their
        // antialiasing cannot leave hairline gaps between the filled pieces.
        let overlap = cut.min(1.0 / window.scale_factor());
        let mut corner = PathBuilder::fill();
        for (index, [x, y]) in [
            [width - cut - overlap, height - cut - overlap],
            [width, height - cut - overlap],
            [width, height - cut],
            [width - cut, height],
            [width - cut - overlap, height],
        ]
        .into_iter()
        .enumerate()
        {
            let p = point(bounds.left() + px(x), bounds.top() + px(y));
            if index == 0 {
                corner.move_to(p);
            } else {
                corner.line_to(p);
            }
        }
        corner.close();
        if let Ok(path) = corner.build() {
            window.paint_path(path, rgb(color));
        }
    }
    if let Some((color, device_px)) = outline {
        paint_outline(bounds, requested, color, device_px, window);
    }
}

fn paint_outline(
    bounds: Bounds<Pixels>,
    requested: f32,
    color: u32,
    device_width: f32,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let scale = window.scale_factor();
    if ![width, height, scale, device_width]
        .into_iter()
        .all(f32::is_finite)
        || scale <= 0.0
        || device_width <= 0.0
    {
        return;
    }
    if width >= 2.0 * device_width / scale && height >= 2.0 * device_width / scale {
        let cut = cut(width, height, requested);
        let inset = device_width / (2.0 * scale);
        let mut path = PathBuilder::stroke(px(device_width / scale));
        for (i, [x, y]) in [
            [inset, inset],
            [width - inset, inset],
            [width - inset, height - cut - inset],
            [width - cut - inset, height - inset],
            [inset, height - inset],
        ]
        .into_iter()
        .enumerate()
        {
            let p = point(bounds.left() + px(x), bounds.top() + px(y));
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(color));
        }
    }
}
