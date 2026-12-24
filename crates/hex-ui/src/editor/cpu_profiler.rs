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
    HISTORY_CAPACITY, ImpactSample, ImpactTracker, PerformanceSeverity, TrackOwnerKey, format_ms,
    format_ms_from_ns, format_pct, performance_severity, performance_verdict,
};
use std::sync::atomic::Ordering::{Acquire, Relaxed};
use std::time::{Duration, Instant};

mod breakdown;
mod miss_report;
mod overlay;
mod performance_report;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "cpu_profiler/tests.rs"]
mod tests;

gpui::actions!(hex_cpu_profiler, [CloseCpuProfiler]);

const REFRESH: Duration = Duration::from_millis(100);
const MAX_TRACK_ROWS: usize = 8;
const MAX_DEVICE_ROWS: usize = 10;

pub(super) struct State {
    open: bool,
    copied_at: Option<Instant>,
    report: Option<miss_report::Report>,
    focus: FocusHandle,
    scroll: gpui::ScrollHandle,
    identity: Option<(u64, u64, u64)>,
    updated: Option<Instant>,
    tracks: ImpactTracker<TrackOwnerKey>,
    devices: ImpactTracker<u64>,
    breakdowns: std::collections::BTreeMap<u64, breakdown::Breakdown>,
    playing: bool,
}

impl State {
    pub(super) fn new(cx: &mut Context<EditorView>) -> Self {
        Self {
            open: false,
            copied_at: None,
            report: None,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            identity: None,
            updated: None,
            tracks: ImpactTracker::default(),
            devices: ImpactTracker::default(),
            breakdowns: Default::default(),
            playing: false,
        }
    }

    fn clear_impact(&mut self) {
        self.tracks.clear();
        self.devices.clear();
        self.breakdowns.clear();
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
        let id = device.state().type_id();
        let raw = id.as_str().unwrap_or("device");
        let is_vst3 = id == hex_lattice_contract::VST3_DEVICE_TYPE_ID;
        let name = if is_vst3 {
            view.vst3_device_title(device).to_string()
        } else if let Some(definition) = hex_devices::native_registry()
            .ok()
            .and_then(|registry| registry.definition(id))
        {
            // A profiler row needs only the effect title. Building a parameter
            // view here would migrate and decode state on every repaint.
            hex_devices::installed_presentation(id)
                .map(|presentation| presentation.name.as_str())
                .or_else(|| definition.display_name())
                .unwrap_or(raw)
                .to_owned()
        } else if let Some(name) = hex_devices::native_instrument_registry()
            .ok()
            .and_then(|registry| registry.definition(id))
            .and_then(|definition| definition.display_name())
        {
            name.to_owned()
        } else {
            raw.strip_prefix("hex.").unwrap_or(raw).to_owned()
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
        self.open_profiler_dialog(None, window, cx);
    }

    fn open_profiler_dialog(
        &mut self,
        report: Option<miss_report::Report>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_strict_blocking_modal() {
            return;
        }
        if self.diagnostics.cpu_profiler.open {
            self.diagnostics.cpu_profiler.focus.focus(window);
            return;
        }
        self.close_non_strict_overlays(window, cx);
        self.diagnostics.cpu_profiler.report = report;
        self.diagnostics.cpu_profiler.copied_at = None;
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
        self.diagnostics.cpu_profiler.report = None;
        self.diagnostics.cpu_profiler.open = false;
        self.diagnostics.cpu_profiler.identity = None;
        self.diagnostics.cpu_profiler.updated = None;
        self.diagnostics.cpu_profiler.clear_impact();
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
        let source = self
            .audio
            .as_ref()
            .map(|audio| audio.control.output_identity().unwrap_or_default());
        let misses = self.audio_status().map_or(0, |status| {
            status.cpu_meter.reset_peak();
            status.reset_callback_max_ns();
            status.deadline_misses.load(Relaxed)
        });
        self.diagnostics.cpu_meter.reset_for_source(source, misses);
        self.diagnostics.cpu_profiler.tracks.reset_peaks();
        self.diagnostics.cpu_profiler.devices.reset_peaks();
        self.sync_cpu_meter_subview(cx, true);
        cx.notify();
    }

    pub(super) fn tick_cpu_profiler(&mut self, now: Instant) -> bool {
        if !self.diagnostics.cpu_profiler.open || self.diagnostics.cpu_profiler.report.is_some() {
            return false;
        }
        let profiler = &mut self.diagnostics.cpu_profiler;
        let expired = profiler
            .copied_at
            .is_some_and(|at| now.saturating_duration_since(at) >= Duration::from_secs(2));
        if expired {
            profiler.copied_at = None;
        }
        self.refresh_cpu_impact(now) || expired
    }

    fn refresh_cpu_impact(&mut self, now: Instant) -> bool {
        let Some(audio) = self.audio.as_ref() else {
            let changed = self.diagnostics.cpu_profiler.playing
                || !self.diagnostics.cpu_profiler.tracks.is_empty()
                || !self.diagnostics.cpu_profiler.devices.is_empty();
            self.diagnostics.cpu_profiler.playing = false;
            self.diagnostics.cpu_profiler.identity = None;
            self.diagnostics.cpu_profiler.clear_impact();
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
            self.diagnostics.cpu_profiler.clear_impact();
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
            self.diagnostics.cpu_profiler.clear_impact();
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
            self.diagnostics.cpu_profiler.clear_impact();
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
                let profiler = &mut self.diagnostics.cpu_profiler;
                let leading = profiler.tracks.observe(
                    key,
                    ImpactSample {
                        epoch: sample.epoch,
                        sequence: sample.sequence,
                        hundredths_percent: sample.hundredths_percent,
                    },
                    now,
                    elapsed,
                );
                if leading && let OutputCaptureId::Track(id) = owner {
                    let detail = self
                        .state
                        .as_ref()
                        .and_then(|s| s.project.track(id))
                        .and_then(|track| {
                            breakdown::Breakdown::capture(
                                track,
                                observation,
                                sample.epoch,
                                sample.sequence,
                            )
                        });
                    if let Some(detail) = detail {
                        profiler.breakdowns.insert(id.value(), detail);
                    } else {
                        profiler.breakdowns.remove(&id.value());
                    }
                }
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
}
