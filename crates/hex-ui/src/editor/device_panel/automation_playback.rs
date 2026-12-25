//! One display sample per device-panel repaint. The acknowledged project
//! owns the envelope and the audio status owns the audible position.
//! Values live only in the UI and grant no edit or processor authority.
use super::{DeviceControlIdentity, DevicePanelOwner, EditorView, ParameterKey};
use crate::editor::device_action_owner::device_in_panel;
use hex_engine::{NativeDeviceClass, NativeDeviceView};
use hex_lattice_contract::{DeviceAutomationTarget, DeviceTypeId, HostGain, ParameterValue};
use hex_project::{BeatTime, Device, DeviceId, Project};
use std::{collections::HashMap, sync::Arc, sync::atomic::Ordering::Acquire};

struct Frame {
    project: Arc<Project>,
    beat: BeatTime,
}

impl Frame {
    fn capture(view: &EditorView) -> Option<Self> {
        let status = view.audio_status()?;
        let source = view.audio_pub.audible_playback.as_ref()?;
        let applied = status.applied_revision.load(Acquire);
        // The callback can apply a preview before the matching project arrives
        // in GPUI. Continue sampling the last acknowledged project meanwhile.
        if !status.playing.load(Acquire)
            || source.project_generation != view.project_generation
            || source.audio_revision > applied
            || status.device_fault.load(Acquire)
            || status.render_fault.load(Acquire)
            || status.shutdown_complete.load(Acquire)
            || (source.audio_revision < applied
                && status.recording_source().is_some_and(|active| {
                    active.context.project_generation != view.project_generation
                }))
        {
            return None;
        }
        let project = &source.state.project;
        let beat = project
            .tempo_map()
            .frame_to_beat(status.audible_position.load(Acquire))
            .ok()?;
        Some(Self {
            project: Arc::clone(project),
            beat,
        })
    }

    fn owner_reads_automation(&self, owner: DevicePanelOwner) -> bool {
        let mode_owner = match owner {
            DevicePanelOwner::Track(id) => hex_project::AutomationModeOwner::Track(id),
            DevicePanelOwner::Return(id) => hex_project::AutomationModeOwner::Return(id),
            DevicePanelOwner::Main => hex_project::AutomationModeOwner::Main,
            DevicePanelOwner::Source(source) => self
                .project
                .tracks()
                .iter()
                .find(|t| t.source_id() == Some(source))
                .map_or(hex_project::AutomationModeOwner::Main, |t| {
                    hex_project::AutomationModeOwner::Track(t.id())
                }),
        };
        self.project
            .automation_mode(mode_owner)
            .is_some_and(hex_project::AutomationMode::reads_automation)
    }

    fn device_any(
        &self,
        owner: DevicePanelOwner,
        id: DeviceId,
        class: NativeDeviceClass,
        type_id: DeviceTypeId,
    ) -> Option<&Device> {
        let device = device_in_panel(owner, &self.project, id, class)?;
        (device.state().type_id() == type_id).then_some(device)
    }

    fn effective_bypassed(&self, device: &Device) -> bool {
        device
            .playback_automation_target(DeviceAutomationTarget::HostBypass)
            .filter(|lane| lane.is_reading())
            .and_then(|lane| lane.value_at(self.beat))
            .map_or(device.bypassed(), |value| value.get() >= 0.5)
    }

    fn device(
        &self,
        owner: DevicePanelOwner,
        id: DeviceId,
        class: NativeDeviceClass,
        type_id: DeviceTypeId,
    ) -> Option<&Device> {
        let device = self.device_any(owner, id, class, type_id)?;
        (!self.effective_bypassed(device)).then_some(device)
    }
}

#[derive(Default)]
pub(super) struct Values {
    frame: Option<Frame>,
    native: HashMap<ParameterKey, ParameterValue>,
    foreign: HashMap<(DeviceId, u32), ([u8; 16], f32)>,
    bypass: HashMap<DeviceId, bool>,
}

pub(super) fn begin(view: &mut EditorView) {
    let frame = Frame::capture(view);
    let values = &mut view.device_panel.playback_values;
    values.frame = frame;
    values.native.clear();
    values.foreign.clear();
    values.bypass.clear();
}

/// Resolve ownership once per displayed card, then sample only its active
/// lanes. Persistent widget bindings and graph displays reuse these values.
pub(super) fn sample(
    view: &mut EditorView,
    device: &Device,
    class: NativeDeviceClass,
    metadata: Option<&NativeDeviceView>,
) {
    let Some(owner) = view.device_panel.owner else {
        return;
    };
    let collapsed = view.device_panel.collapsed.contains(&device.id());
    let values = &mut view.device_panel.playback_values;
    let Some(frame) = &values.frame else {
        return;
    };
    if !frame.owner_reads_automation(owner) {
        return;
    }
    let id = device.id();
    let Some(device) = frame.device_any(owner, id, class, device.state().type_id()) else {
        return;
    };
    let mut automated_bypass = None;
    if let Some(lane) = device
        .playback_automation_target(DeviceAutomationTarget::HostBypass)
        .filter(|lane| lane.is_reading())
        && let Some(value) = lane.value_at(frame.beat)
    {
        let bypassed = value.get() >= 0.5;
        values.bypass.insert(id, bypassed);
        automated_bypass = Some(bypassed);
    }
    if collapsed || automated_bypass.unwrap_or(device.bypassed()) {
        return;
    }
    for lane in device.reading_automation() {
        match lane.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                if let Some(p) = metadata.and_then(|view| {
                    view.parameters
                        .iter()
                        .find(|p| p.descriptor.id == parameter)
                }) && let Some(semantics) = p.semantics
                    && let Some(value) = lane.value_at_with_scale(
                        frame.beat,
                        hex_lattice_contract::AutomationScale::for_parameter(
                            p.descriptor,
                            semantics.normalization,
                        ),
                    )
                    && let Ok(value) = semantics
                        .normalization
                        .denormalize(p.descriptor, value.get())
                {
                    values.native.insert(
                        ParameterKey {
                            device: id,
                            parameter,
                        },
                        value,
                    );
                }
            }
            DeviceAutomationTarget::Vst3 { parameter } => {
                if let Some(class) = lane.vst3_class
                    && let Some(value) = lane.value_at(frame.beat)
                {
                    values.foreign.insert((id, parameter), (class, value.get()));
                }
            }
            DeviceAutomationTarget::HostInputGain
            | DeviceAutomationTarget::HostOutputGain
            | DeviceAutomationTarget::HostBypass => {}
        }
    }
}

impl Values {
    pub(super) fn bypass(&self, device: DeviceId) -> Option<bool> {
        self.bypass.get(&device).copied()
    }

    pub(super) fn native(&self, key: ParameterKey) -> Option<ParameterValue> {
        self.native.get(&key).copied()
    }

    pub(super) fn trim(
        &self,
        owner: DevicePanelOwner,
        key: ParameterKey,
        identity: DeviceControlIdentity,
        target: DeviceAutomationTarget,
    ) -> Option<ParameterValue> {
        let frame = self.frame.as_ref()?;
        if !frame.owner_reads_automation(owner) {
            return None;
        }
        let device = frame.device(owner, key.device, identity.class, identity.type_id)?;
        let lane = device
            .playback_automation_target(target)
            .filter(|lane| lane.is_reading())?;
        let gain = HostGain::from_normalized(lane.value_at(frame.beat)?.get()).ok()?;
        Some(ParameterValue::Float(gain.db()))
    }

    pub(super) fn vst3(
        &self,
        device: DeviceId,
        parameter: u32,
        class: [u8; 16],
        steps: u32,
    ) -> Option<f64> {
        let (source, value) = self.foreign.get(&(device, parameter))?;
        if *source != class {
            return None;
        }
        let value = f64::from(*value);
        let steps = f64::from(steps);
        Some(if steps == 0.0 {
            value
        } else {
            (value * steps).round() / steps
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, TrackDeviceSlot};

    #[test]
    fn foreign_paint_checks_the_exact_class_and_stepped_values() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 2).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "fixture".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Effect,
                    state: hex_engine::default_native_device_state_for_class(
                        NativeDeviceClass::Effect,
                        DeviceTypeId::from_static("hex.rattle"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let device = editor.project().track(track).unwrap().devices()[0].id();
        let mut values = Values::default();
        values.foreign.insert((device, 17), ([2; 16], 0.625));
        assert_eq!(values.vst3(device, 17, [2; 16], 0), Some(0.625));
        assert_eq!(values.vst3(device, 17, [2; 16], 2), Some(0.5));
        assert_eq!(values.vst3(device, 17, [3; 16], 2), None);
        assert_eq!(values.vst3(device, 18, [2; 16], 2), None);
    }

    #[test]
    fn off_mode_suppresses_device_panel_trim_and_automation_readout() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "off-fallback".into(),
                    before_track: None,
                    slot: TrackDeviceSlot::Effect,
                    state: hex_engine::default_native_device_state_for_class(
                        NativeDeviceClass::Effect,
                        DeviceTypeId::from_static("hex.rattle"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("track");
        };
        let device = editor.project().track(track).unwrap().devices()[0].id();
        editor
            .execute(Command::from(
                hex_project::AutomationCommand::ReplaceDeviceAutomationTarget {
                    device,
                    target: DeviceAutomationTarget::HostInputGain,
                    points: vec![hex_project::AutomationPoint {
                        beat: BeatTime::ZERO,
                        value: hex_project::AutomationValue::new(0.75).unwrap(),
                        outgoing: hex_project::AutomationInterpolation::Linear,
                    }],
                },
            ))
            .unwrap();
        let key = ParameterKey {
            device,
            parameter: hex_engine::DEVICE_INPUT_GAIN.id,
        };
        let identity = DeviceControlIdentity {
            class: NativeDeviceClass::Effect,
            type_id: DeviceTypeId::from_static("hex.rattle"),
        };

        let mut values = Values {
            frame: Some(Frame {
                project: Arc::new(editor.project().clone()),
                beat: BeatTime::ZERO,
            }),
            ..Values::default()
        };
        assert!(
            values
                .trim(
                    DevicePanelOwner::Track(track),
                    key,
                    identity,
                    DeviceAutomationTarget::HostInputGain,
                )
                .is_some(),
            "read mode should evaluate device trim automation"
        );

        editor
            .execute(Command::from(
                hex_project::AutomationCommand::SetAutomationMode {
                    owner: hex_project::AutomationModeOwner::Track(track),
                    mode: hex_project::AutomationMode::Off,
                },
            ))
            .unwrap();
        values.frame = Some(Frame {
            project: Arc::new(editor.project().clone()),
            beat: BeatTime::ZERO,
        });
        assert_eq!(
            values.trim(
                DevicePanelOwner::Track(track),
                key,
                identity,
                DeviceAutomationTarget::HostInputGain,
            ),
            None,
            "off mode must suppress automated device trim readout so static authored value shows"
        );
    }
}
