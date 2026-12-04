//! Exact-pair installed/protected extents, separate from engine demand or publication.
//!
//! A readiness receipt covers the actual endpoint/catalog incarnation and exact engine-generated
//! chunk extents, including short final pages. Decoded or queued PCM alone is not readiness.
//! Active, Candidate and Transition roles retain preallocated wanted/protected buffers; promotion
//! prevalidates every affected role before the nonfallible commit. Stale epochs/windows and
//! capacity refusal leave active protection intact. Native callers buffer only the uncommitted
//! remainder on missing readiness; already committed chunks and their clocks remain authoritative.
//! Complete pages for a pending intent are held separately from installed-role protection until
//! its atomic receipt or cancellation; a partially arrived set is never exposed as ready.
use super::*;
use crate::{StreamPageExtent, StreamResourceExtent};
use hex_engine::StreamResourceKey;
use std::sync::atomic::{AtomicU64, Ordering};

// Issued on control and never reused within this process, including after
// domain destruction. Exhaustion fails closed rather than recycling identity.
static NEXT_READINESS_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
enum ExtentSlice<'a> {
    Audio(&'a [StreamPageExtent]),
    Resources(&'a [StreamResourceExtent]),
}
impl ExtentSlice<'_> {
    fn len(self) -> usize {
        match self {
            Self::Audio(s) => s.len(),
            Self::Resources(s) => s.len(),
        }
    }
    fn is_empty(self) -> bool {
        self.len() == 0
    }
    fn get(self, index: usize) -> Option<StreamResourceExtent> {
        match self {
            Self::Audio(s) => s.get(index).copied().map(Into::into),
            Self::Resources(s) => s.get(index).copied(),
        }
    }
    fn iter(self) -> impl Iterator<Item = StreamResourceExtent> {
        (0..self.len()).filter_map(move |index| self.get(index))
    }
}
fn extent_eq(actual: &[StreamResourceExtent], expected: ExtentSlice<'_>) -> bool {
    actual.iter().copied().eq(expected.iter())
}

fn slices_fit_pool<const N: usize>(slices: [ExtentSlice<'_>; N], capacity: usize) -> bool {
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
    fn index(self) -> usize {
        match self {
            Self::Active => 0,
            Self::Candidate => 1,
            Self::Transition => 2,
        }
    }
    fn mask(self) -> u8 {
        1 << self.index()
    }
    fn pending_mask(self) -> u8 {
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
    fn valid(self) -> bool {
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
    readiness_id: u64,
    epoch: u64,
    kind: RenderPageKind,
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
enum RenderPageKind {
    Current,
    OutgoingFade,
}

impl RenderPageKind {
    fn index(self) -> usize {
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
struct Role {
    wanted: Vec<StreamResourceExtent>,
    protected: Vec<StreamResourceExtent>,
    pending: Option<ReadinessStamp>,
    pending_protected: bool,
    installed: Option<ReadinessStamp>,
    unread: bool,
}

impl Role {
    fn same_pages_as_installed(&self) -> bool {
        self.same_pages_as(self)
    }

    fn same_pages_as(&self, other: &Self) -> bool {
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
struct RenderHold {
    extents: Vec<StreamResourceExtent>,
    epoch: Option<u64>,
    complete: bool,
}
const PROTECTION_ROLES: usize = 3;
const RENDER_HOLDS: usize = 2;

pub(super) struct PreparedReadiness {
    catalog: CatalogLease,
    roles: [Role; PROTECTION_ROLES],
    render_holds: [RenderHold; RENDER_HOLDS],
    readiness_id: u64,
    render_epoch: u64,
    limit: usize,
    epoch: u64,
}
impl PreparedReadiness {
    /// Requested extent backing for wanted/protected vectors in each role and
    /// one vector in each independent render hold. Seal still checks capacity.
    pub(super) fn requested_backing_bytes(
        reservation: StreamReadinessReservation,
    ) -> Option<usize> {
        reservation
            .extents_per_role
            .checked_mul(2 * PROTECTION_ROLES + RENDER_HOLDS)?
            .checked_mul(std::mem::size_of::<StreamResourceExtent>())
    }

    pub(super) fn try_new(
        catalog: &CatalogLease,
        pages: &StreamCallbackPages,
        reservation: StreamReadinessReservation,
    ) -> Result<Self, AudioStreamStorageError> {
        if !pages.matches_catalog(catalog) {
            return Err(AudioStreamStorageError::PairMismatch);
        }
        if reservation.extents_per_role == 0
            || reservation.extents_per_role > pages.endpoint.cache_capacity()
        {
            return Err(AudioStreamStorageError::ReservationExceeded);
        }
        let mut roles: [Role; PROTECTION_ROLES] = std::array::from_fn(|_| Role::default());
        for role in &mut roles {
            role.wanted
                .try_reserve_exact(reservation.extents_per_role)
                .map_err(|_| AudioStreamStorageError::Capacity)?;
            role.protected
                .try_reserve_exact(reservation.extents_per_role)
                .map_err(|_| AudioStreamStorageError::Capacity)?;
        }
        let mut render_holds: [RenderHold; RENDER_HOLDS] =
            std::array::from_fn(|_| RenderHold::default());
        for hold in &mut render_holds {
            hold.extents
                .try_reserve_exact(reservation.extents_per_role)
                .map_err(|_| AudioStreamStorageError::Capacity)?;
        }
        let readiness_id = NEXT_READINESS_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| AudioStreamStorageError::Overflow)?;
        Ok(Self {
            catalog: catalog.clone(),
            roles,
            render_holds,
            readiness_id,
            render_epoch: 0,
            limit: reservation.extents_per_role,
            epoch: 0,
        })
    }
    pub(super) fn backing_bytes(&self) -> Option<usize> {
        let bytes = self.render_holds.iter().try_fold(0_usize, |bytes, hold| {
            hold.extents
                .capacity()
                .checked_mul(std::mem::size_of::<StreamResourceExtent>())?
                .checked_add(bytes)
        })?;
        self.roles.iter().try_fold(bytes, |bytes, role| {
            role.wanted
                .capacity()
                .checked_add(role.protected.capacity())?
                .checked_mul(std::mem::size_of::<StreamResourceExtent>())?
                .checked_add(bytes)
        })
    }
    pub(super) fn has_render_page_holds(&self) -> bool {
        self.render_holds.iter().any(|hold| hold.epoch.is_some())
    }
    fn valid(&self, stamp: ReadinessStamp, extents: ExtentSlice<'_>) -> bool {
        if !stamp.artifact.valid()
            || stamp.predecessor.is_some_and(|identity| !identity.valid())
            || stamp.request_epoch == 0
            || stamp.device_epoch == 0
            || stamp.device_rate == 0
            || stamp
                .window
                .performance_frame
                .checked_add(stamp.window.frames as u64)
                .is_none()
            || stamp
                .window
                .arrangement_frame
                .checked_add(stamp.window.frames as u64)
                .is_none()
            || (stamp.window.frames == 0 && !extents.is_empty())
            || extents.len() > self.limit
            || extents
                .iter()
                .zip(extents.iter().skip(1))
                .any(|(a, b)| (a.source, a.page_index) >= (b.source, b.page_index))
        {
            return false;
        }
        let sources = &self.catalog.catalog.sources;
        let scalar_sources = &self.catalog.catalog.scalar_sources;
        let mut audio_cursor = 0usize;
        let mut scalar_cursor = 0usize;
        let rate = stamp.device_rate;
        extents.iter().all(|extent| {
            if extent.start >= extent.end || extent.end > hex_engine::STREAM_PAGE_FRAMES {
                return false;
            }
            let Some(page_start) = extent
                .page_index
                .checked_mul(hex_engine::STREAM_PAGE_FRAMES as u64)
            else {
                return false;
            };
            let (Some(frame_start), Some(frame_end)) = (
                page_start.checked_add(extent.start as u64),
                page_start.checked_add(extent.end as u64),
            ) else {
                return false;
            };
            let metadata = match extent.source {
                StreamResourceKey::Audio(key) => {
                    let index = if sources.get(audio_cursor).is_some_and(|s| s.key() == key) {
                        Some(audio_cursor)
                    } else if sources
                        .get(audio_cursor.saturating_add(1))
                        .is_some_and(|s| s.key() == key)
                    {
                        audio_cursor += 1;
                        Some(audio_cursor)
                    } else {
                        sources[audio_cursor..]
                            .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
                            .ok()
                            .map(|offset| {
                                audio_cursor += offset;
                                audio_cursor
                            })
                    };
                    index.map(|i| {
                        let source = &sources[i];
                        (source.project_rate(), 0, source.playback_frames())
                    })
                }
                StreamResourceKey::Scalar(key) => {
                    let index = if scalar_sources
                        .get(scalar_cursor)
                        .is_some_and(|s| s.key() == key)
                    {
                        Some(scalar_cursor)
                    } else if scalar_sources
                        .get(scalar_cursor.saturating_add(1))
                        .is_some_and(|s| s.key() == key)
                    {
                        scalar_cursor += 1;
                        Some(scalar_cursor)
                    } else {
                        scalar_sources[scalar_cursor..]
                            .binary_search_by_key(&key, hex_engine::ScalarSourceMetadata::key)
                            .ok()
                            .map(|offset| {
                                scalar_cursor += offset;
                                scalar_cursor
                            })
                    };
                    index.map(|i| {
                        let source = &scalar_sources[i];
                        (
                            source.project_rate(),
                            source.start_frame(),
                            source.end_frame(),
                        )
                    })
                }
            };
            metadata.is_some_and(|(source_rate, start, end)| {
                source_rate == rate && frame_start >= start && frame_end <= end
            })
        })
    }

    fn catalog_covers_extent(&self, extent: StreamResourceExtent, rate: Option<u32>) -> bool {
        let frame_end = extent
            .page_index
            .checked_mul(hex_engine::STREAM_PAGE_FRAMES as u64)
            .and_then(|start| start.checked_add(extent.end as u64));
        let frame_start = extent
            .page_index
            .checked_mul(hex_engine::STREAM_PAGE_FRAMES as u64)
            .and_then(|start| start.checked_add(extent.start as u64));
        let metadata = match extent.source {
            StreamResourceKey::Audio(key) => self
                .catalog
                .catalog
                .sources
                .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
                .ok()
                .and_then(|index| self.catalog.catalog.sources.get(index))
                .map(|source| (source.project_rate(), 0, source.playback_frames())),
            StreamResourceKey::Scalar(key) => self
                .catalog
                .catalog
                .scalar_sources
                .binary_search_by_key(&key, hex_engine::ScalarSourceMetadata::key)
                .ok()
                .and_then(|index| self.catalog.catalog.scalar_sources.get(index))
                .map(|source| {
                    (
                        source.project_rate(),
                        source.start_frame(),
                        source.end_frame(),
                    )
                }),
        };
        metadata.is_some_and(|(source_rate, start, end)| {
            extent.start < extent.end
                && extent.end <= hex_engine::STREAM_PAGE_FRAMES
                && rate.is_none_or(|rate| source_rate == rate)
                && frame_start.is_some_and(|value| value >= start)
                && frame_end.is_some_and(|value| value <= end)
        })
    }
    /// Count distinct pages among retained protections and outstanding intents,
    /// including the new request. No allocation or synthetic pool enlargement.
    fn fits_pool(
        &self,
        replacement: Option<ProtectionRole>,
        extents: ExtentSlice<'_>,
        capacity: usize,
    ) -> bool {
        let wanted = |role: ProtectionRole| {
            ExtentSlice::Resources(if replacement == Some(role) {
                &[]
            } else {
                &self.roles[role.index()].wanted
            })
        };
        slices_fit_pool(
            [
                ExtentSlice::Resources(self.roles[0].protected.as_slice()),
                ExtentSlice::Resources(self.roles[1].protected.as_slice()),
                ExtentSlice::Resources(self.roles[2].protected.as_slice()),
                wanted(ProtectionRole::Active),
                wanted(ProtectionRole::Candidate),
                wanted(ProtectionRole::Transition),
                ExtentSlice::Resources(&self.render_holds[0].extents),
                ExtentSlice::Resources(&self.render_holds[1].extents),
                extents,
            ],
            capacity,
        )
    }
    fn submit(
        &mut self,
        pages: &StreamCallbackPages,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> Result<(), ReadinessRefusal> {
        if !pages.matches_catalog(&self.catalog) {
            return Err(ReadinessRefusal::WrongPair);
        }
        if !self.valid(stamp, extents) {
            return Err(ReadinessRefusal::InvalidExtents);
        }
        let index = role.index();
        let slot = &self.roles[index];
        if slot.unread {
            return Err(ReadinessRefusal::ReceiptPending);
        }
        if let Some(old) = slot.pending {
            return if old == stamp && extent_eq(&slot.wanted, extents) {
                Ok(())
            } else {
                Err(ReadinessRefusal::IntentPending)
            };
        }
        if stamp.request_epoch <= self.epoch {
            return Err(ReadinessRefusal::StaleEpoch);
        }
        if !self.fits_pool(Some(role), extents, pages.endpoint.cache_capacity()) {
            return Err(ReadinessRefusal::Capacity);
        }
        let slot = &mut self.roles[index];
        slot.wanted.clear();
        slot.wanted.extend(extents.iter());
        slot.pending = Some(stamp);
        self.epoch = stamp.request_epoch;
        Ok(())
    }
    pub(super) fn service(
        &mut self,
        pages: &mut StreamCallbackPages,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        pump_limit: usize,
        request_limit: usize,
    ) -> Result<ReadinessProgress, ReadinessRefusal> {
        if !pages.matches_catalog(&self.catalog) {
            return Err(ReadinessRefusal::WrongPair);
        }
        if self.roles[role.index()].pending != Some(stamp) {
            return Err(ReadinessRefusal::StaleWindow);
        }
        // Pending pins protect only complete extents already present. They do
        // not publish a receipt or replace any installed role. Mark new pages
        // during the same bounded pump, before a later insertion can evict them.
        // When a pending role covers the exact same page keys already pinned by
        // its own installed mask, those pages already carry INSTALLED_PINS and
        // need neither pending-pin marking nor subsequent pending-pin clearing.
        let roles = [
            ProtectionRole::Active,
            ProtectionRole::Candidate,
            ProtectionRole::Transition,
        ];
        let transition_covered_by_active = self.roles[ProtectionRole::Transition.index()]
            .pending
            .is_some()
            && self.roles[ProtectionRole::Transition.index()]
                .same_pages_as(&self.roles[ProtectionRole::Active.index()]);
        for current in roles {
            let slot = &mut self.roles[current.index()];
            let already_pinned = slot.same_pages_as_installed()
                || (current == ProtectionRole::Transition && transition_covered_by_active);
            if slot.pending.is_some() && (slot.pending_protected || !already_pinned) {
                pages
                    .endpoint
                    .protect_present(current.pending_mask(), &slot.wanted);
                slot.pending_protected = true;
            }
        }
        let pending = roles.map(|current| {
            let slot = &self.roles[current.index()];
            (
                current.pending_mask(),
                if slot.pending.is_some() {
                    slot.wanted.as_slice()
                } else {
                    &[]
                },
            )
        });
        pages
            .endpoint
            .pump_ready_for_pending(pump_limit.min(pages.max_ready_pages_per_pump), &pending);
        let slot = &mut self.roles[role.index()];
        let missing = slot
            .wanted
            .iter()
            .filter(|extent| !pages.endpoint.has_extent(**extent))
            .count();
        if missing > 0 {
            if !slot.pending_protected {
                pages
                    .endpoint
                    .protect_present(role.pending_mask(), &slot.wanted);
                slot.pending_protected = true;
            }
            // A full cache otherwise feeds the worker one returned page per pump.
            // Release only stale, unprotected victims before submitting demand.
            pages.endpoint.reclaim_for_missing(missing, request_limit);
            let mut requests = 0;
            for extent in &slot.wanted {
                if !pages.endpoint.has_extent(*extent) {
                    if requests < request_limit {
                        pages.endpoint.queue_readiness_demand(
                            crate::ResourcePageKey {
                                source: extent.source,
                                page_index: extent.page_index,
                            },
                            role.pending_mask(),
                        );
                        requests += 1;
                    } else {
                        break;
                    }
                }
            }
            return Ok(ReadinessProgress::Pending);
        }
        // All validation precedes the role mask/backing/stamp commit. Other role
        // protections survive this replacement, including overlapping pages.
        // Protection is page-granular. After validating the new sample
        // extents above, keep the installed pins for in-page advancement.
        if !slot.same_pages_as_installed() {
            pages
                .endpoint
                .replace_protection_sorted(role.mask(), &slot.protected, &slot.wanted);
        }
        if slot.pending_protected {
            pages
                .endpoint
                .clear_protection_for(role.pending_mask(), &slot.wanted);
            slot.pending_protected = false;
        }
        slot.protected.clear();
        slot.protected.extend_from_slice(&slot.wanted);
        slot.installed = Some(stamp);
        slot.pending = None;
        slot.unread = true;
        Ok(ReadinessProgress::InstalledProtected)
    }
    fn acknowledge(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        let slot = &mut self.roles[role.index()];
        if !slot.unread || slot.installed != Some(stamp) || !extent_eq(&slot.protected, extents) {
            return false;
        }
        slot.unread = false;
        true
    }
    fn installed(
        &self,
        pages: &StreamCallbackPages,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        let slot = &self.roles[role.index()];
        pages.matches_catalog(&self.catalog)
            && !slot.unread
            && slot.installed == Some(stamp)
            && extent_eq(&slot.protected, extents)
            && extents
                .iter()
                .all(|extent| pages.endpoint.has_extent(extent))
    }
    pub(super) fn cancel(
        &mut self,
        pages: &mut StreamCallbackPages,
        role: ProtectionRole,
        epoch: u64,
    ) -> bool {
        let slot = &mut self.roles[role.index()];
        if slot
            .pending
            .or(slot.installed)
            .is_none_or(|stamp| stamp.request_epoch != epoch)
        {
            return false;
        }
        pages
            .endpoint
            .clear_protection_for(role.mask(), &slot.protected);
        if slot.pending_protected {
            pages
                .endpoint
                .clear_protection_for(role.pending_mask(), &slot.wanted);
            slot.pending_protected = false;
        }
        slot.pending = None;
        slot.installed = None;
        slot.unread = false;
        slot.wanted.clear();
        slot.protected.clear();
        pages.endpoint.cancel_readiness_demand(role.pending_mask());
        true
    }
}

/// One actual factory endpoint, moved once into the participating callback's
/// domain slot. Generations borrow it; none receive another request producer.
/// Return it to its constructor domain before normal joining disposal. Dropping
/// this owning capsule is control-only, like StreamCallbackPages itself.
pub struct ConstructorPageLoan {
    pub(super) pages: StreamCallbackPages,
    pub(super) readiness: PreparedReadiness,
}
/// Exact protected borrowed samples. No endpoint ownership, pin mutation,
/// scheduling, catalog clone or disposal operation is exposed.
pub struct ProtectedStreamPages<'a> {
    sources: &'a [hex_engine::StreamedSourceMetadata],
    pages: &'a mut StreamCallbackPages,
    extents: &'a [StreamResourceExtent],
}
impl ProtectedStreamPages<'_> {
    // Readiness admits only strictly sorted, unique source/page pairs.
    fn contains(&self, source: StreamResourceKey, index: u64) -> bool {
        self.extents
            .binary_search_by_key(&(source, index), |e| (e.source, e.page_index))
            .is_ok()
    }
}

/// Maximum adaptive speculative lookahead window per active source when cache
/// headroom permits (~743 ms at 44.1 kHz, absorbing 200+ ms USB/disk bursts).
const MAX_LOOKAHEAD_PAGES: usize = 8;

/// On release the consumed page becomes MRU. Reserve room for both the
/// upcoming pages and the equally recent consumed pages, plus the live
/// page. Otherwise distant lookahead can evict its own nearest successor.
fn lookahead_depth(capacity: usize, sources: usize) -> usize {
    (capacity / sources.max(1)).saturating_sub(1) / 2
}

/// Never speculate beyond `MAX_LOOKAHEAD_PAGES`, and never queue a farther
/// page before nearer pages have arrived.
fn next_missing(
    first: u64,
    end: u64,
    depth: usize,
    mut present: impl FnMut(u64) -> bool,
) -> Option<u64> {
    let limit = end.min(first.saturating_add(depth.min(MAX_LOOKAHEAD_PAGES) as u64));
    (first..limit).find(|index| !present(*index))
}

/// Reverse counterpart of [`next_missing`]: walks backward from `first`
/// without underflowing `0` and never queues a farther page before nearer ones.
fn prev_missing(first: u64, depth: usize, mut present: impl FnMut(u64) -> bool) -> Option<u64> {
    let count = depth.min(MAX_LOOKAHEAD_PAGES) as u64;
    (0..count)
        .map_while(|step| first.checked_sub(step))
        .find(|index| !present(*index))
}

impl MediaPages for ProtectedStreamPages<'_> {
    fn page(
        &mut self,
        key: StreamSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        self.contains(StreamResourceKey::Audio(key), index)
            .then_some(())?;
        self.pages.page(key, index)
    }
    fn scalar_page(
        &mut self,
        key: hex_engine::ScalarSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedScalarPage<'_>> {
        self.contains(StreamResourceKey::Scalar(key), index)
            .then_some(())?;
        self.pages.scalar_page(key, index)
    }
    fn request_scalar_page(&mut self, _key: hex_engine::ScalarSourceKey, _index: u64) {}
    fn request_page(&mut self, _key: StreamSourceKey, _index: u64) {
        // This borrow contains already protected pages only. Actual missing
        // demand must return to readiness service, never schedule from render.
    }
    fn prefetch_page(&mut self, key: StreamSourceKey, index: u64) {
        // Bounded speculative lookahead only (`Endpoint::prefetch`): it never
        // pins, never satisfies or changes readiness, and the page it may
        // load stays evictable, so readiness keeps sole custody of demand.
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        let count = self.extents.len();
        let depth = lookahead_depth(self.pages.endpoint.cache_capacity(), count);
        let source = StreamResourceKey::Audio(key);
        if depth >= 2 && index > 0 && self.contains(source, index - 1) {
            let Ok(row) = self
                .sources
                .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
            else {
                return;
            };
            let end = self.sources[row]
                .playback_frames()
                .div_ceil(hex_engine::STREAM_PAGE_FRAMES as u64);
            if let Some(page) = next_missing(index, end, depth, |page_index| {
                self.pages.endpoint.has_extent(StreamResourceExtent {
                    source,
                    page_index,
                    start: 0,
                    end: 1,
                })
            }) && !self
                .pages
                .endpoint
                .is_pending_prefetch(crate::ResourcePageKey {
                    source,
                    page_index: page,
                })
            {
                self.pages.prefetch_page(key, page);
            }
            return;
        }
        if depth >= 2
            && index
                .checked_add(1)
                .is_some_and(|next| self.contains(source, next))
        {
            if let Some(page) = prev_missing(index, depth, |page_index| {
                self.pages.endpoint.has_extent(StreamResourceExtent {
                    source,
                    page_index,
                    start: 0,
                    end: 1,
                })
            }) && !self
                .pages
                .endpoint
                .is_pending_prefetch(crate::ResourcePageKey {
                    source,
                    page_index: page,
                })
            {
                self.pages.prefetch_page(key, page);
            }
            return;
        }
        self.pages.prefetch_page(key, index);
    }
    fn prefetch_lookahead_pages(&self) -> usize {
        if !self.pages.endpoint.can_accept_prefetch() {
            return 0;
        }
        lookahead_depth(self.pages.endpoint.cache_capacity(), self.extents.len())
            .min(MAX_LOOKAHEAD_PAGES)
    }
    fn prefetch_exact_page(&mut self, key: StreamSourceKey, index: u64) {
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        self.pages.prefetch_page(key, index);
    }
    fn prefetch_scalar_page(&mut self, key: hex_engine::ScalarSourceKey, index: u64) {
        if !self.pages.endpoint.can_accept_prefetch() {
            return;
        }
        self.pages.endpoint.prefetch(crate::ResourcePageKey {
            source: key.into(),
            page_index: index,
        });
    }
}
/// Exclusive borrowed promotion prepared against exact held protection. It
/// owns no endpoint and grants no engine/publication authority; dropping it has
/// no effect. The exclusive borrow prevents changes before its fixed commit.
pub struct PreparedRolePromotion<'a> {
    loan: &'a mut ConstructorPageLoan,
    from: ProtectionRole,
}
impl PreparedRolePromotion<'_> {
    pub fn pages(&mut self) -> ProtectedStreamPages<'_> {
        ProtectedStreamPages {
            sources: &self.loan.readiness.catalog.catalog.sources,
            pages: &mut self.loan.pages,
            extents: &self.loan.readiness.roles[self.from.index()].protected,
        }
    }
    pub fn commit(self) {
        self.loan.commit_promotion(self.from);
    }
}
impl ConstructorPageLoan {
    /// Reserve exactly these already-complete resident extents for a current
    /// quantum. Refusal preserves all existing roles and the cache. Admission
    /// counts the distinct union of installed, pending and requested pages.
    /// Report capacity refusal even if some requested extents are absent.
    /// This does not establish readiness or grant page/callback custody.
    pub fn reserve_current_quantum(
        &mut self,
        extents: &[StreamResourceExtent],
    ) -> Result<RenderPageReservation, RenderPageRefusal> {
        self.reserve_render_pages(RenderPageKind::Current, extents, false)
            .map(|(reservation, _)| reservation)
    }

    /// Reserve the already-complete resident subset of an exact current demand.
    /// The boolean reports whether every requested extent was resident; neither
    /// result establishes readiness. A successful empty subset still requires
    /// release or cancellation before returning the loan.
    pub fn reserve_resident_current_quantum(
        &mut self,
        extents: &[StreamResourceExtent],
    ) -> Result<(RenderPageReservation, bool), RenderPageRefusal> {
        self.reserve_render_pages(RenderPageKind::Current, extents, true)
    }

    /// Retain the complete already-resident outgoing span through its fade.
    /// Its lifetime is independent of current windows and role promotions.
    pub fn reserve_outgoing_fade(
        &mut self,
        extents: &[StreamResourceExtent],
    ) -> Result<RenderPageReservation, RenderPageRefusal> {
        self.reserve_render_pages(RenderPageKind::OutgoingFade, extents, false)
            .map(|(reservation, _)| reservation)
    }

    /// After all contributing loans have checked the exact span's capacity,
    /// request a missing page. A complete current hold permits one eviction
    /// outside the fade and pending roles. This never grants a fade hold.
    pub fn prewarm_fitting_outgoing_fade(
        &mut self,
        extents: &[StreamResourceExtent],
        revision: u64,
    ) {
        if let Some(&missing) = extents
            .iter()
            .find(|&&extent| !self.pages.endpoint.has_extent(extent))
            && self.readiness.catalog_covers_extent(missing, None)
        {
            let current = &self.readiness.render_holds[RenderPageKind::Current.index()];
            let retained = [
                extents,
                &self.readiness.roles[0].wanted,
                &self.readiness.roles[1].wanted,
                &self.readiness.roles[2].wanted,
            ];
            self.pages.endpoint.prewarm_fade_extent(
                missing,
                (current.epoch.is_some() && current.complete).then_some(&retained),
                revision,
            );
        }
    }

    fn reserve_render_pages(
        &mut self,
        kind: RenderPageKind,
        extents: &[StreamResourceExtent],
        allow_incomplete: bool,
    ) -> Result<(RenderPageReservation, bool), RenderPageRefusal> {
        let index = kind.index();
        let hold = &mut self.readiness.render_holds[index];
        if hold.epoch.is_some() {
            return Err(RenderPageRefusal::Busy);
        }
        if extents.len() > self.readiness.limit {
            return Err(if allow_incomplete {
                RenderPageRefusal::InvalidExtents
            } else {
                RenderPageRefusal::Capacity
            });
        }
        if extents.windows(2).any(|pair| {
            (pair[0].source, pair[0].page_index) >= (pair[1].source, pair[1].page_index)
        }) || extents
            .iter()
            .any(|extent| extent.start >= extent.end || extent.end > hex_engine::STREAM_PAGE_FRAMES)
        {
            return Err(RenderPageRefusal::InvalidExtents);
        }
        hold.extents.clear();
        hold.extents.extend(
            extents
                .iter()
                .copied()
                .filter(|&extent| self.pages.endpoint.has_extent(extent)),
        );
        let complete = hold.extents.len() == extents.len();
        // Both held resident sets already participate in fits_pool. A full
        // fade also charges missing demand before returning NotResident.
        let additional_demand = if allow_incomplete || complete {
            &[]
        } else {
            extents
        };
        let result = if !self.readiness.fits_pool(
            None,
            ExtentSlice::Resources(additional_demand),
            self.pages.endpoint.cache_capacity(),
        ) {
            Err(RenderPageRefusal::Capacity)
        } else if !complete && !allow_incomplete {
            Err(RenderPageRefusal::NotResident)
        } else {
            self.readiness
                .render_epoch
                .checked_add(1)
                .ok_or(RenderPageRefusal::EpochExhausted)
        };
        let hold = &mut self.readiness.render_holds[index];
        let epoch = result.inspect_err(|_| hold.extents.clear())?;
        self.pages
            .endpoint
            .protect_present(crate::endpoint::RENDER_HOLD_PIN, &hold.extents);
        self.readiness.render_epoch = epoch;
        hold.epoch = Some(epoch);
        hold.complete = complete;
        Ok((
            RenderPageReservation {
                readiness_id: self.readiness.readiness_id,
                epoch,
                kind,
            },
            complete,
        ))
    }

    /// Wrong or stale tokens leave both reservations and every role unchanged.
    pub fn release_render_pages(&mut self, reservation: &RenderPageReservation) -> bool {
        if reservation.readiness_id != self.readiness.readiness_id
            || self.readiness.render_holds[reservation.kind.index()].epoch
                != Some(reservation.epoch)
        {
            return false;
        }
        self.clear_render_hold(reservation.kind)
    }

    /// Cancel the current window without disturbing an outgoing fade hold.
    pub fn cancel_current_quantum(&mut self) -> bool {
        self.clear_render_hold(RenderPageKind::Current)
    }

    fn clear_render_hold(&mut self, kind: RenderPageKind) -> bool {
        let holds = &mut self.readiness.render_holds;
        let idx = kind.index();
        let other_idx = 1 - idx;
        if holds[idx].epoch.take().is_none() {
            return false;
        }
        holds[idx].complete = false;
        if holds[other_idx].extents.is_empty() {
            self.pages
                .endpoint
                .clear_protection_for(crate::endpoint::RENDER_HOLD_PIN, &holds[idx].extents);
        } else {
            self.pages.endpoint.clear_protection_excluding_sorted(
                crate::endpoint::RENDER_HOLD_PIN,
                &holds[idx].extents,
                &holds[other_idx].extents,
            );
        }
        holds[idx].extents.clear();
        true
    }

    pub fn submit(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> Result<(), ReadinessRefusal> {
        self.submit_view(role, stamp, ExtentSlice::Audio(extents))
    }
    pub fn submit_resources(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> Result<(), ReadinessRefusal> {
        self.submit_view(role, stamp, ExtentSlice::Resources(extents))
    }
    pub fn acknowledge(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> bool {
        self.acknowledge_view(role, stamp, ExtentSlice::Audio(extents))
    }
    pub fn acknowledge_resources(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> bool {
        self.acknowledge_view(role, stamp, ExtentSlice::Resources(extents))
    }
    pub fn protected_pages(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> Option<ProtectedStreamPages<'_>> {
        self.protected_pages_view(role, stamp, ExtentSlice::Audio(extents))
    }
    pub fn protected_resource_pages(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> Option<ProtectedStreamPages<'_>> {
        self.protected_pages_view(role, stamp, ExtentSlice::Resources(extents))
    }
    pub fn matches_intent(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> bool {
        self.matches_intent_view(role, stamp, ExtentSlice::Audio(extents))
    }
    pub fn matches_resource_intent(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> bool {
        self.matches_intent_view(role, stamp, ExtentSlice::Resources(extents))
    }
    pub fn is_protected(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> bool {
        self.is_protected_view(role, stamp, ExtentSlice::Audio(extents))
    }
    pub fn is_resource_protected(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> bool {
        self.is_protected_view(role, stamp, ExtentSlice::Resources(extents))
    }
    pub fn can_promote(
        &self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> bool {
        self.can_promote_view(from, stamp, ExtentSlice::Audio(extents))
    }
    pub fn can_promote_resources(
        &self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> bool {
        self.can_promote_view(from, stamp, ExtentSlice::Resources(extents))
    }
    pub fn prepare_promotion(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> Option<PreparedRolePromotion<'_>> {
        self.prepare_promotion_view(from, stamp, ExtentSlice::Audio(extents))
    }
    pub fn prepare_resource_promotion(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> Option<PreparedRolePromotion<'_>> {
        self.prepare_promotion_view(from, stamp, ExtentSlice::Resources(extents))
    }
    pub fn promote_to_active(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamPageExtent],
    ) -> bool {
        self.promote_to_active_view(from, stamp, ExtentSlice::Audio(extents))
    }
    pub fn promote_resources_to_active(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: &[StreamResourceExtent],
    ) -> bool {
        self.promote_to_active_view(from, stamp, ExtentSlice::Resources(extents))
    }

    fn submit_view(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> Result<(), ReadinessRefusal> {
        self.readiness.submit(&self.pages, role, stamp, extents)
    }
    pub fn service(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        pump_limit: usize,
        request_limit: usize,
    ) -> Result<ReadinessProgress, ReadinessRefusal> {
        self.readiness
            .service(&mut self.pages, role, stamp, pump_limit, request_limit)
    }
    /// Observe a resident extent without granting protection.
    pub fn has_resource_extent(&self, extent: StreamResourceExtent) -> bool {
        self.pages.endpoint.has_extent(extent)
    }

    /// Test-only observation that a role has no pending or installed custody.
    #[cfg(feature = "test-support")]
    pub fn test_role_is_idle(&self, role: ProtectionRole) -> bool {
        let slot = &self.readiness.roles[role.index()];
        slot.pending.is_none()
            && slot.installed.is_none()
            && !slot.unread
            && slot.wanted.is_empty()
            && slot.protected.is_empty()
    }
    /// Test-only observation of a speculative request coalesced with readiness.
    #[cfg(feature = "test-support")]
    pub fn test_coalesced_prefetch(&self, key: crate::ResourcePageKey) -> bool {
        self.pages.endpoint.test_coalesced_prefetch(key)
    }
    /// Test-only observation of the next worker-ready page; it grants no custody.
    #[cfg(feature = "test-support")]
    pub fn test_ready_page(&self, key: crate::ResourcePageKey) -> bool {
        self.pages.endpoint.test_ready_page(key)
    }
    /// Test-only observation of the next worker failure, without consuming it.
    #[cfg(feature = "test-support")]
    pub fn test_next_failure(&self) -> Option<crate::StreamFailure> {
        self.pages.endpoint.test_next_failure()
    }

    /// Test fixture only: ask the real worker to read a page without pumping.
    #[cfg(feature = "test-support")]
    pub fn test_request_audio_page(&mut self, key: StreamSourceKey, index: u64) {
        self.pages.request_page(key, index);
    }

    /// Test fixture only: queue the normal speculative path without pumping.
    #[cfg(feature = "test-support")]
    pub fn test_prefetch_audio_page(&mut self, key: StreamSourceKey, index: u64) {
        self.pages.prefetch_page(key, index);
    }
    fn acknowledge_view(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        self.readiness.acknowledge(role, stamp, extents)
    }
    fn protected_pages_view(
        &mut self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> Option<ProtectedStreamPages<'_>> {
        self.readiness
            .installed(&self.pages, role, stamp, extents)
            .then_some(())?;
        Some(ProtectedStreamPages {
            sources: &self.readiness.catalog.catalog.sources,
            pages: &mut self.pages,
            extents: &self.readiness.roles[role.index()].protected,
        })
    }
    /// Pure exact intent observation; neither a receipt nor engine demand proof.
    fn matches_intent_view(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        let slot = &self.readiness.roles[role.index()];
        (slot.pending == Some(stamp) && extent_eq(&slot.wanted, extents))
            || (slot.installed == Some(stamp) && extent_eq(&slot.protected, extents))
    }
    fn is_protected_view(
        &self,
        role: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        self.readiness.installed(&self.pages, role, stamp, extents)
    }
    /// After the host's actual musical commit, move an already acknowledged
    /// held role to Active without allocating, cloning or scheduling. A host
    /// with multiple domains prevalidates every can_promote before any commit.
    fn can_promote_view(
        &self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        from != ProtectionRole::Active
            && self.is_protected_view(from, stamp, extents)
            && self.readiness.roles[ProtectionRole::Active.index()]
                .pending
                .is_none()
            && !self.readiness.roles[ProtectionRole::Active.index()].unread
    }
    fn prepare_promotion_view(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> Option<PreparedRolePromotion<'_>> {
        self.can_promote_view(from, stamp, extents).then_some(())?;
        Some(PreparedRolePromotion { loan: self, from })
    }
    fn promote_to_active_view(
        &mut self,
        from: ProtectionRole,
        stamp: ReadinessStamp,
        extents: ExtentSlice<'_>,
    ) -> bool {
        let Some(prepared) = self.prepare_promotion_view(from, stamp, extents) else {
            return false;
        };
        prepared.commit();
        true
    }
    fn commit_promotion(&mut self, from: ProtectionRole) {
        let from_idx = from.index();
        let active_idx = ProtectionRole::Active.index();
        if self.readiness.roles[from_idx].pending_protected {
            self.pages
                .endpoint
                .clear_protection_for(from.pending_mask(), &self.readiness.roles[from_idx].wanted);
            self.readiness.roles[from_idx].pending_protected = false;
        }
        self.pages.endpoint.replace_protection_sorted(
            ProtectionRole::Active.mask(),
            &self.readiness.roles[active_idx].protected,
            &self.readiness.roles[from_idx].protected,
        );
        self.pages
            .endpoint
            .clear_protection_for(from.mask(), &self.readiness.roles[from_idx].protected);
        self.readiness.roles.swap(from_idx, active_idx);
        let old = &mut self.readiness.roles[from_idx];
        old.wanted.clear();
        old.protected.clear();
        old.pending = None;
        old.pending_protected = false;
        old.installed = None;
        old.unread = false;
    }
    /// Catalog membership only. The native host separately validates exact
    /// metadata through the actual retained constructor domain before splitting.
    pub fn covers_resource_key(&self, key: StreamResourceKey) -> bool {
        match key {
            StreamResourceKey::Audio(key) => self.covers_key(key),
            StreamResourceKey::Scalar(key) => self
                .readiness
                .catalog
                .catalog
                .scalar_sources
                .binary_search_by_key(&key, hex_engine::ScalarSourceMetadata::key)
                .is_ok(),
        }
    }
    pub fn covers_key(&self, key: StreamSourceKey) -> bool {
        self.readiness
            .catalog
            .catalog
            .sources
            .binary_search_by_key(&key, hex_engine::StreamedSourceMetadata::key)
            .is_ok()
    }
    pub fn covers_scalar_source(&self, source: &hex_engine::ScalarSourceMetadata) -> bool {
        self.readiness.catalog.covers_scalar_source(source)
    }
    pub fn cancel(&mut self, role: ProtectionRole, epoch: u64) -> bool {
        self.readiness.cancel(&mut self.pages, role, epoch)
    }
    pub fn covers_source(&self, source: &hex_engine::StreamedSourceMetadata) -> bool {
        self.readiness.catalog.covers_source(source)
    }
    /// Consume one actual worker failure and release only its pending request
    /// key. The caller retains/reports the bounded diagnostic; no page or role
    /// protection is dropped or certified by this observation.
    pub fn take_failure(&mut self) -> Option<StreamFailure> {
        self.pages.endpoint.take_failure()
    }
    /// Observe the correlation supplied when an outgoing lookahead queued this
    /// read. The correlation expires with the speculative request itself.
    pub fn take_failure_with_outgoing_revision(&mut self) -> Option<(StreamFailure, Option<u64>)> {
        self.pages.endpoint.take_failure_with_outgoing_revision()
    }
    pub fn take_failures(&mut self, output: &mut [StreamFailure]) -> usize {
        self.pages.take_failures(output)
    }
    pub fn same_catalog(&self, other: &Self) -> bool {
        self.readiness
            .catalog
            .same_catalog(&other.readiness.catalog)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod lookahead_tests {
    use super::{MAX_LOOKAHEAD_PAGES, lookahead_depth, next_missing, prev_missing};
    #[test]
    fn dense_lookahead_only_advances_over_present_pages_and_never_past_eof() {
        for n in [47, 100, 200] {
            let depth = lookahead_depth(1023, n);
            assert!(depth >= 2 && (2 * depth + 1) * n <= 1023);
        }
        assert!(lookahead_depth(1023, 47) >= MAX_LOOKAHEAD_PAGES);
        assert_eq!(lookahead_depth(2, 1), 0);
        assert_eq!(lookahead_depth(3, 1), 1);
        assert_eq!(next_missing(8, 30, 3, |i| i == 8), Some(9));
        assert_eq!(next_missing(8, 30, 3, |i| i != 8), Some(8));
        assert_eq!(next_missing(8, 10, 3, |i| i < 10), None);
        assert_eq!(
            next_missing(8, 30, 100, |i| i < 8 + MAX_LOOKAHEAD_PAGES as u64 - 1),
            Some(8 + MAX_LOOKAHEAD_PAGES as u64 - 1)
        );
        assert_eq!(
            next_missing(8, 30, 100, |i| i < 8 + MAX_LOOKAHEAD_PAGES as u64),
            None
        );
        assert_eq!(next_missing(u64::MAX, u64::MAX, 3, |_| false), None);

        assert_eq!(prev_missing(8, 3, |i| i == 8), Some(7));
        assert_eq!(prev_missing(8, 3, |i| i != 8), Some(8));
        assert_eq!(prev_missing(1, 8, |i| i <= 1), None);
        assert_eq!(
            prev_missing(20, 100, |i| i > 20 - MAX_LOOKAHEAD_PAGES as u64),
            None
        );
        assert_eq!(prev_missing(0, 8, |_| false), Some(0));
    }
}
