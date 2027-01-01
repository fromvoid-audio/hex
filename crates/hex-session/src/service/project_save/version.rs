//! Ordinary Save reuses the latest build for one hour after publication.
//! The sibling scan selects a candidate. It never grants overwrite permission.

use super::*;
use crate::service::BuildTarget;
use hex_project::{BeatTime, Tempo};
use std::time::SystemTime;

pub(super) fn project_bpm(project: &Project) -> Tempo {
    project.tempo_map().tempo_at(BeatTime::ZERO)
}

fn suffix(tempo: Tempo) -> String {
    let micros = tempo.micro_bpm();
    let mut suffix = format!("_{}", micros / 1_000_000);
    let fraction = micros % 1_000_000;
    if fraction != 0 {
        suffix.push('_');
        suffix.push_str(format!("{fraction:06}").trim_end_matches('0'));
    }
    suffix
}

fn bare_base(base: &str, previous: Option<Tempo>) -> &str {
    previous
        .and_then(|tempo| base.strip_suffix(&suffix(tempo)))
        .filter(|s| !s.is_empty())
        .unwrap_or(base)
}

fn named_path(path: &Path, stem: &str) -> Result<PathBuf, String> {
    let mut name = std::ffi::OsString::from(stem);
    if let Some(ext) = path.extension() {
        name.push(".");
        name.push(ext);
    }
    let path = path.with_file_name(name);
    if path.as_os_str().len() > hex_storage::project_name::MAX_PROJECT_PATH_BYTES {
        return Err("project path exceeds the 4096-byte limit".into());
    }
    hex_storage::project_name::check(&path).map_err(display)?;
    Ok(path)
}

/// First Save and Save As share a folder stem even with a manual build number.
pub(super) fn named_destination(path: &Path, tempo: Tempo) -> Result<(PathBuf, PathBuf), String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("choose a valid project name")?;
    let (base, build) = numbered(stem).map_or((stem, ""), |(base, _)| (base, &stem[base.len()..]));
    let suffix = suffix(tempo);
    let base = base.strip_suffix(&suffix).unwrap_or(base);
    let folder = named_path(path, &format!("{base}{suffix}"))?;
    let document = named_path(path, &format!("{base}{suffix}{build}"))?;
    Ok((folder, document))
}

pub(super) fn remember_bpm(handle: &mut DocumentHandle, tempo: Option<Tempo>) {
    if let Some(tempo) = tempo {
        hex_storage::project_name::record_build_bpm(&handle.path, tempo);
        handle.build_bpm = Some(tempo);
    }
}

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
    let (_, highest) = highest_version(&handle.path, handle.build_bpm, cancellation)?;
    Ok(digits.parse::<u64>() == Ok(highest))
}

pub(in crate::service) fn save_version(
    target: BuildTarget,
    project: Arc<Project>,
    source: Option<&DocumentHandle>,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
    collect: bool,
) -> Result<(DocumentHandle, SaveCurrentCommit), String> {
    let bpm = target.include_bpm.then(|| project_bpm(&project));
    let destination = match (target.chosen, source) {
        (Some(path), None) => {
            let path = crate::service::absolute_document_path(&path)?;
            let (folder, path) = if let Some(tempo) = bpm {
                match std::fs::symlink_metadata(&path) {
                    Ok(_) => return Err("project destination already exists".into()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(display(error)),
                }
                named_destination(&path, tempo)?
            } else {
                (path.clone(), path)
            };
            let version = next_version(&path, bpm, bpm, cancellation)?;
            cancellation.start_writing()?;
            Destination::prepare_version(folder, &version).map_err(display)?
        }
        (None, Some(handle)) => {
            handle
                .token
                .check_unchanged(&handle.path)
                .map_err(display)?;
            let version = next_version(&handle.path, handle.build_bpm, bpm, cancellation)?;
            if collect
                && project_folder::root_for_document(&handle.path)
                    .map_err(display)?
                    .is_none()
            {
                let folder = if let Some(tempo) = bpm {
                    named_destination(&version, tempo)?.0
                } else {
                    version.clone()
                };
                cancellation.start_writing()?;
                Destination::prepare_version(folder, &version).map_err(display)?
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
    remember_bpm(&mut handle, bpm);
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
    previous: Option<Tempo>,
    cancellation: &RequestCancellation,
) -> Result<(&'a str, u64), String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("choose a valid project name with save as")?;
    let (base, digits) = numbered(stem).unwrap_or((stem, "0"));
    let original = base;
    let base = bare_base(base, previous);
    let mut highest = digits.parse::<u64>().map_err(|_| OVERFLOW)?;
    let parent = path.parent().ok_or("project needs a parent folder")?;
    for entry in std::fs::read_dir(parent).map_err(display)? {
        if cancellation.is_cancelled() {
            return Err("save cancelled".into());
        }
        let entry = entry.map_err(display)?;
        let name = entry.file_name();
        let sibling = Path::new(&name);
        if sibling.extension() == path.extension()
            && let Some((other, digits)) = sibling
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(numbered)
            && (other == original
                || other == base
                || (other
                    .strip_prefix(base)
                    .is_some_and(|tail| tail.starts_with('_'))
                    && bare_base(other, hex_storage::project_name::build_bpm(&entry.path()))
                        == base))
        {
            highest = highest.max(digits.parse().map_err(|_| OVERFLOW)?);
        }
    }
    Ok((base, highest))
}

fn next_version(
    path: &Path,
    previous: Option<Tempo>,
    bpm: Option<Tempo>,
    cancellation: &RequestCancellation,
) -> Result<PathBuf, String> {
    let (base, highest) = highest_version(path, previous, cancellation)?;
    let next = highest.checked_add(1).ok_or(OVERFLOW)?;
    let suffix = bpm.map(suffix).unwrap_or_default();
    named_path(path, &format!("{base}{suffix}_b{next}"))
}
