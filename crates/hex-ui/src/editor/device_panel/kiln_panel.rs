//! Compare the stage transfer curves with the shared input and output history.
mod monitor;

use super::modulators::live_shape;
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView, ParameterKey,
    effective_parameter_value, parameter_control_with_presentation,
};
use crate::{
    device_composition::{dense_rail, rail_column},
    theme,
};
use gpui::{Context, Div, ElementId, MouseButton, Stateful, div, prelude::*, px, rgb};
use hex_devices::device_view::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::{DeviceAutomationTarget, DeviceId, ModulationDestination};

const STAGES: f32 = 414.;
const ROUTING: f32 = 248.;
const MASTER: f32 = 70.;
const GAP: f32 = 4.;
pub(super) const FRAME_WIDTH: f32 = ROUTING
    + STAGES
    + MASTER
    + 2. * GAP
    + 2. * (hex_widgets::DEVICE_BODY_INSET + hex_widgets::DEVICE_FRAME_BORDER_WIDTH);

/// Choosing a group never changes which stage is audible.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Drive,
    Filter,
    Motion,
    Balance,
}

impl Page {
    const ALL: [Self; 4] = [Self::Drive, Self::Filter, Self::Motion, Self::Balance];

    fn label(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::Filter => "filter",
            Self::Motion => "motion",
            Self::Balance => "balance",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Self::Drive => "drive bends the curve. bias changes its symmetry. clean skips both.",
            Self::Filter => {
                "pre filters the signal before shaping. other filters follow the shaper."
            }
            Self::Motion => "the dry key raises or lowers drive. release also affects compression.",
            Self::Balance => "mix blends each stage with its input. level trims the result.",
        }
    }

    fn offsets(self) -> &'static [u32] {
        match self {
            Self::Drive => &[3, 4],
            Self::Filter => &[1, 6, 7],
            Self::Motion => &[2, 5],
            Self::Balance => &[8, 9],
        }
    }
}

pub(super) struct Panel {
    page: Page,
    focus: gpui::FocusHandle,
    monitor: Option<super::bindings::CapturedBinding>,
    buttons: [Option<monitor::Button>; 4],
}

fn select(
    view: &mut EditorView,
    device: DeviceId,
    page: Page,
    window: &mut gpui::Window,
    cx: &mut Context<EditorView>,
) {
    if super::finalize_controls(view, cx)
        && let Some(panel) = view.device_panel.kiln_panels.get_mut(&device)
    {
        panel.page = page;
        panel.focus.focus(window);
        cx.notify();
    }
}

/// Keep an assignment visible even when the modulator happens to be at zero.
/// Inspect peer routes once for the whole editor, never once per hidden field.
fn marked_parameters(view: &EditorView, device: DeviceId, model: &NativeDeviceView) -> [bool; 43] {
    let mut marked = [false; 43];
    let mut mark = |id: ParameterId| {
        if let Some(flag) = marked.get_mut(id.value() as usize) {
            *flag = true;
        }
    };
    for row in &model.parameters {
        if row.value != row.descriptor.default {
            mark(row.descriptor.id);
        }
    }
    if let Some(state) = &view.state {
        if let Some(owner) = state.project.device(device) {
            for lane in owner.automation() {
                if let DeviceAutomationTarget::Parameter(id) = lane.target
                    && lane.point_count() != 0
                {
                    mark(id);
                }
            }
        }
        for owner in state.project.devices() {
            for route in owner.modulation().routes() {
                let target = match route.destination {
                    ModulationDestination::Device { target, .. } if owner.id() == device => target,
                    ModulationDestination::PeerDevice {
                        device: peer,
                        target,
                        ..
                    } if peer == device => target,
                    _ => continue,
                };
                if let DeviceAutomationTarget::Parameter(id) = target {
                    mark(id);
                }
            }
        }
    }
    marked
}

/// Stage identity stays with the processor when its job changes. Keep the
/// editable hue where readable, moving it toward text on low-contrast themes.
pub(super) fn stage_inks(active: theme::ActiveTheme) -> [u32; 3] {
    use hex_project::ElementColor::{Cyan, Orange, Violet};
    let rail = active.color(theme::PaletteRole::Background);
    let plot = active.color(theme::PaletteRole::Raised);
    let text = theme::readable_text(rail, active.color(theme::PaletteRole::Text));
    [Orange, Cyan, Violet].map(|role| {
        let accent = rgb(theme::element_colors(active, role).accent);
        [0., 0.25, 0.5, 0.75]
            .into_iter()
            .map(|a| u32::from(accent.blend(gpui::Rgba { a, ..rgb(text) })) >> 8)
            .find(|ink| {
                theme::contrast_ratio(rail, *ink) >= 4.5 && theme::contrast_ratio(plot, *ink) >= 3.
            })
            .unwrap_or(text)
    })
}

fn routing_display(
    routing: Option<ParameterValue>,
    return_off: bool,
    [a, b, c]: [u32; 3],
    text: u32,
) -> ([&'static str; 3], Div, &'static str) {
    let path = |parts: &[(&str, u32)]| {
        div()
            .flex()
            .gap(px(5.))
            .items_center()
            .text_size(px(9.))
            .line_height(px(10.))
            .h(px(10.))
            .children(
                parts
                    .iter()
                    .map(|(label, ink)| div().text_color(rgb(*ink)).child(theme::text(label))),
            )
    };
    match routing {
        Some(ParameterValue::Choice(0)) => (
            ["a · low", "b · mid", "c · high"],
            path(&[
                ("a low", a),
                ("+", text),
                ("b mid", b),
                ("+", text),
                ("c high", c),
            ]),
            "split the signal at the two frequencies, shape each band and add them together.",
        ),
        Some(ParameterValue::Choice(1)) => (
            ["a · first", "b · next", "c · last"],
            path(&[
                ("in →", text),
                ("a", a),
                ("→", text),
                ("b", b),
                ("→", text),
                ("c", c),
                ("→ out", text),
            ]),
            "each stage drives the next. changing a also changes what b and c receive.",
        ),
        Some(ParameterValue::Choice(2)) => (
            ["a · path", "b · path", "c · path"],
            path(&[
                ("a", a),
                ("+", text),
                ("b", b),
                ("+", text),
                ("c", c),
                ("→ average", text),
            ]),
            "all three stages receive the same input. the output is their average.",
        ),
        Some(ParameterValue::Choice(3)) => (
            ["a · mid", "b · side", "c · sum"],
            path(&[
                ("a mid", a),
                ("+", text),
                ("b side", b),
                ("→", text),
                ("c", c),
                ("→ out", text),
            ]),
            "a shapes the centre. b shapes the stereo difference. c shapes the reconstructed stereo signal.",
        ),
        Some(ParameterValue::Choice(4)) => (
            [
                "a · input",
                "b · output",
                if return_off {
                    "c · return off"
                } else {
                    "c · return"
                },
            ],
            path(&[
                ("a", a),
                ("→", text),
                ("b", b),
                ("→ out  · ", text),
                ("b", b),
                ("→", text),
                ("c", c),
                ("→", text),
                ("b", b),
            ]),
            "b feeds the output. raise feedback to send b through c and back into b.",
        ),
        Some(ParameterValue::Choice(5)) => (
            ["a · single", "b · idle", "c · idle"],
            path(&[("in →", text), ("a", a), ("→ out", text)]),
            "only a processes audio. switch back to another route to use b and c with their saved settings.",
        ),
        _ => (
            ["stage a", "stage b", "stage c"],
            path(&[("unknown", text)]),
            "choose a signal path.",
        ),
    }
}

fn tabs(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    marked: &[bool; 43],
    inks: [u32; 3],
) -> (Page, Div) {
    let panel = view
        .device_panel
        .kiln_panels
        .entry(device)
        .or_insert_with(|| Panel {
            page: Page::Drive,
            monitor: None,
            buttons: std::array::from_fn(|_| None),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
        });
    let page = panel.page;
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let mut row = div().flex().w_full().h(px(18.)).gap(px(4.));
    for (index, target) in Page::ALL.into_iter().enumerate() {
        let name = target.label();
        let mut tab = hex_widgets::panel_tab(theme::text(name), page == target, style)
            .id((name, device.value()))
            .debug_selector(move || format!("kiln-{name}-{}", device.value()))
            .flex_1()
            .h_full()
            .text_size(px(9.))
            .justify_center()
            .cursor_pointer()
            .hover(|tab| tab.underline())
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control(name),
                    description: target.help().into(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    select(view, device, target, window, cx);
                }),
            )
            .when(page == target, |tab| {
                tab.track_focus(&panel.focus).on_key_down(cx.listener(
                    move |view, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers != gpui::Modifiers::default() {
                            return;
                        }
                        let count = Page::ALL.len();
                        let next = match event.keystroke.key.as_str() {
                            "left" => (index + count - 1) % count,
                            "right" => (index + 1) % count,
                            _ => return,
                        };
                        cx.stop_propagation();
                        select(view, device, Page::ALL[next], window, cx);
                    },
                ))
            });
        for ((start, letter), ink) in [(13, "a"), (23, "b"), (33, "c")].into_iter().zip(inks) {
            if target
                .offsets()
                .iter()
                .any(|offset| marked[(start + offset) as usize])
            {
                tab = tab.child(
                    div()
                        .debug_selector(move || {
                            format!("kiln-{name}-{}-changed-{letter}", device.value())
                        })
                        .text_color(rgb(ink))
                        .child(theme::text(letter)),
                );
            }
        }
        row = row.child(tab);
    }
    (page, row)
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    use super::numeric_display::NumericDisplayCodec::{Hertz, Percent};
    use ControlPresentation::{
        BipolarSlider, CompactButton, CompactDial, CompactSelector, FilledSlider,
    };

    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Display);
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let marked = marked_parameters(view, device, device_view);
    let mut value = |id: u32| {
        let parameter = ParameterId::from_static(id);
        device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)
            .map(|p| effective_parameter_value(view, ParameterKey { device, parameter }, p.value))
    };
    let routing = value(1);
    let listen = value(2);
    let bands = routing == Some(ParameterValue::Choice(0));
    let single = routing == Some(ParameterValue::Choice(5));
    // An assigned feedback control can move the return even at a zero base.
    let feedback_off = !marked[7] && value(7) == Some(ParameterValue::Float(0.));
    let return_off = routing == Some(ParameterValue::Choice(4)) && feedback_off;
    let split_key = [15, 25, 35]
        .into_iter()
        .take(if single { 1 } else { 3 })
        .any(|id| matches!(value(id), Some(ParameterValue::Choice(1..=3))));
    let filter_off = [14, 24, 34].map(|id| value(id) == Some(ParameterValue::Choice(0)));
    let clean = [13, 23, 33].map(|id| value(id) == Some(ParameterValue::Choice(0)));
    let mutes = [43, 44, 45].map(&mut value);
    let soloing = matches!(listen, Some(ParameterValue::Choice(1..=3)));
    let inks = stage_inks(active);
    let [a, b, c] = inks;
    let curves = [(13, a), (23, b), (33, c)].map(|(n, ink)| {
        if single && n != 13 {
            return None;
        }
        let (
            ParameterValue::Choice(kind),
            ParameterValue::Float(master),
            ParameterValue::Float(drive),
            ParameterValue::Float(bias),
        ) = (value(n)?, value(3)?, value(n + 3)?, value(n + 4)?)
        else {
            return None;
        };
        let points = hex_devices::kiln::transfer_curve(kind, master + drive, bias)?;
        let mut curve_style = style;
        curve_style.accent = ink;
        hex_widgets::curve_plot(points, curve_style, hex_widgets::CurvePlotGrid::Centered)
    });
    let lives = [13, 23, 33].map(|n| {
        if single && n != 13 {
            return None;
        }
        live_shape::overlay(
            view,
            cx,
            live_shape::Subject::effect(device, &device_view.parameters),
            move |state| {
                let value = |id| {
                    live_shape::float(
                        state,
                        NativeDeviceClass::Effect,
                        ParameterId::from_static(id),
                    )
                };
                let drive = value(3)? + value(n + 3)?;
                hex_devices::kiln::transfer_curve(value(n)? as u32, drive, value(n + 4)?)
                    .map(live_shape::Shape::curve)
            },
        )
    });
    let (titles, path, help) = routing_display(routing, return_off, inks, style.text);
    let scope = super::device_meter::scope_view(view, device, cx);
    let (page, edit_tabs) = tabs(view, cx, device, &marked, inks);
    let [a, b, c, delta] = monitor::buttons(view, cx, device, device_view, listen, single);
    let caption = |label: &'static str| {
        div()
            .text_size(px(9.))
            .line_height(px(10.))
            .h(px(10.))
            .text_color(rgb(style.muted))
            .child(theme::text(label))
    };
    let column = || {
        rail_column()
            .h_full()
            .items_center()
            .gap_0()
            .justify_between()
    };
    let row = || div().flex().w_full().items_center().justify_around();
    let mut field = |id: u32, label: Option<&'static str>, presentation, codec| {
        let Some(parameter) = device_view
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == id)
        else {
            return div().child(theme::text("unsupported"));
        };
        let widget = parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            ControlText { label, codec },
        );
        match label {
            Some(label) if !matches!(presentation, CompactDial | CompactButton) => div()
                .flex()
                .flex_col()
                .items_center()
                .w(px(64.))
                .child(caption(label))
                .child(widget),
            _ => widget,
        }
    };
    let routing_panel = column()
        .child(
            row()
                .id(("kiln-route", device.value()))
                .w(px(236.))
                .justify_between()
                .child(caption("routing").text_color(rgb(style.text)))
                .child(path)
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::control("routing"),
                        description: help.into(),
                    })
                    .into()
                }),
        )
        .child(field(1, None, ControlPresentation::WideSegments { columns: 3 }, None))
        .child(
            row()
                .child(field(
                    4,
                    Some(if bands { "low split" } else { "key low" }),
                    FilledSlider,
                    Some(Hertz),
                ).when(!bands && !split_key, |c| c.opacity(0.65)))
                .child(field(
                    5,
                    Some(if bands { "high split" } else { "key high" }),
                    FilledSlider,
                    Some(Hertz),
                ).when(!bands && !split_key, |c| c.opacity(0.65)))
                .child(
                    rail_column().gap(px(2.)).items_center().w(px(64.))
                        .id(("kiln-delta", device.value()))
                        .child(caption("compare"))
                        .child(delta)
                        .tooltip(|_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::control("delta"),
                                description: "hear the processed signal minus the original. press again to return.".into(),
                            }).into()
                        }),
                ),
        )
        .child(
            row()
                .child(field(7, Some("feedback"), BipolarSlider, None))
                .child(
                    field(8, Some("tune"), FilledSlider, Some(Hertz))
                        .when(feedback_off, |c| c.opacity(0.65)),
                )
                .child(
                    field(9, Some("damping"), FilledSlider, Some(Hertz))
                        .when(feedback_off, |c| c.opacity(0.65)),
                ),
        )
        .children(scope);
    let master = column()
        .child(field(3, Some("main drive"), CompactDial, None))
        .child(
            rail_column()
                .gap(px(2.))
                .items_center()
                .child(field(10, Some("compress"), FilledSlider, Some(Percent)))
                .child(field(6, Some("release"), FilledSlider, None)),
        )
        .child(
            rail_column()
                .gap(px(2.))
                .items_center()
                .child(field(11, Some("dry/wet"), FilledSlider, Some(Percent)))
                .child(field(12, Some("output"), BipolarSlider, None)),
        );
    // Single gives A the whole editing area. A carried solo on an idle
    // stage would be silent, so keep its release button next to A's solo.
    let mut solos = [a, b, c].map(Some);
    let mut carried = match (single, listen) {
        (true, Some(ParameterValue::Choice(2))) => Some(("b · idle", inks[1], solos[1].take())),
        (true, Some(ParameterValue::Choice(3))) => Some(("c · idle", inks[2], solos[2].take())),
        _ => None,
    };
    let mut plots = if single {
        column().w(px(236.))
    } else {
        row().h(px(112.))
    };
    let mut edits = if single {
        column().w(px(148.))
    } else {
        row().h(px(56.))
    };
    let plot_width = if single { 236. } else { 128. };
    for (i, (((title, curve), live), solo_button)) in titles
        .into_iter()
        .zip(curves)
        .zip(lives)
        .zip(solos)
        .take(if single { 1 } else { 3 })
        .enumerate()
    {
        let n = 13 + i as u32 * 10;
        let solo = listen == Some(ParameterValue::Choice(i as u32 + 1));
        let muted = bands && mutes[i] == Some(ParameterValue::Bool(true));
        let unheard = if soloing {
            !solo
        } else {
            muted || (return_off && i == 2)
        };
        let graph = div()
            .id(ElementId::Name(format!("kiln-curve-{}-{i}", device.value()).into()))
            .w(px(plot_width))
            .h(px(if single { 154. } else { 80. }))
            .relative()
            .debug_selector(move || format!("kiln-curve-{}-{i}", device.value()))
            .tooltip(|_, cx| {
                cx.new(|_| super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("shaper"),
                    description: "input across · output up · −1 to +1. dashed is dry. drive and bias set the curve.".into(),
                }).into()
            })
            .children(curve.map(|plot| plot.child(dry_reference(style.muted))))
            .children(live);
        let heading =
            row()
                .w(px(plot_width))
                .justify_between()
                .child(
                    caption(title)
                        .debug_selector(move || format!("kiln-stage-{}-{title}", device.value()))
                        .text_color(rgb(inks[i]))
                        .when(solo, |title| title.underline()),
                )
                .when_some(carried.take(), |heading, (label, ink, release)| {
                    heading.child(row().w_auto().gap(px(4.)).child(caption(label).text_color(rgb(ink))).children(release))
                })
                .child(div().flex().gap(px(3.)).children(solo_button).when(
                    bands && mutes[i].is_some(),
                    |buttons| {
                        buttons.child(
                            field(43 + i as u32, Some("mute"), CompactButton, None)
                                .id(ElementId::Name(format!("kiln-mute-help-{}-{i}", device.value()).into()))
                                .tooltip(|_, cx| {
                                    cx.new(|_| super::super::transport::MiniTooltip {
                                        kind: crate::tooltips::Kind::control("mute"),
                                        description: "remove this band from the wet mix. solo still lets you hear it.".into(),
                                    }).into()
                                })
                        )
                    },
                ));
        plots = plots.child(
            column()
                .w(px(if single { 236. } else { 132. }))
                .child(heading)
                .child(graph.when(unheard, |plot| plot.opacity(0.5)))
                .child(
                    row()
                        .child(caption("shape"))
                        .child(field(n, None, CompactSelector, None)),
                ),
        );
        for group_page in Page::ALL
            .into_iter()
            .filter(|target| single || *target == page)
        {
            let group = match group_page {
                Page::Drive => row()
                    .child(field(n + 3, Some("drive"), CompactDial, None))
                    .child(field(n + 4, Some("bias"), BipolarSlider, None)),
                Page::Filter => row()
                    .child(
                        field(n + 6, Some("cutoff"), CompactDial, Some(Hertz))
                            .when(filter_off[i], |c| c.opacity(0.65)),
                    )
                    .child(
                        column()
                            .w(px(64.))
                            .child(field(n + 1, Some("filter"), CompactSelector, None))
                            .child(
                                field(n + 7, Some("resonance"), FilledSlider, Some(Percent))
                                    .when(filter_off[i], |c| c.opacity(0.65)),
                            ),
                    ),
                Page::Motion => row()
                    .child(field(n + 2, Some("key"), CompactSelector, None))
                    .child(field(n + 5, Some("to drive"), BipolarSlider, None)),
                Page::Balance => row()
                    .child(field(n + 8, Some("mix"), FilledSlider, Some(Percent)))
                    .child(field(n + 9, Some("level"), BipolarSlider, None)),
            };
            let bypassed = clean[i] && matches!(group_page, Page::Drive | Page::Motion);
            let height = match group_page {
                Page::Balance | Page::Motion if single => 28.,
                _ => 56.,
            };
            edits = edits.child(
                group
                    .w(px(if single { 148. } else { 132. }))
                    .h(px(height))
                    .when(bypassed, |group| group.opacity(0.55)),
            );
        }
    }
    let stages = if single {
        row().h_full().child(plots).child(edits)
    } else {
        column().child(plots).child(edit_tabs).child(edits)
    };
    crate::device_composition::body(active)
        .gap(px(GAP))
        .py(px(2.))
        .child(
            dense_rail(active, routing_panel)
                .w(px(ROUTING))
                .flex_shrink_0(),
        )
        .child(dense_rail(active, stages).w(px(STAGES)).flex_shrink_0())
        .child(dense_rail(active, master).w(px(MASTER)).flex_shrink_0())
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

/// Unity gain on the same ±1 axes as the stage transfer plot.
fn dry_reference(color: u32) -> Div {
    div().absolute().inset(px(1.)).opacity(0.45).child(
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let at = |t: f32| {
                    gpui::point(
                        bounds.left() + bounds.size.width * t,
                        bounds.bottom() - bounds.size.height * t,
                    )
                };
                let mut path = gpui::PathBuilder::stroke(px(0.8));
                for i in 0..16 {
                    path.move_to(at(i as f32 / 16.));
                    path.line_to(at((i as f32 + 0.5) / 16.));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .size_full(),
    )
}
