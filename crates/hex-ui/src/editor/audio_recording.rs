//! Physical and routed Arrangement recording. GPUI holds only job handles and captured
//! identities; native streams, file writing, alignment and project edits retain
//! their existing audio and Session owners.
//!
//! Cohesive sibling submodules:
//! - `input_menu`: audio input discovery, settings controls, and software monitoring config.
//! - `paused_input`: stopped-transport armed-track software input monitor lifecycle.
//! - `recording_lifecycle`: coordinated take start/stop, monitor gating, poll tick, and commit.
use super::{EditorMode, EditorView};
pub(super) const NATIVE_RECORDING_SUPPORTED: bool = cfg!(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(windows, target_arch = "x86_64"),
));

mod armed_input;
mod input_menu;
mod loop_switch;
mod paused_input;
mod recording_lifecycle;
mod recovery;
pub(super) mod routed;
mod sequence;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
use hex_audio::{
    input_capture::{CoordinatedJob, PreparedTake, TakeSetupJob},
    input_devices::InputDeviceId,
    prepared::{AppliedAudioSource, input_monitor::MonitorStatus},
    sample_recording::TakeWaveform,
};
use hex_session::import_batch_decode::AudioBatchContext;
use paused_input::PausedInput;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
struct Binding {
    source: AppliedAudioSource,
    track: hex_project::TrackId,
    /// The empty Console cell that receives the take, instead of the Arrangement.
    cell: Option<hex_project::SceneId>,
    context: AudioBatchContext,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Monitoring {
    Hardware,
    Waiting,
    Active,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorAction {
    Wait,
    StartInput,
    Continue,
    Failed(&'static str),
}

fn monitor_action(phase: Monitoring, status: Option<MonitorStatus>) -> MonitorAction {
    match status {
        Some(MonitorStatus::Pending) => MonitorAction::Wait,
        Some(MonitorStatus::Priming | MonitorStatus::Running) if phase == Monitoring::Waiting => {
            MonitorAction::StartInput
        }
        Some(MonitorStatus::Priming | MonitorStatus::Running | MonitorStatus::DrainingGraph) => {
            MonitorAction::Continue
        }
        Some(MonitorStatus::SourceChanged) => MonitorAction::Failed("audio source changed"),
        Some(MonitorStatus::Unsupported) => {
            MonitorAction::Failed("output configuration is unsupported")
        }
        Some(MonitorStatus::InputEnded) => MonitorAction::Failed("audio input ended"),
        Some(MonitorStatus::Underrun) => MonitorAction::Failed("input monitor underrun"),
        Some(MonitorStatus::Overrun) => MonitorAction::Failed("input monitor overrun"),
        Some(MonitorStatus::Discontinuity) => MonitorAction::Failed("input monitor discontinuity"),
        Some(MonitorStatus::OutputFault) => MonitorAction::Failed("audio output failed"),
        Some(MonitorStatus::Idle | MonitorStatus::Stopped) | None => {
            MonitorAction::Failed("audio output is unavailable")
        }
    }
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    Routed(routed::RoutedTake),
    Opening {
        binding: Binding,
        setup: TakeSetupJob,
    },
    Capturing {
        binding: Binding,
        job: CoordinatedJob,
        started: bool,
        stopping: bool,
        invalidated: bool,
        monitoring: Monitoring,
        monitor_installed: bool,
        monitor_error: Option<&'static str>,
    },
}

struct PendingCommit {
    binding: Binding,
    path: PathBuf,
    timeline_start: u64,
    source_offset: u64,
}

struct Preview {
    binding: Binding,
    peaks: Arc<TakeWaveform>,
}

#[derive(Default)]
pub(super) struct Recorder {
    recovery: recovery::Recovery,
    sequence: sequence::Sequence,
    pub(super) next_cell: Option<(
        (hex_project::TrackId, hex_project::SceneId),
        hex_audio::sample_recording::ConsoleCut,
    )>,
    preview: Option<Preview>,
    stage: Stage,
    clock: Option<loop_switch::TakeClock>,
    paused_input: PausedInput,
    armed_input: Option<armed_input::Armed>,
    #[cfg(test)]
    fixture_arm: Option<hex_audio::input_capture::ArmedInput>,
    record_after_monitor: Option<Binding>,
    pending_commit: Option<PendingCommit>,
    stop_transport_after: bool,
    retiring_monitor_output: Option<u64>,
    pub(super) pending_commit_path: Option<PathBuf>,
    input: Option<(InputDeviceId, gpui::SharedString)>,
    input_devices: Vec<hex_audio::input_devices::InputDevice>,
    input_devices_probed: bool,
    input_scan_error: Option<String>,
    listing_inputs: bool,
    pub(super) software_monitor: bool,
    armed_track: Option<(u64, hex_project::TrackId)>,
}
impl Recorder {
    fn show_preview(&mut self, binding: Binding, peaks: Arc<TakeWaveform>) -> bool {
        if self
            .preview
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.peaks, &peaks))
        {
            return false;
        }
        self.preview = Some(Preview { binding, peaks });
        true
    }

    pub(super) fn live_waveform(
        &self,
        generation: u64,
        track: hex_project::TrackId,
    ) -> Option<&TakeWaveform> {
        self.waveform_for(generation, track, None)
    }

    pub(super) fn waveform_for(
        &self,
        generation: u64,
        track: hex_project::TrackId,
        cell: Option<hex_project::SceneId>,
    ) -> Option<&TakeWaveform> {
        let preview = self.preview.as_ref()?;
        let current = preview.binding.cell.map(|initial| {
            self.sequence
                .current
                .unwrap_or((preview.binding.track, initial))
        });
        ((cell.is_some() || preview.binding.track == track)
            && current == cell.map(|scene| (track, scene))
            && preview.binding.context.project_generation == generation
            && (self.blocks_edits() || self.pending_commit_path.is_some()))
        .then_some(&preview.peaks)
    }

    /// The Console cell that the current take belongs to.
    pub(super) fn cell(&self) -> Option<(hex_project::TrackId, hex_project::SceneId)> {
        let binding = match &self.stage {
            Stage::Idle => self
                .record_after_monitor
                .or(self.pending_commit.as_ref().map(|take| take.binding))?,
            Stage::Routed(take) => take.binding,
            Stage::Opening { binding, .. } | Stage::Capturing { binding, .. } => *binding,
        };
        Some(
            self.sequence
                .current
                .unwrap_or((binding.track, binding.cell?)),
        )
    }

    /// The input is not being recorded yet, so ending the take keeps nothing.
    pub(super) fn preparing(&self) -> bool {
        match &self.stage {
            Stage::Idle => self.record_after_monitor.is_some(),
            Stage::Opening { .. } => true,
            Stage::Routed(take) => take.preparing(),
            Stage::Capturing {
                started, stopping, ..
            } => !started && !stopping,
        }
    }

    pub(super) fn capture_active_on_audio(&self) -> bool {
        !matches!(self.stage, Stage::Idle) || self.record_after_monitor.is_some()
    }
    pub(super) fn blocks_edits(&self) -> bool {
        self.capture_active_on_audio() || self.pending_commit.is_some()
    }
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn set_test_blocks_edits(&mut self, track: hex_project::TrackId, blocking: bool) {
        self.record_after_monitor = blocking.then_some(Binding {
            source: AppliedAudioSource {
                context: hex_engine::AudioSourceContext {
                    project_generation: 0,
                    editor_revision: 0,
                },
                audio_revision: 1,
                output_identity: 1,
            },
            track,
            cell: None,
            context: AudioBatchContext {
                project_generation: 0,
                revision: 0,
                active_gesture: false,
            },
        });
    }
    pub(super) fn needs_poll(&self) -> bool {
        self.blocks_edits()
            || self.retiring_monitor_output.is_some()
            || self.paused_input.pending()
            || self
                .armed_input
                .as_ref()
                .is_some_and(armed_input::Armed::needs_poll)
    }
    pub(super) fn label(&self) -> &'static str {
        match self.stage {
            Stage::Idle if self.record_after_monitor.is_some() => {
                "cancel audio recording preparation"
            }
            Stage::Idle if self.armed_track.is_some() => {
                "record armed track from chosen audio input"
            }
            Stage::Idle => "record selected track from chosen audio input",
            Stage::Routed(ref take) => take.label(),
            Stage::Opening { .. } => "cancel audio recording preparation",
            Stage::Capturing {
                started: false,
                stopping: false,
                ..
            } => "cancel audio recording preparation",
            Stage::Capturing {
                stopping: false, ..
            } => "stop audio recording",
            Stage::Capturing { stopping: true, .. } => "finishing audio recording",
        }
    }

    pub(super) fn selected_input_id(&self) -> Option<InputDeviceId> {
        self.input.as_ref().map(|(id, _)| id.clone())
    }
    pub(super) fn input_label(&self) -> gpui::SharedString {
        self.input
            .as_ref()
            .map_or_else(|| "system default".into(), |(_, name)| name.clone())
    }

    fn input_status(&self, action: &str) -> String {
        format!(
            "{action} · {} · {} monitoring",
            hex_session::service::text::verbatim(self.input_label()),
            if self.software_monitor {
                "software"
            } else {
                "hardware"
            }
        )
    }

    pub(super) fn is_audio_armed(&self, generation: u64, track: hex_project::TrackId) -> bool {
        self.armed_track == Some((generation, track))
    }

    pub(super) fn armed_track_for(&self, generation: u64) -> Option<hex_project::TrackId> {
        self.armed_track
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, track)| track)
    }

    pub(super) fn set_armed_track(&mut self, armed: Option<(u64, hex_project::TrackId)>) {
        if self.armed_track != armed {
            self.armed_input = None;
        }
        self.armed_track = armed;
    }

    pub(super) fn mark_paused_input_target_changed(&mut self) {
        self.paused_input.user_changed_target();
    }

    pub(super) fn paused_monitor_pending(&self) -> bool {
        self.paused_input.pending()
    }

    pub(super) fn waiting_for_monitor_retirement(&self) -> bool {
        self.retiring_monitor_output.is_some() && !self.paused_input.pending()
    }

    pub(super) fn reconcile_audio_arm(&mut self, project: &hex_project::Project, replaced: bool) {
        if replaced
            || self
                .armed_track
                .is_some_and(|(_, id)| project.track(id).is_none_or(|track| track.is_group()))
        {
            self.set_armed_track(None);
        }
    }

    pub(super) fn target_track(
        &self,
        generation: u64,
        project: &hex_project::Project,
        selected: Option<hex_project::TrackId>,
    ) -> Option<hex_project::TrackId> {
        self.armed_track
            .filter(|(owner, _)| *owner == generation)
            .map(|(_, id)| id)
            .or(selected)
            .filter(|id| project.track(*id).is_some_and(|track| !track.is_group()))
    }

    /// Stop active capture/monitoring and join audio input setup workers within `timeout`.
    pub(super) fn shutdown(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let remaining = || {
            deadline
                .and_then(|d| d.checked_duration_since(Instant::now()))
                .unwrap_or(Duration::ZERO)
        };
        self.record_after_monitor = None;
        let mut ok = self.shutdown_arm(remaining());
        ok &= self.paused_input.shutdown(remaining());
        match std::mem::take(&mut self.stage) {
            Stage::Idle => {}
            Stage::Routed(mut take) => {
                ok &= take.shutdown(remaining());
            }
            Stage::Opening { mut setup, .. } => {
                ok &= setup.shutdown(remaining());
            }
            Stage::Capturing { job, .. } => {
                job.stop_on_control();
            }
        }
        ok
    }
}
