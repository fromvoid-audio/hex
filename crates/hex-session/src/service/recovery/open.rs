//! Recovery source loading, media relinking, and resident/verified project preparation.
use super::ProjectSource;
use crate::service::*;
use std::mem;

pub(in crate::service) type OpenCandidate = (Session, PathBuf, Option<DocumentHandle>, bool);

pub(in crate::service) fn read_source(
    source: &ProjectSource,
) -> Result<(Project, PathBuf, Option<DocumentHandle>), String> {
    let (project, path, document) = match source {
        ProjectSource::Saved(path) => {
            let (project, token) = hex_storage::load_with_token(path).map_err(|e| e.to_string())?;
            let document = DocumentHandle::bound(absolute_document_path(path)?, token, &project);
            (project, path, Some(document))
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
    let (mut project, project_dir, document) = read_source(source)?;
    let dirty = document.is_none() || !relinks.is_empty();
    if !relinks.is_empty() {
        if relinks.keys().any(|id| project.asset(*id).is_none()) {
            return Err("relink refers to an unknown asset".into());
        }
        let paths = relinks
            .iter()
            .map(|(&id, path)| absolute_document_path(path).map(|path| (id, path)))
            .collect::<Result<Vec<_>, _>>()?;
        project = project.with_asset_paths(paths).map_err(|e| e.to_string())?;
    }
    // Validate saved sampler identity before inspecting its media. The prepare
    // boundary repeats this check because other callers enter it directly.
    let _private_sampler = validate_sampler_source_identity(&project)?;
    project = with_missing_media_offline(project, &project_dir, relinks)?;
    let session = prepare_project_with_file_backing(current, project, &project_dir, options)?;
    Ok((session, project_dir, document, dirty))
}

/// Rebuild a validated project from its original sources under the same
/// reservations as opening. The caller retains ownership of document identity.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::service) fn prepare_project(
    current: &Session,
    history_capacity: usize,
    project: Project,
    project_dir: &Path,
    mode: DocumentAudioMode,
    reservation: Option<SourcePlanReservation>,
    native: Option<crate::ResidentNativeReservation>,
    frame_allowance: u64,
    admission: sampler_export::Admission<'_>,
) -> Result<Session, String> {
    prepare_project_with_file_backing(
        current,
        project,
        project_dir,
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

pub(in crate::service) fn prepare_project_with_file_backing(
    current: &Session,
    project: Project,
    project_dir: &Path,
    options: OpenSourceOptions<'_>,
) -> Result<Session, String> {
    let OpenSourceOptions {
        history_capacity,
        mode,
        reservation,
        native,
        frame_allowance,
        admission,
        force_file_backed,
        progress,
        mut deferred_cache,
    } = options;
    let defer_cache_work = deferred_cache.is_some();
    let is_cancelled = || {
        progress.map_or_else(
            || current.shutdown.load(Ordering::Acquire),
            |guard| guard.is_cancelled(&current.shutdown),
        )
    };
    let cancel_flag = progress.map_or(current.shutdown.as_ref(), |guard| guard.cancel_flag());
    let private_sampler = validate_sampler_source_identity(&project)?;
    let has_originals = project.assets().any(|a| a.original_source().is_some());
    if (has_originals || private_sampler) && native.is_none() {
        return Err("device-original reopening requires resident native limits".into());
    }
    if is_cancelled() {
        return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
    }
    if let Some(guard) = progress {
        guard.begin_media_verification(online_assets(&project).count());
    }

    let reservation = match mode {
        DocumentAudioMode::Resident => reservation.or(current.source_plan_reservation()),
        DocumentAudioMode::VerifiedStreaming => reservation,
    };
    let asset_resident_frames = |asset: &hex_project::Asset| -> Result<u64, String> {
        if asset.original_source().is_some() {
            Ok(asset.source_frames())
        } else if asset.source_sample_rate() == project.sample_rate() {
            Ok(asset.playback_frames())
        } else {
            asset
                .source_frames()
                .checked_add(asset.playback_frames())
                .ok_or_else(|| "project pcm frame count overflow".to_owned())
        }
    };
    let required_asset_pcm = online_assets(&project).try_fold(0u64, |total, asset| {
        total
            .checked_add(asset_resident_frames(asset)?)
            .ok_or_else(|| "project pcm frame count overflow".to_owned())
    })?;
    let required_transform_pcm = project
        .tracks()
        .iter()
        .flat_map(|track| track.clips())
        .filter(|clip| {
            !project.asset_offline(clip.asset())
                && (clip.has_retained_audio_roots()
                    || (crate::audio_sources::plain_pitch_requirement(&project, clip).is_none()
                        && hex_engine::audio_transform::AudioTransformPreparation::clip_requires_resident_source(
                            clip,
                        )))
        })
        .try_fold(0u64, |total, clip| {
            total
                .checked_add(clip.duration())
                .ok_or_else(|| "project pcm frame count overflow".to_owned())
        })?;
    let required_pcm = required_asset_pcm
        .checked_add(required_transform_pcm)
        .ok_or("project pcm frame count overflow")?;
    // The fresh output verifies the candidate's factual file inputs and
    // delivers the real page endpoint before queue submission. File facts
    // alone never promise page readiness or callback application.
    // A plain asset past the per-file resident decode caps was imported as a
    // streamed file; reopening must keep it file-backed even when the total
    // working set would otherwise fit (Pulse #3949). Also keep ordinary plain
    // media within the 8M working-set spill threshold so opening a multi-track
    // project leaves resident headroom for transforms, samplers and later opens.
    let resident_spill_limit =
        frame_allowance.min(crate::resident_import::IMPORT_FRAME_LIMIT as u64);
    // Precompute per-asset resident-processing and bounded-window flags once in
    // O(clips) and cache media paths / resident-decode size checks per online
    // asset so multi-asset opens avoid O(assets * clips) scans and repeated
    // `stat()` calls across the spill check, parallel preverify, and main loops.
    const DENSE_OPEN_VERIFIED_THRESHOLD: usize = 48;
    let resident_processing_assets = assets_requiring_resident_processing(&project);
    let unbounded_window_assets =
        hex_engine::audio_transform::assets_with_unbounded_source_windows(&project);
    let online_asset_list: Vec<&hex_project::Asset> = online_assets(&project).collect();
    struct OnlineAssetMeta {
        media_path: PathBuf,
        exceeds_resident: Option<bool>,
    }
    let online_meta: Vec<OnlineAssetMeta> = online_asset_list
        .iter()
        .map(|asset| {
            let media_path = asset_media_path(project_dir, asset);
            let exceeds_resident = if asset.original_source().is_none() {
                crate::verified_import::exceeds_resident_decode(&media_path, asset.source_frames())
                    .ok()
            } else {
                None
            };
            OnlineAssetMeta {
                media_path,
                exceeds_resident,
            }
        })
        .collect();
    let ordinary_file_backed = mode == DocumentAudioMode::Resident
        && reservation.is_some()
        && (force_file_backed
            || required_pcm > resident_spill_limit
            || online_asset_list
                .iter()
                .zip(&online_meta)
                .any(|(asset, meta)| {
                    asset.original_source().is_none()
                        && meta.exceeds_resident.unwrap_or(false)
                        && (!resident_processing_assets.contains(&asset.id())
                            || !unbounded_window_assets.contains(&asset.id()))
                }));
    if mode == DocumentAudioMode::VerifiedStreaming && !has_originals && !private_sampler {
        let reservation = reservation
            .ok_or("verified source reservation is required")?
            .validate()
            .map_err(|e| e.to_string())?;
        let mut candidate = Session::new_with_audio_mode_in_overview_domain(
            project.sample_rate(),
            history_capacity,
            current.max_resident_frames(),
            mode,
            Some(reservation),
            current.overview_budget.clone(),
        )
        .and_then(|candidate| match native {
            Some(limits) => candidate.with_native_reservation(limits),
            None => Ok(candidate),
        })
        .map_err(|e| e.to_string())?
        .with_shutdown(Arc::clone(&current.shutdown))
        .with_wake_signal(Arc::clone(&current.wake_signal));
        // Verify every retained asset, including unused records, without decoding PCM.
        let assets: Vec<&hex_project::Asset> = online_assets(&project).collect();
        let items: Vec<super::parallel_verify::ParallelVerifyItem<'_>> = assets
            .iter()
            .map(|asset| super::parallel_verify::ParallelVerifyItem {
                conversion: asset.conversion_version(),
                path: asset_media_path(project_dir, asset),
                previous: None,
                dense: false,
            })
            .collect();
        let verified = super::parallel_verify::verify_assets_in_parallel(
            &items,
            super::parallel_verify::ParallelVerifyConfig {
                project_rate: project.sample_rate(),
                want_waveform: false,
                defer_cache_work,
                allow_adpcm_fallback: false,
                reservation,
                shutdown: &current.shutdown,
                progress,
            },
        );
        for (asset, outcome) in assets.into_iter().zip(verified) {
            if is_cancelled() {
                return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
            }
            let source = match outcome {
                super::parallel_verify::ParallelVerifyOutcome::Verified(source) => source,
                super::parallel_verify::ParallelVerifyOutcome::Failed(err) => {
                    return Err(err.to_string());
                }
                super::parallel_verify::ParallelVerifyOutcome::AbortedBySibling(msg) => {
                    return Err(msg);
                }
                super::parallel_verify::ParallelVerifyOutcome::Cancelled => {
                    return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
                }
            };
            let limits = candidate
                .remaining_source_reservation(source.path_data_bytes(), &[])
                .map_err(|e| e.to_string())?;
            if source.manifest_bytes() > limits.max_manifest_bytes {
                return Err("source manifest metadata limit reached".into());
            }
            if !source.matches_asset(asset, project.sample_rate()) {
                return Err("verified media differs from project metadata".into());
            }
            if let Some(queue) = deferred_cache.as_deref_mut()
                && source.needs_analysis_publish()
            {
                queue.push(worker::cache_warmer::DeferredCacheTask::PublishAnalysis(
                    source.clone(),
                ));
            }
            candidate.verified_sources.insert(asset.id(), source);
        }
        candidate.editor =
            hex_project::Editor::new(project, history_capacity).map_err(|e| e.to_string())?;
        candidate.sine_table = current.sine_table();
        return Ok(candidate);
    }
    let mut file_candidate = if ordinary_file_backed || mode == DocumentAudioMode::VerifiedStreaming
    {
        Some(
            Session::new_with_audio_mode_in_overview_domain(
                project.sample_rate(),
                history_capacity,
                current.max_resident_frames(),
                mode,
                reservation,
                current.overview_budget.clone(),
            )
            .map_err(|e| e.to_string())?
            .with_shutdown(Arc::clone(&current.shutdown))
            .with_wake_signal(Arc::clone(&current.wake_signal)),
        )
    } else {
        None
    };
    let mut preverified: BTreeMap<
        hex_project::AssetId,
        (bool, super::parallel_verify::ParallelVerifyOutcome),
    > = BTreeMap::new();
    if let (Some(candidate), Some(res)) = (file_candidate.as_ref(), reservation) {
        let mut preverify_ids = Vec::new();
        let mut preverify_items = Vec::new();
        for (asset, meta) in online_asset_list.iter().zip(&online_meta) {
            if asset.original_source().is_some() {
                continue;
            }
            let eligible = !resident_processing_assets.contains(&asset.id())
                || (mode == DocumentAudioMode::Resident
                    && (force_file_backed || meta.exceeds_resident.unwrap_or(false))
                    && !unbounded_window_assets.contains(&asset.id()));
            if eligible {
                let dense = preverify_items.len() >= DENSE_OPEN_VERIFIED_THRESHOLD;
                preverify_ids.push((asset.id(), dense));
                preverify_items.push(super::parallel_verify::ParallelVerifyItem {
                    conversion: asset.conversion_version(),
                    path: meta.media_path.clone(),
                    previous: current.verified_sources.get(&asset.id()),
                    dense,
                });
            }
        }
        if !preverify_items.is_empty() {
            let results = super::parallel_verify::verify_assets_in_parallel(
                &preverify_items,
                super::parallel_verify::ParallelVerifyConfig {
                    project_rate: project.sample_rate(),
                    want_waveform: candidate.audio_mode() == DocumentAudioMode::Resident,
                    defer_cache_work,
                    allow_adpcm_fallback: mode == DocumentAudioMode::Resident,
                    reservation: res,
                    shutdown: &current.shutdown,
                    progress,
                },
            );
            for ((asset_id, dense), result) in preverify_ids.into_iter().zip(results) {
                preverified.insert(asset_id, (dense, result));
            }
        }
    }
    let mut prepared_assets = Vec::new();
    prepared_assets
        .try_reserve_exact(project.assets().count())
        .map_err(|_| "could not reserve decoded media table".to_owned())?;
    let mut originals = hex_engine::native_device_resources::ResidentDeviceAssets::default();
    let mut remaining_frames = frame_allowance;
    // Load unreferenced assets too: the editor can place them later. Missing
    // media is either offline (recorded on the project) or rejects the candidate.
    for (index, (asset, meta)) in online_asset_list.iter().zip(&online_meta).enumerate() {
        let media_path = &meta.media_path;
        if is_cancelled() {
            return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
        }
        let required_frames = asset_resident_frames(asset)?;
        let keep_file_backed_with_windows = mode == DocumentAudioMode::Resident
            && asset.original_source().is_none()
            && (force_file_backed
                || meta.exceeds_resident.unwrap_or(false)
                || required_frames > remaining_frames)
            && !unbounded_window_assets.contains(&asset.id());
        if let Some(candidate) = file_candidate.as_mut()
            && asset.original_source().is_none()
            && (!resident_processing_assets.contains(&asset.id()) || keep_file_backed_with_windows)
        {
            let (was_preverified, dense, verified_result) = match preverified.remove(&asset.id()) {
                Some((dense, super::parallel_verify::ParallelVerifyOutcome::Verified(file))) => {
                    (true, dense, Ok(file))
                }
                Some((dense, super::parallel_verify::ParallelVerifyOutcome::Failed(err))) => {
                    (true, dense, Err(err))
                }
                Some((_, super::parallel_verify::ParallelVerifyOutcome::AbortedBySibling(msg))) => {
                    if is_cancelled() {
                        return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
                    }
                    return Err(msg);
                }
                Some((_, super::parallel_verify::ParallelVerifyOutcome::Cancelled)) => {
                    return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
                }
                None => (
                    false,
                    candidate.verified_sources.len() >= DENSE_OPEN_VERIFIED_THRESHOLD,
                    candidate.verify_asset_with_progress(
                        media_path.clone(),
                        asset,
                        current.verified_sources.get(&asset.id()),
                        defer_cache_work,
                        &is_cancelled,
                        |_, done, total| {
                            if let Some(guard) = progress {
                                guard.set_file_progress(index, done, total);
                            }
                        },
                    ),
                ),
            };
            match verified_result {
                Ok(file) => {
                    if was_preverified {
                        let limits = candidate
                            .remaining_source_reservation(file.path_data_bytes(), &[])
                            .map_err(|e| e.to_string())?;
                        if file.manifest_bytes() > limits.max_manifest_bytes {
                            return Err("source manifest metadata limit reached".into());
                        }
                    }
                    if !file.matches_asset(asset, project.sample_rate()) {
                        return Err("verified media differs from project metadata".into());
                    }
                    if let Some(queue) = deferred_cache.as_deref_mut() {
                        if file.needs_background_playback_cache(dense) {
                            queue.push(
                                worker::cache_warmer::DeferredCacheTask::WarmPlaybackCache {
                                    source: file.clone(),
                                    dense,
                                },
                            );
                        } else if file.needs_analysis_publish() {
                            queue.push(worker::cache_warmer::DeferredCacheTask::PublishAnalysis(
                                file.clone(),
                            ));
                        }
                    }
                    candidate.verified_sources.insert(asset.id(), file);
                    if !was_preverified && let Some(guard) = progress {
                        guard.record_completed_file();
                    }
                    continue;
                }
                Err(SessionError::Media(hex_media::ImportError::Invalid(
                    "adpcm is supported by resident import only",
                ))) if mode == DocumentAudioMode::Resident
                    && !meta.exceeds_resident.unwrap_or(true)
                    && required_frames <= remaining_frames =>
                {
                    // Resident-only encodings (ADPCM WAV) cannot stream; keep them
                    // resident when they fit the remaining allowance.
                }
                Err(_) if is_cancelled() => {
                    return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
                }
                Err(error) => return Err(error.to_string()),
            }
        }
        if mode == DocumentAudioMode::VerifiedStreaming && asset.original_source().is_none() {
            return Err("verified recovery does not support resident clip processing".into());
        }
        if mode == DocumentAudioMode::VerifiedStreaming
            && asset_used_as_clip_or_freeze(&project, asset.id())
        {
            return Err("verified recovery cannot use device originals as clip sources".into());
        }
        if required_frames > remaining_frames {
            return Err("project media exceeds resident audio frame limit".into());
        }
        if has_originals {
            admission
                .check_recovery_sources(
                    current,
                    sampler_export::RecoverySourceStage {
                        originals: Some(&originals),
                        staged: None,
                        prepared: &prepared_assets,
                        decoded: None,
                        additional_frames: asset.source_frames(),
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        let source_limit = if has_originals {
            usize::try_from(asset.source_frames().min(remaining_frames))
                .map_err(|_| "saved source frame count exceeds platform limit")?
                .min(IMPORT_FRAME_LIMIT)
        } else {
            IMPORT_FRAME_LIMIT
        };
        let decoded = decode_wav_file(
            media_path.clone(),
            Limits::new(IMPORT_FILE_LIMIT, source_limit),
        )
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
        if decoded.sample_rate() != asset.source_sample_rate()
            || u64::try_from(decoded.frames()).ok() != Some(asset.source_frames())
        {
            return Err(format!(
                "media {} rate or frame count differs from project metadata",
                hex_storage::text::verbatim(asset.path().display())
            ));
        }
        if let Some(expected) = asset.original_source() {
            let limits =
                native.ok_or("device-original reopening requires resident native limits")?;
            let frames = u64::try_from(decoded.audio().pcm_capacity_frames())
                .map_err(|_| "original source capacity exceeds frame range")?;
            if frames > remaining_frames {
                return Err("project original media exceeds resident frame limit".into());
            }
            let source = hex_engine::OwnedAudioSource::try_from_decoded_audio_on_control(
                decoded.into_audio(),
                limits.max_scan_frames,
                cancel_flag,
            )
            .map_err(|r| {
                if is_cancelled() {
                    open_progress::PROJECT_OPEN_CANCELLED.to_owned()
                } else {
                    SessionError::from(r.reason).to_string()
                }
            })?;
            let legacy_frames = prepared_assets
                .iter()
                .try_fold(0_u64, |n, (_, m)| {
                    n.checked_add(m.retained_pcm_frames()?)
                        .ok_or(SessionError::Invalid("recovery legacy frame overflow"))
                })
                .map_err(|e| e.to_string())?;
            let legacy_bytes = usize::try_from(legacy_frames)
                .ok()
                .and_then(|n| n.checked_mul(mem::size_of::<hex_engine::Frame>()))
                .ok_or("recovery legacy byte count overflow")?;
            originals
                .insert_checked_on_control(
                    (asset.id(), source),
                    legacy_bytes,
                    limits.storage,
                    limits.max_scan_frames,
                    cancel_flag,
                    |stage| -> Result<(), SessionError> {
                        if stage.original_source_facts_on_control(asset.id())? != expected {
                            return Err(SessionError::Invalid(
                                "original media content differs from saved source identity",
                            ));
                        }
                        admission.check_recovery_sources(
                            current,
                            sampler_export::RecoverySourceStage {
                                originals: None,
                                staged: Some(stage),
                                prepared: &prepared_assets,
                                decoded: None,
                                additional_frames: 0,
                            },
                        )
                    },
                )
                .map_err(|e| {
                    if is_cancelled() {
                        open_progress::PROJECT_OPEN_CANCELLED.to_owned()
                    } else {
                        format!(
                            "could not reopen {}: {e}",
                            hex_storage::text::verbatim(asset.path().display())
                        )
                    }
                })?;
            remaining_frames = remaining_frames
                .checked_sub(frames)
                .ok_or("resident original frame allowance overflow")?;
            if let Some(guard) = progress {
                guard.record_completed_file();
            }
            continue;
        }
        if has_originals {
            admission
                .check_recovery_sources(
                    current,
                    sampler_export::RecoverySourceStage {
                        originals: Some(&originals),
                        staged: None,
                        prepared: &prepared_assets,
                        decoded: Some(decoded.audio()),
                        additional_frames: if decoded.sample_rate() != project.sample_rate() {
                            asset.playback_frames()
                        } else {
                            0
                        },
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        let output_allowance = if native.is_some() && decoded.sample_rate() != project.sample_rate()
        {
            let original = u64::try_from(decoded.audio().pcm_capacity_frames())
                .map_err(|_| "source capacity exceeds frame range")?;
            remaining_frames
                .checked_sub(original)
                .filter(|n| *n >= asset.playback_frames())
                .ok_or("project source and derivative exceed resident reservation")?
        } else {
            remaining_frames
        };
        let prepared = PreparedImport::for_conversion(
            decoded,
            project.sample_rate(),
            ResampleLimits {
                max_source_frames: IMPORT_FRAME_LIMIT,
                max_output_frames: usize::try_from(output_allowance)
                    .map_err(|_| "resident frame limit exceeds addressable range".to_owned())?,
            },
            asset.conversion_version(),
        )
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
        remaining_frames = remaining_frames
            .checked_sub(
                prepared
                    .retained_pcm_frames()
                    .map_err(|error| error.to_string())?,
            )
            .ok_or_else(|| "project media exceeds resident audio frame limit".to_owned())?;
        prepared_assets.push((asset.id(), prepared));
        if has_originals {
            admission
                .check_recovery_sources(
                    current,
                    sampler_export::RecoverySourceStage {
                        originals: Some(&originals),
                        staged: None,
                        prepared: &prepared_assets,
                        decoded: None,
                        additional_frames: 0,
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        if let Some(guard) = progress {
            guard.record_completed_file();
        }
    }
    if is_cancelled() {
        return Err(open_progress::PROJECT_OPEN_CANCELLED.into());
    }
    let files = if let Some(candidate) = file_candidate {
        Some(crate::audio_sources::ReconstructedFileSources {
            reservation: candidate
                .source_reservation
                .ok_or("file recovery reservation missing")?,
            files: candidate.verified_sources,
        })
    } else {
        None
    };
    let mut session = if has_originals || files.is_some() {
        Session::from_reconstructed_sources(crate::session_constructors::ReconstructedSessionSpec {
            project,
            history_capacity,
            max_resident_frames: current.max_resident_frames(),
            prepared_assets,
            sine_table: current.sine_table(),
            native,
            originals: crate::native_assets::ReconstructedOriginalSources {
                assets: originals,
                overview_budget: current.overview_budget.clone(),
                cancel: cancel_flag,
            },
            files,
            mode,
        })
    } else {
        Session::from_prepared_with_native_limits_in_overview_domain(
            project,
            history_capacity,
            current.max_resident_frames(),
            prepared_assets,
            current.sine_table(),
            native,
            current.overview_budget.clone(),
        )
    }
    .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))?;
    session.source_reservation = reservation
        .map(SourcePlanReservation::validate)
        .transpose()
        .map_err(|e| e.to_string())?;
    if session.source_reservation.is_some() && session.semantic_source_epoch == 0 {
        session.semantic_source_epoch =
            crate::audio_sources::fresh_source_epoch().map_err(|e| e.to_string())?;
    }
    Ok(session
        .with_shutdown(Arc::clone(&current.shutdown))
        .with_wake_signal(Arc::clone(&current.wake_signal)))
}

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

/// Mark ordinary assets whose files are absent as offline so the project opens
/// with their clips silent; nothing is dropped and paths are kept. Missing
/// device or Session-grid media is still refused (see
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

/// Precompute in a single `O(clips)` pass the set of assets that require
/// materialized resident processing. Equivalent to calling
/// [`asset_requires_resident_processing`] for each asset individually.
fn assets_requiring_resident_processing(
    project: &Project,
) -> std::collections::BTreeSet<hex_project::AssetId> {
    let mut required = std::collections::BTreeSet::new();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for clip in project.tracks().iter().flat_map(|track| track.clips()) {
        if clip.has_retained_audio_roots() {
            for referenced in clip.referenced_assets() {
                if !required.contains(&referenced)
                    && !hex_engine::audio_transform::group_clip_uses_bounded_source_windows(
                        project, clip, referenced,
                    )
                {
                    required.insert(referenced);
                }
            }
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
    assets_requiring_resident_processing(project).contains(&asset)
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
        matches!(cell.content(), hex_project::SessionCellContent::Audio(clip) if clip.asset() == asset)
    })
}
