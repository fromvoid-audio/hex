//! Retrospective Capture Automation state, live parameter gesture hooks,
//! canonical command execution, and lane reveal in `hex-ui`.
//!
//! Mirrors `capture_midi.rs`: while automation recording is off, live parameter
//! movements across track gain, multi-track gain, balance/pan, mute, return
//! sends, native device parameters, host trims, VST3 parameter panel knobs,
//! and native VST3 plugin editor windows feed a bounded control-side buffer
//! (`hex_session::capture_automation::CaptureAutomationBuffer`). Nothing here
//! touches real-time audio callbacks.

use super::{EditorMode, EditorView};
use gpui::Context;
use hex_lattice_contract::{DeviceAutomationTarget, ParameterValue};
use hex_project::{Command, DeviceId, MixerLaneTarget, TrackId};
use hex_session::{
    capture_automation::{
        CaptureAutomationBuffer, CaptureAutomationEvent, CaptureAutomationTarget,
        DeviceCaptureNormalizer, build_capture_automation,
    },
    device_gesture::{GestureKey, PluginParameterValue},
    service::Request,
};
use std::time::Instant;

mod direct;
mod gestures;
use gestures::ActiveGestureContext;

pub(super) struct CaptureAutomationState {
    epoch: Instant,
    normalizer: DeviceCaptureNormalizer,
    buffer: super::capture_history::CaptureHistory<CaptureAutomationBuffer>,
    direct: direct::DirectQueue,
    active_gesture: Option<ActiveGestureContext>,
    submitted: Vec<CaptureAutomationEvent>,
    submitted_project: Option<std::sync::Arc<hex_project::Project>>,
    planning: bool,
    pending_cutoff: Option<u64>,
    pending_reveal_targets: Vec<CaptureAutomationTarget>,
    pending_status: Option<String>,
    last_has_capturable: bool,
}

impl Default for CaptureAutomationState {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureAutomationState {
    pub(super) fn new() -> Self {
        Self {
            epoch: Instant::now(),
            normalizer: DeviceCaptureNormalizer::default(),
            buffer: super::capture_history::CaptureHistory::new(
                CaptureAutomationBuffer::has_capturable_automation,
            ),
            direct: Default::default(),
            active_gesture: None,
            submitted: Vec::new(),
            submitted_project: None,
            planning: false,
            pending_cutoff: None,
            pending_reveal_targets: Vec::new(),
            pending_status: None,
            last_has_capturable: false,
        }
    }

    pub(super) fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    }

    pub(super) fn reset(&mut self) {
        self.planning = false;
        self.buffer.clear();
        self.direct = Default::default();
        self.normalizer = DeviceCaptureNormalizer::default();
        self.submitted.clear();
        self.submitted_project = None;
        self.active_gesture = None;
        self.pending_cutoff = None;
        self.pending_reveal_targets.clear();
        self.pending_status = None;
        self.last_has_capturable = false;
    }

    /// Keep every control move while a jam is recorded.
    pub(super) fn set_performance(&mut self, recording: bool) {
        self.buffer.set_performance(recording);
    }

    /// Whether a move still waits for the project to accept it.
    pub(super) fn has_unsettled_moves(&self) -> bool {
        !self.submitted.is_empty() || self.direct.has_pending()
    }

    pub(super) fn history(&self) -> &CaptureAutomationBuffer {
        &self.buffer
    }

    /// The jam's own receipt has confirmed that its moves were written.
    pub(super) fn consume_jam_moves(&mut self, time: u64) {
        self.buffer.mark_consumed_through(time);
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending_cutoff = None;
        self.pending_reveal_targets.clear();
        self.pending_status = None;
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.pending_cutoff.is_some()
            || !self.pending_reveal_targets.is_empty()
            || self.pending_status.is_some()
    }
}

impl EditorView {
    fn automation_capture_suppressed(&self) -> bool {
        self.automation_record_active()
            || self.recording.gain.blocks_edits()
            || self.recording.native_automation.busy()
    }

    fn push_capture_automation_sample(
        &mut self,
        gesture: Option<GestureKey>,
        target: CaptureAutomationTarget,
        value: f32,
        discrete: bool,
    ) {
        self.push_capture_samples(gesture, [(target, value, discrete)]);
    }

    fn push_capture_gains(
        &mut self,
        gesture: Option<GestureKey>,
        gains: impl IntoIterator<Item = (TrackId, f32)>,
    ) {
        self.push_capture_samples(
            gesture,
            gains
                .into_iter()
                .map(|(track, gain)| (CaptureAutomationTarget::TrackGain { track }, gain, false)),
        );
    }

    /// One gesture update must not straddle two clocks or a loop boundary.
    fn push_capture_samples(
        &mut self,
        gesture: Option<GestureKey>,
        samples: impl IntoIterator<Item = (CaptureAutomationTarget, f32, bool)>,
    ) {
        if self.automation_capture_suppressed() {
            return;
        }
        let timestamp_ns = self.recording.capture_automation.now_ns();
        let transport = self.current_capture_transport();
        let Some(state) = &self.state else { return };
        if gesture.is_some() {
            self.recording.capture_automation.submitted_project = Some(state.project.clone());
        }
        for (target, value, discrete) in samples {
            let event = CaptureAutomationEvent {
                generation: self.project_generation,
                target,
                timestamp_ns,
                transport,
                value,
                discrete,
            };
            if gesture.is_some() {
                self.recording.capture_automation.submitted.push(event);
            } else {
                self.recording.capture_automation.buffer.push_in_project(
                    &state.project,
                    event,
                    None,
                );
            }
        }
    }

    fn push_capture_device_params(
        &mut self,
        gesture: Option<GestureKey>,
        device: DeviceId,
        parameters: impl IntoIterator<Item = (hex_lattice_contract::ParameterId, ParameterValue)>,
    ) {
        let Some(state) = self.state.as_ref().map(std::sync::Arc::clone) else {
            return;
        };
        let mut normalizer = std::mem::take(&mut self.recording.capture_automation.normalizer);
        let samples = parameters.into_iter().filter_map(|(parameter, value)| {
            let target = super::native_automation_recording::automation_target(parameter);
            let (norm, discrete) = normalizer.normalize(&state.project, device, target, value)?;
            Some((
                CaptureAutomationTarget::Device { device, target },
                norm,
                discrete,
            ))
        });
        self.push_capture_samples(gesture, samples);
        self.recording.capture_automation.normalizer = normalizer;
    }

    /// Observe live VST3 plugin parameter movements emitted directly from a
    /// plugin's native OS editor window while recording is off.
    pub(super) fn record_capture_automation_vst3_touch(
        &mut self,
        device_id: u64,
        parameter: u32,
        value: Option<PluginParameterValue>,
        discrete: bool,
    ) {
        if self.automation_capture_suppressed() {
            return;
        }
        let Some(value) = value else {
            return;
        };
        let Some(device) = self.state.as_ref().and_then(|s| {
            s.project
                .automation_devices()
                .find(|d| d.id().value() == device_id)
                .map(|d| d.id())
        }) else {
            return;
        };
        self.push_capture_automation_sample(
            None,
            CaptureAutomationTarget::Device {
                device,
                target: DeviceAutomationTarget::Vst3 { parameter },
            },
            value.normalized() as f32,
            discrete,
        );
    }

    pub(super) fn has_capturable_automation(&self) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        self.recording
            .capture_automation
            .buffer
            .available(self.project_generation, &state.project)
    }

    pub(super) fn capture_automation_label(&self) -> &'static str {
        if self.has_capturable_automation() {
            shortcut!("capture automation · ", option, "+", cmd, "+a")
        } else {
            shortcut!(
                "capture automation · move parameters to capture · ",
                option,
                "+",
                cmd,
                "+a"
            )
        }
    }

    pub(super) fn tick_capture_automation(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;

        if (!self
            .recording
            .capture_automation
            .pending_reveal_targets
            .is_empty()
            || self.recording.capture_automation.pending_status.is_some())
            && self.recording.capture_automation.pending_cutoff.is_none()
            && !self.edit_pending()
        {
            let targets =
                std::mem::take(&mut self.recording.capture_automation.pending_reveal_targets);
            if !targets.is_empty() {
                self.reveal_captured_automation_targets(&targets, cx);
            }
            if let Some(status) = self.recording.capture_automation.pending_status.take() {
                self.status = status;
            }
            changed = true;
        }

        let has_now = self.has_capturable_automation();
        if has_now != self.recording.capture_automation.last_has_capturable {
            self.recording.capture_automation.last_has_capturable = has_now;
            changed = true;
        }
        changed
    }

    pub(super) fn acknowledge_automation_capture(&mut self) {
        if let Some(through) = self.recording.capture_automation.pending_cutoff.take() {
            self.recording
                .capture_automation
                .buffer
                .mark_consumed_through(through);
        }
    }

    fn reveal_captured_automation_targets(
        &mut self,
        targets: &[CaptureAutomationTarget],
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorMode::Arrangement {
            return;
        }
        if let Some(track) = targets.iter().find_map(|target| match *target {
            CaptureAutomationTarget::TrackGain { track } => Some(track),
            _ => None,
        }) {
            self.tracks.gain_lane.track = Some(track);
        }
        let _ = self.reveal_arrangement_automation(cx);
    }

    pub(super) fn capture_automation(&mut self, cx: &mut Context<Self>) {
        if self.recording_blocks_capture() {
            self.error = Some("finish active recording before capturing automation".into());
            return;
        }
        if self.edit_pending()
            || self.recording.capture_automation.planning
            || self.recording.capture_automation.pending_cutoff.is_some()
        {
            self.error = Some("wait for pending edits before capturing automation".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(phrase) = self
            .recording
            .capture_automation
            .buffer
            .extract_latest_phrase(self.project_generation, &state.project)
        else {
            self.status = "no recently moved parameters to capture".into();
            return;
        };

        let cursor = self.playback_start_frame();
        let through = phrase.latest_event_ns;
        if phrase.exceeds_inline_budget(&state.project, 512) {
            let generation = self.project_generation;
            let revision = state.revision;
            let project = state.project.clone();
            self.recording.capture_automation.planning = true;
            self.status = "preparing automation capture".into();
            cx.spawn(async move |this, cx| {
                let plan = cx
                    .background_executor()
                    .spawn(async move { build_capture_automation(&project, &phrase, cursor) })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    if view.project_generation != generation {
                        return;
                    }
                    view.recording.capture_automation.planning = false;
                    if view.edit_pending()
                        || view.recording_blocks_capture()
                        || view.state.as_ref().is_none_or(|s| s.revision != revision)
                    {
                        view.error = Some(
                            "project changed during automation capture · retry capture".into(),
                        );
                    } else {
                        view.submit_automation_capture(plan, through, cx);
                    }
                    cx.notify();
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let plan = build_capture_automation(&state.project, &phrase, cursor);
        self.submit_automation_capture(plan, through, cx);
    }

    fn submit_automation_capture(
        &mut self,
        plan: Result<hex_session::capture_automation::CaptureAutomationPlan, &'static str>,
        through: u64,
        cx: &mut Context<Self>,
    ) {
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => {
                self.error = Some(reason.into());
                return;
            }
        };
        if !self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::RetrospectiveCapture {
                commands: plan.commands,
                session_notes: None,
            },
        ))) {
            return;
        }
        self.recording.capture_automation.pending_cutoff = Some(through);
        self.recording.capture_automation.pending_reveal_targets = plan.captured_targets;
        self.recording.capture_automation.pending_status = Some(format_capture_automation_status(
            plan.lane_count,
            plan.point_count,
        ));
        self.status = "capturing automation".into();
        self.wake_poll();
        cx.notify();
    }
}

fn format_capture_automation_status(lane_count: usize, point_count: usize) -> String {
    let lane_word = if lane_count == 1 { "lane" } else { "lanes" };
    let point_word = if point_count == 1 { "point" } else { "points" };
    format!("captured {lane_count} automation {lane_word} · {point_count} {point_word}")
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
