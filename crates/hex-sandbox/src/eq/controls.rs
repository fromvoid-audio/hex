//! EQ fixture control construction, event subscriptions, and control-to-node sync.
use super::events::{handle_graph_event, handle_marquee, select_bank};
use super::{Local, NODE_KINDS, apply_numeric, current};
use crate::gallery::{EQ_KEY, Fixture, Gallery, Number};
use gpui::{Context, prelude::*};
use hex_devices::eq::Node;
use hex_ui_kit::theme;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlPresentation,
    NumericEventPhase, NumericScale, NumericSpec, ResponseGraph, ResponseGraphEvent,
    ResponseGraphMarqueeEvent, ResponseGraphMarqueePhase, ResponseGraphPhase, Selector,
    SelectorAppearance, SelectorChanged, SelectorConfig, Toggle, ToggleAppearance, ToggleChanged,
    ToggleConfig,
};

pub(in crate::gallery) fn fixture(cx: &mut Context<Gallery>) -> Result<Fixture, String> {
    let active_theme = theme::ActiveTheme::get(cx);
    let mut subscriptions = Vec::new();
    let mut numbers = Vec::new();
    for (index, (label, min, max, value, scale, unit)) in [
        (
            "out",
            0.0,
            4.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            "db",
        ),
        (
            "freq",
            20.0,
            20_000.0,
            1_000.0,
            NumericScale::Logarithmic,
            "hz",
        ),
        ("gain", -24.0, 24.0, 6.0, NumericScale::Bipolar, "db"),
        ("q", 0.1, 18.0, 0.707, NumericScale::Logarithmic, ""),
    ]
    .into_iter()
    .enumerate()
    {
        let width = if index == 0 { 58.0 } else { 104.0 };
        let config = NumericControlConfig::new(
            format!("fixture-eq-numeric-{index}"),
            theme::text(label),
            NumericControlPresentation::InlineValue,
            NumericSpec::new(min, max, value, scale, 2, Some(unit)).map_err(|e| e.to_string())?,
            value,
            theme::device_style(active_theme, theme::DeviceStyleRole::Readout),
        )
        .map_err(|e| e.to_string())?;
        let entity = cx.new(|cx| {
            let mut control = NumericControl::from_config(cx, config);
            let _ = control.set_inline_value_width(width, cx);
            control.set_tab_navigation(true, cx);
            control
        });
        subscriptions.push(cx.subscribe(
            &entity,
            move |view, _, event: &NumericControlEvent, cx| {
                if !matches!(event.phase, NumericEventPhase::Begin)
                    && let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                {
                    apply_numeric(fixture, index, event.value);
                }
                cx.notify();
            },
        ));
        numbers.push(Number {
            entity,
            role: theme::DeviceStyleRole::Readout,
            width,
            height: 14.0,
        });
    }

    let mut toggles = Vec::new();
    for (index, label) in [
        "on", "st", "l", "r", "m", "s", "spectrum", "input", "listen",
    ]
    .into_iter()
    .enumerate()
    {
        let config = ToggleConfig::new(
            format!("fixture-eq-toggle-{index}"),
            theme::text(label),
            matches!(index, 0 | 1 | 6 | 7),
            theme::device_style(active_theme, theme::DeviceStyleRole::Control),
        )
        .map_err(str::to_owned)?
        .with_appearance(ToggleAppearance::CompactButton);
        let entity = cx.new(|cx| Toggle::from_config(cx, config));
        subscriptions.push(
            cx.subscribe(&entity, move |view, _, event: &ToggleChanged, cx| {
                if index == 0
                    && let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                    && let Some(local) = fixture.eq_local.as_mut()
                    && let Some(node) = local.selected_node_mut()
                {
                    node.enabled = event.checked;
                } else if (1..=5).contains(&index)
                    && let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                {
                    if event.checked {
                        let bank = (index - 1) as u8;
                        if let Err(error) = select_bank(fixture, bank, cx) {
                            view.error = Some(error);
                        }
                    }
                    let bank = fixture
                        .eq_local
                        .as_ref()
                        .map_or(0, |local| usize::from(local.bank));
                    for other in 1..=5 {
                        fixture.toggles[other]
                            .update(cx, |toggle, cx| toggle.set_checked(other == bank + 1, cx));
                    }
                }
                cx.notify();
            }),
        );
        toggles.push(entity);
    }

    let mut selectors = Vec::new();
    for (index, labels) in [
        vec!["stereo", "left/right", "mid/side"],
        vec![
            "bell",
            "low shelf",
            "high shelf",
            "low cut",
            "high cut",
            "notch",
        ],
        vec!["12 db/oct", "24 db/oct", "36 db/oct", "48 db/oct"],
    ]
    .into_iter()
    .enumerate()
    {
        let config = SelectorConfig::new(
            format!("fixture-eq-selector-{index}"),
            labels.into_iter().map(theme::text),
            0,
            theme::device_style(active_theme, theme::DeviceStyleRole::Control),
        )
        .map_err(str::to_owned)?
        .with_appearance(SelectorAppearance::CompactSelector);
        let entity = cx.new(|cx| Selector::from_config(cx, config));
        subscriptions.push(
            cx.subscribe(&entity, move |view, _, event: &SelectorChanged, cx| {
                if let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                    && let Some(local) = fixture.eq_local.as_mut()
                {
                    match index {
                        0 if event.index <= 2 => local.state.mode = event.index as u8,
                        1 => {
                            if let (Some(&kind), Some(node)) =
                                (NODE_KINDS.get(event.index), local.selected_node_mut())
                            {
                                node.kind = kind;
                            }
                        }
                        2 if event.index <= 3 => {
                            if let Some(node) = local.selected_node_mut() {
                                node.slope = event.index as u8;
                            }
                        }
                        _ => {}
                    }
                }
                cx.notify();
            }),
        );
        selectors.push(entity);
    }

    let graph = cx.new(|cx| {
        let mut graph = ResponseGraph::new(
            cx,
            "fixture-eq-graph",
            theme::device_style(active_theme, theme::DeviceStyleRole::Display),
        );
        graph.set_editable(true, cx);
        graph.set_creation_enabled(true);
        graph.set_creation_drag_enabled(true);
        graph.set_backspace_removal(true);
        graph.set_blank_marquee_enabled(true, cx);
        graph
    });
    subscriptions.push(
        cx.subscribe(&graph, |view, _, event: &ResponseGraphEvent, cx| {
            let cancel = event.phase == ResponseGraphPhase::Cancel;
            if !cancel && (view.disabled || !view.is_eq_active()) {
                return;
            }
            if let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                && let Err(error) = handle_graph_event(fixture, *event, cx)
            {
                fixture.graph.update(cx, |graph, cx| graph.cancel(cx));
                view.error = Some(error);
            }
            cx.notify();
        }),
    );
    subscriptions.push(
        cx.subscribe(&graph, |view, _, event: &ResponseGraphMarqueeEvent, cx| {
            if event.phase != ResponseGraphMarqueePhase::Cancel
                && (view.disabled || !view.is_eq_active())
            {
                return;
            }
            if let Some(fixture) = view.fixtures.get_mut(EQ_KEY)
                && let Err(error) = handle_marquee(fixture, event, cx)
            {
                view.error = Some(error);
            }
            cx.notify();
        }),
    );

    let mut fixture = Fixture {
        key: EQ_KEY.to_owned(),
        _subscriptions: subscriptions,
        numbers,
        toggles,
        selectors,
        graph,
        eq_local: Some(Local::new()?),
        discrete_height: 14.0,
    };
    if let Some(state) = current(&fixture, cx)
        && let Some(local) = fixture.eq_local.as_mut()
    {
        local.state = state;
    }
    Ok(fixture)
}

pub(super) fn sync_selected_controls(
    fixture: &Fixture,
    cx: &mut Context<Gallery>,
) -> Result<(), String> {
    if let Some(node) = fixture.eq_local.as_ref().and_then(Local::selected_node) {
        set_controls(fixture, node, cx)?;
    }
    Ok(())
}

pub(super) fn set_controls(
    fixture: &Fixture,
    node: Node,
    cx: &mut Context<Gallery>,
) -> Result<(), String> {
    for (index, value) in [
        (1, f64::from(node.frequency_hz)),
        (2, f64::from(node.gain_db)),
        (3, f64::from(node.q)),
    ] {
        fixture.numbers[index]
            .entity
            .update(cx, |control, cx| control.set_external_value(value, cx))
            .map_err(|e| e.to_string())?;
    }
    fixture.toggles[0].update(cx, |toggle, cx| toggle.set_checked(node.enabled, cx));
    let kind_index = NODE_KINDS
        .iter()
        .position(|kind| *kind == node.kind)
        .unwrap_or(0);
    fixture.selectors[1]
        .update(cx, |selector, cx| selector.set_selected(kind_index, cx))
        .map_err(str::to_owned)?;
    fixture.selectors[2]
        .update(cx, |selector, cx| {
            selector.set_selected(usize::from(node.slope), cx)
        })
        .map_err(str::to_owned)?;
    Ok(())
}
