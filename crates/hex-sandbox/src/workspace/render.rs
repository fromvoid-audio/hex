//! Body composition, GPUI `Render` implementation, and local tooltip view.
use super::*;

impl Workspace {
    fn body(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        match self.kind {
            Kind::Text(kind) => div()
                .w_full()
                .max_w(px(220.0))
                .child(self.text.clone())
                .child(theme::text(if kind == TextInputKind::Value {
                    "source case is preserved · copy to inspect · 1024-byte input limit"
                } else {
                    "local query · clear button keeps its slot · 65536-byte input limit"
                })),
            Kind::Menu(_) => div()
                .on_children_prepainted({
                    let anchor = self.menu_anchor.clone();
                    move |bounds, _, _| {
                        anchor.set(bounds.first().map(|b| gpui::point(b.left(), b.bottom())))
                    }
                })
                .child(
                    action(
                        theme::text("open local menu"),
                        theme::action_style(active_theme),
                    )
                    .id("workspace-open-menu")
                    .debug_selector({
                        let id = self.id("workspace-open-menu");
                        move || id.clone()
                    })
                    .w(px(140.0))
                    .h(px(22.0))
                    .track_focus(&self.focus)
                    .border_1()
                    .border_color(rgb(theme::control_style(active_theme).surface))
                    .focus(move |style| {
                        style.border_color(rgb(theme::control_style(active_theme).focus_marker))
                    })
                    .opacity(if self.enabled { 1.0 } else { 0.4 })
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|s, e: &gpui::MouseDownEvent, w, cx| {
                            s.open_menu(e.position, w, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_key_down(cx.listener(
                        |s, e: &gpui::KeyDownEvent, w, cx| {
                            if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                                s.open_menu(
                                    s.menu_anchor.get().unwrap_or(w.mouse_position()),
                                    w,
                                    cx,
                                );
                                cx.stop_propagation();
                            }
                        },
                    )),
                ),
            Kind::OutputMeter | Kind::LevelMeter => {
                let meter = if self.kind == Kind::OutputMeter {
                    div().child(
                        div()
                            .id("workspace-meter-slot")
                            .w_full()
                            .overflow_x_scroll()
                            .child(output_meter::render(active_theme, self.signal(cx))),
                    )
                } else {
                    div().flex().gap(px(8.0)).children({
                        let levels = match self.signal(cx) {
                            MeterInput::Last { left, right } => [left, right],
                            _ => [f32::NAN; 2],
                        };
                        let control_style = theme::control_style(active_theme);
                        let meter_colors = theme::meter_colors(active_theme);
                        levels.into_iter().enumerate().map(move |(i, value)| {
                            level_meter(
                                self.id(&format!("workspace-gauge-{i}")).into(),
                                value,
                                value.is_finite() && value > 1.0,
                                LevelMeterStyle {
                                    background: control_style.rail,
                                    fill: meter_colors.color(MeterLevel::from_amplitude(
                                        value,
                                        value.is_finite() && value > 1.0,
                                    )),
                                    above: meter_colors.clipping,
                                },
                            )
                            .w(px(12.0))
                            .h(px(100.0))
                        })
                    })
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .w_full()
                    .child(meter)
                    .child(div().w_full().max_w(px(220.0)).child(self.selector.clone()))
                    .children(
                        self.numbers
                            .iter()
                            .map(|n| div().w_full().max_w(px(220.0)).h(px(20.0)).child(n.clone())),
                    )
                    .child(theme::text(if self.kind == Kind::OutputMeter {
                        format!(
                            "local fixture · {}",
                            output_meter::description(self.signal(cx))
                        )
                    } else {
                        "local normalized gauge · over-unity values show a marker · no audio".into()
                    }))
            }
            Kind::MeterIndicator(channels) => self.indicator(channels, cx),
            Kind::RoundAction(kind) => self.round_action(kind, window, cx),
            Kind::Splitter(axis) => div().child(self.splitter_panel(axis, cx)),
            Kind::Button(name) => {
                let glyph = match name {
                    "play" => "▶",
                    "stop" => "■",
                    "record" | "arm" => "●",
                    "mute" => "m",
                    "track" => "1",
                    "solo" => "s",
                    "fold" => {
                        if self.active {
                            "▾"
                        } else {
                            "▸"
                        }
                    }
                    _ => "+",
                };
                let control_style = theme::control_style(active_theme);
                let style = if self.active {
                    theme::action_style(active_theme)
                        .with_state_colors(control_style.accent, control_style.accent_text)
                } else {
                    theme::action_style(active_theme)
                };
                div().child(
                    toggle_action(theme::text(glyph), style)
                        .id("workspace-button")
                        .debug_selector({
                            let id = self.id("workspace-button");
                            move || id.clone()
                        })
                        .w(px(20.0))
                        .h(px(20.0))
                        .track_focus(&self.focus)
                        .border_1()
                        .border_color(rgb(control_style.surface))
                        .focus(move |style| style.border_color(rgb(control_style.focus_marker)))
                        .opacity(if self.enabled { 1.0 } else { 0.4 })
                        .tooltip(move |_, cx| {
                            cx.new(|_| {
                                LocalTooltip(theme::text(format!("{name} · local ui fixture")))
                            })
                            .into()
                        })
                        .on_click(cx.listener(|s, _, window, cx| {
                            if s.enabled {
                                s.focus.focus(window);
                                s.press(cx);
                            }
                        }))
                        .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, _, cx| {
                            if matches!(e.keystroke.key.as_str(), "enter" | "space") {
                                s.press(cx);
                                cx.stop_propagation();
                            }
                        })),
                )
            }
            Kind::TimeMarkers => {
                let first = self.numbers[0].read(cx).value() as f32;
                let second = self.numbers[1].read(cx).value() as f32;
                let start = first.min(second);
                let end = first.max(second);
                let mut preview = div()
                    .debug_selector(|| "workspace-time-marker-preview".into())
                    .relative()
                    .w_full()
                    .h(px(100.0))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Background,
                    )))
                    .child(div().absolute().top(px(24.0)).w_full().h(px(2.0)).bg(rgb(
                        theme::color_in(active_theme, theme::PaletteRole::Primary),
                    )))
                    .child(
                        div()
                            .absolute()
                            .top(px(28.0))
                            .bottom(px(8.0))
                            .left(gpui::relative(start))
                            .w(gpui::relative(end - start))
                            .bg(rgb(theme::time_selection_fill(active_theme)))
                            .opacity(theme::TIME_SELECTION_OPACITY),
                    );
                let marker_color = theme::time_position_marker_color(active_theme);
                for edge in [TimeMarkerEdge::Top, TimeMarkerEdge::Bottom] {
                    let mut markers = div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .h(px(TIME_POSITION_MARKER_HEIGHT))
                        .when(edge == TimeMarkerEdge::Top, |layer| {
                            layer.top(px(24.0 - TIME_POSITION_MARKER_HEIGHT))
                        })
                        .when(edge == TimeMarkerEdge::Bottom, |layer| layer.bottom_0());
                    markers = markers.children(time_position_marker(
                        format!("sandbox-marker-{edge:?}-start").into(),
                        start,
                        if start == end {
                            TimeMarkerEndpoint::Point
                        } else {
                            TimeMarkerEndpoint::Start
                        },
                        edge,
                        marker_color,
                    ));
                    if start != end {
                        markers = markers.children(time_position_marker(
                            format!("sandbox-marker-{edge:?}-end").into(),
                            end,
                            TimeMarkerEndpoint::End,
                            edge,
                            marker_color,
                        ));
                    }
                    preview = preview.child(markers);
                }
                div()
                    .w_full()
                    .child(preview)
                    .children(self.numbers.iter().cloned())
            }
            Kind::ScrollingList => div().child(
                div()
                    .id("workspace-scroll-list")
                    .debug_selector({
                        let id = self.id("workspace-scroll-list");
                        move || id.clone()
                    })
                    .w(px(200.0))
                    .h(px(110.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .track_focus(&self.focus)
                    .border_1()
                    .border_color(rgb(theme::control_style(active_theme).surface))
                    .focus(move |style| {
                        style.border_color(rgb(theme::control_style(active_theme).focus_marker))
                    })
                    .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, _, cx| {
                        if !s.enabled {
                            return;
                        }
                        s.count = match e.keystroke.key.as_str() {
                            "up" => s.count.saturating_sub(1),
                            "down" => s.count.saturating_add(1).min(23),
                            "home" => 0,
                            "end" => 23,
                            _ => return,
                        };
                        s.scroll.scroll_to_item(s.count as usize);
                        s.status = format!("local list row · {}", s.count + 1);
                        cx.notify();
                        cx.stop_propagation();
                    }))
                    .children((0..24).map(|i| {
                        let control_style = theme::control_style(active_theme);
                        toggle_action(
                            theme::text(format!("local row {}", i + 1)),
                            if self.count == i as u64 {
                                theme::action_style(active_theme).with_state_colors(
                                    control_style.accent,
                                    control_style.accent_text,
                                )
                            } else {
                                theme::action_style(active_theme)
                            },
                        )
                        .id(i)
                        .debug_selector({
                            let id = self.id(&format!("workspace-row-{i}"));
                            move || id.clone()
                        })
                        .justify_start()
                        .px(px(4.0))
                        .h(px(20.0))
                        .w_full()
                        .on_click(cx.listener(move |s, _, window, cx| {
                            if s.enabled {
                                s.focus.focus(window);
                                s.count = i as u64;
                                s.status = format!("local list row · {}", i + 1);
                                cx.notify();
                            }
                        }))
                    })),
            ),
        }
    }
}
impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.splitter.is_some_and(|gesture| {
            !gesture.matches_window(window) || !self.focus.is_focused(window)
        }) {
            self.cancel(cx);
        }
        let popup = self.menu.as_ref().map(|menu| {
            gpui::deferred(
                gpui::anchored()
                    .position(gpui::point(px(0.0), px(0.0)))
                    .child(
                        div()
                            .w(window.bounds().size.width)
                            .h(window.bounds().size.height)
                            .child(context_menu::popup(
                                menu,
                                window,
                                cx,
                                Self::choose,
                                Self::dismiss,
                                Self::navigate,
                            )),
                    ),
            )
            .with_priority(100)
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(self.body(window, cx))
            .child(theme::text(&self.status))
            .children(popup)
    }
}
pub(super) struct LocalTooltip(pub(super) gpui::SharedString);
impl Render for LocalTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = theme::control_style(&*cx);
        div()
            .font_family(theme::FONT_FAMILY)
            .text_xs()
            .bg(rgb(style.raised))
            .text_color(rgb(style.text))
            .p(px(4.0))
            .child(self.0.clone())
    }
}
