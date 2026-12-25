//! Pad mix controls and the selected pad's detached editor models.
use super::*;
use hex_lattice_contract::{NativeDeviceState, ParameterId, ParameterValue};
use rack::PadEdit;
use std::rc::Rc;

pub(in crate::editor::device_panel) struct CachedVoice {
    state: NativeDeviceState,
    target: Target,
    devices: Vec<(u8, Rc<hex_project::Device>)>,
    result: Voice,
    draft: Option<(ParameterKey, ParameterValue)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor::device_panel) struct Address {
    pub(super) target: Target,
    pub(super) slot: u8,
}

pub(in crate::editor::device_panel) fn address(
    view: &EditorView,
    device: DeviceId,
) -> Option<Address> {
    let cache = view.device_panel.drum_voice.as_ref()?;
    let (slot, _) = cache
        .devices
        .iter()
        .find(|(_, model)| model.id() == device)?;
    Some(Address {
        target: cache.target,
        slot: *slot,
    })
}

pub(in crate::editor::device_panel) fn model(
    view: &EditorView,
    device: DeviceId,
) -> Option<&hex_project::Device> {
    let cache = view.device_panel.drum_voice.as_ref()?;
    cache
        .devices
        .iter()
        .find(|(_, m)| m.id() == device)
        .map(|(_, m)| m.as_ref())
}

pub(in crate::editor::device_panel) fn draft(
    view: &EditorView,
    key: ParameterKey,
) -> Option<ParameterValue> {
    view.device_panel
        .drum_voice
        .as_ref()?
        .draft
        .filter(|(k, _)| *k == key)
        .map(|(_, v)| v)
}

impl Address {
    pub(in crate::editor::device_panel) fn filter_target(self) -> GestureTarget {
        GestureTarget::PadFilter {
            device: self.target.device,
            pad: self.target.pad,
            slot: self.slot,
        }
    }

    pub(in crate::editor::device_panel) fn rack_id(self) -> DeviceId {
        self.target.device
    }

    pub(in crate::editor::device_panel) fn current(
        self,
        view: &EditorView,
        device: DeviceId,
    ) -> bool {
        address(view, device) == Some(self)
            && self.target.current_rack(view) == Some(self.target.device)
    }

    pub(in crate::editor::device_panel) fn change(
        self,
        view: &mut EditorView,
        key: ParameterKey,
        value: ParameterValue,
        phase: NumericEventPhase,
        cx: &mut Context<EditorView>,
    ) {
        if let Err(reason) = view.check_device_gesture_admission() {
            view.error = Some(reason.into());
            cx.notify();
            return;
        }
        if let Some(cache) = view.device_panel.drum_voice.as_mut() {
            cache.draft = matches!(phase, NumericEventPhase::Begin | NumericEventPhase::Change)
                .then_some((key, value));
        }
        if phase == NumericEventPhase::Commit && !view.device_control_pending() {
            self.target.apply(
                view,
                Ok(Edit::Voice(parameter(self.slot, key.parameter, value))),
                cx,
            );
        }
        cx.notify();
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

fn parameter(slot: u8, key: ParameterId, value: ParameterValue) -> PadEdit {
    if slot == 0 {
        PadEdit::Parameter(key, value)
    } else {
        PadEdit::Effect(slot, rack::EffectEdit::Parameter(key, value))
    }
}

pub(super) type Voice = Result<Rc<rack::PadEditor>, rack::DrumRackDropError>;
pub(super) fn current(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    state: &NativeDeviceState,
    occupied: bool,
) -> Option<Voice> {
    if let Some(old) = view.device_panel.drum_voice.as_ref()
        && (!occupied || old.target != target || old.state != *state)
    {
        let retired: Vec<_> = old.devices.iter().map(|(_, m)| m.id()).collect();
        view.device_panel.drum_voice = None;
        view.device_panel
            .views
            .retain(|id, _| !retired.contains(id));
        let keys: Vec<_> = view
            .device_panel
            .controls
            .keys()
            .copied()
            .filter(|key| retired.contains(&key.device))
            .collect();
        for key in keys {
            if let Some(mut control) = view.device_panel.controls.remove(&key) {
                bindings::cancel_control(view, cx, key, &mut control);
            }
        }
        for id in retired {
            view.device_panel.filter_previews.remove(&id);
        }
    }
    if !occupied {
        return None;
    }
    let cache = &mut view.device_panel.drum_voice;
    if cache.is_none() {
        let result = rack::pad_editor(state, target.pad).map(Rc::new);
        let mut devices = Vec::new();
        if let Ok(voice) = &result {
            let project = &view.state.as_ref()?.project;
            for (slot, child) in std::iter::once((0, &voice.child))
                .chain(voice.effects.iter().map(|fx| (fx.id, &fx.state)))
            {
                let Some(model) =
                    project.preview_pad_device(target.receive_note, slot, child.clone())
                else {
                    return Some(Err(rack::DrumRackDropError(
                        "pad editor identity unavailable",
                    )));
                };
                devices.push((slot, Rc::new(model)));
            }
        }
        *cache = Some(CachedVoice {
            state: state.clone(),
            target,
            devices,
            result,
            draft: None,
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

pub(super) fn body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    slot: u8,
    metadata: &NativeDeviceView,
) -> Div {
    let Some(model) = view
        .device_panel
        .drum_voice
        .as_ref()
        .and_then(|c| c.devices.iter().find(|(id, _)| *id == slot))
        .map(|(_, m)| Rc::clone(m))
    else {
        return div();
    };
    let class = if slot == 0 {
        NativeDeviceClass::Instrument
    } else {
        NativeDeviceClass::Effect
    };
    if view
        .device_panel
        .views
        .get(&model.id())
        .is_none_or(|(_, old, _)| old != model.state())
    {
        view.device_panel.views.insert(
            model.id(),
            (class, model.state().clone(), Ok(metadata.clone())),
        );
    }
    let operator = hex_devices::device_previews::is_operator(metadata.type_id);
    let panel = if slot != 0 {
        let owner = match view.device_panel.owner {
            Some(DevicePanelOwner::Track(id)) => hex_engine::ProcessorChainOwner::Track(id.value()),
            Some(DevicePanelOwner::Source(id)) => {
                hex_engine::ProcessorChainOwner::Source(id.value())
            }
            _ => return div(),
        };
        chain_render::effect_body(view, None, cx, &model, metadata, owner)
    } else if operator {
        operator_panel::render_body(view, cx, model.id(), metadata)
    } else {
        parameter_rows::body(
            view,
            None,
            cx,
            model.id(),
            DeviceControlIdentity {
                class: NativeDeviceClass::Instrument,
                type_id: metadata.type_id,
            },
            metadata,
        )
    };
    div().size_full().child(panel)
}

pub(super) fn device_id(
    view: &EditorView,
    rack: DeviceId,
    pad: NonZeroU64,
    slot: u8,
) -> Option<DeviceId> {
    let cache = view.device_panel.drum_voice.as_ref()?;
    if (cache.target.device, cache.target.pad) != (rack, pad) {
        return None;
    }
    cache
        .devices
        .iter()
        .find(|(id, _)| *id == slot)
        .map(|(_, m)| m.id())
}

pub(in crate::editor::device_panel) fn editor_device(
    view: &EditorView,
    id: DeviceId,
) -> Option<&hex_project::Device> {
    model(view, id).or_else(|| view.state.as_ref()?.project.device(id))
}

pub(in crate::editor::device_panel) fn submit_state(
    view: &mut EditorView,
    id: DeviceId,
    state: NativeDeviceState,
) -> bool {
    let Some(address) = address(view, id) else {
        return false;
    };
    if !address.current(view, id) {
        return false;
    }
    let Some(project) = view.state.as_ref().map(|s| &s.project) else {
        return false;
    };
    match command(project, address.target, Edit::Update(address.slot, state)) {
        Ok(cmd) => view.enqueue_device_barrier(Request::Edit(cmd)),
        Err(reason) => {
            view.error = Some(reason.into());
            false
        }
    }
}

impl CachedVoice {
    pub(in crate::editor::device_panel) fn operator_id(&self) -> Option<DeviceId> {
        self.devices
            .first()
            .filter(|(_, device)| {
                hex_devices::device_previews::is_operator(device.state().type_id())
            })
            .map(|(_, device)| device.id())
    }
}

pub(in crate::editor::device_panel) fn visible_filters(
    view: &EditorView,
) -> impl Iterator<Item = hex_engine::PostNodeIdentity> + '_ {
    let panel = &view.device_panel;
    panel.drum_voice.iter().flat_map(move |cache| {
        let t = cache.target;
        cache.devices.iter().filter_map(move |(slot, model)| {
            if model.state().type_id() != hex_devices::filter::TYPE_ID
                || panel.collapsed.contains(&t.device)
                || panel
                    .drum_chain
                    .collapsed
                    .contains(&(t.device, t.pad, *slot))
                || panel.drum_picker == Some((t.device, t.pad))
                || t.current_rack(view) != Some(t.device)
            {
                return None;
            }
            let owner = match panel.owner? {
                DevicePanelOwner::Track(id) => hex_engine::ProcessorChainOwner::Track(id.value()),
                DevicePanelOwner::Source(id) => hex_engine::ProcessorChainOwner::Source(id.value()),
                _ => return None,
            };
            Some(hex_engine::PostNodeIdentity::new(
                owner,
                model.id().value(),
                model.state().type_id(),
            ))
        })
    })
}
