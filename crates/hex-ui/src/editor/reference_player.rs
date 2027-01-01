//! Reference track player sharing the live waveform pane beside the spectrum.
//!
//! Canonical track identity, gain trim, and 4 storable cue/loop slots live in
//! `hex-project::ReferenceTrack`; real-time playback, click-free A/B monitor
//! crossfade, and concurrent reference spectrum capture live in `hex-audio`.
mod panel;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
mod waveform;

use super::{EditorView, waveform::button};
use crate::theme;
use gpui::{
    Bounds, Context, Div, ExternalPaths, Hsla, MouseButton, PathPromptOptions, Pixels, Stateful,
    div, prelude::*, px, rgb,
};
use hex_audio::reference_player::Snapshot;
use hex_project::{
    AssetId, Command, ElementColor, REFERENCE_GAIN_MAX_MILLIDB, REFERENCE_GAIN_MIN_MILLIDB,
    REFERENCE_SLOT_COUNT, ReferenceSlot, ReferenceTrack, TrackCommand,
};
use hex_session::service::{Request, reference_audio};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const GAIN_STEP_MILLIDB: i32 = 1_000;
// Keep automatic recovery when a missing file returns without decoding on every editor tick.
const LOAD_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoadedReferenceKey {
    project_generation: u64,
    asset: AssetId,
    path: PathBuf,
    output_identity: Option<u64>,
    sample_rate: u32,
}

pub(in crate::editor) struct ReferencePlayerState {
    pub(in crate::editor) visible: bool,
    pub(in crate::editor) compare_spectrum: bool,
    pub(in crate::editor) monitor_reference: bool,
    loaded_key: Option<LoadedReferenceKey>,
    loading_key: Option<LoadedReferenceKey>,
    failed_load: Option<(LoadedReferenceKey, std::time::Instant)>,
    cancel_load: Arc<AtomicBool>,
    audio: Option<Arc<hex_engine::Audio>>,
    read_ahead: Option<Snapshot>,
    reading: Arc<AtomicBool>,
    waveform: Option<Arc<hex_session::CachedWaveform>>,
    integrated_lufs: Option<f32>,
    cached_range_lufs: Option<(u64, u64, Option<f32>)>,
    mix_lufs: Option<f32>,
    last_mix_lufs: Option<f32>,
    last_mix_generation: Option<u64>,
    reference_lufs: Option<f32>,
    volume_match_active: bool,
    volume_match_pending: bool,
    total_frames: u64,
    sample_rate: u32,
    view_start: u64,
    view_end: u64,
    loop_enabled: bool,
    loop_start: u64,
    loop_end: u64,
    applied_gain_millidb: Option<i32>,
    applied_slot: Option<ReferenceSlot>,
    pending_track: Option<ReferenceTrack>,
    snapshot: Option<Snapshot>,
    error: Option<String>,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    gestures: super::waveform_player::Gestures,
}

impl Default for ReferencePlayerState {
    fn default() -> Self {
        Self {
            visible: false,
            compare_spectrum: false,
            monitor_reference: false,
            loaded_key: None,
            loading_key: None,
            failed_load: None,
            cancel_load: Arc::new(AtomicBool::new(false)),
            audio: None,
            read_ahead: None,
            reading: Arc::default(),
            waveform: None,
            integrated_lufs: None,
            cached_range_lufs: None,
            mix_lufs: None,
            last_mix_lufs: None,
            last_mix_generation: None,
            reference_lufs: None,
            volume_match_active: false,
            volume_match_pending: false,
            total_frames: 0,
            sample_rate: 48_000,
            view_start: 0,
            view_end: 0,
            loop_enabled: false,
            loop_start: 0,
            loop_end: 0,
            applied_gain_millidb: None,
            applied_slot: None,
            pending_track: None,
            snapshot: None,
            error: None,
            bounds: Rc::new(Cell::new(None)),
            gestures: Default::default(),
        }
    }
}

impl Drop for ReferencePlayerState {
    fn drop(&mut self) {
        self.cancel_load.store(true, Ordering::Relaxed);
    }
}

impl ReferencePlayerState {
    /// Unity-gain source for pinned analysis, independent of audition and match.
    pub(super) fn terrain_audio(&self) -> Option<&Arc<hex_engine::Audio>> {
        self.audio.as_ref()
    }

    pub(super) fn terrain_anchor(&self) -> u64 {
        if self.loop_enabled {
            self.loop_start
        } else {
            self.current_position()
        }
    }

    pub(super) fn current_position(&self) -> u64 {
        self.snapshot
            .map_or(0, |snap| snap.position)
            .min(self.total_frames)
    }

    pub(super) fn is_playing(&self) -> bool {
        self.snapshot.is_some_and(|snap| snap.playing)
    }

    pub(in crate::editor) fn is_volume_match_pending(&self) -> bool {
        self.volume_match_pending
    }

    pub(super) fn displayed_mix_lufs(&self) -> Option<f32> {
        self.mix_lufs.or(self.last_mix_lufs)
    }

    pub(super) fn displayed_reference_lufs(&self, gain_millidb: i32) -> Option<f32> {
        if self.is_playing()
            && let Some(live) = self.reference_lufs
        {
            return Some(live);
        }
        let unity = if self.loop_enabled
            && let Some((start, end, cached)) = self.cached_range_lufs
            && start == self.loop_start
            && end == self.loop_end
        {
            cached.or(self.integrated_lufs)
        } else {
            self.integrated_lufs
        }?;
        let effective = unity + gain_millidb as f32 / 1_000.0;
        effective.is_finite().then_some(effective)
    }

    fn record_load_failure(&mut self, key: LoadedReferenceKey, error: String) {
        self.failed_load = Some((key, std::time::Instant::now()));
        self.error = Some(error);
    }

    // A decoded file can still have cold pages. Use the existing editor tick
    // even when the waveform is hidden or the Arrangement is stopped.
    fn warm_playback(&mut self, snapshot: Option<Snapshot>, cx: &Context<EditorView>) {
        let (Some(audio), Some(now)) = (&self.audio, snapshot.filter(|s| s.playing)) else {
            self.read_ahead = None;
            return;
        };
        // Half a second of audio, refreshed after a quarter second. Bound
        // the work even at unusually high rates. Seeks and loop edits retarget it.
        let horizon = u64::from(now.sample_rate.min(192_000)) / 2;
        if self.read_ahead.is_some_and(|last| {
            last.generation == now.generation
                && last.loop_enabled == now.loop_enabled
                && last.loop_start == now.loop_start
                && last.loop_end == now.loop_end
                && now.position >= last.position
                && now.position - last.position < horizon / 2
        }) || self.reading.swap(true, Ordering::Relaxed)
        {
            return;
        }
        self.read_ahead = Some(now);
        let audio = Arc::clone(audio);
        let reading = Arc::clone(&self.reading);
        cx.background_executor()
            .spawn(async move {
                let region = now.loop_enabled.then_some(now.loop_start..now.loop_end);
                for frame in
                    super::playback_pages::samples(audio.frames(), now.position, horizon, region)
                {
                    std::hint::black_box(frame);
                }
                reading.store(false, Ordering::Relaxed);
            })
            .detach();
    }

    fn reset_media(&mut self) {
        self.cancel_load.store(true, Ordering::Relaxed);
        self.cancel_load = Arc::new(AtomicBool::new(false));
        self.loaded_key = None;
        self.loading_key = None;
        self.failed_load = None;
        self.error = None;
        self.audio = None;
        self.read_ahead = None;
        self.waveform = None;
        self.integrated_lufs = None;
        self.cached_range_lufs = None;
        self.reference_lufs = None;
        self.volume_match_active = false;
        self.volume_match_pending = false;
        self.total_frames = 0;
        self.view_start = 0;
        self.view_end = 0;
        self.loop_enabled = false;
        self.loop_start = 0;
        self.loop_end = 0;
        self.applied_gain_millidb = None;
        self.applied_slot = None;
        self.pending_track = None;
        self.snapshot = None;
        self.monitor_reference = false;
        self.compare_spectrum = false;
        self.gestures = Default::default();
    }
}

pub(super) fn millidb_to_linear(millidb: i32) -> f32 {
    let clamped = millidb.clamp(REFERENCE_GAIN_MIN_MILLIDB, REFERENCE_GAIN_MAX_MILLIDB);
    10.0_f32.powf(clamped as f32 / 20_000.0)
}

pub(super) fn format_time(frames: u64, sample_rate: u32) -> String {
    let rate = sample_rate.max(1) as f64;
    let total_tenths = ((frames as f64 / rate) * 10.0).floor().max(0.0) as u64;
    let minutes = total_tenths / 600;
    let seconds = (total_tenths % 600) / 10;
    let tenths = total_tenths % 10;
    format!("{minutes:02}:{seconds:02}.{tenths}")
}

impl EditorView {
    pub(in crate::editor) fn has_reference_track(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.project.reference_track().is_some())
    }

    pub(in crate::editor) fn reference_track(&self) -> Option<&ReferenceTrack> {
        let track = self.state.as_ref()?.project.reference_track()?;
        Some(
            self.device_panel
                .reference_player
                .pending_track
                .as_ref()
                .filter(|pending| pending.asset == track.asset)
                .unwrap_or(track),
        )
    }

    pub(in crate::editor) fn is_reference_gain(request: &Request) -> bool {
        let Request::Edit(command) = request else {
            return false;
        };
        matches!(
            command.as_track(),
            Some(TrackCommand::SetReferenceGain { .. })
        )
    }

    pub(in crate::editor) fn reference_edit_waits(&self, request: &Request) -> bool {
        let ordered = match request {
            Request::Edit(command) => matches!(
                command.as_track(),
                Some(
                    TrackCommand::SetReferenceGain { .. }
                        | TrackCommand::SetReferenceActiveSlot { .. }
                        | TrackCommand::SetReferenceSlot { .. }
                        | TrackCommand::CaptureReferenceSlot { .. }
                )
            ),
            Request::Undo | Request::Redo => {
                self.device_panel.reference_player.pending_track.is_some()
            }
            _ => false,
        };
        ordered && (self.worker_requests_pending != 0 || self.audio_publication_pending())
    }

    // Keep rapid relative edits and the audible controls on the latest admitted
    // value until the ordered worker queue settles, including refusals and Undo.
    fn enqueue_reference_edit(&mut self, command: TrackCommand) -> bool {
        let Some(mut pending) = self.reference_track().cloned() else {
            return false;
        };
        match &command {
            TrackCommand::SetReferenceGain { gain_millidb } => pending.gain_millidb = *gain_millidb,
            TrackCommand::SetReferenceActiveSlot { slot } => pending.active_slot = *slot,
            TrackCommand::CaptureReferenceSlot { index, slot } => {
                pending.slots[usize::from(*index)] = Some(slot.clone());
                pending.active_slot = Some(*index);
            }
            TrackCommand::SetReferenceSlot { index, slot } => {
                pending.slots[usize::from(*index)] = slot.clone();
                if slot.is_none() && pending.active_slot == Some(*index) {
                    pending.active_slot = None;
                }
            }
            _ => return false,
        }
        if !self.enqueue(Request::Edit(Command::from(command))) {
            return false;
        }
        self.device_panel.reference_player.pending_track = Some(pending);
        true
    }

    /// Show the reference player in the waveform pane.
    pub(in crate::editor) fn open_reference_player(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.visible = true;
        self.device_panel.sample_recorder.visible = false;
        self.device_panel.reference_player.visible = true;
        self.device_panel.project_spectrum.expanded = true;
        self.tick_project_spectrum(cx);
        cx.notify();
    }

    /// Restore the live waveform without changing reference playback.
    pub(in crate::editor) fn open_live_waveform(&mut self, cx: &mut Context<Self>) {
        self.device_panel.project_spectrum.visible = true;
        self.device_panel.sample_recorder.visible = false;
        self.device_panel.reference_player.visible = false;
        self.tick_project_spectrum(cx);
        cx.notify();
    }

    /// Compact A/B monitor toggle pill displayed in the main transport bar when a
    /// reference track is attached to the project.
    pub(in crate::editor) fn transport_reference_ab_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if !self.has_reference_track() {
            return None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let monitoring_ref = self.device_panel.reference_player.monitor_reference;
        let amber = theme::element_colors(active_theme, ElementColor::Amber);
        let bg = if monitoring_ref {
            rgb(amber.accent)
        } else {
            rgb(active_theme.color(theme::PaletteRole::Surface))
        };
        let fg = if monitoring_ref {
            rgb(active_theme.color(theme::PaletteRole::Background))
        } else {
            rgb(active_theme.color(theme::PaletteRole::Muted))
        };
        Some(
            div()
                .id("transport-reference-ab")
                .debug_selector(|| "transport-reference-ab".into())
                .h(px(20.0))
                .px(px(6.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(if monitoring_ref {
                    amber.accent
                } else {
                    active_theme.color(theme::PaletteRole::Border)
                }))
                .bg(bg)
                .text_color(fg)
                .text_xs()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(theme::text(if monitoring_ref { "ref" } else { "mix" }))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: "toggle reference / mix monitoring (shift+r)".into(),
                    })
                    .into()
                })
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.toggle_reference_audition(cx);
                })),
        )
    }

    /// Open native file picker to load a project-backed reference audio track.
    pub(super) fn prompt_load_reference_track(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(theme::text("choose reference audio track")),
        });
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                view.import_reference_track_path(path, cx);
            });
        })
        .detach();
    }

    pub(in crate::editor) fn import_reference_track_path(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> bool {
        self.device_panel.reference_player.error = None;
        let admitted = self.enqueue(Request::ImportReferenceTrack { path });
        cx.notify();
        admitted
    }

    fn refresh_project_insight_display(&mut self, cx: &mut Context<Self>) {
        self.device_panel
            .project_spectrum
            .invalidate_display_caches();
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
    }

    /// Explicit transport input gives the mix priority. If it is already
    /// running behind the reference, leave its position and play intent alone.
    pub(super) fn toggle_mix_playback(&mut self, clip_cursor: Option<u64>, cx: &mut Context<Self>) {
        if self.device_panel.reference_player.monitor_reference && self.has_reference_track() {
            self.set_reference_audition(false, cx);
            let playing = self
                .audio_status()
                .is_some_and(|s| s.playing.load(Ordering::Acquire));
            if self.device_panel.reference_player.monitor_reference
                || self.desired_playing(playing)
                || self.play_start_in_flight()
                || self.audio_pub.deferred_play.is_some()
                || self.settings.playback.pending.is_some()
                || self.count_remaining().is_some()
                || self.device_panel.sampler_edit_resume.is_some()
                || matches!(
                    self.audio_pub.latency_rebuild,
                    Some(super::audio_admission::LatencyRebuild::Restoring { resume: true, .. })
                )
            {
                return;
            }
        }
        self.toggle_play_with_clip_cursor(clip_cursor);
    }

    /// Quick A/B monitor toggle (`ref` / `mix`), also triggered by `shift-r`.
    pub(in crate::editor) fn toggle_reference_audition(&mut self, cx: &mut Context<Self>) {
        self.set_reference_audition(!self.device_panel.reference_player.monitor_reference, cx);
    }

    fn set_reference_audition(&mut self, next: bool, cx: &mut Context<Self>) {
        if !self.has_reference_track() {
            return;
        }
        if let Some(audio) = self.audio.as_mut() {
            // Start the source before switching away from the mix. Comparison
            // may already be running it in the background.
            let start = if next
                && !audio
                    .control
                    .reference_snapshot()
                    .is_some_and(|s| s.playing)
            {
                audio.control.reference_set_playing(true)
            } else {
                Ok(())
            };
            if let Err(err) = start.and_then(|()| audio.control.reference_set_monitor(next)) {
                self.device_panel.reference_player.error = Some(err.0.into());
                cx.notify();
                return;
            }
            if !next && !self.device_panel.reference_player.compare_spectrum {
                let _ = audio.control.reference_set_playing(false);
            }
            self.device_panel.reference_player.error = None;
            self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
        }
        let changed = self.device_panel.reference_player.monitor_reference != next;
        self.device_panel.reference_player.monitor_reference = next;
        if changed {
            self.refresh_project_insight_display(cx);
        }
        cx.notify();
    }

    /// Toggle overlaid Master + Reference dual-color comparison in the spectrum view.
    pub(in crate::editor) fn toggle_reference_spectrum_compare(&mut self, cx: &mut Context<Self>) {
        if !self.has_reference_track() {
            return;
        }
        let next = !self.device_panel.reference_player.compare_spectrum;
        self.device_panel.reference_player.compare_spectrum = next;
        self.device_panel
            .project_spectrum
            .set_compare_reference(next);
        if next
            && let Some(audio) = self.audio.as_mut()
            && !audio
                .control
                .reference_snapshot()
                .is_some_and(|s| s.playing)
        {
            let _ = audio.control.reference_set_playing(true);
            self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
        }
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
        cx.notify();
    }

    pub(super) fn reference_toggle_play(&mut self, cx: &mut Context<Self>) {
        let playing = self.device_panel.reference_player.is_playing();
        if let Some(audio) = self.audio.as_mut() {
            if let Err(err) = audio.control.reference_set_playing(!playing) {
                self.device_panel.reference_player.error = Some(err.0.into());
            } else {
                self.device_panel.reference_player.error = None;
                self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
            }
        }
        cx.notify();
    }

    pub(super) fn reference_stop(&mut self, cx: &mut Context<Self>) {
        let target = if self.device_panel.reference_player.loop_enabled {
            self.device_panel.reference_player.loop_start
        } else {
            0
        };
        if let Some(audio) = self.audio.as_mut() {
            let _ = audio.control.reference_set_playing(false);
            let _ = audio.control.reference_seek(target);
            self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
        }
        cx.notify();
    }

    pub(super) fn reference_toggle_loop(&mut self, cx: &mut Context<Self>) {
        let next = !self.device_panel.reference_player.loop_enabled;
        let start = self.device_panel.reference_player.loop_start;
        let end = self.device_panel.reference_player.loop_end;
        self.apply_reference_loop(next, start, end, cx);
    }

    pub(super) fn apply_reference_loop(
        &mut self,
        enabled: bool,
        start: u64,
        end: u64,
        cx: &mut Context<Self>,
    ) {
        self.set_reference_loop_range(enabled, start, end);
        // Rematch the final range once, not the whole selection on every pointer event.
        if self.device_panel.reference_player.volume_match_active
            && self.device_panel.reference_player.gestures.drag.is_none()
        {
            let _ = self.apply_reference_lufs_match(cx);
        }
        cx.notify();
    }

    fn set_reference_loop_range(&mut self, enabled: bool, start: u64, end: u64) {
        let total = self.device_panel.reference_player.total_frames;
        let clamped_start = start.min(total);
        let clamped_end = if end == 0 { 0 } else { end.min(total) };
        let (final_start, final_end) = if clamped_end != 0 && clamped_end <= clamped_start {
            (clamped_start, 0)
        } else {
            (clamped_start, clamped_end)
        };
        self.device_panel.reference_player.loop_enabled = enabled;
        self.device_panel.reference_player.loop_start = final_start;
        self.device_panel.reference_player.loop_end = final_end;
        if let Some((cs, ce, _)) = self.device_panel.reference_player.cached_range_lufs
            && (cs != final_start || ce != final_end)
        {
            self.device_panel.reference_player.cached_range_lufs = None;
        }
        if let Some(audio) = self.audio.as_mut() {
            let _ = audio
                .control
                .reference_set_loop(enabled, final_start, final_end);
            self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
        }
    }

    fn reference_seek_to(&mut self, frame: u64, cx: &mut Context<Self>) -> bool {
        let clamped = frame.min(self.device_panel.reference_player.total_frames);
        let Some(audio) = self.audio.as_mut() else {
            return false;
        };
        if let Err(err) = audio.control.reference_seek(clamped) {
            self.device_panel.reference_player.error = Some(err.0.into());
            cx.notify();
            return false;
        }
        self.device_panel.reference_player.snapshot = audio.control.reference_snapshot();
        cx.notify();
        true
    }

    pub(super) fn reference_adjust_gain_millidb(&mut self, delta: i32, cx: &mut Context<Self>) {
        let Some(current) = self.reference_track().map(|r| r.gain_millidb) else {
            return;
        };
        let next = current
            .saturating_add(delta)
            .clamp(REFERENCE_GAIN_MIN_MILLIDB, REFERENCE_GAIN_MAX_MILLIDB);
        self.reference_set_gain_millidb(next, cx);
    }

    pub(super) fn reference_set_gain_millidb(&mut self, gain_millidb: i32, cx: &mut Context<Self>) {
        self.reference_set_gain_millidb_internal(gain_millidb, false, cx);
    }

    fn reference_set_gain_millidb_internal(
        &mut self,
        gain_millidb: i32,
        from_volume_match: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = gain_millidb.clamp(REFERENCE_GAIN_MIN_MILLIDB, REFERENCE_GAIN_MAX_MILLIDB);
        if self.reference_track().map(|r| r.gain_millidb) != Some(clamped)
            && !self.enqueue_reference_edit(TrackCommand::SetReferenceGain {
                gain_millidb: clamped,
            })
        {
            return;
        }
        let rp = &mut self.device_panel.reference_player;
        rp.volume_match_active = from_volume_match;
        rp.volume_match_pending = false;
        if from_volume_match {
            rp.error = None;
        }
        if let Some(audio) = self.audio.as_mut() {
            let _ = audio.control.reference_set_gain(millidb_to_linear(clamped));
            self.device_panel.reference_player.applied_gain_millidb = Some(clamped);
        }
        cx.notify();
    }

    /// Resolve the unity-gain BS.1770-4 LUFS of the currently targeted reference
    /// section (active loop range if looping, otherwise full track integrated LUFS).
    fn reference_target_unity_lufs(&mut self) -> Option<f32> {
        let rp = &mut self.device_panel.reference_player;
        if rp.loop_enabled
            && rp.total_frames > 0
            && (rp.loop_end > rp.loop_start || (rp.loop_start > 0 && rp.loop_end == 0))
            && let Some(audio) = rp.audio.as_deref()
        {
            if let Some((start, end, cached)) = rp.cached_range_lufs
                && start == rp.loop_start
                && end == rp.loop_end
            {
                return cached.or(rp.integrated_lufs);
            }
            let measured =
                reference_audio::measure_reference_range_lufs(audio, rp.loop_start, rp.loop_end);
            rp.cached_range_lufs = Some((rp.loop_start, rp.loop_end, measured));
            return measured.or(rp.integrated_lufs);
        }
        rp.integrated_lufs
    }

    /// Apply LUFS volume match immediately if both project mix LUFS and reference
    /// unity LUFS are available. Returns `true` when matched.
    fn apply_reference_lufs_match(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(mix_lufs) = self.device_panel.reference_player.displayed_mix_lufs() else {
            return false;
        };
        let Some(ref_lufs) = self.reference_target_unity_lufs() else {
            return false;
        };
        let Some(gain_millidb) =
            reference_audio::compute_lufs_match_gain_millidb(mix_lufs, ref_lufs)
        else {
            self.device_panel.reference_player.error =
                Some("signal too quiet to match loudness".into());
            self.device_panel.reference_player.volume_match_pending = false;
            cx.notify();
            return false;
        };
        self.reference_set_gain_millidb_internal(gain_millidb, true, cx);
        true
    }

    /// Match the reference track gain trim to the project mix based on BS.1770-4 LUFS.
    /// If the project mix has not yet played (or the reference is still loading),
    /// arms pending match and applies automatically as soon as both readings arrive.
    pub(super) fn reference_toggle_lufs_match(&mut self, cx: &mut Context<Self>) {
        if !self.has_reference_track() {
            return;
        }
        if self.device_panel.reference_player.volume_match_pending {
            self.device_panel.reference_player.volume_match_pending = false;
            cx.notify();
            return;
        }
        if self.apply_reference_lufs_match(cx) {
            return;
        }
        let rp = &mut self.device_panel.reference_player;
        if rp.displayed_mix_lufs().is_none() || rp.loading_key.is_some() {
            rp.volume_match_pending = true;
            rp.volume_match_active = false;
            rp.error = None;
            let _ = self.tick_project_spectrum(cx);
        } else {
            rp.error = Some("reference audio is silent · cannot match lufs".into());
        }
        cx.notify();
    }

    fn observe_reference_lufs_from_spectrum(&mut self, cx: &mut Context<Self>) -> bool {
        if self.device_panel.reference_player.last_mix_generation != Some(self.project_generation) {
            let rp = &mut self.device_panel.reference_player;
            rp.last_mix_generation = Some(self.project_generation);
            rp.mix_lufs = None;
            rp.last_mix_lufs = None;
            rp.reference_lufs = None;
            rp.volume_match_active = false;
            rp.volume_match_pending = false;
        }
        let result = self
            .device_panel
            .project_spectrum
            .latest_published()
            .filter(|r| r.selection.generation == self.project_generation);
        let live_mix = result
            .and_then(|r| r.main_insight.short_term_lufs)
            .filter(|v| v.is_finite());
        let live_ref = result
            .and_then(|r| r.reference_lufs)
            .filter(|v| v.is_finite());

        let lufs_changed = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(x), Some(y)) => (x - y).abs() >= 0.05,
            (None, None) => false,
            _ => true,
        };
        let rp = &mut self.device_panel.reference_player;
        let prev_mix = rp.displayed_mix_lufs();
        let prev_ref = rp.reference_lufs;
        rp.mix_lufs = live_mix;
        if let Some(mix) = live_mix {
            rp.last_mix_lufs = Some(mix);
        }
        rp.reference_lufs = live_ref;
        let next_mix = rp.displayed_mix_lufs();
        let mut changed = lufs_changed(prev_mix, next_mix) || lufs_changed(prev_ref, live_ref);
        if rp.volume_match_pending && next_mix.is_some() && self.apply_reference_lufs_match(cx) {
            changed = true;
        }
        changed
    }

    fn retire_reference_media(&mut self, cx: &mut Context<Self>) {
        if let Some(audio) = self.audio.as_mut() {
            audio.control.reference_clear();
        }
        self.device_panel.reference_player.reset_media();
        self.device_panel
            .project_spectrum
            .set_compare_reference(false);
        self.refresh_project_insight_display(cx);
    }

    pub(super) fn reference_clear_track(&mut self, cx: &mut Context<Self>) {
        self.retire_reference_media(cx);
        self.enqueue(Request::Edit(Command::from(
            TrackCommand::ClearReferenceTrack,
        )));
        cx.notify();
    }

    fn reference_loop_modified(&self) -> bool {
        let rp = &self.device_panel.reference_player;
        let stored = self
            .reference_track()
            .and_then(|track| track.slots.get(usize::from(track.active_slot?))?.as_ref());
        stored.map_or(rp.loop_end > rp.loop_start, |slot| {
            slot.start_frame != rp.loop_start
                || slot.end_frame.unwrap_or(0) != rp.loop_end
                || slot.loop_enabled != rp.loop_enabled
        })
    }

    fn reference_store_current_loop(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.reference_track() else {
            return;
        };
        let index = track.active_slot.or_else(|| {
            track
                .slots
                .iter()
                .position(Option::is_none)
                .map(|i| i as u8)
        });
        if let Some(index) = index {
            self.reference_store_slot(index, cx);
        } else {
            self.error = Some("shift-click a numbered slot to overwrite it".into());
            cx.notify();
        }
    }

    /// Store current playhead & active loop region into slot `index` (0..4).
    pub(super) fn reference_store_slot(&mut self, index: u8, cx: &mut Context<Self>) {
        if usize::from(index) >= REFERENCE_SLOT_COUNT || !self.has_reference_track() {
            return;
        }
        let playback_frames = self
            .state
            .as_ref()
            .and_then(|state| {
                let reference = state.project.reference_track()?;
                Some(state.project.asset(reference.asset)?.playback_frames())
            })
            .unwrap_or(self.device_panel.reference_player.total_frames);
        if playback_frames == 0 {
            return;
        }
        let state = &self.device_panel.reference_player;
        let has_region = state.loop_end > state.loop_start && state.loop_end <= playback_frames;
        let start_frame = if has_region {
            state.loop_start.min(playback_frames - 1)
        } else {
            state.current_position().min(playback_frames - 1)
        };
        let end_frame = has_region.then_some(state.loop_end.min(playback_frames));
        let loop_enabled = state.loop_enabled;
        let slot = ReferenceSlot {
            start_frame,
            end_frame,
            loop_enabled,
            label: format!("cue {}", index + 1),
        };
        if self.enqueue_reference_edit(TrackCommand::CaptureReferenceSlot {
            index,
            slot: slot.clone(),
        }) {
            self.device_panel.reference_player.applied_slot = Some(slot);
        }
        cx.notify();
    }

    /// Recall a stored cue/loop slot (jump playhead and load its loop setting).
    pub(super) fn reference_recall_slot(&mut self, index: u8, cx: &mut Context<Self>) {
        let Some(slot) = self
            .reference_track()
            .and_then(|r| r.slots.get(usize::from(index)))
            .and_then(|slot| slot.clone())
        else {
            self.reference_store_slot(index, cx);
            return;
        };
        if !self.enqueue_reference_edit(TrackCommand::SetReferenceActiveSlot { slot: Some(index) })
        {
            return;
        }
        self.device_panel.reference_player.applied_slot = Some(slot.clone());
        let loop_end = slot.end_frame.unwrap_or(0);
        self.apply_reference_loop(slot.loop_enabled, slot.start_frame, loop_end, cx);
        self.reference_seek_to(slot.start_frame, cx);
        cx.notify();
    }

    /// Toggle the stored `loop_enabled` option on slot `index` (0..4).
    pub(super) fn reference_toggle_slot_loop(&mut self, index: u8, cx: &mut Context<Self>) {
        let Some(mut slot) = self
            .reference_track()
            .and_then(|r| r.slots.get(usize::from(index)))
            .and_then(|slot| slot.clone())
        else {
            return;
        };
        slot.loop_enabled = !slot.loop_enabled;
        let active = self
            .reference_track()
            .is_some_and(|r| r.active_slot == Some(index));
        if !self.enqueue_reference_edit(TrackCommand::SetReferenceSlot {
            index,
            slot: Some(slot.clone()),
        }) {
            return;
        }
        if active {
            self.device_panel.reference_player.applied_slot = Some(slot.clone());
            self.apply_reference_loop(
                slot.loop_enabled,
                slot.start_frame,
                slot.end_frame.unwrap_or(0),
                cx,
            );
        }
        cx.notify();
    }

    /// Clear stored cue/loop slot `index` (0..4).
    pub(super) fn reference_clear_slot(&mut self, index: u8, cx: &mut Context<Self>) {
        if usize::from(index) >= REFERENCE_SLOT_COUNT || !self.has_reference_track() {
            return;
        }
        self.enqueue_reference_edit(TrackCommand::SetReferenceSlot { index, slot: None });
        cx.notify();
    }

    /// Synchronize the reference track loader, gain trim, and live playback
    /// snapshot with the canonical project and audio output on each editor tick.
    pub(in crate::editor) fn tick_reference_player(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(audio) = self.audio.as_mut() {
            audio.control.reclaim_reference_player();
        }
        if self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
            && self.device_panel.gesture_barriers.is_empty()
        {
            self.device_panel.reference_player.pending_track = None;
        }
        let target = self.state.as_ref().and_then(|state| {
            let reference = self.reference_track()?;
            let asset = state.project.asset(reference.asset)?;
            let offline = state.project.asset_offline(asset.id());
            let path = reference_audio::resolve_reference_asset_path(
                asset,
                state.document_path.as_deref(),
            );
            let output_identity = self
                .audio
                .as_ref()
                .and_then(|audio| audio.control.output_identity());
            let sample_rate = self
                .audio
                .as_ref()
                .map_or(state.project.sample_rate(), |audio| audio.sample_rate);
            Some((
                LoadedReferenceKey {
                    project_generation: self.project_generation,
                    asset: asset.id(),
                    path,
                    output_identity,
                    sample_rate,
                },
                offline,
                reference.gain_millidb,
                reference
                    .active_slot
                    .and_then(|idx| reference.slots.get(usize::from(idx)))
                    .and_then(|slot| slot.clone()),
            ))
        });

        let rp = &self.device_panel.reference_player;
        let has_media = rp.loaded_key.is_some()
            || rp.loading_key.is_some()
            || rp.failed_load.is_some()
            || rp.monitor_reference
            || rp.compare_spectrum;
        let Some((key, offline, gain_millidb, active_slot)) = target else {
            if has_media {
                self.retire_reference_media(cx);
            }
            return has_media;
        };

        if offline {
            let changed = has_media || rp.error.is_none();
            if has_media {
                self.retire_reference_media(cx);
            }
            self.device_panel.reference_player.error =
                Some("reference track is offline · relink missing media".into());
            return changed;
        }

        // A gesture belongs to the old waveform. Its loop can be longer than the
        // replacement, so retire it and stop monitoring before starting the load.
        if rp.loaded_key.as_ref().is_some_and(|old| old != &key)
            || rp.loading_key.as_ref().is_some_and(|old| old != &key)
        {
            let pending = self
                .device_panel
                .reference_player
                .pending_track
                .take()
                .filter(|track| track.asset == key.asset);
            self.retire_reference_media(cx);
            self.device_panel.reference_player.pending_track = pending;
        }

        if self.device_panel.reference_player.applied_gain_millidb != Some(gain_millidb)
            && let Some(audio) = self.audio.as_mut()
        {
            let _ = audio
                .control
                .reference_set_gain(millidb_to_linear(gain_millidb));
            self.device_panel.reference_player.applied_gain_millidb = Some(gain_millidb);
        }

        // A refused edit or history transition may change the saved cue without
        // reloading its audio. Leave unsaved waveform drags alone between changes.
        if self.device_panel.reference_player.loaded_key.as_ref() == Some(&key)
            && self.device_panel.reference_player.applied_slot != active_slot
        {
            if let Some(slot) = &active_slot {
                self.set_reference_loop_range(
                    slot.loop_enabled,
                    slot.start_frame,
                    slot.end_frame.unwrap_or(0),
                );
                self.reference_seek_to(slot.start_frame, cx);
            } else {
                self.set_reference_loop_range(false, 0, 0);
            }
            self.device_panel.reference_player.applied_slot = active_slot.clone();
        }

        let rp = &self.device_panel.reference_player;
        let needs_load = rp.loaded_key.as_ref() != Some(&key)
            && rp.loading_key.as_ref() != Some(&key)
            && rp
                .failed_load
                .as_ref()
                .is_none_or(|(failed, when)| failed != &key || when.elapsed() >= LOAD_RETRY_DELAY);
        if needs_load {
            self.device_panel
                .reference_player
                .cancel_load
                .store(true, Ordering::Relaxed);
            let cancel = Arc::new(AtomicBool::new(false));
            self.device_panel.reference_player.cancel_load = Arc::clone(&cancel);
            self.device_panel.reference_player.loading_key = Some(key.clone());
            self.device_panel.reference_player.failed_load = None;
            self.device_panel.reference_player.error = None;
            let path = key.path.clone();
            let output_rate = key.sample_rate;
            let this = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let worker_cancel = Arc::clone(&cancel);
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        reference_audio::load_reference_audio(&path, output_rate, &worker_cancel)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if !Arc::ptr_eq(&view.device_panel.reference_player.cancel_load, &cancel) {
                        return;
                    }
                    view.device_panel.reference_player.loading_key = None;
                    match result {
                        Ok(loaded) => {
                            let Some(track) = view
                                .reference_track()
                                .filter(|track| track.asset == key.asset)
                            else {
                                return;
                            };
                            let gain_millidb = track.gain_millidb;
                            let active_slot = track
                                .active_slot
                                .and_then(|index| track.slots[usize::from(index)].clone());
                            let load_ok = view.audio.as_mut().map_or(Ok(1), |audio| {
                                let res = audio.control.reference_load(Arc::clone(&loaded.audio));
                                if res.is_ok() {
                                    let _ = audio
                                        .control
                                        .reference_set_gain(millidb_to_linear(gain_millidb));
                                    if let Some(slot) = active_slot.as_ref() {
                                        let _ = audio.control.reference_set_loop(
                                            slot.loop_enabled,
                                            slot.start_frame,
                                            slot.end_frame.unwrap_or(0),
                                        );
                                        let _ = audio.control.reference_seek(slot.start_frame);
                                    }
                                }
                                res
                            });
                            match load_ok {
                                Ok(_) => {
                                    let rp = &mut view.device_panel.reference_player;
                                    rp.loaded_key = Some(key);
                                    rp.audio = Some(loaded.audio);
                                    rp.waveform = Some(loaded.waveform);
                                    rp.integrated_lufs = loaded.integrated_lufs;
                                    rp.cached_range_lufs = None;
                                    rp.total_frames = loaded.total_frames;
                                    rp.sample_rate = loaded.sample_rate;
                                    rp.view_start = 0;
                                    rp.view_end = loaded.total_frames;
                                    rp.applied_gain_millidb = Some(gain_millidb);
                                    rp.applied_slot = active_slot.clone();
                                    if let Some(slot) = active_slot {
                                        rp.loop_enabled = slot.loop_enabled;
                                        rp.loop_start = slot.start_frame.min(loaded.total_frames);
                                        rp.loop_end =
                                            slot.end_frame.unwrap_or(0).min(loaded.total_frames);
                                    } else {
                                        rp.loop_enabled = false;
                                        rp.loop_start = 0;
                                        rp.loop_end = 0;
                                    }
                                    rp.snapshot = view
                                        .audio
                                        .as_ref()
                                        .and_then(|a| a.control.reference_snapshot());
                                    rp.error = None;
                                    if view.device_panel.reference_player.volume_match_pending {
                                        let _ = view.apply_reference_lufs_match(cx);
                                    }
                                }
                                Err(err) => {
                                    view.device_panel
                                        .reference_player
                                        .record_load_failure(key, err.0.into());
                                }
                            }
                        }
                        Err(reason) => {
                            view.device_panel
                                .reference_player
                                .record_load_failure(key, reason);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return true;
        }

        let lufs_changed = self.observe_reference_lufs_from_spectrum(cx);
        let snapshot = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.reference_snapshot());
        self.device_panel
            .reference_player
            .warm_playback(snapshot, cx);
        let changed = self.device_panel.reference_player.snapshot != snapshot;
        let prev_monitor = self.device_panel.reference_player.monitor_reference;
        if changed {
            self.device_panel.reference_player.snapshot = snapshot;
            if let Some(snap) = snapshot {
                self.device_panel.reference_player.monitor_reference = snap.monitor_reference;
            }
        }
        let monitor_changed = self.device_panel.reference_player.monitor_reference != prev_monitor;
        if monitor_changed {
            self.refresh_project_insight_display(cx);
        }
        monitor_changed || ((changed || lufs_changed) && self.device_panel.reference_player.visible)
    }
}
