//! Bounded explicit user-folder CLAP bundle discovery and static inspection.
//!
//! Graduates `hex-clap-scan` beyond controlled `HCLSCAN1` fixtures to discover
//! user-installed `.clap` bundles under explicit macOS roots
//! (`~/Library/Audio/Plug-Ins/CLAP`, `/Library/Audio/Plug-Ins/CLAP`, or an
//! explicit custom folder) without executing foreign code.
//!
//! Traversal, Info.plist parsing, and static Mach-O/SHA-256 inspection delegate
//! to the consolidated audited modules in `hex_scan_supervisor::{folder, plist,
//! macho}`.

use crate::{file_bytes, hash};
pub use hex_scan_supervisor::folder::{
    FolderEnumeration, MAX_PATH_BYTES, MAX_PATH_COMPONENTS, path_valid,
};
use hex_scan_supervisor::{
    folder::{
        FolderBounds, enumerate_bundle_folders, existing_plain_dir, macos_standard_bundle_roots,
        plain_file_path,
    },
    macho::inspect_file_and_stream_sha256,
    plist::parse_info_plist_bundle_strings,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const MAX_USER_ROOTS: usize = 3;
pub const MAX_USER_ENTRIES: usize = 4096;
pub const MAX_USER_DIRECTORIES: usize = 1024;
pub const MAX_USER_DEPTH: usize = 8;
pub const MAX_USER_BUNDLES: usize = 512;
pub const MAX_INFO_PLIST_BYTES: u64 = 512 * 1024;

#[cfg(test)]
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
#[cfg(test)]
const FAT_MAGIC: u32 = 0xca_fe_ba_be;

/// Static identity captured for an explicitly discovered macOS `.clap` bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClapBundleIdentity {
    pub supplied_path: PathBuf,
    pub canonical_path: PathBuf,
    pub bundle_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_plist_sha256: Option<String>,
    pub executable_relative_path: String,
    pub executable_sha256: String,
    pub thin_arm64_module: bool,
}

/// Outcome of scanning one bounded batch of explicit CLAP plugin folders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClapFolderScanReport {
    pub results: Vec<(PathBuf, Result<ClapBundleIdentity, String>)>,
    pub skipped_links: usize,
}

/// Standard macOS local/user CLAP locations. No home fallback.
pub fn macos_standard_clap_roots() -> Result<Vec<PathBuf>, String> {
    macos_clap_scan_paths(true, true, None)
}

/// Resolve selected macOS CLAP folders (`/Library/Audio/Plug-Ins/CLAP`,
/// `~/Library/Audio/Plug-Ins/CLAP`, and an optional custom directory).
pub fn macos_clap_scan_paths(
    system: bool,
    user: bool,
    custom: Option<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    macos_standard_bundle_roots("CLAP", system, user, custom)
}

/// Enumerate `.clap` bundles under one to three explicit roots.
///
/// Missing roots yield an empty result; symlinks inside an existing root are
/// counted and skipped; linked root components and bound violations fail fast.
pub fn enumerate_clap_folders(
    roots: &[PathBuf],
    cancelled: impl FnMut() -> bool,
) -> Result<FolderEnumeration, String> {
    enumerate_bundle_folders(
        roots,
        "clap",
        "clap",
        "clap folder scan cancelled",
        FolderBounds {
            max_roots: MAX_USER_ROOTS,
            max_entries: MAX_USER_ENTRIES,
            max_directories: MAX_USER_DIRECTORIES,
            max_depth: MAX_USER_DEPTH,
            max_bundles: MAX_USER_BUNDLES,
        },
        cancelled,
    )
}

/// Inspect one macOS `.clap` bundle without executing foreign code.
pub fn inspect_clap_bundle(path: &Path) -> Result<ClapBundleIdentity, String> {
    if !path_valid(path) || path.extension().and_then(|s| s.to_str()) != Some("clap") {
        return Err("absolute bounded .clap bundle path required".into());
    }
    if !existing_plain_dir(path, "clap")? {
        return Err("clap bundle not found".into());
    }
    let canonical_path =
        fs::canonicalize(path).map_err(|e| format!("clap bundle canonicalization failed: {e}"))?;
    if !path_valid(&canonical_path) {
        return Err("clap bundle canonical path invalid".into());
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.contains('\0'))
        .ok_or("clap bundle name invalid")?
        .to_string();

    let info_path = canonical_path.join("Contents/Info.plist");
    let (info_plist_sha256, bundle_identifier, executable_name) =
        match fs::symlink_metadata(&info_path) {
            Ok(_) => {
                plain_file_path(&info_path, "clap")?;
                let info_bytes = file_bytes(&info_path, MAX_INFO_PLIST_BYTES)?;
                let info_sha = hash(&info_bytes);
                let (bundle_id, exec_opt) = parse_info_plist_bundle_strings(&info_bytes);
                let exec_name = exec_opt.unwrap_or_else(|| stem.clone());
                (Some(info_sha), bundle_id, exec_name)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None, stem.clone()),
            Err(e) => return Err(format!("clap Info.plist unavailable: {e}")),
        };

    if executable_name.contains('/')
        || executable_name.contains('\\')
        || executable_name == "."
        || executable_name == ".."
    {
        return Err("invalid clap CFBundleExecutable".into());
    }

    let executable_relative_path = format!("Contents/MacOS/{executable_name}");
    let executable_path = canonical_path.join(&executable_relative_path);
    plain_file_path(&executable_path, "clap")?;
    let (executable_sha256, thin_arm64_module) = inspect_file_and_stream_sha256(&executable_path)
        .map_err(|e| format!("clap bundle Mach-O: {e}"))?;

    Ok(ClapBundleIdentity {
        supplied_path: path.to_path_buf(),
        canonical_path,
        bundle_name: stem,
        bundle_identifier,
        info_plist_sha256,
        executable_relative_path,
        executable_sha256,
        thin_arm64_module,
    })
}

impl ClapBundleIdentity {
    /// Revalidate this bundle on disk without executing foreign code.
    pub fn unchanged(&self) -> Result<(), String> {
        let current = inspect_clap_bundle(&self.supplied_path)?;
        if current.canonical_path != self.canonical_path
            || current.info_plist_sha256 != self.info_plist_sha256
            || current.executable_relative_path != self.executable_relative_path
            || current.executable_sha256 != self.executable_sha256
        {
            return Err("clap bundle changed on disk; rescan required".into());
        }
        Ok(())
    }
}

/// Enumerate and statically inspect all `.clap` bundles in explicit roots.
pub fn scan_clap_folders(
    roots: &[PathBuf],
    mut cancelled: impl FnMut() -> bool,
) -> Result<ClapFolderScanReport, String> {
    let enumeration = enumerate_clap_folders(roots, &mut cancelled)?;
    let mut results = Vec::with_capacity(enumeration.bundles.len());
    for bundle in enumeration.bundles {
        if cancelled() {
            return Err("clap folder scan cancelled".into());
        }
        let outcome = inspect_clap_bundle(&bundle);
        results.push((bundle, outcome));
    }
    Ok(ClapFolderScanReport {
        results,
        skipped_links: enumeration.skipped_links,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = crate::test_temp::unique_path("hex-clap-user-folder", "");
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn thin_arm64_module_bytes() -> Vec<u8> {
        let mut b = vec![0u8; 56];
        for (at, n) in [
            (0, 0xfeedfacf_u32),
            (4, 0x0100000c),
            (12, 6), // MH_DYLIB
            (16, 1),
            (20, 24),
            (32, 0x1b), // LC_UUID
            (36, 24),
        ] {
            b[at..at + 4].copy_from_slice(&n.to_le_bytes());
        }
        b[40..56].fill(7);
        b
    }

    fn write_clap_bundle(root: &Path, name: &str, bundle_id: &str, exec_bytes: &[u8]) -> PathBuf {
        let bundle = root.join(format!("{name}.clap"));
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>{bundle_id}</string>
    <key>CFBundleExecutable</key>
    <string>{name}</string>
</dict>
</plist>"#
        );
        fs::write(bundle.join("Contents/Info.plist"), plist).unwrap();
        fs::write(bundle.join(format!("Contents/MacOS/{name}")), exec_bytes).unwrap();
        bundle
    }

    #[test]
    fn macos_clap_scan_paths_resolves_system_user_and_custom_roots() {
        let custom = PathBuf::from("/tmp/custom-clap");
        let roots = macos_clap_scan_paths(true, true, Some(custom.clone())).unwrap();
        assert_eq!(roots.len(), 3);
        assert_eq!(roots[0], PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
        assert!(roots[1].ends_with("Library/Audio/Plug-Ins/CLAP"));
        assert_eq!(roots[2], custom);
    }

    #[test]
    fn enumeration_stops_at_clap_bundles_skips_links_and_enforces_bounds() {
        let f = Fixture::new();
        let first = f.0.join("vendor/Synth.clap");
        let second = f.0.join("Delay.clap");
        fs::create_dir_all(first.join("Contents/Inner.clap")).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(f.0.join("not-a-bundle.clap"), b"plain file").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&first, f.0.join("alias.clap")).unwrap();

        let found = enumerate_clap_folders(&[f.0.clone(), f.0.join("absent")], || false).unwrap();
        assert_eq!(found.bundles, vec![second, first]);
        #[cfg(unix)]
        assert_eq!(found.skipped_links, 1);

        assert!(
            enumerate_clap_folders(std::slice::from_ref(&f.0), || true)
                .unwrap_err()
                .contains("cancelled")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&f.0, f.0.join("linked-root")).unwrap();
            assert!(enumerate_clap_folders(&[f.0.join("linked-root")], || false).is_err());
        }
        assert!(enumerate_clap_folders(&[PathBuf::from("relative/clap")], || false).is_err());
    }

    #[test]
    fn inspect_and_scan_validate_macho_bundles_and_detect_modifications() {
        let f = Fixture::new();
        let good = write_clap_bundle(
            &f.0,
            "HexClapSynth",
            "org.portalsurfer.hex.clap.synth",
            &thin_arm64_module_bytes(),
        );
        let bad = write_clap_bundle(&f.0, "CorruptClap", "org.hex.bad", b"not macho bytes");

        let report = scan_clap_folders(std::slice::from_ref(&f.0), || false).unwrap();
        assert_eq!(report.results.len(), 2);

        let good_res = report
            .results
            .iter()
            .find(|(p, _)| p == &good)
            .unwrap()
            .1
            .as_ref()
            .expect("valid clap bundle");
        assert_eq!(good_res.bundle_name, "HexClapSynth");
        assert_eq!(
            good_res.bundle_identifier.as_deref(),
            Some("org.portalsurfer.hex.clap.synth")
        );
        assert!(good_res.thin_arm64_module);
        assert!(good_res.info_plist_sha256.is_some());
        assert_eq!(good_res.unchanged(), Ok(()));

        // Mutating the executable invalidates unchanged().
        let mut modified = thin_arm64_module_bytes();
        modified[40] = 99;
        fs::write(good.join("Contents/MacOS/HexClapSynth"), modified).unwrap();
        assert!(good_res.unchanged().is_err());

        let bad_res = &report.results.iter().find(|(p, _)| p == &bad).unwrap().1;
        assert!(bad_res.as_ref().unwrap_err().contains("Mach-O"));
    }

    fn build_bplist_dict(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"bplist00");
        let count = entries.len();
        let num_objects = 1 + count * 2;
        let mut offsets = Vec::with_capacity(num_objects);

        offsets.push(out.len());
        assert!(count < 15);
        out.push(0xd0 | (count as u8));
        for i in 0..count {
            out.push((1 + i) as u8);
        }
        for i in 0..count {
            out.push((1 + count + i) as u8);
        }

        let push_ascii_string = |buf: &mut Vec<u8>, s: &str| {
            let b = s.as_bytes();
            if b.len() < 15 {
                buf.push(0x50 | (b.len() as u8));
            } else {
                buf.push(0x5f);
                buf.push(0x10);
                buf.push(b.len() as u8);
            }
            buf.extend_from_slice(b);
        };

        for (k, _) in entries {
            offsets.push(out.len());
            push_ascii_string(&mut out, k);
        }
        for (_, v) in entries {
            offsets.push(out.len());
            push_ascii_string(&mut out, v);
        }

        let offset_table_offset = out.len() as u64;
        for off in offsets {
            out.extend_from_slice(&(off as u16).to_be_bytes());
        }
        out.extend_from_slice(&[0u8; 6]);
        out.push(2);
        out.push(1);
        out.extend_from_slice(&(num_objects as u64).to_be_bytes());
        out.extend_from_slice(&0_u64.to_be_bytes());
        out.extend_from_slice(&offset_table_offset.to_be_bytes());
        out
    }

    fn thin_x86_64_module_bytes() -> Vec<u8> {
        let mut b = thin_arm64_module_bytes();
        b[4..8].copy_from_slice(&0x0100_0007_u32.to_le_bytes()); // CPU_TYPE_X86_64
        b[8..12].copy_from_slice(&3_u32.to_le_bytes()); // CPU_SUBTYPE_X86_64_ALL
        b
    }

    fn universal_fat_bytes(slices: &[(u32, u32, &[u8])]) -> Vec<u8> {
        let header_len = (8 + slices.len() * 20 + 7) & !7;
        let mut out = vec![0u8; header_len];
        out[0..4].copy_from_slice(&FAT_MAGIC.to_be_bytes());
        out[4..8].copy_from_slice(&(slices.len() as u32).to_be_bytes());
        for (i, (cputype, subtype, slice_bytes)) in slices.iter().enumerate() {
            let offset = out.len() as u32;
            let size = slice_bytes.len() as u32;
            let at = 8 + i * 20;
            out[at..at + 4].copy_from_slice(&cputype.to_be_bytes());
            out[at + 4..at + 8].copy_from_slice(&subtype.to_be_bytes());
            out[at + 8..at + 12].copy_from_slice(&offset.to_be_bytes());
            out[at + 12..at + 16].copy_from_slice(&size.to_be_bytes());
            out[at + 16..at + 20].copy_from_slice(&3_u32.to_be_bytes());
            out.extend_from_slice(slice_bytes);
        }
        out
    }

    #[test]
    fn plist_parser_handles_binary_plists_xml_entities_and_non_string_values() {
        let f = Fixture::new();

        let bplist_bundle = f.0.join("BinaryPlist.clap");
        fs::create_dir_all(bplist_bundle.join("Contents/MacOS")).unwrap();
        let bplist = build_bplist_dict(&[
            ("CFBundleIdentifier", "com.vendor.binary-clap"),
            ("CFBundleExecutable", "RealExec"),
        ]);
        fs::write(bplist_bundle.join("Contents/Info.plist"), &bplist).unwrap();
        fs::write(
            bplist_bundle.join("Contents/MacOS/RealExec"),
            thin_arm64_module_bytes(),
        )
        .unwrap();
        let inspected = inspect_clap_bundle(&bplist_bundle).expect("binary plist accepted");
        assert_eq!(
            inspected.bundle_identifier.as_deref(),
            Some("com.vendor.binary-clap")
        );
        assert_eq!(
            inspected.executable_relative_path,
            "Contents/MacOS/RealExec"
        );
        assert!(inspected.thin_arm64_module);

        let xml_bundle = f.0.join("XmlEntities.clap");
        fs::create_dir_all(xml_bundle.join("Contents/MacOS")).unwrap();
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <true/>
    <key>UnrelatedKey</key>
    <string>must-not-be-stolen</string>
    <key>Nested</key>
    <dict>
        <key>CFBundleIdentifier</key>
        <string>must-not-leak-from-nested</string>
    </dict>
    <key>CFBundleExecutable</key>
    <string>Synth &amp; FX</string>
</dict>
</plist>"#;
        fs::write(xml_bundle.join("Contents/Info.plist"), xml).unwrap();
        fs::write(
            xml_bundle.join("Contents/MacOS/Synth & FX"),
            thin_arm64_module_bytes(),
        )
        .unwrap();
        let inspected_xml = inspect_clap_bundle(&xml_bundle).expect("xml entities accepted");
        assert_eq!(inspected_xml.bundle_identifier, None);
        assert_eq!(
            inspected_xml.executable_relative_path,
            "Contents/MacOS/Synth & FX"
        );
    }

    #[test]
    fn macho_validation_rejects_x86_64_only_java_class_and_truncation_and_streams_over_16_mib() {
        let f = Fixture::new();

        let x86_thin = write_clap_bundle(
            &f.0,
            "IntelOnly",
            "com.vendor.intel",
            &thin_x86_64_module_bytes(),
        );
        assert!(
            inspect_clap_bundle(&x86_thin)
                .unwrap_err()
                .contains("arm64")
        );

        let mut java_class = vec![0u8; 64];
        java_class[0..4].copy_from_slice(&[0xca, 0xfe, 0xba, 0xbe]);
        java_class[4..8].copy_from_slice(&[0x00, 0x00, 0x00, 0x34]);
        let java_bundle = write_clap_bundle(&f.0, "FakeJava", "com.vendor.java", &java_class);
        assert!(inspect_clap_bundle(&java_bundle).is_err());

        let arm64 = thin_arm64_module_bytes();
        let x86 = thin_x86_64_module_bytes();
        let universal = universal_fat_bytes(&[(0x0100_0007, 3, &x86), (CPU_TYPE_ARM64, 0, &arm64)]);
        let uni_bundle = write_clap_bundle(&f.0, "Universal", "com.vendor.uni", &universal);
        let uni_id = inspect_clap_bundle(&uni_bundle).expect("universal arm64 accepted");
        assert!(!uni_id.thin_arm64_module);
        assert_eq!(uni_id.executable_sha256, hash(&universal));

        let x86_fat = universal_fat_bytes(&[(0x0100_0007, 3, &x86)]);
        let x86_fat_bundle = write_clap_bundle(&f.0, "IntelFat", "com.vendor.if", &x86_fat);
        assert!(
            inspect_clap_bundle(&x86_fat_bundle)
                .unwrap_err()
                .contains("arm64")
        );

        let truncated = &arm64[..48];
        let trunc_bundle = write_clap_bundle(&f.0, "Truncated", "com.vendor.trunc", truncated);
        assert!(inspect_clap_bundle(&trunc_bundle).is_err());

        let big_bundle = write_clap_bundle(&f.0, "LargePlugin", "com.vendor.large", &arm64);
        let big_exec = big_bundle.join("Contents/MacOS/LargePlugin");
        {
            let file = fs::OpenOptions::new().write(true).open(&big_exec).unwrap();
            file.set_len(18 * 1024 * 1024).unwrap();
        }
        let big_id = inspect_clap_bundle(&big_bundle).expect(">16 MiB sparse arm64 accepted");
        assert!(big_id.thin_arm64_module);
        assert_eq!(big_id.executable_sha256.len(), 64);
        assert_eq!(big_id.unchanged(), Ok(()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tmp_and_var_system_root_aliases_work_while_user_symlinks_fail() {
        let raw_dir = crate::test_temp::unique_path("hex-clap-macos-alias", "");
        fs::create_dir(&raw_dir).unwrap();
        let bundle = write_clap_bundle(
            &raw_dir,
            "AliasPlugin",
            "com.vendor.alias",
            &thin_arm64_module_bytes(),
        );
        let found = enumerate_clap_folders(std::slice::from_ref(&raw_dir), || false)
            .expect("uncanonicalized macOS temp root (/var or /tmp) must succeed");
        assert_eq!(found.bundles, vec![bundle.clone()]);
        assert!(inspect_clap_bundle(&bundle).is_ok());

        let linked_root = raw_dir.join("symlink-root");
        std::os::unix::fs::symlink(&raw_dir, &linked_root).unwrap();
        assert!(
            enumerate_clap_folders(std::slice::from_ref(&linked_root), || false).is_err(),
            "user symlink under macOS system alias must still be refused"
        );
        let _ = fs::remove_dir_all(&raw_dir);
    }
}
