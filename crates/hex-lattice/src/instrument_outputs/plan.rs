use super::*;

/// Complete control-side multi-output routing plan for one retained native source.
#[derive(Clone, Debug, PartialEq)]
pub struct NativeMultiOutputPlan {
    pub source_id: NonZeroU64,
    pub routes: Vec<NativeMultiOutputRoute>,
}

impl NativeMultiOutputPlan {
    pub fn validate(
        &self,
        ports: &[NativeOutputPortDescriptor],
        topology: &NativeMultiOutputTopology,
        limits: &NativeMultiOutputLimits,
    ) -> Result<(), MultiOutputRoutingError> {
        validate_output_port_descriptors(ports)?;
        if limits.max_pair_bytes == 0
            || limits.max_fanout_per_port == 0
            || limits.max_fanout_per_port > MAX_NATIVE_OUTPUT_FANOUT_PER_PORT
            || limits.max_routes == 0
            || limits.max_routes > MAX_NATIVE_OUTPUT_ROUTES
            || limits.max_compensation_delay_frames > MAX_NATIVE_OUTPUT_COMPENSATION_DELAY_FRAMES
            || limits.max_block_frames == 0
            || limits.max_block_frames > MAX_NATIVE_OUTPUT_BLOCK_FRAMES
            || limits.max_work_units_per_block == 0
            || topology.destinations.len() > MAX_NATIVE_OUTPUT_DESTINATIONS
            || topology.edges.len() > MAX_NATIVE_OUTPUT_GRAPH_EDGES
        {
            return Err(MultiOutputRoutingError::InvalidLimits);
        }
        if self.routes.len() > limits.max_routes {
            return Err(MultiOutputRoutingError::OutputBudgetExceeded);
        }

        let mut port_fanout = [0_usize; MAX_NATIVE_OUTPUT_PORTS];
        for (idx, route) in self.routes.iter().enumerate() {
            if route.source_id != self.source_id {
                return Err(MultiOutputRoutingError::StaleSourceIdentity);
            }
            if !route.gain.is_finite()
                || !(0.0..=MAX_NATIVE_OUTPUT_ROUTE_GAIN).contains(&route.gain)
            {
                return Err(MultiOutputRoutingError::InvalidGain);
            }
            let Some(port_index) = ports.iter().position(|p| p.id == route.port_id) else {
                return Err(MultiOutputRoutingError::UnknownPort);
            };
            if self.routes[..idx]
                .iter()
                .any(|prior| prior.route_id == route.route_id)
            {
                return Err(MultiOutputRoutingError::DuplicateRouteId);
            }
            if route.destination == NativeOutputDestination::Unconnected {
                continue;
            }
            if !topology
                .destinations
                .iter()
                .any(|d| d.destination == route.destination)
            {
                return Err(MultiOutputRoutingError::UnknownDestination);
            }
            if self.routes[..idx].iter().any(|prior| {
                prior.port_id == route.port_id && prior.destination == route.destination
            }) {
                return Err(MultiOutputRoutingError::DuplicateRoute);
            }
            port_fanout[port_index] += 1;
            if port_fanout[port_index] > limits.max_fanout_per_port {
                return Err(MultiOutputRoutingError::FanoutBudgetExceeded);
            }
            if creates_cycle(topology, route.destination) {
                return Err(MultiOutputRoutingError::CyclicRoute);
            }
        }
        Ok(())
    }

    /// Strict v1 binary serialization for save/reopen round-trip verification.
    pub fn encode_bytes(&self) -> Result<Vec<u8>, MultiOutputRoutingError> {
        if self.routes.len() > MAX_NATIVE_OUTPUT_ROUTES {
            return Err(MultiOutputRoutingError::OutputBudgetExceeded);
        }
        let mut out = Vec::with_capacity(20 + self.routes.len() * 34);
        out.extend_from_slice(PLAN_MAGIC);
        out.extend_from_slice(&NATIVE_MULTI_OUTPUT_PLAN_VERSION.to_le_bytes());
        out.extend_from_slice(&self.source_id.get().to_le_bytes());
        out.extend_from_slice(&(self.routes.len() as u32).to_le_bytes());
        for route in &self.routes {
            if !route.gain.is_finite()
                || !(0.0..=MAX_NATIVE_OUTPUT_ROUTE_GAIN).contains(&route.gain)
            {
                return Err(MultiOutputRoutingError::InvalidGain);
            }
            out.extend_from_slice(&route.route_id.get().to_le_bytes());
            out.extend_from_slice(&route.source_id.get().to_le_bytes());
            out.extend_from_slice(&route.port_id.get().to_le_bytes());
            match route.destination {
                NativeOutputDestination::Unconnected => {
                    out.push(0);
                    out.extend_from_slice(&0_u64.to_le_bytes());
                }
                NativeOutputDestination::Track(id) => {
                    out.push(1);
                    out.extend_from_slice(&id.get().to_le_bytes());
                }
                NativeOutputDestination::Return(id) => {
                    out.push(2);
                    out.extend_from_slice(&id.get().to_le_bytes());
                }
            }
            out.extend_from_slice(&route.gain.to_le_bytes());
            out.push(u8::from(route.enabled));
        }
        Ok(out)
    }

    /// Strict v1 binary decoder rejecting unknown versions, malformed fields,
    /// invalid gains, or trailing bytes.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, MultiOutputRoutingError> {
        let mut cursor = 0_usize;
        let read = |cursor: &mut usize, len: usize| -> Result<&[u8], MultiOutputRoutingError> {
            let end = cursor
                .checked_add(len)
                .ok_or(MultiOutputRoutingError::MalformedPlanBytes)?;
            let slice = bytes
                .get(*cursor..end)
                .ok_or(MultiOutputRoutingError::MalformedPlanBytes)?;
            *cursor = end;
            Ok(slice)
        };
        if read(&mut cursor, 4)? != PLAN_MAGIC {
            return Err(MultiOutputRoutingError::MalformedPlanBytes);
        }
        let version = u32::from_le_bytes(
            read(&mut cursor, 4)?
                .try_into()
                .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
        );
        if version != NATIVE_MULTI_OUTPUT_PLAN_VERSION {
            return Err(MultiOutputRoutingError::UnsupportedPlanVersion);
        }
        let source_raw = u64::from_le_bytes(
            read(&mut cursor, 8)?
                .try_into()
                .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
        );
        let source_id =
            NonZeroU64::new(source_raw).ok_or(MultiOutputRoutingError::MalformedPlanBytes)?;
        let count = usize::try_from(u32::from_le_bytes(
            read(&mut cursor, 4)?
                .try_into()
                .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
        ))
        .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?;
        if count > MAX_NATIVE_OUTPUT_ROUTES {
            return Err(MultiOutputRoutingError::OutputBudgetExceeded);
        }
        let mut routes = Vec::with_capacity(count);
        for _ in 0..count {
            let route_id = NonZeroU64::new(u64::from_le_bytes(
                read(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
            ))
            .ok_or(MultiOutputRoutingError::MalformedPlanBytes)?;
            let route_source = NonZeroU64::new(u64::from_le_bytes(
                read(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
            ))
            .ok_or(MultiOutputRoutingError::MalformedPlanBytes)?;
            let port_id = NativeOutputPortId::new(
                NonZeroU32::new(u32::from_le_bytes(
                    read(&mut cursor, 4)?
                        .try_into()
                        .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
                ))
                .ok_or(MultiOutputRoutingError::MalformedPlanBytes)?,
            );
            let dest_tag = read(&mut cursor, 1)?[0];
            let dest_raw = u64::from_le_bytes(
                read(&mut cursor, 8)?
                    .try_into()
                    .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
            );
            let destination = match dest_tag {
                0 => {
                    if dest_raw != 0 {
                        return Err(MultiOutputRoutingError::MalformedPlanBytes);
                    }
                    NativeOutputDestination::Unconnected
                }
                1 => NativeOutputDestination::Track(
                    NonZeroU64::new(dest_raw).ok_or(MultiOutputRoutingError::MalformedPlanBytes)?,
                ),
                2 => NativeOutputDestination::Return(
                    NonZeroU64::new(dest_raw).ok_or(MultiOutputRoutingError::MalformedPlanBytes)?,
                ),
                _ => return Err(MultiOutputRoutingError::MalformedPlanBytes),
            };
            let gain = f32::from_le_bytes(
                read(&mut cursor, 4)?
                    .try_into()
                    .map_err(|_| MultiOutputRoutingError::MalformedPlanBytes)?,
            );
            if !gain.is_finite() || !(0.0..=MAX_NATIVE_OUTPUT_ROUTE_GAIN).contains(&gain) {
                return Err(MultiOutputRoutingError::InvalidGain);
            }
            let enabled = match read(&mut cursor, 1)?[0] {
                0 => false,
                1 => true,
                _ => return Err(MultiOutputRoutingError::MalformedPlanBytes),
            };
            routes.push(NativeMultiOutputRoute {
                route_id,
                source_id: route_source,
                port_id,
                destination,
                gain,
                enabled,
            });
        }
        if cursor != bytes.len() {
            return Err(MultiOutputRoutingError::MalformedPlanBytes);
        }
        Ok(Self { source_id, routes })
    }
}

fn creates_cycle(
    topology: &NativeMultiOutputTopology,
    destination: NativeOutputDestination,
) -> bool {
    if destination == NativeOutputDestination::Unconnected
        || topology.source_host == NativeOutputDestination::Unconnected
    {
        return false;
    }
    if destination == topology.source_host {
        return true;
    }
    let mut visited = [NativeOutputDestination::Unconnected; MAX_NATIVE_OUTPUT_DESTINATIONS];
    let mut visited_len = 0_usize;
    let mut queue = [NativeOutputDestination::Unconnected; MAX_NATIVE_OUTPUT_DESTINATIONS];
    let mut head = 0_usize;
    let mut tail = 0_usize;

    queue[tail] = destination;
    tail += 1;
    visited[visited_len] = destination;
    visited_len += 1;

    while head < tail {
        let current = queue[head];
        head += 1;
        for edge in &topology.edges {
            if edge.from != current {
                continue;
            }
            if edge.to == topology.source_host {
                return true;
            }
            if edge.to != NativeOutputDestination::Unconnected
                && !visited[..visited_len].contains(&edge.to)
            {
                if visited_len >= visited.len() {
                    // Fail closed when graph traversal exceeds bounded capacity
                    // so deeper cycles can never slip past cycle detection.
                    return true;
                }
                visited[visited_len] = edge.to;
                visited_len += 1;
                queue[tail] = edge.to;
                tail += 1;
            }
        }
    }
    false
}
