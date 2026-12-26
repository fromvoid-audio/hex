//! Drum Bus keeps measured peaks separate from the normalized bass preview.
use super::*;
use crate::device_composition::{body, dense_rail};
use hex_lattice_contract::ParameterId;
use numeric_display::NumericDisplayCodec;

const SIDE: f32 = 2. * hex_widgets::COMPACT_DIAL_WIDTH + 4.;
const CENTER: f32 = 4. * hex_widgets::COMPACT_DIAL_WIDTH;
pub(super) const WIDTH: f32 = 2. * SIDE
    + CENTER
    + 2. * (hex_widgets::DEVICE_LAYOUT_GUTTER
        + hex_widgets::DEVICE_BODY_INSET
        + hex_widgets::DEVICE_FRAME_BORDER_WIDTH);

const TUNE: ParameterId = ParameterId::from_static(10);
const SNAP: ParameterId = ParameterId::from_static(11);
const DECAY: ParameterId = ParameterId::from_static(12);
const PREVIEW_MS: f64 = 150.;

#[derive(Debug, PartialEq)]
struct Resonance {
    pitch: String,
    points: [[f32; 2]; 241],
}

/// Free decay of the resonator before saturation and gain. Like the processor,
/// interpolate in Hz toward the nearest equal-tempered note. A fixed scale
/// keeps pitch and the 60 dB decay time comparable even with Bass at zero.
fn resonance(tune: f32, snap: f32, decay: f32) -> Resonance {
    let tune = f64::from(tune);
    let note = (12. * (tune / 440.).log2()).round();
    let target = 440. * (note / 12.).exp2();
    let hz = tune + (target - tune) * f64::from(snap) / 100.;
    let pitch = note_name((69. + note) as u8);
    let cents = (1200. * (hz / target).log2()).round() as i32;
    let pitch = if cents == 0 {
        pitch
    } else {
        format!("{pitch} {cents:+}c")
    };
    let points = std::array::from_fn(|i| {
        let x = i as f64 / 240.;
        let ms = x * PREVIEW_MS;
        let level = 10_f64.powf(-3. * ms / f64::from(decay));
        let wave = (std::f64::consts::TAU * hz * ms / 1000.).cos();
        [x as f32, (0.5 + 0.46 * level * wave) as f32]
    });
    Resonance { pitch, points }
}

fn displayed_resonance(
    view: &mut EditorView,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Option<Resonance> {
    let mut value = |parameter| {
        let row = metadata
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)?;
        match effective_parameter_value(view, ParameterKey { device, parameter }, row.value) {
            ParameterValue::Float(v) => Some(v),
            _ => None,
        }
    };
    Some(resonance(value(TUNE)?, value(SNAP)?, value(DECAY)?))
}

fn bass_preview(
    view: &mut EditorView,
    active: theme::ActiveTheme,
    device: DeviceId,
    metadata: &NativeDeviceView,
) -> Div {
    let mut style = theme::device_style(active, theme::DeviceStyleRole::Display);
    style.accent = automation_tint::graph_accent(
        active,
        view,
        automation_tint::native_device(view, device, NativeDeviceClass::Effect),
        [TUNE, SNAP, DECAY],
    )
    .unwrap_or_else(|| active.color(theme::PaletteRole::WarmAccent));
    let (pitch, plot) = displayed_resonance(view, device, metadata)
        .map(|p| {
            (
                p.pitch,
                hex_widgets::curve_plot(p.points, style, CurvePlotGrid::Centered),
            )
        })
        .unwrap_or_default();
    div()
        .flex()
        .flex_col()
        .w(px(236.))
        .text_size(px(9.))
        .child(
            div()
                .flex()
                .justify_between()
                .text_color(rgb(style.accent))
                .child(theme::text("bass preview"))
                .child(div().text_color(rgb(style.text)).child(theme::text(pitch)))
                .child(
                    div()
                        .text_color(rgb(style.muted))
                        .child(theme::text(format!("{PREVIEW_MS} ms"))),
                ),
        )
        .child(
            div()
                .debug_selector(move || format!("drum-bus-resonance-{}", device.value()))
                .w_full()
                .h(px(40.))
                .children(plot),
        )
}

pub(super) fn render(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    metadata: &NativeDeviceView,
    identity: DeviceControlIdentity,
) -> Stateful<Div> {
    let active = theme::ActiveTheme::get(cx);
    let style = theme::device_style(active, theme::DeviceStyleRole::Layout);
    let scope = device_meter::scope_view(view, device, cx);
    let preview = bass_preview(view, active, device, metadata);
    let row = || div().flex().items_center().justify_between().w_full();
    let mut control = |id: u32| {
        let Some(p) = metadata
            .parameters
            .iter()
            .find(|p| p.descriptor.id.value() == id)
        else {
            return div().child(theme::text("unavailable"));
        };
        let codec = match id {
            1 | 16 => NumericDisplayCodec::Unscaled(" db"),
            6 | 10 => NumericDisplayCodec::Hertz,
            12 => NumericDisplayCodec::Unscaled(" ms"),
            _ => NumericDisplayCodec::Unscaled("%"),
        };
        let slider = matches!(id, 4 | 6 | 13 | 14);
        let label = match id {
            11 => Some("note snap"),
            13 => Some("bass solo"),
            _ => None,
        };
        let bound = parameter_control_with_presentation(
            view,
            cx,
            device,
            identity,
            p,
            if slider {
                ControlPresentation::FilledSlider
            } else {
                ControlPresentation::CompactDial
            },
            ControlText {
                label,
                codec: Some(codec),
            },
        );
        if slider {
            row()
                .px(px(5.))
                .text_size(px(9.))
                .text_color(rgb(style.text))
                .child(
                    label
                        .map(theme::text)
                        .unwrap_or_else(|| theme::text(p.descriptor.label)),
                )
                .child(bound)
        } else {
            bound
        }
    };
    let section = |title: &'static str| {
        div().flex().flex_col().justify_between().w_full().child(
            row()
                .px(px(5.))
                .gap(px(5.))
                .h(px(14.))
                .text_size(px(10.))
                .text_color(rgb(style.text))
                .child(theme::text(title))
                .child(div().flex_1().h(px(1.)).bg(rgb(style.surface))),
        )
    };
    let side = |top: Div, bottom: Div| {
        dense_rail(
            active,
            div()
                .flex()
                .flex_col()
                .justify_between()
                .h_full()
                .child(top.h(px(68.)))
                .child(bottom.h(px(118.))),
        )
        .w(px(SIDE))
        .flex_shrink_0()
    };
    let left = side(
        section("input").child(row().child(control(1)).child(control(2))),
        section("saturation")
            .child(row().child(control(3)).child(control(5)))
            .child(control(4))
            .child(control(6)),
    );
    let center = div()
        .flex()
        .flex_col()
        .items_center()
        .justify_between()
        .w(px(CENTER))
        .h_full()
        .flex_shrink_0()
        .children(scope)
        .child(preview)
        .child(
            row()
                .child(control(9))
                .child(control(10))
                .child(control(11))
                .child(control(12)),
        );
    let right = side(
        section("punch").child(row().child(control(7)).child(control(8))),
        section("monitor")
            .child(control(13))
            .child(control(14))
            .child(row().child(control(15)).child(control(16))),
    );
    body(active)
        .py(px(3.))
        .child(left)
        .child(center)
        .child(right)
        .id(ElementId::Name(
            format!("device-body-{}", device.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", device.value()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_shows_pitch_snap_and_the_resonator_decay_time() {
        // 54 Hz is nearest to A at 55 Hz, so half snap should show 54.5 Hz.
        assert_eq!(resonance(54., 0., 300.).pitch, "a0 -32c");
        assert_eq!(resonance(54., 50., 300.).pitch, "a0 -16c");
        assert_eq!(resonance(54., 100., 300.).pitch, "a0");
        assert_eq!(resonance(55.5, 0., 300.).pitch, "a0 +16c");
        assert_eq!(resonance(54., 50., 300.), resonance(54.5, 0., 300.));
        assert_eq!(resonance(54., 100., 300.), resonance(55., 0., 300.));
        let trace = resonance(40., 0., 150.).points;
        // Six cycles at 40 Hz in 150 ms. At T60 only 1/1000 of the peak remains.
        assert!((trace[20][1] - (0.5 - 0.46 * 10_f32.powf(-0.25))).abs() < 1e-6);
        assert!((trace[240][1] - 0.50046).abs() < 1e-6);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn preview_reads_the_automated_tune_without_editing_the_setting(cx: &mut gpui::TestAppContext) {
        use hex_project::{
            AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
            TrackCommand, TrackDeviceSlot,
        };
        let mut fixture = crate::editor::worker_ui_fixture::open_with_setup(
            cx,
            false,
            false,
            None,
            false,
            |edit| {
                let project = edit(Command::from(TrackCommand::InsertTrackWithDevice {
                    name: "drums".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Effect,
                    state: hex_engine::default_native_device_state(hex_devices::drum_bus::TYPE_ID)
                        .unwrap(),
                }));
                let device = project.tracks()[0].devices()[0].id();
                assert!(!hex_engine::project_device_modulation_target_supported(
                    &project, device, TUNE
                ));
                edit(Command::from(AutomationCommand::ReplaceDeviceAutomation {
                    device,
                    parameter: TUNE,
                    points: vec![AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: AutomationValue::new(0.5).unwrap(),
                        outgoing: AutomationInterpolation::Step,
                    }],
                }));
                edit(Command::from(TrackCommand::SetLoopRegion {
                    start: 0,
                    end: 96_000,
                    enabled: true,
                }));
            },
        );
        let editor = fixture.editor.clone();
        let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
        visual.simulate_resize(gpui::size(px(1500.), px(650.)));
        let (device, metadata) = editor.update(cx, |view, cx| {
            let track = &view.state.as_ref().unwrap().project.tracks()[0];
            let effect = &track.devices()[0];
            let metadata = hex_engine::native_device_view(effect.state()).unwrap();
            let device = effect.id();
            view.selected_track = Some(track.id());
            view.device_panel.active = true;
            view.audio_detail.clip_view_open = true;
            cx.notify();
            (device, metadata)
        });
        cx.run_until_parked();
        editor.update(cx, |view, _| {
            assert_eq!(
                displayed_resonance(view, device, &metadata),
                Some(resonance(55., 0., 300.))
            );
            view.queue_audio_command(hex_engine::PlaybackCommand::PlayFrom(0));
        });
        fixture.backend.render(&mut [[0.; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
            cx.notify();
        });
        cx.run_until_parked();
        editor.update(cx, |view, _| {
            assert_eq!(
                displayed_resonance(view, device, &metadata),
                Some(resonance(72.5, 0., 300.))
            );
            let saved = view.state.as_ref().unwrap().project.device(device).unwrap();
            assert_eq!(
                hex_engine::native_device_parameter(saved.state(), TUNE).unwrap(),
                ParameterValue::Float(55.)
            );
        });
        fixture.finish(cx);
    }
}
