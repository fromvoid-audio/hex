//! Opt-in owned-decoded admission. Encoded file buffers, decoder scratch and
//! pre-admission decoding peaks retain their separate existing limits.
mod track;
use crate::*;
use hex_engine::native_device_resources::ResourcePreparationError;
use hex_engine::{AudioRootStorageSummary, AudioStorageLedgerReservation};
use std::sync::atomic::{AtomicBool, Ordering};

type AudioClipWaveformCell =
    std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>;
type ResidentAssetMap = std::collections::HashMap<hex_project::AssetId, crate::ResidentAsset>;

/// Explicit caller limits. No default, unlimited fallback, or reuse of the
/// mutable-runtime/preroll budget. Future host/export custody must extend THIS
/// reservation domain before any owning handle is exposed to those consumers.
#[derive(Clone, Copy, Debug)]
pub struct ResidentNativeReservation {
    pub storage: AudioStorageLedgerReservation,
    pub max_scan_frames: u64,
}
impl From<ResourcePreparationError> for SessionError {
    fn from(reason: ResourcePreparationError) -> Self {
        Self::NativeResource(reason)
    }
}
fn pcm_bytes(frames: u64) -> Result<usize, SessionError> {
    usize::try_from(frames)
        .ok()
        .and_then(|n| n.checked_mul(mem::size_of::<hex_engine::Frame>()))
        .ok_or(SessionError::Invalid("resident pcm byte count overflow"))
}

/// Consuming control-side bridge from `hex_media::DecodedAudio` into
/// `hex_engine::OwnedAudioSource` without copying the retained PCM `Vec`.
fn decoded_into_native_source_on_control(
    decoded: hex_media::DecodedAudio,
    max_scan_frames: u64,
    cancel: &AtomicBool,
) -> Result<(PathBuf, hex_engine::OwnedAudioSource), ResourcePreparationError> {
    let (path, audio, _sample_rate, _frames, _file_identity) = decoded.into_parts();
    hex_engine::OwnedAudioSource::try_from_decoded_audio_on_control(audio, max_scan_frames, cancel)
        .map(|source| (path, source))
        .map_err(|refused| refused.reason)
}
pub(crate) enum NativeAssetDestination {
    Unassigned,
    NewInstrument {
        destination: hex_project::InstrumentLoadDestination,
        state: hex_lattice_contract::NativeDeviceState,
        source_slot: hex_lattice_contract::DeviceAssetSlot,
    },
    ExistingInstrument {
        owner: hex_project::InstrumentAssetOwner,
        device: hex_project::DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
        state: hex_lattice_contract::NativeDeviceState,
        source_slot: hex_lattice_contract::DeviceAssetSlot,
    },
    DeviceStateUpdate {
        device: hex_project::DeviceId,
        expected_state: hex_lattice_contract::NativeDeviceState,
        expected_asset: hex_project::AssetId,
        next_state: hex_lattice_contract::NativeDeviceState,
    },
}
pub(crate) struct ReconstructedOriginalSources<'a> {
    pub assets: hex_engine::native_device_resources::ResidentDeviceAssets,
    pub overview_budget: crate::source_overview::OverviewBudget,
    pub cancel: &'a AtomicBool,
}
impl Session {
    /// Capture one portable device unit using canonical asset facts when
    /// stamped, or this session's verified resident original facts when
    /// canonical metadata is not yet stamped. Does not clone or change the
    /// project.
    pub fn capture_portable_device_unit(
        &self,
        root: hex_project::DeviceId,
    ) -> Result<hex_project::PortableDeviceUnit, hex_project::Invalid> {
        self.project()
            .capture_portable_device_unit_with_verified_originals(root, |asset| {
                self.native_assets
                    .original_source_facts_on_control(asset)
                    .ok()
            })
    }

    pub fn with_native_reservation(
        mut self,
        reservation: ResidentNativeReservation,
    ) -> Result<Self, SessionError> {
        self.native_assets
            .storage_on_control(pcm_bytes(self.resident_frames)?, reservation.storage)
            .map_err(ResourcePreparationError::from)?;
        self.native_reservation = Some(reservation);
        Ok(self)
    }
    pub(crate) fn validate_native_legacy_budget(&self, frames: u64) -> Result<(), SessionError> {
        if let Some(reservation) = self.native_reservation {
            self.native_assets
                .storage_on_control(pcm_bytes(frames)?, reservation.storage)
                .map_err(ResourcePreparationError::from)?;
        }
        Ok(())
    }
    pub fn native_source(&self, asset: AssetId) -> Option<hex_engine::OwnedAudioSourceView<'_>> {
        self.native_assets.source(asset)
    }
    pub fn native_storage_on_control(&self) -> Result<AudioRootStorageSummary, SessionError> {
        let reservation = self.native_reservation.ok_or(SessionError::Invalid(
            "native source import requires an explicit resident reservation",
        ))?;
        self.native_assets
            .storage_on_control(pcm_bytes(self.resident_frames)?, reservation.storage)
            .map_err(ResourcePreparationError::from)
            .map_err(SessionError::from)
    }
    fn check_native_import(
        &self,
        decoded: &hex_media::DecodedAudio,
        cancel: &AtomicBool,
    ) -> Result<ResidentNativeReservation, SessionError> {
        let reservation = self.native_reservation.ok_or(SessionError::Invalid(
            "native source import requires an explicit resident reservation",
        ))?;
        if cancel.load(Ordering::Relaxed) || self.shutdown.load(Ordering::Relaxed) {
            return Err(ResourcePreparationError::Cancelled.into());
        }
        let incoming = u64::try_from(decoded.audio().pcm_capacity_frames())
            .map_err(|_| SessionError::Invalid("resident pcm capacity exceeds frame range"))?;
        self.native_assets
            .capacity_frames()
            .ok()
            .and_then(|n| n.checked_add(self.resident_frames))
            .and_then(|n| n.checked_add(incoming))
            .filter(|n| *n <= self.max_resident_frames)
            .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
        // Obvious PCM-only refusal precedes bank/catalog construction. The full
        // ledger below measures actual metadata and simultaneous Vec storage.
        let pcm_floor = pcm_bytes(
            self.resident_frames
                .checked_add(incoming)
                .ok_or(SessionError::Invalid("resident frame count overflow"))?,
        )?;
        if pcm_floor > reservation.storage.max_retained_bytes
            || pcm_floor > reservation.storage.max_construction_peak_bytes
        {
            return Err(ResourcePreparationError::Storage(
                hex_engine::AudioStorageError::ReservationExceeded,
            )
            .into());
        }
        Ok(reservation)
    }

    /// Build the same import command as a replacement, but only lend the
    /// decoded original to the preview. No overview, asset or undo record is installed.
    pub(crate) fn with_sampler_preview<T>(
        &self,
        file: service::SamplerFileAudition,
        cancel: &AtomicBool,
        prepare: impl FnOnce(
            Command,
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
        ) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        if self.audio_mode() != DocumentAudioMode::Resident || !file.path.is_absolute() {
            return Err(SessionError::Invalid(
                "sampler preview requires a resident project and an absolute path",
            ));
        }
        let device = self
            .project()
            .device(file.device)
            .filter(|device| !device.bypassed())
            .ok_or(SessionError::Invalid("sampler target is unavailable"))?;
        let decoded = hex_media::decode_wav_file_cancellable(
            &file.path,
            hex_media::Limits::new(
                crate::resident_import::IMPORT_FILE_LIMIT,
                crate::resident_import::IMPORT_FRAME_LIMIT,
            ),
            cancel,
        )?;
        let reservation = self.check_native_import(&decoded, cancel)?;
        let sample_rate = decoded.sample_rate();
        let frames = u64::try_from(decoded.frames())
            .map_err(|_| SessionError::Invalid("source frame count exceeds project range"))?;
        let (state, source_slot) = hex_engine::sampler_replacement_template_on_control(
            device.state(),
            decoded.audio().frames().len(),
        )?;
        let (path, source) =
            decoded_into_native_source_on_control(decoded, reservation.max_scan_frames, cancel)?;
        let command = Command::from(
            hex_project::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                owner: file.owner,
                device: file.device,
                expected_state: device.state().clone(),
                path,
                sample_rate,
                frames,
                state,
                source_slot,
            },
        );
        self.native_assets.preview_on_control(
            (self.project().peek_next_asset_id()?, source),
            pcm_bytes(self.resident_frames)?,
            reservation.storage,
            reservation.max_scan_frames,
            cancel,
            |stage| prepare(command, stage),
        )
    }

    /// Real canonical transaction. Unassigned metadata and original native PCM
    /// are committed together; no clip derivative or resource alias is made.
    pub fn import_device_asset(
        &mut self,
        decoded: DecodedAudio,
        cancel: &AtomicBool,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_device_asset_with_admission(decoded, cancel, previous, || Ok(()))
    }
    // Same transaction seam as prepared batch import: a final caller admission
    // can refuse while both the editor and source container are still staged.
    fn import_device_asset_with_admission(
        &mut self,
        decoded: DecodedAudio,
        cancel: &AtomicBool,
        previous: Option<&hex_engine::PreparedRevision>,
        admit: impl FnOnce() -> Result<(), SessionError>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        if hex_engine::native_device_resources::requires_private_sampler_sources(self.project()) {
            return Err(SessionError::Invalid(
                "sampler prepared snapshots are private to offline export",
            ));
        }
        self.import_device_asset_prepared(
            decoded,
            cancel,
            None,
            NativeAssetDestination::Unassigned,
            |candidate, media, table, transforms, waveforms, _stage, _media_assets| {
                let prepared = prepare_with_waveforms(
                    candidate,
                    media,
                    table,
                    previous.map(|p| p.session().as_ref()),
                    transforms,
                    waveforms,
                )?;
                admit()?;
                Ok(Arc::new(prepared))
            },
            |_, _, _| Ok(()),
        )
    }
    /// Complete staged preparation and the final cancel check before invoking `finalize`.
    /// A worker publication may enqueue there as its last fallible operation: after success only
    /// already-reserved source/history/overview moves remain, so late cancellation cannot claim
    /// that an accepted publication rolled the canonical edit back.
    pub(crate) fn import_device_asset_prepared<T>(
        &mut self,
        decoded: DecodedAudio,
        cancel: &AtomicBool,
        preview: Option<&hex_engine::native_device_resources::PreparedDeviceResources>,
        destination: NativeAssetDestination,
        prepare: impl FnOnce(
            &Project,
            &MediaBank,
            Arc<hex_devices::SineTable>,
            &hex_engine::audio_transform::AudioTransformPreparation,
            &std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
            &std::collections::HashMap<hex_project::AssetId, crate::ResidentAsset>,
        ) -> Result<T, SessionError>,
        finalize: impl FnOnce(
            &Project,
            &mut T,
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
        ) -> Result<(), SessionError>,
    ) -> Result<(Created, T), SessionError> {
        let reservation = self.check_native_import(&decoded, cancel)?;
        let source_rate = decoded.sample_rate();
        let frames = u64::try_from(decoded.frames())
            .map_err(|_| SessionError::Invalid("source frame count exceeds project range"))?;
        let (path, source) =
            decoded_into_native_source_on_control(decoded, reservation.max_scan_frames, cancel)
                .map_err(SessionError::from)?;
        let media = self.media_bank();
        let table = self.sine_table();
        let legacy = pcm_bytes(self.resident_frames)?;
        let overview_budget = &self.overview_budget;
        let old_overviews = &self.source_overviews;
        let media_assets = &self.media;
        let native_assets = &mut self.native_assets;
        let shutdown = &self.shutdown;
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let command = match destination {
            NativeAssetDestination::Unassigned => {
                Command::from(hex_project::DeviceCommand::ImportDeviceAsset {
                    path,
                    sample_rate: source_rate,
                    frames,
                })
            }
            NativeAssetDestination::NewInstrument {
                destination,
                state,
                source_slot,
            } => Command::from(
                hex_project::DeviceCommand::ImportDeviceAssetIntoNewInstrument {
                    destination,
                    path,
                    sample_rate: source_rate,
                    frames,
                    state,
                    source_slot,
                },
            ),
            NativeAssetDestination::ExistingInstrument {
                owner,
                device,
                expected_state,
                state,
                source_slot,
            } => Command::from(
                hex_project::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                    owner,
                    device,
                    expected_state,
                    path,
                    sample_rate: source_rate,
                    frames,
                    state,
                    source_slot,
                },
            ),
            NativeAssetDestination::DeviceStateUpdate {
                device,
                expected_state,
                expected_asset,
                next_state,
            } => Command::from(
                hex_project::DeviceCommand::ImportDeviceAssetForDeviceState {
                    device,
                    expected_state,
                    path,
                    sample_rate: source_rate,
                    frames,
                    expected_asset,
                    next_state,
                },
            ),
        };
        let (created, ((prepared, source_overviews), _summary)) = self
            .editor
            .execute_prepared_transition(command, |old, candidate| {
                let id = candidate
                    .assets()
                    .find(|a| old.asset(a.id()).is_none())
                    .map(|a| a.id())
                    .ok_or(SessionError::Invalid(
                        "native import candidate has no asset",
                    ))?;
                native_assets.insert_checked_on_control(
                    hex_engine::native_device_resources::ResidentOriginal {
                        asset: id,
                        source,
                        preview,
                    },
                    legacy,
                    reservation.storage,
                    reservation.max_scan_frames,
                    cancel,
                    |stage| {
                        let source = stage.source(id).ok_or(SessionError::Invalid(
                            "staged original source is unavailable",
                        ))?;
                        let frames = source.resident_frames().ok_or(SessionError::Invalid(
                            "staged original source is not resident",
                        ))?;
                        let facts = stage.original_source_facts_on_control(id)?;
                        let overview =
                            crate::source_overview::OriginalSourceOverview::prepare_cancellable(
                                overview_budget,
                                frames,
                                source.sample_rate(),
                                facts,
                                |_| {
                                    cancel.load(Ordering::Acquire)
                                        || shutdown.load(Ordering::Acquire)
                                },
                            )?;
                        let source_overviews =
                            old_overviews.inserted(overview_budget, id, overview)?;
                        let mut prepared = prepare(
                            candidate,
                            &media,
                            table,
                            transforms,
                            waveforms,
                            stage,
                            media_assets,
                        )?;
                        if cancel.load(Ordering::Relaxed) || shutdown.load(Ordering::Relaxed) {
                            return Err(ResourcePreparationError::Cancelled.into());
                        }
                        finalize(candidate, &mut prepared, stage)?;
                        Ok::<_, SessionError>((prepared, source_overviews))
                    },
                )
            })?;
        self.source_overviews = source_overviews;
        Ok((created, prepared))
    }

    /// Execute one canonical command while staging a bounded batch of verified
    /// native original audio sources (`(AssetId, DecodedAudio)`) into
    /// `self.native_assets` inside the same `Editor::execute_prepared_transition`.
    /// Any validation, budget, preparation, cancellation or publication failure
    /// leaves `self.editor`, `self.native_assets`, and `self.source_overviews`
    /// completely unchanged.
    pub(crate) fn execute_command_with_native_originals_prepared<T>(
        &mut self,
        command: Command,
        originals: Vec<(AssetId, DecodedAudio)>,
        cancel: &AtomicBool,
        prepare: impl FnOnce(
            &Project,
            &Project,
            &MediaBank,
            Arc<hex_devices::SineTable>,
            &hex_engine::audio_transform::AudioTransformPreparation,
            &AudioClipWaveformCell,
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
            &ResidentAssetMap,
        ) -> Result<T, SessionError>,
        finalize: impl FnOnce(
            &Project,
            &mut T,
            &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
        ) -> Result<(), SessionError>,
    ) -> Result<(Created, T), SessionError> {
        let reservation = self.native_reservation.ok_or(SessionError::Invalid(
            "native source import requires an explicit resident reservation",
        ))?;
        if cancel.load(Ordering::Relaxed) || self.shutdown.load(Ordering::Relaxed) {
            return Err(ResourcePreparationError::Cancelled.into());
        }
        let mut incoming_total = 0_u64;
        for (_, decoded) in &originals {
            let incoming = u64::try_from(decoded.audio().pcm_capacity_frames())
                .map_err(|_| SessionError::Invalid("resident pcm capacity exceeds frame range"))?;
            incoming_total = incoming_total
                .checked_add(incoming)
                .ok_or(SessionError::Invalid("resident frame count overflow"))?;
        }
        self.native_assets
            .capacity_frames()
            .ok()
            .and_then(|n| n.checked_add(self.resident_frames))
            .and_then(|n| n.checked_add(incoming_total))
            .filter(|n| *n <= self.max_resident_frames)
            .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
        let pcm_floor = pcm_bytes(
            self.resident_frames
                .checked_add(incoming_total)
                .ok_or(SessionError::Invalid("resident frame count overflow"))?,
        )?;
        if pcm_floor > reservation.storage.max_retained_bytes
            || pcm_floor > reservation.storage.max_construction_peak_bytes
        {
            return Err(ResourcePreparationError::Storage(
                hex_engine::AudioStorageError::ReservationExceeded,
            )
            .into());
        }
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(originals.len())
            .map_err(|_| SessionError::Invalid("could not reserve native original sources"))?;
        let mut staged_ids = Vec::new();
        staged_ids
            .try_reserve_exact(originals.len())
            .map_err(|_| SessionError::Invalid("could not reserve native original identities"))?;
        for (id, decoded) in originals {
            let (_, source) =
                decoded_into_native_source_on_control(decoded, reservation.max_scan_frames, cancel)
                    .map_err(SessionError::from)?;
            sources.push((id, source));
            staged_ids.push(id);
        }
        let media = self.media_bank();
        let table = self.sine_table();
        let legacy = pcm_bytes(self.resident_frames)?;
        let overview_budget = &self.overview_budget;
        let old_overviews = &self.source_overviews;
        let media_assets = &self.media;
        let native_assets = &mut self.native_assets;
        let shutdown = &self.shutdown;
        let transforms = &self.audio_transforms;
        let waveforms = &self.audio_clip_waveforms;
        let (created, ((prepared, source_overviews), _summary)) = self
            .editor
            .execute_prepared_transition(command, |old, candidate| {
                native_assets.insert_many_checked_on_control(
                    sources.into_iter(),
                    legacy,
                    reservation.storage,
                    reservation.max_scan_frames,
                    cancel,
                    |stage| {
                        let source_overviews = stage_overviews(
                            stage,
                            &staged_ids,
                            old_overviews,
                            overview_budget,
                            || cancel.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire),
                        )?;
                        let mut prepared = prepare(
                            old,
                            candidate,
                            &media,
                            table,
                            transforms,
                            waveforms,
                            stage,
                            media_assets,
                        )?;
                        if cancel.load(Ordering::Relaxed) || shutdown.load(Ordering::Relaxed) {
                            return Err(ResourcePreparationError::Cancelled.into());
                        }
                        finalize(candidate, &mut prepared, stage)?;
                        Ok::<_, SessionError>((prepared, source_overviews))
                    },
                )
            })?;
        self.source_overviews = source_overviews;
        Ok((created, prepared))
    }

    /// Headless variant of [`Self::execute_command_with_native_originals_prepared`]
    /// when no live resident audio sink is attached.
    pub(crate) fn command_prepared_revision_with_native_originals(
        &mut self,
        command: Command,
        originals: Vec<(AssetId, DecodedAudio)>,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.validate_prepared_command(&command)?;
        let cancel = AtomicBool::new(false);
        self.execute_command_with_native_originals_prepared(
            command,
            originals,
            &cancel,
            |source, candidate, media, table, transforms, waveforms, _stage, _media_assets| {
                let prepared = prepare_transition_with_waveforms(
                    source, candidate, previous, media, table, transforms, waveforms,
                )
                .and_then(|prepared| {
                    tuning_prepared_transition(prepared, source, candidate, previous)
                })
                .map(Arc::new)
                .map_err(SessionError::from)?;
                Ok(prepared)
            },
            |_, _, _| Ok(()),
        )
    }
}

fn stage_overviews(
    stage: &hex_engine::native_device_resources::StagedNativeAssetView<'_>,
    staged_ids: &[AssetId],
    old_overviews: &OriginalSourceOverviews,
    overview_budget: &crate::source_overview::OverviewBudget,
    cancelled: impl Fn() -> bool,
) -> Result<OriginalSourceOverviews, SessionError> {
    let mut source_overviews = old_overviews.clone();
    for &id in staged_ids {
        let source = stage.source(id).ok_or(SessionError::Invalid(
            "staged original source is unavailable",
        ))?;
        let frames = source.resident_frames().ok_or(SessionError::Invalid(
            "staged original source is not resident",
        ))?;
        let facts = stage.original_source_facts_on_control(id)?;
        let overview = crate::source_overview::OriginalSourceOverview::prepare_cancellable(
            overview_budget,
            frames,
            source.sample_rate(),
            facts,
            |_| cancelled(),
        )?;
        source_overviews = source_overviews.inserted(overview_budget, id, overview)?;
    }
    Ok(source_overviews)
}

#[cfg(test)]
mod tests;
