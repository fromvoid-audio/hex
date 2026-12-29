//! View and gesture state for auditioning an immutable take.

use super::{EditorView, Row, button, selection::Range};
use crate::editor::waveform_player::{
    self, Action, Gestures, Input, Mode, Timeline, frame_at, x_at,
};
use crate::theme;
use gpui::{
    Bounds, Context, Div, MouseButton, Pixels, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use hex_audio::{
    sample_preview::{Phase, Snapshot},
    sample_recording::{Take, TakeWaveform},
};
use hex_session::service::take_audio::{self, TakeSource};
use std::{
    cell::{Cell, OnceCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone)]
enum Peaks {
    File(Rc<[f32]>),
    Captured(Arc<TakeWaveform>),
}

pub(super) struct Waveform {
    pub(super) take: Take,
    pub(super) name: String,
    peaks: Option<Peaks>,
    cancel: Arc<AtomicBool>,
    cancel_audition: Arc<AtomicBool>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    overview: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) range: Range,
    view: Range,
    guides: OnceCell<Rc<[u64]>>,
    gestures: Gestures,
    playing_range: Range,
    playing_repeat: bool,
    pub(super) excerpt: super::excerpt::ExcerptState,
    snap: bool,
    repeat: bool,
    preview: Option<(u64, u64)>,
    snapshot: Option<Snapshot>,
}
impl Waveform {
    pub(super) fn captured(row: Row, peaks: Arc<TakeWaveform>) -> Self {
        Self::new(row, Some(Peaks::Captured(peaks)))
    }

    fn new(row: Row, peaks: Option<Peaks>) -> Self {
        let range = Range::full(row.take.frames);
        Self {
            take: row.take,
            name: row.name,
            peaks,
            cancel: Arc::default(),
            cancel_audition: Arc::default(),
            bounds: Default::default(),
            overview: Default::default(),
            range,
            view: range,
            guides: OnceCell::new(),
            gestures: Default::default(),
            playing_range: range,
            playing_repeat: false,
            excerpt: Default::default(),
            snap: false,
            repeat: true,
            preview: None,
            snapshot: None,
        }
    }

    fn preview_snapshot(&self, audio: Option<&crate::EditorAudio>) -> Option<Snapshot> {
        let (output, generation) = self.preview?;
        let audio = audio.filter(|a| a.control.output_identity() == Some(output))?;
        audio
            .control
            .preview_snapshot()
            .filter(|p| p.generation == generation)
    }

    fn refresh_preview(&mut self, audio: Option<&crate::EditorAudio>) -> bool {
        let snapshot = self.preview_snapshot(audio);
        let lost = self.preview.is_some() && snapshot.is_none();
        if lost {
            // Never send a cancel command to the replacement output or preview.
            self.cancel_audition.store(true, Ordering::Relaxed);
            self.preview = None;
        }
        let changed = lost || self.snapshot != snapshot;
        self.snapshot = snapshot;
        changed
    }

    fn set_view(&mut self, view: Range) {
        if self.view != view {
            self.view = view;
            self.guides.take();
        }
    }

    // The take clock is immutable. Only zoom and pan change the projection.
    fn guides(&self) -> Rc<[u64]> {
        self.guides
            .get_or_init(|| {
                super::beat_guides::visible(&self.take.timing, self.view, self.take.sample_rate)
                    .into()
            })
            .clone()
    }
}

impl Drop for Waveform {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel_audition.store(true, Ordering::Relaxed);
    }
}

impl EditorView {
    pub(super) fn open_recorded_take(&mut self, row: Row, cx: &mut Context<Self>) {
        self.stop_take_preview();
        if row.take.frames == 0 {
            return;
        }
        let take = row.take.clone();
        let wave = Waveform::new(row, None);
        let cancel = wave.cancel.clone();
        self.device_panel.sample_recorder.waveform = Some(wave);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let worker_cancel = cancel.clone();
            let peaks = cx
                .background_executor()
                .spawn(async move { take_audio::peaks(take_source(&take), &worker_cancel) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut()
                    && Arc::ptr_eq(&wave.cancel, &cancel)
                {
                    match peaks {
                        Ok(peaks) => wave.peaks = Some(Peaks::File(peaks.into())),
                        Err(reason) => view.device_panel.sample_recorder.error = Some(reason),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn stop_take_preview(&mut self) {
        let preview = self
            .device_panel
            .sample_recorder
            .waveform
            .as_mut()
            .and_then(|wave| {
                wave.cancel_audition.store(true, Ordering::Relaxed);
                wave.preview.take()
            });
        if let Some((output, generation)) = preview
            && let Some(audio) = self.audio.as_mut()
            && audio.control.output_identity() == Some(output)
            && audio
                .control
                .preview_snapshot()
                .is_some_and(|p| p.generation == generation)
        {
            audio.control.preview_cancel();
        }
    }

    fn play_take_range(&mut self, cx: &mut Context<Self>) {
        let active = self
            .device_panel
            .sample_recorder
            .waveform
            .as_ref()
            .and_then(|wave| wave.preview_snapshot(self.audio.as_ref()))
            .is_some_and(|p| matches!(p.phase, Phase::Preparing | Phase::Playing));
        if active {
            self.stop_take_preview();
            cx.notify();
        } else if let Some(wave) = self.device_panel.sample_recorder.waveform.as_ref() {
            self.start_take_playback(wave.range, wave.repeat, cx);
        }
    }

    fn start_take_playback(&mut self, range: Range, repeat: bool, cx: &mut Context<Self>) {
        self.stop_take_preview();
        self.device_panel.sample_recorder.error = None;
        let Some(wave) = self.device_panel.sample_recorder.waveform.as_mut() else {
            return;
        };
        let Some(audio) = self.audio.as_mut() else {
            self.device_panel.sample_recorder.error =
                Some("take audition requires an audio output".into());
            cx.notify();
            return;
        };
        let Some(output) = audio.control.output_identity() else {
            return;
        };
        let generation = match audio.control.preview_request() {
            Ok(generation) => generation,
            Err(error) => {
                self.device_panel.sample_recorder.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let _ = audio.control.preview_set_gain(1.0);
        wave.preview = Some((output, generation));
        wave.playing_range = range;
        wave.playing_repeat = repeat;
        // A new click supersedes any queued request. Let the cancelled decoder
        // finish before resetting its flag and starting the newest one.
        if !self.device_panel.sample_recorder.audition_job {
            self.decode_take_preview(cx);
        }
        cx.notify();
    }

    fn decode_take_preview(&mut self, cx: &mut Context<Self>) {
        let Some(wave) = self.device_panel.sample_recorder.waveform.as_ref() else {
            return;
        };
        let Some((output, generation)) = wave.preview else {
            return;
        };
        let Some(audio) = self.audio.as_ref() else {
            return;
        };
        if wave.preview_snapshot(Some(audio)).is_none() {
            return;
        }
        let cancel = Arc::clone(&wave.cancel_audition);
        cancel.store(false, Ordering::Relaxed);
        self.device_panel.sample_recorder.audition_job = true;
        let rate = audio.sample_rate;
        let (take, range, repeat) = (wave.take.clone(), wave.playing_range, wave.playing_repeat);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let pcm = cx
                .background_executor()
                .spawn(async move {
                    take_audio::decode_cancellable(
                        take_source(&take),
                        range.start..range.end,
                        rate,
                        &cancel,
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.device_panel.sample_recorder.audition_job = false;
                let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut() else {
                    return;
                };
                let Some(audio) = view.audio.as_mut() else {
                    return;
                };
                if wave.preview != Some((output, generation)) {
                    view.decode_take_preview(cx);
                    return;
                }
                if audio.control.output_identity() != Some(output)
                    || audio
                        .control
                        .preview_snapshot()
                        .is_none_or(|p| p.generation != generation)
                {
                    return;
                }
                let result = pcm.and_then(|audio_pcm| {
                    if repeat {
                        audio.control.preview_publish_loop(generation, audio_pcm)
                    } else {
                        audio.control.preview_publish(generation, audio_pcm)
                    }
                    .map_err(|error| error.to_string())
                });
                if let Err(error) = result {
                    audio.control.preview_cancel();
                    wave.preview = None;
                    view.device_panel.sample_recorder.error = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn tick_take_preview(&mut self) -> bool {
        let Some(wave) = self.device_panel.sample_recorder.waveform.as_mut() else {
            return false;
        };
        let changed = wave.refresh_preview(self.audio.as_ref());
        changed && self.device_panel.sample_recorder.visible
    }

    fn take_input(&mut self, input: Input<'_>, cx: &mut Context<Self>) {
        let Some(wave) = self.device_panel.sample_recorder.waveform.as_mut() else {
            return;
        };
        let Some(bounds) = wave.bounds.get() else {
            return;
        };
        let frames = wave.take.frames;
        let timeline = Timeline {
            bounds,
            frames,
            view: wave.view,
            region: Some(wave.range),
            mode: Mode::Take,
        };
        let snap_step = wave
            .snap
            .then(|| {
                let bpm = self
                    .state
                    .as_ref()?
                    .project
                    .tempo_map()
                    .tempo_at(hex_project::BeatTime::ZERO)
                    .micro_bpm();
                Some(
                    (f64::from(wave.take.sample_rate) * 60_000_000.0 / f64::from(bpm) / 4.0)
                        .max(1.0),
                )
            })
            .flatten();
        let action = wave.gestures.update(timeline, input, |frame, root| {
            if wave.snap
                && let Some(recorded) = super::beat_guides::snap(&wave.take.timing, frame)
            {
                return recorded;
            }
            let Some(step) = snap_step else {
                return frame;
            };
            let offset = (frame as f64 - root as f64) / step;
            (root as f64 + offset.round() * step)
                .clamp(0., frames as f64)
                .round() as u64
        });
        match action {
            Some(Action::View(view)) => wave.set_view(view),
            Some(Action::Seek(start)) => {
                self.start_take_playback(Range { start, end: frames }, false, cx)
            }
            Some(Action::Region {
                range,
                drawing,
                release,
            }) => {
                wave.range = range;
                if release {
                    let active = wave
                        .preview_snapshot(self.audio.as_ref())
                        .is_some_and(|p| matches!(p.phase, Phase::Preparing | Phase::Playing));
                    if self.audio.is_some() && (drawing || active) {
                        let repeat = wave.repeat;
                        self.start_take_playback(range, repeat, cx);
                    } else {
                        self.stop_take_preview();
                    }
                    self.prepare_take_excerpt(cx);
                }
            }
            None => return,
        }
        cx.notify();
    }

    pub(super) fn selecting(&self) -> bool {
        self.device_panel
            .sample_recorder
            .waveform
            .as_ref()
            .is_some_and(|wave| wave.gestures.drag.is_some())
    }

    pub(super) fn take_waveform_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let recorder = &self.device_panel.sample_recorder;
        if let Some(job) = &recorder.job
            && recorder.waveform.is_none()
        {
            let name = job
                .names
                .iter()
                .find(|(source, _)| Some(*source) == job.worker.preview_source())
                .map_or("sample", |(_, name)| name.as_str());
            let rate = self
                .audio
                .as_ref()
                .map_or(48_000, |audio| audio.sample_rate)
                .max(1);
            let frames = recorder.live.as_ref().map_or(0, |wave| wave.frames());
            let view = Range::full(frames.max(u64::from(rate)));
            let live = recorder.live.clone();
            return Some(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().truncate().child(theme::text(format!(
                        "{} · {:.2}s",
                        name,
                        frames as f64 / f64::from(rate)
                    ))))
                    .child(
                        div()
                            .id("take-live-waveform")
                            .debug_selector(|| "take-live-waveform".into())
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
                            .child(
                                canvas(
                                    |_, _, _| (),
                                    move |bounds, (), window, cx| {
                                        if let Some(wave) = live {
                                            super::super::waveform::paint_capture(
                                                &wave,
                                                view.start..view.end,
                                                bounds,
                                                window,
                                                theme::ActiveTheme::get(cx),
                                            );
                                            let x = x_at(view, bounds, frames)
                                                .min(bounds.right() - px(1.0));
                                            let color = theme::ActiveTheme::get(cx)
                                                .color(theme::PaletteRole::Primary);
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    point(x, bounds.top()),
                                                    size(px(1.0), bounds.size.height),
                                                ),
                                                rgb(color),
                                            ));
                                        }
                                    },
                                )
                                .absolute()
                                .inset_0(),
                            ),
                    ),
            );
        }
        let wave = recorder.waveform.as_ref()?;
        let full = Range::full(wave.take.frames);
        let view = wave.view;
        let range = wave.range;
        let preview = wave.preview_snapshot(self.audio.as_ref());
        let playing = preview.is_some_and(|p| matches!(p.phase, Phase::Playing | Phase::Preparing));
        let playhead = preview
            .filter(|p| p.phase == Phase::Playing && p.frames > 0)
            .map(|p| {
                wave.playing_range.start
                    + (u128::from(wave.playing_range.frames()) * u128::from(p.frame)
                        / u128::from(p.frames)) as u64
            });
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .min_w_0()
            .child(div().flex_1().min_w_0().truncate().child(theme::text(
                hex_session::service::text::verbatim(&wave.name),
            )))
            .child(
                button(
                    active_theme,
                    if playing { "stop audition" } else { "audition" },
                    "play or stop the selected range",
                    ("take-audition", 0),
                )
                .on_click(cx.listener(|view, _, _, cx| view.play_take_range(cx))),
            )
            .child(
                button(
                    active_theme,
                    if wave.repeat { "loop on" } else { "loop off" },
                    "toggle loop audition",
                    ("take-loop", 0),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.stop_take_preview();
                    if let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut() {
                        wave.repeat = !wave.repeat;
                    }
                    cx.notify();
                })),
            )
            .child(
                button(
                    active_theme,
                    if wave.snap { "snap on" } else { "snap off" },
                    if wave.take.timing.is_empty() {
                        "snap uses project tempo · shift adjusts freely"
                    } else {
                        "snap uses recorded beats where available · shift adjusts freely"
                    },
                    ("take-snap", 0),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut() {
                        wave.snap = !wave.snap;
                    }
                    cx.notify();
                })),
            )
            .children([true, false].map(|inward| {
                super::super::waveform::button(
                    active_theme,
                    if inward { "+" } else { "−" },
                    "zoom waveform",
                    ("take-zoom", u64::from(inward)),
                )
                .on_click(cx.listener(move |view, _, _, cx| {
                    if let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut() {
                        let center = wave.range.start + wave.range.frames() / 2;
                        wave.set_view(wave.view.zoom(center, wave.take.frames, inward));
                    }
                    cx.notify();
                }))
            }));
        let controls = controls.children(self.take_excerpt_grip(cx));
        let guides = wave.guides();
        let body = div()
            .id("take-waveform")
            .debug_selector(|| "take-waveform".into())
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(rgb(active_theme.color(theme::PaletteRole::Background)))
            .child(wave_canvas(
                wave.bounds.clone(),
                wave.peaks.clone(),
                full,
                view,
                range,
                playhead,
                Some(guides),
            ));
        let body = waveform_player::bind(body, cx, Self::take_input);
        let overview = div()
            .id("take-navigator")
            .h(px(12.0))
            .flex_shrink_0()
            .relative()
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &gpui::MouseDownEvent, _, cx| {
                    if let Some(wave) = view.device_panel.sample_recorder.waveform.as_mut()
                        && let Some(bounds) = wave.overview.get()
                    {
                        let at = frame_at(Range::full(wave.take.frames), bounds, event.position);
                        wave.set_view(wave.view.pan(at, wave.take.frames));
                        cx.notify();
                    }
                }),
            )
            .child(wave_canvas(
                wave.overview.clone(),
                wave.peaks.clone(),
                full,
                full,
                view,
                None,
                None,
            ));
        Some(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(controls)
                .child(body)
                .child(overview),
        )
    }
}

pub(super) fn take_source(take: &Take) -> TakeSource<'_> {
    TakeSource {
        path: &take.path,
        frames: take.frames,
        sample_rate: take.sample_rate,
    }
}

// Bin i ends at floor((i + 1) * frames / bins). Skip every bin
// ending at or before the first visible frame, including rounded edges.
fn visible_peaks(view: Range, frames: u64, bins: u64) -> std::ops::Range<u64> {
    if bins == 0 || view.start >= view.end || view.start >= frames {
        return 0..0;
    }
    // The WAV reader bounds the frame count and emits at most 1,024 peaks.
    let first = ((view.start + 1) * bins - 1) / frames;
    let last = (view.end.min(frames) * bins).div_ceil(frames);
    first..last
}

fn wave_canvas(
    slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    peaks: Option<Peaks>,
    full: Range,
    view: Range,
    highlight: Range,
    playhead: Option<u64>,
    guides: Option<Rc<[u64]>>,
) -> impl IntoElement {
    canvas(
        move |bounds, _, _| slot.set(Some(bounds)),
        move |bounds, (), window, cx| {
            let active_theme = theme::ActiveTheme::get(cx);
            let left = x_at(view, bounds, highlight.start);
            let right = x_at(view, bounds, highlight.end);
            if right > left {
                let tint = gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Primary)))
                    .opacity(0.2);
                window.paint_quad(fill(
                    Bounds::new(
                        point(left, bounds.top()),
                        size(right - left, bounds.size.height),
                    ),
                    tint,
                ));
            }
            if let Some(Peaks::Captured(peaks)) = &peaks {
                super::super::waveform::paint_capture(
                    peaks,
                    view.start..view.end,
                    bounds,
                    window,
                    active_theme,
                );
            }
            if let Some(Peaks::File(peaks)) = &peaks {
                let bins = peaks.len() as u64;
                let center = bounds.top() + bounds.size.height * 0.5;
                let color = rgb(active_theme.color(theme::PaletteRole::Text));
                for index in visible_peaks(view, full.end, bins) {
                    let frame = index * full.end / bins;
                    let end = (index + 1) * full.end / bins;
                    let x = x_at(view, bounds, frame);
                    let width = (x_at(view, bounds, end) - x).max(px(1.0));
                    let half = bounds.size.height * 0.45 * peaks[index as usize].min(1.0);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(x, center - half),
                            size(width, (half * 2.0).max(px(1.0))),
                        ),
                        color,
                    ));
                }
            }
            if let Some(guides) = &guides {
                let color = gpui::Hsla::from(rgb(active_theme.color(theme::PaletteRole::Text)))
                    .opacity(0.28);
                for &frame in guides.iter() {
                    let x = x_at(view, bounds, frame);
                    window.paint_quad(fill(
                        Bounds::new(point(x, bounds.top()), size(px(1.0), bounds.size.height)),
                        color,
                    ));
                }
            }
            if guides.is_some() && right - left >= px(12.0) {
                let middle = left + (right - left) * 0.5;
                let handle = Bounds::new(
                    point(middle - px(5.0), bounds.bottom() - px(4.0)),
                    size(px(10.0), px(3.0)),
                );
                window.paint_quad(fill(
                    handle,
                    rgb(active_theme.color(theme::PaletteRole::Primary)),
                ));
            }
            for frame in [Some(highlight.start), Some(highlight.end), playhead]
                .into_iter()
                .flatten()
            {
                if frame < view.start || frame > view.end {
                    continue;
                }
                let x = x_at(view, bounds, frame).min(bounds.right() - px(1.0));
                let color = rgb(active_theme.color(theme::PaletteRole::Primary));
                window.paint_quad(fill(
                    Bounds::new(point(x, bounds.top()), size(px(1.0), bounds.size.height)),
                    color,
                ));
            }
        },
    )
    .size_full()
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hex_audio::sample_recording::Source;

    #[test]
    fn zoom_uses_exactly_the_intersecting_peak_bins() {
        for frames in 1..=37 {
            for bins in 1..=frames {
                for start in 0..frames {
                    for end in [start + 1, frames] {
                        let expected = (0..bins)
                            .filter(|i| i * frames / bins < end && (i + 1) * frames / bins > start);
                        assert!(visible_peaks(Range { start, end }, frames, bins).eq(expected));
                    }
                }
            }
        }
    }

    fn test_waveform() -> Waveform {
        let full = Range::full(1024);
        Waveform {
            take: Take {
                source: Source::Main,
                path: "unused.wav".into(),
                frames: 1024,
                sample_rate: 48_000,
                timing: Default::default(),
            },
            name: "take".into(),
            peaks: Some(Peaks::File(vec![0.5; 8].into())),
            cancel: Arc::default(),
            cancel_audition: Arc::default(),
            bounds: Default::default(),
            overview: Default::default(),
            range: full,
            view: full,
            guides: OnceCell::new(),
            gestures: Default::default(),
            playing_range: full,
            playing_repeat: false,
            excerpt: Default::default(),
            snap: false,
            repeat: true,
            preview: None,
            snapshot: None,
        }
    }

    #[test]
    fn only_view_changes_rebuild_recorded_guides() {
        use hex_project::{Tempo, TempoMap};
        let map = TempoMap::constant(48_000, Tempo::new(120_000_000).unwrap()).unwrap();
        let prepared = hex_engine::PreparedTempoMap::prepare(map, 48_000).unwrap();
        let mut wave = test_waveform();
        wave.take.timing = vec![hex_audio::sample_recording::TimingSpan {
            take_start: 0,
            take_end: 1024,
            timeline_start: 0,
            tempo: prepared.capture_tempo(0).unwrap().0,
        }]
        .into();
        let original = wave.guides();
        assert_eq!(&*original, &[0]);
        for _ in 0..1_000 {
            wave.set_view(wave.view);
            assert!(Rc::ptr_eq(&original, &wave.guides()));
        }
        wave.set_view(wave.view.zoom(768, 1024, true));
        assert!(wave.guides().is_empty());
        wave.set_view(wave.view.pan(0, 1024));
        assert_eq!(&*wave.guides(), &[0]);
    }

    #[test]
    fn superseded_audition_stops_only_its_decoder_before_first_tick() {
        let _serial = hex_audio::worker_fixture::serial_output();
        let (mut output, _backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
        let mut audio = crate::EditorAudio {
            control: output.take_client().unwrap(),
            sample_rate: 48_000,
            label: "test".into(),
            spectrum_error: None,
            mode: hex_session::DocumentAudioMode::Resident,
        };
        let mut wave = test_waveform();
        wave.preview = Some((
            audio.control.output_identity().unwrap(),
            audio.control.preview_request().unwrap(),
        ));
        assert!(wave.preview_snapshot(Some(&audio)).is_some());
        let next = audio.control.preview_request().unwrap();
        assert!(wave.refresh_preview(Some(&audio)));
        assert!(wave.cancel_audition.load(Ordering::Relaxed));
        assert!(wave.preview.is_none());
        assert_eq!(audio.control.preview_snapshot().unwrap().generation, next);
        assert!(!wave.refresh_preview(Some(&audio)));
    }

    #[gpui::test]
    fn take_waveform_drag_selects_exact_original_frames(cx: &mut TestAppContext) {
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(cx, |view, cx| {
            view.device_panel.sample_recorder.visible = true;
            view.device_panel.sample_recorder.waveform = Some(test_waveform());
            cx.notify();
        });
        visual.run_until_parked();
        let b = visual.debug_bounds("take-waveform").unwrap();
        let start = point(b.left() + b.size.width * 0.25, b.center().y);
        let end = point(b.left() + b.size.width * 0.75, b.center().y);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            let wave = view.device_panel.sample_recorder.waveform.as_ref().unwrap();
            assert!(wave.cancel_audition.load(Ordering::Relaxed));
            assert!(!wave.cancel.load(Ordering::Relaxed));
            assert_eq!(
                wave.range,
                Range {
                    start: 256,
                    end: 768
                }
            );
            assert!(wave.gestures.drag.is_none());
        });
    }
    #[gpui::test]
    fn take_waveform_navigation_preserves_the_excerpt(cx: &mut TestAppContext) {
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            let recorder = &mut view.device_panel.sample_recorder;
            recorder.visible = true;
            let mut wave = test_waveform();
            wave.range = Range {
                start: 128,
                end: 640,
            };
            recorder.waveform = Some(wave);
            cx.notify();
        });
        visual.run_until_parked();
        let bounds = visual.debug_bounds("take-waveform").unwrap();
        let at = |fraction: f32| {
            point(
                bounds.left() + bounds.size.width * fraction,
                bounds.center().y,
            )
        };
        let check = |visual: &VisualTestContext, start| {
            editor.read_with(visual, |view, _| {
                let wave = view.device_panel.sample_recorder.waveform.as_ref().unwrap();
                assert_eq!(
                    wave.view,
                    Range {
                        start,
                        end: start + 512
                    }
                );
                assert_eq!(
                    wave.range,
                    Range {
                        start: 128,
                        end: 640
                    }
                );
                assert!(wave.preview.is_none() && wave.gestures.drag.is_none());
            })
        };
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: at(0.25),
            delta: gpui::ScrollDelta::Lines(point(0., 1.)),
            ..Default::default()
        });
        visual.run_until_parked();
        check(&visual, 128);
        for (to, start) in [(0.25, 256), (1.2, 0), (-1., 512)] {
            visual.simulate_mouse_down(at(0.5), MouseButton::Middle, Modifiers::default());
            visual.simulate_mouse_up(at(to), MouseButton::Middle, Modifiers::default());
            visual.run_until_parked();
            check(&visual, start);
        }
    }

    #[gpui::test]
    fn click_and_drag_a_take_play_the_requested_frames(cx: &mut TestAppContext) {
        let files = crate::editor::external_audio_drop_ui_test::BatchFiles::new();
        let wav = files.wav("steps.wav", 48_000, 1024);
        let mut data = std::fs::read(&wav).unwrap();
        data[44..44 + 512 * 2].fill(0);
        std::fs::write(&wav, data).unwrap();
        let mut fixture = crate::editor::worker_ui_fixture::open(cx, vec![]);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let editor = fixture.editor.clone();
        editor.update(&mut visual, |view, cx| {
            let recorder = &mut view.device_panel.sample_recorder;
            recorder.visible = true;
            let mut wave = test_waveform();
            wave.take.path = wav;
            recorder.waveform = Some(wave);
            cx.notify();
        });
        visual.run_until_parked();
        let bounds = visual.debug_bounds("take-waveform").unwrap();
        let at = |fraction: f32| {
            point(
                bounds.left() + bounds.size.width * fraction,
                bounds.center().y,
            )
        };
        visual.simulate_click(at(0.5), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let wave = view.device_panel.sample_recorder.waveform.as_ref().unwrap();
            assert!(wave.preview.is_some(), "click must start take playback");
            assert_eq!(wave.range, Range::full(1024));
        });
        let mut output = [[0.; 2]; 64];
        fixture.backend.render(&mut output).unwrap();
        assert!(output[63][0] > 0.1, "play from the non-silent half");
        visual.simulate_mouse_down(at(0.25), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(at(0.75), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        for block in 0..10 {
            fixture.backend.render(&mut output).unwrap();
            assert_eq!(
                output[63][0] > 0.1,
                (4..8).contains(&block),
                "loop block {block}"
            );
        }
        let bottom = |fraction| point(at(fraction).x, bounds.bottom() - px(2.));
        visual.simulate_mouse_down(bottom(0.5), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bottom(0.75), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let wave = view.device_panel.sample_recorder.waveform.as_ref().unwrap();
            assert_eq!(
                wave.range,
                Range {
                    start: 512,
                    end: 1024
                }
            );
        });
        fixture.backend.render(&mut output).unwrap();
        assert!(
            output[63][0] > 0.1,
            "active audition follows the moved range"
        );
        drop(visual);
        fixture.finish(cx);
    }
}
