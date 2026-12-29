//! The global spectrum slot can display the native take recorder. The editor
//! owns project-scoped arm intent and the displayed recent list. The native
//! output confirms PCM and the dedicated worker owns the file operations.

use super::{EditorView, waveform::toggle_button_with_style};
use crate::theme;
use gpui::{Context, Div, Stateful, div, prelude::*, px, rgb};
use hex_audio::{
    rolling_recorder::{RollingKeepJob, RollingSource, RollingWorker, RollingWriteError},
    sample_recording::{
        End, OutputCaptureId, Phase, Source, Take, TakeWriteError, TakeWriteJob, spawn_take_writer,
    },
};
use std::{
    path::Path,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod beat_guides;
mod excerpt;
#[cfg(feature = "ui-test-support")]
pub(super) mod layout_fixture;
mod panel;
use super::waveform_player as selection;
mod waveform;

// A single take from every supported source must remain reachable.
const RECENT_LIMIT: usize = hex_engine::MAX_OUTPUT_CAPTURES + 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Arm {
    Output(OutputCaptureId),
    Main,
}
impl Arm {
    fn source(self) -> Source {
        match self {
            Self::Output(OutputCaptureId::Track(id)) => Source::Track(id.value()),
            Self::Output(OutputCaptureId::Return(id)) => Source::Return(id),
            Self::Main => Source::Main,
        }
    }
    fn identity(self, mode: super::EditorMode) -> (&'static str, u64) {
        match self.source() {
            Source::Track(id) => match mode {
                super::EditorMode::Arrangement => ("track-audio-arm", id),
                super::EditorMode::Session => ("console-track-arm", id),
            },
            Source::Return(id) => ("sample-arm-return", id.value()),
            Source::Main => ("sample-arm-main", 0),
        }
    }
}

struct RollingCollector {
    output: u64,
    worker: RollingWorker,
}

impl RollingCollector {
    fn buffered_seconds(&self) -> f64 {
        self.worker.buffered_seconds()
    }

    fn current_frames(&self) -> usize {
        self.worker.current_frames()
    }

    fn switched(&mut self, generation: u64, source: RollingSource, epoch: u64) {
        self.worker.switched(generation, source, epoch);
    }
}

struct KeepJob {
    worker: RollingKeepJob,
    name: String,
}

#[derive(Default)]
pub(super) struct Recorder {
    pub(super) visible: bool,
    generation: Option<u64>,
    revision: Option<u64>,
    armed: Vec<Arm>,
    job: Option<Job>,
    phase: Option<Phase>,
    rolling: Option<RollingCollector>,
    rolling_source: Option<RollingSource>,
    keep_job: Option<KeepJob>,
    recent: Vec<Row>,
    waveform: Option<waveform::Waveform>,
    live: Option<std::sync::Arc<hex_audio::sample_recording::TakeWaveform>>,
    audition_job: bool,
    error: Option<String>,
}

impl Recorder {
    pub(super) fn is_armed(&self, generation: u64, arm: Arm) -> bool {
        self.generation == Some(generation) && self.armed.contains(&arm)
    }

    /// Join active sample-take, rolling-history, and keep-WAV workers within `timeout`.
    /// Callers must first stop the paired audio output sample/rolling capture controls.
    pub(super) fn shutdown(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let remaining = || {
            deadline
                .and_then(|d| d.checked_duration_since(Instant::now()))
                .unwrap_or(Duration::ZERO)
        };
        let mut ok = true;
        if let Some(mut collector) = self.rolling.take() {
            ok &= collector.worker.shutdown(remaining());
        }
        if let Some(mut keep) = self.keep_job.take() {
            ok &= keep.worker.shutdown(remaining());
        }
        if let Some(mut job) = self.job.take() {
            ok &= job.worker.shutdown(remaining());
        }
        self.phase = None;
        self.live = None;
        ok
    }
}

struct Job {
    worker: TakeWriteJob,
    names: Vec<(Source, String)>,
    output: u64,
}

#[derive(Clone)]
struct Row {
    name: String,
    take: Take,
}

// The waveform adapter uses an icon-width hit target. Recorder labels
// need their own text-sized surfaces, including their horizontal padding.
fn button(
    theme: impl theme::ThemeSource,
    label: &'static str,
    tooltip: &'static str,
    id: (&'static str, u64),
) -> Stateful<Div> {
    super::waveform::button(theme, label, tooltip, id)
        .w_auto()
        .px_1()
        .whitespace_nowrap()
        .debug_selector(move || id.0.into())
}

impl EditorView {
    fn sample_source_name(&self, source: Source) -> Option<&str> {
        let project = &self.state.as_ref()?.project;
        match source {
            Source::Track(id) => project
                .tracks()
                .iter()
                .find(|track| track.id().value() == id)
                .map(hex_project::Track::name),
            Source::Return(id) => project
                .return_tracks()
                .iter()
                .find(|track| track.id() == id)
                .map(hex_project::ReturnTrack::name),
            Source::Main => Some("main"),
        }
    }

    pub(super) fn record_arm_button(&self, arm: Arm, cx: &mut Context<Self>) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let generation = self.project_generation;
        let sampling = self.device_panel.sample_recorder.is_armed(generation, arm);
        let track = match arm {
            Arm::Output(OutputCaptureId::Track(id)) => Some(id),
            _ => None,
        };
        let recording = track.is_some_and(|id| self.is_track_armed(id));
        let locked = track.is_some_and(|id| self.recording.mode.arm_locked(generation, id));
        let can_record = self.audio_pub.document_audio_mode
            == hex_session::DocumentAudioMode::Resident
            && track
                .and_then(|id| self.state.as_ref()?.project.track(id))
                .is_some_and(|t| !t.is_group());
        let (glyph, background, text) = if sampling {
            let cyan = theme::element_colors(active_theme, hex_project::ElementColor::Cyan);
            ("◉", cyan.accent, cyan.accent_text)
        } else if locked {
            let amber = theme::element_colors(active_theme, hex_project::ElementColor::Amber);
            ("●", amber.accent, amber.accent_text)
        } else if recording {
            (
                "●",
                active_theme.color(theme::PaletteRole::Recording),
                active_theme.color(theme::PaletteRole::Background),
            )
        } else {
            let (bg, fg) = super::track_gain::activator_colors(active_theme, false);
            (if can_record { "○" } else { "◉" }, bg, fg)
        };
        let hint = match (track, can_record, sampling, recording) {
            (None, _, true, _) => "disarm for sampling",
            (None, _, false, _) => "arm for sampling",
            (_, false, true, _) => shortcut!(option, "+click to disarm sampling"),
            (_, false, false, _) => shortcut!(option, "+click to arm for sampling"),
            (_, _, true, _) => {
                shortcut!(
                    "arm for recording · shift+click to lock · ",
                    option,
                    "+click to disarm sampling"
                )
            }
            (_, _, _, true) if locked => {
                shortcut!(
                    "record arm locked · click to disarm · shift+click to unlock · ",
                    option,
                    "+click to arm for sampling"
                )
            }
            (_, _, _, true) => {
                shortcut!(
                    "disarm recording · shift+click to lock · ",
                    option,
                    "+click to arm for sampling"
                )
            }
            _ => shortcut!(
                "arm for recording · shift+click to lock · ",
                cmd,
                "+click to arm multiple · ",
                option,
                "+click to arm for sampling"
            ),
        };
        let (key, id) = arm.identity(self.mode);
        toggle_button_with_style(
            glyph,
            hint,
            (key, id),
            theme::action_style(active_theme).with_state_colors(background, text),
        )
        .debug_selector(move || format!("{key}-{id}"))
        .w(px(16.0))
        .h(px(14.0))
        .text_size(px(10.0))
        .border_1()
        .border_color(rgb(theme::control_style(active_theme).border))
        .flex_shrink_0()
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            view.toggle_arm(arm, generation, event.modifiers());
            cx.notify();
        }))
    }

    /// Recording and sampling share one slot per track. Change the recording
    /// target through its owner first so a refused switch preserves both arms.
    fn toggle_arm(&mut self, arm: Arm, generation: u64, modifiers: gpui::Modifiers) {
        if self.project_generation != generation
            || self.persistence.opening_project
            || self.sample_source_name(arm.source()).is_none()
        {
            return;
        }
        self.sync_sample_arm_context();
        if let Arm::Output(OutputCaptureId::Track(track)) = arm {
            if !modifiers.alt {
                if modifiers.shift {
                    self.toggle_track_arm_lock(track, generation);
                } else {
                    self.toggle_track_arm(track, generation, modifiers.secondary());
                }
                if self.is_track_armed(track) {
                    self.device_panel
                        .sample_recorder
                        .armed
                        .retain(|entry| *entry != arm);
                }
                return;
            }
            if self.is_track_armed(track) {
                // Additive disarm leaves other recording targets alone.
                self.toggle_track_arm(track, generation, true);
                if self.is_track_armed(track) {
                    return;
                }
            }
        }
        let armed = &mut self.device_panel.sample_recorder.armed;
        if let Some(index) = armed.iter().position(|entry| *entry == arm) {
            armed.remove(index);
            self.status = "sampling disarmed".into();
        } else {
            armed.push(arm);
            self.status = "armed for sampling".into();
        }
    }

    fn sync_sample_arm_context(&mut self) -> bool {
        let generation = Some(self.project_generation);
        if self.device_panel.sample_recorder.generation != generation {
            // Track IDs are local to a project, even when the output is offline.
            if self.device_panel.sample_recorder.generation.is_some() {
                self.device_panel.sample_recorder.rolling_source = Some(RollingSource::Main);
            }
            self.device_panel.sample_recorder.generation = generation;
            self.device_panel.sample_recorder.revision = None;
            self.device_panel.sample_recorder.armed.clear();
            return true;
        }
        let Some(state) = &self.state else {
            return false;
        };
        if self.device_panel.sample_recorder.revision == Some(state.revision) {
            return false;
        }
        self.device_panel.sample_recorder.revision = Some(state.revision);
        let before = self.device_panel.sample_recorder.armed.len();
        self.device_panel
            .sample_recorder
            .armed
            .retain(|arm| match arm {
                Arm::Main => true,
                Arm::Output(OutputCaptureId::Track(id)) => state.project.track(*id).is_some(),
                Arm::Output(OutputCaptureId::Return(id)) => {
                    state.project.return_tracks().iter().any(|r| r.id() == *id)
                }
            });
        self.device_panel.sample_recorder.armed.len() != before
    }

    fn start_sample_take(&mut self) -> Result<Job, String> {
        self.sync_sample_arm_context();
        if self.persistence.opening_project {
            return Err("wait for the project to finish opening".into());
        }
        let mut names = Vec::new();
        let mut outputs = Vec::new();
        let mut main = false;
        for arm in self.device_panel.sample_recorder.armed.iter().copied() {
            let source = arm.source();
            let Some(name) = self.sample_source_name(source) else {
                continue;
            };
            names.push((source, name.to_owned()));
            match arm {
                Arm::Output(output) => outputs.push(output),
                Arm::Main => main = true,
            }
        }
        if names.is_empty() {
            return Err("arm at least one source for sampling".into());
        }
        let document = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.clone());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let name = format!("take-{stamp}-{}", std::process::id());
        let audio = self.audio.as_mut().ok_or("audio output is unavailable")?;
        let output = audio
            .control
            .output_identity()
            .ok_or("audio output is unavailable")?;
        let reader = audio
            .control
            .start_sample_recording(self.project_generation, &outputs, main)
            .map_err(|e| e.to_string())?;
        let worker = spawn_take_writer(
            reader,
            move || hex_session::service::sample_take_root(document.as_deref()),
            name,
        )
        .map_err(|e| e.to_string())?;
        Ok(Job {
            worker,
            names,
            output,
        })
    }

    fn sample_record_or_stop(&mut self) {
        if let Some(job) = &self.device_panel.sample_recorder.job {
            if let Some(audio) = self
                .audio
                .as_ref()
                .filter(|audio| audio.control.output_identity() == Some(job.output))
            {
                audio.control.stop_sample_recording();
            }
            return;
        }
        self.device_panel.sample_recorder.error = None;
        match self.start_sample_take() {
            Ok(job) => {
                self.stop_take_preview();
                self.device_panel.sample_recorder.waveform = None;
                self.device_panel.sample_recorder.live = None;
                self.device_panel.sample_recorder.job = Some(job);
                self.device_panel.sample_recorder.phase = Some(Phase::Preparing);
            }
            Err(error) => self.device_panel.sample_recorder.error = Some(error),
        }
    }

    fn sync_rolling_recorder(&mut self) -> bool {
        let generation = self.project_generation;
        let current_output = self
            .audio
            .as_ref()
            .and_then(|audio| audio.control.output_identity());
        let mut changed = false;

        // Drop stale collector if audio output disappeared or changed identity.
        if let Some(collector) = &self.device_panel.sample_recorder.rolling
            && Some(collector.output) != current_output
        {
            self.device_panel.sample_recorder.rolling = None;
            changed = true;
        }

        // Start always-on 60s rolling RAM recorder automatically whenever audio output is active.
        if self.device_panel.sample_recorder.rolling.is_none()
            && let Some(output) = current_output
            && let Some(audio) = self.audio.as_mut()
        {
            let source = self
                .device_panel
                .sample_recorder
                .rolling_source
                .unwrap_or(RollingSource::Main);
            if let Ok(reader) = audio.control.start_rolling_recording(generation, source) {
                if let Ok(worker) = RollingWorker::start(reader, generation, source) {
                    self.device_panel.sample_recorder.rolling =
                        Some(RollingCollector { output, worker });
                    self.device_panel.sample_recorder.rolling_source = Some(source);
                    changed = true;
                } else {
                    audio.control.stop_rolling_recording();
                }
            }
        }

        // Reset rolling source cleanly on project replacement or deleted isolated track.
        let desired_source = match self.device_panel.sample_recorder.rolling_source {
            Some(RollingSource::Track(track_id)) => {
                let exists = self.state.as_ref().is_some_and(|state| {
                    state
                        .project
                        .tracks()
                        .iter()
                        .any(|track| track.id().value() == track_id)
                });
                if exists {
                    RollingSource::Track(track_id)
                } else {
                    RollingSource::Main
                }
            }
            _ => RollingSource::Main,
        };
        if let Some(collector) = self.device_panel.sample_recorder.rolling.as_mut()
            && (collector.worker.generation() != generation
                || collector.worker.source() != desired_source)
        {
            let next_source = if collector.worker.generation() != generation {
                RollingSource::Main
            } else {
                desired_source
            };
            let Some(audio) = self.audio.as_mut() else {
                return changed;
            };
            let Ok(epoch) = audio.control.set_rolling_source(generation, next_source) else {
                // Retry on the next poll without relabeling the old audio.
                return changed;
            };
            collector.switched(generation, next_source, epoch);
            self.device_panel.sample_recorder.rolling_source = Some(next_source);
            changed = true;
        }
        changed
    }

    pub(super) fn toggle_rolling_isolation(&mut self) {
        self.sync_sample_arm_context();
        let Some(selected) = self.selected_track else {
            self.device_panel.sample_recorder.error =
                Some("select a track to isolate for rolling capture".into());
            return;
        };
        let current = self
            .device_panel
            .sample_recorder
            .rolling_source
            .unwrap_or(RollingSource::Main);
        let next = if current == RollingSource::Track(selected.value()) {
            RollingSource::Main
        } else {
            RollingSource::Track(selected.value())
        };
        if let Some(collector) = self.device_panel.sample_recorder.rolling.as_mut() {
            let Some(audio) = self.audio.as_mut() else {
                self.device_panel.sample_recorder.error =
                    Some("rolling audio output unavailable".into());
                return;
            };
            match audio
                .control
                .set_rolling_source(self.project_generation, next)
            {
                Ok(epoch) => collector.switched(self.project_generation, next, epoch),
                Err(error) => {
                    self.device_panel.sample_recorder.error = Some(error.0.into());
                    return;
                }
            }
        }
        self.device_panel.sample_recorder.rolling_source = Some(next);
        self.device_panel.sample_recorder.error = None;
    }

    pub(super) fn keep_rolling_capture(&mut self) {
        if self.persistence.opening_project {
            self.device_panel.sample_recorder.error =
                Some("wait for the project to finish opening".into());
            return;
        }
        if self.device_panel.sample_recorder.keep_job.is_some() {
            return;
        }
        let Some(collector) = &self.device_panel.sample_recorder.rolling else {
            self.device_panel.project_spectrum.visible = true;
            self.device_panel.sample_recorder.visible = true;
            self.device_panel.sample_recorder.error =
                Some("rolling audio recorder is waiting for active audio output".into());
            return;
        };
        if collector.worker.generation() != self.project_generation
            || collector.current_frames() == 0
        {
            self.device_panel.project_spectrum.visible = true;
            self.device_panel.sample_recorder.visible = true;
            self.device_panel.sample_recorder.error = Some("rolling audio buffer is empty".into());
            return;
        }
        let label = match collector.worker.source() {
            RollingSource::Main => "rolling · main".to_owned(),
            RollingSource::Track(id) => self.sample_source_name(Source::Track(id)).map_or_else(
                || format!("rolling · track {id}"),
                |name| format!("rolling · {name}"),
            ),
        };
        let document = self
            .state
            .as_ref()
            .and_then(|state| state.document_path.clone());
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir_name = format!("rolling-{stamp}-{}", std::process::id());
        match collector.worker.spawn_keep(
            move || hex_session::service::sample_take_root(document.as_deref()),
            dir_name,
        ) {
            Ok(worker) => {
                self.device_panel.project_spectrum.visible = true;
                self.device_panel.sample_recorder.visible = true;
                self.device_panel.sample_recorder.error = None;
                self.device_panel.sample_recorder.keep_job = Some(KeepJob {
                    worker,
                    name: label,
                });
            }
            Err(error) => {
                self.device_panel.sample_recorder.error = Some(error.to_string());
            }
        }
    }

    fn tick_rolling_keep_job(&mut self) -> bool {
        let Some(job) = self.device_panel.sample_recorder.keep_job.as_mut() else {
            return false;
        };
        let result = match job.worker.try_recv() {
            Ok(Ok(take)) => Ok(take),
            Ok(Err(RollingWriteError::Message(message))) => Err(message),
            Ok(Err(RollingWriteError::Io { directory, error })) => {
                Err(take_write_error(&directory, &error))
            }
            Err(TryRecvError::Disconnected) => Err("rolling audio writer exited".into()),
            Err(TryRecvError::Empty) => return false,
        };
        let Some(job) = self.device_panel.sample_recorder.keep_job.take() else {
            return true;
        };
        match result {
            Ok(take) => {
                self.device_panel.sample_recorder.recent.insert(
                    0,
                    Row {
                        name: job.name,
                        take,
                    },
                );
                self.device_panel
                    .sample_recorder
                    .recent
                    .truncate(RECENT_LIMIT);
                self.device_panel.sample_recorder.error = None;
            }
            Err(error) => {
                self.device_panel.sample_recorder.error =
                    Some(format!("rolling keep failed · {error}"));
            }
        }
        true
    }

    fn rolling_status_label(&self) -> String {
        let source = self
            .device_panel
            .sample_recorder
            .rolling_source
            .unwrap_or(RollingSource::Main);
        let source_text = match source {
            RollingSource::Main => "main".to_owned(),
            RollingSource::Track(id) => self
                .sample_source_name(Source::Track(id))
                .map_or_else(|| format!("track {id}"), str::to_owned),
        };
        let secs = self
            .device_panel
            .sample_recorder
            .rolling
            .as_ref()
            .filter(|collector| collector.worker.generation() == self.project_generation)
            .map(RollingCollector::buffered_seconds)
            .unwrap_or(0.0);
        format!("60s ram: {source_text} ({secs:.1}s)")
    }

    pub(super) fn tick_sample_recorder(&mut self, cx: &gpui::App) -> bool {
        let arms_changed = self.sync_sample_arm_context();
        let rolling_changed = self.sync_rolling_recorder();
        let keep_changed = self.tick_rolling_keep_job();
        let preview_changed = self.tick_take_preview();
        let Some(job_output) = self
            .device_panel
            .sample_recorder
            .job
            .as_ref()
            .map(|job| job.output)
        else {
            return arms_changed || rolling_changed || keep_changed || preview_changed;
        };
        let phase = self
            .audio
            .as_ref()
            .filter(|audio| audio.control.output_identity() == Some(job_output))
            .and_then(|audio| audio.control.sample_recording_phase())
            .unwrap_or(Phase::Finishing);
        let phase_changed = self.device_panel.sample_recorder.phase.replace(phase) != Some(phase);
        let Some(job) = self.device_panel.sample_recorder.job.as_mut() else {
            return arms_changed
                || rolling_changed
                || keep_changed
                || phase_changed
                || preview_changed;
        };
        let result = match job.worker.try_recv() {
            Ok(Ok(batch)) => Ok(batch),
            Ok(Err(TakeWriteError::Storage(message))) => Err(message),
            Ok(Err(TakeWriteError::Io { directory, error })) => {
                Err(take_write_error(&directory, &error))
            }
            Err(TryRecvError::Disconnected) => Err("sample take writer exited".into()),
            Err(TryRecvError::Empty) => {
                let recorder = &mut self.device_panel.sample_recorder;
                if recorder.visible
                    && recorder.waveform.is_none()
                    && let Some(live) = recorder.job.as_ref().and_then(|job| job.worker.waveform())
                    && recorder
                        .live
                        .as_ref()
                        .is_none_or(|old| old.frames() != live.frames())
                {
                    recorder.live = Some(live);
                    return true;
                }
                return arms_changed
                    || rolling_changed
                    || keep_changed
                    || phase_changed
                    || preview_changed;
            }
        };
        if let Some(audio) = self.audio.as_mut() {
            audio.control.reclaim_sample_recording();
        }
        let Some(job) = self.device_panel.sample_recorder.job.take() else {
            return true;
        };
        self.device_panel.sample_recorder.phase = None;
        self.device_panel.sample_recorder.live = None;
        crate::diagnostics::record_sample_take_result(cx, job.output, &result);
        match result {
            Ok(batch) => {
                let preview = job.worker.waveform();
                for take in batch.takes {
                    let name = job
                        .names
                        .iter()
                        .find(|(source, _)| *source == take.source)
                        .map_or_else(|| "sample".into(), |(_, name)| name.clone());
                    let row = Row { name, take };
                    let recorder = &mut self.device_panel.sample_recorder;
                    if batch.end == End::Stopped
                        && batch.write_error.is_none()
                        && recorder.waveform.is_none()
                        && Some(row.take.source) == job.worker.preview_source()
                        && let Some(peaks) = preview
                            .as_ref()
                            .filter(|wave| wave.frames() == row.take.frames)
                    {
                        recorder.waveform =
                            Some(waveform::Waveform::captured(row.clone(), peaks.clone()));
                    }
                    recorder.recent.insert(0, row);
                }
                self.device_panel
                    .sample_recorder
                    .recent
                    .truncate(RECENT_LIMIT);
                self.device_panel.sample_recorder.error = match batch.write_error {
                    Some(error) => Some(format!("sample take interrupted · {error}")),
                    None if batch.end == End::Stopped => None,
                    None => Some(format!(
                        "sample take interrupted · {}",
                        end_label(batch.end)
                    )),
                };
            }
            Err(error) => {
                self.device_panel.sample_recorder.error =
                    Some(format!("sample take writer · {error}"))
            }
        }
        true
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
impl EditorView {
    pub(super) fn show_take_fixture(&mut self, take: Take) {
        self.device_panel.sample_recorder.visible = true;
        self.device_panel.sample_recorder.recent.push(Row {
            name: "captured audio".into(),
            take,
        });
    }
}

fn take_write_error(directory: &Path, error: &std::io::Error) -> String {
    format!(
        "{error} · check {} for recoverable take files",
        hex_session::service::text::verbatim(directory.display())
    )
}

fn end_label(end: End) -> &'static str {
    match end {
        End::Stopped => "stopped",
        End::OutputFailed => "audio output changed or failed",
        End::SourceChanged => "project source changed",
        End::Backpressure => "take writer could not keep up",
        End::InvalidBlock => "audio was unavailable",
        End::UnsupportedOutput => "unsupported output mode",
        End::StorageFailed => "storage unavailable",
        End::TransportChanged => "transport changed",
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hex_audio::{
        rolling_recorder::RollingHistory,
        sample_recording::{self, write_take_in_root},
    };
    use std::{
        sync::{
            Arc, Condvar, Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };

    #[gpui::test]
    fn armed_take_is_visible_before_stop_and_opens_in_place(cx: &mut TestAppContext) {
        let root = crate::test_temp::TestTempDir::new("live-sample");
        let mut fixture = crate::editor::worker_ui_fixture::open_feedback(cx, true, false);
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let editor = fixture.editor.clone();
        let directory = root.path().to_path_buf();
        editor.update(&mut visual, |view, cx| {
            let audio = view.audio.as_mut().unwrap();
            let output = audio.control.output_identity().unwrap();
            audio
                .control
                .bind_resident_transport(view.project_generation);
            audio
                .control
                .command(hex_engine::PlaybackCommand::Play)
                .unwrap();
            let reader = audio
                .control
                .start_sample_recording(view.project_generation, &[], true)
                .unwrap();
            let worker = spawn_take_writer(reader, move || Ok(directory), "take".into()).unwrap();
            let recorder = &mut view.device_panel.sample_recorder;
            recorder.visible = true;
            recorder.job = Some(Job {
                worker,
                names: vec![(Source::Main, "main".into())],
                output,
            });
            recorder.phase = Some(Phase::Preparing);
            cx.notify();
        });
        let deadline = crate::test_wait::hang_deadline();
        let mut offset = 0;
        loop {
            fixture
                .backend
                .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
                .unwrap();
            offset += 64;
            let phase = editor.update(&mut visual, |view, cx| {
                view.tick_sample_recorder(cx);
                cx.notify();
                view.device_panel.sample_recorder.phase
            });
            if phase == Some(Phase::Capturing) {
                break;
            }
            assert_eq!(phase, Some(Phase::Preparing));
            assert!(Instant::now() < deadline, "sample capture did not start");
            std::thread::yield_now();
        }
        for expected in [64, 128] {
            if expected == 128 {
                fixture
                    .backend
                    .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
                    .unwrap();
                offset += 64;
            }
            loop {
                let ready = editor.update(&mut visual, |view, cx| {
                    if view.tick_sample_recorder(cx) {
                        cx.notify();
                    }
                    let state = &view.device_panel.sample_recorder;
                    assert!(state.recent.is_empty());
                    state
                        .live
                        .as_ref()
                        .is_some_and(|wave| wave.frames() == expected)
                });
                if ready {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "waveform did not follow the writer"
                );
                std::thread::yield_now();
            }
        }
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("take-live-waveform").is_some(),
            "missing waveform during capture"
        );
        editor.update(&mut visual, |view, _| view.sample_record_or_stop());
        fixture
            .backend
            .render_recording_fixture(&mut [[0.0; 2]; 64], offset)
            .unwrap();
        loop {
            let finished = editor.update(&mut visual, |view, cx| {
                view.tick_sample_recorder(cx);
                cx.notify();
                view.device_panel.sample_recorder.job.is_none()
            });
            if finished {
                break;
            }
            assert!(Instant::now() < deadline, "sample writer did not finish");
            std::thread::yield_now();
        }
        visual.run_until_parked();
        assert!(visual.debug_bounds("take-live-waveform").is_none());
        assert!(visual.debug_bounds("take-waveform").is_some());
        editor.read_with(&visual, |view, _| {
            let recorder = &view.device_panel.sample_recorder;
            assert!(recorder.live.is_none());
            assert_eq!(recorder.waveform.as_ref().unwrap().take.frames, 128);
            assert_eq!(recorder.recent.len(), 1);
        });
    }

    #[gpui::test]
    fn sample_take_interruption_reports_the_recovered_frame_count_once(cx: &mut TestAppContext) {
        let directory = crate::test_temp::TestTempDir::uncreated("hex-recorder-interruption");
        let mut log = hex_diagnostics::SessionLog::start(directory.path().to_path_buf()).unwrap();
        cx.update(|cx| crate::diagnostics::install_session_log(cx, Ok(log.handle())));
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        let (sender, receiver) = mpsc::sync_channel(1);
        sender
            .send(Ok(sample_recording::Takes {
                takes: vec![Take {
                    source: Source::Track(15),
                    path: directory.join("private-take.wav"),
                    frames: 640,
                    sample_rate: 44_100,
                    timing: std::sync::Arc::from([]),
                }],
                end: End::InvalidBlock,
                write_error: None,
            }))
            .unwrap();
        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.job = Some(Job {
                worker: TakeWriteJob::from_test_receiver(receiver),
                names: vec![(Source::Track(15), "private track".into())],
                output: 3,
            });
            assert!(view.tick_sample_recorder(cx));
            view.tick_sample_recorder(cx);
            let state = &view.device_panel.sample_recorder;
            assert_eq!(state.recent[0].take.frames, 640);
            assert!(state.error.is_some());
        });
        log.shutdown().unwrap();
        let contents = std::fs::read_to_string(log.path()).unwrap();
        assert_eq!(contents.matches("stage=sample_take_interrupted").count(), 1);
        assert!(contents.contains("reason=InvalidBlock sources=1 frames=640"));
        assert!(!contents.contains("private-take.wav") && !contents.contains("private track"));
    }

    #[gpui::test]
    fn failed_take_reports_the_case_sensitive_recovery_location(cx: &mut TestAppContext) {
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        let _cleanup = crate::test_temp::TestTempDir::uncreated("Hex-Recovery");
        let root = _cleanup.path().to_path_buf();
        let directory = root.join("Take-ABC");
        let result = write_take_in_root(Ok(root.clone()), "Take-ABC", |path| {
            std::fs::create_dir(path)?;
            std::fs::write(path.join("Partial.WAV"), b"recoverable bytes")?;
            Err(std::io::Error::other("No Space Left"))
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.send(result).unwrap();
        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.job = Some(Job {
                worker: TakeWriteJob::from_test_receiver(receiver),
                names: Vec::new(),
                output: 0,
            });
            assert!(view.tick_sample_recorder(cx));
            let message = theme::text(view.device_panel.sample_recorder.error.as_deref().unwrap());
            assert_eq!(
                message.as_ref(),
                format!(
                    "sample take writer · no space left · check {} for recoverable take files",
                    directory.display()
                )
            );
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        sender
            .send(write_take_in_root(
                Err("sample take storage is unavailable".into()),
                "Take-ABC",
                |_| panic!("writer must not run without a root"),
            ))
            .unwrap();
        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.job = Some(Job {
                worker: TakeWriteJob::from_test_receiver(receiver),
                names: Vec::new(),
                output: 0,
            });
            assert!(view.tick_sample_recorder(cx));
            assert_eq!(
                view.device_panel.sample_recorder.error.as_deref(),
                Some("sample take writer · sample take storage is unavailable")
            );
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        sender
            .send(Ok(sample_recording::Takes {
                takes: vec![Take {
                    source: Source::Main,
                    path: directory.join("main.wav"),
                    frames: 64,
                    sample_rate: 48_000,
                    timing: std::sync::Arc::from([]),
                }],
                end: End::Stopped,
                write_error: None,
            }))
            .unwrap();
        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.job = Some(Job {
                worker: TakeWriteJob::from_test_receiver(receiver),
                names: vec![(Source::Main, "main".into())],
                output: 0,
            });
            assert!(view.tick_sample_recorder(cx));
            assert!(view.device_panel.sample_recorder.error.is_none());
            assert_eq!(view.device_panel.sample_recorder.recent.len(), 1);
            assert_eq!(
                view.device_panel.sample_recorder.recent[0].take.path,
                directory.join("main.wav")
            );
        });
        assert_eq!(
            std::fs::read(directory.join("Partial.WAV")).unwrap(),
            b"recoverable bytes"
        );
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(sender);
        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.job = Some(Job {
                worker: TakeWriteJob::from_test_receiver(receiver),
                names: Vec::new(),
                output: 0,
            });
            assert!(view.tick_sample_recorder(cx));
            assert_eq!(
                view.device_panel.sample_recorder.error.as_deref(),
                Some("sample take writer · sample take writer exited")
            );
        });
    }

    #[gpui::test]
    fn shift_arm_survives_stop_and_unlocks_in_the_other_view(cx: &mut TestAppContext) {
        let (project, track, other, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        let selector = |key: &str, id: hex_project::TrackId| -> &'static str {
            Box::leak(format!("{key}-{}", id.value()).into_boxed_str())
        };
        let header = selector("track-audio-arm", track);
        let console = selector("console-track-arm", track);
        let second = selector("track-audio-arm", other);
        let click = |visual: &mut VisualTestContext, key, mods| {
            let center = visual.debug_bounds(key).unwrap().center();
            visual.simulate_click(center, mods);
            visual.simulate_mouse_move(gpui::point(px(0.), px(0.)), None, Modifiers::default());
            visual.run_until_parked();
        };
        let shift = Modifiers {
            shift: true,
            ..Default::default()
        };
        let locked = rgb(theme::element_colors(&visual, hex_project::ElementColor::Amber).accent);
        let regular = rgb(theme::color_in(&visual, theme::PaletteRole::Recording));
        assert_ne!(locked, regular);
        click(&mut visual, header, shift);
        assert_eq!(visual.rendered_background(header), Some(locked.into()));
        click(&mut visual, second, Modifiers::secondary_key());
        editor.update(&mut visual, |view, cx| {
            view.stop_transport(false);
            assert!(view.is_track_armed(track) && view.is_track_armed(other));
            view.stop();
            assert!(view.is_track_armed(track));
            assert!(!view.is_track_armed(other));
            view.mode = crate::editor::EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        assert_eq!(visual.rendered_background(console), Some(locked.into()));
        click(&mut visual, console, shift);
        assert_eq!(visual.rendered_background(console), Some(regular.into()));
        editor.update(&mut visual, |view, cx| {
            assert!(view.is_track_armed(track));
            view.stop();
            assert!(!view.is_track_armed(track));
            cx.notify();
        });
        visual.run_until_parked();
        click(&mut visual, console, shift);
        click(&mut visual, console, Modifiers::default());
        editor.read_with(&visual, |view, _| assert!(!view.is_track_armed(track)));
    }

    #[gpui::test]
    fn unified_arm_switches_between_recording_and_sampling_in_both_views(cx: &mut TestAppContext) {
        let (project, track, other, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        let sampling = Arm::Output(OutputCaptureId::Track(track));
        let click = |visual: &mut VisualTestContext, key: &str, modifiers, record, sample| {
            let selector = Box::leak(format!("{key}-{}", track.value()).into_boxed_str());
            let center = visual.debug_bounds(selector).unwrap().center();
            visual.simulate_click(center, modifiers);
            visual.simulate_mouse_move(gpui::point(px(0.), px(0.)), None, Modifiers::default());
            visual.run_until_parked();
            editor.read_with(visual, |v, _| {
                assert_eq!(v.is_track_armed(track), record);
                assert_eq!(
                    v.device_panel
                        .sample_recorder
                        .is_armed(v.project_generation, sampling),
                    sample
                );
            });
            if record || sample {
                let fill = if sample {
                    theme::element_colors(&*visual, hex_project::ElementColor::Cyan).accent
                } else {
                    theme::color_in(&*visual, theme::PaletteRole::Recording)
                };
                assert_eq!(visual.rendered_background(selector), Some(rgb(fill).into()));
            }
        };
        let option = Modifiers {
            alt: true,
            ..Default::default()
        };
        let ordinary = Modifiers::default();
        let header = "track-audio-arm";
        click(&mut visual, header, ordinary, true, false);
        let second = Box::leak(format!("{header}-{}", other.value()).into_boxed_str());
        let center = visual.debug_bounds(second).unwrap().center();
        visual.simulate_click(center, Modifiers::secondary_key());
        visual.run_until_parked();
        click(&mut visual, header, option, false, true);
        editor.read_with(&visual, |v, _| assert!(v.is_track_armed(other)));
        let old = Box::leak(format!("sample-arm-track-{}", track.value()).into_boxed_str());
        assert!(visual.debug_bounds(old).is_none());
        editor.update(&mut visual, |v, cx| {
            v.mode = crate::editor::EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(old).is_none());
        let console = "console-track-arm";
        assert_eq!(
            visual.rendered_background(Box::leak(
                format!("{console}-{}", track.value()).into_boxed_str()
            )),
            Some(
                rgb(theme::element_colors(&visual, hex_project::ElementColor::Cyan).accent).into()
            )
        );
        click(&mut visual, console, ordinary, true, false);
        click(&mut visual, console, ordinary, false, false);
        click(&mut visual, console, option, false, true);
        click(&mut visual, console, option, false, false);
    }

    #[gpui::test]
    fn sampler_mode_switch_preserves_independent_arrangement_and_main_arms(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let track = project.tracks()[0].id();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        let track_arm = Box::leak(format!("track-audio-arm-{}", track.value()).into_boxed_str());
        for selector in [track_arm, "sample-arm-main-0"] {
            let bounds = visual.debug_bounds(selector).unwrap();
            assert_eq!(bounds.size.width, px(16.0));
            assert_eq!(
                bounds.size.height,
                px(if selector == track_arm { 16. } else { 14. })
            );
            visual.simulate_click(
                bounds.center(),
                Modifiers {
                    alt: selector == track_arm,
                    ..Default::default()
                },
            );
            visual.simulate_mouse_move(gpui::point(px(0.0), px(0.0)), None, Modifiers::default());
            visual.run_until_parked();
            assert_eq!(
                visual.rendered_background(selector),
                Some(
                    rgb(theme::element_colors(&visual, hex_project::ElementColor::Cyan).accent)
                        .into()
                )
            );
        }
        let switch = visual
            .debug_bounds("sample-recorder-mode")
            .unwrap()
            .center();
        visual.simulate_click(switch, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("sample-recorder").is_some());
        let switch = visual
            .debug_bounds("sample-recorder-mode")
            .unwrap()
            .center();
        visual.simulate_click(switch, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("project-spectrum").is_some());
        // Main's Console arm is the same project-scoped intent, now in the
        // pinned mixer column rather than the legacy footer.
        editor.update(&mut visual, |view, cx| {
            view.mode = crate::editor::EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        let arm = visual.debug_bounds("sample-arm-main-0").unwrap();
        let column = visual.debug_bounds("console-main-mixer-column").unwrap();
        assert!(column.contains(&arm.center()));
        assert_eq!(
            visual.rendered_background("sample-arm-main-0"),
            Some(
                rgb(theme::element_colors(&visual, hex_project::ElementColor::Cyan).accent).into()
            )
        );
        visual.simulate_click(arm.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.device_panel.sample_recorder.armed.contains(&Arm::Main));
            assert!(
                view.device_panel
                    .sample_recorder
                    .armed
                    .contains(&Arm::Output(OutputCaptureId::Track(track)))
            );
        });
        visual.simulate_click(arm.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(cx, |view, _| {
            assert!(!view.device_panel.sample_recorder.visible);
            assert_eq!(view.device_panel.sample_recorder.armed.len(), 2);
            assert!(view.device_panel.sample_recorder.armed.contains(&Arm::Main));
            assert!(
                view.device_panel
                    .sample_recorder
                    .armed
                    .contains(&Arm::Output(OutputCaptureId::Track(track)))
            );
        });
    }

    #[gpui::test]
    fn rolling_recorder_hotkey_isolates_selected_track_without_solo_and_keeps_capture(
        cx: &mut gpui::TestAppContext,
    ) {
        let (mut visual, editor, _env, _) = crate::editor::midi_canvas::creation_tests::fixture(cx);
        visual.run_until_parked();
        let track = editor.read_with(&visual, |view, _| view.selected_track.unwrap());

        // Press Cmd+Shift+I to isolate the selected track for the rolling recorder.
        // Ordinary solo/mute and track selection must remain completely unchanged.
        visual.simulate_keystrokes("secondary-shift-i");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.device_panel.sample_recorder.rolling_source,
                Some(RollingSource::Track(track.value()))
            );
            assert_eq!(view.selected_track, Some(track));
            let tr = view.state.as_ref().unwrap().project.track(track).unwrap();
            assert!(!tr.soloed());
            assert!(!tr.muted());
        });

        editor.update(&mut visual, |view, _| {
            let generation = view.project_generation;
            view.sync_sample_arm_context();
            assert_eq!(
                view.device_panel.sample_recorder.rolling_source,
                Some(RollingSource::Track(track.value()))
            );
            view.project_generation += 1;
            assert!(view.sync_sample_arm_context());
            assert_eq!(
                view.device_panel.sample_recorder.rolling_source,
                Some(RollingSource::Main)
            );
            view.project_generation = generation;
            view.toggle_rolling_isolation();
        });

        // Pressing Cmd+Shift+I again returns to Main mix.
        visual.simulate_keystrokes("secondary-shift-i");
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.device_panel.sample_recorder.rolling_source,
                Some(RollingSource::Main)
            );
        });

        // Install a synthetic populated RollingHistory collector and press Cmd+Shift+K to keep it.
        let mut history = RollingHistory::new(48_000, 1).unwrap();
        history.push_frames(&[[0.25, -0.25]; 128]);
        let shared_history = Arc::new(Mutex::new(history));

        editor.update(&mut visual, |view, cx| {
            view.device_panel.sample_recorder.rolling = Some(RollingCollector {
                output: 99,
                worker: RollingWorker::from_test_parts(
                    hex_audio::rolling_recorder::RollingWorkerTestParts {
                        generation: view.project_generation,
                        source: RollingSource::Main,
                        sample_rate: 48_000,
                        history: Arc::clone(&shared_history),
                        buffered_frames: 128,
                        epoch: 0,
                        stop: Arc::new(AtomicBool::new(true)),
                        wake: Arc::new((Mutex::new(true), Condvar::new())),
                    },
                ),
            });
            cx.notify();
        });
        editor.update(&mut visual, |view, _| {
            let collector = view.device_panel.sample_recorder.rolling.as_mut().unwrap();
            collector.worker.set_epoch_for_test(1);
            assert_eq!(collector.buffered_seconds(), 0.0);
            view.keep_rolling_capture();
            assert!(view.device_panel.sample_recorder.keep_job.is_none());
            view.device_panel
                .sample_recorder
                .rolling
                .as_mut()
                .unwrap()
                .worker
                .set_epoch_for_test(0);
        });
        editor.update(&mut visual, |view, cx| {
            view.toggle_project_spectrum_pane(cx)
        });
        visual.simulate_keystrokes("secondary-shift-k");
        visual.run_until_parked();

        // Wait for the background WAV keep writer to publish into sample_recorder.recent.
        let deadline = crate::test_wait::hang_deadline();
        loop {
            let done = editor.update(&mut visual, |view, _| {
                view.tick_rolling_keep_job();
                view.device_panel.sample_recorder.keep_job.is_none()
            });
            if done {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "rolling keep timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.project_spectrum.visible);
            assert!(view.device_panel.sample_recorder.visible);
            assert!(
                view.device_panel.sample_recorder.error.is_none(),
                "unexpected error: {:?}",
                view.device_panel.sample_recorder.error
            );
            assert_eq!(view.device_panel.sample_recorder.recent.len(), 1);
            assert_eq!(view.device_panel.sample_recorder.recent[0].take.frames, 128);
            assert!(
                view.device_panel.sample_recorder.recent[0]
                    .take
                    .path
                    .exists()
            );
            // Rolling RAM buffer remains intact after keeping.
            assert_eq!(shared_history.lock().unwrap().buffered_frames(), 128);
        });
    }

    #[gpui::test]
    fn rolling_status_and_keep_never_lock_history_on_ui_thread_and_drop_is_nonblocking(
        cx: &mut gpui::TestAppContext,
    ) {
        let (mut visual, editor, _env, _) = crate::editor::midi_canvas::creation_tests::fixture(cx);
        visual.run_until_parked();

        let mut history = RollingHistory::new(48_000, 1).unwrap();
        history.push_frames(&[[0.5, -0.5]; 4800]);
        let shared_history = Arc::new(Mutex::new(history));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_exited = Arc::new(AtomicBool::new(false));
        let t_stop = Arc::clone(&stop);
        let t_wake = Arc::clone(&wake);
        let t_exited = Arc::clone(&worker_exited);
        let worker = std::thread::Builder::new()
            .name("hex-rolling-drop-test".into())
            .spawn(move || {
                while !t_stop.load(Ordering::Acquire) {
                    let (lock, cvar) = &*t_wake;
                    if let Ok(stopped) = lock.lock()
                        && !*stopped
                    {
                        // Long wait proves Drop wakes immediately via condvar and does not join.
                        let _ = cvar.wait_timeout(stopped, Duration::from_secs(5));
                    }
                }
                t_exited.store(true, Ordering::Release);
            })
            .unwrap();

        editor.update(&mut visual, |view, _| {
            view.device_panel.sample_recorder.rolling = Some(RollingCollector {
                output: 101,
                worker: RollingWorker::from_test_parts(
                    hex_audio::rolling_recorder::RollingWorkerTestParts {
                        generation: view.project_generation,
                        source: RollingSource::Main,
                        sample_rate: 48_000,
                        history: Arc::clone(&shared_history),
                        buffered_frames: 4800,
                        epoch: 0,
                        stop,
                        wake,
                    },
                ),
            });
        });

        // Hold `shared_history` locked on a background guard while exercising UI-thread
        // status rendering and `keep_rolling_capture`: neither may lock `history`.
        let held = shared_history.lock().unwrap();
        editor.update(&mut visual, |view, _| {
            view.project_generation += 1;
            assert_eq!(view.rolling_status_label(), "60s ram: main (0.0s)");
            view.project_generation -= 1;
            assert_eq!(view.rolling_status_label(), "60s ram: main (0.1s)");
            view.keep_rolling_capture();
            assert!(
                view.device_panel.sample_recorder.keep_job.is_some(),
                "keep_rolling_capture must spawn background worker without locking history on UI thread"
            );
        });
        drop(held);

        let deadline = crate::test_wait::hang_deadline();
        loop {
            let done = editor.update(&mut visual, |view, _| {
                view.tick_rolling_keep_job();
                view.device_panel.sample_recorder.keep_job.is_none()
            });
            if done {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "rolling keep timeout");
            std::thread::sleep(Duration::from_millis(2));
        }
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.device_panel.sample_recorder.recent.len(), 1);
            assert_eq!(
                view.device_panel.sample_recorder.recent[0].take.frames,
                4800
            );
        });

        // Dropping RollingCollector on the UI thread must return immediately and wake the worker.
        let started = std::time::Instant::now();
        editor.update(&mut visual, |view, _| {
            view.device_panel.sample_recorder.rolling = None;
        });
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "RollingCollector::drop blocked the UI thread for {:?}",
            started.elapsed()
        );
        worker.join().unwrap();
        assert!(worker_exited.load(Ordering::Acquire));
    }
}
