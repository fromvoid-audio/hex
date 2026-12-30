//! Real-time audio block, tapped, foreign, and host-gain processing and transaction lifecycle.
use super::*;

mod entry;

impl NativeRuntimeChain {
    pub fn has_note_input(&self) -> bool {
        self.has_note_input
    }

    /// Replace the upcoming segment on a receiver before its effect stages
    /// run. Resubmit on retry. An empty segment keeps held notes alive.
    pub fn stage_note_events(
        &mut self,
        events: &[crate::NativeInstrumentEvent],
        frames: usize,
    ) -> Result<(), DeviceContractError> {
        if !self.has_note_input {
            return Ok(());
        }
        if events.len() > crate::EffectNoteInput::CAPACITY
            || events.last().is_some_and(|e| e.frame_offset() >= frames)
            || !events.is_sorted_by_key(|e| e.frame_offset())
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        for entry in &mut self.entries {
            if let RuntimeOwnership::Owned(provider) = &mut entry.runtime
                && let Some(input) = provider.note_input()
            {
                input.stage(events, frames);
            }
        }
        Ok(())
    }

    /// Arm only the rotating owner's effects. Reuse the device timers.
    pub fn begin_track_work(&mut self) {
        for entry in &mut self.entries {
            entry.track_work.begin(entry.meter.render_work());
        }
    }

    /// A wave executes outside the enclosing track timer, even on serial
    /// fallback. Its independent device reading still belongs in the rankings.
    pub fn exclude_wave_work(&mut self, range: std::ops::Range<usize>) {
        if let Some(entries) = self.entries.get_mut(range)
            && entries.first().is_some_and(|entry| entry.metering)
        {
            for entry in entries {
                if entry.track_work.enabled() {
                    entry.track_work = Default::default();
                }
            }
        }
    }

    pub fn finish_track_work(
        &mut self,
        track: Option<crate::RenderWorkSample>,
        frames: usize,
        rate: u32,
    ) {
        for entry in &mut self.entries {
            let work = std::mem::take(&mut entry.track_work);
            if let Some(track) = track {
                work.publish_contribution(entry.meter.render_work(), track, frames, rate);
            }
        }
    }

    /// Enter a residual-output owner after complete admission preflight. Owned
    /// sustain/freeze providers can release their held input-independent cycle;
    /// history and all storage stay with this chain until control retirement.
    pub fn begin_output_tail(&mut self) {
        for entry in &mut self.entries {
            entry.automation_frozen = true;
            entry.runtime.begin_output_tail();
        }
    }

    /// Start a transactional block by copying committed histories into twins.
    pub fn begin_block(&mut self) {
        if self.direct_commit {
            if !self.direct_has_hooks {
                return;
            }
            for entry in &mut self.entries {
                if entry.direct_fast_eligible() {
                    continue;
                }
                if let Some(modulation) = &mut entry.modulation {
                    modulation.begin();
                }
                entry.scratch_host_gains = entry.committed_host_gains;
                entry.scratch_output_gain_ramp = entry.committed_output_gain_ramp;
                entry.scratch_transient_output_gain = entry.committed_transient_output_gain;
                entry.scratch_edit = entry.committed_edit;
                entry.scratch_matrix_ramp = entry.committed_matrix_ramp;
                entry.scratch_bypass_ramp = entry.committed_bypass_ramp;
                entry.scratch_effective_bypassed = entry.committed_effective_bypassed;
                entry.scratch_bypass_initialized = entry.committed_bypass_initialized;
                entry.scratch_cold = entry.committed_cold();
                bypass_ramp::copy_dry(&mut entry.scratch_aligned_dry, &entry.committed_aligned_dry);
                if !entry.direct_commit && !entry.scratch_cold {
                    entry.runtime.begin();
                }
            }
            return;
        }
        for entry in &mut self.entries {
            if let Some(modulation) = &mut entry.modulation {
                modulation.begin();
            }
            entry.scratch_host_gains = entry.committed_host_gains;
            entry.scratch_output_gain_ramp = entry.committed_output_gain_ramp;
            entry.scratch_transient_output_gain = entry.committed_transient_output_gain;
            entry.scratch_edit = entry.committed_edit;
            entry.scratch_matrix_ramp = entry.committed_matrix_ramp;
            entry.scratch_bypass_ramp = entry.committed_bypass_ramp;
            entry.scratch_effective_bypassed = entry.committed_effective_bypassed;
            entry.scratch_bypass_initialized = entry.committed_bypass_initialized;
            entry.scratch_cold = entry.committed_cold();
            bypass_ramp::copy_dry(&mut entry.scratch_aligned_dry, &entry.committed_aligned_dry);
            if !entry.scratch_cold {
                entry.runtime.begin();
            }
        }
    }

    /// Process the summed track signal through all registered stateful entries.
    pub fn process_block(&mut self, frames: &mut [StereoFrame]) -> Result<(), DeviceContractError> {
        self.process_range_with_clock(0..self.len(), frames, None, None)
    }

    /// Process the full chain while observing each entry's output in order.
    /// The observer borrows the current audio block and must not retain it.
    /// This is intended for bounded, allocation-free diagnostics such as an
    /// analyzer tap; musical behavior remains unchanged.
    pub fn process_block_observed(
        &mut self,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        observer: &mut impl FnMut(ProcessorChainOwner, u64, DeviceTypeId, usize, &[StereoFrame]),
    ) -> Result<(), DeviceContractError> {
        self.process_range_observed_with_clock(
            0..self.len(),
            frames,
            frame_offset,
            None,
            None,
            observer,
        )
    }

    /// Process a control-prevalidated effect segment without ending the
    /// surrounding transactional block. The range indexes the prepared effect
    /// order; callers must begin once and commit only after the full render block.
    pub fn process_range(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
    ) -> Result<(), DeviceContractError> {
        self.process_range_with_clock(range, frames, None, None)
    }

    /// Process a segment with explicit content origins for both host stages.
    /// `clock` describes entering content: provider controls and host input gain
    /// use it. `output_clock` describes emitted content after each processor's
    /// own algorithmic latency and drives host output gain. Each unavailable
    /// origin remains independently None; neither stage borrows the other's clock.
    /// The clocks must describe every entry in the range. Different arrivals
    /// require single-entry calls; zero-latency ranges explicitly reuse a clock.
    /// This method never shifts clocks or grants foreign automation support.
    pub fn process_range_with_clock(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        if self.has_containers {
            return self.process_tapped(
                range,
                frames,
                None,
                StageProcessContext::new(0, clock, output_clock),
                &mut |_, _, _, _, _, _| {},
            );
        }
        let entries = self
            .entries
            .get_mut(range)
            .ok_or(DeviceContractError::InvalidDescriptor)?;
        Self::process_entries(entries, frames, clock, output_clock)?;
        Ok(())
    }

    /// Process a prepared segment and observe each matching post-node signal.
    /// The callback receives the stable device ID and a borrowed view of the
    /// rendered segment. It must do bounded, nonblocking work and cannot retain
    /// the samples after returning.
    pub fn process_range_observed(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        observer: &mut impl FnMut(ProcessorChainOwner, u64, DeviceTypeId, usize, &[StereoFrame]),
    ) -> Result<(), DeviceContractError> {
        self.process_range_observed_with_clock(range, frames, frame_offset, None, None, observer)
    }

    /// Clock-aware segment processing with the same borrowed post-node tap.
    /// Stage origins follow `process_range_with_clock`; output observation does
    /// not change which content origin drives provider/input or output controls.
    pub fn process_range_observed_with_clock(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
        observer: &mut impl FnMut(ProcessorChainOwner, u64, DeviceTypeId, usize, &[StereoFrame]),
    ) -> Result<(), DeviceContractError> {
        if self.has_containers {
            return self.process_tapped(
                range,
                frames,
                None,
                StageProcessContext::new(frame_offset, clock, output_clock),
                &mut |owner, id, ty, phase, offset, buf| {
                    if phase == NodeSignalPhase::Output {
                        observer(owner, id, ty, offset, buf)
                    }
                },
            );
        }
        let entries = self
            .entries
            .get_mut(range)
            .ok_or(DeviceContractError::InvalidDescriptor)?;
        Self::process_entries_observed(
            entries,
            frames,
            frame_offset,
            clock,
            output_clock,
            observer,
        )?;
        Ok(())
    }

    /// Observe synchronous input/output borrows around each complete entry.
    /// Samples must not be retained, allocated from, or used for blocking work.
    pub fn process_block_tapped(
        &mut self,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        self.process_range_tapped_with_clock(
            0..self.len(),
            frames,
            frame_offset,
            None,
            None,
            observer,
        )
    }

    /// Process a prepared range with input/output taps and no content clock.
    pub fn process_range_tapped(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        self.process_range_tapped_with_clock(range, frames, frame_offset, None, None, observer)
    }

    /// Clock-aware paired taps. Input is before host trim, Output after the
    /// entire entry. Both phases have the same identity, offset and frame count.
    /// The independent stage-origin contract is `process_range_with_clock`.
    pub fn process_range_tapped_with_clock(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        if self.has_containers {
            return self.process_tapped(
                range,
                frames,
                None,
                StageProcessContext::new(frame_offset, clock, output_clock),
                observer,
            );
        }
        let entries = self
            .entries
            .get_mut(range)
            .ok_or(DeviceContractError::InvalidDescriptor)?;
        Self::process_entries_tapped(entries, frames, frame_offset, clock, output_clock, observer)?;
        Ok(())
    }

    /// Process a segment without observation through the same borrowed path.
    /// Stage origins follow `process_range_with_clock`; foreign DSP continues
    /// to receive only its entering-content clock and existing host trim law.
    pub fn process_range_with_foreign(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        frame_offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<(), DeviceContractError> {
        self.process_range_tapped_with_context(
            range,
            frames,
            StageProcessContext::new(frame_offset, clock, output_clock).with_foreign(foreign),
            &mut |_, _, _, _, _, _| {},
        )
    }

    /// Validate an inline request against the exact prepared current target.
    /// A missing or frozen instance returns false without mutating the chain.
    /// Host trims cannot be applied while bypassed. Provider controls may
    /// advance under warm bypass; a powered-off entry cannot apply input.
    pub fn validate_transient_input(
        &self,
        input: NativeTransientInput,
    ) -> Result<bool, DeviceContractError> {
        let mut matching = self.entries.iter().filter(|entry| {
            !entry.automation_frozen
                && entry.owner == input.identity.owner()
                && entry.device_id == input.identity.device_id()
        });
        let Some(entry) = matching.next() else {
            return Ok(false);
        };
        if matching.next().is_some()
            || !entry
                .automation
                .supports_transient_input(input.operation.target())
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        if entry.powered_off(entry.committed_bypass_ramp)
            || (entry.bypassed && input.operation.target().is_host_gain())
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        if input.operation.target() == hex_lattice_contract::DeviceAutomationTarget::HostOutputGain
            && matches!(entry.runtime, RuntimeOwnership::Foreign(_))
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        if let Some(value) = input.operation.value() {
            entry.automation.validate_input(value)?;
        }
        if let hex_lattice_contract::DeviceAutomationTarget::Parameter(id) =
            input.operation.target()
            && (!entry.matrix.is_identity() || !entry.runtime.supports_parameter_automation(id))
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Ok(true)
    }

    /// Whether the processor can take each operation. A bypassed or powered-off
    /// one can: it passes its input through and leaves them without effect.
    fn validate_entry_transient_batch(
        entry: &RuntimeEntry,
        batch: &NativeTransientBatch,
    ) -> Result<(), DeviceContractError> {
        batch.validate_structure()?;
        if batch.is_empty() {
            return Ok(());
        }
        for op in batch.iter() {
            match op.target() {
                hex_lattice_contract::DeviceAutomationTarget::Parameter(id) => {
                    if !entry.matrix.is_identity() {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    if entry.automation.supports_transient_input(op.target())
                        && entry.runtime.supports_parameter_automation(id)
                    {
                        if let Some(value) = op.value() {
                            entry.automation.validate_input(value)?;
                        }
                    } else if entry.runtime.supports_live_transient_parameter(id) {
                        if let Some(NativeTransientValue::Parameter { value, .. }) = op.value() {
                            entry.runtime.validate_live_transient_parameter(id, value)?;
                        }
                    } else {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                }
                target @ (hex_lattice_contract::DeviceAutomationTarget::HostInputGain
                | hex_lattice_contract::DeviceAutomationTarget::HostOutputGain) => {
                    if target == hex_lattice_contract::DeviceAutomationTarget::HostOutputGain
                        && matches!(entry.runtime, RuntimeOwnership::Foreign(_))
                    {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                    if !entry.automation.supports_transient_input(target) {
                        return Err(DeviceContractError::InvalidDescriptor);
                    }
                    if let Some(value) = op.value() {
                        entry.automation.validate_input(value)?;
                    }
                }
                target @ hex_lattice_contract::DeviceAutomationTarget::HostBypass => {
                    if !entry.automation.supports_transient_input(target) {
                        return Err(DeviceContractError::InvalidDescriptor);
                    }
                    if let Some(value) = op.value() {
                        entry.automation.validate_input(value)?;
                    }
                }
                hex_lattice_contract::DeviceAutomationTarget::Vst3 { .. } => {
                    return Err(DeviceContractError::UnsupportedProcessingClass);
                }
            }
        }
        Ok(())
    }

    /// Whether `batch` would stay without effect because the processor is off,
    /// or because its host gains are bypassed once the batch applies.
    fn entry_ignores_transient_batch(entry: &RuntimeEntry, batch: &NativeTransientBatch) -> bool {
        use hex_lattice_contract::DeviceAutomationTarget as Target;
        if batch.is_empty() {
            return false;
        }
        if entry.powered_off(entry.committed_bypass_ramp) {
            return true;
        }
        let bypassed = match batch
            .operation_for(Target::HostBypass)
            .and_then(NativeTransientOperation::value)
        {
            Some(NativeTransientValue::HostBypass(bypassed)) => bypassed,
            _ => entry.bypassed && !entry.automation.has_host_bypass(),
        };
        let gain = |op: NativeTransientOperation| {
            matches!(op.target(), Target::HostInputGain | Target::HostOutputGain)
        };
        bypassed && batch.iter().any(gain)
    }

    /// Validate a bounded multi-parameter live transient batch against the
    /// exact prepared current target without mutating the chain.
    ///
    /// A missing or frozen instance returns `Ok(false)`. Duplicate targets,
    /// invalid/out-of-range/NaN values, powered-off instances, or unsupported
    /// parameters return an error without mutating state.
    pub fn validate_transient_batch(
        &self,
        batch: NativeTransientBatch,
    ) -> Result<bool, DeviceContractError> {
        batch.validate_structure()?;
        let mut matching = self.entries.iter().filter(|entry| {
            !entry.automation_frozen
                && entry.owner == batch.identity.owner()
                && entry.device_id == batch.identity.device_id()
        });
        let Some(entry) = matching.next() else {
            return Ok(false);
        };
        if matching.next().is_some() {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        if Self::entry_ignores_transient_batch(entry, &batch) {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        Self::validate_entry_transient_batch(entry, &batch)?;
        Ok(true)
    }

    /// Release a live trim between blocks, starting at the last committed sample.
    /// No new transient command is needed to continue the release after rollback.
    pub fn release_transient_output_gain(&mut self, identity: ProcessorInstanceIdentity) {
        for entry in self.live_gain_entries(identity) {
            host_output_gain_ramp::release_transient(entry);
        }
    }

    /// Drop an armed output override and its trajectory at a lifecycle fence.
    /// Call between render transactions. Missing input during rendering does
    /// not cross this fence; a delivered Clear can settle without its request.
    pub fn invalidate_transient_output_gain(&mut self, identity: ProcessorInstanceIdentity) {
        for entry in self.live_gain_entries(identity) {
            host_output_gain_ramp::invalidate_transient(entry);
        }
    }

    fn live_gain_entries(
        &mut self,
        identity: ProcessorInstanceIdentity,
    ) -> impl Iterator<Item = &mut RuntimeEntry> {
        self.entries.iter_mut().filter(move |entry| {
            !entry.automation_frozen
                && entry.owner == identity.owner()
                && entry.device_id == identity.device_id()
        })
    }

    /// Stage a graph segment through borrowed clocks, optional foreign endpoints,
    /// transient input, and materialized external automation with per-node taps.
    /// Successful processing still grants no dispatch: final host-format
    /// acceptance remains exclusively with the audio owner. On error all
    /// foreign work for this callback is revoked; owned DSP can then roll back.
    pub fn process_range_tapped_with_context(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        context: StageProcessContext<'_>,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        self.process_tapped(range, frames, None, context, observer)
    }

    /// Run one exact effect stage with its admitted key in the ordinary
    /// begin/commit/rollback transaction. Main and key are borrowed only for
    /// this call. A stereo key requires a stateful native or foreign identity-matrix
    /// stage. The caller rolls back the complete block on any stage refusal.
    pub fn process_auxiliary_stage_with_context(
        &mut self,
        stage: usize,
        block: StereoAuxiliaryBlock<'_>,
        context: StageProcessContext<'_>,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        let end = stage
            .checked_add(1)
            .ok_or(DeviceContractError::InvalidDescriptor)?;
        let (main, key) = block.into_parts();
        self.process_tapped(stage..end, main, Some(key), context, observer)
    }

    fn process_tapped(
        &mut self,
        range: std::ops::Range<usize>,
        frames: &mut [StereoFrame],
        key: Option<&[StereoFrame]>,
        context: StageProcessContext<'_>,
        observer: &mut impl FnMut(
            ProcessorChainOwner,
            u64,
            DeviceTypeId,
            NodeSignalPhase,
            usize,
            &[StereoFrame],
        ),
    ) -> Result<(), DeviceContractError> {
        let StageProcessContext {
            modulation_inputs,
            frame_offset,
            clock,
            output_clock,
            foreign,
            mut transient,
            transient_batch,
            external,
        } = context;
        if !modulation_inputs.matches_frames(frames.len())
            || (!modulation_inputs.is_empty() && range.len() != 1)
        {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let mut refuse_foreign = RefuseForeign;
        let foreign: &mut dyn ForeignProcessors = foreign.unwrap_or(&mut refuse_foreign);
        let requested = transient.as_ref().map(|context| context.input);
        let mut applied = None;
        let result = (|| {
            let start = range.start;
            let entries = self
                .entries
                .get_mut(range)
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            if let Some(requested) = requested
                && entries
                    .iter()
                    .filter(|entry| {
                        entry.owner == requested.identity.owner()
                            && entry.device_id == requested.identity.device_id()
                    })
                    .take(2)
                    .count()
                    > 1
            {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            if let Some(batch) = transient_batch {
                batch.validate_structure()?;
                if entries
                    .iter()
                    .filter(|entry| {
                        !entry.automation_frozen
                            && entry.owner == batch.identity.owner()
                            && entry.device_id == batch.identity.device_id()
                    })
                    .take(2)
                    .count()
                    > 1
                {
                    return Err(DeviceContractError::InvalidDescriptor);
                }
            }
            if let Some(set) = external {
                for (index, entry) in entries
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| !entry.automation_frozen)
                {
                    let identity = ProcessorInstanceIdentity {
                        owner: entry.owner,
                        device_id: entry.device_id,
                    };
                    if let Some(window) = set.window(identity)
                        && (window.identity != identity
                            || entries[..index].iter().any(|previous| {
                                !previous.automation_frozen
                                    && previous.owner == entry.owner
                                    && previous.device_id == entry.device_id
                            }))
                    {
                        return Err(DeviceContractError::InvalidDescriptor);
                    }
                }
            }
            for index in start..start + entries.len() {
                let entry = &mut self.entries[index];
                let input = requested
                    .filter(|requested| {
                        !entry.automation_frozen
                            && entry.owner == requested.identity.owner()
                            && entry.device_id == requested.identity.device_id()
                    })
                    .map(|requested| requested.operation);
                let batch = transient_batch.filter(|batch| {
                    !entry.automation_frozen
                        && entry.owner == batch.identity.owner()
                        && entry.device_id == batch.identity.device_id()
                });
                // The output gain has its own stage, so it can join a batch for
                // the rest of the processor. Anything else has one source.
                if let (Some(input), Some(batch)) = (input, batch) {
                    let output = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
                    if input.target() != output || batch.operation_for(output).is_some() {
                        return Err(DeviceContractError::InvalidDescriptor);
                    }
                }
                if let Some(operation) = input {
                    if !entry
                        .automation
                        .supports_transient_input(operation.target())
                    {
                        return Err(DeviceContractError::InvalidDescriptor);
                    }
                    if let Some(value) = operation.value() {
                        entry.automation.validate_input(value)?;
                    }
                    if let hex_lattice_contract::DeviceAutomationTarget::Parameter(parameter) =
                        operation.target()
                        && (!entry.matrix.is_identity()
                            || !entry.runtime.supports_parameter_automation(parameter))
                    {
                        return Err(DeviceContractError::UnsupportedProcessingClass);
                    }
                }
                if let Some(batch) = batch {
                    Self::validate_entry_transient_batch(entry, batch)?;
                }

                let output_gain_op = input.or_else(|| {
                    batch.and_then(|batch| {
                        batch.operation_for(
                            hex_lattice_contract::DeviceAutomationTarget::HostOutputGain,
                        )
                    })
                });
                observer(
                    entry.owner,
                    entry.device_id,
                    entry.device_type,
                    NodeSignalPhase::Input,
                    frame_offset,
                    frames,
                );
                let identity = ProcessorInstanceIdentity {
                    owner: entry.owner,
                    device_id: entry.device_id,
                };
                let window = if entry.automation_frozen {
                    None
                } else {
                    external.and_then(|set| set.window(identity))
                };
                if window.is_some_and(|window| window.identity != identity) {
                    return Err(DeviceContractError::InvalidDescriptor);
                }
                let started_powered_off =
                    input.is_some() && entry.powered_off(entry.scratch_bypass_ramp);
                let ran_unbypassed =
                    Self::process_entry_with_foreign(
                        entry,
                        frames,
                        EntryProcessContext {
                            modulation_inputs,
                            key,
                            frame_offset,
                            clock,
                            output_clock,
                            foreign,
                            input: input.and_then(NativeTransientOperation::value).filter(
                                |value| !matches!(value, NativeTransientValue::HostOutputGain(_)),
                            ),
                            output_gain_op,
                            batch,
                            external: window,
                        },
                    )?;
                if !frames.is_empty()
                    && !started_powered_off
                    && let Some(operation) = input
                    && (ran_unbypassed
                        || matches!(
                            operation.target(),
                            hex_lattice_contract::DeviceAutomationTarget::Parameter(_)
                                | hex_lattice_contract::DeviceAutomationTarget::HostBypass
                        ))
                {
                    applied = Some(NativeTransientApplication {
                        identity: ProcessorInstanceIdentity {
                            owner: entry.owner,
                            device_id: entry.device_id,
                        },
                        operation,
                        offset: frame_offset,
                    });
                }

                observer(
                    entry.owner,
                    entry.device_id,
                    entry.device_type,
                    NodeSignalPhase::Output,
                    frame_offset,
                    frames,
                );
                let mut close = entry.close_container;
                while let Some(parent) = close {
                    let root = &mut self.entries[parent.get() as usize - 1];
                    root.container_mut()
                        .ok_or(DeviceContractError::InvalidDescriptor)?
                        .finish(frames)?;
                    close = root.close_outer;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            foreign.reject_callback();
            if let Some(context) = &mut transient {
                context.applied = None;
            }
        } else if let Some(context) = &mut transient
            && context.applied.is_none()
        {
            context.applied = applied;
        }
        result
    }

    /// Commit histories after all render chunks and source reads succeeded.
    pub fn commit_block(&mut self) {
        if self.direct_commit {
            if !self.direct_has_hooks {
                return;
            }
            for entry in &mut self.entries {
                if entry.direct_fast_eligible() {
                    continue;
                }
                let meter = (entry.metering && !entry.scratch_effective_bypassed)
                    .then_some(entry.meter.as_ref());
                if let Some(modulation) = &mut entry.modulation {
                    let _ = modulation.commit_metered(meter);
                }
                entry.committed_host_gains = entry.scratch_host_gains;
                entry.committed_output_gain_ramp = entry.scratch_output_gain_ramp;
                entry.committed_transient_output_gain = entry.scratch_transient_output_gain;
                entry.committed_edit = entry.scratch_edit;
                entry.committed_matrix_ramp = entry.scratch_matrix_ramp;

                entry.committed_bypass_ramp = entry.scratch_bypass_ramp;
                entry.committed_effective_bypassed = entry.scratch_effective_bypassed;
                entry.committed_bypass_initialized = entry.scratch_bypass_initialized;
                std::mem::swap(
                    &mut entry.committed_aligned_dry,
                    &mut entry.scratch_aligned_dry,
                );
                if !entry.scratch_cold {
                    if !entry.direct_commit {
                        entry.runtime.commit(meter);
                    }
                    if entry.committed_cold() {
                        entry.runtime.reset();
                    }
                    entry.runtime.publish_meters(meter);
                }
            }
            return;
        }
        for entry in &mut self.entries {
            let meter = (entry.metering && !entry.scratch_effective_bypassed)
                .then_some(entry.meter.as_ref());
            if let Some(modulation) = &mut entry.modulation {
                // Commit follows successful rendering of every provider; a
                // refused render aborts the enclosing transaction instead.
                let _ = modulation.commit_metered(meter);
            }
            entry.committed_host_gains = entry.scratch_host_gains;
            entry.committed_output_gain_ramp = entry.scratch_output_gain_ramp;
            entry.committed_transient_output_gain = entry.scratch_transient_output_gain;
            entry.committed_edit = entry.scratch_edit;
            entry.committed_matrix_ramp = entry.scratch_matrix_ramp;

            entry.committed_bypass_ramp = entry.scratch_bypass_ramp;
            entry.committed_effective_bypassed = entry.scratch_effective_bypassed;
            entry.committed_bypass_initialized = entry.scratch_bypass_initialized;
            std::mem::swap(
                &mut entry.committed_aligned_dry,
                &mut entry.scratch_aligned_dry,
            );
            if !entry.scratch_cold {
                entry.runtime.commit(meter);
                if entry.committed_cold() {
                    entry.runtime.reset();
                }
                entry.runtime.publish_meters(meter);
            }
        }
    }
    /// Restore every speculative effect after a later host render stage refuses.
    pub fn rollback_block(&mut self) {
        for entry in &mut self.entries {
            if let Some(modulation) = &mut entry.modulation {
                modulation.rollback();
            }
            entry.scratch_host_gains = entry.committed_host_gains;
            entry.scratch_output_gain_ramp = entry.committed_output_gain_ramp;
            entry.scratch_transient_output_gain = entry.committed_transient_output_gain;
            entry.scratch_edit = entry.committed_edit;
            entry.scratch_matrix_ramp = entry.committed_matrix_ramp;
            entry.scratch_bypass_ramp = entry.committed_bypass_ramp;
            entry.scratch_effective_bypassed = entry.committed_effective_bypassed;
            entry.scratch_bypass_initialized = entry.committed_bypass_initialized;
            bypass_ramp::copy_dry(&mut entry.scratch_aligned_dry, &entry.committed_aligned_dry);
            if !entry.direct_commit && !entry.scratch_cold {
                entry.runtime.rollback();
            }
            entry.scratch_cold = entry.committed_cold();
        }
    }

    /// Reset both committed and speculative state at a hard discontinuity.
    pub fn reset(&mut self) {
        for entry in &mut self.entries {
            if let Some(modulation) = &mut entry.modulation {
                modulation.reset_all();
            }
            entry.committed_host_gains = [entry.input_gain, entry.output_gain];
            entry.scratch_host_gains = entry.committed_host_gains;
            entry.committed_output_gain_ramp = host_output_gain_ramp::OutputGainRamp::INACTIVE;
            entry.scratch_output_gain_ramp = host_output_gain_ramp::OutputGainRamp::INACTIVE;
            entry.committed_transient_output_gain = Default::default();
            entry.scratch_transient_output_gain = Default::default();
            entry.committed_edit = Default::default();
            entry.scratch_edit = Default::default();
            entry.committed_matrix_ramp = matrix_ramp::MatrixRamp::INACTIVE;
            entry.scratch_matrix_ramp = matrix_ramp::MatrixRamp::INACTIVE;
            entry.committed_bypass_ramp = bypass_ramp::BypassRamp::INACTIVE;
            entry.scratch_bypass_ramp = bypass_ramp::BypassRamp::INACTIVE;
            entry.committed_effective_bypassed = entry.bypassed;
            entry.scratch_effective_bypassed = entry.bypassed;
            entry.committed_bypass_initialized = !entry.automation.has_host_bypass();
            entry.scratch_bypass_initialized = !entry.automation.has_host_bypass();
            entry.scratch_cold = entry.committed_cold();
            if let Some(history) = &mut entry.committed_aligned_dry {
                history.reset();
            }
            bypass_ramp::copy_dry(&mut entry.scratch_aligned_dry, &entry.committed_aligned_dry);
            entry.runtime.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct DirectCommitProbeFactory {
        supports_direct: bool,
        begins: Arc<AtomicUsize>,
        commits: Arc<AtomicUsize>,
    }

    struct DirectCommitProbeRuntime {
        supports_direct: bool,
        direct: bool,
        committed_sum: f32,
        speculative_sum: f32,
        meter_pending: Option<crate::DynamicsMeter>,
        begins: Arc<AtomicUsize>,
        commits: Arc<AtomicUsize>,
    }

    impl crate::PreparedOwnedProcessorRuntime for DirectCommitProbeFactory {
        fn supports_smoothed_bypass(&self) -> bool {
            true
        }
        fn supports_power_off(&self) -> bool {
            true
        }
        fn runtime_version(&self) -> u32 {
            1
        }
        fn declared_pair_bytes(&self) -> usize {
            std::mem::size_of::<DirectCommitProbeRuntime>()
        }
        fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, DeviceContractError> {
            Ok(Box::new(DirectCommitProbeRuntime {
                supports_direct: self.supports_direct,
                direct: false,
                committed_sum: 0.0,
                speculative_sum: 0.0,
                meter_pending: None,
                begins: Arc::clone(&self.begins),
                commits: Arc::clone(&self.commits),
            }))
        }
        fn output_tail(&self) -> OutputTail {
            OutputTail::Finite { max_tail_frames: 0 }
        }
        fn algorithmic_latency_frames(&self) -> Option<u32> {
            Some(0)
        }
    }

    impl OwnedProcessorRuntime for DirectCommitProbeRuntime {
        fn fixed_storage_pair_bytes(&self) -> Option<usize> {
            Some(std::mem::size_of::<Self>())
        }
        fn begin_block(&mut self) {
            self.begins.fetch_add(1, Ordering::Relaxed);
            if !self.direct {
                self.speculative_sum = self.committed_sum;
            }
        }
        fn process_block(
            &mut self,
            frames: &mut [StereoFrame],
            _resources: &dyn crate::DeviceResources,
        ) {
            for frame in frames {
                self.speculative_sum += frame[0];
                frame[0] += self.speculative_sum * 0.25;
                frame[1] += self.speculative_sum * 0.25;
            }
            self.meter_pending = Some(crate::DynamicsMeter {
                reduction_db: [1.5, 1.5],
                clipped: false,
                post_input_peak: 0.75,
            });
        }
        fn commit_block(&mut self) {
            self.commits.fetch_add(1, Ordering::Relaxed);
            if !self.direct {
                self.committed_sum = self.speculative_sum;
            }
        }
        fn rollback_block(&mut self) {
            if !self.direct {
                self.speculative_sum = self.committed_sum;
            }
        }
        fn set_direct_commit(&mut self, enabled: bool) -> bool {
            if !self.supports_direct {
                return false;
            }
            if !enabled && self.direct {
                self.committed_sum = self.speculative_sum;
            }
            self.direct = enabled;
            true
        }
        fn reset(&mut self) {
            self.committed_sum = 0.0;
            self.speculative_sum = 0.0;
            self.meter_pending = None;
        }
        fn committed_is_quiescent(&self) -> bool {
            let sum = if self.direct {
                self.speculative_sum
            } else {
                self.committed_sum
            };
            sum == 0.0
        }
        fn speculative_is_quiescent(&self) -> bool {
            self.speculative_sum == 0.0
        }
        fn take_dynamics_meter(&mut self) -> Option<crate::DynamicsMeter> {
            self.meter_pending.take()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn probe_instance(
        device_id: u64,
        supports_direct: bool,
        begins: &Arc<AtomicUsize>,
        commits: &Arc<AtomicUsize>,
    ) -> PreparedRuntimeInstance {
        PreparedRuntimeInstance {
            modulation: None,
            automation: PreparedParameterAutomation::default(),
            meter: Arc::new(DeviceMeter::default()),
            owner: ProcessorChainOwner::Main,
            device_id,
            device_type: DeviceTypeId::from_static("hex.test.direct"),
            matrix: StereoMatrix::identity(),
            bypassed: false,
            sample_rate: 48_000,
            configuration: None,
            definition: Some(PreparedProcessorFactory::Owned(Arc::new(
                DirectCommitProbeFactory {
                    supports_direct,
                    begins: Arc::clone(begins),
                    commits: Arc::clone(commits),
                },
            ))),
        }
    }

    #[test]
    fn container_blends_the_complete_unit_before_the_next_sibling() {
        let count = Arc::new(AtomicUsize::new(0));
        let probe = |id| probe_instance(id, false, &count, &count);
        let mut parent = probe(1);
        parent.definition = Some(PreparedProcessorFactory::Owned(Arc::new(
            crate::container::PreparedContainer::new(50.0, 2).unwrap(),
        )));
        for split in [false, true] {
            let mut chain = NativeRuntimeChain::new_prepared(vec![
                parent.clone(),
                probe(2),
                probe(3),
                probe(4),
            ])
            .unwrap();
            let mut frames = [[1.0, -1.0]];
            chain.begin_block();
            if split {
                for stage in 0..4 {
                    chain
                        .process_range_tapped_with_context(
                            stage..stage + 1,
                            &mut frames,
                            StageProcessContext::new(0, None, None),
                            &mut |_, _, _, _, _, _| {},
                        )
                        .unwrap();
                }
            } else {
                chain.process_block(&mut frames).unwrap();
            }
            // Each probe adds a quarter of its left input to both channels.
            let wet = 1.25 * 1.25;
            let blended = 0.5 + wet * 0.5;
            assert_eq!(frames, [[blended * 1.25, blended * 1.25 - 2.0]]);
        }
    }

    #[test]
    fn reserved_bypass_suspends_after_commit_and_can_wake_on_live_input() {
        use hex_lattice_contract::DeviceAutomationTarget;
        for direct in [false, true] {
            let begins = Arc::new(AtomicUsize::new(0));
            let commits = Arc::new(AtomicUsize::new(0));
            let mut instance = probe_instance(1, direct, &begins, &commits);
            instance
                .automation
                .prepare_external_host(DeviceAutomationTarget::HostBypass)
                .unwrap();
            instance.automation.arm_all_prepared_inputs().unwrap();
            let identity = ProcessorInstanceIdentity {
                owner: instance.owner,
                device_id: instance.device_id,
            };
            let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
            chain.set_direct_commit(direct);
            let render = |chain: &mut NativeRuntimeChain, bypassed, frames: &mut [StereoFrame]| {
                let batch = NativeTransientBatch::single(
                    identity,
                    NativeTransientOperation::Set(NativeTransientValue::HostBypass(bypassed)),
                );
                chain.begin_block();
                chain
                    .process_range_tapped_with_context(
                        0..1,
                        frames,
                        StageProcessContext::new(0, None, None).with_transient_batch(Some(&batch)),
                        &mut |_, _, _, _, _, _| {},
                    )
                    .unwrap();
            };
            render(&mut chain, false, &mut [[1.0; 2]; 8]);
            chain.commit_block();
            assert!(!chain.committed_range_is_quiescent(0..1));
            render(&mut chain, true, &mut [[1.0; 2]; 240]);
            chain.commit_block();
            assert!(chain.committed_range_is_quiescent(0..1));
            let before = (
                begins.load(Ordering::Relaxed),
                commits.load(Ordering::Relaxed),
            );
            let mut dry = [[1.0; 2]; 32];
            render(&mut chain, true, &mut dry);
            chain.commit_block();
            assert_eq!(dry, [[1.0; 2]; 32]);
            assert_eq!(
                before,
                (
                    begins.load(Ordering::Relaxed),
                    commits.load(Ordering::Relaxed)
                )
            );
            if !direct {
                render(&mut chain, false, &mut [[1.0; 2]; 8]);
                chain.rollback_block();
            }
            let mut fresh = [[1.0; 2]; 24];
            render(&mut chain, false, &mut fresh);
            chain.commit_block();
            assert_eq!(fresh[0], [1.0 + 0.25 / 24.0; 2]);
            assert_eq!(fresh[23], [7.0; 2]);
        }
    }

    #[test]
    fn empty_chain_block_processing_passes_audio_unchanged() {
        let mut chain = NativeRuntimeChain::empty();
        let mut block = [[0.25, -0.5]; 4];
        chain.begin_block();
        chain
            .process_block(&mut block)
            .expect("process empty chain");
        chain.commit_block();
        assert_eq!(block, [[0.25, -0.5]; 4]);
        chain.rollback_block();
        chain.reset();
    }

    #[test]
    fn direct_commit_skips_opt_in_transactions_preserves_non_opt_in_and_flushes_on_disable() {
        let opt_in_begins = Arc::new(AtomicUsize::new(0));
        let opt_in_commits = Arc::new(AtomicUsize::new(0));
        let fallback_begins = Arc::new(AtomicUsize::new(0));
        let fallback_commits = Arc::new(AtomicUsize::new(0));

        // Pure opt-in chain skips both begin_block and commit_block completely.
        let mut fast = NativeRuntimeChain::new_prepared(vec![probe_instance(
            1,
            true,
            &opt_in_begins,
            &opt_in_commits,
        )])
        .expect("opt-in chain");
        let mut reference = NativeRuntimeChain::new_prepared(vec![probe_instance(
            1,
            true,
            &Arc::new(AtomicUsize::new(0)),
            &Arc::new(AtomicUsize::new(0)),
        )])
        .expect("reference chain");
        fast.set_direct_commit(true);
        assert!(fast.committed_range_is_quiescent(0..1));

        for step in 0..4 {
            let input = [[0.25 * (step + 1) as f32, -0.1]; 4];
            let mut actual = input;
            let mut expected = input;
            fast.begin_block();
            fast.process_block(&mut actual).expect("fast process");
            fast.commit_block();
            reference.begin_block();
            reference.process_block(&mut expected).expect("ref process");
            reference.commit_block();
            assert_eq!(actual, expected);
            assert!(!fast.committed_range_is_quiescent(0..1));
        }
        assert_eq!(opt_in_begins.load(Ordering::Relaxed), 0);
        assert_eq!(opt_in_commits.load(Ordering::Relaxed), 0);

        // Disabling direct-commit flushes committed state and restores rollback semantics.
        fast.set_direct_commit(false);
        assert!(!fast.committed_range_is_quiescent(0..1));
        let mut rolled_back = [[10.0, -10.0]; 4];
        fast.begin_block();
        fast.process_block(&mut rolled_back)
            .expect("speculative process");
        fast.rollback_block();

        let mut after_actual = [[0.5, 0.5]; 4];
        let mut after_expected = after_actual;
        fast.begin_block();
        fast.process_block(&mut after_actual)
            .expect("post-rollback fast");
        fast.commit_block();
        reference.begin_block();
        reference
            .process_block(&mut after_expected)
            .expect("post-rollback ref");
        reference.commit_block();
        assert_eq!(after_actual, after_expected);

        // Mixed chain: opt-in entry still skips begin/commit while non-participating entry keeps them.
        let mut mixed = NativeRuntimeChain::new_prepared(vec![
            probe_instance(1, true, &opt_in_begins, &opt_in_commits),
            probe_instance(2, false, &fallback_begins, &fallback_commits),
        ])
        .expect("mixed chain");
        let before_opt_begins = opt_in_begins.load(Ordering::Relaxed);
        let before_opt_commits = opt_in_commits.load(Ordering::Relaxed);
        mixed.set_direct_commit(true);
        let mut block = [[0.2, -0.2]; 4];
        mixed.begin_block();
        mixed.process_block(&mut block).expect("mixed process");
        mixed.commit_block();
        assert_eq!(opt_in_begins.load(Ordering::Relaxed), before_opt_begins);
        assert_eq!(opt_in_commits.load(Ordering::Relaxed), before_opt_commits);
        assert_eq!(fallback_begins.load(Ordering::Relaxed), 1);
        assert_eq!(fallback_commits.load(Ordering::Relaxed), 1);
    }
}
