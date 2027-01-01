//! Owned-path control-side audio batches, with bounded polling and cancellation.
//! Resident file reads and conversion observe cooperative cancellation.
//! No UI, worker protocol, callback, source-file mutation or partial project
//! event lives here.
use crate::{PreparedImport, Session, SessionError, import_batch::AudioBatchDestination};
use hex_media::ResampleLimits;
use hex_project::{Created, Project};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};

mod background;
mod control;
use background::Inputs;
pub use background::{AudioBatchWork, BackgroundAudioRead, PreparedAudioRead};
pub use control::{
    AudioBatchCancel, AudioBatchContext, AudioBatchControl, AudioBatchError, AudioBatchPhase,
    AudioBatchProgress, LoadingWaveformPreview, MAX_LIVE_WAVEFORM_BINS,
};
use control::{CANCEL_REQUESTED, COMPLETED, FAILED};

/// Best-effort header probe for external drag feedback. Run off the UI thread.
/// Import independently reopens and validates every member before publication.
pub fn preview_frames(path: &std::path::Path, rate: u32) -> Option<u64> {
    let (frames, source_rate) = hex_media::source_duration(path).ok()?;
    hex_project::converted_frame_count(frames, source_rate, rate).ok()
}

const SOURCE_FRAMES: usize = crate::resident_import::IMPORT_FRAME_LIMIT;
const RETAINED_FRAMES: u64 = 8_000_000;

/// One owned operation. Consuming `run` prevents duplicate execution. Staged PCM
/// stays on its calling control worker and only escapes as a committed revision.
/// A successful result is final; later journal/publication errors cannot roll it
/// back. Report them separately and retain the admitted history steps.
pub struct AudioBatchImport {
    paths: Vec<PathBuf>,
    destination: AudioBatchDestination,
    options: crate::import_batch::AudioImportOptions,
    context: AudioBatchContext,
    project: Arc<Project>,
    inputs: Option<Inputs>,
    recording: Option<crate::import_batch::ConsoleRecording>,
    resident_frames: u64,
    resident_assets: usize,
    max_resident_frames: u64,
    pcm_frame_allowance: u64,
    source_epoch: u64,
    control: Arc<AudioBatchControl>,
}
impl AudioBatchImport {
    /// Capture owned payload order and actual Session capacities without I/O.
    pub fn capture(
        paths: Vec<PathBuf>,
        destination: AudioBatchDestination,
        session: &Session,
        context: AudioBatchContext,
    ) -> Result<Self, AudioBatchError> {
        let control = Arc::new(AudioBatchControl::new(paths.len())?);
        Self::capture_with_control(
            paths,
            destination,
            session,
            context,
            control,
            Default::default(),
        )
    }

    pub(crate) fn capture_with_control(
        paths: Vec<PathBuf>,
        destination: AudioBatchDestination,
        session: &Session,
        context: AudioBatchContext,
        control: Arc<AudioBatchControl>,
        options: crate::import_batch::AudioImportOptions,
    ) -> Result<Self, AudioBatchError> {
        Self::capture_for_work(
            paths,
            destination,
            session,
            context,
            control,
            options,
            &AudioBatchWork::Inline,
        )
    }

    pub(crate) fn capture_for_work(
        paths: Vec<PathBuf>,
        destination: AudioBatchDestination,
        session: &Session,
        context: AudioBatchContext,
        control: Arc<AudioBatchControl>,
        options: crate::import_batch::AudioImportOptions,
        work: &AudioBatchWork,
    ) -> Result<Self, AudioBatchError> {
        if context.active_gesture {
            return Err(AudioBatchError::ContextChanged);
        }
        options.validate()?;
        let count = paths.len();
        if count != control.total {
            return Err(SessionError::Invalid("audio batch control count differs").into());
        }
        control.check_open()?;
        if !session.can_stage_import_paths(&paths) {
            return Err(
                SessionError::Invalid("audio batch exceeds retained asset capacity").into(),
            );
        }
        match destination {
            AudioBatchDestination::Console(target) => {
                // A recording supplies its own validated per-file map in for_recording.
                if !matches!(work, AudioBatchWork::Recording(_)) {
                    super::import_batch::console::validate(session.project(), target, count)?;
                }
            }
            AudioBatchDestination::Track { track, .. } => {
                session
                    .project()
                    .track(track)
                    .ok_or(SessionError::Invalid("track no longer exists"))?;
            }
            AudioBatchDestination::NewTracks { before_track, .. } => {
                if session
                    .project()
                    .tracks()
                    .len()
                    .checked_add(options.new_tracks(count))
                    .is_none_or(|n| n > hex_project::MAX_TRACKS)
                {
                    return Err(SessionError::Invalid("track limit reached").into());
                }
                if before_track.is_some_and(|id| session.project().track(id).is_none()) {
                    return Err(
                        SessionError::Invalid("track insertion anchor no longer exists").into(),
                    );
                }
            }
        }
        Ok(Self {
            control,
            paths,
            destination,
            options,
            context,
            project: session.project_arc(),
            inputs: None,
            recording: None,
            resident_frames: session.resident_frames(),
            resident_assets: session.media.len(),
            max_resident_frames: session.max_resident_frames(),
            pcm_frame_allowance: session
                .max_resident_frames()
                .saturating_sub(session.resident_frames()),
            source_epoch: session.semantic_source_epoch,
        })
    }
    pub(crate) fn for_recording(
        mut self,
        recording: crate::import_batch::ConsoleRecording,
    ) -> Result<Self, AudioBatchError> {
        recording.validate(&self.project, self.destination, self.paths.len())?;
        self.recording = Some(recording);
        Ok(self)
    }

    /// Restrict decoding to the actual working allowance captured by the host.
    /// Final publication still performs its original resource admission.
    pub(crate) fn with_pcm_frame_allowance(mut self, allowance: u64) -> Self {
        self.pcm_frame_allowance = self.pcm_frame_allowance.min(allowance);
        self
    }

    fn requires_file_backing(
        &self,
        reservation: Option<crate::SourcePlanReservation>,
        current: &mut impl FnMut() -> AudioBatchContext,
    ) -> Result<bool, AudioBatchError> {
        let Some(reservation) = reservation else {
            return Ok(false);
        };
        // Spill plain streamable batches once resident working-set usage would
        // exceed RETAINED_FRAMES, while keeping full pcm_frame_allowance for
        // resident-only encodings and auto-warp imports.
        let spill_allowance = if self.options.warp == hex_project::AudioImportWarp::Off {
            self.pcm_frame_allowance
                .min(RETAINED_FRAMES.saturating_sub(self.resident_frames))
        } else {
            self.pcm_frame_allowance
        };
        let mut required = 0u64;
        for (index, path) in self.paths.iter().enumerate() {
            self.control.publish(5, index + 1, 0);
            self.check(current)?;
            // Preserve the resident decoder's broader encoding support when a
            // fixed-frame header cannot describe a source that may still fit.
            let limits = hex_media::WavReaderLimits {
                max_window_frames: 0,
                ..reservation.reader.reader
            };
            let Ok(reader) = hex_media::WavFrameReader::open(path, limits) else {
                continue;
            };
            if crate::resident_import::exceeds_file_limits(
                reader.file_len(),
                reader.source_frames(),
            ) {
                return Ok(true);
            }
            let output = hex_project::converted_frame_count(
                reader.source_frames(),
                reader.sample_rate(),
                self.project.sample_rate(),
            )
            .map_err(SessionError::from)?;
            let frames = if reader.sample_rate() == self.project.sample_rate() {
                reader.source_frames()
            } else {
                reader
                    .source_frames()
                    .checked_add(output)
                    .ok_or(SessionError::Invalid("import pcm frame count overflow"))?
            };
            required = required
                .checked_add(frames)
                .ok_or(SessionError::Invalid("import pcm frame count overflow"))?;
            if required > spill_allowance {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn control(&self) -> Arc<AudioBatchControl> {
        Arc::clone(&self.control)
    }

    /// Run on the canonical control worker. `current` supplies actual current
    /// generation/revision/gesture state, not an optimistic UI projection.
    /// The media reader, resampler and waveform scan poll cancellation during
    /// bounded work. Project context is rechecked between phases and at
    /// mixed-rate output windows.
    /// The state machine arbitrates cancellation immediately before commit.
    pub fn run(
        self,
        session: &mut Session,
        previous: Option<&hex_engine::PreparedRevision>,
        current: impl FnMut() -> AudioBatchContext,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), AudioBatchError> {
        self.run_with_storage_admission(session, previous, current, |_, _| Ok(()))
    }
    pub(crate) fn run_with_storage_admission(
        self,
        session: &mut Session,
        previous: Option<&hex_engine::PreparedRevision>,
        current: impl FnMut() -> AudioBatchContext,
        storage: impl FnOnce(&Session, &[PreparedImport]) -> Result<(), SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), AudioBatchError> {
        self.run_with_storage_admission_using(
            session,
            previous,
            current,
            storage,
            crate::import_batch::prepare_asset_free,
        )
    }
    pub(crate) fn run_with_storage_admission_using(
        mut self,
        session: &mut Session,
        previous: Option<&hex_engine::PreparedRevision>,
        mut current: impl FnMut() -> AudioBatchContext,
        storage: impl FnOnce(&Session, &[PreparedImport]) -> Result<(), SessionError>,
        prepare: impl FnOnce(
            crate::import_batch::Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), AudioBatchError> {
        let control = self.control();
        let mut owns_commit = false;
        let result = self.run_inner(
            session,
            previous,
            &mut current,
            storage,
            prepare,
            &mut || {
                control.claim_commit()?;
                owns_commit = true;
                Ok(())
            },
        );
        if result.is_ok() {
            control.publish(0, self.paths.len(), self.paths.len());
            control.state.store(COMPLETED, Ordering::Release);
            control.clear_live_waveform();
        } else if owns_commit {
            // Preparation can still fail after its final admission.
            control.state.store(FAILED, Ordering::Release);
            control.clear_live_waveform();
        } else {
            control.refuse();
        }
        result
    }
    fn check(
        &self,
        current: &mut impl FnMut() -> AudioBatchContext,
    ) -> Result<(), AudioBatchError> {
        self.control.check_open()?;
        if current() != self.context {
            return Err(AudioBatchError::ContextChanged);
        }
        // The caller can request cancellation while obtaining current context.
        self.control.check_open()
    }
    fn run_inner(
        &mut self,
        session: &mut Session,
        previous: Option<&hex_engine::PreparedRevision>,
        current: &mut impl FnMut() -> AudioBatchContext,
        storage: impl FnOnce(&Session, &[PreparedImport]) -> Result<(), SessionError>,
        prepare: impl FnOnce(
            crate::import_batch::Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
        claim_commit: &mut dyn FnMut() -> Result<(), SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), AudioBatchError> {
        self.check(current)?;
        if !session.matches_captured_project(&self.project)
            || session.resident_frames() != self.resident_frames
            || session.media.len() != self.resident_assets
            || session.max_resident_frames() != self.max_resident_frames
            || session.semantic_source_epoch != self.source_epoch
        {
            return Err(AudioBatchError::ContextChanged);
        }
        // A repeated browser insert can share the original PCM and its waveform.
        let reused = match (&self.inputs, self.paths.as_slice()) {
            (None, [path]) if self.resident_assets != 0 => std::path::absolute(path)
                .ok()
                .and_then(|path| session.unchanged_resident_import(&path)),
            _ => None,
        };
        if matches!(&self.inputs, Some(Inputs::Verified(_)))
            || self.inputs.is_none()
                && reused.is_none()
                && (session.audio_mode() == crate::DocumentAudioMode::VerifiedStreaming
                    || self.requires_file_backing(session.source_plan_reservation(), current)?)
        {
            // The verified backend creates a binding for each member, even when
            // its path matched a possible resident reuse at capture.
            if self.paths.len() > hex_project::MAX_ASSETS.saturating_sub(self.resident_assets) {
                return Err(
                    SessionError::Invalid("audio batch exceeds retained asset capacity").into(),
                );
            }
            if self.options.warp != hex_project::AudioImportWarp::Off {
                return Err(SessionError::Invalid(
                    "auto-warp import is unavailable for this audio backend",
                )
                .into());
            }
            storage(session, &[])?;
            return self.run_verified(session, previous, current, prepare, claim_commit);
        }
        let prepared = match (self.inputs.take(), reused) {
            (Some(Inputs::Resident(members)), _) => {
                let retained = members.iter().try_fold(0u64, |sum, member| {
                    sum.checked_add(member.retained_pcm_frames()?)
                        .ok_or(SessionError::Invalid("import frame count overflow"))
                })?;
                if retained > self.pcm_frame_allowance {
                    return Err(SessionError::Invalid("resident import no longer fits").into());
                }
                members
            }
            (Some(Inputs::Verified(_)), _) => return Err(AudioBatchError::ContextChanged),
            (None, Some(member)) => {
                self.control
                    .publish_live_waveform_summary(0, member.waveform());
                self.control.publish(3, 1, 1);
                vec![member]
            }
            (None, None) => self.read_resident(current)?,
        };
        self.check(current)?;
        storage(session, &prepared)?;
        self.control.publish(4, self.paths.len(), self.paths.len());
        // The canonical backend admits twice: before candidate construction and
        // after its single compile, immediately before history/media commit.
        let mut admissions = 0;
        let mut admission_error = None;
        let result = session.import_prepared_batch_with(
            crate::import_batch::PreparedBatchImport {
                recording: self.recording.as_ref(),
                prepared,
                destination: self.destination,
                expected_project: &self.project,
                previous,
                options: self.options,
            },
            || {
                if let Err(error) = self.check(current) {
                    admission_error = Some(error);
                    return Err(SessionError::Invalid(
                        "audio batch canceled · context or cancellation changed",
                    ));
                }
                admissions += 1;
                if admissions == 2
                    && let Err(error) = claim_commit()
                {
                    admission_error = Some(AudioBatchError::Canceled);
                    return Err(error);
                }
                Ok(())
            },
            prepare,
        );
        match result {
            Ok(value) => Ok(value),
            Err(_) if self.control.state.load(Ordering::Acquire) == CANCEL_REQUESTED => {
                Err(AudioBatchError::Canceled)
            }
            Err(error) => Err(admission_error.unwrap_or_else(|| error.into())),
        }
    }
    fn decode_resident_source(
        &self,
        path: impl AsRef<std::path::Path>,
        max_frames: usize,
    ) -> Result<hex_media::DecodedAudio, hex_media::ImportError> {
        crate::resident_import::decode_resident_import_with_frame_limit(
            path,
            max_frames,
            &self.control.stop_media_work,
        )
    }

    fn read_resident(
        &self,
        current: &mut impl FnMut() -> AudioBatchContext,
    ) -> Result<Vec<PreparedImport>, AudioBatchError> {
        let mut remaining = self.pcm_frame_allowance;
        let mut prepared = Vec::new();
        prepared
            .try_reserve_exact(self.paths.len())
            .map_err(|_| SessionError::Allocation)?;
        for (index, original) in self.paths.iter().enumerate() {
            self.check(current)?;
            if remaining == 0 {
                return Err(AudioBatchError::Member {
                    member: index + 1,
                    path: original.clone(),
                    source: SessionError::Invalid("resident audio frame limit reached"),
                });
            }
            let path = if original.is_absolute() {
                original.clone()
            } else {
                std::env::current_dir()
                    .map_err(|e| AudioBatchError::Member {
                        member: index + 1,
                        path: original.clone(),
                        source: SessionError::Media(hex_media::ImportError::Io(e)),
                    })?
                    .join(original)
            };
            self.control.publish(1, index + 1, index);
            self.check(current)?;
            let remaining_capacity = usize::try_from(remaining).map_err(|_| {
                SessionError::Invalid("resident frame limit exceeds addressable range")
            })?;
            let decoded = self.decode_resident_source(path, remaining_capacity);
            self.check(current)?;
            let decoded = decoded.map_err(|error| AudioBatchError::Member {
                member: index + 1,
                path: original.clone(),
                source: SessionError::Media(error),
            })?;
            self.control.publish(2, index + 1, index);
            self.check(current)?;
            let version = hex_project::import_conversion_version(
                decoded.sample_rate(),
                self.project.sample_rate(),
            );
            let max_output_frames = PreparedImport::playback_frame_allowance(
                decoded.audio(),
                version,
                remaining_capacity,
            );
            let mut interruption = Ok(());
            let converted = PreparedImport::convert(
                decoded,
                self.project.sample_rate(),
                ResampleLimits {
                    max_source_frames: SOURCE_FRAMES,
                    max_output_frames,
                },
                version,
                &self.control.stop_media_work,
                |done, total| {
                    self.control.report_work(
                        AudioBatchPhase::Converting,
                        index,
                        done,
                        total,
                        false,
                    );
                    interruption = self.check(current);
                    if interruption.is_err() {
                        self.control.stop_media_work.store(true, Ordering::Relaxed);
                    }
                },
            );
            interruption?;
            self.check(current)?;
            let member = converted.map_err(|source| AudioBatchError::Member {
                member: index + 1,
                path: original.clone(),
                source,
            })?;
            remaining = remaining
                .checked_sub(member.retained_pcm_frames()?)
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            self.control
                .publish_live_waveform_summary(index, member.waveform());
            prepared.push(member);
            self.control.publish(3, index + 1, index + 1);
        }
        Ok(prepared)
    }

    fn read_verified(
        &self,
        session: &Session,
        current: &mut impl FnMut() -> AudioBatchContext,
    ) -> Result<Vec<crate::VerifiedAudioFile>, AudioBatchError> {
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(self.paths.len())
            .map_err(|_| SessionError::Allocation)?;
        for (index, original) in self.paths.iter().enumerate() {
            self.check(current)?;
            let path = if original.is_absolute() {
                original.clone()
            } else {
                std::env::current_dir()
                    .map_err(|e| AudioBatchError::Member {
                        member: index + 1,
                        path: original.clone(),
                        source: SessionError::Media(hex_media::ImportError::Io(e)),
                    })?
                    .join(original)
            };
            self.control.publish(6, index + 1, index);
            let waveform = session.audio_mode() == crate::DocumentAudioMode::Resident;
            let inspected = session.verify_audio_with_peaks(
                crate::verified_import::VerifyAudioRequest {
                    path,
                    pending: &sources,
                    conversion: None,
                    previous: None,
                    defer_cache_work: false,
                },
                || self.control.check_open().is_err(),
                |phase, done, total| {
                    self.control
                        .report_work(phase, index, done, total, waveform)
                },
                |peaks| {
                    self.control.publish_live_waveform(
                        index,
                        peaks.total_bins(),
                        peaks.playback_frames() as u64,
                        peaks.completed_bins(),
                        peaks.is_identical_channels(),
                    );
                },
            );
            self.check(current)?;
            let source = inspected.map_err(|source| AudioBatchError::Member {
                member: index + 1,
                path: original.clone(),
                source,
            })?;
            if waveform
                && source.was_analysis_restored()
                && let Some(cached) = source.cached_waveform()
            {
                self.control.publish_live_waveform_summary(index, cached);
            }
            sources.push(source);
            self.control.publish(3, index + 1, index + 1);
        }
        Ok(sources)
    }
    fn run_verified(
        &mut self,
        session: &mut Session,
        previous: Option<&hex_engine::PreparedRevision>,
        current: &mut impl FnMut() -> AudioBatchContext,
        prepare: impl FnOnce(
            crate::import_batch::Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
        claim_commit: &mut dyn FnMut() -> Result<(), SessionError>,
    ) -> Result<(Vec<Created>, Arc<hex_engine::PreparedRevision>), AudioBatchError> {
        let sources = match self.inputs.take() {
            Some(Inputs::Verified(sources)) => sources,
            Some(Inputs::Resident(_)) => return Err(AudioBatchError::ContextChanged),
            None => self.read_verified(session, current)?,
        };
        self.check(current)?;
        self.control.publish(4, self.paths.len(), self.paths.len());
        let mut admissions = 0;
        let mut admission_error = None;
        let result = session.import_verified_batch_with(
            crate::verified_import::VerifiedBatchImport {
                recording: self.recording.as_ref(),
                sources,
                destination: self.destination,
                expected: &self.project,
                previous,
                options: self.options,
            },
            || {
                if let Err(error) = self.check(current) {
                    admission_error = Some(error);
                    return Err(SessionError::Invalid("audio batch context changed"));
                }
                admissions += 1;
                if admissions == 2 {
                    claim_commit()?;
                }
                Ok(())
            },
            prepare,
        );
        match result {
            Ok(value) => Ok(value),
            Err(_) if self.control.state.load(Ordering::Acquire) == CANCEL_REQUESTED => {
                Err(AudioBatchError::Canceled)
            }
            Err(error) => Err(admission_error.unwrap_or_else(|| error.into())),
        }
    }
}

#[cfg(test)]
mod tests;
