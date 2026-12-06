//! Offline factory library bootstrap, upgrade, precedence, and explicit
//! restore/reinstall through the ordinary `.hexdevice` installer (`#3004`).
//!
//! # Purpose
//! Provision all eleven factory native devices (7 effects + 4 instruments)
//! from bundled offline `.hexdevice` archives through the exact same
//! [`DevicePackageCatalog`] atomic staging, validation, and admission pipeline
//! used for user-dropped packages — with zero network access and zero static
//! DSP or UI panel fallback.
//!
//! # Factory vs User Precedence Contract
//! 1. **Same-ID conflicting user content is never overwritten**: if the user
//!    has already installed a `PackageOrigin::User` generation with the same
//!    `(type_id, major.minor.patch)` and different digest, bootstrap records
//!    [`FactoryItemOutcome::PreservedUserConflict`] and leaves the user's
//!    package intact.
//! 2. **User-selected defaults are never downgraded or silently replaced**:
//!    upgrading the base app adds compatible newer `PackageOrigin::Factory`
//!    generations alongside existing generations without altering any
//!    `selected_defaults` pin or active open project references.
//! 3. **Idempotent startup & explicit offline restore**: repeated launches
//!    report [`FactoryItemOutcome::AlreadyInstalled`] with zero rewrites;
//!    [`FactoryBootstrapMode::ExplicitRestore`] verifies installed factory
//!    generations and reinstalls missing/damaged factory artifacts offline
//!    while still respecting conflicting user-origin packages.
//! 4. **Graceful fault isolation**: missing factory artifacts, corrupted
//!    archives, non-writable/read-only library directories, and cancelled
//!    initialization return structured lowercase diagnostics without force-
//!    quitting or corrupting existing catalog/project data.

use crate::device_packages::{
    AdmissionPolicy, DevicePackageCatalog, InstallOutcome, InstalledPackageRecord,
    PackageInstallError, PackageOrigin,
};
use hex_lattice_contract::package_abi::{DEVICE_KIND_AUDIO_EFFECT, DEVICE_KIND_INSTRUMENT};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Total number of bundled factory native devices (7 audio effects + 4 instruments).
pub const FACTORY_LIBRARY_DEVICE_COUNT: usize = 11;

/// Static package inventory metadata describing one offline factory `.hexdevice`
/// artifact. Carries identifiers/filenames only — never DSP code or UI state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FactoryPackageSpec {
    pub type_id: &'static str,
    pub display_name: &'static str,
    pub filename: &'static str,
    pub device_kind: u32,
}

/// Complete eleven-device offline factory inventory reconciled against the
/// current native catalog (`#3004`).
pub const FACTORY_LIBRARY_SPECS: [FactoryPackageSpec; FACTORY_LIBRARY_DEVICE_COUNT] = [
    FactoryPackageSpec {
        type_id: "hex.pkg.utility",
        display_name: "utility",
        filename: "hex.pkg.utility.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.saturator",
        display_name: "saturator",
        filename: "hex.pkg.saturator.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.compressor",
        display_name: "compressor",
        filename: "hex.pkg.compressor.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.gate",
        display_name: "gate",
        filename: "hex.pkg.gate.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.auto_pan",
        display_name: "auto pan",
        filename: "hex.pkg.auto_pan.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.eq",
        display_name: "eq",
        filename: "hex.pkg.eq.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.eq8",
        display_name: "eq8",
        filename: "hex.pkg.eq8.hexdevice",
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.sine",
        display_name: "sine",
        filename: "hex.pkg.sine.hexdevice",
        device_kind: DEVICE_KIND_INSTRUMENT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.operator",
        display_name: "vector",
        filename: "hex.pkg.operator.hexdevice",
        device_kind: DEVICE_KIND_INSTRUMENT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.fm4",
        display_name: "fm4",
        filename: "hex.pkg.fm4.hexdevice",
        device_kind: DEVICE_KIND_INSTRUMENT,
    },
    FactoryPackageSpec {
        type_id: "hex.pkg.sampler",
        display_name: "sampler",
        filename: "hex.pkg.sampler.hexdevice",
        device_kind: DEVICE_KIND_INSTRUMENT,
    },
];

/// Bootstrap intent distinguishing automatic startup/upgrade from explicit user
/// factory restore/reinstall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactoryBootstrapMode {
    StartupOrUpgrade,
    ExplicitRestore,
}

/// Per-device outcome reported by [`bootstrap_factory_library`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FactoryItemOutcome {
    Installed(InstalledPackageRecord),
    AlreadyInstalled(InstalledPackageRecord),
    Restored(InstalledPackageRecord),
    /// Existing `PackageOrigin::User` generation occupies the same `(type_id, version)`
    /// with different content; preserved without overwriting.
    PreservedUserConflict {
        type_id: String,
        reason: String,
    },
    MissingArtifact {
        type_id: String,
        filename: String,
    },
    Canceled {
        type_id: String,
    },
    Failed {
        type_id: String,
        reason: String,
    },
}

/// Deterministic summary of one offline factory library bootstrap/restore pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FactoryBootstrapReport {
    pub items: Vec<FactoryItemOutcome>,
    pub catalog_error: Option<String>,
}

impl FactoryBootstrapReport {
    pub fn installed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::Installed(_)))
            .count()
    }

    pub fn already_installed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::AlreadyInstalled(_)))
            .count()
    }

    pub fn restored_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::Restored(_)))
            .count()
    }

    pub fn preserved_user_conflicts(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::PreservedUserConflict { .. }))
            .count()
    }

    pub fn missing_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::MissingArtifact { .. }))
            .count()
    }

    pub fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::Failed { .. }))
            .count()
    }

    pub fn canceled_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i, FactoryItemOutcome::Canceled { .. }))
            .count()
    }

    /// Lowercase status summary suitable for Hex status banners and logs.
    pub fn summary_message(&self) -> String {
        if let Some(err) = self.catalog_error.as_deref() {
            return format!("factory library unavailable · {}", err.to_lowercase());
        }
        format!(
            "factory library · {} installed · {} existing · {} restored · {} user preserved · {} missing · {} failed",
            self.installed_count(),
            self.already_installed_count(),
            self.restored_count(),
            self.preserved_user_conflicts(),
            self.missing_count(),
            self.failed_count()
        )
    }
}

/// Stage, validate, and install all offline factory `.hexdevice` packages from
/// `factory_bundle_dir` into `library_root` using the exact same
/// [`DevicePackageCatalog`] atomic installer and [`AdmissionPolicy`] as user
/// drops. Never performs network I/O and never force-quits on library errors.
pub fn bootstrap_factory_library(
    library_root: &Path,
    factory_bundle_dir: &Path,
    policy: &AdmissionPolicy,
    mode: FactoryBootstrapMode,
    cancel: Option<&AtomicBool>,
) -> FactoryBootstrapReport {
    let catalog = match DevicePackageCatalog::open_and_recover(library_root) {
        Ok(cat) => cat,
        Err(err) => {
            return FactoryBootstrapReport {
                items: Vec::new(),
                catalog_error: Some(err.to_string().to_lowercase()),
            };
        }
    };

    let existing = catalog.list().unwrap_or_default();
    let mut report = FactoryBootstrapReport::default();

    for spec in FACTORY_LIBRARY_SPECS {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            report.items.push(FactoryItemOutcome::Canceled {
                type_id: spec.type_id.to_owned(),
            });
            continue;
        }
        let archive_path = factory_bundle_dir.join(spec.filename);
        let bytes = match crate::device_packages::read_regular_file_bounded(
            &archive_path,
            crate::device_packages::MAX_ARCHIVE_BYTES,
            "factory artifact",
            "factory artifact exceeds MAX_ARCHIVE_BYTES",
        ) {
            Ok(bytes) => bytes,
            Err(PackageInstallError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                report.items.push(FactoryItemOutcome::MissingArtifact {
                    type_id: spec.type_id.to_owned(),
                    filename: spec.filename.to_owned(),
                });
                continue;
            }
            Err(err) => {
                report.items.push(FactoryItemOutcome::Failed {
                    type_id: spec.type_id.to_owned(),
                    reason: format!("unable to read factory artifact: {err}").to_lowercase(),
                });
                continue;
            }
        };

        // Pre-validate archive structure, provenance, and declared identity
        // BEFORE uninstalling any existing generation or committing to catalog.
        match crate::device_packages::validate_archive_identity(&bytes, policy) {
            Ok((actual_type_id, actual_kind)) => {
                if actual_type_id != spec.type_id || actual_kind != spec.device_kind {
                    report.items.push(FactoryItemOutcome::Failed {
                        type_id: spec.type_id.to_owned(),
                        reason: format!(
                            "factory artifact identity mismatch: got {}",
                            actual_type_id.to_lowercase()
                        ),
                    });
                    continue;
                }
            }
            Err(err) => {
                report.items.push(FactoryItemOutcome::Failed {
                    type_id: spec.type_id.to_owned(),
                    reason: err.to_string().to_lowercase(),
                });
                continue;
            }
        }

        // In ExplicitRestore mode, if a matching factory generation is already
        // cataloged but damaged on disk, detect and restore ONLY that damaged
        // factory generation without disturbing unrelated pending-removal user
        // packages that may still be pinned by active playback/Undo/export.
        let mut had_damaged_factory = false;
        if mode == FactoryBootstrapMode::ExplicitRestore {
            for rec in existing
                .iter()
                .filter(|r| r.type_id == spec.type_id && r.origin == PackageOrigin::Factory)
            {
                let ver = (rec.package_major, rec.package_minor, rec.package_patch);
                if catalog
                    .verify_generation_integrity(&rec.type_id, ver)
                    .is_err()
                {
                    let _ = catalog.request_uninstall(&rec.type_id, ver);
                    let _ = catalog.reclaim_pending_removals(|candidate| {
                        !(candidate.origin == PackageOrigin::Factory
                            && candidate.type_id == rec.type_id
                            && (
                                candidate.package_major,
                                candidate.package_minor,
                                candidate.package_patch,
                            ) == ver)
                    });
                    had_damaged_factory = true;
                }
            }
        }

        match catalog.install_bytes_with_origin(
            &bytes,
            PackageOrigin::Factory,
            None,
            policy,
            cancel,
        ) {
            Ok(InstallOutcome::Installed(rec)) => {
                if rec.type_id != spec.type_id || rec.manifest.device_kind != spec.device_kind {
                    report.items.push(FactoryItemOutcome::Failed {
                        type_id: spec.type_id.to_owned(),
                        reason: format!(
                            "factory artifact identity mismatch: got {}",
                            rec.type_id.to_lowercase()
                        ),
                    });
                } else if had_damaged_factory {
                    report.items.push(FactoryItemOutcome::Restored(rec));
                } else {
                    report.items.push(FactoryItemOutcome::Installed(rec));
                }
            }
            Ok(InstallOutcome::AlreadyInstalled(rec)) => {
                report.items.push(FactoryItemOutcome::AlreadyInstalled(rec));
            }
            Err(PackageInstallError::VersionHashConflict { type_id, version }) => {
                let is_user_origin = catalog
                    .list()
                    .ok()
                    .and_then(|list| {
                        list.into_iter().find(|r| {
                            r.type_id == type_id
                                && (r.package_major, r.package_minor, r.package_patch) == version
                        })
                    })
                    .is_none_or(|r| r.origin == PackageOrigin::User);
                if is_user_origin {
                    report
                        .items
                        .push(FactoryItemOutcome::PreservedUserConflict {
                            type_id: spec.type_id.to_owned(),
                            reason: "user-installed package generation preserved".to_owned(),
                        });
                } else {
                    report.items.push(FactoryItemOutcome::Failed {
                        type_id: spec.type_id.to_owned(),
                        reason: format!(
                            "conflicting factory generation {}.{}.{} already installed",
                            version.0, version.1, version.2
                        ),
                    });
                }
            }
            Err(PackageInstallError::PublisherTakeover {
                type_id,
                existing_publisher,
                ..
            }) => {
                let is_user_origin = catalog
                    .list()
                    .ok()
                    .and_then(|list| list.into_iter().find(|r| r.type_id == type_id))
                    .is_some_and(|r| r.origin == PackageOrigin::User);
                if is_user_origin {
                    report
                        .items
                        .push(FactoryItemOutcome::PreservedUserConflict {
                            type_id: spec.type_id.to_owned(),
                            reason: format!(
                                "user-installed publisher '{}' preserved",
                                existing_publisher.to_lowercase()
                            ),
                        });
                } else {
                    report.items.push(FactoryItemOutcome::Failed {
                        type_id: spec.type_id.to_owned(),
                        reason: format!(
                            "publisher conflict with '{}'",
                            existing_publisher.to_lowercase()
                        ),
                    });
                }
            }
            Err(PackageInstallError::Cancelled) => {
                report.items.push(FactoryItemOutcome::Canceled {
                    type_id: spec.type_id.to_owned(),
                });
            }
            Err(err) => {
                report.items.push(FactoryItemOutcome::Failed {
                    type_id: spec.type_id.to_owned(),
                    reason: err.to_string().to_lowercase(),
                });
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device_packages::{
        ArchiveCompression, ArchiveEntryKind, PackageManifest, PackageProvenance,
        encode_hexdevice_archive, sha256_hex,
    };
    use hex_lattice_contract::package_abi::{
        CAP_AUDIO_EFFECT, CAP_PARAMETER_EVENTS, CAP_ZERO_LATENCY, PACKAGE_ABI_VERSION_V1,
    };
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "hex-factory-lib-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn dummy_native_slice(salt: u8) -> Vec<u8> {
        let mut bytes = match std::env::consts::OS {
            "macos" => vec![0xCF, 0xFA, 0xED, 0xFE],
            "linux" => vec![0x7F, b'E', b'L', b'F'],
            "windows" => vec![b'M', b'Z', 0x90, 0x00],
            _ => vec![0xCF, 0xFA, 0xED, 0xFE],
        };
        bytes.extend_from_slice(&[salt; 60]);
        bytes
    }

    fn make_archive(
        publisher: &str,
        type_id: &str,
        device_kind: u32,
        salt: u8,
        auth_sha256: &str,
    ) -> Vec<u8> {
        let native = dummy_native_slice(salt);
        let mut digests = BTreeMap::new();
        digests.insert("bin/device.dylib".to_owned(), sha256_hex(&native));
        let manifest = PackageManifest {
            schema_version: 1,
            publisher_id: publisher.to_owned(),
            type_id: type_id.to_owned(),
            display_name: "test".to_owned(),
            package_major: 1,
            package_minor: 0,
            package_patch: 0,
            state_version: 1,
            abi_version: PACKAGE_ABI_VERSION_V1,
            ui_version: 1,
            device_kind,
            capabilities: CAP_AUDIO_EFFECT | CAP_PARAMETER_EVENTS | CAP_ZERO_LATENCY,
            target_os: std::env::consts::OS.to_owned(),
            target_arch: std::env::consts::ARCH.to_owned(),
            min_os_version: "14.0".to_owned(),
            native_module_path: "bin/device.dylib".to_owned(),
            ui_schema_path: None,
            presets: Vec::new(),
            assets: Vec::new(),
            native_dependencies: Vec::new(),
            content_digests: digests,
            provenance: PackageProvenance::ReviewedDevelopmentTest {
                authorization_sha256: auth_sha256.to_owned(),
                reviewer_note: "factory library unit test".to_owned(),
            },
        };
        encode_hexdevice_archive(
            &manifest,
            &[(
                "bin/device.dylib",
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                native.len(),
                native.as_slice(),
            )],
        )
        .unwrap()
    }

    #[test]
    fn explicit_restore_preserves_unrelated_pending_removal_user_packages() {
        let tmp = TempDir::new("preserve_pending_user");
        let lib_root = tmp.0.join("lib");
        let bundle_dir = tmp.0.join("bundle");
        fs::create_dir_all(&bundle_dir).unwrap();

        let auth = sha256_hex(b"factory-restore-test-auth");
        let mut policy = AdmissionPolicy::host_default();
        policy.allow_reviewed_test("hex.factory", auth.clone());
        policy.allow_reviewed_test("user.vendor", auth.clone());

        let factory_utility = make_archive(
            "hex.factory",
            "hex.pkg.utility",
            DEVICE_KIND_AUDIO_EFFECT,
            11,
            &auth,
        );
        fs::write(
            bundle_dir.join("hex.pkg.utility.hexdevice"),
            &factory_utility,
        )
        .unwrap();

        let report = bootstrap_factory_library(
            &lib_root,
            &bundle_dir,
            &policy,
            FactoryBootstrapMode::StartupOrUpgrade,
            None,
        );
        assert!(report.catalog_error.is_none());
        assert!(matches!(
            report.items.iter().find(
                |i| matches!(i, FactoryItemOutcome::Installed(r) if r.type_id == "hex.pkg.utility")
            ),
            Some(FactoryItemOutcome::Installed(_))
        ));

        // Install an unrelated user package and mark it removal_pending (simulating
        // a package still pinned by live playback or Undo history).
        let catalog = DevicePackageCatalog::open_and_recover(&lib_root).unwrap();
        let user_archive = make_archive(
            "user.vendor",
            "user.pkg.custom_fx",
            DEVICE_KIND_AUDIO_EFFECT,
            22,
            &auth,
        );
        let InstallOutcome::Installed(user_rec) =
            catalog.install_bytes(&user_archive, &policy, None).unwrap()
        else {
            panic!("expected user install");
        };
        catalog
            .request_uninstall("user.pkg.custom_fx", (1, 0, 0))
            .unwrap();
        let user_gen_dir = lib_root.join(&user_rec.generation_rel_dir);
        assert!(user_gen_dir.is_dir());

        // Damage the factory utility binary on disk.
        let factory_rec = catalog
            .list()
            .unwrap()
            .into_iter()
            .find(|r| r.type_id == "hex.pkg.utility")
            .unwrap();
        let factory_bin = lib_root
            .join(&factory_rec.generation_rel_dir)
            .join(&factory_rec.native_module_rel_path);
        fs::write(&factory_bin, b"corrupted").unwrap();

        // ExplicitRestore must restore factory utility WITHOUT reclaiming the
        // unrelated pending-removal user package.
        let restore_report = bootstrap_factory_library(
            &lib_root,
            &bundle_dir,
            &policy,
            FactoryBootstrapMode::ExplicitRestore,
            None,
        );
        assert!(restore_report.catalog_error.is_none());
        assert!(matches!(
            restore_report.items.iter().find(
                |i| matches!(i, FactoryItemOutcome::Restored(r) if r.type_id == "hex.pkg.utility")
            ),
            Some(FactoryItemOutcome::Restored(_))
        ));
        assert!(
            user_gen_dir.is_dir(),
            "unrelated pending-removal user generation must not be deleted by factory restore"
        );
        let after = catalog.list().unwrap();
        assert!(
            after
                .iter()
                .any(|r| r.type_id == "user.pkg.custom_fx" && r.removal_pending),
            "unrelated pending-removal user catalog record must remain intact"
        );
    }

    #[test]
    fn mismatched_factory_archive_is_rejected_without_installing_into_catalog() {
        let tmp = TempDir::new("mismatch_no_install");
        let lib_root = tmp.0.join("lib");
        let bundle_dir = tmp.0.join("bundle");
        fs::create_dir_all(&bundle_dir).unwrap();

        let auth = sha256_hex(b"factory-mismatch-test-auth");
        let mut policy = AdmissionPolicy::host_default();
        policy.allow_reviewed_test("hex.factory", auth.clone());

        // Write a valid saturator archive under utility's filename.
        let wrong_archive = make_archive(
            "hex.factory",
            "hex.pkg.saturator",
            DEVICE_KIND_AUDIO_EFFECT,
            33,
            &auth,
        );
        fs::write(bundle_dir.join("hex.pkg.utility.hexdevice"), &wrong_archive).unwrap();

        let report = bootstrap_factory_library(
            &lib_root,
            &bundle_dir,
            &policy,
            FactoryBootstrapMode::StartupOrUpgrade,
            None,
        );
        assert!(report.catalog_error.is_none());
        assert!(matches!(
            report.items.iter().find(|i| matches!(
                i,
                FactoryItemOutcome::Failed { type_id, reason }
                    if type_id == "hex.pkg.utility" && reason.contains("identity mismatch")
            )),
            Some(FactoryItemOutcome::Failed { .. })
        ));

        let catalog = DevicePackageCatalog::open_and_recover(&lib_root).unwrap();
        assert!(
            catalog.list().unwrap().is_empty(),
            "mismatched factory archive must not be committed to catalog.json"
        );
    }
}
