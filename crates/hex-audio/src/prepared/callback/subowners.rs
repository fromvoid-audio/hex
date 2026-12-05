//! Encapsulated sub-owners for [`super::Callback`]:
//! - [`PublicationCustody`]: active/deferred publication slots, retirement rings, stream pins & fades.
//! - [`NativePluginBank`]: native endpoint banks, output transport, and parameter/editor delivery.
//! - [`CaptureAndPreview`]: sample preview/recording, rolling recorder, monitor, gain/MIDI/spectrum capture, audition.
//! - [`TransportAndDiagnostics`]: commands, status, clock, fault latches, diagnostics, wave pool.
//! - [`CallbackTestHooks`]: test-only barriers and instrumentation hooks (`#[cfg(test)]`).
use crate::prepared::*;

pub type DomainPages = [Option<crate::candidate_custody::DomainEnvelope>; 2];
pub type StreamInstallParts<'a> = (
    Option<&'a mut DeferredPublication>,
    Option<&'a mut ActivePublication>,
    &'a mut DomainPages,
    &'a crate::candidate_custody::CandidateRoot,
    bool,
    u64,
);
pub type DeviceInsertParts<'a> = (
    Option<&'a mut ActivePublication>,
    &'a mut DomainPages,
    &'a mut Option<device_insert_consent::ColdDeviceFade>,
    &'a mut Option<crate::candidate_custody::QuantumPins>,
    u64,
);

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
    pub(super) fn new(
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

    #[inline]
    pub fn return_publication(&mut self, publication: ReturnedPublication) {
        if let ReturnedPublication::Domain(pages) = &publication {
            pages.departed_callback();
        }
        if let Err(PushError::Full(publication)) = self.retired.push(publication) {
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
        for _ in 0..2 {
            // one existing held return plus the one-slot input ring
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

pub(in crate::prepared) struct NativePluginBank {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_monitor_host_frames: Option<usize>,
    plugin_callback_quantum: Option<u16>,
    output_transport: Option<Box<hex_plugin_host::transport::Callback>>,
    output_transport_cancelled: bool,
    transport_setup_open: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_endpoint_loans: Consumer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_endpoint_returns: Producer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    held_native_return: Option<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    paused_notes: input_monitor::Callback,
    native_parameter_input: Box<crate::native_parameter_input::Callback>,
    foreign_parameter_delivery: crate::foreign_parameter_delivery::Callback,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    foreign_editor_delivery: crate::foreign_parameter_delivery::editor::Callback,
}

impl NativePluginBank {
    pub(super) fn new(
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] native_endpoint_loans: Consumer<
            crate::candidate_custody::NativeEndpointEnvelope,
        >,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] native_endpoint_returns: Producer<
            crate::candidate_custody::NativeEndpointEnvelope,
        >,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        paused_notes: input_monitor::Callback,
        native_parameter_input: Box<crate::native_parameter_input::Callback>,
        foreign_parameter_delivery: crate::foreign_parameter_delivery::Callback,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        foreign_editor_delivery: crate::foreign_parameter_delivery::editor::Callback,
    ) -> Result<Self, Invalid> {
        Ok(Self {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_sources: crate::candidate_custody::NativeEndpointBank::new().map_err(Invalid)?,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_native_sources: crate::candidate_custody::NativeEndpointBank::new()
                .map_err(Invalid)?,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_monitor_host_frames: None,
            plugin_callback_quantum: None,
            output_transport: None,
            output_transport_cancelled: false,
            transport_setup_open: true,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_endpoint_loans,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            native_endpoint_returns,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            held_native_return: None,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            paused_notes,
            native_parameter_input,
            foreign_parameter_delivery,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            foreign_editor_delivery,
        })
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_sources(&self) -> &crate::candidate_custody::NativeEndpointBank {
        &self.native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_sources_mut(&mut self) -> &mut crate::candidate_custody::NativeEndpointBank {
        &mut self.native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_native_sources(&self) -> &crate::candidate_custody::NativeEndpointBank {
        &self.paused_native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_native_sources_mut(
        &mut self,
    ) -> &mut crate::candidate_custody::NativeEndpointBank {
        &mut self.paused_native_sources
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn set_paused_monitor_host_frames(&mut self, frames: Option<usize>) {
        self.paused_monitor_host_frames = frames;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_monitor_sources_mut(
        &mut self,
    ) -> Option<(&mut crate::candidate_custody::NativeEndpointBank, usize)> {
        self.paused_monitor_host_frames
            .map(|frames| (&mut self.paused_native_sources, frames))
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_note_render_parts_mut(
        &mut self,
    ) -> (
        &mut input_monitor::Callback,
        &mut crate::candidate_custody::NativeEndpointBank,
        &mut crate::candidate_custody::NativeEndpointBank,
        Option<usize>,
    ) {
        (
            &mut self.paused_notes,
            &mut self.native_sources,
            &mut self.paused_native_sources,
            self.paused_monitor_host_frames,
        )
    }

    #[inline]
    pub fn plugin_callback_quantum(&self) -> Option<u16> {
        self.plugin_callback_quantum
    }

    #[inline]
    pub fn set_plugin_callback_quantum(&mut self, quantum: Option<u16>) {
        self.plugin_callback_quantum = quantum;
    }

    #[inline]
    pub fn output_transport(&self) -> Option<&hex_plugin_host::transport::Callback> {
        self.output_transport.as_deref()
    }

    #[inline]
    pub fn output_transport_mut(&mut self) -> Option<&mut hex_plugin_host::transport::Callback> {
        self.output_transport.as_deref_mut()
    }

    #[inline]
    pub fn set_output_transport(
        &mut self,
        transport: Option<Box<hex_plugin_host::transport::Callback>>,
    ) {
        self.output_transport = transport;
    }

    #[inline]
    pub fn output_transport_cancelled(&self) -> bool {
        self.output_transport_cancelled
    }

    #[inline]
    pub fn revoke_forwarded_output_transport(&mut self) {
        if let Some(transport) = self.output_transport.as_mut() {
            transport.revoke();
            self.output_transport_cancelled = true;
        }
    }

    #[inline]
    pub fn transport_setup_open(&self) -> bool {
        self.transport_setup_open
    }

    #[inline]
    pub fn set_transport_setup_open(&mut self, open: bool) {
        self.transport_setup_open = open;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn pop_native_endpoint_loan(
        &mut self,
    ) -> Option<crate::candidate_custody::NativeEndpointEnvelope> {
        self.native_endpoint_loans.pop().ok()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn take_next_native_endpoint_for_drain(
        &mut self,
    ) -> Option<crate::candidate_custody::NativeEndpointEnvelope> {
        self.held_native_return
            .take()
            .or_else(|| self.native_endpoint_loans.pop().ok())
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn set_held_native_return(
        &mut self,
        endpoint: Option<crate::candidate_custody::NativeEndpointEnvelope>,
    ) {
        self.held_native_return = endpoint;
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn return_native_endpoint(
        &mut self,
        endpoint: crate::candidate_custody::NativeEndpointEnvelope,
    ) {
        if let Err(rtrb::PushError::Full(endpoint)) = self.native_endpoint_returns.push(endpoint) {
            self.held_native_return = Some(endpoint);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn flush_held_native_return(&mut self) {
        if let Some(endpoint) = self.held_native_return.take() {
            self.return_native_endpoint(endpoint);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn can_return_native_endpoint(&self) -> bool {
        self.held_native_return.is_none() && !self.native_endpoint_returns.is_full()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn native_endpoints_drained(&self) -> bool {
        self.native_endpoint_loans.is_empty() && self.held_native_return.is_none()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_notes(&self) -> &input_monitor::Callback {
        &self.paused_notes
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn paused_notes_mut(&mut self) -> &mut input_monitor::Callback {
        &mut self.paused_notes
    }

    #[inline]
    pub fn native_parameter_input(&self) -> &crate::native_parameter_input::Callback {
        &self.native_parameter_input
    }

    #[inline]
    pub fn native_parameter_input_mut(&mut self) -> &mut crate::native_parameter_input::Callback {
        &mut self.native_parameter_input
    }

    #[inline]
    pub fn foreign_parameter_delivery(&self) -> &crate::foreign_parameter_delivery::Callback {
        &self.foreign_parameter_delivery
    }

    #[inline]
    pub fn foreign_parameter_delivery_mut(
        &mut self,
    ) -> &mut crate::foreign_parameter_delivery::Callback {
        &mut self.foreign_parameter_delivery
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn foreign_editor_delivery(&self) -> &crate::foreign_parameter_delivery::editor::Callback {
        &self.foreign_editor_delivery
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[inline]
    pub fn foreign_editor_delivery_mut(
        &mut self,
    ) -> &mut crate::foreign_parameter_delivery::editor::Callback {
        &mut self.foreign_editor_delivery
    }
}

pub(super) struct CaptureAndPreviewInit {
    pub(super) sample_preview: crate::sample_preview::Callback,
    pub(super) sample_recording: crate::sample_recording::Callback,
    pub(super) rolling_recorder: crate::rolling_recorder::Callback,
    pub(super) input_monitor: input_monitor::Callback,
    pub(super) gain_recording: crate::gain_recording::Callback,
    pub(super) midi_recording: crate::midi_recording::Callback,
    pub(super) spectrum_target: spectrum_target::SpectrumTargetCallback,
    pub(super) spectrum_capture: Option<SpectrumCapture>,
    pub(super) processor_audition: processor_audition::ProcessorAuditionTargetCallback,
}

pub(super) struct CaptureRenderParts<'a> {
    pub(super) sample_recording: &'a mut crate::sample_recording::Callback,
    pub(super) input_monitor: &'a mut input_monitor::Callback,
    pub(super) rolling_recorder: &'a mut crate::rolling_recorder::Callback,
    pub(super) spectrum_stages: &'a mut SpectrumStages,
    pub(super) spectrum_target: &'a spectrum_target::SpectrumTargetCallback,
    pub(super) spectrum_capture: &'a mut Option<SpectrumCapture>,
}

pub(in crate::prepared) struct CaptureAndPreview {
    sample_preview: crate::sample_preview::Callback,
    sample_recording: crate::sample_recording::Callback,
    rolling_recorder: crate::rolling_recorder::Callback,
    input_monitor: input_monitor::Callback,
    gain_recording: crate::gain_recording::Callback,
    midi_recording: crate::midi_recording::Callback,
    spectrum_target: spectrum_target::SpectrumTargetCallback,
    spectrum_capture: Option<SpectrumCapture>,
    spectrum_stages: SpectrumStages,
    processor_audition: processor_audition::ProcessorAuditionTargetCallback,
    processor_audition_lease: Option<processor_audition::ProcessorAuditionTarget>,
    processor_audition_rejected_epoch: u64,
}

impl CaptureAndPreview {
    pub(super) fn new(init: CaptureAndPreviewInit) -> Result<Self, Invalid> {
        Ok(Self {
            sample_preview: init.sample_preview,
            sample_recording: init.sample_recording,
            rolling_recorder: init.rolling_recorder,
            input_monitor: init.input_monitor,
            gain_recording: init.gain_recording,
            midi_recording: init.midi_recording,
            spectrum_target: init.spectrum_target,
            spectrum_capture: init.spectrum_capture,
            spectrum_stages: SpectrumStages::new()?,
            processor_audition: init.processor_audition,
            processor_audition_lease: None,
            processor_audition_rejected_epoch: 0,
        })
    }

    #[inline]
    pub fn sample_preview(&self) -> &crate::sample_preview::Callback {
        &self.sample_preview
    }

    #[inline]
    pub fn sample_preview_mut(&mut self) -> &mut crate::sample_preview::Callback {
        &mut self.sample_preview
    }

    #[inline]
    pub fn sample_recording(&self) -> &crate::sample_recording::Callback {
        &self.sample_recording
    }

    #[inline]
    pub fn sample_recording_mut(&mut self) -> &mut crate::sample_recording::Callback {
        &mut self.sample_recording
    }

    #[inline]
    pub fn rolling_recorder(&self) -> &crate::rolling_recorder::Callback {
        &self.rolling_recorder
    }

    #[inline]
    pub fn rolling_recorder_mut(&mut self) -> &mut crate::rolling_recorder::Callback {
        &mut self.rolling_recorder
    }

    #[inline]
    pub fn input_monitor(&self) -> &input_monitor::Callback {
        &self.input_monitor
    }

    #[inline]
    pub fn input_monitor_mut(&mut self) -> &mut input_monitor::Callback {
        &mut self.input_monitor
    }

    #[inline]
    pub fn gain_recording(&self) -> &crate::gain_recording::Callback {
        &self.gain_recording
    }

    #[inline]
    pub fn gain_recording_mut(&mut self) -> &mut crate::gain_recording::Callback {
        &mut self.gain_recording
    }

    #[inline]
    pub fn midi_recording(&self) -> &crate::midi_recording::Callback {
        &self.midi_recording
    }

    #[inline]
    pub fn midi_recording_mut(&mut self) -> &mut crate::midi_recording::Callback {
        &mut self.midi_recording
    }

    #[inline]
    pub fn spectrum_target(&self) -> &spectrum_target::SpectrumTargetCallback {
        &self.spectrum_target
    }

    #[inline]
    pub fn spectrum_target_mut(&mut self) -> &mut spectrum_target::SpectrumTargetCallback {
        &mut self.spectrum_target
    }

    #[inline]
    pub fn spectrum_capture(&self) -> Option<&SpectrumCapture> {
        self.spectrum_capture.as_ref()
    }

    #[inline]
    pub fn spectrum_capture_mut(&mut self) -> Option<&mut SpectrumCapture> {
        self.spectrum_capture.as_mut()
    }

    #[inline]
    pub fn spectrum_stages(&self) -> &SpectrumStages {
        &self.spectrum_stages
    }

    #[inline]
    pub fn spectrum_parts_mut(
        &mut self,
    ) -> (
        &mut SpectrumStages,
        &spectrum_target::SpectrumTargetCallback,
        &mut Option<SpectrumCapture>,
    ) {
        (
            &mut self.spectrum_stages,
            &self.spectrum_target,
            &mut self.spectrum_capture,
        )
    }

    #[inline]
    pub(super) fn render_parts_mut(&mut self) -> CaptureRenderParts<'_> {
        CaptureRenderParts {
            sample_recording: &mut self.sample_recording,
            input_monitor: &mut self.input_monitor,
            rolling_recorder: &mut self.rolling_recorder,
            spectrum_stages: &mut self.spectrum_stages,
            spectrum_target: &self.spectrum_target,
            spectrum_capture: &mut self.spectrum_capture,
        }
    }

    #[inline]
    pub fn processor_audition(&self) -> &processor_audition::ProcessorAuditionTargetCallback {
        &self.processor_audition
    }

    #[inline]
    pub fn processor_audition_mut(
        &mut self,
    ) -> &mut processor_audition::ProcessorAuditionTargetCallback {
        &mut self.processor_audition
    }

    #[inline]
    pub fn processor_audition_lease(&self) -> Option<processor_audition::ProcessorAuditionTarget> {
        self.processor_audition_lease
    }

    #[inline]
    pub fn set_processor_audition_lease(
        &mut self,
        lease: Option<processor_audition::ProcessorAuditionTarget>,
    ) {
        self.processor_audition_lease = lease;
    }

    #[inline]
    pub fn processor_audition_rejected_epoch(&self) -> u64 {
        self.processor_audition_rejected_epoch
    }

    #[inline]
    pub fn clear_processor_audition_lease(&mut self) {
        self.processor_audition_lease = None;
        self.processor_audition_rejected_epoch = 0;
    }

    #[inline]
    pub fn reject_processor_audition(&mut self, epoch: u64) {
        self.processor_audition.reject_current(epoch);
        self.processor_audition_rejected_epoch = epoch;
        self.processor_audition_lease = None;
    }
}

pub(in crate::prepared) struct TransportAndDiagnostics {
    host_callback_entry: Option<Instant>,
    diagnostics: audio_diagnostics::TraceWriter,
    action_writer: Option<action_outcomes::Writer>,
    commands: Consumer<QueuedCommand>,
    status: Arc<Status>,
    audible_clock: audible_clock::AudibleClock,
    recovery_position_frozen: bool,
    recovery_seek_pending: Option<u64>,
    device_fault_stopped: bool,
    device_fault_fenced_in_block: bool,
    rate: u32,
    route_transitions: route_transitions::RouteTransitionCallback,
    wave_pool: Option<crate::worker_pool::AudioWorkerPool>,
}

impl TransportAndDiagnostics {
    pub(super) fn new(
        diagnostics: audio_diagnostics::TraceWriter,
        commands: Consumer<QueuedCommand>,
        status: Arc<Status>,
        rate: u32,
        route_transitions: route_transitions::RouteTransitionCallback,
    ) -> Self {
        Self {
            host_callback_entry: None,
            diagnostics,
            action_writer: None,
            commands,
            status,
            audible_clock: audible_clock::AudibleClock::new(),
            recovery_position_frozen: false,
            recovery_seek_pending: None,
            device_fault_stopped: false,
            device_fault_fenced_in_block: false,
            rate,
            route_transitions,
            wave_pool: None,
        }
    }

    #[inline]
    pub fn host_callback_entry(&self) -> Option<Instant> {
        self.host_callback_entry
    }

    #[inline]
    pub fn replace_host_callback_entry(&mut self, entry: Instant) -> Option<Instant> {
        self.host_callback_entry.replace(entry)
    }

    #[inline]
    pub fn set_host_callback_entry(&mut self, entry: Option<Instant>) {
        self.host_callback_entry = entry;
    }

    #[inline]
    pub fn push_diagnostic(&mut self, event: AudioDiagnosticEvent) {
        self.diagnostics
            .push(event, &self.status.diagnostics_dropped);
    }

    #[inline]
    pub fn action_writer(&self) -> Option<&action_outcomes::Writer> {
        self.action_writer.as_ref()
    }

    #[inline]
    pub fn action_writer_mut(&mut self) -> Option<&mut action_outcomes::Writer> {
        self.action_writer.as_mut()
    }

    #[inline]
    pub fn take_action_writer(&mut self) -> Option<action_outcomes::Writer> {
        self.action_writer.take()
    }

    #[inline]
    pub fn set_action_writer(&mut self, writer: Option<action_outcomes::Writer>) {
        self.action_writer = writer;
    }

    #[inline]
    pub fn commands(&self) -> &Consumer<QueuedCommand> {
        &self.commands
    }

    #[inline]
    pub fn commands_mut(&mut self) -> &mut Consumer<QueuedCommand> {
        &mut self.commands
    }

    #[inline]
    pub fn status(&self) -> &Arc<Status> {
        &self.status
    }

    #[inline]
    pub fn audible_clock(&self) -> &audible_clock::AudibleClock {
        &self.audible_clock
    }

    #[inline]
    pub fn audible_clock_mut(&mut self) -> &mut audible_clock::AudibleClock {
        &mut self.audible_clock
    }

    #[inline]
    pub fn recovery_position_frozen(&self) -> bool {
        self.recovery_position_frozen
    }

    #[inline]
    pub fn set_recovery_position_frozen(&mut self, frozen: bool) {
        self.recovery_position_frozen = frozen;
    }

    #[inline]
    pub fn recovery_seek_pending(&self) -> Option<u64> {
        self.recovery_seek_pending
    }

    #[inline]
    pub fn set_recovery_seek_pending(&mut self, pending: Option<u64>) {
        self.recovery_seek_pending = pending;
    }

    #[inline]
    pub fn device_fault_stopped(&self) -> bool {
        self.device_fault_stopped
    }

    #[inline]
    pub fn set_device_fault_stopped(&mut self, stopped: bool) {
        self.device_fault_stopped = stopped;
    }

    #[inline]
    pub fn device_fault_fenced_in_block(&self) -> bool {
        self.device_fault_fenced_in_block
    }

    #[inline]
    pub fn set_device_fault_fenced_in_block(&mut self, fenced: bool) {
        self.device_fault_fenced_in_block = fenced;
    }

    #[inline]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    #[inline]
    pub fn route_transitions(&self) -> &route_transitions::RouteTransitionCallback {
        &self.route_transitions
    }

    #[inline]
    pub fn status_and_route_transitions_mut(
        &mut self,
    ) -> (
        &Arc<Status>,
        &mut route_transitions::RouteTransitionCallback,
    ) {
        (&self.status, &mut self.route_transitions)
    }

    #[cfg(test)]
    #[inline]
    pub fn wave_pool(&self) -> Option<&crate::worker_pool::AudioWorkerPool> {
        self.wave_pool.as_ref()
    }

    #[inline]
    pub fn wave_pool_mut(&mut self) -> &mut Option<crate::worker_pool::AudioWorkerPool> {
        &mut self.wave_pool
    }

    #[inline]
    pub fn set_wave_pool(&mut self, pool: Option<crate::worker_pool::AudioWorkerPool>) {
        self.wave_pool = pool;
    }
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::prepared) struct CallbackTestHooks {
    pub(in crate::prepared) route_slot_visits: usize,
    pub(in crate::prepared) test_transient_handoff_refusals: usize,
    #[cfg(feature = "allocation-probe")]
    pub(in crate::prepared) test_eligible_transfer_allowance: Option<usize>,
    pub(in crate::prepared) test_after_fresh_fence_validation:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_fresh_runtime_apply:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_fresh_runtime_apply_decision:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_spectrum_target_boundary:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_action_outcome_status:
        Option<std::sync::Arc<std::sync::Barrier>>,
}
