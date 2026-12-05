//! Owned-path control-side audio batches, with bounded polling and cancellation.
//! Resident file reads and conversion observe cooperative cancellation.
//! No UI, worker protocol, callback, source-file mutation or partial project
//! event lives here.
use crate::{PreparedImport, Session, SessionError, import_batch::AudioBatchDestination};
use hex_media::ResampleLimits;
use hex_project::{Created, Project};
use std::{
    fmt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

mod background;
use background::Inputs;
pub use background::{AudioBatchWork, BackgroundAudioRead, PreparedAudioRead};

/// Best-effort header probe for external drag feedback. Run off the UI thread.
/// Import independently reopens and validates every member before publication.
pub fn preview_frames(path: &std::path::Path, rate: u32) -> Option<u64> {
    let (frames, source_rate) = hex_media::source_duration(path).ok()?;
    hex_project::converted_frame_count(frames, source_rate, rate).ok()
}

const SOURCE_FRAMES: usize = crate::resident_import::IMPORT_FRAME_LIMIT;
const RETAINED_FRAMES: u64 = 8_000_000;
const OPEN: u8 = 0;
const CANCEL_REQUESTED: u8 = 1;
const COMMITTING: u8 = 2;
const COMPLETED: u8 = 3;
const CANCELED: u8 = 4;
const FAILED: u8 = 5;

/// Worker-owned identity, captured at drop and rechecked before commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioBatchContext {
    pub project_generation: u64,
    pub revision: u64,
    pub active_gesture: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioBatchPhase {
    Queued,
    Decoding,
    Converting,
    Prepared,
    Compiling,
    Checking,
    Verifying,
    Waveform,
    Committing,
    Completed,
    Canceled,
    Failed,
}

/// One atomic phase/member observation. Member numbers are one-based while
/// decoding/converting; completed counts denote fully prepared members.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioBatchProgress {
    pub phase: AudioBatchPhase,
    pub member: usize,
    pub completed_members: usize,
    /// Estimated preparation within the current unfinished member, in thousandths.
    /// Derived from measured pages/frames and approximate stage weights.
    pub member_progress: u16,
    pub total_members: usize,
    pub cancellation_requested: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioBatchCancel {
    Requested,
    AlreadyRequested,
    TooLate,
    Finished,
}

/// Maximum peak bins carried by a live display preview while an import reads.
pub const MAX_LIVE_WAVEFORM_BINS: usize = 1024;

/// Bounded display-only prefix peak snapshot observed while an audio import
/// reads on a background worker. Never confers audio, source or commit
/// authority, and contains only completed verified peak bins (`bins.len() <=
/// total_bins`, with `total_bins <= MAX_LIVE_WAVEFORM_BINS`).
#[derive(Clone, Debug, PartialEq)]
pub struct LoadingWaveformPreview {
    pub member_index: usize,
    pub total_bins: usize,
    pub total_frames: u64,
    pub bins: Arc<[[hex_media::waveform::Peak; 2]]>,
    pub identical_channels: bool,
}

/// Fixed-size progress/cancel atomics plus an optional bounded display-only
/// live waveform preview slot (`<= MAX_LIVE_WAVEFORM_BINS` peaks). Never owns
/// paths, PCM or project state. Polling progress and live-waveform revisions
/// uses bounded atomic loads; cancellation uses one CAS and never waits.
/// Phase and counts are atomic together. Commit/cancel arbitration is separate;
/// an intermediate poll may straddle a phase transition. Terminal polls after
/// completion observe the final member counts via acquire/release publication.
#[derive(Debug)]
pub struct AudioBatchControl {
    state: AtomicU8,
    /// Cooperative media work signal. Only the state machine arbitrates commit.
    stop_media_work: AtomicBool,
    progress: AtomicU64,
    live_waveform_revision: AtomicU64,
    live_waveform: Mutex<Option<LoadingWaveformPreview>>,
    total: usize,
}
impl AudioBatchControl {
    pub(crate) fn new(total: usize) -> Result<Self, AudioBatchError> {
        if total == 0 || total > hex_project::MAX_ASSETS {
            return Err(SessionError::Invalid("audio batch must contain 1..4096 members").into());
        }
        Ok(Self {
            state: AtomicU8::new(OPEN),
            stop_media_work: AtomicBool::new(false),
            progress: AtomicU64::new(0),
            live_waveform_revision: AtomicU64::new(0),
            live_waveform: Mutex::new(None),
            total,
        })
    }
    pub(crate) fn refuse(&self) {
        // A rejection must never rewrite a prior accepted operation's outcome.
        if self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| match state {
                OPEN => Some(FAILED),
                CANCEL_REQUESTED => Some(CANCELED),
                _ => None,
            })
            .is_ok()
        {
            self.stop_media_work.store(true, Ordering::Relaxed);
            self.clear_live_waveform();
        }
    }

    /// Monotonic revision bumped whenever the live waveform preview changes.
    /// UI poll ticks check this with a single atomic load before locking.
    pub fn live_waveform_revision(&self) -> u64 {
        self.live_waveform_revision.load(Ordering::Acquire)
    }

    /// Latest display-only completed prefix peak snapshot, if any.
    pub fn live_waveform(&self) -> Option<LoadingWaveformPreview> {
        self.live_waveform.lock().ok().and_then(|slot| slot.clone())
    }

    pub(crate) fn publish_live_waveform(
        &self,
        member_index: usize,
        total_bins: usize,
        total_frames: u64,
        bins: &[[hex_media::waveform::Peak; 2]],
        identical_channels: bool,
    ) {
        if self.state.load(Ordering::Acquire) != OPEN
            || member_index >= self.total
            || total_bins == 0
            || total_frames == 0
            || bins.is_empty()
        {
            return;
        }
        let completed = bins.len().min(total_bins);
        let (display_total, display_bins): (usize, Arc<[[hex_media::waveform::Peak; 2]]>) =
            if total_bins <= MAX_LIVE_WAVEFORM_BINS {
                (total_bins, Arc::from(&bins[..completed]))
            } else {
                // Downsample only fully completed display bins so no partial or
                // fabricated trailing peaks are ever published while reading.
                let count = MAX_LIVE_WAVEFORM_BINS;
                let mut reduced = Vec::new();
                for bin in 0..count {
                    let start = bin * total_bins / count;
                    let end = ((bin + 1) * total_bins / count)
                        .max(start + 1)
                        .min(total_bins);
                    if end > completed {
                        break;
                    }
                    let mut merged = bins[start];
                    for peak in &bins[start + 1..end] {
                        merged[0].min = merged[0].min.min(peak[0].min);
                        merged[0].max = merged[0].max.max(peak[0].max);
                        merged[1].min = merged[1].min.min(peak[1].min);
                        merged[1].max = merged[1].max.max(peak[1].max);
                    }
                    reduced.push(merged);
                }
                if reduced.is_empty() {
                    return;
                }
                (count, Arc::from(reduced))
            };
        let preview = LoadingWaveformPreview {
            member_index,
            total_bins: display_total,
            total_frames,
            bins: display_bins,
            identical_channels,
        };
        // A background prefix can finish after the control worker retires the import.
        // Check under the same lock as terminal cleanup to keep the slot retired.
        if let Ok(mut slot) = self.live_waveform.lock()
            && self.state.load(Ordering::Acquire) == OPEN
        {
            *slot = Some(preview);
            drop(slot);
            self.live_waveform_revision.fetch_add(1, Ordering::Release);
        }
    }

    pub(crate) fn publish_live_waveform_summary(
        &self,
        member_index: usize,
        waveform: &hex_media::waveform::Waveform,
    ) {
        let bins = waveform
            .evenly_grouped_peaks(MAX_LIVE_WAVEFORM_BINS)
            .unwrap_or_else(|| waveform.bins());
        self.publish_live_waveform(
            member_index,
            bins.len(),
            waveform.source_frames() as u64,
            bins,
            waveform.has_identical_channels(),
        );
    }

    pub(crate) fn clear_live_waveform(&self) {
        if let Ok(mut slot) = self.live_waveform.lock()
            && slot.take().is_some()
        {
            drop(slot);
            self.live_waveform_revision.fetch_add(1, Ordering::Release);
        }
    }

    pub fn request_cancel(&self) -> AudioBatchCancel {
        let outcome = match self.state.compare_exchange(
            OPEN,
            CANCEL_REQUESTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => AudioBatchCancel::Requested,
            Err(CANCEL_REQUESTED) => AudioBatchCancel::AlreadyRequested,
            Err(COMMITTING | COMPLETED) => AudioBatchCancel::TooLate,
            Err(_) => AudioBatchCancel::Finished,
        };
        if matches!(
            outcome,
            AudioBatchCancel::Requested | AudioBatchCancel::AlreadyRequested
        ) {
            self.stop_media_work.store(true, Ordering::Relaxed);
        }
        outcome
    }
    pub fn progress(&self) -> AudioBatchProgress {
        let state = self.state.load(Ordering::Acquire);
        let packed = self.progress.load(Ordering::Acquire);
        let phase = match state {
            COMMITTING => AudioBatchPhase::Committing,
            COMPLETED => AudioBatchPhase::Completed,
            CANCELED => AudioBatchPhase::Canceled,
            FAILED => AudioBatchPhase::Failed,
            _ => match packed & 7 {
                1 => AudioBatchPhase::Decoding,
                2 => AudioBatchPhase::Converting,
                3 => AudioBatchPhase::Prepared,
                4 => AudioBatchPhase::Compiling,
                5 => AudioBatchPhase::Checking,
                6 => AudioBatchPhase::Verifying,
                7 => AudioBatchPhase::Waveform,
                _ => AudioBatchPhase::Queued,
            },
        };
        AudioBatchProgress {
            phase,
            member: ((packed >> 3) & 8191) as usize,
            completed_members: ((packed >> 16) & 8191) as usize,
            member_progress: (packed >> 32) as u16,
            total_members: self.total,
            cancellation_requested: state == CANCEL_REQUESTED || state == CANCELED,
        }
    }
    fn publish(&self, phase: u64, member: usize, completed: usize) {
        self.progress.store(
            phase | ((member as u64) << 3) | ((completed as u64) << 16),
            Ordering::Release,
        );
    }
    fn report_work(
        &self,
        phase: AudioBatchPhase,
        index: usize,
        done: usize,
        total: usize,
        waveform: bool,
    ) {
        let (base, span) = match phase {
            AudioBatchPhase::Verifying if waveform => (0, 250),
            AudioBatchPhase::Verifying => (0, 999),
            AudioBatchPhase::Waveform => (250, 749),
            AudioBatchPhase::Converting => (100, 850),
            _ => return,
        };
        let fraction = base + (span * (done.min(total) as u128) / total.max(1) as u128) as u64;
        let packed =
            phase as u64 | (((index + 1) as u64) << 3) | ((index as u64) << 16) | (fraction << 32);
        if self.progress.load(Ordering::Relaxed) != packed {
            self.progress.store(packed, Ordering::Release);
        }
    }
    fn check_open(&self) -> Result<(), AudioBatchError> {
        match self.state.load(Ordering::Acquire) {
            OPEN => Ok(()),
            CANCEL_REQUESTED | CANCELED => Err(AudioBatchError::Canceled),
            _ => Err(SessionError::Invalid("audio batch control already used").into()),
        }
    }
    fn claim_commit(&self) -> Result<(), SessionError> {
        self.state
            .compare_exchange(OPEN, COMMITTING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| SessionError::Invalid("audio batch canceled before commit"))
    }
}

#[derive(Debug)]
pub enum AudioBatchError {
    Canceled,
    ContextChanged,
    Session(SessionError),
    Member {
        member: usize,
        path: PathBuf,
        source: SessionError,
    },
}
impl fmt::Display for AudioBatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("audio batch canceled before commit"),
            Self::ContextChanged => {
                f.write_str("audio batch canceled · project or gesture changed")
            }
            Self::Session(source) => write!(f, "audio batch refused: {source}"),
            Self::Member {
                member,
                path,
                source,
            } => write!(
                f,
                "audio batch refused at file {member} · {}: {source}",
                hex_storage::text::verbatim(path.display())
            ),
        }
    }
}
impl std::error::Error for AudioBatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Session(source) | Self::Member { source, .. } => Some(source),
            _ => None,
        }
    }
}
impl From<SessionError> for AudioBatchError {
    fn from(error: SessionError) -> Self {
        Self::Session(error)
    }
}

/// One owned operation. Consuming `run` prevents duplicate execution. Staged PCM
/// stays on its calling control worker and only escapes as a committed revision.
/// A successful result is final; later journal/publication errors cannot roll it
/// back. Callers must report them separately and offer the single canonical Undo.
pub struct AudioBatchImport {
    paths: Vec<PathBuf>,
    destination: AudioBatchDestination,
    options: crate::import_batch::AudioImportOptions,
    context: AudioBatchContext,
    project: Arc<Project>,
    inputs: Option<Inputs>,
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
                super::import_batch::console::validate(session.project(), target, count)?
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
            resident_frames: session.resident_frames(),
            resident_assets: session.media.len(),
            max_resident_frames: session.max_resident_frames(),
            pcm_frame_allowance: session
                .max_resident_frames()
                .saturating_sub(session.resident_frames()),
            source_epoch: session.semantic_source_epoch,
        })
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
