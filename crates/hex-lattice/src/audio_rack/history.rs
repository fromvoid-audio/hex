use super::*;
use crate::NativeDeviceRegistry;
use std::num::NonZeroU64;

/// Atomic one-step edit commands over an `AudioRackSpec` (including depth-2
/// group, ungroup, and stable-ID nested rack edits).
#[derive(Clone, Debug, PartialEq)]
pub enum AudioRackEdit {
    ReorderDevice {
        branch: usize,
        from: usize,
        to: usize,
    },
    RemoveDevice {
        branch: usize,
        index: usize,
    },
    SetDeviceBypassed {
        branch: usize,
        index: usize,
        bypassed: bool,
    },
    /// Change both container gains in one reversible edit.
    SetContainerMix {
        wet: f32,
    },
    SetBranchGain {
        branch: usize,
        gain: f32,
    },
    SetBranchMuted {
        branch: usize,
        muted: bool,
    },
    ClearBranch {
        branch: usize,
    },
    SetRackBypassed {
        bypassed: bool,
    },
    ReplaceBranchDevices {
        branch: usize,
        devices: Vec<AudioRackDeviceSpec>,
    },
    /// Group contiguous leaf devices `start..end` in `branch` into a nested
    /// depth-2 Audio Rack in one atomic step, preserving stable child IDs.
    GroupDevices {
        branch: usize,
        start: usize,
        end: usize,
        rack_id: NonZeroU64,
        host_device_id: NonZeroU64,
        branch_ids: [NonZeroU64; AUDIO_RACK_BRANCH_COUNT],
    },
    /// Replace a nested Audio Rack at `(branch, index)` with the serial
    /// devices from `keep_branch` (`0` or `1`) in one atomic step.
    UngroupNestedRack {
        branch: usize,
        index: usize,
        keep_branch: usize,
    },
    /// Apply an atomic edit to a nested Audio Rack identified by its stable
    /// `nested_rack_id`, refusing stale or missing IDs explicitly.
    EditNestedRackById {
        nested_rack_id: NonZeroU64,
        edit: Box<AudioRackEdit>,
    },
    /// Add a bounded macro control to the Audio Rack.
    AddMacro {
        macro_id: NonZeroU64,
        value: f32,
    },
    /// Remove an existing macro and its mappings atomically.
    RemoveMacro {
        macro_id: NonZeroU64,
    },
    /// Update a macro's canonical normalized value (`0.0..=1.0`).
    SetMacroValue {
        macro_id: NonZeroU64,
        value: f32,
    },
    /// Bypass or unbypass a macro without discarding its mappings.
    SetMacroBypassed {
        macro_id: NonZeroU64,
        bypassed: bool,
    },
    /// Bind a macro to a stable nested parameter target with explicit range/polarity/precedence.
    AddMacroMapping {
        macro_id: NonZeroU64,
        mapping: AudioRackMacroMapping,
    },
    /// Remove an existing macro mapping by exact target identity.
    RemoveMacroMapping {
        macro_id: NonZeroU64,
        target: AudioRackMacroTarget,
    },
    /// Update range, polarity, precedence, or bypass of an existing macro mapping.
    UpdateMacroMapping {
        macro_id: NonZeroU64,
        mapping: AudioRackMacroMapping,
    },
    /// Snapshot all current canonical macro values into a new bounded named variation.
    SaveMacroVariation {
        variation_id: NonZeroU64,
        name: String,
    },
    /// Recall a saved named macro variation atomically in one history step.
    RecallMacroVariation {
        variation_id: NonZeroU64,
    },
    /// Remove a saved named macro variation by stable identity.
    DeleteMacroVariation {
        variation_id: NonZeroU64,
    },
}

/// Control-side atomic one-step Undo/Redo history over `AudioRackSpec`.
///
/// Failed or invalid edits never mutate the current spec or push onto the undo
/// stack. Each valid edit records one reversible step.
#[derive(Clone, Debug)]
pub struct AudioRackHistory {
    current: AudioRackSpec,
    limits: AudioRackLimits,
    undo_stack: Vec<AudioRackSpec>,
    redo_stack: Vec<AudioRackSpec>,
}

impl AudioRackHistory {
    pub fn new(initial: AudioRackSpec, limits: AudioRackLimits) -> Result<Self, AudioRackError> {
        initial.validate(&limits)?;
        Ok(Self {
            current: initial,
            limits,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        })
    }

    pub fn current(&self) -> &AudioRackSpec {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Validate and apply `edit` atomically; on any error, `current` and both
    /// history stacks remain unchanged.
    pub fn apply(&mut self, edit: AudioRackEdit) -> Result<&AudioRackSpec, AudioRackError> {
        let mut candidate = self.current.clone();
        Self::apply_edit_to_spec(&mut candidate, edit)?;
        candidate.validate(&self.limits)?;
        let previous = std::mem::replace(&mut self.current, candidate);
        self.undo_stack.push(previous);
        self.redo_stack.clear();
        Ok(&self.current)
    }

    /// Recall a named macro variation atomically only after verifying every
    /// mapped target resolves semantically against `registry` (refusing
    /// missing, read-only, or structural targets without mutating state or history).
    pub fn recall_variation_on_control(
        &mut self,
        variation_id: NonZeroU64,
        registry: &NativeDeviceRegistry<'_>,
    ) -> Result<Vec<ResolvedMacroAssignment>, AudioRackError> {
        let mut candidate = self.current.clone();
        Self::apply_edit_to_spec(
            &mut candidate,
            AudioRackEdit::RecallMacroVariation { variation_id },
        )?;
        candidate.validate(&self.limits)?;
        let (_, ledger) = macros::resolve_rack_macros_on_control(&candidate, registry, &[])?;
        let previous = std::mem::replace(&mut self.current, candidate);
        self.undo_stack.push(previous);
        self.redo_stack.clear();
        Ok(ledger)
    }

    fn apply_edit_to_spec(
        candidate: &mut AudioRackSpec,
        edit: AudioRackEdit,
    ) -> Result<(), AudioRackError> {
        match edit {
            AudioRackEdit::ReorderDevice { branch, from, to } => {
                let devices = &mut candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?
                    .devices;
                if from >= devices.len() || to >= devices.len() {
                    return Err(AudioRackError::InvalidEditIndex);
                }
                let item = devices.remove(from);
                devices.insert(to, item);
            }
            AudioRackEdit::RemoveDevice { branch, index } => {
                let devices = &mut candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?
                    .devices;
                if index >= devices.len() {
                    return Err(AudioRackError::InvalidEditIndex);
                }
                devices.remove(index);
            }
            AudioRackEdit::SetDeviceBypassed {
                branch,
                index,
                bypassed,
            } => {
                let device = candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?
                    .devices
                    .get_mut(index)
                    .ok_or(AudioRackError::InvalidEditIndex)?;
                device.bypassed = bypassed;
            }
            AudioRackEdit::SetContainerMix { wet } => {
                if !candidate.branches[0].devices.is_empty()
                    || candidate.branches.iter().any(|b| b.muted)
                {
                    return Err(AudioRackError::InvalidNestedState);
                }
                if !(0.0..=1.0).contains(&wet) {
                    return Err(AudioRackError::InvalidGain);
                }
                candidate.branches[0].gain = 1.0 - wet;
                candidate.branches[1].gain = wet;
            }
            AudioRackEdit::SetBranchGain { branch, gain } => {
                let slot = candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?;
                slot.gain = gain;
            }
            AudioRackEdit::SetBranchMuted { branch, muted } => {
                let slot = candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?;
                slot.muted = muted;
            }
            AudioRackEdit::ClearBranch { branch } => {
                let slot = candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?;
                slot.devices.clear();
            }
            AudioRackEdit::SetRackBypassed { bypassed } => {
                candidate.bypassed = bypassed;
            }
            AudioRackEdit::ReplaceBranchDevices { branch, devices } => {
                let slot = candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?;
                slot.devices = devices;
            }
            AudioRackEdit::GroupDevices {
                branch,
                start,
                end,
                rack_id,
                host_device_id,
                branch_ids,
            } => {
                let sample_rate = candidate.sample_rate;
                let devices = &mut candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?
                    .devices;
                if start >= end || end > devices.len() {
                    return Err(AudioRackError::InvalidEditIndex);
                }
                if devices[start..end]
                    .iter()
                    .any(|d| d.state.type_id() == AUDIO_RACK_TYPE_ID)
                {
                    return Err(AudioRackError::RecursionProhibited);
                }
                let grouped: Vec<AudioRackDeviceSpec> = devices.drain(start..end).collect();
                let nested = AudioRackSpec {
                    rack_id,
                    sample_rate,
                    bypassed: false,
                    branches: [
                        AudioRackBranchSpec {
                            branch_id: branch_ids[0],
                            gain: 1.0,
                            muted: false,
                            devices: grouped,
                        },
                        AudioRackBranchSpec {
                            branch_id: branch_ids[1],
                            gain: 1.0,
                            muted: true,
                            devices: Vec::new(),
                        },
                    ],
                    macros: Vec::new(),
                    variations: Vec::new(),
                };
                let nested_state = nested.encode_state()?;
                devices.insert(
                    start,
                    AudioRackDeviceSpec {
                        device_id: host_device_id,
                        state: nested_state,
                        bypassed: false,
                    },
                );
            }
            AudioRackEdit::UngroupNestedRack {
                branch,
                index,
                keep_branch,
            } => {
                if keep_branch >= AUDIO_RACK_BRANCH_COUNT {
                    return Err(AudioRackError::InvalidEditIndex);
                }
                let devices = &mut candidate
                    .branches
                    .get_mut(branch)
                    .ok_or(AudioRackError::InvalidEditIndex)?
                    .devices;
                let slot = devices.get(index).ok_or(AudioRackError::InvalidEditIndex)?;
                if slot.state.type_id() != AUDIO_RACK_TYPE_ID {
                    return Err(AudioRackError::InvalidEditIndex);
                }
                let nested = AudioRackSpec::decode_state(&slot.state)?;
                let mut kept = nested.branches[keep_branch].devices.clone();
                devices.remove(index);
                for (offset, item) in kept.drain(..).enumerate() {
                    devices.insert(index + offset, item);
                }
            }
            AudioRackEdit::EditNestedRackById {
                nested_rack_id,
                edit,
            } => {
                let mut pending = Some(*edit);
                for branch in &mut candidate.branches {
                    for device in &mut branch.devices {
                        if device.state.type_id() == AUDIO_RACK_TYPE_ID {
                            let mut nested = AudioRackSpec::decode_state(&device.state)?;
                            if nested.rack_id == nested_rack_id {
                                let inner_edit =
                                    pending.take().ok_or(AudioRackError::UnknownTargetId)?;
                                Self::apply_edit_to_spec(&mut nested, inner_edit)?;
                                device.state = nested
                                    .encode_state_version(AUDIO_RACK_STATE_VERSION)?
                                    .with_host_metadata_from(&device.state)?;
                                break;
                            }
                        }
                    }
                    if pending.is_none() {
                        break;
                    }
                }
                if pending.is_some() {
                    return Err(AudioRackError::UnknownTargetId);
                }
            }
            AudioRackEdit::AddMacro { macro_id, value } => {
                candidate.macros.push(AudioRackMacroSpec {
                    macro_id,
                    value,
                    bypassed: false,
                    mappings: Vec::new(),
                });
            }
            AudioRackEdit::RemoveMacro { macro_id } => {
                let pos = candidate
                    .macros
                    .iter()
                    .position(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                candidate.macros.remove(pos);
            }
            AudioRackEdit::SetMacroValue { macro_id, value } => {
                let m = candidate
                    .macros
                    .iter_mut()
                    .find(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                m.value = value;
            }
            AudioRackEdit::SetMacroBypassed { macro_id, bypassed } => {
                let m = candidate
                    .macros
                    .iter_mut()
                    .find(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                m.bypassed = bypassed;
            }
            AudioRackEdit::AddMacroMapping { macro_id, mapping } => {
                let m = candidate
                    .macros
                    .iter_mut()
                    .find(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                m.mappings.push(mapping);
            }
            AudioRackEdit::RemoveMacroMapping { macro_id, target } => {
                let m = candidate
                    .macros
                    .iter_mut()
                    .find(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                let pos = m
                    .mappings
                    .iter()
                    .position(|entry| entry.target == target)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                m.mappings.remove(pos);
            }
            AudioRackEdit::UpdateMacroMapping { macro_id, mapping } => {
                let m = candidate
                    .macros
                    .iter_mut()
                    .find(|m| m.macro_id == macro_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                let existing = m
                    .mappings
                    .iter_mut()
                    .find(|entry| entry.target == mapping.target)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                *existing = mapping;
            }
            AudioRackEdit::SaveMacroVariation { variation_id, name } => {
                let entries: Vec<AudioRackMacroVariationEntry> = candidate
                    .macros
                    .iter()
                    .map(|m| AudioRackMacroVariationEntry {
                        macro_id: m.macro_id,
                        value: m.value,
                    })
                    .collect();
                candidate.variations.push(AudioRackMacroVariation {
                    variation_id,
                    rack_id: candidate.rack_id,
                    name,
                    entries,
                });
            }
            AudioRackEdit::RecallMacroVariation { variation_id } => {
                let variation = candidate
                    .variations
                    .iter()
                    .find(|v| v.variation_id == variation_id)
                    .ok_or(AudioRackError::UnknownTargetId)?
                    .clone();
                if variation.rack_id != candidate.rack_id {
                    return Err(AudioRackError::InvalidVariationEntry);
                }
                for entry in &variation.entries {
                    let m = candidate
                        .macros
                        .iter_mut()
                        .find(|m| m.macro_id == entry.macro_id)
                        .ok_or(AudioRackError::InvalidVariationEntry)?;
                    m.value = entry.value;
                }
            }
            AudioRackEdit::DeleteMacroVariation { variation_id } => {
                let pos = candidate
                    .variations
                    .iter()
                    .position(|v| v.variation_id == variation_id)
                    .ok_or(AudioRackError::UnknownTargetId)?;
                candidate.variations.remove(pos);
            }
        }
        Ok(())
    }

    pub fn undo(&mut self) -> Option<&AudioRackSpec> {
        let previous = self.undo_stack.pop()?;
        let current = std::mem::replace(&mut self.current, previous);
        self.redo_stack.push(current);
        Some(&self.current)
    }

    pub fn redo(&mut self) -> Option<&AudioRackSpec> {
        let next = self.redo_stack.pop()?;
        let current = std::mem::replace(&mut self.current, next);
        self.undo_stack.push(current);
        Some(&self.current)
    }
}
