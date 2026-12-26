//! Draw only the moving detector and signed gain spans on playback ticks.
use super::{ROW, position};
use gpui::{div, prelude::*, px, rgb};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::editor::device_panel) struct Meters {
    bands: [Option<Sample>; 3],
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    input: f32,
    output: f32,
    at: Instant,
}

impl Meters {
    pub(in crate::editor::device_panel) fn record(
        &mut self,
        now: Instant,
        playing: bool,
        readings: [(f32, f32); 3],
    ) -> bool {
        let before = self.bands;
        for (band, (level, gain)) in self.bands.iter_mut().zip(readings) {
            if !playing {
                *band = None;
            } else if level > 0.0001 {
                let db = 20. * level.log10();
                *band = Some(Sample {
                    input: position(db),
                    output: position(db + gain),
                    at: now,
                });
            } else if band.is_some_and(|old| {
                now.saturating_duration_since(old.at) >= Duration::from_millis(45)
            }) {
                // Layout may drain twice between callbacks. Briefly retain a hit,
                // but never leave a stationary needle when the signal disappears.
                *band = None;
            }
        }
        self.bands != before
    }
}

impl gpui::Render for Meters {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let style = crate::theme::device_style(
            crate::theme::ActiveTheme::get(cx),
            crate::theme::DeviceStyleRole::Display,
        );
        let mut layer = div().absolute().inset_0();
        for (row, band) in self.bands.iter().rev().enumerate() {
            let Some(sample) = band else { continue };
            let y = ROW * row as f32 + ROW * 0.5 + 9.;
            let x = sample.input * super::LANE;
            let end = sample.output * super::LANE;
            let bar = |left, width, height, color| {
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(y - height * 0.5))
                    .w(px(width))
                    .h(px(height))
                    .bg(rgb(color))
            };
            layer = layer
                .child(bar(0., x, 1.5, style.muted))
                .child(bar(x.min(end), (end - x).abs(), 4., style.accent))
                .child(bar(
                    (x - 1.).clamp(0., super::LANE - 2.),
                    2.,
                    12.,
                    style.text,
                ));
        }
        layer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detector_marks_signed_gain_on_the_same_db_scale_and_clears_on_stop() {
        let mut meters = Meters::default();
        let now = Instant::now();
        let signal = [(0.1, -8.), (0., 0.), (0.001, 16.)];
        assert!(meters.record(now, true, signal));
        let [Some(low), None, Some(high)] = meters.bands else {
            panic!("independent band readings")
        };
        assert!((low.input - 0.75).abs() < 0.0001 && (low.output - 0.65).abs() < 0.0001);
        assert!((high.input - 0.25).abs() < 0.0001 && (high.output - 0.45).abs() < 0.0001);
        assert!(!meters.record(now, true, Default::default()));
        assert!(meters.record(now + Duration::from_millis(50), true, Default::default()));
        assert!(meters.bands.iter().all(Option::is_none));
        meters.record(now, true, signal);
        meters.record(now, false, signal);
        assert!(meters.bands.iter().all(Option::is_none));
    }
}
