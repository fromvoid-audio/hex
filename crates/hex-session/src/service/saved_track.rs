//! Read-only project browsing and transactional media preparation for track drops.
//! Only the control worker touches the live session. Each expansion shares one
//! validated source image, without loading its audio or instantiating devices.
use super::*;
use hex_project::{AssetId, TrackCommand, TrackId};

struct Source {
    path: PathBuf,
    token: hex_storage::library_item::Token,
    project: Project,
}

#[derive(Clone)]
pub struct SavedTrack {
    source: Arc<Source>,
    id: TrackId,
    name: Arc<str>,
    depth: usize,
    existing: Option<TrackId>,
    beat: hex_project::BeatTime,
}

impl PartialEq for SavedTrack {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.existing == other.existing
            && self.beat == other.beat
            && Arc::ptr_eq(&self.source, &other.source)
    }
}
impl Eq for SavedTrack {}
impl std::fmt::Debug for SavedTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedTrack")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Read on a background executor. Does not open or replace the active song.
pub fn saved_project_tracks(path: PathBuf) -> Result<Vec<SavedTrack>, String> {
    let path = absolute_document_path(&path)?;
    let library = LibraryItemKind::from_path(&path);
    let (project, token) = if library.is_some() {
        hex_storage::library_item::load_with_token(&path).map_err(project_save::display)?
    } else {
        let (project, token) =
            hex_storage::load_with_token(&path).map_err(project_save::display)?;
        let (project, _) = project.with_shared_sources_on_groups();
        let project = hex_engine::eq8_conversion::project_with_eq(&project)
            .map_err(project_save::display)?
            .map_or(project, |(converted, _)| converted);
        let project = hex_engine::removed_devices::project_without_removed(&project)
            .map_err(project_save::display)?
            .map_or(project, |(remaining, _)| remaining);
        (project, token.into())
    };
    let project = match path.parent() {
        Some(folder) if !token.is_embedded() => {
            bounced_tracks::with_resolved_media(project, folder)?
        }
        _ => project,
    };
    let hierarchy = project.track_hierarchy().map_err(project_save::display)?;
    let source = Arc::new(Source {
        path,
        token,
        project,
    });
    Ok(source
        .project
        .tracks()
        .iter()
        .zip(hierarchy.rows())
        .filter(|(_, row)| library.is_none() || row.depth() == 0)
        .map(|(track, row)| SavedTrack {
            existing: None,
            beat: hex_project::BeatTime::ZERO,
            id: track.id(),
            name: track.name().into(),
            depth: row.depth(),
            source: Arc::clone(&source),
        })
        .collect())
}

/// Detached drawing data. Clip and asset IDs belong to the saved file,
/// so they must never be looked up in the open song's caches.
pub struct LibraryClipPreview {
    pub content: hex_project::ClipGroupContent,
    pub color: hex_project::ElementColor,
    pub waveform: Option<Arc<crate::CachedWaveform>>,
}

impl SavedTrack {
    /// Run once on a background executor. Older clips may need their sidecar.
    pub fn clip_preview(&self, tempo: &hex_project::TempoMap) -> Option<LibraryClipPreview> {
        let project = &self.source.project;
        let content = project.library_clip_for_tempo(tempo).ok()?;
        let color = project.track(self.id)?.color();
        let waveform = match &content {
            hex_project::ClipGroupContent::Midi(_) => None,
            hex_project::ClipGroupContent::Audio(clip) => {
                self.clip_waveform(clip, tempo.sample_rate())
            }
        };
        Some(LibraryClipPreview {
            content,
            color,
            waveform,
        })
    }

    fn clip_waveform(
        &self,
        clip: &hex_project::Clip,
        rate: u32,
    ) -> Option<Arc<crate::CachedWaveform>> {
        let project = &self.source.project;
        let asset = project.asset(clip.asset())?;
        if !self.source.token.is_embedded() {
            return Some(
                PreviewSources::default()
                    .prepare_waveform(asset.path(), rate, &AtomicBool::new(false))
                    .ok()?
                    .waveform,
            );
        }
        let (original, frames) = if clip.audio_edit().is_some() {
            (project.clip(clip.id())?.duration(), clip.duration())
        } else {
            let frames = hex_project::converted_frame_count(
                asset.source_frames(),
                asset.source_sample_rate(),
                rate,
            )
            .ok()?;
            (asset.playback_frames(), frames)
        };
        let bins = self
            .source
            .token
            .overview()
            .iter()
            .map(|bin| bin.map(|[min, max]| crate::CachedPeak { min, max }))
            .collect();
        crate::CachedWaveform::from_preview_peaks(
            usize::try_from(original).ok()?,
            usize::try_from(frames).ok()?,
            bins,
        )
        .ok()
        .map(Arc::new)
    }

    pub fn id(&self) -> TrackId {
        self.id
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Place a library clip at this beat or keep a saved track's timeline.
    pub fn at_library_drop(
        mut self,
        existing: Option<TrackId>,
        beat: hex_project::BeatTime,
    ) -> Self {
        self.existing = existing;
        self.beat = beat;
        self
    }

    pub(super) fn command(
        &self,
        destination: &Project,
        before: Option<TrackId>,
        document: Option<&DocumentHandle>,
        recovery: Option<&Path>,
        cancelled: impl Fn() -> bool,
    ) -> Result<Command, String> {
        let root =
            if self.source.token.is_embedded() && self.source.project.assets().next().is_some() {
                Some(project_save::clip_media_root(document, recovery)?)
            } else {
                None
            };
        let base = root
            .as_deref()
            .or_else(|| self.source.path.parent())
            .ok_or("missing project folder")?;
        let group = self.existing.filter(|&id| {
            destination
                .track(id)
                .is_some_and(hex_project::Track::is_group)
        });
        let clipboard = if let Some(kind) = LibraryItemKind::from_path(&self.source.path) {
            destination.prepare_library_transfer(
                &self.source.project,
                base,
                self.existing.filter(|_| group.is_none()),
                (kind == LibraryItemKind::Clip).then_some(self.beat),
            )
        } else {
            destination.prepare_track_transfer(&self.source.project, self.id, base)
        }
        .map_err(project_save::display)?;
        let restore = root
            .as_deref()
            .filter(|_| clipboard.imported_assets().next().is_some());
        self.source
            .token
            .restore(&self.source.path, restore, cancelled)
            .map_err(|error| {
                if self.source.token.is_embedded() {
                    project_save::display(error)
                } else {
                    "saved project changed or moved · expand it again".to_owned()
                }
            })?;
        Ok(Command::from(TrackCommand::PasteTracks {
            clipboard: Arc::new(clipboard),
            destination: if let Some(parent) = group {
                hex_project::TrackDestination {
                    parent_group: Some(parent),
                    before: None,
                }
            } else {
                destination
                    .track_destination_before(before)
                    .map_err(project_save::display)?
            },
        }))
    }
}

pub(super) fn has_import_media(command: &Command) -> bool {
    matches!(command.as_track(), Some(TrackCommand::PasteTracks { clipboard, .. }) if clipboard.imported_assets().next().is_some())
}

type Originals = Vec<(AssetId, hex_media::DecodedAudio)>;

/// Stage only fresh identities. No other request can observe the control-side
/// bank during synchronous preparation. The ordinary graph publisher owns the
/// commit point and native original custody. Failed publication rolls back
/// both PCM and verified files, including their source epoch.
pub(super) fn with_media<T>(
    session: &mut Session,
    command: Command,
    mut originals: Originals,
    publish: impl FnOnce(&mut Session, Command, Originals) -> Result<T, SessionError>,
) -> Result<T, SessionError> {
    let Some(TrackCommand::PasteTracks { clipboard, .. }) = command.as_track() else {
        return publish(session, command, originals);
    };
    let mut remaining = session
        .max_resident_frames
        .saturating_sub(session.resident_frames)
        .saturating_sub(
            session
                .native_assets
                .capacity_frames()
                .map_err(|_| SessionError::Invalid("native asset accounting failed"))?,
        );
    let mut staged = Vec::new();
    let mut files = Vec::new();
    let mut file_ids = Vec::new();
    let mut frames = session.resident_frames;
    let mut bins = session.resident_waveform_bins;
    let mut bytes = session.resident_waveform_bytes;
    let limit = || SessionError::Invalid("saved track exceeds resident media limits");
    let device_assets = clipboard.library_device_assets()?;
    for asset in clipboard.imported_assets() {
        let id = asset.id();
        if session.media.contains_key(&id)
            || session.verified_sources.contains_key(&id)
            || session.native_assets.contains(id)
        {
            return Err(SessionError::Invalid(
                "imported media identity already occupied",
            ));
        }
        let cancel = &session.shutdown;
        if cancel.load(Ordering::Acquire) {
            return Err(SessionError::Invalid("saved track import cancelled"));
        }
        // Early library saves have a collected file fingerprint but no PCM
        // identity. Require that exact file and bind the decode to it.
        let legacy_identity = if asset.original_source().is_none() && device_assets.contains(&id) {
            let expected = asset.source_fingerprint().ok_or(SessionError::Invalid(
                "library device sample has no identity · save it again from the original project",
            ))?;
            let (actual, identity) = hex_media::source_file_fingerprint_with_identity(
                asset.path(),
                expected.byte_len(),
                || cancel.load(Ordering::Acquire),
            )?;
            if actual != expected || identity.is_none() {
                return Err(SessionError::Invalid(
                    "library device sample could not be verified",
                ));
            }
            identity
        } else {
            missing_media::verify_relink_fingerprint(asset, asset.path(), || {
                cancel.load(Ordering::Acquire)
            })
            .map_err(SessionError::NativeAudio)?;
            None
        };
        // A saved group can reference whole recordings even for short clips.
        // Device originals still require decoded PCM and native admission.
        let device_original = asset.original_source().is_some() || legacy_identity.is_some();
        if !device_original && session.source_reservation.is_some() {
            let required = if asset.source_sample_rate() == session.project().sample_rate() {
                asset.playback_frames()
            } else {
                asset
                    .source_frames()
                    .checked_add(asset.playback_frames())
                    .ok_or_else(limit)?
            };
            if session.audio_mode() == crate::DocumentAudioMode::VerifiedStreaming
                || required > remaining
                || crate::verified_import::exceeds_resident_decode(
                    asset.path(),
                    asset.source_frames(),
                )?
            {
                let file = session.verify_with(
                    asset.path().to_path_buf(),
                    &files,
                    Some(asset.conversion_version()),
                    None,
                    || false,
                    |_, _, _| {},
                )?;
                if !file.matches_asset(asset, session.project().sample_rate()) {
                    return Err(SessionError::Invalid("audio differs from saved track"));
                }
                files.push(file);
                file_ids.push(id);
                continue;
            }
        }
        if asset.source_frames() > remaining {
            return Err(limit());
        }
        let decoded = crate::resident_import::decode_resident_import_with_frame_limit(
            asset.path(),
            usize::try_from(asset.source_frames()).map_err(|_| limit())?,
            cancel,
        )?;
        if decoded.sample_rate() != asset.source_sample_rate()
            || decoded.frames() as u64 != asset.source_frames()
        {
            return Err(SessionError::Invalid("audio differs from saved track"));
        }
        if device_original {
            let reservation = session.native_reservation.ok_or(SessionError::Invalid(
                "device media requires native resources",
            ))?;
            if let Some(expected) = asset.original_source() {
                let actual = hex_engine::native_device_resources::original_pcm_facts_on_control(
                    decoded.sample_rate(),
                    decoded.audio().frames(),
                    reservation.max_scan_frames,
                    cancel,
                )?;
                if actual != expected {
                    return Err(SessionError::Invalid(
                        "instrument sample differs from saved track",
                    ));
                }
            } else if decoded.file_identity() != legacy_identity {
                return Err(SessionError::Invalid(
                    "library device sample changed during import",
                ));
            }
            remaining = remaining
                .checked_sub(decoded.audio().pcm_capacity_frames() as u64)
                .ok_or_else(limit)?;
            originals.push((id, decoded));
            continue;
        }
        let max_output_frames = PreparedImport::playback_frame_allowance(
            decoded.audio(),
            asset.conversion_version(),
            usize::try_from(remaining).map_err(|_| limit())?,
        );
        let prepared = PreparedImport::for_conversion(
            decoded,
            session.project().sample_rate(),
            ResampleLimits {
                max_source_frames: IMPORT_FRAME_LIMIT,
                max_output_frames,
            },
            asset.conversion_version(),
        )?;
        if prepared.audio.frames().len() as u64 != asset.playback_frames() {
            return Err(SessionError::Invalid("saved track audio length changed"));
        }
        let cost = prepared.retained_pcm_frames()?;
        remaining = remaining.checked_sub(cost).ok_or_else(limit)?;
        frames = frames.checked_add(cost).ok_or_else(limit)?;
        bins = bins
            .checked_add(prepared.waveform.cached_bin_count())
            .ok_or_else(limit)?;
        bytes = bytes
            .checked_add(prepared.waveform.summary_bytes().ok_or_else(limit)?)
            .ok_or_else(limit)?;
        staged.push((
            id,
            crate::ResidentAsset {
                source_audio: prepared.source_audio,
                audio: prepared.audio,
                waveform: prepared.waveform,
                frames: asset.playback_frames(),
                file_identity: prepared.file_identity,
            },
        ));
    }
    let retained = session
        .media
        .len()
        .saturating_add(staged.len())
        .saturating_add(session.verified_sources.len())
        .saturating_add(files.len());
    if retained > hex_project::MAX_ASSETS
        || session
            .source_reservation
            .is_some_and(|r| retained > r.max_retained_sources)
    {
        return Err(limit());
    }
    session.validate_native_legacy_budget(frames)?;
    session
        .media
        .try_reserve(staged.len())
        .map_err(|_| SessionError::Allocation)?;
    let added: Vec<_> = staged.iter().map(|(id, _)| *id).collect();
    let old = (
        session.resident_frames,
        session.resident_waveform_bins,
        session.resident_waveform_bytes,
    );
    let old_epoch = session.semantic_source_epoch;
    if !files.is_empty() {
        session.semantic_source_epoch = crate::audio_sources::fresh_source_epoch()?;
        session
            .verified_sources
            .extend(file_ids.iter().copied().zip(files));
    }
    session.media.extend(staged);
    (
        session.resident_frames,
        session.resident_waveform_bins,
        session.resident_waveform_bytes,
    ) = (frames, bins, bytes);
    let result = publish(session, command, originals);
    if result.is_err() {
        session.semantic_source_epoch = old_epoch;
        for id in file_ids {
            session.verified_sources.remove(&id);
        }
        for id in added {
            session.media.remove(&id);
        }
        (
            session.resident_frames,
            session.resident_waveform_bins,
            session.resident_waveform_bytes,
        ) = old;
    }
    result
}
