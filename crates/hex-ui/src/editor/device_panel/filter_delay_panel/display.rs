//! The time lanes and the frequency plot share tap order and colour.
use super::*;
use gpui::{Hsla, PathBuilder, canvas, point};
use hex_devices::device_previews::{FilterDelayTap, native_filter_delay_preview as preview};
use modulators::live_shape::{self, Shape, Subject};
use theme::PaletteRole;

const LABEL_WIDTH: f32 = 40.;
const ECHO_POINTS: usize = 5;

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    spectrum: Div,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let subject = Subject::effect(device, &metadata.parameters);
    let Some(taps) = subject
        .displayed(view)
        .and_then(|state| preview(&state).ok())
    else {
        return div().flex_1().child(theme::text("preview unavailable"));
    };
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let colors = [
        PaletteRole::Secondary,
        PaletteRole::WarmAccent,
        PaletteRole::Success,
    ]
    .map(|role| active.color(role));
    let grid = active.color(PaletteRole::Muted);
    let mut time = div()
        .flex()
        .flex_col()
        .size_full()
        .px(px(7.))
        .gap(px(2.))
        .debug_selector(move || format!("filter-delay-echoes-{}", device.value()))
        .child(
            div()
                .flex()
                .child(div().w(px(LABEL_WIDTH)).child(theme::text("echoes")))
                .child(scale(["0", "250", "500", "750", "1 s"]).flex_1()),
        );
    let mut bands = div().flex_1().relative().mx(px(3.)).child(spectrum);
    for (i, tap) in taps.into_iter().enumerate() {
        let color = colors[i];
        let lane = div()
            .relative()
            .flex_1()
            .h_full()
            .child(trace(impulses(tap), color, grid, Plot::Echoes))
            .children(live_shape::placed(
                view,
                cx,
                subject,
                div().absolute().inset_0(),
                move |state| Some(Shape::curve(impulses(preview(state).ok()?[i]))),
            ));
        time = time.child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .child(
                    div()
                        .w(px(LABEL_WIDTH))
                        .text_color(rgb(color))
                        .child(theme::text(["left", "l+r", "right"][i])),
                )
                .child(lane),
        );
        bands = bands
            .child(trace(
                tap.band(rate).unwrap_or_default(),
                color,
                grid,
                Plot::Band { grid: i == 0 },
            ))
            .children(live_shape::placed(
                view,
                cx,
                subject,
                div().absolute().inset_0(),
                move |state| Some(Shape::curve(preview(state).ok()?[i].band(rate).ok()?)),
            ));
    }
    let filters = div()
        .flex()
        .flex_col()
        .size_full()
        .px(px(7.))
        .pt(px(3.))
        .gap(px(3.))
        .debug_selector(move || format!("filter-delay-bands-{}", device.value()))
        .child(effect_spectrum::legend(active))
        .child(bands)
        .child(scale(["20 hz", "200", "2k", "20 khz"]).mx(px(3.)));
    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .gap(px(3.))
        .text_size(px(10.))
        .text_color(rgb(grid))
        .child(crate::device_composition::plot(active, time))
        .child(crate::device_composition::plot(active, filters))
}

fn scale<const N: usize>(labels: [&'static str; N]) -> Div {
    div()
        .relative()
        .h(px(13.))
        .flex_shrink_0()
        .children(labels.into_iter().enumerate().map(|(i, label)| {
            let text = div().absolute().child(theme::text(label));
            if i == 0 {
                text.left_0()
            } else if i == N - 1 {
                text.right_0()
            } else {
                text.left(gpui::relative(i as f32 / (N - 1) as f32))
                    .ml(px(-12.))
                    .w(px(24.))
                    .text_center()
            }
        }))
}

fn impulses(tap: FilterDelayTap) -> Vec<[f32; 2]> {
    let echoes = tap.echoes();
    let width = echoes.first().map_or(0., |p| (p[0] * 0.7).min(0.055));
    echoes
        .into_iter()
        .flat_map(|[x, y]| -> [[f32; 2]; ECHO_POINTS] {
            let w = width.min(1. - x);
            [
                [x, 0.],
                [x, y],
                [x + w * 0.22, y * 0.45],
                [x + w * 0.55, y * 0.15],
                [x + w, 0.],
            ]
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Plot {
    Echoes,
    Band { grid: bool },
}

fn trace(points: Vec<[f32; 2]>, color: u32, grid: u32, plot: Plot) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |[x, y]: [f32; 2]| {
                point(
                    bounds.left() + bounds.size.width * x,
                    bounds.bottom() - bounds.size.height * y,
                )
            };
            let echo = matches!(plot, Plot::Echoes);
            if !matches!(plot, Plot::Band { grid: false }) {
                let mut lines = PathBuilder::stroke(px(0.5));
                let divisions = if echo { 4 } else { 3 };
                for i in 0..=divisions {
                    let x = i as f32 / divisions as f32;
                    lines.move_to(at([x, 0.]));
                    lines.line_to(at([x, 1.]));
                }
                lines.move_to(at([0., 0.]));
                lines.line_to(at([1., 0.]));
                if let Ok(path) = lines.build() {
                    window.paint_path(path, Hsla::from(rgb(grid)).opacity(0.38));
                }
            }
            if points.is_empty() {
                return;
            }
            let mut fill = PathBuilder::fill();
            let mut line = PathBuilder::stroke(px(1.3));
            let mut peak = [0., 0.];
            for segment in points.chunks(if echo { ECHO_POINTS } else { points.len() }) {
                let Some((&start, rest)) = segment.split_first() else {
                    continue;
                };
                fill.move_to(at([start[0], 0.]));
                fill.line_to(at(start));
                line.move_to(at(start));
                for &p in rest {
                    if p[1] > peak[1] {
                        peak = p;
                    }
                    fill.line_to(at(p));
                    line.line_to(at(p));
                }
                if let Some(end) = segment.last() {
                    fill.line_to(at([end[0], 0.]));
                }
                fill.close();
            }
            if let Ok(path) = fill.build() {
                window.paint_path(
                    path,
                    Hsla::from(rgb(color)).opacity(if echo { 0.42 } else { 0.12 }),
                );
            }
            if let Ok(path) = line.build() {
                window.paint_path(path, rgb(color));
            }
            if !echo && peak[1] > 0.0 {
                let size = gpui::size(px(4.), px(4.));
                window.paint_quad(
                    gpui::fill(Bounds::centered_at(at(peak), size), rgb(color))
                        .corner_radii(px(2.)),
                );
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}
