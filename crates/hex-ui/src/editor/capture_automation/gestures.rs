//! Stage gesture samples and settle them against the worker acknowledgment.
use super::{
    CaptureAutomationTarget, DeviceAutomationTarget, DeviceId, EditorView, GestureKey,
    MixerLaneTarget, ParameterValue,
};
use hex_project::RelativeTrackGains;
use hex_session::device_gesture::{GestureAck, GesturePhase, GestureRequest, GestureTarget};

/// Active gesture context mirrored from `GestureClient` so `Change`/`Commit`
/// requests resolve their canonical target(s) without duplicating gesture state.
pub(super) enum ActiveGestureContext {
    Single {
        key: GestureKey,
        target: GestureTarget,
    },
    TrackGains {
        key: GestureKey,
        group: Box<RelativeTrackGains>,
    },
    Plugin {
        key: GestureKey,
        target: CaptureAutomationTarget,
        discrete: bool,
    },
    Snapshot {
        key: GestureKey,
        device: DeviceId,
    },
}

impl ActiveGestureContext {
    fn key(&self) -> GestureKey {
        match *self {
            Self::Single { key, .. }
            | Self::TrackGains { key, .. }
            | Self::Plugin { key, .. }
            | Self::Snapshot { key, .. } => key,
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn discard_capture_gesture(&mut self, key: GestureKey) {
        let capture = &mut self.recording.capture_automation;
        if capture
            .active_gesture
            .as_ref()
            .map(ActiveGestureContext::key)
            == Some(key)
        {
            capture.submitted.clear();
            capture.submitted_project = None;
            capture.buffer.cancel_gesture(key);
            capture.active_gesture = None;
        }
    }

    /// GestureClient matches the in-flight key, phase and sequence before this
    /// call. A retained terminal keeps the last accepted preview for retry.
    pub(in crate::editor) fn settle_capture_gesture(&mut self, ack: &GestureAck) {
        let capture = &mut self.recording.capture_automation;
        if capture
            .active_gesture
            .as_ref()
            .map(ActiveGestureContext::key)
            != Some(ack.key)
        {
            return;
        }
        if ack.preview_retained
            || (!ack.accepted && ack.phase == GesturePhase::Change && !ack.source_lost)
        {
            capture.submitted.clear();
            capture.submitted_project = None;
        } else if !ack.accepted || ack.phase == GesturePhase::Cancel || ack.source_lost {
            self.discard_capture_gesture(ack.key);
        } else {
            if let Some(project) = capture.submitted_project.take() {
                for event in capture.submitted.drain(..) {
                    capture
                        .buffer
                        .push_in_project(&project, event, Some(ack.key));
                }
            }
            if ack.phase == GesturePhase::Commit {
                capture.active_gesture = None;
            }
        }
    }

    /// Stage one in-flight update at submission time, before worker latency
    /// can shift its transport position or cross a loop boundary.
    pub(in crate::editor) fn stage_capture_gesture(&mut self, request: &GestureRequest) {
        self.recording.capture_automation.submitted.clear();
        self.recording.capture_automation.submitted_project = None;
        if self.automation_capture_suppressed() {
            return;
        }
        match request {
            GestureRequest::Begin { key, target } => {
                self.recording.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Single {
                        key: *key,
                        target: *target,
                    });
            }
            GestureRequest::BeginTrackGains { key, group } => {
                self.push_capture_gains(Some(*key), group.entries());
                self.recording.capture_automation.active_gesture =
                    Some(ActiveGestureContext::TrackGains {
                        key: *key,
                        group: group.clone(),
                    });
            }
            GestureRequest::BeginPlugin {
                key,
                origin,
                recording,
            } => {
                if *recording {
                    self.recording.capture_automation.active_gesture = None;
                    return;
                }
                let (key, origin) = (*key, *origin);
                let discrete =
                    crate::editor::device_panel::vst3_parameters::hosted_control_is_discrete(
                        self, origin,
                    );
                let target = CaptureAutomationTarget::Device {
                    device: origin.device,
                    target: DeviceAutomationTarget::Vst3 {
                        parameter: origin.parameter,
                    },
                };
                self.push_capture_automation_sample(
                    Some(key),
                    target,
                    origin.initial.normalized() as f32,
                    discrete,
                );
                self.recording.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Plugin {
                        key,
                        target,
                        discrete,
                    });
            }
            &GestureRequest::BeginSnapshot { key, device, .. } => {
                self.recording.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Snapshot { key, device });
            }
            &GestureRequest::Change { key, value, .. }
            | &GestureRequest::Commit { key, value, .. } => {
                // Borrow the frozen cohort while appending into the reusable
                // submission buffer. Keep ownership until the worker settles.
                let active = self.recording.capture_automation.active_gesture.take();
                match &active {
                    Some(ActiveGestureContext::Single {
                        key: active_key,
                        target,
                    }) if *active_key == key => self.stage_scalar(key, *target, value),
                    Some(ActiveGestureContext::TrackGains {
                        key: active_key,
                        group,
                    }) if *active_key == key => {
                        if let ParameterValue::Float(anchor_gain) = value
                            && let Ok(values) = group.scaled_entries(anchor_gain)
                        {
                            self.push_capture_gains(Some(key), values);
                        }
                    }
                    _ => {}
                }
                self.recording.capture_automation.active_gesture = active;
            }
            &GestureRequest::ChangePair { key, value, .. }
            | &GestureRequest::CommitPair { key, value, .. } => {
                if let Some(ActiveGestureContext::Single {
                    key: active_key,
                    target:
                        GestureTarget::DeviceParameterPair {
                            device,
                            first,
                            second,
                        },
                }) = self.recording.capture_automation.active_gesture
                    && active_key == key
                {
                    self.push_capture_device_params(
                        Some(key),
                        device,
                        [(first, value.first), (second, value.second)],
                    );
                }
            }
            &GestureRequest::ChangePlugin { key, value, .. }
            | &GestureRequest::CommitPlugin { key, value, .. } => {
                if let Some(ActiveGestureContext::Plugin {
                    key: active_key,
                    target,
                    discrete,
                }) = self.recording.capture_automation.active_gesture
                    && active_key == key
                {
                    self.push_capture_automation_sample(
                        Some(key),
                        target,
                        value.normalized() as f32,
                        discrete,
                    );
                }
            }
            &GestureRequest::ChangeSnapshot {
                key,
                touched_parameters,
                snapshot,
                ..
            }
            | &GestureRequest::CommitSnapshot {
                key,
                touched_parameters,
                snapshot,
                ..
            } => {
                if let Some(ActiveGestureContext::Snapshot {
                    key: active_key,
                    device,
                }) = self.recording.capture_automation.active_gesture
                    && active_key == key
                    && let Ok(ids) = touched_parameters.ids(&snapshot)
                {
                    // Touched IDs follow the same validated entry order.
                    let mut entries = snapshot.entries().iter().copied();
                    let updates =
                        ids.filter_map(|id| entries.find(|(parameter, _)| *parameter == id));
                    self.push_capture_device_params(Some(key), device, updates);
                }
            }
            GestureRequest::BeginEqCreation { .. } => {
                self.recording.capture_automation.active_gesture = None;
            }
            _ => {}
        }
    }

    fn stage_scalar(&mut self, key: GestureKey, target: GestureTarget, value: ParameterValue) {
        let lane = match target {
            GestureTarget::DeviceParameter { device, parameter } => {
                self.push_capture_device_params(Some(key), device, [(parameter, value)]);
                return;
            }
            GestureTarget::TrackGain { track } => CaptureAutomationTarget::TrackGain { track },
            GestureTarget::TrackBalance { track } => CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Balance,
            },
            GestureTarget::ReturnSend {
                track,
                return_track,
            } => CaptureAutomationTarget::TrackMixer {
                track,
                target: MixerLaneTarget::Send(return_track),
            },
            _ => return,
        };
        if let ParameterValue::Float(value) = value {
            self.push_capture_automation_sample(Some(key), lane, value, false);
        }
    }
}
