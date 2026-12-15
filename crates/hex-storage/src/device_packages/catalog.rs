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
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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

mod activation;
pub use activation::{ApprovedModule, PackagePreset};
mod persistence;

pub use persistence::PendingDeviceInstall;
pub(crate) use persistence::read_regular_file_bounded;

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
        self.select_generation(type_id, version, allow_downgrade, None)
    }

    /// Pin exactly the release the user verified, even for an explicit rollback.
    /// Recheck the whole record under the write lock against replacement races.
    pub fn select_verified_generation(
        &self,
        record: &InstalledPackageRecord,
    ) -> Result<(), PackageInstallError> {
        self.select_generation(
            &record.type_id,
            record.manifest.version_tuple(),
            true,
            Some(record),
        )
        .map(|_| ())
    }

    fn select_generation(
        &self,
        type_id: &str,
        version: (u16, u16, u16),
        allow_downgrade: bool,
        expected: Option<&InstalledPackageRecord>,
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
                    && expected.is_none_or(|record| *r == record)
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
            super::archive::validate_generation_rel_dir(&rec.generation_rel_dir)?;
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
        super::archive::validate_generation_rel_dir(&catalog.packages[idx].generation_rel_dir)?;
        let gen_dir = self.root.join(&catalog.packages[idx].generation_rel_dir);
        let mut tampered_path: Option<String> = None;
        for (rel, expected_sha) in &catalog.packages[idx].manifest.content_digests {
            if super::archive::validate_relative_path(rel).is_err() {
                tampered_path = Some(rel.clone());
                break;
            }
            let full = gen_dir.join(rel);
            let Ok(bytes) = persistence::read_regular_file_bounded(
                &full,
                MAX_ARCHIVE_BYTES,
                "generation payload file",
                "generation payload file exceeds MAX_ARCHIVE_BYTES",
            ) else {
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
}

#[cfg(test)]
mod tests {
    use super::persistence::acquire_with_backoff;
    use super::*;
    use std::fs::OpenOptions;
    use std::sync::{Condvar, Mutex, mpsc};
    use std::time::{Duration, Instant};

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

    #[cfg(unix)]
    #[test]
    fn write_catalog_atomic_refuses_live_and_dangling_symlinks_without_modifying_targets() {
        use std::os::unix::fs::symlink;

        // 1. Live symlink at catalog.json is refused and its target bytes remain intact.
        let dir = tempfile::tempdir().unwrap();
        let catalog = DevicePackageCatalog::open_and_recover(dir.path()).unwrap();
        let outside = dir.path().join("outside-target.txt");
        fs::write(&outside, b"untouched-live-target").unwrap();
        let catalog_path = dir.path().join("catalog.json");
        symlink(&outside, &catalog_path).unwrap();

        let empty = CatalogFile {
            catalog_version: 1,
            packages: Vec::new(),
            selected_defaults: BTreeMap::new(),
        };
        let err = catalog.write_catalog_atomic_unlocked(&empty).unwrap_err();
        assert!(
            matches!(err, PackageInstallError::Io(ref io_err) if io_err.kind() == io::ErrorKind::InvalidInput),
            "expected InvalidInput for live catalog symlink, got {err:?}"
        );
        assert_eq!(fs::read(&outside).unwrap(), b"untouched-live-target");
        assert!(
            fs::symlink_metadata(&catalog_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // 2. Dangling symlink at catalog.json is also refused without creating the target.
        let dangling_dir = tempfile::tempdir().unwrap();
        let dangling_catalog = DevicePackageCatalog::open_and_recover(dangling_dir.path()).unwrap();
        let missing_target = dangling_dir.path().join("never-created.json");
        let dangling_path = dangling_dir.path().join("catalog.json");
        symlink(&missing_target, &dangling_path).unwrap();

        let err = dangling_catalog
            .write_catalog_atomic_unlocked(&empty)
            .unwrap_err();
        assert!(
            matches!(err, PackageInstallError::Io(ref io_err) if io_err.kind() == io::ErrorKind::InvalidInput),
            "expected InvalidInput for dangling catalog symlink, got {err:?}"
        );
        assert!(!missing_target.exists());
        assert!(
            fs::symlink_metadata(&dangling_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // 3. Symlink at a temp file path is refused via O_EXCL|O_NOFOLLOW without touching its target,
        //    and atomic catalog writes allocate a fresh unique temp file without disturbing it.
        let tmp_dir = tempfile::tempdir().unwrap();
        let tmp_catalog = DevicePackageCatalog::open_and_recover(tmp_dir.path()).unwrap();
        let tmp_target = tmp_dir.path().join("tmp-outside.txt");
        fs::write(&tmp_target, b"untouched-tmp-target").unwrap();
        let tmp_path = tmp_dir
            .path()
            .join(format!(".catalog-{}.tmp", std::process::id()));
        symlink(&tmp_target, &tmp_path).unwrap();

        let err = persistence::open_catalog_temp_file(&tmp_path).unwrap_err();
        assert!(
            matches!(
                err,
                PackageInstallError::Io(ref io_err)
                    if matches!(
                        io_err.kind(),
                        io::ErrorKind::AlreadyExists | io::ErrorKind::InvalidInput
                    )
            ),
            "expected AlreadyExists/InvalidInput for symlinked temp file, got {err:?}"
        );
        assert_eq!(fs::read(&tmp_target).unwrap(), b"untouched-tmp-target");

        // 4. FIFO at the staging path never blocks open_catalog_temp_file (O_NONBLOCK|O_EXCL)
        //    and does not block atomic catalog writes.
        let fifo_path = tmp_dir.path().join("catalog-staging.fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo_path)
            .status()
            .unwrap();
        assert!(status.success(), "mkfifo failed");
        let fifo_err = persistence::open_catalog_temp_file(&fifo_path).unwrap_err();
        assert!(
            matches!(
                fifo_err,
                PackageInstallError::Io(ref io_err)
                    if io_err.kind() == io::ErrorKind::AlreadyExists
            ),
            "expected AlreadyExists immediately for FIFO temp path, got {fifo_err:?}"
        );
        tmp_catalog.write_catalog_atomic_unlocked(&empty).unwrap();
        assert_eq!(fs::read(&tmp_target).unwrap(), b"untouched-tmp-target");
        assert!(tmp_dir.path().join("catalog.json").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn clean_abandoned_stages_ignores_symlinks_and_removes_real_stages() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_sentinel = outside.path().join("keep.txt");
        fs::write(&outside_sentinel, b"do-not-delete").unwrap();

        let catalog = DevicePackageCatalog::open_and_recover(dir.path()).unwrap();
        let staging = dir.path().join("staging");
        fs::create_dir_all(staging.join("stage-real")).unwrap();
        fs::write(staging.join("stage-real/junk"), b"stale").unwrap();
        symlink(outside.path(), staging.join("stage-symlink")).unwrap();

        catalog.clean_abandoned_stages().unwrap();

        assert!(
            !staging.join("stage-real").exists(),
            "real abandoned stage directory must be removed"
        );
        assert!(
            fs::symlink_metadata(staging.join("stage-symlink")).is_ok(),
            "symlinked stage entry must not be traversed or removed"
        );
        assert_eq!(
            fs::read(&outside_sentinel).unwrap(),
            b"do-not-delete",
            "symlink target directory contents must remain untouched"
        );

        // Symlinked staging root itself must also be ignored safely.
        let dir2 = tempfile::tempdir().unwrap();
        let catalog2 = DevicePackageCatalog::open_and_recover(dir2.path()).unwrap();
        let _ = fs::remove_dir(dir2.path().join("staging"));
        let outside_staging = tempfile::tempdir().unwrap();
        fs::create_dir_all(outside_staging.path().join("stage-outside")).unwrap();
        symlink(outside_staging.path(), dir2.path().join("staging")).unwrap();

        catalog2.clean_abandoned_stages().unwrap();
        assert!(
            outside_staging.path().join("stage-outside").is_dir(),
            "symlinked staging root must not be entered"
        );
    }
}
