//! A pad owns one native instrument. Its editor sits between the rack and its output meter.
use super::*;

fn chooser(view: &EditorView, cx: &mut Context<EditorView>, target: Target) -> Stateful<Div> {
    let mut chooser = div()
        .id(("drum-choices", target.device.value()))
        .h_full()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(3.))
        .overflow_y_scroll();
    if let Ok(registry) = hex_devices::native_leaf_instrument_registry() {
        for pair in registry.definitions().chunks(2) {
            let mut row = div().flex().gap(px(3.)).flex_shrink_0();
            for entry in pair {
                let child = entry.type_id();
                row = row.child(
                    button(cx, target, name(child), Edit::Load(child))
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                );
            }
            chooser = chooser.child(row);
        }
    }
    if let Some(state) = view.state.as_ref() {
        for source in state.project.native_sources() {
            let instrument = source.instrument();
            if rack::is_supported_pad_instrument(instrument.state().type_id()) {
                let label = format!("{} · {}", source.name(), name(instrument.state().type_id()));
                chooser = chooser.child(
                    button(cx, target, &label, Edit::Copy(instrument.id()))
                        .mb(px(3.0))
                        .truncate(),
                );
            }
        }
    }
    chooser
}

const PICKER_WIDTH: f32 = 210.;
const SLOT_WIDTH: f32 = 34.;
const VOICE_WIDTH: f32 = 586.;

pub(super) fn dimensions(loaded: Option<DeviceTypeId>, picker: bool) -> (f32, f32) {
    let rack = if loaded.is_some() { 566. } else { 446. };
    let body = if picker {
        PICKER_WIDTH
    } else {
        match loaded {
            None => 0.,
            Some(id) if id.as_str() == Ok("hex.instrument.sampler") => {
                crate::device_composition::SAMPLER_FRAME_WIDTH
            }
            Some(id) if id == hex_devices::SINE_INSTRUMENT_TYPE_ID => 110.,
            Some(_) => VOICE_WIDTH,
        }
    };
    (rack, SLOT_WIDTH + body)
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
        dimensions(
            pad.and_then(|p| p.occupied_type),
            pad.is_some_and(|p| view.device_panel.drum_picker == Some((id, p.pad_id))),
        )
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
    let picker = view.device_panel.drum_picker == Some(key);
    let (_, width) = dimensions(pad.occupied_type, picker);
    let id = target.device.value();
    let insert = hex_widgets::action_surface(theme::device_segment_style(active, picker))
        .id(("drum-insert", id))
        .debug_selector(move || format!("drum-insert-{id}"))
        .w(px(25.))
        .h_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .child(hex_widgets::device_identity_marker(
            active.color(Role::Primary),
        ))
        .child(theme::text(if picker { "×" } else { "+" }))
        .on_click(cx.listener(move |v, _, _, cx| {
            cx.stop_propagation();
            v.device_panel.drum_picker = (!picker).then_some(key);
            cx.notify();
        }));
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
                let body = if v.child.type_id().as_str() == Ok("hex.instrument.sampler") {
                    super::sample::render(view, cx, target, &v.child)
                } else {
                    voice::instrument(cx, target, &v)
                };
                let title =
                    div()
                        .size_full()
                        .child(hex_widgets::vertical_device_name(theme::text(
                            v.instrument.name.clone(),
                        )));
                let pitch = pad.receive_note;
                let frame = device_frame(
                    title,
                    theme::device_frame_style(active, false),
                    hex_widgets::device_identity_marker(active.color(Role::Primary)),
                    div(),
                    body,
                )
                .h_full()
                .debug_selector(move || format!("drum-child-{id}-{pitch}"));
                slot = slot.child(frame);
            }
        }
    }
    div()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .child(drop_target(slot, target, track, cx))
}
