//! EQ fixture response model projection, graph sync, and shared body composition.
use super::{INPUT_TOGGLE, SAMPLE_RATE, SPECTRUM_TOGGLE, current};
use crate::gallery::{Fixture, Gallery, eq_spectrum};
use gpui::{Context, Div, div, prelude::*, px};
use hex_devices::eq;
use hex_ui_kit::{
    device_composition,
    eq_panel::{axes, node_geometry as ui_node_geometry},
    theme,
};
use hex_ui_model::eq_panel::{node_geometry, sampling};
use hex_widgets::{ResponseGraphModel, ResponseGraphNode};

pub(in crate::gallery) fn model(fixture: &Fixture, cx: &gpui::App) -> Option<ResponseGraphModel> {
    let state = current(fixture, cx)?;
    let bank = usize::from(fixture.eq_local.as_ref()?.bank);
    let authored = state.encode().ok()?;
    let mut curves = sampling::curves(&state, SAMPLE_RATE, |frequencies| {
        hex_devices::native_effect_frequency_response(&authored, SAMPLE_RATE, frequencies).ok()?
    })?;
    if bank == 2 || bank == 4 {
        curves.swap(0, 1);
    }
    let [primary, secondary] = curves;
    let (analyzer, input_analyzer, analyzer_peak) = eq_spectrum::layers(
        fixture.toggles[SPECTRUM_TOGGLE].read(cx).checked(),
        fixture.toggles[INPUT_TOGGLE].read(cx).checked(),
    );
    Some(ResponseGraphModel {
        primary,
        secondary,
        analyzer,
        input_analyzer,
        analyzer_peak,
        nodes: state
            .nodes
            .iter()
            .filter(|node| usize::from(node.bank) == bank)
            .map(|node| ResponseGraphNode {
                accent: None,
                id: node.id.value(),
                position: node_geometry::node_position(node, SAMPLE_RATE),
                enabled: node.enabled,
                selected: fixture.eq_local.as_ref().is_some_and(|local| {
                    local.selected == Some(node.id) || local.group.contains(&node.id)
                }),
            })
            .collect(),
    })
}

pub(in crate::gallery) fn sync(fixture: &Fixture, disabled: bool, cx: &mut Context<Gallery>) {
    let Some(model) = model(fixture, cx) else {
        return;
    };
    let show_hint = !disabled
        && fixture
            .eq_local
            .as_ref()
            .is_some_and(|local| local.drag.is_none() && local.state.nodes.len() < eq::MAX_NODES);
    let relative_command_y_nodes: Vec<u32> = fixture
        .eq_local
        .as_ref()
        .map(|local| {
            local
                .state
                .nodes
                .iter()
                .filter(|node| node.kind == eq::NodeKind::Bell)
                .map(|node| node.id.value())
                .collect()
        })
        .unwrap_or_default();
    let active_theme = theme::ActiveTheme::get(cx);
    fixture.graph.update(cx, |graph, cx| {
        if disabled {
            graph.cancel(cx);
        }
        graph.set_editable(!disabled, cx);
        graph.set_creation_enabled(!disabled);
        graph.set_creation_hint_resolver(show_hint.then_some(ui_node_geometry::creation_hint), cx);
        graph.set_blank_marquee_enabled(!disabled, cx);
        let _ = graph.set_relative_command_y_nodes(relative_command_y_nodes, cx);
        let _ = graph.set_axes(Some(axes::frequency_axes(SAMPLE_RATE)), cx);
        let _ = graph.set_model(
            model,
            theme::device_style(active_theme, theme::DeviceStyleRole::Display),
            cx,
        );
    });
}

pub(in crate::gallery) fn body(fixture: &Fixture, active_theme: theme::ActiveTheme) -> Div {
    let row = || {
        div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .w_full()
            .flex_shrink_0()
    };
    let number = |i, label: &str| {
        row()
            .h(px(16.0))
            .child(
                div()
                    .w(px(if i == 0 { 18.0 } else { 32.0 }))
                    .child(theme::text(label)),
            )
            .child(fixture.number(i))
    };
    let mut banks = row();
    for i in 1..=5 {
        banks = banks.child(fixture.toggle(i, 14.0));
    }
    let controls = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            row()
                .child(fixture.selector(0, 72.0))
                .child(number(0, "out").w(px(78.0))),
        )
        .child(banks)
        .child(
            row()
                .child(fixture.toggle(6, 44.0))
                .child(fixture.toggle(7, 32.0))
                .child(fixture.toggle(8, 38.0)),
        )
        .child(
            row()
                .child(fixture.toggle(0, 14.0))
                .child(fixture.selector(1, 120.0)),
        )
        .child(number(1, "freq"))
        .child(number(2, "gain"))
        .child(number(3, "q"))
        .child(
            row()
                .child(div().w(px(32.0)).child(theme::text("slope")))
                .child(fixture.selector(2, 104.0)),
        )
        .child(theme::text("fixture · no audio"));
    device_composition::eq_graph_body(
        active_theme,
        fixture.graph.clone(),
        device_composition::eq_sidebar(
            "fixture-eq-sidebar",
            controls,
            div().child(theme::text("no audio")),
        ),
    )
}
