//! Compact Utility composition backed by shared descriptor controls.
use super::{
    ControlPresentation, DeviceControlIdentity, EditorView, numeric_display::NumericDisplayCodec,
    parameter_control_with_presentation,
};
use crate::theme;
use gpui::{
    Context, Div, ElementId, MouseButton, MouseDownEvent, Stateful, div, prelude::*, px, rgb,
};
use hex_engine::{NativeDeviceClass, NativeDeviceParameterView, NativeDeviceView};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::DeviceId;

pub(super) const GAIN: ParameterId = ParameterId::from_static(1);
pub(super) const BALANCE: ParameterId = ParameterId::from_static(2);
pub(super) const WIDTH: ParameterId = ParameterId::from_static(3);
pub(super) const CHANNEL: ParameterId = ParameterId::from_static(4);
pub(super) const INVERT_LEFT: ParameterId = ParameterId::from_static(5);
pub(super) const INVERT_RIGHT: ParameterId = ParameterId::from_static(6);
pub(super) const MONO: ParameterId = ParameterId::from_static(7);
pub(super) const MUTE: ParameterId = ParameterId::from_static(8);
pub(super) const MID_SIDE_ENABLED: ParameterId = ParameterId::from_static(9);
pub(super) const MID_SIDE_BALANCE: ParameterId = ParameterId::from_static(10);
const DC_REMOVE: ParameterId = ParameterId::from_static(11);
const BASS_MONO: ParameterId = ParameterId::from_static(12);
const BASS_MONO_CUTOFF: ParameterId = ParameterId::from_static(13);
const BASS_MONO_AUDITION: ParameterId = ParameterId::from_static(14);

#[derive(Clone, Copy, Default)]
pub(super) struct Modes {
    muted: bool,
    mono: bool,
}

impl Modes {
    pub(super) fn for_panel(
        view: &EditorView,
        device: DeviceId,
        metadata: &NativeDeviceView,
    ) -> Self {
        if hex_devices::effect_panel_type(metadata.type_id) != hex_devices::utility::UTILITY_TYPE_ID
        {
            return Self::default();
        }
        let on = |parameter| {
            let key = super::ParameterKey { device, parameter };
            super::bindings::current_override(view, key)
                .or_else(|| view.device_panel.playback_values.native(key))
                .or_else(|| {
                    metadata
                        .parameters
                        .iter()
                        .find(|p| p.descriptor.id == parameter)
                        .map(|p| p.value)
                })
                == Some(ParameterValue::Bool(true))
        };
        Self {
            muted: on(MUTE),
            mono: on(MONO),
        }
    }

    pub(super) fn allows(self, id: ParameterId) -> bool {
        (!self.muted || id == MUTE)
            && !(self.mono
                && matches!(
                    id,
                    WIDTH | BASS_MONO | BASS_MONO_CUTOFF | BASS_MONO_AUDITION
                ))
    }
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    device_view: &NativeDeviceView,
) -> Stateful<Div> {
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Effect,
        type_id: device_view.type_id,
    };
    let parameter = |id: ParameterId| {
        device_view
            .parameters
            .iter()
            .find(|parameter| parameter.descriptor.id == id)
    };

    let active_theme = theme::ActiveTheme::get(cx);
    let mut value = |id| {
        parameter(id).map(|p| {
            super::effective_parameter_value(
                view,
                super::ParameterKey {
                    device,
                    parameter: id,
                },
                p.value,
            )
        })
    };
    let modes = Modes {
        muted: value(MUTE) == Some(ParameterValue::Bool(true)),
        mono: value(MONO) == Some(ParameterValue::Bool(true)),
    };
    let mid_side = value(MID_SIDE_ENABLED) == Some(ParameterValue::Bool(true));
    let cutoff_value = value(BASS_MONO_CUTOFF);
    let bass_value = value(BASS_MONO);
    let audition_value = value(BASS_MONO_AUDITION);
    let enabled = |id| parameter(id).is_some_and(|p| p.enabled) && modes.allows(id);
    let mut bind = |id, presentation, label| {
        let parameter = parameter(id).copied().map(|mut p| {
            p.enabled = enabled(id);
            p
        });
        control(
            view,
            cx,
            device,
            identity,
            parameter.as_ref(),
            presentation,
            label,
        )
        .when(!enabled(id), |control| control.opacity(0.42))
    };
    use ControlPresentation::{CompactButton, CompactSelector, GroupedDial, InlineValue};
    use hex_widgets::DialLayout;
    let channels = crate::device_composition::utility_row()
        .child(bind(INVERT_LEFT, CompactButton, Some("ø l")))
        .child(bind(INVERT_RIGHT, CompactButton, Some("ø r")))
        .child(bind(CHANNEL, CompactSelector, None));
    let first = if mid_side {
        bind(
            MID_SIDE_BALANCE,
            GroupedDial(DialLayout::BottomGap),
            Some("mid/side"),
        )
    } else {
        bind(WIDTH, GroupedDial(DialLayout::StereoWidth), Some("width"))
    };
    let balance = bind(BALANCE, GroupedDial(DialLayout::Pan), Some("balance"));
    let gain = bind(GAIN, GroupedDial(DialLayout::BottomGap), Some("gain"));
    let switches = crate::device_composition::utility_row()
        .child(bind(MONO, CompactButton, Some("mono")))
        .child(bind(DC_REMOVE, CompactButton, Some("dc")))
        .child(bind(MUTE, CompactButton, Some("mute")));
    let bass_toggle = bind(BASS_MONO, CompactButton, Some("bass mono"));
    let cutoff = bind(BASS_MONO_CUTOFF, InlineValue, Some("bass mono cutoff"));
    let mode_enabled = enabled(MID_SIDE_ENABLED);
    let menu = move |view: &mut EditorView,
                     event: &MouseDownEvent,
                     window: &mut gpui::Window,
                     cx: &mut Context<EditorView>| {
        cx.stop_propagation();
        view.open_utility_mode_context_menu(
            event.position,
            device,
            mode_enabled,
            mid_side,
            window,
            cx,
        );
    };
    let dial = div()
        .id(("utility-width-dial", device.value()))
        .debug_selector(|| format!("utility-width-dial-{}", device.value()))
        .relative()
        .w(px(44.0))
        .h(px(87.0))
        .child(first)
        .when(mode_enabled, |dial| {
            dial.on_mouse_down(MouseButton::Right, cx.listener(menu))
                .child(
                    div()
                        .id(("utility-mode", device.value()))
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(21.0))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, cx.listener(menu))
                        .child(
                            div()
                                .absolute()
                                .right_0()
                                .top(px(6.0))
                                .text_size(px(8.0))
                                .text_color(rgb(super::control_style(active_theme).muted))
                                .child(theme::text("⌄")),
                        ),
                )
        })
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control(if mid_side {
                    "mid/side"
                } else {
                    "stereo width"
                }),
                description: "click the label or right-click to switch width and mid/side".into(),
            })
            .into()
        });
    let dials = [div().child(dial), balance, gain];
    let initial = match (bass_value, cutoff_value, audition_value) {
        (
            Some(ParameterValue::Bool(bass)),
            Some(ParameterValue::Float(hz)),
            Some(ParameterValue::Bool(listen)),
        ) if enabled(BASS_MONO) && enabled(BASS_MONO_CUTOFF) && enabled(BASS_MONO_AUDITION) => {
            Some(audition::Settings { bass, hz, listen })
        }
        _ => None,
    };
    let bass = crate::device_composition::utility_row()
        .child(bass_toggle)
        .child(
            div()
                .id(("utility-cutoff", device.value()))
                .tooltip(|_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text("bass mono cutoff"),
                    })
                    .into()
                })
                .child(cutoff),
        )
        .child(audition::button(view, cx, device, initial));
    crate::device_composition::utility(active_theme, channels, dials, switches, bass)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

pub(super) mod audition;

fn control(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    identity: DeviceControlIdentity,
    parameter: Option<&NativeDeviceParameterView>,
    presentation: ControlPresentation,
    label: Option<&'static str>,
) -> Div {
    if let Some(parameter) = parameter {
        parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            parameter,
            presentation,
            super::ControlText {
                label,
                codec: match parameter.descriptor.id {
                    WIDTH => Some(NumericDisplayCodec::Percent),
                    BALANCE => Some(NumericDisplayCodec::Balance),
                    MID_SIDE_BALANCE => Some(NumericDisplayCodec::MidSide),
                    BASS_MONO_CUTOFF => Some(NumericDisplayCodec::Hertz),
                    _ => None,
                },
            },
        )
    } else {
        div()
            .h(px(18.0))
            .text_size(px(8.0))
            .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Primary)))
            .child(theme::text("unsupported"))
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::NumericDisplayCodec;
    use hex_widgets::{NumericScale, NumericSpec};

    fn spec(min: f64, max: f64, default: f64, codec: NumericDisplayCodec) -> NumericSpec {
        codec.apply(
            NumericSpec::new(min, max, default, NumericScale::Linear, 2, None::<&str>)
                .expect("valid numeric spec"),
        )
    }

    #[test]
    fn utility_readout_codecs_format_and_parse_domain_values() {
        let width = spec(0.0, 4.0, 1.0, NumericDisplayCodec::Percent);
        assert_eq!(width.format(1.0), Ok("100%".to_owned()));
        assert_eq!(width.format(0.0), Ok("0%".to_owned()));
        assert_eq!(width.format(4.0), Ok("400%".to_owned()));
        assert_eq!(width.parse("100%"), Ok(1.0));
        assert_eq!(width.parse("0"), Ok(0.0));
        assert!(width.parse("-1%").is_err());
        assert!(width.parse("401%").is_err());
        assert!(width.parse("NaN").is_err());
        assert!(width.parse("inf").is_err());

        let balance = spec(-1.0, 1.0, 0.0, NumericDisplayCodec::Balance);
        assert_eq!(balance.format(0.0), Ok("c".to_owned()));
        assert_eq!(balance.format(-0.35), Ok("35 l".to_owned()));
        assert_eq!(balance.format(0.35), Ok("35 r".to_owned()));
        assert_eq!(balance.parse("c"), Ok(0.0));
        assert_eq!(balance.parse("100 l"), Ok(-1.0));
        assert_eq!(balance.parse("r"), Ok(1.0));
        assert!(balance.parse("101 r").is_err());
        assert!(balance.parse("NaN l").is_err());

        let mid_side = spec(-1.0, 1.0, 0.0, NumericDisplayCodec::MidSide);
        assert_eq!(mid_side.format(0.0), Ok("0".to_owned()));
        assert_eq!(mid_side.format(-0.4), Ok("40 m".to_owned()));
        assert_eq!(mid_side.format(0.4), Ok("40 s".to_owned()));
        assert_eq!(mid_side.parse("40 m"), Ok(-0.4));
        assert_eq!(mid_side.parse("100 s"), Ok(1.0));
        assert!(mid_side.parse("101 s").is_err());

        let cutoff = spec(50.0, 500.0, 200.0, NumericDisplayCodec::Hertz);
        assert_eq!(cutoff.format(200.0), Ok("200 hz".to_owned()));
        assert_eq!(cutoff.format(50.0), Ok("50 hz".to_owned()));
        assert_eq!(cutoff.parse("500 hz"), Ok(500.0));
        assert!(cutoff.parse("49 hz").is_err());
        assert!(cutoff.parse("inf hz").is_err());
    }
}
