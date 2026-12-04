//! Signal graph construction, gain-only updates, and parameter arrival queries.

use super::*;

impl SignalGraph {
    /// Cheap prefilter for one local processor added to or removed from a chain.
    pub(crate) fn has_one_more_node_than(&self, old: &Self) -> bool {
        old.typed.len().checked_add(1) == Some(self.typed.len())
    }

    /// Update only send and return-feed gain scalars when the edge topology matches.
    /// Reuses the existing `LatencyPlan` without running topological sort or delay solving.
    pub(crate) fn with_updated_send_and_feed_gains(
        &self,
        project: &Project,
        feeds: &[(usize, usize, f32)],
    ) -> Result<UpdatedSignalGraph, Invalid> {
        if self.tracks.len() != project.tracks.len()
            || self.returns.len() != project.return_buses.len()
        {
            return Ok(UpdatedSignalGraph::TopologyChanged);
        }
        let mut any_changed = false;
        for (plan_track, compiled_track) in self.tracks.iter().zip(&project.tracks) {
            if plan_track.sends.len() != compiled_track.sends.len() {
                return Ok(UpdatedSignalGraph::TopologyChanged);
            }
            for (old_send, new_send) in plan_track.sends.iter().zip(&compiled_track.sends) {
                if old_send.target != new_send.return_index {
                    return Ok(UpdatedSignalGraph::TopologyChanged);
                }
                if old_send.gain != new_send.gain {
                    any_changed = true;
                }
            }
        }
        let total_old_feeds: usize = self.returns.iter().map(|bus| bus.feeds.len()).sum();
        if total_old_feeds != feeds.len() {
            return Ok(UpdatedSignalGraph::TopologyChanged);
        }
        let mut per_return_cursor = vec![0usize; self.returns.len()];
        for &(source, target, gain) in feeds {
            let Some(bus) = self.returns.get(source) else {
                return Ok(UpdatedSignalGraph::TopologyChanged);
            };
            let cursor = &mut per_return_cursor[source];
            let Some(old_feed) = bus.feeds.get(*cursor) else {
                return Ok(UpdatedSignalGraph::TopologyChanged);
            };
            if old_feed.target != target {
                return Ok(UpdatedSignalGraph::TopologyChanged);
            }
            if old_feed.gain != gain {
                any_changed = true;
            }
            *cursor += 1;
        }
        if !any_changed {
            return Ok(UpdatedSignalGraph::Unchanged);
        }
        let plan = self.plan.try_clone().map_err(error)?;
        let mut tracks = self.tracks.clone();
        for (plan_track, compiled_track) in tracks.iter_mut().zip(&project.tracks) {
            for (old_send, new_send) in plan_track.sends.iter_mut().zip(&compiled_track.sends) {
                old_send.gain = new_send.gain;
            }
        }
        let mut returns = self.returns.clone();
        per_return_cursor.fill(0);
        for &(source, _, gain) in feeds {
            let cursor = &mut per_return_cursor[source];
            returns[source].feeds[*cursor].gain = gain;
            *cursor += 1;
        }
        Ok(UpdatedSignalGraph::Updated(Arc::new(Self {
            plan,
            tracks,
            returns,
            owner_order: self.owner_order.clone(),
            owner_waves: self.owner_waves.clone(),
            track_indices: self.track_indices.clone(),
            has_group_outputs: self.has_group_outputs,
            has_custom_outputs: self.has_custom_outputs,
            main: self.main,
            main_devices: self.main_devices.clone(),
            pre_main_edges: self.pre_main_edges.clone(),
            key_stages: self.key_stages.clone(),
            typed: self.typed.clone(),
        })))
    }
    #[cfg(test)]
    pub(crate) fn test_printed_branch(
        project: &Project,
        canonical: &hex_project::Project,
        index: usize,
    ) -> Result<Arc<Self>, Invalid> {
        Ok(Arc::new(Self::prepare_value(
            project,
            &[],
            canonical,
            &[index],
        )?))
    }
    /// Resolve the prepared stage's origin in this actual graph. Project device
    /// identities are unique; no caller-provided latency becomes authority.
    pub(crate) fn parameter_arrival(
        &self,
        input: crate::NativeParameterInputTarget,
    ) -> Result<u32, Invalid> {
        let node = self
            .typed
            .binary_search(&NodeId::Device(input.identity().device_id()))
            .ok()
            .and_then(|index| self.plan.nodes().get(index))
            .ok_or(Invalid("parameter stage is absent from the signal graph"))?;
        Ok(match input.target() {
            hex_lattice_contract::DeviceAutomationTarget::HostOutputGain => {
                node.output_arrival_frames
            }
            _ => node.input_arrival_frames,
        })
    }
    pub(crate) fn prepare(
        project: &Project,
        feeds: &[(usize, usize, f32)],
        canonical: &hex_project::Project,
    ) -> Result<Option<Arc<Self>>, Invalid> {
        let printed = Self::retained_receivers(project, canonical)?;
        Ok(Some(Arc::new(Self::prepare_value(
            project, feeds, canonical, &printed,
        )?)))
    }
    /// The same private topology constructor, retained by closed preparation.
    /// No caller Arc or copied graph declaration can enter this path.
    pub(crate) fn prepare_owned(
        project: &Project,
        feeds: &[(usize, usize, f32)],
        canonical: &hex_project::Project,
    ) -> Result<crate::owned_shared::OwnedShared<Self>, Invalid> {
        let printed = Self::retained_receivers(project, canonical)?;
        Ok(crate::owned_shared::OwnedShared::new_owned(
            Self::prepare_value(project, feeds, canonical, &printed)?,
        ))
    }
    pub(super) fn retained_receivers(
        project: &Project,
        canonical: &hex_project::Project,
    ) -> Result<Vec<usize>, Invalid> {
        let mut indices = Vec::new();
        for receiver in canonical
            .tracks()
            .iter()
            .filter(|track| track.retained_source_path())
        {
            let index = project
                .tracks
                .iter()
                .position(|track| track.canonical_track_id() == Some(receiver.id()))
                .ok_or(Invalid("retained receiver is missing from prepared graph"))?;
            indices
                .try_reserve(1)
                .map_err(|_| Invalid("could not reserve retained receiver graph"))?;
            indices.push(index);
        }
        indices.sort_unstable();
        Ok(indices)
    }
    pub(super) fn prepare_value(
        project: &Project,
        feeds: &[(usize, usize, f32)],
        canonical: &hex_project::Project,
        printed_audio_tracks: &[usize],
    ) -> Result<Self, Invalid> {
        if printed_audio_tracks
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
            || printed_audio_tracks.iter().any(|&index| {
                project
                    .tracks
                    .get(index)
                    .is_none_or(|track| track.instrument_id.is_none())
            })
        {
            return Err(Invalid("invalid printed audio branch"));
        }
        // Bound transient builder/lookup contexts before their first allocation.
        // BTree nodes are control-only opaque construction contexts, never
        // retained DATA or callback owners. No allocator/RSS claim is made.
        let devices = project
            .tracks
            .iter()
            .map(|t| t.device_chain.len())
            .chain(project.return_buses.iter().map(|r| r.device_chain.len()))
            .try_fold(project.main_device_chain.len(), |n, count| {
                n.checked_add(count)
            })
            .ok_or(Invalid("signal graph cardinality overflow"))?;
        let generators = project
            .tracks
            .iter()
            .filter(|t| t.instrument_slot_enabled() || t.foreign_instrument.is_some())
            .count();
        let nodes = project
            .tracks
            .len()
            .checked_mul(4)
            .and_then(|n| n.checked_add(project.return_buses.len().checked_mul(2)?))
            .and_then(|n| n.checked_add(devices))
            .and_then(|n| n.checked_add(generators))
            .and_then(|n| n.checked_add(printed_audio_tracks.len()))
            .and_then(|n| n.checked_add(1))
            .ok_or(Invalid("signal graph cardinality overflow"))?;
        let sends = project
            .tracks
            .iter()
            .try_fold(0usize, |n, t| n.checked_add(t.sends.len()))
            .ok_or(Invalid("signal graph cardinality overflow"))?;
        let edges = nodes
            .checked_sub(1)
            .and_then(|n| n.checked_add(sends))
            .and_then(|n| n.checked_add(feeds.len()))
            .and_then(|n| n.checked_add(canonical.audio_feeds().len()))
            .and_then(|n| n.checked_add(canonical.sidechains().len()))
            .and_then(|n| n.checked_add(printed_audio_tracks.len()))
            .ok_or(Invalid("signal graph cardinality overflow"))?;
        if nodes > MAX_COMPENSATION_NODES || edges > MAX_COMPENSATION_EDGES {
            return Err(error(CompensationError::GraphLimit));
        }
        let canonical_track = |index: usize, id: TrackId| {
            canonical
                .tracks()
                .get(index)
                .filter(|track| track.id() == id)
                .or_else(|| canonical.track(id))
        };
        let mut builder = Builder::try_with_capacity(nodes, edges)?;
        let mut tracks = Vec::new();
        tracks
            .try_reserve_exact(project.tracks.len())
            .map_err(|_| Invalid("could not reserve prepared track plans"))?;
        for (index, track) in project.tracks.iter().enumerate() {
            if track.instrument_runtime_latency != track.instrument_latency {
                return Err(Invalid(
                    "instrument and mutable runtime latency declarations disagree",
                ));
            }
            let id = track
                .canonical_track_id()
                .map_or(index as u64, TrackId::value);
            let audio = builder.node(NodeId::Audio(id), Some(0));
            let input = builder.node(NodeId::TrackInput(id), Some(0));
            let source_input = builder.edge(audio, input);
            let mut previous = input;
            let mut devices = Vec::new();
            for device in track.device_chain.iter().take(track.instrument_position) {
                let node = builder.node(
                    NodeId::Device(device.device_id),
                    device.algorithmic_latency_frames(),
                );
                builder.edge(previous, node);
                previous = node;
                devices.push(node);
            }
            let generator = (track.instrument_slot_enabled() || track.foreign_instrument.is_some())
                .then(|| builder.node(NodeId::Generator(id), track.instrument_latency));
            let merge = builder.node(NodeId::Merge(id), Some(0));
            let audio_merge = builder.edge(previous, merge);
            let generator_merge = generator.map(|node| builder.edge(node, merge));
            previous = merge;
            for device in track.device_chain.iter().skip(track.instrument_position) {
                let node = builder.node(
                    NodeId::Device(device.device_id),
                    device.algorithmic_latency_frames(),
                );
                builder.edge(previous, node);
                previous = node;
                devices.push(node);
            }
            let printed_merge = if printed_audio_tracks.binary_search(&index).is_ok() {
                let node = builder.node(NodeId::PrintedMerge(id), Some(0));
                let processed = builder.edge(previous, node);
                let printed = builder.edge(audio, node);
                previous = node;
                Some((processed, printed))
            } else {
                None
            };
            let fader = builder.node(NodeId::Fader(id), Some(0));
            builder.edge(previous, fader);
            let mut group_output_mutes = Vec::new();
            if let Some(owner) = track
                .canonical_track_id()
                .and_then(|id| canonical_track(index, id))
            {
                let ranges = owner.group_output_mutes();
                group_output_mutes
                    .try_reserve_exact(ranges.len())
                    .map_err(|_| Invalid("could not reserve prepared group output mute ranges"))?;
                group_output_mutes.extend_from_slice(ranges);
            }
            tracks.push(TrackPlan {
                id: track.canonical_track_id(),
                devices,
                generator,
                merge,
                fader,
                source_input,
                audio_merge,
                generator_merge,
                printed_merge,
                output: TrackOutput::Main { edge: 0 },
                sends: Vec::new(),
                audio_feeds: Vec::new(),
                group_output_mutes,
            });
        }
        let mut returns = Vec::new();
        returns
            .try_reserve_exact(project.return_buses.len())
            .map_err(|_| Invalid("could not reserve prepared return plans"))?;
        let mut inputs = Vec::new();
        inputs
            .try_reserve_exact(project.return_buses.len())
            .map_err(|_| Invalid("could not reserve prepared return inputs"))?;
        for bus in &project.return_buses {
            let input = builder.node(NodeId::ReturnInput(bus.id.value()), Some(0));
            inputs.push(input);
            let mut previous = input;
            let mut devices = Vec::new();
            for device in bus.device_chain.iter() {
                let node = builder.node(
                    NodeId::Device(device.device_id),
                    device.algorithmic_latency_frames(),
                );
                builder.edge(previous, node);
                previous = node;
                devices.push(node);
            }
            let output = builder.node(NodeId::ReturnOutput(bus.id.value()), Some(0));
            builder.edge(previous, output);
            returns.push(ReturnPlan {
                id: bus.id,
                devices,
                output,
                main: 0,
                feeds: Vec::new(),
                audio_feeds: Vec::new(),
            });
        }
        let main = builder.node(NodeId::Main, Some(0));
        // Resolve canonical parent IDs and explicit output destinations once during
        // preparation. Each track owns at most one exclusive dry output; authored
        // additive feeds remain separate edges.
        for index in 0..tracks.len() {
            let (parent, explicit_output) = match tracks[index].id {
                Some(id) => {
                    let canonical_track =
                        canonical_track(index, id).ok_or(Invalid("canonical track is missing"))?;
                    (
                        canonical_track.parent_group(),
                        canonical_track.output_destination(),
                    )
                }
                None => (None, hex_project::TrackOutputDestination::Default),
            };
            let from = tracks[index].fader;
            let output = match explicit_output {
                hex_project::TrackOutputDestination::Default => {
                    if let Some(id) = parent {
                        let target = tracks
                            .iter()
                            .position(|candidate| candidate.id == Some(id))
                            .ok_or(Invalid("group output target is missing"))?;
                        let input = builder.edges[tracks[target].source_input].1;
                        TrackOutput::Group {
                            target,
                            edge: builder.edge(from, input),
                        }
                    } else {
                        TrackOutput::Main {
                            edge: builder.edge(from, main),
                        }
                    }
                }
                hex_project::TrackOutputDestination::Main => TrackOutput::Main {
                    edge: builder.edge(from, main),
                },
                hex_project::TrackOutputDestination::Track(id) => {
                    let target = tracks
                        .iter()
                        .position(|candidate| candidate.id == Some(id))
                        .ok_or(Invalid("track output destination is missing"))?;
                    let input = builder.edges[tracks[target].source_input].1;
                    TrackOutput::Track {
                        target,
                        edge: builder.edge(from, input),
                    }
                }
                hex_project::TrackOutputDestination::Return(id) => {
                    let target = returns
                        .iter()
                        .position(|bus| bus.id == id)
                        .ok_or(Invalid("return output destination is missing"))?;
                    let input = *inputs
                        .get(target)
                        .ok_or(Invalid("return output input node is missing"))?;
                    TrackOutput::Return {
                        target,
                        edge: builder.edge(from, input),
                    }
                }
                hex_project::TrackOutputDestination::SendsOnly => TrackOutput::SendsOnly,
            };
            let track = &mut tracks[index];
            track.output = output;
            for send in &project.tracks[index].sends {
                let input = *inputs
                    .get(send.return_index)
                    .ok_or(Invalid("compensation send target is missing"))?;
                track.sends.push(Send {
                    target: send.return_index,
                    gain: send.gain,
                    edge: builder.edge(track.fader, input),
                });
            }
        }
        for bus in &mut returns {
            bus.main = builder.edge(bus.output, main);
        }
        for &(source, target, gain) in feeds {
            let from = returns
                .get(source)
                .ok_or(Invalid("compensation feed source is missing"))?
                .output;
            let to = *inputs
                .get(target)
                .ok_or(Invalid("compensation feed target is missing"))?;
            returns[source].feeds.push(Send {
                target,
                gain,
                edge: builder.edge(from, to),
            });
        }
        for feed in canonical.audio_feeds() {
            let target = tracks
                .iter()
                .position(|track| track.id == Some(feed.destination()))
                .ok_or(Invalid("audio feed destination is missing"))?;
            let to = builder.edges[tracks[target].source_input].1;
            let (from, source) = match feed.source() {
                RoutingOwner::Track(id) => {
                    let index = tracks
                        .iter()
                        .position(|track| track.id == Some(id))
                        .ok_or(Invalid("audio feed source track is missing"))?;
                    (tracks[index].fader, Owner::Track(index))
                }
                RoutingOwner::Return(id) => {
                    let index = returns
                        .iter()
                        .position(|bus| bus.id == id)
                        .ok_or(Invalid("audio feed source return is missing"))?;
                    (returns[index].output, Owner::Return(index))
                }
                RoutingOwner::Main => return Err(Invalid("main cannot feed a track input")),
            };
            let send = Send {
                target,
                gain: feed.gain(),
                edge: builder.edge(from, to),
            };
            match source {
                Owner::Track(index) => tracks[index].audio_feeds.push(send),
                Owner::Return(index) => returns[index].audio_feeds.push(send),
            }
        }
        // The existing Main node remains the pre-Main summing/capture boundary.
        // Serial final-bus nodes extend only the existing content-origin plan.
        let mut main_devices = Vec::new();
        let mut previous_main = main;
        for device in project.main_device_chain.iter() {
            let node = builder.node(
                NodeId::Device(device.device_id),
                device.algorithmic_latency_frames(),
            );
            builder.edge(previous_main, node);
            main_devices.push(node);
            previous_main = node;
        }
        // Key edges participate in the same owner order and arrival plan as
        // audible inputs, but their PCM is delivered only to the detector.
        let mut authored_keys = Vec::new();
        authored_keys
            .try_reserve_exact(canonical.sidechains().len())
            .map_err(|_| Invalid("could not reserve compressor sidechains"))?;
        for route in canonical.sidechains() {
            let destination_device = canonical
                .device(route.device)
                .ok_or(Invalid("sidechain destination device is missing"))?;
            if destination_device.state().type_id() != hex_lattice_contract::VST3_DEVICE_TYPE_ID {
                let capabilities = crate::native_device_port_capabilities_for_class(
                    crate::NativeDeviceClass::Effect,
                    destination_device.state().type_id(),
                )?;
                if !capabilities.has_sidechain_input() {
                    return Err(Invalid(
                        "sidechain destination device has no sidechain input port",
                    ));
                }
            }
            let source_track = tracks
                .iter()
                .position(|track| track.id == Some(route.source))
                .ok_or(Invalid("compressor sidechain source was not prepared"))?;
            let destination = builder
                .nodes
                .iter()
                .position(|(id, _)| *id == NodeId::Device(route.device.value()))
                .ok_or(Invalid("compressor sidechain destination was not prepared"))?;
            let main_edge = builder
                .edges
                .iter()
                .position(|&(_, to)| to == destination)
                .ok_or(Invalid("compressor sidechain main edge was not prepared"))?;
            let key_edge = builder.edge(tracks[source_track].fader, destination);
            authored_keys.push((
                destination,
                KeyStage {
                    source_track,
                    key_edge,
                    main_edge,
                },
            ));
        }
        // Typed identities assign stable generic keys, independent of traversal order.
        let node_count = builder.nodes.len();
        let mut sorted_nodes = Vec::new();
        sorted_nodes
            .try_reserve_exact(node_count)
            .map_err(|_| Invalid("could not reserve signal graph node keys"))?;
        sorted_nodes.extend(
            builder
                .nodes
                .iter()
                .enumerate()
                .map(|(old_index, &(id, _))| (id, old_index)),
        );
        sorted_nodes.sort_unstable_by_key(|&(id, _)| id);
        if sorted_nodes.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Invalid("signal graph has duplicate typed nodes"));
        }
        let mut node_keys = Vec::new();
        node_keys
            .try_reserve_exact(node_count)
            .map_err(|_| Invalid("could not reserve signal graph node keys"))?;
        node_keys.resize(node_count, 0_u64);
        let mut typed = Vec::new();
        typed
            .try_reserve_exact(node_count)
            .map_err(|_| Invalid("could not reserve signal graph typed nodes"))?;
        let mut nodes = Vec::new();
        nodes
            .try_reserve_exact(node_count)
            .map_err(|_| Invalid("could not reserve signal graph latency nodes"))?;
        for (rank, &(id, old_index)) in sorted_nodes.iter().enumerate() {
            let key = rank as u64 + 1;
            node_keys[old_index] = key;
            typed.push(id);
            nodes.push(LatencyNode {
                key,
                latency_frames: builder.nodes[old_index].1,
            });
        }
        let edge_count = builder.edges.len();
        let mut edge_sort = Vec::new();
        edge_sort
            .try_reserve_exact(edge_count)
            .map_err(|_| Invalid("could not reserve signal graph edge sort"))?;
        for (i, &(from, to)) in builder.edges.iter().enumerate() {
            edge_sort.push((node_keys[from], node_keys[to], i));
        }
        edge_sort.sort_unstable();
        let mut edge_keys = Vec::new();
        edge_keys
            .try_reserve_exact(edge_count)
            .map_err(|_| Invalid("could not reserve signal graph edge keys"))?;
        edge_keys.resize(edge_count, 0_u64);
        let mut edges = Vec::new();
        edges
            .try_reserve_exact(edge_count)
            .map_err(|_| Invalid("could not reserve signal graph latency edges"))?;
        for (rank, &(from, to, index)) in edge_sort.iter().enumerate() {
            let key = rank as u64 + 1;
            edge_keys[index] = key;
            edges.push(LatencyEdge { key, from, to });
        }
        let plan =
            LatencyPlan::build(&nodes, &edges, CompensationLimits::default()).map_err(error)?;
        let node_index = |old: usize| -> Result<usize, Invalid> {
            let key = node_keys[old];
            let direct = (key - 1) as usize;
            if plan.nodes().get(direct).is_some_and(|node| node.key == key) {
                Ok(direct)
            } else {
                plan.node_index(key)
                    .ok_or(Invalid("signal graph node mapping is missing"))
            }
        };
        let mut pre_main_edges = Vec::new();
        let mut edge_to_pre_main = Vec::new();
        if main_devices.is_empty() {
            pre_main_edges
                .try_reserve_exact(plan.edges().len())
                .map_err(|_| Invalid("could not reserve pre-main edges"))?;
            pre_main_edges.extend(0..plan.edges().len());
        } else {
            let mut is_main_node = Vec::new();
            is_main_node
                .try_reserve_exact(plan.nodes().len())
                .map_err(|_| Invalid("could not reserve main node mask"))?;
            is_main_node.resize(plan.nodes().len(), false);
            for &old in &main_devices {
                is_main_node[node_index(old)?] = true;
            }
            // A Main Compressor's two stage inputs also need their existing
            // transactional delay histories, unlike ordinary serial Main edges.
            let main_key_edges: Vec<u64> = if authored_keys.is_empty() {
                Vec::new()
            } else {
                let mut keys: Vec<u64> = authored_keys
                    .iter()
                    .filter(|(node, _)| main_devices.contains(node))
                    .flat_map(|(_, stage)| [edge_keys[stage.key_edge], edge_keys[stage.main_edge]])
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                keys
            };
            edge_to_pre_main
                .try_reserve_exact(plan.edges().len())
                .map_err(|_| Invalid("could not reserve pre-main edge map"))?;
            edge_to_pre_main.resize(plan.edges().len(), None);
            pre_main_edges
                .try_reserve_exact(plan.edges().len())
                .map_err(|_| Invalid("could not reserve pre-main edges"))?;
            for (index, edge) in plan.edges().iter().enumerate() {
                if (!is_main_node[edge.from_index] && !is_main_node[edge.to_index])
                    || main_key_edges.binary_search(&edge.key).is_ok()
                {
                    let slot = pre_main_edges.len();
                    pre_main_edges.push(index);
                    edge_to_pre_main[index] = Some(slot);
                }
            }
        }
        let edge_index = |old: usize| -> Result<usize, Invalid> {
            let key = edge_keys[old];
            let direct = (key - 1) as usize;
            let plan_idx = if plan.edges().get(direct).is_some_and(|edge| edge.key == key) {
                direct
            } else {
                plan.edge_index(key)
                    .ok_or(Invalid("signal graph edge mapping is missing"))?
            };
            if edge_to_pre_main.is_empty() {
                Ok(plan_idx)
            } else {
                edge_to_pre_main
                    .get(plan_idx)
                    .copied()
                    .flatten()
                    .ok_or(Invalid("signal graph edge mapping is missing"))
            }
        };
        let mut key_stages = Vec::new();
        if !authored_keys.is_empty() {
            key_stages
                .try_reserve_exact(plan.nodes().len())
                .map_err(|_| Invalid("could not reserve sidechain stage indices"))?;
            key_stages.resize(plan.nodes().len(), None);
            for (destination, stage) in authored_keys {
                key_stages[node_index(destination)?] = Some(KeyStage {
                    source_track: stage.source_track,
                    key_edge: edge_index(stage.key_edge)?,
                    main_edge: edge_index(stage.main_edge)?,
                });
            }
        }
        for track in &mut tracks {
            for device in &mut track.devices {
                *device = node_index(*device)?;
            }
            track.generator = track.generator.map(node_index).transpose()?;
            track.merge = node_index(track.merge)?;
            track.fader = node_index(track.fader)?;
            track.source_input = edge_index(track.source_input)?;
            track.audio_merge = edge_index(track.audio_merge)?;
            track.generator_merge = track.generator_merge.map(edge_index).transpose()?;
            if let Some((processed, printed)) = track.printed_merge {
                track.printed_merge = Some((edge_index(processed)?, edge_index(printed)?));
            }
            match &mut track.output {
                TrackOutput::Main { edge }
                | TrackOutput::Group { edge, .. }
                | TrackOutput::Track { edge, .. }
                | TrackOutput::Return { edge, .. } => {
                    *edge = edge_index(*edge)?;
                }
                TrackOutput::SendsOnly => {}
            }
            for send in track.sends.iter_mut().chain(&mut track.audio_feeds) {
                send.edge = edge_index(send.edge)?;
            }
        }
        for bus in &mut returns {
            for device in &mut bus.devices {
                *device = node_index(*device)?;
            }
            bus.output = node_index(bus.output)?;
            bus.main = edge_index(bus.main)?;
            for feed in bus.feeds.iter_mut().chain(&mut bus.audio_feeds) {
                feed.edge = edge_index(feed.edge)?;
            }
        }
        for device in &mut main_devices {
            *device = node_index(*device)?;
        }
        let track_count = tracks.len();
        let owner_count = track_count
            .checked_add(returns.len())
            .ok_or(Invalid("signal graph owner count overflow"))?;
        let mut order: Vec<_> = tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.fader, Owner::Track(i)))
            .chain(
                returns
                    .iter()
                    .enumerate()
                    .map(|(i, bus)| (bus.output, Owner::Return(i))),
            )
            .collect();
        let identity_topo = plan
            .topological_order()
            .iter()
            .enumerate()
            .all(|(i, &node)| i == node);
        let ranks = if identity_topo {
            Vec::new()
        } else {
            let mut ranks = vec![0; plan.nodes().len()];
            for (rank, &node) in plan.topological_order().iter().enumerate() {
                ranks[node] = rank;
            }
            ranks
        };
        let rank_of = |node: usize| if identity_topo { node } else { ranks[node] };
        if !order.windows(2).all(|p| rank_of(p[0].0) <= rank_of(p[1].0)) {
            order.sort_by_key(|(node, _)| rank_of(*node));
        }

        // Partition owners into topological waves so owners within each wave have
        // zero inter-owner dependencies and may execute in parallel.
        let owner_slot = |owner: Owner| match owner {
            Owner::Track(index) => index,
            Owner::Return(index) => track_count + index,
        };
        let mut wave_depth = vec![0usize; owner_count];
        let mut max_depth = 0usize;
        for &(_, owner) in &order {
            let src_slot = owner_slot(owner);
            let next_depth = wave_depth[src_slot].saturating_add(1);
            match owner {
                Owner::Track(index) => {
                    let track = &tracks[index];
                    match track.output {
                        TrackOutput::Group { target, .. } | TrackOutput::Track { target, .. } => {
                            wave_depth[target] = wave_depth[target].max(next_depth);
                            max_depth = max_depth.max(wave_depth[target]);
                        }
                        TrackOutput::Return { target, .. } => {
                            let dst = track_count + target;
                            wave_depth[dst] = wave_depth[dst].max(next_depth);
                            max_depth = max_depth.max(wave_depth[dst]);
                        }
                        TrackOutput::Main { .. } | TrackOutput::SendsOnly => {}
                    }
                    for send in &track.sends {
                        let dst = track_count + send.target;
                        wave_depth[dst] = wave_depth[dst].max(next_depth);
                        max_depth = max_depth.max(wave_depth[dst]);
                    }
                    for feed in &track.audio_feeds {
                        wave_depth[feed.target] = wave_depth[feed.target].max(next_depth);
                        max_depth = max_depth.max(wave_depth[feed.target]);
                    }
                }
                Owner::Return(index) => {
                    let bus = &returns[index];
                    for feed in &bus.feeds {
                        let dst = track_count + feed.target;
                        wave_depth[dst] = wave_depth[dst].max(next_depth);
                        max_depth = max_depth.max(wave_depth[dst]);
                    }
                    for feed in &bus.audio_feeds {
                        wave_depth[feed.target] = wave_depth[feed.target].max(next_depth);
                        max_depth = max_depth.max(wave_depth[feed.target]);
                    }
                }
            }
            // Sidechain key edges tap a track's output into another owner's device.
            if let Owner::Track(source_index) = owner
                && !key_stages.is_empty()
            {
                for (dst_track, track) in tracks.iter().enumerate() {
                    if dst_track != source_index
                        && track.devices.iter().any(|&node| {
                            key_stages
                                .get(node)
                                .and_then(|stage| *stage)
                                .is_some_and(|stage| stage.source_track == source_index)
                        })
                    {
                        wave_depth[dst_track] = wave_depth[dst_track].max(next_depth);
                        max_depth = max_depth.max(wave_depth[dst_track]);
                    }
                }
                for (dst_return, bus) in returns.iter().enumerate() {
                    if bus.devices.iter().any(|&node| {
                        key_stages
                            .get(node)
                            .and_then(|stage| *stage)
                            .is_some_and(|stage| stage.source_track == source_index)
                    }) {
                        let dst = track_count + dst_return;
                        wave_depth[dst] = wave_depth[dst].max(next_depth);
                        max_depth = max_depth.max(wave_depth[dst]);
                    }
                }
            }
        }
        let owner_waves = if max_depth == 0 {
            if order.is_empty() {
                Vec::new()
            } else {
                vec![OwnerWave {
                    start: 0,
                    end: order.len(),
                }]
            }
        } else {
            order.sort_by_key(|&(node, owner)| (wave_depth[owner_slot(owner)], rank_of(node)));
            let mut waves = Vec::with_capacity(max_depth + 1);
            let mut wave_start = 0;
            while wave_start < order.len() {
                let depth = wave_depth[owner_slot(order[wave_start].1)];
                let mut wave_end = wave_start + 1;
                while wave_end < order.len() && wave_depth[owner_slot(order[wave_end].1)] == depth {
                    wave_end += 1;
                }
                waves.push(OwnerWave {
                    start: wave_start,
                    end: wave_end,
                });
                wave_start = wave_end;
            }
            waves.shrink_to_fit();
            waves
        };
        let owner_order = order.into_iter().map(|(_, owner)| owner).collect();
        let has_group_outputs = tracks
            .iter()
            .any(|track| matches!(track.output, TrackOutput::Group { .. }));
        let has_custom_outputs = tracks.iter().any(|track| {
            matches!(
                track.output,
                TrackOutput::Track { .. } | TrackOutput::Return { .. } | TrackOutput::SendsOnly
            )
        });
        let mut track_indices = Vec::new();
        track_indices
            .try_reserve_exact(tracks.len())
            .map_err(|_| Invalid("could not reserve signal track index"))?;
        let mut track_ids_sorted = true;
        let mut prev_track_id: Option<TrackId> = None;
        for (index, track) in tracks.iter().enumerate() {
            if let Some(id) = track.id {
                if let Some(prev) = prev_track_id
                    && id < prev
                {
                    track_ids_sorted = false;
                }
                prev_track_id = Some(id);
                track_indices.push((id, index));
            }
        }
        if !track_ids_sorted {
            track_indices.sort_unstable_by_key(|(id, _)| *id);
        }
        let graph = Self {
            track_indices,
            has_group_outputs,
            has_custom_outputs,
            main: node_index(main)?,
            main_devices,
            pre_main_edges,
            key_stages,
            plan,
            tracks,
            returns,
            owner_order,
            owner_waves,
            typed,
        };
        // Charge actual prepared table capacity before admitting runtime owners.
        if graph
            .runtime_preflight_bytes()
            .ok_or(Invalid("signal graph storage count overflow"))?
            > MAX_COMPENSATION_BYTES
        {
            return Err(Invalid(
                "signal graph tables exceed the compensation budget",
            ));
        }
        Ok(graph)
    }
}
