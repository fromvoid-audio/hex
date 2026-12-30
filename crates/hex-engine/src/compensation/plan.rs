use super::*;

/// A stable graph owner and its actual prepared algorithmic latency.
#[derive(Clone, Copy, Debug)]
pub struct LatencyNode {
    pub key: u64,
    pub latency_frames: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
pub struct LatencyEdge {
    pub key: u64,
    pub from: u64,
    pub to: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedNode {
    pub key: u64,
    pub latency_frames: u32,
    pub input_arrival_frames: u32,
    pub output_arrival_frames: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedEdge {
    pub key: u64,
    pub from_index: usize,
    pub to_index: usize,
    pub delay_frames: u32,
}

/// Immutable control-side result, sorted by stable keys independently of input
/// enumeration. Cycles (including self-feedback) require a separate causal policy.
#[derive(Debug, PartialEq, Eq)]
pub struct LatencyPlan {
    nodes: Vec<PlannedNode>,
    edges: Vec<PlannedEdge>,
    topological_order: Vec<usize>,
    max_latency_frames: u32,
}

impl LatencyPlan {
    /// Fallible control-side copy for an independently prepared runtime owner.
    /// Exact equality includes stable identities, topology and actual latencies.
    pub fn try_clone(&self) -> Result<Self, CompensationError> {
        let mut nodes = reserved(self.nodes.len())?;
        nodes.extend_from_slice(&self.nodes);
        let mut edges = reserved(self.edges.len())?;
        edges.extend_from_slice(&self.edges);
        let mut topological_order = reserved(self.topological_order.len())?;
        topological_order.extend_from_slice(&self.topological_order);
        Ok(Self {
            nodes,
            edges,
            topological_order,
            max_latency_frames: self.max_latency_frames,
        })
    }

    pub fn build(
        nodes: &[LatencyNode],
        edges: &[LatencyEdge],
        limits: CompensationLimits,
    ) -> Result<Self, CompensationError> {
        limits.validate()?;
        if nodes.len() > MAX_COMPENSATION_NODES || edges.len() > MAX_COMPENSATION_EDGES {
            return Err(CompensationError::GraphLimit);
        }
        let mut planned_nodes = reserved(nodes.len())?;
        let mut nodes_sorted = true;
        let mut dense_1_based = true;
        let mut prev_node_key = 0_u64;
        for (idx, node) in nodes.iter().enumerate() {
            let latency_frames = node
                .latency_frames
                .ok_or(CompensationError::UnknownLatency)?;
            if latency_frames > limits.max_cumulative_frames {
                return Err(CompensationError::LatencyLimit);
            }
            if idx > 0 && node.key <= prev_node_key {
                nodes_sorted = false;
            }
            if node.key != idx as u64 + 1 {
                dense_1_based = false;
            }
            prev_node_key = node.key;
            planned_nodes.push(PlannedNode {
                key: node.key,
                latency_frames,
                input_arrival_frames: 0,
                output_arrival_frames: 0,
            });
        }
        if !nodes_sorted {
            planned_nodes.sort_unstable_by_key(|node| node.key);
            if planned_nodes
                .windows(2)
                .any(|pair| pair[0].key == pair[1].key)
            {
                return Err(CompensationError::DuplicateNode);
            }
            dense_1_based = planned_nodes
                .iter()
                .enumerate()
                .all(|(idx, node)| node.key == idx as u64 + 1);
        }
        let mut planned_edges = reserved(edges.len())?;
        let mut edges_sorted = true;
        let mut all_forward = true;
        let mut edges_grouped_by_from = true;
        let mut prev_edge_key = 0_u64;
        let mut prev_from_index = 0_usize;
        let node_len = planned_nodes.len() as u64;
        for (idx, edge) in edges.iter().enumerate() {
            let from_index = if dense_1_based {
                if edge.from >= 1 && edge.from <= node_len {
                    (edge.from - 1) as usize
                } else {
                    return Err(CompensationError::MissingNode);
                }
            } else {
                planned_nodes
                    .binary_search_by_key(&edge.from, |node| node.key)
                    .map_err(|_| CompensationError::MissingNode)?
            };
            let to_index = if dense_1_based {
                if edge.to >= 1 && edge.to <= node_len {
                    (edge.to - 1) as usize
                } else {
                    return Err(CompensationError::MissingNode);
                }
            } else {
                planned_nodes
                    .binary_search_by_key(&edge.to, |node| node.key)
                    .map_err(|_| CompensationError::MissingNode)?
            };
            if idx > 0 {
                if edge.key <= prev_edge_key {
                    edges_sorted = false;
                }
                if from_index < prev_from_index {
                    edges_grouped_by_from = false;
                }
            }
            if from_index >= to_index {
                all_forward = false;
            }
            prev_edge_key = edge.key;
            prev_from_index = from_index;
            planned_edges.push(PlannedEdge {
                key: edge.key,
                from_index,
                to_index,
                delay_frames: 0,
            });
        }
        if !edges_sorted {
            planned_edges.sort_unstable_by_key(|edge| edge.key);
            if planned_edges
                .windows(2)
                .any(|pair| pair[0].key == pair[1].key)
            {
                return Err(CompensationError::DuplicateEdge);
            }
            edges_grouped_by_from = planned_edges
                .windows(2)
                .all(|pair| pair[0].from_index <= pair[1].from_index);
        }
        Self::solve(
            planned_nodes,
            planned_edges,
            all_forward && edges_grouped_by_from,
            limits,
        )
    }

    /// Retain the transit of a removed processor immediately before a single
    /// input, returning the new plan and its delay edge. Run on control only.
    /// The caller must seed that edge with the retiring processor's dry audio.
    pub fn with_serial_input_delay(
        &self,
        node_index: usize,
        frames: u32,
        limits: CompensationLimits,
    ) -> Result<(Self, usize), CompensationError> {
        limits.validate()?;
        let node = self
            .nodes
            .get(node_index)
            .ok_or(CompensationError::InvalidIndex)?;
        let mut incoming = self
            .edges
            .iter()
            .enumerate()
            .filter(|(_, edge)| edge.to_index == node_index);
        let Some((index, edge)) = incoming.next() else {
            return Err(CompensationError::NonSerialInput);
        };
        if incoming.next().is_some() || edge.delay_frames != 0 || frames == 0 {
            return Err(CompensationError::NonSerialInput);
        }
        let arrival = node
            .input_arrival_frames
            .checked_add(frames)
            .ok_or(CompensationError::ArithmeticOverflow)?;
        let mut nodes = reserved(self.nodes.len())?;
        nodes.extend_from_slice(&self.nodes);
        // No path can get shorter. Existing arrivals are lower bounds,
        // including the arrivals on unrelated parallel paths.
        nodes[node_index].input_arrival_frames = arrival;
        let mut edges = reserved(self.edges.len())?;
        edges.extend_from_slice(&self.edges);
        Ok((Self::solve(nodes, edges, false, limits)?, index))
    }

    fn solve(
        mut planned_nodes: Vec<PlannedNode>,
        mut planned_edges: Vec<PlannedEdge>,
        ordered_forward_edges: bool,
        limits: CompensationLimits,
    ) -> Result<Self, CompensationError> {
        let mut order = reserved(planned_nodes.len())?;
        if ordered_forward_edges {
            // Every edge goes strictly forward (from_index < to_index) and edges
            // are grouped by ascending from_index: Kahn's smallest-index-first
            // topological order is guaranteed to be `0..N` with zero cycles and
            // zero auxiliary CSR/heap allocations.
            let mut edge_cursor = 0_usize;
            for next in 0..planned_nodes.len() {
                let input_arrival_frames = planned_nodes[next].input_arrival_frames;
                let output_arrival_frames = input_arrival_frames
                    .checked_add(planned_nodes[next].latency_frames)
                    .ok_or(CompensationError::ArithmeticOverflow)?;
                if output_arrival_frames > limits.max_cumulative_frames {
                    return Err(CompensationError::LatencyLimit);
                }
                planned_nodes[next].output_arrival_frames = output_arrival_frames;
                order.push(next);
                while edge_cursor < planned_edges.len()
                    && planned_edges[edge_cursor].from_index == next
                {
                    let to_index = planned_edges[edge_cursor].to_index;
                    let dst = &mut planned_nodes[to_index];
                    dst.input_arrival_frames = dst.input_arrival_frames.max(output_arrival_frames);
                    edge_cursor += 1;
                }
            }
        } else {
            let mut indegree = reserved(planned_nodes.len())?;
            indegree.resize(planned_nodes.len(), 0_usize);
            let mut out_start = reserved(
                planned_nodes
                    .len()
                    .checked_add(1)
                    .ok_or(CompensationError::ArithmeticOverflow)?,
            )?;
            out_start.resize(planned_nodes.len() + 1, 0_usize);
            for edge in &planned_edges {
                indegree[edge.to_index] = indegree[edge.to_index]
                    .checked_add(1)
                    .ok_or(CompensationError::ArithmeticOverflow)?;
                out_start[edge.from_index + 1] = out_start[edge.from_index + 1]
                    .checked_add(1)
                    .ok_or(CompensationError::ArithmeticOverflow)?;
            }
            // Build CSR outgoing adjacency so topological traversal visits each edge
            // once in O(N + E) instead of scanning all edges per node in O(N * E).
            for idx in 1..out_start.len() {
                out_start[idx] += out_start[idx - 1];
            }
            let mut out_targets = reserved(planned_edges.len())?;
            out_targets.resize(planned_edges.len(), 0_usize);
            let mut out_cursor = reserved(planned_nodes.len())?;
            out_cursor.extend_from_slice(&out_start[..planned_nodes.len()]);
            for edge in &planned_edges {
                let slot = out_cursor[edge.from_index];
                out_targets[slot] = edge.to_index;
                out_cursor[edge.from_index] = slot + 1;
            }
            // Min-heap of ready node indices preserves the exact smallest-index-first
            // tie-breaking order of linear `indegree` scanning in O((N + E) log N).
            let mut ready = std::collections::BinaryHeap::new();
            ready
                .try_reserve_exact(planned_nodes.len())
                .map_err(|_| CompensationError::Allocation)?;
            for (idx, &count) in indegree.iter().enumerate() {
                if count == 0 {
                    ready.push(std::cmp::Reverse(idx));
                }
            }
            while let Some(std::cmp::Reverse(next)) = ready.pop() {
                let input_arrival_frames = planned_nodes[next].input_arrival_frames;
                let output_arrival_frames = input_arrival_frames
                    .checked_add(planned_nodes[next].latency_frames)
                    .ok_or(CompensationError::ArithmeticOverflow)?;
                if output_arrival_frames > limits.max_cumulative_frames {
                    return Err(CompensationError::LatencyLimit);
                }
                planned_nodes[next].output_arrival_frames = output_arrival_frames;
                order.push(next);
                for &to_index in &out_targets[out_start[next]..out_start[next + 1]] {
                    let node = &mut planned_nodes[to_index];
                    node.input_arrival_frames =
                        node.input_arrival_frames.max(output_arrival_frames);
                    let next_indegree = indegree[to_index]
                        .checked_sub(1)
                        .ok_or(CompensationError::Cycle)?;
                    indegree[to_index] = next_indegree;
                    if next_indegree == 0 {
                        ready.push(std::cmp::Reverse(to_index));
                    }
                }
            }
            if order.len() != planned_nodes.len() {
                return Err(CompensationError::Cycle);
            }
        }
        for edge in &mut planned_edges {
            edge.delay_frames = planned_nodes[edge.to_index]
                .input_arrival_frames
                .checked_sub(planned_nodes[edge.from_index].output_arrival_frames)
                .ok_or(CompensationError::ArithmeticOverflow)?;
        }
        let max_latency_frames = planned_nodes
            .iter()
            .map(|node| node.output_arrival_frames)
            .max()
            .unwrap_or(0);
        let plan = Self {
            nodes: planned_nodes,
            edges: planned_edges,
            topological_order: order,
            max_latency_frames,
        };
        if plan.storage_bytes()? > limits.max_storage_bytes {
            return Err(CompensationError::StorageLimit);
        }
        Ok(plan)
    }

    pub fn nodes(&self) -> &[PlannedNode] {
        &self.nodes
    }
    pub fn edges(&self) -> &[PlannedEdge] {
        &self.edges
    }
    pub fn topological_order(&self) -> &[usize] {
        &self.topological_order
    }
    pub fn node_index(&self, key: u64) -> Option<usize> {
        self.nodes.binary_search_by_key(&key, |node| node.key).ok()
    }
    pub fn edge_index(&self, key: u64) -> Option<usize> {
        self.edges.binary_search_by_key(&key, |edge| edge.key).ok()
    }
    pub const fn max_latency_frames(&self) -> u32 {
        self.max_latency_frames
    }
    pub fn storage_bytes(&self) -> Result<usize, CompensationError> {
        let Self {
            nodes,
            edges,
            topological_order,
            max_latency_frames: _,
        } = self;
        add_bytes(
            add_bytes(vector_bytes(nodes)?, vector_bytes(edges)?)?,
            vector_bytes(topological_order)?,
        )
    }
}
