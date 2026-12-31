//! Atomic control-side imports. New tracks may need verified default device originals from disk.
use crate::{PreparedImport, ResidentAsset, Session, SessionError};
use hex_project::{Command, Created, ExistingAudioPlacement, MAX_ASSETS, Project, TrackId};
use std::sync::Arc;
pub(crate) mod console;
pub use console::{ConsoleDestination, ConsoleRecording};
pub(crate) use console::{ResolvedCell, execute_import, normalize as normalize_imports};

/// Immutable import intent captured before decode. Ordinary and Console callers
/// retain Off; overwrite preserves the existing destination-specific placement law.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioImportOptions {
    pub warp: hex_project::AudioImportWarp,
    /// Captured passes hidden behind a recording’s left trim, in project frames.
    pub recording_offset: u64,
    /// How one imported Console source repeats after the initial launch.
    pub console_repeat: hex_project::SessionAudioRepeat,
    pub overwrite: bool,
    /// With a new-track destination, concatenate onto the first created track.
    pub sequence_on_new_track: bool,
    /// First service revision of a progressive drop, scoped to this editor.
    pub history_group: Option<u64>,
    /// Captured linear gain for newly created Arrangement or Console tracks.
    pub new_track_gain: Option<f32>,
    /// Inherit the parent group's color when a new track is inserted inside a group.
    pub auto_color_group_tracks: bool,
}

/// One captured existing-asset placement.
pub(crate) struct ProjectSampleImport {
    pub asset: hex_project::AssetId,
    pub destination: AudioBatchDestination,
    pub warp: hex_project::AudioImportWarp,
    pub new_track_gain: Option<f32>,
    pub auto_color_group_tracks: bool,
}
impl Default for AudioImportOptions {
    fn default() -> Self {
        Self {
            warp: hex_project::AudioImportWarp::Off,
            recording_offset: 0,
            console_repeat: hex_project::SessionAudioRepeat::Once,
            overwrite: true,
            sequence_on_new_track: false,
            history_group: None,
            new_track_gain: None,
            auto_color_group_tracks: false,
        }
    }
}
impl AudioImportOptions {
    pub(crate) fn new_tracks(self, count: usize) -> usize {
        if self.sequence_on_new_track { 1 } else { count }
    }

    pub(crate) fn new_track_name(
        self,
        project: &Project,
        path: &std::path::Path,
        count: usize,
    ) -> String {
        if self.sequence_on_new_track && count > 1 {
            project.next_default_track_name(0)
        } else {
            crate::sample_track_name(project, Some(path))
        }
    }

    /// Project the first insertion on the captured project, just as Console
    /// insertion does. The first import allocates that track in the atomic
    /// batch; subsequent members use ordinary sequential clip placement.
    pub(crate) fn following_destination(
        self,
        project: &Project,
        destination: AudioBatchDestination,
        count: usize,
    ) -> Result<AudioBatchDestination, SessionError> {
        if let AudioBatchDestination::NewTracks {
            before_track,
            start,
        } = destination
            && self.sequence_on_new_track
            && count > 1
        {
            let (_, Created::Track(track)) =
                project.preview_command(Command::from(hex_project::TrackCommand::InsertTrack {
                    name: project.next_default_track_name(0),
                    before_track,
                }))?
            else {
                return Err(SessionError::Invalid(
                    "audio import could not resolve new track",
                ));
            };
            return Ok(AudioBatchDestination::Track { track, start });
        }
        Ok(destination)
    }

    pub(crate) fn validate(self) -> Result<(), SessionError> {
        if self.console_repeat
            == hex_project::SessionAudioRepeat::Musical(hex_project::BeatTime::ZERO)
        {
            return Err(SessionError::Invalid(
                "console audio period must be positive",
            ));
        }
        if self
            .new_track_gain
            .is_some_and(|gain| !gain.is_finite() || !(0.0..=2.0).contains(&gain))
        {
            return Err(SessionError::Invalid("gain must be finite and within 0..2"));
        }
        Ok(())
    }
}

/// Captured Arrangement destination; paths and members retain input order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioBatchDestination {
    /// Import one audio source into a Console cell or a new scene atomically.
    Console(ConsoleDestination),
    /// Concatenate full-length clips, applying the existing overwrite laws.
    Track { track: TrackId, start: u64 },
    /// Insert ordered hybrid tracks at one anchor, all at the same frame.
    NewTracks {
        before_track: Option<TrackId>,
        start: u64,
    },
}

/// Actual control-side inputs for the existing reserved batch transaction. Borrowed native
/// originals and legacy PCM remain separate; nothing here is a native constructor receipt.
pub(crate) struct Preparation<'a> {
    pub project: &'a Project,
    pub media: &'a crate::MediaBank,
    pub native: crate::service::NativeSamplerSources<'a>,
    pub table: Arc<hex_devices::SineTable>,
    pub transforms: &'a hex_engine::audio_transform::AudioTransformPreparation,
    /// Private import-candidate display state, published only after final admission.
    /// Preparation may replace its map without changing the canonical Session.
    pub waveforms: &'a std::cell::RefCell<
        std::collections::BTreeMap<hex_project::ClipId, crate::service::AudioClipWaveform>,
    >,
    pub legacy: &'a [&'a hex_engine::Audio],
    pub limits: Option<crate::ResidentNativeReservation>,
    pub max_frames: u64,
    pub shutdown: &'a std::sync::atomic::AtomicBool,
    pub wake: &'a crate::service::WakeSignal,
    pub previous: Option<&'a hex_engine::PreparedRevision>,
}
pub(crate) fn prepare_asset_free(
    input: Preparation<'_>,
    admit: &mut dyn FnMut() -> Result<(), SessionError>,
) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
    // The fallback has no native publication sink, but imported musical sources
    // still require the same transform/waveform owner as later ordinary edits.
    // MediaBank::prepare alone only compiled raw/verified sources.
    let revision = Arc::new(crate::prepare_with_waveforms(
        input.project,
        input.media,
        input.table,
        input.previous.map(|artifact| artifact.session().as_ref()),
        input.transforms,
        input.waveforms,
    )?);
    admit()?;
    Ok(revision)
}

/// Complete inputs for [`Session::import_prepared_batch_with`].
pub(crate) struct PreparedBatchImport<'a> {
    pub(crate) recording: Option<&'a ConsoleRecording>,
    pub(crate) prepared: Vec<PreparedImport>,
    pub(crate) destination: AudioBatchDestination,
    pub(crate) expected_project: &'a Project,
    pub(crate) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(crate) options: AudioImportOptions,
}

impl Session {
    /// Reuse an existing asset's resident PCM or verified file through the same
    /// import transaction as a decoded batch. Its identity and media owners stay put.
    pub(crate) fn place_existing_asset_revision_using(
        &mut self,
        import: ProjectSampleImport,
        previous: Option<&hex_engine::PreparedRevision>,
        mut admit: impl FnMut() -> Result<(), SessionError>,
        prepare: impl FnOnce(
            Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        let ProjectSampleImport {
            asset,
            destination,
            warp,
            new_track_gain,
            auto_color_group_tracks,
        } = import;
        admit()?;
        let frames = self.project().existing_import_frames(asset)?;
        if !self.media.contains_key(&asset) && !self.verified_sources.contains_key(&asset) {
            return Err(SessionError::Invalid("project sample audio is unavailable"));
        }
        AudioImportOptions {
            warp,
            new_track_gain,
            ..Default::default()
        }
        .validate()?;
        let path = self
            .project()
            .asset(asset)
            .ok_or(SessionError::Invalid("project sample no longer exists"))?
            .path();
        let clip_name = crate::imported_clip_name(path);
        let track_name = crate::sample_track_name(self.project(), Some(path));
        let (mut commands, cell) = console::prefix(
            self.project(),
            destination,
            1,
            None,
            &track_name,
            new_track_gain,
            auto_color_group_tracks,
        )?;
        let placement = match destination {
            AudioBatchDestination::Track { track, start } => ExistingAudioPlacement::Clip {
                track,
                start,
                overwrite: true,
            },
            AudioBatchDestination::NewTracks {
                before_track,
                start,
            } => ExistingAudioPlacement::NewTrack {
                name: track_name,
                before_track,
                start,
            },
            AudioBatchDestination::Console(_) => {
                let cell = cell.ok_or(SessionError::Invalid("console import target missing"))?;
                ExistingAudioPlacement::Session {
                    track: cell.track,
                    scene: cell.scene,
                    name: clip_name,
                    source_start: 0,
                    source_end: frames,
                }
            }
        };
        commands.push(
            Command::from(hex_project::ClipCommand::ImportExistingAudio { asset, placement })
                .with_auto_group_color(auto_color_group_tracks),
        );
        let media = self.media_bank();
        let waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let table = self.sine_table();
        let stage = self.track_import(self.resident_frames);
        let transforms = &self.audio_transforms;
        let legacy = self
            .media
            .values()
            .flat_map(|resident| [&resident.source_audio, &resident.audio])
            .collect::<Vec<_>>();
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (_, (created, revision)) = self.editor.execute_audio_imports_with_track_gain_prepared(
            commands,
            warp,
            if matches!(destination, AudioBatchDestination::Console(_)) {
                None
            } else {
                new_track_gain
            },
            |candidate, results| {
                let created = console::normalize(candidate, results, cell, 1)?
                    .into_iter()
                    .next()
                    .ok_or(SessionError::Invalid(
                        "project sample import result missing",
                    ))?;
                if !matches!(created, Created::Imported { asset: actual, .. } if actual == asset) {
                    return Err(SessionError::Invalid("project sample identity differs"));
                }
                let revision = stage.prepare(
                    candidate,
                    &mut self.native_assets,
                    &mut self.source_overviews,
                    |native| {
                        prepare(
                            Preparation {
                                project: candidate,
                                media: &media,
                                native,
                                table,
                                transforms,
                                waveforms: &waveforms,
                                legacy: &legacy,
                                limits,
                                max_frames,
                                shutdown,
                                wake,
                                previous,
                            },
                            &mut admit,
                        )
                    },
                )?;
                Ok::<_, SessionError>((created, revision))
            },
        )?;
        *self.audio_clip_waveforms.get_mut() = waveforms.into_inner();
        Ok((created, revision))
    }

    /// Commit one prepared batch, compiling exactly once and making one Undo.
    /// `expected_project` must be the captured project. The caller owns generation
    /// and active-gesture admission; `admit` checks these and cancellation again
    /// immediately before commit. It must not mutate the canonical session.
    /// Media stays resident after Undo, bounded by the existing retained budget.
    /// Decode/resample and any per-file limits are the worker caller's duty.
    /// This lower-level default entry point imports with Warp Off. The worker's
    /// captured options are applied privately before placement/preparation.
    pub fn import_prepared_batch_revision(
        &mut self,
        prepared: Vec<PreparedImport>,
        destination: AudioBatchDestination,
        expected_project: &Project,
        previous: Option<&hex_engine::PreparedRevision>,
        admit: impl FnMut() -> Result<(), SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_batch_with(
            PreparedBatchImport {
                recording: None,
                prepared,
                destination,
                expected_project,
                previous,
                options: AudioImportOptions::default(),
            },
            admit,
            prepare_asset_free,
        )
    }

    /// The preparation callback owns the final admission/cancellation boundary. It may enqueue
    /// only after that check; once it succeeds this helper performs only reserved fixed moves.
    pub(crate) fn import_prepared_batch_with(
        &mut self,
        import: PreparedBatchImport<'_>,
        mut admit: impl FnMut() -> Result<(), SessionError>,
        prepare: impl FnOnce(
            Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), SessionError> {
        let PreparedBatchImport {
            recording,
            prepared,
            destination,
            expected_project,
            previous,
            options,
        } = import;
        options.validate()?;
        admit()?;
        if !self.matches_captured_project(expected_project) {
            return Err(SessionError::Invalid(
                "audio batch canceled · project changed",
            ));
        }
        let count = prepared.len();
        if count == 0 || count > MAX_ASSETS {
            return Err(SessionError::Invalid(
                "audio batch must contain 1..4096 members",
            ));
        }
        match destination {
            // The common prefix below validates both drops and recorded scenes.
            AudioBatchDestination::Console(_) => {}
            AudioBatchDestination::Track { track, .. } => {
                self.project()
                    .track(track)
                    .ok_or(SessionError::Invalid("track no longer exists"))?;
            }
            AudioBatchDestination::NewTracks { before_track, .. } => {
                if self
                    .project()
                    .tracks()
                    .len()
                    .checked_add(options.new_tracks(count))
                    .is_none_or(|n| n > hex_project::MAX_TRACKS)
                {
                    return Err(SessionError::Invalid("track limit reached"));
                }
                if before_track.is_some_and(|id| self.project().track(id).is_none()) {
                    return Err(SessionError::Invalid(
                        "track insertion anchor no longer exists",
                    ));
                }
            }
        }
        let track_name = crate::sample_track_name(
            self.project(),
            prepared.first().map(|member| member.path.as_path()),
        );
        let (mut commands, console_cell) = console::prefix(
            self.project(),
            destination,
            count,
            recording,
            &track_name,
            options.new_track_gain,
            options.auto_color_group_tracks,
        )?;
        // One slot per member; `None` marks a member that reuses a resident asset.
        let mut residents: Vec<Option<ResidentAsset>> = Vec::new();
        commands
            .try_reserve_exact(count)
            .map_err(|_| SessionError::Allocation)?;
        residents
            .try_reserve_exact(count)
            .map_err(|_| SessionError::Allocation)?;
        let available_assets = MAX_ASSETS.saturating_sub(self.media.len());
        let mut new_assets = 0;
        let mut total_frames = self.resident_frames;
        let mut total_bins = self.resident_waveform_bins;
        let mut total_bytes = self.resident_waveform_bytes;
        let mut cursor = match destination {
            AudioBatchDestination::Console(_) => 0,
            AudioBatchDestination::Track { start, .. }
            | AudioBatchDestination::NewTracks { start, .. } => start,
        };
        let following = options.following_destination(self.project(), destination, count)?;
        for (index, member) in prepared.into_iter().enumerate() {
            let destination = if index == 0 { destination } else { following };
            if member.audio.sample_rate() != self.project().sample_rate() {
                return Err(SessionError::Invalid(
                    "prepared audio sample rate differs from project",
                ));
            }
            let frames = u64::try_from(member.waveform.source_frames())
                .map_err(|_| SessionError::Invalid("decoded frame count exceeds project range"))?;
            if recording.is_none()
                && let Some(asset) = self.reusable_import_asset(&member)
            {
                // An unchanged resident file adds no asset, PCM or waveform.
                let placement = match destination {
                    AudioBatchDestination::Console(_) => {
                        let cell = console_cell
                            .ok_or(SessionError::Invalid("console import target missing"))?;
                        ExistingAudioPlacement::Session {
                            track: cell.track,
                            scene: cell.scene,
                            name: crate::imported_clip_name(&member.path),
                            source_start: 0,
                            source_end: frames,
                        }
                    }
                    AudioBatchDestination::Track { track, .. } => ExistingAudioPlacement::Clip {
                        track,
                        start: cursor,
                        overwrite: options.overwrite,
                    },
                    AudioBatchDestination::NewTracks { before_track, .. } => {
                        let name = options.new_track_name(self.project(), &member.path, count);
                        ExistingAudioPlacement::NewTrack {
                            name,
                            before_track,
                            start: cursor,
                        }
                    }
                };
                commands.push(
                    Command::from(hex_project::ClipCommand::ImportExistingAudio {
                        asset,
                        placement,
                    })
                    .with_auto_group_color(options.auto_color_group_tracks),
                );
                if matches!(following, AudioBatchDestination::Track { .. }) {
                    cursor = cursor
                        .checked_add(frames)
                        .ok_or(SessionError::Invalid("timeline end overflow"))?;
                }
                residents.push(None);
                continue;
            }
            new_assets += 1;
            if new_assets > available_assets {
                return Err(SessionError::Invalid("resident asset limit reached"));
            }
            total_frames = total_frames
                .checked_add(
                    member.additional_pcm_frames(
                        self.media
                            .values()
                            .chain(residents.iter().flatten())
                            .flat_map(|m| [&m.source_audio, &m.audio]),
                    )?,
                )
                .filter(|total| {
                    self.native_assets
                        .capacity_frames()
                        .ok()
                        .and_then(|n| n.checked_add(*total))
                        .is_some_and(|n| n <= self.max_resident_frames)
                })
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            self.validate_native_legacy_budget(total_frames)?;
            let bins = member.waveform.cached_bin_count();
            total_bins = total_bins
                .checked_add(bins)
                .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
            total_bytes = total_bytes
                .checked_add(
                    member
                        .waveform
                        .summary_bytes()
                        .ok_or(SessionError::Invalid("waveform memory count overflow"))?,
                )
                .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
            let end = cursor
                .checked_add(frames)
                .ok_or(SessionError::Invalid("timeline end overflow"))?;
            commands.push(match destination {
                AudioBatchDestination::Console(_) => {
                    let cell =
                        crate::import_batch::console::member(console_cell, recording, index)?;
                    Command::from(hex_project::ClipCommand::ImportPreparedSessionAudioClip {
                        track: cell.track,
                        scene: cell.scene,
                        name: crate::imported_clip_name(&member.path),
                        path: member.path,
                        source_sample_rate: member.source_sample_rate,
                        source_frames: member.source_frames,
                        playback_frames: frames,
                        conversion_version: member.conversion_version,
                        source_start: 0,
                        source_end: frames,
                        repeat: options.console_repeat,
                    })
                }
                AudioBatchDestination::Track { track, .. } if !options.overwrite => {
                    Command::from(hex_project::ClipCommand::ImportPreparedAudioClip {
                        track,
                        start: cursor,
                        path: member.path,
                        source_sample_rate: member.source_sample_rate,
                        source_frames: member.source_frames,
                        playback_frames: frames,
                        conversion_version: member.conversion_version,
                    })
                }
                AudioBatchDestination::Track { track, .. } => Command::from(
                    hex_project::ClipCommand::ImportPreparedAudioClipWithOverwrite {
                        track,
                        start: cursor,
                        path: member.path,
                        source_sample_rate: member.source_sample_rate,
                        source_frames: member.source_frames,
                        playback_frames: frames,
                        conversion_version: member.conversion_version,
                    },
                ),
                AudioBatchDestination::NewTracks { before_track, .. } => {
                    let name = options.new_track_name(self.project(), &member.path, count);
                    Command::from(hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                        name,
                        before_track,
                        start: cursor,
                        path: member.path,
                        source_sample_rate: member.source_sample_rate,
                        source_frames: member.source_frames,
                        playback_frames: frames,
                        conversion_version: member.conversion_version,
                    })
                    .with_auto_group_color(options.auto_color_group_tracks)
                }
            });
            if matches!(following, AudioBatchDestination::Track { .. }) {
                cursor = end;
            }
            residents.push(Some(ResidentAsset {
                source_audio: member.source_audio,
                audio: member.audio,
                waveform: member.waveform,
                frames,
                file_identity: member.file_identity,
            }));
        }
        self.media
            .try_reserve(new_assets)
            .map_err(|_| SessionError::Allocation)?;
        let mut candidate_media = self.media_bank();
        // Peak summaries retain their exact PCM owner. Keep all preparation
        // mutations private until the model/history/media transaction accepts;
        // a canceled candidate must not leave uncharged PCM in the display map.
        let candidate_waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let sine_table = self.sine_table();
        let stage = self.track_import(total_frames);
        let transforms = &self.audio_transforms;
        let waveforms = &candidate_waveforms;
        let legacy = self
            .media
            .values()
            .chain(residents.iter().flatten())
            .flat_map(|resident| [&resident.source_audio, &resident.audio])
            .collect::<Vec<_>>();
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (created, revision) = crate::import_batch::execute_import(
            &mut self.editor,
            commands,
            options,
            recording,
            |candidate, results| {
                let created = console::batch_results(
                    candidate,
                    results,
                    console_cell,
                    residents.len(),
                    recording,
                )?;
                for (result, resident) in created.iter().zip(&residents) {
                    let Created::Imported { asset, .. } = result else {
                        return Err(SessionError::Invalid(
                            "audio batch did not create its asset",
                        ));
                    };
                    let Some(resident) = resident else {
                        // A reused member must land on media that is already resident.
                        if !candidate_media.contains_key(asset) {
                            return Err(SessionError::Invalid(
                                "reused audio import lost its resident media",
                            ));
                        }
                        continue;
                    };
                    if candidate_media
                        .insert(*asset, resident.audio.clone())
                        .is_some()
                    {
                        return Err(SessionError::Invalid(
                            "audio batch asset identity collision",
                        ));
                    }
                }
                let revision = stage.prepare(
                    candidate,
                    &mut self.native_assets,
                    &mut self.source_overviews,
                    |native| {
                        prepare(
                            Preparation {
                                project: candidate,
                                media: &candidate_media,
                                native,
                                table: sine_table,
                                transforms,
                                waveforms,
                                legacy: &legacy,
                                limits,
                                max_frames,
                                shutdown,
                                wake,
                                previous,
                            },
                            &mut admit,
                        )
                    },
                )?;
                Ok::<_, SessionError>((created, revision))
            },
        )?;
        // All fallible work is complete. Created/results correspond one-for-one.
        // Exclusive control ownership makes this publication an infallible move;
        // the rejected path drops the private map and its unpublished PCM owners.
        *self.audio_clip_waveforms.get_mut() = candidate_waveforms.into_inner();
        for (result, resident) in created.iter().zip(residents) {
            if let (Created::Imported { asset, .. }, Some(resident)) = (result, resident) {
                self.media.insert(*asset, resident);
            }
        }
        self.resident_frames = total_frames;
        self.resident_waveform_bins = total_bins;
        self.resident_waveform_bytes = total_bytes;
        Ok((created, revision))
    }
}

#[cfg(test)]
mod tests;
