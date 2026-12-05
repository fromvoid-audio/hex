//! Sample fixture preparation and GPUI entity construction for the native widget sandbox.
use super::rectangle_demo::{self, RectangleDemo};
use super::response_demo::ResponseDemo;
use super::waveform_demo;
use super::{Demo, Item, Prepared, Sample, Workspace};
use gpui::{Context, prelude::*};
use hex_ui_kit::theme;
use hex_widgets::*;
use std::{cell::RefCell, rc::Rc};

impl Sample {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub fn prepare(item: Item, active_theme: impl theme::ThemeSource) -> Result<Prepared, String> {
        Self::prepare_scoped(item, "", active_theme)
    }

    pub fn prepare_scoped(
        item: Item,
        prefix: &str,
        active_theme: impl theme::ThemeSource,
    ) -> Result<Prepared, String> {
        let active_theme = active_theme.active_theme();
        let id = |name: &str| format!("{prefix}{name}");
        let style = theme::control_style(active_theme);
        let (appearance, layout, scale) = match item.demo {
            Demo::Numeric(a, l, s) => (a, l, s),
            _ => (
                NumericControlPresentation::CompactSlider,
                DialLayout::ReadoutGap,
                NumericScale::Linear,
            ),
        };
        let (min, max, default, unit) = match scale {
            NumericScale::Logarithmic => (20.0, 20_000.0, 440.0, "hz"),
            NumericScale::Bipolar => (-100.0, 100.0, 0.0, "%"),
            NumericScale::LinearAmplitudeDecibels => (0.0, 2.0, 1.0, "db"),
            NumericScale::Linear => (0.0, 100.0, 50.0, "%"),
        };
        let spec =
            NumericSpec::new(min, max, default, scale, 2, Some(unit)).map_err(|e| e.to_string())?;
        let mut numbers = Vec::new();
        for (i, initial) in [0.0, 0.5, 1.0].into_iter().enumerate() {
            let config = NumericControlConfig::new(
                id(&format!("sandbox-number-{i}")),
                theme::text(if matches!(item.demo, Demo::Waveform(_)) {
                    ["selection start", "amplitude", "selection end"][i]
                } else {
                    ["minimum", "middle", "maximum"][i]
                }),
                appearance,
                spec.clone(),
                spec.from_normalized(initial).map_err(|e| e.to_string())?,
                style,
            )
            .map_err(|e| e.to_string())?
            .with_dial_layout(layout);
            numbers.push(config);
        }
        let toggle_config =
            ToggleConfig::new(id("sandbox-toggle"), theme::text("enabled"), true, style)?
                .with_appearance(match item.demo {
                    Demo::Toggle(a) => a,
                    Demo::Frame("device header" | "device frame") => {
                        ToggleAppearance::CompactSquare
                    }
                    _ => ToggleAppearance::Standard,
                });
        let choices = if matches!(item.demo, Demo::Curve) {
            vec![theme::text("horizontal grid"), theme::text("centered grid")]
        } else {
            ["sine", "triangle", "square"].map(theme::text).to_vec()
        };
        let selector_config = SelectorConfig::new(id("sandbox-selector"), choices, 0, style)?
            .with_appearance(match item.demo {
                Demo::Selector(a) => a,
                _ => SelectorAppearance::Standard,
            })
            .with_accessibility_name(theme::text(if matches!(item.demo, Demo::Curve) {
                "plot grid"
            } else {
                "wave shape"
            }));
        let picker = ColorPickerConfig::new(
            id("sandbox-color"),
            RgbColor::new(75, 150, 210),
            210.0,
            style,
        )?;
        Ok(Prepared {
            item,
            prefix: prefix.to_owned(),
            numbers,
            toggle: toggle_config,
            selector: selector_config,
            picker,
            workspace: if let Demo::Workspace(kind) = item.demo {
                Some(Workspace::prepare_scoped(kind, prefix, active_theme)?)
            } else {
                None
            },
        })
    }

    pub fn new(prepared: Prepared, cx: &mut Context<Self>) -> Self {
        let Prepared {
            item,
            prefix,
            numbers: configs,
            toggle: toggle_config,
            selector: selector_config,
            picker: picker_config,
            workspace,
        } = prepared;
        let style = theme::control_style(&*cx);
        let mut status = "local fixture · ready".to_string();
        let mut subscriptions = Vec::new();
        let mut numbers = Vec::new();
        for (i, config) in configs.into_iter().enumerate() {
            let number = cx.new(|cx| NumericControl::from_config(cx, config));
            number.update(cx, |n, cx| n.set_tab_navigation(true, cx));
            subscriptions.push(
                cx.subscribe(&number, move |s, _, e: &NumericControlEvent, cx| {
                    s.status = format!("value {} · {:?} · {:.4}", i + 1, e.phase, e.value);
                    cx.notify();
                }),
            );
            numbers.push(number);
        }
        let toggle = cx.new(|cx| Toggle::from_config(cx, toggle_config));
        toggle.update(cx, |t, cx| t.set_tab_navigation(true, cx));
        subscriptions.push(cx.subscribe(&toggle, |s, _, e: &ToggleChanged, cx| {
            s.status = format!("toggle · {}", e.checked);
            cx.notify();
        }));
        let selector = cx.new(|cx| Selector::from_config(cx, selector_config));
        selector.update(cx, |s, cx| s.set_tab_navigation(true, cx));
        subscriptions.push(cx.subscribe(&selector, |s, _, e: &SelectorChanged, cx| {
            s.status = format!("choice {} · {}", e.index + 1, e.label);
            cx.notify();
        }));
        let response = ResponseDemo::new();
        let graph = cx.new(|cx| ResponseGraph::new(cx, format!("{prefix}sandbox-graph"), style));
        if let Err(e) = graph.update(cx, |g, cx| {
            g.set_editable(true, cx);
            g.set_creation_enabled(true);
            g.set_creation_drag_enabled(true);
            g.set_backspace_removal(true);
            g.set_tab_navigation(true, cx);
            g.set_marquee_enabled(true, cx);
            g.set_axes(
                Some(ResponseGraphAxes {
                    horizontal: [
                        (20.0_f32, "20 hz"),
                        (100.0, "100 hz"),
                        (1000.0, "1 khz"),
                        (10_000.0, "10 khz"),
                        (20_000.0, "20 khz"),
                    ]
                    .into_iter()
                    .map(|(hz, label)| ((hz / 20.0).ln() / 1000.0_f32.ln(), theme::text(label)))
                    .collect(),
                    vertical: [(0.0, "-12 db"), (0.5, "0 db"), (1.0, "+12 db")]
                        .into_iter()
                        .map(|(y, label)| (y, theme::text(label)))
                        .collect(),
                    right: vec![],
                }),
                cx,
            )?;
            g.set_model(response.model.clone(), style, cx)
        }) {
            status = e.into();
        }
        subscriptions.push(cx.subscribe(&graph, |s, _, e: &ResponseGraphEvent, cx| {
            s.graph_event(e, cx)
        }));
        subscriptions.push(
            cx.subscribe(&graph, |s, _, e: &ResponseGraphMarqueeEvent, cx| {
                if !s.enabled && e.phase != ResponseGraphMarqueePhase::Cancel {
                    return;
                }
                s.response.marquee(e);
                let style = theme::control_style(&*cx);
                if let Err(error) = s
                    .graph
                    .update(cx, |g, cx| g.set_model(s.response.model.clone(), style, cx))
                {
                    s.status = error.into();
                }
                cx.notify();
            }),
        );
        let values = std::array::from_fn(|i| 0.25 + (i % 8) as f32 * 0.08);
        let bars = cx.new(|cx| BarEditor::new(cx, format!("{prefix}sandbox-bars"), style));
        if let Err(e) = bars.update(cx, |b, cx| b.set_values(values, 32, cx)) {
            status = e.into();
        }
        let mut paint_subscriptions = Vec::new();
        paint_subscriptions
            .push(cx.subscribe(&bars, |s, _, e: &BarEditorEvent, cx| s.bar_event(e, cx)));
        let picker = cx.new(|cx| ColorPicker::from_config(cx, picker_config));
        paint_subscriptions.push(cx.subscribe(&picker, |s, _, e: &ColorPickerEvent, cx| {
            s.status = format!("color · #{:06x} · hue {:.1}", e.color.packed(), e.hsv.hue);
            cx.notify();
        }));
        let rectangle = cx.new(|cx| {
            RectangleDemo::new(
                match item.demo {
                    Demo::Rectangle(true) => rectangle_demo::Kind::Section,
                    Demo::TimeRange => rectangle_demo::Kind::TimeRange,
                    _ => rectangle_demo::Kind::Clip,
                },
                format!("{prefix}sandbox-rectangle"),
                cx,
            )
        });
        Self {
            item,
            prefix,
            numbers,
            toggle,
            selector,
            graph,
            response,
            rectangle,
            waveform_cache: Rc::new(RefCell::new(waveform_demo::Cache::default())),
            bars,
            values,
            bars_before: None,
            picker,
            _subscriptions: subscriptions,
            paint_subscriptions,
            style,
            enabled: true,
            status,
            narrow: false,
            actions: 0,
            workspace: workspace.map(|p| cx.new(|cx| Workspace::new(p, cx))),
        }
    }

    pub(super) fn id(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }
}
