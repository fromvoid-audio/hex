//! The mixer and effect values of console scenes, resolved on control. The
//! callback sets them as live overrides, so no processor is rebuilt.
use crate::{
    Invalid, MixerRecordingControl, NativeDeviceClass, NativeParameterInputTarget,
    device_automation::native_parameter_input_target,
};
use hex_lattice::{NativeTransientOperation, NativeTransientValue};
use hex_lattice_contract::{HostGain, ParameterValue};
use hex_project::{
    DeviceAutomationTarget, DeviceId, Project, SceneId, SceneRecallTarget, SceneRecallValue,
    TrackId,
};

/// `authored` is what the control is set to in the project. When it changes
/// under a playing scene, the control was moved by hand and wins.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PreparedRecall {
    Mixer {
        track: TrackId,
        control: MixerRecordingControl,
        value: f32,
        authored: f32,
    },
    Effect {
        target: NativeParameterInputTarget,
        operation: NativeTransientOperation,
        authored: NativeTransientOperation,
    },
}

impl PreparedRecall {
    pub(crate) fn same_control(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Mixer { track, control, .. },
                Self::Mixer {
                    track: other,
                    control: other_control,
                    ..
                },
            ) => (track, control) == (other, other_control),
            (Self::Effect { target, .. }, Self::Effect { target: other, .. }) => {
                (target.device(), target.target()) == (other.device(), other.target())
            }
            _ => false,
        }
    }

    pub(crate) fn same_authored(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Mixer { authored, .. },
                Self::Mixer {
                    authored: other, ..
                },
            ) => authored == other,
            (
                Self::Effect { authored, .. },
                Self::Effect {
                    authored: other, ..
                },
            ) => authored == other,
            _ => false,
        }
    }
}

/// One scene's values. Controls that cannot be set now are left out.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PreparedSceneRecall {
    pub(crate) scene: SceneId,
    pub(crate) values: Vec<PreparedRecall>,
}

pub(crate) fn prepare(project: &Project) -> Result<Vec<PreparedSceneRecall>, Invalid> {
    let mut recalls = Vec::new();
    for scene in project.scenes() {
        if scene.recall().is_empty() {
            continue;
        }
        let mut values = Vec::new();
        values
            .try_reserve_exact(scene.recall().len())
            .and_then(|()| recalls.try_reserve(1))
            .map_err(|_| Invalid("could not reserve scene values"))?;
        let resolved = scene.recall().iter().map(|value| resolve(project, *value));
        values.extend(resolved.filter_map(Result::ok));
        recalls.push(PreparedSceneRecall {
            scene: scene.id(),
            values,
        });
    }
    Ok(recalls)
}

/// Why a scene cannot set `target` now, if it cannot.
pub fn scene_recall_unavailable(project: &Project, target: SceneRecallTarget) -> Option<Invalid> {
    let value = scene_recall_current_value(project, target);
    value
        .and_then(|value| resolve(project, SceneRecallValue { target, value }))
        .err()
}

/// The value `target` is set to in the project, as a scene stores it.
pub fn scene_recall_current_value(
    project: &Project,
    target: SceneRecallTarget,
) -> Result<f32, Invalid> {
    let track = |id| project.track(id).ok_or(Invalid("the track is missing"));
    Ok(match target {
        SceneRecallTarget::Gain(id) => track(id)?.gain(),
        SceneRecallTarget::Balance(id) => track(id)?.balance(),
        SceneRecallTarget::Mute(id) => f32::from(u8::from(track(id)?.muted())),
        SceneRecallTarget::Send(id, to) => {
            let sends = track(id)?.sends();
            if !project.return_tracks().iter().any(|bus| bus.id() == to) {
                return Err(Invalid("the return is missing"));
            }
            let send = sends.iter().find(|send| send.return_track() == to);
            send.map_or(0.0, |send| send.gain())
        }
        SceneRecallTarget::Device(device, target) => {
            let state = project
                .device(device)
                .ok_or(Invalid("the device is missing"))?;
            match target {
                DeviceAutomationTarget::HostBypass => f32::from(u8::from(state.bypassed())),
                DeviceAutomationTarget::HostInputGain => {
                    host_gain(state.state().input_gain_millidb())?.normalized()
                }
                DeviceAutomationTarget::HostOutputGain => {
                    host_gain(state.state().output_gain_millidb())?.normalized()
                }
                DeviceAutomationTarget::Parameter(id) => {
                    let (descriptor, normalization, value) = parameter(project, device, id)?;
                    normalization
                        .normalize(descriptor, value)
                        .map_err(|_| Invalid("the device value is invalid"))?
                }
                DeviceAutomationTarget::Vst3 { .. } => {
                    return Err(Invalid("scenes cannot set plug-in parameters"));
                }
            }
        }
    })
}

fn host_gain(millidb: i32) -> Result<HostGain, Invalid> {
    HostGain::from_millidb(millidb).map_err(|_| Invalid("the device gain is invalid"))
}

type Parameter = (
    hex_lattice_contract::ParameterDescriptor,
    hex_lattice_contract::ParameterNormalization,
    ParameterValue,
);

fn parameter(
    project: &Project,
    device: DeviceId,
    id: hex_lattice_contract::ParameterId,
) -> Result<Parameter, Invalid> {
    let device = project
        .device(device)
        .ok_or(Invalid("the device is missing"))?;
    let view = crate::native_device_view_for_class(NativeDeviceClass::Effect, device.state())?;
    let mut parameters = view.parameters.iter();
    let found = parameters
        .find(|parameter| parameter.descriptor.id == id)
        .ok_or(Invalid("the device has no such parameter"))?;
    let semantics = found
        .semantics
        .ok_or(Invalid("scenes cannot set this parameter"))?;
    Ok((found.descriptor, semantics.normalization, found.value))
}

fn resolve(project: &Project, value: SceneRecallValue) -> Result<PreparedRecall, Invalid> {
    let authored = scene_recall_current_value(project, value.target)?;
    let mixer = |track, control| PreparedRecall::Mixer {
        track,
        control,
        value: value.value,
        authored,
    };
    let (device, target) = match value.target {
        SceneRecallTarget::Gain(id) => return Ok(mixer(id, MixerRecordingControl::Gain)),
        SceneRecallTarget::Balance(id) => return Ok(mixer(id, MixerRecordingControl::Balance)),
        SceneRecallTarget::Mute(id) => return Ok(mixer(id, MixerRecordingControl::Mute)),
        SceneRecallTarget::Send(id, to) => {
            return Ok(mixer(id, MixerRecordingControl::Send(to.value())));
        }
        SceneRecallTarget::Device(device, target) => (device, target),
    };
    let input = native_parameter_input_target(project, device, target)?;
    if input.device_class() != NativeDeviceClass::Effect {
        return Err(Invalid("scenes can set mixer and effect controls only"));
    }
    let operation = |normalized| {
        let value = match target {
            DeviceAutomationTarget::HostBypass => {
                NativeTransientValue::HostBypass(normalized >= 0.5)
            }
            DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
                let gain = HostGain::from_normalized(normalized)
                    .map_err(|_| Invalid("the scene value is invalid"))?;
                if target == DeviceAutomationTarget::HostInputGain {
                    NativeTransientValue::HostInputGain(gain)
                } else {
                    NativeTransientValue::HostOutputGain(gain)
                }
            }
            DeviceAutomationTarget::Parameter(id) => {
                let (descriptor, normalization, _) = parameter(project, device, id)?;
                let value = normalization
                    .denormalize(descriptor, normalized)
                    .map_err(|_| Invalid("the scene value is invalid"))?;
                NativeTransientValue::Parameter { id, value }
            }
            DeviceAutomationTarget::Vst3 { .. } => {
                return Err(Invalid("scenes cannot set plug-in parameters"));
            }
        };
        Ok(NativeTransientOperation::Set(value))
    };
    Ok(PreparedRecall::Effect {
        target: input,
        operation: operation(value.value)?,
        authored: operation(authored)?,
    })
}
