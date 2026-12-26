//! Only the live layer repaints on playback ticks.
use super::{BASELINE, BandState, LANE, ROW, position};
use gpui::{div, prelude::*, px, rgb};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::editor::device_panel) struct Meters {
    states: [BandState; 3],
    bands: [Option<Sample>; 3],
    trails: [Trail; 3],
}

#[derive(Clone, Copy, PartialEq)]
struct Sample {
    input: f32,
    output: f32,
    at: Instant,
    displayed_gain: f32,
    displayed_at: Instant,
}

// One bin per dB. Use elapsed time so a different UI refresh rate doesn't
// change the distribution. A second drain without audio only ages the bins.
const BINS: usize = 80;
struct Trail {
    bins: [f32; BINS],
    updated: Option<Instant>,
}

impl Default for Trail {
    fn default() -> Self {
        Self {
            bins: [0.; BINS],
            updated: None,
        }
    }
}

impl Trail {
    fn record(&mut self, now: Instant, input: Option<f32>) -> bool {
        if self.updated == Some(now) || (self.updated.is_none() && input.is_none()) {
            return false;
        }
        let seconds = self.updated.map_or(1. / 60., |last| {
            now.saturating_duration_since(last).as_secs_f32()
        });
        let remaining = (-seconds / 0.32).exp();
        let mut active = false;
        for weight in &mut self.bins {
            *weight *= remaining;
            if *weight < 0.002 {
                *weight = 0.;
            } else {
                active = true;
            }
        }
        if let Some(position) = input {
            let bin = ((position * BINS as f32) as usize).min(BINS - 1);
            self.bins[bin] += (1. - remaining).min(0.15);
            active = true;
        }
        self.updated = active.then_some(now);
        true
    }
}

impl Meters {
    pub(in crate::editor::device_panel) fn set_states(&mut self, states: [BandState; 3]) -> bool {
        if self.states == states {
            return false;
        }
        for (index, &state) in states.iter().enumerate() {
            if self.states[index] != state {
                self.bands[index] = None;
                if matches!(state, BandState::Muted | BandState::Excluded) {
                    self.trails[index] = Trail::default();
                }
            }
        }
        self.states = states;
        true
    }

    pub(in crate::editor::device_panel) fn record(
        &mut self,
        now: Instant,
        playing: bool,
        readings: [(f32, f32); 3],
    ) -> bool {
        if !playing {
            let changed = self.bands.iter().any(Option::is_some)
                || self.trails.iter().any(|trail| trail.updated.is_some());
            if changed {
                self.bands = [None; 3];
                self.trails = Default::default();
            }
            return changed;
        }
        let mut changed = false;
        for (((band, trail), state), (level, gain)) in self
            .bands
            .iter_mut()
            .zip(&mut self.trails)
            .zip(self.states)
            .zip(readings)
        {
            // Don't resurrect a stale hit from a block drained during a switch fade.
            let gain = match state {
                BandState::Active => gain,
                BandState::Bypassed => 0.,
                BandState::Muted | BandState::Excluded => continue,
            };
            let before = *band;
            let mut input = None;
            if level.is_finite() && level > 0.0001 && gain.is_finite() {
                let db = 20. * level.log10();
                let x = position(db);
                input = Some(x);
                // Keep the number readable while the meter follows each hit.
                // Never retain an old sign or infer gain from clipped endpoints.
                let rounded = (gain * 10.).round() / 10.;
                let held = before.filter(|old| {
                    old.displayed_gain.partial_cmp(&0.) == rounded.partial_cmp(&0.)
                        && now.saturating_duration_since(old.displayed_at)
                            < Duration::from_millis(100)
                });
                *band = Some(Sample {
                    input: x,
                    output: position(db + gain),
                    at: now,
                    displayed_gain: held.map_or(rounded, |old| old.displayed_gain),
                    displayed_at: held.map_or(now, |old| old.displayed_at),
                });
            } else if band.is_some_and(|old| {
                now.saturating_duration_since(old.at) >= Duration::from_millis(45)
            }) {
                // Layout may drain twice between callbacks. Briefly retain a hit,
                // but never leave a stationary needle when the signal disappears.
                *band = None;
            }
            changed |= trail.record(now, input) || *band != before;
        }
        changed
    }
}

impl gpui::Render for Meters {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let style = crate::theme::device_style(
            crate::theme::ActiveTheme::get(cx),
            crate::theme::DeviceStyleRole::Display,
        );
        let mut layer = div().absolute().inset_0();
        for (row, (band, trail)) in self.bands.iter().zip(&self.trails).rev().enumerate() {
            let state = self.states[2 - row];
            let top = ROW * row as f32;
            let y = top + BASELINE;
            if trail.updated.is_some() {
                let bins = trail.bins;
                layer = layer.child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let width = LANE / BINS as f32;
                            let tint =
                                gpui::Hsla::from(rgb(style.accent)).opacity(0.37 * state.opacity());
                            for (i, weight) in bins.iter().enumerate() {
                                let left = if i == 0 { 0. } else { bins[i - 1] };
                                let right = bins.get(i + 1).copied().unwrap_or_default();
                                let height = ((left + 2. * weight + right).sqrt() * 12.).min(14.);
                                if height > 0. {
                                    let origin = bounds.origin
                                        + gpui::point(px(i as f32 * width), px(y - height));
                                    let size = gpui::size(px(width), px(height));
                                    window.paint_quad(gpui::fill(
                                        gpui::Bounds::new(origin, size),
                                        tint,
                                    ));
                                }
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                );
            }
            let Some(sample) = band else { continue };
            let x = sample.input * LANE;
            let end = sample.output * LANE;
            let bar = |left, width, height, color| {
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(y - height * 0.5))
                    .w(px(width))
                    .h(px(height))
                    .bg(rgb(color))
                    .opacity(state.opacity())
            };
            if state == BandState::Active {
                let gain = sample.displayed_gain;
                let (label, color) = if gain == 0. {
                    (crate::theme::text("0.0 db"), style.muted)
                } else {
                    (crate::theme::text(format!("{gain:+.1} db")), style.accent)
                };
                layer = layer.child(
                    div()
                        .absolute()
                        .top(px(top + 5.))
                        .w_full()
                        .text_center()
                        .text_size(px(10.))
                        .line_height(px(14.))
                        .text_color(rgb(color))
                        .child(label),
                );
            }
            layer = layer
                .child(bar(0., x, 1.5, style.muted))
                .child(bar(x.min(end), (end - x).abs(), 4., style.accent))
                .child(bar((x - 1.).clamp(0., LANE - 2.), 2., 12., style.text));
        }
        layer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_bands_clear_old_hits_and_bypass_keeps_only_the_input_across_stop() {
        let mut meters = Meters::default();
        let start = Instant::now();
        let signal = [(0.1, -6.); 3];
        meters.record(start, true, signal);
        let states = [BandState::Muted, BandState::Excluded, BandState::Bypassed];
        assert!(meters.set_states(states));
        assert!(!meters.set_states(states));
        for ms in [10, 30] {
            meters.record(start + Duration::from_millis(ms), true, signal);
            assert!(meters.bands[..2].iter().all(Option::is_none));
            assert!(
                meters.trails[..2]
                    .iter()
                    .all(|trail| trail.updated.is_none())
            );
            let input = meters.bands[2].unwrap();
            assert_eq!(input.input, input.output);
            assert_eq!(input.displayed_gain, 0.);
            assert!(meters.trails[2].updated.is_some());
            meters.record(start + Duration::from_millis(ms + 5), false, signal);
        }
        meters.set_states([BandState::Active; 3]);
        meters.record(start + Duration::from_millis(40), true, signal);
        assert!(
            meters
                .bands
                .iter()
                .all(|hit| hit.unwrap().displayed_gain == -6.)
        );
    }

    #[test]
    fn trail_and_readout_use_real_hits_even_when_the_output_is_off_scale() {
        let mut meters = Meters::default();
        let start = Instant::now();
        let frame = |gain| [(0.1, gain), (0., 0.), (0., 0.)];
        meters.record(start, true, frame(23.25));
        let first = meters.bands[0].unwrap();
        assert_eq!(first.output, 1.);
        assert_eq!(first.displayed_gain, 23.3);
        assert!(meters.trails[0].bins[60] > 0.);
        assert!(meters.trails[1].updated.is_none());
        meters.record(start + Duration::from_millis(20), true, frame(17.));
        assert_eq!(meters.bands[0].unwrap().displayed_gain, 23.3);
        meters.record(start + Duration::from_millis(120), true, frame(16.));
        assert_eq!(meters.bands[0].unwrap().displayed_gain, 16.);
        meters.record(start + Duration::from_millis(140), true, frame(-1.));
        assert_eq!(meters.bands[0].unwrap().displayed_gain, -1.);
        assert!(meters.record(start + Duration::from_millis(150), false, frame(0.)));
        assert!(meters.trails.iter().all(|trail| trail.updated.is_none()));
        assert!(!meters.record(start + Duration::from_millis(200), false, frame(0.)));
    }

    #[test]
    fn recent_levels_fade_after_the_needle_clears_and_then_stop_repainting() {
        let mut meters = Meters::default();
        let start = Instant::now();
        meters.record(start, true, [(0.1, -8.); 3]);
        let mut silence =
            |ms| meters.record(start + Duration::from_millis(ms), true, Default::default());
        assert!(silence(50));
        assert!(silence(250), "the trail should still be fading");
        silence(2000);
        assert!(!silence(2100));
    }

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
