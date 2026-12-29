//! Ballistics for the visible instrument. The peak and lamps survive extra
//! layout passes between two audio blocks without re-reading the endpoint.
use crate::theme;
use gpui::{Context, PathBuilder, Window, canvas, div, point, prelude::*, px, rgb};
use std::time::Instant;

#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub(in crate::editor::device_panel) struct Meter {
    last: Option<Instant>,
    needle: f32,
    peak: f32,
    fade: f32,
    soft: f32,
    over: f32,
}

impl Meter {
    pub(in crate::editor::device_panel) fn record(
        &mut self,
        now: Instant,
        playing: bool,
        reading: hex_engine::DynamicsMeter,
        output: [f32; 2],
    ) -> bool {
        let mut previous = *self;
        if !playing {
            *self = Self::default();
            return previous != *self;
        }
        let dt = self.last.map_or(1. / 60., |time| {
            now.saturating_duration_since(time).as_secs_f32()
        });
        previous.last = Some(now);
        self.last = Some(now);
        let reduction = reading.reduction_db[0];
        let db = if reduction.is_finite() {
            reduction.clamp(0., 70.)
        } else {
            0.
        };
        let time = if db > self.needle { 0.032 } else { 0.155 };
        self.needle += (db - self.needle) * (-(-dt / time).exp_m1());
        if self.needle < 0.005 && db == 0. {
            self.needle = 0.;
        }
        self.fade = (self.fade - dt / 1.1).max(0.);
        if self.fade == 0. {
            self.peak = 0.;
        }
        if db > 0. && db >= self.peak {
            self.peak = db;
            self.fade = 1.;
        }
        let lamp = |was: f32, on| if on { 1. } else { (was - dt / 0.33).max(0.) };
        self.soft = lamp(self.soft, reading.clipped);
        self.over = lamp(self.over, output[0].max(output[1]) >= 1.);
        previous != *self
    }
}

const ARC: f32 = 1.10;
fn angle(db: f32) -> f32 {
    ARC * (1. - 2. * (db / 3.).ln_1p() / (70.0_f32 / 3.).ln_1p())
}

const TICKS: [u8; 9] = [0, 1, 2, 4, 7, 12, 20, 40, 70];
const CENTER: f32 = 99.;
const PIVOT: f32 = 98.;
fn position(theta: f32, radius: f32) -> (f32, f32) {
    (CENTER + radius * theta.sin(), PIVOT - radius * theta.cos())
}

impl gpui::Render for Meter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = theme::ActiveTheme::get(cx);
        let style = theme::device_style(active, theme::DeviceStyleRole::Display);
        let peak_color = theme::color_in(active, theme::PaletteRole::WarmAccent);
        let warning = theme::meter_colors(active).clipping;
        let meter = *self;
        let scale = div()
            .flex_shrink_0()
            .w(px(CENTER * 2.))
            .h(px(101.))
            .relative()
            .text_size(px(10.))
            .line_height(px(11.))
            .text_color(rgb(style.muted))
            .children(TICKS.map(|n| {
                let (x, y) = position(angle(f32::from(n)), 92.);
                div()
                    .absolute()
                    .left(px(x - 9.))
                    .top(px(y - 5.))
                    .w(px(18.))
                    .text_center()
                    .child(theme::text(n.to_string()))
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let at = |theta, radius| {
                            let (x, y) = position(theta, radius);
                            point(bounds.left() + px(x), bounds.top() + px(y))
                        };
                        let mut rail = PathBuilder::stroke(px(1.));
                        rail.move_to(at(-ARC, 82.));
                        for n in 1..=64 {
                            rail.line_to(at(ARC * (n as f32 / 32. - 1.), 82.));
                        }
                        for n in TICKS {
                            let theta = angle(f32::from(n));
                            rail.move_to(at(theta, 82.));
                            rail.line_to(at(theta, 75.));
                        }
                        if let Ok(path) = rail.build() {
                            window.paint_path(path, rgb(style.muted));
                        }
                        for (db, lo, hi, width, color, alpha) in [
                            (meter.peak, 69., 83., 3., peak_color, meter.fade),
                            (meter.needle, 0., 80., 2., style.accent, 1.),
                        ] {
                            if alpha == 0. {
                                continue;
                            }
                            let mut line = PathBuilder::stroke(px(width));
                            line.move_to(at(angle(db), lo));
                            line.line_to(at(angle(db), hi));
                            if let Ok(path) = line.build() {
                                window
                                    .paint_path(path, gpui::Hsla::from(rgb(color)).opacity(alpha));
                            }
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );
        let indicator = |text: &'static str, brightness: f32, color| {
            let tint = if brightness > 0. { color } else { style.muted };
            div()
                .text_color(rgb(tint))
                .opacity(if brightness > 0. {
                    0.5 + 0.5 * brightness
                } else {
                    1.
                })
                .child(theme::text(text))
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_between()
            .child(scale)
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_between()
                    .px(px(6.))
                    .text_size(px(10.))
                    .line_height(px(13.))
                    .child(indicator("soft", meter.soft, peak_color))
                    .child(
                        div()
                            .text_color(rgb(style.accent))
                            .child(theme::text(format!("{:.1} db gr", meter.needle))),
                    )
                    .child(indicator("over", meter.over, warning)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn needle_follows_the_committed_reduction_and_the_marker_fades_independently() {
        let start = Instant::now();
        let mut meter = Meter::default();
        let hit = hex_engine::DynamicsMeter {
            reduction_db: [12.; 2],
            clipped: true,
            ..Default::default()
        };
        let silence = hex_engine::DynamicsMeter::default();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(meter.record(start, true, hit, [0.95; 2]));
        assert!(meter.needle > 0. && meter.needle < 12.);
        assert_eq!(meter.peak, 12.);
        assert!(meter.soft > 0. && meter.over == 0.);
        meter.record(at(100), true, hit, [0.5; 2]);
        assert!(meter.needle > 11. && meter.needle <= 12.);
        meter.record(at(600), true, silence, [0., 1.1]);
        assert!(meter.needle < 1. && meter.peak == 12.);
        assert!(meter.fade > 0. && meter.fade < 1.);
        assert!(meter.soft == 0. && meter.over > 0.);
        meter.record(at(1800), true, silence, [0.; 2]);
        assert_eq!(
            (meter.needle, meter.peak, meter.fade, meter.over),
            (0., 0., 0., 0.)
        );
        assert!(!meter.record(at(1820), true, silence, [0.; 2]));
        meter.record(at(1840), true, hit, [1.3; 2]);
        assert!(meter.record(at(1860), false, hit, [1.3; 2]));
        assert_eq!(meter, Meter::default());
    }

    #[test]
    fn scale_gives_small_changes_space_and_keeps_the_whole_range_visible() {
        assert!((angle(0.) - ARC).abs() < 0.001);
        assert!((angle(70.) + ARC).abs() < 0.001);
        assert!(angle(0.) - angle(1.) > angle(20.) - angle(21.));
        for n in 0..70 {
            assert!(angle(n as f32) > angle(n as f32 + 1.));
        }
    }
}
