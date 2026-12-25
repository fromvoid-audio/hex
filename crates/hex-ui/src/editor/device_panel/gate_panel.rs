//! Ableton-style Gate composition using shared Lattice dials, live activity
//! display with draggable Threshold/Return/Floor handles, and external sidechain.
use super::modulators::live_shape;
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effective_parameter_value, finalize_controls_except_graph,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px};
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::DeviceId;
use hex_session::device_gesture::{DeviceParameterSnapshot, GestureTarget};
use hex_widgets::{DeviceSectionSurface, device_compact_section};
use std::time::Instant;

pub(super) mod display;

pub(super) const FRAME_WIDTH: f32 = crate::device_composition::GATE_FRAME_WIDTH;

const THRESHOLD: ParameterId = ParameterId::from_static(1);
const RETURN: ParameterId = ParameterId::from_static(2);
const FLOOR: ParameterId = ParameterId::from_static(3);
const DIAL_PARAMETERS: [ParameterId; 6] = [
    THRESHOLD,
    RETURN,
    FLOOR,
    ParameterId::from_static(4),
    ParameterId::from_static(5),
    ParameterId::from_static(6),
];
const FLIP: ParameterId = ParameterId::from_static(7);
const LOOKAHEAD: ParameterId = ParameterId::from_static(8);
const SC_GAIN: ParameterId = ParameterId::from_static(9);
const SC_MIX: ParameterId = ParameterId::from_static(10);
const SC_EQ_MODE: ParameterId = ParameterId::from_static(11);
const SC_EQ_FREQ: ParameterId = ParameterId::from_static(12);
const SC_EQ_Q: ParameterId = ParameterId::from_static(13);

fn effective_param(
    view: &mut EditorView,
    device: DeviceId,
    device_view: &NativeDeviceView,
    id: ParameterId,
) -> Option<ParameterValue> {
    device_view
        .parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == id)
        .map(|parameter| {
            effective_parameter_value(
                view,
                ParameterKey {
                    device,
                    parameter: id,
                },
                parameter.value,
            )
        })
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    model: &hex_project::Device,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let device = model.id();
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let first = gate_column(
        view,
        cx,
        device,
        identity,
        device_view,
        &DIAL_PARAMETERS[..3],
    );
    let second = gate_column(
        view,
        cx,
        device,
        identity,
        device_view,
        &DIAL_PARAMETERS[3..],
    );
    let threshold_db = match effective_param(view, device, device_view, THRESHOLD) {
        Some(ParameterValue::Float(v)) if v.is_finite() => v,
        _ => display::THRESHOLD_DEFAULT_DB,
    };
    let return_db = match effective_param(view, device, device_view, RETURN) {
        Some(ParameterValue::Float(v)) if v.is_finite() => v,
        _ => display::RETURN_DEFAULT_DB,
    };
    let floor_db = match effective_param(view, device, device_view, FLOOR) {
        Some(ParameterValue::Float(v)) if v.is_finite() => v,
        _ => display::FLOOR_DEFAULT_DB,
    };
    let flip = effective_param(view, device, device_view, FLIP) == Some(ParameterValue::Bool(true));
    let reading = super::device_meter::dynamics_reading(view, model);
    let display_style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let snapshot = display::GateDisplaySnapshot {
        reading,
        now: Instant::now(),
        threshold_db,
        return_db,
        floor_db,
        flip,
        meter_colors: theme::meter_colors(active_theme),
        target: theme::meter_target_spec(
            active_theme,
            display_style.rail,
            view.active_target_gain_db(),
        ),
        display_style,
        text_color: theme::color_in(active_theme, theme::PaletteRole::Text),
        live: display::live_views(
            view,
            cx,
            live_shape::Subject::effect(device, &device_view.parameters),
        ),
    };
    let live_display = device_compact_section(display_style, DeviceSectionSurface::Display)
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .p(px(4.0))
        .child(display::render(view, cx, device, snapshot));

    let sidechain = device_view
        .port_capabilities
        .has_sidechain_input()
        .then(|| super::compressor_panel::sidechain::control(view, cx, device))
        .flatten();
    let mut control = |id, presentation| {
        device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == id)
            .map(|parameter| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    device,
                    identity,
                    parameter,
                    presentation,
                    ControlText {
                        codec: if id == SC_MIX {
                            Some(NumericDisplayCodec::Percent)
                        } else {
                            None
                        },
                        ..ControlText::default()
                    },
                )
            })
            .unwrap_or_else(|| div().child(theme::text("unsupported")))
    };
    let row = |label: &str, ctrl: Div| {
        div()
            .h(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(2.0))
            .child(theme::text(label))
            .child(ctrl)
    };
    let extras = crate::device_composition::dense_rail(
        active_theme,
        crate::device_composition::rail_column()
            .w(px(138.0))
            .flex_shrink_0()
            .text_size(px(8.0))
            .child(row(
                "flip",
                control(FLIP, ControlPresentation::CompactSelector),
            ))
            .child(row(
                "look",
                control(LOOKAHEAD, ControlPresentation::CompactSelector),
            ))
            .when_some(sidechain, |rail, selector| {
                rail.child(
                    div()
                        .h(px(16.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .debug_selector(move || format!("gate-sidechain-row-{}", device.value()))
                        .child(selector.w_full()),
                )
            })
            .child(row(
                "sc db",
                control(SC_GAIN, ControlPresentation::InlineValue),
            ))
            .child(row(
                "sc %",
                control(SC_MIX, ControlPresentation::InlineValue),
            ))
            .child(row(
                "sc eq",
                control(SC_EQ_MODE, ControlPresentation::CompactSelector),
            ))
            .child(row(
                "freq",
                control(SC_EQ_FREQ, ControlPresentation::InlineValue),
            ))
            .child(row("q", control(SC_EQ_Q, ControlPresentation::InlineValue))),
    )
    .w(px(146.0))
    .flex_shrink_0();
    crate::device_composition::paired_rails(active_theme, first, second)
        .child(live_display)
        .child(extras)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

fn gate_column(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    device_view: &NativeDeviceView,
    parameters: &[ParameterId],
) -> Div {
    let mut controls = crate::device_composition::rail_column();
    for id in parameters {
        let control = device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == *id)
            .map(|parameter| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    device,
                    identity,
                    parameter,
                    ControlPresentation::CompactDial,
                    ControlText::default(),
                )
            })
            .unwrap_or_else(|| div().child(crate::theme::text("unsupported")));
        controls = controls.child(control);
    }
    controls
}

fn handle_display_event(
    view: &mut EditorView,
    device: DeviceId,
    display_id: gpui::EntityId,
    event: display::GateDisplayEvent,
    cx: &mut Context<EditorView>,
) {
    match event.target {
        display::GateHandleTarget::Threshold => {
            handle_threshold_snapshot_event(view, device, display_id, event, cx);
        }
        display::GateHandleTarget::Return => {
            handle_single_param_event(
                view,
                device,
                display_id,
                RETURN,
                event.phase,
                event.return_db,
                cx,
            );
        }
        display::GateHandleTarget::Floor => {
            handle_single_param_event(
                view,
                device,
                display_id,
                FLOOR,
                event.phase,
                event.floor_db,
                cx,
            );
        }
    }
}

fn handle_threshold_snapshot_event(
    view: &mut EditorView,
    device: DeviceId,
    display_id: gpui::EntityId,
    event: display::GateDisplayEvent,
    cx: &mut Context<EditorView>,
) {
    let thresh_key = ParameterKey {
        device,
        parameter: THRESHOLD,
    };
    let ret_key = ParameterKey {
        device,
        parameter: RETURN,
    };
    let build_snapshot = |thresh: ParameterValue, ret: ParameterValue| {
        DeviceParameterSnapshot::new(&[(THRESHOLD, thresh), (RETURN, ret)])
            .map_err(|_| "gate parameters unavailable")
    };
    if event.phase == display::GateHandlePhase::Reset {
        if !finalize_controls_except_graph(view, cx, display_id) {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some()
            || view.device_panel.gesture.has_pending_terminal()
        {
            return;
        }
        let Some(state) =
            crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                .map(|dev| dev.state().clone())
        else {
            return;
        };
        let cur_thresh = effective_parameter_value(
            view,
            thresh_key,
            hex_engine::native_device_parameter(&state, THRESHOLD)
                .unwrap_or(ParameterValue::Float(display::THRESHOLD_DEFAULT_DB)),
        );
        let cur_ret = effective_parameter_value(
            view,
            ret_key,
            hex_engine::native_device_parameter(&state, RETURN)
                .unwrap_or(ParameterValue::Float(display::RETURN_DEFAULT_DB)),
        );
        let next_thresh = ParameterValue::Float(event.threshold_db);
        let next_ret = ParameterValue::Float(event.return_db);
        if cur_thresh == next_thresh && cur_ret == next_ret {
            return;
        }
        let result = build_snapshot(cur_thresh, cur_ret).and_then(|initial| {
            let target = build_snapshot(next_thresh, next_ret)?;
            view.begin_device_snapshot_gesture(device, initial)?;
            view.device_panel
                .pending_values
                .insert(thresh_key, next_thresh);
            view.device_panel.pending_values.insert(ret_key, next_ret);
            let finish = view.device_panel.gesture.finish_snapshot(target);
            if finish.is_err() {
                view.device_panel.pending_values.remove(&thresh_key);
                view.device_panel.pending_values.remove(&ret_key);
                let _ = view.cancel_device_gesture();
            } else {
                view.pump_device_gesture();
            }
            finish
        });
        if let Err(error) = result {
            view.device_panel.message = Some(error.to_owned());
        }
        cx.notify();
        return;
    }
    if event.phase == display::GateHandlePhase::Begin {
        if !finalize_controls_except_graph(view, cx, display_id) {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some() {
            return;
        }
        let Some(state) =
            crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                .map(|dev| dev.state().clone())
        else {
            return;
        };
        let cur_thresh = effective_parameter_value(
            view,
            thresh_key,
            hex_engine::native_device_parameter(&state, THRESHOLD)
                .unwrap_or(ParameterValue::Float(display::THRESHOLD_DEFAULT_DB)),
        );
        let cur_ret = effective_parameter_value(
            view,
            ret_key,
            hex_engine::native_device_parameter(&state, RETURN)
                .unwrap_or(ParameterValue::Float(display::RETURN_DEFAULT_DB)),
        );
        let result = build_snapshot(cur_thresh, cur_ret)
            .and_then(|initial| view.begin_device_snapshot_gesture(device, initial));
        if let Err(error) = result {
            view.device_panel.message = Some(error.to_owned());
            cx.notify();
            return;
        }
        view.device_panel
            .pending_values
            .insert(thresh_key, cur_thresh);
        view.device_panel.pending_values.insert(ret_key, cur_ret);
        cx.notify();
        return;
    }
    let Some(snapshot) = view.device_panel.gesture.snapshot() else {
        return;
    };
    if snapshot.target != (GestureTarget::DeviceParameterSnapshot { device })
        || view.device_panel.gesture.has_pending_terminal()
    {
        return;
    }
    if event.phase == display::GateHandlePhase::Cancel {
        view.device_panel.pending_values.remove(&thresh_key);
        view.device_panel.pending_values.remove(&ret_key);
        let _ = view.cancel_device_gesture();
        cx.notify();
        return;
    }
    if !event.threshold_db.is_finite() || !event.return_db.is_finite() {
        return;
    }
    let next_thresh = ParameterValue::Float(event.threshold_db);
    let next_ret = ParameterValue::Float(event.return_db);
    let Ok(next_snap) = build_snapshot(next_thresh, next_ret) else {
        return;
    };
    view.device_panel
        .pending_values
        .insert(thresh_key, next_thresh);
    view.device_panel.pending_values.insert(ret_key, next_ret);
    let result: Result<(), &'static str> = match event.phase {
        display::GateHandlePhase::Change => {
            let r = view
                .device_panel
                .gesture
                .change_snapshot(next_snap)
                .map(|_| ());
            if r.is_ok() {
                view.pump_device_gesture();
            }
            r
        }
        display::GateHandlePhase::Commit => {
            let r = view.device_panel.gesture.finish_snapshot(next_snap);
            if r.is_ok() {
                view.pump_device_gesture();
            }
            r
        }
        _ => return,
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.to_owned());
    }
    cx.notify();
}

fn handle_single_param_event(
    view: &mut EditorView,
    device: DeviceId,
    display_id: gpui::EntityId,
    parameter: ParameterId,
    phase: display::GateHandlePhase,
    value_db: f32,
    cx: &mut Context<EditorView>,
) {
    let key = ParameterKey { device, parameter };
    let target = GestureTarget::DeviceParameter { device, parameter };
    if phase == display::GateHandlePhase::Reset {
        if !finalize_controls_except_graph(view, cx, display_id) {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some()
            || view.device_panel.gesture.has_pending_terminal()
        {
            return;
        }
        let Some(canonical) =
            crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                .and_then(|dev| hex_engine::native_device_parameter(dev.state(), parameter).ok())
        else {
            return;
        };
        let current = effective_parameter_value(view, key, canonical);
        let default = ParameterValue::Float(value_db);
        if current == default {
            return;
        }
        if let Err(error) = view.begin_device_gesture(target, current) {
            view.device_panel.message = Some(error.to_owned());
            cx.notify();
            return;
        }
        view.device_panel.pending_values.insert(key, default);
        let result = view
            .change_device_gesture(default)
            .and_then(|()| view.finish_device_gesture(default));
        if let Err(error) = result {
            view.device_panel.pending_values.remove(&key);
            let _ = view.cancel_device_gesture();
            view.device_panel.message = Some(error.to_owned());
        }
        cx.notify();
        return;
    }
    if phase == display::GateHandlePhase::Begin {
        if !finalize_controls_except_graph(view, cx, display_id) {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some() {
            return;
        }
        let Some(canonical) =
            crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                .and_then(|dev| hex_engine::native_device_parameter(dev.state(), parameter).ok())
        else {
            return;
        };
        let initial = effective_parameter_value(view, key, canonical);
        if let Err(error) = view.begin_device_gesture(target, initial) {
            view.device_panel.message = Some(error.to_owned());
            cx.notify();
            return;
        }
        view.device_panel.pending_values.insert(key, initial);
        cx.notify();
        return;
    }
    let Some(snapshot) = view.device_panel.gesture.snapshot() else {
        return;
    };
    if snapshot.target != target || view.device_panel.gesture.has_pending_terminal() {
        return;
    }
    if phase == display::GateHandlePhase::Cancel {
        view.device_panel.pending_values.remove(&key);
        let _ = view.cancel_device_gesture();
        cx.notify();
        return;
    }
    if !value_db.is_finite() {
        return;
    }
    let value = ParameterValue::Float(value_db);
    view.device_panel.pending_values.insert(key, value);
    let result = match phase {
        display::GateHandlePhase::Change => view.change_device_gesture(value),
        display::GateHandlePhase::Commit => view.finish_device_gesture(value),
        _ => return,
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.to_owned());
    }
    cx.notify();
}
