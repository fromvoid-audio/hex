//! Prepare a portable, editable browser item on the control worker. Immutable
//! sample copies can be shared by sibling items. Publish the item last so no
//! visible entry can refer to an unfinished copy.
use super::{
    LibraryItemKind, RequestCancellation, WorkerAudioSink, plugin_state_save, project_save,
};
use hex_project::{AssetFingerprint, ClipId, Project, TrackId, TrackSelectionIds};
use hex_storage::project_folder;
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

pub(super) struct Item {
    pub path: PathBuf,
    pub project: Project,
}

/// Prepare the media for an editable library item before publishing it in
/// another directory. Leave the source samples available to sibling items.
pub fn collect_library_item_media(source: &Path, directory: &Path) -> std::io::Result<()> {
    use std::io::Error;
    let parent = source
        .parent()
        .ok_or_else(|| Error::other("missing library folder"))?;
    let (project, token) =
        hex_storage::library_item::load_with_token(source).map_err(Error::other)?;
    for asset in project.assets() {
        // The library decoder requires a single filename inside samples/.
        let name = asset
            .path()
            .file_name()
            .ok_or_else(|| Error::other("invalid sample name"))?;
        let expected = asset
            .source_fingerprint()
            .ok_or_else(|| Error::other("missing sample fingerprint"))?;
        let original = parent.join(asset.path());
        if !std::fs::symlink_metadata(parent.join(project_folder::SAMPLES))?.is_dir()
            || !std::fs::symlink_metadata(&original)?.is_file()
            || hex_media::source_file_fingerprint(&original, expected.byte_len(), || false)
                .map_err(Error::other)?
                != expected
        {
            return Err(Error::other(
                "library sample changed · relink before moving",
            ));
        }
        project_folder::collect_sample(directory, Path::new(name), &original, || false)
            .map_err(Error::other)?;
        if hex_media::source_file_fingerprint(
            &directory.join(asset.path()),
            expected.byte_len(),
            || false,
        )
        .map_err(Error::other)?
            != expected
        {
            return Err(Error::other("sample changed during collection · try again"));
        }
    }
    token.check_unchanged(source).map_err(Error::other)
}

pub(super) struct Selection {
    pub track: TrackId,
    pub clip: Option<ClipId>,
}

impl Selection {
    pub(super) fn capture(
        &self,
        project: &Project,
        base: Option<&Path>,
        directory: &Path,
        context: hex_engine::AudioSourceContext,
        cancellation: &RequestCancellation,
        audio: Option<&mut (dyn WorkerAudioSink + 'static)>,
    ) -> Result<Item, String> {
        let current = if let Some(audio) = audio {
            let ids = TrackSelectionIds::new(&[self.track]).map_err(project_save::display)?;
            plugin_state_save::project_with_current_plugins(
                project,
                &ids,
                context,
                cancellation,
                audio,
                "library save cancelled",
            )?
        } else {
            None
        };
        let project = current.as_ref().unwrap_or(project);
        let row = project.track(self.track).ok_or("track no longer exists")?;
        let base = base.unwrap_or(Path::new(std::path::MAIN_SEPARATOR_STR));
        let (kind, name, isolated) = match self.clip {
            Some(id) => (
                LibraryItemKind::Clip,
                project
                    .clip_name(id)
                    .filter(|n| !n.is_empty() && *n != "clip")
                    .unwrap_or(row.name()),
                project.clip_as_project(self.track, id, base),
            ),
            None => (
                LibraryItemKind::Track,
                row.name(),
                project.library_track_as_project(self.track, base),
            ),
        };
        let isolated = isolated.map_err(project_save::display)?;
        let path = crate::bounce_path::available_path(directory, name, kind.extension())?;
        let project = collect(isolated, directory, cancellation)?;
        Ok(Item { path, project })
    }
}

fn collect(
    project: Project,
    directory: &Path,
    cancellation: &RequestCancellation,
) -> Result<Project, String> {
    let cancelled = || cancellation.is_cancelled();
    let mut paths = Vec::new();
    let mut fingerprints = Vec::new();
    for asset in project.assets() {
        let source = asset.path();
        let fingerprint =
            hex_media::source_file_fingerprint(source, AssetFingerprint::MAX_BYTE_LEN, cancelled)
                .map_err(|e| format!("could not read library sample · {e}"))?;
        if asset
            .source_fingerprint()
            .is_some_and(|expected| expected != fingerprint)
        {
            return Err("sample changed · relink before saving to the library".into());
        }
        let mut name = String::with_capacity(70);
        for b in fingerprint.sha256() {
            write!(name, "{b:02x}").map_err(project_save::display)?;
        }
        if let Some(ext) = source
            .extension()
            .and_then(|e| e.to_str())
            .filter(|ext| ext.len() <= 12 && ext.bytes().all(|c| c.is_ascii_alphanumeric()))
        {
            name.push('.');
            name.push_str(&ext.to_ascii_lowercase());
        }
        let relative = Path::new(project_folder::SAMPLES).join(&name);
        project_folder::collect_sample(directory, Path::new(&name), source, cancelled)
            .map_err(project_save::display)?;
        if hex_media::source_file_fingerprint(
            &directory.join(&relative),
            fingerprint.byte_len(),
            cancelled,
        )
        .map_err(project_save::display)?
            != fingerprint
        {
            return Err("sample changed during collection · save again".into());
        }
        paths.push((asset.id(), relative));
        fingerprints.push((asset.id(), fingerprint));
    }
    project
        .with_asset_paths(paths)
        .and_then(|p| p.with_asset_fingerprints(fingerprints))
        .map_err(project_save::display)
}

pub(super) fn read_preview(path: &Path, rate: u32) -> Result<Vec<[f32; 2]>, String> {
    let frames = (hex_storage::library_item::PREVIEW_SECONDS * rate) as usize;
    let decoded =
        hex_media::decode_wav_file(path, hex_media::Limits::new(frames * 8 + 65536, frames))
            .map_err(project_save::display)?;
    let audio = decoded.audio().frames();
    // Avoid waiting through leading rests. Leave a short lead-in for attacks.
    let first = audio
        .iter()
        .position(|pair| pair.iter().any(|v| v.abs() > 0.00003))
        .ok_or("no audible signal")?;
    Ok(audio[first.saturating_sub(rate as usize / 200)..].to_vec())
}
