//! Atomic `.hexdevice` package installation, quarantine preservation, and persistent catalog.

use super::archive::{
    decode_sha256_hex, parse_and_validate_archive, sha256_bytes_to_hex, sha256_hex,
};
use super::{
    AdmissionPolicy, InstallOutcome, InstalledPackageRecord, MAX_ARCHIVE_BYTES,
    PackageInstallError, PackageOrigin, PackageResolution, UnavailablePackageReason,
};
use hex_lattice_contract::NativeDeviceState;
use hex_lattice_contract::package_abi::PackageIdentityEnvelope;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    catalog_version: u32,
    packages: Vec<InstalledPackageRecord>,
    #[serde(default)]
    selected_defaults: BTreeMap<String, String>,
}

impl CatalogFile {
    fn default_index(&self, type_id: &str) -> Option<usize> {
        let pinned = self.selected_defaults.get(type_id);
        self.packages
            .iter()
            .enumerate()
            .filter(|(_, r)| r.type_id == type_id && !r.removal_pending && !r.quarantined)
            .max_by_key(|(_, r)| {
                (
                    pinned == Some(&r.package_sha256),
                    r.package_major,
                    r.package_minor,
                    r.package_patch,
                )
            })
            .map(|(index, _)| index)
    }
}

#[cfg(target_os = "macos")]
fn read_quarantine_xattr(path: &Path) -> Option<Vec<u8>> {
    const QUARANTINE: &str = "com.apple.quarantine";
    let mut buf = vec![0u8; 4096];
    match rustix::fs::getxattr(path, QUARANTINE, &mut buf) {
        Ok(len) if len > 0 => {
            buf.truncate(len);
            Some(buf)
        }
        _ => None,
    }
}

#[cfg(not(target_os = "macos"))]
fn read_quarantine_xattr(_path: &Path) -> Option<Vec<u8>> {
    None
}

#[cfg(target_os = "macos")]
fn write_quarantine_xattr(path: &Path, value: &[u8]) -> io::Result<()> {
    const QUARANTINE: &str = "com.apple.quarantine";
    rustix::fs::setxattr(path, QUARANTINE, value, rustix::fs::XattrFlags::empty())
        .map_err(|e| io::Error::from_raw_os_error(e.raw_os_error()))
}

#[cfg(not(target_os = "macos"))]
fn write_quarantine_xattr(_path: &Path, _value: &[u8]) -> io::Result<()> {
    Ok(())
}

fn decode_pinned_state(
    state: &NativeDeviceState,
) -> Result<(PackageIdentityEnvelope, &[u8]), PackageInstallError> {
    let (expected, raw) = PackageIdentityEnvelope::decode_with_raw_state(state.payload())
        .map_err(|_| PackageInstallError::InvalidManifest("malformed package identity envelope"))?;
    let type_id = state.type_id();
    let state_type = type_id
        .as_str()
        .map_err(|_| PackageInstallError::InvalidManifest("invalid state type_id"))?;
    if state_type != expected.type_id || state.state_version() != expected.state_version {
        return Err(PackageInstallError::InvalidManifest(
            "state metadata disagrees with pinned package identity envelope",
        ));
    }

    Ok((expected, raw))
}

/// RAII guard for the package catalog advisory lock file that explicitly unlocks
/// on drop instead of relying solely on descriptor close timing.
struct CatalogLockGuard {
    file: File,
}

impl Drop for CatalogLockGuard {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Control-side immutable device package installer and catalog.
pub struct DevicePackageCatalog {
    root: PathBuf,
}

impl DevicePackageCatalog {
    /// Open the package library directory, acquire the installer lock, and
    /// recover from any interrupted staging directories without harming
    /// committed generations or unrelated user files.
    pub fn open_and_recover(root: impl AsRef<Path>) -> Result<Self, PackageInstallError> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("staging"))?;
        fs::create_dir_all(root.join("generations"))?;
        let catalog = Self { root };
        let _lock = catalog.lock_exclusive()?;
        catalog.clean_abandoned_stages()?;
        let _ = catalog.read_catalog_unlocked()?;
        Ok(catalog)
    }

    /// Return the library root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// List all committed installed package generations from disk, including
    /// pending-removal generations still pinned by live owners.
    pub fn list(&self) -> Result<Vec<InstalledPackageRecord>, PackageInstallError> {
        let _lock = self.lock_shared()?;
        let file = self.read_catalog_unlocked()?;
        Ok(file.packages)
    }

    /// List generations eligible for browser discovery and new insertions
    /// (excludes `removal_pending` and `quarantined` generations) (`#2996`).
    pub fn list_discoverable(&self) -> Result<Vec<InstalledPackageRecord>, PackageInstallError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|rec| !rec.removal_pending && !rec.quarantined)
            .collect())
    }

    /// Select the active default generation for new device insertions of
    /// `type_id` (`#2996`). Honors explicit user-pinned defaults (including
    /// older/custom generations) and otherwise picks the highest discoverable
    /// version without ever downgrading silently.
    pub fn default_generation_for(
        &self,
        type_id: &str,
    ) -> Result<Option<InstalledPackageRecord>, PackageInstallError> {
        let _lock = self.lock_shared()?;
        let mut catalog = self.read_catalog_unlocked()?;
        Ok(catalog
            .default_index(type_id)
            .map(|index| catalog.packages.swap_remove(index)))
    }

    /// Explicitly pin the default generation for new insertions of `type_id`.
    /// Refuses unrequested downgrades unless `allow_downgrade` is `true`, and
    /// refuses quarantined or pending-removal generations (`#2996`).
    pub fn select_default_generation(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
        allow_downgrade: bool,
    ) -> Result<InstalledPackageRecord, PackageInstallError> {
        let _lock = self.lock_exclusive()?;
        let mut catalog = self.read_catalog_unlocked()?;
        let current_ver = catalog.default_index(type_id).map(|index| {
            let current = &catalog.packages[index];
            (
                current.package_major,
                current.package_minor,
                current.package_patch,
            )
        });
        let Some(target) = catalog
            .packages
            .iter()
            .find(|r| {
                r.type_id == type_id
                    && (r.package_major, r.package_minor, r.package_patch) == version
            })
            .cloned()
        else {
            return Err(PackageInstallError::InvalidManifest(
                "selected default generation is not installed",
            ));
        };
        if target.quarantined || target.removal_pending {
            return Err(PackageInstallError::UntrustedProvenance(
                "cannot select quarantined or pending-removal generation as default",
            ));
        }
        if let Some(cur) = current_ver
            && version < cur
            && !allow_downgrade
        {
            return Err(PackageInstallError::InvalidManifest(
                "unrequested default downgrade refused",
            ));
        }
        catalog
            .selected_defaults
            .insert(type_id.to_owned(), target.package_sha256.clone());
        self.write_catalog_atomic_unlocked(&catalog)?;
        Ok(target)
    }

    /// Hide a generation from future discovery and mark it pending removal
    /// without deleting its immutable directory while live instances, tails,
    /// Undo history, or active exports still hold references (`#2996`).
    pub fn request_uninstall(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
    ) -> Result<bool, PackageInstallError> {
        let _lock = self.lock_exclusive()?;
        let mut catalog = self.read_catalog_unlocked()?;
        let Some(entry) = catalog.packages.iter_mut().find(|r| {
            r.type_id == type_id && (r.package_major, r.package_minor, r.package_patch) == version
        }) else {
            return Ok(false);
        };
        entry.removal_pending = true;
        let sha = entry.package_sha256.clone();
        if catalog.selected_defaults.get(type_id) == Some(&sha) {
            catalog.selected_defaults.remove(type_id);
        }
        self.write_catalog_atomic_unlocked(&catalog)?;
        Ok(true)
    }

    /// Reclaim pending-removal generations on control ONLY once every active
    /// host owner (playback, prepared candidates, tails, Undo history, active
    /// exports) reports quiescence (`is_generation_in_use(rec) == false`) (`#2996`).
    pub fn reclaim_pending_removals(
        &self,
        is_generation_in_use: impl Fn(&InstalledPackageRecord) -> bool,
    ) -> Result<usize, PackageInstallError> {
        let _lock = self.lock_exclusive()?;
        let mut catalog = self.read_catalog_unlocked()?;
        let mut to_delete = Vec::new();
        let mut kept = Vec::with_capacity(catalog.packages.len());
        for rec in catalog.packages {
            if rec.removal_pending && !is_generation_in_use(&rec) {
                to_delete.push(rec);
            } else {
                kept.push(rec);
            }
        }
        if to_delete.is_empty() {
            return Ok(0);
        }
        // Pending generations are already hidden. Keep their catalog records
        // until removal succeeds so a transient filesystem error can be retried.
        for rec in &to_delete {
            let dir = self.root.join(&rec.generation_rel_dir);
            if let Err(error) = fs::remove_dir_all(dir)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(PackageInstallError::Io(error));
            }
        }
        catalog.packages = kept;
        self.write_catalog_atomic_unlocked(&catalog)?;
        Ok(to_delete.len())
    }

    /// Verify every on-disk file in an installed generation against its
    /// declared manifest SHA-256 digests (`#2996`). If tampering or corruption
    /// is detected, atomically quarantines the generation so persisted project
    /// states enter state-preserving recovery instead of loading tampered code.
    pub fn verify_generation_integrity(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
    ) -> Result<(), PackageInstallError> {
        let _lock = self.lock_exclusive()?;
        let mut catalog = self.read_catalog_unlocked()?;
        let Some(idx) = catalog.packages.iter().position(|r| {
            r.type_id == type_id && (r.package_major, r.package_minor, r.package_patch) == version
        }) else {
            return Err(PackageInstallError::InvalidManifest(
                "generation not installed",
            ));
        };
        let gen_dir = self.root.join(&catalog.packages[idx].generation_rel_dir);
        let mut tampered_path: Option<String> = None;
        for (rel, expected_sha) in &catalog.packages[idx].manifest.content_digests {
            let full = gen_dir.join(rel);
            let Ok(bytes) = fs::read(&full) else {
                tampered_path = Some(rel.clone());
                break;
            };
            if &sha256_hex(&bytes) != expected_sha {
                tampered_path = Some(rel.clone());
                break;
            }
        }
        if let Some(bad_path) = tampered_path {
            catalog.packages[idx].quarantined = true;
            self.write_catalog_atomic_unlocked(&catalog)?;
            return Err(PackageInstallError::DigestMismatch(bad_path));
        }
        Ok(())
    }

    /// Look up an exact installed package generation by type ID and version.
    pub fn find_exact(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
    ) -> Result<Option<InstalledPackageRecord>, PackageInstallError> {
        let all = self.list()?;
        Ok(all.into_iter().find(|rec| {
            rec.type_id == type_id
                && (rec.package_major, rec.package_minor, rec.package_patch) == version
        }))
    }

    /// Update quarantine state on an installed generation atomically (e.g., when
    /// tampering or OS quarantine policy blocks execution while preserving state).
    pub fn set_quarantined(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
        quarantined: bool,
    ) -> Result<bool, PackageInstallError> {
        let _lock = self.lock_exclusive()?;
        let mut catalog = self.read_catalog_unlocked()?;
        let Some(entry) = catalog.packages.iter_mut().find(|rec| {
            rec.type_id == type_id
                && (rec.package_major, rec.package_minor, rec.package_patch) == version
        }) else {
            return Ok(false);
        };
        entry.quarantined = quarantined;
        self.write_catalog_atomic_unlocked(&catalog)?;
        Ok(true)
    }

    /// Deterministically resolve a persisted `NativeDeviceState` against the
    /// installed catalog by exact `(publisher, type_id, version, state_version,
    /// abi_version, package_sha256)` without loading or executing module code
    /// and without silent latest-version substitution (`#2993`).
    pub fn resolve_exact_state(
        &self,
        state: &NativeDeviceState,
    ) -> Result<PackageResolution, PackageInstallError> {
        let (expected, _) = decode_pinned_state(state)?;
        let all = self.list()?;
        let matching_type: Vec<InstalledPackageRecord> = all
            .into_iter()
            .filter(|rec| rec.type_id == expected.type_id)
            .collect();
        if matching_type.is_empty() {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::Missing { expected },
            ));
        }
        if let Some(mismatch) = matching_type
            .iter()
            .find(|rec| rec.publisher_id != expected.publisher_id)
        {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::PublisherMismatch {
                    expected,
                    installed_publisher: mismatch.publisher_id.clone(),
                },
            ));
        }
        let expected_ver = (
            expected.package_major,
            expected.package_minor,
            expected.package_patch,
        );
        let Some(exact_ver) = matching_type
            .iter()
            .find(|rec| (rec.package_major, rec.package_minor, rec.package_patch) == expected_ver)
        else {
            let installed_versions = matching_type
                .iter()
                .map(|r| (r.package_major, r.package_minor, r.package_patch))
                .collect();
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::VersionAbsent {
                    expected,
                    installed_versions,
                },
            ));
        };
        if exact_ver.abi_version != expected.abi_version {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::IncompatibleAbi {
                    expected,
                    installed_abi: exact_ver.abi_version,
                },
            ));
        }
        if exact_ver.state_version != expected.state_version {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::IncompatibleStateVersion {
                    expected,
                    installed_state_version: exact_ver.state_version,
                },
            ));
        }
        let expected_hex = sha256_bytes_to_hex(&expected.package_sha256);
        if exact_ver.package_sha256 != expected_hex {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::HashConflict {
                    expected,
                    installed_sha256: exact_ver.package_sha256.clone(),
                },
            ));
        }
        if exact_ver.quarantined {
            return Ok(PackageResolution::Unavailable(
                UnavailablePackageReason::Quarantined {
                    expected,
                    record: Box::new(exact_ver.clone()),
                },
            ));
        }
        Ok(PackageResolution::Available(Box::new(exact_ver.clone())))
    }

    /// Explicitly upgrade or rebind a pinned `NativeDeviceState` to a
    /// compatible installed generation (`#2993`). Refuses quarantined targets,
    /// publisher/type/ABI/state-version mismatches, and unrequested downgrades.
    /// Preserves raw device state bytes, asset references, and host metadata.
    pub fn rebind_compatible_state(
        &self,
        state: &NativeDeviceState,
        target: &InstalledPackageRecord,
        allow_downgrade: bool,
    ) -> Result<NativeDeviceState, PackageInstallError> {
        let version = (
            target.package_major,
            target.package_minor,
            target.package_patch,
        );
        let installed = self
            .find_exact(&target.type_id, version)?
            .filter(|record| record.package_sha256 == target.package_sha256)
            .ok_or(PackageInstallError::InvalidManifest(
                "selected rebind generation is no longer installed",
            ))?;
        if installed.removal_pending {
            return Err(PackageInstallError::InvalidManifest(
                "selected rebind generation is pending removal",
            ));
        }
        let target = &installed;
        if target.quarantined {
            return Err(PackageInstallError::UntrustedProvenance(
                "cannot rebind to a quarantined package generation",
            ));
        }
        let (expected, raw_inner) = decode_pinned_state(state)?;
        if target.type_id != expected.type_id {
            return Err(PackageInstallError::InvalidManifest(
                "cannot rebind to a different device type_id",
            ));
        }
        if target.publisher_id != expected.publisher_id {
            return Err(PackageInstallError::PublisherTakeover {
                type_id: target.type_id.clone(),
                existing_publisher: expected.publisher_id,
                candidate_publisher: target.publisher_id.clone(),
            });
        }
        if target.abi_version != expected.abi_version
            || target.state_version != expected.state_version
        {
            return Err(PackageInstallError::InvalidManifest(
                "target generation ABI or state_version is incompatible for rebind",
            ));
        }
        let from_ver = (
            expected.package_major,
            expected.package_minor,
            expected.package_patch,
        );
        let to_ver = (
            target.package_major,
            target.package_minor,
            target.package_patch,
        );
        if to_ver < from_ver && !allow_downgrade {
            return Err(PackageInstallError::InvalidManifest(
                "unrequested package downgrade refused",
            ));
        }
        let sha = decode_sha256_hex(&target.package_sha256)?;
        let rebound_env = PackageIdentityEnvelope {
            publisher_id: target.publisher_id.clone(),
            type_id: target.type_id.clone(),
            package_major: target.package_major,
            package_minor: target.package_minor,
            package_patch: target.package_patch,
            state_version: target.state_version,
            abi_version: target.abi_version,
            ui_version: target.ui_version,
            package_sha256: sha,
        };
        let payload = rebound_env
            .encode_with_raw_state(raw_inner)
            .map_err(|_| PackageInstallError::InvalidManifest("failed to encode rebound state"))?;
        let rebound = NativeDeviceState::new(state.type_id(), target.state_version, payload)
            .and_then(|s| s.with_host_metadata_from(state))
            .map_err(|_| {
                PackageInstallError::InvalidManifest("failed to construct rebound state")
            })?;
        Ok(rebound)
    }

    /// Atomically validate and install a `.hexdevice` archive file into an
    /// immutable generation directory and commit it to `catalog.json`.
    pub fn install_file(
        &self,
        archive_path: &Path,
        policy: &AdmissionPolicy,
        cancel: Option<&AtomicBool>,
    ) -> Result<InstallOutcome, PackageInstallError> {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(PackageInstallError::Cancelled);
        }
        let quarantine = read_quarantine_xattr(archive_path);
        let meta = fs::metadata(archive_path)?;
        if meta.len() as usize > MAX_ARCHIVE_BYTES {
            return Err(PackageInstallError::LimitExceeded(
                "archive file exceeds MAX_ARCHIVE_BYTES",
            ));
        }
        let archive_bytes = fs::read(archive_path)?;
        self.install_bytes_with_quarantine(
            &archive_bytes,
            PackageOrigin::User,
            quarantine.as_deref(),
            policy,
            cancel,
        )
    }

    /// Atomically validate and install raw `.hexdevice` archive bytes as a
    /// user-installed generation.
    pub fn install_bytes(
        &self,
        archive_bytes: &[u8],
        policy: &AdmissionPolicy,
        cancel: Option<&AtomicBool>,
    ) -> Result<InstallOutcome, PackageInstallError> {
        self.install_bytes_with_origin(archive_bytes, PackageOrigin::User, None, policy, cancel)
    }

    /// Atomically validate and install raw `.hexdevice` archive bytes with an
    /// explicit [`PackageOrigin`] (`Factory` vs `User`) (`#2996`).
    pub fn install_bytes_with_origin(
        &self,
        archive_bytes: &[u8],
        origin: PackageOrigin,
        quarantine_xattr: Option<&[u8]>,
        policy: &AdmissionPolicy,
        cancel: Option<&AtomicBool>,
    ) -> Result<InstallOutcome, PackageInstallError> {
        self.install_bytes_with_quarantine(archive_bytes, origin, quarantine_xattr, policy, cancel)
    }

    fn install_bytes_with_quarantine(
        &self,
        archive_bytes: &[u8],
        origin: PackageOrigin,
        quarantine_xattr: Option<&[u8]>,
        policy: &AdmissionPolicy,
        cancel: Option<&AtomicBool>,
    ) -> Result<InstallOutcome, PackageInstallError> {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(PackageInstallError::Cancelled);
        }
        let parsed = parse_and_validate_archive(archive_bytes, policy)?;
        let _lock = self.lock_exclusive()?;
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(PackageInstallError::Cancelled);
        }

        let mut catalog = self.read_catalog_unlocked()?;

        // Check publisher ownership and idempotency / hash conflict rules.
        for existing in &mut catalog.packages {
            if existing.type_id == parsed.manifest.type_id {
                if existing.publisher_id != parsed.manifest.publisher_id {
                    return Err(PackageInstallError::PublisherTakeover {
                        type_id: parsed.manifest.type_id.clone(),
                        existing_publisher: existing.publisher_id.clone(),
                        candidate_publisher: parsed.manifest.publisher_id.clone(),
                    });
                }
                if (
                    existing.package_major,
                    existing.package_minor,
                    existing.package_patch,
                ) == parsed.manifest.version_tuple()
                {
                    if existing.package_sha256 == parsed.package_sha256 {
                        // Reinstalling a previously removal-pending generation with the
                        // exact same verified content restores discovery atomically.
                        if existing.removal_pending {
                            existing.removal_pending = false;
                            let restored = existing.clone();
                            self.write_catalog_atomic_unlocked(&catalog)?;
                            return Ok(InstallOutcome::Installed(restored));
                        }
                        return Ok(InstallOutcome::AlreadyInstalled(existing.clone()));
                    }
                    return Err(PackageInstallError::VersionHashConflict {
                        type_id: parsed.manifest.type_id.clone(),
                        version: parsed.manifest.version_tuple(),
                    });
                }
            }
        }

        let short_hash = &parsed.package_sha256[..16];
        let version_dir = format!(
            "{}.{}.{}-{short_hash}",
            parsed.manifest.package_major,
            parsed.manifest.package_minor,
            parsed.manifest.package_patch
        );
        let gen_rel = format!("generations/{}/{}", parsed.manifest.type_id, version_dir);
        let final_gen_dir = self.root.join(&gen_rel);
        let stage_dir = self
            .root
            .join("staging")
            .join(format!("stage-{}-{short_hash}", std::process::id()));
        if let Err(error) = fs::remove_dir_all(&stage_dir)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        fs::create_dir(&stage_dir)?;

        // Keep ownership of the staged payload until its generation is published.
        let staged = (|| -> Result<(), PackageInstallError> {
            for (rel_path, bytes) in &parsed.files {
                if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Err(PackageInstallError::Cancelled);
                }
                let dest = stage_dir.join(rel_path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest)?;
                file.write_all(bytes)?;
                file.sync_all()?;
                if let Some(q) = quarantine_xattr {
                    write_quarantine_xattr(&dest, q)?;
                }
            }
            if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(PackageInstallError::Cancelled);
            }
            if let Some(parent) = final_gen_dir.parent() {
                fs::create_dir_all(parent)?;
            }
            if final_gen_dir.try_exists()? {
                return Err(PackageInstallError::VersionHashConflict {
                    type_id: parsed.manifest.type_id.clone(),
                    version: parsed.manifest.version_tuple(),
                });
            }
            fs::rename(&stage_dir, &final_gen_dir)?;
            Ok(())
        })();
        if let Err(error) = staged {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(error);
        }

        let record = InstalledPackageRecord {
            type_id: parsed.manifest.type_id.clone(),
            publisher_id: parsed.manifest.publisher_id.clone(),
            package_major: parsed.manifest.package_major,
            package_minor: parsed.manifest.package_minor,
            package_patch: parsed.manifest.package_patch,
            state_version: parsed.manifest.state_version,
            abi_version: parsed.manifest.abi_version,
            ui_version: parsed.manifest.ui_version,
            package_sha256: parsed.package_sha256,
            generation_rel_dir: gen_rel,
            native_module_rel_path: parsed.manifest.native_module_path.clone(),
            quarantined: quarantine_xattr.is_some(),
            origin,
            removal_pending: false,
            manifest: parsed.manifest,
        };
        catalog.packages.push(record.clone());
        if let Err(err) = self.write_catalog_atomic_unlocked(&catalog) {
            // Roll back unreferenced generation dir if catalog commit failed.
            let _ = fs::remove_dir_all(&final_gen_dir);
            return Err(err);
        }

        Ok(InstallOutcome::Installed(record))
    }

    fn open_lock_file(&self) -> Result<File, PackageInstallError> {
        let lock_path = self.root.join(".installer.lock");
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            let fd = open(
                &lock_path,
                OFlags::CREATE | OFlags::RDWR | OFlags::NOFOLLOW,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|errno| std::io::Error::from_raw_os_error(errno.raw_os_error()))?;
            File::from(fd)
        };
        #[cfg(not(unix))]
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "package catalog lock path is not a regular file",
            )
            .into());
        }
        Ok(file)
    }

    fn lock_shared(&self) -> Result<CatalogLockGuard, PackageInstallError> {
        let file = self.open_lock_file()?;
        fs2::FileExt::try_lock_shared(&file)?;
        Ok(CatalogLockGuard { file })
    }

    fn lock_exclusive(&self) -> Result<CatalogLockGuard, PackageInstallError> {
        self.lock_exclusive_within(EXCLUSIVE_LOCK_TIMEOUT)
    }

    fn lock_exclusive_within(
        &self,
        timeout: Duration,
    ) -> Result<CatalogLockGuard, PackageInstallError> {
        let file = self.open_lock_file()?;
        // Bounded non-blocking acquisition with exponential backoff: lets brief
        // cooperating concurrent installs serialize cleanly without CPU-burning
        // busy-spins, while never hanging indefinitely on an abandoned/foreign lock.
        acquire_with_backoff(timeout, || fs2::FileExt::try_lock_exclusive(&file))?;
        Ok(CatalogLockGuard { file })
    }

    fn clean_abandoned_stages(&self) -> Result<(), PackageInstallError> {
        let staging = self.root.join("staging");
        if !staging.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let path = entry.path();
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("stage-"))
                && path.is_dir()
            {
                let _ = fs::remove_dir_all(&path);
            }
        }
        Ok(())
    }

    fn catalog_path(&self) -> PathBuf {
        self.root.join("catalog.json")
    }

    fn read_catalog_unlocked(&self) -> Result<CatalogFile, PackageInstallError> {
        let bytes = match fs::read(self.catalog_path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CatalogFile {
                    catalog_version: 1,
                    packages: Vec::new(),
                    selected_defaults: BTreeMap::new(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        let mut parsed: CatalogFile = serde_json::from_slice(&bytes)
            .map_err(|_| PackageInstallError::MalformedArchive("corrupt catalog.json"))?;
        if parsed.catalog_version != 1 {
            return Err(PackageInstallError::InvalidManifest(
                "unsupported catalog version",
            ));
        }
        // A missing generation can be left by interrupted reclamation. Preserve
        // the catalog on other failures so a later write cannot lose its record.
        for index in (0..parsed.packages.len()).rev() {
            let path = self.root.join(&parsed.packages[index].generation_rel_dir);
            match fs::metadata(path) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(PackageInstallError::InvalidManifest(
                        "installed generation is not a directory",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    parsed.packages.remove(index);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(parsed)
    }

    fn write_catalog_atomic_unlocked(
        &self,
        catalog: &CatalogFile,
    ) -> Result<(), PackageInstallError> {
        let bytes = serde_json::to_vec_pretty(catalog)
            .map_err(|_| PackageInstallError::MalformedArchive("catalog serialization failed"))?;
        let tmp_path = self
            .root
            .join(format!(".catalog-{}.tmp", std::process::id()));
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, self.catalog_path())?;
        Ok(())
    }
}

const EXCLUSIVE_LOCK_TIMEOUT: Duration = Duration::from_millis(100);
const LOCK_BACKOFF_INITIAL: Duration = Duration::from_micros(200);
const LOCK_BACKOFF_MAX: Duration = Duration::from_millis(5);

fn acquire_with_backoff(
    timeout: Duration,
    mut try_acquire: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut backoff = LOCK_BACKOFF_INITIAL;
    let wait_gate = (Mutex::new(()), Condvar::new());
    loop {
        match try_acquire() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(err);
                };
                if remaining.is_zero() {
                    return Err(err);
                }
                let wait = backoff.min(remaining);
                let guard = wait_gate.0.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = wait_gate.1.wait_timeout(guard, wait);
                backoff = backoff.saturating_mul(2).min(LOCK_BACKOFF_MAX);
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn exclusive_lock_contention_returns_promptly_when_released() {
        let dir = tempfile::tempdir().unwrap();
        let catalog = DevicePackageCatalog::open_and_recover(dir.path()).unwrap();
        let lock_path = dir.path().join(".installer.lock");

        let (held_tx, held_rx) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .unwrap();
            fs2::FileExt::try_lock_exclusive(&file).unwrap();
            held_tx.send(()).unwrap();
            let gate = (Mutex::new(()), Condvar::new());
            let guard = gate.0.lock().unwrap();
            let _ = gate.1.wait_timeout(guard, Duration::from_millis(5));
            fs2::FileExt::unlock(&file).unwrap();
        });

        held_rx.recv().unwrap();
        let started = Instant::now();
        let guard = catalog
            .lock_exclusive_within(Duration::from_millis(200))
            .expect("lock should be acquired once holder releases");
        let elapsed = started.elapsed();
        drop(guard);
        holder.join().unwrap();

        assert!(
            elapsed < Duration::from_millis(150),
            "lock acquisition took too long after release: {elapsed:?}"
        );
    }

    #[test]
    fn exclusive_lock_backoff_fails_cleanly_at_timeout_without_hot_spinning() {
        // 1. Exponential backoff parks rather than hot-spinning during contention.
        let mut attempts = 0usize;
        let started = Instant::now();
        let err = acquire_with_backoff(Duration::from_millis(20), || {
            attempts += 1;
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        })
        .unwrap_err();
        let elapsed = started.elapsed();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(
            elapsed >= Duration::from_millis(15),
            "backoff returned before timeout: {elapsed:?}"
        );
        assert!(
            (2..=24).contains(&attempts),
            "expected bounded backoff attempts instead of busy-spin, got {attempts}"
        );

        // 2. Non-WouldBlock errors propagate immediately on the first attempt.
        let mut non_retry_attempts = 0usize;
        let err = acquire_with_backoff(Duration::from_millis(50), || {
            non_retry_attempts += 1;
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(non_retry_attempts, 1);

        // 3. Zero timeout makes a single non-blocking attempt.
        let mut zero_attempts = 0usize;
        let err = acquire_with_backoff(Duration::ZERO, || {
            zero_attempts += 1;
            Err(io::Error::from(io::ErrorKind::WouldBlock))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(zero_attempts, 1);

        // 4. Real catalog lock times out cleanly with WouldBlock when held.
        let dir = tempfile::tempdir().unwrap();
        let catalog = DevicePackageCatalog::open_and_recover(dir.path()).unwrap();
        let lock_path = dir.path().join(".installer.lock");
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&holder).unwrap();

        let err = catalog
            .lock_exclusive_within(Duration::from_millis(15))
            .err()
            .unwrap();
        assert!(
            matches!(err, PackageInstallError::Io(ref io) if io.kind() == io::ErrorKind::WouldBlock),
            "expected WouldBlock on held catalog lock timeout, got {err:?}"
        );
        fs2::FileExt::unlock(&holder).unwrap();
    }
}
