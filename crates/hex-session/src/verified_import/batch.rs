//! Verified audio file verification and atomic batch import transactions.
use super::{VerifiedImportDestination, verified_import_command};
use crate::{audio_sources::*, *};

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
    pub(crate) recording: Option<&'a crate::import_batch::ConsoleRecording>,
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
            recording,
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
        let track_name =
            crate::sample_track_name(self.project(), sources.first().map(|source| source.path()));
        let (mut commands, console_cell) = crate::import_batch::console::prefix(
            self.project(),
            destination,
            sources.len(),
            recording,
            &track_name,
            options.new_track_gain,
            options.auto_color_group_tracks,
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
        for (index, source) in sources.iter().enumerate() {
            let destination = if index == 0 { destination } else { following };
            let target = match destination {
                AudioBatchDestination::Console(_) => {
                    let cell =
                        crate::import_batch::console::member(console_cell, recording, index)?;
                    VerifiedImportDestination::Session {
                        track: cell.track,
                        scene: cell.scene,
                        repeat: options.console_repeat,
                    }
                }
                AudioBatchDestination::Track { track, .. } => VerifiedImportDestination::Track {
                    track,
                    start: cursor,
                    overwrite: options.overwrite,
                },
                AudioBatchDestination::NewTracks { before_track, .. } => {
                    VerifiedImportDestination::NewTrack {
                        before: before_track,
                        start: cursor,
                    }
                }
            };
            commands.push(
                verified_import_command(source, target, || {
                    options.new_track_name(self.project(), source.path(), sources.len())
                })
                .with_auto_group_color(options.auto_color_group_tracks && recording.is_none()),
            );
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
        let stage = self.track_import(self.resident_frames);
        let transforms = &self.audio_transforms;
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (created, prepared) = crate::import_batch::execute_import(
            &mut self.editor,
            commands,
            crate::import_batch::AudioImportOptions {
                warp: hex_project::AudioImportWarp::Off,
                ..options
            },
            recording,
            |candidate, results| {
                let created = crate::import_batch::console::batch_results(
                    candidate,
                    results,
                    console_cell,
                    sources.len(),
                    recording,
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
                let prepared = stage.prepare(
                    candidate,
                    &mut self.native_assets,
                    &mut self.source_overviews,
                    |native| {
                        prepare(
                            crate::import_batch::Preparation {
                                project: candidate,
                                media: &bank,
                                native,
                                table: Arc::clone(&table),
                                transforms,
                                waveforms: &candidate_waveforms,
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
