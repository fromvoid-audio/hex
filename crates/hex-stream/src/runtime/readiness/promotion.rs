//! Constructor page loan operations, render holds, and role promotion (`PreparedRolePromotion`).
use super::super::*;
use super::ConstructorPageLoan;
use super::extents::{
    ExtentSlice, ProtectionRole, ReadinessProgress, ReadinessRefusal, ReadinessStamp,
    RenderPageKind, RenderPageRefusal, RenderPageReservation, extent_eq,
};
use super::protected_pages::ProtectedStreamPages;
use crate::{StreamPageExtent, StreamResourceExtent};
use hex_engine::StreamResourceKey;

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
        if from != ProtectionRole::Transition {
            self.readiness
                .protect_pending_transition_before_active_change(&mut self.pages);
        }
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
