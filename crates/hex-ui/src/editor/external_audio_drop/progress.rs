//! UI custody lasts until the matching batch receipt installs or refuses the edit.
//! Placeholder tracks have no project identities or editable controls.
use super::{loading_waveform, *};
use crate::{
    editor::track_proposals::{Anchor, TrackProposal},
    theme::{self, PaletteRole as Color},
};
use gpui::{AnyElement, Div, div, prelude::*, px, relative, rgb};
use hex_session::import_batch_decode::{
    AudioBatchControl, AudioBatchPhase as Phase, AudioBatchProgress, LoadingWaveformPreview,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub(in crate::editor) struct ImportDisplay {
    control: Arc<AudioBatchControl>,
    generation: u64,
    names: Vec<String>,
    lengths: Vec<Option<u64>>,
    waveforms: Vec<Option<LoadingWaveformPreview>>,
    live_waveform_revision: u64,
    weights: Vec<f64>,
    destination: AudioBatchDestination,
    rows: usize,
    installed: usize,
    parts: Option<Parts>,
    background: Option<BackgroundStage>,
    began: Instant,
    preparing: Option<Instant>,
    last_change: Instant,
    fraction: f64,
    elapsed: u64,
}

enum BackgroundStage {
    Plan(std::sync::mpsc::Receiver<hex_session::import_batch_decode::BackgroundAudioRead>),
    Reading(std::sync::mpsc::Receiver<Request>),
}

struct Parts {
    paths: std::vec::IntoIter<PathBuf>,
    options: hex_session::import_batch::AudioImportOptions,
    stopped: bool,
}

pub(super) fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "queued",
        Phase::Checking => "checking files",
        Phase::Decoding => "reading audio",
        Phase::Converting => "converting audio",
        Phase::Verifying => "verifying file",
        Phase::Waveform => "building waveform",
        Phase::Prepared => "file ready",
        Phase::Compiling => "preparing playback",
        Phase::Committing => "activating playback",
        Phase::Completed => "finishing",
        Phase::Canceled => "canceled",
        Phase::Failed => "failed",
    }
}

fn clock(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn remaining(fraction: f64, active: Duration, stalled: Duration) -> Option<u64> {
    if !(0.01..1.).contains(&fraction) || active.as_secs() < 1 || stalled.as_secs() >= 5 {
        return None;
    }
    Some((active.as_secs_f64() * (1. - fraction) / fraction).ceil() as u64)
}

impl ImportDisplay {
    pub(super) fn whole_progress(&self, mut p: AudioBatchProgress) -> AudioBatchProgress {
        if let Some(parts) = &self.parts {
            p.member = self.installed + 1;
            p.completed_members += self.installed;
            p.total_members = self.rows;
            p.cancellation_requested |= parts.stopped;
        }
        p
    }

    pub(in crate::editor) fn installed_count(&self) -> usize {
        self.installed
    }

    pub(super) fn ready_count(&self, progress: AudioBatchProgress) -> usize {
        if self.parts.is_some() {
            self.installed
        } else {
            progress.completed_members
        }
    }

    pub(super) fn stop_parts(&mut self) {
        if let Some(parts) = &mut self.parts {
            parts.stopped = true;
        }
    }

    pub(super) fn observe(&mut self, p: AudioBatchProgress) -> bool {
        let now = Instant::now();
        let elapsed = now.duration_since(self.began).as_secs();
        let changed = self.elapsed != elapsed;
        self.elapsed = elapsed;
        if !matches!(p.phase, Phase::Queued | Phase::Checking) {
            self.preparing.get_or_insert(now);
            let i = p.completed_members.min(self.names.len());
            let partial = f64::from(p.member_progress) / 1000.;
            let fraction = if i == self.names.len() {
                1.
            } else {
                (self.weights[i] + partial * (self.weights[i + 1] - self.weights[i]))
                    / self.weights[self.names.len()]
            };
            if fraction > self.fraction {
                self.fraction = fraction;
                self.last_change = now;
            }
        }
        changed
    }

    /// Observe any newly published live waveform prefix from `control` via a
    /// single atomic revision check. Keeps the last known preview when the
    /// worker clears its slot on completion so placeholder tracks never flicker
    /// blank before the matching commit receipt installs the real clip.
    pub(super) fn observe_live_waveform(&mut self, control: &AudioBatchControl) -> bool {
        let revision = control.live_waveform_revision();
        if revision == self.live_waveform_revision {
            return false;
        }
        self.live_waveform_revision = revision;
        let Some(preview) = control.live_waveform() else {
            return false;
        };
        let member = if self.parts.is_some() {
            self.installed.saturating_add(preview.member_index)
        } else {
            preview.member_index
        };
        if member >= self.waveforms.len() {
            return false;
        }
        if self.lengths.len() <= member {
            self.lengths.resize(self.waveforms.len(), None);
        }
        if self.lengths[member].is_none() && preview.total_frames > 0 {
            self.lengths[member] = Some(preview.total_frames);
        }
        self.waveforms[member] = Some(preview);
        true
    }
}

impl EditorView {
    /// Separate tracks can be admitted independently. Freeze policy and all
    /// placeholders at drop; only one native publication may be in flight.
    pub(super) fn start_import_parts(&mut self, request: Request) {
        let request = match self.capture_audio_import_policy(request) {
            Ok(request) => request,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        let Some(mut display) = self.capture_import_display(&request) else {
            return;
        };
        let Request::ImportAudioBatch {
            paths,
            mut options,
            context,
            ..
        } = request
        else {
            return;
        };
        options.stacked_part = true;
        options.history_group = Some(context.revision);
        display.parts = Some(Parts {
            paths: paths.into_iter(),
            options,
            stopped: false,
        });
        self.submit_import_part(display, context);
    }

    fn submit_import_part(&mut self, mut display: ImportDisplay, context: AudioBatchContext) {
        let Some(parts) = display.parts.as_mut() else {
            return;
        };
        let Some(path) = parts.paths.next() else {
            return;
        };
        let (mut request, control) =
            match Request::audio_batch(vec![path], display.destination, context) {
                Ok(pair) => pair,
                Err(error) => {
                    self.error = Some(error.into());
                    return;
                }
            };
        if let Request::ImportAudioBatch { options, .. } = &mut request {
            *options = parts.options;
        }
        self.start_background_read(request, control, display);
    }

    pub(super) fn start_background_read(
        &mut self,
        mut request: Request,
        control: Arc<AudioBatchControl>,
        mut display: ImportDisplay,
    ) {
        let Request::ImportAudioBatch {
            work,
            options,
            context,
            ..
        } = &mut request
        else {
            return;
        };
        options.history_group.get_or_insert(context.revision);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        *work = hex_session::import_batch_decode::AudioBatchWork::Plan(send);
        if self.enqueue_captured_audio_import(request) {
            display.background = Some(BackgroundStage::Plan(receive));
            display.control = Arc::clone(&control);
            display.live_waveform_revision = 0;
            self.persistence.import_display = Some(display);
            self.persistence.audio_batch = Some(control);
            self.persistence.audio_batch_progress = None;
            self.error = None;
            self.poll_audio_batch();
        }
    }

    pub(in crate::editor) fn poll_background_import(&mut self, cx: &mut Context<Self>) -> bool {
        use std::sync::mpsc::{TryRecvError, sync_channel};
        let reorder_active = self.track_reorder_active();
        let Some(display) = self.persistence.import_display.as_mut() else {
            return false;
        };
        let Some(stage) = display.background.as_mut() else {
            return false;
        };
        match stage {
            BackgroundStage::Plan(receive) => match receive.try_recv() {
                Ok(job) => {
                    let (send, receive) = sync_channel(1);
                    *stage = BackgroundStage::Reading(receive);
                    cx.background_executor()
                        .spawn(async move {
                            let _ = send.try_send(job.read());
                        })
                        .detach();
                }
                // Refused admission delivers its exact error through the regular receipt.
                Err(_) => return false,
            },
            BackgroundStage::Reading(receive) => {
                // Installing a read advances the revision frozen by a track drag.
                // Keep the result in the one-slot mailbox through release and
                // acknowledgement, or until the gesture is cancelled.
                if reorder_active
                    || self.device_panel.gesture.snapshot().is_some()
                    || self.device_panel.gesture.has_pending_terminal()
                    || !self.device_panel.gesture_barriers.is_empty()
                {
                    return false;
                }
                let request = match receive.try_recv() {
                    Ok(request) => request,
                    Err(TryRecvError::Empty) => return false,
                    Err(TryRecvError::Disconnected) => {
                        self.error =
                            Some("audio import worker ended before completing the read".into());
                        self.persistence.import_display = None;
                        self.persistence.audio_batch = None;
                        self.persistence.audio_batch_progress = None;
                        return true;
                    }
                };
                display.background = None;
                let original = self.persistence.import_display.take();
                if self.enqueue_captured_audio_import(request) {
                    self.persistence.import_display = original;
                } else {
                    self.persistence.audio_batch = None;
                    self.persistence.audio_batch_progress = None;
                }
            }
        }
        true
    }

    pub(in crate::editor) fn continue_import(&mut self, mut display: ImportDisplay, success: bool) {
        let Some(parts) = &display.parts else { return };
        if self.project_generation != display.generation {
            return;
        }
        display.installed += usize::from(success);
        if !success
            || parts.stopped
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            self.status = format!(
                "import stopped · {}/{} tracks kept",
                display.installed, display.rows
            );
            if let Some(error) = self.error.take() {
                self.error = Some(error.with_context(&self.status));
            }
            return;
        }
        if display.installed == display.rows {
            self.status = format!("{} tracks imported · one undo", display.rows);
            return;
        }
        // A short file may finish between polls. Count its full weight at
        // acknowledgement even if no preparation ticks reached the UI.
        display.preparing.get_or_insert(display.began);
        display.fraction = display.weights[display.installed] / display.weights[display.rows];
        display.last_change = Instant::now();
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let context = AudioBatchContext {
            project_generation: self.project_generation,
            revision: state.revision,
            active_gesture: false,
        };
        self.submit_import_part(display, context);
    }

    pub(in crate::editor) fn capture_import_display(
        &self,
        request: &Request,
    ) -> Option<ImportDisplay> {
        let Request::ImportAudioBatch {
            paths,
            destination,
            options,
            control,
            context,
            ..
        } = request
        else {
            return None;
        };
        // Each part inherits the complete frozen selection and progress display.
        if options.history_group.is_some() {
            return None;
        }

        let rows = if matches!(destination, AudioBatchDestination::NewTracks { .. }) {
            if options.sequence_on_new_track {
                1
            } else {
                paths.len()
            }
        } else {
            0
        };
        let mut lengths = self
            .interaction
            .external_audio_hover
            .as_ref()
            .filter(|h| h.paths.as_ref() == paths.as_slice())
            .map(|h| h.lengths.clone())
            .unwrap_or_default();
        // Use clip durations when the whole selection was probed. Otherwise
        // each file has equal weight. Freeze the denominator at admission.
        let weighted = lengths.len() == paths.len() && lengths.iter().all(Option::is_some);
        lengths.resize(paths.len(), None);
        let mut weights = Vec::with_capacity(paths.len() + 1);
        weights.push(0.);
        for i in 0..paths.len() {
            weights.push(
                weights[i]
                    + if weighted {
                        lengths[i].unwrap_or(1).max(1) as f64
                    } else {
                        1.
                    },
            );
        }
        let now = Instant::now();
        Some(ImportDisplay {
            control: control.clone(),
            generation: context.project_generation,
            destination: *destination,
            rows,
            installed: 0,
            parts: None,
            background: None,
            names: paths
                .iter()
                .map(|p| {
                    hex_session::service::text::verbatim(
                        p.file_name().unwrap_or_default().to_string_lossy(),
                    )
                })
                .collect(),
            lengths,
            waveforms: vec![None; paths.len()],
            live_waveform_revision: 0,
            weights,
            began: now,
            last_change: now,
            preparing: None,
            fraction: 0.,
            elapsed: 0,
        })
    }

    fn active_import(&self) -> Option<&ImportDisplay> {
        let active = self.persistence.audio_batch.as_ref()?;
        self.persistence
            .import_display
            .as_ref()
            .filter(|d| d.generation == self.project_generation && Arc::ptr_eq(&d.control, active))
    }

    pub(in crate::editor) fn import_track_anchors(&self) -> impl Iterator<Item = Anchor> + '_ {
        self.active_import().into_iter().flat_map(|d| {
            let anchor = match d.destination {
                AudioBatchDestination::NewTracks { before_track, .. } => before_track,
                _ => None,
            };
            (d.installed..d.rows).map(move |row| (anchor, TrackProposal::AudioImport(row)))
        })
    }

    pub(in crate::editor) fn import_header(
        &self,
        row: usize,
        width: f32,
        theme: impl theme::ThemeSource,
    ) -> Div {
        let active_theme = theme.active_theme();
        let display = self.active_import();
        let label = match (display, self.persistence.audio_batch_progress) {
            (_, Some(p)) if p.cancellation_requested => "canceling…",
            (_, Some(p)) if p.completed_members == p.total_members => "activating…",
            (Some(d), Some(p)) if d.rows > 1 && row < p.completed_members => "activating…",
            (Some(d), Some(p)) if d.rows > 1 && row + 1 > p.member => "queued",
            _ => "importing…",
        };
        let name = display
            .and_then(|d| d.names.get(row))
            .map_or("", String::as_str);
        div()
            .w(px(width))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(theme::color_in(active_theme, Color::Raised)))
            .text_color(rgb(theme::color_in(active_theme, Color::Muted)))
            .text_xs()
            .px_2()
            .overflow_hidden()
            .child(theme::text(label))
            .child(div().truncate().child(theme::text(name)))
    }

    fn pending_audio_clip_elements(
        &self,
        d: &ImportDisplay,
        start: u64,
        range: std::ops::Range<usize>,
        viewport: crate::editor::viewport::Viewport,
        width: f64,
        active_theme: theme::ActiveTheme,
    ) -> Vec<Div> {
        let amplitude_scale = self
            .timeline_caches
            .waveform_geometry_cache
            .amplitude_scale();
        let vertical_zoom = self.timeline_caches.waveform_geometry_cache.vertical_zoom();
        let scale = width / viewport.length.max(1) as f64;
        let mut x = (i128::from(start) - i128::from(viewport.start)) as f64 * scale;
        let mut visible_end = 0.;
        let mut clips = Vec::new();
        for i in range {
            if x >= width {
                break;
            }
            let clip_start_x = x;
            let left = x.max(0.).round();
            let clip_width_px = d
                .lengths
                .get(i)
                .copied()
                .flatten()
                .map_or(96., |n| n as f64 * scale);
            x += clip_width_px;
            let right = x.round().max(left + 1.).min(width);
            if x > 0. && right > left && right > visible_end {
                visible_end = right;
                let span = clip_width_px.max(1e-6);
                let vis_frac_start = ((left - clip_start_x) / span).clamp(0.0, 1.0);
                let vis_frac_end = ((right - clip_start_x) / span).clamp(0.0, 1.0);
                let preview = d.waveforms.get(i).and_then(Clone::clone);
                clips.push(loading_waveform::loading_clip_element(
                    loading_waveform::LoadingClipElementSpec {
                        left: left as f32,
                        width: (right - left) as f32,
                        name: &d.names[i],
                        preview,
                        vis_frac_start,
                        vis_frac_end,
                        amplitude_scale,
                        vertical_zoom,
                        member_index: i,
                        active_theme,
                    },
                ));
            }
        }
        clips
    }

    /// Live filling loading clips targeting an existing Arrangement track.
    pub(in crate::editor) fn pending_audio_clips_for_track(
        &self,
        track_id: hex_project::TrackId,
        viewport: crate::editor::viewport::Viewport,
        theme: impl theme::ThemeSource,
    ) -> Vec<AnyElement> {
        let Some(d) = self.active_import() else {
            return Vec::new();
        };
        let AudioBatchDestination::Track { track, start } = d.destination else {
            return Vec::new();
        };
        if track != track_id {
            return Vec::new();
        }
        let Some(bounds) = self.timeline_caches.arrangement_bounds else {
            return Vec::new();
        };
        let width = f64::from((bounds.width - self.track_header_width()).max(1.));
        self.pending_audio_clip_elements(
            d,
            start,
            0..d.names.len(),
            viewport,
            width,
            theme.active_theme(),
        )
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect()
    }

    pub(in crate::editor) fn pending_audio_row(
        &self,
        row: usize,
        theme: impl theme::ThemeSource,
    ) -> Div {
        let active_theme = theme.active_theme();
        let header = self.track_header_width();
        let mut lane = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden();
        if let Some(d) = self.active_import()
            && let AudioBatchDestination::NewTracks { start, .. } = d.destination
            && let Some(state) = &self.state
            && let Some(bounds) = self.timeline_caches.arrangement_bounds
        {
            let viewport = self.visible_viewport(state.timeline_frames);
            let width = f64::from((bounds.width - header).max(1.));
            let end = if d.rows == 1 { d.names.len() } else { row + 1 };
            lane = lane.children(self.pending_audio_clip_elements(
                d,
                start,
                row..end,
                viewport,
                width,
                active_theme,
            ));
        }
        div()
            .debug_selector(move || format!("import-track-{row}"))
            .flex()
            .w_full()
            .h(px(crate::editor::tracks::TRACK_ROW_HEIGHT))
            .bg(rgb(theme::color_in(active_theme, Color::Surface)))
            .border_b_1()
            .border_color(rgb(theme::color_in(active_theme, Color::Border)))
            .children([lane, self.import_header(row, header, active_theme)])
    }

    pub(in crate::editor) fn import_progress_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let control = self.persistence.audio_batch.as_ref()?;
        let p = self
            .persistence
            .audio_batch_progress
            .unwrap_or_else(|| control.progress());
        let d = self.active_import();
        let cancel = p.cancellation_requested;
        let finishing = matches!(
            p.phase,
            Phase::Compiling | Phase::Committing | Phase::Completed
        );
        let terminal = matches!(p.phase, Phase::Completed | Phase::Failed | Phase::Canceled);
        let phase = if cancel && !terminal {
            "canceling…"
        } else {
            phase_name(p.phase)
        };
        let fraction = d.map_or(0., |d| d.fraction);
        let index = p.member.saturating_sub(1);
        let name = d
            .and_then(|d| d.names.get(index))
            .map_or("", String::as_str);
        let mut title = div()
            .flex()
            .justify_between()
            .items_center()
            .child(theme::text(format!("audio import · {phase}")));
        let accent = rgb(theme::color_in(active_theme, Color::Primary));
        let more = d.is_some_and(|display| {
            display
                .parts
                .as_ref()
                .is_some_and(|parts| parts.paths.len() > 0)
        });
        if !cancel && (more || (!terminal && p.phase != Phase::Committing)) {
            title = title.child(
                div()
                    .id("cancel-audio-import")
                    .debug_selector(|| "cancel-audio-import".into())
                    .cursor_pointer()
                    .text_color(accent)
                    .child(theme::text("cancel"))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.cancel_audio_batch(cx);
                    })),
            );
        }
        let elapsed = clock(d.map_or(0, |d| d.elapsed));
        let timing = if cancel || terminal || finishing || fraction >= 1. {
            format!("{elapsed} elapsed")
        } else {
            let eta = d
                .and_then(|d| remaining(fraction, d.preparing?.elapsed(), d.last_change.elapsed()));
            let wait = eta.map_or_else(
                || "estimating…".into(),
                |s| format!("~{} for files", clock(s)),
            );
            format!(
                "{}% · {elapsed} elapsed · {wait}",
                (fraction * 100.).floor() as u32
            )
        };
        let detail = if let Some(display) = d.filter(|display| display.parts.is_some()) {
            format!("{}/{} ready · {name}", display.installed, p.total_members)
        } else if finishing {
            format!("{}/{} files prepared", p.completed_members, p.total_members)
        } else {
            format!("{}/{} · {name}", index + 1, p.total_members)
        };
        Some(
            div()
                .debug_selector(|| "audio-import-progress".into())
                .absolute()
                .bottom(px(30.))
                .right(px(8.))
                .w(px(360.))
                .max_w(relative(0.96))
                .occlude()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .text_xs()
                .bg(rgb(theme::color_in(active_theme, Color::Surface)))
                .border_1()
                .border_color(rgb(theme::color_in(active_theme, Color::Border)))
                .children([title, div().truncate().child(theme::text(detail))])
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .bg(rgb(theme::color_in(active_theme, Color::Border)))
                        .child(
                            div()
                                .h_full()
                                .w(relative(fraction.min(0.99) as f32))
                                .bg(accent),
                        ),
                )
                .child(theme::text(timing)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn estimates_require_recent_measured_progress() {
        let elapsed = Duration::from_secs(10);
        assert_eq!(remaining(0.25, elapsed, Duration::ZERO), Some(30));
        for fraction in [0., 0.001, 1.] {
            assert_eq!(remaining(fraction, elapsed, Duration::ZERO), None);
        }
        assert_eq!(remaining(0.25, elapsed, elapsed), None);
        assert_eq!(remaining(0.25, Duration::ZERO, Duration::ZERO), None);
    }

    #[test]
    fn import_display_observes_live_waveform_updates_backfills_length_and_avoids_idle_repaints() {
        let dir = crate::test_temp::TestTempDir::new("hex-ui-loading-waveform");
        let wav_path = dir.path().join("kick.wav");
        let frames: u32 = 2048;
        let data_bytes = frames * 2;
        let mut bytes = Vec::with_capacity(44 + data_bytes as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&(48_000_u32 * 2).to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let sample: i16 = if i % 2 == 0 { 12_000 } else { -12_000 };
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&wav_path, &bytes).unwrap();

        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(16 * 1024 * 1024, 1_000_000, 64, 4096),
            64 * 1024,
        );
        let reservation = hex_session::SourcePlanReservation {
            reader: limits,
            max_retained_sources: 16,
            max_path_bytes: 16 * 1024,
            max_manifest_bytes: 64 * 1024,
        };
        let mut session = hex_session::Session::new_with_audio_mode(
            48_000,
            8,
            64, // force verified file-backed path for 2048-frame WAV
            hex_session::DocumentAudioMode::Resident,
            Some(reservation),
        )
        .unwrap();
        let context = AudioBatchContext {
            project_generation: 1,
            revision: 1,
            active_gesture: false,
        };
        let op = hex_session::import_batch_decode::AudioBatchImport::capture(
            vec![wav_path],
            AudioBatchDestination::NewTracks {
                before_track: None,
                start: 0,
            },
            &session,
            context,
        )
        .unwrap();
        let control = op.control();

        let now = Instant::now();
        let mut display = ImportDisplay {
            control: Arc::clone(&control),
            generation: 1,
            names: vec!["kick.wav".into(), "snare.wav".into()],
            lengths: vec![None, None],
            waveforms: vec![None, None],
            live_waveform_revision: 0,
            weights: vec![0.0, 1.0, 2.0],
            destination: AudioBatchDestination::NewTracks {
                before_track: None,
                start: 0,
            },
            rows: 2,
            installed: 1, // Simulates second stacked part in flight.
            parts: Some(Parts {
                paths: Vec::new().into_iter(),
                options: Default::default(),
                stopped: false,
            }),
            background: None,
            began: now,
            preparing: None,
            last_change: now,
            fraction: 0.0,
            elapsed: 0,
        };

        // Before reading begins, no repaint is triggered.
        assert!(!display.observe_live_waveform(&control));
        assert!(display.waveforms[1].is_none());

        let mut observed_updates = 0usize;
        op.run(&mut session, None, || {
            if display.observe_live_waveform(&control) {
                observed_updates += 1;
                // Second poll at same revision must not trigger an idle repaint.
                assert!(!display.observe_live_waveform(&control));
            }
            context
        })
        .unwrap();

        assert!(observed_updates >= 1);
        assert!(display.waveforms[0].is_none());
        let preview = display.waveforms[1]
            .as_ref()
            .expect("second stacked track received live waveform preview");
        assert_eq!(preview.total_frames, u64::from(frames));
        assert_eq!(preview.bins.len(), preview.total_bins);
        // Unknown clip length was backfilled from the live waveform preview.
        assert_eq!(display.lengths[1], Some(u64::from(frames)));

        // After terminal completion clears control's slot, display retains the last
        // preview (preventing a 1-frame blank flicker before the commit receipt arrives).
        assert!(control.live_waveform().is_none());
        assert!(!display.observe_live_waveform(&control));
        assert!(display.waveforms[1].is_some());
    }
}
