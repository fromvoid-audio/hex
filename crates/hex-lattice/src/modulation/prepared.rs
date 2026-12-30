use super::*;

/// Control-prepared target and route inventory. IDs are stable and sorted.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedModulation {
    pub(super) ids: Vec<ParameterId>,
    pub(super) targets: Vec<Target>,
    pub(super) routes: Vec<Route>,
    pub(super) input: Option<HostGainTarget>,
    pub(super) output: Option<HostGainTarget>,
    pub(super) source_count: usize,
}
impl PreparedModulation {
    /// Authored host output trim only when this program supplies that stage.
    pub fn host_output_gain_base(&self) -> Option<HostGain> {
        self.output.map(|target| target.base)
    }

    /// Copy a prepared program on control, reporting allocation failure.
    /// Runtime publication must account the copy as separately owned storage.
    pub fn try_clone(&self) -> Result<Self, Error> {
        fn copy<T: Copy>(input: &[T]) -> Result<Vec<T>, Error> {
            let mut output = Vec::new();
            output
                .try_reserve_exact(input.len())
                .map_err(|_| Error::RuntimeAllocation)?;
            output.extend_from_slice(input);
            Ok(output)
        }
        Ok(Self {
            ids: copy(&self.ids)?,
            targets: copy(&self.targets)?,
            routes: copy(&self.routes)?,
            input: self.input,
            output: self.output,
            source_count: self.source_count,
        })
    }
    /// Rejects invalid targets, routes and capacities before constructing a program.
    /// Callers remain responsible for state-aware runtime admission.
    pub fn new(
        targets: &[ModulationTarget],
        routes: &[ModulationRoute],
        source_count: usize,
    ) -> Result<Self, Error> {
        Self::with_host_gains(targets, routes, source_count, None, None)
    }

    /// Compile provider, host input and host output routes into one bounded
    /// program. Neither host stage has a provider parameter identity.
    pub fn with_host_gains(
        targets: &[ModulationTarget],
        routes: &[ModulationRoute],
        source_count: usize,
        input: HostGainRoutes<'_>,
        output: HostGainRoutes<'_>,
    ) -> Result<Self, Error> {
        Self::with_gain_depths(targets, routes, &[], source_count, input, output)
    }

    /// Keep fixed dB reaches separate from existing dial positions. Both
    /// lists share the same source indices, route count and prepared storage.
    pub fn with_gain_depths(
        targets: &[ModulationTarget],
        routes: &[ModulationRoute],
        db_routes: &[ModulationRoute],
        source_count: usize,
        input: HostGainRoutes<'_>,
        output: HostGainRoutes<'_>,
    ) -> Result<Self, Error> {
        let route_count = routes
            .len()
            .saturating_add(db_routes.len())
            .saturating_add(input.map_or(0, |(_, routes)| routes.len()))
            .saturating_add(output.map_or(0, |(_, routes)| routes.len()));
        if targets.len() > hex_lattice_contract::MAX_PARAMETERS_PER_DEVICE
            || route_count > MAX_MODULATION_ROUTES
            || source_count > MAX_MODULATION_SOURCES
        {
            return Err(Error::RuntimeBudgetExceeded);
        }
        let mut ids = Vec::new();
        ids.try_reserve_exact(targets.len())
            .map_err(|_| Error::RuntimeAllocation)?;
        let mut prepared_targets = Vec::new();
        prepared_targets
            .try_reserve_exact(targets.len())
            .map_err(|_| Error::RuntimeAllocation)?;
        for &target in targets {
            let descriptor = target.descriptor;
            target.semantics.validate(descriptor)?;
            let structural_automation = target.semantics.change_impact
                == ParameterChangeImpact::Structural
                && target.semantics.automation == ParameterAutomation::DeviceArrangementEnvelope
                && target.semantics.modulation == ParameterModulation::Unsupported;
            if target.semantics.access != ParameterAccess::ReadWrite
                || (target.semantics.change_impact != ParameterChangeImpact::ValueOnly
                    && !structural_automation)
                || target.semantics.stepping == ParameterStepping::Unspecified
                || ids
                    .last()
                    .is_some_and(|previous| *previous >= descriptor.id)
            {
                return Err(Error::InvalidDescriptor);
            }
            let normalized_base = target
                .semantics
                .normalization
                .normalize(descriptor, target.base)?;
            let mapping = Mapping::prepare(descriptor, target.semantics)?;
            let gain_scale = gain::GainScale::prepare(descriptor, target.semantics);
            ids.push(descriptor.id);
            prepared_targets.push(Target {
                authored: target,
                normalized_base,
                base_position: match (gain_scale, target.base) {
                    (Some(scale), ParameterValue::Float(amplitude)) => {
                        scale.position(f64::from(amplitude))
                    }
                    _ => f64::from(normalized_base),
                },
                gain_scale,
                mapping,
                route_start: 0,
                db_start: 0,
                route_end: 0,
            });
        }
        let mut prepared_routes = Vec::new();
        prepared_routes
            .try_reserve_exact(route_count)
            .map_err(|_| Error::RuntimeAllocation)?;
        for (order, route) in routes.iter().chain(db_routes).enumerate() {
            if route.source >= source_count {
                return Err(Error::InvalidParameterValue);
            }
            let target_index = ids
                .binary_search(&route.target)
                .map_err(|_| Error::UnknownParameter)?;
            if prepared_targets[target_index]
                .authored
                .semantics
                .change_impact
                != ParameterChangeImpact::ValueOnly
            {
                return Err(Error::InvalidDescriptor);
            }
            if order >= routes.len() && prepared_targets[target_index].gain_scale.is_none() {
                return Err(Error::InvalidDescriptor);
            }
            let contribution = RangeContribution::prepare(route.amount, route.range)?;
            prepared_routes.push(Route {
                source: route.source,
                target_index,
                order,
                contribution,
            });
        }
        // Include original order in the key so sorting uses no scratch
        // allocation and preserves the caller's summation order per target.
        prepared_routes.sort_unstable_by_key(|route| (route.target_index, route.order));
        let mut next = 0;
        for (index, target) in prepared_targets.iter_mut().enumerate() {
            target.route_start = next;
            while prepared_routes
                .get(next)
                .is_some_and(|route| route.target_index == index)
            {
                next += 1;
            }
            target.route_end = next;
            target.db_start = target.route_start
                + prepared_routes[target.route_start..next]
                    .partition_point(|route| route.order < routes.len());
        }
        let mut append_host_routes = |stage: HostGainRoutes<'_>| -> Result<_, Error> {
            let Some((base, routes)) = stage.filter(|(_, routes)| !routes.is_empty()) else {
                return Ok(None);
            };
            let route_start = prepared_routes.len();
            for (order, route) in routes.iter().enumerate() {
                if route.source >= source_count {
                    return Err(Error::InvalidParameterValue);
                }
                prepared_routes.push(Route {
                    source: route.source,
                    target_index: targets.len(),
                    order,
                    contribution: RangeContribution::prepare(route.amount, route.range)?,
                });
            }
            Ok(Some(HostGainTarget {
                base,
                route_start,
                route_end: prepared_routes.len(),
            }))
        };
        let input = append_host_routes(input)?;
        let output = append_host_routes(output)?;
        Ok(Self {
            ids,
            targets: prepared_targets,
            routes: prepared_routes,
            input,
            output,
            source_count,
        })
    }

    pub(crate) fn for_foreign_targets(
        target_ids: &[u32],
        routes: &[ForeignTargetModulationRoute],
        source_count: usize,
    ) -> Result<Self, Error> {
        if target_ids.is_empty()
            || target_ids.len() > crate::foreign_modulation::MAX_FOREIGN_MODULATION_TARGETS
            || routes.len() > MAX_MODULATION_ROUTES
            || source_count > MAX_MODULATION_SOURCES
        {
            return Err(Error::RuntimeBudgetExceeded);
        }
        if target_ids.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(Error::InvalidDescriptor);
        }
        let mut program = Self::new(&[], &[], source_count)?;
        program
            .routes
            .try_reserve_exact(routes.len())
            .map_err(|_| Error::RuntimeAllocation)?;
        for (order, route) in routes.iter().enumerate() {
            if route.source >= source_count {
                return Err(Error::InvalidParameterValue);
            }
            let target_index = target_ids
                .binary_search(&route.target)
                .map_err(|_| Error::UnknownParameter)?;
            program.routes.push(Route {
                source: route.source,
                target_index,
                order,
                contribution: RangeContribution::prepare(route.amount, route.range)?,
            });
        }
        program
            .routes
            .sort_unstable_by_key(|route| (route.target_index, route.order));
        Ok(program)
    }

    /// Reserved vector capacities, excluding inline state and allocator bookkeeping.
    /// The owning graph must include this quote in its own admission budget.
    pub fn storage_bytes(&self) -> Option<usize> {
        Self::quoted_storage_bytes(
            self.ids.capacity(),
            self.targets.capacity(),
            self.routes.capacity(),
        )
    }

    pub(crate) fn quoted_storage_bytes(ids: usize, targets: usize, routes: usize) -> Option<usize> {
        ids.checked_mul(std::mem::size_of::<ParameterId>())?
            .checked_add(targets.checked_mul(std::mem::size_of::<Target>())?)?
            .checked_add(routes.checked_mul(std::mem::size_of::<Route>())?)
    }

    pub(crate) fn route_count(&self) -> usize {
        self.routes.len()
    }

    /// Stable provider IDs, sorted and unique for runtime admission.
    pub fn parameter_ids(&self) -> &[ParameterId] {
        &self.ids
    }

    /// Descriptor the host must compare with the live provider before use.
    pub fn descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        let index = self.ids.binary_search(&id).ok()?;
        self.targets
            .get(index)
            .map(|target| target.authored.descriptor)
    }

    /// Semantics the host must revalidate against the current provider state.
    pub fn semantics(&self, id: ParameterId) -> Option<ParameterSemantics> {
        let index = self.ids.binary_search(&id).ok()?;
        self.targets
            .get(index)
            .map(|target| target.authored.semantics)
    }

    /// Whether the provider value has an authored modulation route.
    pub fn has_routes(&self, id: ParameterId) -> bool {
        self.ids.binary_search(&id).ok().is_some_and(|index| {
            let target = &self.targets[index];
            target.route_start != target.route_end
        })
    }

    pub(crate) fn host_input_base(&self) -> Option<HostGain> {
        self.input.map(|target| target.base)
    }

    pub(crate) fn host_output_base(&self) -> Option<HostGain> {
        self.output.map(|target| target.base)
    }

    /// Number of source buffers required by this prepared program.
    pub fn source_count(&self) -> usize {
        self.source_count
    }

    /// Borrow a block. Every input is checked before it is exposed to a provider.
    /// Upstream IDs must be sorted, unique and contained in this program.
    pub fn block<'a>(
        &'a self,
        upstream: Option<&'a dyn NativeParameterAutomation>,
        sources: &'a [&'a [f32]],
        frames: usize,
    ) -> Result<ModulationBlock<'a>, Error> {
        if frames > MAX_MODULATION_BLOCK_FRAMES {
            return Err(Error::RuntimeBudgetExceeded);
        }
        if sources.len() != self.source_count {
            return Err(Error::InvalidParameterValue);
        }
        if sources.iter().any(|samples| {
            samples.len() != frames
                || samples
                    .iter()
                    .any(|v| !v.is_finite() || !(-1.0..=1.0).contains(v))
        }) {
            return Err(Error::InvalidParameterValue);
        }
        if let Some(upstream) = upstream {
            let ids = upstream.parameter_ids();
            if ids.windows(2).any(|pair| pair[0] >= pair[1])
                || ids.iter().any(|id| self.ids.binary_search(id).is_err())
            {
                return Err(Error::UnknownParameter);
            }
        }
        Ok(ModulationBlock {
            program: self,
            voice_sources: None,
            upstream,
            sources,
            frames,
        })
    }

    /// Borrow a block backed by bank-owned source buffers that were rendered by
    /// `ModulationSourceBank` and are already guaranteed finite in `[-1.0, 1.0]`.
    /// Avoids re-scanning every source sample on the audio callback while still
    /// checking slice bounds and upstream parameter IDs.
    pub(crate) fn block_from_trusted_sources<'a>(
        &'a self,
        voice_sources: Option<&'a crate::ModulationSourceBank>,
        upstream: Option<&'a dyn NativeParameterAutomation>,
        sources: &'a [&'a [f32]],
        frames: usize,
    ) -> Result<ModulationBlock<'a>, Error> {
        if frames > MAX_MODULATION_BLOCK_FRAMES {
            return Err(Error::RuntimeBudgetExceeded);
        }
        if sources.len() != self.source_count
            || sources.iter().any(|samples| samples.len() != frames)
        {
            return Err(Error::InvalidParameterValue);
        }
        if let Some(upstream) = upstream {
            let ids = upstream.parameter_ids();
            if ids.windows(2).any(|pair| pair[0] >= pair[1])
                || ids.iter().any(|id| self.ids.binary_search(id).is_err())
            {
                return Err(Error::UnknownParameter);
            }
        }
        Ok(ModulationBlock {
            program: self,
            voice_sources,
            upstream,
            sources,
            frames,
        })
    }
}
