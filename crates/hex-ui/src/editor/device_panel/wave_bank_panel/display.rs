//! Draw the committed stereo gains. A stopped transport uses a single
//! control-side preview, including pending edits and the manual position.
use super::*;
use gpui::{Hsla, PathBuilder, canvas, point, size};
use std::sync::atomic::Ordering::Relaxed;
use theme::PaletteRole;

struct Display {
    resting: [f32; 32],
    reading: Option<[f32; 32]>,
    bars: bool,
    device: DeviceId,
    _tick: Subscription,
}

fn live(view: &EditorView, device: DeviceId) -> Option<[f32; 32]> {
    let status = view.audio_status()?;
    if !status.playing.load(Acquire)
        || status.render_fault.load(Relaxed)
        || status.device_fault.load(Relaxed)
        || status.shutdown_complete.load(Acquire)
    {
        return None;
    }
    device_meter::audible_meter(view, device, hex_devices::wave_bank::TYPE_ID)?.wave_bank()
}

pub(super) fn plot(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    bars: bool,
    tabs: Div,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let rate = view
        .state
        .as_ref()
        .map_or(48000, |s| s.project.sample_rate());
    let Some(resting) = modulators::live_shape::Subject::effect(device, &metadata.parameters)
        .displayed(view)
        .and_then(|state| {
            hex_devices::device_previews::native_wave_bank_preview(&state, rate).ok()
        })
    else {
        return div().flex_1().child(theme::text("preview unavailable"));
    };
    let editor = cx.entity();
    let display = cx.new(|cx: &mut Context<Display>| Display {
        resting,
        reading: live(view, device),
        bars,
        device,
        _tick: cx.subscribe(
            &editor,
            move |this, editor, _: &modulators::live::Tick, cx| {
                let next = live(editor.read(cx), device);
                if this.reading != next {
                    this.reading = next;
                    cx.notify();
                }
            },
        ),
    });
    let legend = div()
        .flex()
        .gap(px(8.))
        .items_center()
        .child(
            div()
                .text_color(rgb(active.color(PaletteRole::Secondary)))
                .child(theme::text("left")),
        )
        .child(
            div()
                .text_color(rgb(active.color(PaletteRole::WarmAccent)))
                .child(theme::text("right")),
        );
    let top = (rate as f32 * 0.45).min(20000.);
    let labels = div()
        .flex()
        .justify_between()
        .h(px(13.))
        .children((0..=3).map(|i| {
            let hz = 20. * (top / 20.).powf(i as f32 / 3.);
            let name = if i == 0 {
                "20 hz".to_owned()
            } else if hz < 1000. {
                format!("{hz:.0}")
            } else {
                format!("{:.1}k", hz / 1000.).replace(".0k", "k")
            };
            theme::text(name)
        }));
    let content = div()
        .flex()
        .flex_col()
        .size_full()
        .gap(px(2.))
        .px(px(5.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(legend)
                .child(tabs),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(view.device_overlay_slot_or_inline(display)),
        )
        .child(labels);
    crate::device_composition::plot(active, content)
}

impl Render for Display {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = theme::ActiveTheme::get(cx);
        let colors =
            [PaletteRole::Secondary, PaletteRole::WarmAccent].map(|role| active.color(role));
        let grid = Hsla::from(rgb(active.color(PaletteRole::Muted))).opacity(0.28);
        let levels = self.reading.unwrap_or(self.resting);
        #[cfg(all(test, feature = "ui-test-support"))]
        DRAWN.set(self.reading.map(|v| (self.device, v)));
        let bars = self.bars;
        let id = self.device.value();
        let kind = if bars { "bars" } else { "curve" };
        div()
            .size_full()
            .debug_selector(move || format!("wave-{kind}-{id}"))
            .child(
                canvas(
                    |_, _, _| (),
                    move |b, _, window, _| {
                        let at = |x: f32, y: f32| {
                            point(
                                b.left() + b.size.width * x,
                                b.bottom() - px(2.) - (b.size.height - px(4.)) * y,
                            )
                        };
                        let mut lines = PathBuilder::stroke(px(0.5));
                        for i in 0..=4 {
                            let y = i as f32 / 4.;
                            lines.move_to(at(0., y));
                            lines.line_to(at(1., y));
                        }
                        for i in 0..=3 {
                            let x = i as f32 / 3.;
                            lines.move_to(at(x, 0.));
                            lines.line_to(at(x, 1.));
                        }
                        if let Ok(path) = lines.build() {
                            window.paint_path(path, grid);
                        }
                        for (ch, ink) in colors.into_iter().enumerate() {
                            let color = Hsla::from(rgb(ink));
                            let level = |i: usize| levels[2 * i + ch];
                            if bars {
                                for i in 0..16 {
                                    let x = (i * 2 + ch) as f32 / 32.;
                                    let origin = at(x, level(i));
                                    let width = (b.size.width / 32.
                                        - px(if ch == 0 { 1. } else { 3. }))
                                    .max(px(1.));
                                    let h = at(x, 0.).y - origin.y;
                                    window.paint_quad(gpui::fill(
                                        Bounds::new(origin, size(width, h)),
                                        color.opacity(0.68),
                                    ));
                                    window.paint_quad(gpui::fill(
                                        Bounds::new(origin, size(width, px(1.5))),
                                        color,
                                    ));
                                }
                                continue;
                            }
                            let mut fill = PathBuilder::fill();
                            let mut line = PathBuilder::stroke(px(1.5));
                            line.move_to(at(0., level(0)));
                            fill.move_to(at(0., 0.));
                            fill.line_to(at(0., level(0)));
                            for i in 0..16 {
                                let p = at((i as f32 + 0.5) / 16., level(i));
                                if i == 0 {
                                    fill.line_to(p);
                                    line.line_to(p);
                                } else {
                                    // Limit tangents at each sample to keep peaks exact.
                                    let slope = |j: usize| {
                                        if j == 0 || j == 15 {
                                            return 0.;
                                        }
                                        let left = level(j) - level(j - 1);
                                        let right = level(j + 1) - level(j);
                                        if left * right > 0. {
                                            2. * left * right / (left + right)
                                        } else {
                                            0.
                                        }
                                    };
                                    let x = i as f32 / 16.;
                                    let a = at(x - 1. / 96., level(i - 1) + slope(i - 1) / 3.);
                                    let z = at(x + 1. / 96., level(i) - slope(i) / 3.);
                                    for path in [&mut fill, &mut line] {
                                        path.cubic_bezier_to(p, a, z);
                                    }
                                }
                            }
                            line.line_to(at(1., level(15)));
                            fill.line_to(at(1., level(15)));
                            fill.line_to(at(1., 0.));
                            fill.close();
                            if let Ok(path) = fill.build() {
                                window.paint_path(path, color.opacity(0.12));
                            }
                            if let Ok(path) = line.build() {
                                window.paint_path(path, color);
                            }
                            for i in 0..16 {
                                let dot = at((i as f32 + 0.5) / 16., level(i));
                                window.paint_quad(
                                    gpui::fill(
                                        Bounds::centered_at(dot, size(px(3.), px(3.))),
                                        color,
                                    )
                                    .corner_radii(px(1.5)),
                                );
                            }
                        }
                    },
                )
                .size_full(),
            )
    }
}
