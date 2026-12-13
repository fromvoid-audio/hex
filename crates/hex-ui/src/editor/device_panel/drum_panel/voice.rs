//! Selected pad voice controls use the same validated state as the rack grid.
use super::*;
use hex_lattice_contract::{
    NativeDeviceState, ParameterKind, ParameterNormalization, ParameterStepping, ParameterValue,
};
use rack::PadEdit;

pub(in crate::editor::device_panel) struct CachedVoice {
    state: NativeDeviceState,
    target: Target,
    controls:
        HashMap<(u8, hex_lattice_contract::ParameterId), (Entity<NumericControl>, Subscription)>,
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

fn parameter(slot: u8, key: hex_lattice_contract::ParameterId, value: ParameterValue) -> PadEdit {
    if slot == 0 {
        PadEdit::Parameter(key, value)
    } else {
        PadEdit::Effect(slot, rack::EffectEdit::Parameter(key, value))
    }
}

fn parameter_row(
    slot: u8,
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    p: NativeDeviceParameterView,
) -> Div {
    let key = p.descriptor.id;
    let prefix = if slot == 0 {
        String::new()
    } else {
        format!("fx-{slot}-")
    };
    if p.enabled
        && let ParameterValue::Float(value) = p.value
        && let Some(cache) = view
            .device_panel
            .drum_voice
            .as_mut()
            .filter(|c| c.target == target)
        && let Some(widget) = cache.slider(cx, slot, p, value)
    {
        return div()
            .w_full()
            .h(px(26.))
            .flex()
            .items_center()
            .justify_between()
            .child(action(
                cx,
                target,
                format!("{prefix}param-{}-down", key.value()),
                "−",
                move |fine| step(&p, -1, fine).map(|v| parameter(slot, key, v)),
            ))
            .child(div().w(px(136.)).h(px(26.)).child(widget))
            .child(action(
                cx,
                target,
                format!("{prefix}param-{}-up", key.value()),
                "+",
                move |fine| step(&p, 1, fine).map(|v| parameter(slot, key, v)),
            ));
    }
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
                .child(theme::text(p.descriptor.label)),
        );
    if !p.enabled {
        return row.opacity(0.5).child(theme::text(display(&p)));
    }
    let is_toggle = matches!(p.value, ParameterValue::Bool(_));
    if !is_toggle {
        row = row.child(action(
            cx,
            target,
            format!("{prefix}param-{}-down", key.value()),
            "−",
            move |fine| step(&p, -1, fine).map(|v| parameter(slot, key, v)),
        ));
    }
    row = row.child(
        action(
            cx,
            target,
            format!("{prefix}param-{}-value", key.value()),
            &display(&p),
            move |_| {
                let v = if is_toggle {
                    step(&p, 1, false)?
                } else {
                    p.descriptor.default
                };
                Some(parameter(slot, key, v))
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
            format!("{prefix}param-{}-up", key.value()),
            "+",
            move |fine| step(&p, 1, fine).map(|v| parameter(slot, key, v)),
        ));
    }
    row
}

pub(super) type Voice = Result<std::rc::Rc<rack::PadEditor>, rack::DrumRackDropError>;
pub(super) fn current(
    view: &mut EditorView,
    target: Target,
    state: &NativeDeviceState,
    occupied: bool,
) -> Option<Voice> {
    if !occupied {
        view.device_panel.drum_voice = None;
        return None;
    }
    let cache = &mut view.device_panel.drum_voice;
    if cache
        .as_ref()
        .is_none_or(|c| c.target != target || c.state != *state)
    {
        *cache = Some(CachedVoice {
            state: state.clone(),
            target,
            controls: HashMap::new(),
            result: rack::pad_editor(state, target.pad).map(std::rc::Rc::new),
        });
    }
    cache.as_ref().map(|c| c.result.clone())
}

pub(super) fn mix(cx: &mut Context<EditorView>, target: Target, v: &rack::PadEditor) -> Div {
    let (gain, choke, aux) = (v.gain, v.choke, v.auxiliary);
    let level = move |direction: f32, fine: bool| {
        let next = if gain == 0. && direction > 0. {
            0.001
        } else {
            gain * 10f32.powf(direction * if fine { 0.005 } else { 0.05 })
        };
        PadEdit::Gain(if next < 0.00099 { 0. } else { next.min(4.) })
    };
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.))
        .child(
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
                })),
        )
        .child(
            div()
                .flex()
                .gap(px(3.))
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
        )
}

pub(super) fn device(
    slot: u8,
    cx: &mut Context<EditorView>,
    target: Target,
    device: &NativeDeviceView,
) -> Div {
    let col = div().size_full().flex().flex_col().p(px(5.)).gap(px(3.));
    if device.parameters.is_empty() {
        return col
            .items_center()
            .justify_center()
            .child(theme::text(device.name.clone()));
    }
    let parameters = device.parameters.clone();
    let list = gpui::uniform_list(
        ElementId::Name(
            format!(
                "drum-voice-{slot}-{}-{}-{}",
                target.device.value(),
                target.pad,
                device.name
            )
            .into(),
        ),
        parameters.len().div_ceil(2),
        cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
            range
                .map(|index| {
                    let mut row = div().flex().gap(px(12.)).h(px(26.));
                    for p in parameters.iter().skip(index * 2).take(2) {
                        row = row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(parameter_row(slot, view, cx, target, *p)),
                        );
                    }
                    row
                })
                .collect()
        }),
    )
    .w_full()
    .flex_1()
    .min_h_0();
    col.child(list)
}

impl CachedVoice {
    fn slider(
        &mut self,
        cx: &mut Context<EditorView>,
        slot: u8,
        p: NativeDeviceParameterView,
        value: f32,
    ) -> Option<Entity<NumericControl>> {
        let target = self.target;
        let key = p.descriptor.id;
        if let std::collections::hash_map::Entry::Vacant(entry) = self.controls.entry((slot, key)) {
            let config = NumericControlConfig::new(
                format!(
                    "drum-{}-{}-{slot}-parameter-{}",
                    target.device.value(),
                    target.pad,
                    key.value()
                ),
                theme::text(p.descriptor.label),
                NumericControlPresentation::HorizontalSlider,
                bindings::numeric_spec(p.descriptor, ControlPresentation::Standard)?,
                f64::from(value),
                theme::device_style(&*cx, theme::DeviceStyleRole::Control),
            )
            .ok()?
            .with_device_gestures();
            let entity = cx.new(|cx| NumericControl::from_config(cx, config));
            let sub = cx.subscribe(&entity, move |view, _, e: &NumericControlEvent, cx| {
                if matches!(e.phase, NumericEventPhase::Commit)
                    && view
                        .device_panel
                        .drum_voice
                        .as_ref()
                        .is_some_and(|c| c.target == target)
                    && !view.edit_pending()
                {
                    target.apply(
                        view,
                        Ok(Edit::Voice(parameter(
                            slot,
                            key,
                            ParameterValue::Float(e.value as f32),
                        ))),
                        cx,
                    );
                }
            });
            entry.insert((entity, sub));
        }
        let entity = self.controls.get(&(slot, key))?.0.clone();
        entity.update(cx, |control, cx| {
            let _ = control.set_external_value(f64::from(value), cx);
        });
        Some(entity)
    }
}
