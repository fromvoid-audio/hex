//! `Hosting` entry points for manual base-state capture.
use super::*;

impl Hosting {
    /// Restore the exact canonical processing state into a private sibling of
    /// the installed source. The caller validates the editable SDK row before
    /// admission. Scratch preparation revalidates the original binary and the
    /// helper validates the parameter again on its own controller/processor.
    pub fn begin_manual_base_capture_on_control(
        &self,
        output: &mut PublicationControl,
        source: AppliedAudioSource,
        binding: Binding,
        canonical: &NativeDeviceState,
        id: u32,
        normalized: f64,
    ) -> Result<ManualBaseCapture, crate::prepared::NativeControlError> {
        self.begin_parameter_base_capture(
            output,
            source,
            binding,
            canonical,
            FlushPlan::manual_point(id, normalized)
                .map_err(crate::prepared::NativeControlError::failed)?,
            true,
        )
    }

    /// Isolate one stopped manual edit from canonical state. The exact idle
    /// source and epoch must remain current through capture and disposal.
    pub fn begin_idle_manual_base_capture_on_control(
        &self,
        output: &mut PublicationControl,
        source: AppliedAudioSource,
        binding: Binding,
        canonical: &NativeDeviceState,
        id: u32,
        normalized: f64,
    ) -> Result<ManualBaseCapture, crate::prepared::NativeControlError> {
        self.begin_parameter_base_capture(
            output,
            source,
            binding,
            canonical,
            FlushPlan::manual_point(id, normalized)
                .map_err(crate::prepared::NativeControlError::failed)?,
            false,
        )
    }

    /// Replay ordered native editor cohorts in a private sibling restored
    /// from the installed source's exact canonical base. Every cohort requires
    /// exact SDK readback before the next can run. The live program stays on
    /// the original worker. A returned capture grants state preparation only;
    /// the caller still owns editor-input conflict checks and publication.
    pub fn begin_ordered_manual_base_capture_on_control(
        &self,
        output: &mut PublicationControl,
        source: AppliedAudioSource,
        binding: Binding,
        canonical: &NativeDeviceState,
        cohorts: &[Vec<(u32, f64)>],
        playing: bool,
    ) -> Result<ManualBaseCapture, crate::prepared::NativeControlError> {
        self.begin_parameter_base_capture(
            output,
            source,
            binding,
            canonical,
            FlushPlan::ordered(cohorts).map_err(crate::prepared::NativeControlError::failed)?,
            playing,
        )
    }

    fn begin_parameter_base_capture(
        &self,
        output: &mut PublicationControl,
        source: AppliedAudioSource,
        binding: Binding,
        canonical: &NativeDeviceState,
        flushes: FlushPlan,
        playing: bool,
    ) -> Result<ManualBaseCapture, crate::prepared::NativeControlError> {
        let identity = Self::saved_identity_on_control(canonical)
            .map_err(crate::prepared::NativeControlError::failed)?;
        let (rate, transport_epoch, original) =
            output.native_base_capture_source(source, binding, canonical, playing)?;
        let warm_key = crate::candidate_custody::WarmScratchKey {
            original_binding: binding,
            identity,
            sample_rate_bits: f64::from(rate).to_bits(),
            input_channels: match original.profile {
                PluginProfile::Effect => 2,
                PluginProfile::Instrument => 0,
            },
            output_channels: 2,
            presentation: original.presentation,
        };
        let (scratch, warm_acquired, skipped_restore, restore_state, cold_fallback, phase) =
            if let Some(acquired) =
                output.acquire_warm_scratch_native_source_on_control(warm_key, Some(canonical))
            {
                let (restore_state, phase) = if acquired.matches_restored_state {
                    (None, Phase::Flush)
                } else {
                    (Some(canonical.clone()), Phase::Restore)
                };
                (
                    acquired.binding,
                    true,
                    acquired.matches_restored_state,
                    restore_state,
                    Some(Box::new(ColdFallback {
                        hosting: self.clone(),
                        metadata: original.metadata,
                        owner: original.identity.owner(),
                        device_id: original.identity.device_id(),
                        graph: binding.graph,
                        rate,
                        profile: original.profile,
                        state: canonical.clone(),
                        flushes: flushes.clone(),
                    })),
                    phase,
                )
            } else {
                let scratch = self.begin_on_control(
                    output,
                    BeginEffectRequest {
                        selection: original.metadata.selection(),
                        owner: original.identity.owner(),
                        device_id: original.identity.device_id(),
                        graph: binding.graph,
                        sample_rate: rate,
                        profile: original.profile,
                        restore: Some(canonical.clone()),
                        timings: None,
                    },
                )?;
                (scratch, false, false, None, None, Phase::Prepare)
            };
        let manual_point = flushes
            .manual_id()
            .map(|id| (id, state_approval::state_fingerprint(canonical)));
        Ok(ManualBaseCapture {
            binding: scratch,
            output_identity: source.output_identity,
            source: Some((source, transport_epoch, playing)),
            original_binding: Some(binding),
            warm_key,
            warm_acquired,
            skipped_restore,
            last_busy: false,
            fallback_to_cold: false,
            restore_state,
            cold_fallback,
            identity,
            presentation: original.presentation,
            flushes,
            manual_point,
            flushed_normalized: None,
            phase,
        })
    }
    /// Restore fresh captured state in a private Root sibling, then put only
    /// armed targets back to their source-bound canonical bases. Completed
    /// isolated facts supply the current bases after an original-worker edit;
    /// otherwise the canonical state must match the constructor's frozen bases.
    /// Other component/controller bytes remain part of the actual capture. Save owns
    /// the canonical context and cancellation, without a live-delivery claim.
    pub fn begin_saved_base_capture_on_control(
        &self,
        output: &mut PublicationControl,
        binding: Binding,
        canonical: &NativeDeviceState,
        captured: &NativeDeviceState,
        selection: &crate::plugin_effects::AuthoredSelection,
        canonical_bases: Option<&crate::plugin_effects::CapturedCanonicalBases>,
    ) -> Result<ManualBaseCapture, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let identity =
            Self::saved_identity_on_control(canonical).map_err(NativeControlError::failed)?;
        if Self::saved_identity_on_control(captured).map_err(NativeControlError::failed)?
            != identity
        {
            return Err(NativeControlError::failed(
                "native saved capture identity differs",
            ));
        }
        let (rate, original) = output.native_saved_base_capture_source(binding, canonical)?;
        if canonical_bases.is_none() && !original.canonical_is_constructor_state {
            return Err(NativeControlError::failed(
                "native saved current canonical bases are required",
            ));
        }
        let (class, ids) = selection.parameters();
        if class != identity.class || original.metadata.authored_base_values().count() != ids.len()
        {
            return Err(NativeControlError::failed(
                "native saved base selection differs",
            ));
        }
        if let Some(facts) = canonical_bases {
            if facts.binding() != binding
                || facts.prepared() != original.prepared
                || facts.sample_rate() != rate
                || !facts.canonical_state().processing_eq(canonical)
                || facts.values().count() != ids.len()
            {
                return Err(NativeControlError::failed(
                    "native saved canonical base facts differ",
                ));
            }
            match output.native_source_approves_processing_state_on_control(
                binding,
                facts.canonical_state(),
            ) {
                Some(true) => {}
                Some(false) => {
                    return Err(NativeControlError::failed(
                        "native saved canonical base facts differ",
                    ));
                }
                None => return Err(NativeControlError::PreparationBusy),
            }
        }
        let mut parameters = Parameters::default();
        let mut restored = canonical_bases.map(|facts| facts.values());
        for (&expected, (id, original_value)) in
            ids.iter().zip(original.metadata.authored_base_values())
        {
            if expected != id {
                return Err(NativeControlError::failed(
                    "native saved base parameter differs",
                ));
            }
            let normalized = match restored.as_mut() {
                Some(values) => {
                    let (restored_id, value) = values.next().ok_or_else(|| {
                        NativeControlError::failed("native saved canonical base is missing")
                    })?;
                    if restored_id != id {
                        return Err(NativeControlError::failed(
                            "native saved canonical parameter differs",
                        ));
                    }
                    value
                }
                None => original_value,
            };
            parameters
                .push(ParameterPoint {
                    id,
                    frame: 0,
                    normalized,
                })
                .map_err(|_| NativeControlError::failed("native saved base value is invalid"))?;
        }
        let flushes = FlushPlan {
            cohorts: VecDeque::from([parameters]),
            exact_readback: true,
        };
        let warm_key = crate::candidate_custody::WarmScratchKey {
            original_binding: binding,
            identity,
            sample_rate_bits: f64::from(rate).to_bits(),
            input_channels: match original.profile {
                PluginProfile::Effect => 2,
                PluginProfile::Instrument => 0,
            },
            output_channels: 2,
            presentation: original.presentation,
        };
        let (scratch, warm_acquired, skipped_restore, restore_state, cold_fallback, phase) =
            if let Some(acquired) =
                output.acquire_warm_scratch_native_source_on_control(warm_key, Some(captured))
            {
                let (restore_state, phase) = if acquired.matches_restored_state {
                    (None, Phase::Flush)
                } else {
                    (Some(captured.clone()), Phase::Restore)
                };
                (
                    acquired.binding,
                    true,
                    acquired.matches_restored_state,
                    restore_state,
                    Some(Box::new(ColdFallback {
                        hosting: self.clone(),
                        metadata: original.metadata,
                        owner: original.identity.owner(),
                        device_id: original.identity.device_id(),
                        graph: binding.graph,
                        rate,
                        profile: original.profile,
                        state: captured.clone(),
                        flushes: flushes.clone(),
                    })),
                    phase,
                )
            } else {
                let scratch = self.begin_on_control(
                    output,
                    BeginEffectRequest {
                        selection: original.metadata.selection(),
                        owner: original.identity.owner(),
                        device_id: original.identity.device_id(),
                        graph: binding.graph,
                        sample_rate: rate,
                        profile: original.profile,
                        restore: Some(captured.clone()),
                        timings: None,
                    },
                )?;
                (scratch, false, false, None, None, Phase::Prepare)
            };
        Ok(ManualBaseCapture {
            binding: scratch,
            output_identity: binding.root,
            source: None,
            original_binding: None,
            warm_key,
            warm_acquired,
            skipped_restore,
            last_busy: false,
            fallback_to_cold: false,
            restore_state,
            cold_fallback,
            identity,
            presentation: original.presentation,
            flushes,
            manual_point: None,
            flushed_normalized: None,
            phase,
        })
    }
}
