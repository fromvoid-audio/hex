//! Signal graph queries, send/feed gain updates, and topological owner-wave partitioning.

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
        let mut next = self.with_plan(self.plan.try_clone().map_err(error)?);
        for (plan_track, compiled_track) in next.tracks.iter_mut().zip(&project.tracks) {
            for (old_send, new_send) in plan_track.sends.iter_mut().zip(&compiled_track.sends) {
                old_send.gain = new_send.gain;
            }
        }
        per_return_cursor.fill(0);
        for &(source, _, gain) in feeds {
            let cursor = &mut per_return_cursor[source];
            next.returns[source].feeds[*cursor].gain = gain;
            *cursor += 1;
        }
        Ok(UpdatedSignalGraph::Updated(Arc::new(next)))
    }

    pub(in crate::signal_graph) fn with_plan(&self, plan: LatencyPlan) -> Self {
        Self {
            plan,
            tracks: self.tracks.clone(),
            returns: self.returns.clone(),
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
        }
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
    pub(in super::super) fn retained_receivers(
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
}

pub(super) fn partition_owner_waves(
    order: &mut [(usize, Owner)],
    tracks: &[TrackPlan],
    returns: &[ReturnPlan],
    key_stages: &[Option<KeyStage>],
    rank_of: impl Fn(usize) -> usize,
) -> Vec<OwnerWave> {
    let track_count = tracks.len();
    let owner_count = track_count + returns.len();
    // Partition owners into topological waves so owners within each wave have
    // zero inter-owner dependencies and may execute in parallel.
    let owner_slot = |owner: Owner| match owner {
        Owner::Track(index) => index,
        Owner::Return(index) => track_count + index,
    };
    let mut wave_depth = vec![0usize; owner_count];
    let mut max_depth = 0usize;
    for &(_, owner) in order.iter() {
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
        // Control edges tap a track's output into another owner's device.
        if let Owner::Track(source_index) = owner
            && !key_stages.is_empty()
        {
            for (dst_track, track) in tracks.iter().enumerate() {
                if dst_track != source_index
                    && track.devices.iter().any(|&node| {
                        key_stages
                            .get(node)
                            .and_then(Option::as_ref)
                            .is_some_and(|stage| {
                                stage
                                    .taps
                                    .iter()
                                    .any(|tap| tap.source_track == source_index)
                            })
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
                        .and_then(Option::as_ref)
                        .is_some_and(|stage| {
                            stage
                                .taps
                                .iter()
                                .any(|tap| tap.source_track == source_index)
                        })
                }) {
                    let dst = track_count + dst_return;
                    wave_depth[dst] = wave_depth[dst].max(next_depth);
                    max_depth = max_depth.max(wave_depth[dst]);
                }
            }
        }
    }
    if max_depth == 0 {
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
    }
}
