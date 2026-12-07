use super::*;

/// Caller-owned stereo output buffer tagged with its `NativeOutputDestination`.
pub struct MultiOutputDestinationBuffer<'a> {
    pub destination: NativeOutputDestination,
    pub frames: &'a mut [StereoFrame],
}

/// Optional multi-output native instrument runtime writing up to two stereo
/// output ports into caller-owned preallocated buffers without callback allocation.
pub trait MultiOutputInstrumentRuntime: Send {
    fn output_port_descriptors(&self) -> &[NativeOutputPortDescriptor];

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError>;

    fn process_block_multi_output(
        &mut self,
        events: &[NativeInstrumentEvent],
        outputs: &mut [&mut [StereoFrame]],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError>;

    fn reset(&mut self);

    fn is_quiescent(&self) -> bool;

    fn fixed_storage_bytes(&self) -> usize;
}

struct RouteDelayRing {
    frames: Vec<StereoFrame>,
    next: usize,
}

impl RouteDelayRing {
    fn new_on_control(len: u32) -> Result<Self, MultiOutputRoutingError> {
        let count =
            usize::try_from(len).map_err(|_| MultiOutputRoutingError::CompensationDelayExceeded)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(count)
            .map_err(|_| MultiOutputRoutingError::AllocationFailed)?;
        frames.resize(count, [0.0; 2]);
        Ok(Self { frames, next: 0 })
    }

    fn process(&mut self, samples: &mut [StereoFrame]) {
        let len = self.frames.len();
        if len == 0 {
            return;
        }
        for sample in samples {
            let out = self.frames[self.next];
            self.frames[self.next] = *sample;
            self.next = (self.next + 1) % len;
            *sample = out;
        }
    }

    fn copy_from(&mut self, other: &Self) {
        if self.frames.len() == other.frames.len() {
            self.frames.copy_from_slice(&other.frames);
            self.next = other.next;
        }
    }

    fn reset(&mut self) {
        self.frames.fill([0.0; 2]);
        self.next = 0;
    }

    fn is_quiet(&self) -> bool {
        self.frames.iter().all(|f| f[0] == 0.0 && f[1] == 0.0)
    }
}

struct PreparedRouteEntry {
    route_id: NonZeroU64,
    port_index: usize,
    port_id: NativeOutputPortId,
    destination: NativeOutputDestination,
    gain: f32,
    enabled: bool,
    compensation_delay_frames: u32,
    committed_delay: Option<RouteDelayRing>,
    scratch_delay: Option<RouteDelayRing>,
}

/// Control-prepared, real-time-safe PDC multi-output router for one native source.
pub struct PreparedMultiOutputRouter {
    source_id: NonZeroU64,
    port_count: usize,
    target_arrival_frames: u32,
    max_block_frames: usize,
    declared_storage_bytes: usize,
    routes: Vec<PreparedRouteEntry>,
    route_scratch: Vec<StereoFrame>,
    block_started: bool,
}

impl PreparedMultiOutputRouter {
    /// Validate `plan` against `ports`, `topology`, and `limits`, compute exact
    /// per-route PDC compensation delays, and preallocate all rings and scratch
    /// storage on the control thread.
    pub fn prepare_on_control(
        plan: &NativeMultiOutputPlan,
        ports: &[NativeOutputPortDescriptor],
        topology: &NativeMultiOutputTopology,
        limits: NativeMultiOutputLimits,
    ) -> Result<Self, MultiOutputRoutingError> {
        plan.validate(ports, topology, &limits)?;

        let mut target_arrival = 0_u32;
        for route in &plan.routes {
            if !route.enabled || route.destination == NativeOutputDestination::Unconnected {
                continue;
            }
            let port = ports
                .iter()
                .find(|p| p.id == route.port_id)
                .ok_or(MultiOutputRoutingError::UnknownPort)?;
            let dest_info = topology
                .destinations
                .iter()
                .find(|d| d.destination == route.destination)
                .ok_or(MultiOutputRoutingError::UnknownDestination)?;
            let path_latency = port
                .algorithmic_latency_frames
                .checked_add(dest_info.latency_frames)
                .ok_or(MultiOutputRoutingError::CompensationDelayExceeded)?;
            target_arrival = target_arrival.max(path_latency);
        }

        let work_units = plan
            .routes
            .len()
            .max(1)
            .checked_mul(limits.max_block_frames)
            .and_then(|n| n.checked_mul(2))
            .ok_or(MultiOutputRoutingError::WorkBudgetExceeded)?;
        if work_units > limits.max_work_units_per_block {
            return Err(MultiOutputRoutingError::WorkBudgetExceeded);
        }

        let mut entries = Vec::new();
        entries
            .try_reserve_exact(plan.routes.len())
            .map_err(|_| MultiOutputRoutingError::AllocationFailed)?;

        let mut total_bytes = std::mem::size_of::<Self>()
            .checked_add(
                limits
                    .max_block_frames
                    .checked_mul(std::mem::size_of::<StereoFrame>())
                    .ok_or(MultiOutputRoutingError::RuntimeBudgetExceeded)?,
            )
            .ok_or(MultiOutputRoutingError::RuntimeBudgetExceeded)?;

        for route in &plan.routes {
            let port_index = ports
                .iter()
                .position(|p| p.id == route.port_id)
                .ok_or(MultiOutputRoutingError::UnknownPort)?;
            let comp_delay =
                if route.enabled && route.destination != NativeOutputDestination::Unconnected {
                    let port_lat = ports[port_index].algorithmic_latency_frames;
                    let dest_lat = topology
                        .destinations
                        .iter()
                        .find(|d| d.destination == route.destination)
                        .ok_or(MultiOutputRoutingError::UnknownDestination)?
                        .latency_frames;
                    let path = port_lat
                        .checked_add(dest_lat)
                        .ok_or(MultiOutputRoutingError::CompensationDelayExceeded)?;
                    let delay = target_arrival.saturating_sub(path);
                    if delay > limits.max_compensation_delay_frames {
                        return Err(MultiOutputRoutingError::CompensationDelayExceeded);
                    }
                    delay
                } else {
                    0
                };

            let delay_bytes = usize::try_from(comp_delay)
                .map_err(|_| MultiOutputRoutingError::RuntimeBudgetExceeded)?
                .checked_mul(2)
                .and_then(|n| n.checked_mul(std::mem::size_of::<StereoFrame>()))
                .ok_or(MultiOutputRoutingError::RuntimeBudgetExceeded)?;
            total_bytes = total_bytes
                .checked_add(std::mem::size_of::<PreparedRouteEntry>())
                .and_then(|n| n.checked_add(delay_bytes))
                .ok_or(MultiOutputRoutingError::RuntimeBudgetExceeded)?;
            if total_bytes > limits.max_pair_bytes {
                return Err(MultiOutputRoutingError::RuntimeBudgetExceeded);
            }

            let (committed_delay, scratch_delay) = if comp_delay > 0 {
                (
                    Some(RouteDelayRing::new_on_control(comp_delay)?),
                    Some(RouteDelayRing::new_on_control(comp_delay)?),
                )
            } else {
                (None, None)
            };

            entries.push(PreparedRouteEntry {
                route_id: route.route_id,
                port_index,
                port_id: route.port_id,
                destination: route.destination,
                gain: route.gain,
                enabled: route.enabled,
                compensation_delay_frames: comp_delay,
                committed_delay,
                scratch_delay,
            });
        }

        let mut route_scratch = Vec::new();
        route_scratch
            .try_reserve_exact(limits.max_block_frames)
            .map_err(|_| MultiOutputRoutingError::AllocationFailed)?;
        route_scratch.resize(limits.max_block_frames, [0.0; 2]);

        Ok(Self {
            source_id: plan.source_id,
            port_count: ports.len(),
            target_arrival_frames: target_arrival,
            max_block_frames: limits.max_block_frames,
            declared_storage_bytes: total_bytes,
            routes: entries,
            route_scratch,
            block_started: false,
        })
    }

    pub const fn source_id(&self) -> NonZeroU64 {
        self.source_id
    }

    pub const fn port_count(&self) -> usize {
        self.port_count
    }

    pub const fn target_arrival_frames(&self) -> u32 {
        self.target_arrival_frames
    }

    pub const fn declared_storage_bytes(&self) -> usize {
        self.declared_storage_bytes
    }

    pub fn route_compensation_delay_frames(&self, route_id: NonZeroU64) -> Option<u32> {
        self.routes
            .iter()
            .find(|r| r.route_id == route_id)
            .map(|r| r.compensation_delay_frames)
    }

    pub fn begin_block(&mut self) {
        for route in &mut self.routes {
            if let (Some(scratch), Some(committed)) =
                (&mut route.scratch_delay, &route.committed_delay)
            {
                scratch.copy_from(committed);
            }
        }
        self.block_started = true;
    }

    /// Route pre-rendered port buffers to caller-owned destination buffers with
    /// exact PDC alignment and gain weighting. Performs zero callback allocations.
    pub fn route_ports(
        &mut self,
        port_inputs: &[&[StereoFrame]],
        destinations: &mut [MultiOutputDestinationBuffer<'_>],
    ) -> Result<(), MultiOutputRoutingError> {
        if !self.block_started {
            return Err(MultiOutputRoutingError::BlockNotStarted);
        }
        if port_inputs.len() != self.port_count {
            return Err(MultiOutputRoutingError::PortBufferMismatch);
        }
        let len = port_inputs[0].len();
        if len > self.max_block_frames {
            return Err(MultiOutputRoutingError::BlockTooLarge);
        }
        if port_inputs.iter().any(|buf| buf.len() != len) {
            return Err(MultiOutputRoutingError::PortBufferMismatch);
        }
        // Read-only preflight: verify every active connected route has a matching destination buffer.
        for route in &self.routes {
            if !route.enabled || route.destination == NativeOutputDestination::Unconnected {
                continue;
            }
            let Some(dest_buf) = destinations
                .iter()
                .find(|d| d.destination == route.destination)
            else {
                return Err(MultiOutputRoutingError::MissingDestinationBuffer);
            };
            if dest_buf.frames.len() != len {
                return Err(MultiOutputRoutingError::MissingDestinationBuffer);
            }
        }
        if len == 0 {
            return Ok(());
        }

        for route in &mut self.routes {
            if !route.enabled || route.destination == NativeOutputDestination::Unconnected {
                continue;
            }
            let scratch = &mut self.route_scratch[..len];
            scratch.copy_from_slice(port_inputs[route.port_index]);
            if let Some(delay) = &mut route.scratch_delay {
                delay.process(scratch);
            }
            if let Some(dest_buf) = destinations
                .iter_mut()
                .find(|d| d.destination == route.destination)
            {
                let gain = route.gain;
                for (dst, &src) in dest_buf.frames.iter_mut().zip(scratch.iter()) {
                    dst[0] += src[0] * gain;
                    dst[1] += src[1] * gain;
                }
            }
        }
        Ok(())
    }

    pub fn commit_block(&mut self) {
        if self.block_started {
            for route in &mut self.routes {
                std::mem::swap(&mut route.committed_delay, &mut route.scratch_delay);
            }
            self.block_started = false;
        }
    }

    pub fn rollback_block(&mut self) {
        if self.block_started {
            for route in &mut self.routes {
                if let (Some(scratch), Some(committed)) =
                    (&mut route.scratch_delay, &route.committed_delay)
                {
                    scratch.copy_from(committed);
                }
            }
            self.block_started = false;
        }
    }

    pub fn reset(&mut self) {
        for route in &mut self.routes {
            if let Some(delay) = &mut route.committed_delay {
                delay.reset();
            }
            if let Some(delay) = &mut route.scratch_delay {
                delay.reset();
            }
        }
        self.block_started = false;
    }

    pub fn committed_is_quiescent(&self) -> bool {
        !self.block_started
            && self.routes.iter().all(|route| {
                route
                    .committed_delay
                    .as_ref()
                    .is_none_or(RouteDelayRing::is_quiet)
            })
    }

    pub fn can_inherit_route_from(&self, route_id: NonZeroU64, previous: &Self) -> bool {
        if self.block_started || previous.block_started || self.source_id != previous.source_id {
            return false;
        }
        let (Some(dst), Some(src)) = (
            self.routes.iter().find(|r| r.route_id == route_id),
            previous.routes.iter().find(|r| r.route_id == route_id),
        ) else {
            return false;
        };
        dst.port_id == src.port_id
            && dst.destination == src.destination
            && dst.enabled == src.enabled
            && dst.compensation_delay_frames == src.compensation_delay_frames
    }

    pub fn inherit_compatible_routes_from(
        &mut self,
        previous: &Self,
    ) -> Result<usize, MultiOutputRoutingError> {
        if self.block_started || previous.block_started {
            return Err(MultiOutputRoutingError::BlockNotStarted);
        }
        if self.source_id != previous.source_id {
            return Ok(0);
        }
        let mut count = 0_usize;
        for dst in &mut self.routes {
            if let Some(src) = previous.routes.iter().find(|r| {
                r.route_id == dst.route_id
                    && r.port_id == dst.port_id
                    && r.destination == dst.destination
                    && r.enabled == dst.enabled
                    && r.compensation_delay_frames == dst.compensation_delay_frames
            }) {
                if let (Some(dst_c), Some(dst_s), Some(src_c)) = (
                    &mut dst.committed_delay,
                    &mut dst.scratch_delay,
                    &src.committed_delay,
                ) {
                    dst_c.copy_from(src_c);
                    dst_s.copy_from(src_c);
                }
                count += 1;
            }
        }
        Ok(count)
    }
}
