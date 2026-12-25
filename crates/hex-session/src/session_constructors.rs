//! Session construction from new, loaded, and prepared projects with resident/overview accounting.
use crate::*;

/// Complete inputs for [`Session::from_reconstructed_sources`].
pub(crate) struct ReconstructedSessionSpec<'a> {
    pub(crate) project: Project,
    pub(crate) history_capacity: usize,
    pub(crate) max_resident_frames: u64,
    pub(crate) prepared_assets: Vec<(AssetId, PreparedImport)>,
    pub(crate) sine_table: Arc<hex_devices::SineTable>,
    pub(crate) native: Option<ResidentNativeReservation>,
    pub(crate) originals: native_assets::ReconstructedOriginalSources<'a>,
    pub(crate) files: Option<audio_sources::ReconstructedFileSources>,
    pub(crate) mode: DocumentAudioMode,
}

impl Session {
    pub fn new(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
    ) -> Result<Self, SessionError> {
        Self::new_with_overview_budget(
            sample_rate,
            history_capacity,
            max_resident_frames,
            source_overview::OverviewBudget::standard()?,
        )
    }
    pub(crate) fn new_with_overview_budget(
        sample_rate: u32,
        history_capacity: usize,
        max_resident_frames: u64,
        overview_budget: source_overview::OverviewBudget,
    ) -> Result<Self, SessionError> {
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        Ok(Self {
            audio_transforms: hex_engine::audio_transform::AudioTransformPreparation::new(
                Arc::clone(&shutdown),
            ),
            audio_clip_waveforms: std::cell::RefCell::new(BTreeMap::new()),
            shutdown,
            wake_signal: Arc::new(service::WakeSignal::default()),
            editor: Editor::new(
                Project::new(sample_rate)?
                    .with_auto_first_section()?
                    .with_parameter_reader(hex_engine::read_offset_parameter)?,
                history_capacity,
            )?,
            sine_table: Arc::new(hex_devices::SineTable::new()),
            media: HashMap::new(),
            native_assets: hex_engine::native_device_resources::ResidentDeviceAssets::default(),
            native_reservation: None,
            overview_budget,
            source_overviews: OriginalSourceOverviews::default(),
            verified_sources: BTreeMap::new(),
            group_window_cache: Arc::new(std::sync::Mutex::new(
                audio_sources::group_windows::GroupWindowCache::default(),
            )),
            finder_read_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            semantic_source_epoch: 0,
            audio_mode: DocumentAudioMode::Resident,
            source_reservation: None,
            resident_frames: 0,
            max_resident_frames,
            resident_waveform_bins: 0,
            resident_waveform_bytes: 0,
        })
    }

    /// Build a clean-history session from validated project metadata and its
    /// decoded assets. The caller prepares every asset before replacing a live
    /// session, so a missing or mismatched file cannot partially load a project.
    pub fn from_loaded(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        decoded_assets: Vec<(AssetId, DecodedAudio)>,
    ) -> Result<Self, SessionError> {
        if hex_engine::native_device_resources::requires_private_sampler_sources(&project) {
            return Err(SessionError::Invalid(
                "sampler reopening requires qualified original source reconstruction",
            ));
        }

        let mut prepared_assets: Vec<(AssetId, PreparedImport)> = Vec::new();
        prepared_assets
            .try_reserve_exact(decoded_assets.len())
            .map_err(|_| SessionError::Allocation)?;
        let mut remaining = max_resident_frames;
        for (id, decoded) in decoded_assets {
            let metadata = project
                .asset(id)
                .ok_or(SessionError::Invalid("decoded asset is not in project"))?;
            if decoded.sample_rate() != metadata.source_sample_rate()
                || u64::try_from(decoded.frames()).ok() != Some(metadata.source_frames())
            {
                return Err(SessionError::Invalid(
                    "source media differs from project metadata",
                ));
            }
            // Identity conversion only clones this exact PCM owner. An alias
            // needs no new buffer reservation even when remaining capacity is zero.
            let shared_identity = decoded.sample_rate() == project.sample_rate()
                && prepared_assets.iter().any(|(_, p)| {
                    decoded.audio().shares_pcm_with(&p.source_audio)
                        || decoded.audio().shares_pcm_with(&p.audio)
                });
            let output_limit = if shared_identity {
                decoded.frames()
            } else {
                usize::try_from(remaining).map_err(|_| {
                    SessionError::Invalid("resident frame limit exceeds addressable range")
                })?
            };
            let prepared = PreparedImport::for_conversion(
                decoded,
                project.sample_rate(),
                ResampleLimits {
                    max_source_frames: 8_000_000,
                    max_output_frames: output_limit,
                },
                metadata.conversion_version(),
            )?;
            remaining = remaining
                .checked_sub(
                    prepared.additional_pcm_frames(
                        prepared_assets
                            .iter()
                            .flat_map(|(_, p)| [&p.source_audio, &p.audio]),
                    )?,
                )
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            prepared_assets.push((id, prepared));
        }
        Self::from_prepared(
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
        )
    }

    /// Assemble a clean session from one-at-a-time prepared assets. Validate both
    /// source provenance and project-domain PCM before accepting the replacement.
    pub fn from_prepared(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        prepared_assets: Vec<(AssetId, PreparedImport)>,
    ) -> Result<Self, SessionError> {
        Self::from_prepared_with_sine_table(
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            Arc::new(hex_devices::SineTable::new()),
        )
    }

    /// Assemble a replacement while retaining the controller's stable prepared
    /// instrument table across project opens.
    pub fn from_prepared_with_sine_table(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        prepared_assets: Vec<(AssetId, PreparedImport)>,
        sine_table: Arc<hex_devices::SineTable>,
    ) -> Result<Self, SessionError> {
        Self::from_prepared_with_native_limits(
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            sine_table,
            None,
        )
    }
    pub(crate) fn from_prepared_with_native_limits(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        prepared_assets: Vec<(AssetId, PreparedImport)>,
        sine_table: Arc<hex_devices::SineTable>,
        native: Option<ResidentNativeReservation>,
    ) -> Result<Self, SessionError> {
        Self::from_prepared_with_native_limits_in_overview_domain(
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            sine_table,
            native,
            source_overview::OverviewBudget::standard()?,
        )
    }
    pub(crate) fn from_prepared_with_native_limits_in_overview_domain(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        prepared_assets: Vec<(AssetId, PreparedImport)>,
        sine_table: Arc<hex_devices::SineTable>,
        native: Option<ResidentNativeReservation>,
        overview_budget: source_overview::OverviewBudget,
    ) -> Result<Self, SessionError> {
        if hex_engine::native_device_resources::requires_private_sampler_sources(&project)
            || project.assets().any(|a| a.original_source().is_some())
        {
            return Err(SessionError::Invalid(
                "sampler reopening requires qualified original source reconstruction",
            ));
        }
        Self::from_prepared_with_original_sources(
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            sine_table,
            native,
            native_assets::ReconstructedOriginalSources {
                assets: hex_engine::native_device_resources::ResidentDeviceAssets::default(),
                overview_budget,
                cancel: &std::sync::atomic::AtomicBool::new(false),
            },
        )
    }
    /// Recovery-only reconstruction: actual original native banks have already
    /// passed ingress, content comparison and the replacement staging union.
    pub(crate) fn from_prepared_with_original_sources(
        project: Project,
        history_capacity: usize,
        max_resident_frames: u64,
        prepared_assets: Vec<(AssetId, PreparedImport)>,
        sine_table: Arc<hex_devices::SineTable>,
        native: Option<ResidentNativeReservation>,
        originals: native_assets::ReconstructedOriginalSources<'_>,
    ) -> Result<Self, SessionError> {
        Self::from_reconstructed_sources(ReconstructedSessionSpec {
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            sine_table,
            native,
            originals,
            files: None,
            mode: DocumentAudioMode::Resident,
        })
    }

    /// Assemble one recovery candidate from authenticated original banks,
    /// bounded resident derivatives and independently verified ordinary files.
    pub(crate) fn from_reconstructed_sources(
        spec: ReconstructedSessionSpec<'_>,
    ) -> Result<Self, SessionError> {
        let ReconstructedSessionSpec {
            project,
            history_capacity,
            max_resident_frames,
            prepared_assets,
            sine_table,
            native,
            originals,
            files,
            mode,
        } = spec;
        let native_assets::ReconstructedOriginalSources {
            assets: native_assets,
            overview_budget,
            cancel,
        } = originals;
        let (source_reservation, verified_sources) = match files {
            Some(files) => (Some(files.reservation.validate()?), files.files),
            None => (None, BTreeMap::new()),
        };
        if mode == DocumentAudioMode::VerifiedStreaming
            && (source_reservation.is_none() || !prepared_assets.is_empty())
        {
            return Err(SessionError::Invalid(
                "verified recovery requires file-backed clip sources",
            ));
        }
        for (id, file) in &verified_sources {
            let asset = project
                .asset(*id)
                .ok_or(SessionError::Invalid("file source is not in project"))?;
            if asset.original_source().is_some()
                || native_assets.contains(*id)
                || !file.matches_asset(asset, project.sample_rate())
            {
                return Err(SessionError::Invalid(
                    "reconstructed file source differs from saved facts",
                ));
            }
        }
        let native_count = native_assets.ids().count();
        if native_count != 0 && native.is_none() {
            return Err(SessionError::Invalid(
                "device-original reopening requires resident native limits",
            ));
        }
        for id in native_assets.ids() {
            let metadata = project
                .asset(id)
                .ok_or(SessionError::Invalid("native source is not in project"))?;
            let source = native_assets
                .source(id)
                .ok_or(SessionError::Invalid("native source is unavailable"))?;
            let facts = native_assets.original_source_facts_on_control(id)?;
            if metadata.original_source() != Some(facts)
                || source.sample_rate() != metadata.source_sample_rate()
                || source
                    .resident_frames()
                    .and_then(|pcm| u64::try_from(pcm.len()).ok())
                    != Some(metadata.source_frames())
            {
                return Err(SessionError::Invalid(
                    "reconstructed original source differs from saved content facts",
                ));
            }
        }
        if let Some(limits) = native {
            native_assets
                .storage_on_control(0, limits.storage)
                .map_err(hex_engine::native_device_resources::ResourcePreparationError::from)?;
        }

        let mut source_overviews = OriginalSourceOverviews::default();
        for id in native_assets.ids() {
            let source = native_assets
                .source(id)
                .ok_or(SessionError::Invalid("native source is unavailable"))?;
            let frames = source
                .resident_frames()
                .ok_or(SessionError::Invalid("native source is not resident"))?;
            let facts = native_assets.original_source_facts_on_control(id)?;
            let overview = source_overview::OriginalSourceOverview::prepare(
                &overview_budget,
                frames,
                source.sample_rate(),
                facts,
                cancel,
            )?;
            source_overviews = source_overviews.inserted(&overview_budget, id, overview)?;
        }
        device_comparison::validate_project(&project)?;
        // Offline assets (missing at open) and reference-only assets
        // intentionally have no engine clip media.
        let reference_only_count = usize::from(
            project
                .reference_track()
                .map(|reference| reference.asset)
                .is_some_and(|id| {
                    !project.asset_offline(id)
                        && crate::service::reference_audio::is_reference_only_asset(&project, id)
                        && !prepared_assets.iter().any(|(asset_id, _)| *asset_id == id)
                        && !native_assets.contains(id)
                        && !verified_sources.contains_key(&id)
                }),
        );
        let asset_count =
            project.assets().count() - project.offline_assets().count() - reference_only_count;
        let editor = Editor::new(
            project.with_parameter_reader(hex_engine::read_offset_parameter)?,
            history_capacity,
        )?;
        if prepared_assets
            .len()
            .checked_add(native_count)
            .and_then(|n| n.checked_add(verified_sources.len()))
            != Some(asset_count)
        {
            return Err(SessionError::Invalid(
                "prepared media does not match project assets",
            ));
        }
        let mut media: HashMap<AssetId, ResidentAsset> = HashMap::new();
        media
            .try_reserve(prepared_assets.len())
            .map_err(|_| SessionError::Allocation)?;
        let mut resident_frames = 0_u64;
        let mut resident_waveform_bins = 0_usize;
        let mut resident_waveform_bytes = 0_usize;
        for (asset_id, prepared) in prepared_assets {
            let metadata = editor
                .project()
                .asset(asset_id)
                .ok_or(SessionError::Invalid("decoded asset is not in project"))?;
            if metadata.original_source().is_some()
                || native_assets.contains(asset_id)
                || verified_sources.contains_key(&asset_id)
            {
                return Err(SessionError::Invalid(
                    "device-original media cannot become a prepared clip derivative",
                ));
            }
            let frames = u64::try_from(prepared.audio.frames().len())
                .map_err(|_| SessionError::Invalid("decoded frame count exceeds project range"))?;
            if prepared.audio.sample_rate() != editor.project().sample_rate()
                || frames != metadata.playback_frames()
                || prepared.source_audio.sample_rate() != prepared.source_sample_rate
                || u64::try_from(prepared.source_audio.frames().len()).ok()
                    != Some(prepared.source_frames)
                || prepared.source_sample_rate != metadata.source_sample_rate()
                || prepared.source_frames != metadata.source_frames()
                || prepared.conversion_version != metadata.conversion_version()
            {
                return Err(SessionError::Invalid(
                    "decoded media rate or frame count differs from project metadata",
                ));
            }
            resident_frames = resident_frames
                .checked_add(prepared.additional_pcm_frames(
                    media.values().flat_map(|m| [&m.source_audio, &m.audio]),
                )?)
                .filter(|total| *total <= max_resident_frames)
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            let audio = prepared.audio;
            let waveform = prepared.waveform;
            let bins = waveform.cached_bin_count();
            let bytes = waveform
                .summary_bytes()
                .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
            resident_waveform_bins = resident_waveform_bins
                .checked_add(bins)
                .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
            resident_waveform_bytes = resident_waveform_bytes
                .checked_add(bytes)
                .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
            if media
                .insert(
                    asset_id,
                    ResidentAsset {
                        source_audio: prepared.source_audio,
                        audio,
                        waveform,
                        frames,
                        file_identity: prepared.file_identity,
                    },
                )
                .is_some()
            {
                return Err(SessionError::Invalid("duplicate decoded project asset"));
            }
        }
        if resident_frames
            .checked_add(
                native_assets
                    .capacity_frames()
                    .map_err(hex_engine::native_device_resources::ResourcePreparationError::from)?,
            )
            .is_none_or(|total| total > max_resident_frames)
        {
            return Err(SessionError::Invalid("resident audio frame limit reached"));
        }
        if let Some(limits) = native {
            let bytes = usize::try_from(resident_frames)
                .ok()
                .and_then(|n| n.checked_mul(mem::size_of::<hex_engine::Frame>()))
                .ok_or(SessionError::Invalid("resident pcm byte count overflow"))?;
            native_assets
                .storage_on_control(bytes, limits.storage)
                .map_err(hex_engine::native_device_resources::ResourcePreparationError::from)?;
        }
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(SessionError::Invalid("source overview reopen cancelled"));
        }
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        Ok(Self {
            audio_transforms: hex_engine::audio_transform::AudioTransformPreparation::new(
                Arc::clone(&shutdown),
            ),
            audio_clip_waveforms: std::cell::RefCell::new(BTreeMap::new()),
            shutdown,
            wake_signal: Arc::new(service::WakeSignal::default()),
            editor,
            sine_table,
            media,
            native_assets,
            native_reservation: native,
            overview_budget,
            source_overviews,
            verified_sources,
            group_window_cache: Arc::new(std::sync::Mutex::new(
                audio_sources::group_windows::GroupWindowCache::default(),
            )),
            finder_read_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            semantic_source_epoch: if source_reservation.is_some() {
                audio_sources::fresh_source_epoch()?
            } else {
                0
            },
            audio_mode: mode,
            source_reservation,
            resident_frames,
            max_resident_frames,
            resident_waveform_bins,
            resident_waveform_bytes,
        })
    }

    pub(crate) fn with_shutdown(mut self, shutdown: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.audio_transforms =
            hex_engine::audio_transform::AudioTransformPreparation::new(Arc::clone(&shutdown));
        self.shutdown = shutdown;
        self
    }

    pub(crate) fn with_wake_signal(mut self, wake_signal: Arc<service::WakeSignal>) -> Self {
        self.wake_signal = wake_signal;
        self
    }
}
