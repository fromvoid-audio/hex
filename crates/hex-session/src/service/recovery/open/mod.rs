//! Recovery source loading, media relinking, and resident/verified project preparation.
use super::ProjectSource;
use crate::service::*;

pub(in crate::service) type OpenCandidate = (Session, PathBuf, Option<DocumentHandle>, OpenChanges);

/// How an opened project differs from the file it came from.
#[derive(Default)]
pub(in crate::service) struct OpenChanges {
    /// The project holds work that its file does not.
    pub(in crate::service) dirty: bool,
    pub(in crate::service) shared_sources: hex_project::SharedSourceConversion,
    pub(in crate::service) eq8: hex_engine::eq8_conversion::Eq8Conversion,
    pub(in crate::service) removed: hex_engine::removed_devices::RemovedDevices,
}

impl OpenChanges {
    pub(in crate::service) fn status(&self) -> String {
        let mut status = String::from(if self.dirty {
            "project recovered or relinked · save to keep changes"
        } else {
            "project opened"
        });
        if !self.shared_sources.groups.is_empty() {
            status.push_str(" · shared instruments moved onto groups");
        }
        for tracks in &self.shared_sources.unconverted {
            status.push_str(&format!(
                " · could not move the instrument shared by {} onto a group",
                tracks.join(", ")
            ));
        }
        if self.eq8.converted > 0 {
            status.push_str(" · eq8 opened as eq");
        }
        if !self.eq8.changed_sound.is_empty() {
            status.push_str(&format!(
                " · check the eq sound on {}",
                self.eq8.changed_sound.join(", ")
            ));
        }
        if !self.removed.names.is_empty() {
            status.push_str(&format!(
                " · {} removed from {} · no longer part of hex",
                self.removed.names.join(", "),
                self.removed.tracks.join(", ")
            ));
        }
        status
    }
}

pub(in crate::service) fn read_source(
    source: &ProjectSource,
) -> Result<(Project, PathBuf, Option<DocumentHandle>), String> {
    let (project, path, document) = match source {
        ProjectSource::Saved(path) => {
            let (project, token) = hex_storage::load_with_token(path).map_err(|e| e.to_string())?;
            let document = DocumentHandle::bound(absolute_document_path(path)?, token, &project);
            (project, path, Some(document))
        }
        ProjectSource::Template(path) => {
            let (project, _token) =
                hex_storage::load_with_token(path).map_err(|e| e.to_string())?;
            (project, path, None)
        }
        ProjectSource::Journal(path) => (
            hex_storage::load_journal(path).map_err(|e| e.to_string())?,
            path,
            None,
        ),
        ProjectSource::SavedJournal(path) => {
            let journal = hex_storage::journal_path(path).map_err(|e| e.to_string())?;
            (
                hex_storage::load_journal(&journal).map_err(|e| e.to_string())?,
                path,
                None,
            )
        }
        ProjectSource::PreviousSave(path) => (
            hex_storage::load_recovery(path)
                .map_err(|e| e.to_string())?
                .project,
            path,
            None,
        ),
        ProjectSource::AutomationDraft { path, limits } => {
            let reader = hex_storage::automation_draft::DraftReader::open(path, *limits)
                .map_err(|error| error.to_string())?;
            (reader.source().clone(), path, None)
        }
    };
    Ok((project, absolute_document_base(path)?, document))
}

fn validate_sampler_source_identity(project: &Project) -> Result<bool, String> {
    let private_sampler =
        hex_engine::native_device_resources::requires_private_sampler_sources(project);
    if private_sampler
        && project
            .tracks()
            .iter()
            .filter_map(|track| track.instrument())
            .filter(|device| device.state().type_id().as_str() == Ok("hex.instrument.sampler"))
            .flat_map(|device| device.state().asset_references())
            .any(|reference| {
                !project.assets().any(|asset| {
                    asset.id().value() == reference.asset.value()
                        && asset.original_source().is_some()
                })
            })
    {
        return Err("sampler reopening requires qualified original source reconstruction and saved content identity".into());
    }
    Ok(private_sampler)
}

/// Shared reservation, audio mode, and admission inputs for project open/rebuild.
pub(in crate::service) struct OpenSourceOptions<'a> {
    pub(in crate::service) history_capacity: usize,
    pub(in crate::service) mode: DocumentAudioMode,
    pub(in crate::service) reservation: Option<SourcePlanReservation>,
    pub(in crate::service) native: Option<crate::ResidentNativeReservation>,
    pub(in crate::service) frame_allowance: u64,
    pub(in crate::service) admission: sampler_export::Admission<'a>,
    pub(in crate::service) force_file_backed: bool,
    pub(in crate::service) progress: Option<&'a open_progress::ProjectOpenGuard>,
    pub(in crate::service) deferred_cache:
        Option<&'a mut Vec<worker::cache_warmer::DeferredCacheTask>>,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::service) fn open_source_with_limits(
    current: &Session,
    history_capacity: usize,
    source: &ProjectSource,
    relinks: &BTreeMap<hex_project::AssetId, PathBuf>,
    mode: DocumentAudioMode,
    reservation: Option<SourcePlanReservation>,
    native: Option<crate::ResidentNativeReservation>,
    frame_allowance: u64,
    admission: sampler_export::Admission<'_>,
) -> Result<OpenCandidate, String> {
    open_source_with_file_backing(
        current,
        source,
        relinks,
        OpenSourceOptions {
            history_capacity,
            mode,
            reservation,
            native,
            frame_allowance,
            admission,
            force_file_backed: false,
            progress: None,
            deferred_cache: None,
        },
    )
}

pub(in crate::service) fn open_source_with_file_backing(
    current: &Session,
    source: &ProjectSource,
    relinks: &BTreeMap<hex_project::AssetId, PathBuf>,
    options: OpenSourceOptions<'_>,
) -> Result<OpenCandidate, String> {
    let (mut project, project_dir, mut document) = read_source(source)?;
    let (converted, shared_sources) = project.with_shared_sources_on_groups();
    project = converted;
    let eq8 = match hex_engine::eq8_conversion::project_with_eq(&project)
        .map_err(|error| format!("could not open eq8 as eq · {error}"))?
    {
        Some((converted, report)) => {
            project = converted;
            report
        }
        None => Default::default(),
    };
    let removed = match hex_engine::removed_devices::project_without_removed(&project)
        .map_err(|error| format!("could not open without a removed device · {error}"))?
    {
        Some((remaining, report)) => {
            project = remaining;
            report
        }
        None => Default::default(),
    };
    if let Some(handle) = &mut document {
        handle.opened_without_devices = !removed.names.is_empty();
    }
    let dirty = (!matches!(source, ProjectSource::Template(_)) && document.is_none())
        || !relinks.is_empty();
    if !relinks.is_empty() {
        let paths = relinks
            .iter()
            .map(|(&id, path)| {
                let asset = project
                    .asset(id)
                    .ok_or("relink refers to an unknown asset")?;
                let path = absolute_document_path(path)?;
                missing_media::verify_relink_fingerprint(asset, &path, || {
                    options.progress.map_or_else(
                        || current.shutdown.load(std::sync::atomic::Ordering::Relaxed),
                        |guard| guard.is_cancelled(&current.shutdown),
                    )
                })?;
                Ok::<_, String>((id, path))
            })
            .collect::<Result<Vec<_>, _>>()?;
        project = project.with_asset_paths(paths).map_err(|e| e.to_string())?;
    }
    // Validate saved sampler identity before inspecting its media. The prepare
    // boundary repeats this check because other callers enter it directly.
    let _private_sampler = validate_sampler_source_identity(&project)?;
    project = with_missing_media_offline(project, &project_dir, relinks)?;
    let session =
        prepare_project_with_file_backing(current, project.clone(), &project_dir, options)
            .map_err(|error| {
                match project
                    .devices()
                    .find_map(|device| crate::package_ingress::missing_release(device.state()))
                {
                    Some(hint) => format!("{error} · {hint}"),
                    None => error,
                }
            })?;
    Ok((
        session,
        project_dir,
        document,
        OpenChanges {
            dirty,
            shared_sources,
            eq8,
            removed,
        },
    ))
}

mod prepare;
#[cfg(test)]
pub(in crate::service) use prepare::prepare_project;
pub(in crate::service) use prepare::prepare_project_with_file_backing;

fn asset_media_path(project_dir: &Path, asset: &hex_project::Asset) -> PathBuf {
    if asset.path().is_absolute() {
        asset.path().to_path_buf()
    } else {
        project_dir.join(asset.path())
    }
}

fn online_assets(project: &Project) -> impl Iterator<Item = &hex_project::Asset> {
    project
        .assets()
        .filter(|asset| !project.asset_offline(asset.id()))
}

/// Mark ordinary and device-original assets whose files are absent as offline so
/// the project opens with those clips and devices silent; nothing is dropped and
/// paths are kept. Missing Session-grid media is still refused (see
/// [`Project::with_offline_assets`]), and an existing path that cannot be
/// inspected is left for the loader to report. A supplied replacement must still
/// exist; losing it must not commit an offline asset with the replacement path.
fn with_missing_media_offline(
    project: Project,
    base: &Path,
    relinks: &BTreeMap<hex_project::AssetId, PathBuf>,
) -> Result<Project, String> {
    let mut missing = Vec::new();
    for asset in project.assets() {
        let path = asset_media_path(base, asset);
        if matches!(std::fs::metadata(&path), Err(error) if missing_media::path_is_absent(&error)) {
            if relinks.contains_key(&asset.id()) {
                return Err(format!(
                    "located media is missing: {}",
                    hex_storage::text::verbatim(path.display())
                ));
            }
            missing.push(asset.id());
        }
    }
    if missing.is_empty() {
        return Ok(project);
    }
    project
        .with_offline_assets(missing)
        .map_err(|error| format!("missing media: {error}"))
}

/// The batch window plan already covers all retained roots, including
/// repeated assets and disjoint reads across different groups. Only ordinary
/// clips need the additional resident processing policy below.
fn assets_requiring_resident_processing(
    project: &Project,
    unbounded: &std::collections::BTreeSet<hex_project::AssetId>,
) -> std::collections::BTreeSet<hex_project::AssetId> {
    let mut required = unbounded.clone();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for clip in crate::audio_sources::audio_placements(project) {
        if clip.has_retained_audio_roots() {
            continue;
        }
        let asset = clip.asset();
        if required.contains(&asset) {
            continue;
        }
        if crate::audio_sources::plain_pitch_requirement(project, clip).is_some()
            || !hex_engine::audio_transform::AudioTransformPreparation::clip_requires_resident_source(
                clip,
            )
        {
            continue;
        }
        let streamed_processing =
            clip.audio_edit()
                .zip(project.asset(asset))
                .is_some_and(|(edit, source)| {
                    (clip.duration() > hex_project::MAX_AUDIO_DOMAIN_FRAMES
                        || source.playback_frames() > hex_project::MAX_AUDIO_DOMAIN_FRAMES)
                        && (edit.is_streamed_granular_root()
                            || hex_engine::audio_transform::streamed_repitch_map(
                                edit,
                                project.tempo_map(),
                                source.playback_frames(),
                                &cancel,
                            )
                            .is_ok())
                });
        if !streamed_processing {
            required.insert(asset);
        }
    }
    required
}

/// Keep materialized processing dependencies resident. Complete plain pitch,
/// supported long Re-Pitch/granular roots, and grouped clips whose retained
/// roots use bounded playback-rate windows can stay file-backed; other edits
/// retain resident preparation.
#[cfg(test)]
pub(super) fn asset_requires_resident_processing(
    project: &Project,
    asset: hex_project::AssetId,
) -> bool {
    let unbounded = hex_engine::audio_transform::assets_with_unbounded_source_windows(project);
    assets_requiring_resident_processing(project, &unbounded).contains(&asset)
}

pub(in crate::service) fn absolute_document_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|directory| directory.join(path))
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
    }
}

fn absolute_document_base(path: &Path) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent.is_absolute() {
        Ok(parent.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|directory| directory.join(parent))
            .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
    }
}

pub(super) fn asset_used_as_clip_or_freeze(project: &Project, asset: hex_project::AssetId) -> bool {
    project.tracks().iter().any(|track| {
        track.frozen().is_some_and(|frozen| frozen.asset == asset)
            || track.clips().iter().any(|clip| {
                clip.referenced_assets()
                    .any(|referenced| referenced == asset)
            })
    }) || project.session_cells().iter().any(|cell| {
        matches!(cell.content(), hex_project::SessionCellContent::Audio(clip) if clip.referenced_assets().any(|id|id == asset))
    })
}

#[cfg(test)]
mod changes_tests {
    use super::OpenChanges;

    #[test]
    fn the_status_names_tracks_whose_shared_instrument_could_not_move() {
        let mut changes = OpenChanges::default();
        assert_eq!(changes.status(), "project opened");
        changes.shared_sources.unconverted = vec![vec!["keys".into(), "pad".into()]];
        assert_eq!(
            changes.status(),
            "project opened · could not move the instrument shared by keys, pad onto a group"
        );
    }

    #[test]
    fn the_status_names_tracks_whose_eq_can_sound_different() {
        let mut changes = OpenChanges::default();
        changes.eq8.converted = 2;
        assert_eq!(changes.status(), "project opened · eq8 opened as eq");
        changes.eq8.changed_sound = vec!["bass".into(), "main".into()];
        assert_eq!(
            changes.status(),
            "project opened · eq8 opened as eq · check the eq sound on bass, main"
        );
    }
}
