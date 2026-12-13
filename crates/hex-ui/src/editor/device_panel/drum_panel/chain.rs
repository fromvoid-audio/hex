//! The selected pad owns its instrument and ordered stereo inserts.
use super::*;

fn copy_sources(view: &EditorView) -> impl Iterator<Item = &hex_project::NativeSource> {
    view.state
        .iter()
        .flat_map(|state| state.project.native_sources())
        .filter(|source| rack::is_supported_pad_instrument(source.instrument().state().type_id()))
}

fn chooser(view: &EditorView, cx: &mut Context<EditorView>, target: Target) -> Stateful<Div> {
    let mut chooser = div()
        .id(("drum-choices", target.device.value()))
        .h_full()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(3.))
        .overflow_y_scroll();
    for source in copy_sources(view) {
        let instrument = source.instrument();
        let label = format!("{} · {}", source.name(), name(instrument.state().type_id()));
        chooser = chooser.child(
            button(cx, target, &label, Edit::Copy(instrument.id()))
                .mb(px(3.))
                .truncate(),
        );
    }
    chooser
}

const PICKER_WIDTH: f32 = 210.;
const SLOT_WIDTH: f32 = 34.;
pub(super) fn dimensions(loaded: Option<DeviceTypeId>, picker: bool) -> (f32, f32) {
    let rack = if loaded.is_some() { 566. } else { 446. };
    (rack, SLOT_WIDTH + if picker { PICKER_WIDTH } else { 0. })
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
    let mut left = dimensions(pad.occupied_type, false).0 + SLOT_WIDTH;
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

fn layout(
    view: &EditorView,
    id: DeviceId,
    pad: &rack::DrumRackPadSummary,
    picker: bool,
) -> (f32, f32) {
    let (rack, width) = dimensions(pad.occupied_type, picker);
    if picker || pad.occupied_type.is_none() {
        return (rack, width);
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
        pad.map_or(dimensions(None, false), |pad| {
            layout(
                view,
                id,
                pad,
                view.device_panel.drum_picker == Some((id, pad.pad_id))
                    && copy_sources(view).next().is_some(),
            )
        })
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
    rack::full_grid(device.state()).map_or(dimensions(None, false), |pads| resolve(&pads))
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

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    target: Target,
    track: Option<TrackId>,
    pad: &rack::DrumRackPadSummary,
    voice: Option<voice::Voice>,
) -> Div {
    let active = theme::ActiveTheme::get(cx);
    let key = (target.device, target.pad);
    let copy_available = copy_sources(view).next().is_some();
    let picker = view.device_panel.drum_picker == Some(key) && copy_available;
    let (_, width) = layout(view, target.device, pad, picker);
    let id = target.device.value();
    let insert = div()
        .id(("drum-drop", id))
        .w(px(25.))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(hex_widgets::device_identity_marker(organize::accent(
            active, pad.color,
        )))
        .when(copy_available, |slot| {
            slot.debug_selector(move || format!("drum-insert-{id}"))
                .cursor_pointer()
                .child(theme::text(if picker { "×" } else { "+" }))
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.stop_propagation();
                    v.device_panel.drum_picker = (!picker).then_some(key);
                    cx.notify();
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
        .child(insert)
        .drag_over::<drag::NativeDeviceDrag>(|s, _, _, _| s.opacity(0.65))
        .drag_over::<drag::BrowserAudioDrag>(|s, _, _, _| s.opacity(0.65));
    if picker {
        slot = slot.child(chooser(view, cx, target));
    } else if let Some(voice) = voice {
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
                let end = div()
                    .id(("drum-fx-end", id))
                    .debug_selector(move || format!("drum-fx-end-{id}"))
                    .h_full()
                    .w(px(26.))
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(hex_widgets::device_identity_marker(organize::accent(
                        active, pad.color,
                    )));
                slot = slot.child(cards::destination(end, target, v.effects.len(), cx));
            }
        }
    }
    div()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .child(drop_target(slot, target, track, cx))
}
