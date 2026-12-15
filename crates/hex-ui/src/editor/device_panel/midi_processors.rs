//! Custom descriptor-backed compositions for all 9 native MIDI processors:
//! Pitch, Chord, Velocity, Scale, Random, CC Control, Note Length, Arpeggiator,
//! and MIDI Rack. Every control binds directly to its canonical `ParameterId`
//! through `parameter_control_with_presentation` and `crate::device_composition`.
use super::{
    ControlPresentation, ControlText, DeviceControlIdentity, EditorView,
    parameter_control_with_presentation,
};
use crate::theme;
use gpui::{Context, Div, ElementId, Stateful, div, prelude::*, px};
use hex_engine::{NativeDeviceClass, NativeDeviceParameterView, NativeDeviceView};
use hex_lattice_contract::{DeviceTypeId, ParameterId};
use hex_project::DeviceId;

const PITCH_TYPE: &str = "hex.midi.pitch";
const CHORD_TYPE: &str = "hex.midi.chord";
const VELOCITY_TYPE: &str = "hex.midi.velocity";
const SCALE_TYPE: &str = "hex.midi.scale";
const RANDOM_TYPE: &str = "hex.midi.random";
const CC_CONTROL_TYPE: &str = "hex.midi.cc_control";
const NOTE_LENGTH_TYPE: &str = "hex.midi.note_length";
const ARPEGGIATOR_TYPE: &str = "hex.midi.arpeggiator";
const MIDI_RACK_TYPE: &str = "hex.rack.midi";

const PITCH_FRAME_WIDTH: f32 = 188.0;
const CHORD_FRAME_WIDTH: f32 = 380.0;
const VELOCITY_FRAME_WIDTH: f32 = 264.0;
const SCALE_FRAME_WIDTH: f32 = 528.0;
const RANDOM_FRAME_WIDTH: f32 = 280.0;
const CC_CONTROL_FRAME_WIDTH: f32 = 376.0;
const NOTE_LENGTH_FRAME_WIDTH: f32 = 284.0;
const ARPEGGIATOR_FRAME_WIDTH: f32 = 284.0;
const MIDI_RACK_FRAME_WIDTH: f32 = 208.0;

pub(in crate::editor::device_panel) fn frame_width(type_id: DeviceTypeId) -> Option<f32> {
    match hex_devices::midi_panel_type(type_id).as_str().ok()? {
        PITCH_TYPE => Some(PITCH_FRAME_WIDTH),
        CHORD_TYPE => Some(CHORD_FRAME_WIDTH),
        VELOCITY_TYPE => Some(VELOCITY_FRAME_WIDTH),
        SCALE_TYPE => Some(SCALE_FRAME_WIDTH),
        RANDOM_TYPE => Some(RANDOM_FRAME_WIDTH),
        CC_CONTROL_TYPE => Some(CC_CONTROL_FRAME_WIDTH),
        NOTE_LENGTH_TYPE => Some(NOTE_LENGTH_FRAME_WIDTH),
        ARPEGGIATOR_TYPE => Some(ARPEGGIATOR_FRAME_WIDTH),
        MIDI_RACK_TYPE => Some(MIDI_RACK_FRAME_WIDTH),
        _ => None,
    }
}

pub(in crate::editor::device_panel) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Option<Stateful<Div>> {
    let body = match hex_devices::midi_panel_type(device_view.type_id)
        .as_str()
        .ok()?
    {
        PITCH_TYPE => render_pitch(view, cx, device, device_view),
        CHORD_TYPE => render_chord(view, cx, device, device_view),
        VELOCITY_TYPE => render_velocity(view, cx, device, device_view),
        SCALE_TYPE => render_scale(view, cx, device, device_view),
        RANDOM_TYPE => render_random(view, cx, device, device_view),
        CC_CONTROL_TYPE => render_cc_control(view, cx, device, device_view),
        NOTE_LENGTH_TYPE => render_note_length(view, cx, device, device_view),
        ARPEGGIATOR_TYPE => render_arpeggiator(view, cx, device, device_view),
        MIDI_RACK_TYPE => render_midi_rack(view, cx, device, device_view),
        _ => return None,
    };
    Some(
        body.id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value())),
    )
}

fn pid(id: u32) -> ParameterId {
    ParameterId::from_static(id)
}

fn identity(device_view: &NativeDeviceView) -> DeviceControlIdentity {
    DeviceControlIdentity {
        class: NativeDeviceClass::MidiProcessor,
        type_id: device_view.type_id,
    }
}

fn find_param(
    device_view: &NativeDeviceView,
    id: ParameterId,
) -> Option<&NativeDeviceParameterView> {
    device_view
        .parameters
        .iter()
        .find(|parameter| parameter.descriptor.id == id)
}

fn section_heading(theme: impl theme::ThemeSource, label: &'static str) -> Div {
    hex_widgets::device_caption(theme::text(label), super::control_style(theme))
}

fn control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
    id: ParameterId,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    if let Some(parameter) = find_param(device_view, id) {
        parameter_control_with_presentation(
            view,
            cx,
            device,
            identity(device_view),
            parameter,
            presentation,
            ControlText { label, codec: None },
        )
    } else {
        div()
    }
}

fn rail(theme: impl theme::ThemeSource, width: f32, content: Div) -> Div {
    crate::device_composition::compact_rail(theme, content)
        .w(px(width))
        .flex_shrink_0()
}

fn rail_col(heading: Div) -> Div {
    crate::device_composition::rail_column()
        .w_full()
        .h_full()
        .items_center()
        .justify_between()
        .gap(px(2.0))
        .child(heading)
}

fn divider(theme: impl theme::ThemeSource) -> Div {
    hex_widgets::device_divider(theme::device_style(theme, theme::DeviceStyleRole::Layout))
}

fn render_pitch(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let left = rail_col(section_heading(active_theme, "transpose"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactDial,
            Some("pitch"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactSelector,
            Some("mode"),
        ));
    let right = rail_col(section_heading(active_theme, "range"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactDial,
            Some("lowest"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("range"),
        ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 84.0, left))
        .child(divider(active_theme))
        .child(rail(active_theme, 84.0, right))
}

fn render_chord(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    const VOICE_LABELS: [&str; 6] = ["v1", "v2", "v3", "v4", "v5", "v6"];
    let active_theme = theme::ActiveTheme::get(cx);
    let mut body = crate::device_composition::body(active_theme)
        .gap(px(2.0))
        .py(px(3.0));
    for (idx, heading) in VOICE_LABELS.iter().enumerate() {
        let shift_id = pid((idx as u32) + 1);
        let vel_id = pid((idx as u32) + 7);
        let col = rail_col(section_heading(active_theme, heading))
            .child(control(
                view,
                cx,
                device,
                device_view,
                shift_id,
                ControlPresentation::MicroDial,
                Some("shift"),
            ))
            .child(control(
                view,
                cx,
                device,
                device_view,
                vel_id,
                ControlPresentation::MicroDial,
                Some("vel"),
            ));
        body = body.child(rail(active_theme, 58.0, col));
    }
    body
}

fn render_velocity(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let curve = rail_col(section_heading(active_theme, "curve"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactSelector,
            Some("mode"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(6),
            ControlPresentation::CompactDial,
            Some("drive"),
        ));
    let input = rail_col(section_heading(active_theme, "input"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactDial,
            Some("lowest"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(5),
            ControlPresentation::CompactDial,
            Some("range"),
        ));
    let output = rail_col(section_heading(active_theme, "output"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactDial,
            Some("out lo"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("out hi"),
        ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 82.0, curve))
        .child(divider(active_theme))
        .child(rail(active_theme, 80.0, input))
        .child(divider(active_theme))
        .child(rail(active_theme, 80.0, output))
}

fn render_scale(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    const NOTES_TOP: [(u32, &str); 6] = [
        (6, "c"),
        (7, "c#"),
        (8, "d"),
        (9, "d#"),
        (10, "e"),
        (11, "f"),
    ];
    const NOTES_BOT: [(u32, &str); 6] = [
        (12, "f#"),
        (13, "g"),
        (14, "g#"),
        (15, "a"),
        (16, "a#"),
        (17, "b"),
    ];
    let active_theme = theme::ActiveTheme::get(cx);
    let scale_rail = rail_col(section_heading(active_theme, "scale"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactSelector,
            Some("base"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::MicroDial,
            Some("trans"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(5),
            ControlPresentation::CompactSelector,
            Some("mode"),
        ));
    let range_rail = rail_col(section_heading(active_theme, "range"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("lowest"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactDial,
            Some("range"),
        ));

    let mut top_row = div().flex().w_full().gap(px(2.0));
    for (id, note) in NOTES_TOP {
        top_row = top_row.child(div().flex_1().min_w_0().child(control(
            view,
            cx,
            device,
            device_view,
            pid(id),
            ControlPresentation::CompactSelector,
            Some(note),
        )));
    }
    let mut bot_row = div().flex().w_full().gap(px(2.0));
    for (id, note) in NOTES_BOT {
        bot_row = bot_row.child(div().flex_1().min_w_0().child(control(
            view,
            cx,
            device,
            device_view,
            pid(id),
            ControlPresentation::CompactSelector,
            Some(note),
        )));
    }
    let degree_map = rail_col(section_heading(active_theme, "degree map"))
        .child(top_row)
        .child(bot_row);

    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 82.0, scale_rail))
        .child(divider(active_theme))
        .child(rail(active_theme, 74.0, range_rail))
        .child(divider(active_theme))
        .child(
            crate::device_composition::compact_rail(active_theme, degree_map)
                .flex_1()
                .min_w_0(),
        )
}

fn render_random(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let chance = rail_col(section_heading(active_theme, "chance"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactDial,
            Some("chance"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactSelector,
            Some("sign"),
        ));
    let spread = rail_col(section_heading(active_theme, "spread"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactDial,
            Some("choices"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("scale"),
        ));
    let control_rail = rail_col(section_heading(active_theme, "control"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(5),
            ControlPresentation::CompactDial,
            Some("seed"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(6),
            ControlPresentation::CompactSelector,
            Some("mode"),
        ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 86.0, chance))
        .child(divider(active_theme))
        .child(rail(active_theme, 86.0, spread))
        .child(divider(active_theme))
        .child(rail(active_theme, 86.0, control_rail))
}

fn render_cc_control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let global = rail_col(section_heading(active_theme, "global"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::MicroDial,
            Some("ch"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactSelector,
            Some("conflict"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::MicroDial,
            Some("slew"),
        ));

    let mut render_slot = |title: &'static str, base: u32| -> Div {
        let top = div()
            .flex()
            .w_full()
            .items_center()
            .gap(px(2.0))
            .child(div().flex_1().min_w_0().child(control(
                view,
                cx,
                device,
                device_view,
                pid(base),
                ControlPresentation::CompactSelector,
                Some("on"),
            )))
            .child(div().flex_1().min_w_0().child(control(
                view,
                cx,
                device,
                device_view,
                pid(base + 1),
                ControlPresentation::InlineValue,
                Some("cc"),
            )));
        let limits = div()
            .flex()
            .w_full()
            .items_center()
            .gap(px(2.0))
            .child(div().flex_1().min_w_0().child(control(
                view,
                cx,
                device,
                device_view,
                pid(base + 3),
                ControlPresentation::InlineValue,
                Some("min"),
            )))
            .child(div().flex_1().min_w_0().child(control(
                view,
                cx,
                device,
                device_view,
                pid(base + 4),
                ControlPresentation::InlineValue,
                Some("max"),
            )));
        rail_col(section_heading(active_theme, title))
            .child(top)
            .child(control(
                view,
                cx,
                device,
                device_view,
                pid(base + 2),
                ControlPresentation::CompactDial,
                Some("value"),
            ))
            .child(limits)
    };

    let slot_a = render_slot("slot a", 4);
    let slot_b = render_slot("slot b", 9);

    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 94.0, global))
        .child(divider(active_theme))
        .child(rail(active_theme, 128.0, slot_a))
        .child(divider(active_theme))
        .child(rail(active_theme, 128.0, slot_b))
}

fn render_note_length(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let trigger = rail_col(section_heading(active_theme, "trigger"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactSelector,
            Some("trig"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactSelector,
            Some("mode"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(6),
            ControlPresentation::CompactSelector,
            Some("retrig"),
        ));
    let timing = rail_col(section_heading(active_theme, "timing"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("time"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactSelector,
            Some("sync"),
        ));
    let gate = rail_col(section_heading(active_theme, "gate")).child(control(
        view,
        cx,
        device,
        device_view,
        pid(5),
        ControlPresentation::CompactDial,
        Some("gate"),
    ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 94.0, trigger))
        .child(divider(active_theme))
        .child(rail(active_theme, 92.0, timing))
        .child(divider(active_theme))
        .child(rail(active_theme, 74.0, gate))
}

fn render_arpeggiator(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let pattern = rail_col(section_heading(active_theme, "pattern"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactSelector,
            Some("style"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(6),
            ControlPresentation::CompactSelector,
            Some("retrig"),
        ));
    let timing = rail_col(section_heading(active_theme, "timing"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactSelector,
            Some("rate"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(3),
            ControlPresentation::CompactDial,
            Some("gate"),
        ));
    let transpose = rail_col(section_heading(active_theme, "transpose"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(4),
            ControlPresentation::CompactDial,
            Some("steps"),
        ))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(5),
            ControlPresentation::CompactDial,
            Some("dist"),
        ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 90.0, pattern))
        .child(divider(active_theme))
        .child(rail(active_theme, 88.0, timing))
        .child(divider(active_theme))
        .child(rail(active_theme, 84.0, transpose))
}

fn render_midi_rack(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Div {
    let active_theme = theme::ActiveTheme::get(cx);
    let branch_1 = rail_col(section_heading(active_theme, "branch 1"))
        .child(section_heading(active_theme, "parallel"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(1),
            ControlPresentation::CompactButton,
            Some("bypass"),
        ));
    let branch_2 = rail_col(section_heading(active_theme, "branch 2"))
        .child(section_heading(active_theme, "parallel"))
        .child(control(
            view,
            cx,
            device,
            device_view,
            pid(2),
            ControlPresentation::CompactButton,
            Some("bypass"),
        ));
    crate::device_composition::body(active_theme)
        .gap(px(3.0))
        .py(px(3.0))
        .child(rail(active_theme, 94.0, branch_1))
        .child(divider(active_theme))
        .child(rail(active_theme, 94.0, branch_2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound_parameter_ids(type_id: &str) -> Option<&'static [u32]> {
        match type_id {
            PITCH_TYPE => Some(&[1, 2, 3, 4]),
            CHORD_TYPE => Some(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]),
            VELOCITY_TYPE => Some(&[1, 2, 3, 4, 5, 6]),
            SCALE_TYPE => Some(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17]),
            RANDOM_TYPE => Some(&[1, 2, 3, 4, 5, 6]),
            CC_CONTROL_TYPE => Some(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]),
            NOTE_LENGTH_TYPE => Some(&[1, 2, 3, 4, 5, 6]),
            ARPEGGIATOR_TYPE => Some(&[1, 2, 3, 4, 5, 6]),
            MIDI_RACK_TYPE => Some(&[1, 2]),
            _ => None,
        }
    }

    #[test]
    fn every_registered_native_midi_processor_has_custom_panel_and_full_parameter_coverage() {
        let catalog =
            hex_engine::native_device_catalog_for_class(NativeDeviceClass::MidiProcessor).unwrap();
        assert_eq!(
            catalog.len(),
            9,
            "expected all 9 native MIDI processors in catalog"
        );
        for entry in catalog {
            let width = frame_width(entry.type_id);
            assert!(
                width.is_some_and(|w| w > 0.0),
                "missing custom panel width for {:?}",
                entry.type_id.as_str()
            );
            let state = hex_engine::default_native_device_state_for_class(
                NativeDeviceClass::MidiProcessor,
                entry.type_id,
            )
            .unwrap();
            let view =
                hex_engine::native_device_view_for_class(NativeDeviceClass::MidiProcessor, &state)
                    .unwrap();
            let actual_ids: Vec<u32> = view
                .parameters
                .iter()
                .map(|p| p.descriptor.id.value())
                .collect();
            let expected = bound_parameter_ids(entry.type_id.as_str().unwrap())
                .expect("expected bound parameter list for MIDI processor");
            assert_eq!(
                actual_ids, expected,
                "custom panel parameter coverage mismatch for {}",
                entry.name
            );
        }
    }
}
