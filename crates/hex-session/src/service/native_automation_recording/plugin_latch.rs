//! A host knob keeps its exact SDK gesture until pass release. Only confirmed
//! final-output observations enter the same draft writer as ordinary touches.
use super::super::{
    PluginParameterGestureError as Error, PluginParameterGestureInput,
    PluginParameterObservation as Observation, WorkerAudioSink, vst3_automation_class,
};
use super::*;
use crate::device_gesture::{
    GestureKey, GestureSnapshot, PluginGesturePreparation as Operation, plugin_snapshot,
};
use DeviceAutomationTakeAction as Action;

pub(super) struct Hold {
    snapshot: GestureSnapshot,
    pending: std::collections::VecDeque<Observation>,
}

impl Lane {
    // The draft key stays at Begin. Only a verified loop successor can
    // change the context in which this same held parameter is delivered.
    pub(in crate::service) fn plugin_latch_context(
        &self,
        scope: DeviceAutomationTakeScope,
    ) -> AudioSourceContext {
        self.active
            .iter()
            .chain(&self.held)
            .find(|a| a.scope == scope && a.plugin.is_some())
            .map_or_else(|| scope.context(), |a| a.binding.context)
    }

    fn hold(&mut self, scope: DeviceAutomationTakeScope) -> Result<&mut Hold, String> {
        self.active
            .iter_mut()
            .chain(&mut self.held)
            .find(|a| a.scope == scope)
            .and_then(|a| a.plugin.as_deref_mut())
            .ok_or_else(|| "vst3 latch is no longer active".into())
    }

    pub(in crate::service) fn plugin_latch(
        &mut self,
        session: &Session,
        document_base: Option<&Path>,
        scope: DeviceAutomationTakeScope,
        action: &Action,
        sink: &mut dyn WorkerAudioSink,
        recovery: Option<&Path>,
    ) -> Result<Step, String> {
        let DeviceCaptureTarget::Vst3(target) = scope.target else {
            return Err("expected a vst3 latch target".into());
        };
        // A transport discontinuity may close several holds together, in a
        // different order from the editor's release requests.
        if self
            .active
            .iter()
            .chain(&self.held)
            .any(|a| a.plugin.is_some())
        {
            for _ in 0..hex_engine::MAX_CONCURRENT_NATIVE_OVERRIDES {
                let Some(receipt) = sink.take_plugin_parameter_observation() else {
                    break;
                };
                let key = match &receipt {
                    Observation::Interrupted { key, .. } | Observation::Unchanged { key } => *key,
                    Observation::Delivered(point) | Observation::Restored(point) => point.key,
                    _ => return Err("unexpected vst3 latch receipt".into()),
                };
                let hold = self
                    .active
                    .iter_mut()
                    .chain(&mut self.held)
                    .filter_map(|a| a.plugin.as_deref_mut())
                    .find(|h| h.snapshot.key == key)
                    .ok_or("vst3 receipt belongs to a different gesture")?;
                hold.pending.push_back(receipt);
            }
        }
        let context = self.plugin_latch_context(scope);
        let device = session
            .project()
            .device(target.device)
            .filter(|d| vst3_automation_class(d.state()) == Some(target.class))
            .ok_or("vst3 device changed")?;
        let lane = device.automation_target(hex_project::DeviceAutomationTarget::Vst3 {
            parameter: target.parameter,
        });
        let mut send = |operation| {
            sink.prepare_plugin_parameter_gesture(PluginParameterGestureInput {
                context,
                operation,
                canonical_state: device.state(),
                reading_class: lane.filter(|l| l.is_reading()).and_then(|l| l.vst3_class),
                isolated_class: Some(target.class),
                confirm_delivery: true,
                record_touch: true,
                instrument: session
                    .project()
                    .native_sources()
                    .iter()
                    .any(|s| s.instrument().id() == target.device),
            })
            .map_err(|error| match error {
                Error::Refused(reason) | Error::SourceLost(reason) => reason,
            })?;
            sink.take_plugin_parameter_observation()
                .ok_or_else(|| String::from("vst3 latch delivery was not confirmed"))
        };
        if let Action::BeginPluginLatch(origin) = *action {
            if origin.device != target.device
                || origin.parameter != target.parameter
                || origin.context != context
                || scope.stamp.gesture_serial == 0
            {
                return Err("vst3 latch origin changed".into());
            }
            let directory = match recovery.and_then(Path::parent) {
                Some(directory) => directory.join("automation-drafts"),
                None => super::super::automation_draft::default_directory()?,
            };
            let snapshot = plugin_snapshot(
                GestureKey {
                    generation: context.project_generation,
                    token: scope.stamp.gesture_serial,
                },
                origin,
            );
            let ready = send(Operation::Begin {
                origin,
                snapshot,
                recording: true,
            })?;
            let result = (|| {
                if DeviceAutomationTakeScope::from_plugin_ready(context, &ready)? != scope {
                    return Err("vst3 latch source changed".into());
                }
                let Observation::Ready {
                    source,
                    continuous_base,
                    ..
                } = ready
                else {
                    return Err("expected a single vst3 latch".into());
                };
                let step = self.begin_latch(session, document_base, scope, source, &directory)?;
                if let Some(active) = &mut self.active {
                    active.plugin = Some(Box::new(Hold {
                        snapshot,
                        pending: Default::default(),
                    }));
                    active.curve.plugin_base = continuous_base;
                }
                Ok(step)
            })();
            if result.is_err() {
                send(Operation::Restore {
                    snapshot,
                    initial: origin.initial,
                })?;
            }
            return result;
        }
        let hold = self.hold(scope)?;
        let observation = if let Some(pending) = hold.pending.pop_front() {
            Box::new(pending)
        } else {
            let mut snapshot = hold.snapshot;
            let operation = match *action {
                Action::ChangePluginLatch(value) => {
                    if snapshot.sequence != 0 && snapshot.plugin_value == Some(value) {
                        return Ok(Step::Progress(DeviceAutomationTakeProgress::Appended));
                    }
                    snapshot.sequence = snapshot
                        .sequence
                        .checked_add(1)
                        .ok_or("vst3 gesture sequence exhausted")?;
                    snapshot.plugin_value = Some(value);
                    Operation::Preview(snapshot)
                }
                Action::ReleasePluginLatch => Operation::Restore {
                    snapshot,
                    initial: snapshot.plugin_value.ok_or("vst3 latch has no value")?,
                },
                _ => return Err("invalid vst3 latch input".into()),
            };
            let receipt = send(operation)?;
            hold.snapshot = snapshot;
            Box::new(receipt)
        };
        let delivery = Action::PluginObservation(observation);
        let step = self.receive(session, document_base, context, scope, &delivery);
        if matches!(
            step,
            Err(_) | Ok(Step::Progress(DeviceAutomationTakeProgress::Backpressured))
        ) && let Action::PluginObservation(observation) = delivery
        {
            self.hold(scope)?.pending.push_front(*observation);
        }
        step
    }
}
