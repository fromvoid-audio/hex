//! Bounded installed-location enumeration. Never loads code or enters bundles.
//! Delegates shared traversal, path, and macOS `/tmp`/`/var` alias validation
//! to `hex_scan_supervisor::folder` (re-exported via `hex_plugin_scan::folder`).
use crate::{MAX_MODULES, PluginFormat};
use hex_plugin_scan::folder::{
    FolderBounds, enumerate_bundle_folders, macos_standard_bundle_roots,
};
use std::path::PathBuf;

const MAX_ENTRIES: usize = 4096;
const MAX_DIRECTORIES: usize = 1024;
const MAX_DEPTH: usize = 8;

#[derive(Debug)]
pub struct Enumeration {
    pub bundles: Vec<PathBuf>,
    pub skipped_links: usize,
}

/// Standard macOS local/user VST3 locations. No home or checkout fallback.
pub fn macos_standard_paths() -> Result<Vec<PathBuf>, String> {
    macos_standard_paths_for(PluginFormat::Vst3)
}

/// Standard macOS local/user locations for the requested plugin format.
pub fn macos_standard_paths_for(format: PluginFormat) -> Result<Vec<PathBuf>, String> {
    macos_scan_paths_for(format, true, true, None)
}

/// Resolve only the selected VST3 roots, before the bounded batch starts.
pub fn macos_scan_paths(
    system: bool,
    user: bool,
    custom: Option<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    macos_scan_paths_for(PluginFormat::Vst3, system, user, custom)
}

/// Resolve only the selected roots for the requested plugin format.
pub fn macos_scan_paths_for(
    format: PluginFormat,
    system: bool,
    user: bool,
    custom: Option<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    macos_standard_bundle_roots(format.macos_folder_name(), system, user, custom)
}

/// At most three VST3 roots; stop before any foreign execution on traversal/cap failure.
/// Symlinks encountered within an existing root are counted and never followed.
pub fn enumerate(
    roots: &[PathBuf],
    cancelled: impl FnMut() -> bool,
) -> Result<Enumeration, String> {
    enumerate_for(PluginFormat::Vst3, roots, cancelled)
}

/// Format-neutral bounded enumeration for VST3 or CLAP bundles.
/// Symlinks encountered within an existing root are counted and never followed.
pub fn enumerate_for(
    format: PluginFormat,
    roots: &[PathBuf],
    cancelled: impl FnMut() -> bool,
) -> Result<Enumeration, String> {
    let found = enumerate_bundle_folders(
        roots,
        format.bundle_extension(),
        format.as_str(),
        "folder scan cancelled",
        FolderBounds {
            max_roots: 3,
            max_entries: MAX_ENTRIES,
            max_directories: MAX_DIRECTORIES,
            max_depth: MAX_DEPTH,
            max_bundles: MAX_MODULES,
        },
        cancelled,
    )?;
    Ok(Enumeration {
        bundles: found.bundles,
        skipped_links: found.skipped_links,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
    use std::fs;
    struct Fixture(TestTempDir);
    impl Fixture {
        fn new() -> Self {
            Self(TestTempDir::new_canonical("hex-plugin-roots"))
        }
    }
    #[test]
    fn deterministic_nested_discovery_stops_at_bundles_and_never_follows_links() {
        let f = Fixture::new();
        let first = f.0.join("vendor/B.vst3");
        let second = f.0.join("A.vst3");
        fs::create_dir_all(first.join("Contents/NotAPlugin.vst3")).unwrap();
        fs::create_dir(&second).unwrap();
        fs::write(f.0.join("file.vst3"), b"not a bundle directory").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&first, f.0.join("alias.vst3")).unwrap();
        let found = enumerate(&[f.0.to_path_buf(), f.0.join("missing")], || false).unwrap();
        assert_eq!(found.bundles, vec![second, first]);
        #[cfg(unix)]
        assert_eq!(found.skipped_links, 1);
        assert!(
            enumerate(std::slice::from_ref(f.0.path_buf()), || true)
                .unwrap_err()
                .contains("cancelled")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&f.0, f.0.join("linked-root")).unwrap();
            assert!(enumerate(&[f.0.join("linked-root")], || false).is_err());
        }
    }
    #[test]
    fn capacity_depth_entry_and_invalid_root_fail_before_discovery() {
        let f = Fixture::new();
        let modules = f.0.join("modules");
        fs::create_dir(&modules).unwrap();
        let mut expected = Vec::new();
        for n in 0..MAX_MODULES {
            let bundle = modules.join(format!("{n}.vst3"));
            fs::create_dir(&bundle).unwrap();
            expected.push(bundle);
        }
        expected.sort();
        assert_eq!(
            enumerate(std::slice::from_ref(&modules), || false)
                .unwrap()
                .bundles,
            expected
        );
        fs::create_dir(modules.join("extra.vst3")).unwrap();
        assert!(
            enumerate(&[modules], || false)
                .unwrap_err()
                .contains("capacity")
        );

        let depth = f.0.join("depth");
        let mut path = depth.clone();
        fs::create_dir(&path).unwrap();
        for _ in 0..MAX_DEPTH {
            path = path.join("nested");
            fs::create_dir(&path).unwrap();
        }
        let deepest = path.join("last.vst3");
        fs::create_dir(&deepest).unwrap();
        assert_eq!(
            enumerate(std::slice::from_ref(&depth), || false)
                .unwrap()
                .bundles,
            [deepest]
        );
        fs::create_dir(path.join("nested")).unwrap();
        assert!(enumerate(&[depth], || false).unwrap_err().contains("depth"));

        // The root counts as a directory. Only its children count as entries.
        let entries = f.0.join("entries");
        fs::create_dir(&entries).unwrap();
        let scan = || enumerate(std::slice::from_ref(&entries), || false);
        for n in 1..MAX_DIRECTORIES {
            fs::create_dir(entries.join(n.to_string())).unwrap();
        }
        assert!(scan().unwrap().bundles.is_empty());
        let extra = entries.join("extra");
        fs::create_dir(&extra).unwrap();
        assert!(scan().unwrap_err().contains("directory bound"));
        fs::remove_dir(extra).unwrap();

        for n in MAX_DIRECTORIES..=MAX_ENTRIES {
            fs::write(entries.join(n.to_string()), []).unwrap();
        }
        assert!(scan().unwrap().bundles.is_empty());
        fs::write(entries.join("overflow"), []).unwrap();
        assert!(scan().unwrap_err().contains("entry bound"));
        assert!(enumerate(&[PathBuf::from("relative")], || false).is_err());
        let missing = enumerate(&[f.0.join("absent")], || false).unwrap();
        assert!(missing.bundles.is_empty());
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn full_catalog_refuses_new_folder_members_before_even_inspecting_tools() {
        let f = Fixture::new();
        let folder = f.0.join("folder");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(folder.join("New.vst3")).unwrap();
        let file = f.0.join("catalog.json");
        crate::storage::update(&file, |catalog| {
            for n in 0..MAX_MODULES {
                catalog.record(
                    f.0.join(format!("old{n}.vst3")),
                    Err("retained failure".into()),
                )?;
            }
            Ok(())
        })
        .unwrap();
        let before = fs::read(&file).unwrap();
        let owner = crate::worker::Cancellation::default();
        let result = crate::worker::scan_folders(
            &file,
            &f.0.join("absent-tools.app"),
            &[folder],
            owner.token(),
        );
        assert!(result.catalog.is_none());
        assert!(result.status.contains("capacity"), "{}", result.status);
        assert_eq!(fs::read(file).unwrap(), before);
    }

    #[test]
    fn clap_enumeration_discovers_only_clap_bundles_and_respects_symlink_and_depth_bounds() {
        let f = Fixture::new();
        let clap_a = f.0.join("A.clap");
        let clap_b = f.0.join("vendor/B.clap");
        let vst3 = f.0.join("C.vst3");
        fs::create_dir_all(clap_b.join("Contents/Nested.clap")).unwrap();
        fs::create_dir(&clap_a).unwrap();
        fs::create_dir(&vst3).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&clap_a, f.0.join("Link.clap")).unwrap();

        let clap_found = enumerate_for(
            PluginFormat::Clap,
            std::slice::from_ref(f.0.path_buf()),
            || false,
        )
        .unwrap();
        assert_eq!(clap_found.bundles, vec![clap_a, clap_b]);
        #[cfg(unix)]
        assert_eq!(clap_found.skipped_links, 1);

        let vst3_found = enumerate_for(
            PluginFormat::Vst3,
            std::slice::from_ref(f.0.path_buf()),
            || false,
        )
        .unwrap();
        assert_eq!(vst3_found.bundles, vec![vst3]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_tmp_and_var_system_root_aliases_work_while_user_symlinks_fail() {
        let raw_dir =
            std::env::temp_dir().join(format!("hex-catalog-macos-alias-{}", std::process::id()));
        let _ = fs::remove_dir_all(&raw_dir);
        fs::create_dir(&raw_dir).unwrap();
        let vst3 = raw_dir.join("Alias.vst3");
        fs::create_dir(&vst3).unwrap();
        let found = enumerate(std::slice::from_ref(&raw_dir), || false)
            .expect("uncanonicalized macOS /var or /tmp root must succeed");
        assert_eq!(found.bundles, vec![vst3]);

        let linked_root = raw_dir.join("linked-root");
        std::os::unix::fs::symlink(&raw_dir, &linked_root).unwrap();
        assert!(
            enumerate(std::slice::from_ref(&linked_root), || false).is_err(),
            "user symlink under macOS system alias must still be refused"
        );
        let _ = fs::remove_dir_all(&raw_dir);
    }
}
