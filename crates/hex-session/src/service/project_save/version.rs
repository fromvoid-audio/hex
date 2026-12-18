//! Ordinary Save reuses the latest build for one hour after publication.
//! The sibling scan selects a candidate. It never grants overwrite permission.

use super::*;
use std::time::SystemTime;

/// Only the bound, latest numbered file can use the normal guarded Save Current
/// path. A clock rollback, missing stamp or newer sibling starts a new build.
pub(in crate::service) fn reuse_build(
    handle: &DocumentHandle,
    now: SystemTime,
    cancellation: &RequestCancellation,
) -> Result<bool, String> {
    let Some(age) = handle
        .build_start
        .and_then(|start| now.duration_since(start).ok())
    else {
        return Ok(false);
    };
    if age >= Duration::from_secs(3600) || handle.token.requires_format_upgrade() {
        return Ok(false);
    }
    let Some(digits) = build_digits(&handle.path) else {
        return Ok(false);
    };
    let (_, highest) = highest_version(&handle.path, cancellation)?;
    Ok(digits.parse::<u64>() == Ok(highest))
}

pub(in crate::service) fn save_version(
    chosen: Option<PathBuf>,
    project: Arc<Project>,
    source: Option<&DocumentHandle>,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
    collect: bool,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    let destination = match (chosen, source) {
        (Some(path), None) => {
            let path = crate::service::absolute_document_path(&path)?;
            let version = next_version(&path, cancellation)?;
            Destination::prepare_version(path, &version).map_err(display)?
        }
        (None, Some(handle)) => {
            handle
                .token
                .check_unchanged(&handle.path)
                .map_err(display)?;
            let version = next_version(&handle.path, cancellation)?;
            if collect
                && project_folder::root_for_document(&handle.path)
                    .map_err(display)?
                    .is_none()
            {
                Destination::prepare_version(version.clone(), &version).map_err(display)?
            } else {
                Destination::File(version)
            }
        }
        _ => return Err("project changed · retry saving".into()),
    };
    let (mut handle, commit) = publish_destination(
        destination,
        false,
        project,
        source,
        recovery,
        cancellation,
        collect,
    )?;
    start_build(&mut handle);
    Ok((handle, commit))
}

/// Start the hour only after publishing a numbered Save or Save As. A
/// confirmed replacement may have inherited the destination's old timestamp.
pub(super) fn start_build(handle: &mut DocumentHandle) {
    if build_digits(&handle.path).is_none() {
        return;
    }
    let start = SystemTime::now();
    hex_storage::project_name::record_build_start(&handle.path, start);
    handle.build_start = Some(start);
}

fn build_digits(path: &Path) -> Option<&str> {
    let (_, digits) = numbered(path.file_stem()?.to_str()?)?;
    Some(digits)
}

fn numbered(stem: &str) -> Option<(&str, &str)> {
    let (base, digits) = stem.rsplit_once("_b")?;
    (!base.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some((base, digits))
}

const OVERFLOW: &str = "project version number too large · choose a new name with save as";

fn highest_version<'a>(
    path: &'a Path,
    cancellation: &RequestCancellation,
) -> Result<(&'a str, u64), String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("choose a valid project name with save as")?;
    let (base, digits) = numbered(stem).unwrap_or((stem, "0"));
    let mut highest = digits.parse::<u64>().map_err(|_| OVERFLOW)?;
    let parent = path.parent().ok_or("project needs a parent folder")?;
    for entry in std::fs::read_dir(parent).map_err(display)? {
        if cancellation.is_cancelled() {
            return Err("save cancelled".into());
        }
        let name = entry.map_err(display)?.file_name();
        let sibling = Path::new(&name);
        if sibling.extension() == path.extension()
            && let Some((other, digits)) = sibling
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(numbered)
            && other == base
        {
            highest = highest.max(digits.parse().map_err(|_| OVERFLOW)?);
        }
    }
    Ok((base, highest))
}

fn next_version(path: &Path, cancellation: &RequestCancellation) -> Result<PathBuf, String> {
    let (base, highest) = highest_version(path, cancellation)?;
    let next = highest.checked_add(1).ok_or(OVERFLOW)?;
    let mut name = std::ffi::OsString::from(format!("{base}_b{next}"));
    if let Some(extension) = path.extension() {
        name.push(".");
        name.push(extension);
    }
    let version = path.with_file_name(name);
    if version.as_os_str().len() > hex_storage::project_name::MAX_PROJECT_PATH_BYTES {
        return Err("project path exceeds the 4096-byte limit".into());
    }
    hex_storage::project_name::check(&version).map_err(display)?;
    Ok(version)
}
