use super::*;

/// Immutable, freely reorderable parameter queries for one source block.
pub struct ModulationBlock<'a> {
    pub(super) voice_sources: Option<&'a crate::ModulationSourceBank>,
    pub(super) program: &'a PreparedModulation,
    pub(super) upstream: Option<&'a dyn NativeParameterAutomation>,
    pub(super) sources: &'a [&'a [f32]],
    pub(super) frames: usize,
}
impl ModulationBlock<'_> {
    /// Read the composed post-instrument host trim from the borrowed block.
    /// The instrument owner supplies no separate authored host automation lane.
    pub fn instrument_output_gain_at(&self, offset: usize) -> Result<HostGain, Error> {
        self.host_output_gain_at(offset, None)
    }

    pub(crate) fn host_input_gain_at(
        &self,
        offset: usize,
        upstream: Option<NormalizedAutomationValue>,
    ) -> Result<HostGain, Error> {
        self.host_gain_at(self.program.input, offset, upstream)
    }

    pub(crate) fn host_output_gain_at(
        &self,
        offset: usize,
        upstream: Option<NormalizedAutomationValue>,
    ) -> Result<HostGain, Error> {
        self.host_gain_at(self.program.output, offset, upstream)
    }

    fn host_gain_at(
        &self,
        target: Option<HostGainTarget>,
        offset: usize,
        upstream: Option<NormalizedAutomationValue>,
    ) -> Result<HostGain, Error> {
        if offset >= self.frames {
            return Err(Error::InvalidParameterValue);
        }
        let target = target.ok_or(Error::InvalidDescriptor)?;
        let base =
            upstream.map_or_else(|| target.base.normalized(), NormalizedAutomationValue::get);
        let sum = self.sum_routes(target.route_start..target.route_end, offset, None)?;
        let final_value = (f64::from(base) + sum).clamp(0.0, 1.0) as f32;
        HostGain::from_normalized(final_value)
    }

    pub(crate) fn compose_foreign_target_at(
        &self,
        target_index: usize,
        normalized_base: f64,
        output: &mut [f64],
    ) -> Result<(), Error> {
        if output.len() != self.frames {
            return Err(Error::InvalidParameterValue);
        }
        let start = self
            .program
            .routes
            .partition_point(|route| route.target_index < target_index);
        let end = self
            .program
            .routes
            .partition_point(|route| route.target_index <= target_index);
        for (offset, value) in output.iter_mut().enumerate() {
            let sum = self.sum_routes(start..end, offset, None)?;
            *value = (normalized_base + sum).clamp(0.0, 1.0);
        }
        Ok(())
    }

    fn sum_routes(
        &self,
        routes: std::ops::Range<usize>,
        offset: usize,
        voice: Option<crate::ModulationVoice>,
    ) -> Result<f64, Error> {
        let routes = self
            .program
            .routes
            .get(routes)
            .ok_or(Error::InvalidDescriptor)?;
        let mut sum = 0.0;
        for route in routes {
            let shared = self
                .sources
                .get(route.source)
                .and_then(|source| source.get(offset))
                .ok_or(Error::InvalidParameterValue)?;
            let sample = match (self.voice_sources, voice) {
                (Some(bank), Some(voice)) => {
                    bank.voice_sample(route.source, voice)?.unwrap_or(*shared)
                }
                _ => *shared,
            };
            sum += route.contribution.sample_validated(sample);
        }
        Ok(sum)
    }

    fn selected_value(&self, target: &Target, offset: usize) -> Option<ParameterValue> {
        let id = target.authored.descriptor.id;
        self.upstream.and_then(|input| {
            input
                .parameter_ids()
                .binary_search(&id)
                .ok()
                .and_then(|_| input.value_at(id, offset))
        })
    }

    /// Reads an upstream automation lane directly in normalized `0.0..=1.0`
    /// space when supported, eliminating the canonical-to-normalized
    /// `powf`/`ln` round-trip on every modulated sample.
    fn selected_normalized(&self, target: &Target, offset: usize) -> Result<Option<f32>, Error> {
        let Some(input) = self.upstream else {
            return Ok(None);
        };
        let id = target.authored.descriptor.id;
        if input.parameter_ids().binary_search(&id).is_err() {
            return Ok(None);
        }
        if let Some(normalized) = input.normalized_value_at(id, offset) {
            return Ok(Some(normalized));
        }
        match input.value_at(id, offset) {
            Some(selected) => Ok(Some(
                target
                    .authored
                    .semantics
                    .normalization
                    .normalize_validated(target.authored.descriptor, selected)?,
            )),
            None => Ok(None),
        }
    }

    fn sample(
        &self,
        index: usize,
        offset: usize,
        voice: Option<crate::ModulationVoice>,
    ) -> Result<ParameterValue, Error> {
        if offset >= self.frames {
            return Err(Error::InvalidParameterValue);
        }
        let target = self
            .program
            .targets
            .get(index)
            .ok_or(Error::UnknownParameter)?;
        let authored = target.authored;
        let sum = self.sum_routes(target.route_start..target.db_start, offset, voice)?;
        let depth = self.sum_routes(target.db_start..target.route_end, offset, voice)?;
        if sum == 0.0 && depth == 0.0 {
            let base = self.selected_value(target, offset).unwrap_or(authored.base);
            authored.descriptor.validate(base)?;
            return Ok(base);
        }
        let normalized = self
            .selected_normalized(target, offset)?
            .unwrap_or(target.normalized_base);
        let final_value = target.composed(normalized, sum, depth);
        target
            .mapping
            .value(final_value)?
            .provider()
            .ok_or(Error::InvalidDescriptor)
    }

    /// Evaluate one modulated parameter across `0..output.len()` in normalized
    /// chunks once per block, amortizing upstream lane lookup, route slice
    /// dispatch, and skipping canonical-to-normalized `powf`/`ln` round-trips.
    pub fn fill_target_values(
        &self,
        id: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), Error> {
        let Ok(index) = self.program.ids.binary_search(&id) else {
            output.fill(None);
            return Ok(());
        };
        let target = self
            .program
            .targets
            .get(index)
            .ok_or(Error::UnknownParameter)?;
        let valid_len = output.len().min(self.frames);
        if valid_len < output.len() {
            output[valid_len..].fill(None);
        }
        if target.db_start < target.route_end {
            for (offset, out) in output[..valid_len].iter_mut().enumerate() {
                *out = Some(self.sample(index, offset, None)?);
            }
            return Ok(());
        }
        let routes = self
            .program
            .routes
            .get(target.route_start..target.route_end)
            .ok_or(Error::InvalidDescriptor)?;
        let has_upstream = self
            .upstream
            .is_some_and(|input| input.parameter_ids().binary_search(&id).is_ok());

        // Pre-evaluate upstream normalized values over the entire block once
        // when the upstream provider supports direct normalized chunk reads.
        let mut upstream_norm = [None; MAX_MODULATION_BLOCK_FRAMES];
        let filled_norm = if has_upstream
            && let Some(input) = self.upstream
            && valid_len <= upstream_norm.len()
        {
            input.fill_normalized_slice(id, &mut upstream_norm[..valid_len])
        } else {
            false
        };

        let mut sums = [0.0_f64; MAX_MODULATION_BLOCK_FRAMES];
        for route in routes {
            let source = self
                .sources
                .get(route.source)
                .ok_or(Error::InvalidParameterValue)?;
            let slice = source
                .get(..valid_len)
                .ok_or(Error::InvalidParameterValue)?;
            for (acc, &sample) in sums[..valid_len].iter_mut().zip(slice) {
                *acc += route.contribution.sample_validated(sample);
            }
        }

        let authored = target.authored;
        for (offset, slot) in output[..valid_len].iter_mut().enumerate() {
            let sum = sums[offset];
            if sum == 0.0 {
                let base = if filled_norm {
                    match upstream_norm[offset] {
                        Some(n) => target
                            .mapping
                            .value(n)?
                            .provider()
                            .ok_or(Error::InvalidDescriptor)?,
                        None => authored.base,
                    }
                } else {
                    self.selected_value(target, offset).unwrap_or(authored.base)
                };
                authored.descriptor.validate(base)?;
                *slot = Some(base);
            } else {
                let normalized = if filled_norm {
                    upstream_norm[offset].unwrap_or(target.normalized_base)
                } else {
                    self.selected_normalized(target, offset)?
                        .unwrap_or(target.normalized_base)
                };
                let final_value = target.composed(normalized, sum, 0.);
                *slot = Some(
                    target
                        .mapping
                        .value(final_value)?
                        .provider()
                        .ok_or(Error::InvalidDescriptor)?,
                );
            }
        }
        Ok(())
    }
}
impl NativeParameterAutomation for ModulationBlock<'_> {
    fn has_voice_modulation(&self) -> bool {
        self.voice_sources.is_some()
    }

    fn voice_value_at(
        &self,
        id: ParameterId,
        offset: usize,
        voice: crate::ModulationVoice,
    ) -> Option<ParameterValue> {
        let index = self.program.ids.binary_search(&id).ok()?;
        self.sample(index, offset, Some(voice)).ok()
    }

    fn normalized_value_at(&self, id: ParameterId, offset: usize) -> Option<f32> {
        if offset >= self.frames {
            return None;
        }
        let index = self.program.ids.binary_search(&id).ok()?;
        let target = self.program.targets.get(index)?;
        let base = self
            .selected_normalized(target, offset)
            .ok()?
            .unwrap_or(target.normalized_base);
        let sum = self
            .sum_routes(target.route_start..target.db_start, offset, None)
            .ok()?;
        let depth = self
            .sum_routes(target.db_start..target.route_end, offset, None)
            .ok()?;
        Some(target.composed(base, sum, depth))
    }

    fn fill_values(
        &self,
        parameter: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), Error> {
        self.fill_target_values(parameter, output)
    }

    fn parameter_ids(&self) -> &[ParameterId] {
        &self.program.ids
    }

    fn guarantees_valid_values(&self, descriptors: &[ParameterDescriptor], frames: usize) -> bool {
        if frames > self.frames {
            return false;
        }
        if !self
            .upstream
            .is_none_or(|up| up.guarantees_valid_values(descriptors, frames))
        {
            return false;
        }
        self.program.targets.iter().all(|target| {
            descriptors
                .binary_search_by_key(&target.authored.descriptor.id, |d| d.id)
                .ok()
                .is_some_and(|index| {
                    let descriptor = descriptors[index];
                    descriptor.validate(target.authored.base).is_ok()
                        && (target.route_start == target.route_end
                            || target.mapping.matches_descriptor(descriptor))
                })
        })
    }

    fn has_sample_rate_modulation(&self, parameter: ParameterId) -> bool {
        self.program.has_routes(parameter)
    }

    fn is_live_transient_override(&self, parameter: ParameterId) -> bool {
        self.upstream
            .is_some_and(|input| input.is_live_transient_override(parameter))
    }

    fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
        self.program
            .ids
            .binary_search(&id)
            .ok()
            .and_then(|index| self.sample(index, offset, None).ok())
    }
    fn values_at(&self, offset: usize, output: &mut [Option<ParameterValue>]) -> Result<(), Error> {
        if output.len() != self.program.ids.len() || offset >= self.frames {
            return Err(Error::InvalidParameterValue);
        }
        for (index, value) in output.iter_mut().enumerate() {
            *value = Some(self.sample(index, offset, None)?);
        }
        Ok(())
    }
}
