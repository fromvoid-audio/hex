//! Metadata-only verified preparation before the existing canonical transaction.
use crate::{audio_sources::*, *};

pub(crate) enum VerifiedImportDestination {
    NewTrack {
        before: Option<hex_project::TrackId>,
        start: u64,
    },
    Track {
        track: hex_project::TrackId,
        start: u64,
        overwrite: bool,
    },
    Session {
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
    },
}
impl Session {
    pub fn new_with_audio_mode(
        rate: u32,
        history: usize,
        max_resident_frames: u64,
        mode: DocumentAudioMode,
        reservation: Option<SourcePlanReservation>,
    ) -> Result<Self, SessionError> {
        Self::new_with_audio_mode_in_overview_domain(
            rate,
            history,
            max_resident_frames,
            mode,
            reservation,
            crate::source_overview::OverviewBudget::standard()?,
        )
    }
    pub(crate) fn new_with_audio_mode_in_overview_domain(
        rate: u32,
        history: usize,
        max_resident_frames: u64,
        mode: DocumentAudioMode,
        reservation: Option<SourcePlanReservation>,
        overview_budget: crate::source_overview::OverviewBudget,
    ) -> Result<Self, SessionError> {
        let mut session =
            Self::new_with_overview_budget(rate, history, max_resident_frames, overview_budget)?;
        session.source_reservation = match mode {
            DocumentAudioMode::Resident => reservation
                .map(SourcePlanReservation::validate)
                .transpose()?,
            DocumentAudioMode::VerifiedStreaming => Some(
                reservation
                    .ok_or(SessionError::Invalid(
                        "verified source reservation is required",
                    ))?
                    .validate()?,
            ),
        };
        session.audio_mode = mode;
        if session.source_reservation.is_some() {
            session.semantic_source_epoch = fresh_source_epoch()?;
        }
        Ok(session)
    }
    pub fn audio_mode(&self) -> DocumentAudioMode {
        self.audio_mode
    }
    /// True when canonical graph compilation, resource admission, and native
    /// publication belong to the worker-owned ordinary resource owner rather
    /// than the closed verified constructor. Always true for `Resident`
    /// documents, and true for `VerifiedStreaming` documents containing private
    /// sampler sources, MIDI clips, or instruments.
    pub fn uses_ordinary_worker_publication(&self) -> bool {
        self.audio_mode == DocumentAudioMode::Resident
            || project_uses_ordinary_verified_playback(self.project())
    }
    /// True when executing `command` on this session requires the worker-owned
    /// ordinary resource publisher (either already active, or `command`
    /// introduces an instrument, retained native source, or MIDI clip on a
    /// `VerifiedStreaming` document).
    pub(crate) fn uses_ordinary_worker_publication_for_command(&self, command: &Command) -> bool {
        use hex_project::{
            AutomationCommand, ClipCommand, DeviceCommand, MidiCommand, TrackCommand,
        };
        if self.uses_ordinary_worker_publication() {
            return true;
        }
        match command {
            Command::Track(track) => match track.as_ref() {
                TrackCommand::WithAutoGroupColor(inner) => {
                    self.uses_ordinary_worker_publication_for_command(inner)
                }
                TrackCommand::RetrospectiveCapture { commands, .. } => commands.iter().any(|cmd| {
                    matches!(
                        cmd.as_midi(),
                        Some(
                            MidiCommand::PlaceMidiClipWithNotes { .. }
                                | MidiCommand::PlaceMidiClipWithExpressiveNotes { .. }
                                | MidiCommand::PlaceMidiClipWithSourceWindow { .. }
                        )
                    ) || matches!(
                        cmd.as_clip(),
                        Some(ClipCommand::CreateSessionMidiClip { .. })
                    )
                }),
                TrackCommand::InsertTrackWithDevice { slot, .. }
                | TrackCommand::InsertDefaultTrackWithDevice { slot, .. }
                | TrackCommand::InsertDefaultTrackWithDeviceAndGain { slot, .. } => {
                    *slot == hex_project::TrackDeviceSlot::Instrument
                }
                TrackCommand::PasteTracks { clipboard, .. } => {
                    clipboard.contains_instruments_or_midi()
                }
                _ => false,
            },
            Command::Automation(automation) => match automation.as_ref() {
                AutomationCommand::WithLockedAutomation(inner) => {
                    self.uses_ordinary_worker_publication_for_command(inner)
                }
                _ => false,
            },
            Command::Device(device) => match device.as_ref() {
                DeviceCommand::InitializeDevice(initialization) => {
                    self.uses_ordinary_worker_publication_for_command(initialization.command())
                }
                DeviceCommand::InsertInstrument { .. }
                | DeviceCommand::LoadInstrument { .. }
                | DeviceCommand::ReplaceTrackInstrument { .. }
                | DeviceCommand::CreateNativeSource { .. }
                | DeviceCommand::BindTrackSource { .. }
                | DeviceCommand::ImportDeviceAssetIntoNewInstrument { .. }
                | DeviceCommand::ImportDeviceAssetReplacingInstrument { .. }
                | DeviceCommand::ImportDeviceAssetForDeviceState { .. } => true,
                DeviceCommand::PasteDevices {
                    clipboard, owner, ..
                } => {
                    matches!(owner, hex_project::DeviceChainOwner::Track(_))
                        && clipboard.contains_instruments()
                }
                _ => false,
            },
            Command::Midi(midi) => matches!(
                midi.as_ref(),
                MidiCommand::PlaceMidiClip { .. }
                    | MidiCommand::PlaceMidiClipWithOverwrite { .. }
                    | MidiCommand::PlaceMidiClipWithNotes { .. }
                    | MidiCommand::PlaceMidiClipWithExpressiveNotes { .. }
                    | MidiCommand::PlaceMidiClipWithSourceWindow { .. }
            ),
            Command::Clip(clip) => match clip.as_ref() {
                ClipCommand::CreateSessionMidiClip { .. }
                | ClipCommand::ConvertAudioClipToMidi(_) => true,
                ClipCommand::GroupTimeRangeOrCreate(range) => {
                    self.group_time_range_or_create_adds_midi_clip(range)
                }
                ClipCommand::PasteClips { clipboard, .. }
                | ClipCommand::PasteClipsInto { clipboard, .. } => clipboard.contains_midi(),
                ClipCommand::PasteTimeRange { clipboard, .. }
                | ClipCommand::PasteTimeRangeOnSourceTracks { clipboard, .. }
                | ClipCommand::PasteTimeRangeInto { clipboard, .. }
                | ClipCommand::InsertTimeRange { clipboard, .. }
                | ClipCommand::InsertTimeRangeOnSourceTracks { clipboard, .. } => {
                    clipboard.contains_midi()
                }
                _ => false,
            },
            Command::Section(section) => match section.as_ref() {
                hex_project::SectionCommand::PasteArrangementSection { clipboard, .. } => {
                    clipboard.contains_midi()
                }
                _ => false,
            },
            Command::Routing(_) => false,
        }
    }
    /// Inspect `GroupTimeRangeOrCreate` directly on `self.project()` without
    /// cloning the project. Called only when the project currently has no MIDI
    /// clips or instruments, so it introduces a MIDI clip iff the range is
    /// valid, overlaps no existing audio clips, and includes at least one
    /// non-group track with a positive beat span.
    fn group_time_range_or_create_adds_midi_clip(&self, range: &hex_project::TimeRange) -> bool {
        let project = self.project();
        let mut cursor = 0usize;
        for &track_id in range.tracks() {
            let Some(offset) = project.tracks()[cursor..]
                .iter()
                .position(|track| track.id() == track_id)
            else {
                return false;
            };
            cursor += offset + 1;
        }
        let Ok(left) = project.tempo_map().frame_to_beat(range.start()) else {
            return false;
        };
        let Ok(right) = project.tempo_map().frame_to_beat(range.end()) else {
            return false;
        };
        if right.raw() <= left.raw() {
            return false;
        }
        let Ok(beat_start) = project.tempo_map().beat_to_frame(left) else {
            return false;
        };
        let Ok(beat_end) = project.tempo_map().beat_to_frame(right) else {
            return false;
        };
        let mut has_non_group_track = false;
        for &track_id in range.tracks() {
            let Some(track) = project.track(track_id) else {
                return false;
            };
            // Any overlapping audio clip on any selected track means grouping
            // produces an audio clip instead of creating an empty MIDI clip.
            if track.clips().iter().any(|clip| {
                let clip_end = clip.start().saturating_add(clip.duration());
                clip.start() < range.end() && clip_end > range.start()
            }) {
                return false;
            }
            if !track.is_group() {
                if track.clips().iter().any(|clip| {
                    clip.start() < beat_end
                        && clip.start().saturating_add(clip.duration()) > beat_start
                }) {
                    return false;
                }
                has_non_group_track = true;
            }
        }
        has_non_group_track
    }
    pub fn source_plan_reservation(&self) -> Option<SourcePlanReservation> {
        self.source_reservation
    }
    pub(crate) fn source_bindings(&self) -> BTreeMap<AssetId, AudioSourceBinding> {
        self.project()
            .assets()
            .filter_map(|asset| {
                self.verified_sources
                    .get(&asset.id())
                    .cloned()
                    .map(AudioSourceBinding::VerifiedFile)
                    .or_else(|| {
                        self.audio(asset.id())
                            .cloned()
                            .map(AudioSourceBinding::Resident)
                    })
                    .map(|source| (asset.id(), source))
            })
            .collect()
    }
    pub(crate) fn remaining_source_reservation(
        &self,
        path_bytes: usize,
        pending: &[VerifiedAudioFile],
    ) -> Result<hex_media::VerifiedWavReaderLimits, SessionError> {
        let reservation = self.source_reservation.ok_or(SessionError::Invalid(
            "verified source reservation is unavailable",
        ))?;
        if self
            .media
            .len()
            .checked_add(self.verified_sources.len())
            .and_then(|n| n.checked_add(pending.len()))
            .is_none_or(|n| n >= reservation.max_retained_sources)
        {
            return Err(SessionError::Invalid(
                "retained source metadata limit reached",
            ));
        }
        let (paths, manifests) = self
            .verified_sources
            .values()
            .chain(pending.iter())
            .try_fold((0usize, 0usize), |(paths, manifests), source| {
                Some((
                    paths.checked_add(source.path_data_bytes())?,
                    manifests.checked_add(source.manifest_bytes())?,
                ))
            })
            .ok_or(SessionError::Invalid("source metadata count overflow"))?;
        if paths
            .checked_add(path_bytes)
            .is_none_or(|n| n > reservation.max_path_bytes)
        {
            return Err(SessionError::Invalid("source path metadata limit reached"));
        }
        let remaining = reservation
            .max_manifest_bytes
            .checked_sub(manifests)
            .filter(|n| *n != 0)
            .ok_or(SessionError::Invalid(
                "source manifest metadata limit reached",
            ))?;
        let mut limits = reservation.reader;
        limits.max_manifest_bytes = limits.max_manifest_bytes.min(remaining);
        Ok(limits)
    }
    /// Choose file backing before a whole-source allocation exceeds the working set.
    /// Verification still owns no native reader/page endpoint or publication authority.
    pub(crate) fn plan_file_import(
        &self,
        path: &std::path::Path,
    ) -> Result<Option<VerifiedAudioFile>, SessionError> {
        self.plan_file_import_with_allowance(
            path,
            self.max_resident_frames
                .saturating_sub(self.resident_frames),
        )
    }
    pub(crate) fn plan_file_import_with_allowance(
        &self,
        path: &std::path::Path,
        remaining: u64,
    ) -> Result<Option<VerifiedAudioFile>, SessionError> {
        let Some(reservation) = self.source_reservation else {
            return Ok(None);
        };
        if self.shutdown.load(std::sync::atomic::Ordering::Acquire) {
            return Err(SessionError::Invalid("file source import cancelled"));
        }
        if self.audio_mode == DocumentAudioMode::VerifiedStreaming || remaining == 0 {
            return self.verify_import(path.to_path_buf()).map(Some);
        }
        // Keep ordinary plain resident PCM within the 8M working-set cap while
        // preserving full `remaining` headroom for resident-only encodings.
        let spill_allowance = remaining.min(
            (crate::resident_import::IMPORT_FRAME_LIMIT as u64)
                .saturating_sub(self.resident_frames),
        );
        let required = {
            // The resident decoder supports additional encodings. Preserve that path when
            // this fixed-frame header reader cannot inspect a source that may still fit.
            let limits = hex_media::WavReaderLimits {
                max_window_frames: 0,
                ..reservation.reader.reader
            };
            let Ok(reader) = hex_media::WavFrameReader::open(path, limits) else {
                return Ok(None);
            };
            // A source beyond the per-file resident decode caps can never become
            // resident PCM, however much working set remains: stream it instead.
            if crate::resident_import::exceeds_file_limits(
                reader.file_len(),
                reader.source_frames(),
            ) {
                return self.verify_import(path.to_path_buf()).map(Some);
            }
            let output = hex_project::converted_frame_count(
                reader.source_frames(),
                reader.sample_rate(),
                self.project().sample_rate(),
            )?;
            if reader.sample_rate() == self.project().sample_rate() {
                reader.source_frames()
            } else {
                reader
                    .source_frames()
                    .checked_add(output)
                    .ok_or(SessionError::Invalid("import pcm frame count overflow"))?
            }
        };
        if required > spill_allowance {
            self.verify_import(path.to_path_buf()).map(Some)
        } else {
            Ok(None)
        }
    }

    pub(crate) fn verify_import(&self, path: PathBuf) -> Result<VerifiedAudioFile, SessionError> {
        self.verify_import_with_pending(path, &[], || false)
    }
    /// Verify a saved asset's file with cooperative cancellation and progress callbacks.
    /// When `defer_cache_work` is `true`, analysis hits do not synchronously rebuild
    /// a missing `prepared-v1` playback cache and disk persistence is deferred to the caller.
    pub(crate) fn verify_asset_with_progress(
        &self,
        path: PathBuf,
        asset: &hex_project::Asset,
        previous: Option<&VerifiedAudioFile>,
        defer_cache_work: bool,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(crate::import_batch_decode::AudioBatchPhase, usize, usize),
    ) -> Result<VerifiedAudioFile, SessionError> {
        self.verify_audio_with_peaks(
            VerifyAudioRequest {
                path,
                pending: &[],
                conversion: Some(asset.conversion_version()),
                previous,
                defer_cache_work,
            },
            canceled,
            progress,
            |_| {},
        )
    }
    pub(crate) fn verify_import_with_pending(
        &self,
        path: PathBuf,
        pending: &[VerifiedAudioFile],
        canceled: impl FnMut() -> bool,
    ) -> Result<VerifiedAudioFile, SessionError> {
        self.verify_with(path, pending, None, None, canceled, |_, _, _| {})
    }
    pub(crate) fn verify_with(
        &self,
        path: PathBuf,
        pending: &[VerifiedAudioFile],
        conversion: Option<u32>,
        previous: Option<&VerifiedAudioFile>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(crate::import_batch_decode::AudioBatchPhase, usize, usize),
    ) -> Result<VerifiedAudioFile, SessionError> {
        self.verify_audio_with_peaks(
            VerifyAudioRequest {
                path,
                pending,
                conversion,
                previous,
                defer_cache_work: false,
            },
            canceled,
            progress,
            |_| {},
        )
    }

    pub(crate) fn verify_audio_with_peaks(
        &self,
        request: VerifyAudioRequest<'_>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(crate::import_batch_decode::AudioBatchPhase, usize, usize),
        on_peaks: impl FnMut(&hex_media::waveform::PeakBuilder),
    ) -> Result<VerifiedAudioFile, SessionError> {
        let VerifyAudioRequest {
            path,
            pending,
            conversion,
            previous,
            defer_cache_work,
        } = request;
        let limits = self.remaining_source_reservation(path.capacity(), pending)?;
        let rate = self.project().sample_rate();
        let want_waveform = self.audio_mode() == DocumentAudioMode::Resident;
        // Keep ordinary direct readers below the worker's 64-handle
        // ceiling, with headroom for transformed sources. Count both
        // committed files and earlier members of an atomic batch.
        let dense = self.verified_sources.len().saturating_add(pending.len()) >= 48;
        verify_verified_audio_file(
            VerifyFileContext {
                path,
                project_rate: rate,
                conversion,
                limits,
                want_waveform,
                dense,
                defer_cache_work,
                previous,
                shutdown: &self.shutdown,
            },
            canceled,
            progress,
            on_peaks,
        )
    }
    pub(crate) fn import_verified_revision(
        &mut self,
        source: VerifiedAudioFile,
        destination: VerifiedImportDestination,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        let limits = self.remaining_source_reservation(source.path_data_bytes(), &[])?;
        if source.reader_limits().reader != limits.reader
            || source.manifest_bytes() > limits.max_manifest_bytes
            || source.project_rate() != self.project().sample_rate()
        {
            return Err(SessionError::Invalid(
                "verified import differs from document reservation",
            ));
        }
        let console_cell = match &destination {
            VerifiedImportDestination::Session { track, scene } => {
                Some(crate::import_batch::ResolvedCell {
                    track: *track,
                    scene: *scene,
                })
            }
            _ => None,
        };
        let command = verified_import_command(&source, destination, self.project(), 0);
        let commands = vec![command];
        let mut bank = self.media_bank();
        bank.epoch = fresh_source_epoch()?;
        let epoch = bank.epoch;
        let table = self.sine_table();
        let (_, (created, id, prepared)) =
            self.editor
                .execute_audio_imports_prepared(commands, |candidate, results| {
                    let created = crate::import_batch::normalize_imports(
                        candidate,
                        results,
                        console_cell,
                        1,
                    )?
                    .into_iter()
                    .next()
                    .ok_or(SessionError::Invalid("verified import result missing"))?;
                    let Created::Imported { asset: id, .. } = &created else {
                        return Err(SessionError::Invalid("verified import has no typed asset"));
                    };
                    let id = *id;
                    if bank.contains_key(&id) || candidate.asset(id).is_none() {
                        return Err(SessionError::Invalid(
                            "verified import asset differs from candidate",
                        ));
                    }
                    bank.verified.insert(id, source.clone());
                    let prepared = prepare_with_waveforms(
                        candidate,
                        &bank,
                        Arc::clone(&table),
                        previous.map(|p| p.session().as_ref()),
                        &self.audio_transforms,
                        &self.audio_clip_waveforms,
                    )?;
                    Ok::<_, SessionError>((created, id, Arc::new(prepared)))
                })?;
        self.verified_sources.insert(id, source);
        self.semantic_source_epoch = epoch;
        Ok((created, prepared))
    }
}

/// Stateless verification context shared by single-file imports and bounded
/// parallel project-open verification.
pub(crate) struct VerifyFileContext<'a> {
    pub(crate) path: PathBuf,
    pub(crate) project_rate: u32,
    pub(crate) conversion: Option<u32>,
    pub(crate) limits: hex_media::VerifiedWavReaderLimits,
    pub(crate) want_waveform: bool,
    pub(crate) dense: bool,
    pub(crate) defer_cache_work: bool,
    pub(crate) previous: Option<&'a VerifiedAudioFile>,
    pub(crate) shutdown: &'a std::sync::atomic::AtomicBool,
}

pub(crate) fn verify_verified_audio_file(
    context: VerifyFileContext<'_>,
    mut canceled: impl FnMut() -> bool,
    mut progress: impl FnMut(crate::import_batch_decode::AudioBatchPhase, usize, usize),
    mut on_peaks: impl FnMut(&hex_media::waveform::PeakBuilder),
) -> Result<VerifiedAudioFile, SessionError> {
    use crate::import_batch_decode::AudioBatchPhase;
    let VerifyFileContext {
        path,
        project_rate,
        conversion,
        limits,
        want_waveform,
        dense,
        defer_cache_work,
        previous,
        shutdown,
    } = context;
    let single_pass_waveform = want_waveform && previous.is_none();
    let mut source = VerifiedAudioFile::inspect_with_waveform_and_peaks(
        path,
        crate::audio_sources::VerifiedAudioInspectOptions {
            project_rate,
            conversion,
            limits,
            prepare_waveform: single_pass_waveform,
            dense,
        },
        || shutdown.load(std::sync::atomic::Ordering::Acquire) || canceled(),
        |done, total| progress(AudioBatchPhase::Verifying, done, total),
        &mut on_peaks,
    )?;
    if want_waveform {
        let reused = if let Some(previous) = previous {
            source.reuse_waveform_on_control(previous, || {
                shutdown.load(std::sync::atomic::Ordering::Acquire) || canceled()
            })?
        } else {
            false
        };
        if !reused && source.cached_waveform().is_none() {
            source.prepare_waveform_with_progress_and_peaks(
                dense,
                || shutdown.load(std::sync::atomic::Ordering::Acquire) || canceled(),
                |done, total| progress(AudioBatchPhase::Waveform, done, total),
                &mut on_peaks,
            )?;
        } else if !defer_cache_work
            && !reused
            && source.playback_cache().is_none()
            && source.was_analysis_restored()
        {
            source.prepare_waveform_with_progress_and_peaks(
                dense,
                || shutdown.load(std::sync::atomic::Ordering::Acquire) || canceled(),
                |done, total| progress(AudioBatchPhase::Waveform, done, total),
                &mut on_peaks,
            )?;
        }
    }
    if !defer_cache_work && let Some(dir) = hex_storage::wav_analysis::cache_directory() {
        let _ = source.publish_analysis(&dir, || {
            shutdown.load(std::sync::atomic::Ordering::Acquire) || canceled()
        });
    }
    Ok(source)
}

/// Inputs for [`Session::verify_audio_with_peaks`].
pub(crate) struct VerifyAudioRequest<'a> {
    pub(crate) path: PathBuf,
    pub(crate) pending: &'a [VerifiedAudioFile],
    pub(crate) conversion: Option<u32>,
    pub(crate) previous: Option<&'a VerifiedAudioFile>,
    pub(crate) defer_cache_work: bool,
}

/// Complete inputs for [`Session::import_verified_batch_with`].
pub(crate) struct VerifiedBatchImport<'a> {
    pub(crate) sources: Vec<VerifiedAudioFile>,
    pub(crate) destination: crate::import_batch::AudioBatchDestination,
    pub(crate) expected: &'a Project,
    pub(crate) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(crate) options: crate::import_batch::AudioImportOptions,
}

impl Session {
    pub(crate) fn import_verified_batch_with(
        &mut self,
        import: VerifiedBatchImport<'_>,
        mut admit: impl FnMut() -> Result<(), SessionError>,
        prepare: impl FnOnce(
            crate::import_batch::Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), SessionError> {
        let VerifiedBatchImport {
            sources,
            destination,
            expected,
            previous,
            options,
        } = import;
        use crate::import_batch::AudioBatchDestination;
        options.validate()?;
        admit()?;
        if !self.matches_captured_project(expected) || sources.is_empty() {
            return Err(SessionError::Invalid(
                "verified batch project changed or empty",
            ));
        }
        // Validate aggregate history/source limits again before canonical mutation.
        for (index, source) in sources.iter().enumerate() {
            let limits =
                self.remaining_source_reservation(source.path_data_bytes(), &sources[..index])?;
            if !source.matches_asset_format(self.project().sample_rate())
                || source.manifest_bytes() > limits.max_manifest_bytes
                || source.reader_limits().reader != limits.reader
            {
                return Err(SessionError::Invalid(
                    "verified batch differs from reservation",
                ));
            }
        }
        let track_name = crate::console_import_track_name(
            self.project(),
            sources.first().map(|source| source.path()),
        );
        let (mut commands, console_cell) = crate::import_batch::console::prefix(
            self.project(),
            destination,
            sources.len(),
            &track_name,
            options.new_track_gain,
        )?;
        commands
            .try_reserve_exact(sources.len())
            .map_err(|_| SessionError::Allocation)?;
        let mut cursor = match destination {
            AudioBatchDestination::Console(_) => 0,
            AudioBatchDestination::Track { start, .. }
            | AudioBatchDestination::NewTracks { start, .. } => start,
        };
        let following =
            options.following_destination(self.project(), destination, sources.len())?;
        let mut created_tracks = 0usize;
        for (index, source) in sources.iter().enumerate() {
            let destination = if index == 0 { destination } else { following };
            let (target, pending_tracks) = match destination {
                AudioBatchDestination::Console(_) => {
                    let cell = console_cell
                        .ok_or(SessionError::Invalid("console import target missing"))?;
                    (
                        VerifiedImportDestination::Session {
                            track: cell.track,
                            scene: cell.scene,
                        },
                        0,
                    )
                }
                AudioBatchDestination::Track { track, .. } => (
                    VerifiedImportDestination::Track {
                        track,
                        start: cursor,
                        overwrite: options.overwrite,
                    },
                    0,
                ),
                AudioBatchDestination::NewTracks { before_track, .. } => {
                    let pending = created_tracks;
                    created_tracks += 1;
                    (
                        VerifiedImportDestination::NewTrack {
                            before: before_track,
                            start: cursor,
                        },
                        pending,
                    )
                }
            };
            commands.push(verified_import_command(
                source,
                target,
                self.project(),
                pending_tracks,
            ));
            if matches!(following, AudioBatchDestination::Track { .. }) {
                cursor = cursor
                    .checked_add(source.playback_frames())
                    .ok_or(SessionError::Invalid("timeline end overflow"))?;
            }
        }
        let mut bank = self.media_bank();
        bank.epoch = fresh_source_epoch()?;
        let epoch = bank.epoch;
        let table = self.sine_table();
        let candidate_waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let legacy = self
            .media
            .values()
            .flat_map(|resident| [&resident.source_audio, &resident.audio])
            .collect::<Vec<_>>();
        let native = &self.native_assets;
        let transforms = &self.audio_transforms;
        let automation_record_tracks = &self.automation_record_tracks;
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (_, (created, prepared)) = self.editor.execute_grouped_audio_imports_prepared(
            commands,
            hex_project::AudioImportWarp::Off,
            options.new_track_gain,
            options.history_group,
            |candidate, results| {
                let created = crate::import_batch::normalize_imports(
                    candidate,
                    results,
                    console_cell,
                    sources.len(),
                )?;
                for (created, source) in created.iter().zip(&sources) {
                    let Created::Imported { asset, .. } = created else {
                        return Err(SessionError::Invalid("verified batch has no asset"));
                    };
                    if bank.contains_key(asset) {
                        return Err(SessionError::Invalid("verified batch asset collision"));
                    }
                    bank.verified.insert(*asset, source.clone());
                }
                let prepared = prepare(
                    crate::import_batch::Preparation {
                        project: candidate,
                        media: &bank,
                        native,
                        table: Arc::clone(&table),
                        transforms,
                        waveforms: &candidate_waveforms,
                        legacy: &legacy,
                        automation_record_tracks,
                        limits,
                        max_frames,
                        shutdown,
                        wake,
                        previous,
                    },
                    &mut admit,
                )?;
                Ok::<_, SessionError>((created, prepared))
            },
        )?;
        // Preparation/admission finished before canonical commit. Publish only owned moves;
        // a refused callback leaves both canonical source and display maps untouched.
        self.verified_sources = bank.verified;
        *self.audio_clip_waveforms.get_mut() = candidate_waveforms.into_inner();
        self.semantic_source_epoch = epoch;
        Ok((created, prepared))
    }
}

/// True when the resident decoder's per-file byte/frame caps would refuse this source.
pub(crate) fn exceeds_resident_decode(
    path: &std::path::Path,
    source_frames: u64,
) -> Result<bool, SessionError> {
    let bytes = std::fs::metadata(path)
        .map_err(|_| SessionError::Invalid("could not read audio file metadata"))?
        .len();
    Ok(crate::resident_import::exceeds_file_limits(
        bytes,
        source_frames,
    ))
}
// File-backed sources use the same typed prepared-import commands and destination
// laws as decoded sources. IDs/default track behavior remain owned by the project.
fn verified_import_command(
    source: &VerifiedAudioFile,
    destination: VerifiedImportDestination,
    project: &Project,
    pending_tracks: usize,
) -> Command {
    let path = source.path().to_path_buf();
    let rate = source.source_rate();
    let frames = source.source_frames();
    let playback = source.playback_frames();
    let conversion = source.conversion_version();
    match destination {
        VerifiedImportDestination::NewTrack { before, start } => {
            Command::from(hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: project.next_default_track_name(pending_tracks),
                before_track: before,
                start,
                path,
                source_sample_rate: rate,
                source_frames: frames,
                playback_frames: playback,
                conversion_version: conversion,
            })
        }
        VerifiedImportDestination::Track {
            track,
            start,
            overwrite: true,
        } => Command::from(
            hex_project::ClipCommand::ImportPreparedAudioClipWithOverwrite {
                track,
                start,
                path,
                source_sample_rate: rate,
                source_frames: frames,
                playback_frames: playback,
                conversion_version: conversion,
            },
        ),
        VerifiedImportDestination::Track {
            track,
            start,
            overwrite: false,
        } => Command::from(hex_project::ClipCommand::ImportPreparedAudioClip {
            track,
            start,
            path,
            source_sample_rate: rate,
            source_frames: frames,
            playback_frames: playback,
            conversion_version: conversion,
        }),
        VerifiedImportDestination::Session { track, scene } => {
            Command::from(hex_project::ClipCommand::ImportPreparedSessionAudioClip {
                track,
                scene,
                name: crate::imported_clip_name(&path),
                path,
                source_sample_rate: rate,
                source_frames: frames,
                playback_frames: playback,
                conversion_version: conversion,
                source_start: 0,
                source_end: playback,
            })
        }
    }
}

pub(crate) fn project_uses_ordinary_verified_playback(project: &Project) -> bool {
    hex_engine::native_device_resources::requires_private_sampler_sources(project)
        || project
            .tracks()
            .iter()
            .any(|track| track.instrument().is_some() || !track.midi_clips().is_empty())
        || project
            .session_cells()
            .iter()
            .any(|cell| matches!(cell.content(), hex_project::SessionCellContent::Midi(_)))
}

#[cfg(test)]
mod tests;
