//! Compare a controlled reference to the reducer without needing a live source.
use super::*;
use gpui::{Hsla, PathBuilder, canvas, point};
use hex_devices::device_previews::{CrushPreview, native_crush_preview as preview};
use modulators::live_shape::{self, Shape, Subject};

fn amplitude(sample: f32) -> f32 {
    (0.5 + 0.46 * sample).clamp(0., 1.)
}

fn result(probe: &CrushPreview) -> Vec<[f32; 2]> {
    let n = probe.input.len();
    let mut line = Vec::with_capacity(n * 2 + 1);
    for (i, &output) in probe.output.iter().enumerate() {
        line.push([i as f32 / n as f32, amplitude(output)]);
        if probe.dry < 1. {
            // The held part is flat between samples. The dry part still follows the input.
            let slope = probe.dry * (probe.input[(i + 1) % n] - probe.input[i]);
            line.push([(i + 1) as f32 / n as f32, amplitude(output + slope)]);
        }
    }
    // The reference spans two whole cycles, including the last sample interval.
    if probe.dry == 1. {
        line.push([1., amplitude(probe.input[0])]);
    }
    line
}

pub(super) fn display(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let processed = active.color(theme::PaletteRole::WarmAccent);
    let rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let subject = Subject::effect(device, &metadata.parameters);
    let Some(probe) = subject
        .displayed(view)
        .and_then(|state| preview(&state, rate).ok())
    else {
        return div().flex_1().child(theme::text("preview unavailable"));
    };
    let input = probe
        .input
        .iter()
        .chain(probe.input.first())
        .enumerate()
        .map(|(i, &sample)| [i as f32 / probe.input.len() as f32, amplitude(sample)])
        .collect::<Vec<_>>();
    let output = result(&probe);
    let span_ms = probe.span_ms;
    let live = live_shape::placed(
        view,
        cx,
        subject,
        div().absolute().inset_0(),
        move |state| Some(Shape::curve(result(&probe.with_state(state).ok()?))),
    );
    let wave = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let at = |[x, y]: [f32; 2]| {
                point(
                    bounds.left() + bounds.size.width * x,
                    bounds.bottom() - bounds.size.height * y,
                )
            };
            let mut grid = PathBuilder::stroke(px(0.5));
            for n in 1..8 {
                let x = n as f32 / 8.;
                grid.move_to(at([x, 0.]));
                grid.line_to(at([x, 1.]));
            }
            grid.move_to(at([0., 0.5]));
            grid.line_to(at([1., 0.5]));
            if let Ok(path) = grid.build() {
                window.paint_path(path, rgb(style.rail));
            }
            let mut fill = PathBuilder::fill();
            fill.move_to(at([0., 0.5]));
            for &p in &output {
                fill.line_to(at(p));
            }
            fill.line_to(at([1., 0.5]));
            fill.close();
            if let Ok(path) = fill.build() {
                window.paint_path(path, Hsla::from(rgb(processed)).opacity(0.15));
            }
            // Mark the leading corner of longer steps. Leave single-sample
            // changes and the continuous dry reference unobstructed.
            for &[previous, start, end, next] in output.array_windows() {
                if previous[0] == start[0] && (previous[1] - start[1]).abs() > 0.025 && end == next
                {
                    window.paint_quad(
                        gpui::fill(
                            Bounds::centered_at(at(start), gpui::size(px(3.), px(3.))),
                            rgb(processed),
                        )
                        .corner_radii(px(1.5)),
                    );
                }
            }
            for (points, color, width) in [(input, style.muted, 1.), (output, processed, 1.5)] {
                let mut line = PathBuilder::stroke(px(width));
                for (i, p) in points.into_iter().enumerate() {
                    if i == 0 {
                        line.move_to(at(p));
                    } else {
                        line.line_to(at(p));
                    }
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, rgb(color));
                }
            }
        },
    )
    .size_full();
    let preview = div()
        .flex()
        .flex_col()
        .size_full()
        .px(px(6.))
        .debug_selector(move || format!("crush-preview-{}", device.value()))
        .child(
            div()
                .flex()
                .justify_between()
                .text_color(rgb(style.muted))
                .text_size(px(10.))
                .child(theme::text("reference"))
                .child(theme::text(format!("{span_ms:.1} ms")))
                .child(div().text_color(rgb(processed)).child(theme::text("crush"))),
        )
        .child(div().relative().flex_1().child(wave).children(live));
    crate::device_composition::plot(active, preview)
}

#[cfg(all(test, feature = "ui-test-support"))]
#[test]
fn waveform_covers_every_sample_interval() {
    use hex_devices::redux::{REDUX_TYPE_ID, parameter::DRY_WET};
    let state = hex_engine::default_native_device_state(REDUX_TYPE_ID).unwrap();
    let wet = preview(&state, 48_000).unwrap();
    let wave = result(&wet);
    assert_eq!(wave[2][0], 1. / wet.output.len() as f32);
    assert_eq!(
        wave.last(),
        Some(&[1., amplitude(*wet.output.last().unwrap())])
    );
    let dry = hex_engine::patch_native_device_parameter(&state, DRY_WET, ParameterValue::Float(0.))
        .unwrap();
    let wave = result(&preview(&dry, 48_000).unwrap());
    assert_eq!(wave.last(), Some(&[1., wave[0][1]]));
}
