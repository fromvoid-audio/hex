use super::archive::decode_sha256_hex;
use super::*;
use hex_lattice_contract::package_abi::{
    CAP_AUDIO_EFFECT, CAP_PARAMETER_EVENTS, CAP_ZERO_LATENCY, DEVICE_KIND_AUDIO_EFFECT,
    PACKAGE_ABI_VERSION_V1, PackageIdentityEnvelope,
};
use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempLib(PathBuf);
impl TempLib {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "hex-devpkg-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempLib {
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

fn test_policy() -> (AdmissionPolicy, String) {
    let auth = sha256_hex(b"reviewed-test-fixture-token-v1");
    let mut policy = AdmissionPolicy::host_default();
    policy.allow_reviewed_test("hex.factory", auth.clone());
    (policy, auth)
}

pub(super) fn make_valid_archive(
    publisher: &str,
    type_id: &str,
    version: (u16, u16, u16),
    salt: u8,
    auth_sha256: &str,
) -> Vec<u8> {
    let native = dummy_native_slice(salt);
    let ui = br#"{"controls":["gain","balance"]}"#;
    let mut digests = BTreeMap::new();
    digests.insert("bin/device.dylib".to_owned(), sha256_hex(&native));
    digests.insert("ui/panel.json".to_owned(), sha256_hex(ui));
    let manifest = PackageManifest {
        schema_version: 1,
        publisher_id: publisher.to_owned(),
        type_id: type_id.to_owned(),
        display_name: "utility".to_owned(),
        package_major: version.0,
        package_minor: version.1,
        package_patch: version.2,
        state_version: 1,
        abi_version: PACKAGE_ABI_VERSION_V1,
        ui_version: 1,
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
        capabilities: CAP_AUDIO_EFFECT | CAP_PARAMETER_EVENTS | CAP_ZERO_LATENCY,
        target_os: std::env::consts::OS.to_owned(),
        target_arch: std::env::consts::ARCH.to_owned(),
        min_os_version: "14.0".to_owned(),
        native_module_path: "bin/device.dylib".to_owned(),
        ui_schema_path: Some("ui/panel.json".to_owned()),
        presets: Vec::new(),
        assets: Vec::new(),
        native_dependencies: Vec::new(),
        content_digests: digests,
        provenance: PackageProvenance::ReviewedDevelopmentTest {
            authorization_sha256: auth_sha256.to_owned(),
            reviewer_note: "offline test fixture".to_owned(),
        },
    };
    encode_hexdevice_archive(
        &manifest,
        &[
            (
                "bin/device.dylib",
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                native.len(),
                &native,
            ),
            (
                "ui/panel.json",
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                ui.len(),
                ui,
            ),
        ],
    )
    .unwrap()
}

#[test]
fn package_digest_text_accepts_hexadecimal_digits_only() {
    assert_eq!(decode_sha256_hex(&"aF".repeat(32)).unwrap(), [0xaf; 32]);
    assert!(
        matches!(
            decode_sha256_hex(&"+1".repeat(32)),
            Err(PackageInstallError::InvalidManifest(_))
        ),
        "numeric signs were accepted as digest digits"
    );
    assert!(decode_sha256_hex(&"ø".repeat(32)).is_err());
    assert!(decode_sha256_hex(&"0".repeat(63)).is_err());
}

#[test]
fn install_restart_idempotency_conflict_and_publisher_takeover() {
    let tmp = TempLib::new("lifecycle");
    let (mut policy, auth) = test_policy();
    let other_auth = sha256_hex(b"other-publisher-token");
    policy.allow_reviewed_test("evil.publisher", other_auth.clone());

    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let pkg = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 7, &auth);

    // First install succeeds.
    let installed = match catalog.install_bytes(&pkg, &policy, None).unwrap() {
        InstallOutcome::Installed(rec) => rec,
        other => panic!("expected Installed, got {other:?}"),
    };
    assert_eq!(installed.type_id, "hex.pkg.utility");
    assert!(
        tmp.0
            .join(&installed.generation_rel_dir)
            .join("bin/device.dylib")
            .is_file()
    );

    // Restart catalog finds exact package.
    let reopened = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let found = reopened
        .find_exact("hex.pkg.utility", (1, 0, 0))
        .unwrap()
        .expect("persisted across restart");
    assert_eq!(found.package_sha256, installed.package_sha256);

    // Same hash reinstall is idempotent.
    let second = reopened.install_bytes(&pkg, &policy, None).unwrap();
    assert_eq!(second, InstallOutcome::AlreadyInstalled(found));

    // Same ID & version with different hash refuses without harming prior install.
    let mutated = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 9, &auth);
    assert!(matches!(
        reopened.install_bytes(&mutated, &policy, None),
        Err(PackageInstallError::VersionHashConflict { .. })
    ));

    // Different publisher attempting takeover of same type_id refuses.
    let takeover = make_valid_archive(
        "evil.publisher",
        "hex.pkg.utility",
        (2, 0, 0),
        11,
        &other_auth,
    );
    assert!(matches!(
        reopened.install_bytes(&takeover, &policy, None),
        Err(PackageInstallError::PublisherTakeover { .. })
    ));
}

#[test]
fn rejects_traversal_symlinks_apfs_collisions_bombs_bad_exec_and_untrusted() {
    let tmp = TempLib::new("rejections");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let native = dummy_native_slice(1);

    // Untrusted provenance (strict default policy rejects dev/test fixture).
    let valid_pkg = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 1, &auth);
    assert!(matches!(
        catalog.install_bytes(&valid_pkg, &AdmissionPolicy::host_default(), None),
        Err(PackageInstallError::UntrustedProvenance(_))
    ));

    // Path traversal rejected.
    let mut digests = BTreeMap::new();
    digests.insert("../escape.dylib".to_owned(), sha256_hex(&native));
    let mut base_manifest = PackageManifest {
        schema_version: 1,
        publisher_id: "hex.factory".to_owned(),
        type_id: "hex.pkg.bad".to_owned(),
        display_name: "bad".to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: PACKAGE_ABI_VERSION_V1,
        ui_version: 1,
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
        capabilities: CAP_AUDIO_EFFECT,
        target_os: std::env::consts::OS.to_owned(),
        target_arch: std::env::consts::ARCH.to_owned(),
        min_os_version: "14.0".to_owned(),
        native_module_path: "../escape.dylib".to_owned(),
        ui_schema_path: None,
        presets: Vec::new(),
        assets: Vec::new(),
        native_dependencies: Vec::new(),
        content_digests: digests,
        provenance: PackageProvenance::ReviewedDevelopmentTest {
            authorization_sha256: auth.clone(),
            reviewer_note: "test".to_owned(),
        },
    };
    let traversal = encode_hexdevice_archive(
        &base_manifest,
        &[(
            "../escape.dylib",
            ArchiveEntryKind::RegularFile,
            ArchiveCompression::Stored,
            native.len(),
            &native,
        )],
    )
    .unwrap();
    assert!(matches!(
        catalog.install_bytes(&traversal, &policy, None),
        Err(PackageInstallError::InvalidPath(_))
    ));

    // Symlink entry rejected.
    base_manifest.native_module_path = "bin/device.dylib".to_owned();
    base_manifest.content_digests.clear();
    base_manifest
        .content_digests
        .insert("bin/device.dylib".to_owned(), sha256_hex(&native));
    let symlink_pkg = encode_hexdevice_archive(
        &base_manifest,
        &[(
            "bin/device.dylib",
            ArchiveEntryKind::Symlink,
            ArchiveCompression::Stored,
            native.len(),
            &native,
        )],
    )
    .unwrap();
    assert!(matches!(
        catalog.install_bytes(&symlink_pkg, &policy, None),
        Err(PackageInstallError::ForbiddenEntryKind(_))
    ));

    // APFS case/Unicode collision rejected.
    base_manifest
        .content_digests
        .insert("bin/Device.dylib".to_owned(), sha256_hex(&native));
    let case_collision = encode_hexdevice_archive(
        &base_manifest,
        &[
            (
                "bin/device.dylib",
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                native.len(),
                &native,
            ),
            (
                "bin/Device.dylib",
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                native.len(),
                &native,
            ),
        ],
    )
    .unwrap();
    assert!(matches!(
        catalog.install_bytes(&case_collision, &policy, None),
        Err(PackageInstallError::PathCollision(_))
    ));

    // Decompression bomb ratio rejected.
    base_manifest.content_digests.clear();
    base_manifest
        .content_digests
        .insert("bin/device.dylib".to_owned(), sha256_hex(&native));
    let bomb = encode_hexdevice_archive(
        &base_manifest,
        &[(
            "bin/device.dylib",
            ArchiveEntryKind::RegularFile,
            ArchiveCompression::Stored,
            native.len() * 100,
            &native,
        )],
    )
    .unwrap();
    assert!(matches!(
        catalog.install_bytes(&bomb, &policy, None),
        Err(PackageInstallError::DecompressionBomb(_))
    ));

    // Unsupported executable payload (shell script instead of native binary) rejected.
    let script = b"#!/bin/sh\necho pwned\n";
    base_manifest.content_digests.clear();
    base_manifest
        .content_digests
        .insert("bin/device.dylib".to_owned(), sha256_hex(script));
    let bad_exec = encode_hexdevice_archive(
        &base_manifest,
        &[(
            "bin/device.dylib",
            ArchiveEntryKind::RegularFile,
            ArchiveCompression::Stored,
            script.len(),
            script,
        )],
    )
    .unwrap();
    assert!(matches!(
        catalog.install_bytes(&bad_exec, &policy, None),
        Err(PackageInstallError::UnsupportedExecutable(_))
    ));
}

#[test]
fn failed_device_install_releases_its_staged_payload_immediately() {
    let dir = TempLib::new("install_stage_cleanup");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    let kind = "hex.pkg.utility";
    let archive = make_valid_archive("hex.factory", kind, (1, 0, 0), 1, &auth);
    let blocker = dir.0.join("generations").join(kind);
    fs::write(&blocker, b"existing library entry").unwrap();
    assert!(matches!(
        catalog.install_bytes(&archive, &policy, None),
        Err(PackageInstallError::Io(_))
    ));
    assert_eq!(fs::read(&blocker).unwrap(), b"existing library entry");
    assert!(catalog.list().unwrap().is_empty());
    assert_eq!(
        fs::read_dir(dir.0.join("staging")).unwrap().count(),
        0,
        "failed install leaked its staged payload"
    );
    fs::remove_file(blocker).unwrap();
    assert!(matches!(
        catalog.install_bytes(&archive, &policy, None).unwrap(),
        InstallOutcome::Installed(_)
    ));
}

#[test]
fn cancellation_startup_recovery_and_concurrent_installs_preserve_integrity() {
    let tmp = TempLib::new("recovery");
    let (policy, auth) = test_policy();
    let catalog = Arc::new(DevicePackageCatalog::open_and_recover(&tmp.0).unwrap());

    // Pre-seed an abandoned stage directory as if a previous crash occurred.
    let abandoned = tmp.0.join("staging").join("stage-99999-deadbeef");
    fs::create_dir_all(&abandoned).unwrap();
    fs::write(abandoned.join("partial.bin"), b"partial").unwrap();
    let recovered = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    assert!(!abandoned.exists());
    assert!(recovered.list().unwrap().is_empty());

    // Cancelled installation exposes nothing.
    let cancel = AtomicBool::new(true);
    let pkg1 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 3, &auth);
    assert!(matches!(
        catalog.install_bytes(&pkg1, &policy, Some(&cancel)),
        Err(PackageInstallError::Cancelled)
    ));
    assert!(catalog.list().unwrap().is_empty());

    // Concurrent installations of the same package serialize cleanly: one
    // installs and the others observe AlreadyInstalled.
    let pkg_arc = Arc::new(pkg1);
    let policy_arc = Arc::new(policy);
    let mut handles = Vec::new();
    for _ in 0..4 {
        let c = Arc::clone(&catalog);
        let p = Arc::clone(&pkg_arc);
        let pol = Arc::clone(&policy_arc);
        handles.push(std::thread::spawn(move || {
            c.install_bytes(&p, &pol, None).unwrap()
        }));
    }
    let mut installed_count = 0usize;
    let mut already_count = 0usize;
    for h in handles {
        match h.join().unwrap() {
            InstallOutcome::Installed(_) => installed_count += 1,
            InstallOutcome::AlreadyInstalled(_) => already_count += 1,
        }
    }
    assert_eq!(installed_count, 1);
    assert_eq!(already_count, 3);
    assert_eq!(catalog.list().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn read_only_failure_preserves_prior_install_and_exposes_no_partial_entry() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempLib::new("readonly");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let pkg1 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 1, &auth);
    let pkg2 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 1, 0), 2, &auth);
    assert!(matches!(
        catalog.install_bytes(&pkg1, &policy, None).unwrap(),
        InstallOutcome::Installed(_)
    ));

    // Make staging read-only to simulate a filesystem write failure mid-install.
    let staging = tmp.0.join("staging");
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o555)).unwrap();
    let res = catalog.install_bytes(&pkg2, &policy, None);
    fs::set_permissions(&staging, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(matches!(res, Err(PackageInstallError::Io(_))));
    let listed = catalog.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].package_minor, 0);
}

#[test]
fn exact_version_pinning_save_reopen_undo_quarantine_reinstall_and_rebind() {
    use hex_project::{Command, Editor, Project};

    let tmp = TempLib::new("pinning");
    let (policy, auth) = test_policy();
    let lib_a = tmp.0.join("lib_a");
    let lib_b = tmp.0.join("lib_b");
    let cat_a = DevicePackageCatalog::open_and_recover(&lib_a).unwrap();
    let cat_b = DevicePackageCatalog::open_and_recover(&lib_b).unwrap();

    let pkg_v1 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 10, &auth);
    let pkg_v1_1 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 1, 0), 20, &auth);

    let rec_v1 = match cat_a.install_bytes(&pkg_v1, &policy, None).unwrap() {
        InstallOutcome::Installed(r) => r,
        other => panic!("expected Installed, got {other:?}"),
    };
    let rec_v1_1 = match cat_a.install_bytes(&pkg_v1_1, &policy, None).unwrap() {
        InstallOutcome::Installed(r) => r,
        other => panic!("expected Installed, got {other:?}"),
    };

    // Construct pinned NativeDeviceState for v1.0.0 with custom opaque payload bytes.
    let env_v1 = PackageIdentityEnvelope {
        publisher_id: rec_v1.publisher_id.clone(),
        type_id: rec_v1.type_id.clone(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: PACKAGE_ABI_VERSION_V1,
        ui_version: 1,
        package_sha256: decode_sha256_hex(&rec_v1.package_sha256).unwrap(),
    };
    let raw_payload = b"opaque-authored-device-state-bytes";
    let state_v1 = NativeDeviceState::new(
        DeviceTypeId::new("hex.pkg.utility").unwrap(),
        1,
        env_v1.encode_with_raw_state(raw_payload).unwrap(),
    )
    .unwrap();

    // The pinned state and its envelope must agree before the host can reuse the payload.
    let mismatched_outer =
        NativeDeviceState::new(state_v1.type_id(), 2, state_v1.payload().to_vec()).unwrap();
    let other_schema = PackageIdentityEnvelope {
        state_version: 2,
        ..env_v1.clone()
    };
    let not_decodable_by_v1 = NativeDeviceState::new(
        state_v1.type_id(),
        2,
        other_schema.encode_with_raw_state(raw_payload).unwrap(),
    )
    .unwrap();
    let resolved = cat_a.resolve_exact_state(&not_decodable_by_v1).unwrap();
    let rebound = cat_a.rebind_compatible_state(&mismatched_outer, &rec_v1_1, false);
    assert_eq!(
        (
            matches!(
                resolved,
                PackageResolution::Unavailable(
                    UnavailablePackageReason::IncompatibleStateVersion {
                        installed_state_version: 1,
                        ..
                    }
                )
            ),
            matches!(rebound, Err(PackageInstallError::InvalidManifest(_)))
        ),
        (true, true),
        "incompatible package state was admitted for resolution or rebind"
    );
    let mismatched_type = NativeDeviceState::new(
        DeviceTypeId::new("hex.pkg.other").unwrap(),
        1,
        state_v1.payload().to_vec(),
    )
    .unwrap();
    assert!(matches!(
        cat_a.rebind_compatible_state(&mismatched_type, &rec_v1_1, false),
        Err(PackageInstallError::InvalidManifest(_))
    ));

    // Insert TWO copied instances into a real Project -> distinct DeviceIds, identical pinned envelope.
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state_v1.clone(),
            },
        ))
        .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: state_v1.clone(),
            },
        ))
        .unwrap();
    let dev_a = editor.project().main_devices()[0].id();
    let dev_b = editor.project().main_devices()[1].id();
    assert_ne!(dev_a, dev_b);

    // Save and reopen via canonical hex-storage without evaluating any untrusted module codec.
    let proj_path = tmp.0.join("pinned.hex");
    crate::save_new(&proj_path, editor.project()).unwrap();
    let reopened = crate::load(&proj_path).unwrap();
    let reopened_state = reopened.device(dev_a).unwrap().state().clone();
    assert_eq!(reopened_state, state_v1);

    // 1. Exact resolution succeeds when v1.0.0 is installed.
    assert_eq!(
        cat_a.resolve_exact_state(&reopened_state).unwrap(),
        PackageResolution::Available(Box::new(rec_v1.clone()))
    );

    // 2. Missing package in empty catalog preserves opaque state and reports Missing.
    assert!(matches!(
        cat_b.resolve_exact_state(&reopened_state).unwrap(),
        PackageResolution::Unavailable(UnavailablePackageReason::Missing { .. })
    ));

    // 3. Installing ONLY v1.1.0 in lib_b must NOT silently substitute for pinned v1.0.0!
    let _ = cat_b.install_bytes(&pkg_v1_1, &policy, None).unwrap();
    assert!(matches!(
        cat_b.resolve_exact_state(&reopened_state).unwrap(),
        PackageResolution::Unavailable(UnavailablePackageReason::VersionAbsent {
            ref installed_versions,
            ..
        }) if installed_versions == &vec![(1, 1, 0)]
    ));

    // 4. Reinstalling the exact original v1.0.0 package restores Available without mutating project!
    let _ = cat_b.install_bytes(&pkg_v1, &policy, None).unwrap();
    assert_eq!(
        cat_b.resolve_exact_state(&reopened_state).unwrap(),
        PackageResolution::Available(Box::new(rec_v1.clone()))
    );

    // 5. Quarantining v1.0.0 reports Quarantined while keeping opaque bytes intact.
    assert!(
        cat_a
            .set_quarantined("hex.pkg.utility", (1, 0, 0), true)
            .unwrap()
    );
    assert!(matches!(
        cat_a.resolve_exact_state(&reopened_state).unwrap(),
        PackageResolution::Unavailable(UnavailablePackageReason::Quarantined { .. })
    ));
    assert!(
        cat_a
            .set_quarantined("hex.pkg.utility", (1, 0, 0), false)
            .unwrap()
    );

    // 6. Explicit compatible upgrade rebind to v1.1.0 + Undo/Redo preserves opaque payload!
    let upgraded = cat_a
        .rebind_compatible_state(&reopened_state, &rec_v1_1, false)
        .unwrap();
    let (upgraded_env, upgraded_raw) =
        PackageIdentityEnvelope::decode_with_raw_state(upgraded.payload()).unwrap();
    assert_eq!(upgraded_env.package_minor, 1);
    assert_eq!(upgraded_raw, raw_payload);
    assert_eq!(
        cat_a.resolve_exact_state(&upgraded).unwrap(),
        PackageResolution::Available(Box::new(rec_v1_1.clone()))
    );

    // Unrequested downgrade back to v1.0.0 is refused unless allow_downgrade=true.
    assert!(matches!(
        cat_a.rebind_compatible_state(&upgraded, &rec_v1, false),
        Err(PackageInstallError::InvalidManifest(_))
    ));

    // Apply upgrade in Editor, then Undo restores exact v1.0.0 pin and Redo restores v1.1.0.
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: dev_a,
                state: upgraded.clone(),
            },
        ))
        .unwrap();
    assert_eq!(editor.project().device(dev_a).unwrap().state(), &upgraded);
    assert!(editor.undo());
    assert_eq!(editor.project().device(dev_a).unwrap().state(), &state_v1);
    assert!(editor.redo());
    assert_eq!(editor.project().device(dev_a).unwrap().state(), &upgraded);
    // Second copied instance remained pinned to v1.0.0 throughout!
    assert_eq!(editor.project().device(dev_b).unwrap().state(), &state_v1);
    // A generation selected before it was uninstalled cannot be a new rebind target.
    assert!(
        cat_a
            .request_uninstall(&rec_v1_1.type_id, (1, 1, 0))
            .unwrap()
    );
    assert!(
        cat_a
            .rebind_compatible_state(&state_v1, &rec_v1_1, false)
            .is_err(),
        "rebind accepted an uninstalled selection"
    );
    assert_eq!(cat_a.reclaim_pending_removals(|_| false).unwrap(), 1);
    assert!(
        cat_a
            .rebind_compatible_state(&state_v1, &rec_v1_1, false)
            .is_err()
    );
    assert_eq!(
        cat_a.resolve_exact_state(&state_v1).unwrap(),
        PackageResolution::Available(Box::new(rec_v1.clone()))
    );
}

#[test]
fn automatic_package_default_requires_consent_before_selecting_an_older_generation() {
    let dir = TempLib::new("automatic_default");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    let kind = "hex.pkg.utility";
    for major in [2, 1] {
        let archive = make_valid_archive(
            "hex.factory",
            kind,
            (major, 0, 0),
            u8::try_from(major).unwrap(),
            &auth,
        );
        catalog
            .install_bytes_with_origin(&archive, PackageOrigin::User, None, &policy, None)
            .unwrap();
    }
    assert_eq!(
        catalog
            .default_generation_for(kind)
            .unwrap()
            .unwrap()
            .package_major,
        2
    );
    assert!(
        matches!(
            catalog.select_default_generation(kind, (1, 0, 0), false),
            Err(PackageInstallError::InvalidManifest(_))
        ),
        "older generation replaced the automatic default without downgrade consent"
    );
    let reopened = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    assert_eq!(
        reopened
            .default_generation_for(kind)
            .unwrap()
            .unwrap()
            .package_major,
        2
    );
    assert_eq!(
        reopened
            .select_default_generation(kind, (1, 0, 0), true)
            .unwrap()
            .package_major,
        1
    );
    assert_eq!(
        reopened
            .default_generation_for(kind)
            .unwrap()
            .unwrap()
            .package_major,
        1
    );
}

#[test]
fn failed_generation_removal_stays_pending_and_can_be_retried() {
    let dir = TempLib::new("reclaim_retry");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    let kind = "hex.pkg.utility";
    let archive = make_valid_archive("hex.factory", kind, (1, 0, 0), 1, &auth);
    let InstallOutcome::Installed(record) = catalog
        .install_bytes_with_origin(&archive, PackageOrigin::User, None, &policy, None)
        .unwrap()
    else {
        panic!("install");
    };
    let path = dir.0.join(record.generation_rel_dir);
    let held = dir.0.join("temporarily-moved");
    assert!(catalog.request_uninstall(kind, (1, 0, 0)).unwrap());
    let result = catalog.reclaim_pending_removals(|_| {
        std::fs::rename(&path, &held).unwrap();
        std::fs::write(&path, b"busy").unwrap();
        false
    });
    assert!(
        matches!(result, Err(PackageInstallError::Io(_))),
        "reclaim reported a directory it could not remove as reclaimed"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"busy");
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&held, &path).unwrap();
    let reopened = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    assert!(
        reopened
            .find_exact(kind, (1, 0, 0))
            .unwrap()
            .unwrap()
            .removal_pending
    );
    assert_eq!(reopened.reclaim_pending_removals(|_| false).unwrap(), 1);
    assert!(!path.exists());
    assert!(reopened.list().unwrap().is_empty());
}

#[test]
fn unrelated_catalog_edit_preserves_an_unreadable_generation() {
    let dir = TempLib::new("unreadable-generation");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    let kind = "hex.pkg.utility";
    for major in [1, 2] {
        let archive = make_valid_archive("hex.factory", kind, (major, 0, 0), 1, &auth);
        catalog
            .install_bytes_with_origin(&archive, PackageOrigin::User, None, &policy, None)
            .unwrap();
    }
    let record = catalog.find_exact(kind, (1, 0, 0)).unwrap().unwrap();
    let path = dir.0.join(record.generation_rel_dir);
    let held = dir.0.join("temporarily-moved");
    std::fs::rename(&path, &held).unwrap();
    std::fs::write(&path, b"incomplete restore").unwrap();
    let before = std::fs::read(dir.0.join("catalog.json")).unwrap();
    assert!(
        catalog.set_quarantined(kind, (2, 0, 0), true).is_err(),
        "catalog rewrite discarded an unreadable generation"
    );
    assert_eq!(std::fs::read(dir.0.join("catalog.json")).unwrap(), before);
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&held, &path).unwrap();
    let reopened = DevicePackageCatalog::open_and_recover(&dir.0).unwrap();
    assert_eq!(reopened.list().unwrap().len(), 2);
    // A genuinely absent generation still follows the interrupted-removal recovery path.
    std::fs::rename(&path, &held).unwrap();
    assert_eq!(reopened.list().unwrap().len(), 1);
}
#[test]
fn immutable_generation_update_uninstall_quiescence_and_tamper_quarantine() {
    let tmp = TempLib::new("update_uninstall");
    let (policy, auth) = test_policy();
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();

    let pkg_v1 = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 1, &auth);
    let pkg_v1_conflict =
        make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 99, &auth);
    let pkg_v2 = make_valid_archive("hex.factory", "hex.pkg.utility", (2, 0, 0), 2, &auth);

    // Install v1 as User origin and pin it as default.
    let rec_v1 = match catalog
        .install_bytes_with_origin(&pkg_v1, PackageOrigin::User, None, &policy, None)
        .unwrap()
    {
        InstallOutcome::Installed(r) => r,
        other => panic!("expected Installed, got {other:?}"),
    };
    assert_eq!(rec_v1.origin, PackageOrigin::User);
    catalog
        .select_default_generation("hex.pkg.utility", (1, 0, 0), false)
        .unwrap();

    // Factory update with conflicting same version refuses and never overwrites user content.
    assert!(matches!(
        catalog.install_bytes_with_origin(
            &pkg_v1_conflict,
            PackageOrigin::Factory,
            None,
            &policy,
            None
        ),
        Err(PackageInstallError::VersionHashConflict { .. })
    ));

    // Factory update v2 installs alongside v1; user-pinned default remains v1!
    let rec_v2 = match catalog
        .install_bytes_with_origin(&pkg_v2, PackageOrigin::Factory, None, &policy, None)
        .unwrap()
    {
        InstallOutcome::Installed(r) => r,
        other => panic!("expected Installed, got {other:?}"),
    };
    assert_eq!(rec_v2.origin, PackageOrigin::Factory);
    assert_eq!(
        catalog
            .default_generation_for("hex.pkg.utility")
            .unwrap()
            .unwrap()
            .package_major,
        1
    );

    // Explicit upgrade of default to v2 succeeds; unrequested downgrade back to v1 refuses.
    catalog
        .select_default_generation("hex.pkg.utility", (2, 0, 0), false)
        .unwrap();
    assert!(matches!(
        catalog.select_default_generation("hex.pkg.utility", (1, 0, 0), false),
        Err(PackageInstallError::InvalidManifest(_))
    ));
    // Explicit revert with allow_downgrade=true succeeds.
    catalog
        .select_default_generation("hex.pkg.utility", (1, 0, 0), true)
        .unwrap();

    // Uninstall v1 while live playback/export still holds a reference to v1:
    // hides from list_discoverable, keeps files on disk, and reclaim refuses until quiescent!
    assert!(
        catalog
            .request_uninstall("hex.pkg.utility", (1, 0, 0))
            .unwrap()
    );
    let discoverable = catalog.list_discoverable().unwrap();
    assert_eq!(discoverable.len(), 1);
    assert_eq!(discoverable[0].package_major, 2);
    let v1_dir = tmp.0.join(&rec_v1.generation_rel_dir);
    assert!(v1_dir.is_dir());

    // Still in use -> 0 reclaimed, directory preserved on disk.
    let reclaimed_busy = catalog
        .reclaim_pending_removals(|r| r.package_sha256 == rec_v1.package_sha256)
        .unwrap();
    assert_eq!(reclaimed_busy, 0);
    assert!(v1_dir.is_dir());

    // Last owner releases -> reclaim deletes v1 cleanly on control.
    let reclaimed_idle = catalog.reclaim_pending_removals(|_| false).unwrap();
    assert_eq!(reclaimed_idle, 1);
    assert!(!v1_dir.exists());

    // Tampering with v2's on-disk dylib triggers automatic quarantine on integrity verification.
    let v2_dylib = tmp
        .0
        .join(&rec_v2.generation_rel_dir)
        .join(&rec_v2.native_module_rel_path);
    fs::write(&v2_dylib, b"tampered-bytes").unwrap();
    assert!(matches!(
        catalog.verify_generation_integrity("hex.pkg.utility", (2, 0, 0)),
        Err(PackageInstallError::DigestMismatch(_))
    ));
    assert!(catalog.list_discoverable().unwrap().is_empty());
    assert!(
        catalog
            .find_exact("hex.pkg.utility", (2, 0, 0))
            .unwrap()
            .unwrap()
            .quarantined
    );
}

#[test]
fn catalog_lock_uses_nonblocking_shared_reads_refuses_symlinks_and_unlocks_on_drop() {
    use fs2::FileExt;

    let tmp = TempLib::new("catalog_lock");
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let lock_path = tmp.0.join(".installer.lock");
    assert!(lock_path.is_file());

    // 1. Holding a shared lock allows concurrent read-only list() / default_generation_for()
    //    while causing mutating open_and_recover() to fail non-blockingly with WouldBlock.
    let shared_holder = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    FileExt::try_lock_shared(&shared_holder).unwrap();
    assert!(catalog.list().unwrap().is_empty());
    assert!(
        catalog
            .default_generation_for("hex.pkg.utility")
            .unwrap()
            .is_none()
    );
    let err = DevicePackageCatalog::open_and_recover(&tmp.0)
        .err()
        .unwrap();
    assert!(
        matches!(err, PackageInstallError::Io(ref io) if io.kind() == std::io::ErrorKind::WouldBlock),
        "expected non-blocking WouldBlock under shared lock, got {err:?}"
    );
    FileExt::unlock(&shared_holder).unwrap();
    drop(shared_holder);

    // 2. Holding an exclusive lock makes even read-only list() fail non-blockingly.
    let excl_holder = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    FileExt::try_lock_exclusive(&excl_holder).unwrap();
    let list_err = catalog.list().unwrap_err();
    assert!(
        matches!(list_err, PackageInstallError::Io(ref io) if io.kind() == std::io::ErrorKind::WouldBlock),
        "expected non-blocking WouldBlock under exclusive lock, got {list_err:?}"
    );
    FileExt::unlock(&excl_holder).unwrap();
    drop(excl_holder);

    // After release, exclusive open_and_recover succeeds immediately and releases on return.
    let _recovered = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let probe = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    FileExt::try_lock_exclusive(&probe).unwrap();
    FileExt::unlock(&probe).unwrap();
    drop(probe);

    // 3. On Unix, a symlink at .installer.lock is refused via O_NOFOLLOW.
    #[cfg(unix)]
    {
        let decoy = tmp.0.join("decoy.txt");
        fs::write(&decoy, b"untouched").unwrap();
        fs::remove_file(&lock_path).unwrap();
        std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
        assert!(matches!(catalog.list(), Err(PackageInstallError::Io(_))));
        assert_eq!(fs::read(&decoy).unwrap(), b"untouched");
    }
}

#[test]
fn catalog_rejects_escaped_generation_rel_dir_content_digests_and_symlinks() {
    let tmp = TempLib::new("catalog_escape");
    let lib_root = tmp.0.join("lib");
    let victim_dir = tmp.0.join("victim_dir");
    fs::create_dir_all(&victim_dir).unwrap();
    let victim_file = victim_dir.join("precious.txt");
    fs::write(&victim_file, b"keep-me").unwrap();

    let catalog = DevicePackageCatalog::open_and_recover(&lib_root).unwrap();
    let (policy, auth) = test_policy();
    let archive = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 7, &auth);
    let InstallOutcome::Installed(_rec) = catalog.install_bytes(&archive, &policy, None).unwrap()
    else {
        panic!("expected fresh install");
    };
    let catalog_path = lib_root.join("catalog.json");
    let orig_json = fs::read_to_string(&catalog_path).unwrap();

    // 1. Escaped generation_rel_dir with removal_pending = true must be rejected
    //    without deleting the outside victim directory.
    let mut tampered: serde_json::Value = serde_json::from_str(&orig_json).unwrap();
    tampered["packages"][0]["generation_rel_dir"] = serde_json::json!("../victim_dir");
    tampered["packages"][0]["removal_pending"] = serde_json::json!(true);
    fs::write(&catalog_path, serde_json::to_vec(&tampered).unwrap()).unwrap();
    assert!(matches!(
        catalog.reclaim_pending_removals(|_| false),
        Err(PackageInstallError::InvalidPath(_))
    ));
    assert!(matches!(
        catalog.list(),
        Err(PackageInstallError::InvalidPath(_))
    ));
    assert_eq!(fs::read(&victim_file).unwrap(), b"keep-me");

    // 2. Escaped content_digests key must be rejected on catalog load.
    let mut tampered_digest: serde_json::Value = serde_json::from_str(&orig_json).unwrap();
    tampered_digest["packages"][0]["manifest"]["content_digests"] = serde_json::json!({
        "../../victim_dir/precious.txt": sha256_hex(b"keep-me")
    });
    fs::write(&catalog_path, serde_json::to_vec(&tampered_digest).unwrap()).unwrap();
    assert!(matches!(
        catalog.verify_generation_integrity("hex.pkg.utility", (1, 0, 0)),
        Err(PackageInstallError::InvalidPath(_))
    ));

    // 3. Escaped native_module_rel_path must be rejected on catalog load.
    let mut tampered_native: serde_json::Value = serde_json::from_str(&orig_json).unwrap();
    tampered_native["packages"][0]["native_module_rel_path"] =
        serde_json::json!("../victim_dir/precious.txt");
    fs::write(&catalog_path, serde_json::to_vec(&tampered_native).unwrap()).unwrap();
    assert!(matches!(
        catalog.list(),
        Err(PackageInstallError::InvalidPath(_))
    ));

    // 4. Restore valid catalog, then replace generation dir with a symlink to victim_dir.
    #[cfg(unix)]
    {
        fs::write(&catalog_path, &orig_json).unwrap();
        let gen_dir = lib_root.join(&_rec.generation_rel_dir);
        fs::remove_dir_all(&gen_dir).unwrap();
        std::os::unix::fs::symlink(&victim_dir, &gen_dir).unwrap();
        assert!(matches!(
            catalog.list(),
            Err(PackageInstallError::InvalidManifest(_))
        ));
        assert!(matches!(
            catalog.reclaim_pending_removals(|_| false),
            Err(PackageInstallError::InvalidManifest(_))
        ));
        assert_eq!(fs::read(&victim_file).unwrap(), b"keep-me");
    }
}

#[test]
fn signed_distribution_fails_closed_even_with_allowlisted_key_and_64_hex_signature() {
    let tmp = TempLib::new("signed_dist_fail_closed");
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();

    let native = dummy_native_slice(3);
    let mut digests = BTreeMap::new();
    digests.insert("bin/device.dylib".to_owned(), sha256_hex(&native));
    let manifest = PackageManifest {
        schema_version: 1,
        publisher_id: "hex.factory".to_owned(),
        type_id: "hex.pkg.utility".to_owned(),
        display_name: "utility".to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: PACKAGE_ABI_VERSION_V1,
        ui_version: 1,
        device_kind: DEVICE_KIND_AUDIO_EFFECT,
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
        provenance: PackageProvenance::SignedDistribution {
            publisher_key_id: "prod-key-1".to_owned(),
            signature_hex: "0".repeat(64),
        },
    };
    let archive = encode_hexdevice_archive(
        &manifest,
        &[(
            "bin/device.dylib",
            ArchiveEntryKind::RegularFile,
            ArchiveCompression::Stored,
            native.len(),
            native.as_slice(),
        )],
    )
    .unwrap();

    let mut policy = AdmissionPolicy::host_default();
    policy.allow_distribution_key("hex.factory", "prod-key-1");

    let err = catalog
        .install_bytes(&archive, &policy, None)
        .expect_err("forged SignedDistribution must fail closed");
    assert!(
        matches!(err, PackageInstallError::UntrustedProvenance(_)),
        "expected UntrustedProvenance, got {err:?}"
    );
    assert!(catalog.list().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn install_file_and_catalog_read_refuse_symlinks() {
    let tmp = TempLib::new("symlink_install");
    let lib_root = tmp.0.join("lib");
    let catalog = DevicePackageCatalog::open_and_recover(&lib_root).unwrap();
    let (policy, auth) = test_policy();
    let archive = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 9, &auth);

    let real_archive = tmp.0.join("real.hexdevice");
    fs::write(&real_archive, &archive).unwrap();
    let link_archive = tmp.0.join("link.hexdevice");
    std::os::unix::fs::symlink(&real_archive, &link_archive).unwrap();

    // Symlink source archive must be rejected via O_NOFOLLOW.
    let err = catalog
        .install_file(&link_archive, &policy, None)
        .expect_err("symlink source archive must fail");
    assert!(matches!(err, PackageInstallError::Io(_)));
    assert!(catalog.list().unwrap().is_empty());

    // Valid regular file installs cleanly.
    let _ = catalog.install_file(&real_archive, &policy, None).unwrap();

    // Replacing catalog.json with a symlink must fail closed on read.
    let catalog_path = lib_root.join("catalog.json");
    let moved_catalog = tmp.0.join("external_catalog.json");
    fs::rename(&catalog_path, &moved_catalog).unwrap();
    std::os::unix::fs::symlink(&moved_catalog, &catalog_path).unwrap();
    assert!(matches!(catalog.list(), Err(PackageInstallError::Io(_))));
}

#[test]
fn signed_release_binds_publisher_metadata_and_payload_before_install() {
    use ring::signature::{Ed25519KeyPair, KeyPair};

    let (dev, auth) = test_policy();
    let fixture = make_valid_archive("hex.factory", "hex.pkg.utility", (1, 0, 0), 4, &auth);
    let parsed = archive::parse_and_validate_archive(&fixture, &dev).unwrap();
    let mut manifest = parsed.manifest;
    let files: Vec<_> = parsed
        .files
        .iter()
        .map(|(path, bytes)| {
            (
                path.as_str(),
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                bytes.len(),
                *bytes,
            )
        })
        .collect();
    let signer = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let key = archive::sha256_bytes_to_hex(signer.public_key().as_ref());
    manifest.provenance = PackageProvenance::SignedDistribution {
        publisher_key_id: key.clone(),
        signature_hex: String::new(),
    };
    let signature = signer.sign(&archive::signing_message(&manifest).unwrap());
    let PackageProvenance::SignedDistribution { signature_hex, .. } = &mut manifest.provenance
    else {
        unreachable!()
    };
    *signature_hex = archive::sha256_bytes_to_hex(signature.as_ref());
    let release = encode_hexdevice_archive(&manifest, &files).unwrap();
    let tmp = TempLib::new("signed");
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let source = tmp.0.join("utility.hexdevice");
    fs::write(&source, &fixture).unwrap();
    assert!(matches!(
        PendingDeviceInstall::inspect(&source),
        Err(PackageInstallError::UntrustedProvenance(_))
    ));
    fs::write(&source, &release).unwrap();
    let pending = PendingDeviceInstall::inspect(&source).unwrap();
    assert_eq!(pending.version(), (1, 0, 0));
    assert_eq!(pending.publisher(), "hex.factory");
    assert_eq!(pending.public_key(), key);
    assert_eq!(pending.type_id(), "hex.pkg.utility");
    fs::write(&source, b"replaced while awaiting consent").unwrap();
    assert!(PendingDeviceInstall::inspect(&source).is_err());
    let mut policy = AdmissionPolicy::host_default();
    policy.allow_distribution_key("different.publisher", key.clone());
    assert!(matches!(
        catalog.install_bytes(&release, &policy, None),
        Err(PackageInstallError::UntrustedProvenance(_))
    ));
    policy.allow_distribution_key("hex.factory", key);
    let mut damaged = release.clone();
    *damaged.last_mut().unwrap() ^= 1;
    assert!(matches!(
        catalog.install_bytes(&damaged, &policy, None),
        Err(PackageInstallError::DigestMismatch(_))
    ));
    manifest.package_minor += 1;
    let changed = encode_hexdevice_archive(&manifest, &files).unwrap();
    assert!(matches!(
        catalog.install_bytes(&changed, &policy, None),
        Err(PackageInstallError::UntrustedProvenance(_))
    ));
    assert!(catalog.list().unwrap().is_empty());
    assert!(matches!(
        catalog.install_bytes(&release, &policy, None),
        Ok(InstallOutcome::Installed(_))
    ));
    let record = catalog.list().unwrap().pop().unwrap();
    assert!(catalog.approved_module(&record).is_err());
    assert!(matches!(
        pending.install_approved(&tmp.0),
        Ok(InstallOutcome::AlreadyInstalled(_))
    ));
    let module = catalog.approved_module(&record).unwrap();
    assert_eq!(module.identity.type_id, record.type_id);
    // A second signed release can be selected and rolled back without
    // substituting a generation or executing anything during inspection.
    let signature = signer.sign(&archive::signing_message(&manifest).unwrap());
    let PackageProvenance::SignedDistribution { signature_hex, .. } = &mut manifest.provenance
    else {
        unreachable!()
    };
    *signature_hex = archive::sha256_bytes_to_hex(signature.as_ref());
    fs::write(
        &source,
        encode_hexdevice_archive(&manifest, &files).unwrap(),
    )
    .unwrap();
    catalog.select_verified_generation(&record).unwrap();
    let InstallOutcome::Installed(newer) = PendingDeviceInstall::inspect(&source)
        .unwrap()
        .install_approved(&tmp.0)
        .unwrap()
    else {
        panic!("expected a new generation")
    };
    assert!(catalog.approved_module(&newer).is_err());
    catalog.approved_candidate(&newer).unwrap();
    catalog.select_verified_generation(&newer).unwrap();
    assert!(catalog.approved_module(&record).is_err());
    let mut stale = record.clone();
    stale.package_sha256 = newer.package_sha256.clone();
    assert!(catalog.select_verified_generation(&stale).is_err());
    catalog.approved_module(&newer).unwrap();
    catalog.approved_candidate(&record).unwrap();
    catalog.select_verified_generation(&record).unwrap();
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    catalog.approved_module(&record).unwrap();
    assert!(catalog.approved_module(&newer).is_err());
    let path = tmp
        .0
        .join(&record.generation_rel_dir)
        .join(&record.native_module_rel_path);
    fs::write(path, b"tampered").unwrap();
    assert_eq!(fs::read(module.path).unwrap(), dummy_native_slice(4));
    assert!(catalog.approved_module(&record).is_err());
    assert_eq!(catalog.list_discoverable().unwrap(), vec![newer]);
    assert_eq!(catalog.list().unwrap().len(), 2);
}

#[test]
fn midi_archive_requires_exact_processor_capabilities() {
    use hex_lattice_contract::package_abi::{
        CAP_MIDI_PROCESSOR, DEVICE_KIND_MIDI_PROCESSOR, MIDI_CAPABILITIES,
    };
    let (policy, auth) = test_policy();
    let fixture = make_valid_archive("hex.factory", "example.velocity", (1, 0, 0), 5, &auth);
    let parsed = archive::parse_and_validate_archive(&fixture, &policy).unwrap();
    let files: Vec<_> = parsed
        .files
        .iter()
        .map(|(path, data)| {
            (
                path.as_str(),
                ArchiveEntryKind::RegularFile,
                ArchiveCompression::Stored,
                data.len(),
                *data,
            )
        })
        .collect();
    let mut manifest = parsed.manifest;
    manifest.device_kind = DEVICE_KIND_MIDI_PROCESSOR;
    manifest.capabilities = MIDI_CAPABILITIES;
    let valid = encode_hexdevice_archive(&manifest, &files).unwrap();
    archive::parse_and_validate_archive(&valid, &policy).unwrap();
    for (kind, caps) in [
        (
            DEVICE_KIND_AUDIO_EFFECT,
            CAP_AUDIO_EFFECT | CAP_MIDI_PROCESSOR,
        ),
        (DEVICE_KIND_MIDI_PROCESSOR, CAP_MIDI_PROCESSOR),
        (
            DEVICE_KIND_MIDI_PROCESSOR,
            MIDI_CAPABILITIES | CAP_AUDIO_EFFECT,
        ),
    ] {
        manifest.device_kind = kind;
        manifest.capabilities = caps;
        let invalid = encode_hexdevice_archive(&manifest, &files).unwrap();
        assert!(matches!(
            archive::parse_and_validate_archive(&invalid, &policy),
            Err(PackageInstallError::InvalidManifest(_))
        ));
    }
}

#[test]
fn signed_host_profiles_are_data_only_and_reverified_on_activation() {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let (dev, auth) = test_policy();
    let fixture = make_valid_archive("hex.factory", "example.hardware", (1, 0, 0), 4, &auth);
    let mut manifest = archive::parse_and_validate_archive(&fixture, &dev)
        .unwrap()
        .manifest;
    let path = "host/device.json";
    manifest.native_module_path = path.into();
    manifest.ui_schema_path = None;
    manifest.native_dependencies.clear();
    manifest.presets.clear();
    manifest.assets.clear();
    manifest.capabilities = 0;
    let audio = br#"{"device":"external_audio","send_port":"A","send_pair":1,"return_port":"B","return_pair":2,"send_gain_db":-5,"return_gain_db":2,"dry_wet":0.5,"hardware_latency_ms":12.5,"latency_compensation_enabled":true}"#;
    let instrument = br#"{"device":"external_instrument","midi_port":"Keys","midi_channel":16,"return_port":"B","return_pair":2,"gain_db":2,"hardware_latency_ms":12.5,"latency_compensation_enabled":true}"#;
    manifest.device_kind = DEVICE_KIND_EXTERNAL_INSTRUMENT;
    manifest.content_digests = BTreeMap::from([(path.into(), sha256_hex(instrument))]);
    assert!(profile::parse(&manifest, instrument).is_ok());
    assert!(profile::parse(&manifest, audio).is_err());
    for (key, value) in [
        ("midi_channel", 0),
        ("program_change", 128),
        ("bank_lsb", 255),
        ("return_pair", 32),
        ("gain_db", 13),
        ("hardware_latency_ms", 1001),
        ("unknown", 1),
    ] {
        let mut invalid: serde_json::Value = serde_json::from_slice(instrument).unwrap();
        invalid[key] = value.into();
        assert!(
            profile::parse(&manifest, &serde_json::to_vec(&invalid).unwrap()).is_err(),
            "{key}"
        );
    }
    manifest.device_kind = DEVICE_KIND_MIDI_RACK;
    let single = br#"{"device":"midi_rack","branches":[{"bypassed":false}]}"#;
    assert!(profile::parse(&manifest, single).is_err());
    manifest.device_kind = DEVICE_KIND_DRUM_RACK;
    let pad =
        serde_json::json!({"instrument":"hex.instrument.operator","play_note":48,"effects":[]});
    let mut rack = serde_json::json!({"device":"drum_rack","base_note":127,"pads":[pad.clone()]});
    let parse_rack =
        |rack: &serde_json::Value| profile::parse(&manifest, &serde_json::to_vec(rack).unwrap());
    assert!(parse_rack(&rack).is_ok());
    rack["pads"][0]["effects"] = serde_json::json!(vec!["hex.utility"; 9]);
    assert!(parse_rack(&rack).is_err());
    rack["pads"] = serde_json::json!([null, pad]);
    assert!(parse_rack(&rack).is_err());
    manifest.device_kind = DEVICE_KIND_EXTERNAL_AUDIO;
    manifest
        .content_digests
        .insert("hidden.dylib".into(), sha256_hex(audio));
    assert!(profile::parse(&manifest, audio).is_err());
    manifest.content_digests = BTreeMap::from([(path.into(), sha256_hex(audio))]);
    let signer = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    manifest.provenance = PackageProvenance::SignedDistribution {
        publisher_key_id: archive::sha256_bytes_to_hex(signer.public_key().as_ref()),
        signature_hex: String::new(),
    };
    let signature = signer.sign(&archive::signing_message(&manifest).unwrap());
    let PackageProvenance::SignedDistribution { signature_hex, .. } = &mut manifest.provenance
    else {
        unreachable!()
    };
    *signature_hex = archive::sha256_bytes_to_hex(signature.as_ref());
    let release = encode_hexdevice_archive(
        &manifest,
        &[(
            path,
            ArchiveEntryKind::RegularFile,
            ArchiveCompression::Stored,
            audio.len(),
            audio,
        )],
    )
    .unwrap();
    let tmp = TempLib::new("hardware");
    let source = tmp.0.join("hardware.hexdevice");
    fs::write(&source, release).unwrap();
    PendingDeviceInstall::inspect(&source)
        .unwrap()
        .install_approved(&tmp.0)
        .unwrap();
    let catalog = DevicePackageCatalog::open_and_recover(&tmp.0).unwrap();
    let record = catalog.list().unwrap().pop().unwrap();
    let module = catalog.approved_module(&record).unwrap();
    assert!(!module.path.exists());
    assert!(
        matches!(module.host_profile,Some(HostProfile::ExternalAudio{send_port,send_pair:1,hardware_latency_ms:12.5,..}) if send_port=="A")
    );
    fs::write(
        tmp.0.join(&record.generation_rel_dir).join(path),
        instrument,
    )
    .unwrap();
    assert!(catalog.approved_module(&record).is_err());
}
