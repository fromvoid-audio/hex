//! Controller motion is coalesced per parameter while its previous delivery
//! is pending. Releasing a pointer never finishes a latch pass.
use super::*;
use hex_lattice_contract::ForeignProcessorBinding;
use hex_session::{
    device_gesture::PluginParameterValue as Value,
    service::{DeviceCaptureTarget, automation_draft::Vst3CaptureTarget},
};

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    New,
    Live,
    Retry(Value),
    Release,
    Interrupt,
    Sealing,
}
#[derive(Clone, Copy)]
enum Sent {
    Begin,
    Change(Value),
    Release,
    Interrupt,
    Poll,
}
pub(super) struct PluginLatch {
    pub(super) scope: DeviceAutomationTakeScope,
    pub(super) origin: PluginParameterOrigin,
    pub(super) live_source: hex_audio::prepared::AppliedAudioSource,
    pub(super) pending_loop_revision: Option<u64>,
    pub(super) latest: Value,
    applied: Option<Value>,
    cancelled: bool,
    phase: Phase,
    flight: Option<(u64, Sent)>,
    pub(super) history: preview::History,
}
impl PluginLatch {
    pub(super) fn can_switch_loop(
        &self,
        source: hex_audio::prepared::AppliedAudioSource,
        epoch: u64,
    ) -> bool {
        self.phase == Phase::Live
            && !self.cancelled
            && self.flight.is_none()
            && self.applied == Some(self.latest)
            && self.pending_loop_revision.is_none()
            && self.live_source == source
            && self.scope.stamp.transport_epoch == epoch
    }

    fn next(&self, ending: bool) -> Option<(Sent, Action)> {
        if self.flight.is_some() {
            return None;
        }
        Some(match self.phase {
            Phase::Retry(value) => (Sent::Change(value), Action::ChangePluginLatch(value)),
            Phase::New => (Sent::Begin, Action::BeginPluginLatch(self.origin)),
            Phase::Live if self.applied != Some(self.latest) => (
                Sent::Change(self.latest),
                Action::ChangePluginLatch(self.latest),
            ),
            Phase::Live if !ending => return None,
            Phase::Live | Phase::Release => (Sent::Release, Action::ReleasePluginLatch),
            Phase::Interrupt => (Sent::Interrupt, Action::Interrupt),
            Phase::Sealing => (Sent::Poll, Action::PollDeferred),
        })
    }
}
impl Recorder {
    #[cfg(feature = "ui-test-support")]
    pub(in crate::editor) fn acknowledged_plugin_latches(&self) -> Vec<(u64, u32, f64)> {
        self.plugins
            .iter()
            .filter(|p| p.phase == Phase::Live && p.flight.is_none() && p.applied == Some(p.latest))
            .map(|p| {
                (
                    p.origin.device.value(),
                    p.origin.parameter,
                    p.latest.normalized(),
                )
            })
            .collect()
    }

    pub(super) fn plugin_previews(
        &self,
    ) -> impl Iterator<Item = (DeviceAutomationTakeScope, f64, &preview::History)> {
        let active = self
            .plugins
            .iter()
            .map(|lane| (lane.scope, lane.latest.normalized(), &lane.history));
        let deferred = self
            .deferred_takes
            .iter()
            .filter_map(|take| match &take.trace {
                preview::DeferredTrace::Plugin { history, value } => {
                    Some((take.scope, *value, history))
                }
                preview::DeferredTrace::Native(_) => None,
            });
        active.chain(deferred)
    }

    pub(in crate::editor) fn plugin_latch_value(
        &self,
        device: DeviceId,
        parameter: u32,
        binding: ForeignProcessorBinding,
    ) -> Option<f64> {
        self.plugin_previews().find_map(|(scope, value, _)| {
            let DeviceCaptureTarget::Vst3(target) = scope.target else {
                return None;
            };
            (target.device == device && target.parameter == parameter && target.binding == binding)
                .then_some(value)
        })
    }

    pub(in crate::editor) fn releasing_plugins(&self) -> bool {
        self.ending_plugins && self.plugins.iter().any(|p| p.phase != Phase::Sealing)
    }
    pub(in crate::editor) fn finish_plugins(&mut self) {
        self.ending_plugins = !self.plugins.is_empty();
    }

    pub(super) fn plugin_response(&mut self, id: u64, progress: Option<&Progress>) -> bool {
        let Some(index) = self
            .plugins
            .iter()
            .position(|p| p.flight.is_some_and(|(request, _)| request == id))
        else {
            return false;
        };
        let p = &mut self.plugins[index];
        let Some((_, sent)) = p.flight.take() else {
            return false;
        };
        match (sent, progress) {
            // The worker still owns this exact observation. A newer
            // controller value remains queued until this one is accepted.
            (Sent::Change(value), Some(Progress::Backpressured)) => p.phase = Phase::Retry(value),
            (_, None | Some(Progress::Pending | Progress::Backpressured)) => {}
            (Sent::Begin, Some(Progress::Started)) => p.phase = Phase::Live,
            (Sent::Change(value), Some(Progress::Appended)) => {
                p.applied = Some(value);
                p.phase = Phase::Live;
            }
            (_, Some(Progress::Sealing)) => p.phase = Phase::Sealing,
            (Sent::Release, Some(Progress::Appended)) => p.phase = Phase::Release,
            (Sent::Change(_), _) => p.phase = Phase::Release,
            (Sent::Release, _) => p.phase = Phase::Interrupt,
            _ => {
                let lane = self.plugins.remove(index);
                if matches!(progress, Some(Progress::Deferred)) {
                    self.deferred_takes.push_back(DeferredTake {
                        scope: lane.scope,
                        trace: preview::DeferredTrace::Plugin {
                            history: lane.history,
                            value: lane.latest.normalized(),
                        },
                    });
                }
                if self.plugins.is_empty() {
                    self.ending_plugins = false;
                }
            }
        }
        true
    }
}
impl EditorView {
    /// An original editor releases the SDK touch independently of transport.
    /// Keep a worker hold until the same pass boundary as a host knob.
    pub(in crate::editor) fn latch_original_editor(
        &mut self,
        input: &hex_editor_backend::PluginEditorInput,
    ) -> Result<bool, &'static str> {
        let Some(value) = input.value else {
            return Ok(false);
        };
        let recorder = &self.recording.native_automation;
        if recorder.has_deferred()
            || recorder.plugin_take.is_some()
            || input.query.output_identity != input.binding.root
            || input.query.context.project_generation != input.source.context.project_generation
            || !input.row.editable
            || input.row.automation_class.is_none()
            || self
                .state
                .as_ref()
                .and_then(|state| state.project.device(input.query.device))
                .and_then(|device| hex_session::service::vst3_automation_class(device.state()))
                != input.row.automation_class
        {
            return Ok(false);
        }
        let origin = PluginParameterOrigin {
            context: input.source.context,
            device: input.query.device,
            parameter: input.row.id,
            page_first: input.row.page_first,
            metadata_revision: input.row.metadata_revision,
            initial: Value::new(input.row.normalized)?,
        };
        self.queue_plugin_latch(origin, input.binding, None, value)
    }

    pub(in crate::editor) fn plugin_latch_event(
        &mut self,
        origin: PluginParameterOrigin,
        binding: ForeignProcessorBinding,
        phase: NumericEventPhase,
        value: Value,
    ) -> Result<bool, &'static str> {
        self.queue_plugin_latch(origin, binding, Some(phase), value)
    }

    fn queue_plugin_latch(
        &mut self,
        origin: PluginParameterOrigin,
        binding: ForeignProcessorBinding,
        knob_phase: Option<NumericEventPhase>,
        value: Value,
    ) -> Result<bool, &'static str> {
        if self.device_writes_live_automation(origin.device)
            != Some(hex_project::AutomationMode::Latch)
        {
            return Ok(false);
        }
        let Some(audio) = self.audio.as_ref() else {
            return Ok(false);
        };
        let Some(status) = audio.status().filter(|s| s.playing.load(Acquire)) else {
            return Ok(false);
        };
        let Some(source) = status.recording_source() else {
            return Err("wait for the current automation source");
        };
        if source.context != origin.context
            || source.output_identity != binding.root
            || self.recording.take_recovery.unresolved()
            || self.persistence.automation_close_preflight.frozen()
            || !self.audio_pub.play_intent.desired_playing(true)
        {
            return Err("wait for the current automation source");
        }
        let rec = &mut self.recording.native_automation;
        if rec.ending_plugins
            || rec.edit.is_some()
            || rec.editor_take.is_some()
            || rec.touch.as_ref().is_some_and(|t| !t.latch)
        {
            return Err("finish the current automation take first");
        }
        if knob_phase == Some(NumericEventPhase::Cancel) {
            if let Some(lane) = rec.plugins.iter_mut().find(|p| {
                p.origin.device == origin.device
                    && p.origin.parameter == origin.parameter
                    && p.origin.context == origin.context
            }) {
                lane.cancelled = true;
            }
            return Ok(true);
        }
        if knob_phase == Some(NumericEventPhase::Begin) {
            return Ok(true);
        }
        let class = self
            .state
            .as_ref()
            .and_then(|state| state.project.device(origin.device))
            .and_then(|d| hex_session::service::vst3_automation_class(d.state()))
            .ok_or("vst3 device changed")?;
        let target = DeviceCaptureTarget::Vst3(Vst3CaptureTarget {
            device: origin.device,
            parameter: origin.parameter,
            class,
            binding,
        });
        if let Some(lane) = rec.plugins.iter_mut().find(|p| p.scope.target == target) {
            lane.latest = value;
        } else if knob_phase.is_none() || value != origin.initial {
            if rec.latch_count() >= hex_engine::MAX_CONCURRENT_NATIVE_OVERRIDES as u64 {
                return Err("automation latch limit reached");
            }
            rec.serial = rec
                .serial
                .checked_add(1)
                .ok_or("automation gesture limit reached")?;
            let scope = DeviceAutomationTakeScope {
                target,
                stamp: DraftProvenance {
                    sample_rate: audio.sample_rate,
                    output_identity: source.output_identity,
                    project_generation: source.context.project_generation,
                    editor_revision: source.context.editor_revision,
                    audio_revision: source.audio_revision,
                    transport_epoch: status.transport_epoch.load(Acquire),
                    gesture_serial: rec.serial,
                },
            };
            rec.plugins.push(PluginLatch {
                scope,
                origin,
                live_source: source,
                pending_loop_revision: None,
                latest: value,
                // The SDK may already have updated the inventory to the
                // performed value. The host still needs its first PCM hold.
                applied: knob_phase.map(|_| origin.initial),
                cancelled: false,
                phase: Phase::New,
                flight: None,
                history: Default::default(),
            });
            self.show_recording_automation();
        }
        self.tick_plugin_latches();
        Ok(true)
    }

    pub(in crate::editor) fn tick_plugin_latches(&mut self) -> bool {
        let Some(first) = self.recording.native_automation.plugins.first() else {
            return false;
        };
        // Keep controller motion coalesced until both the editor and audio
        // have acknowledged the requested switch. A release must use that
        // same installed output, even when Stop follows the toggle.
        if self.pending_recording_loop_toggle() {
            return false;
        }
        let stamp = first.scope.stamp;
        let live = first.live_source;
        if first.pending_loop_revision.is_some()
            && self.audio_status().is_some_and(|s| {
                s.playing.load(Acquire)
                    && s.transport_epoch.load(Acquire) == stamp.transport_epoch
                    && s.recording_source() == Some(live)
            })
        {
            return false;
        }
        if self.automation_write_mode() != Some(hex_project::AutomationMode::Latch)
            || !self.audio_status().is_some_and(|s| {
                s.playing.load(Acquire)
                    && s.transport_epoch.load(Acquire) == stamp.transport_epoch
                    && s.recording_source() == Some(live)
            })
        {
            self.recording.native_automation.finish_plugins();
        }
        let mut changed = false;
        for i in 0..self.recording.native_automation.plugins.len() {
            let rec = &mut self.recording.native_automation;
            let Some(lane) = rec.plugins.get_mut(i) else {
                break;
            };
            let Some((sent, action)) = lane.next(rec.ending_plugins || lane.cancelled) else {
                continue;
            };
            let scope = lane.scope;
            let request_id = match rec.reserve_request() {
                Ok(id) => id,
                Err(reason) => {
                    self.error = Some(reason.into());
                    break;
                }
            };
            rec.plugins[i].flight = Some((request_id, sent));
            if self.enqueue(Request::DeviceAutomationTake {
                request_id,
                scope,
                action,
            }) {
                changed = true;
            } else {
                self.recording
                    .native_automation
                    .plugin_response(request_id, None);
            }
        }
        changed
    }
}

#[cfg(test)]
#[test]
fn stop_drains_backpressured_delivery_then_the_last_motion_before_release() {
    let native = touch();
    let device = native.audio.input.device();
    let stamp = native.scope.stamp;
    let binding = ForeignProcessorBinding {
        root: stamp.output_identity,
        graph: 1,
        instance: 1,
        epoch: 1,
    };
    let origin = PluginParameterOrigin {
        context: native.audio.source.context,
        device,
        parameter: 7,
        page_first: 0,
        metadata_revision: 1,
        initial: Value::new(0.25).unwrap(),
    };
    let scope = DeviceAutomationTakeScope {
        stamp,
        target: DeviceCaptureTarget::Vst3(Vst3CaptureTarget {
            device,
            parameter: 7,
            class: [1; 16],
            binding,
        }),
    };
    let pending = Value::new(0.5).unwrap();
    let latest = Value::new(0.75).unwrap();
    let mut recorder = Recorder::default();
    recorder.plugins.push(PluginLatch {
        scope,
        origin,
        live_source: native.audio.source,
        pending_loop_revision: None,
        latest,
        applied: Some(origin.initial),
        cancelled: false,
        phase: Phase::Live,
        flight: Some((1, Sent::Change(pending))),
        history: Default::default(),
    });
    recorder.finish_plugins();
    assert!(recorder.releasing_plugins());
    for (id, progress, expected) in [
        (1, Progress::Backpressured, Some(pending)),
        (2, Progress::Appended, Some(latest)),
        (3, Progress::Appended, None),
    ] {
        assert!(recorder.plugin_response(id, Some(&progress)));
        let lane = &mut recorder.plugins[0];
        let (sent, action) = lane.next(recorder.ending_plugins).unwrap();
        match action {
            Action::ChangePluginLatch(value) => assert_eq!(Some(value), expected),
            Action::ReleasePluginLatch => assert_eq!(expected, None),
            _ => panic!("unexpected latch action {action:?}"),
        }
        lane.flight = Some((id + 1, sent));
    }
    assert!(recorder.plugin_response(4, Some(&Progress::Sealing)));
    assert!(!recorder.releasing_plugins());
    assert!(matches!(
        recorder.plugins[0].next(true),
        Some((_, Action::PollDeferred))
    ));
}
