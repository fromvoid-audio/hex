//! Complete canonical install. File reading and runtime preparation stay with
//! the caller; all authored changes take place inside the one editor candidate.

use super::{ReservedUnitOriginal, UnitAssetResolution, apply_root, replacement, state_mut};
use crate::{AssetId, Command, Created, DeviceComparison, Invalid, PortableDeviceUnit, Project};
use crate::{DeviceCommand, TrackId};
use hex_lattice_contract::NativeDeviceState;

mod remap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplacementPolicy {
    /// Same-provider preset load: the existing target device must already match
    /// the unit root's `type_id`.
    SameProvider,
    /// Catalog default replacement: the existing target device may have a
    /// different `type_id` as long as its class matches and the replacement
    /// command's new state matches the unit root (validated at construction).
    AllowTypeChange,
}

#[derive(Clone, Debug)]
pub(super) struct CompleteUnit {
    template: PortableDeviceUnit,
    resolutions: Box<[UnitAssetResolution]>,
    resolved_assets: Box<[AssetId]>,
    reserved_originals: Box<[ReservedUnitOriginal]>,
    policy: ReplacementPolicy,
}

fn append(track: TrackId, class: crate::DeviceUnitClass, state: NativeDeviceState) -> Command {
    match class {
        crate::DeviceUnitClass::MidiProcessor => {
            DeviceCommand::InsertMidiProcessor { track, state }
        }
        crate::DeviceUnitClass::Instrument => DeviceCommand::InsertInstrument { track, state },
        crate::DeviceUnitClass::Effect => DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        },
    }
    .into()
}

impl PortableDeviceUnit {
    /// Start an atomic chain initialization on an ordinary track. Pass this
    /// command through DeviceInitialization together with this same unit.
    pub fn append_command(&self, track: TrackId) -> Command {
        append(track, self.class(), self.nodes()[0].state.clone())
    }
}

impl CompleteUnit {
    pub(super) fn new(
        template: PortableDeviceUnit,
        assets: Vec<AssetId>,
        target: &NativeDeviceState,
        policy: ReplacementPolicy,
    ) -> Result<Self, Invalid> {
        if template.assets().len() != assets.len() {
            return Err(Invalid("portable device asset resolution is incomplete"));
        }
        if template.nodes()[0].state.type_id() != target.type_id() {
            return Err(Invalid("portable unit does not match the target provider"));
        }
        let resolutions = assets
            .iter()
            .copied()
            .map(UnitAssetResolution::Existing)
            .collect();
        Ok(Self {
            template,
            resolutions,
            resolved_assets: assets.into_boxed_slice(),
            reserved_originals: Box::new([]),
            policy,
        })
    }

    pub(super) fn new_with_originals(
        project: &Project,
        template: PortableDeviceUnit,
        resolutions: Vec<UnitAssetResolution>,
        target: &NativeDeviceState,
        policy: ReplacementPolicy,
    ) -> Result<Self, Invalid> {
        if template.assets().len() != resolutions.len() {
            return Err(Invalid("portable device asset resolution is incomplete"));
        }
        if template.nodes()[0].state.type_id() != target.type_id() {
            return Err(Invalid("portable unit does not match the target provider"));
        }
        let (resolved_assets, reserved_originals) =
            remap::plan_resolutions(project, &template, &resolutions)?;
        Ok(Self {
            template,
            resolutions: resolutions.into_boxed_slice(),
            resolved_assets: resolved_assets.into_boxed_slice(),
            reserved_originals: reserved_originals.into_boxed_slice(),
            policy,
        })
    }

    pub(super) fn comparison(&self) -> Option<&DeviceComparison> {
        self.template.nodes()[0].comparison.as_ref()
    }

    pub(super) fn resolved_assets(&self) -> &[AssetId] {
        &self.resolved_assets
    }

    pub(super) fn reserved_originals(&self) -> &[ReservedUnitOriginal] {
        &self.reserved_originals
    }

    pub(super) fn apply(
        self,
        project: &mut Project,
        mut command: Command,
    ) -> Result<Created, Invalid> {
        let (planned_assets, planned_reserved) =
            remap::plan_resolutions(project, &self.template, &self.resolutions)?;
        if planned_assets.as_slice() != self.resolved_assets.as_ref()
            || planned_reserved.as_slice() != self.reserved_originals.as_ref()
        {
            return Err(Invalid("reserved original asset identity is stale"));
        }

        let track = if self.template.roots().len() > 1 {
            match command.as_device() {
                Some(
                    DeviceCommand::InsertMidiProcessor { track, .. }
                    | DeviceCommand::InsertInstrument { track, .. }
                    | DeviceCommand::InsertDevice {
                        track,
                        before: None,
                        ..
                    },
                ) => Some(*track),
                _ => {
                    return Err(Invalid(
                        "a device chain needs an ordinary track append destination",
                    ));
                }
            }
        } else {
            None
        };
        let nodes = self.template.nodes();
        let root = &nodes[0];
        if let Some(target) = replacement(&command) {
            let location = project
                .device_location(target)
                .ok_or(Invalid("portable unit replacement target no longer exists"))?;
            let type_mismatch = self.policy == ReplacementPolicy::SameProvider
                && location.device.state().type_id() != root.state.type_id();
            if location.class != self.template.class() || type_mismatch {
                return Err(Invalid(
                    "portable unit does not match the replacement target",
                ));
            }
            // Existing remove commands own subtree and target cleanup. Keep the
            // actual root, owner, and any compatible root automation intact.
            let children: Vec<_> = project
                .devices()
                .filter(|item| item.parent() == Some(target))
                .map(crate::Device::id)
                .collect();
            for child in children {
                project.apply(Command::from(crate::DeviceCommand::RemoveDevice(child)))?;
            }
        }

        let destination = remap::materialize_resolutions(
            project,
            &self.template,
            &self.resolutions,
            &self.resolved_assets,
        )?;

        *state_mut(&mut command)? = remap::map_state(&root.state, &destination)?;
        let (created, root_id) = apply_root(project, command)?;
        if project
            .device_location(root_id)
            .is_none_or(|location| location.class != self.template.class())
        {
            return Err(Invalid("portable unit does not match the destination slot"));
        }

        let mut device_ids = Vec::with_capacity(nodes.len());
        let mut siblings = self.template.roots().iter().skip(1);
        for node in nodes {
            let device = if let Some(parent) = node.parent {
                let parent = *device_ids
                    .get(parent)
                    .ok_or(Invalid("portable unit parent is missing"))?;
                let state = remap::map_state(&node.state, &destination)?;
                let Created::Device(child) =
                    project.apply(Command::from(crate::DeviceCommand::InsertNestedDevice {
                        parent,
                        state,
                    }))?
                else {
                    return Err(Invalid("portable unit child was not created"));
                };
                child
            } else if device_ids.is_empty() {
                root_id
            } else {
                let track = track.ok_or(Invalid("missing chain destination"))?;
                let class = *siblings.next().ok_or(Invalid("missing chain class"))?;
                let state = remap::map_state(&node.state, &destination)?;
                let (_, id) = apply_root(project, append(track, class, state))?;
                id
            };
            device_ids.push(device);
            let comparison = remap::map_comparison(node.comparison.as_ref(), &destination)?;
            project.edit_device(device, |entry| {
                entry.bypassed = node.bypassed;
                entry.comparison = comparison;
                Ok(())
            })?;
            let modulation = remap::remap_bank(&node.modulation, project.next_id)?;
            project.apply(Command::from(
                crate::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))?;
        }
        Ok(created)
    }
}

impl Project {
    pub(crate) fn install_sound_modulation(
        &mut self,
        device: crate::DeviceId,
        bank: &crate::DeviceModulation,
    ) -> Result<(), Invalid> {
        let modulation = remap::remap_bank(bank, self.next_id)?;
        self.replace_device_modulation(device, modulation)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
