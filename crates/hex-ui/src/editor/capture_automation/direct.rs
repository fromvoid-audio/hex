//! Correlate direct edits with ordered worker completions. Relative nudges
//! and toggles use the acknowledged state, never a prediction from the UI.
use super::{
    CaptureAutomationEvent, CaptureAutomationTarget, Command, DeviceId, EditorView,
    MixerLaneTarget, ParameterValue, Request, TrackId,
};
use hex_lattice_contract::ParameterId;
use hex_project::{Project, TrackSelectionIds};
use hex_session::capture_midi::CaptureTransportClock;
use std::{collections::VecDeque, sync::Arc};

enum Movement {
    Parameter(DeviceId, ParameterId, ParameterValue),
    Absolute(CaptureAutomationTarget, f32),
    Gains(Vec<(TrackId, f32)>),
    Balance(TrackId),
    Mute(TrackId),
    Mutes(TrackSelectionIds),
}

pub(in crate::editor) struct DirectCapture {
    generation: u64,
    timestamp_ns: u64,
    transport: CaptureTransportClock,
    movement: Movement,
}

#[derive(Default)]
pub(super) struct DirectQueue {
    completed: usize,
    pending: VecDeque<(usize, DirectCapture)>,
}

impl EditorView {
    pub(in crate::editor) fn prepare_direct_capture(
        &self,
        request: &Request,
    ) -> Option<DirectCapture> {
        if self.automation_capture_suppressed() {
            return None;
        }
        let movement = match request {
            Request::SetDeviceParameter {
                device,
                parameter,
                value,
            } => Movement::Parameter(*device, *parameter, *value),
            Request::Edit(Command::Gain { track, gain }) => {
                Movement::Absolute(CaptureAutomationTarget::TrackGain { track: *track }, *gain)
            }
            Request::Edit(Command::SetTrackGains { gains })
                if gains.len() <= hex_project::MAX_TRACKS =>
            {
                Movement::Gains(gains.clone())
            }
            Request::Edit(Command::Balance { track, .. } | Command::BalanceBy { track, .. }) => {
                Movement::Balance(*track)
            }
            Request::Edit(Command::Mute { track, .. } | Command::ToggleMute(track)) => {
                Movement::Mute(*track)
            }
            Request::Edit(Command::ToggleTracksMute(ids)) => Movement::Mutes(ids.clone()),
            Request::Edit(Command::SetReturnSend {
                track,
                return_track,
                gain,
            }) => Movement::Absolute(
                CaptureAutomationTarget::TrackMixer {
                    track: *track,
                    target: MixerLaneTarget::Send(*return_track),
                },
                *gain,
            ),
            _ => return None,
        };
        Some(DirectCapture {
            generation: self.project_generation,
            timestamp_ns: self.capture_automation.now_ns(),
            transport: self.current_capture_transport(),
            movement,
        })
    }

    pub(in crate::editor) fn queue_direct_capture(&mut self, movement: DirectCapture) {
        let queue = &mut self.capture_automation.direct;
        let due = queue.completed.wrapping_add(self.worker_requests_pending);
        queue.pending.push_back((due, movement));
    }

    /// Count only the same ordered receipts as worker_requests_pending.
    pub(in crate::editor) fn complete_direct_capture(&mut self, project: Option<&Arc<Project>>) {
        let queue = &mut self.capture_automation.direct;
        queue.completed = queue.completed.wrapping_add(1);
        if queue
            .pending
            .front()
            .is_none_or(|(due, _)| *due != queue.completed)
        {
            return;
        }
        if let Some((_, capture)) = queue.pending.pop_front()
            && capture.generation == self.project_generation
            && let Some(project) = project
        {
            self.apply_direct_capture(capture, project);
        }
    }

    pub(super) fn apply_direct_capture(&mut self, capture: DirectCapture, project: &Arc<Project>) {
        let DirectCapture {
            generation,
            timestamp_ns,
            transport,
            movement,
        } = capture;
        let state = &mut self.capture_automation;
        let mut push = |target, value, discrete| {
            state.buffer.push_in_project(
                project,
                CaptureAutomationEvent {
                    generation,
                    timestamp_ns,
                    transport,
                    target,
                    value,
                    discrete,
                },
                None,
            )
        };
        match movement {
            Movement::Absolute(target, value) => push(target, value, false),
            Movement::Gains(gains) => {
                for (track, value) in gains {
                    push(CaptureAutomationTarget::TrackGain { track }, value, false);
                }
            }
            Movement::Parameter(device, parameter, value) => {
                let target =
                    crate::editor::native_automation_recording::automation_target(parameter);
                if let Some((value, discrete)) =
                    state.normalizer.normalize(project, device, target, value)
                {
                    push(
                        CaptureAutomationTarget::Device { device, target },
                        value,
                        discrete,
                    );
                }
            }
            Movement::Balance(track) => {
                if let Some(owner) = project.track(track) {
                    push(
                        CaptureAutomationTarget::TrackMixer {
                            track,
                            target: MixerLaneTarget::Balance,
                        },
                        owner.balance(),
                        false,
                    );
                }
            }
            Movement::Mute(_) | Movement::Mutes(_) => {
                let ids = match &movement {
                    Movement::Mute(track) => std::slice::from_ref(track),
                    Movement::Mutes(ids) => ids.ids(),
                    _ => return,
                };
                // The worker assigns one state to the entire mute selection.
                let Some(first) = ids.first().and_then(|&id| project.track(id)) else {
                    return;
                };
                let value = if first.muted() { 1.0 } else { 0.0 };
                for &track in ids {
                    push(
                        CaptureAutomationTarget::TrackMixer {
                            track,
                            target: MixerLaneTarget::Mute,
                        },
                        value,
                        true,
                    );
                }
            }
        }
    }
}
