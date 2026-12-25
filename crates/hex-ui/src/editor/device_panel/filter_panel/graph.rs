//! Two independent vertical scales share the provider's log-frequency axis.
use super::*;
use crate::editor::device_panel::{eq_panel, spectrum_display};
use gpui::{PathBuilder, Window, canvas, point};
use hex_engine::PostNodeIdentity;

fn position(hz: f32, rate: u32) -> f32 {
    let upper = 20_000_f32.min(rate as f32 * 0.45);
    (hz.clamp(20., upper) / 20.).ln() / (upper / 20.).ln()
}

/// The point of `points` at a frequency, both as fractions of the plot.
pub(super) fn on_curve(points: &[[f32; 2]; 129], hz: f32, rate: u32) -> [f32; 2] {
    let x = position(hz, rate);
    let at = x * 128.;
    let i = (at.floor() as usize).min(127);
    [
        x,
        points[i][1] + (points[i + 1][1] - points[i][1]) * (at - i as f32),
    ]
}

pub(super) struct Graph {
    pub(super) selected: bool,
    wheel_remainder: f32,
    editor: gpui::WeakEntity<EditorView>,
    device: hex_project::DeviceId,
    resonance: f32,
    bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    pub(super) identity: PostNodeIdentity,
    rate: u32,
    cutoff: f32,
    response: Option<[[f32; 2]; 129]>,
    spectrum: Option<Traces>,
}

struct Traces {
    input: Option<Vec<[f32; 2]>>,
    output: Vec<[f32; 2]>,
}

impl Preview {
    pub(in crate::editor::device_panel) fn push_spectrum(
        &self,
        view: &EditorView,
        cx: &mut Context<EditorView>,
    ) -> bool {
        let identity = self.graph.read(cx).identity;
        let result = eq_panel::spectrum_result(view, identity);
        self.graph.update(cx, |graph, cx| {
            if result.is_none() && graph.spectrum.is_none() {
                return false;
            }
            graph.spectrum = result.map(|published| {
                let levels = |frame: &hex_audio::spectrum::SpectrumFrame| {
                    spectrum_display::levels(frame, |hz| position(hz, graph.rate))
                };
                Traces {
                    input: published.input.as_ref().map(levels),
                    output: levels(&published.output.frame),
                }
            });
            cx.notify();
            true
        })
    }
}

impl Graph {
    fn scroll(&mut self, event: &gpui::ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected || event.modifiers != gpui::Modifiers::default() {
            return;
        }
        if !matches!(event.touch_phase, gpui::TouchPhase::Moved) {
            self.wheel_remainder = 0.;
        }
        if event.is_momentum
            || matches!(
                event.touch_phase,
                gpui::TouchPhase::Cancelled | gpui::TouchPhase::Ended
            )
        {
            return;
        }
        let delta = event.physical_wheel_ticks().unwrap_or_else(|| {
            event
                .physical_delta()
                .pixel_delta(px(24.))
                .map(|p| f32::from(p) / 24.)
        });
        if !delta.y.is_finite() || delta.y.abs() <= delta.x.abs() {
            return;
        }
        cx.stop_propagation();
        self.wheel_remainder += delta.y;
        if self.wheel_remainder.abs() < 1. {
            return;
        }
        let choice = u32::from(self.wheel_remainder > 0.);
        self.wheel_remainder = 0.;
        let key = ParameterKey {
            device: self.device,
            parameter: hex_devices::filter::parameter::SLOPE,
        };
        let graph = cx.entity_id();
        let _ = self.editor.update(cx, |view, cx| {
            if view
                .device_panel
                .filter_previews
                .get(&key.device)
                .is_some_and(|p| p.graph.entity_id() == graph)
            {
                super::super::bindings::set_graph_choice(view, key, choice, graph, cx);
            }
        });
    }

    pub(super) fn set_response(
        &mut self,
        rate: u32,
        cutoff: f32,
        resonance: f32,
        response: Option<[[f32; 2]; 129]>,
    ) {
        self.rate = rate;
        self.cutoff = cutoff;
        self.resonance = resonance;
        self.response = response;
    }

    pub(super) fn new(
        editor: gpui::WeakEntity<EditorView>,
        device: hex_project::DeviceId,
        identity: PostNodeIdentity,
        rate: u32,
        cutoff: f32,
        resonance: f32,
        response: Option<[[f32; 2]; 129]>,
    ) -> Self {
        Self {
            selected: false,
            wheel_remainder: 0.,
            editor,
            device,
            resonance,
            bounds: Default::default(),
            identity,
            rate,
            cutoff,
            response,
            spectrum: None,
        }
    }
}

impl gpui::Render for Graph {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style =
            theme::device_style(theme::ActiveTheme::get(cx), theme::DeviceStyleRole::Display);
        let id = self.identity.device_id;
        let x = position(self.cutoff, self.rate);
        let points = self.response;
        let spectrum = self
            .spectrum
            .as_ref()
            .map(|s| (s.output.clone(), s.input.clone()));
        let paired = spectrum.as_ref().is_some_and(|(_, input)| input.is_some());
        let live = spectrum.is_some();
        let db = points.map(|points| {
            let [_, y] = on_curve(&points, self.cutoff, self.rate);
            (y, y * 96. - 48.)
        });
        let graph_id = cx.entity_id();
        let bounds = self.bounds.clone();
        let handle = db.map(|(y, _)| {
            drag::Handle {
                editor: self.editor.clone(),
                device: self.device,
                graph_id,
                bounds: self.bounds.clone(),
                rate: self.rate,
                cutoff: self.cutoff,
                resonance: self.resonance,
            }
            .render(x, y, style.accent, style.background, cx)
            .when(self.selected, |el| {
                el.rounded_full()
                    .border_1()
                    .border_color(rgb(style.accent))
                    .on_mouse_down_out(cx.listener(|graph, _, _, cx| {
                        graph.selected = false;
                        graph.wheel_remainder = 0.;
                        cx.notify();
                    }))
            })
        });
        div()
            .absolute()
            .inset_0()
            .debug_selector(move || format!("filter-plot-{id}"))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .overflow_hidden()
            .bg(rgb(style.background))
            .border_1()
            .border_color(rgb(style.border))
            .child(
                canvas(
                    |_, _, _| (),
                    move |area, _, window, _| {
                        bounds.set(area);
                        window.renew_pointer_capture(graph_id, gpui::CursorStyle::PointingHand);
                        let pos = |u: f32, v: f32| {
                            point(
                                area.left() + area.size.width * u,
                                area.bottom() - area.size.height * v,
                            )
                        };
                        let mut grid = PathBuilder::stroke(px(0.65));
                        for u in [0.25, 0.5, 0.75] {
                            grid.move_to(pos(u, 0.));
                            grid.line_to(pos(u, 1.));
                            grid.move_to(pos(0., u));
                            grid.line_to(pos(1., u));
                        }
                        if let Ok(path) = grid.build() {
                            window.paint_path(path, rgb(style.rail));
                        }
                        let trace = |path: &mut PathBuilder, points: &[[f32; 2]]| {
                            for (i, &[u, v]) in points.iter().enumerate() {
                                if i == 0 {
                                    path.move_to(pos(u, v));
                                } else {
                                    path.line_to(pos(u, v));
                                }
                            }
                        };
                        if let Some((levels, input)) = spectrum {
                            if let Some(input) = input {
                                let mut before = PathBuilder::stroke(px(1.25));
                                trace(&mut before, &input);
                                if let Ok(path) = before.build() {
                                    window.paint_path(path, rgb(style.muted));
                                }
                            }
                            let mut fill = PathBuilder::fill();
                            trace(&mut fill, &levels);
                            fill.line_to(pos(1., 0.));
                            fill.line_to(pos(0., 0.));
                            fill.close();
                            if let Ok(path) = fill.build() {
                                window.paint_path(
                                    path,
                                    gpui::Hsla::from(rgb(style.text)).opacity(0.16),
                                );
                            }
                            let mut after = PathBuilder::stroke(px(1.));
                            trace(&mut after, &levels);
                            if let Ok(path) = after.build() {
                                window.paint_path(path, rgb(style.text));
                            }
                        }
                        if let (Some(points), Some(_)) = (points, db) {
                            let mut path = PathBuilder::stroke(px(1.8));
                            trace(&mut path, &points);
                            if let Ok(path) = path.build() {
                                window.paint_path(path, rgb(style.accent));
                            }
                            let mut cursor = PathBuilder::stroke(px(0.8));
                            cursor.move_to(pos(x, 0.));
                            cursor.line_to(pos(x, 1.));
                            if let Ok(path) = cursor.build() {
                                window.paint_path(path, rgb(style.text));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(px(3.))
                    .text_color(rgb(style.text))
                    .debug_selector(move || format!("filter-cutoff-{id}"))
                    .child(theme::text(db.map_or_else(
                        || "response unavailable".to_owned(),
                        |(_, gain)| format!("{:.0} hz · {gain:+.1} db", self.cutoff),
                    ))),
            )
            .when(live, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(2.))
                        .right(px(3.))
                        .debug_selector(move || format!("filter-spectrum-{id}"))
                        .text_color(rgb(style.text))
                        .flex()
                        .gap(px(6.))
                        .bg(rgb(style.background))
                        .px(px(3.))
                        .when(paired, |el| {
                            el.child(
                                div()
                                    .debug_selector(move || format!("filter-input-{id}"))
                                    .text_color(rgb(style.muted))
                                    .child(theme::text("in")),
                            )
                        })
                        .child(theme::text("out −96…0 dbfs"))
                        .child(
                            div()
                                .text_color(rgb(style.accent))
                                .child(theme::text("curve")),
                        ),
                )
            })
            .children(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frequency_axis_tracks_the_provider_and_low_project_rates() {
        for rate in [8000, 44100, 96000] {
            let upper = 20_000_f32.min(rate as f32 * 0.45);
            assert_eq!(position(10., rate), 0.);
            assert_eq!(position(22_000., rate), 1.);
            assert!((position((20. * upper).sqrt(), rate) - 0.5).abs() < 1e-6);
        }
    }
}
