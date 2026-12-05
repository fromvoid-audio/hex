//! Atomic progress, cooperative cancellation, live waveform preview, and error types for audio batch imports.
use crate::SessionError;
use std::{
    fmt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

pub(super) const OPEN: u8 = 0;
pub(super) const CANCEL_REQUESTED: u8 = 1;
pub(super) const COMMITTING: u8 = 2;
pub(super) const COMPLETED: u8 = 3;
pub(super) const CANCELED: u8 = 4;
pub(super) const FAILED: u8 = 5;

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
    pub(super) state: AtomicU8,
    /// Cooperative media work signal. Only the state machine arbitrates commit.
    pub(super) stop_media_work: AtomicBool,
    progress: AtomicU64,
    live_waveform_revision: AtomicU64,
    live_waveform: Mutex<Option<LoadingWaveformPreview>>,
    pub(super) total: usize,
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

    pub(super) fn publish(&self, phase: u64, member: usize, completed: usize) {
        self.progress.store(
            phase | ((member as u64) << 3) | ((completed as u64) << 16),
            Ordering::Release,
        );
    }

    pub(super) fn report_work(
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

    pub(super) fn check_open(&self) -> Result<(), AudioBatchError> {
        match self.state.load(Ordering::Acquire) {
            OPEN => Ok(()),
            CANCEL_REQUESTED | CANCELED => Err(AudioBatchError::Canceled),
            _ => Err(SessionError::Invalid("audio batch control already used").into()),
        }
    }

    pub(super) fn claim_commit(&self) -> Result<(), SessionError> {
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
