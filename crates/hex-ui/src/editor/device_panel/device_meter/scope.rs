//! Two seconds of peaks from the meter's existing drain. Bucket by elapsed
//! time so extra layout passes never stretch time or erase a short hit.
use super::*;
use gpui::{PathBuilder, canvas, point};
use hex_lattice_contract::DeviceTypeId;
use std::time::Duration;

const N: usize = 100;
const PERIOD: Duration = Duration::from_millis(20);

pub(super) struct Scope {
    id: u64,
    kind: Option<DeviceTypeId>,
    available: bool,
    start: Option<Instant>,
    peaks: [[f32; 2]; N],
    pub(super) bond: Option<Entity<bond_panel::Meter>>,
    pub(super) bands: Option<Entity<multiband_panel::meters::Meters>>,
}

impl Scope {
    pub(super) fn new(id: u64) -> Self {
        Self {
            id,
            kind: None,
            available: false,
            start: None,
            peaks: [[0.; 2]; N],
            bands: None,
            bond: None,
        }
    }

    pub(super) fn running(&self) -> bool {
        self.start.is_some()
    }

    pub(super) fn record(
        &mut self,
        now: Instant,
        kind: DeviceTypeId,
        available: bool,
        playing: bool,
        input: f32,
        output: [f32; 2],
    ) -> bool {
        // A missing meter clears the history, but the legend still describes the device.
        let mut changed = self.kind != Some(kind) || self.available != available;
        self.kind = Some(kind);
        self.available = available;
        if changed || !playing {
            changed |= self.start.take().is_some();
            if changed {
                self.peaks.fill([0.; 2]);
            }
        }
        if !available || !playing {
            return changed;
        }
        changed |= self.start.is_none();
        let start = self.start.get_or_insert(now);
        let elapsed = now.saturating_duration_since(*start);
        let count = (elapsed.as_millis() / PERIOD.as_millis()).min(N as u128) as usize;
        if count > 0 {
            self.peaks.copy_within(count.., 0);
            self.peaks[N - count..].fill([0.; 2]);
            *start = if count == N {
                now
            } else {
                *start + PERIOD * count as u32
            };
            changed = true;
        }
        let clean = |v: f32| if v.is_finite() { v.max(0.) } else { 0. };
        let latest = &mut self.peaks[N - 1];
        let before = *latest;
        latest[0] = latest[0].max(clean(input));
        latest[1] = latest[1].max(clean(output[0])).max(clean(output[1]));
        changed || *latest != before
    }
}

fn height(peak: f32) -> f32 {
    // -54 to +6 dBFS, with unity at 90%.
    ((20. * peak.log10() + 54.) / 60.).clamp(0., 1.)
}

impl gpui::Render for Scope {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::ActiveTheme::get(cx);
        let style = theme::device_style(theme, theme::DeviceStyleRole::Display);
        let clip = theme::meter_colors(theme).clipping;
        let peaks = self.peaks;
        let id = self.id;
        let drum_bus = self.kind == Some(hex_devices::drum_bus::TYPE_ID);
        let idle = if !self.available {
            Some("no signal source")
        } else if self.start.is_none() {
            Some("stopped")
        } else {
            None
        };
        let input_label = if drum_bus { "bass" } else { "in" };
        let scale = "2 s · peak dbfs";
        let label = if drum_bus {
            scale
        } else {
            idle.unwrap_or(scale)
        };
        let maximum = peaks
            .iter()
            .fold([0_f32; 2], |[a, b], [i, o]| [a.max(*i), b.max(*o)]);
        let readout = |name: &str, value: f32, color| {
            let text = if value > 0. {
                format!("{name} {:+.1}", 20. * value.log10())
            } else {
                format!("{name} −∞")
            };
            let ink = if value > 1. { clip } else { color };
            div().text_color(rgb(ink)).child(theme::text(text))
        };
        div()
            .debug_selector(move || format!("device-{id}-peak-history"))
            .w(px(236.))
            .h(px(if drum_bus { 62. } else { 78. }))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(px(9.))
            .text_color(rgb(style.muted))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .w_full()
                    .child(readout(input_label, maximum[0], style.text))
                    .child(theme::text(label))
                    .child(readout("out", maximum[1], style.accent)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(rgb(style.background))
                    .overflow_hidden()
                    .when(drum_bus, |plot| {
                        // Keep the labels outside the data area, including over a hot hit.
                        plot.relative().flex().child(
                            div()
                                .relative()
                                .w(px(20.))
                                .h_full()
                                .text_size(px(8.))
                                .line_height(px(10.))
                                .children([(0.1, "0"), (0.4, "−18"), (0.7, "−36")].map(
                                    |(top, label)| {
                                        div()
                                            .absolute()
                                            .right(px(3.))
                                            .top(gpui::relative(top))
                                            .mt(px(-5.))
                                            .child(theme::text(label))
                                    },
                                )),
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let pos = |x: f32, y: f32| {
                                    point(
                                        bounds.left() + bounds.size.width * x,
                                        bounds.bottom() - bounds.size.height * y,
                                    )
                                };
                                let mut grid = PathBuilder::stroke(px(0.7));
                                for x in [0.25, 0.5, 0.75] {
                                    grid.move_to(pos(x, 0.));
                                    grid.line_to(pos(x, 1.));
                                }
                                for y in [0.3, 0.6, 0.9] {
                                    grid.move_to(pos(0., y));
                                    grid.line_to(pos(1., y));
                                }
                                if let Ok(path) = grid.build() {
                                    window.paint_path(path, rgb(style.rail));
                                }
                                // Filled output columns, with the input traced over them.
                                let mut input = PathBuilder::stroke(px(1.));
                                let mut output = PathBuilder::stroke(px(1.8));
                                let mut overs = PathBuilder::stroke(px(1.8));
                                for (i, [a, b]) in peaks.into_iter().enumerate() {
                                    let x = (i as f32 + 0.5) / N as f32;
                                    let p = pos(x, height(a));
                                    if i == 0 {
                                        input.move_to(p);
                                    } else {
                                        input.line_to(p);
                                    }
                                    if height(b) > 0. {
                                        output.move_to(pos(x, 0.));
                                        output.line_to(pos(x, height(b).min(0.9)));
                                    }
                                    if b > 1. {
                                        overs.move_to(pos(x, 0.9));
                                        overs.line_to(pos(x, height(b)));
                                    }
                                }
                                for (path, color) in
                                    [(output, style.accent), (overs, clip), (input, style.text)]
                                {
                                    if let Ok(path) = path.build() {
                                        window.paint_path(path, rgb(color));
                                    }
                                }
                            },
                        )
                        .size_full()
                        .when(drum_bus, |canvas| canvas.flex_1().min_w_0()),
                    )
                    .when_some(idle.filter(|_| drum_bus), |plot, status| {
                        plot.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .justify_center()
                                .items_center()
                                .child(theme::text(status)),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn history_uses_elapsed_time_retains_fast_hits_and_retires_stale_audio() {
        let start = Instant::now();
        let kind = DeviceTypeId::from_static("hex.filter");
        let mut scope = Scope::new(1);
        let mut sample = |millis, input, output| {
            scope.record(
                start + Duration::from_millis(millis),
                kind,
                true,
                true,
                input,
                output,
            );
        };
        sample(0, 0.7, [0.1, 1.4]);
        sample(12, 0.1, [0.4, 0.2]);
        sample(41, 0.5, [f32::NAN, 0.3]);
        assert_eq!(scope.peaks[N - 3..], [[0.7, 1.4], [0., 0.], [0.5, 0.3]]);
        scope.record(
            start + Duration::from_secs(3),
            kind,
            true,
            true,
            0.,
            [0.; 2],
        );
        assert_eq!(scope.peaks, [[0.; 2]; N]);
        for (next, available, playing) in [
            (kind, true, false),
            (kind, false, true),
            (DeviceTypeId::from_static("hex.clipper"), true, true),
        ] {
            scope.record(start, kind, true, true, 1., [1.; 2]);
            assert!(scope.record(start, next, available, playing, 0., [0.; 2]));
            assert_eq!(scope.peaks, [[0.; 2]; N]);
        }
        assert_eq!([height(0.), height(1.), height(2.)], [0., 0.9, 1.]);
    }
}
