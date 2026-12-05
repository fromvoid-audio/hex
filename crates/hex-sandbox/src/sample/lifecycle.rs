//! Sample fixture event handling, cancellation, enablement, theme restyling, and focus.
use super::response_demo;
use super::{Demo, Sample};
use gpui::{Context, Focusable, Window, prelude::*};
use hex_ui_kit::theme;
use hex_widgets::*;

impl Sample {
    pub(super) fn bar_event(&mut self, e: &BarEditorEvent, cx: &mut Context<Self>) {
        match e.phase {
            BarEditorPhase::Begin => self.bars_before = Some(self.values),
            BarEditorPhase::Cancel => {
                if let Some(before) = self.bars_before.take() {
                    self.values = before;
                }
            }
            _ => {}
        }
        if e.phase != BarEditorPhase::Cancel {
            if matches!(e.mode, BarEditorMode::Clear) {
                let [first, last] = e.columns;
                if first <= last && last < 32 {
                    self.values[first..=last].fill(0.0);
                }
            } else {
                let i = ((e.position[0] * 32.0) as usize).min(31);
                self.values[i] = e.position[1].clamp(0.0, 1.0);
            }
        }
        if e.phase == BarEditorPhase::Commit {
            self.bars_before = None;
        }
        if let Err(e) = self
            .bars
            .update(cx, |b, cx| b.set_values(self.values, 32, cx))
        {
            self.status = e.into();
            return;
        }
        self.status = format!(
            "bar · {:?} · {:.3}, {:.3}",
            e.phase, e.position[0], e.position[1]
        );
        cx.notify();
    }

    pub(super) fn graph_event(&mut self, e: &ResponseGraphEvent, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        let Some(node_id) = self.response.event(e) else {
            self.status = "point edit refused · up to 16 points".into();
            self.graph.update(cx, |g, cx| g.cancel(cx));
            cx.notify();
            return;
        };
        let style = theme::control_style(&*cx);
        let can_create = self.response.can_create();
        if let Err(error) = self.graph.update(cx, |g, cx| {
            g.set_creation_enabled(can_create);
            g.set_model(self.response.model.clone(), style, cx)
        }) {
            self.status = error.into();
            return;
        }
        self.status = if let Some(node) = self
            .response
            .model
            .nodes
            .iter()
            .find(|node| node.id == node_id)
        {
            format!(
                "node {node_id} · {:?} · {:.0} hz · {:+.1} db",
                e.phase,
                response_demo::frequency(node.position[0]),
                response_demo::gain(node.position[1])
            )
        } else {
            format!("node {node_id} · {:?}", e.phase)
        };
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.rectangle
            .update(cx, |rectangle, cx| rectangle.cancel(cx));
        if let Some(w) = &self.workspace {
            w.update(cx, |w, cx| w.cancel(cx));
        }
        for n in &self.numbers {
            n.update(cx, |n, cx| n.cancel(cx));
        }
        self.graph.update(cx, |g, cx| g.cancel(cx));
        self.bars.update(cx, |b, cx| b.cancel(cx));
        // Restore synchronously before replacing entities/subscriptions on theme
        // changes. Cancel notifications may arrive after that replacement.
        let style = theme::control_style(&*cx);
        if self.response.cancel()
            && let Err(e) = self.graph.update(cx, |g, cx| {
                g.set_model(self.response.model.clone(), style, cx)
            })
        {
            self.status = e.into();
        }
        let can_create = self.enabled && self.response.can_create();
        self.graph
            .update(cx, |g, _| g.set_creation_enabled(can_create));
        if let Some(before) = self.bars_before.take() {
            self.values = before;
            if let Err(e) = self
                .bars
                .update(cx, |b, cx| b.set_values(self.values, 32, cx))
            {
                self.status = e.into();
            }
        }
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.cancel(cx);
        self.enabled = enabled;
        self.rectangle
            .update(cx, |rectangle, cx| rectangle.set_enabled(enabled, cx));
        if let Some(w) = &self.workspace {
            w.update(cx, |w, cx| w.set_enabled(enabled, cx));
        }
        for n in &self.numbers {
            n.update(cx, |n, cx| n.set_enabled(enabled, cx));
        }
        self.toggle.update(cx, |t, cx| t.set_enabled(enabled, cx));
        self.selector.update(cx, |s, cx| s.set_enabled(enabled, cx));
        let can_create = enabled && self.response.can_create();
        self.graph.update(cx, |g, cx| {
            g.set_editable(enabled, cx);
            g.set_creation_enabled(can_create);
        });
        self.bars
            .update(cx, |bars, cx| bars.set_enabled(enabled, cx));
        cx.notify();
    }

    pub fn restyle(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        self.cancel(cx);
        let style = theme::control_style(&*cx);
        if let Some(w) = &self.workspace {
            w.update(cx, |w, cx| w.restyle(cx))?;
        }
        if self.style == style {
            return Ok(());
        }
        for n in &self.numbers {
            n.update(cx, |n, cx| n.set_external_style(style, cx))
                .map_err(|e| e.to_string())?;
        }
        self.toggle
            .update(cx, |t, cx| t.set_external_style(style, cx))?;
        self.selector
            .update(cx, |s, cx| s.set_external_style(style, cx))?;
        self.graph.update(cx, |g, cx| {
            g.set_model(self.response.model.clone(), style, cx)
        })?;
        // These two widgets have no external style setter. Rebuild only their view
        // entities, preserving authored local values and reconnecting subscriptions.
        let color = self.picker.read(cx).color();
        let hue = self.picker.read(cx).hsv().hue;
        let config = ColorPickerConfig::new(self.id("sandbox-color"), color, hue, style)?;
        self.picker = cx.new(|cx| ColorPicker::from_config(cx, config));
        self.bars = cx.new(|cx| BarEditor::new(cx, self.id("sandbox-bars"), style));
        self.bars
            .update(cx, |b, cx| b.set_values(self.values, 32, cx))?;
        self.bars
            .update(cx, |bars, cx| bars.set_enabled(self.enabled, cx));
        self.paint_subscriptions.clear();
        self.paint_subscriptions
            .push(cx.subscribe(&self.bars, |s, _, e: &BarEditorEvent, cx| {
                s.bar_event(e, cx)
            }));
        self.paint_subscriptions.push(cx.subscribe(
            &self.picker,
            |s, _, e: &ColorPickerEvent, cx| {
                s.status = format!("color · #{:06x}", e.color.packed());
                cx.notify();
            },
        ));
        self.style = style;
        cx.notify();
        Ok(())
    }

    pub fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.item.demo {
            Demo::Workspace(_) => {
                if let Some(w) = &self.workspace {
                    w.update(cx, |w, cx| w.focus_first(window, cx));
                }
            }
            Demo::Toggle(_) | Demo::Chrome(_) | Demo::Frame("device header" | "device frame") => {
                self.toggle.focus_handle(cx).focus(window)
            }
            Demo::Color => {}
            Demo::Selector(_) => self.selector.focus_handle(cx).focus(window),
            Demo::Rectangle(_) | Demo::TimeRange => self.rectangle.focus_handle(cx).focus(window),
            Demo::Bars => self.bars.focus_handle(cx).focus(window),
            Demo::Graph => self.graph.focus_handle(cx).focus(window),
            _ => {
                if let Some(n) = self.numbers.first() {
                    n.focus_handle(cx).focus(window);
                }
            }
        }
    }
}
