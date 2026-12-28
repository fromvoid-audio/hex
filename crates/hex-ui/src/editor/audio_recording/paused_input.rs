//! Editor lifecycle for the armed track's stopped software monitor.
//! Session prepares the exact renderer and retains its storage hold. The input
//! worker owns the device until Finished. A take waits for both that lease and
//! the output callback's monitor return.
use super::{EditorMode, EditorView, MonitorAction, Monitoring, monitor_action};
use hex_audio::{
    input_capture::{
        InputPhase, MonitorCapture, MonitorInputSetupJob, PreparedMonitorInput as PreparedInput,
        spawn_monitor_input_setup,
    },
    input_devices::InputDeviceId,
    prepared::{AppliedAudioSource, input_monitor::MonitorStatus},
};
use hex_engine::PausedTrackMonitor;
use hex_session::service::{
    PausedInputMonitorRequest, Request, ResidentGraphSubmission, SubmitError,
};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

#[derive(Clone, PartialEq, Eq)]
struct Target {
    request: PausedInputMonitorRequest,
    input: Option<InputDeviceId>,
    rate: u32,
}
impl Target {
    fn output(&self) -> u64 {
        self.request.source.output_identity
    }
    fn source(&self) -> AppliedAudioSource {
        AppliedAudioSource {
            context: self.request.source.context,
            audio_revision: self.request.source.audio_revision,
            output_identity: self.output(),
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Preparing {
        target: Target,
        reply: Receiver<Result<PausedTrackMonitor, String>>,
    },
    Opening {
        target: Target,
        monitor: PausedTrackMonitor,
        input: MonitorInputSetupJob,
    },
    Installed {
        target: Target,
        capture: MonitorCapture,
        started: bool,
        audible: bool,
    },
    Stopping {
        capture: MonitorCapture,
        releasing_output: Option<u64>,
    },
}

#[derive(Default)]
pub(super) struct PausedInput {
    phase: Phase,
    failed: Option<Target>,
    #[cfg(all(
        test,
        feature = "ui-test-support",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    fixture_input: Option<Receiver<Result<PreparedInput, String>>>,
}
impl PausedInput {
    pub(super) fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }
    pub(super) fn user_changed_target(&mut self) {
        self.failed = None;
    }
    pub(super) fn shutdown(&mut self, timeout: Duration) -> bool {
        match std::mem::take(&mut self.phase) {
            Phase::Idle | Phase::Preparing { .. } => true,
            Phase::Opening { mut input, .. } => input.shutdown(timeout),
            Phase::Installed { capture, .. } | Phase::Stopping { capture, .. } => {
                capture.stop_on_control();
                true
            }
        }
    }
    fn open(&mut self, target: &Target) -> Result<MonitorInputSetupJob, String> {
        #[cfg(all(
            test,
            feature = "ui-test-support",
            target_os = "macos",
            target_arch = "aarch64"
        ))]
        if let Some(input) = self.fixture_input.take() {
            return Ok(MonitorInputSetupJob::from_test_receiver(input));
        }
        spawn_monitor_input_setup(target.rate, target.input.clone())
            .map_err(|error| error.to_string())
    }
}

impl EditorView {
    fn paused_input_configuration_matches(&self, target: &Target) -> bool {
        let recorder = &self.recording.audio;
        let track_monitoring = self
            .state
            .as_ref()
            .and_then(|state| state.project.track(target.request.track))
            .map(hex_project::Track::input_monitoring)
            .unwrap_or_default();
        let monitoring_enabled = match track_monitoring {
            hex_project::InputMonitoring::In => true,
            hex_project::InputMonitoring::Auto => recorder.software_monitor,
            hex_project::InputMonitoring::Off => false,
        };
        monitoring_enabled
            && !recorder.blocks_edits()
            && recorder.armed_track == Some((self.project_generation, target.request.track))
            && self.project_generation == target.source().context.project_generation
            && recorder.input.as_ref().map(|(id, _)| id) == target.input.as_ref()
            && self.mode == EditorMode::Arrangement
            && self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self.audio.as_ref().is_some_and(|audio| {
                audio.sample_rate == target.rate
                    && audio.control.output_identity() == Some(target.output())
            })
    }

    fn paused_input_target(&self) -> Option<Target> {
        let recorder = &self.recording.audio;
        let (generation, track) = recorder.armed_track?;
        let state = self.state.as_ref()?;
        if super::super::track_io::audio_inputs(&state.project, track)
            .next()
            .is_some()
        {
            return None;
        }
        let track_monitoring = state
            .project
            .track(track)
            .map(hex_project::Track::input_monitoring)
            .unwrap_or_default();
        let monitoring_enabled = match track_monitoring {
            hex_project::InputMonitoring::In => true,
            hex_project::InputMonitoring::Auto => recorder.software_monitor,
            hex_project::InputMonitoring::Off => false,
        };
        if !super::NATIVE_RECORDING_SUPPORTED
            || !monitoring_enabled
            || recorder.blocks_edits()
            || recorder.retiring_monitor_output.is_some()
            || self.mode != EditorMode::Arrangement
            || self.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident
            || self.edit_pending()
        {
            return None;
        }
        let audio = self.audio.as_ref()?;
        let (source, transport_epoch) = audio.control.status()?.paused_input_source()?;
        if generation != self.project_generation
            || source.context.project_generation != generation
            || state.audio_authoring_revision(source.context) != Some(state.revision)
        {
            return None;
        }
        Some(Target {
            request: PausedInputMonitorRequest {
                source: ResidentGraphSubmission {
                    output_identity: source.output_identity,
                    audio_revision: source.audio_revision,
                    context: source.context,
                },
                transport_epoch,
                track,
            },
            input: recorder.input.as_ref().map(|(id, _)| id.clone()),
            rate: audio.sample_rate,
        })
    }

    pub(super) fn tick_paused_input(&mut self) -> bool {
        let desired = self.paused_input_target();
        if self
            .recording
            .audio
            .paused_input
            .failed
            .as_ref()
            .zip(desired.as_ref())
            .is_some_and(|(failed, current)| failed != current)
        {
            self.recording.audio.paused_input.failed = None;
        }
        let phase = std::mem::take(&mut self.recording.audio.paused_input.phase);
        let (phase, changed) = self.advance_paused_input(phase, desired.as_ref());
        self.recording.audio.paused_input.phase = phase;
        changed
    }

    fn advance_paused_input(&mut self, phase: Phase, desired: Option<&Target>) -> (Phase, bool) {
        match phase {
            Phase::Idle => {
                let Some(target) = desired.filter(|target| {
                    Some(*target) != self.recording.audio.paused_input.failed.as_ref()
                }) else {
                    return (Phase::Idle, false);
                };
                let (reply, receive) = mpsc::sync_channel(1);
                match self.service.submit(Request::PreparePausedInputMonitor {
                    request: target.request,
                    reply,
                }) {
                    Ok(()) => {
                        self.wake_poll();
                        self.status = self.recording.audio.input_status("preparing input monitor");
                        (
                            Phase::Preparing {
                                target: target.clone(),
                                reply: receive,
                            },
                            true,
                        )
                    }
                    Err(SubmitError::Full(_)) => (Phase::Idle, false),
                    Err(SubmitError::Closed(_)) => {
                        self.paused_input_failed(target.clone(), "session worker is unavailable")
                    }
                    Err(SubmitError::Busy(_, _)) => {
                        self.paused_input_failed(target.clone(), "session preparation is busy")
                    }
                }
            }
            Phase::Preparing { target, reply } => match reply.try_recv() {
                Err(TryRecvError::Empty) => (Phase::Preparing { target, reply }, false),
                _ if desired != Some(&target) => (Phase::Idle, false),
                Ok(Ok(monitor)) => match self.recording.audio.paused_input.open(&target) {
                    Ok(input) => (
                        Phase::Opening {
                            target,
                            monitor,
                            input,
                        },
                        false,
                    ),
                    Err(reason) => self.paused_input_failed(target, &reason),
                },
                Ok(Err(reason)) => self.paused_input_failed(target, &reason),
                Err(TryRecvError::Disconnected) => {
                    self.paused_input_failed(target, "session preparation ended")
                }
            },
            Phase::Opening {
                target,
                monitor,
                mut input,
            } => match input.try_recv() {
                Err(TryRecvError::Empty) => (
                    Phase::Opening {
                        target,
                        monitor,
                        input,
                    },
                    false,
                ),
                Ok(Ok(PreparedInput { capture, stream })) => {
                    if desired != Some(&target) {
                        capture.stop_on_control();
                        return (
                            Phase::Stopping {
                                capture,
                                releasing_output: None,
                            },
                            false,
                        );
                    }
                    let installed = self
                        .audio
                        .as_mut()
                        .filter(|audio| audio.control.output_identity() == Some(target.output()))
                        .and_then(|audio| audio.control.input_monitor())
                        .is_some_and(|control| {
                            control
                                .publish_paused(
                                    stream,
                                    monitor,
                                    target.source(),
                                    target.request.transport_epoch,
                                )
                                .is_ok()
                        });
                    if installed {
                        return (
                            Phase::Installed {
                                target,
                                capture,
                                started: false,
                                audible: false,
                            },
                            false,
                        );
                    }
                    capture.stop_on_control();
                    self.paused_input_failed(target, "output monitor is unavailable");
                    (
                        Phase::Stopping {
                            capture,
                            releasing_output: None,
                        },
                        true,
                    )
                }
                _ if desired != Some(&target) => (Phase::Idle, false),
                Ok(Err(reason)) => self.paused_input_failed(target, &reason),
                Err(TryRecvError::Disconnected) => {
                    self.paused_input_failed(target, "input setup ended")
                }
            },
            Phase::Installed {
                target,
                mut capture,
                mut started,
                mut audible,
            } => {
                let interval = self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.status())
                    .and_then(|status| status.paused_input_interval());
                let status = self
                    .audio
                    .as_mut()
                    .and_then(|audio| audio.control.input_monitor())
                    .map(|control| control.status());
                if desired != Some(&target) {
                    if self.paused_input_configuration_matches(&target) {
                        let draining = status == Some(MonitorStatus::DrainingGraph);
                        if draining {
                            capture.stop_on_control();
                        }
                        if draining
                            || (interval == Some((target.source(), target.request.transport_epoch))
                                && matches!(
                                    status,
                                    Some(
                                        MonitorStatus::Pending
                                            | MonitorStatus::Priming
                                            | MonitorStatus::Running
                                    )
                                ))
                        {
                            // The callback still owns this interval and
                            // decides when to stop feeding the old graph.
                            return (
                                Phase::Installed {
                                    target,
                                    capture,
                                    started,
                                    audible,
                                },
                                false,
                            );
                        }
                    }
                    let release = (!self.recording.audio.software_monitor
                        || self.recording.audio.armed_track.is_none())
                        && interval == Some((target.source(), target.request.transport_epoch));
                    self.retire_input_monitor(target.output(), release);
                    capture.stop_on_control();
                    return (
                        Phase::Stopping {
                            capture,
                            releasing_output: release.then(|| target.output()),
                        },
                        false,
                    );
                }
                let action = monitor_action(
                    if started {
                        Monitoring::Active
                    } else {
                        Monitoring::Waiting
                    },
                    status,
                );
                let failure = capture
                    .take_open_error_on_control()
                    .or_else(|| match action {
                        MonitorAction::Failed(reason) => Some(reason.into()),
                        _ => None,
                    });
                if let Some(reason) = failure {
                    capture.stop_on_control();
                    self.stop_recording_monitor(target.output());
                    self.paused_input_failed(target, &reason);
                    return (
                        Phase::Stopping {
                            capture,
                            releasing_output: None,
                        },
                        true,
                    );
                }
                if action == MonitorAction::StartInput && capture.phase() == InputPhase::Ready {
                    started = capture.start_on_control();
                }
                let became_audible = !audible && status == Some(MonitorStatus::Running);
                if became_audible {
                    audible = true;
                    self.status = self
                        .recording
                        .audio
                        .input_status("monitoring armed audio input");
                }
                (
                    Phase::Installed {
                        target,
                        capture,
                        started,
                        audible,
                    },
                    became_audible,
                )
            }
            Phase::Stopping {
                capture,
                mut releasing_output,
            } => {
                if let Some(output) = releasing_output
                    && self.recording.audio.retiring_monitor_output == Some(output)
                    && self.recording.audio.software_monitor
                    && self.recording.audio.armed_track.is_some()
                {
                    // A new activation should not wait for the old effects.
                    self.stop_recording_monitor(output);
                    releasing_output = None;
                }
                if matches!(capture.phase(), InputPhase::Finished(_))
                    && self.recording.audio.retiring_monitor_output.is_none()
                {
                    (Phase::Idle, false)
                } else {
                    (
                        Phase::Stopping {
                            capture,
                            releasing_output,
                        },
                        false,
                    )
                }
            }
        }
    }

    fn paused_input_failed(&mut self, target: Target, reason: &str) -> (Phase, bool) {
        self.recording.audio.paused_input.failed = Some(target);
        self.error = Some(format!("software monitoring unavailable · {reason}").into());
        (Phase::Idle, true)
    }
}

#[cfg(all(
    test,
    feature = "ui-test-support",
    target_os = "macos",
    target_arch = "aarch64"
))]
mod tests;
