//! Candidate installation, custody drain/retirement, and graph return helpers.
use crate::prepared::*;

impl Callback {
    pub(in crate::prepared) fn deferred_ordinary(&self) -> Option<&Publication> {
        self.custody
            .deferred()
            .and_then(DeferredPublication::ordinary)
    }
    pub(in crate::prepared) fn take_deferred_ordinary(&mut self) -> Option<Box<Publication>> {
        DeferredPublication::take_ordinary(self.custody.deferred_slot_mut())
    }
    pub(in crate::prepared) fn set_deferred_ordinary(&mut self, value: Box<Publication>) {
        self.custody
            .set_deferred(DeferredPublication::Ordinary(value));
    }
    pub(in crate::prepared) fn deferred_eligible(
        &self,
    ) -> Option<&crate::candidate_custody::QueuedEligibleCandidate> {
        self.custody
            .deferred()
            .and_then(DeferredPublication::eligible)
    }
    pub(in crate::prepared) fn deferred_eligible_mut(
        &mut self,
    ) -> Option<&mut crate::candidate_custody::QueuedEligibleCandidate> {
        self.custody
            .deferred_mut()
            .and_then(DeferredPublication::eligible_mut)
    }
    pub(in crate::prepared) fn take_deferred_eligible(
        &mut self,
    ) -> Option<crate::candidate_custody::QueuedEligibleCandidate> {
        DeferredPublication::take_eligible(self.custody.deferred_slot_mut())
    }
    pub(in crate::prepared) fn set_deferred_eligible(
        &mut self,
        value: crate::candidate_custody::QueuedEligibleCandidate,
    ) {
        self.custody
            .set_deferred(DeferredPublication::Eligible(value));
    }
    pub(crate) fn native_endpoint_bank_data_bytes(&self) -> Option<usize> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.plugins
                .native_sources()
                .data_bytes()?
                .checked_add(self.plugins.paused_native_sources().data_bytes()?)
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            Some(0)
        }
    }
    pub(crate) fn matches_native_status(&self, status: &Arc<Status>) -> bool {
        Arc::ptr_eq(self.transport.status(), status)
    }
    pub(crate) fn has_action_writer(&self) -> bool {
        self.transport.action_writer().is_some()
    }
    pub(crate) fn action_writer_identity(&self) -> Option<usize> {
        self.transport
            .action_writer()
            .map(action_outcomes::Writer::identity)
    }
    /// Consume the matched producer and writer only under the exact native
    /// root's post-guard, post-stream-handle release authority.
    pub(crate) fn retire_action_outcomes_on_control(
        &mut self,
        client: &mut ClientEndpoints,
        authority: &crate::native_callback_owner::FinalReleaseAuthority,
    ) -> Result<(), ()> {
        if !authority.matches(self.custody.candidate_root().root_id())
            || !client.matches(self.transport.status())
            || !client.matches_retired_scalar_output(
                Arc::as_ptr(self.transport.status()) as usize,
                self.custody.candidate_root().root_id(),
            )
        {
            return Err(());
        }
        let Some(writer) = self.transport.take_action_writer() else {
            return Err(());
        };
        let Some(admission) = client.take_action_admission() else {
            self.transport.set_action_writer(Some(writer));
            return Err(());
        };
        match writer.interrupt_after_quiescence(admission) {
            Ok(()) => Ok(()),
            Err((writer, admission)) => {
                self.transport.set_action_writer(Some(writer));
                client.restore_action_admission(admission);
                Err(())
            }
        }
    }
    pub(crate) fn candidate_root_for_native_boundary(
        &self,
    ) -> crate::candidate_custody::CandidateRoot {
        self.custody.candidate_root().clone()
    }
    pub(crate) fn belongs_to_candidate_root(
        &self,
        root: &crate::candidate_custody::CandidateRoot,
    ) -> bool {
        self.custody.candidate_root().same_root(root)
    }
    pub(crate) fn has_active_ordinary_streams(&self) -> bool {
        matches!(self.custody.active(), Some(ActivePublication::Ordinary(publication)) if publication.streams.is_some())
    }
    /// Both callback carriers and the actual stream handle are terminal-owned.
    /// Release only the ordinary graph's source associations here; its actual
    /// Playback/resource-book owners still follow their existing destructors.
    pub(crate) fn release_final_ordinary_streams_on_control(
        &mut self,
        authority: &crate::native_callback_owner::FinalReleaseAuthority,
    ) -> bool {
        if !authority.matches(self.custody.candidate_root().root_id()) {
            return false;
        }
        let (active, candidate_root) = self.custody.active_and_candidate_root_mut();
        if let Some(ActivePublication::Ordinary(publication)) = active {
            publication.release_streams_on_control(candidate_root);
            // Both carriers and the actual backend are terminal here. The
            // remaining graph is inert metadata; releasing native references
            // cannot admit reuse because this Root is already closing. Keep
            // the original callback Box/resources in their terminal custody.
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            drop(publication.native_references.take());
        }
        true
    }
    pub(crate) fn has_active_candidate(&self) -> bool {
        matches!(self.custody.active(), Some(ActivePublication::Eligible(_)))
    }
    pub(crate) fn extract_final_candidate_on_control(
        &mut self,
        authority: &crate::native_callback_owner::FinalReleaseAuthority,
        destination: &mut Option<crate::candidate_custody::FinalActiveReturn>,
    ) -> bool {
        if destination.is_some() || !authority.matches(self.custody.candidate_root().root_id()) {
            return false;
        }
        if !self.has_active_candidate() {
            return true;
        }
        // Prevalidated destination and authority; no provider/destructor occurs
        // between taking the active owner and securing its persistent terminal slot.
        match self.custody.take_active() {
            Some(ActivePublication::Eligible(active)) => match active.return_final(authority) {
                Ok(returned) => {
                    *destination = Some(crate::candidate_custody::FinalActiveReturn(returned));
                }
                Err(active) => {
                    self.custody
                        .set_active(Some(ActivePublication::Eligible(active)));
                    return false;
                }
            },
            other => {
                self.custody.set_active(other);
                return false;
            }
        }
        true
    }
    pub(crate) fn close_candidate_custody_on_control(&mut self) {
        self.transport.status().closing.store(true, Release);
        self.release_device_insert_fade_pins();
        self.custody.candidate_root().close();
    }
    pub(crate) fn has_domain_pages(&self) -> bool {
        self.custody.domain_pages().iter().any(Option::is_some)
    }
    pub(crate) fn extract_domain_pages_on_control(
        &mut self,
        destination: &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    ) -> bool {
        self.custody.extract_domain_pages_on_control(destination)
    }
    pub(crate) fn drain_candidate_custody_on_control(&mut self) -> bool {
        self.close_candidate_custody_on_control();
        if !self.custody.drain_publication_custody_on_control() {
            return false;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            for _ in 0..=NATIVE_ENDPOINT_QUEUE_CAPACITY {
                let Some(endpoint) = self.plugins.take_next_native_endpoint_for_drain() else {
                    break;
                };
                if let Err(endpoint) = self
                    .custody
                    .candidate_root()
                    .ingest_native_endpoint(endpoint)
                {
                    self.plugins.set_held_native_return(Some(endpoint));
                    return false;
                }
            }
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let native_endpoints_drained = self.plugins.native_endpoints_drained();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let native_endpoints_drained = true;
        self.custody.held_retirement().is_none()
            && self.custody.deferred().is_none()
            && self.custody.publications().is_empty()
            && native_endpoints_drained
    }

    pub(in crate::prepared) fn return_graph(&mut self, publication: Box<Publication>) {
        self.return_graph_inner(publication, false);
    }

    /// Return a rejected pending graph and clear `publication_pending` before
    /// publishing its terminal receipt state so control threads observing the
    /// receipt never see a stale `publication_in_flight()` window (for example,
    /// when offering device-insert consent). Keeps the receipt owned inside
    /// `publication` so no `Arc` can drop on the audio callback thread.
    pub(in crate::prepared) fn return_rejected_graph(&mut self, publication: Box<Publication>) {
        self.return_graph_inner(publication, true);
    }

    fn return_graph_inner(&mut self, mut publication: Box<Publication>, clear_pending: bool) {
        if publication.approved_device_insert().is_some() {
            self.release_device_insert_fade_pins();
        }
        if (publication.approved_device_insert().is_some()
            || publication.tempo_cut().is_some()
            || publication.playback.native_removal_pending())
            && let Some(streams) = publication.streams.as_mut()
        {
            streams.cancel_install(self.custody.domain_pages_mut());
        }
        self.release_refused_device_insert_cut(&publication);
        self.restore_refused_native_removal(&mut publication);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.restore_parameter_predecessor_prewarm(&publication);
        if clear_pending {
            self.transport
                .status()
                .publication_pending
                .store(false, Release);
        }
        if let Some(receipt) = publication.fresh_runtime_cancellation.as_ref() {
            // The callback is the sole writer of these refusal fields. A
            // refused graph is returned in the same callback branch that
            // publishes the exact revision's reason.
            let refusal = self
                .transport
                .status()
                .rejected_revision()
                .filter(|(revision, _)| *revision == publication.revision)
                .map(|(_, reason)| reason);
            let closing = self.transport.status().closing.load(Acquire);
            let disposition = refusal
                .or_else(|| (!closing).then_some(PlaybackHandoffRejection::RuntimeFenceChanged));
            if receipt.returned(disposition) && closing && refusal.is_none() {
                self.reject_publication(
                    publication.revision,
                    PlaybackHandoffRejection::FreshRuntimeCancelled,
                );
            }
        }
        self.return_publication(ReturnedPublication::Ordinary(publication));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) fn restore_parameter_predecessor_prewarm(
        &mut self,
        publication: &Publication,
    ) {
        let PublicationPolicy::InheritUnderNativeParameter { source, .. } = publication.policy
        else {
            return;
        };
        if self.transport.status().closing.load(Acquire) {
            return;
        }
        if let Some(active) = self
            .custody
            .active_mut()
            .and_then(ActivePublication::ordinary_mut)
            && active.revision == source.audio_revision
            && active.source_context == Some(source.context)
            && let Some(mut view) = active.stream_view()
        {
            view.publication_abandoned();
        }
    }
    pub(in crate::prepared) fn return_publication(&mut self, publication: ReturnedPublication) {
        self.custody.return_publication(publication);
    }
}
