//! Audio-thread callback native source endpoint installation, epoch return, and input fences.
use super::*;

/// Bounded observation of the exact paired input and endpoint return signal.
/// This grants no graph or publication authority; the caller must additionally
/// validate the source, candidate, transport and actual native custody.
pub(in super::super) struct NativeParameterInputFence<'a> {
    input: hex_plugin_host::transport::ParameterInputFence<'a>,
    endpoint: crate::candidate_custody::EndpointReturnFence<'a>,
    closing: &'a std::sync::atomic::AtomicBool,
}
impl NativeParameterInputFence<'_> {
    pub(in super::super) fn is_live(&self) -> bool {
        self.input.is_live() && self.endpoint.is_live() && !self.closing.load(Acquire)
    }
    /// Order one decision before source revocation, endpoint return, and output
    /// shutdown. The later atomic decisions are sticky with respect to the
    /// first decision; the caller must still authenticate and commit its graph.
    pub(in super::super) fn try_order_before_revocation(&mut self) -> bool {
        self.input.try_order_before_revocation()
            && self.endpoint.try_order_before_return()
            && self
                .closing
                .compare_exchange(false, false, AcqRel, Acquire)
                .is_ok()
    }
}

pub(in super::super) fn reserve_parameter_observation<'a>(
    sources: &'a crate::candidate_custody::NativeEndpointBank,
    status: &'a Status,
    binding: Binding,
    source: &hex_plugin_host::transport::ParameterInputSource,
) -> Option<NativeParameterInputFence<'a>> {
    if status.closing.load(Acquire) {
        return None;
    }
    let (input, endpoint) = sources.reserve_observed_parameter_input(binding, source)?;
    let fence = NativeParameterInputFence {
        input,
        endpoint,
        closing: &status.closing,
    };
    fence.is_live().then_some(fence)
}

impl Callback {
    pub(in super::super) fn install_native_source_endpoint(
        &mut self,
        endpoint: crate::candidate_custody::NativeEndpointEnvelope,
    ) -> Result<(), crate::candidate_custody::NativeEndpointEnvelope> {
        let bank = if let Some(source) = endpoint.paused_source() {
            if self.transport.status().paused_input_source() != Some(source) {
                return Err(endpoint);
            }
            self.plugins.paused_native_sources_mut()
        } else {
            self.plugins.native_sources_mut()
        };
        bank.install(self.custody.candidate_root().root_id(), endpoint)
    }

    #[cfg(feature = "allocation-probe")]
    pub(crate) fn native_root_for_control_fixture(
        &self,
    ) -> crate::candidate_custody::CandidateRoot {
        self.custody.candidate_root().clone()
    }
    /// Read-only headless control query, outside rendering/allocation probes.
    /// This grants no readiness, endpoint loan, graph admission or native ACK.
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn native_workers_idle_on_control(&self) -> Option<bool> {
        Some(
            self.plugins
                .native_sources()
                .workers_idle_on_control(self.custody.candidate_root())?
                && self
                    .plugins
                    .paused_native_sources()
                    .workers_idle_on_control(self.custody.candidate_root())?,
        )
    }
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn native_worker_phase_for_test(&self) -> Option<usize> {
        self.plugins.native_sources().single_worker_phase_for_test()
    }
    /// Source-specific diagnostic only, outside callback measurement. Absence
    /// means healthy or unknown; it grants no readiness or source authority.
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn native_source_fault_for_test(
        &self,
        binding: Binding,
    ) -> Option<hex_plugin_host::transport::Fault> {
        self.plugins.native_sources().test_transport_fault(binding)
    }
    pub(in super::super) fn current_native_epoch_fence_source(&self) -> Option<AppliedAudioSource> {
        if !self
            .transport
            .status()
            .sampler_edit
            .ordinary_native_epoch_active()
        {
            return self.current_native_epoch_source();
        }
        let active = self
            .custody
            .active()
            .and_then(ActivePublication::ordinary)?;
        active.source_context.map(|context| AppliedAudioSource {
            context,
            audio_revision: active.revision,
            output_identity: self.custody.candidate_root().root_id(),
        })
    }
    pub(in super::super) fn current_native_epoch_source(&self) -> Option<AppliedAudioSource> {
        match self.custody.active()? {
            ActivePublication::Eligible(active) => active.applied_audio_source(),
            ActivePublication::Ordinary(active)
                if self
                    .plugins
                    .native_sources()
                    .ordinary_runtime_requires_sources() =>
            {
                active.source_context.map(|context| AppliedAudioSource {
                    context,
                    audio_revision: active.revision,
                    output_identity: self.custody.candidate_root().root_id(),
                })
            }
            _ => None,
        }
    }
    pub(in super::super) fn return_native_epoch_runtime(
        &mut self,
        target: NativeEpochRuntimeTarget,
        fence: StoppedEditFence,
    ) {
        let target = match target {
            NativeEpochRuntimeTarget::Constructor(target) => target,
            NativeEpochRuntimeTarget::Ordinary(source) => {
                self.return_ordinary_native_epoch_runtime(source, fence);
                return;
            }
        };
        let Some(ActivePublication::Eligible(active)) = self.custody.active() else {
            return;
        };
        let Some(source) = active.applied_audio_source() else {
            return;
        };
        if self
            .transport
            .status()
            .sampler_edit
            .native_epoch_context(fence)
            .is_none()
            || !active.matches_native_epoch_target(&target)
            || !self
                .transport
                .status()
                .sampler_edit
                .matches_source(fence, source)
            || active
                .runtime()
                .and_then(|runtime| runtime.status())
                .is_none_or(|s| s.playing)
            || !self.plugins.native_sources().has_endpoints()
        {
            return;
        }
        // begin_block reserved return capacity before popping this scalar
        // request. Only fixed moves occur; all original destruction is control.
        self.cancel_active_stream_action();
        if let Some(ActivePublication::Eligible(mut active)) = self.custody.take_active() {
            active.clear_stream_roles(self.custody.domain_pages_mut());
            self.plugins.native_sources_mut().request_epoch_return();
            self.return_requested_native_sources();
            self.return_publication(ReturnedPublication::Eligible(
                active.return_stopped_native_epoch(),
            ));
            self.transport.status().applied_source.publish(None);
            self.publish_active_routes(true);
            self.publish_transport();
        }
    }
    fn return_ordinary_native_epoch_runtime(
        &mut self,
        source: AppliedAudioSource,
        fence: StoppedEditFence,
    ) {
        if !self
            .transport
            .status()
            .sampler_edit
            .matches_source(fence, source)
            || self
                .transport
                .status()
                .sampler_edit
                .native_epoch_context(fence)
                .is_none()
            || !self.plugins.native_sources().has_endpoints()
        {
            return;
        }
        if self.custody.active().is_none() {
            if self.transport.status().applied_revision.load(Acquire) == source.audio_revision
                && !self.transport.status().publication_pending.load(Acquire)
            {
                self.plugins
                    .native_sources_mut()
                    .refresh_runtime_requirements(None);
                self.plugins.native_sources_mut().request_epoch_return();
                self.return_requested_native_sources();
            }
            return;
        }
        if self.current_native_epoch_fence_source() != Some(source)
            || self
                .custody
                .active()
                .and_then(ActivePublication::ordinary)
                .is_none_or(|active| active.playback.playing())
        {
            return;
        }
        self.cancel_active_stream_action();
        if let Some(ActivePublication::Ordinary(mut active)) = self.custody.take_active() {
            if let Some(mut streams) = active.stream_view() {
                streams.clear_stream_roles(self.custody.domain_pages_mut());
            }
            self.plugins
                .native_sources_mut()
                .refresh_runtime_requirements(None);
            self.plugins.native_sources_mut().request_epoch_return();
            self.return_requested_native_sources();
            self.return_graph(active);
            self.transport
                .status()
                .returned_ordinary_source
                .publish(Some(source));
            self.transport.status().applied_source.publish(None);
            self.publish_active_routes(true);
            self.publish_transport();
        }
    }
    pub(in super::super) fn return_native_endpoint(
        &mut self,
        endpoint: crate::candidate_custody::NativeEndpointEnvelope,
    ) {
        self.plugins.return_native_endpoint(endpoint);
    }
    pub(in super::super) fn flush_held_native_return(&mut self) {
        self.plugins.flush_held_native_return();
    }
    pub(in super::super) fn drain_native_endpoint_loans(&mut self, closing: bool) {
        self.flush_held_native_return();
        for _ in 0..NATIVE_ENDPOINT_QUEUE_CAPACITY {
            if !self.plugins.can_return_native_endpoint() {
                return;
            }
            let Some(endpoint) = self.plugins.pop_native_endpoint_loan() else {
                return;
            };
            if closing {
                self.return_native_endpoint(endpoint);
            } else if let Err(endpoint) = self.install_native_source_endpoint(endpoint) {
                self.return_native_endpoint(endpoint);
            }
        }
    }
    pub(in super::super) fn return_requested_native_sources(&mut self) {
        self.flush_held_native_return();
        // A request stays set until its endpoint returns. A request arriving
        // after this poll will be observed at the next callback boundary.
        if !self.plugins.native_sources().has_requested_return()
            && !self.plugins.paused_native_sources().has_requested_return()
        {
            return;
        }
        let paused_endpoints = self.plugins.paused_native_sources().has_endpoints();
        for index in 0..hex_lattice::MAX_STATEFUL_PROCESSORS {
            if !self.plugins.can_return_native_endpoint() {
                return;
            }
            let Some(endpoint) = self
                .plugins
                .native_sources_mut()
                .take_requested(index)
                .or_else(|| {
                    paused_endpoints
                        .then(|| {
                            self.plugins
                                .paused_native_sources_mut()
                                .take_requested(index)
                        })
                        .flatten()
                })
            else {
                continue;
            };
            self.return_native_endpoint(endpoint);
        }
    }
    pub(crate) fn has_native_source_endpoints(&self) -> bool {
        self.plugins.native_sources().has_endpoints()
            || self.plugins.paused_native_sources().has_endpoints()
    }
    pub(crate) fn extract_native_source_endpoints_on_control(
        &mut self,
        destination: &mut [Option<crate::candidate_custody::NativeEndpointEnvelope>;
                 hex_lattice::MAX_STATEFUL_PROCESSORS],
    ) -> bool {
        let root = self.custody.candidate_root().root_id();
        self.plugins.native_sources_mut().extract(root, destination)
            && self
                .plugins
                .paused_native_sources_mut()
                .extract(root, destination)
    }
}

crate::include_vst3_sdk_tests! {
    impl Callback {
        /// Borrow the installed original endpoint's input observation without
        /// waiting, allocation, or ownership transfer. This is not graph, source,
        /// transport, state, or publication authority; callers must validate each.
        #[cfg(all(test, feature = "allocation-probe"))]
        pub(in super::super) fn reserve_native_parameter_input_observation(
            &self,
            binding: Binding,
            source: &hex_plugin_host::transport::ParameterInputSource,
        ) -> Option<NativeParameterInputFence<'_>> {
            reserve_parameter_observation(
                self.plugins.native_sources(),
                self.transport.status(),
                binding,
                source,
            )
        }
    }
}
