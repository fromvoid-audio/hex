//! Bounded routing to exact already constructed endpoints. This owner is moved
//! through the existing callback carrier, never cloned or admitted by its IDs.
use super::*;

/// One original endpoint with its lazy staging bit. Both callback carriers use
/// this same processing/acceptance implementation; no worker custody is copied.
pub(crate) struct NativeEffectEntry {
    callback: NativeEffectCallback,
    staged: bool,
}
impl NativeEffectEntry {
    pub(crate) fn has_live_epoch(&self) -> bool {
        !self.staged && !self.callback.inner.transport.is_revoked()
    }
    pub(crate) fn transport_is_live(&self) -> bool {
        !self.callback.inner.transport.is_revoked()
    }

    /// The next physical callback may be open before this endpoint stages any
    /// PCM. Its dry cursor still represents the last accepted block until then.
    pub(crate) fn settled_main_pass_delay(
        &self,
        frames: u32,
    ) -> Result<Option<hex_lattice::MainPassDelay>, DeviceContractError> {
        if !self.transport_is_live() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        if self.staged {
            return Ok(None);
        }
        self.callback.settled_main_pass_delay(frames)
    }

    pub(crate) fn settled_route_pass(
        &self,
        identity: ProcessorInstanceIdentity,
        frames: u32,
        frame: u64,
    ) -> Result<Option<CommittedDry<'_>>, DeviceContractError> {
        if !self.has_live_epoch() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        self.callback.settled_route_pass(identity, frames, frame)
    }

    pub(crate) fn new(callback: NativeEffectCallback) -> Self {
        Self {
            callback,
            staged: false,
        }
    }
    #[cfg(feature = "allocation-probe")]
    pub(crate) fn committed_frames_for_test(&self) -> u64 {
        self.callback.inner.transport.committed_position_for_test()
    }
    pub(crate) fn callback(&self) -> &NativeEffectCallback {
        &self.callback
    }
    pub(crate) fn callback_mut(&mut self) -> &mut NativeEffectCallback {
        &mut self.callback
    }
    pub(crate) fn into_callback(self) -> NativeEffectCallback {
        self.callback
    }
    pub(crate) fn binding(&self) -> Binding {
        self.callback.binding()
    }
    pub(crate) fn quantum_frames(&self) -> usize {
        usize::from(self.callback.inner.configuration.prepared.quantum_frames())
    }
    /// Render one visited segment. A fault of this endpoint's own transport
    /// (missed reply, invalid reply, worker/control revocation) is contained
    /// here (#3977): only this epoch is revoked, and it renders as an aligned
    /// pass-through placeholder for the rest of its life while every other
    /// endpoint keeps processing. A graph/configuration mismatch still fails
    /// the whole callback. Control observes the degraded entry through its
    /// worker's transport liveness; nothing is reported from the callback.
    pub(crate) fn process(
        &mut self,
        extent: usize,
        input: super::segment::SegmentInput<'_>,
    ) -> Result<(), DeviceContractError> {
        if !self.staged {
            if self.callback.begin_host_callback(extent).is_err() {
                self.callback.pass_through_revoked(input.node, input.frames);
                return Ok(());
            }
            self.staged = true;
        }
        match self.callback.stage_segment(input) {
            // Staging refusal already revoked this epoch and left aligned dry.
            Err(DeviceContractError::ForeignProcessingFailed) => {
                self.staged = false;
                Ok(())
            }
            result => result,
        }
    }
    /// Publish this endpoint's staged request after final host acceptance. A
    /// revocation or full request ring is this endpoint's own fault and is
    /// contained like a staging fault; a protocol breach fails the callback.
    pub(crate) fn finish(&mut self) -> Result<(), Fault> {
        if self.staged {
            self.staged = false;
            match self.callback.finish_host_callback(true) {
                Ok(()) | Err(Fault::Revoked | Fault::Saturated) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    pub(crate) fn take_accepted_editor_quantum(
        &mut self,
    ) -> Option<hex_plugin_host::transport::AcceptedEditorQuantum> {
        self.callback.take_accepted_editor_quantum()
    }

    pub(crate) fn take_accepted_manual_parameter(
        &mut self,
    ) -> Option<hex_plugin_host::transport::AcceptedManualParameter> {
        self.callback.take_accepted_manual_parameter()
    }
    pub(crate) fn end_staging_at_rendered_prefix(&mut self, frame: usize) {
        self.callback.end_staging_at_rendered_prefix(frame);
    }
    pub(crate) fn reject(&mut self) {
        self.callback.reject_callback();
        self.staged = false;
    }
    pub(crate) fn revoke_for_stop(&mut self) {
        self.callback.revoke_for_stop();
        self.staged = false;
    }
}
/// Scalar state for one complete physical callback. An endpoint set's permanent
/// revocation is separate from which original entries were actually visited.
#[derive(Default)]
pub(crate) struct NativeEffectCycle {
    frames: Option<usize>,
    revoked: bool,
}
impl NativeEffectCycle {
    pub(crate) fn begin(&mut self, frames: usize, quantum: usize) -> Result<(), Fault> {
        if self.revoked || self.frames.is_some() || frames == 0 || frames > quantum {
            return Err(Fault::Protocol);
        }
        self.frames = Some(frames);
        Ok(())
    }
    pub(crate) fn extent(&self) -> Option<usize> {
        self.frames.filter(|_| !self.revoked)
    }
    pub(crate) fn revoked(&self) -> bool {
        self.revoked
    }
    pub(crate) fn active(&self) -> bool {
        self.frames.is_some()
    }
    pub(crate) fn finish(&mut self, accepted: bool) -> Result<(), Fault> {
        if !accepted || self.revoked || self.frames.take().is_none() {
            return Err(Fault::Protocol);
        }
        Ok(())
    }
    pub(crate) fn reject(&mut self) {
        self.revoked = true;
        self.frames = None;
    }
}

/// Current and retained-tail endpoints for one output. The sorted key includes
/// the original source graph and epoch: an Undo/replacement with the same device
/// ID cannot select an older native stream. Joining workers stay on control.
/// Construction does not admit resources to Root or authorize discontinuities.
pub struct NativeEffectCallbacks {
    entries: Vec<NativeEffectEntry>,
    quantum: usize,
    cycle: NativeEffectCycle,
}
impl NativeEffectCallbacks {
    /// Split actual constructor-paired owners on control. Returned workers use
    /// the same binding order as the callbacks and must outlive callback return.
    /// Different epochs of a device may coexist for current and retained tails;
    /// duplicate exact bindings and mixed output/rate/quantum refuse.
    pub fn from_effects_on_control(
        mut effects: Vec<NativeEffect>,
    ) -> Result<(Vec<NativeWorker>, Self), Error> {
        let first = effects
            .first()
            .ok_or(Error::Protocol("native effect endpoints are empty"))?;
        if effects.len() > hex_lattice::MAX_STATEFUL_PROCESSORS {
            return Err(Error::Protocol("native effect endpoint capacity exceeded"));
        }
        let root = first.binding().root;
        let rate = first.callback.inner.configuration.sample_rate;
        let quantum = first.prepared().quantum_frames();
        effects.sort_unstable_by_key(NativeEffect::binding);
        if effects.windows(2).any(|w| w[0].binding() == w[1].binding())
            || effects.iter().any(|effect| {
                effect.binding().root != root
                    || effect.callback.inner.configuration.sample_rate != rate
                    || effect.prepared().quantum_frames() != quantum
                    || !effect.callback.matches_worker(&effect.inner.worker)
            })
        {
            return Err(Error::Protocol("native effect endpoint set differs"));
        }
        let mut workers = Vec::new();
        let mut entries = Vec::new();
        workers
            .try_reserve_exact(effects.len())
            .map_err(|_| Error::Protocol("native effect worker storage allocation refused"))?;
        entries
            .try_reserve_exact(effects.len())
            .map_err(|_| Error::Protocol("native effect endpoint storage allocation refused"))?;
        for effect in effects {
            let (worker, callback) = effect.into_parts();
            workers.push(worker);
            entries.push(NativeEffectEntry::new(callback));
        }
        Ok((
            workers,
            Self {
                entries,
                quantum: usize::from(quantum),
                cycle: NativeEffectCycle::default(),
            },
        ))
    }
    pub fn quantum_frames(&self) -> usize {
        self.quantum
    }
    /// Offline only. Wait outside rendering for the exact committed prefixes
    /// so a later callback sees their replies. A failed source or concealed
    /// reply is fatal to the file render.
    pub fn wait_offline_on_control(
        &self,
        workers: &[NativeWorker],
        cancelled: impl Fn() -> bool,
    ) -> Result<(), Error> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            if self.entries.len() != workers.len() {
                return Err(Error::Protocol("offline vst3 endpoint count differs"));
            }
            let mut waiting = None;
            for (entry, worker) in self.entries.iter().zip(workers) {
                if !entry.callback.matches_worker(worker) || !entry.transport_is_live() {
                    return Err(Error::Protocol("offline vst3 worker failed"));
                }
                if entry.callback.inner.concealed_output {
                    return Err(Error::Protocol("offline vst3 output is incomplete"));
                }
                let target = entry
                    .callback
                    .inner
                    .transport
                    .dispatched_blocks_on_control();
                if worker.published_blocks_on_control() < target {
                    worker.wake_offline_on_control();
                    waiting.get_or_insert((worker, target));
                }
            }
            let Some((worker, target)) = waiting else {
                return Ok(());
            };
            let timeout = deadline
                .checked_duration_since(std::time::Instant::now())
                .filter(|timeout| !timeout.is_zero())
                .ok_or(Error::Timeout)?;
            worker
                .wait_for_offline_blocks_on_control(target, timeout)
                .map_err(|_| Error::Protocol("offline vst3 progress unavailable"))?;
        }
    }
    /// Declare the complete physical callback. Endpoints begin only when the
    /// actual graph visits them, so stopped rendering or an unrelated retained
    /// source does not fabricate processing, silence input or advance its epoch.
    pub fn begin_host_callback(&mut self, frames: usize) -> Result<(), Fault> {
        let result = self.cycle.begin(frames, self.quantum);
        if result.is_err() {
            self.reject_callback();
        }
        result
    }
    /// Final host-format acceptance, once for the complete callback. Each used
    /// endpoint must have staged the full extent. A host refusal or protocol
    /// breach revokes every source; one endpoint's own transport fault revokes
    /// only that endpoint. Native work is irreversible and is never replayed.
    pub fn finish_host_callback(&mut self, accepted: bool) -> Result<(), Fault> {
        if let Err(error) = self.cycle.finish(accepted) {
            self.reject_callback();
            return Err(error);
        }
        for entry in &mut self.entries {
            if let Err(error) = entry.finish() {
                self.reject_callback();
                return Err(error);
            }
        }
        Ok(())
    }
}
impl NativeEffectCallbacks {
    fn stage_segment(
        &mut self,
        input: super::segment::SegmentInput<'_>,
    ) -> Result<(), DeviceContractError> {
        let super::segment::SegmentInput {
            node,
            offset,
            frames,
            sidechain,
            parameters,
            notes,
            clock,
            lane,
        } = input;
        let selected = node.prepared.binding().and_then(|binding| {
            self.entries
                .binary_search_by_key(&binding, NativeEffectEntry::binding)
                .ok()
        });
        let result = match (self.cycle.extent(), selected) {
            (Some(extent), Some(index)) => self.entries[index].process(
                extent,
                super::segment::SegmentInput {
                    node,
                    offset,
                    frames,
                    sidechain,
                    parameters,
                    notes,
                    clock,
                    lane,
                },
            ),
            _ => Err(DeviceContractError::ForeignProcessingUnavailable),
        };
        if result.is_err() {
            self.reject_callback();
            frames.fill([0.0; 2]);
        }
        result
    }
}
impl ForeignProcessors for NativeEffectCallbacks {
    fn returns_post_trim(&self, _node: ForeignProcessorNode<'_>) -> bool {
        true
    }
    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.process_segment_with_parameters(node, offset, frames, &[], clock)
    }
    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.process_segment_with_notes(node, offset, frames, parameters, &[], clock)
    }
    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(super::segment::SegmentInput {
            node,
            offset,
            frames,
            sidechain: None,
            parameters,
            notes,
            clock,
            lane: None,
        })
    }
    fn process_segment_with_sidechain(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        sidechain: &[[f32; 2]],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(super::segment::SegmentInput {
            node,
            offset,
            frames,
            sidechain: Some(sidechain),
            parameters,
            notes: &[],
            clock,
            lane: None,
        })
    }
    fn process_segment_with_modulation(
        &mut self,
        node: ForeignProcessorNode<'_>,
        offset: usize,
        frames: &mut [[f32; 2]],
        lane: ForeignModulationSamples<'_>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.stage_segment(super::segment::SegmentInput {
            node,
            offset,
            frames,
            sidechain: None,
            parameters: &[],
            notes: &[],
            clock,
            lane: Some(lane),
        })
    }
    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut hex_lattice::foreign::ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        if self.cycle.revoked() {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        }
        let Some(index) = node.prepared.binding().and_then(|binding| {
            self.entries
                .binary_search_by_key(&binding, NativeEffectEntry::binding)
                .ok()
        }) else {
            return Err(DeviceContractError::ForeignProcessingUnavailable);
        };
        self.entries[index]
            .callback_mut()
            .drain_output_notes(node, out)
    }
    fn committed_tail_is_drained(&self, node: ForeignProcessorNode<'_>) -> bool {
        !self.cycle.revoked()
            && node
                .prepared
                .binding()
                .and_then(|binding| {
                    self.entries
                        .binary_search_by_key(&binding, NativeEffectEntry::binding)
                        .ok()
                })
                .is_some_and(|index| {
                    self.entries[index]
                        .callback()
                        .committed_tail_is_drained(node)
                })
    }
    fn reject_callback(&mut self) {
        self.cycle.reject();
        for entry in &mut self.entries {
            entry.reject();
        }
    }
}

#[cfg(test)]
mod tests;
