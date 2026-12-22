//! Low-end views share the isolated plot canvas, freeze and audition controls.
//! Both sources use the project grid during playback. Reference-only playback
//! uses its own frame cursor against the project tempo map, without beat detection.
use super::*;
use hex_audio::spectrum::BassProfile;
use hex_project::{AssetId, BeatTime};
use std::time::Instant;

mod history;
use history::{History, SLOTS};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum View {
    #[default]
    Spectrum,
    Harmonics,
    Sub,
}

impl View {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Spectrum => "spectrum",
            Self::Harmonics => "harmonics",
            Self::Sub => "sub",
        }
    }
    pub(super) fn next(self) -> Self {
        match self {
            Self::Spectrum => Self::Harmonics,
            Self::Harmonics => Self::Sub,
            Self::Sub => Self::Spectrum,
        }
    }
}

#[derive(Default)]
pub(super) struct BassDisplay {
    view: View,
    compare: bool,
    audition: bool,
    source: Option<(u64, Option<AssetId>, bool)>,
    capture: Option<Instant>,
    profiles: [Option<BassProfile>; 2],
    history: [History; 2],
}

impl BassDisplay {
    pub(super) fn sync(&mut self, editor: &EditorView, available: bool, now: Instant) -> bool {
        let panel = &editor.device_panel;
        let options = panel.project_spectrum.options;
        let audition = panel.reference_player.monitor_reference;
        let changed = (self.view, self.compare, self.audition)
            != (options.view, options.compare_reference, audition);
        self.view = options.view;
        self.compare = options.compare_reference;
        self.audition = audition;
        if self.view == View::Spectrum {
            if self.capture.take().is_some() {
                self.history = Default::default();
            }
            return changed;
        }
        let Some(result) = panel.project_spectrum.result.as_ref().filter(|_| available) else {
            let cleared = self.capture.take().is_some();
            self.profiles = [None; 2];
            self.history = Default::default();
            return changed || cleared;
        };
        if self.capture == Some(result.captured_at) {
            return changed;
        }
        self.capture = Some(result.captured_at);
        self.profiles = [
            result.main_insight.bass,
            result.reference_insight.as_ref().and_then(|i| i.bass),
        ];
        let playing = editor
            .audio_status()
            .is_some_and(|s| s.playing.load(std::sync::atomic::Ordering::Acquire));
        let reference_clock = !playing && panel.reference_player.is_playing();
        let source = (
            result.selection.generation,
            editor.reference_track().map(|t| t.asset),
            reference_clock,
        );
        if self.source.replace(source) != Some(source) {
            self.history = Default::default();
        }
        let cursor = if reference_clock {
            panel.reference_player.current_position()
        } else {
            editor.audible_cursor_position()
        };
        let age = (now
            .saturating_duration_since(result.captured_at)
            .as_secs_f64()
            * f64::from(result.selection.sample_rate_hz)) as u64;
        for (history, profile) in self.history.iter_mut().zip(self.profiles) {
            let Some(profile) = profile else {
                *history = History::default();
                continue;
            };
            if (playing || reference_clock)
                && let Some(state) = editor.state.as_ref()
                && let Some(frame) = history::analysis_frame(
                    cursor,
                    age.saturating_add(u64::from(profile.delay_frames)),
                    state
                        .project
                        .loop_region()
                        .filter(|r| !reference_clock && r.enabled())
                        .map(|r| (r.start(), r.end())),
                )
                && let Ok(beat) = state.project.tempo_map().frame_to_beat(frame)
            {
                history.record(
                    beat.raw() as f64 / BeatTime::ONE.raw() as f64,
                    profile.fundamental.map(|p| p.levels_db),
                );
            }
        }
        true
    }

    pub(super) fn render(&self, style: ControlStyle) -> Option<gpui::Div> {
        if self.view == View::Spectrum {
            return None;
        }
        let sub = self.view == View::Sub;
        let key = if sub {
            ("fundamental", "partials", "4 beats")
        } else {
            ("pure", "rich", "other")
        };
        let legend = div()
            .absolute()
            .top(px(4.))
            .left(px(6.))
            .flex()
            .gap(px(7.))
            .child(div().text_color(rgb(BLUE)).child(theme::text(key.0)))
            .child(
                div()
                    .text_color(rgb(if sub { ORANGE } else { 0xff565a }))
                    .child(theme::text(key.1)),
            )
            .child(div().text_color(rgb(style.muted)).child(theme::text(key.2)));
        let mut rows = div()
            .relative()
            .child(legend)
            .size_full()
            .overflow_hidden()
            .bg(rgb(style.background))
            .flex()
            .flex_col()
            .pt(px(42.))
            .px(px(6.))
            .pb(px(3.))
            .gap(px(2.))
            .text_size(px(9.))
            .line_height(px(12.))
            .text_color(rgb(style.text));
        for index in 0..2 {
            if !self.compare && index != usize::from(self.audition) {
                continue;
            }
            let name = if index == 0 { "mix" } else { "ref" };
            let profile = self.profiles[index];
            let history = self.history[index];
            let label = match profile {
                None => format!("{name}   waiting for audio"),
                Some(p) => {
                    let family = p.fundamental.map_or_else(
                        || "uncertain".to_owned(),
                        |f| format!("{:.1} hz  {:.0}% fundamental", f.hz, 100. * f.share),
                    );
                    let [low, mid, high] = p.bands_db;
                    if sub {
                        format!(
                            "{name}  {family}  ·  20–60 {low:.1}   60–120 {mid:.1}   120–250 {high:.1} dbfs"
                        )
                    } else {
                        let ratio = p.fundamental.map_or(String::new(), |f| {
                            if f.levels_db[1] <= FLOOR_DBFS {
                                String::new()
                            } else {
                                format!("   h/f {:+.1} db", f.levels_db[1] - f.levels_db[0])
                            }
                        });
                        format!(
                            "{name}   {family}{ratio}   ·   density {:.0}%   ·   20–250 hz",
                            p.density * 100.
                        )
                    }
                }
            };
            let chart = canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let width = f32::from(bounds.size.width);
                    let height = f32::from(bounds.size.height);
                    if width < 1. || height < 1. {
                        return;
                    }
                    let mut bar = |x: f32, w: f32, h: f32, color: u32| {
                        if h > 0. {
                            window.paint_quad(gpui::fill(
                                Bounds::new(
                                    bounds.origin + gpui::point(px(x), px(height - h)),
                                    gpui::size(px(w), px(h)),
                                ),
                                rgb(color),
                            ));
                        }
                    };
                    let level = |db: f32| ((db + 60.) / 60.).clamp(0., 1.) * height;
                    if sub {
                        let step = width / SLOTS as f32;
                        for (i, pair) in history.levels.iter().enumerate() {
                            let x = i as f32 * step;
                            if i % 16 == 0 {
                                bar(x, 1., height, style.muted);
                            }
                            if let Some([base, upper]) = pair {
                                bar(x + 1., step * 0.52, level(*base), BLUE);
                                bar(x + step * 0.6, step * 0.35, level(*upper), ORANGE);
                            }
                        }
                        if let Some(i) = history.cursor() {
                            bar(i as f32 * step, 1., height, style.text);
                        }
                    } else if let Some(profile) = profile {
                        let step = width / profile.cells_db.len() as f32;
                        for (i, db) in profile.cells_db.iter().enumerate() {
                            let hz = 22.5 + 5. * i as f32;
                            let color = profile
                                .fundamental
                                .filter(|f| {
                                    let order = (hz / f.hz).round();
                                    (1.0..=6.).contains(&order) && (hz - order * f.hz).abs() < 5.
                                })
                                .map_or(style.muted, |f| family_color(f.share));
                            bar(i as f32 * step, (step - 1.).max(1.), level(*db), color);
                        }
                    }
                },
            )
            .w_full()
            .flex_1()
            .min_h_0();
            rows = rows.child(
                div()
                    .debug_selector(move || format!("bass-{name}"))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(div().whitespace_nowrap().child(theme::text(label)))
                    .child(chart),
            );
        }
        let selector = self.view.label();
        Some(rows.debug_selector(move || selector.into()))
    }
}

const BLUE: u32 = 0x539dff;
const ORANGE: u32 = 0xff994c;
fn family_color(share: f32) -> u32 {
    if share >= 0.97 {
        BLUE
    } else if share >= 0.85 {
        0x39dfdf
    } else if share >= 0.7 {
        0x64d88f
    } else if share >= 0.55 {
        0xf3db60
    } else if share >= 0.4 {
        ORANGE
    } else {
        0xff565a
    }
}
