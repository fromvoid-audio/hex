//! The device catalogue behind lanes that add offsets to a group's controls.
use crate::{NativeDeviceClass, native_device_view_for_class};
use hex_lattice_contract::{AutomationScale, DeviceAutomationTarget, HostGain, ParameterKind};
use hex_project::{Device, ParameterReading};

/// A control's own setting and travel, for [`hex_project::Project::with_parameter_reader`].
///
/// Switches and menu choices cannot take an offset. Neither can plug-in
/// parameters: their setting is only known to the running plug-in.
pub fn read_offset_parameter(
    device: &Device,
    target: DeviceAutomationTarget,
) -> Option<ParameterReading> {
    let gain = |millidb| {
        Some(ParameterReading {
            value: HostGain::from_millidb(millidb).ok()?.normalized(),
            scale: AutomationScale::HOST_GAIN,
        })
    };
    let state = device.state();
    let id = match target {
        DeviceAutomationTarget::HostInputGain => return gain(state.input_gain_millidb()),
        DeviceAutomationTarget::HostOutputGain => return gain(state.output_gain_millidb()),
        DeviceAutomationTarget::HostBypass | DeviceAutomationTarget::Vst3 { .. } => return None,
        DeviceAutomationTarget::Parameter(id) => id,
    };
    let view = [
        NativeDeviceClass::Instrument,
        NativeDeviceClass::Effect,
        NativeDeviceClass::MidiProcessor,
    ]
    .into_iter()
    .find_map(|class| native_device_view_for_class(class, state).ok())?;
    let parameter = view
        .parameters
        .iter()
        .find(|entry| entry.descriptor.id == id)?;
    if !matches!(parameter.descriptor.kind, ParameterKind::Float { .. }) {
        return None;
    }
    let normalization = parameter.semantics?.normalization;
    Some(ParameterReading {
        value: normalization
            .normalize(parameter.descriptor, parameter.value)
            .ok()?,
        scale: AutomationScale::for_parameter(parameter.descriptor, normalization),
    })
}
