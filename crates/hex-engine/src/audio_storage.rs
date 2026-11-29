//! Borrowed control-only DATA inventory and unresolved owning HANDLEs.
//!
//! Shared allocations deduplicate by the actual borrowed owner, charge location and matching
//! constructor declaration, never equal PCM or metadata. Exclusive containers use their actual
//! owning field, capacity and element stride. Every physical owning handle is counted separately;
//! inventory does not clone or transfer it. Refused additions invalidate the partial ledger.
//! require_known_storage concerns only its listed DATA; require_complete still refuses unresolved
//! retirement. These counts exclude unknown allocator/OS costs and grant no publication or
//! lifetime authority.
use crate::{AudioPreparationCustody, AudioStorageError, OwnedAudioInputs, StreamedSourceMetadata};
use std::{any::Any, sync::Arc};
mod sources;
mod values;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioStorageRole {
    Current,
    Predecessor,
    Archive,
    PendingReclaim,
    FailedConstruction,
    Caller,
}
#[derive(Clone, Copy, Debug)]
pub struct AudioStorageLedgerReservation {
    pub data_rows: usize,
    pub handle_rows: usize,
    pub root_rows: usize,
    pub max_retained_bytes: usize,
    pub max_construction_peak_bytes: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioStorageIncomplete {
    UnknownStorage,
    RetirementReceiptUnknown,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioRootStorageSummary {
    pub data_allocations: usize,
    pub unresolved_handles: usize,
    pub unresolved_retirements: usize,
    pub unknown_storage: usize,
    pub data_bytes: usize,
    pub ledger_bytes: usize,
    pub retained_bytes: usize,
    pub construction_peak_bytes: usize,
}
impl AudioRootStorageSummary {
    pub fn require_known_storage(self) -> Result<Self, AudioStorageIncomplete> {
        if self.unknown_storage != 0 {
            Err(AudioStorageIncomplete::UnknownStorage)
        } else {
            Ok(self)
        }
    }
    pub fn require_complete(self) -> Result<(), AudioStorageIncomplete> {
        self.require_known_storage()?;
        Err(AudioStorageIncomplete::RetirementReceiptUnknown)
    }
}
const EMPTY_SLOT: u32 = u32::MAX;
const INDEX_THRESHOLD: usize = 16;
const MAX_BUCKETS: usize = 4096;

#[inline]
fn bucket_count(rows: usize) -> usize {
    if rows <= INDEX_THRESHOLD {
        0
    } else {
        rows.next_power_of_two().min(MAX_BUCKETS)
    }
}

#[inline]
fn hash_u64(x: u64) -> usize {
    let mut z = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as usize
}

/// Bounded separate-chaining index over a pre-reserved row `Vec`.
/// Allocates zero heap memory when `rows <= INDEX_THRESHOLD` and accounts for
/// every allocated byte in `ledger_bytes` and `reserved_metadata_minimum`.
struct BucketIndex {
    buckets: Vec<u32>,
    next: Vec<u32>,
}

impl BucketIndex {
    fn reserved_bytes(rows: usize) -> Option<usize> {
        let buckets = bucket_count(rows);
        if buckets == 0 || rows >= EMPTY_SLOT as usize {
            return Some(0);
        }
        buckets
            .checked_add(rows)?
            .checked_mul(std::mem::size_of::<u32>())
    }

    fn try_new(rows: usize) -> Result<Self, AudioStorageError> {
        let count = bucket_count(rows);
        if count == 0 || rows >= EMPTY_SLOT as usize {
            return Ok(Self {
                buckets: Vec::new(),
                next: Vec::new(),
            });
        }
        let mut buckets = Vec::new();
        buckets
            .try_reserve_exact(count)
            .map_err(|_| AudioStorageError::Allocation)?;
        buckets.resize(count, EMPTY_SLOT);
        let mut next = Vec::new();
        next.try_reserve_exact(rows)
            .map_err(|_| AudioStorageError::Allocation)?;
        Ok(Self { buckets, next })
    }

    #[inline]
    fn capacity_bytes(&self) -> Option<usize> {
        self.buckets
            .capacity()
            .checked_add(self.next.capacity())?
            .checked_mul(std::mem::size_of::<u32>())
    }

    #[inline]
    fn is_active(&self) -> bool {
        !self.buckets.is_empty()
    }

    #[inline]
    fn bucket_of(&self, key: u64) -> usize {
        hash_u64(key) & (self.buckets.len() - 1)
    }

    #[inline]
    fn insert(&mut self, key: u64, row_index: usize) {
        if !self.is_active() {
            return;
        }
        let slot = self.bucket_of(key);
        let prev = self.buckets[slot];
        self.next.push(prev);
        self.buckets[slot] = row_index as u32;
    }

    #[inline]
    fn find_in_chain(&self, key: u64, mut pred: impl FnMut(usize) -> bool) -> Option<usize> {
        let mut cur = self.buckets[self.bucket_of(key)];
        while cur != EMPTY_SLOT {
            let idx = cur as usize;
            if pred(idx) {
                return Some(idx);
            }
            cur = self.next[idx];
        }
        None
    }

    #[inline]
    fn count_in_chain(&self, key: u64, mut pred: impl FnMut(usize) -> bool) -> usize {
        let mut count = 0usize;
        let mut cur = self.buckets[self.bucket_of(key)];
        while cur != EMPTY_SLOT {
            let idx = cur as usize;
            if pred(idx) {
                count += 1;
            }
            cur = self.next[idx];
        }
        count
    }
}

type SharedCounts = fn(&dyn Any) -> Option<(usize, usize)>;
#[derive(Clone, Copy)]
pub(crate) struct Owner<'a> {
    addr: usize,
    value: &'a dyn Any,
    counts: Option<SharedCounts>,
}
impl<'a> Owner<'a> {
    #[inline]
    pub(crate) fn exclusive<T: 'static>(value: &'a T) -> Self {
        Self {
            addr: std::ptr::from_ref(value) as usize,
            value,
            counts: None,
        }
    }
    #[inline]
    pub(crate) fn shared<T: 'static + ?Sized>(value: &'a Arc<T>) -> Self {
        Self {
            addr: Arc::as_ptr(value) as *const () as usize,
            value,
            counts: Some(|value| {
                value
                    .downcast_ref::<Arc<T>>()
                    .map(|owner| (Arc::strong_count(owner), Arc::weak_count(owner)))
            }),
        }
    }
    #[inline]
    pub(crate) fn device_payload(value: &'a hex_lattice_contract::NativeDeviceState) -> Self {
        Self {
            addr: value.payload().as_ptr() as usize,
            value,
            counts: Some(|value| {
                value
                    .downcast_ref::<hex_lattice_contract::NativeDeviceState>()
                    .map(|state| {
                        let (_, strong, weak) = state.payload_storage_observation();
                        (strong, weak)
                    })
            }),
        }
    }
    #[inline]
    fn same(self, other: Self) -> bool {
        if self.addr != other.addr || self.counts.is_some() != other.counts.is_some() {
            return false;
        }
        let tid = self.value.type_id();
        if tid != other.value.type_id() {
            return false;
        }
        if self.counts.is_some()
            && tid == std::any::TypeId::of::<hex_lattice_contract::NativeDeviceState>()
        {
            return self
                .value
                .downcast_ref::<hex_lattice_contract::NativeDeviceState>()
                .zip(
                    other
                        .value
                        .downcast_ref::<hex_lattice_contract::NativeDeviceState>(),
                )
                .is_some_and(|(a, b)| a.shares_payload_storage_with(b));
        }
        true
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Location(pub(crate) &'static str, pub(crate) usize);
#[derive(Clone, Copy, PartialEq, Eq)]
struct Declaration {
    bytes: usize,
    capacity: usize,
    element_bytes: usize,
    overhead: usize,
}
struct Data<'a> {
    owner: Owner<'a>,
    location: Location,
    declaration: Declaration,
    streamed: Option<&'a StreamedSourceMetadata>,
}
struct Handle<'a> {
    owner: Owner<'a>,
    field: Owner<'a>,
    location: Location,
    id: u64,
}
struct Root<'a> {
    owner: Owner<'a>,
    _role: AudioStorageRole,
}
/// One actual metadata allocation's unresolved source-domain relation. Equal
/// metadata in two rows is still two owners; every physical handle is conserved.
#[derive(Clone, Copy, Debug)]
pub struct StreamedSourceBindingObligation<'a> {
    pub metadata: &'a StreamedSourceMetadata,
    pub owning_handles: usize,
}
/// A lifetime-bound inventory of the selected actual custodies. Internal rows
/// cannot be manufactured, edited, or used to obtain an owning graph reference.
/// Mutation/cleanup is statically unavailable while this borrow remains alive.
pub struct AudioRootStorageLedger<'a> {
    data: Vec<Data<'a>>,
    handles: Vec<Handle<'a>>,
    roots: Vec<Root<'a>>,
    data_by_owner: BucketIndex,
    roots_by_owner: BucketIndex,
    handles_by_id: BucketIndex,
    handles_by_field: BucketIndex,
    handles_by_owner: BucketIndex,
    reservation: AudioStorageLedgerReservation,
    growth: usize,
    unknown: usize,
    valid: bool,
}
impl<'a> AudioRootStorageLedger<'a> {
    pub(crate) fn reserved_metadata_minimum(
        reservation: AudioStorageLedgerReservation,
    ) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(
                reservation
                    .data_rows
                    .checked_mul(std::mem::size_of::<Data<'_>>())?,
            )?
            .checked_add(
                reservation
                    .handle_rows
                    .checked_mul(std::mem::size_of::<Handle<'_>>())?,
            )?
            .checked_add(
                reservation
                    .root_rows
                    .checked_mul(std::mem::size_of::<Root<'_>>())?,
            )?
            .checked_add(BucketIndex::reserved_bytes(reservation.data_rows)?)?
            .checked_add(BucketIndex::reserved_bytes(reservation.root_rows)?)?
            .checked_add(BucketIndex::reserved_bytes(reservation.handle_rows)?.checked_mul(3)?)
    }
    pub fn try_new_on_control(
        reservation: AudioStorageLedgerReservation,
    ) -> Result<Self, AudioStorageError> {
        reservation
            .data_rows
            .checked_mul(std::mem::size_of::<Data<'_>>())
            .ok_or(AudioStorageError::Overflow)?;
        reservation
            .handle_rows
            .checked_mul(std::mem::size_of::<Handle<'_>>())
            .ok_or(AudioStorageError::Overflow)?;
        reservation
            .root_rows
            .checked_mul(std::mem::size_of::<Root<'_>>())
            .ok_or(AudioStorageError::Overflow)?;
        let data_by_owner = BucketIndex::try_new(reservation.data_rows)?;
        let roots_by_owner = BucketIndex::try_new(reservation.root_rows)?;
        let handles_by_id = BucketIndex::try_new(reservation.handle_rows)?;
        let handles_by_field = BucketIndex::try_new(reservation.handle_rows)?;
        let handles_by_owner = BucketIndex::try_new(reservation.handle_rows)?;
        let mut result = Self {
            data: Vec::new(),
            handles: Vec::new(),
            roots: Vec::new(),
            data_by_owner,
            roots_by_owner,
            handles_by_id,
            handles_by_field,
            handles_by_owner,
            reservation,
            growth: 0,
            unknown: 0,
            valid: false,
        };
        result
            .data
            .try_reserve_exact(reservation.data_rows)
            .map_err(|_| AudioStorageError::Allocation)?;
        result
            .handles
            .try_reserve_exact(reservation.handle_rows)
            .map_err(|_| AudioStorageError::Allocation)?;
        result
            .roots
            .try_reserve_exact(reservation.root_rows)
            .map_err(|_| AudioStorageError::Allocation)?;
        result.valid = true;
        result.summary()?;
        Ok(result)
    }
    pub fn borrow_custody_on_control(
        &mut self,
        custody: &'a AudioPreparationCustody,
        role: AudioStorageRole,
    ) -> Result<(), AudioStorageError> {
        self.mutate(|this| {
            this.root(custody, role)?;
            custody.visit_audio_storage(this)
        })
    }
    pub fn borrow_caller_inputs_on_control(
        &mut self,
        inputs: &'a OwnedAudioInputs,
    ) -> Result<(), AudioStorageError> {
        self.mutate(|this| {
            this.root(inputs, AudioStorageRole::Caller)?;
            this.inputs(inputs)
        })
    }
    pub(crate) fn mutate(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), AudioStorageError>,
    ) -> Result<(), AudioStorageError> {
        if !self.valid {
            return Err(AudioStorageError::UnknownStorage);
        }
        self.valid = false;
        f(self)?;
        self.valid = true;
        if let Err(error) = self.summary() {
            self.valid = false;
            return Err(error);
        }
        Ok(())
    }
    /// Known requested DATA plus explicit uncertainty. A partial invalidated
    /// inventory has no usable totals. This is neither allocator/RSS nor a
    /// lifetime proof, and excludes unselected external application objects.
    pub fn summary(&self) -> Result<AudioRootStorageSummary, AudioStorageError> {
        if !self.valid {
            return Err(AudioStorageError::UnknownStorage);
        }
        for handle in &self.handles {
            if !self.has_data_owner(handle.owner) {
                return Err(AudioStorageError::UnknownStorage);
            }
        }
        let data_bytes = self.data.iter().try_fold(0usize, |n, row| {
            n.checked_add(row.declaration.bytes)
                .ok_or(AudioStorageError::Overflow)
        })?;
        let ledger_bytes = self
            .metadata_capacity_bytes()
            .ok_or(AudioStorageError::Overflow)?;
        let retained_bytes = data_bytes
            .checked_add(ledger_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        let construction_peak_bytes = retained_bytes
            .checked_add(self.growth)
            .ok_or(AudioStorageError::Overflow)?;
        if retained_bytes > self.reservation.max_retained_bytes
            || construction_peak_bytes > self.reservation.max_construction_peak_bytes
        {
            return Err(AudioStorageError::ReservationExceeded);
        }
        Ok(AudioRootStorageSummary {
            data_allocations: self
                .data
                .iter()
                .filter(|row| {
                    row.declaration.bytes != 0 && row.location != Location("root-inline", 0)
                })
                .count(),
            unresolved_handles: self.handles.len(),
            unresolved_retirements: self.roots.len(),
            unknown_storage: self.unknown,
            data_bytes,
            ledger_bytes,
            retained_bytes,
            construction_peak_bytes,
        })
    }
    /// Metadata facts only: no source owner, identity mint, lease or Arc escapes.
    /// Equal values from distinct allocations deliberately remain distinct rows.
    pub fn streamed_sources(&self) -> impl Iterator<Item = &'a StreamedSourceMetadata> + '_ {
        self.data.iter().filter_map(|row| row.streamed)
    }
    pub fn source_domain_obligations(
        &self,
    ) -> impl Iterator<Item = StreamedSourceBindingObligation<'a>> + '_ {
        self.data.iter().filter_map(|row| {
            row.streamed
                .map(|metadata| StreamedSourceBindingObligation {
                    metadata,
                    owning_handles: self
                        .handles
                        .iter()
                        .filter(|handle| handle.owner.same(row.owner))
                        .count(),
                })
        })
    }
    /// Every independent streamed-metadata owning handle remains a separate
    /// source/domain lifetime-binding obligation, even when DATA deduplicates.
    pub fn streamed_handle_obligations(&self) -> usize {
        self.handles
            .iter()
            .filter(|handle| {
                self.data
                    .iter()
                    .any(|row| row.streamed.is_some() && row.owner.same(handle.owner))
            })
            .count()
    }
    /// Actual ledger buffers remain observable even after a refused partial
    /// addition. These are metadata capacities, never a valid graph total.
    pub fn metadata_capacity_bytes(&self) -> Option<usize> {
        self.data
            .capacity()
            .checked_mul(std::mem::size_of::<Data<'_>>())?
            .checked_add(
                self.handles
                    .capacity()
                    .checked_mul(std::mem::size_of::<Handle<'_>>())?,
            )?
            .checked_add(
                self.roots
                    .capacity()
                    .checked_mul(std::mem::size_of::<Root<'_>>())?,
            )?
            .checked_add(self.data_by_owner.capacity_bytes()?)?
            .checked_add(self.roots_by_owner.capacity_bytes()?)?
            .checked_add(self.handles_by_id.capacity_bytes()?)?
            .checked_add(self.handles_by_field.capacity_bytes()?)?
            .checked_add(self.handles_by_owner.capacity_bytes()?)?
            .checked_add(std::mem::size_of::<Self>())
    }
    #[inline]
    fn has_data_owner(&self, owner: Owner<'a>) -> bool {
        if self.data_by_owner.is_active() {
            self.data_by_owner
                .find_in_chain(owner.addr as u64, |idx| self.data[idx].owner.same(owner))
                .is_some()
        } else {
            self.data.iter().any(|row| row.owner.same(owner))
        }
    }
    #[inline]
    fn has_root_owner(&self, owner: Owner<'a>) -> bool {
        if self.roots_by_owner.is_active() {
            self.roots_by_owner
                .find_in_chain(owner.addr as u64, |idx| self.roots[idx].owner.same(owner))
                .is_some()
        } else {
            self.roots.iter().any(|row| row.owner.same(owner))
        }
    }
    /// Native shared-root payload selection only. The enclosing sealed shared
    /// constructor is inventoried first. Each actual inner field is visited once
    /// even when several outer owner fields select that same immutable payload.
    pub(crate) fn native_payload_once<T: 'static>(
        &mut self,
        value: &'a T,
    ) -> Result<bool, AudioStorageError> {
        let owner = Owner::exclusive(value);
        if self.has_root_owner(owner) {
            return Ok(false);
        }
        if self.roots.len() == self.reservation.root_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.roots.len();
        self.roots.push(Root {
            owner,
            _role: AudioStorageRole::Current,
        });
        self.roots_by_owner.insert(owner.addr as u64, idx);
        Ok(true)
    }
    pub(crate) fn root<T: 'static>(
        &mut self,
        value: &'a T,
        role: AudioStorageRole,
    ) -> Result<(), AudioStorageError> {
        let owner = Owner::exclusive(value);
        if self.has_root_owner(owner) {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.roots.len() == self.reservation.root_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.roots.len();
        self.roots.push(Root { owner, _role: role });
        self.roots_by_owner.insert(owner.addr as u64, idx);
        self.bytes(owner, Location("root-inline", 0), std::mem::size_of::<T>())
    }
    fn data(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        declaration: Declaration,
        streamed: Option<&'a StreamedSourceMetadata>,
    ) -> Result<(), AudioStorageError> {
        let existing = if self.data_by_owner.is_active() {
            self.data_by_owner
                .find_in_chain(owner.addr as u64, |idx| {
                    let row = &self.data[idx];
                    row.owner.same(owner) && row.location == location
                })
                .map(|idx| &self.data[idx])
        } else {
            self.data
                .iter()
                .find(|row| row.owner.same(owner) && row.location == location)
        };
        if let Some(old) = existing {
            if old.declaration != declaration {
                return Err(AudioStorageError::UnknownStorage);
            }
            return Ok(());
        }
        if self.data.len() == self.reservation.data_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.data.len();
        self.data.push(Data {
            owner,
            location,
            declaration,
            streamed,
        });
        self.data_by_owner.insert(owner.addr as u64, idx);
        Ok(())
    }
    pub(crate) fn allocation(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        capacity: usize,
        element_bytes: usize,
    ) -> Result<(), AudioStorageError> {
        let bytes = capacity
            .checked_mul(element_bytes)
            .ok_or(AudioStorageError::Overflow)?;
        self.data(
            owner,
            location,
            Declaration {
                bytes,
                capacity,
                element_bytes,
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn bytes(
        &mut self,
        owner: Owner<'a>,
        location: Location,
        bytes: usize,
    ) -> Result<(), AudioStorageError> {
        self.data(
            owner,
            location,
            Declaration {
                bytes,
                capacity: bytes,
                element_bytes: 1,
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn vec<T: 'static>(&mut self, value: &'a Vec<T>) -> Result<(), AudioStorageError> {
        let bytes = value
            .capacity()
            .checked_mul(std::mem::size_of::<T>())
            .ok_or(AudioStorageError::Overflow)?;
        self.data(
            Owner::exclusive(value),
            Location("vec-buffer", 0),
            Declaration {
                bytes,
                capacity: value.capacity(),
                element_bytes: std::mem::size_of::<T>(),
                overhead: 0,
            },
            None,
        )
    }
    pub(crate) fn string(&mut self, value: &'a String) -> Result<(), AudioStorageError> {
        self.bytes(
            Owner::exclusive(value),
            Location("string-buffer", 0),
            value.capacity(),
        )
    }
    pub(crate) fn shared<T: 'static + ?Sized>(
        &mut self,
        owner: &'a Arc<T>,
        parts: Option<(usize, usize)>,
        field: Owner<'a>,
        handle: u64,
        streamed: Option<&'a StreamedSourceMetadata>,
    ) -> Result<(), AudioStorageError> {
        let (payload, overhead) = parts.ok_or(AudioStorageError::UnknownStorage)?;
        if Arc::weak_count(owner) != 0 {
            return Err(AudioStorageError::UnknownStorage);
        }
        let anchor = Owner::shared(owner);
        self.data(
            anchor,
            Location("shared-owner", 0),
            Declaration {
                bytes: payload
                    .checked_add(overhead)
                    .ok_or(AudioStorageError::Overflow)?,
                capacity: 1,
                element_bytes: payload,
                overhead,
            },
            streamed,
        )?;
        self.handle(anchor, field, handle)
    }
    /// An additional physical field may only refer to DATA already declared by
    /// the actual constructor custody. Equal contents never supply that link.
    pub(crate) fn existing_shared<T: 'static + ?Sized>(
        &mut self,
        owner: &'a Arc<T>,
        field: Owner<'a>,
        location: Location,
    ) -> Result<(), AudioStorageError> {
        let owner = Owner::shared(owner);
        if !self.has_data_owner(owner) {
            return Err(AudioStorageError::SourceMismatch);
        }
        self.handle_at(owner, field, location, crate::audio_only_inputs::handle()?)
    }
    /// Count observation detects excess caller handles only. It cannot create
    /// a declaration, prove provenance or grant retirement/publication rights.
    pub(crate) fn validate_closed_shared_handles(&self) -> Result<(), AudioStorageError> {
        self.summary()?;
        for row in &self.data {
            if let Some(counts) = row.owner.counts {
                let (strong, weak) =
                    counts(row.owner.value).ok_or(AudioStorageError::UnknownStorage)?;
                let declared = if self.handles_by_owner.is_active() {
                    self.handles_by_owner
                        .count_in_chain(row.owner.addr as u64, |idx| {
                            self.handles[idx].owner.same(row.owner)
                        })
                } else {
                    self.handles
                        .iter()
                        .filter(|h| h.owner.same(row.owner))
                        .count()
                };
                if strong != declared || weak != 0 {
                    return Err(AudioStorageError::UnknownStorage);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn shared_resource_counts(&self) -> (usize, usize) {
        let allocations = self
            .data
            .iter()
            .enumerate()
            .filter(|(index, row)| {
                if row.owner.counts.is_none() {
                    return false;
                }
                if self.data_by_owner.is_active() {
                    self.data_by_owner
                        .find_in_chain(row.owner.addr as u64, |idx| {
                            idx < *index && self.data[idx].owner.same(row.owner)
                        })
                        .is_none()
                } else {
                    !self.data[..*index]
                        .iter()
                        .any(|old| old.owner.same(row.owner))
                }
            })
            .count();
        (allocations, self.handles.len())
    }
    pub(crate) fn handle(
        &mut self,
        owner: Owner<'a>,
        field: Owner<'a>,
        id: u64,
    ) -> Result<(), AudioStorageError> {
        self.handle_at(owner, field, Location("handle-field", 0), id)
    }
    pub(crate) fn handle_at(
        &mut self,
        owner: Owner<'a>,
        field: Owner<'a>,
        location: Location,
        id: u64,
    ) -> Result<(), AudioStorageError> {
        let duplicate = if self.handles_by_id.is_active() {
            self.handles_by_id
                .find_in_chain(id, |idx| self.handles[idx].id == id)
                .is_some()
                || self
                    .handles_by_field
                    .find_in_chain(field.addr as u64, |idx| {
                        let row = &self.handles[idx];
                        row.field.same(field) && row.location == location
                    })
                    .is_some()
        } else {
            self.handles
                .iter()
                .any(|row| row.id == id || (row.field.same(field) && row.location == location))
        };
        if id == 0 || duplicate {
            return Err(AudioStorageError::SourceMismatch);
        }
        if self.handles.len() == self.reservation.handle_rows {
            return Err(AudioStorageError::Capacity);
        }
        let idx = self.handles.len();
        self.handles.push(Handle {
            owner,
            field,
            location,
            id,
        });
        self.handles_by_id.insert(id, idx);
        self.handles_by_field.insert(field.addr as u64, idx);
        self.handles_by_owner.insert(owner.addr as u64, idx);
        Ok(())
    }
    pub(crate) fn growth(&mut self, bytes: usize) -> Result<(), AudioStorageError> {
        self.growth = self
            .growth
            .checked_add(bytes)
            .ok_or(AudioStorageError::Overflow)?;
        Ok(())
    }
    pub(crate) fn unknown(&mut self) -> Result<(), AudioStorageError> {
        self.unknown = self
            .unknown
            .checked_add(1)
            .ok_or(AudioStorageError::Overflow)?;
        Ok(())
    }
}

/// Read-only compiler/stdlib declaration gate. Numeric layout evidence is not
/// an owner receipt: callers cannot insert rows or upgrade raw/provider owners.
pub fn audio_storage_constructor_layout_supported() -> bool {
    crate::pcm_arc::native_layout_known()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_lattice_contract::{DeviceTypeId, NativeDeviceState};

    #[repr(C)]
    struct Wrapper {
        inner: u64,
    }

    #[test]
    fn owner_identity_disambiguates_same_address_types_and_modes() {
        let wrapped = Wrapper { inner: 42 };
        let outer_owner = Owner::exclusive(&wrapped);
        let inner_owner = Owner::exclusive(&wrapped.inner);
        assert_eq!(outer_owner.addr, inner_owner.addr);
        assert!(!outer_owner.same(inner_owner));
        assert!(outer_owner.same(Owner::exclusive(&wrapped)));

        let arc_a = Arc::new(123_u64);
        let arc_a_clone = Arc::clone(&arc_a);
        let arc_b = Arc::new(123_u64);
        assert!(Owner::shared(&arc_a).same(Owner::shared(&arc_a_clone)));
        assert!(!Owner::shared(&arc_a).same(Owner::shared(&arc_b)));
        assert!(!Owner::exclusive(&arc_a).same(Owner::shared(&arc_a)));

        let s1 =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.test.device"), 1, vec![1, 2])
                .unwrap();
        let s1_clone = s1.clone();
        let s2 =
            NativeDeviceState::new(DeviceTypeId::from_static("hex.test.device"), 1, vec![1, 2])
                .unwrap();
        let e1 = NativeDeviceState::new(DeviceTypeId::from_static("hex.test.device"), 1, vec![])
            .unwrap();
        let e2 = NativeDeviceState::new(DeviceTypeId::from_static("hex.test.device"), 1, vec![])
            .unwrap();
        assert!(Owner::device_payload(&s1).same(Owner::device_payload(&s1_clone)));
        assert!(!Owner::device_payload(&s1).same(Owner::device_payload(&s2)));
        assert!(!Owner::device_payload(&e1).same(Owner::device_payload(&e2)));
        assert!(!Owner::exclusive(&s1).same(Owner::device_payload(&s1)));
    }

    #[test]
    fn indexed_and_small_ledgers_match_dedup_errors_and_honest_accounting() {
        let items: Vec<u64> = (0..64).collect();
        let shared = Arc::new(vec![1_u8, 2, 3, 4]);
        let shared_clone = Arc::clone(&shared);
        let distinct_shared = Arc::new(vec![1_u8, 2, 3, 4]);

        let small_res = AudioStorageLedgerReservation {
            data_rows: 16,
            handle_rows: 8,
            root_rows: 4,
            max_retained_bytes: 1_000_000,
            max_construction_peak_bytes: 1_000_000,
        };
        let indexed_res = AudioStorageLedgerReservation {
            data_rows: 256,
            handle_rows: 64,
            root_rows: 32,
            max_retained_bytes: 1_000_000,
            max_construction_peak_bytes: 1_000_000,
        };

        for res in [small_res, indexed_res] {
            let mut ledger = AudioRootStorageLedger::try_new_on_control(res).unwrap();
            let min = AudioRootStorageLedger::reserved_metadata_minimum(res).unwrap();
            let cap = ledger.metadata_capacity_bytes().unwrap();
            assert!(cap >= min);

            ledger
                .mutate(|l| {
                    l.root(&items, AudioStorageRole::Current)?;
                    l.bytes(Owner::exclusive(&items[0]), Location("cell", 0), 8)?;
                    // Exact duplicate deduplicates cleanly.
                    l.bytes(Owner::exclusive(&items[0]), Location("cell", 0), 8)?;
                    // Same owner, different location is distinct.
                    l.bytes(Owner::exclusive(&items[0]), Location("cell", 1), 16)?;
                    // Shared owner + second handle via clone deduplicates data row.
                    l.shared(&shared, Some((4, 16)), Owner::exclusive(&shared), 1, None)?;
                    l.shared(
                        &shared_clone,
                        Some((4, 16)),
                        Owner::exclusive(&shared_clone),
                        2,
                        None,
                    )?;
                    l.shared(
                        &distinct_shared,
                        Some((4, 16)),
                        Owner::exclusive(&distinct_shared),
                        3,
                        None,
                    )?;
                    Ok(())
                })
                .unwrap();

            let summary = ledger.summary().unwrap();
            assert_eq!(summary.ledger_bytes, cap);
            assert_eq!(ledger.shared_resource_counts(), (2, 3));
            ledger.validate_closed_shared_handles().unwrap();

            // Conflicting declaration for existing (owner, location) refuses.
            assert_eq!(
                ledger.mutate(|l| l.bytes(Owner::exclusive(&items[0]), Location("cell", 0), 99)),
                Err(AudioStorageError::UnknownStorage)
            );
        }
    }
}
