//! Native provider dispatch and host trim helpers for [`super::NativeRuntimeChain`].

use super::*;

pub(super) struct NativeProviderContext<'a> {
    pub(super) modulation_inputs: crate::ModulationInputs<'a>,
    pub(super) key: Option<&'a [StereoFrame]>,
    pub(super) clock: Option<&'a dyn NativeInstrumentClock>,
    pub(super) output_clock: Option<&'a dyn NativeInstrumentClock>,
    pub(super) input: Option<NativeTransientValue>,
    pub(super) batch: Option<&'a NativeTransientBatch>,
    pub(super) external: Option<&'a dyn ExternalParameterAutomation>,
}

impl NativeRuntimeChain {
    pub(super) fn process_native_provider(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        context: NativeProviderContext<'_>,
    ) -> Result<(), DeviceContractError> {
        let NativeProviderContext {
            modulation_inputs,
            key,
            clock,
            output_clock,
            input,
            batch,
            external,
        } = context;
        let host_in_input = input.or_else(|| {
            batch
                .and_then(|b| {
                    b.operation_for(hex_lattice_contract::DeviceAutomationTarget::HostInputGain)
                })
                .and_then(NativeTransientOperation::value)
        });
        let modulates_input = entry.modulates_host_input();
        let mut values = (modulates_input
            || (!entry.automation.parameter_ids().is_empty() && !entry.automation_frozen))
            .then(|| {
                entry.automation.block_with_optional_external(
                    clock,
                    frames.len(),
                    host_in_input,
                    external,
                )
            })
            .transpose()?;
        if let Some(values) = &mut values
            && !values.parameter_ids().is_empty()
            && !frames.is_empty()
        {
            values.edit = entry.scratch_edit;
            entry.scratch_edit.advance(clock, frames.len());
            if entry.direct_fast_eligible() {
                entry.committed_edit = entry.scratch_edit;
            }
        }
        let input_stage = values.as_ref().filter(|_| modulates_input);
        let base_upstream = values
            .as_ref()
            .map(|value| value as &dyn NativeParameterAutomation);
        use host_output_gain_ramp::TransientGain;
        let host_values = entry
            .modulates_host_output()
            .then(|| {
                entry.automation.block_with_optional_external(
                    output_clock,
                    frames.len(),
                    input,
                    external,
                )
            })
            .transpose()?;
        let transient = entry.scratch_transient_output_gain;
        let host_target = hex_lattice_contract::DeviceAutomationTarget::HostOutputGain;
        if host_values.is_some()
            && !frames.is_empty()
            && transient == TransientGain::Follow
            && input.is_some_and(|input| input.target() == host_target)
        {
            entry.scratch_output_gain_ramp = host_output_gain_ramp::OutputGainRamp::INACTIVE;
        }
        let runtime = &mut entry.runtime;
        if let Some(modulation) = entry
            .modulation
            .as_mut()
            .filter(|_| !entry.automation_frozen)
        {
            let mod_batch_overlay = if let Some(batch) = batch {
                let program_ids = modulation.program().parameter_ids();
                TransientBatchAutomation::from_batch_filtered(base_upstream, batch, |id| {
                    program_ids.binary_search(&id).is_ok()
                })?
            } else {
                None
            };
            let mod_upstream = mod_batch_overlay
                .as_ref()
                .map(|overlay| overlay as &dyn NativeParameterAutomation)
                .or(base_upstream);
            let tap_required = input_stage.is_some() && modulation.follows_input();
            let chunk_frames = if tap_required {
                modulation
                    .chunk_frames()
                    .min(host_input_gain_modulation::TAP_FRAMES)
            } else {
                modulation.chunk_frames()
            };
            let mut offset = 0usize;
            for chunk in frames.chunks_mut(chunk_frames) {
                let end = offset
                    .checked_add(chunk.len())
                    .ok_or(DeviceContractError::InvalidDescriptor)?;
                let shifted = clock.map(|clock| OffsetClock { clock, offset });
                let chunk_clock = shifted
                    .as_ref()
                    .map(|clock| clock as &dyn NativeInstrumentClock);
                let shifted_values =
                    mod_upstream.map(|values| OffsetParameterValues { values, offset });
                let chunk_values = shifted_values
                    .as_ref()
                    .map(|values| values as &dyn NativeParameterAutomation);
                let chunk_key = key
                    .map(|key| {
                        key.get(offset..end)
                            .ok_or(DeviceContractError::InvalidDescriptor)
                    })
                    .transpose()?;
                let mut tap;
                let follower_input = if let Some(input) = input_stage.filter(|_| tap_required) {
                    tap = [[0.0; 2]; host_input_gain_modulation::TAP_FRAMES];
                    let tap = &mut tap[..chunk.len()];
                    host_input_gain_modulation::prepare_tap(
                        tap,
                        chunk,
                        entry.input_gain,
                        input,
                        offset,
                        entry.scratch_matrix_ramp,
                        entry.matrix,
                    );
                    Some(&*tap)
                } else {
                    None
                };
                modulation.render_audio_chunk(
                    chunk,
                    crate::modulation_runtime::AudioTaps {
                        local: follower_input,
                        routed: modulation_inputs.window(offset..end)?,
                    },
                    chunk_values,
                    chunk_clock,
                    |chunk, values| {
                        if let Some(input) = input_stage {
                            if let Some(gain) =
                                host_input_gain_modulation::apply(input, values, offset, chunk)?
                            {
                                entry.scratch_host_gains[0] = gain;
                            }
                            if entry.metering {
                                entry.meter.observe_input(chunk);
                            }
                            entry.scratch_matrix_ramp.apply_block(entry.matrix, chunk);
                        }
                        let unmodulated_overlay = if let Some(batch) = batch {
                            let modulated_ids = values.parameter_ids();
                            TransientBatchAutomation::from_batch_filtered(
                                Some(values),
                                batch,
                                |id| modulated_ids.binary_search(&id).is_err(),
                            )?
                        } else {
                            None
                        };
                        let provider_values: &dyn NativeParameterAutomation = unmodulated_overlay
                            .as_ref()
                            .map_or(values as &dyn NativeParameterAutomation, |overlay| {
                                overlay as &dyn NativeParameterAutomation
                            });
                        if let Some(key) = chunk_key {
                            runtime.process_auxiliary(
                                StereoAuxiliaryBlock::paired(chunk, key),
                                chunk_clock,
                                (!provider_values.parameter_ids().is_empty())
                                    .then_some(provider_values),
                                entry.bypassed,
                            )
                        } else if provider_values.parameter_ids().is_empty() {
                            if entry.bypassed {
                                runtime.process_bypassed_with_clock(chunk, chunk_clock)
                            } else {
                                runtime.process_with_clock(chunk, chunk_clock)
                            }
                        } else {
                            runtime.process_automation(
                                chunk,
                                chunk_clock,
                                provider_values,
                                entry.bypassed,
                            )
                        }?;
                        if let Some(host) = host_values.as_ref()
                            && let Some(gain) = host_output_gain_ramp::apply_modulated(
                                &mut entry.scratch_output_gain_ramp,
                                transient,
                                host,
                                values,
                                offset,
                                chunk,
                            )?
                        {
                            entry.scratch_host_gains[1] = gain;
                        }
                        Ok(())
                    },
                )?;
                offset = end;
            }
            if host_values.is_some() && !frames.is_empty() {
                host_output_gain_ramp::finish_release(entry);
            }
            Ok(())
        } else {
            let batch_overlay = if let Some(batch) = batch.filter(|_| !entry.automation_frozen) {
                TransientBatchAutomation::from_batch(base_upstream, batch)?
            } else {
                None
            };
            let upstream = batch_overlay
                .as_ref()
                .map(|overlay| overlay as &dyn NativeParameterAutomation)
                .or(base_upstream);
            if let Some(key) = key {
                runtime.process_auxiliary(
                    StereoAuxiliaryBlock::paired(frames, key),
                    clock,
                    upstream,
                    entry.bypassed,
                )
            } else if let Some(values) = upstream {
                runtime.process_automation(frames, clock, values, entry.bypassed)
            } else if entry.bypassed {
                runtime.process_bypassed_with_clock(frames, clock)
            } else {
                runtime.process_with_clock(frames, clock)
            }
        }
    }

    pub(super) fn apply_host_gain(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        input: bool,
        transient: Option<NativeTransientValue>,
        external: Option<&dyn ExternalParameterAutomation>,
    ) -> Result<(), DeviceContractError> {
        let index = if input { 0 } else { 1 };
        let base = if input {
            entry.input_gain
        } else {
            entry.output_gain
        };
        let target = if input {
            hex_lattice_contract::DeviceAutomationTarget::HostInputGain
        } else {
            hex_lattice_contract::DeviceAutomationTarget::HostOutputGain
        };
        use host_output_gain_ramp::TransientGain;
        if !input
            && !entry.automation_frozen
            && let TransientGain::Held(gain) = entry.scratch_transient_output_gain
        {
            if let Some(external) = external {
                entry
                    .automation
                    .block_with_external(clock, frames.len(), None, external)?;
            }
            if let Some(applied) = entry.scratch_output_gain_ramp.apply(gain.linear(), frames) {
                entry.scratch_host_gains[index] = applied;
            }
            return Ok(());
        }
        if entry.automation_frozen
            || (!entry.automation.has_host_target(target)
                && transient.is_none_or(|value| value.target() != target))
        {
            let gain = if entry.automation_frozen {
                entry.committed_host_gains[index]
            } else {
                base
            };
            // Static HostOutputGain uses the 5 ms OutputGainRamp across compatible
            // handoffs and transient trims. Static HostInputGain intentionally does
            // not share OutputGainRamp: it feeds nonlinear drive/threshold stages,
            // is not a transient preview target, and incompatible static input-gain
            // edits rely on the chain's de-click cut while automated/modulated input
            // gain runs per-sample via `host_input_gain_modulation` / `host_gain_at`.
            if !input && !entry.automation_frozen {
                if let Some(gain) = entry.scratch_output_gain_ramp.apply(gain, frames) {
                    entry.scratch_host_gains[index] = gain;
                    host_output_gain_ramp::finish_release(entry);
                }
            } else {
                if gain != 1.0 {
                    for frame in frames.iter_mut() {
                        frame[0] *= gain;
                        frame[1] *= gain;
                    }
                }
                if !frames.is_empty() {
                    entry.scratch_host_gains[index] = gain;
                }
            }
            return Ok(());
        }
        let values = entry.automation.block_with_optional_external(
            clock,
            frames.len(),
            transient,
            external,
        )?;
        let releasing = !input && entry.scratch_transient_output_gain == TransientGain::Releasing;
        let live_input = transient.is_some_and(|input| input.target() == target);
        if !input && !releasing && live_input && !frames.is_empty() {
            entry.scratch_output_gain_ramp = host_output_gain_ramp::OutputGainRamp::INACTIVE;
        }
        let ramping = !input && (releasing || entry.scratch_output_gain_ramp.active());
        if !ramping && let Some(gain) = values.host_gain_constant_in_block(target, base) {
            if gain != 1.0 {
                for frame in frames.iter_mut() {
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
            }
            if !frames.is_empty() {
                entry.scratch_host_gains[index] = gain;
            }
        } else {
            let mut cursor = values.host_gain_cursor(target, base);
            for (offset, frame) in frames.iter_mut().enumerate() {
                let mut gain = cursor.next_linear(offset);
                if ramping {
                    gain = entry.scratch_output_gain_ramp.next(gain);
                }
                if gain != 1.0 {
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
                entry.scratch_host_gains[index] = gain;
            }
        }
        if releasing && !frames.is_empty() {
            host_output_gain_ramp::finish_release(entry);
        }
        Ok(())
    }
}
