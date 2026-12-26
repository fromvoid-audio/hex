//! Mounted frequency views consume the chain's existing paired capture. Keep
//! the processor identity (including signed packages) and each plot's Hz axis.
use super::{EditorView, eq_panel, spectrum_display, theme};
use gpui::{Context, Div, Entity, Window, div, prelude::*, px, rgb};
use hex_engine::PostNodeIdentity;
use hex_widgets::{ResponseGraph, SpectrumPlotLayer, SpectrumPlotLayers};

#[derive(Clone, Copy)]
pub(super) enum Signals {
    Both,
    Input,
}

enum Target {
    Response(Entity<ResponseGraph>),
    Overlay(Entity<Traces>, Signals),
}

pub(super) struct Display {
    identity: PostNodeIdentity,
    upper_hz: f32,
    target: Target,
}

/// Keep the live level scale separate from gain, width and filter magnitude.
pub(super) fn legend(active: impl theme::ThemeSource) -> Div {
    let colors = theme::device_analyzer_style(active);
    let key = |color, name: &'static str| {
        div()
            .flex()
            .items_center()
            .gap(px(3.))
            .text_color(rgb(color))
            .child(div().w(px(10.)).h(px(1.5)).bg(rgb(color)))
            .child(theme::text(name))
    };
    div()
        .flex()
        .items_center()
        .h(px(11.))
        .flex_shrink_0()
        .gap(px(8.))
        .px(px(4.))
        .line_height(px(10.))
        .text_size(px(9.))
        .text_color(rgb(colors.input))
        .child(key(colors.input, "in"))
        .child(key(colors.output, "out"))
        .child(div().flex_1())
        .child(theme::text("−96 … 0 dbfs"))
}

pub(super) fn response(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    identity: PostNodeIdentity,
    upper_hz: f32,
    graph: &Entity<ResponseGraph>,
) {
    let style = theme::device_analyzer_style(&*cx);
    graph.update(cx, |graph, cx| {
        let _ = graph.set_analyzer_style(style, cx);
    });
    Display {
        identity,
        upper_hz,
        target: Target::Response(graph.clone()),
    }
    .mount(view, cx);
}

/// The noninteractive plots share the 20 Hz – 20 kHz axis.
pub(super) fn overlay(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    identity: PostNodeIdentity,
    signals: Signals,
) -> Div {
    let traces = cx.new(|_| Traces {
        device: identity.device_id,
        layers: SpectrumPlotLayers::default(),
    });
    Display {
        identity,
        upper_hz: 20_000.,
        target: Target::Overlay(traces.clone(), signals),
    }
    .mount(view, cx);
    div().absolute().inset_0().child(traces)
}

impl Display {
    fn mount(self, view: &mut EditorView, cx: &mut Context<EditorView>) {
        self.push(view, cx);
        view.device_panel.frequency_displays.push(self);
    }

    pub(super) fn push(&self, view: &EditorView, cx: &mut Context<EditorView>) -> bool {
        let pair = eq_panel::spectrum_result(view, self.identity);
        let levels = |frame: &hex_audio::spectrum::SpectrumFrame| {
            let span = (self.upper_hz / 20.).ln();
            spectrum_display::levels(frame, |hz| (hz / 20.).ln() / span)
        };
        let input = pair.and_then(|pair| pair.input.as_ref()).map(levels);
        let output = || pair.map(|pair| levels(&pair.output.frame));
        match &self.target {
            Target::Response(graph) => graph.update(cx, |graph, cx| {
                graph
                    .set_analyzers(output(), input, None, cx)
                    .unwrap_or(false)
            }),
            Target::Overlay(traces, signals) => {
                let style = theme::device_analyzer_style(&*cx);
                let mut layers = Vec::new();
                let mut layer = |points, color| {
                    layers.push(SpectrumPlotLayer {
                        points,
                        color,
                        trace: None,
                        peak: None,
                    })
                };
                if let Some(points) = input {
                    layer(points, style.input);
                }
                if matches!(signals, Signals::Both)
                    && let Some(points) = output()
                {
                    layer(points, style.output);
                }
                traces.update(cx, |traces, cx| {
                    if *traces.layers == layers {
                        return false;
                    }
                    traces.layers = SpectrumPlotLayers::new(layers).unwrap_or_default();
                    cx.notify();
                    true
                })
            }
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn overlay_layers(&self, cx: &gpui::App) -> SpectrumPlotLayers {
        let Target::Overlay(traces, _) = &self.target else {
            panic!("expected an overlay")
        };
        traces.read(cx).layers.clone()
    }
}

struct Traces {
    device: u64,
    layers: SpectrumPlotLayers,
}

impl Render for Traces {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let device = self.device;
        div().size_full().when(!self.layers.is_empty(), |plot| {
            plot.child(
                hex_widgets::spectrum_overlay(self.layers.clone())
                    .debug_selector(move || format!("effect-spectrum-{device}")),
            )
        })
    }
}
