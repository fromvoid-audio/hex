use super::*;
use gpui::{TextRun, fill, point, size};
use hex_audio::spectrum::maximum_frequency_hz;
use history::{SCALE, SECONDS};

impl Render for Spectrogram {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style =
            theme::device_style(theme::ActiveTheme::get(cx), theme::DeviceStyleRole::Display);
        let button = |id: &'static str, label, tip| {
            crate::editor::waveform::button(&**cx, label, tip, (id, 0))
                .debug_selector(move || id.into())
                .w(px(72.))
                .whitespace_nowrap()
        };
        let editor = self.editor.clone();
        let mut controls = div()
            .flex()
            .items_center()
            .h(px(23.))
            .flex_shrink_0()
            .gap(px(3.));
        if self.floating.is_some() {
            controls = controls.child(
                button(
                    "spectrogram-dock",
                    "dock",
                    "return the spectrogram to insight",
                )
                .on_click(move |_, window, cx| {
                    let _ = editor.update(cx, |v, cx| v.dock_spectrogram(window, cx));
                }),
            );
        } else {
            let placement = editor.clone();
            controls = controls
                .child(
                    button(
                        "show-spectrum",
                        "spectrum",
                        "return to the spectrum display",
                    )
                    .on_click(move |_, _, cx| {
                        let _ = editor.update(cx, |v, cx| v.leave_spectrogram(cx));
                    }),
                )
                .child(
                    button(
                        "spectrogram-pop-out",
                        "pop out",
                        "open the spectrogram in its own window",
                    )
                    .on_click(move |_, window, cx| {
                        let _ = placement.update(cx, |v, cx| v.pop_out_spectrogram(window, cx));
                    }),
                );
        }
        let image = self.image.clone();
        let upper = self
            .source
            .and_then(|(_, _, rate)| maximum_frequency_hz(rate))
            .unwrap_or(20_000.);
        let plot = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let area = Bounds::new(
                    point(bounds.left() + px(36.), bounds.top()),
                    size(bounds.size.width - px(40.), bounds.size.height - px(15.)),
                );
                if area.size.width < px(1.) || area.size.height < px(1.) {
                    return;
                }
                if let Some(image) = image {
                    let _ = window.paint_image(area, Default::default(), image, 0, false);
                } else {
                    window.paint_quad(fill(area, rgb(SCALE[0])));
                }
                paint_axes(area, upper, style, window, cx);
            },
        )
        .absolute()
        .inset_0();
        let message = self
            .message
            .as_deref()
            .or_else(|| self.image.is_none().then_some("waiting for mix audio"));
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(rgb(style.background))
            .text_size(px(10.))
            .line_height(px(12.))
            .text_color(rgb(style.muted))
            .child(
                controls
                    .child(
                        div()
                            .pl_1()
                            .text_color(rgb(style.accent))
                            .child(theme::text("spectrogram · mix")),
                    )
                    .child(div().ml_auto().pr_1().child(theme::text("−90")))
                    .children(
                        SCALE
                            .into_iter()
                            .map(|color| div().w(px(12.)).h(px(7.)).bg(rgb(color))),
                    )
                    .child(div().px_1().child(theme::text("0 dbfs"))),
            )
            .child(
                div()
                    .debug_selector(|| "spectrogram-plot".into())
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(plot)
                    .children(message.map(|text| {
                        div()
                            .debug_selector(|| "spectrogram-message".into())
                            .bg(rgb(style.background))
                            .text_color(rgb(style.text))
                            .px_1()
                            .child(theme::text(text))
                    })),
            )
    }
}

fn paint_axes(
    area: Bounds<Pixels>,
    upper: f32,
    style: ControlStyle,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let font = window.text_style().font();
    let label = |text: &'static str, window: &mut Window| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: rgb(style.muted).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(text.into(), px(9.), &[run], None)
    };
    let grid = Hsla::from(rgb(0xffffff)).opacity(0.10);
    let mut previous = area.bottom() + px(8.);
    for (hz, text) in [
        (20., "20 hz"),
        (50., "50"),
        (100., "100"),
        (200., "200"),
        (500., "500"),
        (1000., "1k"),
        (2000., "2k"),
        (5000., "5k"),
        (10000., "10k"),
        (20000., "20k"),
    ] {
        if hz > upper {
            break;
        }
        let y = area.bottom()
            - area.size.height * ((hz / MIN_PLOT_HZ).ln() / (upper / MIN_PLOT_HZ).ln());
        let top = (y - px(6.)).max(area.top()).min(area.bottom() - px(12.));
        if previous - top < px(12.) {
            continue;
        }
        previous = top;
        let line = label(text, window);
        let _ = line.paint(
            point(area.left() - line.width - px(5.), top),
            px(12.),
            window,
            cx,
        );
        window.paint_quad(fill(
            Bounds::new(point(area.left(), y), size(area.size.width, px(1.))),
            grid,
        ));
    }
    for (index, text) in ["−10 s", "−8", "−6", "−4", "−2", "now"]
        .into_iter()
        .enumerate()
    {
        let x = area.left() + area.size.width * (index as f32 * 2. / SECONDS as f32);
        let line = label(text, window);
        let left = (x - line.width * 0.5)
            .max(area.left())
            .min(area.right() - line.width);
        let _ = line.paint(point(left, area.bottom() + px(1.)), px(12.), window, cx);
        window.paint_quad(fill(
            Bounds::new(point(x, area.top()), size(px(1.), area.size.height)),
            grid,
        ));
    }
}
