//! Active/deferred publication slots, retirement rings, stream pins, and transport fades.
use super::*;

pub(in crate::prepared) struct PublicationCustody {
    active: Option<ActivePublication>,
    deferred: Option<DeferredPublication>,
    publications: Consumer<QueuedPublication>,
    retired: Producer<ReturnedPublication>,
    // Defensive retention if a push unexpectedly fails; never drop graph ownership.
    held_retirement: Option<ReturnedPublication>,
    candidate_root: crate::candidate_custody::CandidateRoot,
    domain_pages: [Option<crate::candidate_custody::DomainEnvelope>; 2],
    terminal_disposal_pending: bool,
    published_route_key: Option<(u64, u64, Option<hex_engine::SessionClockAnchor>)>,
    stream_pending_play: Option<u64>,
    // Credits remain reserved until publication, so no more than the ledger
    // capacity can accumulate before this callback publishes and flushes them.
    stream_outcomes: [Option<(u64, action_outcomes::Outcome)>; ACTION_OUTCOME_CAPACITY],
    stream_outcome_count: usize,
    transport_fade: Option<transport_fade::PendingFade>,
    yield_stream_successor_once: bool,
    current_quantum_pins: Option<crate::candidate_custody::QuantumPins>,
    device_insert_fade_pins: Option<crate::candidate_custody::QuantumPins>,
    cold_device_fade: Option<device_insert_consent::ColdDeviceFade>,
    stream_prefix: u64,
}

impl PublicationCustody {
    pub(in super::super) fn new(
        publications: Consumer<QueuedPublication>,
        retired: Producer<ReturnedPublication>,
        candidate_root: crate::candidate_custody::CandidateRoot,
    ) -> Self {
        Self {
            active: None,
            deferred: None,
            publications,
            retired,
            held_retirement: None,
            candidate_root,
            domain_pages: std::array::from_fn(|_| None),
            terminal_disposal_pending: false,
            published_route_key: None,
            stream_pending_play: None,
            stream_outcomes: [None; ACTION_OUTCOME_CAPACITY],
            stream_outcome_count: 0,
            transport_fade: None,
            yield_stream_successor_once: false,
            current_quantum_pins: None,
            device_insert_fade_pins: None,
            cold_device_fade: None,
            stream_prefix: 0,
        }
    }

    #[inline]
    pub fn active(&self) -> Option<&ActivePublication> {
        self.active.as_ref()
    }

    #[inline]
    pub fn active_mut(&mut self) -> Option<&mut ActivePublication> {
        self.active.as_mut()
    }

    #[inline]
    pub fn take_active(&mut self) -> Option<ActivePublication> {
        self.active.take()
    }

    #[inline]
    pub fn set_active(&mut self, active: Option<ActivePublication>) {
        self.active = active;
    }

    #[inline]
    pub fn replace_active(&mut self, active: ActivePublication) -> Option<ActivePublication> {
        self.active.replace(active)
    }

    #[inline]
    pub fn deferred(&self) -> Option<&DeferredPublication> {
        self.deferred.as_ref()
    }

    #[inline]
    pub fn deferred_mut(&mut self) -> Option<&mut DeferredPublication> {
        self.deferred.as_mut()
    }

    #[inline]
    pub fn deferred_slot_mut(&mut self) -> &mut Option<DeferredPublication> {
        &mut self.deferred
    }

    #[inline]
    pub fn take_deferred(&mut self) -> Option<DeferredPublication> {
        self.deferred.take()
    }

    #[inline]
    pub fn set_deferred(&mut self, deferred: DeferredPublication) {
        self.deferred = Some(deferred);
    }

    #[inline]
    pub fn publications(&self) -> &Consumer<QueuedPublication> {
        &self.publications
    }

    #[inline]
    pub fn publications_mut(&mut self) -> &mut Consumer<QueuedPublication> {
        &mut self.publications
    }

    #[inline]
    pub fn retired(&self) -> &Producer<ReturnedPublication> {
        &self.retired
    }

    #[cfg(test)]
    #[inline]
    pub fn retired_mut(&mut self) -> &mut Producer<ReturnedPublication> {
        &mut self.retired
    }

    #[inline]
    pub fn held_retirement(&self) -> Option<&ReturnedPublication> {
        self.held_retirement.as_ref()
    }

    #[inline]
    pub fn take_held_retirement(&mut self) -> Option<ReturnedPublication> {
        self.held_retirement.take()
    }

    #[cfg(test)]
    #[inline]
    pub fn set_held_retirement(&mut self, held: Option<ReturnedPublication>) {
        self.held_retirement = held;
    }

    /// Returns whether custody can accept a returned publication without
    /// overwriting an already-held retirement on the audio callback thread.
    #[inline]
    pub fn can_return_publication(&self) -> bool {
        self.held_retirement.is_none()
    }

    #[inline]
    pub fn return_publication(&mut self, publication: ReturnedPublication) {
        if let ReturnedPublication::Domain(pages) = &publication {
            pages.departed_callback();
        }
        if let Err(PushError::Full(publication)) = self.retired.push(publication) {
            debug_assert!(
                self.held_retirement.is_none(),
                "return_publication must not overwrite held_retirement on callback thread"
            );
            self.held_retirement = Some(publication);
        }
    }

    #[inline]
    pub fn candidate_root(&self) -> &crate::candidate_custody::CandidateRoot {
        &self.candidate_root
    }

    #[inline]
    pub fn domain_pages(&self) -> &[Option<crate::candidate_custody::DomainEnvelope>; 2] {
        &self.domain_pages
    }

    #[inline]
    pub fn domain_pages_mut(
        &mut self,
    ) -> &mut [Option<crate::candidate_custody::DomainEnvelope>; 2] {
        &mut self.domain_pages
    }

    #[inline]
    pub fn install_domain_pages(
        &mut self,
        pages: crate::candidate_custody::DomainEnvelope,
    ) -> Result<(), crate::candidate_custody::DomainEnvelope> {
        if let Some(index) = pages.index_for(self.candidate_root.root_id())
            && self.domain_pages[index].is_none()
        {
            self.domain_pages[index] = Some(pages);
            if let Some(pages) = self.domain_pages[index].as_ref() {
                pages.installed_on_callback();
            }
            Ok(())
        } else {
            Err(pages)
        }
    }

    #[inline]
    pub fn return_requested_domain_pages(&mut self) {
        for index in 0..self.domain_pages.len() {
            if self.held_retirement.is_some() || self.retired.is_full() {
                return;
            }
            if self.domain_pages[index]
                .as_ref()
                .is_some_and(|pages| pages.return_requested())
                && let Some(pages) = self.domain_pages[index].take()
            {
                self.return_publication(ReturnedPublication::Domain(pages));
            }
        }
    }

    #[inline]
    pub fn extract_domain_pages_on_control(
        &mut self,
        destination: &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    ) -> bool {
        if destination.iter().any(Option::is_some)
            || self.domain_pages.iter().enumerate().any(|(index, pages)| {
                pages.as_ref().is_some_and(|pages| {
                    pages.index_for(self.candidate_root.root_id()) != Some(index)
                })
            })
        {
            return false;
        }
        for (from, to) in self.domain_pages.iter_mut().zip(destination) {
            *to = from.take();
            if let Some(pages) = to.as_ref() {
                pages.departed_callback();
            }
        }
        true
    }

    #[inline]
    pub fn drain_publication_custody_on_control(&mut self) -> bool {
        if self.terminal_disposal_pending {
            return false;
        }
        // Persistent held custody precedes any destructor. A failed legacy
        // destructor latches Pending, just like the outer callback carrier.
        // Candidate carriers only move into the exact root/slot association.
        for _ in 0..3 {
            // held return, deferred publication, and the one-slot input ring
            if self.held_retirement.is_none() {
                self.held_retirement = self
                    .deferred
                    .take()
                    .map(|deferred| match deferred {
                        DeferredPublication::Eligible(value) => {
                            ReturnedPublication::Eligible(value.reject_before_install())
                        }
                        DeferredPublication::Ordinary(value) => {
                            ReturnedPublication::Ordinary(value)
                        }
                    })
                    .or_else(|| match self.publications.pop().ok()? {
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        QueuedPublication::NativeEpoch { .. } => None,
                        QueuedPublication::Domain(pages) => {
                            Some(ReturnedPublication::Domain(pages))
                        }
                        QueuedPublication::Eligible(value) => {
                            Some(ReturnedPublication::Eligible(value.reject_before_install()))
                        }
                        QueuedPublication::Ordinary(value) => {
                            Some(ReturnedPublication::Ordinary(value))
                        }
                    });
            }
            if matches!(
                self.held_retirement.as_ref(),
                Some(ReturnedPublication::Ordinary(_))
            ) {
                if let Some(ReturnedPublication::Ordinary(publication)) =
                    self.held_retirement.as_mut()
                {
                    publication.release_streams_on_control(&self.candidate_root);
                }
                self.terminal_disposal_pending = true;
                drop(self.held_retirement.take());
                self.terminal_disposal_pending = false;
            } else if let Some(value) = self.held_retirement.take() {
                let refused = match value {
                    ReturnedPublication::Domain(pages) => {
                        if let Some(index) = pages.index_for(self.candidate_root.root_id())
                            && self.domain_pages[index].is_none()
                        {
                            self.domain_pages[index] = Some(pages);
                            None
                        } else {
                            Some(ReturnedPublication::Domain(pages))
                        }
                    }
                    ReturnedPublication::Eligible(value) => self
                        .candidate_root
                        .ingest_eligible(value)
                        .err()
                        .map(ReturnedPublication::Eligible),
                    // Handled above without holding any owner across destruction.
                    ReturnedPublication::Ordinary(value) => {
                        Some(ReturnedPublication::Ordinary(value))
                    }
                };
                if let Some(value) = refused {
                    self.held_retirement = Some(value);
                    return false;
                }
            }
        }
        true
    }

    #[inline]
    pub fn published_route_key(
        &self,
    ) -> Option<(u64, u64, Option<hex_engine::SessionClockAnchor>)> {
        self.published_route_key
    }

    #[inline]
    pub fn set_published_route_key(
        &mut self,
        key: Option<(u64, u64, Option<hex_engine::SessionClockAnchor>)>,
    ) {
        self.published_route_key = key;
    }

    #[inline]
    pub fn stream_pending_play(&self) -> Option<u64> {
        self.stream_pending_play
    }

    #[inline]
    pub fn stream_pending_play_mut(&mut self) -> &mut Option<u64> {
        &mut self.stream_pending_play
    }

    #[inline]
    pub fn take_stream_pending_play(&mut self) -> Option<u64> {
        self.stream_pending_play.take()
    }

    #[inline]
    pub fn set_stream_pending_play(&mut self, ticket: Option<u64>) {
        self.stream_pending_play = ticket;
    }

    #[inline]
    pub fn has_stream_outcomes(&self) -> bool {
        self.stream_outcome_count != 0
    }

    #[inline]
    pub fn try_push_stream_outcome(
        &mut self,
        ticket: u64,
        outcome: action_outcomes::Outcome,
    ) -> bool {
        let Some(slot) = self.stream_outcomes.get_mut(self.stream_outcome_count) else {
            return false;
        };
        *slot = Some((ticket, outcome));
        self.stream_outcome_count += 1;
        true
    }

    #[inline]
    pub fn drain_stream_outcomes(&mut self, mut visit: impl FnMut(u64, action_outcomes::Outcome)) {
        let count = std::mem::take(&mut self.stream_outcome_count);
        for index in 0..count {
            if let Some((ticket, outcome)) = self.stream_outcomes[index].take() {
                visit(ticket, outcome);
            }
        }
    }

    #[inline]
    pub fn transport_fade(&self) -> Option<&transport_fade::PendingFade> {
        self.transport_fade.as_ref()
    }

    #[inline]
    pub fn take_transport_fade(&mut self) -> Option<transport_fade::PendingFade> {
        self.transport_fade.take()
    }

    #[inline]
    pub fn set_transport_fade(&mut self, fade: Option<transport_fade::PendingFade>) {
        self.transport_fade = fade;
    }

    #[inline]
    pub fn yield_stream_successor_once(&self) -> bool {
        self.yield_stream_successor_once
    }

    #[inline]
    pub fn set_yield_stream_successor_once(&mut self, yield_once: bool) {
        self.yield_stream_successor_once = yield_once;
    }

    #[inline]
    pub fn current_quantum_pins(&self) -> Option<&crate::candidate_custody::QuantumPins> {
        self.current_quantum_pins.as_ref()
    }

    #[inline]
    pub fn set_current_quantum_pins(
        &mut self,
        pins: Option<crate::candidate_custody::QuantumPins>,
    ) {
        self.current_quantum_pins = pins;
    }

    #[inline]
    pub fn release_current_quantum_pins(&mut self) {
        if let Some(pins) = self.current_quantum_pins.take() {
            pins.release(&mut self.domain_pages);
        }
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    #[inline]
    pub fn device_insert_fade_pins(&self) -> Option<&crate::candidate_custody::QuantumPins> {
        self.device_insert_fade_pins.as_ref()
    }

    #[inline]
    pub fn release_device_insert_fade_pins(&mut self) {
        if let Some(pins) = self.device_insert_fade_pins.take() {
            pins.release(&mut self.domain_pages);
        }
    }

    #[inline]
    pub fn take_cold_device_fade(&mut self) -> Option<device_insert_consent::ColdDeviceFade> {
        self.cold_device_fade.take()
    }

    #[inline]
    pub fn set_cold_device_fade(&mut self, fade: Option<device_insert_consent::ColdDeviceFade>) {
        self.cold_device_fade = fade;
    }

    #[inline]
    pub fn stream_prefix(&self) -> u64 {
        self.stream_prefix
    }

    #[inline]
    pub fn advance_stream_prefix(&mut self, ticket: u64) {
        self.stream_prefix = self.stream_prefix.max(ticket);
    }

    #[inline]
    pub fn active_and_domain_pages_mut(
        &mut self,
    ) -> (
        Option<&mut ActivePublication>,
        &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    ) {
        (self.active.as_mut(), &mut self.domain_pages)
    }

    #[inline]
    pub fn active_slot_and_domain_pages_mut(
        &mut self,
    ) -> (
        &mut Option<ActivePublication>,
        &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    ) {
        (&mut self.active, &mut self.domain_pages)
    }

    #[inline]
    pub fn active_and_candidate_root_mut(
        &mut self,
    ) -> (
        Option<&mut ActivePublication>,
        &crate::candidate_custody::CandidateRoot,
    ) {
        (self.active.as_mut(), &self.candidate_root)
    }

    #[inline]
    pub fn deferred_and_domain_pages_mut(
        &mut self,
    ) -> (
        Option<&mut DeferredPublication>,
        &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
    ) {
        (self.deferred.as_mut(), &mut self.domain_pages)
    }

    #[inline]
    pub fn deferred_and_active_mut(
        &mut self,
    ) -> (Option<&mut DeferredPublication>, Option<&ActivePublication>) {
        (self.deferred.as_mut(), self.active.as_ref())
    }

    #[inline]
    pub fn stream_render_parts_mut(
        &mut self,
    ) -> (
        Option<&mut ActivePublication>,
        &mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
        bool,
        u64,
    ) {
        (
            self.active.as_mut(),
            &mut self.domain_pages,
            self.stream_pending_play.is_some(),
            self.stream_prefix,
        )
    }

    #[inline]
    pub fn stream_install_parts_mut(&mut self) -> StreamInstallParts<'_> {
        (
            self.deferred.as_mut(),
            self.active.as_mut(),
            &mut self.domain_pages,
            &self.candidate_root,
            self.stream_pending_play.is_some(),
            self.stream_prefix,
        )
    }

    #[inline]
    pub fn device_insert_parts_mut(&mut self) -> DeviceInsertParts<'_> {
        (
            self.active.as_mut(),
            &mut self.domain_pages,
            &mut self.cold_device_fade,
            &mut self.device_insert_fade_pins,
            self.stream_prefix,
        )
    }
}
