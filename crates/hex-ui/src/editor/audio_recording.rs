//! Physical-input Arrangement recording. GPUI holds only job handles and captured
//! identities; native streams, file writing, alignment and project edits retain
//! their existing audio and Session owners.
//!
//! Cohesive sibling submodules:
//! - `input_menu`: audio input discovery, selection menu, and software monitor toggle.
//! - `paused_input`: stopped-transport armed-track software input monitor lifecycle.
//! - `recording_lifecycle`: coordinated take start/stop, monitor gating, poll tick, and commit.
use super::{EditorMode, EditorView};
mod input_menu;
mod paused_input;
mod recording_lifecycle;
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
use hex_audio::{
    input_capture::{
        CoordinatedJob, InputCapture, InputConfig, MonitorStream, spawn_coordinated_take,
        spawn_coordinated_take_gated,
    },
    input_devices::{InputDeviceId, input_devices_on_control},
    prepared::{AppliedAudioSource, input_monitor::MonitorStatus},
    sample_recording::Reader,
};
use hex_session::import_batch_decode::AudioBatchContext;
use paused_input::PausedInput;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Acquire},
        mpsc::Receiver,
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
struct Binding {
    source: AppliedAudioSource,
    track: hex_project::TrackId,
    context: AudioBatchContext,
}

struct PreparedTake {
    job: CoordinatedJob,
    monitor: Option<Box<MonitorStream>>,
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
    Opening {
        binding: Binding,
        cancel: Arc<AtomicBool>,
        result: Receiver<Result<PreparedTake, String>>,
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

#[derive(Default)]
pub(super) struct Recorder {
    stage: Stage,
    paused_input: PausedInput,
    record_after_monitor: Option<Binding>,
    stop_transport_after: bool,
    retiring_monitor_output: Option<u64>,
    pub(super) pending_commit_path: Option<PathBuf>,
    input: Option<(InputDeviceId, gpui::SharedString)>,
    listing_inputs: bool,
    pub(super) software_monitor: bool,
    armed_track: Option<(u64, hex_project::TrackId)>,
}
impl Recorder {
    pub(super) fn blocks_edits(&self) -> bool {
        !matches!(self.stage, Stage::Idle) || self.record_after_monitor.is_some()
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
            context: AudioBatchContext {
                project_generation: 0,
                revision: 0,
                active_gesture: false,
            },
        });
    }
    pub(super) fn needs_poll(&self) -> bool {
        self.blocks_edits() || self.retiring_monitor_output.is_some() || self.paused_input.pending()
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
        self.armed_track = armed;
    }

    pub(super) fn mark_paused_input_target_changed(&mut self) {
        self.paused_input.user_changed_target();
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
            self.armed_track = None;
        }
    }

    fn target_track(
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
}

fn selected_input_config(
    rate: u32,
    selected: Option<&InputDeviceId>,
) -> Result<(InputDeviceId, InputConfig), String> {
    let inputs = input_devices_on_control().map_err(|error| error.to_string())?;
    let device = inputs
        .resolve_requested(selected)
        .map_err(|error| error.to_string())?;
    let id = device.id.clone();
    let channels = [2, 1]
        .into_iter()
        .find(|channels| {
            device
                .formats
                .iter()
                .any(|format| format.supports_recording(rate, *channels))
        })
        .ok_or("selected audio input does not support f32 at the project sample rate")?;
    Ok((
        id,
        InputConfig {
            sample_rate: rate,
            channels,
        },
    ))
}

fn open_selected_take(
    reader: Reader,
    rate: u32,
    document: Option<PathBuf>,
    cancel: &AtomicBool,
    selected: Option<InputDeviceId>,
    software_monitor: bool,
) -> Result<PreparedTake, String> {
    let (id, config) = selected_input_config(rate, selected.as_ref())?;
    if cancel.load(Acquire) {
        return Err("audio recording canceled".into());
    }
    let (input, monitor) = if software_monitor {
        let (input, monitor) = InputCapture::open_with_monitor_on_control(id, config)
            .map_err(|error| error.to_string())?;
        let stream = MonitorStream::new_on_control(monitor, rate)
            .map_err(|_| "input and output sample rates differ".to_string())?;
        (input, Some(Box::new(stream)))
    } else {
        (
            InputCapture::open_on_control(id, config).map_err(|error| error.to_string())?,
            None,
        )
    };
    let root = hex_session::service::sample_take_root(document.as_deref())?;
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_nanos();
    let path = root.join(format!("audio-take-{stamp}-{}.wav", std::process::id()));
    if cancel.load(Acquire) {
        return Err("audio recording canceled".into());
    }
    let job = if software_monitor {
        spawn_coordinated_take_gated(input, reader, path)
    } else {
        spawn_coordinated_take(input, reader, path)
    }
    .map_err(|error| error.to_string())?;
    if cancel.load(Acquire) {
        job.stop_on_control();
    }
    Ok(PreparedTake { job, monitor })
}
