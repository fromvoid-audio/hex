//! Ordinary Save advances the active document only after exclusive publication.
//! The sibling scan selects a candidate. It never grants overwrite permission.

use super::*;

pub(in crate::service) fn save_version(
    chosen: Option<PathBuf>,
    project: Arc<Project>,
    source: Option<&DocumentHandle>,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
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
            Destination::File(next_version(&handle.path, cancellation)?)
        }
        _ => return Err("project changed · retry saving".into()),
    };
    publish_destination(destination, false, project, source, recovery, cancellation)
}

fn numbered(stem: &str) -> Option<(&str, &str)> {
    let (base, digits) = stem.rsplit_once("_b")?;
    (!base.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some((base, digits))
}

fn next_version(path: &Path, cancellation: &RequestCancellation) -> Result<PathBuf, String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("choose a valid project name with save as")?;
    let (base, digits) = numbered(stem).unwrap_or((stem, "0"));
    let overflow = "project version number too large · choose a new name with save as";
    let mut highest = digits.parse::<u64>().map_err(|_| overflow)?;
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
            highest = highest.max(digits.parse().map_err(|_| overflow)?);
        }
    }
    let next = highest.checked_add(1).ok_or(overflow)?;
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
