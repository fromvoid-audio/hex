//! Saved hardware assignments are project data, not a live connectivity probe.
use super::*;
use hex_devices::{external_audio_effect as effect, external_instrument as instrument};
use hex_lattice_contract::HardwareAudioPortRef;
use numeric_display::NumericDisplayCodec as Codec;

fn audio_port(port: HardwareAudioPortRef) -> String {
    if !port.is_assigned() {
        return "unassigned".into();
    }
    let left = u16::from(port.channel_pair) * 2 + 1;
    format!("{left}/{} · {}", left + 1, port.port_id)
}

fn saved_ports(
    state: &NativeDeviceState,
) -> Result<[String; 2], hex_lattice_contract::DeviceContractError> {
    if state.type_id() == instrument::EXTERNAL_INSTRUMENT_TYPE_ID {
        let config = instrument::decode_state(state)?;
        let midi = if config.midi_out.is_assigned() {
            config.midi_out.port_id
        } else {
            "unassigned".into()
        };
        Ok([midi, audio_port(config.audio_return)])
    } else {
        let config = effect::decode_state(state)?;
        Ok([audio_port(config.send), audio_port(config.return_port)])
    }
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    model: &hex_project::Device,
    metadata: &NativeDeviceView,
) -> Stateful<Div> {
    use ControlPresentation::{CenteredCompactDial, FilledSlider, InlineValue, Standard};
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let device = model.id();
    let instrument = metadata.type_id == instrument::EXTERNAL_INSTRUMENT_TYPE_ID;
    let identity = DeviceControlIdentity {
        class: if instrument {
            NativeDeviceClass::Instrument
        } else {
            NativeDeviceClass::Effect
        },
        type_id: metadata.type_id,
    };
    let row = || div().flex().w_full().items_center().justify_between();
    let port = |label: &'static str, name: String| {
        row()
            .gap(px(8.))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(rgb(style.muted))
                    .child(theme::text(label)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(theme::text(hex_session::service::text::verbatim(name))),
            )
    };
    let [send, ret] =
        saved_ports(model.state()).unwrap_or_else(|_| ["unavailable".into(), "unavailable".into()]);
    let ports = hex_widgets::device_section(style, hex_widgets::DeviceSectionSurface::Display)
        .debug_selector(move || format!("saved-ports-{}", device.value()))
        .flex()
        .flex_col()
        .w_full()
        .gap(px(2.))
        .px(px(4.))
        .py(px(4.))
        .child(
            div()
                .text_color(rgb(style.accent))
                .child(theme::text("saved ports")),
        )
        .child(port(if instrument { "midi out" } else { "send" }, send))
        .child(port("return", ret));
    let mut control = |id, kind, label, codec| {
        let Some(p) = metadata.parameters.iter().find(|p| p.descriptor.id == id) else {
            return div().child(theme::text("unavailable"));
        };
        parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            p,
            kind,
            ControlText {
                label: Some(label),
                codec,
            },
        )
    };
    let (main, latency, compensate, guard) = if instrument {
        use instrument::parameter::*;
        let midi = div()
            .flex()
            .flex_col()
            .w(px(144.))
            .gap(px(8.))
            .child(row().child(theme::text("midi channel")).child(control(
                MIDI_CHANNEL,
                InlineValue,
                "channel",
                Some(Codec::Integer),
            )))
            .child(row().child(theme::text("program")).child(control(
                PROGRAM_CHANGE,
                InlineValue,
                "program",
                Some(Codec::MidiProgram),
            )));
        let main = row().justify_around().child(midi).child(control(
            GAIN_DB,
            CenteredCompactDial,
            "return",
            Some(Codec::Unscaled(" db")),
        ));
        (
            main,
            HARDWARE_LATENCY_MS,
            LATENCY_COMPENSATION_ENABLED,
            None,
        )
    } else {
        use effect::parameter::*;
        let mut gain =
            |id, label| control(id, CenteredCompactDial, label, Some(Codec::Unscaled(" db")));
        let main = row()
            .justify_around()
            .child(gain(SEND_GAIN_DB, "send"))
            .child(gain(RETURN_GAIN_DB, "return"))
            .child(control(
                DRY_WET,
                CenteredCompactDial,
                "dry/wet",
                Some(Codec::Percent),
            ));
        (
            main,
            HARDWARE_LATENCY_MS,
            LATENCY_COMPENSATION_ENABLED,
            Some(FEEDBACK_GUARD_ENABLED),
        )
    };
    let timing =
        hex_widgets::device_compact_section(style, hex_widgets::DeviceSectionSurface::Rail)
            .flex()
            .flex_col()
            .w_full()
            .gap(px(4.))
            .child(
                row()
                    .px(px(7.))
                    .child(theme::text("hardware latency"))
                    .child(
                        control(
                            latency,
                            FilledSlider,
                            "latency",
                            Some(Codec::Unscaled(" ms")),
                        )
                        .w(px(128.)),
                    ),
            )
            .child(
                row()
                    .child(control(compensate, Standard, "compensate", None))
                    .children(guard.map(|id| control(id, Standard, "feedback guard", None))),
            );
    crate::device_composition::body(active)
        .flex_col()
        .justify_between()
        .items_center()
        .text_color(rgb(style.text))
        .text_size(px(10.))
        .child(ports)
        .child(main)
        .child(timing)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_pairs_are_one_based_and_names_are_verbatim() {
        let mut config = effect::ExternalAudioEffectState::default();
        assert_eq!(
            saved_ports(&config.encode_state().unwrap()).unwrap(),
            ["unassigned", "unassigned"]
        );
        config.send = HardwareAudioPortRef::new("Studio A", 31).unwrap();
        config.return_port = HardwareAudioPortRef::new("Studio B", 0).unwrap();
        assert_eq!(
            saved_ports(&config.encode_state().unwrap()).unwrap(),
            ["63/64 · Studio A", "1/2 · Studio B"]
        );
    }
}
