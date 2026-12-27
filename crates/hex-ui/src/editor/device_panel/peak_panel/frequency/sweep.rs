//! The upper and lower markers share the analyzer's log axis. Only the mounted
//! overlay listens for meter ticks, independently of incoming spectrum frames.
use super::*;
use gpui::{Subscription, size};

struct Sweep {
    reading: Option<([f32; 2], u8)>,
    rate: f32,
    _tick: Subscription,
}

pub(super) fn overlay(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    kind: DeviceTypeId,
    rate: u32,
) -> Div {
    let read =
        move |view: &EditorView| device_meter::audible_meter(view, device, kind)?.stereo_sweep();
    let editor = cx.entity();
    let sweep = cx.new(|cx: &mut Context<Sweep>| Sweep {
        reading: read(view),
        rate: rate as f32,
        _tick: cx.subscribe(
            &editor,
            move |this, editor, _: &modulators::live::Tick, cx| {
                let next = read(editor.read(cx));
                if this.reading != next {
                    this.reading = next;
                    cx.notify();
                }
            },
        ),
    });
    div().absolute().inset_0().child(sweep)
}

/// The all-pass cascade cancels the dry signal at odd multiples of pi.
/// Undo the bilinear warp at the center, then map each notch back into Hz.
fn teeth(hz: f32, notches: u8, rate: f32) -> impl Iterator<Item = f32> {
    use std::f32::consts::PI;
    let scale = PI / rate;
    let center = (hz * scale).tan();
    let count = if notches == 0 { 24 } else { notches };
    (0..count)
        .map(move |k| {
            if notches == 0 {
                hz * f32::from(k + 1)
            } else {
                let angle = (2. * f32::from(k) + 1.) * PI / (4. * f32::from(notches));
                (center * angle.tan()).atan() / scale
            }
        })
        .filter(move |&f| (20. ..=20_000.).contains(&f) && f < 0.5 * rate)
        .map(position)
}

impl Render for Sweep {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let area = div().size_full();
        let Some((channels, notches)) = self.reading else {
            return area;
        };
        let theme = theme::ActiveTheme::get(cx);
        let style = theme::device_style(theme, theme::DeviceStyleRole::Display);
        let colors = [style.accent, theme.color(theme::PaletteRole::WarmAccent)];
        let rate = self.rate;
        area.debug_selector(|| "stereo-sweep".into()).child(
            canvas(
                |_, _, _| (),
                move |b, _, window, _| {
                    for (i, hz) in channels.into_iter().enumerate() {
                        let color = Hsla::from(rgb(colors[i]));
                        let (edge, inward) = if i == 0 {
                            (b.top(), 1.)
                        } else {
                            (b.bottom(), -1.)
                        };
                        let at = |x: f32, y: f32| {
                            point(b.left() + b.size.width * x, edge + px(inward * y))
                        };
                        let mut line = PathBuilder::stroke(px(1.5));
                        for x in teeth(hz, notches, rate) {
                            if notches == 0 {
                                line.move_to(at(x, 1.));
                                line.line_to(at(x, 10.));
                            } else {
                                line.move_to(at(x, 3.) - point(px(4.), px(0.)));
                                line.line_to(at(x, 14.));
                                line.line_to(at(x, 3.) + point(px(4.), px(0.)));
                            }
                        }
                        if let Ok(path) = line.build() {
                            window.paint_path(path, color.opacity(0.9));
                        }
                        let dot = at(position(hz), 4.);
                        window.paint_quad(
                            gpui::fill(
                                Bounds::centered_at(dot, size(px(9.), px(9.))),
                                color.opacity(0.28),
                            )
                            .corner_radii(px(4.5)),
                        );
                        window.paint_quad(
                            gpui::fill(Bounds::centered_at(dot, size(px(5.), px(5.))), color)
                                .corner_radii(px(2.5)),
                        );
                    }
                },
            )
            .size_full(),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;

    #[test]
    fn stereo_motion_shifts_the_notches_and_respaces_the_comb_on_the_same_axis() {
        let markers = |hz, count| teeth(hz, count, 48_000.).collect::<Vec<_>>();
        assert!((markers(800., 1)[0] - position(800.)).abs() < 1e-5);
        let low = markers(800., 3);
        let high = markers(1600., 3);
        assert_eq!(low.len(), 3);
        assert!(low[0] < position(800.) && low[2] > position(800.));
        assert!(low.iter().zip(high).all(|(&a, b)| a < b));
        assert_eq!(
            markers(5_000., 0),
            [5000., 10000., 15000., 20000.].map(position)
        );
        assert_eq!(markers(10_000., 0), [10000., 20000.].map(position));
    }
}
