//! Bounded installed-location enumeration. Never loads code or enters bundles.
use crate::{MAX_MODULES, PluginFormat, path_valid};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};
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
    let folder = format.macos_folder_name();
    let mut roots = Vec::new();
    if system {
        roots.push(PathBuf::from(format!("/Library/Audio/Plug-Ins/{folder}")));
    }
    if user {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("user home unavailable")?;
        if !path_valid(&home) {
            return Err("user home path invalid".into());
        }
        roots.push(home.join(format!("Library/Audio/Plug-Ins/{folder}")));
    }
    roots.extend(custom);
    Ok(roots)
}

#[cfg(target_os = "macos")]
fn is_macos_system_root_alias(prefix: &Path) -> bool {
    let expected_private = if prefix == Path::new("/tmp") {
        Path::new("/private/tmp")
    } else if prefix == Path::new("/var") {
        Path::new("/private/var")
    } else {
        return false;
    };
    let Ok(target) = fs::read_link(prefix) else {
        return false;
    };
    let resolved = if target.is_absolute() {
        target
    } else {
        Path::new("/").join(target)
    };
    resolved == expected_private
        && fs::symlink_metadata(expected_private)
            .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
}

#[cfg(not(target_os = "macos"))]
fn is_macos_system_root_alias(_prefix: &Path) -> bool {
    false
}

fn existing_root(format: PluginFormat, path: &Path) -> Result<bool, String> {
    let label = format.as_str();
    if !path_valid(path) {
        return Err(format!("invalid {label} folder path"));
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(info) if info.is_dir() && !info.file_type().is_symlink() => {}
            Ok(info) if info.file_type().is_symlink() && is_macos_system_root_alias(&prefix) => {}
            Ok(_) => {
                return Err(format!(
                    "{label} folder has linked or non-directory component: {}",
                    prefix.display()
                ));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(format!("{label} folder unavailable: {e}")),
        }
    }
    Ok(true)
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
    mut cancelled: impl FnMut() -> bool,
) -> Result<Enumeration, String> {
    let label = format.as_str();
    let extension = format.bundle_extension();
    if roots.is_empty() || roots.len() > 3 {
        return Err(format!("one to three {label} folders required"));
    }
    let mut pending = Vec::new();
    for root in roots {
        if cancelled() {
            return Err("folder scan cancelled".into());
        }
        if root.extension().and_then(|s| s.to_str()) == Some(extension) {
            return Err(format!("select folders containing {label} bundles"));
        }
        if existing_root(format, root)? && !pending.iter().any(|(path, _)| path == root) {
            pending.push((root.clone(), 0));
        }
    }
    let mut result = Enumeration {
        bundles: Vec::new(),
        skipped_links: 0,
    };
    let mut entries = 0;
    let mut directories = 0;
    while let Some((directory, depth)) = pending.pop() {
        if cancelled() {
            return Err("folder scan cancelled".into());
        }
        // Recheck before traversal; native module admission also independently
        // rejects linked/changed paths immediately before loading selected code.
        if !existing_root(format, &directory)? {
            return Err(format!("{label} folder disappeared during enumeration"));
        }
        directories += 1;
        if directories > MAX_DIRECTORIES {
            return Err(format!("{label} directory bound exceeded"));
        }
        let mut children = Vec::new();
        for entry in fs::read_dir(&directory).map_err(|e| {
            format!(
                "{label} folder listing failed at {}: {e}",
                directory.display()
            )
        })? {
            if cancelled() {
                return Err("folder scan cancelled".into());
            }
            entries += 1;
            if entries > MAX_ENTRIES {
                return Err(format!("{label} folder entry bound exceeded"));
            }
            let entry = entry.map_err(|e| format!("{label} folder entry failed: {e}"))?;
            let path = entry.path();
            if !path_valid(&path) {
                return Err(format!("{label} folder member path invalid or oversized"));
            }
            let kind = entry
                .file_type()
                .map_err(|e| format!("{label} folder member unavailable: {e}"))?;
            if kind.is_symlink() {
                result.skipped_links += 1;
                continue;
            }
            if !kind.is_dir() {
                continue;
            }
            if path.extension().and_then(|v| v.to_str()) == Some(extension) {
                if !result.bundles.contains(&path) {
                    result.bundles.push(path);
                }
                if result.bundles.len() > MAX_MODULES {
                    return Err(format!("{label} bundle capacity exceeded"));
                }
            } else {
                if depth == MAX_DEPTH {
                    return Err(format!("{label} folder depth bound exceeded"));
                }
                children.push(path);
            }
        }
        children.sort();
        pending.extend(children.into_iter().rev().map(|path| (path, depth + 1)));
    }
    result.bundles.sort();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_temp::TestTempDir;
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
        for n in 0..=MAX_MODULES {
            fs::create_dir(modules.join(format!("{n}.vst3"))).unwrap();
        }
        assert!(
            enumerate(&[modules], || false)
                .unwrap_err()
                .contains("capacity")
        );
        let depth = f.0.join("depth");
        let mut path = depth.clone();
        fs::create_dir(&path).unwrap();
        for _ in 0..=MAX_DEPTH {
            path = path.join("nested");
            fs::create_dir(&path).unwrap();
        }
        assert!(enumerate(&[depth], || false).unwrap_err().contains("depth"));
        let directories = f.0.join("directories");
        fs::create_dir(&directories).unwrap();
        for n in 0..MAX_DIRECTORIES {
            fs::create_dir(directories.join(n.to_string())).unwrap();
        }
        assert!(
            enumerate(&[directories], || false)
                .unwrap_err()
                .contains("directory bound")
        );
        let entries = f.0.join("entries");
        fs::create_dir(&entries).unwrap();
        for n in 0..=MAX_ENTRIES {
            fs::write(entries.join(n.to_string()), []).unwrap();
        }
        assert!(
            enumerate(&[entries], || false)
                .unwrap_err()
                .contains("entry bound")
        );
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
