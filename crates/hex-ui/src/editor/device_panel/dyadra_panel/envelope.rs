//! Draw the two contours over a shared time axis. Each handle delegates to
//! its mounted numeric field, including pointer capture and cancellation.
use super::*;
use gpui::{PathBuilder, canvas, point};

#[derive(Clone, Copy)]
struct Contour {
    times: [f32; 3],
    levels: [f32; 4],
    curves: [f32; 3],
    handles: [u32; 10],
}
impl Contour {
    fn displayed(
        view: &mut EditorView,
        id: DeviceId,
        model: &NativeDeviceView,
        b: bool,
        modulation: bool,
    ) -> Self {
        Self::new(b, modulation, |parameter| {
            let Some(p) = model
                .parameters
                .iter()
                .find(|p| p.descriptor.id == parameter)
            else {
                return 0.;
            };
            match effective_parameter_value(
                view,
                ParameterKey {
                    device: id,
                    parameter,
                },
                p.value,
            ) {
                ParameterValue::Float(v) => v,
                ParameterValue::Choice(v) => v as f32,
                _ => 0.,
            }
        })
    }
    fn new(b: bool, modulation: bool, mut value: impl FnMut(ParameterId) -> f32) -> Self {
        let ids = detail(Page::Envelopes, b);
        let mut read = |index: usize| value(ParameterId::from_static(ids[index]));
        let start = if modulation { 9 } else { 0 };
        let [a, d, s, r, ac, dc, rc, mode] = std::array::from_fn(|i| read(start + i));
        let [initial, peak, end] = if modulation {
            [read(17), read(18), read(19)]
        } else {
            [0., 1., 0.]
        };
        let sustain = if mode == 1. { (peak + end) * 0.5 } else { s };
        let mut handles = [
            ids[start],
            ids[start + 1],
            ids[start + 2],
            ids[start + 3],
            ids[start + 4],
            ids[start + 5],
            ids[start + 6],
            0,
            0,
            0,
        ];
        if modulation {
            handles[7..].copy_from_slice(&ids[17..20]);
        }
        if mode == 1. {
            handles[2] = 0;
        }
        Self {
            times: [a, d, r].map(|s| 0.25 + s.sqrt()),
            levels: [initial, peak, sustain, end],
            curves: [ac, dc, rc],
            handles,
        }
    }
    fn points(self, scale: f32) -> [f32; 5] {
        let [a, d, r] = self.times;
        [
            0.,
            a * scale,
            (a + d) * scale,
            (a + d) * scale + 21.,
            (a + d + r) * scale + 21.,
        ]
    }
    fn y(self, i: usize, x: f32) -> f32 {
        let a = self.levels[i];
        let b = self.levels[i + 1];
        a + (b - a) * x.powf((4. * self.curves[i]).exp2())
    }
    /// The drawn line as time in pixels and level.
    fn line(self, scale: f32) -> Vec<(f32, f32)> {
        let xs = self.points(scale);
        let mut line = vec![(0., self.levels[0])];
        for (i, (from, to)) in [(0, 1), (1, 2), (3, 4)].into_iter().enumerate() {
            line.push((xs[from], self.levels[i]));
            line.extend((1..=24).map(|n| {
                let t = n as f32 / 24.;
                (xs[from] + (xs[to] - xs[from]) * t, self.y(i, t))
            }));
        }
        line
    }
    /// Shared by both envelopes of a plot, so their times compare.
    fn scale(self, other: Self) -> f32 {
        let total = |contour: Self| contour.times.iter().sum::<f32>();
        179. / total(self).max(total(other))
    }
}
pub(super) fn plots(
    view: &mut EditorView,
    id: DeviceId,
    model: &NativeDeviceView,
    b: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let theme = theme::ActiveTheme::get(cx);
    let mut group = row();
    for modulation in [false, true] {
        let active = Contour::displayed(view, id, model, b, modulation);
        let other = Contour::displayed(view, id, model, !b, modulation);
        let width = active.scale(other);
        let y = move |v: f32| {
            if modulation {
                26. - v * 21.
            } else {
                47. - v * 42.
            }
        };
        let accent = theme::color_in(
            theme,
            if b {
                PaletteRole::WarmAccent
            } else {
                PaletteRole::Waveform
            },
        );
        let faint = theme::color_in(theme, PaletteRole::Border);
        let mut graph = div()
            .relative()
            .w(px(208.))
            .h(px(52.))
            .bg(rgb(theme::color_in(theme, PaletteRole::Background)))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        for (curve, color) in [(other, faint), (active, accent)] {
                            let mut line = PathBuilder::stroke(px(1.3));
                            let pos = |x: f32, v: f32| {
                                point(bounds.origin.x + px(x + 4.), bounds.origin.y + px(y(v)))
                            };
                            for (n, (x, v)) in curve.line(width).into_iter().enumerate() {
                                if n == 0 {
                                    line.move_to(pos(x, v));
                                } else {
                                    line.line_to(pos(x, v));
                                }
                            }
                            if let Ok(path) = line.build() {
                                window.paint_path(path, rgb(color));
                            }
                        }
                    },
                )
                .size_full(),
            );
        let live = super::super::modulators::live_shape::placed(
            view,
            cx,
            super::super::modulators::live_shape::Subject::instrument(id, &model.parameters),
            div().absolute().inset_0(),
            move |state| {
                // On the scale of the settings, so the contour visibly moves.
                let heard = Contour::new(b, modulation, |parameter| {
                    super::super::modulators::live_shape::float(state, NativeDeviceClass::Instrument, parameter)
                        .unwrap_or_default()
                });
                let points: Vec<_> = heard
                    .line(width)
                    .into_iter()
                    .map(|(x, v)| [(x + 4.) / 208., 1. - y(v) / 52.])
                    .collect();
                Some(super::super::modulators::live_shape::Shape::curve(points))
            },
        );
        graph = graph.overflow_hidden().children(live);
        let [_, a, d, s, r] = active.points(width);
        let [initial, peak, sustain, end] = active.levels;
        for (i, (x, v)) in [
            (a, peak),
            (d, sustain),
            (s, sustain),
            (r, end),
            (a * 0.5, active.y(0, 0.5)),
            ((a + d) * 0.5, active.y(1, 0.5)),
            ((s + r) * 0.5, active.y(2, 0.5)),
            (0., initial),
            (a + 7., peak),
            (r - 7., end),
        ]
        .into_iter()
        .enumerate()
        {
            let Ok(parameter) = ParameterId::new(active.handles[i]) else {
                continue;
            };
            let Some(ParameterControl::Float { entity, .. }) =
                view.device_panel.controls.get(&ParameterKey {
                    device: id,
                    parameter,
                })
            else {
                continue;
            };
            let entity = entity.clone();
            graph = graph.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y(v) - 4.))
                    .size(px(8.))
                    .cursor(gpui::CursorStyle::ResizeUpDown)
                    .child(
                        div()
                            .mt(px(1.))
                            .ml(px(1.))
                            .size(px(6.))
                            .bg(rgb(accent))
                            .when((4..7).contains(&i), |d| d.rounded_full()),
                    )
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        entity.update(cx, |c, cx| c.control_mouse_down(event, window, cx))
                    }),
            );
        }
        group = group.child(graph);
    }
    group
}
