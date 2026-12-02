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
use hex_project::{Command, DeviceId, MixerLaneTarget, RelativeTrackGains, TrackId};
use hex_session::{
    capture_automation::{
        CaptureAutomationBuffer, CaptureAutomationEvent, CaptureAutomationTarget,
        DeviceCaptureNormalizer, build_capture_automation,
    },
    capture_midi::CaptureTransportClock,
    device_gesture::{
        GestureAck, GestureKey, GesturePhase, GestureRequest, GestureTarget, PluginParameterOrigin,
        PluginParameterValue,
    },
    service::Request,
};
use std::{sync::atomic::Ordering::Acquire, time::Instant};

/// Active gesture context mirrored from `GestureClient` so `Change`/`Commit`
/// requests resolve their canonical target(s) without duplicating gesture state.
enum ActiveGestureContext {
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
        origin: PluginParameterOrigin,
        recording: bool,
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

pub(super) struct CaptureAutomationState {
    epoch: Instant,
    normalizer: DeviceCaptureNormalizer,
    buffer: super::capture_history::CaptureHistory<CaptureAutomationBuffer>,
    active_gesture: Option<ActiveGestureContext>,
    submitted: Vec<CaptureAutomationEvent>,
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
            active_gesture: None,
            submitted: Vec::new(),
            planning: false,
            pending_cutoff: None,
            pending_reveal_targets: Vec::new(),
            pending_status: None,
            last_has_capturable: false,
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64
    }

    pub(super) fn reset(&mut self) {
        self.planning = false;
        self.buffer.clear();
        self.normalizer = DeviceCaptureNormalizer::default();
        self.submitted.clear();
        self.active_gesture = None;
        self.pending_cutoff = None;
        self.pending_reveal_targets.clear();
        self.pending_status = None;
        self.last_has_capturable = false;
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
        self.automation_record_enabled()
            || self.gain_recorder.blocks_edits()
            || self.native_automation_recorder.busy()
    }

    fn current_automation_capture_transport(&self) -> CaptureTransportClock {
        let sample_rate = self
            .state
            .as_ref()
            .map_or(48_000, |s| s.project.sample_rate());
        let (playing, arrangement_frame) = self
            .audio_status()
            .map(|status| (status.playing.load(Acquire), status.position.load(Acquire)))
            .unwrap_or_else(|| (false, self.playback_start_frame()));
        CaptureTransportClock {
            playing,
            arrangement_frame,
            sample_rate,
        }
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
        let timestamp_ns = self.capture_automation.now_ns();
        let transport = self.current_automation_capture_transport();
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
                self.capture_automation.submitted.push(event);
            } else {
                self.capture_automation.buffer.push(event);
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
        let mut normalizer = std::mem::take(&mut self.capture_automation.normalizer);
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
        self.capture_automation.normalizer = normalizer;
    }

    pub(super) fn discard_capture_gesture(&mut self, key: GestureKey) {
        let capture = &mut self.capture_automation;
        if capture
            .active_gesture
            .as_ref()
            .map(ActiveGestureContext::key)
            == Some(key)
        {
            capture.submitted.clear();
            capture.buffer.cancel_gesture(key);
            capture.active_gesture = None;
        }
    }

    /// GestureClient matches the in-flight key, phase and sequence before this
    /// call. A retained terminal keeps the last accepted preview for retry.
    pub(super) fn settle_capture_gesture(&mut self, ack: &GestureAck) {
        let capture = &mut self.capture_automation;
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
        } else if !ack.accepted || ack.phase == GesturePhase::Cancel || ack.source_lost {
            self.discard_capture_gesture(ack.key);
        } else {
            for event in capture.submitted.drain(..) {
                capture.buffer.push_with_gesture(event, Some(ack.key));
            }
            if ack.phase == GesturePhase::Commit {
                capture.active_gesture = None;
            }
        }
    }

    /// Stage one in-flight update at submission time, before worker latency
    /// can shift its transport position or cross a loop boundary.
    pub(super) fn stage_capture_gesture(&mut self, request: &GestureRequest) {
        self.capture_automation.submitted.clear();
        if self.automation_capture_suppressed() {
            return;
        }
        match *request {
            GestureRequest::Begin { key, target } => {
                self.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Single { key, target });
            }
            GestureRequest::BeginTrackGains { key, group } => {
                self.push_capture_gains(Some(key), group.entries());
                self.capture_automation.active_gesture = Some(ActiveGestureContext::TrackGains {
                    key,
                    group: Box::new(group),
                });
            }
            GestureRequest::BeginPlugin {
                key,
                origin,
                recording,
            } => {
                let discrete = !recording
                    && super::device_panel::vst3_parameters::hosted_control_is_discrete(
                        self, origin,
                    );
                if !recording {
                    self.push_capture_automation_sample(
                        Some(key),
                        CaptureAutomationTarget::Device {
                            device: origin.device,
                            target: DeviceAutomationTarget::Vst3 {
                                parameter: origin.parameter,
                            },
                        },
                        origin.initial.normalized() as f32,
                        discrete,
                    );
                }
                self.capture_automation.active_gesture = Some(ActiveGestureContext::Plugin {
                    key,
                    origin,
                    recording,
                    discrete,
                });
            }
            GestureRequest::BeginSnapshot { key, device, .. } => {
                self.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Snapshot { key, device });
            }
            GestureRequest::Change { key, value, .. }
            | GestureRequest::Commit { key, value, .. } => {
                let active = self.capture_automation.active_gesture.as_ref();
                match active {
                    Some(ActiveGestureContext::Single {
                        key: active_key,
                        target,
                    }) if *active_key == key => match *target {
                        GestureTarget::TrackGain { track } => {
                            if let ParameterValue::Float(gain) = value {
                                self.push_capture_automation_sample(
                                    Some(key),
                                    CaptureAutomationTarget::TrackGain { track },
                                    gain,
                                    false,
                                );
                            }
                        }
                        GestureTarget::TrackBalance { track } => {
                            if let ParameterValue::Float(balance) = value {
                                self.push_capture_automation_sample(
                                    Some(key),
                                    CaptureAutomationTarget::TrackMixer {
                                        track,
                                        target: MixerLaneTarget::Balance,
                                    },
                                    balance,
                                    false,
                                );
                            }
                        }
                        GestureTarget::ReturnSend {
                            track,
                            return_track,
                        } => {
                            if let ParameterValue::Float(gain) = value {
                                self.push_capture_automation_sample(
                                    Some(key),
                                    CaptureAutomationTarget::TrackMixer {
                                        track,
                                        target: MixerLaneTarget::Send(return_track),
                                    },
                                    gain,
                                    false,
                                );
                            }
                        }
                        GestureTarget::DeviceParameter { device, parameter } => {
                            self.push_capture_device_params(
                                Some(key),
                                device,
                                [(parameter, value)],
                            );
                        }
                        _ => {}
                    },
                    Some(ActiveGestureContext::TrackGains {
                        key: active_key,
                        group,
                    }) if *active_key == key => {
                        if let ParameterValue::Float(anchor_gain) = value
                            && let Ok(values) = group.values(anchor_gain)
                        {
                            self.push_capture_gains(Some(key), values);
                        }
                    }
                    _ => {}
                }
            }
            GestureRequest::ChangePair { key, value, .. }
            | GestureRequest::CommitPair { key, value, .. } => {
                if let Some(ActiveGestureContext::Single {
                    key: active_key,
                    target:
                        GestureTarget::DeviceParameterPair {
                            device,
                            first,
                            second,
                        },
                }) = self.capture_automation.active_gesture
                    && active_key == key
                {
                    self.push_capture_device_params(
                        Some(key),
                        device,
                        [(first, value.first), (second, value.second)],
                    );
                }
            }
            GestureRequest::ChangePlugin { key, value, .. }
            | GestureRequest::CommitPlugin { key, value, .. } => {
                if let Some(ActiveGestureContext::Plugin {
                    key: active_key,
                    origin,
                    recording,
                    discrete,
                }) = self.capture_automation.active_gesture
                    && active_key == key
                    && !recording
                {
                    self.push_capture_automation_sample(
                        Some(key),
                        CaptureAutomationTarget::Device {
                            device: origin.device,
                            target: DeviceAutomationTarget::Vst3 {
                                parameter: origin.parameter,
                            },
                        },
                        value.normalized() as f32,
                        discrete,
                    );
                }
            }
            GestureRequest::ChangeSnapshot {
                key,
                touched_parameters,
                snapshot,
                ..
            }
            | GestureRequest::CommitSnapshot {
                key,
                touched_parameters,
                snapshot,
                ..
            } => {
                if let Some(ActiveGestureContext::Snapshot {
                    key: active_key,
                    device,
                }) = self.capture_automation.active_gesture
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
                self.capture_automation.active_gesture = None;
            }
            _ => {}
        }
    }

    /// Observe admitted non-gesture parameter commands (discrete toggles,
    /// direct device parameter steps, mixer nudges, sends).
    pub(super) fn record_capture_automation_request(&mut self, request: &Request) {
        if self.automation_capture_suppressed() {
            return;
        }
        match request {
            Request::SetDeviceParameter {
                device,
                parameter,
                value,
            } => {
                self.push_capture_device_params(None, *device, [(*parameter, *value)]);
            }
            Request::Edit(Command::Gain { track, gain }) => {
                self.push_capture_automation_sample(
                    None,
                    CaptureAutomationTarget::TrackGain { track: *track },
                    *gain,
                    false,
                );
            }
            Request::Edit(Command::SetTrackGains { gains }) => {
                self.push_capture_gains(None, gains.iter().copied());
            }
            Request::Edit(Command::Balance { track, balance }) => {
                self.push_capture_automation_sample(
                    None,
                    CaptureAutomationTarget::TrackMixer {
                        track: *track,
                        target: MixerLaneTarget::Balance,
                    },
                    *balance,
                    false,
                );
            }
            Request::Edit(Command::BalanceBy { track, amount }) => {
                if let Some(current) = self
                    .state
                    .as_ref()
                    .and_then(|s| s.project.track(*track))
                    .map(|t| t.balance())
                {
                    let next = (current + *amount).clamp(-1.0, 1.0);
                    self.push_capture_automation_sample(
                        None,
                        CaptureAutomationTarget::TrackMixer {
                            track: *track,
                            target: MixerLaneTarget::Balance,
                        },
                        next,
                        false,
                    );
                }
            }
            Request::Edit(Command::Mute { track, muted }) => {
                self.push_capture_automation_sample(
                    None,
                    CaptureAutomationTarget::TrackMixer {
                        track: *track,
                        target: MixerLaneTarget::Mute,
                    },
                    if *muted { 1.0 } else { 0.0 },
                    true,
                );
            }
            Request::Edit(Command::ToggleMute(track)) => {
                if let Some(currently_muted) = self
                    .state
                    .as_ref()
                    .and_then(|s| s.project.track(*track))
                    .map(|t| t.muted())
                {
                    self.push_capture_automation_sample(
                        None,
                        CaptureAutomationTarget::TrackMixer {
                            track: *track,
                            target: MixerLaneTarget::Mute,
                        },
                        if currently_muted { 0.0 } else { 1.0 },
                        true,
                    );
                }
            }
            Request::Edit(Command::ToggleTracksMute(tracks)) => {
                let Some(state) = &self.state else { return };
                // ToggleTracksMute assigns one shared state, even when
                // the selected tracks start with different mute values.
                let mut muted = false;
                for &id in tracks.ids() {
                    let Some(track) = state.project.track(id) else {
                        return;
                    };
                    muted |= !track.muted();
                }
                let value = if muted { 1.0 } else { 0.0 };
                self.push_capture_samples(
                    None,
                    tracks.ids().iter().map(|&track| {
                        (
                            CaptureAutomationTarget::TrackMixer {
                                track,
                                target: MixerLaneTarget::Mute,
                            },
                            value,
                            true,
                        )
                    }),
                );
            }
            Request::Edit(Command::SetReturnSend {
                track,
                return_track,
                gain,
            }) => {
                self.push_capture_automation_sample(
                    None,
                    CaptureAutomationTarget::TrackMixer {
                        track: *track,
                        target: MixerLaneTarget::Send(*return_track),
                    },
                    *gain,
                    false,
                );
            }
            _ => {}
        }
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
        self.capture_automation
            .buffer
            .available(self.project_generation, &state.project)
    }

    pub(super) fn capture_automation_label(&self) -> &'static str {
        if self.has_capturable_automation() {
            "capture automation · option+cmd+a"
        } else {
            "capture automation · move parameters to capture · option+cmd+a"
        }
    }

    pub(super) fn tick_capture_automation(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;

        if (!self.capture_automation.pending_reveal_targets.is_empty()
            || self.capture_automation.pending_status.is_some())
            && self.capture_automation.pending_cutoff.is_none()
            && !self.edit_pending()
        {
            let targets = std::mem::take(&mut self.capture_automation.pending_reveal_targets);
            if !targets.is_empty() {
                self.reveal_captured_automation_targets(&targets, cx);
            }
            if let Some(status) = self.capture_automation.pending_status.take() {
                self.status = status;
            }
            changed = true;
        }

        let has_now = self.has_capturable_automation();
        if has_now != self.capture_automation.last_has_capturable {
            self.capture_automation.last_has_capturable = has_now;
            changed = true;
        }
        changed
    }

    pub(super) fn acknowledge_automation_capture(&mut self) {
        if let Some(through) = self.capture_automation.pending_cutoff.take() {
            self.capture_automation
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
            self.gain_lane.track = Some(track);
        }
        let _ = self.reveal_arrangement_automation(cx);
    }

    pub(super) fn capture_automation(&mut self, cx: &mut Context<Self>) {
        if self.recording_blocks_capture() {
            self.error = Some("finish active recording before capturing automation".into());
            return;
        }
        if self.edit_pending()
            || self.capture_automation.planning
            || self.capture_automation.pending_cutoff.is_some()
        {
            self.error = Some("wait for pending edits before capturing automation".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(phrase) = self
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
            self.capture_automation.planning = true;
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
                    view.capture_automation.planning = false;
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
        if !self.enqueue(Request::Edit(Command::RetrospectiveCapture {
            commands: plan.commands,
            session_notes: None,
        })) {
            return;
        }
        self.capture_automation.pending_cutoff = Some(through);
        self.capture_automation.pending_reveal_targets = plan.captured_targets;
        self.capture_automation.pending_status = Some(format_capture_automation_status(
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
