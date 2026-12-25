//! Two sound strips keep shared hex mapping targets mounted. Only per-voice
//! routing uses the internal matrix. Page and destination selection are local.
use super::*;
use crate::{device_composition, theme::PaletteRole};
use hex_devices::dyadra::{
    MACROS,
    matrix::{Matrix, SOURCES, TARGETS},
};
use hex_lattice_contract::ParameterId;
mod layout;
use layout::{OUTPUT, PAGES, Page, STRIPS, detail};
mod envelope;
mod routing;

#[derive(Clone, Copy, Default)]
pub(super) struct Selection {
    page: Page,
    b: bool,
    target: usize,
}
#[cfg(all(test, feature = "ui-test-support"))]
impl Selection {
    pub(super) fn envelopes() -> Self {
        Self {
            page: Page::Envelopes,
            ..Self::default()
        }
    }
}
fn selected(view: &EditorView, id: DeviceId) -> Selection {
    view.device_panel
        .dyadra
        .filter(|v| v.0 == id)
        .map(|v| v.1)
        .unwrap_or_default()
}
pub(super) fn width(view: &EditorView, id: DeviceId) -> f32 {
    match selected(view, id).page {
        Page::Sound => 868.,
        Page::Matrix => 1230.,
        _ => 1312.,
    }
}
fn row() -> Div {
    div().flex().items_center().gap(px(4.)).flex_shrink_0()
}
fn column() -> Div {
    div().flex().flex_col().gap(px(3.)).flex_shrink_0()
}
fn tab(
    cx: &mut Context<EditorView>,
    id: DeviceId,
    label: &'static str,
    active: bool,
    next: Selection,
) -> Stateful<Div> {
    hex_widgets::panel_tab(theme::text(label), active, device_layout_style(&*cx))
        .id(ElementId::Name(
            format!("dyadra-{}-{label}", id.value()).into(),
        ))
        .debug_selector(move || format!("dyadra-{label}"))
        .cursor_pointer()
        .px(px(6.))
        .text_size(px(11.))
        .on_click(cx.listener(move |v, _, _, cx| {
            v.device_panel.dyadra = Some((id, next));
            cx.notify();
        }))
}
fn filter_labels(index: usize) -> (&'static str, &'static str) {
    match index {
        0 | 1 => ("q", "mode"),
        6 => ("q", "lofi"),
        8 => ("boost", "width"),
        9 => ("cut", "width"),
        10 => ("feedback", "spacing"),
        11 => ("crush", "lofi"),
        12 => ("q", "vowel"),
        13 | 14 => ("feedback", "damp"),
        15 => ("decay", "ratio"),
        16 => ("decay", "damp"),
        _ => ("q", "drive"),
    }
}
pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    model: &NativeDeviceView,
) -> Stateful<Div> {
    let theme = theme::ActiveTheme::get(cx);
    let muted = theme::color_in(theme, PaletteRole::Muted);
    let id = device.id();
    let selection = selected(view, id);
    let Selection { page, b, .. } = selection;
    let mut nav = row();
    for (p, label) in PAGES {
        nav = nav.child(tab(
            cx,
            id,
            label,
            p == page,
            Selection {
                page: p,
                ..selection
            },
        ));
    }
    let body = device_composition::body(theme)
        .id(ElementId::Name(
            format!("device-body-{}", id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", id.value()))
        .text_size(px(10.))
        .text_color(rgb(muted))
        .gap(px(8.))
        .overflow_hidden();
    if page == Page::Matrix {
        return body.child(routing::expanded(cx, device, selection, nav));
    }
    let mut panel = column().w(px(850.)).h_full().justify_between();
    let mut strips = Vec::new();
    let mut chooser = row();
    if page != Page::Sound {
        chooser = chooser
            .child(tab(
                cx,
                id,
                "layer a",
                !b,
                Selection {
                    b: false,
                    ..selection
                },
            ))
            .child(tab(
                cx,
                id,
                "layer b",
                b,
                Selection {
                    b: true,
                    ..selection
                },
            ));
    }
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: model.type_id,
    };
    let param = |n: u32| {
        model
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == n)
    };
    let choices = STRIPS.map(|strip| {
        [strip[1], strip[8]].map(|n| {
            let key = ParameterKey {
                device: id,
                parameter: ParameterId::new(n).ok()?,
            };
            match effective_parameter_value(view, key, param(n)?.value) {
                ParameterValue::Choice(i) => Some(i as usize),
                _ => None,
            }
        })
    });
    let linked = param(113).is_some_and(|p| {
        let key = ParameterKey {
            device: id,
            parameter: p.descriptor.id,
        };
        matches!(
            effective_parameter_value(view, key, p.value),
            ParameterValue::Choice(1)
        )
    });
    let b = layout::edit_b(page, b, linked);
    let mut control = |n: u32, label: &'static str, presentation| {
        param(n)
            .map(|p| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    id,
                    identity,
                    p,
                    presentation,
                    ControlText {
                        label: Some(label),
                        codec: None,
                    },
                )
            })
            .unwrap_or_else(|| div().child(theme::text("unavailable")))
    };
    use ControlPresentation::{
        CompactSelector as Menu, CompactWideSelector as Wide, InlineValue as Value,
        MicroDial as Dial,
    };
    for (i, ids) in STRIPS.into_iter().enumerate() {
        let [
            on,
            model,
            oct,
            coarse,
            fine,
            x,
            y,
            filter,
            kind,
            cutoff,
            q,
            drive,
            tone,
            pan,
            level,
        ] = ids;
        let label = if i == 0 { "a" } else { "b" };
        let tag = if i == 0 { "dyadra-a" } else { "dyadra-b" };
        let color = theme::color_in(
            theme,
            if i == 0 {
                PaletteRole::Waveform
            } else {
                PaletteRole::WarmAccent
            },
        );
        let (one, two) = MACROS
            .get(choices[i][0].unwrap_or_default())
            .copied()
            .unwrap_or(("one", "two"));
        let (first, second) = filter_labels(choices[i][1].unwrap_or_default());
        let pitch = column()
            .child(
                row()
                    .child(theme::text("oct"))
                    .child(control(oct, "octave", Value)),
            )
            .child(
                row()
                    .child(theme::text("key"))
                    .child(control(coarse, "pitch", Value)),
            )
            .child(
                row()
                    .child(theme::text(" ct"))
                    .child(control(fine, "fine", Value)),
            );
        let strip = row()
            .debug_selector(move || tag.into())
            .w_full()
            .h(px(66.))
            .justify_between()
            .relative()
            .pl(px(6.))
            .child(
                hex_widgets::device_identity_marker(color)
                    .absolute()
                    .left_0()
                    .w(px(2.))
                    .h_full(),
            )
            .child(
                column()
                    .child(
                        row()
                            .child(div().text_color(rgb(color)).child(theme::text(label)))
                            .child(control(on, "power", Menu)),
                    )
                    .child(control(model, "model", Wide)),
            )
            .child(pitch)
            .child(control(x, one, Dial))
            .child(control(y, two, Dial))
            .child(
                column()
                    .child(
                        row()
                            .child(theme::text("filter"))
                            .child(control(filter, "filter", Menu)),
                    )
                    .child(control(kind, "type", Wide)),
            )
            .child(control(cutoff, "cutoff", Dial))
            .child(control(q, first, Dial))
            .child(control(drive, second, Dial))
            .child(control(tone, "tone", Dial))
            .child(control(pan, "pan", Dial))
            .child(control(level, "level", Dial));
        strips.push(strip);
    }
    let [drive, limit, volume] = OUTPUT;
    nav = nav
        .child(div().flex_1())
        .child(theme::text("drive"))
        .child(control(drive, "drive", Value))
        .child(theme::text("limit"))
        .child(control(limit, "limit", Menu))
        .child(theme::text("out"))
        .child(control(volume, "volume", Value));
    panel = panel.child(nav).children(strips);
    let body = body.child(panel);
    match page {
        Page::Sound | Page::Matrix => body,
        Page::Voice => body.child(routing::compact(cx, device, selection, chooser)),
        _ => {
            let mut rows = div()
                .flex()
                .flex_wrap()
                .content_start()
                .gap(px(3.))
                .w(px(428.));
            for (index, &n) in detail(page, b).iter().enumerate() {
                let Some(p) = param(n) else { continue };
                let name = p.descriptor.label.as_str();
                let name = name
                    .strip_prefix("a ")
                    .or_else(|| name.strip_prefix("b "))
                    .unwrap_or(name);
                let name = match page {
                    Page::Envelopes => [
                        "atk", "dec", "sus", "rel", "a bend", "d bend", "r bend", "mode", "link",
                        "m atk", "m dec", "m sus", "m rel", "m a cv", "m d cv", "m r cv", "m mode",
                        "start", "peak", "end",
                    ][index],
                    Page::Motion => [
                        "1",
                        "rate 1",
                        "sync 1",
                        "phase 1",
                        "reset 1",
                        "shape",
                        "width",
                        "fx 1",
                        "fx 1 amt",
                        "fx 2",
                        "fx 2 amt",
                        "2",
                        "rate 2",
                        "sync 2",
                        "phase 2",
                        "reset 2",
                        "env → 1",
                        "lfo1 → 1",
                        "fx → 1",
                        "lfo2 → 1",
                    ][index],
                    _ => match name {
                        "independent glide" => "own glide",
                        "phase spread" => "phase ±",
                        "filter scale" => "flt scale",
                        "scale" if n == 132 => "mode",
                        "scale" => "osc scale",
                        "spread to pan" => "stereo",
                        "fixed note" => "fixed",
                        _ => name,
                    },
                };
                let presentation = match p.descriptor.kind {
                    ParameterKind::Choice { labels } if labels.iter().any(|l| l.len() > 8) => Wide,
                    ParameterKind::Choice { .. } => Menu,
                    _ => Value,
                };
                let width = if page == Page::Envelopes {
                    104.
                } else if presentation == Wide {
                    180.
                } else {
                    138.
                };
                let field = row()
                    .w(px(width))
                    .justify_between()
                    .h(px(17.))
                    .child(div().overflow_hidden().child(theme::text(name)))
                    .child(control(n, "", presentation).flex_shrink_0());
                rows = rows.child(field);
            }
            let mut detail_panel = column().child(chooser);
            if page == Page::Envelopes {
                detail_panel = detail_panel.child(envelope::plots(view, id, model, b, cx));
            }
            body.child(detail_panel.child(rows))
        }
    }
}
