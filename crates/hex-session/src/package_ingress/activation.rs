//! Approved device loading belongs on a control thread before project preparation.
use super::*;
use hex_device_packages::{InstalledPackageEffect, InstalledPackageInstrument};
use hex_lattice_contract::{
    DeviceTypeId, NativeDeviceMetadata, package_abi::PackageIdentityEnvelope,
};

pub fn activate_installed(root: &Path, record: &InstalledPackageRecord) -> Result<(), String> {
    let catalog = DevicePackageCatalog::open_and_recover(root).map_err(|e| e.to_string())?;
    let module = catalog.approved_module(record).map_err(|e| e.to_string())?;
    let expected = module.identity;
    let id = DeviceTypeId::new(&expected.type_id).map_err(|_| "invalid package type")?;
    let effect = record.manifest.device_kind == DEVICE_KIND_AUDIO_EFFECT;
    let active = if effect {
        hex_devices::native_registry().and_then(|r| r.default_state(id))
    } else {
        hex_devices::native_instrument_registry().and_then(|r| r.default_state(id))
    };
    if let Ok(state) = active {
        return if PackageIdentityEnvelope::decode_with_raw_state(state.payload())
            .is_ok_and(|(current, _)| current == expected)
        {
            Ok(())
        } else {
            Err("another device generation is active · restart to change versions".into())
        };
    }
    let presentation = |device: &dyn NativeDeviceMetadata| {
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
        hex_devices::InstalledPresentation {
            name: record.manifest.display_name.to_lowercase(),
            panel,
        }
    };
    let mismatch = "installed device descriptor differs from the signed manifest";
    if effect {
        let device = InstalledPackageEffect::load_on_control(
            &module.path,
            &expected.publisher_id,
            expected.package_sha256,
        )
        .map_err(|e| format!("effect unavailable · {e:?}"))?;
        if device.package_identity() != &expected
            || device.capabilities() != record.manifest.capabilities
        {
            return Err(mismatch.into());
        }
        let metadata = presentation(&device);
        hex_devices::publish_effect_on_control(device, metadata)
    } else {
        let device = InstalledPackageInstrument::load_on_control(
            &module.path,
            &expected.publisher_id,
            expected.package_sha256,
        )
        .map_err(|e| format!("instrument unavailable · {e:?}"))?;
        if device.package_identity() != &expected
            || device.capabilities() != record.manifest.capabilities
        {
            return Err(mismatch.into());
        }
        let metadata = presentation(&device);
        hex_devices::publish_instrument_on_control(device, metadata)
    }
    .map_err(|e| format!("device registration failed · {e:?}"))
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
