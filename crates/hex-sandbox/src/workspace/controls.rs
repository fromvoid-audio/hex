//! Meter indicators, splitters, round actions, and local meter signal helpers.
use super::*;

impl Workspace {
    pub(super) fn indicator_readout(
        &self,
        channels: MeterChannels,
        cx: &gpui::App,
    ) -> MeterIndicatorReadout {
        let state = self.selector.read(cx).selected();
        let channel = |offset| MeterChannelReadout {
            level_dbfs: match state {
                1 => f32::NEG_INFINITY,
                2 => f32::NAN,
                _ => self.numbers[0].read(cx).value() as f32 + offset,
            },
            held_peak_dbfs: match state {
                1 => None,
                2 => Some(f32::INFINITY),
                _ => Some(self.numbers[1].read(cx).value() as f32 + offset),
            },
            clipping: state == 3,
        };
        match channels {
            MeterChannels::Mono => MeterIndicatorReadout::Mono(channel(0.0)),
            MeterChannels::Stereo => MeterIndicatorReadout::Stereo([channel(0.0), channel(6.0)]),
        }
    }
    pub(super) fn indicator(&self, channels: MeterChannels, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        let meter_colors = theme::meter_colors(active_theme);
        let readout = self.indicator_readout(channels, cx);
        let meter = match meter_indicator(
            self.id("workspace-indicator").into(),
            readout,
            METER_INDICATOR_TICKS_DBFS.map(|dbfs| theme::text(format!("{:.0}", -dbfs))),
            MeterIndicatorStyle {
                controls: style,
                signal: meter_colors.signal,
                near_peak: meter_colors.near_peak,
                peak: style.text,
                overload: meter_colors.clipping,
            },
        ) {
            Ok(meter) => div().h(px(148.0)).child(meter),
            Err(error) => div().child(theme::text(format!(
                "meter indicator unavailable · {error}"
            ))),
        };
        div().flex().flex_col().gap(px(6.0)).w_full()
            .child(meter)
            .child(div().w_full().max_w(px(220.0)).child(self.selector.clone()))
            .children(self.numbers.iter().map(|number|
                div().w_full().max_w(px(220.0)).h(px(20.0)).child(number.clone())))
            .child(theme::text(match channels {
                MeterChannels::Mono => "local dbfs level and held peak · overload is explicit · no audio",
                MeterChannels::Stereo => "local dbfs level and held peak · right channel adds 6 db · overload is explicit · no audio",
            }))
    }
    fn splitter_input(cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(cx.entity(), |view| view.splitter, Self::splitter_event)
    }
    fn splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => {
                if !self.enabled {
                    return false;
                }
                self.splitter_original = self.splitter_extent;
                self.splitter = Some(gesture);
                self.focus.focus(window);
                self.status = "local splitter preview · escape restores the prior size".into();
            }
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.splitter.is_none() {
                    return false;
                }
                self.splitter_extent = (self.splitter_original + delta).clamp(16.0, 140.0);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.splitter = None;
                    self.count = self.count.saturating_add(1);
                    self.status = format!(
                        "local splitter kept · {} px · {} releases",
                        self.splitter_extent, self.count
                    );
                }
            }
            SplitterEvent::Cancel(_) => {
                if self.splitter.take().is_none() {
                    return false;
                }
                self.splitter_extent = self.splitter_original;
                self.status = "local splitter cancelled".into();
            }
        }
        cx.notify();
        true
    }
    pub(super) fn splitter_panel(
        &self,
        axis: SplitterAxis,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let input = Self::splitter_input(cx);
        let style = theme::control_style(cx);
        let first = div()
            .debug_selector({
                let id = self.id("workspace-splitter-first");
                move || id.clone()
            })
            .flex_shrink_0()
            .overflow_hidden()
            .bg(rgb(style.raised))
            .child(theme::text("pane 1"));
        let first = match axis {
            SplitterAxis::Horizontal => first.w(px(self.splitter_extent)).h_full(),
            SplitterAxis::Vertical => first.h(px(self.splitter_extent)).w_full(),
        };
        div()
            .id(gpui::SharedString::from(
                self.id("workspace-splitter-frame"),
            ))
            .track_focus(&self.focus)
            .capture_key_down(input.escape_listener())
            .relative()
            .w_full()
            .max_w(px(240.0))
            .h(px(220.0))
            .flex()
            .when(axis == SplitterAxis::Vertical, |frame| frame.flex_col())
            .border_1()
            .border_color(rgb(style.border))
            .focus(move |frame| frame.border_color(rgb(style.focus_marker)))
            .opacity(if self.enabled { 1.0 } else { 0.4 })
            .child(first)
            .child(input.handle(
                self.id("workspace-splitter").into(),
                SplitterHandleConfig::thin(axis, style.border),
            ))
            .child(
                div()
                    .min_w_0()
                    .min_h_0()
                    .flex_1()
                    .overflow_hidden()
                    .child(theme::text("pane 2")),
            )
            .child(input.pointer_layer())
    }
    pub(super) fn round_action(
        &self,
        kind: RoundActionKind,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let colors = theme::control_style(active_theme);
        let background = colors.accent;
        let hover = theme::color_in(active_theme, theme::PaletteRole::PrimaryDark);
        let style = ActionStyle {
            background,
            text: theme::readable_text(background, colors.text),
            hover_background: hover,
            hover_text: Some(theme::readable_text(hover, colors.text)),
        };
        let name = match kind {
            RoundActionKind::Label => "run local labeled action",
            RoundActionKind::Icon => "run local icon action",
        };
        let entity = cx.entity();
        let owner = entity.downgrade();
        let pressed = theme::action_press_style(style);
        let button = round_action_surface("workspace-round-action", style, colors.border, pressed)
            .debug_selector({
                let id = self.id("workspace-round-action");
                move || id.clone()
            })
            .w(px(if kind == RoundActionKind::Label {
                40.0
            } else {
                ROUND_ACTION_SIZE
            }))
            .child(theme::text(if kind == RoundActionKind::Label {
                "ext"
            } else {
                "▶"
            }))
            .track_focus(&self.focus)
            .focus(move |focus| focus.border_color(rgb(colors.focus_marker)))
            .opacity(if self.enabled { 1.0 } else { 0.4 })
            .when(!self.enabled, |button| {
                button.active(|pressed| pressed.opacity(0.4))
            })
            .tooltip(move |_, cx| cx.new(|_| LocalTooltip(theme::text(name))).into())
            .on_click(cx.listener(|view, _, window, cx| {
                if view.enabled {
                    view.focus.focus(window);
                    view.press_action(cx);
                }
            }))
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, _, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    if !event.is_held {
                        view.press_action(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .accessibility(
                gpui::AccessibilityDescriptor {
                    id: gpui::AccessibilityId(entity.entity_id().as_u64()),
                    revision: 0,
                    lifetime: self.accessibility_lifetime.weak(),
                    name: theme::text(name),
                    value: gpui::AccessibilityValue::Button,
                    enabled: self.enabled,
                    focused: self.focus.is_focused(window),
                    status: None,
                },
                move |request, window, cx| {
                    owner
                        .update(cx, |view, cx| {
                            if !view.enabled {
                                return false;
                            }
                            match request.action {
                                gpui::AccessibilityAction::Focus => {
                                    view.focus.focus(window);
                                    true
                                }
                                gpui::AccessibilityAction::Press => {
                                    view.focus.focus(window);
                                    view.press_action(cx);
                                    true
                                }
                                _ => false,
                            }
                        })
                        .unwrap_or(false)
                },
            );
        div().child(button).child(theme::text(
            "momentary command · each click, enter or space runs once · no toggle state",
        ))
    }
    pub(super) fn signal(&self, cx: &gpui::App) -> MeterInput {
        match self.selector.read(cx).selected() {
            1 => MeterInput::Offline,
            2 => MeterInput::Stopped,
            3 => MeterInput::Fault,
            4 => MeterInput::Last {
                left: f32::NAN,
                right: f32::INFINITY,
            },
            _ => MeterInput::Last {
                left: self.numbers[0].read(cx).value() as f32,
                right: self.numbers[1].read(cx).value() as f32,
            },
        }
    }
}
