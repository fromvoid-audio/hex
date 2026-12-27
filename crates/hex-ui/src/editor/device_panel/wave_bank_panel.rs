//! Wave controls, frequency limits and output remain visible while editing
//! any of the three modulation sources. Tabs are local to the panel.
use super::*;
use numeric_display::NumericDisplayCodec as Codec;
mod display;

pub(super) const FRAME_WIDTH: f32 = 738.;
const DIVISIONS: &[&str] = &[
    "free", "1/64", "1/32", "1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars", "4 bars", "8 bars",
    "16 bars", "32 bars",
];
const TIMING: &[&str] = &["straight", "triplet", "dotted", "×1.618"];
const ROUTES: &[&str] = &["off", "position", "depth", "bias"];
const SHAPES: &[&str] = &["sine", "triangle", "ramp", "square", "random"];
const STEREO: &[&str] = &["center", "narrow", "wide", "opposed"];

pub(super) struct Panel {
    bars: bool,
    oscillator: usize,
    plot_focus: gpui::FocusHandle,
    oscillator_focus: gpui::FocusHandle,
}

#[cfg(all(test, feature = "ui-test-support"))]
thread_local! {
    pub(super) static DRAWN: std::cell::Cell<Option<(DeviceId,[f32;32])>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy)]
enum Tab {
    Plot(bool),
    Oscillator(usize),
}
impl Tab {
    fn select(
        self,
        device: DeviceId,
        view: &mut EditorView,
        window: &mut Window,
        cx: &mut Context<EditorView>,
    ) {
        if !finalize_controls(view, cx) {
            return;
        }
        let Some(panel) = view.device_panel.wave_banks.get_mut(&device) else {
            return;
        };
        match self {
            Self::Plot(bars) => {
                panel.bars = bars;
                panel.plot_focus.focus(window);
            }
            Self::Oscillator(i) => {
                panel.oscillator = i;
                panel.oscillator_focus.focus(window);
            }
        }
        cx.notify();
    }

    fn button(
        self,
        device: DeviceId,
        panel: &Panel,
        cx: &mut Context<EditorView>,
    ) -> Stateful<Div> {
        let style =
            theme::device_style(theme::ActiveTheme::get(cx), theme::DeviceStyleRole::Layout);
        let id = device.value();
        let (name, selector, active, focus) = match self {
            Self::Plot(bars) => {
                let name = if bars { "bars" } else { "curve" };
                (
                    name,
                    format!("wave-{name}-tab-{id}"),
                    panel.bars == bars,
                    &panel.plot_focus,
                )
            }
            Self::Oscillator(i) => (
                ["a", "b", "c"][i],
                format!("wave-oscillator-{id}-{i}"),
                panel.oscillator == i,
                &panel.oscillator_focus,
            ),
        };
        hex_widgets::panel_tab(theme::text(name), active, style)
            .id(ElementId::Name(selector.clone().into()))
            .debug_selector(move || selector.clone())
            .text_size(px(9.))
            .flex_1()
            .justify_center()
            .cursor_pointer()
            .hover(|tab| tab.underline())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    self.select(device, v, window, cx);
                }),
            )
            .when(active, |tab| {
                tab.track_focus(focus).on_key_down(cx.listener(
                    move |v, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers != gpui::Modifiers::default() {
                            return;
                        }
                        let delta = match event.keystroke.key.as_str() {
                            "left" => 2,
                            "right" => 1,
                            _ => return,
                        };
                        let next = match self {
                            Self::Plot(b) => Self::Plot(!b),
                            Self::Oscillator(i) => Self::Oscillator((i + delta) % 3),
                        };
                        window.prevent_default();
                        cx.stop_propagation();
                        next.select(device, v, window, cx);
                    },
                ))
            })
    }
}

fn column(width: f32) -> Div {
    div()
        .flex()
        .flex_col()
        .justify_between()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
}
fn row(label: &'static str, control: Div) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(18.))
        .child(theme::text(label))
        .child(control.w(px(64.)))
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Stateful<Div> {
    use ControlPresentation::{
        BipolarSlider, CompactDial, FilledSlider, ScalarButton, ScalarSelector,
    };
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let panel = view
        .device_panel
        .wave_banks
        .entry(device)
        .or_insert_with(|| Panel {
            bars: false,
            oscillator: 0,
            plot_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            oscillator_focus: cx.focus_handle().tab_index(0).tab_stop(true),
        });
    let plot_tabs = div()
        .flex()
        .gap(px(2.))
        .w(px(100.))
        .children([false, true].map(|b| Tab::Plot(b).button(device, panel, cx)));
    let oscillator_tabs = div()
        .w_full()
        .h(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(theme::text("lfo"))
        .children((0..3).map(|i| Tab::Oscillator(i).button(device, panel, cx)));
    let base = 25 + panel.oscillator as u32 * 8;
    let bars = panel.bars;
    let plot = display::plot(view, cx, device, metadata, bars, plot_tabs);
    let mut control = |id: u32, presentation, label, codec| {
        let Some(parameter) = metadata
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == id)
        else {
            return div().child(theme::text("unavailable"));
        };
        parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            ControlText { label, codec },
        )
    };
    let percent = Some(Codec::Unscaled("%"));
    let hz = Some(Codec::Unscaled(" hz"));
    let timing = div()
        .flex()
        .line_height(px(12.))
        .justify_between()
        .children(
            [
                ("rate", control(1, FilledSlider, None, hz)),
                ("sync", control(2, ScalarSelector(DIVISIONS), None, None)),
                ("timing", control(3, ScalarSelector(TIMING), None, None)),
            ]
            .map(|(label, c)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(theme::text(label))
                    .child(c.w(px(76.)))
            }),
        );
    let movement = div()
        .flex()
        .items_center()
        .justify_between()
        .child(control(4, ScalarButton, Some("rev"), None))
        .child(control(5, ScalarButton, Some("freeze"), None))
        .child(theme::text("position"))
        .child(control(6, FilledSlider, None, percent).w(px(84.)));
    let graph = column(262.)
        .gap(px(2.))
        .child(plot)
        .child(timing)
        .child(movement);
    let heading = |name: &'static str| {
        div()
            .h(px(16.))
            .text_color(rgb(style.text))
            .child(theme::text(name))
    };
    let wave = column(120.).child(heading("wave")).children([
        row(
            "density",
            control(7, FilledSlider, None, Some(Codec::Number)),
        ),
        row("ripple", control(8, FilledSlider, None, percent)),
        row("depth", control(9, BipolarSlider, None, percent)),
        row("bias", control(10, BipolarSlider, None, percent)),
        row("variation", control(11, FilledSlider, None, percent)),
        row("stiffness", control(12, FilledSlider, None, percent)),
        row(
            "release",
            control(13, FilledSlider, None, Some(Codec::Unscaled(" ms"))),
        ),
    ]);
    let band = column(118.).child(heading("range")).children([
        row("low", control(14, FilledSlider, None, Some(Codec::Hertz))),
        row("high", control(15, FilledSlider, None, Some(Codec::Hertz))),
        row(
            "slide",
            control(16, BipolarSlider, None, Some(Codec::Unscaled(" oct"))),
        ),
        row(
            "slope",
            control(17, FilledSlider, None, Some(Codec::Unscaled(" oct"))),
        ),
        row("low gain", control(18, FilledSlider, None, percent)),
        row("hi gain", control(19, FilledSlider, None, percent)),
        row("levels", control(20, ScalarButton, Some("link"), None)),
    ]);
    let lfo = column(124.).child(oscillator_tabs).children([
        row("target", control(base, ScalarSelector(ROUTES), None, None)),
        row(
            "shape",
            control(base + 3, ScalarSelector(SHAPES), None, None),
        ),
        row("min", control(base + 1, BipolarSlider, None, percent)),
        row("max", control(base + 2, BipolarSlider, None, percent)),
        row("rate", control(base + 4, FilledSlider, None, hz)),
        row(
            "sync",
            control(base + 5, ScalarSelector(DIVISIONS), None, None),
        ),
        row(
            "timing",
            control(base + 6, ScalarSelector(TIMING), None, None),
        ),
        row("motion", control(base + 7, ScalarButton, Some("rev"), None)),
    ]);
    let output = column(68.)
        .items_center()
        .child(heading("stereo"))
        .child(control(21, ScalarSelector(STEREO), None, None))
        .child(control(23, ScalarButton, Some("bass mono"), None))
        .child(control(22, CompactDial, None, percent))
        .child(control(24, CompactDial, None, percent));
    crate::device_composition::body(active)
        .min_w(px(FRAME_WIDTH))
        .gap(px(9.))
        .justify_between()
        .text_size(px(10.))
        .text_color(rgb(style.muted))
        .children([graph, wave, band, lfo, output])
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}
