//! Held Sampler values use the same original-frame and scalar laws as release.
//! Only the worker resolves the captured device against the canonical project.
use super::*;
use hex_engine::SamplerParameter;
use hex_project::{DeviceCommand, DeviceId};
use std::num::NonZeroU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SamplerAudition {
    pub context: hex_engine::AudioSourceContext,
    pub device: DeviceId,
    pub edit: SamplerDrag,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerDrag {
    Parameter {
        pad: Option<NonZeroU64>,
        parameter: SamplerParameter,
        // Exact equality for the latest-value mailbox. Validation stays with the device.
        value_bits: u64,
    },
    LoopRegion {
        start: u64,
        end: u64,
    },
    Slice {
        index: usize,
        frame: usize,
    },
}

impl SamplerDrag {
    pub fn parameter(pad: Option<NonZeroU64>, parameter: SamplerParameter, value: f64) -> Self {
        Self::Parameter {
            pad,
            parameter,
            value_bits: value.to_bits(),
        }
    }
}

impl SamplerAudition {
    pub(super) fn same_gesture(self, other: Self) -> bool {
        use SamplerDrag::*;
        self.context == other.context
            && self.device == other.device
            && match (self.edit, other.edit) {
                (
                    Parameter {
                        pad: a,
                        parameter: p,
                        ..
                    },
                    Parameter {
                        pad: b,
                        parameter: q,
                        ..
                    },
                ) => a == b && p == q,
                (LoopRegion { .. }, LoopRegion { .. }) => true,
                (Slice { index: a, .. }, Slice { index: b, .. }) => a == b,
                _ => false,
            }
    }

    pub(in crate::service) fn command(self, project: &Project) -> Result<Command, SessionError> {
        let original = project
            .device(self.device)
            .filter(|device| !device.bypassed())
            .ok_or(SessionError::Invalid("sampler target is unavailable"))?
            .state();
        let state = match self.edit {
            SamplerDrag::Parameter {
                pad,
                parameter,
                value_bits,
            } => {
                let value = f64::from_bits(value_bits);
                if let Some(pad) = pad {
                    use hex_devices::drum_rack_drop::{PadEdit, edit_pad};
                    edit_pad(original, pad, PadEdit::Sampler(parameter, value))
                        .map_err(|e| SessionError::Invalid(e.message()))?
                } else {
                    hex_engine::patch_sampler_parameter_on_control(parameter, original, value)?
                }
            }
            SamplerDrag::LoopRegion { start, end } => {
                sampler_parameter::patch_sampler_loop_region_state(original, start, end)?
            }
            SamplerDrag::Slice { index, frame } => hex_engine::patch_sampler_slices_on_control(
                hex_engine::SamplerSliceEdit::Move { index, frame },
                original,
            )?,
        };
        Ok(Command::from(DeviceCommand::ReplaceDeviceState {
            device: self.device,
            state,
        }))
    }

    // Mouse-up may supply a newer value than the last prepared preview.
    pub(super) fn matches_release(self, request: &Request) -> bool {
        let current = |device, generation, revision| {
            self.device == device
                && self.context.project_generation == generation
                && self.context.editor_revision == revision
        };
        match (self.edit, request) {
            (
                SamplerDrag::Parameter {
                    pad: None,
                    parameter,
                    ..
                },
                Request::SamplerEdit(SamplerEdit::Parameter(e)),
            ) => parameter == e.parameter && current(e.device, e.project_generation, e.revision),
            (SamplerDrag::LoopRegion { .. }, Request::SamplerEdit(SamplerEdit::LoopRegion(e))) => {
                current(e.device, e.project_generation, e.revision)
            }
            (SamplerDrag::Slice { index, .. }, Request::SamplerEdit(SamplerEdit::Slice(e))) => {
                current(e.device, e.project_generation, e.revision)
                    && matches!(
                        e.edit,
                        SamplerSliceAction::Markers(hex_engine::SamplerSliceEdit::Move { index: i, .. }) if i == index
                    )
            }
            (SamplerDrag::Parameter { pad: Some(_), .. }, Request::Edit(command)) => {
                // The rack commits a whole-device replacement. Serialize behind
                // any pending publication for that same rack.
                matches!(
                    command.as_device(),
                    Some(DeviceCommand::ReplaceDeviceStateWithIdentityReservation { device, .. }) if *device == self.device
                )
            }
            _ => false,
        }
    }
}
