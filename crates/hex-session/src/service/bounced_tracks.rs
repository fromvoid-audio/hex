//! Original tracks kept as small projects when a bounce prints them.
//!
//! A saved project keeps them in its own `bounced tracks` folder, next to its
//! samples. The browser lists them like any project, and dragging a track in
//! brings the original back. An unsaved project has no folder yet, so they wait
//! in the app's media folder, beside its bounced audio, until the first save.
use super::{DocumentHandle, RequestCancellation, plugin_state_save, project_save};
use hex_project::{BounceTarget, Project, TrackSelectionIds};
use hex_storage::project_folder;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

pub(super) const FOLDER: &str = "bounced tracks";
const EXTENSION: &str = "hex";

#[derive(Clone)]
pub(super) struct Original {
    name: String,
    project: Arc<Project>,
}

/// Originals that belong in the folder of a project that is not saved yet.
#[derive(Default)]
pub(super) struct Waiting {
    generation: u64,
    originals: Vec<Original>,
}

impl Waiting {
    pub(super) fn add(&mut self, generation: u64, originals: Vec<Original>) {
        if self.generation != generation {
            self.originals.clear();
            self.generation = generation;
        }
        self.originals.extend(originals);
    }
}

/// Copy every track a bounce prints, with the current state of its plug-ins.
pub(super) fn capture(
    project: &Project,
    target: &BounceTarget,
    in_place: bool,
    media_base: Option<&Path>,
    context: hex_engine::AudioSourceContext,
    cancellation: &RequestCancellation,
    audio: Option<&mut (dyn super::WorkerAudioSink + 'static)>,
) -> Result<Vec<Original>, String> {
    let tracks = project
        .bounce_originals(target, in_place)
        .map_err(project_save::display)?;
    if tracks.is_empty() {
        return Ok(Vec::new());
    }
    let selection = TrackSelectionIds::new(&tracks).map_err(project_save::display)?;
    let current = match audio {
        Some(audio) => plugin_state_save::project_with_current_plugins(
            project,
            &selection,
            context,
            cancellation,
            audio,
            "bounce cancelled",
        )?,
        None => None,
    };
    let project = current.as_ref().unwrap_or(project);
    let base = media_base.unwrap_or(Path::new(std::path::MAIN_SEPARATOR_STR));
    tracks
        .into_iter()
        .map(|id| {
            let name = project.track(id).ok_or("bounce track changed")?.name();
            let alone = project
                .track_as_project(id, base)
                .map_err(project_save::display)?;
            Ok(Original {
                name: crate::bounce_path::file_label(name),
                project: Arc::new(alone),
            })
        })
        .collect()
}

/// Files this call created. An unchanged original reuses its earlier file, so
/// bouncing again after Undo does not add another copy.
#[derive(Default)]
pub(super) struct Stored(Vec<PathBuf>);

impl Stored {
    /// Remove the new files when the bounce did not happen.
    pub(super) fn discard(self) {
        for path in self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Write the originals beside the open project, or into the app's media folder
/// while the project has no folder.
pub(super) fn store(
    originals: &[Original],
    document: Option<&DocumentHandle>,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<Stored, String> {
    if originals.is_empty() {
        return Ok(Stored::default());
    }
    let root = project_root(document)?;
    let folder = match &root {
        Some(root) => root.join(FOLDER),
        None => project_save::app_media(recovery)?.join(FOLDER),
    };
    let stored = write(
        originals,
        &folder,
        root.as_deref(),
        document,
        recovery,
        cancellation,
    );
    stored.map_err(|error| format!("could not keep the original track · {error}"))
}

/// Complete a save that gave the project a new folder: bring the originals
/// that were waiting for one, and those of the folder it came from.
pub(super) fn follow_save(
    waiting: &mut Waiting,
    generation: u64,
    previous: Option<&DocumentHandle>,
    current: &DocumentHandle,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<(), String> {
    let Some(root) = project_root(Some(current))? else {
        return Ok(());
    };
    let mut originals = Vec::new();
    if let Some(old) = project_root(previous)?.filter(|old| *old != root) {
        originals = read(&old.join(FOLDER))?;
    }
    if waiting.generation == generation {
        originals.extend(waiting.originals.iter().cloned());
    }
    if originals.is_empty() {
        return Ok(());
    }
    let source = previous.unwrap_or(current);
    write(
        &originals,
        &root.join(FOLDER),
        Some(&root),
        Some(source),
        recovery,
        cancellation,
    )
    .map_err(|error| format!("could not move bounced tracks to the project folder · {error}"))?;
    waiting.originals.clear();
    Ok(())
}

pub(super) fn project_root(document: Option<&DocumentHandle>) -> Result<Option<PathBuf>, String> {
    let Some(document) = document else {
        return Ok(None);
    };
    project_folder::root_for_document(&document.path)
        .map(|root| root.map(Path::to_path_buf))
        .map_err(project_save::display)
}

/// Resolve relative media against `folder`, including paths that leave it.
pub(super) fn with_resolved_media(project: Project, folder: &Path) -> Result<Project, String> {
    let paths = project
        .assets()
        .filter(|asset| asset.path().is_relative())
        .map(|asset| (asset.id(), resolved(folder, asset.path())))
        .collect::<Vec<_>>();
    project
        .with_asset_paths(paths)
        .map_err(project_save::display)
}

fn resolved(folder: &Path, path: &Path) -> PathBuf {
    let mut resolved = folder.to_path_buf();
    for component in path.components() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    resolved
}

fn read(folder: &Path) -> Result<Vec<Original>, String> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(project_save::display(error)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(project_save::display)?.path();
        if path.extension().is_some_and(|found| found == EXTENSION) {
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let project = hex_storage::load(&path).map_err(|error| {
                format!(
                    "could not read {} · {}",
                    hex_storage::text::verbatim(path.display()),
                    project_save::display(error),
                )
            })?;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            Ok(Original {
                name: name.into_owned(),
                project: Arc::new(with_resolved_media(project, folder)?),
            })
        })
        .collect()
}

fn write(
    originals: &[Original],
    folder: &Path,
    root: Option<&Path>,
    document: Option<&DocumentHandle>,
    recovery: Option<&Path>,
    cancellation: &RequestCancellation,
) -> Result<Stored, String> {
    fs::create_dir_all(folder).map_err(project_save::display)?;
    if !fs::symlink_metadata(folder)
        .map_err(project_save::display)?
        .is_dir()
    {
        return Err("bounced tracks folder is not a real directory".into());
    }
    let mut stored = Stored::default();
    let result = originals.iter().try_for_each(|original| {
        if cancellation.is_cancelled() {
            return Err("bounce cancelled".to_owned());
        }
        let image = project_save::Image::new(
            Arc::clone(&original.project),
            root,
            document,
            recovery,
            None,
        )?;
        image.collect(cancellation)?;
        // Project-owned samples sit one folder above, so the project folder
        // can be moved or renamed as a whole.
        let paths = image
            .project
            .assets()
            .filter(|asset| asset.path().is_relative())
            .map(|asset| (asset.id(), Path::new("..").join(asset.path())))
            .collect::<Vec<_>>();
        let project = Arc::unwrap_or_clone(image.project)
            .with_asset_paths(paths)
            .map_err(project_save::display)?;
        if let Some(path) = free_name(folder, &original.name, &project)? {
            hex_storage::save_new(&path, &project).map_err(project_save::display)?;
            stored.0.push(path);
        }
        Ok(())
    });
    match result {
        Ok(()) => Ok(stored),
        Err(error) => {
            stored.discard();
            Err(error)
        }
    }
}

/// The first unused numbered name, or `None` when one of them already holds
/// exactly this project.
fn free_name(folder: &Path, name: &str, project: &Project) -> Result<Option<PathBuf>, String> {
    let bytes = hex_storage::encode(project).map_err(project_save::display)?;
    for number in 1..=1_000 {
        let path = if number == 1 {
            folder.join(format!("{name}.{EXTENSION}"))
        } else {
            folder.join(format!("{name} {number}.{EXTENSION}"))
        };
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Some(path)),
            Err(error) => return Err(project_save::display(error)),
            Ok(meta) if meta.is_file() && meta.len() == bytes.len() as u64 => {
                if fs::read(&path).map_err(project_save::display)? == bytes {
                    return Ok(None);
                }
            }
            Ok(_) => {}
        }
    }
    Err("too many bounced tracks have this name · rename the track".into())
}

#[cfg(test)]
mod tests;
