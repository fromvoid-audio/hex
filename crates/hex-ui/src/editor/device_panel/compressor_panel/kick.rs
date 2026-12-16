//! One-shot kick starting points. Only the acknowledged state owns the settings.
use super::*;
use hex_project::{Command, DeviceCommand};
use hex_session::service::Request;

#[derive(Clone, Copy)]
struct Kick {
    name: &'static str,
    depth: f32,
    attack: f32,
    hold: f32,
    beats: f32,
}

const SETTINGS: [Kick; 3] = [
    Kick {
        name: "light",
        depth: 3.0,
        attack: 3.0,
        hold: 12.0,
        beats: 0.25,
    },
    Kick {
        name: "tight",
        depth: 6.0,
        attack: 1.0,
        hold: 25.0,
        beats: 0.125,
    },
    Kick {
        name: "pump",
        depth: 12.0,
        attack: 1.0,
        hold: 45.0,
        beats: 0.5,
    },
];

impl Kick {
    fn apply(self, view: &mut EditorView, cx: &mut Context<EditorView>, device: DeviceId) {
        if !super::super::finalize_controls(view, cx) || view.edit_pending() {
            return;
        }
        let Some(snapshot) = &view.state else { return };
        let project = &snapshot.project;
        if !project
            .sidechains()
            .iter()
            .any(|route| route.device == device)
        {
            return;
        }
        let Some(model) = project.device(device) else {
            return;
        };
        let tempo = project.tempo_map();
        let Ok(beat) = tempo.frame_to_beat(view.cursor_position()) else {
            view.device_panel.message = Some("cannot read tempo at cursor".into());
            cx.notify();
            return;
        };
        let bpm = tempo.tempo_at(beat).micro_bpm() as f32 / 1_000_000.0;
        match self.patch(model.state(), bpm) {
            Ok(state) if &state != model.state() => {
                let _ = view.enqueue(Request::Edit(Command::from(
                    DeviceCommand::ReplaceDeviceState { device, state },
                )));
            }
            Ok(_) => {}
            Err(error) => view.device_panel.message = Some(error),
        }
        cx.notify();
    }

    fn release_ms(self, bpm: f32) -> f32 {
        (60_000.0 * self.beats / bpm).clamp(5.0, 1000.0)
    }

    fn patch(self, original: &NativeDeviceState, bpm: f32) -> Result<NativeDeviceState, String> {
        use ParameterValue::{Bool, Choice, Float};
        let mut state = original.clone();
        // Keep input trim, key gain/filter and lookahead as set by the user.
        for (id, value) in [
            (MODE, Choice(0)),
            (DETECTOR, Choice(0)),
            (ENVELOPE, Choice(0)),
            (AUTO_RELEASE, Bool(false)),
            (AUTO_MAKEUP, Bool(false)),
            (OUTPUT, Float(0.0)),
            (MIX, Float(1.0)),
            (SC_MIX, Float(1.0)),
            (THRESHOLD, Float(-24.0)),
            (RATIO, Float(8.0)),
            (KNEE, Float(6.0)),
            (ATTACK, Float(self.attack)),
            (HOLD, Float(self.hold)),
            (RELEASE, Float(self.release_ms(bpm))),
            (RANGE, Float(self.depth)),
            (
                ATTACK_CURVE,
                Choice(CompressorBallisticsCurve::Exponential.to_choice()),
            ),
            (
                RELEASE_CURVE,
                Choice(CompressorBallisticsCurve::SCurve.to_choice()),
            ),
        ] {
            state = hex_engine::patch_native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &state,
                id,
                value,
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(state)
    }
}

pub(super) fn row(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    keyed: bool,
) -> Div {
    let row = div()
        .flex()
        .items_center()
        .h(px(16.0))
        .flex_shrink_0()
        .gap(px(3.0));
    if !keyed {
        return row.child(theme::text("choose a sidechain for kick settings"));
    }
    let generation = view.project_generation;
    let focus_color = theme::color_in(&*cx, theme::PaletteRole::Primary);
    let style = theme::device_segment_style(&*cx, false);
    row.tab_group().child(theme::text("kick")).children(SETTINGS.map(|kick| {
        hex_widgets::device_segment(theme::text(kick.name), style)
            .id((kick.name, device.value()))
            .debug_selector(move || format!("compressor-kick-{}-{}", kick.name, device.value()))
            .flex_1()
            .h_full()
            .tab_index(0)
            .border_1()
            .focus(move |button| button.border_color(rgb(focus_color)))
            .tooltip(move |_, cx| {
                cx.new(|_| super::super::super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("apply kick settings"),
                    description: format!(
                        "up to {} db reduction · {} ms hold · 1/{} note release at current tempo. replaces dynamics settings in one undo step.",
                        kick.depth, kick.hold, 4.0 / kick.beats
                    ).into(),
                }).into()
            })
            .on_click(cx.listener(move |view, _, _, cx| {
                if generation == view.project_generation {
                    kick.apply(view, cx, device);
                }
            }))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kick_settings_cap_the_transfer_and_keep_key_filter_and_lookahead() {
        let mut original =
            hex_engine::default_native_device_state(hex_devices::compressor::COMPRESSOR_TYPE_ID)
                .unwrap();
        for (id, value) in [
            (SC_EQ_MODE, ParameterValue::Choice(3)),
            (LOOKAHEAD, ParameterValue::Choice(1)),
        ] {
            original = hex_engine::patch_native_device_parameter_for_class(
                NativeDeviceClass::Effect,
                &original,
                id,
                value,
            )
            .unwrap();
        }
        for (kick, depth) in SETTINGS.into_iter().zip([3.0, 6.0, 12.0]) {
            let state = kick.patch(&original, 120.0).unwrap();
            let curve =
                hex_devices::device_previews::native_compressor_transfer_curve(&state).unwrap();
            let output_db = curve.points.last().unwrap()[1] * 90.0 - 66.0;
            assert!((output_db + depth).abs() < 0.001);
            for id in [SC_EQ_MODE, LOOKAHEAD] {
                assert_eq!(
                    hex_engine::native_device_parameter(&state, id).unwrap(),
                    hex_engine::native_device_parameter(&original, id).unwrap()
                );
            }
        }
    }

    #[test]
    fn release_uses_note_lengths_at_application_and_respects_limits() {
        assert_eq!(
            SETTINGS.map(|kick| kick.release_ms(120.0)),
            [125.0, 62.5, 250.0]
        );
        assert_eq!(SETTINGS[2].release_ms(150.0), 200.0);
        assert_eq!(SETTINGS[2].release_ms(10.0), 1000.0);
    }
}
