//! Host-callback lifecycle, aligned dry-history delay, and test construction
//! helpers for [`NativeEffectCallback`].
use super::*;

impl NativeEffectCallback {
    pub fn binding(&self) -> Binding {
        self.inner.configuration.binding
    }

    pub fn identity(&self) -> ProcessorInstanceIdentity {
        self.inner.configuration.identity
    }

    /// The enclosing endpoint bank has verified this callback is quiescent and
    /// healthy. Copy only the aligned PCM after the full fade was accepted.
    pub(crate) fn settled_main_pass_delay(
        &self,
        frames: u32,
    ) -> Result<Option<hex_lattice::MainPassDelay>, DeviceContractError> {
        if self.identity().owner() != ProcessorChainOwner::Main
            || self.inner.dry.len() != frames as usize
        {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        if !self.inner.bypass.settled_at_dry() {
            return Ok(None);
        }
        hex_lattice::MainPassDelay::copy_committed_ring(&self.inner.dry, self.inner.dry_cursor)
            .map(Some)
            .ok_or(DeviceContractError::ForeignProcessingUnavailable)
    }

    pub(super) fn settled_route_pass(
        &self,
        identity: ProcessorInstanceIdentity,
        frames: u32,
        frame: u64,
    ) -> Result<Option<CommittedDry<'_>>, DeviceContractError> {
        if self.identity() != identity
            || !matches!(
                identity.owner(),
                ProcessorChainOwner::Return(_) | ProcessorChainOwner::Track(_)
            )
            || self.inner.dry.len() != frames as usize
            || self.inner.dry_cursor >= self.inner.dry.len()
        {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        if !self.inner.bypass.settled_at_dry() {
            return Ok(None);
        }
        if self
            .inner
            .return_bypass_frame
            .map(std::num::NonZeroU64::get)
            == Some(frame)
            && !self.inner.concealed_output
        {
            let (newest, oldest) = self.inner.dry.split_at(self.inner.dry_cursor);
            Ok(Some((oldest, newest)))
        } else {
            Err(DeviceContractError::ForeignProcessingUnavailable)
        }
    }

    pub fn matches_worker(&self, worker: &NativeWorker) -> bool {
        self.inner.transport.matches_worker(worker)
    }

    /// Reserve an observation only on its constructor-paired endpoint. This
    /// is not graph, state, transport or publication authorization.
    pub(crate) fn reserve_observed_parameter_input(
        &self,
        source: &hex_plugin_host::transport::ParameterInputSource,
    ) -> Option<hex_plugin_host::transport::ParameterInputFence<'_>> {
        self.inner
            .transport
            .reserve_observed_parameter_input(source)
    }

    /// Bound one actual complete host callback before the engine stages any
    /// segments. A chunk/subsegment length is not the physical callback extent.
    pub fn begin_host_callback(&mut self, frames: usize) -> Result<(), Fault> {
        self.inner.transport.begin_physical_callback(frames)?;
        self.inner.concealed_output = false;
        self.inner.output_events.begin_callback();
        self.inner.tail.begin();
        Ok(())
    }

    /// Only after complete final host-format acceptance. Engine success alone
    /// must not dispatch copied input; refusal revokes instead of retry/replay.
    pub fn finish_host_callback(&mut self, accepted: bool) -> Result<(), Fault> {
        let published_at_ns = accepted
            .then(|| self.inner.callback_clock.try_now_ns())
            .flatten();
        self.inner
            .transport
            .finish_with_publish_timestamp(accepted, published_at_ns)?;
        self.inner.tail.commit();
        Ok(())
    }

    /// Consume the exact operation and input clock from this accepted endpoint
    /// callback. This is still before the mix's recording/delivery decision.
    pub(crate) fn take_accepted_editor_quantum(
        &mut self,
    ) -> Option<hex_plugin_host::transport::AcceptedEditorQuantum> {
        self.inner.transport.take_accepted_editor_quantum()
    }

    pub fn take_accepted_manual_parameter(&mut self) -> Option<AcceptedManualParameter> {
        self.inner.transport.take_accepted_manual_parameter()
    }

    pub(crate) fn end_staging_at_rendered_prefix(&mut self, frame: usize) {
        self.inner.transport.end_staging_at_rendered_prefix(frame);
    }

    /// This original live epoch has accepted enough consecutive zero input to
    /// drain its source-reported tail and fixed processor/bridge latency. New
    /// staged input invalidates the view; speculative zeros cannot establish it.
    /// Infinite reports and revoked epochs return false. This is neither graph
    /// admission nor authority to drop/return an endpoint on the callback lane.
    pub fn reported_tail_is_drained(&self) -> bool {
        // Silence at an instrument's audio input says nothing about held MIDI
        // notes. Only the graph's future note owner can prove its release.
        !self.inner.configuration.prepared.is_instrument_profile()
            && !self.inner.transport.is_revoked()
            && self.inner.tail.drained()
    }

    #[cfg(feature = "allocation-probe")]
    pub(crate) fn transport_fault_for_test(&self) -> Option<Fault> {
        self.inner.transport.fault()
    }

    crate::include_vst3_sdk_tests! {
        pub(crate) fn pending_requests_for_test(&self) -> usize {
            self.inner.transport.pending_requests_for_test()
        }
    }

    /// Contained placeholder for a revoked endpoint (#3977): advance the dry
    /// history exactly as bypass does and return the input delayed by the
    /// endpoint's unchanged declared latency, so the graph stays aligned. No
    /// transport work is staged. An oversized segment, which the graph never
    /// produces, is silenced rather than written past fixed storage.
    pub(crate) fn pass_through_revoked(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frames: &mut [[f32; 2]],
    ) {
        if frames.len() > MAX_FRAMES || !node.output_gain.is_finite() || node.output_gain < 0.0 {
            frames.fill([0.0; 2]);
            return;
        }
        if self.inner.configuration.prepared.is_instrument_profile() {
            frames.fill([0.0; 2]);
        }
        self.advance_dry(frames);
        frames.copy_from_slice(&self.inner.dry_output[..frames.len()]);
        if !node.bypassed {
            for frame in frames {
                frame[0] *= node.output_gain;
                frame[1] *= node.output_gain;
            }
        }
    }

    /// Push `frames` into the dry history and record the aligned dry output.
    pub(super) fn advance_dry(&mut self, frames: &[[f32; 2]]) {
        let inner = self.inner.as_mut();
        for (index, frame) in frames.iter().enumerate() {
            inner.dry_output[index] = inner.dry[inner.dry_cursor];
            inner.dry[inner.dry_cursor] = *frame;
            inner.dry_cursor += 1;
            if inner.dry_cursor == inner.dry.len() {
                inner.dry_cursor = 0;
            }
        }
    }

    /// A fake endpoint on a real copied transport, for containment tests that
    /// need no SDK instance. Latency is the transport's 2Q bridge only.
    #[cfg(test)]
    pub(crate) fn for_test(
        identity: ProcessorInstanceIdentity,
        binding: Binding,
        state: NativeDeviceState,
        transport: Callback,
    ) -> Self {
        let quantum = transport.quantum_frames() as u16;
        let prepared = PreparedForeignProcessor::new(quantum, 0, u32::from(quantum) * 2)
            .and_then(|prepared| prepared.with_binding(binding))
            .expect("test latency fits");
        let latency = prepared.total_latency_frames();
        Self {
            inner: Box::new(NativeEffectCallbackInner {
                configuration: Configuration {
                    identity,
                    binding,
                    sample_rate: 48_000,
                    state,
                    prepared,
                    authored: automation::SourceCapabilities::default(),
                    dense_raw_id: None,
                    manual_persistence: state_approval::ManualPersistenceTracker::default(),
                    program_revision: std::num::NonZeroU64::new(binding.epoch).unwrap(),
                    state_verifier: None,
                },
                transport: EffectTransport::Ordinary(transport),
                callback_clock: crate::callback_clock::CallbackClock::prewarm_monotonic(),
                input: [[0.0; 2]; MAX_FRAMES],
                dry_output: [[0.0; 2]; MAX_FRAMES],
                dry: vec![[0.0; 2]; latency as usize],
                dry_cursor: 0,
                concealed_output: false,
                tail: tail::TailDrain::new(0, latency),
                bypass: bypass::BypassMix::default(),
                return_bypass_frame: None,
                output_events: super::segment::OutputMidiQueue::new(),
                raw_output_events: hex_plugin_host::transport::Events::default(),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_instrument_profile_for_test(mut self) -> Self {
        self.inner.configuration.prepared =
            self.inner.configuration.prepared.with_instrument_profile();
        self
    }

    pub(super) fn matches(&self, node: ForeignProcessorNode<'_>) -> bool {
        let config = &self.inner.configuration;
        node.owner == config.identity.owner()
            && node.device_id == config.identity.device_id()
            && node.device_type == config.state.type_id()
            && node.sample_rate == config.sample_rate
            && node.prepared == config.prepared
            && config.matches_processing_state(node.configuration)
    }

    pub(super) fn revoke_for_stop(&mut self) {
        self.inner.output_events.clear();
        self.inner.transport.revoke_for_stop();
    }
}
