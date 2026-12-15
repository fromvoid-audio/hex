//! Approved device loading belongs on a control thread before project preparation.
use super::*;
use hex_device_packages::{
    InstalledPackageEffect, InstalledPackageInstrument, InstalledPackageMidiProcessor,
};
use hex_lattice_contract::{
    DeviceTypeId, NativeDeviceMetadata, package_abi::PackageIdentityEnvelope,
};

pub fn activate_installed(root: &Path, record: &InstalledPackageRecord) -> Result<(), String> {
    activate(root, record, false).map(|_| ())
}

pub enum Activation {
    Active,
    RestartRequired,
}

/// Called only after explicit consent to select this release, including a downgrade.
pub fn select_installed(
    root: &Path,
    record: &InstalledPackageRecord,
) -> Result<Activation, String> {
    activate(root, record, true)
}

fn active_identity(id: DeviceTypeId) -> Option<PackageIdentityEnvelope> {
    if let Some(template) = hex_devices::installed_template(id) {
        return Some(template.identity.clone());
    }
    hex_devices::installed_presentation(id)?;
    let state = hex_devices::native_registry()
        .and_then(|r| r.default_state(id))
        .or_else(|_| hex_devices::native_instrument_registry().and_then(|r| r.default_state(id)))
        .or_else(|_| {
            hex_devices::native_midi_processor_registry().and_then(|r| r.default_state(id))
        })
        .ok()?;
    PackageIdentityEnvelope::decode_with_raw_state(state.payload())
        .ok()
        .map(|(identity, _)| identity)
}

pub(super) fn release_digest(release: &PackageIdentityEnvelope) -> Option<String> {
    use std::fmt::Write;
    let mut digest = String::with_capacity(64);
    for byte in release.package_sha256 {
        write!(digest, "{byte:02x}").ok()?;
    }
    Some(digest)
}

/// Explain the first missing pinned release on a failed open. Never resolve a
/// library path or activate code from project state.
pub(crate) fn missing_release(state: &NativeDeviceState) -> Option<String> {
    let (release, _) = PackageIdentityEnvelope::decode_with_raw_state(state.payload()).ok()?;
    if state.type_id().as_str().ok()? != release.type_id
        || release.state_version != state.state_version()
        || active_identity(state.type_id()).as_ref() == Some(&release)
    {
        return None;
    }
    let digest = release_digest(&release)?;
    Some(format!(
        "missing device {} {}.{}.{} from {} · drop the matching .hexdevice, verify the publisher key, install and restart hex · sha256 {digest}",
        hex_storage::text::verbatim(release.type_id),
        release.package_major,
        release.package_minor,
        release.package_patch,
        hex_storage::text::verbatim(release.publisher_id)
    ))
}

fn activate(
    root: &Path,
    record: &InstalledPackageRecord,
    select: bool,
) -> Result<Activation, String> {
    let catalog = DevicePackageCatalog::open_and_recover(root).map_err(|e| e.to_string())?;
    let module = if select {
        catalog.approved_candidate(record)
    } else {
        catalog.approved_module(record)
    }
    .map_err(|e| e.to_string())?;
    let expected = module.identity;
    let id = DeviceTypeId::new(&expected.type_id).map_err(|_| "invalid package type")?;
    let active = active_identity(id);
    if active.is_none()
        && (hex_devices::native_registry().is_ok_and(|registry| registry.definition(id).is_some())
            || hex_devices::native_instrument_registry()
                .is_ok_and(|registry| registry.definition(id).is_some())
            || hex_devices::native_modulator_registry()
                .is_ok_and(|registry| registry.definition(id).is_some())
            || hex_devices::native_midi_processor_registry()
                .is_ok_and(|registry| registry.definition(id).is_some()))
    {
        return Err("device id is already in use".into());
    }
    let select_release = || {
        if select {
            catalog
                .select_verified_generation(record)
                .map_err(|e| e.to_string())?;
        }
        Ok::<(), String>(())
    };
    if active.as_ref() == Some(&expected) {
        select_release()?;
        return Ok(Activation::Active);
    }
    if active.is_some() && !select {
        return Err("another device generation is active · restart to change versions".into());
    }
    if let Some(profile) = module.host_profile {
        let (class, state) = profile_state(profile).map_err(|_| "invalid host device settings")?;
        select_release()?;
        if active.is_some() {
            return Ok(Activation::RestartRequired);
        }
        hex_devices::publish_template_on_control(hex_devices::InstalledTemplate {
            id,
            identity: expected,
            name: record.manifest.display_name.to_lowercase(),
            class,
            state,
        })
        .map_err(|e| format!("profile registration failed · {e:?}"))?;
        return Ok(Activation::Active);
    }
    let presentation = |device: &dyn NativeDeviceMetadata,
                        identity: &PackageIdentityEnvelope,
                        capabilities| {
        if identity != &expected || capabilities != record.manifest.capabilities {
            return Err("installed device descriptor differs from the signed manifest".to_owned());
        }
        let mut presets = Vec::with_capacity(module.presets.len());
        for preset in module.presets {
            let mut state = device
                .default_state()
                .map_err(|_| "invalid device defaults")?;
            for (id, value) in preset.values {
                let parameter =
                    hex_lattice_contract::ParameterId::new(id).map_err(|_| "invalid preset id")?;
                use hex_lattice_contract::ParameterValue;
                let typed = match device.read_parameter(&state, parameter) {
                    Ok(ParameterValue::Bool(_)) if matches!(value, 0.0 | 1.0) => {
                        ParameterValue::Bool(value == 1.0)
                    }
                    Ok(ParameterValue::Choice(_)) if value >= 0. && value.fract() == 0. => {
                        ParameterValue::Choice(value as u32)
                    }
                    Ok(ParameterValue::Float(_)) => ParameterValue::Float(value),
                    _ => {
                        return Err(format!(
                            "invalid device preset · {} · parameter {id}",
                            preset.name
                        ));
                    }
                };
                state = device
                    .patch_parameter(&state, parameter, typed)
                    .map_err(|_| {
                        format!("invalid device preset · {} · parameter {id}", preset.name)
                    })?;
            }
            presets.push((preset.name, state));
        }

        let panel = module.panel.map(|result| {
            result.and_then(|schema| {
                let state = device
                    .default_state()
                    .map_err(|_| "invalid device defaults")?;
                let descriptors = device
                    .descriptors_for_state(&state)
                    .map_err(|_| "invalid device parameters")?;
                schema
                    .validate(&descriptors)
                    .map_err(|error| error.to_string())?;
                Ok(schema)
            })
        });
        select_release()?;
        Ok(hex_devices::InstalledPresentation {
            name: record.manifest.display_name.to_lowercase(),
            panel,
            presets,
        })
    };
    match record.manifest.device_kind {
        DEVICE_KIND_MIDI_PROCESSOR => {
            let device = InstalledPackageMidiProcessor::load_on_control(
                &module.path,
                &expected.publisher_id,
                expected.package_sha256,
            )
            .map_err(|e| format!("midi processor unavailable · {e:?}"))?;
            let metadata = presentation(&device, device.package_identity(), device.capabilities())?;
            if active.is_some() {
                return Ok(Activation::RestartRequired);
            }
            hex_devices::publish_midi_processor_on_control(device, metadata)
        }
        DEVICE_KIND_AUDIO_EFFECT => {
            let device = InstalledPackageEffect::load_on_control(
                &module.path,
                &expected.publisher_id,
                expected.package_sha256,
            )
            .map_err(|e| format!("effect unavailable · {e:?}"))?;
            let metadata = presentation(&device, device.package_identity(), device.capabilities())?;
            if active.is_some() {
                return Ok(Activation::RestartRequired);
            }
            let device = if id.as_str() == Ok("hex.pkg.delay.full")
                && device
                    .default_state()
                    .and_then(|state| device.descriptors_for_state(&state))
                    .is_ok_and(|bank| bank == hex_devices::delay::DEFINITION.descriptors())
            {
                device.with_linked_controls(
                    hex_devices::delay::LINK,
                    &hex_devices::delay::LINKED_PAIRS,
                )
            } else if id.as_str() == Ok("hex.pkg.eq.full")
                && !matches!(metadata.panel, Some(Err(_)))
            {
                device.with_state_model(&hex_devices::eq::EQ_DEFINITION)
            } else {
                device
            };
            hex_devices::publish_effect_on_control(device, metadata)
        }
        DEVICE_KIND_INSTRUMENT => {
            let device = InstalledPackageInstrument::load_on_control(
                &module.path,
                &expected.publisher_id,
                expected.package_sha256,
            )
            .map_err(|e| format!("instrument unavailable · {e:?}"))?;
            let metadata = presentation(&device, device.package_identity(), device.capabilities())?;
            if active.is_some() {
                return Ok(Activation::RestartRequired);
            }
            let device = if matches!(metadata.panel, Some(Err(_))) {
                device
            } else {
                match id.as_str() {
                    Ok("hex.pkg.fm4.full")
                        if device.capabilities()
                            & hex_lattice_contract::package_abi::CAP_INSTRUMENT_MODULATION
                            != 0 =>
                    {
                        device.with_control_model(&hex_devices::fm4::device::FM4_DEFINITION)
                    }
                    Ok("hex.pkg.operator.full") => {
                        device.with_control_model(&hex_devices::operator_state::OPERATOR_METADATA)
                    }
                    Ok("hex.pkg.sampler.modes") => {
                        device.with_control_model(&hex_devices::sampler::catalog::DEFINITION)
                    }
                    Ok("hex.pkg.subtractive.full") => device
                        .with_static_modulation(&hex_devices::subtractive::SUBTRACTIVE_DEFINITION),
                    Ok("hex.pkg.wavetable.full") => {
                        device.with_static_modulation(&hex_devices::wavetable::WAVETABLE_DEFINITION)
                    }
                    Ok("hex.pkg.multisample.full") => device.with_static_modulation(
                        &hex_devices::multisample::instrument::MULTISAMPLE_DEFINITION,
                    ),
                    _ => Ok(device),
                }
                .map_err(|_| "instrument package control bank is incompatible".to_string())?
            };
            hex_devices::publish_instrument_on_control(device, metadata)
        }
        _ => return Err("unsupported package category".into()),
    }
    .map_err(|e| format!("device registration failed · {e:?}"))?;
    Ok(Activation::Active)
}

pub fn restore_installed_devices() -> Result<(), String> {
    let root = hex_preferences::app_support_dir()?.join("devices");
    if !root.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    let catalog = DevicePackageCatalog::open_and_recover(&root).map_err(|e| e.to_string())?;
    let mut failures = Vec::new();
    for record in catalog.list_discoverable().map_err(|e| e.to_string())? {
        if catalog
            .default_generation_for(&record.type_id)
            .map_err(|e| e.to_string())?
            .as_ref()
            != Some(&record)
        {
            continue;
        }
        if let Err(message) = activate_installed(&root, &record) {
            failures.push(format!("{} · {message}", record.type_id));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join(" · "))
    }
}

fn profile_state(
    profile: hex_storage::device_packages::HostProfile,
) -> Result<
    (hex_devices::TemplateClass, NativeDeviceState),
    hex_lattice_contract::DeviceContractError,
> {
    use hex_devices::{
        external_audio_effect::ExternalAudioEffectState,
        external_instrument::ExternalInstrumentState,
    };
    use hex_engine::NativeDeviceClass;
    use hex_lattice_contract::{HardwareAudioPortRef, HardwareMidiPortRef};
    use hex_storage::device_packages::HostProfile;
    match profile {
        HostProfile::Modulator { source } => Ok((
            hex_devices::TemplateClass::Modulator,
            super::modulator::state(source)?,
        )),
        HostProfile::MidiRack { branches } => {
            let state = hex_devices::rack_template::midi_rack(
                branches
                    .each_ref()
                    .map(|branch| (branch.processor.as_deref(), branch.bypassed)),
            )?;
            Ok((
                hex_devices::TemplateClass::Device(NativeDeviceClass::MidiProcessor),
                state,
            ))
        }
        HostProfile::DrumRack { base_note, pads } => {
            let slots = pads.iter().map(|pad| {
                pad.as_ref().map(|p| hex_devices::rack_template::DrumPad {
                    instrument: &p.instrument,
                    play_note: p.play_note,
                    effects: &p.effects,
                })
            });
            Ok((
                hex_devices::TemplateClass::Device(NativeDeviceClass::Instrument),
                hex_devices::rack_template::drum_rack(base_note, slots)?,
            ))
        }
        HostProfile::ExternalAudio {
            send_port,
            send_pair,
            return_port,
            return_pair,
            send_gain_db,
            return_gain_db,
            dry_wet,
            hardware_latency_ms,
            latency_compensation_enabled,
        } => Ok((
            hex_devices::TemplateClass::Device(NativeDeviceClass::Effect),
            ExternalAudioEffectState {
                send: HardwareAudioPortRef::new(send_port, send_pair)?,
                return_port: HardwareAudioPortRef::new(return_port, return_pair)?,
                send_gain_db,
                return_gain_db,
                dry_wet,
                hardware_latency_ms,
                latency_compensation_enabled,
                feedback_guard_enabled: true,
            }
            .encode_state()?,
        )),
        HostProfile::ExternalInstrument {
            midi_port,
            midi_channel,
            program_change,
            bank_msb,
            bank_lsb,
            return_port,
            return_pair,
            gain_db,
            hardware_latency_ms,
            latency_compensation_enabled,
        } => Ok((
            hex_devices::TemplateClass::Device(NativeDeviceClass::Instrument),
            ExternalInstrumentState {
                midi_out: HardwareMidiPortRef::new(midi_port, midi_channel)?,
                audio_return: HardwareAudioPortRef::new(return_port, return_pair)?,
                program_change,
                bank_msb,
                bank_lsb,
                gain_db,
                hardware_latency_ms,
                latency_compensation_enabled,
            }
            .encode_state()?,
        )),
    }
}
