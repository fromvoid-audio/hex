//! Shared bounded plugin-folder enumeration with symlink containment and macOS
//! `/tmp`/`/var` system-root alias support.
//!
//! Used by both `hex-clap-scan` (`user_folder.rs`) and `hex-plugin-catalog`
//! (`roots.rs`) so VST3 and CLAP folder discovery enforce identical path,
//! depth, directory, entry, bundle, and symlink bounds.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_PATH_COMPONENTS: usize = 64;

/// Bounded traversal limits for [`enumerate_bundle_folders`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderBounds {
    pub max_roots: usize,
    pub max_entries: usize,
    pub max_directories: usize,
    pub max_depth: usize,
    pub max_bundles: usize,
}

/// Deterministic bounded bundle discovery result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderEnumeration {
    pub bundles: Vec<PathBuf>,
    pub skipped_links: usize,
}

/// Validate a bounded, absolute, NUL-free, `..`-free filesystem path.
pub fn path_valid(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|s| s.len() <= MAX_PATH_BYTES && !s.contains('\0'))
        && path.components().count() <= MAX_PATH_COMPONENTS
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

/// Recognize macOS OS-owned `/tmp` -> `/private/tmp` and `/var` ->
/// `/private/var` root symlinks without admitting user symlinks beneath them.
#[cfg(target_os = "macos")]
pub fn is_macos_system_root_alias(prefix: &Path) -> bool {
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
pub fn is_macos_system_root_alias(_prefix: &Path) -> bool {
    false
}

/// Verify that `path` is either absent (`Ok(false)`) or an existing directory
/// with no user-symlinked ancestor components (`Ok(true)`).
pub fn existing_plain_dir(path: &Path, label: &str) -> Result<bool, String> {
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

/// Verify that `path` points to an existing regular file with no user-symlinked
/// ancestor components.
pub fn plain_file_path(path: &Path, label: &str) -> Result<(), String> {
    if !path_valid(path) {
        return Err(format!("invalid {label} member path"));
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let info = fs::symlink_metadata(&prefix)
            .map_err(|e| format!("{label} member unavailable: {e}"))?;
        if info.file_type().is_symlink() && !is_macos_system_root_alias(&prefix) {
            return Err(format!("linked {label} bundle component refused"));
        }
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{label} file unavailable: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{label} executable is not a regular file"));
    }
    Ok(())
}

/// Resolve selected macOS plugin roots (`/Library/Audio/Plug-Ins/<folder>`,
/// `~/Library/Audio/Plug-Ins/<folder>`, and an optional custom directory).
pub fn macos_standard_bundle_roots(
    folder_name: &str,
    system: bool,
    user: bool,
    custom: Option<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::new();
    if system {
        roots.push(PathBuf::from(format!(
            "/Library/Audio/Plug-Ins/{folder_name}"
        )));
    }
    if user {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("user home unavailable")?;
        if !path_valid(&home) {
            return Err("user home path invalid".into());
        }
        roots.push(home.join(format!("Library/Audio/Plug-Ins/{folder_name}")));
    }
    roots.extend(custom);
    Ok(roots)
}

/// Deterministically enumerate plugin bundles with file extension `extension`
/// beneath explicit `roots`. Never follows symlinks and never descends inside a
/// matched bundle directory.
pub fn enumerate_bundle_folders(
    roots: &[PathBuf],
    extension: &str,
    label: &str,
    cancel_message: &str,
    bounds: FolderBounds,
    mut cancelled: impl FnMut() -> bool,
) -> Result<FolderEnumeration, String> {
    if roots.is_empty() || roots.len() > bounds.max_roots {
        return Err(format!("one to three {label} folders required"));
    }
    let mut pending = Vec::new();
    for root in roots {
        if cancelled() {
            return Err(cancel_message.into());
        }
        if root.extension().and_then(|s| s.to_str()) == Some(extension) {
            return Err(format!("select folders containing {label} bundles"));
        }
        if existing_plain_dir(root, label)? && !pending.iter().any(|(path, _)| path == root) {
            pending.push((root.clone(), 0));
        }
    }
    let mut result = FolderEnumeration {
        bundles: Vec::new(),
        skipped_links: 0,
    };
    let mut entries = 0_usize;
    let mut directories = 0_usize;
    while let Some((directory, depth)) = pending.pop() {
        if cancelled() {
            return Err(cancel_message.into());
        }
        if !existing_plain_dir(&directory, label)? {
            return Err(format!("{label} folder disappeared during enumeration"));
        }
        directories += 1;
        if directories > bounds.max_directories {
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
                return Err(cancel_message.into());
            }
            entries += 1;
            if entries > bounds.max_entries {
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
                if result.bundles.len() > bounds.max_bundles {
                    return Err(format!("{label} bundle capacity exceeded"));
                }
            } else {
                if depth == bounds.max_depth {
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
