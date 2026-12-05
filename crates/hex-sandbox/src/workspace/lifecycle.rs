//! Preparation, construction, menu interaction, and action handlers for `Workspace`.
use super::*;

impl Workspace {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub fn prepare(kind: Kind, active_theme: impl theme::ThemeSource) -> Result<Prepared, String> {
        Self::prepare_scoped(kind, "", active_theme)
    }
    pub fn prepare_scoped(
        kind: Kind,
        prefix: &str,
        active_theme: impl theme::ThemeSource,
    ) -> Result<Prepared, String> {
        let active_theme = active_theme.active_theme();
        let id = |name: &str| format!("{prefix}{name}");
        let style = theme::control_style(active_theme);
        let calibrated_meter = matches!(kind, Kind::MeterIndicator(_));
        let spec = if calibrated_meter {
            NumericSpec::new(-60.0, 6.0, -24.0, NumericScale::Linear, 1, Some("dbfs"))
        } else if matches!(kind, Kind::TimeMarkers) {
            NumericSpec::new(0.0, 1.0, 0.25, NumericScale::Linear, 2, None::<&str>)
        } else {
            NumericSpec::new(0.0, 2.0, 0.5, NumericScale::Linear, 2, None::<&str>)
        }
        .map_err(|e| e.to_string())?;
        let number = |index, label, value| {
            NumericControlConfig::new(
                id(&format!("workspace-level-{index}")),
                theme::text(label),
                NumericControlKind::HorizontalSlider,
                spec.clone(),
                value,
                style,
            )
            .map(|c| c.with_presentation(NumericControlPresentation::FilledSlider))
            .map_err(|e| e.to_string())
        };
        let text_kind = if let Kind::Text(kind) = kind {
            kind
        } else {
            TextInputKind::Value
        };
        Ok(Prepared {
            kind,
            prefix: prefix.to_owned(),
            numbers: if calibrated_meter {
                [
                    number(0, "level dbfs", -24.0)?,
                    number(1, "held peak dbfs", -12.0)?,
                ]
            } else if matches!(kind, Kind::TimeMarkers) {
                [number(0, "anchor", 0.25)?, number(1, "end", 0.5)?]
            } else {
                [number(0, "left", 0.25)?, number(1, "right", 0.5)?]
            },
            selector: SelectorConfig::new(
                id("workspace-meter-state"),
                if calibrated_meter {
                    vec!["signal", "silence", "invalid signal", "overload"]
                } else {
                    vec!["signal", "offline", "stopped", "fault", "invalid signal"]
                }
                .into_iter()
                .map(theme::text),
                0,
                style,
            )?,
            text: TextInputConfig {
                id: id("workspace-text").into(),
                kind: text_kind,
                style,
                action_style: theme::action_style(active_theme),
                font_family: theme::FONT_FAMILY.into(),
                placeholder: theme::text("type a local query"),
                clear_name: theme::text("clear local query"),
                clear_glyph: theme::text("×"),
                max_bytes: if text_kind == TextInputKind::Value {
                    1024
                } else {
                    65_536
                },
            },
        })
    }
    pub fn new(p: Prepared, cx: &mut Context<Self>) -> Self {
        let [left, right] = p.numbers;
        let numbers = [
            cx.new(|cx| NumericControl::from_config(cx, left)),
            cx.new(|cx| NumericControl::from_config(cx, right)),
        ];
        let selector = cx.new(|cx| Selector::from_config(cx, p.selector));
        let text = cx.new(|cx| TextInput::new(cx, p.text));
        text.update(cx, |t, cx| {
            t.set_tab_navigation(true, cx);
            if matches!(p.kind, Kind::Text(TextInputKind::Value)) {
                t.set_text("Verse S 🎹", cx);
            }
        });
        let mut subscriptions = Vec::new();
        for number in &numbers {
            number.update(cx, |n, cx| n.set_tab_navigation(true, cx));
            subscriptions
                .push(cx.subscribe(number, |_, _, _: &NumericControlEvent, cx| cx.notify()));
        }
        selector.update(cx, |s, cx| s.set_tab_navigation(true, cx));
        subscriptions.push(cx.subscribe(&selector, |s, _, e: &SelectorChanged, cx| {
            s.status = format!("local meter state · {}", e.label);
            cx.notify();
        }));
        subscriptions.push(cx.subscribe(&text, |s, text, _: &TextInputChanged, cx| {
            s.status = format!("local text · {}", text.read(cx).text());
            cx.notify();
        }));
        Self {
            kind: p.kind,
            prefix: p.prefix,
            numbers,
            selector,
            text,
            focus: cx.focus_handle(),
            accessibility_lifetime: gpui::AccessibilityLifetime::default(),
            menu: None,
            menu_anchor: Rc::new(Cell::new(None)),
            enabled: true,
            active: false,
            count: 0,
            splitter: None,
            splitter_original: 80.0,
            splitter_extent: 80.0,
            scroll: gpui::ScrollHandle::new(),
            status: "local fixture · ready".into(),
            _subscriptions: subscriptions,
        }
    }
    pub(super) fn id(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        for n in &self.numbers {
            n.update(cx, |n, cx| n.cancel(cx));
        }
        self.menu = None;
        if self.splitter.take().is_some() {
            self.splitter_extent = self.splitter_original;
            self.status = "local splitter cancelled".into();
        }
        cx.notify();
    }
    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.cancel(cx);
        self.enabled = enabled;
        self.text.update(cx, |t, cx| t.set_enabled(enabled, cx));
        self.selector.update(cx, |s, cx| s.set_enabled(enabled, cx));
        for n in &self.numbers {
            n.update(cx, |n, cx| n.set_enabled(enabled, cx));
        }
        cx.notify();
    }
    pub fn restyle(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        self.text.update(cx, |t, cx| {
            t.set_external_style(style, theme::action_style(active_theme), cx)
        })?;
        self.selector
            .update(cx, |s, cx| s.set_external_style(style, cx))?;
        for n in &self.numbers {
            n.update(cx, |n, cx| n.set_external_style(style, cx))
                .map_err(|e| e.to_string())?;
        }
        cx.notify();
        Ok(())
    }
    pub fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.kind {
            Kind::Text(_) => self.text.focus_handle(cx).focus(window),
            Kind::OutputMeter | Kind::LevelMeter | Kind::MeterIndicator(_) => {
                self.numbers[0].focus_handle(cx).focus(window)
            }
            _ => self.focus.focus(window),
        }
    }
    pub(super) fn open_menu(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        let grid = matches!(self.kind, Kind::Menu(true));
        let labels = if grid {
            vec!["none", "circle", "triangle", "square", "add"]
        } else {
            vec!["first choice", "second choice", "third choice"]
        };
        let items = labels
            .into_iter()
            .enumerate()
            .map(|(i, label)| MenuItem {
                label,
                swatch: (!grid).then_some([0x77b6bb, 0x809fca, 0xcf7773][i % 3]),
                checked: i == self.count as usize % if grid { 5 } else { 3 },
                action: i,
            })
            .collect();
        let focus = cx.focus_handle();
        focus.focus(window);
        self.menu = Some(PopupMenu {
            scroll: Default::default(),
            position,
            icon_grid: grid.then(|| vec!["○", "△", "□", "+"]),
            items,
            selected: 0,
            focus,
            previous_focus: Some(self.focus.clone()),
        });
        cx.notify();
    }
    pub(super) fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled {
            self.count = index as u64;
            self.status = format!("local menu choice · {}", index + 1);
        }
        self.dismiss(window, cx);
    }
    pub(super) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.menu.take()
            && let Some(focus) = menu.previous_focus
        {
            focus.focus(window);
        }
        cx.notify();
    }
    pub(super) fn navigate(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.menu {
            let len = menu.items.len();
            if len > 0 {
                menu.selected = if forward {
                    (menu.selected + 1) % len
                } else {
                    (menu.selected + len - 1) % len
                };
                cx.notify();
            }
        }
    }
    pub(super) fn press(&mut self, cx: &mut Context<Self>) {
        if self.enabled {
            self.active = !self.active;
            self.count = self.count.saturating_add(1);
            self.status = format!(
                "local button · {} · {}",
                self.count,
                if self.active { "on" } else { "off" }
            );
            cx.notify();
        }
    }
    pub(super) fn press_action(&mut self, cx: &mut Context<Self>) {
        if self.enabled {
            self.count = self.count.saturating_add(1);
            self.status = format!("local action · {} calls", self.count);
            cx.notify();
        }
    }
}
