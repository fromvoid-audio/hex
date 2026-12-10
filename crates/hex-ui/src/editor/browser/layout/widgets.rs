//! Shared browser row, icon, heading, divider, and tooltip styling helpers.
use super::*;

pub(in crate::editor::browser) fn browser_label_tooltip(
    label: impl AsRef<str>,
    cx: &mut App,
) -> gpui::AnyView {
    cx.new(|_| crate::editor::transport::MiniTooltip {
        kind: crate::tooltips::Kind::Identification,
        description: label.as_ref().to_owned().into(),
    })
    .into()
}

pub(super) fn browser_caption(value: impl AsRef<str>) -> Div {
    div().text_xs().child(theme::text(value))
}

pub(super) fn browser_vector_icon(active_theme: theme::ActiveTheme, path: &'static str) -> Div {
    browser_vector_icon_colored(path, active_theme.color(theme::PaletteRole::Text))
}

pub(super) fn browser_vector_icon_colored(path: &'static str, ink: u32) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .child(gpui::svg().path(path).size(px(14.0)).text_color(rgb(ink)))
}

pub(super) fn picker_icon(icon: Div) -> Div {
    let icon = icon.whitespace_nowrap();
    div()
        .w(px(PICKER_CONTROL_SIZE))
        .h(px(PICKER_ROW_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(icon)
}

// Width/minimum-resize custody stays independent of compact row height.
pub(super) fn picker_ink(active_theme: theme::ActiveTheme, active: bool, missing: bool) -> u32 {
    selection_ink(
        active_theme,
        active,
        if missing {
            theme::PaletteRole::Muted
        } else {
            theme::PaletteRole::Text
        },
    )
}

pub(in crate::editor::browser) fn selection_ink(
    active_theme: theme::ActiveTheme,
    active: bool,
    idle: theme::PaletteRole,
) -> u32 {
    if active {
        theme::readable_text(
            active_theme.color(theme::PaletteRole::Secondary),
            active_theme.color(theme::PaletteRole::Background),
        )
    } else {
        active_theme.color(idle)
    }
}

/// One visual row contract for files, native devices, plugins and virtual groups.
pub(in crate::editor::browser) fn result_row(
    active_theme: theme::ActiveTheme,
    selected: bool,
) -> Div {
    div()
        .h(px(ROW_HEIGHT))
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .px_1()
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .bg(rgb(active_theme.color(if selected {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Surface
        })))
        .when(!selected, |row| {
            row.hover(move |style| style.bg(rgb(active_theme.color(theme::PaletteRole::Hover))))
        })
        .text_size(px(10.0))
        .line_height(px(ROW_HEIGHT))
        .text_color(rgb(selection_ink(
            active_theme,
            selected,
            theme::PaletteRole::Text,
        )))
}

pub(in crate::editor::browser) fn result_label(
    active_theme: theme::ActiveTheme,
    value: impl AsRef<str>,
    selected: bool,
    idle: theme::PaletteRole,
) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .line_clamp(1)
        .text_ellipsis()
        .h(px(ROW_HEIGHT))
        .text_size(px(10.0))
        .line_height(px(ROW_HEIGHT))
        .text_color(rgb(selection_ink(active_theme, selected, idle)))
        .child(theme::text(value))
}

pub(super) fn picker_row(active_theme: theme::ActiveTheme, active: bool, missing: bool) -> Div {
    div()
        .h(px(PICKER_ROW_HEIGHT))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .items_center()
        .gap_1()
        .bg(rgb(active_theme.color(if active {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Surface
        })))
        .text_color(rgb(picker_ink(active_theme, active, missing)))
}

// Keep the full capture gutter independent of its visible separator. The leading
// line adjoins the existing 1px panel border without consuming layout width.
pub(in crate::editor::browser) fn resize_divider_line(
    active_theme: theme::ActiveTheme,
    group: &'static str,
    selector: &'static str,
    active: bool,
) -> Div {
    div()
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .w(px(1.0))
        .h_full()
        .bg(rgb(active_theme.color(if active {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Border
        })))
        .group_hover(group, move |style| {
            style.bg(rgb(active_theme.color(theme::PaletteRole::Secondary)))
        })
        .debug_selector(move || selector.to_owned())
}

// Centered 1px line inside the 3px dark workspace crevice: invisible when idle
// so the crevice matches adjacent panel seams, lighting cyan on hover/drag.
pub(in crate::editor::browser) fn crevice_resize_divider_line(
    active_theme: theme::ActiveTheme,
    group: &'static str,
    selector: &'static str,
    active: bool,
) -> Div {
    div()
        .absolute()
        .left(px(1.0))
        .top(px(0.0))
        .w(px(1.0))
        .h_full()
        .bg(rgb(if active {
            active_theme.color(theme::PaletteRole::Secondary)
        } else {
            theme::workspace_gutter_fill(active_theme)
        }))
        .group_hover(group, move |style| {
            style.bg(rgb(active_theme.color(theme::PaletteRole::Secondary)))
        })
        .debug_selector(move || selector.to_owned())
}

pub(super) fn browser_divider(active_theme: theme::ActiveTheme) -> Div {
    div()
        .border_b_1()
        .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
}

// Keep the same line box at every picker width: labels clip rather than
// wrapping, ellipsizing or removing rows when the icon-only width is reached.
pub(super) fn picker_label(value: impl AsRef<str>) -> Div {
    browser_caption(value)
        .text_size(px(10.0))
        .line_height(px(PICKER_ROW_HEIGHT))
        .h(px(PICKER_ROW_HEIGHT))
        .flex_1()
        .min_w_0()
        .whitespace_nowrap()
        .overflow_hidden()
}

pub(super) fn picker_heading(active_theme: theme::ActiveTheme, value: &str) -> Div {
    browser_heading(active_theme, value)
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .whitespace_nowrap()
}

// Keep the original heading's text line box laid out, but do not paint its
// descendants at the exact icon-only minimum. The separator is an overlay, so
// neither its height nor text length can move subsequent source rows.
pub(super) fn picker_group_heading(
    active_theme: theme::ActiveTheme,
    value: &'static str,
    compact: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(gpui::SharedString::from(format!(
            "browser-picker-heading-{value}"
        )))
        .debug_selector(move || format!("browser-picker-heading-{value}"))
        .relative()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .child(
            div()
                .w_full()
                .min_w_0()
                .when(compact, |line| line.invisible())
                .child(
                    picker_heading(active_theme, value)
                        .debug_selector(move || format!("browser-picker-heading-text-{value}")),
                ),
        )
        .when(compact, |heading| {
            heading.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(PICKER_CONTROL_SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(PICKER_CONTROL_SIZE - 2.0 * PICKER_RESIZE_WIDTH))
                            .h(px(PICKER_BORDER_WIDTH))
                            .bg(rgb(active_theme.color(theme::PaletteRole::Muted)))
                            .debug_selector(move || format!("browser-picker-heading-mark-{value}")),
                    ),
            )
        })
        .tooltip(move |_, cx| browser_label_tooltip(value, cx))
}

pub(super) const BROWSER_HEADING_TEXT_SIZE: f32 = 9.0;
const BROWSER_HEADING_MUTED_OPACITY: f32 = 0.55;

pub(super) fn browser_heading(active_theme: theme::ActiveTheme, value: &str) -> Div {
    div()
        .text_size(px(BROWSER_HEADING_TEXT_SIZE))
        .overflow_hidden()
        .px_2()
        .py_1()
        .text_color(
            gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Muted)))
                .opacity(BROWSER_HEADING_MUTED_OPACITY),
        )
        .child(theme::text(value))
}
