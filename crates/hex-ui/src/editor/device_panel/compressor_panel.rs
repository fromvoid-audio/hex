//! Compact Compressor composition using the shared Lattice controls and plot.
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effect_preview, effective_parameter_value, finalize_controls_except_graph,
    numeric_display::NumericDisplayCodec, parameter_control_with_presentation,
};
use crate::theme;
use gpui::{
    Context, Div, ElementId, PathBuilder, Stateful, canvas, div, point, prelude::*, px, rgb,
};
use hex_devices::device_previews::{
    CompressorBallisticsCurve, CompressorTransferCurve, native_compressor_ballistics_curve_preview,
};
use hex_devices::device_view::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use hex_project::DeviceId;
use hex_session::device_gesture::GestureTarget;

pub(super) mod display;
mod kick;
mod navigation;
pub(super) mod sidechain;

const SIDECHAIN_WIDTH: f32 = 144.0;
const ADVANCED_WIDTH: f32 = 196.0;
const CORE_WIDTH: f32 = 310.0;
const FOOTER_HEIGHT: f32 = 22.0;

#[derive(Clone, Copy, Default)]
pub(super) struct Panels {
    sidechain: bool,
    advanced: bool,
}

impl Panels {
    pub(super) fn width(self) -> f32 {
        CORE_WIDTH
            + if self.sidechain { SIDECHAIN_WIDTH } else { 0.0 }
            + if self.advanced { ADVANCED_WIDTH } else { 0.0 }
    }
}

pub(super) fn panels(view: &EditorView, device: DeviceId) -> Panels {
    view.device_panel
        .compressor_panels
        .get(&device)
        .copied()
        .unwrap_or_default()
}
const THRESHOLD: ParameterId = ParameterId::from_static(1);
const RATIO: ParameterId = ParameterId::from_static(2);
const ATTACK: ParameterId = ParameterId::from_static(3);
const RELEASE: ParameterId = ParameterId::from_static(4);
const KNEE: ParameterId = ParameterId::from_static(5);
const OUTPUT: ParameterId = ParameterId::from_static(6);
const MIX: ParameterId = ParameterId::from_static(7);
const DETECTOR: ParameterId = ParameterId::from_static(8);
const MODE: ParameterId = ParameterId::from_static(9);
const ENVELOPE: ParameterId = ParameterId::from_static(10);
const AUTO_RELEASE: ParameterId = ParameterId::from_static(11);
const AUTO_MAKEUP: ParameterId = ParameterId::from_static(12);
const LOOKAHEAD: ParameterId = ParameterId::from_static(13);
const SC_GAIN: ParameterId = ParameterId::from_static(14);
const SC_MIX: ParameterId = ParameterId::from_static(15);
const SC_EQ_MODE: ParameterId = ParameterId::from_static(16);
const SC_EQ_FREQ: ParameterId = ParameterId::from_static(17);
const SC_EQ_Q: ParameterId = ParameterId::from_static(18);
const ATTACK_CURVE: ParameterId = ParameterId::from_static(19);
const RELEASE_CURVE: ParameterId = ParameterId::from_static(20);
const HOLD: ParameterId = ParameterId::from_static(21);
const RANGE: ParameterId = ParameterId::from_static(22);
const PARAMETERS: [ParameterId; 7] = [THRESHOLD, RATIO, KNEE, OUTPUT, MIX, MODE, AUTO_MAKEUP];

pub(super) type PreviewCache =
    effect_preview::PreviewCache<CompressorTransferCurve, 7, Option<ParameterValue>>;

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn cached_curve(
    view: &EditorView,
    device: DeviceId,
) -> Option<&CompressorTransferCurve> {
    view.device_panel
        .compressor_previews
        .get(&device)?
        .ok_curve()
}

fn preview(
    view: &mut EditorView,
    device: DeviceId,
    state: &NativeDeviceState,
    device_view: &NativeDeviceView,
) -> Result<CompressorTransferCurve, String> {
    // Signed v5 compressors have the original twenty controls. Only
    // include a range override for devices that actually expose it.
    let range = device_view
        .parameters
        .iter()
        .find(|p| p.descriptor.id == RANGE)
        .and_then(|p| {
            let value = effective_parameter_value(
                view,
                ParameterKey {
                    device,
                    parameter: RANGE,
                },
                p.value,
            );
            (value != p.value).then_some(value)
        });
    effect_preview::resolve(
        view,
        effect_preview::PreviewQuery {
            device,
            state,
            device_view,
            parameters: PARAMETERS,
            missing_error: "missing compressor parameter",
            extra: range,
        },
        |view| &mut view.device_panel.compressor_previews,
        |draft| {
            let patched;
            let draft = if let Some(value) = range {
                patched = hex_engine::patch_native_device_parameter_for_class(
                    NativeDeviceClass::Effect,
                    draft,
                    RANGE,
                    value,
                )
                .map_err(|error| error.to_string())?;
                &patched
            } else {
                draft
            };
            hex_devices::device_previews::native_compressor_transfer_curve(draft)
                .map_err(|error| error.to_string())
        },
    )
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    model: &hex_project::Device,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let device = model.id();
    let open = panels(view, device);
    let keyed = view.state.as_ref().is_some_and(|state| {
        state
            .project
            .sidechains()
            .iter()
            .any(|route| route.device == device)
    });
    let mode = view
        .device_panel
        .compressor_modes
        .get(&device)
        .copied()
        .unwrap_or(if keyed {
            display::Mode::Activity
        } else {
            display::Mode::Curve
        });
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let detector_value = device_view
        .parameters
        .iter()
        .find(|p| p.descriptor.id == DETECTOR)
        .map(|p| {
            effective_parameter_value(
                view,
                ParameterKey {
                    device,
                    parameter: DETECTOR,
                },
                p.value,
            )
        });
    let mode_name = if detector_value == Some(ParameterValue::Choice(1)) {
        "rms"
    } else {
        "peak"
    };
    let effective_curve = |view: &mut EditorView, id: ParameterId| -> CompressorBallisticsCurve {
        device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == id)
            .and_then(|parameter| {
                match effective_parameter_value(
                    view,
                    ParameterKey {
                        device,
                        parameter: id,
                    },
                    parameter.value,
                ) {
                    ParameterValue::Choice(choice) => {
                        CompressorBallisticsCurve::from_choice(choice).ok()
                    }
                    _ => None,
                }
            })
            .unwrap_or(CompressorBallisticsCurve::Exponential)
    };
    let sidechain = (open.sidechain && device_view.port_capabilities.has_sidechain_input())
        .then(|| sidechain::control(view, cx, device))
        .flatten();
    let curve =
        (mode == display::Mode::Curve).then(|| preview(view, device, model.state(), device_view));
    let effective_float = |view: &mut EditorView, id: ParameterId| {
        device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == id)
            .and_then(|parameter| {
                match effective_parameter_value(
                    view,
                    ParameterKey {
                        device,
                        parameter: id,
                    },
                    parameter.value,
                ) {
                    ParameterValue::Float(value) if value.is_finite() => Some(value),
                    _ => None,
                }
            })
    };
    let threshold_db = effective_float(view, THRESHOLD);
    let output_db = effective_float(view, OUTPUT);
    let reading = super::device_meter::dynamics_reading(view, model);
    let graph = display::render(
        view,
        cx,
        device,
        mode,
        reading,
        threshold_db,
        output_db,
        curve,
    );
    let tabs = display::mode_buttons(view, cx, device, mode);
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let column = |width| {
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .h_full()
            .w(px(width))
            .flex_shrink_0()
    };
    let row = || {
        div()
            .flex()
            .w_full()
            .items_center()
            .justify_between()
            .flex_shrink_0()
    };
    let footer = || {
        row().relative().h(px(FOOTER_HEIGHT)).child(
            hex_widgets::device_divider(style)
                .absolute()
                .top_0()
                .left_0()
                .w_full()
                .h(px(1.0)),
        )
    };
    let (sidechain_toggle, advanced_toggle) = navigation::toggles(cx, device, open);
    let has_hold = device_view
        .parameters
        .iter()
        .any(|p| p.descriptor.id == HOLD);
    let kick_row = (keyed && sidechain.is_some() && has_hold).then(|| kick::row(view, cx, device));
    let curves = open.advanced.then(|| {
        (
            effective_curve(view, ATTACK_CURVE),
            effective_curve(view, RELEASE_CURVE),
        )
    });
    let mut control = |id, presentation| match device_view
        .parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == id)
    {
        Some(parameter) => parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            ControlText {
                codec: match id {
                    RATIO => Some(NumericDisplayCodec::Ratio),
                    MIX | SC_MIX => Some(NumericDisplayCodec::Percent),
                    _ => None,
                },
                label: match id {
                    AUTO_RELEASE => Some("auto"),
                    AUTO_MAKEUP => Some("makeup"),
                    SC_GAIN => Some("gain"),
                    SC_MIX => Some("key mix"),
                    SC_EQ_FREQ => Some("freq"),
                    SC_EQ_Q => Some("q"),
                    OUTPUT => Some("out"),
                    MIX => Some("dry/wet"),
                    HOLD => Some("hold"),
                    RANGE => Some("range"),
                    _ => None,
                },
            },
        ),
        None => div().child(theme::text("unsupported")),
    };
    use ControlPresentation::{
        CompactButton, CompactConfirmSelector as Menu, CompactDial, InlineValue, MicroDial,
    };
    let ratio = control(RATIO, MicroDial);
    let attack = control(ATTACK, MicroDial);
    let release = control(RELEASE, MicroDial);
    let threshold = control(THRESHOLD, InlineValue);
    let knee = control(KNEE, InlineValue);
    let mix = control(MIX, CompactDial);
    let detector = control(DETECTOR, Menu);
    let auto_rel = control(AUTO_RELEASE, CompactButton);
    let auto_makeup = control(AUTO_MAKEUP, CompactButton);
    let left = column(64.0)
        .child(ratio)
        .child(attack)
        .child(release)
        .child(auto_rel)
        .child(footer().justify_center().child(sidechain_toggle));
    let right = column(68.0)
        .child(auto_makeup)
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.0))
                .child(theme::text("detect"))
                .child(detector),
        )
        .child(mix)
        .child(footer().justify_center().child(advanced_toggle));
    let main = hex_widgets::device_display(style)
        .gap_0()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .child(div().flex_1().min_h_0().w_full().child(graph))
        .child(
            row()
                .h(px(17.0))
                .px(px(4.0))
                .child(theme::text("thresh"))
                .child(threshold)
                .child(
                    div()
                        .debug_selector(move || {
                            format!("compressor-{mode_name}-detector-{}", device.value())
                        })
                        .child(theme::text(mode_name)),
                ),
        )
        .child(
            footer()
                .px(px(3.0))
                .child(tabs)
                .child(theme::text("knee"))
                .child(knee),
        );
    let key_panel = open.sidechain.then(|| {
        column(SIDECHAIN_WIDTH)
            .px(px(4.0))
            .relative()
            .child(
                hex_widgets::device_divider(style)
                    .absolute()
                    .top_0()
                    .right_0(),
            )
            .children(sidechain)
            .child(
                row()
                    .child(theme::text("key eq"))
                    .child(control(SC_EQ_MODE, Menu)),
            )
            .child(
                row()
                    .child(control(SC_GAIN, CompactDial))
                    .child(control(SC_EQ_FREQ, CompactDial)),
            )
            .child(
                row()
                    .child(control(SC_MIX, CompactDial))
                    .child(control(SC_EQ_Q, CompactDial)),
            )
            .children(kick_row)
    });
    let advanced_panel = curves.map(|(attack_curve, release_curve)| {
        let option = |label: &'static str, menu: Div| {
            div()
                .flex()
                .flex_col()
                .items_center()
                .child(theme::text(label))
                .child(menu)
        };
        let mode = control(MODE, Menu);
        let env = control(ENVELOPE, Menu);
        let mut card = |slug, id, curve| {
            ballistics_curve_card(
                active_theme,
                device,
                slug,
                curve,
                id == RELEASE_CURVE,
                control(id, Menu),
            )
        };
        column(ADVANCED_WIDTH)
            .px(px(5.0))
            .relative()
            .child(
                hex_widgets::device_divider(style)
                    .absolute()
                    .top_0()
                    .left_0(),
            )
            .gap(px(3.0))
            .child(
                row()
                    .justify_around()
                    .child(option("mode", mode))
                    .child(option("env", env)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .gap(px(5.0))
                    .child(card("attack", ATTACK_CURVE, attack_curve))
                    .child(card("release", RELEASE_CURVE, release_curve)),
            )
            .child(
                row()
                    .child(theme::text("lookahead"))
                    .child(control(LOOKAHEAD, Menu)),
            )
            .child(
                row()
                    .justify_around()
                    .when(has_hold, |row| {
                        row.child(control(HOLD, MicroDial))
                            .child(control(RANGE, MicroDial))
                    })
                    .child(control(OUTPUT, MicroDial)),
            )
    });
    crate::device_composition::body(active_theme)
        .flex()
        .flex_row()
        .gap_0()
        .p(px(3.0))
        .text_size(px(8.0))
        .line_height(px(10.0))
        .children(key_panel)
        .child(left)
        .child(main)
        .child(right)
        .children(advanced_panel)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

fn ballistics_curve_card(
    active_theme: theme::ActiveTheme,
    device: DeviceId,
    phase: &'static str,
    curve: CompressorBallisticsCurve,
    is_release: bool,
    selector: Div,
) -> Stateful<Div> {
    let style = theme::device_style(active_theme, theme::DeviceStyleRole::Display);
    let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
    let accent = theme::meter_colors(active_theme).signal;
    let preview = native_compressor_ballistics_curve_preview(curve, is_release);
    let tooltip_title = if is_release {
        "release curve"
    } else {
        "attack curve"
    };
    let tooltip_desc = curve.tooltip();
    let plot_id = format!("compressor-{phase}-curve-preview-{}", device.value());
    let illus_id = format!("compressor-{phase}-curve-illustrative-{}", device.value());
    div()
        .id((phase, device.value()))
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .gap(px(2.0))
        .text_size(px(8.0))
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control(tooltip_title),
                description: tooltip_desc.into(),
            })
            .into()
        })
        .child(
            div()
                .h(px(10.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_color(rgb(muted))
                        .child(theme::text(tooltip_title)),
                )
                .when(preview.illustrative, |header| {
                    header.child(
                        div()
                            .debug_selector(move || illus_id.clone())
                            .text_size(px(7.0))
                            .text_color(rgb(style.accent))
                            .child(theme::text("illus.")),
                    )
                }),
        )
        .child(
            hex_widgets::device_compact_section(style, hex_widgets::DeviceSectionSurface::Display)
                .debug_selector(move || plot_id.clone())
                .w_full()
                .flex_1()
                .min_h(px(28.0))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let pad_x = px(3.0);
                            let pad_y = px(3.0);
                            let w = (bounds.size.width - pad_x * 2.0).max(px(1.0));
                            let h = (bounds.size.height - pad_y * 2.0).max(px(1.0));
                            let map = |pt: [f32; 2]| {
                                point(
                                    bounds.origin.x + pad_x + w * pt[0].clamp(0.0, 1.0),
                                    bounds.origin.y + pad_y + h * (1.0 - pt[1].clamp(0.0, 1.0)),
                                )
                            };
                            // Shared grid for comparing attack and release shapes.
                            let mut grid = PathBuilder::stroke(px(0.5));
                            for y in [0.25_f32, 0.5, 0.75] {
                                grid.move_to(map([0.0, y]));
                                grid.line_to(map([1.0, y]));
                                grid.move_to(map([y, 0.0]));
                                grid.line_to(map([y, 1.0]));
                            }
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, rgb(style.rail));
                            }
                            if let Some(secondary) = preview.secondary {
                                let mut sec = PathBuilder::stroke(px(1.0));
                                for (idx, pt) in secondary.iter().enumerate() {
                                    let p = map(*pt);
                                    if idx == 0 {
                                        sec.move_to(p);
                                    } else {
                                        sec.line_to(p);
                                    }
                                }
                                if let Ok(path) = sec.build() {
                                    window.paint_path(path, rgb(muted));
                                }
                            }
                            let mut stroke = PathBuilder::stroke(px(1.5));
                            for (idx, pt) in preview.points.iter().enumerate() {
                                let p = map(*pt);
                                if idx == 0 {
                                    stroke.move_to(p);
                                } else {
                                    stroke.line_to(p);
                                }
                            }
                            if let Ok(path) = stroke.build() {
                                window.paint_path(path, rgb(accent));
                            }
                        },
                    )
                    .size_full(),
                ),
        )
        .child(
            div()
                .h(px(16.0))
                .flex_shrink_0()
                .w_full()
                .child(selector.w_full()),
        )
}

fn handle_display_event(
    view: &mut EditorView,
    device: DeviceId,
    display_id: gpui::EntityId,
    event: display::CompressorDisplayEvent,
    cx: &mut Context<EditorView>,
) {
    let parameter = match event.target {
        display::HandleTarget::Threshold => THRESHOLD,
        display::HandleTarget::Output => OUTPUT,
    };
    let key = ParameterKey { device, parameter };
    let target = GestureTarget::DeviceParameter { device, parameter };
    if event.phase == display::HandlePhase::Reset {
        if !finalize_controls_except_graph(view, cx, display_id) {
            return;
        }
        let Some(canonical) =
            crate::editor::device_panel::drum_panel::voice::editor_device(view, device)
                .and_then(|dev| hex_engine::native_device_parameter(dev.state(), parameter).ok())
        else {
            return;
        };
        let current = effective_parameter_value(view, key, canonical);
        let default = ParameterValue::Float(event.target.default_db());
        if current == default {
            return;
        }
        if view.device_panel.gesture.snapshot().is_some()
            || view.device_panel.gesture.has_pending_terminal()
        {
            match view.manual_device_parameter_request(device, parameter, default) {
                Ok(request) => {
                    if view.enqueue_device_barrier(request) {
                        view.device_panel.pending_values.insert(key, default);
                    } else {
                        view.device_panel.message = Some("device edit queue is full".into());
                    }
                }
                Err(error) => view.device_panel.message = Some(error.to_owned()),
            }
            cx.notify();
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
    if event.phase == display::HandlePhase::Begin {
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
    if event.phase == display::HandlePhase::Cancel {
        view.device_panel.pending_values.remove(&key);
        let _ = view.cancel_device_gesture();
        cx.notify();
        return;
    }
    if !event.value_db.is_finite() {
        return;
    }
    let value = ParameterValue::Float(event.value_db);
    view.device_panel.pending_values.insert(key, value);
    let result = match event.phase {
        display::HandlePhase::Change => view.change_device_gesture(value),
        display::HandlePhase::Commit => view.finish_device_gesture(value),
        _ => return,
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.to_owned());
    }
    cx.notify();
}
