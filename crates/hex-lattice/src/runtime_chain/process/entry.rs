mod native;

use super::*;

impl NativeRuntimeChain {
    pub(super) fn process_entries_tapped(
        entries: &mut [RuntimeEntry],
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
        for entry in entries {
            observer(
                entry.owner,
                entry.device_id,
                entry.device_type,
                NodeSignalPhase::Input,
                frame_offset,
                frames,
            );
            Self::process_entry(entry, frames, clock, output_clock)?;
            observer(
                entry.owner,
                entry.device_id,
                entry.device_type,
                NodeSignalPhase::Output,
                frame_offset,
                frames,
            );
        }
        Ok(())
    }

    pub(super) fn process_entries(
        entries: &mut [RuntimeEntry],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        for entry in entries {
            Self::process_entry(entry, frames, clock, output_clock)?;
        }
        Ok(())
    }

    pub(super) fn process_entries_observed(
        entries: &mut [RuntimeEntry],
        frames: &mut [StereoFrame],
        frame_offset: usize,
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
        observer: &mut impl FnMut(ProcessorChainOwner, u64, DeviceTypeId, usize, &[StereoFrame]),
    ) -> Result<(), DeviceContractError> {
        for entry in entries {
            Self::process_entry(entry, frames, clock, output_clock)?;
            observer(
                entry.owner,
                entry.device_id,
                entry.device_type,
                frame_offset,
                frames,
            );
        }
        Ok(())
    }

    fn process_entry(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        output_clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        let _ = Self::process_entry_with_foreign(
            entry,
            frames,
            EntryProcessContext {
                modulation_inputs: crate::ModulationInputs::default(),
                key: None,
                frame_offset: 0,
                clock,
                output_clock,
                foreign: &mut RefuseForeign,
                input: None,
                output_gain_op: None,
                batch: None,
                external: None,
            },
        )?;
        Ok(())
    }

    pub(super) fn process_entry_with_foreign(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        context: EntryProcessContext<'_>,
    ) -> Result<bool, DeviceContractError> {
        // Opt-in wall-time sampling only when metering is active on the applied
        // live playback owner and the profiler has enabled this device's meter.
        let work_timing = if entry.metering {
            entry
                .meter
                .render_work()
                .requested_epoch()
                .map(|epoch| (epoch, std::time::Instant::now()))
        } else {
            None
        };
        let result = Self::process_entry_with_foreign_body(entry, frames, context);
        if let Some((epoch, started)) = work_timing
            && result.is_ok()
        {
            let elapsed_ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            entry.track_work.record(elapsed_ns);
            entry
                .meter
                .render_work()
                .publish(epoch, elapsed_ns, frames.len(), entry.sample_rate);
        }
        result
    }

    fn process_entry_with_foreign_body(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        context: EntryProcessContext<'_>,
    ) -> Result<bool, DeviceContractError> {
        if !entry.automation.has_host_bypass() || frames.is_empty() {
            return Self::process_entry_with_foreign_run(entry, frames, context);
        }
        if entry.automation_frozen {
            let saved_bypassed = entry.bypassed;
            entry.bypassed = entry.committed_effective_bypassed;
            let result = Self::process_entry_with_foreign_run(entry, frames, context);
            entry.bypassed = saved_bypassed;
            return result;
        }
        let EntryProcessContext {
            modulation_inputs,
            key,
            frame_offset,
            clock,
            output_clock,
            foreign,
            input,
            output_gain_op,
            batch,
            external,
        } = context;
        let bypass_input = input.or_else(|| {
            batch
                .and_then(|b| {
                    b.operation_for(hex_lattice_contract::DeviceAutomationTarget::HostBypass)
                })
                .and_then(NativeTransientOperation::value)
        });
        let is_foreign = matches!(entry.runtime, RuntimeOwnership::Foreign(_));
        let can_smooth = !is_foreign;
        let ext_window = external.filter(|window| {
            window.identity.owner() == entry.owner && window.identity.device_id() == entry.device_id
        });
        let seg = if let Some(window) = ext_window {
            let start = frame_offset
                .checked_sub(window.frame_offset)
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            let end = start
                .checked_add(frames.len())
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            if end > window.values.frames() {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            Some(ExternalSegment {
                values: window.values,
                start,
                frames: frames.len(),
            })
        } else {
            None
        };
        const MAX_HOST_BYPASS_RUNS_PER_BATCH: usize = 64;
        let mut runs = [(false, 0usize, 0usize); MAX_HOST_BYPASS_RUNS_PER_BATCH];
        let mut offset = 0usize;
        let mut ran_unbypassed = false;
        while offset < frames.len() {
            let run_count = {
                let block = entry.automation.block_with_optional_external(
                    clock,
                    frames.len(),
                    bypass_input,
                    seg.as_ref().map(|s| s as &dyn ExternalParameterAutomation),
                )?;
                let mut count = 0usize;
                if offset == 0
                    && let Some(constant) = block.host_bypass_constant_in_block(entry.bypassed)
                {
                    runs[0] = (constant, 0, frames.len());
                    count = 1;
                } else {
                    let mut cursor = offset;
                    while cursor < frames.len() && count < MAX_HOST_BYPASS_RUNS_PER_BATCH {
                        let first = block.host_bypass_at(cursor).unwrap_or(entry.bypassed);
                        let mut end = cursor + 1;
                        while end < frames.len()
                            && block.host_bypass_at(end).unwrap_or(entry.bypassed) == first
                        {
                            end += 1;
                        }
                        runs[count] = (first, cursor, end);
                        count += 1;
                        cursor = end;
                    }
                }
                count
            };
            for &(run_bypassed, run_start, run_end) in &runs[..run_count] {
                if !entry.scratch_bypass_initialized {
                    entry.scratch_bypass_initialized = true;
                    entry.scratch_effective_bypassed = run_bypassed;
                } else if run_bypassed != entry.scratch_effective_bypassed {
                    if !run_bypassed && entry.scratch_cold {
                        entry.scratch_bypass_ramp = bypass_ramp::BypassRamp::fresh_power_on(
                            entry.algorithmic_latency_frames.unwrap_or(0),
                            entry.sample_rate,
                        );
                    } else if can_smooth {
                        entry.scratch_bypass_ramp = bypass_ramp::BypassRamp::inherited(
                            entry.scratch_bypass_ramp,
                            entry.scratch_effective_bypassed,
                            run_bypassed,
                            entry.sample_rate,
                        );
                    }
                    entry.scratch_effective_bypassed = run_bypassed;
                }
                if !run_bypassed && entry.scratch_cold {
                    if !entry.direct_commit {
                        entry.runtime.begin();
                    }
                    entry.scratch_cold = false;
                }
                let shifted_clock = clock.map(|c| OffsetClock {
                    clock: c,
                    offset: run_start,
                });
                let shifted_output_clock = output_clock.map(|c| OffsetClock {
                    clock: c,
                    offset: run_start,
                });
                let shifted_frame_offset = frame_offset
                    .checked_add(run_start)
                    .ok_or(DeviceContractError::InvalidDescriptor)?;
                let saved_bypassed = entry.bypassed;
                entry.bypassed = entry.scratch_effective_bypassed;
                let result = Self::process_entry_with_foreign_run(
                    entry,
                    &mut frames[run_start..run_end],
                    EntryProcessContext {
                        modulation_inputs: modulation_inputs.window(run_start..run_end)?,
                        key: key.map(|k| &k[run_start..run_end]),
                        frame_offset: shifted_frame_offset,
                        clock: shifted_clock
                            .as_ref()
                            .map(|c| c as &dyn NativeInstrumentClock),
                        output_clock: shifted_output_clock
                            .as_ref()
                            .map(|c| c as &dyn NativeInstrumentClock),
                        foreign,
                        input,
                        output_gain_op,
                        batch,
                        external,
                    },
                );
                entry.bypassed = saved_bypassed;
                ran_unbypassed |= result?;
                offset = run_end;
            }
        }
        Ok(ran_unbypassed)
    }

    fn process_entry_with_foreign_run(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        context: EntryProcessContext<'_>,
    ) -> Result<bool, DeviceContractError> {
        let EntryProcessContext {
            modulation_inputs,
            key,
            frame_offset,
            clock,
            output_clock,
            foreign,
            input,
            output_gain_op,
            batch,
            external,
        } = context;
        let active_run = !frames.is_empty() && !entry.bypassed;
        if active_run && let Some(operation) = output_gain_op {
            host_output_gain_ramp::stage_transient(entry, operation)?;
        }
        let aligned = entry.scratch_aligned_dry.is_some();
        let aligned_bypass = aligned && entry.bypassed && !entry.can_suspend_run();
        if !entry.scratch_bypass_ramp.is_active() && !aligned_bypass {
            if !entry.dry_run()
                && !entry.direct_commit
                && let Some(history) = &mut entry.scratch_aligned_dry
            {
                history.advance_discard(frames);
            }
            Self::process_entry_with_foreign_inner(
                entry,
                frames,
                EntryProcessContext {
                    modulation_inputs,
                    key,
                    frame_offset,
                    clock,
                    output_clock,
                    foreign,
                    input,
                    output_gain_op: None,
                    batch,
                    external,
                },
            )?;
            return Ok(active_run);
        }
        let mut offset = 0;
        while (aligned_bypass || entry.scratch_bypass_ramp.is_active()) && offset < frames.len() {
            const CHUNK: usize = 64;
            let mut count = (frames.len() - offset).min(CHUNK);
            if !aligned || entry.supports_power_off && !aligned_bypass {
                count = count.min(entry.scratch_bypass_ramp.remaining());
            }
            let end = offset + count;
            let mut dry = [[0.0; 2]; CHUNK];
            dry[..count].copy_from_slice(&frames[offset..end]);
            if let Some(history) = &mut entry.scratch_aligned_dry {
                for frame in &mut dry[..count] {
                    *frame = history.advance(*frame);
                }
            }
            let shifted_clock = clock.map(|clock| OffsetClock { clock, offset });
            let shifted_output_clock = output_clock.map(|clock| OffsetClock { clock, offset });
            let shifted_frame_offset = frame_offset
                .checked_add(offset)
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            let bypassed = entry.bypassed;
            let aligned_metering = aligned && entry.metering;
            if aligned_metering {
                entry.meter.observe_input(&frames[offset..end]);
                entry.metering = false;
            }
            entry.bypassed = false;
            let result = Self::process_entry_with_foreign_inner(
                entry,
                &mut frames[offset..end],
                EntryProcessContext {
                    modulation_inputs: modulation_inputs.window(offset..end)?,
                    key: key.map(|key| &key[offset..end]),
                    frame_offset: shifted_frame_offset,
                    clock: shifted_clock
                        .as_ref()
                        .map(|c| c as &dyn NativeInstrumentClock),
                    output_clock: shifted_output_clock
                        .as_ref()
                        .map(|c| c as &dyn NativeInstrumentClock),
                    foreign,
                    input,
                    output_gain_op: None,
                    batch,
                    external,
                },
            );
            entry.bypassed = bypassed;
            entry.metering |= aligned_metering;
            result?;
            for (wet, dry) in frames[offset..end].iter_mut().zip(&dry[..count]) {
                let mix = entry.scratch_bypass_ramp.next(bypassed);
                if aligned && mix == 0.0 {
                    *wet = *dry;
                } else if !aligned || mix != 1.0 {
                    for channel in 0..2 {
                        wet[channel] = dry[channel] + (wet[channel] - dry[channel]) * mix;
                    }
                }
            }
            if aligned_metering {
                entry.meter.observe_output(&frames[offset..end]);
            }
            offset = end;
        }
        if offset == frames.len() {
            return Ok(active_run);
        }
        if !entry.dry_run()
            && let Some(history) = &mut entry.scratch_aligned_dry
        {
            history.advance_discard(&frames[offset..]);
        }
        let shifted_clock = clock.map(|clock| OffsetClock { clock, offset });
        let shifted_output_clock = output_clock.map(|clock| OffsetClock { clock, offset });
        let rest = modulation_inputs.window(offset..frames.len())?;
        Self::process_entry_with_foreign_inner(
            entry,
            &mut frames[offset..],
            EntryProcessContext {
                modulation_inputs: rest,
                key: key.map(|key| &key[offset..]),
                frame_offset: frame_offset
                    .checked_add(offset)
                    .ok_or(DeviceContractError::InvalidDescriptor)?,
                clock: shifted_clock
                    .as_ref()
                    .map(|c| c as &dyn NativeInstrumentClock),
                output_clock: shifted_output_clock
                    .as_ref()
                    .map(|c| c as &dyn NativeInstrumentClock),
                foreign,
                input,
                output_gain_op: None,
                batch,
                external,
            },
        )?;
        Ok(active_run)
    }

    pub(crate) fn process_entry_with_foreign_inner(
        entry: &mut RuntimeEntry,
        frames: &mut [StereoFrame],
        context: EntryProcessContext<'_>,
    ) -> Result<(), DeviceContractError> {
        let EntryProcessContext {
            modulation_inputs,
            key,
            frame_offset,
            clock,
            output_clock,
            foreign,
            input,
            output_gain_op: _,
            batch,
            external,
        } = context;
        let external = external.filter(|window| {
            !entry.automation_frozen
                && window.identity.owner() == entry.owner
                && window.identity.device_id() == entry.device_id
        });
        let segment = if let Some(window) = external {
            let start = frame_offset
                .checked_sub(window.frame_offset)
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            let end = start
                .checked_add(frames.len())
                .ok_or(DeviceContractError::InvalidDescriptor)?;
            if end > window.values.frames() {
                return Err(DeviceContractError::InvalidDescriptor);
            }
            Some(ExternalSegment {
                values: window.values,
                start,
                frames: frames.len(),
            })
        } else {
            None
        };
        let external = segment
            .as_ref()
            .map(|segment| segment as &dyn ExternalParameterAutomation);
        let is_foreign = matches!(entry.runtime, RuntimeOwnership::Foreign(_));
        if key.is_some()
            && ((!is_foreign && !entry.runtime.is_stateful()) || !entry.matrix.is_identity())
        {
            return Err(DeviceContractError::UnsupportedProcessingClass);
        }
        if entry.dry_run() {
            if entry.metering {
                entry.meter.observe_input(frames);
            }
            if let Some(history) = &mut entry.scratch_aligned_dry {
                for frame in frames.iter_mut() {
                    *frame = history.advance(*frame);
                }
            }
            if entry.metering {
                entry.meter.observe_output(frames);
            }
            return Ok(());
        }
        let host_in_transient = input.or_else(|| {
            batch
                .and_then(|b| {
                    b.operation_for(hex_lattice_contract::DeviceAutomationTarget::HostInputGain)
                })
                .and_then(NativeTransientOperation::value)
        });
        let modulates_input = entry.modulates_host_input();
        if !entry.bypassed && !is_foreign && !modulates_input {
            Self::apply_host_gain(entry, frames, clock, true, host_in_transient, external)?;
        }
        if entry.metering && !modulates_input {
            if is_foreign {
                entry
                    .meter
                    .observe_input_with_gain(frames, entry.input_gain);
            } else {
                entry.meter.observe_input(frames);
            }
        }
        let mut foreign_applies_output_gain = false;
        if let RuntimeOwnership::Foreign(runtime) = &mut entry.runtime {
            let configuration = entry
                .configuration
                .as_deref()
                .ok_or(DeviceContractError::ForeignProcessingUnavailable)?;
            let node = ForeignProcessorNode {
                owner: entry.owner,
                device_id: entry.device_id,
                device_type: entry.device_type,
                sample_rate: entry.sample_rate,
                configuration,
                prepared: runtime.prepared,
                automation: entry
                    .automation
                    .foreign()
                    .map(|program| {
                        program.borrow_for_effect_clock(if entry.automation_frozen {
                            None
                        } else {
                            clock.and_then(|clock| clock.authored_clock_epoch_at_offset(0))
                        })
                    })
                    .transpose()?,
                bypassed: entry.bypassed,
                input_gain: entry.input_gain,
                output_gain: if entry.automation_frozen {
                    entry.committed_host_gains[1]
                } else {
                    entry.output_gain
                },
            };
            foreign_applies_output_gain = foreign.returns_post_trim(node);
            // A failed stage supplies no new observation. Invalidate scratch
            // first so an earlier quiet state cannot mask renewed input.
            runtime.scratch_drained = false;
            // A detached tail retains its old program key while finishing any
            // partial PCM quantum. Its new input has no authored origin.
            let clock = if entry.automation_frozen && node.automation.is_some() {
                None
            } else {
                clock
            };
            if let Some(key) = key {
                foreign.process_segment_with_sidechain(
                    node,
                    frame_offset,
                    frames,
                    key,
                    &[],
                    clock,
                )?;
            } else if let Some(modulation) = &mut runtime.modulation {
                modulation.process_effect_segment(
                    node,
                    frames,
                    foreign,
                    crate::foreign_modulation::EffectSegment {
                        frame_offset,
                        clock,
                        modulation_inputs,
                        frozen: entry.automation_frozen,
                    },
                )?;
            } else {
                foreign.process_segment(node, frame_offset, frames, clock)?;
            }
            runtime.scratch_drained =
                matches!(runtime.prepared.output_tail(), OutputTail::Finite { .. })
                    && foreign.committed_tail_is_drained(node);
        } else if let Some(key) = key {
            if !entry.bypassed && !modulates_input {
                entry.scratch_matrix_ramp.apply_block(entry.matrix, frames);
            }
            Self::process_native_provider(
                entry,
                frames,
                native::NativeProviderContext {
                    modulation_inputs,
                    key: Some(key),
                    clock,
                    output_clock,
                    input,
                    batch,
                    external,
                },
            )?;
        } else if entry.bypassed {
            if entry.runtime.is_stateful() || entry.modulation.is_some() {
                if entry.matrix.is_identity() {
                    Self::process_native_provider(
                        entry,
                        frames,
                        native::NativeProviderContext {
                            modulation_inputs,
                            key: None,
                            clock,
                            output_clock,
                            input,
                            batch,
                            external,
                        },
                    )?;
                } else {
                    for (frame_index, frame) in frames.iter_mut().enumerate() {
                        let audible = *frame;
                        let mut internal = entry.matrix.apply(audible);
                        // Preserve the existing per-frame matrix/bypass path.
                        // A shifted view keeps clock offset zero meaningful.
                        let shifted = clock.map(|clock| OffsetClock {
                            clock,
                            offset: frame_index,
                        });
                        let shifted = shifted
                            .as_ref()
                            .map(|clock| clock as &dyn NativeInstrumentClock);
                        if entry.modulation.is_some() {
                            // A nonidentity matrix can coexist only with an
                            // unassigned bank. Advance it while the processor
                            // sees the same private input it would without it.
                            Self::process_native_provider(
                                entry,
                                std::slice::from_mut(&mut internal),
                                native::NativeProviderContext {
                                    modulation_inputs: modulation_inputs
                                        .window(frame_index..frame_index + 1)?,
                                    key: None,
                                    clock: shifted,
                                    output_clock: None,
                                    input: None,
                                    batch: None,
                                    external: None,
                                },
                            )?;
                        } else {
                            entry.runtime.process_bypassed_with_clock(
                                std::slice::from_mut(&mut internal),
                                shifted,
                            )?;
                        }
                        *frame = audible;
                    }
                }
            }
        } else {
            if !modulates_input {
                entry.scratch_matrix_ramp.apply_block(entry.matrix, frames);
            }
            Self::process_native_provider(
                entry,
                frames,
                native::NativeProviderContext {
                    modulation_inputs,
                    key: None,
                    clock,
                    output_clock,
                    input,
                    batch,
                    external,
                },
            )?;
        }
        if !entry.bypassed && !foreign_applies_output_gain && !entry.modulates_host_output() {
            Self::apply_host_gain(entry, frames, output_clock, false, input, external)?;
        } else if !entry.bypassed && foreign_applies_output_gain && !frames.is_empty() {
            entry.scratch_host_gains[1] = if entry.automation_frozen {
                entry.committed_host_gains[1]
            } else {
                entry.output_gain
            };
        }
        if entry.metering {
            entry.meter.observe_output(frames);
        }
        Ok(())
    }
}
