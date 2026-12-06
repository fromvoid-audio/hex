//! Readiness state machine (`PreparedReadiness`): validation, pool fitting, demand, and role commit.
use super::super::*;
use super::extents::{
    ExtentSlice, PROTECTION_ROLES, ProtectionRole, RENDER_HOLDS, ReadinessProgress,
    ReadinessRefusal, ReadinessStamp, RenderHold, Role, StreamReadinessReservation, extent_eq,
    slices_fit_pool,
};
use crate::StreamResourceExtent;
use hex_engine::StreamResourceKey;
use std::sync::atomic::{AtomicU64, Ordering};

// Issued on control and never reused within this process, including after
// domain destruction. Exhaustion fails closed rather than recycling identity.
static NEXT_READINESS_ID: AtomicU64 = AtomicU64::new(1);

pub(in crate::runtime) struct PreparedReadiness {
    pub(super) catalog: CatalogLease,
    pub(super) roles: [Role; PROTECTION_ROLES],
    pub(super) render_holds: [RenderHold; RENDER_HOLDS],
    pub(super) readiness_id: u64,
    pub(super) render_epoch: u64,
    pub(super) limit: usize,
    pub(super) epoch: u64,
}

impl PreparedReadiness {
    /// Requested extent backing for wanted/protected vectors in each role and
    /// one vector in each independent render hold. Seal still checks capacity.
    pub(in crate::runtime) fn requested_backing_bytes(
        reservation: StreamReadinessReservation,
    ) -> Option<usize> {
        reservation
            .extents_per_role
            .checked_mul(2 * PROTECTION_ROLES + RENDER_HOLDS)?
            .checked_mul(std::mem::size_of::<StreamResourceExtent>())
    }

    pub(in crate::runtime) fn try_new(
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

    pub(in crate::runtime) fn backing_bytes(&self) -> Option<usize> {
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

    pub(in crate::runtime) fn has_render_page_holds(&self) -> bool {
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

    pub(super) fn catalog_covers_extent(
        &self,
        extent: StreamResourceExtent,
        rate: Option<u32>,
    ) -> bool {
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
    pub(super) fn fits_pool(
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

    pub(super) fn submit(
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

    pub(in crate::runtime) fn service(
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
        let same_pages = self.roles[role.index()].same_pages_as_installed();
        if !same_pages {
            if role == ProtectionRole::Active {
                self.protect_pending_transition_before_active_change(pages);
            }
            let slot = &self.roles[role.index()];
            pages
                .endpoint
                .replace_protection_sorted(role.mask(), &slot.protected, &slot.wanted);
        }
        let slot = &mut self.roles[role.index()];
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

    pub(super) fn protect_pending_transition_before_active_change(
        &mut self,
        pages: &mut StreamCallbackPages,
    ) {
        let transition = &mut self.roles[ProtectionRole::Transition.index()];
        if transition.pending.is_some() && !transition.pending_protected {
            pages.endpoint.protect_present(
                ProtectionRole::Transition.pending_mask(),
                &transition.wanted,
            );
            transition.pending_protected = true;
        }
    }

    pub(super) fn acknowledge(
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

    pub(super) fn installed(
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

    pub(in crate::runtime) fn cancel(
        &mut self,
        pages: &mut StreamCallbackPages,
        role: ProtectionRole,
        epoch: u64,
    ) -> bool {
        if self.roles[role.index()]
            .pending
            .or(self.roles[role.index()].installed)
            .is_none_or(|stamp| stamp.request_epoch != epoch)
        {
            return false;
        }
        if role == ProtectionRole::Active {
            self.protect_pending_transition_before_active_change(pages);
        }
        let slot = &mut self.roles[role.index()];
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
