use hex_engine::{NativeDeviceClass, NativeDeviceParameterView, NativeDeviceView};
use hex_lattice_contract::{DeviceAutomationTarget, HostGain, ParameterKind, ParameterValue};
use hex_project::{DeviceId, DeviceUnitClass, Project};
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
};

/// Retain only the last device's view and approved targets. A weak reference
/// distinguishes snapshots without keeping old projects alive across edits.
#[derive(Default)]
pub struct DeviceCaptureNormalizer {
    project: Weak<Project>,
    device: Option<DeviceId>,
    view: Option<NativeDeviceView>,
    approved: BTreeMap<DeviceAutomationTarget, Law>,
}

impl DeviceCaptureNormalizer {
    pub fn normalize(
        &mut self,
        project: &Arc<Project>,
        device: DeviceId,
        target: DeviceAutomationTarget,
        value: ParameterValue,
    ) -> Option<(f32, bool)> {
        if self.device != Some(device) || self.project.as_ptr() != Arc::as_ptr(project) {
            self.project = Arc::downgrade(project);
            self.device = Some(device);
            self.view = None;
            self.approved.clear();
        }
        let law = match self.approved.entry(target) {
            std::collections::btree_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                *entry.insert(resolve(project, device, target, &mut self.view)?)
            }
        };
        law.normalize(self.view.as_ref(), value)
    }
}

#[derive(Clone, Copy)]
enum Law {
    HostGain,
    HostBypass,
    Parameter(usize),
}

impl Law {
    fn normalize(
        self,
        view: Option<&NativeDeviceView>,
        value: ParameterValue,
    ) -> Option<(f32, bool)> {
        match self {
            Self::HostGain => {
                let ParameterValue::Float(db) = value else {
                    return None;
                };
                Some((HostGain::from_db(db).ok()?.normalized(), false))
            }
            Self::HostBypass => {
                let ParameterValue::Bool(bypassed) = value else {
                    return None;
                };
                Some((if bypassed { 1.0 } else { 0.0 }, true))
            }
            Self::Parameter(index) => {
                let NativeDeviceParameterView {
                    descriptor,
                    semantics,
                    ..
                } = *view?.parameters.get(index)?;
                let normalized = semantics?.normalization.normalize(descriptor, value).ok()?;
                let discrete = matches!(
                    descriptor.kind,
                    ParameterKind::Bool | ParameterKind::Choice { .. }
                );
                Some((normalized, discrete))
            }
        }
    }
}

/// Convert a native or host device `ParameterValue` into canonical normalized
/// `0.0..=1.0` automation space alongside whether the parameter is discrete.
pub fn normalize_device_parameter_value(
    project: &Project,
    device: DeviceId,
    target: DeviceAutomationTarget,
    value: ParameterValue,
) -> Option<(f32, bool)> {
    let mut view = None;
    resolve(project, device, target, &mut view)?.normalize(view.as_ref(), value)
}

fn resolve(
    project: &Project,
    device: DeviceId,
    target: DeviceAutomationTarget,
    view: &mut Option<NativeDeviceView>,
) -> Option<Law> {
    if !hex_engine::project_device_automation_target_supported(project, device, target) {
        return None;
    }
    match target {
        DeviceAutomationTarget::Vst3 { .. } => None,
        DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
            Some(Law::HostGain)
        }
        DeviceAutomationTarget::HostBypass => Some(Law::HostBypass),
        DeviceAutomationTarget::Parameter(parameter) => {
            if view.is_none() {
                let location = project.device_location(device)?;
                let class = match location.class {
                    DeviceUnitClass::MidiProcessor => NativeDeviceClass::MidiProcessor,
                    DeviceUnitClass::Instrument => NativeDeviceClass::Instrument,
                    DeviceUnitClass::Effect => NativeDeviceClass::Effect,
                };
                *view = Some(
                    hex_engine::native_device_view_for_class(class, location.device.state())
                        .ok()?,
                );
            }
            view.as_ref()?
                .parameters
                .iter()
                .position(|entry| entry.descriptor.id == parameter)
                .map(Law::Parameter)
        }
    }
}

/// The normalized value a native or host control is set to, and whether it is
/// discrete.
pub(crate) fn set_value(
    project: &Project,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> Result<(f32, bool), &'static str> {
    let mut view = None;
    let law = resolve(project, device, target, &mut view).ok_or("missing recording target")?;
    Ok(match law {
        Law::HostBypass => {
            let device = project.device(device).ok_or("missing recording device")?;
            (if device.bypassed() { 1.0 } else { 0.0 }, true)
        }
        Law::HostGain => {
            let state = project
                .device(device)
                .ok_or("missing recording device")?
                .state();
            let gain = if target == DeviceAutomationTarget::HostInputGain {
                state.input_gain_millidb()
            } else {
                state.output_gain_millidb()
            };
            let gain = HostGain::from_millidb(gain).map_err(|_| "invalid recorded host gain")?;
            (gain.normalized(), false)
        }
        Law::Parameter(index) => {
            let parameter = view
                .as_ref()
                .and_then(|view| view.parameters.get(index))
                .ok_or("missing recording parameter")?;
            law.normalize(view.as_ref(), parameter.value)
                .ok_or("invalid recording parameter value")?
        }
    })
}

/// Return the normalized value to restore outside a recorded interval.
/// Switches and choices require exact held values, never interpolated ramps.
pub(crate) fn continuous_base(
    project: &Project,
    device: DeviceId,
    target: DeviceAutomationTarget,
) -> Result<Option<hex_project::AutomationValue>, &'static str> {
    let (value, discrete) = set_value(project, device, target)?;
    if discrete {
        return Ok(None);
    }
    hex_project::AutomationValue::new(value)
        .map(Some)
        .map_err(|error| error.0)
}
