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
        build_capture_automation, normalize_device_parameter_value,
    },
    capture_midi::CaptureTransportClock,
    device_gesture::{
        GestureKey, GestureRequest, GestureTarget, PluginParameterOrigin, PluginParameterValue,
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
    buffer: super::capture_history::CaptureHistory<CaptureAutomationBuffer>,
    active_gesture: Option<ActiveGestureContext>,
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
            buffer: super::capture_history::CaptureHistory::new(
                CaptureAutomationBuffer::has_capturable_automation,
            ),
            active_gesture: None,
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
        if self.automation_capture_suppressed() {
            return;
        }
        let timestamp_ns = self.capture_automation.now_ns();
        let transport = self.current_automation_capture_transport();
        self.capture_automation.buffer.push_with_gesture(
            CaptureAutomationEvent {
                generation: self.project_generation,
                target,
                timestamp_ns,
                transport,
                value,
                discrete,
            },
            gesture,
        );
    }

    fn push_capture_device_param(
        &mut self,
        gesture: Option<GestureKey>,
        device: DeviceId,
        parameter: hex_lattice_contract::ParameterId,
        value: ParameterValue,
    ) {
        if self.automation_capture_suppressed() {
            return;
        }
        let target = super::native_automation_recording::automation_target(parameter);
        let normalized = self
            .state
            .as_ref()
            .and_then(|s| normalize_device_parameter_value(&s.project, device, target, value));
        if let Some((norm, discrete)) = normalized {
            self.push_capture_automation_sample(
                gesture,
                CaptureAutomationTarget::Device { device, target },
                norm,
                discrete,
            );
        }
    }

    /// Observe a submitted continuous gesture step from `pump_device_gesture`.
    pub(super) fn record_capture_automation_gesture(&mut self, request: &GestureRequest) {
        let current = self
            .capture_automation
            .active_gesture
            .as_ref()
            .map(ActiveGestureContext::key);
        if let GestureRequest::Cancel { key } = *request {
            if current == Some(key) {
                self.capture_automation.buffer.cancel_gesture(key);
                self.capture_automation.active_gesture = None;
            }
            return;
        }
        if self.automation_capture_suppressed() {
            self.capture_automation.active_gesture = None;
            return;
        }
        match *request {
            GestureRequest::Begin { key, target } => {
                self.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Single { key, target });
            }
            GestureRequest::BeginTrackGains { key, group } => {
                for (track, gain) in group.entries() {
                    self.push_capture_automation_sample(
                        Some(key),
                        CaptureAutomationTarget::TrackGain { track },
                        gain,
                        false,
                    );
                }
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
                        false,
                    );
                }
                self.capture_automation.active_gesture = Some(ActiveGestureContext::Plugin {
                    key,
                    origin,
                    recording,
                });
            }
            GestureRequest::BeginSnapshot { key, device, .. } => {
                self.capture_automation.active_gesture =
                    Some(ActiveGestureContext::Snapshot { key, device });
            }
            GestureRequest::Change { key, value, .. }
            | GestureRequest::Commit { key, value, .. } => {
                let is_commit = matches!(request, GestureRequest::Commit { .. });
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
                            self.push_capture_device_param(Some(key), device, parameter, value);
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
                            for (track, gain) in values {
                                self.push_capture_automation_sample(
                                    Some(key),
                                    CaptureAutomationTarget::TrackGain { track },
                                    gain,
                                    false,
                                );
                            }
                        }
                    }
                    _ => {}
                }
                if is_commit && current == Some(key) {
                    self.capture_automation.active_gesture = None;
                }
            }
            GestureRequest::ChangePair { key, value, .. }
            | GestureRequest::CommitPair { key, value, .. } => {
                let is_commit = matches!(request, GestureRequest::CommitPair { .. });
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
                    self.push_capture_device_param(Some(key), device, first, value.first);
                    self.push_capture_device_param(Some(key), device, second, value.second);
                }
                if is_commit && current == Some(key) {
                    self.capture_automation.active_gesture = None;
                }
            }
            GestureRequest::ChangePlugin { key, value, .. }
            | GestureRequest::CommitPlugin { key, value, .. } => {
                let is_commit = matches!(request, GestureRequest::CommitPlugin { .. });
                if let Some(ActiveGestureContext::Plugin {
                    key: active_key,
                    origin,
                    recording,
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
                        false,
                    );
                }
                if is_commit && current == Some(key) {
                    self.capture_automation.active_gesture = None;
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
                let is_commit = matches!(request, GestureRequest::CommitSnapshot { .. });
                if let Some(ActiveGestureContext::Snapshot {
                    key: active_key,
                    device,
                }) = self.capture_automation.active_gesture
                    && active_key == key
                    && let Ok(ids) = touched_parameters.ids(&snapshot)
                {
                    let updates: Vec<_> = ids
                        .filter_map(|id| {
                            snapshot
                                .entries()
                                .iter()
                                .find(|&&(param_id, _)| param_id == id)
                                .copied()
                        })
                        .collect();
                    for (param_id, val) in updates {
                        self.push_capture_device_param(Some(key), device, param_id, val);
                    }
                }
                if is_commit && current == Some(key) {
                    self.capture_automation.active_gesture = None;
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
                self.push_capture_device_param(None, *device, *parameter, *value);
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
                let gains = gains.clone();
                for (track, gain) in gains {
                    self.push_capture_automation_sample(
                        None,
                        CaptureAutomationTarget::TrackGain { track },
                        gain,
                        false,
                    );
                }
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
                let updates: Vec<(TrackId, f32)> = self
                    .state
                    .as_ref()
                    .map(|s| {
                        tracks
                            .ids()
                            .iter()
                            .filter_map(|&track| {
                                s.project
                                    .track(track)
                                    .map(|t| (track, if t.muted() { 0.0 } else { 1.0 }))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for (track, val) in updates {
                    self.push_capture_automation_sample(
                        None,
                        CaptureAutomationTarget::TrackMixer {
                            track,
                            target: MixerLaneTarget::Mute,
                        },
                        val,
                        true,
                    );
                }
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
            false,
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
        if phrase.lanes.iter().map(|l| l.events.len()).sum::<usize>() > 512 {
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
mod tests {
    use super::super::midi_canvas::creation_tests::pump;
    use super::super::test_environment::Environment;
    use super::*;
    use gpui::{AppContext, Modifiers, TestAppContext, VisualTestContext};
    use hex_lattice_contract::{DeviceTypeId, ParameterId};
    use hex_project::BeatTime;
    use hex_session::service::Service;
    use std::sync::Arc;

    fn next_service_event(service: &Service) -> hex_session::service::Event {
        let until = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                assert!(event.error.is_none(), "{:?}", event.error);
                return event;
            }
            assert!(
                std::time::Instant::now() < until,
                "capture_automation test service event hang guard expired"
            );
            std::thread::yield_now();
        }
    }

    fn live_utility_window(
        cx: &mut TestAppContext,
    ) -> (
        VisualTestContext,
        gpui::Entity<EditorView>,
        Arc<Environment>,
        TrackId,
        DeviceId,
    ) {
        cx.update(super::super::bind_editor_keys);
        let environment = Environment::new().unwrap();
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let _ = next_service_event(&service);
        service
            .submit(Request::Edit(Command::AddTrack {
                name: "synth".into(),
            }))
            .unwrap();
        let ev = next_service_event(&service);
        let track = ev.state.project.tracks()[0].id();
        let utility = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        service
            .submit(Request::Edit(Command::InsertDevice {
                track,
                before: None,
                state: utility,
            }))
            .unwrap();
        let ev = next_service_event(&service);
        let device = ev.state.project.tracks()[0].devices()[0].id();

        let handle = *cx.add_window(|_, _| gpui::Empty);
        let editor = cx
            .update_window(handle, |_, window, cx| {
                window.activate_window();
                let editor = window.replace_root(cx, |window, cx| {
                    EditorView::new_for_test_with_environment(
                        window,
                        cx,
                        service,
                        Arc::clone(&environment),
                    )
                });
                editor.update(cx, |v, cx| {
                    v.receive(ev);
                    v.selected_track = Some(track);
                    cx.notify();
                });
                editor
            })
            .unwrap();
        let visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        (visual, editor, environment, track, device)
    }

    #[gpui::test]
    fn cancel_retires_only_its_own_movements(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, track, _device) = live_utility_window(cx);
        editor.update(&mut visual, |view, _| {
            let key = GestureKey {
                generation: view.project_generation,
                token: 10,
            };
            let stale = GestureKey { token: 9, ..key };
            view.record_capture_automation_gesture(&GestureRequest::Begin {
                key,
                target: GestureTarget::TrackGain { track },
            });
            view.record_capture_automation_gesture(&GestureRequest::Cancel { key: stale });
            view.record_capture_automation_gesture(&GestureRequest::Change {
                key,
                sequence: 1,
                value: ParameterValue::Float(0.5),
            });
            assert!(view.has_capturable_automation());
            view.record_capture_automation_request(&Request::Edit(Command::ToggleMute(track)));
            view.record_capture_automation_gesture(&GestureRequest::Cancel { key });
            let phrase = view
                .capture_automation
                .buffer
                .extract_latest_phrase(
                    view.project_generation,
                    &view.state.as_ref().unwrap().project,
                )
                .unwrap();
            assert_eq!(phrase.lanes.len(), 1);
            assert_eq!(
                phrase.lanes[0].target,
                CaptureAutomationTarget::TrackMixer {
                    track,
                    target: MixerLaneTarget::Mute
                }
            );
        });
    }

    #[gpui::test]
    fn rejected_capture_can_retry_a_dense_phrase(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, track, _device) = live_utility_window(cx);
        editor.update(&mut visual, |view, cx| {
            for i in 0..600 {
                view.capture_automation.buffer.push(CaptureAutomationEvent {
                    generation: view.project_generation,
                    target: CaptureAutomationTarget::TrackGain { track },
                    timestamp_ns: i * 1_000_000,
                    transport: CaptureTransportClock {
                        playing: true,
                        arrangement_frame: i * 48,
                        sample_rate: 48000,
                    },
                    value: i as f32 / 600.0,
                    discrete: false,
                });
            }
            let state = view.state.as_ref().unwrap();
            let phrase = view
                .capture_automation
                .buffer
                .extract_latest_phrase(view.project_generation, &state.project)
                .unwrap();
            let mut plan = build_capture_automation(&state.project, &phrase, 0).unwrap();
            // A forbidden second edit must roll back the preceding valid lane.
            plan.commands.push(Command::ToggleMute(track));
            view.submit_automation_capture(Ok(plan), phrase.latest_event_ns, cx);
            assert!(view.has_capturable_automation());
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, cx| {
            assert!(view.error.is_some());
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .gain_envelope()
                    .is_empty()
            );
            assert!(view.has_capturable_automation());
            view.capture_automation(cx);
        });
        visual.run_until_parked();
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(!view.has_capturable_automation());
            assert!(
                !view
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(track)
                    .unwrap()
                    .gain_envelope()
                    .is_empty()
            );
        });
    }

    #[gpui::test]
    fn button_next_to_capture_midi_captures_jammed_device_and_mixer_automation(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, _env, track, device) = live_utility_window(cx);

        let midi_bounds = visual
            .debug_bounds("capture-midi-toggle")
            .expect("capture midi button visible");
        let auto_bounds = visual
            .debug_bounds("capture-automation-toggle")
            .expect("capture automation button visible");
        assert!(
            auto_bounds.origin.x > midi_bounds.origin.x,
            "capture automation button must sit right next to capture midi"
        );

        let param = ParameterId::new(1).unwrap();
        editor.update(&mut visual, |view, _| {
            assert!(!view.has_capturable_automation());
            let generation = view.project_generation;
            let (norm_a, _) = normalize_device_parameter_value(
                &view.state.as_ref().unwrap().project,
                device,
                DeviceAutomationTarget::Parameter(param),
                ParameterValue::Float(0.5),
            )
            .unwrap();
            let (norm_b, _) = normalize_device_parameter_value(
                &view.state.as_ref().unwrap().project,
                device,
                DeviceAutomationTarget::Parameter(param),
                ParameterValue::Float(1.5),
            )
            .unwrap();
            for (idx, (frame, norm, pan)) in [
                (0_u64, norm_a, -0.5_f32),
                (24_000, norm_b, 0.25),
                (48_000, norm_a, 0.75),
            ]
            .into_iter()
            .enumerate()
            {
                let ts = (idx as u64 + 1) * 100_000_000;
                let clock = CaptureTransportClock {
                    playing: true,
                    arrangement_frame: frame,
                    sample_rate: 48_000,
                };
                view.capture_automation.buffer.push(CaptureAutomationEvent {
                    generation,
                    target: CaptureAutomationTarget::Device {
                        device,
                        target: DeviceAutomationTarget::Parameter(param),
                    },
                    timestamp_ns: ts,
                    transport: clock,
                    value: norm,
                    discrete: false,
                });
                view.capture_automation.buffer.push(CaptureAutomationEvent {
                    generation,
                    target: CaptureAutomationTarget::TrackMixer {
                        track,
                        target: MixerLaneTarget::Balance,
                    },
                    timestamp_ns: ts + 10_000_000,
                    transport: clock,
                    value: pan,
                    discrete: false,
                });
            }
            assert!(view.has_capturable_automation());
        });

        let auto_btn = auto_bounds.center();
        visual.simulate_click(auto_btn, Modifiers::default());
        for _ in 0..8 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            let dev_lane = state
                .project
                .device(device)
                .unwrap()
                .automation_target(DeviceAutomationTarget::Parameter(param))
                .expect("device automation lane captured");
            assert_eq!(dev_lane.points.len(), 3);
            assert_eq!(dev_lane.points[0].beat, BeatTime::ZERO);
            assert_eq!(dev_lane.points[2].beat, BeatTime::from_quarters(2).unwrap());
            assert!(dev_lane.is_reading());

            let bal_lane = state.project.track(track).unwrap().balance_lane();
            assert_eq!(bal_lane.points().len(), 3);
            assert!((bal_lane.points()[0].value - (-0.5)).abs() < 1e-5);
            assert!((bal_lane.points()[2].value - 0.75).abs() < 1e-5);

            assert!(
                view.automation_view.enabled,
                "capture automation should reveal Arrangement automation lanes"
            );
            assert!(
                !view.has_capturable_automation(),
                "captured automation must be marked consumed"
            );
            assert!(
                view.status.starts_with("captured 2 automation lanes"),
                "unexpected status: {}",
                view.status
            );
        });
    }

    #[gpui::test]
    fn live_device_gesture_and_mute_toggle_feed_capture_automation_while_recording_off(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, editor, _env, track, device) = live_utility_window(cx);
        let param = ParameterId::new(1).unwrap();

        editor.update(&mut visual, |view, _| {
            assert!(!view.automation_record_enabled());
            assert!(!view.has_capturable_automation());

            // Live device parameter gesture feeds buffer.
            view.begin_device_gesture(
                GestureTarget::DeviceParameter {
                    device,
                    parameter: param,
                },
                ParameterValue::Float(1.0),
            )
            .unwrap();
            view.change_device_gesture(ParameterValue::Float(1.5))
                .unwrap();
            view.finish_device_gesture(ParameterValue::Float(0.5))
                .unwrap();
        });
        for _ in 0..4 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.update(&mut visual, |view, cx| {
            assert!(
                view.has_capturable_automation(),
                "finished device gesture should populate capture automation buffer"
            );
            // Direct mute toggle also feeds buffer.
            assert!(view.enqueue(Request::Edit(Command::ToggleMute(track))));
            let _ = cx;
        });
        for _ in 0..4 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.update(&mut visual, |view, cx| {
            view.capture_automation(cx);
        });
        for _ in 0..8 {
            pump(&editor, &mut visual);
            editor.update(&mut visual, |view, cx| {
                view.tick(cx);
            });
            visual.run_until_parked();
        }

        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert!(
                state
                    .project
                    .device(device)
                    .unwrap()
                    .automation_target(DeviceAutomationTarget::Parameter(param))
                    .is_some(),
                "captured live device gesture should create automation lane"
            );
            assert!(
                !state.project.track(track).unwrap().mute_lane().is_empty(),
                "captured mute toggle should create mute automation lane"
            );
            assert!(!view.has_capturable_automation());
        });
    }
}
