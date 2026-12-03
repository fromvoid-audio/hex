//! Ableton-style vertical mixer fader presentation and dB-aligned travel scale.
//!
//! Keeps the triangular fader thumb aligned to the shared Console dB meter ticks
//! (`+6, 0, -6, -12, -18, -24, -30, -36, -42, -48, -54, -60 dB`) and tracks 1:1
//! against the measured vertical rail height when faders are resized.
use super::*;
use gpui::{PathBuilder, point};

/// Default width of a `MixerFader` numeric control in logical pixels.
pub const MIXER_FADER_WIDTH: f32 = 46.0;
const FADER_RAIL_WIDTH: f32 = 18.0;
const FADER_TRAVEL_INSET: f32 = 5.0;

const REFERENCE_HEIGHT: f64 = 1080.0;
const FLOOR_DB: f64 = -70.0;
const FLOOR_FRACTION: f64 = 0.015;
const FLOOR_AMPLITUDE: f64 = 0.000_316_227_766_016_838; // 10^(-70/20)
const MIN_TICK_DB: f64 = -60.0;

// Piecewise dB ticks matching `hex_ui_model::track_meter_scale::TICKS` above -60 dB.
const TICKS: [(f64, f64); 12] = [
    (-60.0, 61.0 / REFERENCE_HEIGHT),
    (-54.0, 121.0 / REFERENCE_HEIGHT),
    (-48.0, 185.0 / REFERENCE_HEIGHT),
    (-42.0, 257.0 / REFERENCE_HEIGHT),
    (-36.0, 337.0 / REFERENCE_HEIGHT),
    (-30.0, 433.0 / REFERENCE_HEIGHT),
    (-24.0, 540.0 / REFERENCE_HEIGHT),
    (-18.0, 647.0 / REFERENCE_HEIGHT),
    (-12.0, 755.0 / REFERENCE_HEIGHT),
    (-6.0, 863.0 / REFERENCE_HEIGHT),
    (0.0, 969.0 / REFERENCE_HEIGHT),
    (6.020_599_913_279_624, 1.0), // 20 * log10(2.0)
];

fn uses_mixer_db_curve(spec: &NumericSpec) -> bool {
    let (min, max) = spec.bounds();
    spec.scale() == crate::NumericScale::LinearAmplitudeDecibels
        && min == 0.0
        && (max - 2.0).abs() <= 1e-4
}

pub(super) fn fader_position_for_value(spec: &NumericSpec, value: f64) -> f64 {
    if !uses_mixer_db_curve(spec) {
        return spec.to_normalized(value).unwrap_or(0.0);
    }
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    let max = spec.max();
    if value >= max {
        return 1.0;
    }
    if value <= FLOOR_AMPLITUDE {
        return FLOOR_FRACTION * (value / FLOOR_AMPLITUDE);
    }
    let db = 20.0 * value.log10();
    if db <= MIN_TICK_DB {
        let step = ((db - FLOOR_DB) / (MIN_TICK_DB - FLOOR_DB)).clamp(0.0, 1.0);
        return FLOOR_FRACTION + step * (TICKS[0].1 - FLOOR_FRACTION);
    }
    for (&(low_db, low_pos), &(high_db, high_pos)) in TICKS.iter().zip(&TICKS[1..]) {
        if db <= high_db {
            let step = ((db - low_db) / (high_db - low_db)).clamp(0.0, 1.0);
            return low_pos + step * (high_pos - low_pos);
        }
    }
    1.0
}

pub(super) fn value_for_fader_position(
    spec: &NumericSpec,
    position: f64,
) -> Result<f64, NumericError> {
    if !position.is_finite() {
        return Err(NumericError::InvalidValue);
    }
    let pos = position.clamp(0.0, 1.0);
    if !uses_mixer_db_curve(spec) {
        return spec.from_normalized(pos);
    }
    if pos <= 0.0 {
        return Ok(spec.min());
    }
    if pos >= 1.0 {
        return Ok(spec.max());
    }
    let amplitude = if pos <= FLOOR_FRACTION {
        (pos / FLOOR_FRACTION) * FLOOR_AMPLITUDE
    } else if pos <= TICKS[0].1 {
        let step = (pos - FLOOR_FRACTION) / (TICKS[0].1 - FLOOR_FRACTION);
        let db = FLOOR_DB + step * (MIN_TICK_DB - FLOOR_DB);
        10.0_f64.powf(db / 20.0)
    } else {
        let mut amp = spec.max();
        for (&(low_db, low_pos), &(high_db, high_pos)) in TICKS.iter().zip(&TICKS[1..]) {
            if pos <= high_pos {
                let step = ((pos - low_pos) / (high_pos - low_pos)).clamp(0.0, 1.0);
                let db = low_db + step * (high_db - low_db);
                amp = 10.0_f64.powf(db / 20.0);
                break;
            }
        }
        amp
    };
    spec.validate(amplitude.clamp(spec.min(), spec.max()))
}

impl NumericControl {
    pub(super) fn mixer_fader(
        &self,
        text: NumericTextElement,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let style = self.style;
        let enabled = self.availability.painted_enabled();
        let active = self.press.is_some();
        let width = self.inline_value_width.unwrap_or(MIXER_FADER_WIDTH);
        let pos = fader_position_for_value(&self.spec, self.draft) as f32;
        let unity_pos = fader_position_for_value(&self.spec, self.spec.default()) as f32;
        let rail_id = format!("{}-slider", self.id);
        let handle_id = format!("{}-slider-thumb", self.id);
        let travel_cell = Rc::clone(&self.fader_travel_px);
        let readout = super::render::value_field_sized(
            self.id.clone(),
            text,
            super::render::ValueFieldPresentation {
                invalid: self.invalid_text,
                editing: self.editing.is_editing(),
                enabled,
                style: ControlStyle {
                    font_size: 9.0,
                    ..style
                },
                width: px(width),
                height: px(16.0),
            },
            self.value_mouse_down_listener(cx),
        )
        .rounded(px(2.0))
        .bg(rgb(style.background))
        .border_color(rgb(if self.invalid_text {
            style.invalid
        } else {
            style.border
        }));

        let fader_track = div()
            .debug_selector(move || rail_id.clone())
            .w(px(FADER_RAIL_WIDTH))
            .h_full()
            .flex_shrink_0()
            .py(px(FADER_TRAVEL_INSET))
            .cursor(if enabled {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|control, event, window, cx| {
                    cx.stop_propagation();
                    control.text_mouse = None;
                    control.text_click.clear();
                    control.begin_press(PressTarget::Fader, event, window, cx);
                    control.focus.focus(window);
                }),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                let h = f32::from(bounds.size.height);
                                if h.is_finite() && h > 0.0 {
                                    travel_cell.set(h);
                                }
                            },
                            |_, _, _, _| (),
                        )
                        .absolute()
                        .inset_0(),
                    )
                    // Recessed vertical slot groove aligned beside the meter.
                    .child(
                        div()
                            .absolute()
                            .left(px(13.0))
                            .top_0()
                            .bottom_0()
                            .w(px(3.0))
                            .bg(rgb(style.rail))
                            .border_1()
                            .border_color(rgb(style.border)),
                    )
                    // Subtle unity (0 dB / default) reference tick across the groove.
                    .child(
                        div()
                            .absolute()
                            .left(px(11.0))
                            .bottom(relative(unity_pos))
                            .w(px(7.0))
                            .h(px(1.0))
                            .bg(rgb(style.muted)),
                    )
                    // Ableton-style right-pointing triangular fader thumb (`▶`).
                    .child(
                        div()
                            .debug_selector(move || handle_id.clone())
                            .absolute()
                            .left(px(1.0))
                            .bottom(relative(pos))
                            .mb(px(-5.0))
                            .w(px(12.0))
                            .h(px(10.0))
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, _, window, _| {
                                        let tip = point(bounds.right(), bounds.center().y);
                                        let top_left =
                                            point(bounds.left() + px(1.0), bounds.top() + px(0.5));
                                        let bot_left = point(
                                            bounds.left() + px(1.0),
                                            bounds.bottom() - px(0.5),
                                        );
                                        let mut fill = PathBuilder::fill();
                                        fill.move_to(top_left);
                                        fill.line_to(tip);
                                        fill.line_to(bot_left);
                                        fill.close();
                                        if let Ok(path) = fill.build() {
                                            window.paint_path(
                                                path,
                                                rgb(if !enabled {
                                                    style.muted
                                                } else if active {
                                                    style.accent
                                                } else {
                                                    style.text
                                                }),
                                            );
                                        }
                                        let mut edge = PathBuilder::stroke(px(1.0));
                                        edge.move_to(top_left);
                                        edge.line_to(tip);
                                        edge.line_to(bot_left);
                                        edge.line_to(top_left);
                                        if let Ok(path) = edge.build() {
                                            window.paint_path(path, rgb(style.background));
                                        }
                                    },
                                )
                                .size_full(),
                            ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .w(px(width))
            .h_full()
            .gap(px(2.0))
            .child(readout)
            .child(
                div()
                    .flex_1()
                    .min_h(px(24.0))
                    .w_full()
                    .flex()
                    .justify_end()
                    .child(fader_track),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NumericScale, NumericSpec};

    #[test]
    fn mixer_fader_scale_matches_meter_ticks_and_round_trips() {
        let spec = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        )
        .unwrap();
        assert_eq!(fader_position_for_value(&spec, 0.0), 0.0);
        assert_eq!(fader_position_for_value(&spec, 2.0), 1.0);
        // Unity (0 dB) sits at the exact Ableton/hex meter unity mark (969/1080).
        assert!((fader_position_for_value(&spec, 1.0) - 969.0 / 1080.0).abs() < 1e-6);
        // -24 dB sits at the exact midpoint (0.5).
        let neg24 = 10.0_f64.powf(-24.0 / 20.0);
        assert!((fader_position_for_value(&spec, neg24) - 0.5).abs() < 1e-6);
        // -60 dB sits at 61/1080.
        assert!((fader_position_for_value(&spec, 0.001) - 61.0 / 1080.0).abs() < 1e-6);

        // Monotonicity and round-trip invertibility across the entire travel span.
        let mut prev = -1.0_f64;
        for step in 0..=100 {
            let pos = step as f64 / 100.0;
            let amp = value_for_fader_position(&spec, pos).unwrap();
            assert!(amp >= prev, "non-monotonic at pos={pos}: {amp} < {prev}");
            prev = amp;
            let back = fader_position_for_value(&spec, amp);
            assert!(
                (back - pos).abs() < 1e-5,
                "round trip failed at pos={pos}: amp={amp}, back={back}"
            );
        }
    }

    #[gpui::test]
    fn mixer_fader_tracks_resized_height_resets_on_double_click_and_switches_presentation(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{
            AppContext, Modifiers, MouseButton, Render, VisualTestContext, Window, point, size,
        };
        struct Host {
            control: Entity<NumericControl>,
            height: f32,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(120.0))
                    .h(px(self.height))
                    .child(self.control.clone())
            }
        }
        let spec = NumericSpec::new(
            0.0,
            2.0,
            1.0,
            crate::NumericScale::LinearAmplitudeDecibels,
            1,
            Some("db"),
        )
        .unwrap();
        let style = crate::ControlStyle {
            background: 0x16161a,
            surface: 0x202026,
            raised: 0x2a2a32,
            rail: 0x121216,
            border: 0x3b3b44,
            text: 0xe6e6eb,
            muted: 0x8e8e98,
            accent: 0xffa040,
            accent_text: 0x16161a,
            numeric_fill: 0x4b6a88,
            hover_text: 0xffffff,
            focus_marker: 0xe6e6eb,
            dial_rail: 0x45454e,
            hover: 0x34343e,
            selection: 0x385878,
            invalid: 0xe34b4b,
            font_size: 10.0,
            text_case: crate::TextCase::Lowercase,
        };
        let config = NumericControlConfig::new(
            "mix-vol",
            "volume",
            NumericControlPresentation::MixerFader,
            spec,
            1.0,
            style,
        )
        .unwrap();
        let control = cx.new(|cx| NumericControl::from_config(cx, config));
        let handle = cx.add_window(|_, _| Host {
            control: control.clone(),
            height: 200.0,
        });
        let host = handle.root(cx).unwrap();
        let mut visual = VisualTestContext::from_window(*handle, cx);
        visual.simulate_resize(size(px(120.0), px(360.0)));
        visual.run_until_parked();

        let rail_short = visual.debug_bounds("mix-vol-slider").unwrap();
        let thumb_unity = visual.debug_bounds("mix-vol-slider-thumb").unwrap();
        // At 0 dB (unity), the thumb sits near the top (~89.7% up the rail).
        assert!(thumb_unity.center().y < rail_short.center().y);

        // Dragging down lowers gain.
        let start = rail_short.center();
        let end = point(start.x, start.y + px(40.0));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let lowered = control.read_with(&visual, |c, _| c.value());
        assert!(lowered < 0.9, "expected lowered gain, got {lowered}");

        // Double-click on the fader rail resets to default (1.0 = 0 dB).
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: start,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(start, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(control.read_with(&visual, |c, _| c.value()), 1.0);

        // Resizing the host taller increases the fader rail height and travel.
        host.update(&mut visual, |h, cx| {
            h.height = 340.0;
            cx.notify();
        });
        visual.run_until_parked();
        let rail_tall = visual.debug_bounds("mix-vol-slider").unwrap();
        assert!(rail_tall.size.height > rail_short.size.height + px(100.0));

        // Runtime presentation switch retains value without recreating entity.
        control.update(&mut visual, |c, cx| {
            c.set_presentation(NumericControlPresentation::FilledSlider, cx);
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("mix-vol-slider").is_some());
        assert!(visual.debug_bounds("mix-vol-slider-thumb").is_none());
        assert_eq!(control.read_with(&visual, |c, _| c.value()), 1.0);
    }
}
