//! Readiness extent slices, protection roles, stamps, refusals, and render holds.
use crate::{StreamPageExtent, StreamResourceExtent};
use hex_engine::StreamResourceKey;

pub(super) const PROTECTION_ROLES: usize = 3;
pub(super) const RENDER_HOLDS: usize = 2;

#[derive(Clone, Copy)]
pub(super) enum ExtentSlice<'a> {
    Audio(&'a [StreamPageExtent]),
    Resources(&'a [StreamResourceExtent]),
}

impl ExtentSlice<'_> {
    pub(super) fn len(self) -> usize {
        match self {
            Self::Audio(s) => s.len(),
            Self::Resources(s) => s.len(),
        }
    }

    pub(super) fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub(super) fn get(self, index: usize) -> Option<StreamResourceExtent> {
        match self {
            Self::Audio(s) => s.get(index).copied().map(Into::into),
            Self::Resources(s) => s.get(index).copied(),
        }
    }

    pub(super) fn iter(self) -> impl Iterator<Item = StreamResourceExtent> {
        (0..self.len()).filter_map(move |index| self.get(index))
    }
}

pub(super) fn extent_eq(actual: &[StreamResourceExtent], expected: ExtentSlice<'_>) -> bool {
    actual.iter().copied().eq(expected.iter())
}

/// Count distinct active sources in a strictly sorted extent slice without allocation.
pub(super) fn distinct_source_count(extents: &[StreamResourceExtent]) -> usize {
    let mut count = 0_usize;
    let mut prev: Option<StreamResourceKey> = None;
    for extent in extents {
        if prev != Some(extent.source) {
            prev = Some(extent.source);
            count += 1;
        }
    }
    count
}

pub(super) fn slices_fit_pool<const N: usize>(
    slices: [ExtentSlice<'_>; N],
    capacity: usize,
) -> bool {
    // Counting duplicates gives a cheap upper bound. Only tight pools
    // need the exact merge of sorted role and in-flight render windows.
    if slices
        .iter()
        .try_fold(capacity, |left, s| left.checked_sub(s.len()))
        .is_some()
    {
        return true;
    }
    let mut cursors = [0usize; N];
    let mut count = 0usize;
    while let Some(key) = slices
        .iter()
        .zip(cursors)
        .filter_map(|(slice, cursor)| slice.get(cursor))
        .map(|extent| (extent.source, extent.page_index))
        .min()
    {
        count += 1;
        if count > capacity {
            return false;
        }
        for (slice, cursor) in slices.iter().zip(&mut cursors) {
            while slice
                .get(*cursor)
                .is_some_and(|extent| (extent.source, extent.page_index) == key)
            {
                *cursor += 1;
            }
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectionRole {
    Active,
    Candidate,
    Transition,
}

impl ProtectionRole {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Active => 0,
            Self::Candidate => 1,
            Self::Transition => 2,
        }
    }

    pub(super) fn mask(self) -> u8 {
        1 << self.index()
    }

    pub(super) fn pending_mask(self) -> u8 {
        1 << (self.index() + 4)
    }
}

/// Nonowning identity for page-intent correlation. Neither variant grants graph,
/// endpoint or source custody. Ordinary publication numbers are scoped by the
/// actual device Root epoch in ReadinessStamp; zero is invalid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessArtifact {
    Constructor(hex_engine::AudioCandidateIdentity),
    Ordinary { publication: u64 },
}

impl From<hex_engine::AudioCandidateIdentity> for ReadinessArtifact {
    fn from(identity: hex_engine::AudioCandidateIdentity) -> Self {
        Self::Constructor(identity)
    }
}

impl ReadinessArtifact {
    pub(super) fn valid(self) -> bool {
        !matches!(self, Self::Ordinary { publication: 0 })
    }
}

/// Correlation fields only. Native authorization additionally borrows the actual
/// musical owner, covering Root/domain and exact engine-generated extents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadinessStamp {
    pub request_epoch: u64,
    pub artifact: ReadinessArtifact,
    pub project_generation: u64,
    pub editor_revision: u64,
    pub device_epoch: u64,
    pub device_rate: u32,
    pub predecessor: Option<ReadinessArtifact>,
    pub admitted_command_prefix: u64,
    pub window: hex_engine::StreamChunkWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessRefusal {
    WrongPair,
    InvalidExtents,
    Capacity,
    StaleEpoch,
    IntentPending,
    ReceiptPending,
    StaleWindow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessProgress {
    Pending,
    InstalledProtected,
}

/// Move-only correlation for a render or outgoing fade on one exact loan.
/// It does not own pages; callers must release it before returning the loan.
#[must_use]
pub struct RenderPageReservation {
    pub(super) readiness_id: u64,
    pub(super) epoch: u64,
    pub(super) kind: RenderPageKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderPageRefusal {
    Busy,
    InvalidExtents,
    NotResident,
    Capacity,
    EpochExhausted,
}

#[derive(Clone, Copy)]
pub(super) enum RenderPageKind {
    Current,
    OutgoingFade,
}

impl RenderPageKind {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Current => 0,
            Self::OutgoingFade => 1,
        }
    }
}

/// Finite caller reservation, bounded further by the actual endpoint cache.
#[derive(Clone, Copy, Debug)]
pub struct StreamReadinessReservation {
    pub extents_per_role: usize,
}

#[derive(Default)]
pub(super) struct Role {
    pub(super) wanted: Vec<StreamResourceExtent>,
    pub(super) protected: Vec<StreamResourceExtent>,
    pub(super) pending: Option<ReadinessStamp>,
    pub(super) pending_protected: bool,
    pub(super) installed: Option<ReadinessStamp>,
    pub(super) unread: bool,
}

impl Role {
    pub(super) fn same_pages_as_installed(&self) -> bool {
        self.same_pages_as(self)
    }

    pub(super) fn same_pages_as(&self, other: &Self) -> bool {
        other.installed.is_some()
            && other.protected.len() == self.wanted.len()
            && other
                .protected
                .iter()
                .zip(&self.wanted)
                .all(|(old, new)| old.source == new.source && old.page_index == new.page_index)
    }
}

#[derive(Default)]
pub(super) struct RenderHold {
    pub(super) extents: Vec<StreamResourceExtent>,
    pub(super) epoch: Option<u64>,
    pub(super) complete: bool,
}
