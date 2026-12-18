//! Recovery checkpoint capture/publication and worker-owned save image materialization.
use super::RecoveryContext;
#[cfg(any(test, feature = "recovery-checkpoint-test-support"))]
use super::checkpoint;
use crate::service::*;

/// A checkpoint's exact project and destination, captured on the service worker.
/// Publication owns the image and journal exclusively; capture is not durability.
pub(in crate::service) struct PreparedCheckpoint {
    pub(super) path: PathBuf,
    pub(super) untitled: bool,
    pub(super) image: SaveImage,
}

impl PreparedCheckpoint {
    pub(in crate::service) fn capture(context: &RecoveryContext<'_>) -> Result<Self, String> {
        Ok(Self {
            path: checkpoint_path(context.document, context.untitled)?,
            untitled: context.document.is_none(),
            image: SaveImage::capture_bound(context.session, context.base, context.document)?,
        })
    }

    pub(in crate::service) fn publish(
        self,
        journal: &mut Option<hex_storage::Journal>,
    ) -> Result<Option<PathBuf>, String> {
        let Self {
            path,
            untitled,
            image,
        } = self;
        #[cfg(any(test, feature = "recovery-checkpoint-test-support"))]
        checkpoint::wait_at_checkpoint(&path);
        let project = image.materialize()?;
        if journal
            .as_ref()
            .is_none_or(|current| current.path() != path)
        {
            if untitled && let Some(parent) = path.parent() {
                match std::fs::symlink_metadata(parent) {
                    Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                        return Err("recovery directory must be a real directory".into());
                    }
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error.to_string());
                    }
                    _ => {}
                }
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            if let Some(token) = hex_storage::JournalRestartToken::capture_readable(path.clone())
                .map_err(|e| e.to_string())?
            {
                let outcome = hex_storage::restart_journal(&token, &project);
                *journal = outcome.journal;
                outcome
                    .result
                    .map_err(|error| match outcome.preserved_path.as_ref() {
                        Some(_) => format!(
                            "{error}; previous recovery journal preserved beside its original slot"
                        ),
                        None => error.to_string(),
                    })?;
                return Ok(outcome.preserved_path);
            }
            *journal = Some(hex_storage::Journal::open_empty(path).map_err(|e| e.to_string())?);
        }
        if let Some(journal) = journal {
            journal.checkpoint(&project).map_err(|e| e.to_string())?;
        }
        Ok(None)
    }
}

pub(in crate::service) fn project_for_save(
    session: &Session,
    document_base: Option<&Path>,
) -> Result<Arc<hex_project::Project>, String> {
    SaveImage::capture(session, document_base)?.materialize()
}

pub(super) struct AssetSaveOverride {
    pub(super) id: hex_project::AssetId,
    original_source: Option<hex_project::OriginalSourceFacts>,
    path: Option<PathBuf>,
}

/// Owned save input after control-side media custody and identity checks.
/// It contains no Session, native resource handle, or borrowed path and can be
/// transferred to a worker before validating/materializing the project.
/// Retaining `Arc<Project>` avoids cloning the entire `Project`/`Snapshot` tree
/// synchronously on the service worker thread for every recovery checkpoint.
pub(in crate::service) struct SaveImage {
    project: Arc<hex_project::Project>,
    pub(super) asset_overrides: Vec<AssetSaveOverride>,
}

impl SaveImage {
    pub(in crate::service) fn capture(
        session: &Session,
        document_base: Option<&Path>,
    ) -> Result<Self, String> {
        Self::capture_bound(session, document_base, None)
    }

    fn capture_bound(
        session: &Session,
        document_base: Option<&Path>,
        document: Option<&DocumentHandle>,
    ) -> Result<Self, String> {
        let project = session.project_arc();
        let mut asset_overrides = Vec::new();
        for metadata in project.assets() {
            let mut override_source = None;
            if session.native_assets.contains(metadata.id()) {
                let source = session
                    .native_source(metadata.id())
                    .ok_or("native original source is unavailable for saving")?;
                if source.sample_rate() != metadata.source_sample_rate()
                    || source
                        .resident_frames()
                        .and_then(|pcm| u64::try_from(pcm.len()).ok())
                        != Some(metadata.source_frames())
                {
                    return Err(
                        "native original source differs from canonical media metadata".into(),
                    );
                }
                let facts = session
                    .native_assets
                    .original_source_facts_on_control(metadata.id())
                    .map_err(|e| SessionError::from(e).to_string())?;
                if metadata
                    .original_source()
                    .is_some_and(|expected| expected != facts)
                {
                    return Err("native original content differs from saved source identity".into());
                }
                if metadata.original_source().is_none() {
                    override_source = Some(facts);
                }
            } else if metadata.original_source().is_some() && !project.asset_offline(metadata.id())
            {
                return Err("saved device-original media has no admitted native source".into());
            }
            let override_path = if !metadata.path().is_absolute() {
                let base = document_base.ok_or_else(|| {
                    "relative media path has no project directory; refusing ambiguous save"
                        .to_owned()
                })?;
                Some(base.join(metadata.path()))
            } else {
                None
            };
            let override_path = document
                .and_then(|doc| {
                    doc.collected_path(
                        metadata.id(),
                        override_path.as_deref().unwrap_or(metadata.path()),
                    )
                })
                .or(override_path);
            if override_source.is_some() || override_path.is_some() {
                asset_overrides.push(AssetSaveOverride {
                    id: metadata.id(),
                    original_source: override_source,
                    path: override_path,
                });
            }
        }
        Ok(Self {
            project,
            asset_overrides,
        })
    }

    pub(in crate::service) fn materialize(self) -> Result<Arc<hex_project::Project>, String> {
        if self.asset_overrides.is_empty() {
            return Ok(self.project);
        }
        if self
            .asset_overrides
            .iter()
            .all(|item| item.original_source.is_none())
        {
            let paths = self
                .asset_overrides
                .into_iter()
                .filter_map(|item| item.path.map(|path| (item.id, path)));
            return Arc::unwrap_or_clone(self.project)
                .with_asset_paths(paths)
                .map(Arc::new)
                .map_err(|error| error.to_string());
        }
        // New device-original facts require full source validation.
        let mut snapshot = self.project.snapshot();
        // Capture and snapshot both traverse the same immutable asset map
        // in ID order. Never rescan a prefix for the next override.
        let mut assets = snapshot.assets.iter_mut();
        for item in self.asset_overrides {
            let Some(asset) = assets.find(|asset| asset.id == item.id.value()) else {
                return Err("save source inventory differs from canonical project".into());
            };
            if let Some(facts) = item.original_source {
                asset.original_source = Some(facts);
            }
            if let Some(path) = item.path {
                asset.path = path;
            }
        }
        hex_project::Project::from_snapshot(snapshot)
            .and_then(|image| image.with_offline_assets(self.project.offline_assets()))
            .map(Arc::new)
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
    }
}

pub(super) fn checkpoint_path(
    document: Option<&DocumentHandle>,
    untitled: &Path,
) -> Result<PathBuf, String> {
    match document {
        Some(handle) => hex_storage::journal_path(&handle.path).map_err(|e| e.to_string()),
        None => Ok(untitled.to_path_buf()),
    }
}
