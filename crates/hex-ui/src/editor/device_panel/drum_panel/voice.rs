//! Selected pad voice controls use the same validated state as the rack grid.
use super::*;
use hex_lattice_contract::{
    NativeDeviceState, ParameterKind, ParameterNormalization, ParameterStepping, ParameterValue,
};
use rack::PadEdit;

pub(in crate::editor::device_panel) struct CachedVoice {
    state: NativeDeviceState,
    pad: NonZeroU64,
    result: Result<std::rc::Rc<rack::PadEditor>, rack::DrumRackDropError>,
}

fn step(p: &NativeDeviceParameterView, direction: i32, fine: bool) -> Option<ParameterValue> {
    let descriptor = p.descriptor;
    match (descriptor.kind, p.value) {
        (ParameterKind::Bool, ParameterValue::Bool(b)) => Some(ParameterValue::Bool(!b)),
        (ParameterKind::Choice { labels }, ParameterValue::Choice(i)) => {
            let next = i.checked_add_signed(direction)?;
            labels
                .get(next as usize)
                .map(|_| ParameterValue::Choice(next))
        }
        (ParameterKind::Float { min, max, .. }, ParameterValue::Float(v)) => {
            if let Some(ParameterStepping::Increment(step)) = p.semantics.map(|s| s.stepping) {
                return Some(ParameterValue::Float(
                    (v + direction as f32 * step).clamp(min, max),
                ));
            }
            let scale = match p.semantics.map(|s| s.normalization) {
                Some(ParameterNormalization::PositiveLogarithmic) => {
                    ParameterNormalization::PositiveLogarithmic
                }
                _ => ParameterNormalization::Linear,
            };
            let pos = scale.normalize(descriptor, p.value).ok()?;
            scale
                .denormalize(
                    descriptor,
                    (pos + direction as f32 * if fine { 0.001 } else { 0.01 }).clamp(0., 1.),
                )
                .ok()
        }
        _ => None,
    }
}

fn display(p: &NativeDeviceParameterView) -> String {
    match (p.descriptor.kind, p.value) {
        (ParameterKind::Bool, ParameterValue::Bool(v)) => if v { "on" } else { "off" }.into(),
        (ParameterKind::Choice { labels }, ParameterValue::Choice(i)) => {
            labels.get(i as usize).copied().unwrap_or("—").into()
        }
        (ParameterKind::Float { unit, .. }, ParameterValue::Float(v)) => {
            if p.descriptor.presentation
                == hex_lattice_contract::ParameterPresentation::LinearAmplitudeDecibels
            {
                return db(v);
            }
            let value = format!("{v:.4}");
            format!(
                "{} {}",
                value.trim_end_matches('0').trim_end_matches('.'),
                unit.unwrap_or("")
            )
        }
        _ => "—".into(),
    }
}

fn db(gain: f32) -> String {
    if gain == 0. {
        "−∞ db".into()
    } else {
        format!("{:.1} db", 20.0 * gain.log10())
    }
}

fn action(
    cx: &mut Context<EditorView>,
    target: Target,
    key: String,
    label: &str,
    edit: impl Fn(bool) -> Option<PadEdit> + 'static,
) -> Stateful<Div> {
    let id = format!("drum-{}-{key}", target.device.value());
    hex_widgets::action_surface(theme::device_segment_style(
        theme::ActiveTheme::get(cx),
        false,
    ))
    .id(ElementId::Name(id.clone().into()))
    .debug_selector(move || id.clone())
    .flex()
    .justify_center()
    .items_center()
    .h(px(22.))
    .min_w(px(20.))
    .px(px(3.))
    .flex_shrink_0()
    .child(theme::text(label))
    .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
        cx.stop_propagation();
        if let Some(change) = edit(event.modifiers().shift) {
            target.apply(view, Ok(Edit::Voice(change)), cx);
        }
    }))
}

fn parameter_row(
    cx: &mut Context<EditorView>,
    target: Target,
    p: NativeDeviceParameterView,
) -> Div {
    let key = p.descriptor.id;
    let mut row = div()
        .flex()
        .gap(px(3.))
        .items_center()
        .w_full()
        .h(px(25.))
        .flex_shrink_0()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(theme::text(p.descriptor.label.to_string())),
        );
    if !p.enabled {
        return row.opacity(0.5).child(theme::text(display(&p)));
    }
    let is_toggle = matches!(p.value, ParameterValue::Bool(_));
    if !is_toggle {
        row = row.child(action(
            cx,
            target,
            format!("param-{}-down", key.value()),
            "−",
            move |fine| step(&p, -1, fine).map(|v| PadEdit::Parameter(key, v)),
        ));
    }
    row = row.child(
        action(
            cx,
            target,
            format!("param-{}-value", key.value()),
            &display(&p),
            move |_| {
                let v = if is_toggle {
                    step(&p, 1, false)?
                } else {
                    p.descriptor.default
                };
                Some(PadEdit::Parameter(key, v))
            },
        )
        .w(px(92.))
        .overflow_hidden()
        .whitespace_nowrap(),
    );
    if !is_toggle {
        row = row.child(action(
            cx,
            target,
            format!("param-{}-up", key.value()),
            "+",
            move |fine| step(&p, 1, fine).map(|v| PadEdit::Parameter(key, v)),
        ));
    }
    row
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    state: &NativeDeviceState,
) -> Div {
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .h_full()
        .w(px(300.))
        .flex_shrink_0();
    let cache = &mut view.device_panel.drum_voice;
    if cache
        .as_ref()
        .is_none_or(|c| c.pad != target.pad || c.state != *state)
    {
        *cache = Some(CachedVoice {
            state: state.clone(),
            pad: target.pad,
            result: rack::pad_editor(state, target.pad).map(std::rc::Rc::new),
        });
    }
    let Some(cached) = cache.as_ref() else {
        return col;
    };
    let v = match &cached.result {
        Ok(v) => v,
        Err(e) => return col.child(theme::text(e.message())),
    };
    let (gain, choke, aux) = (v.gain, v.choke, v.auxiliary);
    let level = move |direction: f32, fine: bool| {
        let next = if gain == 0. && direction > 0. {
            0.001
        } else {
            gain * 10f32.powf(direction * if fine { 0.005 } else { 0.05 })
        };
        PadEdit::Gain(if next < 0.00099 { 0. } else { next.min(4.) })
    };
    col = col.child(
        div()
            .flex()
            .items_center()
            .gap(px(3.))
            .child(action(cx, target, "level-down".into(), "−", move |fine| {
                Some(level(-1., fine))
            }))
            .child(
                action(cx, target, "level-reset".into(), &db(gain), |_| {
                    Some(PadEdit::Gain(1.))
                })
                .w(px(64.)),
            )
            .child(action(cx, target, "level-up".into(), "+", move |fine| {
                Some(level(1., fine))
            }))
            .child(div().flex_1())
            .child(
                action(
                    cx,
                    target,
                    "choke".into(),
                    &if choke == 0 {
                        "choke off".into()
                    } else {
                        format!("choke {choke}")
                    },
                    move |reverse| {
                        Some(PadEdit::Choke((choke + if reverse { 16 } else { 1 }) % 17))
                    },
                )
                .w(px(80.)),
            )
            .child(
                action(
                    cx,
                    target,
                    "output".into(),
                    if aux { "aux" } else { "main" },
                    move |_| Some(PadEdit::Auxiliary(!aux)),
                )
                .w(px(44.)),
            ),
    );
    if v.instrument.parameters.is_empty() {
        return col.child(theme::text("no instrument parameters"));
    }
    let voice = std::rc::Rc::clone(v);
    let list = gpui::uniform_list(
        ElementId::Name(
            format!(
                "drum-voice-{}-{}-{}",
                target.device.value(),
                target.pad,
                voice.instrument.name
            )
            .into(),
        ),
        voice.instrument.parameters.len(),
        cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
            range
                .filter_map(|index| {
                    voice
                        .instrument
                        .parameters
                        .get(index)
                        .map(|p| parameter_row(cx, target, *p))
                })
                .collect()
        }),
    )
    .w_full()
    .flex_1()
    .min_h_0();
    col.child(list)
}
