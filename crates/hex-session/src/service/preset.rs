//! Control-worker preset I/O and exact dialog ownership. Project mutation always
//! uses the existing prepared device-comparison replacement transaction in the service.
use crate::Session;
use hex_engine::NativeDeviceClass;
use hex_lattice_contract::DeviceTypeId;
use hex_project::{
    AssetId, Command, DeviceId, DeviceInitialization, PortableDeviceUnit, RegisterUnitOriginal,
    UnitAssetResolution,
};
use hex_storage::preset::{DeviceClass, Preset, PresetContents};
use std::path::Path;

pub mod originals;

/// One canonical command together with any verified original-rate audio files
/// decoded from the app-owned preset media store that must enter
/// `Session::native_assets` inside the same prepared project transaction.
pub(super) struct PreparedCommand {
    pub command: Command,
    pub originals: Vec<(AssetId, hex_media::DecodedAudio)>,
}

impl PreparedCommand {
    pub(super) fn plain(command: Command) -> Self {
        Self {
            command,
            originals: Vec::new(),
        }
    }
}

fn original_frame_budget(session: &Session) -> u64 {
    session
        .native_reservation
        .map(|reservation| reservation.max_scan_frames.min(session.max_resident_frames))
        .unwrap_or(session.max_resident_frames)
}

#[derive(Clone, Copy, Debug)]
pub struct Owner {
    pub project_generation: u64,
    pub revision: u64,
    pub device: DeviceId,
    pub class: NativeDeviceClass,
    pub type_id: DeviceTypeId,
}

fn storage_class(class: NativeDeviceClass) -> DeviceClass {
    match class {
        NativeDeviceClass::MidiProcessor => DeviceClass::MidiProcessor,
        NativeDeviceClass::Instrument => DeviceClass::Instrument,
        NativeDeviceClass::Effect => DeviceClass::Effect,
    }
}

pub(super) fn validate_owner(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
) -> Result<(), String> {
    if generation != owner.project_generation || revision != owner.revision {
        return Err(
            "device action canceled · project changed; retry from the current device".into(),
        );
    }
    let entry = session
        .project()
        .device(owner.device)
        .ok_or("device target no longer exists")?;
    if session
        .native_device_class(owner.device)
        .map_err(|error| error.to_string())?
        != owner.class
        || entry.state().type_id() != owner.type_id
    {
        return Err(
            "device action canceled · target device changed; retry from the current device".into(),
        );
    }
    Ok(())
}

pub(super) fn save(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
    path: &Path,
) -> Result<(), String> {
    if path.as_os_str().len() > 4096 {
        return Err("device preset path exceeds the 4096-byte limit".into());
    }
    validate_owner(session, generation, revision, owner)?;
    let device = session
        .project()
        .device(owner.device)
        .ok_or("device is missing")?;
    let state = device.state().clone();
    let comparison = device.comparison().cloned();
    crate::device_comparison::validate_states(owner.class, &state, comparison.as_ref())
        .map_err(|error| format!("device preset refused · {error}"))?;
    // State-only presets exclude host input/output trims (load_command retains
    // the target slot's trims); normalize to unity explicitly before encoding.
    let state = state
        .with_input_gain_millidb(0)
        .and_then(|state| state.with_output_gain_millidb(0))
        .map_err(|error| format!("device preset refused · {error}"))?;
    let comparison = comparison
        .map(|comparison| comparison.with_global_trims_from(&state))
        .transpose()
        .map_err(|error| format!("device preset refused · {error}"))?;
    hex_storage::preset::save_new(
        path,
        &Preset {
            class: storage_class(owner.class),
            state,
            comparison,
        },
    )
    .map_err(|error| error.to_string())
}

pub(super) enum CompleteDestination<'a> {
    Preset(&'a Path),
    Default(&'a Path),
}

pub(super) fn validate_track_recall(
    session: &Session,
    track: hex_project::TrackId,
    slot: hex_project::DeviceVariant,
) -> Result<(), String> {
    let sound = session
        .project()
        .compatible_track_sound(track, slot)
        .map_err(|e| e.0.to_owned())?;
    validate_unit(native_class(sound.unit.class()), &sound.unit)
}

fn validate_unit(class: NativeDeviceClass, unit: &PortableDeviceUnit) -> Result<(), String> {
    if DeviceClass::from(unit.class()) != storage_class(class) {
        return Err("complete preset does not match the device slot".into());
    }
    let mut roots = unit.roots().iter();
    for node in unit.nodes() {
        let class = if node.parent.is_some() {
            NativeDeviceClass::Effect
        } else {
            native_class(*roots.next().ok_or("missing device root class")?)
        };
        crate::device_comparison::validate_states(class, &node.state, node.comparison.as_ref())
            .map_err(|error| format!("complete device preset refused · {error}"))?;
    }
    Ok(())
}

fn native_class(class: hex_project::DeviceUnitClass) -> NativeDeviceClass {
    match class {
        hex_project::DeviceUnitClass::MidiProcessor => NativeDeviceClass::MidiProcessor,
        hex_project::DeviceUnitClass::Instrument => NativeDeviceClass::Instrument,
        hex_project::DeviceUnitClass::Effect => NativeDeviceClass::Effect,
    }
}

pub(super) fn save_chain(
    session: &Session,
    track: hex_project::TrackId,
    selected: &hex_project::DeviceSelectionIds,
    path: &Path,
    defaults_root: Option<&Path>,
) -> Result<(), String> {
    let unit = session
        .project()
        .capture_portable_chain(track, selected, |asset| {
            session
                .native_assets
                .original_source_facts_on_control(asset)
                .ok()
        })
        .map_err(|e| e.to_string())?;
    validate_unit(native_class(unit.class()), &unit)?;
    publish_unit(
        session,
        unit,
        CompleteDestination::Preset(path),
        defaults_root,
    )
}

/// Read a preset file. An EQ8 in it, which EQ replaced, arrives as an EQ. A
/// preset holding a device that Hex no longer has is refused.
fn read_contents(path: &Path) -> Result<PresetContents, String> {
    let contents = hex_storage::preset::load_contents(path).map_err(|error| error.to_string())?;
    match &contents {
        PresetContents::State(preset) => {
            hex_engine::removed_devices::check_states([&preset.state])?;
        }
        PresetContents::Unit(unit) => hex_engine::removed_devices::check_unit(unit)?,
    }
    with_eq(contents)
}

fn with_eq(contents: PresetContents) -> Result<PresetContents, String> {
    use hex_engine::eq8_conversion::{states_with_eq, unit_with_eq};
    match contents {
        PresetContents::State(preset) => {
            states_with_eq(preset.state, preset.comparison).map(|(state, comparison)| {
                PresetContents::State(Box::new(Preset {
                    class: preset.class,
                    state,
                    comparison,
                }))
            })
        }
        PresetContents::Unit(unit) => unit_with_eq(unit).map(PresetContents::Unit),
    }
    .map_err(|error| error.to_string())
}

pub(super) fn append_chain(
    session: &Session,
    track: hex_project::TrackId,
    path: &Path,
    defaults_root: Option<&Path>,
) -> Result<PreparedCommand, String> {
    if path.as_os_str().len() > 4096 || session.project().track(track).is_none() {
        return Err("invalid device chain destination or path".into());
    }
    let PresetContents::Unit(unit) = read_contents(path)? else {
        return Err("choose a chain preset".into());
    };
    if unit.roots().len() < 2 {
        return Err("choose a chain preset".into());
    }
    validate_unit(native_class(unit.class()), &unit)?;
    prepare_unit_command(
        session,
        unit.append_command(track),
        unit,
        false,
        defaults_root,
    )
}

pub(super) fn save_complete(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
    destination: CompleteDestination<'_>,
    defaults_root: Option<&Path>,
) -> Result<(), String> {
    validate_owner(session, generation, revision, owner)?;
    let unit = session
        .capture_portable_device_unit(owner.device)
        .map_err(|error| error.to_string())?;
    validate_unit(owner.class, &unit)?;
    if let CompleteDestination::Default(root) = destination {
        // Understand the previously saved provider state before retaining media or replacing it.
        load_default_contents(root, owner.class, owner.type_id)?;
    }
    publish_unit(session, unit, destination, defaults_root)
}

fn publish_unit(
    session: &Session,
    unit: PortableDeviceUnit,
    destination: CompleteDestination<'_>,
    defaults_root: Option<&Path>,
) -> Result<(), String> {
    if !unit.assets().is_empty() {
        let store_root = match destination {
            CompleteDestination::Default(root) => Some(root),
            CompleteDestination::Preset(_) => defaults_root,
        }
        .ok_or("complete presets with original audio require an app data folder")?;
        let store = originals::OriginalStore::new(store_root, original_frame_budget(session))
            .map_err(|error| error.to_string())?;
        store
            .retain_unit(session, &unit, &session.shutdown)
            .map_err(|error| error.to_string())?;
    }
    match destination {
        CompleteDestination::Preset(path) => {
            if path.as_os_str().len() > 4096 {
                return Err("device preset path exceeds the 4096-byte limit".into());
            }
            hex_storage::preset::save_unit_new(path, &unit).map_err(|error| error.to_string())
        }
        CompleteDestination::Default(root) => {
            hex_storage::preset::defaults::save_unit(root, &unit).map_err(|error| error.to_string())
        }
    }
}

pub(super) fn load_default_contents(
    root: &Path,
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<Option<PresetContents>, String> {
    validate_default_root(root)?;
    let contents =
        hex_storage::preset::defaults::load_contents(root, storage_class(class), type_id)
            .map_err(|error| error.to_string())?
            .map(with_eq)
            .transpose()?;
    match &contents {
        Some(PresetContents::State(preset)) => {
            crate::device_comparison::validate_states(
                class,
                &preset.state,
                preset.comparison.as_ref(),
            )
            .map_err(|error| format!("device default refused · {error}"))?;
        }
        Some(PresetContents::Unit(unit)) => validate_unit(class, unit)?,
        None => {}
    }
    Ok(contents)
}

pub(super) fn prepare_unit_command(
    session: &Session,
    command: Command,
    unit: PortableDeviceUnit,
    allow_type_change: bool,
    store_root: Option<&Path>,
) -> Result<PreparedCommand, String> {
    if unit.assets().is_empty() {
        let init = if allow_type_change {
            DeviceInitialization::new_replacement_unit(command, unit, Vec::new())
        } else {
            DeviceInitialization::new_unit(command, unit, Vec::new())
        }
        .map_err(|error| error.to_string())?;
        return Ok(PreparedCommand::plain(Command::from(
            hex_project::DeviceCommand::InitializeDevice(Box::new(init)),
        )));
    }
    let store_root =
        store_root.ok_or("complete presets with original audio require an app data folder")?;
    let store = originals::OriginalStore::new(store_root, original_frame_budget(session))
        .map_err(|error| error.to_string())?;
    let mut resolutions = Vec::with_capacity(unit.assets().len());
    let mut existing_missing_pcm: Vec<(AssetId, hex_media::DecodedAudio)> = Vec::new();
    let mut fresh_decoded: Vec<(usize, hex_media::DecodedAudio)> = Vec::new();
    for (manifest_index, &expected) in unit.assets().iter().enumerate() {
        if let Some(existing_id) = session.project().find_portable_original(expected) {
            resolutions.push(UnitAssetResolution::Existing(existing_id));
            if !session.native_assets.contains(existing_id) {
                let decoded = store
                    .load(expected, &session.shutdown)
                    .map_err(|error| error.to_string())?;
                existing_missing_pcm.push((existing_id, decoded));
            }
        } else {
            let decoded = store
                .load(expected, &session.shutdown)
                .map_err(|error| error.to_string())?;
            resolutions.push(UnitAssetResolution::Register(RegisterUnitOriginal {
                path: decoded.path().to_path_buf(),
                source_rate: expected.source_rate,
                source_frames: expected.source_frames,
                facts: expected.facts,
            }));
            fresh_decoded.push((manifest_index, decoded));
        }
    }
    let init = if allow_type_change {
        DeviceInitialization::new_replacement_unit_with_originals(
            session.project(),
            command,
            unit,
            resolutions,
        )
    } else {
        DeviceInitialization::new_unit_with_originals(session.project(), command, unit, resolutions)
    }
    .map_err(|error| error.to_string())?;
    let reserved = init.reserved_unit_originals();
    if reserved.len() != fresh_decoded.len() {
        return Err("reserved unit original count mismatch".into());
    }
    let mut originals = Vec::with_capacity(existing_missing_pcm.len() + fresh_decoded.len());
    originals.extend(existing_missing_pcm);
    for (entry, (manifest_index, decoded)) in reserved.iter().zip(fresh_decoded) {
        if entry.manifest_index != manifest_index {
            return Err("reserved unit original manifest order mismatch".into());
        }
        originals.push((entry.asset, decoded));
    }
    Ok(PreparedCommand {
        command: Command::from(hex_project::DeviceCommand::InitializeDevice(Box::new(init))),
        originals,
    })
}

/// Read only on the worker. Both active and inactive native payloads must be
/// understood by this application before a default can be consumed/replaced.
pub(super) fn load_default(
    root: &Path,
    class: NativeDeviceClass,
    type_id: DeviceTypeId,
) -> Result<Option<Preset>, String> {
    validate_default_root(root)?;
    let preset = hex_storage::preset::defaults::load(root, storage_class(class), type_id)
        .map_err(|error| error.to_string())?;
    if let Some(preset) = &preset {
        crate::device_comparison::validate_states(class, &preset.state, preset.comparison.as_ref())
            .map_err(|error| format!("device default refused · {error}"))?;
    }
    Ok(preset)
}

pub(super) fn save_default(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
    root: &Path,
) -> Result<(), String> {
    validate_default_root(root)?;
    validate_owner(session, generation, revision, owner)?;
    let device = session
        .project()
        .device(owner.device)
        .ok_or("device is missing")?;
    crate::device_comparison::validate_states(owner.class, device.state(), device.comparison())
        .map_err(|error| format!("device default refused · {error}"))?;
    // Refuse future or malformed native payloads already on disk before the
    // storage layer's atomic replacement. Opaque envelope validation is not
    // evidence that this version understands a provider's settings.
    load_default(root, owner.class, owner.type_id)?;
    hex_storage::preset::defaults::save(
        root,
        &Preset {
            class: storage_class(owner.class),
            state: device.state().clone(),
            comparison: device.comparison().cloned(),
        },
    )
    .map_err(|error| error.to_string())
}

fn validate_template(template: &hex_project::TrackTemplate) -> Result<(), String> {
    for (_, unit) in template.units() {
        hex_engine::removed_devices::check_unit(unit)?;
        validate_unit(native_class(unit.class()), unit)?;
    }
    Ok(())
}

fn bind_track_originals(root: &Path, template: &mut hex_project::TrackTemplate) {
    let directory = originals::OriginalStore::directory(root);
    template.bind_original_paths(|asset| directory.join(originals::OriginalStore::filename(asset)));
}

/// Read and validate all providers on a control worker before enabling creation.
pub fn load_track_template(root: &Path) -> Result<Option<hex_project::TrackTemplate>, String> {
    validate_default_root(root)?;
    let mut template = hex_storage::preset::defaults::load_track(root)
        .map_err(|e| e.to_string())?
        .map(hex_engine::eq8_conversion::track_template_with_eq)
        .transpose()
        .map_err(|e| e.to_string())?;
    if let Some(template) = &mut template {
        validate_template(template)?;
        bind_track_originals(root, template);
    }
    Ok(template)
}

/// Publish or clear on a control worker. A successful publication with a
/// directory-sync warning is already visible and must update the active setting.
pub(super) fn publish_track_default(
    session: &Session,
    track: Option<hex_project::TrackId>,
    root: &Path,
) -> Result<(Option<hex_project::TrackTemplate>, Option<String>), String> {
    load_track_template(root)?;
    let mut template = track
        .map(|track| {
            session
                .project()
                .capture_track_template_with_verified_originals(track, |asset| {
                    session
                        .native_assets
                        .original_source_facts_on_control(asset)
                        .ok()
                })
        })
        .transpose()
        .map_err(|error| error.to_string())?;
    if let Some(template) = &mut template {
        bind_track_originals(root, template);
        if template.units().is_empty() {
            return Err("choose a track with devices".into());
        }
        validate_template(template)?;
        for (_, unit) in template.units() {
            if !unit.assets().is_empty() {
                originals::OriginalStore::new(root, original_frame_budget(session))
                    .and_then(|store| store.retain_unit(session, unit, &session.shutdown))
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    let warning = match hex_storage::preset::defaults::save_track(root, template.as_ref()) {
        Ok(()) => None,
        Err(error @ hex_storage::preset::Error::PublishedButNotDurable { .. }) => {
            Some(error.to_string())
        }
        Err(error) => return Err(error.to_string()),
    };
    Ok((template, warning))
}

pub(super) fn validate_default_root(root: &Path) -> Result<(), String> {
    if root.as_os_str().is_empty() || root.as_os_str().len() > 4096 {
        return Err("device default data folder must contain 1–4096 bytes".into());
    }
    Ok(())
}

/// Read once, before preparing the captured destination. Never install a
/// factory device as a separate edit or substitute a user default on failure.
pub(super) fn load_for_insertion(
    path: &Path,
) -> Result<(NativeDeviceClass, DeviceTypeId, PresetContents), String> {
    if path.as_os_str().len() > 4096 {
        return Err("device preset path exceeds the 4096-byte limit".into());
    }
    let contents = read_contents(path)?;
    let (class, type_id) = contents.identity();
    let class = match class {
        DeviceClass::Instrument => NativeDeviceClass::Instrument,
        DeviceClass::Effect => NativeDeviceClass::Effect,
        DeviceClass::MidiProcessor => NativeDeviceClass::MidiProcessor,
    };
    match &contents {
        PresetContents::State(preset) => crate::device_comparison::validate_states(
            class,
            &preset.state,
            preset.comparison.as_ref(),
        )
        .map_err(|error| format!("device preset refused · {error}"))?,
        PresetContents::Unit(unit) => {
            if unit.roots().len() != 1 {
                return Err("load chain presets from the browser onto a track".into());
            }
            validate_unit(class, unit)?;
        }
    }
    Ok((class, type_id, contents))
}

pub(super) fn load_command(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
    path: &Path,
    defaults_root: Option<&Path>,
) -> Result<PreparedCommand, String> {
    if path.as_os_str().len() > 4096 {
        return Err("device preset path exceeds the 4096-byte limit".into());
    }
    validate_owner(session, generation, revision, owner)?;
    let contents = read_contents(path)?;
    if contents.identity() != (storage_class(owner.class), owner.type_id) {
        return Err(
            "incompatible device preset · choose a preset for this device type and class".into(),
        );
    }
    let preset = match contents {
        PresetContents::State(preset) => preset,
        PresetContents::Unit(unit) => {
            if unit.roots().len() > 1 {
                return Err("load chain presets from the browser onto a track".into());
            }
            validate_unit(owner.class, &unit)?;
            return prepare_unit_command(
                session,
                Command::from(hex_project::DeviceCommand::ReplaceDeviceState {
                    device: owner.device,
                    state: unit.nodes()[0].state.clone(),
                }),
                unit,
                false,
                defaults_root,
            );
        }
    };
    state_command(session, owner, *preset)
}

pub(super) fn package_command(
    session: &Session,
    generation: u64,
    revision: u64,
    owner: Owner,
    index: usize,
) -> Result<PreparedCommand, String> {
    validate_owner(session, generation, revision, owner)?;
    let target = session
        .project()
        .device(owner.device)
        .ok_or("device is missing")?
        .state();
    let state = if owner.type_id == hex_devices::wavetable::WAVETABLE_TYPE_ID {
        hex_devices::wavetable::preset_for(target, index)
    } else {
        let (_, state) = hex_devices::installed_presentation(owner.type_id)
            .and_then(|device| device.presets.get(index))
            .ok_or("device preset is unavailable")?;
        state.clone().with_host_metadata_from(target)
    }
    .map_err(|error| format!("device preset refused · {error}"))?;
    state_command(
        session,
        owner,
        Preset {
            class: storage_class(owner.class),
            state,
            comparison: None,
        },
    )
}

fn state_command(
    session: &Session,
    owner: Owner,
    preset: Preset,
) -> Result<PreparedCommand, String> {
    // Both opaque variants must be valid for this actual device class before
    // any prepared candidate or publication; retain original authored bytes.
    crate::device_comparison::validate_states(
        owner.class,
        &preset.state,
        preset.comparison.as_ref(),
    )
    .map_err(|error| format!("device preset refused · {error}"))?;
    // Host input/output gains belong to the target, outside the opaque preset.
    let target = session
        .project()
        .device(owner.device)
        .ok_or("device is missing")?
        .state();
    let state = preset
        .state
        .with_input_gain_millidb(target.input_gain_millidb())
        .and_then(|state| state.with_output_gain_millidb(target.output_gain_millidb()))
        .map_err(|error| format!("device preset refused · {error}"))?;
    let comparison = preset
        .comparison
        .map(|comparison| comparison.with_global_trims_from(&state))
        .transpose()
        .map_err(|error| format!("device preset refused · {error}"))?;
    Ok(PreparedCommand::plain(Command::from(
        hex_project::DeviceCommand::ReplaceDeviceComparison {
            device: owner.device,
            state,
            comparison,
        },
    )))
}

#[cfg(test)]
mod defaults_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unit_media_tests;
