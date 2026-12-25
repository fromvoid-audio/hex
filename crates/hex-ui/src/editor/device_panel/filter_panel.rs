//! Filter panel using shared parameter controls and the provider's wet response.

mod drag;
mod graph;
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effective_parameter_value, parameter_control_with_presentation,
};
use crate::device_composition::{self, dense_rail, plot};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px, rgb};
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use hex_project::Device;

pub(super) const FRAME_WIDTH: f32 = 760.0;
const DIAL_GAP: f32 = 3.0;
const DIAL_PAIR_WIDTH: f32 = 2.0 * hex_widgets::MICRO_DIAL_WIDTH + DIAL_GAP;
const MORPH_MODES: [ParameterValue; 4] = [
    ParameterValue::Choice(4), // morph
    ParameterValue::Choice(5), // dj
    ParameterValue::Choice(6), // notch + lp
    ParameterValue::Choice(9), // vowel
];
const STATIC_CONTROLS: [u32; 7] = [1, 2, 3, 4, 5, 14, 15];

pub(super) struct Preview {
    state: NativeDeviceState,
    values: [ParameterValue; 7],
    sample_rate: u32,
    graph: gpui::Entity<graph::Graph>,
}

fn response(
    view: &mut EditorView,
    device: &Device,
    metadata: &NativeDeviceView,
    sample_rate: u32,
    owner: hex_engine::ProcessorChainOwner,
    cx: &mut Context<EditorView>,
) -> Option<gpui::Entity<graph::Graph>> {
    let mut values = [ParameterValue::Float(0.0); 7];
    for (number, value) in STATIC_CONTROLS.into_iter().zip(&mut values) {
        let parameter = ParameterId::from_static(number);
        let descriptor = metadata
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)?;
        *value = effective_parameter_value(
            view,
            ParameterKey {
                device: device.id(),
                parameter,
            },
            descriptor.value,
        );
    }
    if let Some(cache) = view.device_panel.filter_previews.get(&device.id())
        && cache.state == *device.state()
        && cache.values == values
        && cache.sample_rate == sample_rate
        && cache.graph.read(cx).identity.owner == owner
    {
        cache.push_spectrum(view, cx);
        return Some(cache.graph.clone());
    }
    let points = (|| {
        let mut state = hex_devices::device_previews::effect_preview_state(device.state()).ok()?;
        for (number, value) in STATIC_CONTROLS.into_iter().zip(values) {
            let parameter = ParameterId::from_static(number);
            if hex_engine::native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &state,
                parameter,
            )
            .ok()?
                != value
            {
                state = hex_engine::patch_native_device_parameter_for_class(
                    NativeDeviceClass::Effect,
                    &state,
                    parameter,
                    value,
                )
                .ok()?;
            }
        }
        hex_devices::device_previews::native_filter_response(&state, sample_rate).ok()
    })();
    let ParameterValue::Float(cutoff) = values[2] else {
        return None;
    };
    let identity = hex_engine::PostNodeIdentity::new(owner, device.id().value(), metadata.type_id);
    let ParameterValue::Float(resonance) = values[3] else {
        return None;
    };
    let editor = cx.entity().downgrade();
    let graph = if let Some(old) = view.device_panel.filter_previews.get(&device.id())
        && old.graph.read(cx).identity == identity
    {
        old.graph.update(cx, |graph, cx| {
            graph.set_response(sample_rate, cutoff, resonance, points);
            cx.notify();
        });
        old.graph.clone()
    } else {
        cx.new(|_| {
            graph::Graph::new(
                editor,
                device.id(),
                identity,
                sample_rate,
                cutoff,
                resonance,
                points,
            )
        })
    };
    view.device_panel.filter_previews.insert(
        device.id(),
        Preview {
            state: device.state().clone(),
            values,
            sample_rate,
            graph: graph.clone(),
        },
    );
    view.device_panel.filter_previews[&device.id()].push_spectrum(view, cx);
    Some(graph)
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &Device,
    metadata: &NativeDeviceView,
    owner: hex_engine::ProcessorChainOwner,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let id = device.id();
    let sample_rate = view
        .state
        .as_ref()
        .map_or(48_000, |state| state.project.sample_rate());
    let preview = response(view, device, metadata, sample_rate, owner, cx);
    let live = super::modulators::live_shape::overlay(
        view,
        cx,
        super::modulators::live_shape::Subject::effect(id, &metadata.parameters),
        move |state| {
            let points =
                hex_devices::device_previews::native_filter_response(state, sample_rate).ok()?;
            let cutoff = super::modulators::live_shape::float(
                state,
                NativeDeviceClass::Effect,
                hex_devices::filter::parameter::CUTOFF,
            )?;
            Some(super::modulators::live_shape::Shape::Curve {
                node: Some(graph::on_curve(&points, cutoff, sample_rate)),
                points: points.to_vec(),
            })
        },
    );
    let uses_morph = metadata
        .parameters
        .iter()
        .find(|p| p.descriptor.id.value() == 1)
        .is_some_and(|p| {
            let val = effective_parameter_value(
                view,
                ParameterKey {
                    device: id,
                    parameter: p.descriptor.id,
                },
                p.value,
            );
            MORPH_MODES.contains(&val)
        });
    let lfo_synced = metadata
        .parameters
        .iter()
        .find(|p| p.descriptor.id.value() == 16)
        .is_some_and(|p| {
            effective_parameter_value(
                view,
                ParameterKey {
                    device: id,
                    parameter: p.descriptor.id,
                },
                p.value,
            ) == ParameterValue::Choice(1)
        });
    let lfo_spin = metadata
        .parameters
        .iter()
        .find(|p| p.descriptor.id.value() == 18)
        .is_some_and(|p| {
            effective_parameter_value(
                view,
                ParameterKey {
                    device: id,
                    parameter: p.descriptor.id,
                },
                p.value,
            ) == ParameterValue::Choice(1)
        });
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: metadata.type_id,
    };
    let mut control = |number, presentation, label| {
        let parameter = ParameterId::from_static(number);
        metadata
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)
            .map_or_else(
                || div().child(theme::text("unsupported")),
                |entry| {
                    parameter_control_with_presentation(
                        view,
                        cx,
                        id,
                        identity,
                        entry,
                        presentation,
                        ControlText {
                            label,
                            ..ControlText::default()
                        },
                    )
                },
            )
    };
    use ControlPresentation::{CompactSelector, MicroDial};
    let filter = device_composition::rail_column()
        .child(control(1, CompactSelector, None))
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(2, CompactSelector, None))
                .child(control(14, CompactSelector, Some("ckt"))),
        )
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(3, MicroDial, None))
                .child(control(4, MicroDial, None)),
        )
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(15, MicroDial, Some("drive")))
                .child(control(6, MicroDial, Some("mix"))),
        )
        .when(uses_morph, |col| col.child(control(5, MicroDial, None)));
    let rate = if lfo_synced {
        control(17, CompactSelector, Some("div"))
    } else {
        control(8, MicroDial, Some("rate"))
    };
    let phase = if lfo_spin {
        control(19, MicroDial, Some("spin"))
    } else {
        control(10, MicroDial, Some("phase"))
    };
    let lfo = device_composition::rail_column()
        .child(theme::text("lfo"))
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(9, CompactSelector, Some("shape")))
                .child(control(16, CompactSelector, Some("sync"))),
        )
        .child(div().flex().gap(px(DIAL_GAP)).child(rate).child(control(
            7,
            MicroDial,
            Some("amount"),
        )))
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(18, CompactSelector, Some("st")))
                .child(phase),
        );
    let envelope = device_composition::rail_column()
        .child(theme::text("envelope"))
        .child(control(21, CompactSelector, Some("key")))
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(11, MicroDial, Some("amount")))
                .child(control(20, MicroDial, Some("hold"))),
        )
        .child(
            div()
                .flex()
                .gap(px(DIAL_GAP))
                .child(control(13, MicroDial, Some("attack")))
                .child(control(12, MicroDial, Some("release"))),
        );
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let graph = div()
        .debug_selector(move || format!("filter-response-{}", id.value()))
        .flex_1()
        .min_h_0()
        .w_full()
        .relative()
        .children(preview)
        .children(live);
    let upper_khz = 20.0_f32.min(sample_rate as f32 * 0.00045);
    let main = device_composition::rail_column()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .w_full()
                .flex()
                .justify_between()
                .items_center()
                .child(theme::text("wet ±48 db"))
                .child(super::eq_panel::spectrum_toggle(
                    view,
                    cx,
                    id,
                    owner,
                    metadata.type_id,
                )),
        )
        .child(plot(active_theme, graph))
        .child(
            div()
                .flex()
                .justify_between()
                .text_color(rgb(style.muted))
                .child(theme::text("20 hz"))
                .child(theme::text("log hz"))
                .child(theme::text(format!("{upper_khz:.1} khz"))),
        );
    device_composition::body(active_theme)
        .min_w(px(FRAME_WIDTH))
        .text_size(px(8.0))
        .gap(px(4.0))
        .py(px(3.0))
        .child(
            dense_rail(active_theme, filter)
                .w(px(DIAL_PAIR_WIDTH))
                .flex_shrink_0(),
        )
        .child(main)
        .child(
            dense_rail(active_theme, lfo)
                .w(px(DIAL_PAIR_WIDTH))
                .flex_shrink_0(),
        )
        .child(
            dense_rail(active_theme, envelope)
                .w(px(DIAL_PAIR_WIDTH))
                .flex_shrink_0(),
        )
        .id(ElementId::Name(
            format!("device-body-{}", id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", id.value()))
}
