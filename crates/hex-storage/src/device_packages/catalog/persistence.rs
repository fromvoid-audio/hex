//! Package installation staging, locking, quarantine xattrs, and durable atomic catalog persistence.

use super::*;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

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

impl DevicePackageCatalog {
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

    pub(super) fn lock_shared(&self) -> Result<CatalogLockGuard, PackageInstallError> {
        let file = self.open_lock_file()?;
        fs2::FileExt::try_lock_shared(&file)?;
        Ok(CatalogLockGuard { file })
    }

    pub(super) fn lock_exclusive(&self) -> Result<CatalogLockGuard, PackageInstallError> {
        self.lock_exclusive_within(EXCLUSIVE_LOCK_TIMEOUT)
    }

    pub(super) fn lock_exclusive_within(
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

    pub(super) fn clean_abandoned_stages(&self) -> Result<(), PackageInstallError> {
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

    pub(super) fn read_catalog_unlocked(&self) -> Result<CatalogFile, PackageInstallError> {
        let catalog_path = self.catalog_path();
        match fs::symlink_metadata(&catalog_path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "package catalog path must not be a symlink",
                )
                .into());
            }
            Ok(metadata) if !metadata.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "package catalog path is not a regular file",
                )
                .into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CatalogFile {
                    catalog_version: 1,
                    packages: Vec::new(),
                    selected_defaults: BTreeMap::new(),
                });
            }
            Err(error) => return Err(error.into()),
        }
        let bytes = match fs::read(&catalog_path) {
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

    pub(super) fn write_catalog_atomic_unlocked(
        &self,
        catalog: &CatalogFile,
    ) -> Result<(), PackageInstallError> {
        let catalog_path = self.catalog_path();
        reject_symlink_or_non_file(&catalog_path, "package catalog path")?;
        let bytes = serde_json::to_vec_pretty(catalog)
            .map_err(|_| PackageInstallError::MalformedArchive("catalog serialization failed"))?;
        let tmp_path = self
            .root
            .join(format!(".catalog-{}.tmp", std::process::id()));
        let mut file = open_catalog_temp_file(&tmp_path)?;
        if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(error.into());
        }
        drop(file);
        if let Err(error) = reject_symlink_or_non_file(&catalog_path, "package catalog path") {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }
        if let Err(error) = fs::rename(&tmp_path, &catalog_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(error.into());
        }
        sync_directory(&self.root)?;
        Ok(())
    }
}

fn reject_symlink_or_non_file(path: &Path, label: &str) -> Result<(), PackageInstallError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must not be a symlink"),
        )
        .into()),
        Ok(metadata) if !metadata.is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} is not a regular file"),
        )
        .into()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn open_catalog_temp_file(tmp_path: &Path) -> Result<File, PackageInstallError> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            tmp_path,
            OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::NOFOLLOW,
            Mode::from_raw_mode(0o600),
        )
        .map_err(|errno| {
            if errno == rustix::io::Errno::LOOP {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "package catalog temp path must not be a symlink",
                )
            } else {
                io::Error::from_raw_os_error(errno.raw_os_error())
            }
        })?;
        File::from(fd)
    };
    #[cfg(not(unix))]
    let file = {
        reject_symlink_or_non_file(tmp_path, "package catalog temp path")?;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(tmp_path)?
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "package catalog temp path is not a regular file",
        )
        .into());
    }
    Ok(file)
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

const EXCLUSIVE_LOCK_TIMEOUT: Duration = Duration::from_millis(350);
const LOCK_BACKOFF_INITIAL: Duration = Duration::from_micros(200);
const LOCK_BACKOFF_MAX: Duration = Duration::from_millis(5);

pub(super) fn acquire_with_backoff(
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
