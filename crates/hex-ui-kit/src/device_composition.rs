//! Production device geometry shared by the editor and disposable native galleries.
//! Slots contain already-bound controls. This module owns no entities, editing,
//! devices, project state or audio work, and selects no device-specific colors.
use crate::theme::{self, DeviceStyleRole, ThemeSource};
use gpui::{Div, IntoElement, SharedString, div, prelude::*, px, rgb};
use hex_widgets::{DeviceLayout, DeviceSectionSurface, device_compact_section, device_layout};

/// Every native device uses one 200 px host, including its left header and outline.
pub const FRAME_HEIGHT: f32 = 200.0;
pub const BODY_HEIGHT: f32 = FRAME_HEIGHT - 2.0 * hex_widgets::DEVICE_FRAME_BORDER_WIDTH;
pub const GENERIC_FRAME_WIDTH: f32 = 286.0;
pub const SAMPLER_FRAME_WIDTH: f32 = 1040.0;
pub const UTILITY_FRAME_WIDTH: f32 = 144.0;
pub const SATURATOR_FRAME_WIDTH: f32 = 336.0;
pub const EQ_FRAME_WIDTH: f32 = 600.0;
pub const DELAY_FRAME_WIDTH: f32 = 500.0;
pub const LIMITER_FRAME_WIDTH: f32 = 300.0;
pub const COMPRESSOR_FRAME_WIDTH: f32 = 618.0;
pub const OVERDRIVE_FRAME_WIDTH: f32 = 220.0;
pub const RATTLE_FRAME_WIDTH: f32 = 168.0;
pub const GATE_FRAME_WIDTH: f32 = 476.0;
pub const REVERB_FRAME_WIDTH: f32 = 608.0;
pub const AUTO_PAN_FRAME_WIDTH: f32 = 452.0;
pub const CHORUS_FRAME_WIDTH: f32 = 284.0;
pub const SHIFTER_FRAME_WIDTH: f32 = 556.0;
pub const VECTOR_SHELL_WIDTH: f32 = 176.0;
pub const VECTOR_DETAIL_WIDTH: f32 = 220.0;
pub const VECTOR_ADVANCED_DETAIL_WIDTH: f32 = 340.0;
pub const VECTOR_OPTIONS_WIDTH: f32 = 80.0;
pub const VECTOR_WAVEFORM_WIDTH: f32 = 220.0;
pub const VECTOR_PREVIEW_WIDTH: f32 = 2.0 * hex_widgets::MICRO_DIAL_WIDTH + 148.0;
pub const VECTOR_PERFORMANCE_COLUMN_WIDTH: f32 = hex_widgets::MICRO_DIAL_WIDTH + 6.0;
pub const VECTOR_WIDTH: f32 = VECTOR_SHELL_WIDTH
    + VECTOR_DETAIL_WIDTH
    + VECTOR_PREVIEW_WIDTH
    + VECTOR_PERFORMANCE_COLUMN_WIDTH
    + 30.0;

pub fn body(theme: impl ThemeSource) -> Div {
    hex_widgets::device_body(theme::device_style(theme, DeviceStyleRole::Layout))
        .w_full()
        .h(px(BODY_HEIGHT))
        .min_h_0()
}

/// Registered devices without a specialized arrangement use this same surface.
pub fn wrapped_body(theme: impl ThemeSource, controls: impl IntoIterator<Item = Div>) -> Div {
    let theme = theme.active_theme();
    body(theme)
        .flex_wrap()
        .content_start()
        .gap(px(hex_widgets::DEVICE_ROW_GUTTER))
        .children(controls.into_iter().map(|control| {
            hex_widgets::device_dense_section(
                theme::device_style(theme, DeviceStyleRole::Layout),
                DeviceSectionSurface::Rail,
            )
            .flex_shrink_0()
            .child(control)
        }))
}

/// Shared windowed generic body; the widget owns its surface/corner inset.
pub fn windowed_body(theme: impl ThemeSource, content: impl IntoElement) -> Div {
    hex_widgets::device_windowed_body(theme::device_style(theme, DeviceStyleRole::Layout), content)
        .w_full()
        .h(px(BODY_HEIGHT))
        .min_h_0()
}

/// One unsupported-state presentation for instruments, Track and Return effects.
/// The outer caller supplies its device ID; the nested scroll ID is scoped by it.
pub fn unsupported_body(theme: impl ThemeSource, message: SharedString) -> Div {
    let theme = theme.active_theme();
    let style = theme::device_style(theme, DeviceStyleRole::ErrorDisplay);
    body(theme).child(
        device_compact_section(style, DeviceSectionSurface::Display)
            .id("device-unsupported-content")
            .w_full()
            .h_full()
            .overflow_y_scroll()
            .p(px(5.0))
            .text_xs()
            .text_color(rgb(style.text))
            .child(theme::text(message)),
    )
}

/// Degraded VST3 presentation showing the actual failure reason and an
/// actionable per-device reload control while healthy devices keep playing.
pub fn degraded_body(
    theme: impl ThemeSource,
    message: SharedString,
    footer: impl IntoElement,
) -> Div {
    let theme = theme.active_theme();
    let style = theme::device_style(theme, DeviceStyleRole::ErrorDisplay);
    body(theme).child(
        device_compact_section(style, DeviceSectionSurface::Display)
            .id("device-degraded-content")
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(6.0))
            .overflow_y_scroll()
            .p(px(6.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(style.text))
                    .child(theme::text(message)),
            )
            .child(div().flex().items_center().child(footer)),
    )
}

pub fn rail_column() -> Div {
    device_layout(DeviceLayout::Column).gap(px(hex_widgets::DEVICE_ROW_GUTTER))
}

pub fn compact_rail(theme: impl ThemeSource, content: impl IntoElement) -> Div {
    device_compact_section(
        theme::device_style(theme, DeviceStyleRole::Layout),
        DeviceSectionSurface::Rail,
    )
    .h_full()
    .child(content)
}

pub fn dense_rail(theme: impl ThemeSource, content: impl IntoElement) -> Div {
    hex_widgets::device_dense_section(
        theme::device_style(theme, DeviceStyleRole::Layout),
        DeviceSectionSurface::Rail,
    )
    .h_full()
    .child(content)
}

/// Three peer controls share a single rail. The low-frequency tools stay
/// together beneath the full-band switches, inside the original Mix frame.
pub fn utility(
    theme: impl ThemeSource,
    channels: Div,
    dials: [Div; 3],
    switches: Div,
    bass: Div,
) -> Div {
    let theme = theme.active_theme();
    let style = theme::device_style(theme, DeviceStyleRole::Layout);
    let [width, balance, gain] = dials;
    let divider = || hex_widgets::device_divider(style).h(px(40.0));
    let rail = || {
        device_compact_section(style, DeviceSectionSurface::Rail)
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .flex_shrink_0()
    };
    body(theme)
        .w(px(140.0))
        .flex_col()
        .items_center()
        .justify_between()
        .pt(px(9.0))
        .pb(px(6.0))
        .child(channels)
        .child(
            rail()
                .debug_selector(|| "utility-dials".into())
                .h(px(95.0))
                .child(width)
                .child(divider())
                .child(balance)
                .child(divider())
                .child(gain),
        )
        .child(switches)
        .child(
            rail()
                .debug_selector(|| "utility-bass".into())
                .h(px(27.0))
                .child(bass),
        )
}

pub fn utility_row() -> Div {
    device_layout(DeviceLayout::Row)
        .gap(px(2.0))
        .w(px(130.0))
        .h(px(14.0))
        .flex_shrink_0()
        .items_center()
        .justify_between()
}

/// A graph receives one rounded boundary. Vertical insets preserve its width.
pub fn plot(theme: impl ThemeSource, content: impl IntoElement) -> Div {
    device_compact_section(
        theme::device_style(theme, DeviceStyleRole::Layout),
        DeviceSectionSurface::Display,
    )
    .debug_selector(|| "device-plot-section".into())
    .w_full()
    .flex_1()
    .min_h_0()
    .flex()
    .flex_col()
    .child(content)
}

pub fn control_row(theme: impl ThemeSource) -> Div {
    hex_widgets::device_section(
        theme::device_style(theme, DeviceStyleRole::Layout),
        DeviceSectionSurface::Rail,
    )
    .w_full()
    .flex()
    .items_center()
}

pub fn stacked_plot(
    theme: impl ThemeSource,
    chooser: impl IntoElement,
    graph: impl IntoElement,
    range: impl IntoElement,
    controls: impl IntoElement,
) -> Div {
    let theme = theme.active_theme();
    body(theme)
        .flex_col()
        .gap(px(2.0))
        .py(px(3.0))
        .child(div().h(px(14.0)).flex_shrink_0().child(chooser))
        .child(plot(theme, graph))
        .child(range)
        .child(controls)
}

pub fn split_body(theme: impl ThemeSource, rail: impl IntoElement, main: impl IntoElement) -> Div {
    body(theme).gap(px(4.0)).py(px(3.0)).child(rail).child(main)
}

pub fn plot_column(
    theme: impl ThemeSource,
    toolbar: impl IntoElement,
    graph: impl IntoElement,
    footer: impl IntoElement,
) -> Div {
    rail_column()
        .w_full()
        .min_w_0()
        .h_full()
        .flex_1()
        .child(toolbar)
        .child(plot(theme, graph))
        .child(footer)
}

pub fn centered_rails(theme: impl ThemeSource, rails: impl IntoElement) -> Div {
    body(theme).justify_center().py(px(3.0)).child(rails)
}

pub fn paired_rails(
    theme: impl ThemeSource,
    first: impl IntoElement,
    second: impl IntoElement,
) -> Div {
    let theme = theme.active_theme();
    body(theme)
        .justify_between()
        .gap(px(2.0))
        .py(px(3.0))
        .child(dense_rail(theme, first))
        .child(dense_rail(theme, second))
}

pub fn three_pane(
    theme: impl ThemeSource,
    shell: impl IntoElement,
    detail: impl IntoElement,
    preview: impl IntoElement,
) -> Div {
    body(theme)
        .overflow_hidden()
        .child(shell)
        .child(detail)
        .child(preview)
}

/// Stable Vector inspector and tab slots; the owner retains focus and page state.
pub fn tabbed_detail(
    theme: impl ThemeSource,
    detail: impl IntoElement,
    tabs: impl IntoElement,
    width: f32,
) -> Div {
    hex_widgets::device_display(theme::device_style(theme, DeviceStyleRole::Layout))
        .flex_1()
        .w(px(width))
        .min_w_0()
        .h_full()
        .child(detail)
        .child(
            div()
                .absolute()
                .top(px(86.0))
                .left_0()
                .w(px(VECTOR_DETAIL_WIDTH))
                .px(px(4.0))
                .child(tabs),
        )
}

/// Shared graph-dominant EQ geometry. Caller supplies the real bound controls.
/// The catalog uses these same slots with explicitly view-local fixtures.
pub fn eq_sidebar(
    id: impl Into<gpui::SharedString>,
    content: impl IntoElement,
    controls: impl IntoElement,
) -> gpui::Stateful<Div> {
    let id = id.into();
    let scroll_id = gpui::SharedString::from(format!("{id}-scroll"));
    div()
        .id(id)
        .w(px(160.0))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .p(px(2.0))
        .gap(px(2.0))
        .text_size(px(8.0))
        .line_height(px(10.0))
        .child(
            div()
                .id(scroll_id)
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(content),
        )
        .child(div().w_full().h(px(14.0)).flex_shrink_0().child(controls))
}

pub fn eq_graph_body(
    theme: impl ThemeSource,
    graph: impl IntoElement,
    sidebar: impl IntoElement,
) -> Div {
    let theme = theme.active_theme();
    body(theme)
        .gap(px(2.0))
        .child(plot(theme, graph).min_w_0())
        .child(sidebar)
}
