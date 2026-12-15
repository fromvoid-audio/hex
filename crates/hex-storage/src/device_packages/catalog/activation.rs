//! Desktop consent is separate from the catalog. A catalog entry alone never
//! authorizes loading code. Bind approval to both the archive and signed manifest.
use super::*;
use crate::device_packages::{PackageProvenance, archive, hardware};
use std::io::Write;

/// Keep the verified copy alive through eager native loading. The original
/// generation can change after validation without changing the loader input.
pub struct ApprovedModule {
    _snapshot: tempfile::TempDir,
    /// Only executable packages have a file at this path.
    pub path: PathBuf,
    pub hardware_profile: Option<hardware::HardwareProfile>,
    pub identity: PackageIdentityEnvelope,
    pub presets: Vec<PackagePreset>,
    pub panel: Option<Result<hex_lattice_contract::package_ui::PackageUiSchema, String>>,
}

/// Signed parameter overrides, relative to this generation's default state.
/// Embedding a complete host state would require the hash of its own archive.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackagePreset {
    pub name: String,
    pub values: Vec<(u32, f32)>,
}

fn read_presets(
    source: &Path,
    record: &InstalledPackageRecord,
) -> Result<Vec<PackagePreset>, PackageInstallError> {
    let mut presets = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let manifest = &record.manifest;
    for relative in manifest
        .presets
        .iter()
        .filter(|path| path.ends_with(".hexpreset.json"))
    {
        if presets.len() >= 32 {
            return Err(PackageInstallError::InvalidManifest(
                "too many device presets",
            ));
        }
        archive::validate_relative_path(relative)?;
        let bytes = read_regular_file_bounded(
            &source.join(relative),
            8192,
            "device preset",
            "device preset exceeds 8 kib",
        )?;
        if manifest.content_digests.get(relative) != Some(&sha256_hex(&bytes)) {
            return Err(PackageInstallError::DigestMismatch(relative.clone()));
        }
        let invalid = || PackageInstallError::InvalidManifest("invalid device preset");
        let mut preset: PackagePreset = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        preset.name = preset.name.to_lowercase();
        let mut ids = std::collections::BTreeSet::new();
        if preset.name.trim().is_empty()
            || preset.name.len() > 48
            || preset.name.chars().any(char::is_control)
            || !names.insert(preset.name.clone())
            || preset.values.is_empty()
            || preset.values.len()
                > hex_lattice_contract::package_abi::PACKAGE_ABI_MAX_PARAMS as usize
            || preset.values.iter().any(|&(id, v)| {
                !ids.insert(id)
                    || !v.is_finite()
                    || hex_lattice_contract::ParameterId::new(id).is_err()
            })
        {
            return Err(invalid());
        }
        presets.push(preset);
    }
    Ok(presets)
}

fn approval(record: &InstalledPackageRecord) -> Result<String, PackageInstallError> {
    let bytes = serde_json::to_vec(&record.manifest)
        .map_err(|_| PackageInstallError::InvalidManifest("cannot encode approval"))?;
    Ok(sha256_hex(&bytes))
}

impl DevicePackageCatalog {
    pub(super) fn record_approval(
        &self,
        record: &InstalledPackageRecord,
    ) -> Result<(), PackageInstallError> {
        let directory = self.root.join("approvals");
        fs::create_dir_all(&directory)?;
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(approval(record)?.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(directory.join(&record.package_sha256))
            .map_err(|error| error.error)?;
        Ok(())
    }

    /// Recheck the selected generation against desktop consent and its signed
    /// digest table on a control thread before handing a module to the loader.
    pub fn approved_module(
        &self,
        record: &InstalledPackageRecord,
    ) -> Result<ApprovedModule, PackageInstallError> {
        if self.default_generation_for(&record.type_id)?.as_ref() != Some(record) {
            return Err(PackageInstallError::UntrustedProvenance(
                "device generation is not selected",
            ));
        }
        self.approved_candidate(record)
    }

    /// Check a desktop-approved generation before changing the startup selection.
    /// The caller must validate the native descriptor before selecting it.
    pub fn approved_candidate(
        &self,
        record: &InstalledPackageRecord,
    ) -> Result<ApprovedModule, PackageInstallError> {
        let hash = decode_sha256_hex(&record.package_sha256)?;
        let manifest = &record.manifest;
        let invalid =
            || PackageInstallError::UntrustedProvenance("device generation is not approved");
        let PackageProvenance::SignedDistribution {
            publisher_key_id, ..
        } = &manifest.provenance
        else {
            return Err(invalid());
        };
        let mut policy = AdmissionPolicy::host_default();
        policy.allow_distribution_key(&manifest.publisher_id, publisher_key_id);
        let expected_dir = format!(
            "generations/{}/{}.{}.{}-{}",
            manifest.type_id,
            manifest.package_major,
            manifest.package_minor,
            manifest.package_patch,
            &record.package_sha256[..16]
        );
        if record.quarantined
            || record.removal_pending
            || record.generation_rel_dir != expected_dir
            || record.type_id != manifest.type_id
            || record.publisher_id != manifest.publisher_id
            || record.native_module_rel_path != manifest.native_module_path
            || manifest.target_os != policy.current_os
            || manifest.target_arch != policy.current_arch
            || manifest.version_tuple()
                != (
                    record.package_major,
                    record.package_minor,
                    record.package_patch,
                )
            || !self.list()?.contains(record)
            || !manifest
                .content_digests
                .contains_key(&manifest.native_module_path)
        {
            return Err(invalid());
        }
        let approved = read_regular_file_bounded(
            &self.root.join("approvals").join(&record.package_sha256),
            64,
            "device approval",
            "invalid approval",
        )
        .map_err(|_| invalid())?;
        if approved != approval(record)?.as_bytes() {
            return Err(invalid());
        }
        archive::validate_provenance(manifest, &policy)?;
        self.verify_generation_integrity(&record.type_id, manifest.version_tuple())?;
        let source = self.root.join(expected_dir);
        let snapshot = tempfile::tempdir()?;
        // Never resolve an unlisted sibling library from the writable installation.
        let mut hardware_profile = None;
        for relative in std::iter::once(&manifest.native_module_path).chain(
            manifest
                .native_dependencies
                .iter()
                .map(|dependency| &dependency.bundled_path),
        ) {
            archive::validate_relative_path(relative)?;
            let expected = manifest.content_digests.get(relative).ok_or_else(invalid)?;
            let file =
                persistence::open_regular_file_nofollow(&source.join(relative), "native module")?;
            if persistence::read_quarantine_xattr_fd(&file).is_some() {
                return Err(invalid());
            }
            let bytes =
                persistence::read_open_file_bounded(&file, MAX_ARCHIVE_BYTES, "module too large")?;
            if sha256_hex(&bytes) != *expected {
                return Err(PackageInstallError::DigestMismatch(relative.clone()));
            }
            if hardware::is_profile(manifest.device_kind) {
                hardware_profile = Some(hardware::parse(manifest, &bytes)?);
                continue;
            }
            let path = snapshot.path().join(relative);
            fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
            File::create_new(path)?.write_all(&bytes)?;
        }
        let panel = manifest.ui_schema_path.as_ref().map(|relative| {
            let bytes = read_regular_file_bounded(
                &source.join(relative),
                hex_lattice_contract::package_ui::MAX_PACKAGE_UI_JSON_BYTES,
                "device panel",
                "panel exceeds the size limit",
            )
            .map_err(|error| error.to_string())?;
            if manifest.content_digests.get(relative) != Some(&sha256_hex(&bytes)) {
                return Err("device panel digest mismatch".to_owned());
            }
            let json = std::str::from_utf8(&bytes).map_err(|_| "invalid device panel encoding")?;
            let schema = crate::device_packages::parse_package_ui_json(json)?;
            if schema.ui_version != manifest.ui_version {
                return Err("device panel version mismatch".to_owned());
            }
            Ok(schema)
        });
        let identity = PackageIdentityEnvelope {
            publisher_id: manifest.publisher_id.clone(),
            type_id: manifest.type_id.clone(),
            package_major: manifest.package_major,
            package_minor: manifest.package_minor,
            package_patch: manifest.package_patch,
            abi_version: manifest.abi_version,
            state_version: manifest.state_version,
            ui_version: manifest.ui_version,
            package_sha256: hash,
        };
        Ok(ApprovedModule {
            hardware_profile,
            presets: read_presets(&source, record)?,
            path: snapshot.path().join(&manifest.native_module_path),
            _snapshot: snapshot,
            panel,
            identity,
        })
    }
}
