//! The selected pad owns its instrument and ordered stereo inserts.
use super::*;

const SLOT_WIDTH: f32 = 34.;
const EMPTY_WIDTH: f32 = 136.;

pub(super) fn rack_width(loaded: bool) -> f32 {
    if loaded { 566. } else { 446. }
}

pub(super) fn expanded(view: &EditorView, id: DeviceId, occupied: bool) -> bool {
    view.device_panel
        .drum_grids
        .get(&id)
        .and_then(|grid| grid.chain_expanded)
        .unwrap_or(occupied)
}

pub(super) fn set_expanded(view: &mut EditorView, id: DeviceId, open: bool) {
    view.device_panel
        .drum_grids
        .entry(id)
        .or_default()
        .chain_expanded = Some(open);
    if !open
        && view
            .device_panel
            .drum_chain
            .selected
            .is_some_and(|(rack, _, _)| rack == id)
    {
        view.device_panel.drum_chain.selected = None;
    }
}

fn card_width(view: &EditorView, id: DeviceId, pad: &rack::DrumRackPadSummary, slot: u8) -> f32 {
    if view
        .device_panel
        .drum_chain
        .collapsed
        .contains(&(id, pad.pad_id, slot))
    {
        return hex_widgets::DEVICE_FRAME_HEADER_WIDTH
            + 2. * hex_widgets::DEVICE_FRAME_BORDER_WIDTH;
    }
    let (class, ty) = if slot == 0 {
        (NativeDeviceClass::Instrument, pad.occupied_type)
    } else {
        (
            NativeDeviceClass::Effect,
            pad.effect_ids
                .iter()
                .position(|&n| n == slot)
                .and_then(|i| pad.effect_types.get(i))
                .copied(),
        )
    };
    ty.map_or(0., |ty| {
        drop_targets::native_frame_width(
            view,
            class,
            voice::device_id(view, id, pad.pad_id, slot).unwrap_or(id),
            ty,
        )
    })
}

pub(super) fn reveal(view: &EditorView, target: Target, slot: u8) {
    let Some((_, pads)) = view
        .device_panel
        .drum_grids
        .get(&target.device)
        .and_then(|grid| grid.cache.as_ref())
    else {
        return;
    };
    let Some(pad) = pads.iter().find(|p| p.pad_id == target.pad) else {
        return;
    };
    let mut left = rack_width(pad.occupied_type.is_some()) + SLOT_WIDTH;
    for id in std::iter::once(0).chain(pad.effect_ids.iter().copied()) {
        let width = card_width(view, target.device, pad, id);
        if id == slot {
            view.device_panel
                .chain_window
                .reveal_child(target.device, left, width);
            break;
        }
        left += width + 4.;
    }
}

fn is_channel(view: &EditorView, id: DeviceId, pitch: u8) -> bool {
    view.device_panel
        .drum_grids
        .get(&id)
        .is_some_and(|grid| grid.channels & (1u128 << pitch) != 0)
}

impl EditorView {
    /// Only the selected, still-vacant key can own the pending or failed slot.
    pub(in crate::editor) fn open_pad_proposal(&self) -> Option<(DeviceId, u8)> {
        let (rack, key) = self.proposed_plugin_pad()?;
        let (id, selected) = self.device_panel.drum_pad?;
        if self.selected_track != Some(rack)
            || !expanded(self, id, false)
            || is_channel(self, id, key)
            || self.state.as_ref()?.project.track(rack)?.instrument()?.id() != id
        {
            return None;
        }
        let (_, pads) = self.device_panel.drum_grids.get(&id)?.cache.as_ref()?;
        let pad = pads.get(usize::from(key))?;
        (pad.pad_id == selected && pad.occupied_type.is_none()).then_some((id, key))
    }
}

fn layout(view: &EditorView, id: DeviceId, pad: &rack::DrumRackPadSummary) -> (f32, f32) {
    if is_channel(view, id, pad.receive_note) {
        return (rack_width(true), SLOT_WIDTH);
    }
    let rack = rack_width(pad.occupied_type.is_some());
    if !expanded(view, id, pad.occupied_type.is_some()) {
        return (rack, SLOT_WIDTH);
    }
    if pad.occupied_type.is_none() {
        let width = if view.open_pad_proposal() == Some((id, pad.receive_note)) {
            PROPOSED_SLOT_WIDTH + DEVICE_CHAIN_PADDING
        } else {
            EMPTY_WIDTH
        };
        return (rack, SLOT_WIDTH + width);
    }
    let width = SLOT_WIDTH
        + card_width(view, id, pad, 0)
        + SLOT_WIDTH
        + pad
            .effect_ids
            .iter()
            .map(|&slot| 4. + card_width(view, id, pad, slot))
            .sum::<f32>();
    (rack, width)
}

fn sizes(view: &EditorView, device: &hex_project::Device) -> (f32, f32) {
    let id = device.id();
    let selected = view
        .device_panel
        .drum_pad
        .filter(|(rack, _)| *rack == id)
        .map(|(_, pad)| pad);
    let resolve = |pads: &[rack::DrumRackPadSummary]| {
        let pad = pads
            .iter()
            .find(|p| Some(p.pad_id) == selected)
            .or_else(|| pads.iter().find(|p| p.receive_note == 36));
        pad.map_or((rack_width(false), SLOT_WIDTH), |pad| layout(view, id, pad))
    };
    if let Some((_, pads)) = view
        .device_panel
        .drum_grids
        .get(&id)
        .and_then(|g| g.cache.as_ref())
        .filter(|(state, _)| state == device.state())
    {
        return resolve(pads);
    }
    rack::full_grid(device.state()).map_or((rack_width(false), SLOT_WIDTH), |pads| resolve(&pads))
}

pub(in crate::editor::device_panel) fn width(
    view: &EditorView,
    device: &hex_project::Device,
) -> f32 {
    let (rack, chain) = sizes(view, device);
    rack + chain
}

pub(in crate::editor::device_panel) fn chain_width(
    view: &EditorView,
    device: &hex_project::Device,
) -> f32 {
    sizes(view, device).1
}

fn add_button(
    target: Target,
    empty: bool,
    color: u32,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let id = target.device.value();
    let class = if empty {
        NativeDeviceClass::Instrument
    } else {
        NativeDeviceClass::Effect
    };
    hex_widgets::action_surface(theme::device_segment_style(
        theme::ActiveTheme::get(cx),
        false,
    ))
    .id(("drum-chain-add", id))
    .debug_selector(move || format!("drum-chain-add-{id}"))
    .relative()
    .h_full()
    .w(px(if empty { EMPTY_WIDTH - 5. } else { 26. }))
    .flex_shrink_0()
    .flex()
    .items_center()
    .justify_center()
    .child(theme::text(if empty { "+ instrument" } else { "+" }))
    .when(empty, |slot| {
        slot.child(nested::colored_marker(color).debug_selector(move || format!("drum-empty-{id}")))
    })
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(cx.listener(move |view, _, window, cx| {
        cx.stop_propagation();
        if target.current_rack(view) == Some(target.device) && finalize_controls(view, cx) {
            view.device_panel.add_menu_target = Some(device_add::Target::DrumPad { target, class });
            device_picker::open(view, window, cx);
        }
    }))
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    track: Option<TrackId>,
    pad: &rack::DrumRackPadSummary,
    voice: Option<voice::Voice>,
    color: u32,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let channel = is_channel(view, target.device, pad.receive_note);
    let occupied = pad.occupied_type.is_some() && !channel;
    let open = expanded(view, target.device, occupied);
    let (_, width) = layout(view, target.device, pad);
    let id = target.device.value();
    let toggle = nested::chain_toggle(active, format!("drum-chain-toggle-{id}"), open)
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            if target.current_rack(view) == Some(target.device) && finalize_controls(view, cx) {
                view.device_panel.drum_pad = Some((target.device, target.pad));
                set_expanded(view, target.device, !open);
                cx.notify();
            }
        }))
        .when(!open, |toggle| {
            toggle.on_mouse_move(cx.listener(move |view, _: &gpui::MouseMoveEvent, _, cx| {
                if cx.has_active_drag()
                    && (view.device_panel.active_native_drag.is_some()
                        || view.browser.active_audio_drag.is_some())
                    && target.current_rack(view) == Some(target.device)
                    && !expanded(view, target.device, occupied)
                {
                    view.device_panel.drum_pad = Some((target.device, target.pad));
                    set_expanded(view, target.device, true);
                    cx.notify();
                }
            }))
        });
    let mut slot = div()
        .id(("drum-chain", id))
        .debug_selector(move || format!("drum-chain-{id}"))
        .size_full()
        .flex()
        .items_center()
        .gap(px(4.))
        .pl(px(4.))
        .text_size(px(10.))
        .text_color(rgb(active.color(Role::Text)))
        .child(
            div()
                .w(px(25.))
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(toggle)
                .child(hex_widgets::device_identity_marker(color)),
        )
        .drag_over::<drag::NativeDeviceDrag>(|s, _, _, _| s.opacity(0.65))
        .drag_over::<drag::BrowserAudioDrag>(|s, _, _, _| s.opacity(0.65));
    if open && let Some(voice) = voice {
        match voice {
            Err(e) => slot = slot.child(theme::text(e.message())),
            Ok(v) => {
                let card = |view: &mut EditorView, cx: &mut Context<EditorView>, slot, index| {
                    cards::Card {
                        target,
                        slot,
                        index,
                        width: card_width(view, target.device, pad, slot),
                    }
                    .render(view, cx, pad, &v)
                };
                slot = slot.child(card(view, cx, 0, 0));
                for (index, fx) in v.effects.iter().enumerate() {
                    slot = slot.child(card(view, cx, fx.id, index));
                }
                let end = add_button(target, false, color, cx);
                slot = slot.child(cards::destination(end, target, v.effects.len(), cx));
            }
        }
    } else if open
        && !channel
        && view.open_pad_proposal() == Some((target.device, pad.receive_note))
    {
        slot = slot.child(view.proposed_plugin_slot_card(cx).h_full());
    } else if open && !channel {
        slot = slot.child(add_button(target, true, color, cx));
    }
    div()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .child(drop_target(slot, target, track, cx))
}
