//! Control-side provider validation for both authored comparison slots.
//! No DSP instance, media admission, runtime owner or callback work is created.
use hex_engine::{Invalid, NativeDeviceClass};
use hex_lattice_contract::NativeDeviceState;
use hex_project::{DeviceComparison, Project};

pub(crate) fn validate_states(
    class: NativeDeviceClass,
    state: &NativeDeviceState,
    comparison: Option<&DeviceComparison>,
) -> Result<(), Invalid> {
    for authored in std::iter::once(state).chain(comparison.map(DeviceComparison::inactive)) {
        hex_engine::validate_native_device_state_for_class(class, authored)?;
        if authored.type_id() != state.type_id() {
            return Err(Invalid(
                "device comparison provider does not match active state",
            ));
        }
    }
    Ok(())
}

/// Existing Engine compilation validates active states. A comparison adds one
/// inactive provider input which must also refuse malformed payloads before the
/// candidate can enter canonical state/history or a newly opened Session.
pub(crate) fn validate_project(project: &Project) -> Result<(), Invalid> {
    for track in project.tracks() {
        if let Some(device) = track
            .instrument()
            .filter(|device| device.comparison().is_some())
        {
            validate_states(
                NativeDeviceClass::Instrument,
                device.state(),
                device.comparison(),
            )?;
        }
        for device in track
            .midi_processors()
            .iter()
            .filter(|device| device.comparison().is_some())
        {
            validate_states(
                NativeDeviceClass::MidiProcessor,
                device.state(),
                device.comparison(),
            )?;
        }
        for device in track
            .devices()
            .iter()
            .filter(|device| device.comparison().is_some())
        {
            validate_states(
                NativeDeviceClass::Effect,
                device.state(),
                device.comparison(),
            )?;
        }
    }
    for source in project.native_sources() {
        let instrument = source.instrument();
        if instrument.comparison().is_some() {
            validate_states(
                NativeDeviceClass::Instrument,
                instrument.state(),
                instrument.comparison(),
            )?;
        }
        for device in source
            .devices()
            .filter(|device| device.id() != instrument.id() && device.comparison().is_some())
        {
            validate_states(
                NativeDeviceClass::Effect,
                device.state(),
                device.comparison(),
            )?;
        }
    }
    for device in project
        .return_tracks()
        .iter()
        .flat_map(|track| track.devices())
        .chain(project.main_devices())
        .filter(|device| device.comparison().is_some())
    {
        validate_states(
            NativeDeviceClass::Effect,
            device.state(),
            device.comparison(),
        )?;
    }
    Ok(())
}

/// Fast O(devices) pre-check: `metadata_pair` can only be true when every
/// canonical device keeps the same identity/audible state and exactly one
/// device's comparison bank differs between `source` and `target`.
fn single_comparison_only_device_delta(
    source: &Project,
    target: &Project,
) -> Option<hex_project::DeviceId> {
    let mut left = source.devices();
    let mut right = target.devices();
    let mut changed_device = None;
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) => {
                if a.id() != b.id() || a.bypassed() != b.bypassed() || a.state() != b.state() {
                    return None;
                }
                if a.comparison() != b.comparison() && changed_device.replace(a.id()).is_some() {
                    return None;
                }
            }
            (None, None) => return changed_device,
            _ => return None,
        }
    }
}

#[cfg(test)]
fn has_comparison_only_device_delta(source: &Project, target: &Project) -> bool {
    single_comparison_only_device_delta(source, target).is_some()
}

/// Validate any comparison-bearing device in `target` whose `(id, state,
/// comparison)` changed relative to an already-validated `source`, avoiding
/// redundant re-validation of unchanged devices across large projects while
/// preserving exact refusal on any malformed comparison payload.
pub(crate) fn validate_project_target_delta(
    source: &Project,
    target: &Project,
) -> Result<(), Invalid> {
    if source.tracks().len() != target.tracks().len()
        || source.native_sources().len() != target.native_sources().len()
        || source.return_tracks().len() != target.return_tracks().len()
        || source.main_devices().len() != target.main_devices().len()
    {
        return validate_project(target);
    }
    let validate_if_changed = |class: NativeDeviceClass,
                               old: Option<&hex_project::Device>,
                               new: &hex_project::Device|
     -> Result<(), Invalid> {
        if new.comparison().is_none() {
            return Ok(());
        }
        if old.is_some_and(|a| {
            a.id() == new.id() && a.state() == new.state() && a.comparison() == new.comparison()
        }) {
            return Ok(());
        }
        validate_states(class, new.state(), new.comparison())
    };
    let validate_slice =
        |old: &[hex_project::Device], new: &[hex_project::Device]| -> Result<(), Invalid> {
            if old.len() != new.len() {
                for device in new {
                    validate_if_changed(NativeDeviceClass::Effect, None, device)?;
                }
            } else {
                for (old_dev, new_dev) in old.iter().zip(new) {
                    validate_if_changed(NativeDeviceClass::Effect, Some(old_dev), new_dev)?;
                }
            }
            Ok(())
        };
    for (old_track, new_track) in source.tracks().iter().zip(target.tracks()) {
        if let Some(device) = new_track.instrument() {
            validate_if_changed(
                NativeDeviceClass::Instrument,
                old_track.instrument(),
                device,
            )?;
        }
        for (index, device) in new_track.midi_processors().iter().enumerate() {
            validate_if_changed(
                NativeDeviceClass::MidiProcessor,
                old_track.midi_processors().get(index),
                device,
            )?;
        }
        validate_slice(old_track.devices(), new_track.devices())?;
    }
    for (old_source, new_source) in source.native_sources().iter().zip(target.native_sources()) {
        let old_inst = old_source.instrument();
        let new_inst = new_source.instrument();
        validate_if_changed(NativeDeviceClass::Instrument, Some(old_inst), new_inst)?;
        let mut old_effects = old_source.devices().filter(|d| d.id() != old_inst.id());
        for new_dev in new_source.devices().filter(|d| d.id() != new_inst.id()) {
            validate_if_changed(NativeDeviceClass::Effect, old_effects.next(), new_dev)?;
        }
    }
    for (old_bus, new_bus) in source.return_tracks().iter().zip(target.return_tracks()) {
        validate_slice(old_bus.devices(), new_bus.devices())?;
    }
    validate_slice(source.main_devices(), target.main_devices())?;
    Ok(())
}

fn validate_project_pair(source: &Project, target: &Project) -> Result<(), Invalid> {
    validate_project(source)?;
    validate_project_target_delta(source, target)
}

/// True only for a single comparison operation (or its exact history inverse).
/// Strip no audible field: active provider bytes, assets, host metadata, bypass,
/// routing, MIDI, tuning, IDs and every other Project field must stay identical.
pub(crate) fn metadata_pair(
    source: &Project,
    target: &Project,
) -> Result<bool, crate::SessionError> {
    validate_project_pair(source, target)?;
    let Some(device_id) = single_comparison_only_device_delta(source, target) else {
        return Ok(false);
    };
    // Prove a real typed Switch/Copy edge (and exact equality of every other
    // Project field) directly on the single changed device without cloning two
    // full `Project::snapshot()` copies.
    for (from, to) in [(source, target), (target, source)] {
        let Some(from_device) = from.device(device_id) else {
            continue;
        };
        let Some(to_device) = to.device(device_id) else {
            continue;
        };
        let expected = from_device.active_variant();
        let action = if expected != to_device.active_variant() {
            hex_project::DeviceComparisonAction::Switch
        } else {
            hex_project::DeviceComparisonAction::CopyFrom(expected)
        };
        let (candidate, _) = from.preview_command(hex_project::Command::from(
            hex_project::DeviceCommand::CompareDevice {
                device: device_id,
                expected,
                action,
            },
        ))?;
        if &candidate == to {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    use hex_project::{Command, DeviceComparisonAction as Action, DeviceVariant as Slot, Editor};
    #[test]
    fn main_comparison_typed_metadata_edges_include_main_without_stripping_audio() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state_for_class(
                        NativeDeviceClass::Effect,
                        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap();
        let source = editor.project().clone();
        let device = source.main_devices()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device,
                expected: Slot::A,
                action: Action::Switch,
            }))
            .unwrap();
        let switched = editor.project().clone();
        assert!(
            metadata_pair(&source, &switched).unwrap(),
            "same-audio typed Main switch is metadata"
        );
        assert!(
            metadata_pair(&switched, &source).unwrap(),
            "exact undo edge"
        );
        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device,
                expected: Slot::B,
                action: Action::CopyToInactive,
            }))
            .unwrap();
        // When banks already match, Copy is an honest no-op rather than a metadata edit.
        assert_eq!(editor.project(), &switched);
        let mut copy = Editor::new(source.clone(), 16).unwrap();
        copy.execute(Command::from(hex_project::DeviceCommand::CompareDevice {
            device,
            expected: Slot::A,
            action: Action::CopyToInactive,
        }))
        .unwrap();
        assert_eq!(
            copy.project(),
            &source,
            "absent B already represents an identical bank"
        );
        assert!(
            !metadata_pair(&source, copy.project()).unwrap(),
            "no-op is not a metadata edit"
        );
        copy.execute(Command::from(hex_project::DeviceCommand::CompareDevice {
            device,
            expected: Slot::A,
            action: Action::CopyFrom(Slot::A),
        }))
        .unwrap();
        assert!(
            metadata_pair(&source, copy.project()).unwrap(),
            "capturing the first reference keeps live audio"
        );
        assert!(
            metadata_pair(copy.project(), &source).unwrap(),
            "undo keeps live audio"
        );
        let active = switched.device(device).unwrap().state().clone();
        let inactive = hex_engine::patch_native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            &active,
            hex_lattice_contract::ParameterId::from_static(1),
            hex_lattice_contract::ParameterValue::Float(0.25),
        )
        .unwrap()
        .with_host_metadata_from(&active)
        .unwrap();
        assert_ne!(active, inactive);
        copy = Editor::new(switched.clone(), 16).unwrap();
        copy.execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceComparison {
                device,
                state: active,
                comparison: Some(DeviceComparison::new(Slot::B, inactive)),
            },
        ))
        .unwrap();
        let before_copy = copy.project().clone();
        copy.execute(Command::from(hex_project::DeviceCommand::CompareDevice {
            device,
            expected: Slot::B,
            action: Action::CopyToInactive,
        }))
        .unwrap();
        assert_eq!(
            copy.project(),
            &switched,
            "directional copy retains active bank and audible state"
        );
        assert!(metadata_pair(&before_copy, copy.project()).unwrap());
        assert!(
            metadata_pair(copy.project(), &before_copy).unwrap(),
            "exact copy Undo edge"
        );
        copy.execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
            device,
            bypassed: true,
        }))
        .unwrap();
        assert!(
            !metadata_pair(&switched, copy.project()).unwrap(),
            "bypass must not be stripped"
        );
    }

    #[test]
    fn comparison_metadata_classification_refuses_audio_changes_arbitrary_bank_edits_and_malformed_payloads()
     {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "one".into(),
            }))
            .unwrap();
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state_for_class(
                    NativeDeviceClass::Effect,
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            }))
            .unwrap();
        let source = editor.project().clone();
        let device = source.tracks()[0].devices()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device,
                expected: Slot::A,
                action: Action::Switch,
            }))
            .unwrap();
        let compared = editor.project().clone();
        assert!(metadata_pair(&source, &compared).unwrap());
        assert!(
            metadata_pair(&compared, &source).unwrap(),
            "exact history inverse"
        );
        editor
            .execute(Command::from(hex_project::DeviceCommand::SetDeviceBypass {
                device,
                bypassed: true,
            }))
            .unwrap();
        assert!(!metadata_pair(&compared, editor.project()).unwrap());
        let mut trim = Editor::new(compared.clone(), 16).unwrap();
        let state = compared
            .device(device)
            .unwrap()
            .state()
            .clone()
            .with_input_gain_db(-3.0)
            .unwrap();
        trim.execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState { device, state },
        ))
        .unwrap();
        assert!(
            !metadata_pair(&compared, trim.project()).unwrap(),
            "global host trim is audible"
        );
        let mut arbitrary = Editor::new(source.clone(), 16).unwrap();
        let active = source.device(device).unwrap().state().clone();
        let inactive = active.clone().with_output_gain_db(-3.0).unwrap();
        // A real provider payload variation, while host trims stay global.
        let inactive = hex_engine::patch_native_device_parameter_for_class(
            NativeDeviceClass::Effect,
            &inactive,
            hex_lattice_contract::ParameterId::from_static(1),
            hex_lattice_contract::ParameterValue::Float(0.25),
        )
        .unwrap()
        .with_host_metadata_from(&active)
        .unwrap();
        arbitrary
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceComparison {
                    device,
                    state: active.clone(),
                    comparison: Some(DeviceComparison::new(Slot::A, inactive)),
                },
            ))
            .unwrap();
        assert!(
            !metadata_pair(&source, arbitrary.project()).unwrap(),
            "an arbitrary inactive-state edit is not a typed comparison edge"
        );
        let malformed =
            NativeDeviceState::new(active.type_id(), active.state_version(), vec![255]).unwrap();
        let mut broken = Editor::new(source.clone(), 16).unwrap();
        broken
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceComparison {
                    device,
                    state: active,
                    comparison: Some(DeviceComparison::new(Slot::A, malformed)),
                },
            ))
            .unwrap();
        assert!(metadata_pair(&source, broken.project()).is_err());
    }

    #[test]
    fn comparison_delta_precheck_short_circuits_ordinary_edits_even_with_active_ab_device() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: "one".into(),
            }))
            .unwrap();
        let track = editor.project().tracks()[0].id();
        editor
            .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: hex_engine::default_native_device_state_for_class(
                    NativeDeviceClass::Effect,
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .unwrap(),
            }))
            .unwrap();
        let initial = editor.project().clone();
        let device = initial.tracks()[0].devices()[0].id();

        // Ordinary mixer edit with no A/B banks on any device short-circuits pre-check.
        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.5,
            }))
            .unwrap();
        assert!(!has_comparison_only_device_delta(
            &initial,
            editor.project()
        ));
        assert!(!metadata_pair(&initial, editor.project()).unwrap());

        // Create an A/B bank on the device, then perform an unrelated volume edit.
        let before_switch = editor.project().clone();
        editor
            .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
                device,
                expected: Slot::A,
                action: Action::Switch,
            }))
            .unwrap();
        let with_ab = editor.project().clone();
        assert!(has_comparison_only_device_delta(&before_switch, &with_ab));
        assert!(metadata_pair(&before_switch, &with_ab).unwrap());

        editor
            .execute(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.75,
            }))
            .unwrap();
        assert!(!has_comparison_only_device_delta(
            &with_ab,
            editor.project()
        ));
        assert!(!metadata_pair(&with_ab, editor.project()).unwrap());
    }
}
