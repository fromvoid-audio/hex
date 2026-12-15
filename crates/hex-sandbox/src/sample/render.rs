//! Sample fixture rendering for all widget categories in the native sandbox.
use super::waveform_demo;
use super::{Demo, Sample};
use gpui::{Context, Div, Focusable, Render, Window, div, prelude::*, px, rgb};
use hex_ui_kit::theme;
use hex_widgets::*;
use std::rc::Rc;

impl Sample {
    fn controls(&self) -> Div {
        device_layout(DeviceLayout::Wrapped).children(self.numbers.iter().map(|n| {
            div()
                .w(px(132.0))
                .h(px(52.0))
                .flex_shrink_0()
                .child(n.clone())
        }))
    }

    fn chrome(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let s = theme::control_style(active_theme);
        let label = theme::text("sample");
        let child = match name {
            "action" => action(label, theme::action_style(active_theme)),
            "device action" => device_action(theme::text("+"), theme::action_style(active_theme)),
            "device badge" => device_badge(theme::text("a"), s),
            "device caption" => device_caption(label, s),
            "device divider" => device_divider(s),
            "device focus target" => device_focus_target(s).w(px(100.0)).h(px(28.0)).child(label),
            "device identity marker" => device_identity_marker(s.accent),
            "device inline caption" => device_inline_caption(label, s),
            "device segment" => device_segment(
                theme::text("a"),
                theme::device_segment_style(active_theme, self.actions % 2 == 1),
            ),
            _ => panel_tab(label, self.actions % 2 == 1, s),
        };
        let child = if matches!(name, "action" | "device action") {
            child
                .id("chrome-action")
                .debug_selector({
                    let id = self.id("chrome-action");
                    move || id.clone()
                })
                .when(self.enabled, |button| {
                    pressed_action_surface(
                        button,
                        theme::action_press_style(theme::action_style(active_theme)),
                    )
                })
                .into_any_element()
        } else {
            child.into_any_element()
        };
        div().child(
            div()
                .id("chrome-hit")
                .debug_selector({
                    let id = self.id("chrome-hit");
                    move || id.clone()
                })
                .track_focus(&self.toggle.focus_handle(cx))
                .flex()
                .items_center()
                .h(px(48.0))
                .min_w(px(120.0))
                .child(child)
                .cursor_pointer()
                .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, _, cx| {
                    if s.enabled && matches!(e.keystroke.key.as_str(), "enter" | "space") {
                        s.actions = s.actions.saturating_add(1);
                        s.status = format!("local action · {}", s.actions);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }))
                .on_click(cx.listener(|s, _, _, cx| {
                    if s.enabled {
                        s.actions = s.actions.saturating_add(1);
                        s.status = format!("local action · {}", s.actions);
                        cx.notify();
                    }
                })),
        )
    }

    fn header_action(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        div().child(
            device_action(theme::text("+"), theme::action_style(active_theme))
                .id("header-action")
                .debug_selector({
                    let id = self.id("header-action");
                    move || id.clone()
                })
                .on_click(cx.listener(|s, _, _, cx| {
                    if s.enabled {
                        s.actions = s.actions.saturating_add(1);
                        s.status = format!("local action · {}", s.actions);
                        cx.notify();
                    }
                })),
        )
    }

    fn content(&self, cx: &mut Context<Self>) -> Div {
        let s = theme::control_style(&*cx);
        match self.item.demo {
            Demo::Numeric(appearance, _, _) => {
                let kind = appearance.kind();
                device_layout(DeviceLayout::Wrapped).children(self.numbers.iter().map(|n| {
                    div()
                        .w(px(
                            if appearance == NumericControlPresentation::WideMicroDial {
                                88.0
                            } else {
                                140.0
                            },
                        ))
                        .h(px(if kind == NumericControlKind::VerticalSlider {
                            180.0
                        } else {
                            72.0
                        }))
                        .flex_shrink_0()
                        .child(n.clone())
                }))
            }
            Demo::Toggle(_) => div().w(px(180.0)).h(px(28.0)).child(self.toggle.clone()),
            Demo::Selector(_) => div().w(px(220.0)).h(px(28.0)).child(self.selector.clone()),
            Demo::Rectangle(_) | Demo::TimeRange => {
                div().w_full().h(px(180.0)).child(self.rectangle.clone())
            }
            Demo::Bars => div().w_full().h(px(180.0)).child(self.bars.clone()),
            Demo::Graph => div().w_full().h(px(220.0)).child(self.graph.clone()),
            Demo::Color => div().w(px(240.0)).h(px(220.0)).child(self.picker.clone()),
            Demo::Waveform(stereo) => div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(180.0))
                        .child(waveform_demo::view(
                            self.id("sandbox-waveform"),
                            stereo,
                            std::array::from_fn(|index| self.numbers[index].read(cx).value()),
                            Rc::clone(&self.waveform_cache),
                            s,
                        )),
                )
                .child(self.controls()),
            Demo::Curve | Demo::Spectrum => {
                let amount = self.numbers[1].read(cx).value() as f32 / 100.0;
                let points = [
                    [0.0, 0.0],
                    [0.25, amount * 0.5],
                    [0.5, amount],
                    [0.75, 0.5 + amount * 0.5],
                    [1.0, 1.0],
                ];
                let plot = match self.item.demo {
                    Demo::Curve => curve_plot(
                        points,
                        s,
                        if self.selector.read(cx).selected() == 0 {
                            CurvePlotGrid::Horizontal
                        } else {
                            CurvePlotGrid::Centered
                        },
                    ),
                    _ => SpectrumPlotLayers::new(vec![
                        SpectrumPlotLayer {
                            trace: None,
                            points: points.to_vec(),
                            peak: None,
                            color: s.accent,
                        },
                        SpectrumPlotLayer {
                            trace: None,
                            points: points.map(|[x, y]| [x, 1.0 - y]).to_vec(),
                            peak: None,
                            color: s.muted,
                        },
                    ])
                    .map(|layers| layered_spectrum_plot(layers, s)),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .when(matches!(self.item.demo, Demo::Curve), |column| {
                        column.child(self.selector.clone())
                    })
                    .child(div().h(px(180.0)).children(plot))
                    .child(self.controls())
            }
            Demo::Chrome(name) => self.chrome(name, cx),
            Demo::Layout(layout) => device_layout(layout).children(
                self.numbers
                    .iter()
                    .map(|n| div().w(px(132.0)).h(px(52.0)).child(n.clone())),
            ),
            Demo::Section(density, surface) => match density {
                0 => device_section(s, surface),
                1 => device_compact_section(s, surface),
                _ => device_dense_section(s, surface),
            }
            .child(self.controls()),
            Demo::Frame(name) => match name {
                "device split" => device_split(
                    div().child(self.numbers[0].clone()),
                    div().child(self.numbers[1].clone()),
                ),
                "device body" => device_body(s).child(self.controls()),
                "windowed body" => device_windowed_body(s, self.controls()),
                "compact row · idle" | "compact row · active" => {
                    device_compact_row(s, name.ends_with("active")).child(self.controls())
                }
                "grouped row · idle" | "grouped row · active" => {
                    device_grouped_row(s, name.ends_with("active")).child(self.controls())
                }
                "device rail" => device_rail(s).child(self.controls()),
                "device display" => device_display(s).child(self.controls()),
                "device frame" => device_frame(
                    vertical_device_name(theme::text("fixture frame")),
                    s,
                    self.toggle.clone(),
                    self.header_action(cx),
                    device_body(s).child(self.controls()),
                ),
                _ => device_header(
                    vertical_device_name(theme::text("fixture header")),
                    s,
                    self.toggle.clone(),
                    self.header_action(cx),
                ),
            },
            Demo::Compositions => div(),
            Demo::Workspace(_) => div().w_full().children(self.workspace.clone()),
        }
    }
}

impl Render for Sample {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let instructions = match self.item.demo {
            Demo::TimeRange => {
                "upper third moves · lower body paints/repaints · shift paints · escape cancels held input · accept or refuse pending paint"
            }
            Demo::Rectangle(_) => {
                "drag body / brackets / touching seam · shift selects · escape cancels held input · accept or refuse pending paint"
            }
            Demo::Workspace(_) => {
                "shared workspace controls and actual menu/status compositions · local values only"
            }
            Demo::Graph => {
                "drag a diamond to shape the curve · click and drag empty space to add · up to 16 points · backspace removes · escape cancels · flat line: 0 db reference · illustration only, no dsp"
            }
            Demo::Bars => {
                "paint bars with pointer or arrows · right-drag clears crossed bars · escape restores the stroke"
            }
            Demo::Color => "drag saturation / brightness and hue · local color feedback below",
            Demo::Waveform(_) => {
                "generated peak fixture · selection start / amplitude / selection end · silence and dc regions · read-only display, no audio"
            }
            Demo::Curve | Demo::Spectrum => {
                "read-only plot · edit middle value to change fixture points"
            }
            Demo::Chrome(_) => {
                "appearance primitive · surrounding owner supplies the local click counter"
            }
            _ => "local values only · columns start at minimum / middle / maximum",
        };
        let disabled_hint = if matches!(self.item.demo, Demo::Color) {
            "this widget has no disabled API; enable control applies to the other interactive widgets"
        } else {
            "disable controls to inspect the library's disabled state"
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .child(theme::text(if matches!(self.item.demo, Demo::Graph) {
                "frequency / gain response shape"
            } else {
                self.item.name
            }))
            .child(
                div()
                    .id("widget-preview")
                    .debug_selector({
                        let id = self.id("widget-preview");
                        move || id.clone()
                    })
                    .w_full()
                    .max_w(px(if self.narrow { 260.0 } else { 680.0 }))
                    .p(px(8.0))
                    .overflow_x_scroll()
                    .border_1()
                    .border_color(rgb(theme::control_style(&*cx).border))
                    .child(self.content(cx)),
            )
            .child(theme::text(&self.status))
            .when(!matches!(self.item.demo, Demo::Graph), |sample| {
                sample.child(theme::text(
                    "numeric: drag / double-click to type / arrows / escape · tab and shift-tab move focus",
                ))
            })
            .child(theme::text(instructions))
            .child(theme::text(disabled_hint))
    }
}
