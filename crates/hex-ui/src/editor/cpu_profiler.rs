//! Click-to-open audio performance profiler modal.
//!
//! Displays live callback budget/spiking telemetry, a 48-sample load/spike
//! timeline, active fault/underrun/degraded-VST3 causes, and ranked per-track
//! and per-device audio-thread impact. Enables per-track and per-device
//! render-work sampling only while open during playback.
use super::EditorView;
use crate::theme::{self, PaletteRole};
use gpui::{
    App, Context, Div, FocusHandle, KeyBinding, MouseButton, Stateful, Window, div, prelude::*, px,
    rgb,
};
use hex_engine::{OutputCaptureId, PreparedDeviceProcessing};
use hex_project::{ReturnId, TrackId};
use hex_ui_model::cpu_profiler::{
    HISTORY_CAPACITY, ImpactSample, ImpactTracker, TrackOwnerKey, format_ms, format_ms_from_ns,
    format_pct, performance_verdict,
};
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::time::{Duration, Instant};

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "cpu_profiler/tests.rs"]
mod tests;

gpui::actions!(hex_cpu_profiler, [CloseCpuProfiler]);

const REFRESH: Duration = Duration::from_millis(100);
const MAX_TRACK_ROWS: usize = 8;
const MAX_DEVICE_ROWS: usize = 10;

pub(super) struct State {
    open: bool,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    identity: Option<(u64, u64, u64)>,
    updated: Option<Instant>,
    tracks: ImpactTracker<TrackOwnerKey>,
    devices: ImpactTracker<u64>,
    playing: bool,
}

impl State {
    pub(super) fn new(cx: &mut Context<EditorView>) -> Self {
        Self {
            open: false,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            identity: None,
            updated: None,
            tracks: ImpactTracker::default(),
            devices: ImpactTracker::default(),
            playing: false,
        }
    }

    pub(in crate::editor) fn is_open(&self) -> bool {
        self.open
    }
}

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "escape",
        CloseCpuProfiler,
        Some("hex_cpu_profiler"),
    )]);
}

#[derive(Clone, Copy)]
enum DeviceOwner {
    Track(TrackId),
    Return(ReturnId),
    Main,
}

struct DeviceMetadata {
    name: String,
    owner_label: String,
    owner: DeviceOwner,
    is_vst3: bool,
}

fn find_device_metadata(view: &EditorView, device_id: u64) -> Option<DeviceMetadata> {
    let project = &view.state.as_ref()?.project;
    let resolve_name = |device: &hex_project::Device| -> (String, bool) {
        let is_vst3 = device.state().type_id().as_str() == Ok("hex.vst3");
        let name = if is_vst3 {
            view.vst3_device_title(device).to_string()
        } else if let Ok(meta) = hex_engine::native_device_view(device.state()) {
            meta.name
        } else {
            device
                .state()
                .type_id()
                .as_str()
                .map(|raw| raw.strip_prefix("hex.").unwrap_or(raw).to_owned())
                .unwrap_or_else(|_| "device".to_owned())
        };
        (name, is_vst3)
    };
    for track in project.tracks() {
        for device in track.devices() {
            if device.id().value() == device_id {
                let (name, is_vst3) = resolve_name(device);
                return Some(DeviceMetadata {
                    name,
                    owner_label: track.name().to_owned(),
                    owner: DeviceOwner::Track(track.id()),
                    is_vst3,
                });
            }
        }
        if let Some(instrument) = track.instrument()
            && instrument.id().value() == device_id
        {
            let (name, is_vst3) = resolve_name(instrument);
            return Some(DeviceMetadata {
                name,
                owner_label: track.name().to_owned(),
                owner: DeviceOwner::Track(track.id()),
                is_vst3,
            });
        }
    }
    for ret in project.return_tracks() {
        for device in ret.devices() {
            if device.id().value() == device_id {
                let (name, is_vst3) = resolve_name(device);
                return Some(DeviceMetadata {
                    name,
                    owner_label: ret.name().to_owned(),
                    owner: DeviceOwner::Return(ret.id()),
                    is_vst3,
                });
            }
        }
    }
    for device in project.main_devices() {
        if device.id().value() == device_id {
            let (name, is_vst3) = resolve_name(device);
            return Some(DeviceMetadata {
                name,
                owner_label: "main".to_owned(),
                owner: DeviceOwner::Main,
                is_vst3,
            });
        }
    }
    None
}

impl EditorView {
    pub(in crate::editor) fn toggle_cpu_profiler(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.diagnostics.cpu_profiler.open {
            self.close_cpu_profiler(window, cx);
        } else {
            self.open_cpu_profiler(window, cx);
        }
    }

    pub(in crate::editor) fn open_cpu_profiler(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.diagnostics.cpu_profiler.open = true;
        self.diagnostics.cpu_profiler.updated = None;
        self.diagnostics.cpu_profiler.identity = None;
        self.diagnostics.cpu_profiler.focus.focus(window);
        self.tick_cpu_profiler(Instant::now());
        self.wake_poll();
        cx.notify();
    }

    pub(in crate::editor) fn close_cpu_profiler(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.diagnostics.cpu_profiler.open {
            return;
        }
        self.diagnostics.cpu_profiler.open = false;
        self.diagnostics.cpu_profiler.identity = None;
        self.diagnostics.cpu_profiler.updated = None;
        self.diagnostics.cpu_profiler.tracks.clear();
        self.diagnostics.cpu_profiler.devices.clear();
        if let Some(observation) = self
            .audio_pub
            .audible_playback
            .as_ref()
            .and_then(|p| p.observation.as_ref())
        {
            observation.set_device_render_work_enabled(false);
            if !self.diagnostics.track_performance.enabled {
                observation.set_render_work_enabled(false);
            }
        }
        self.focus.focus(window);
        cx.notify();
    }

    pub(in crate::editor) fn reset_cpu_profiler(&mut self, cx: &mut Context<Self>) {
        let misses = self.audio_status().map_or(0, |status| {
            status.cpu_meter.reset_peak();
            status.reset_callback_max_ns();
            status.deadline_misses.load(Relaxed)
        });
        self.diagnostics.cpu_meter.reset(misses);
        self.diagnostics.cpu_profiler.tracks.reset_peaks();
        self.diagnostics.cpu_profiler.devices.reset_peaks();
        self.sync_cpu_meter_subview(cx, true);
        cx.notify();
    }

    pub(super) fn tick_cpu_profiler(&mut self, now: Instant) -> bool {
        if !self.diagnostics.cpu_profiler.open {
            return false;
        }
        let Some(audio) = self.audio.as_ref() else {
            let changed = self.diagnostics.cpu_profiler.playing
                || !self.diagnostics.cpu_profiler.tracks.is_empty()
                || !self.diagnostics.cpu_profiler.devices.is_empty();
            self.diagnostics.cpu_profiler.playing = false;
            self.diagnostics.cpu_profiler.identity = None;
            self.diagnostics.cpu_profiler.tracks.clear();
            self.diagnostics.cpu_profiler.devices.clear();
            return changed;
        };
        let Some(status) = audio.control.status() else {
            return false;
        };
        if status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || status.shutdown_complete.load(Acquire)
        {
            let changed = self.diagnostics.cpu_profiler.playing
                || !self.diagnostics.cpu_profiler.tracks.is_empty();
            self.diagnostics.cpu_profiler.playing = false;
            self.diagnostics.cpu_profiler.identity = None;
            self.diagnostics.cpu_profiler.tracks.clear();
            self.diagnostics.cpu_profiler.devices.clear();
            return changed;
        }
        let Some(source) = status.recording_source().filter(|source| {
            super::controller::publication_observation_for_view(
                self.project_generation,
                self.state.as_deref(),
                audio.control.output_identity(),
                source.context,
                source.output_identity,
            ) == super::controller::PublicationObservationDisposition::Apply
        }) else {
            return false;
        };
        let Some(audible) = self.audio_pub.audible_playback.as_ref().filter(|audible| {
            audible.project_generation == self.project_generation
                && source.audio_revision == audible.audio_revision
        }) else {
            return false;
        };
        let Some(observation) = audible.observation.as_ref() else {
            return false;
        };
        let playing = status.playing.load(Acquire);
        if !playing {
            observation.set_device_render_work_enabled(false);
            if !self.diagnostics.track_performance.enabled {
                observation.set_render_work_enabled(false);
            }
            let changed = self.diagnostics.cpu_profiler.playing
                || !self.diagnostics.cpu_profiler.tracks.is_empty()
                || !self.diagnostics.cpu_profiler.devices.is_empty();
            self.diagnostics.cpu_profiler.playing = false;
            self.diagnostics.cpu_profiler.identity = None;
            self.diagnostics.cpu_profiler.tracks.clear();
            self.diagnostics.cpu_profiler.devices.clear();
            return changed;
        }
        let mut changed = !self.diagnostics.cpu_profiler.playing;
        self.diagnostics.cpu_profiler.playing = true;
        let identity = (
            self.project_generation,
            source.output_identity,
            audible.audio_revision,
        );
        if self.diagnostics.cpu_profiler.identity != Some(identity) {
            self.diagnostics.cpu_profiler.tracks.clear();
            self.diagnostics.cpu_profiler.devices.clear();
            self.diagnostics.cpu_profiler.identity = Some(identity);
            self.diagnostics.cpu_profiler.updated = None;
            if !self.diagnostics.track_performance.enabled {
                observation.set_render_work_enabled(false);
                observation.set_render_work_enabled(true);
            }
            observation.set_device_render_work_enabled(false);
            observation.set_device_render_work_enabled(true);
            changed = true;
        }
        if self
            .diagnostics
            .cpu_profiler
            .updated
            .is_some_and(|prev| now.saturating_duration_since(prev) < REFRESH)
        {
            return changed;
        }
        let elapsed = self
            .diagnostics
            .cpu_profiler
            .updated
            .map_or(REFRESH.as_secs_f32(), |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            });
        self.diagnostics.cpu_profiler.updated = Some(now);
        for (owner, meter) in observation.render_work_meters() {
            if let Some(sample) = meter.sample() {
                let key = match owner {
                    OutputCaptureId::Track(id) => TrackOwnerKey::Track(id.value()),
                    OutputCaptureId::Return(id) => TrackOwnerKey::Return(id.value()),
                };
                self.diagnostics.cpu_profiler.tracks.observe(
                    key,
                    ImpactSample {
                        epoch: sample.epoch,
                        sequence: sample.sequence,
                        hundredths_percent: sample.hundredths_percent,
                    },
                    now,
                    elapsed,
                );
            }
        }
        for entry in observation.device_render_work_meters() {
            if let Some(sample) = entry.meter.sample() {
                self.diagnostics.cpu_profiler.devices.observe(
                    entry.device_id,
                    ImpactSample {
                        epoch: sample.epoch,
                        sequence: sample.sequence,
                        hundredths_percent: sample.hundredths_percent,
                    },
                    now,
                    elapsed,
                );
            }
        }
        true
    }

    fn select_profiler_owner(
        &mut self,
        owner: DeviceOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_cpu_profiler(window, cx);
        match owner {
            DeviceOwner::Track(track) => {
                self.select_track(track, window);
                self.audio_detail.clip_view_open = true;
                self.device_panel.active = true;
                cx.notify();
            }
            DeviceOwner::Return(return_id) => {
                self.device_panel.main_selected = None;
                self.selected_track = None;
                self.tracks.selection = Default::default();
                self.selected_clip = None;
                self.audio_detail.detail_context = None;
                self.session_grid.focused_return = Some(return_id);
                self.audio_detail.clip_view_open = true;
                self.device_panel.active = true;
                self.focus.focus(window);
                cx.notify();
            }
            DeviceOwner::Main => {
                super::device_panel::select_main(self, window, cx);
            }
        }
    }

    pub(super) fn cpu_profiler_overlay(&mut self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.diagnostics.cpu_profiler.open {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let now = Instant::now();
        let bg = active_theme.color(PaletteRole::Background);
        let surface = active_theme.color(PaletteRole::Surface);
        let border = active_theme.color(PaletteRole::Border);
        let text = active_theme.color(PaletteRole::Text);
        let muted = active_theme.color(PaletteRole::Muted);
        let primary = active_theme.color(PaletteRole::Primary);
        let secondary = active_theme.color(PaletteRole::Secondary);

        let avg_pct = self.diagnostics.cpu_meter.average_percent();
        let peak_pct = self.diagnostics.cpu_meter.peak_percent();
        let over_budget = self.diagnostics.cpu_meter.over_budget_count();
        let frames = self.diagnostics.cpu_meter.frames();
        let rate = self.diagnostics.cpu_meter.sample_rate();
        let budget_ms = self.diagnostics.cpu_meter.buffer_budget_ms();
        let max_callback_ns = self
            .audio_status()
            .map_or(0, |status| status.callback_max_ns.load(Relaxed));
        let disk_underruns = self
            .audio_status()
            .map_or(0, |status| status.stream_starved_callbacks.load(Relaxed));
        let degraded_entries = self.device_panel.degraded_plugins.entries();
        let degraded_count = degraded_entries.len();

        let verdict = performance_verdict(
            avg_pct,
            peak_pct,
            over_budget,
            disk_underruns,
            degraded_count,
        );
        let verdict_alert =
            degraded_count > 0 || disk_underruns > 0 || over_budget > 0 || peak_pct >= 100.0;

        let header = div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .pb(px(6.0))
            .border_b_1()
            .border_color(rgb(border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(theme::text("performance profiler"))
                    .child(
                        div()
                            .id("cpu-profiler-verdict")
                            .debug_selector(|| "cpu-profiler-verdict".into())
                            .px(px(6.0))
                            .py(px(2.0))
                            .border_1()
                            .border_color(rgb(if verdict_alert { primary } else { border }))
                            .text_xs()
                            .text_color(rgb(if verdict_alert { primary } else { secondary }))
                            .child(theme::text(verdict)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        hex_widgets::action(
                            theme::text("reset"),
                            theme::action_style(active_theme),
                        )
                        .id("cpu-profiler-reset")
                        .debug_selector(|| "cpu-profiler-reset".into())
                        .h(px(22.0))
                        .px(px(7.0))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .on_click(cx.listener(|view, _, _, cx| view.reset_cpu_profiler(cx))),
                    )
                    .child(
                        hex_widgets::action(
                            theme::text("close"),
                            theme::action_style(active_theme),
                        )
                        .id("cpu-profiler-close")
                        .debug_selector(|| "cpu-profiler-close".into())
                        .h(px(22.0))
                        .px(px(7.0))
                        .border_1()
                        .border_color(rgb(border))
                        .text_xs()
                        .on_click(
                            cx.listener(|view, _, window, cx| view.close_cpu_profiler(window, cx)),
                        ),
                    ),
            );

        let avg_label = avg_pct.map_or_else(|| "—".to_owned(), format_pct);
        let peak_label = if avg_pct.is_some() {
            format_pct(peak_pct)
        } else {
            "—".to_owned()
        };
        let budget_label = budget_ms.map_or_else(|| "—".to_owned(), format_ms);
        let budget_sub = if frames > 0 && rate > 0 {
            format!("{frames} spl · {rate} hz")
        } else {
            "output unavailable".to_owned()
        };
        let worst_label = if max_callback_ns > 0 {
            format_ms_from_ns(max_callback_ns)
        } else {
            "—".to_owned()
        };
        let over_sub = if over_budget == 1 {
            "1 over budget".to_owned()
        } else {
            format!("{over_budget} over budget")
        };

        let stat_tile =
            |id: &'static str, title: &'static str, value: String, sub: String, alert: bool| {
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .flex_1()
                    .min_w(px(0.0))
                    .p(px(6.0))
                    .border_1()
                    .border_color(rgb(if alert { primary } else { border }))
                    .bg(rgb(bg))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(muted))
                            .child(theme::text(title)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(if alert { primary } else { text }))
                            .child(theme::text(value)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(if alert { primary } else { muted }))
                            .child(theme::text(sub)),
                    )
            };

        let row = div().flex().gap(px(6.0)).children([
            stat_tile(
                "cpu-profiler-avg",
                "avg load",
                avg_label,
                "100 ms window".to_owned(),
                avg_pct.is_some_and(|v| v >= 100.0),
            ),
            stat_tile(
                "cpu-profiler-peak",
                "peak load",
                peak_label,
                "since reset".to_owned(),
                peak_pct >= 100.0,
            ),
            stat_tile(
                "cpu-profiler-budget",
                "buffer budget",
                budget_label,
                budget_sub,
                false,
            ),
            stat_tile(
                "cpu-profiler-worst",
                "worst callback",
                worst_label,
                over_sub,
                over_budget > 0,
            ),
        ]);

        // Optional fault/cause banners (degraded VST3s or disk streaming underruns).
        let mut group = div().flex().flex_col().gap(px(4.0));
        let mut has_alerts = false;
        if disk_underruns > 0 {
            has_alerts = true;
            let unit = if disk_underruns == 1 {
                "callback"
            } else {
                "callbacks"
            };
            group = group.child(
                div()
                    .px(px(7.0))
                    .py(px(4.0))
                    .border_1()
                    .border_color(rgb(primary))
                    .bg(rgb(bg))
                    .text_xs()
                    .text_color(rgb(primary))
                    .child(theme::text(format!(
                        "disk streaming underrun · {disk_underruns} {unit} starved for audio pages"
                    ))),
            );
        }
        for (device_id, reason) in degraded_entries {
            has_alerts = true;
            let name = find_device_metadata(self, *device_id)
                .map(|m| format!("{} ({})", m.name, m.owner_label))
                .unwrap_or_else(|| format!("device {device_id}"));
            group = group.child(
                div()
                    .px(px(7.0))
                    .py(px(4.0))
                    .border_1()
                    .border_color(rgb(primary))
                    .bg(rgb(bg))
                    .text_xs()
                    .text_color(rgb(primary))
                    .child(theme::text(format!("degraded vst3 · {name} · {reason}"))),
            );
        }

        // Live 48-sample load & spike sparkline.
        let history = self.diagnostics.cpu_meter.history();
        let ceiling = history.chart_ceiling_pct();
        let chart_height = 60.0_f32;
        let budget_line_bottom = (100.0 / ceiling).clamp(0.0, 1.0) * chart_height;
        let mut bars = div()
            .id("cpu-profiler-sparkline")
            .debug_selector(|| "cpu-profiler-sparkline".into())
            .relative()
            .w_full()
            .h(px(chart_height))
            .bg(rgb(bg))
            .border_1()
            .border_color(rgb(border))
            .px(px(4.0))
            .flex()
            .items_end()
            .gap(px(2.0));
        if history.is_empty() {
            bars = bars.justify_center().items_center().child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("waiting for audio callbacks…")),
            );
        } else {
            let empty_slots = HISTORY_CAPACITY.saturating_sub(history.samples().len());
            for _ in 0..empty_slots {
                bars = bars.child(div().flex_1().h(px(1.0)));
            }
            for point in history.samples() {
                let spike_h =
                    ((point.spike_pct / ceiling).clamp(0.0, 1.0) * (chart_height - 4.0)).max(1.0);
                let avg_h =
                    ((point.average_pct / ceiling).clamp(0.0, 1.0) * (chart_height - 4.0)).max(1.0);
                let spiked = point.spike_pct >= 100.0 || point.missed_callbacks > 0;
                let avg_over = point.average_pct >= 100.0;
                bars = bars.child(
                    div()
                        .flex_1()
                        .h_full()
                        .relative()
                        .flex()
                        .items_end()
                        .child(
                            div()
                                .w_full()
                                .h(px(spike_h))
                                .bg(rgb(if spiked { primary } else { secondary }))
                                .opacity(if spiked { 0.85 } else { 0.32 }),
                        )
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h(px(avg_h))
                                .bg(rgb(if avg_over { primary } else { secondary })),
                        ),
                );
            }
            bars = bars.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(budget_line_bottom.min(chart_height - 1.0)))
                    .h(px(1.0))
                    .bg(rgb(primary))
                    .opacity(0.45),
            );
        }

        let graph = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("callback timeline · avg + spike"))
                    .child(theme::text(format!(
                        "line = 100% budget · scale {}",
                        format_pct(f64::from(ceiling))
                    ))),
            )
            .child(bars);

        // Ranked Tracks & Returns impact section.
        let ranked_tracks = self
            .diagnostics
            .cpu_profiler
            .tracks
            .ranked(now, MAX_TRACK_ROWS);
        let mut tracks_rows = div()
            .id("cpu-profiler-tracks")
            .debug_selector(|| "cpu-profiler-tracks".into())
            .flex()
            .flex_col()
            .gap(px(3.0));
        if !self.diagnostics.cpu_profiler.playing {
            tracks_rows = tracks_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("press space to measure live track impact")),
            );
        } else if ranked_tracks.is_empty() {
            tracks_rows = tracks_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("sampling active tracks…")),
            );
        } else {
            let max_track = ranked_tracks.iter().fold(10.0_f32, |acc, row| {
                acc.max(row.current_pct).max(row.peak_pct)
            });
            for (idx, row_item) in ranked_tracks.iter().enumerate() {
                let (label, owner, kind_tag) = match row_item.key {
                    TrackOwnerKey::Track(id) => {
                        let found = self
                            .state
                            .as_ref()
                            .and_then(|s| s.project.tracks().iter().find(|t| t.id().value() == id));
                        let name = found
                            .map(|t| t.name().to_owned())
                            .unwrap_or_else(|| format!("track {id}"));
                        (name, found.map(|t| DeviceOwner::Track(t.id())), "track")
                    }
                    TrackOwnerKey::Return(id) => {
                        let found = self.state.as_ref().and_then(|s| {
                            s.project
                                .return_tracks()
                                .iter()
                                .find(|r| r.id().value() == id)
                        });
                        let name = found
                            .map(|r| r.name().to_owned())
                            .unwrap_or_else(|| format!("return {id}"));
                        (name, found.map(|r| DeviceOwner::Return(r.id())), "return")
                    }
                };
                let bar_frac = (row_item.current_pct / max_track).clamp(0.0, 1.0);
                let high = row_item.current_pct >= 25.0 || row_item.peak_pct >= 50.0;
                let row_id = format!("cpu-profiler-track-row-{idx}");
                let mut row = div()
                    .id(gpui::SharedString::from(row_id.clone()))
                    .debug_selector(move || row_id.clone())
                    .px(px(6.0))
                    .py(px(3.0))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(border))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_xs();
                if let Some(owner) = owner {
                    row = row
                        .hover(|h| h.border_color(rgb(secondary)))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.select_profiler_owner(owner, window, cx);
                        }));
                }
                tracks_rows =
                    tracks_rows.child(
                        row.child(
                            div()
                                .w(px(148.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(text))
                                .child(theme::text(label)),
                        )
                        .child(
                            div()
                                .w(px(44.0))
                                .text_color(rgb(muted))
                                .child(theme::text(kind_tag)),
                        )
                        .child(
                            div().flex_1().h(px(6.0)).bg(rgb(surface)).child(
                                div()
                                    .h_full()
                                    .w(px((bar_frac * 150.0).max(2.0)))
                                    .bg(rgb(if high { primary } else { secondary })),
                            ),
                        )
                        .child(
                            div()
                                .w(px(44.0))
                                .text_right()
                                .text_color(rgb(if high { primary } else { text }))
                                .child(theme::text(format_pct(f64::from(row_item.current_pct)))),
                        )
                        .child(
                            div().w(px(52.0)).text_right().text_color(rgb(muted)).child(
                                theme::text(format!(
                                    "pk {}",
                                    format_pct(f64::from(row_item.peak_pct))
                                )),
                            ),
                        ),
                    );
            }
        }
        let tracks_section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text("tracks & returns · audio-thread share")),
            )
            .children([tracks_rows]);

        // Ranked Devices impact section.
        let ranked_devices = self
            .diagnostics
            .cpu_profiler
            .devices
            .ranked(now, MAX_DEVICE_ROWS);
        let observation = self
            .audio_pub
            .audible_playback
            .as_ref()
            .and_then(|p| p.observation.as_ref());
        let mut device_rows = div()
            .id("cpu-profiler-devices")
            .debug_selector(|| "cpu-profiler-devices".into())
            .flex()
            .flex_col()
            .gap(px(3.0));
        if !self.diagnostics.cpu_profiler.playing {
            device_rows = device_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("press space to measure live device impact")),
            );
        } else if ranked_devices.is_empty() {
            device_rows = device_rows.child(
                div()
                    .text_xs()
                    .text_color(rgb(muted))
                    .py(px(4.0))
                    .child(theme::text("no active effect devices sampled yet")),
            );
        } else {
            let max_device = ranked_devices.iter().fold(5.0_f32, |acc, row| {
                acc.max(row.current_pct).max(row.peak_pct)
            });
            for (idx, row_item) in ranked_devices.iter().enumerate() {
                let device_id = row_item.key;
                let meta = find_device_metadata(self, device_id);
                let obs_entry = observation.and_then(|obs| {
                    obs.device_render_work_meters()
                        .find(|entry| entry.device_id == device_id)
                });
                let degraded = self.device_panel.degraded_plugins.contains(device_id);
                let is_vst3 = meta.as_ref().is_some_and(|m| m.is_vst3)
                    || obs_entry.is_some_and(|e| e.processing == PreparedDeviceProcessing::Foreign);
                let latency = obs_entry
                    .and_then(|e| e.latency_frames)
                    .filter(|&frames| frames > 0);
                let name = meta
                    .as_ref()
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| format!("device {device_id}"));
                let owner_label = meta
                    .as_ref()
                    .map(|m| m.owner_label.clone())
                    .unwrap_or_else(|| "—".to_owned());
                let owner = meta.as_ref().map(|m| m.owner);
                let tag = if degraded {
                    "degraded".to_owned()
                } else if let Some(spl) = latency {
                    if is_vst3 {
                        format!("vst3 · {spl} spl")
                    } else {
                        format!("{spl} spl")
                    }
                } else if is_vst3 {
                    "vst3".to_owned()
                } else {
                    "native".to_owned()
                };
                let bar_frac = (row_item.current_pct / max_device).clamp(0.0, 1.0);
                let high = degraded || row_item.current_pct >= 15.0 || row_item.peak_pct >= 30.0;
                let row_id = format!("cpu-profiler-device-row-{idx}");
                let mut row = div()
                    .id(gpui::SharedString::from(row_id.clone()))
                    .debug_selector(move || row_id.clone())
                    .px(px(6.0))
                    .py(px(3.0))
                    .bg(rgb(bg))
                    .border_1()
                    .border_color(rgb(if degraded { primary } else { border }))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_xs();
                if let Some(owner) = owner {
                    row = row
                        .cursor_pointer()
                        .hover(|h| h.border_color(rgb(secondary)))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.select_profiler_owner(owner, window, cx);
                        }));
                }
                device_rows =
                    device_rows.child(
                        row.child(
                            div()
                                .w(px(148.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(if degraded { primary } else { text }))
                                .child(theme::text(name)),
                        )
                        .child(
                            div()
                                .w(px(76.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(muted))
                                .child(theme::text(owner_label)),
                        )
                        .child(
                            div()
                                .w(px(74.0))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_color(rgb(if degraded { primary } else { muted }))
                                .child(theme::text(tag)),
                        )
                        .child(
                            div().flex_1().h(px(6.0)).bg(rgb(surface)).child(
                                div()
                                    .h_full()
                                    .w(px((bar_frac * 96.0).max(2.0)))
                                    .bg(rgb(if high { primary } else { secondary })),
                            ),
                        )
                        .child(
                            div()
                                .w(px(40.0))
                                .text_right()
                                .text_color(rgb(if high { primary } else { text }))
                                .child(theme::text(format_pct(f64::from(row_item.current_pct)))),
                        )
                        .child(
                            div().w(px(50.0)).text_right().text_color(rgb(muted)).child(
                                theme::text(format!(
                                    "pk {}",
                                    format_pct(f64::from(row_item.peak_pct))
                                )),
                            ),
                        ),
                    );
            }
        }
        let devices_section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(div().text_xs().text_color(rgb(muted)).child(theme::text(
                "devices · audio-thread share (click row to inspect)",
            )))
            .children([device_rows]);

        let mut content = div()
            .id("cpu-profiler-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&self.diagnostics.cpu_profiler.scroll)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(row);
        if has_alerts {
            content = content.child(group);
        }
        content = content
            .child(graph)
            .children([tracks_section, devices_section]);

        let card = div()
            .id("cpu-profiler-modal")
            .debug_selector(|| "cpu-profiler-modal".into())
            .track_focus(&self.diagnostics.cpu_profiler.focus)
            .key_context("hex_cpu_profiler")
            .w(px(560.0))
            .max_h(px(580.0))
            .p(px(12.0))
            .bg(rgb(surface))
            .border_1()
            .border_color(rgb(border))
            .text_color(rgb(text))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(content)
            .child(
                div()
                    .flex_shrink_0()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(rgb(border))
                    .text_xs()
                    .text_color(rgb(muted))
                    .child(theme::text(
                        "measures local audio-thread callback time · vst3 worker dsp runs out of process · esc closes",
                    )),
            );

        Some(
            div()
                .modal_mouse()
                .id("cpu-profiler-backdrop")
                .debug_selector(|| "cpu-profiler-backdrop".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::modal_backdrop(active_theme))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_cpu_profiler(window, cx);
                    }),
                )
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }
}
