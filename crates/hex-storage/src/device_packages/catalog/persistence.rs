//! Package installation staging, locking, quarantine xattrs, and durable atomic catalog persistence.

use super::super::archive::{validate_generation_rel_dir, validate_relative_path};
use super::*;
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::sync::atomic::AtomicU64;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

const MAX_CATALOG_BYTES: usize = 16 * 1024 * 1024;

#[cfg(target_os = "macos")]
pub(super) fn read_quarantine_xattr_fd(file: &File) -> Option<Vec<u8>> {
    const QUARANTINE: &str = "com.apple.quarantine";
    let mut buf = vec![0u8; 4096];
    match rustix::fs::fgetxattr(file, QUARANTINE, &mut buf) {
        Ok(len) if len > 0 => {
            buf.truncate(len);
            Some(buf)
        }
        _ => None,
    }
}

#[cfg(not(target_os = "macos"))]
pub(super) fn read_quarantine_xattr_fd(_file: &File) -> Option<Vec<u8>> {
    None
}

#[cfg(target_os = "macos")]
fn write_quarantine_xattr_fd(file: &File, value: &[u8]) -> io::Result<()> {
    const QUARANTINE: &str = "com.apple.quarantine";
    rustix::fs::fsetxattr(file, QUARANTINE, value, rustix::fs::XattrFlags::empty())
        .map_err(|e| io::Error::from_raw_os_error(e.raw_os_error()))
}

#[cfg(not(target_os = "macos"))]
fn write_quarantine_xattr_fd(_file: &File, _value: &[u8]) -> io::Result<()> {
    Ok(())
}

/// Open a regular file without following symlinks or blocking on FIFOs.
pub(crate) fn open_regular_file_nofollow(
    path: &Path,
    label: &str,
) -> Result<File, PackageInstallError> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let fd = crate::files::retry_eintr(|| {
            open(
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
        })
        .map_err(|errno| {
            if errno == rustix::io::Errno::LOOP {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{label} must not be a symlink"),
                )
            } else {
                io::Error::from_raw_os_error(errno.raw_os_error())
            }
        })?;
        File::from(fd)
    };
    #[cfg(not(unix))]
    let file = {
        reject_symlink_or_non_file(path, label)?;
        File::open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} is not a regular file"),
        )
        .into());
    }
    Ok(file)
}

/// Read up to `max_bytes` from an already-opened regular file handle, refusing
/// files that exceed `max_bytes` even if they grow concurrently.
pub(crate) fn read_open_file_bounded(
    file: &File,
    max_bytes: usize,
    limit_message: &'static str,
) -> Result<Vec<u8>, PackageInstallError> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "path is not a regular file").into(),
        );
    }
    if meta.len() > max_bytes as u64 {
        return Err(PackageInstallError::LimitExceeded(limit_message));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    let mut reader = file.take((max_bytes as u64).saturating_add(1));
    reader.read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(PackageInstallError::LimitExceeded(limit_message));
    }
    Ok(bytes)
}

/// Open and read a regular file bounded to `max_bytes` without following symlinks
/// or blocking on FIFOs.
pub(crate) fn read_regular_file_bounded(
    path: &Path,
    max_bytes: usize,
    label: &str,
    limit_message: &'static str,
) -> Result<Vec<u8>, PackageInstallError> {
    let file = open_regular_file_nofollow(path, label)?;
    read_open_file_bounded(&file, max_bytes, limit_message)
}

/// A self-signed release held inert until the user approves this exact snapshot.
/// The embedded public key proves integrity only. It never grants future trust.
pub struct PendingDeviceInstall {
    bytes: Vec<u8>,
    quarantine: Option<Vec<u8>>,
    publisher: String,
    key: String,
    type_id: String,
    version: (u16, u16, u16),
}

impl PendingDeviceInstall {
    pub fn inspect(path: &Path) -> Result<Self, PackageInstallError> {
        let file = open_regular_file_nofollow(path, "package archive path")?;
        let quarantine = read_quarantine_xattr_fd(&file);
        let bytes = read_open_file_bounded(&file, MAX_ARCHIVE_BYTES, "package too large")?;
        let header = super::super::archive::host_header(&bytes)?;
        let version = header.manifest.version_tuple();
        let super::super::PackageProvenance::SignedDistribution {
            publisher_key_id, ..
        } = header.manifest.provenance
        else {
            return Err(PackageInstallError::UntrustedProvenance(
                "only signed releases can be installed from the desktop",
            ));
        };
        let pending = Self {
            bytes,
            version,
            quarantine,
            publisher: header.manifest.publisher_id,
            key: publisher_key_id,
            type_id: header.manifest.type_id,
        };
        parse_and_validate_archive(&pending.bytes, &pending.policy())?;
        Ok(pending)
    }

    fn policy(&self) -> AdmissionPolicy {
        let mut policy = AdmissionPolicy::host_default();
        policy.allow_distribution_key(&self.publisher, &self.key);
        policy
    }

    pub fn version(&self) -> (u16, u16, u16) {
        self.version
    }

    pub fn publisher(&self) -> &str {
        &self.publisher
    }
    pub fn public_key(&self) -> &str {
        &self.key
    }
    pub fn type_id(&self) -> &str {
        &self.type_id
    }

    /// The caller must obtain explicit consent for the displayed publisher/key.
    pub fn install_approved(self, root: &Path) -> Result<InstallOutcome, PackageInstallError> {
        let catalog = DevicePackageCatalog::open_and_recover(root)?;
        let outcome = catalog.install_bytes_with_quarantine(
            &self.bytes,
            PackageOrigin::User,
            self.quarantine.as_deref(),
            &self.policy(),
            None,
        )?;
        let (InstallOutcome::Installed(record) | InstallOutcome::AlreadyInstalled(record)) =
            &outcome;
        let header = super::super::archive::host_header(&self.bytes)?;
        if record.manifest != header.manifest || record.package_sha256 != sha256_hex(&self.bytes) {
            return Err(PackageInstallError::InvalidManifest(
                "installed identity differs from approved snapshot",
            ));
        }
        if !record.quarantined && self.quarantine.is_none() {
            catalog.record_approval(record)?;
        }
        Ok(outcome)
    }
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
        // Pin one regular file descriptor so quarantine xattr inspection and
        // bounded payload reads observe the exact same inode without TOCTOU.
        let file = open_regular_file_nofollow(archive_path, "package archive path")?;
        let quarantine = read_quarantine_xattr_fd(&file);
        let archive_bytes = read_open_file_bounded(
            &file,
            MAX_ARCHIVE_BYTES,
            "archive file exceeds MAX_ARCHIVE_BYTES",
        )?;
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
        let mut renamed = false;
        let staged = (|| -> Result<(), PackageInstallError> {
            let mut dirs_to_sync = BTreeSet::new();
            dirs_to_sync.insert(stage_dir.clone());
            for (rel_path, bytes) in &parsed.files {
                if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                    return Err(PackageInstallError::Cancelled);
                }
                let dest = stage_dir.join(rel_path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                    dirs_to_sync.insert(parent.to_path_buf());
                }
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest)?;
                file.write_all(bytes)?;
                if let Some(q) = quarantine_xattr {
                    write_quarantine_xattr_fd(&file, q)?;
                }
                file.sync_all()?;
            }
            for dir in dirs_to_sync.iter().rev() {
                sync_directory(dir)?;
            }
            if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(PackageInstallError::Cancelled);
            }
            if let Some(parent) = final_gen_dir.parent() {
                fs::create_dir_all(parent)?;
            }
            match fs::symlink_metadata(&final_gen_dir) {
                Ok(_) => {
                    return Err(PackageInstallError::VersionHashConflict {
                        type_id: parsed.manifest.type_id.clone(),
                        version: parsed.manifest.version_tuple(),
                    });
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
            fs::rename(&stage_dir, &final_gen_dir)?;
            renamed = true;
            if let Some(parent) = final_gen_dir.parent() {
                sync_directory(parent)?;
            }
            sync_directory(&self.root.join("generations"))?;
            Ok(())
        })();
        if let Err(error) = staged {
            if renamed {
                let _ = fs::remove_dir_all(&final_gen_dir);
            } else {
                let _ = fs::remove_dir_all(&stage_dir);
            }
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
        self.commit_installed_generation_unlocked(&catalog, &final_gen_dir, sync_directory)?;

        Ok(InstallOutcome::Installed(record))
    }

    fn open_lock_file(&self) -> Result<File, PackageInstallError> {
        let lock_path = self.root.join(".installer.lock");
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags, open};
            let fd = crate::files::retry_eintr(|| {
                open(
                    &lock_path,
                    OFlags::CREATE
                        | OFlags::RDWR
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC
                        | OFlags::NONBLOCK,
                    Mode::from_raw_mode(0o600),
                )
            })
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
        // Match `lock_exclusive`'s bounded backoff so catalog readers wait briefly
        // for a cooperating concurrent install rather than failing immediately.
        acquire_with_backoff(EXCLUSIVE_LOCK_TIMEOUT, || {
            fs2::FileExt::try_lock_shared(&file)
        })?;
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
        match fs::symlink_metadata(&staging) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let is_stage_dir = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("stage-"))
                && entry.file_type()?.is_dir();
            if is_stage_dir {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        Ok(())
    }

    fn catalog_path(&self) -> PathBuf {
        self.root.join("catalog.json")
    }

    pub(super) fn read_catalog_unlocked(&self) -> Result<CatalogFile, PackageInstallError> {
        let catalog_path = self.catalog_path();
        let bytes = match read_regular_file_bounded(
            &catalog_path,
            MAX_CATALOG_BYTES,
            "package catalog path",
            "package catalog exceeds MAX_CATALOG_BYTES",
        ) {
            Ok(bytes) => bytes,
            Err(PackageInstallError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(CatalogFile {
                    catalog_version: 1,
                    packages: Vec::new(),
                    selected_defaults: BTreeMap::new(),
                });
            }
            Err(error) => return Err(error),
        };
        let mut parsed: CatalogFile = serde_json::from_slice(&bytes)
            .map_err(|_| PackageInstallError::MalformedArchive("corrupt catalog.json"))?;
        if parsed.catalog_version != 1 {
            return Err(PackageInstallError::InvalidManifest(
                "unsupported catalog version",
            ));
        }
        // Validate every persisted path before touching the filesystem so a
        // tampered catalog.json can never escape generations/ or traverse upward.
        for record in &parsed.packages {
            validate_generation_rel_dir(&record.generation_rel_dir)?;
            validate_relative_path(&record.native_module_rel_path)?;
            for rel in record.manifest.content_digests.keys() {
                validate_relative_path(rel)?;
            }
        }
        // A missing generation can be left by interrupted reclamation. Preserve
        // the catalog on other failures so a later write cannot lose its record.
        for index in (0..parsed.packages.len()).rev() {
            let path = self.root.join(&parsed.packages[index].generation_rel_dir);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(PackageInstallError::InvalidManifest(
                        "installed generation must not be a symlink",
                    ));
                }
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

    fn commit_installed_generation_unlocked(
        &self,
        catalog: &CatalogFile,
        final_gen_dir: &Path,
        sync_dir: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<(), PackageInstallError> {
        if let Err(err) = self.commit_catalog_rename_unlocked(catalog) {
            // Roll back unreferenced generation dir only when catalog.json did not commit.
            let _ = fs::remove_dir_all(final_gen_dir);
            return Err(err);
        }
        // `catalog.json` now references `final_gen_dir` on disk; preserve it even if
        // post-rename directory durability fails.
        sync_dir(&self.root)?;
        Ok(())
    }

    fn commit_catalog_rename_unlocked(
        &self,
        catalog: &CatalogFile,
    ) -> Result<(), PackageInstallError> {
        let catalog_path = self.catalog_path();
        reject_symlink_or_non_file(&catalog_path, "package catalog path")?;
        let bytes = serde_json::to_vec_pretty(catalog)
            .map_err(|_| PackageInstallError::MalformedArchive("catalog serialization failed"))?;
        let (tmp_path, mut file) = create_catalog_temp_file(&self.root)?;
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
        Ok(())
    }

    pub(super) fn write_catalog_atomic_unlocked(
        &self,
        catalog: &CatalogFile,
    ) -> Result<(), PackageInstallError> {
        self.commit_catalog_rename_unlocked(catalog)?;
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

fn create_catalog_temp_file(root: &Path) -> Result<(PathBuf, File), PackageInstallError> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = root.join(format!(".catalog-{pid}-{seq}.tmp"));
        match open_catalog_temp_file(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(PackageInstallError::Io(err)) if err.kind() == io::ErrorKind::AlreadyExists => {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique package catalog temp file",
    )
    .into())
}

pub(super) fn open_catalog_temp_file(tmp_path: &Path) -> Result<File, PackageInstallError> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        let fd = crate::files::retry_eintr(|| {
            open(
                tmp_path,
                OFlags::WRONLY
                    | OFlags::CREATE
                    | OFlags::EXCL
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )
        })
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
            .create_new(true)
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
    crate::files::sync_directory(path)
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

#[cfg(all(test, unix))]
mod lock_hardening_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn catalog_lock_fd_has_cloexec_and_rejects_symlink() {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "hex-pkg-lock-hardening-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let store = DevicePackageCatalog::open_and_recover(&dir).unwrap();
        let file = store.open_lock_file().unwrap();
        let flags = rustix::io::fcntl_getfd(&file).unwrap();
        assert!(
            flags.contains(rustix::io::FdFlags::CLOEXEC),
            "catalog lock fd must set FD_CLOEXEC"
        );
        drop(file);

        let lock_path = dir.join(".installer.lock");
        let target = dir.join("decoy");
        fs::write(&target, b"x").unwrap();
        fs::remove_file(&lock_path).unwrap();
        std::os::unix::fs::symlink(&target, &lock_path).unwrap();
        assert!(store.open_lock_file().is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn post_rename_sync_failure_preserves_committed_generation_dir() {
        static SEQ: AtomicU64 = AtomicU64::new(100);
        let dir = std::env::temp_dir().join(format!(
            "hex-pkg-sync-preserve-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let store = DevicePackageCatalog::open_and_recover(&dir).unwrap();
        let gen_dir = dir.join("generations/gen-test");
        fs::create_dir_all(&gen_dir).unwrap();
        fs::write(gen_dir.join("marker.txt"), b"committed").unwrap();

        let catalog = CatalogFile {
            catalog_version: 1,
            packages: Vec::new(),
            selected_defaults: BTreeMap::new(),
        };
        let err = store
            .commit_installed_generation_unlocked(&catalog, &gen_dir, |_| {
                Err(io::Error::other("simulated post-rename sync failure"))
            })
            .unwrap_err();
        assert!(matches!(err, PackageInstallError::Io(_)));
        assert!(
            gen_dir.is_dir(),
            "committed generation dir must not be deleted when post-rename sync_directory fails"
        );
        assert!(dir.join("catalog.json").is_file());

        // Pre-rename failure (catalog.json blocked by a symlink) still cleans up unreferenced gen_dir.
        let blocked_gen = dir.join("generations/gen-precommit-fail");
        fs::create_dir_all(&blocked_gen).unwrap();
        fs::remove_file(dir.join("catalog.json")).unwrap();
        std::os::unix::fs::symlink(dir.join("decoy"), dir.join("catalog.json")).unwrap();
        assert!(
            store
                .commit_installed_generation_unlocked(&catalog, &blocked_gen, |_| Ok(()))
                .is_err()
        );
        assert!(
            !blocked_gen.exists(),
            "pre-rename failure must still clean up the unreferenced generation dir"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_shared_waits_for_brief_exclusive_lock_with_backoff() {
        static SEQ: AtomicU64 = AtomicU64::new(200);
        let dir = std::env::temp_dir().join(format!(
            "hex-pkg-shared-backoff-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let store = DevicePackageCatalog::open_and_recover(&dir).unwrap();
        let exclusive = store.lock_exclusive().unwrap();
        let release = std::thread::spawn(move || {
            let gate = (Mutex::new(()), Condvar::new());
            let guard = gate.0.lock().unwrap();
            let _ = gate.1.wait_timeout(guard, Duration::from_millis(15));
            drop(exclusive);
        });
        let shared = store
            .lock_shared()
            .expect("lock_shared must wait for brief exclusive lock via backoff");
        drop(shared);
        release.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
