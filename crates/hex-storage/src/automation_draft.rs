//! Immutable-source-bound, control-side automation capture files.
//!
//! This independent versioned format does not change the project schema. The
//! complete current-format source checkpoint appears once; fixed-size chained
//! records retain exact normalized applications and actual terminal clocks.
//! Capture duration never grows a resident event collection or ordinal index.
//! Append accepts at most 64 events, validates the whole batch before writing,
//! and acknowledges durability only after sync. A write/sync failure is sticky:
//! the file and acknowledged prefix remain available for explicit recovery.
//!
//! The file itself carries a cooperative exclusive writer/shared reader lock.
//! Locks release on close; neither owner deletes files on drop. Readers require
//! writer quiescence and report missing, torn or corrupt terminals visibly. An
//! integrity chain detects accidental damage, not malicious authenticated input.
//! Provider capability/adoption and source path normalization belong to Session;
//! this owner checks neutral source inventory and refuses relative media paths.
//! The closed completed-take reader also owns semantic clock validation and bounded
//! projected spans; Session retains live admission and canonical adoption. Full
//! checkpoints/tokens remain reader-owned, with no native footprint claim.
//! Version 1 retains its original unknown-clock header for recovery. Version 2
//! additionally retains an explicit configured capture clock; it does not infer
//! that clock from the saved loop marker. Version3 adds raw VST3 targets to
//! that clocked header, retaining their exact class in the embedded source.
//! Historical1/2 reject the new target kind. Version4 groups exact VST3
//! targets with one source header and a separate record kind for each actual
//! per-parameter restoration. No format proves live admission.
use crate::StorageError;
#[cfg(test)]
use crate::{decode, encode};
use hex_project::{AutomationValue, DeviceAutomationTarget, DeviceId, Project, TrackId};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};
use std::{
    fmt,
    path::{Path, PathBuf},
};
#[cfg(test)]
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
};

const MAGIC: &[u8; 8] = b"HEXADFT\0";
const VERSION: u32 = 1;
const CLOCK_VERSION: u32 = 2;
// Version3 adds raw VST3 target kind4 to the explicit-clock header. The exact
// class remains in the integrity-checked embedded source; versions1/2 never
// reinterpret this kind. Native/track writers retain their historical format.
const VST3_CLOCK_VERSION: u32 = 3;
const VST3_GROUP_VERSION: u32 = 4;

mod completed;
pub use completed::{CompletedDraft, CompletedGroupedDraft};
mod group;
pub use group::{GroupApplication, GroupDraftEvent, MAX_GROUP_TARGETS, Vst3GroupTarget};
use group::{GroupHeader, GroupState};
mod reader;
pub use reader::DraftReader;
#[cfg(all(test, unix))]
use reader::confirm_draft_path;
mod records;
use records::{RecordReader, clock_follows, put, seal, u32_at, u64_at, validate_capture_clock};
#[cfg(test)]
use records::{buffered_records, clock, event_record, read_record, terminal_record, valid_hash};
mod take;
pub use take::{
    AutomationSharedData, CompletedAutomationTake, MAX_PREVIEW_QUERIES, MAX_SCALAR_RANGE_FRAMES,
    MAX_SPANS_PER_STEP, PreparedAutomationTake, PreparedAutomationTakeDataLayout,
    ProjectedAutomationSpan, ProjectedGroupLane, ProjectedSpanCursor, SpanReadProgress,
    SpanReadState, TakeOpenError, automation_projection_fingerprint,
};
mod target;
use target::{metadata, resolve_target};
mod writer;
pub use writer::DraftWriter;

const PREFIX_BYTES: usize = 32;
const RECORD_BYTES: usize = 96;
const PAYLOAD_BYTES: usize = 64;
const MAX_METADATA_BYTES: u64 = 1024;
const RECORD_BATCH: usize = 64;
pub const MAX_APPEND_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftTarget {
    TrackGain {
        track: TrackId,
    },
    Device {
        device: DeviceId,
        target: DeviceAutomationTarget,
    },
    Vst3Group(Vst3GroupTarget),
}

/// Actual confirmed application, never an enqueue receipt or requested clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppliedEvent {
    pub sequence: u64,
    pub performance_frame: u64,
    pub content_frame: u64,
    pub loop_pass: u64,
    pub value: AutomationValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftClock {
    pub performance_frame: u64,
    pub content_frame: u64,
    pub loop_pass: u64,
}

/// Configured project-rate capture law, retained independently of saved loop settings.
/// `None` is explicitly linear; absence of this descriptor in version 1 is unknown.
/// The caller must obtain it from the matching playback owner and fence source/transport
/// changes. Storing these facts does not establish that an event was actually delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureClock {
    pub sample_rate: u32,
    pub loop_region: Option<hex_project::LoopRegion>,
}

/// Audit/fencing provenance only. These scalars never authorize adoption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftProvenance {
    pub sample_rate: u32,
    pub output_identity: u64,
    pub project_generation: u64,
    pub editor_revision: u64,
    pub audio_revision: u64,
    pub transport_epoch: u64,
    pub gesture_serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftAbortReason {
    Cancelled,
    SourceChanged,
    TargetUnavailable,
    TransportChanged,
    OutputFailed,
    UnsupportedOutput,
    ClockExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftTerminal {
    Finished(DraftClock),
    Aborted(DraftAbortReason),
    /// Explicit quiescence without a confirmed native terminal or end clock.
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftDamage {
    TruncatedRecord,
    Integrity,
    InvalidRecord,
    TrailingData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftOutcome {
    Interrupted,
    Finished(DraftClock),
    Aborted(DraftAbortReason),
    Damaged { reason: DraftDamage },
}

/// Accepted means validated for writing; durable means sync acknowledged.
/// On recovery both counts describe the validated prefix visible on disk, not
/// proof that the previous process observed a sync acknowledgement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DraftProgress {
    pub accepted_events: u64,
    pub durable_events: u64,
    pub durable_terminal: Option<DraftTerminal>,
}

/// Integrity identity of a writer's sync-acknowledged event prefix, including its header.
/// This detects accidental replacement or damage; it is not an authentication mechanism.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DraftPrefixIdentity {
    events: u64,
    chain: [u8; 32],
}
impl DraftPrefixIdentity {
    /// Number of sync-acknowledged events bound by this identity.
    pub fn events(self) -> u64 {
        self.events
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DraftReadLimits {
    /// Checked against the framed length before source allocation or decoding.
    pub max_source_bytes: u64,
}

#[derive(Debug)]
pub struct DraftError {
    pub path: PathBuf,
    pub progress: DraftProgress,
    /// True only after create-new publication has exposed the destination.
    pub published: bool,
    pub source: Box<StorageError>,
}
impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "automation draft at {}: {} ({} durable events)",
            crate::text::verbatim(self.path.display()),
            self.source,
            self.progress.durable_events
        )
    }
}
impl std::error::Error for DraftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Immutable identity of the exact fully validated completed container. The
/// terminal chain covers the original header and every preceding record. This
/// detects changed content; it is not a signature or native publication lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AutomationContentIdentity {
    version: u32,
    file_bytes: u64,
    terminal_chain: [u8; 32],
}
impl AutomationContentIdentity {
    pub fn version(self) -> u32 {
        self.version
    }
    pub fn file_bytes(self) -> u64 {
        self.file_bytes
    }
    pub fn terminal_chain(self) -> [u8; 32] {
        self.terminal_chain
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    target_kind: u8,
    owner: u64,
    parameter: u32,
    provenance: DraftProvenance,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockMetadata {
    sample_rate: u32,
    loop_region: LoopMetadata,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LoopMetadata {
    Linear {},
    Region { start: u64, end: u64 },
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockedMetadata {
    metadata: Metadata,
    capture_clock: ClockMetadata,
}

impl From<CaptureClock> for ClockMetadata {
    fn from(clock: CaptureClock) -> Self {
        Self {
            sample_rate: clock.sample_rate,
            loop_region: match clock.loop_region {
                Some(region) => LoopMetadata::Region {
                    start: region.start(),
                    end: region.end(),
                },
                None => LoopMetadata::Linear {},
            },
        }
    }
}
impl TryFrom<ClockMetadata> for CaptureClock {
    type Error = StorageError;

    fn try_from(clock: ClockMetadata) -> Result<Self, Self::Error> {
        Ok(Self {
            sample_rate: clock.sample_rate,
            loop_region: match clock.loop_region {
                LoopMetadata::Linear {} => None,
                LoopMetadata::Region { start, end } => Some(
                    hex_project::LoopRegion::new(start, end, true)
                        .map_err(|_| StorageError::Invalid("invalid automation capture loop"))?,
                ),
            },
        })
    }
}

#[cfg(test)]
mod tests;
