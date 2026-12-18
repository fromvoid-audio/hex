//! Pairwise signal graph routing, tail-path, and compensation-history compatibility.

use super::super::*;

impl SignalGraph {
    /// Retained post-fader tails may enter a successor graph only while every
    /// destination on their original default path still names the same owner.
    pub(crate) fn same_default_path(&self, other: &Self, mut id: TrackId) -> bool {
        for _ in 0..=self.tracks.len() {
            let Some(a) = self
                .track_index(id)
                .and_then(|index| self.tracks.get(index))
            else {
                return false;
            };
            let Some(b) = other
                .track_index(id)
                .and_then(|index| other.tracks.get(index))
            else {
                return false;
            };
            let parent = |graph: &Self, output: TrackOutput| match output {
                TrackOutput::Main { .. } => Some(None),
                TrackOutput::Group { target, .. } | TrackOutput::Track { target, .. } => graph
                    .tracks
                    .get(target)
                    .and_then(|track| track.id)
                    .map(Some),
                TrackOutput::Return { .. } | TrackOutput::SendsOnly => None,
            };
            let Some(next) = parent(self, a.output) else {
                return false;
            };
            if Some(next) != parent(other, b.output) {
                return false;
            }
            match next {
                Some(parent) => id = parent,
                None => return true,
            }
        }
        false
    }
    /// An in-flight child tail cannot be fed into a replacement ancestor
    /// processor chain after its predecessor has been detached. Require the
    /// actual prepared ancestor chains to remain identical before transfer.
    pub(crate) fn same_tail_path(
        &self,
        other: &Self,
        old: &Project,
        new: &Project,
        mut id: TrackId,
    ) -> bool {
        if !self.same_default_path(other, id) {
            return false;
        }
        for _ in 0..self.tracks.len() {
            let Some(plan) = self
                .track_index(id)
                .and_then(|index| self.tracks.get(index))
            else {
                return false;
            };
            let TrackOutput::Group { target, .. } = plan.output else {
                return true;
            };
            let Some(parent) = self.tracks.get(target).and_then(|track| track.id) else {
                return false;
            };
            let Some(a) = self
                .track_index(parent)
                .and_then(|index| old.tracks.get(index))
            else {
                return false;
            };
            let Some(b) = other
                .track_index(parent)
                .and_then(|index| new.tracks.get(index))
            else {
                return false;
            };
            if a.device_chain.len() != b.device_chain.len()
                || !a
                    .device_chain
                    .iter()
                    .zip(b.device_chain.iter())
                    .all(|(a, b)| {
                        // Foreign binding metadata alone does not prove an
                        // endpoint lease. Let the predecessor drain instead.
                        !matches!(
                            a.definition,
                            Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                        ) && !matches!(
                            b.definition,
                            Some(hex_lattice::PreparedProcessorFactory::Foreign(_))
                        ) && a.device_id == b.device_id
                            && a.device_type == b.device_type
                            && a.bypassed == b.bypassed
                            && a.matrix == b.matrix
                            && a.configuration == b.configuration
                            && a.automation == b.automation
                    })
            {
                return false;
            }
            id = parent;
        }
        false
    }
    /// With no pre-Main latency or typed feeds, these graphs retain transport
    /// stamps only: every pre-Main edge has zero delay and owns no pending PCM.
    /// Inserting/removing zero-latency effects may change node/edge indices, but
    /// cannot invalidate those stamps. DSP history still follows device owners
    /// in the Session handoff; this is only compensation-history compatibility.
    /// Independent owners may also acquire different topological ranks when a
    /// serial node is added. Compare semantic routing, not those generated ranks.
    pub(in crate::signal_graph) fn clock_only_compatible(&self, other: &Self) -> bool {
        !self.needs_upstream_frame_routing()
            && !other.needs_upstream_frame_routing()
            && self.same_routing(other)
    }
    /// Identify exactly one removed send in an otherwise unchanged flat graph.
    /// Both graphs have zero-delay upstream edges, so the removed edge has no
    /// queued samples; its future input is deliberately disconnected.
    pub(in crate::signal_graph) fn removed_flat_send_from(&self, old: &Self) -> Option<ReturnId> {
        if self.needs_upstream_frame_routing()
            || old.needs_upstream_frame_routing()
            || self.typed != old.typed
            || self.key_stages != old.key_stages
            || self.tracks.len() != old.tracks.len()
            || self.returns.len() != old.returns.len()
            || self
                .returns
                .iter()
                .zip(&old.returns)
                .any(|(a, b)| a.id != b.id || !a.feeds.is_empty() || !b.feeds.is_empty())
        {
            return None;
        }
        let mut removed = None;
        for (new, old_track) in self.tracks.iter().zip(&old.tracks) {
            if new.id != old_track.id
                || !matches!(new.output, TrackOutput::Main { .. })
                || !matches!(old_track.output, TrackOutput::Main { .. })
            {
                return None;
            }
            let mut old_sends = old_track.sends.iter();
            for send in &new.sends {
                let mut prior = old_sends.next()?;
                if prior.target != send.target {
                    if removed.replace((prior.target, prior.edge)).is_some() {
                        return None;
                    }
                    prior = old_sends.next()?;
                }
                if prior.target != send.target || prior.gain != send.gain {
                    return None;
                }
            }
            for prior in old_sends {
                if removed.replace((prior.target, prior.edge)).is_some() {
                    return None;
                }
            }
        }
        let (target, removed_edge) = removed?;
        if old.pre_main_edges.len() != self.pre_main_edges.len().checked_add(1)?
            || !self
                .pre_main_edges
                .iter()
                .enumerate()
                .map(|(i, _)| self.pre_main_endpoints(i))
                .eq(old
                    .pre_main_edges
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != removed_edge)
                    .map(|(i, _)| old.pre_main_endpoints(i)))
        {
            return None;
        }
        old.returns.get(target).map(|bus| bus.id)
    }
    /// A first compensated epoch may start with empty rings only when the old
    /// graph owns no delay history and semantic routes have not changed. DSP
    /// quiescence and source/clock continuity are independently checked by Session.
    pub(crate) fn can_start_compensation_from(&self, other: &Self) -> bool {
        !other.needs_runtime()
            && self.tracks.iter().all(|track| {
                matches!(track.output, TrackOutput::Main { .. }) && track.audio_feeds.is_empty()
            })
            && self.returns.iter().all(|bus| bus.audio_feeds.is_empty())
            && self
                .tracks
                .iter()
                .map(|track| track.id)
                .eq(other.tracks.iter().map(|track| track.id))
            && self.same_routing(other)
    }
    /// Existing output may enter fresh delay rings unchanged. Only processors
    /// moved behind a new latency (or removed from this owner) need to be quiet:
    /// their old residual output has no corresponding new origin during fill.
    pub(crate) fn can_start_chain_from(
        &self,
        nodes: &[usize],
        old: &Self,
        old_nodes: &[usize],
        chain: &hex_lattice::NativeRuntimeChain,
    ) -> bool {
        if chain.is_empty() {
            return true; // Fused stateless matrices own no residual output.
        }
        old_nodes.len() == chain.len()
            && old_nodes.iter().enumerate().all(|(index, &old_node)| {
                let unchanged_origin = old
                    .typed
                    .get(old_node)
                    .and_then(|id| self.typed.binary_search(id).ok())
                    .filter(|node| nodes.contains(node))
                    .and_then(|node| self.plan.nodes().get(node))
                    .is_some_and(|node| {
                        node.input_arrival_frames == 0 && node.output_arrival_frames == 0
                    });
                unchanged_origin || chain.committed_range_is_quiescent(index..index + 1)
            })
    }
    /// Match a track in `self` by canonical `TrackId` when present, or by
    /// positional index for synthetic anonymous tracks (`id == None`).
    pub(in crate::signal_graph) fn matching_track(
        &self,
        index: usize,
        id: Option<TrackId>,
    ) -> Option<&TrackPlan> {
        match id {
            Some(id) => self.track_index(id).and_then(|j| self.tracks.get(j)),
            None => self.tracks.get(index).filter(|b| b.id.is_none()),
        }
    }

    pub(in crate::signal_graph) fn same_routing(&self, other: &Self) -> bool {
        if !self.same_sidechain_routes(other)
            || self.tracks.len() != other.tracks.len()
            || self.track_indices.len() != other.track_indices.len()
            || self.returns.len() != other.returns.len()
        {
            return false;
        }
        let target_track_id = |graph: &Self, target: usize| {
            graph.tracks.get(target).map(|track| {
                track
                    .id
                    .map_or((false, target as u64), |id| (true, id.value()))
            })
        };
        self.tracks.iter().enumerate().all(|(index, a)| {
            let Some(b) = other.matching_track(index, a.id) else {
                return false;
            };
            std::mem::discriminant(&a.output) == std::mem::discriminant(&b.output)
                && match (a.output, b.output) {
                    (
                        TrackOutput::Group { target: a, .. },
                        TrackOutput::Group { target: b, .. },
                    )
                    | (
                        TrackOutput::Track { target: a, .. },
                        TrackOutput::Track { target: b, .. },
                    ) => target_track_id(self, a)
                        .is_some_and(|id| target_track_id(other, b) == Some(id)),
                    (
                        TrackOutput::Return { target: a, .. },
                        TrackOutput::Return { target: b, .. },
                    ) => a == b,
                    _ => true,
                }
                && a.sends
                    .iter()
                    .map(|send| send.target)
                    .eq(b.sends.iter().map(|send| send.target))
        }) && self.returns.iter().zip(&other.returns).all(|(a, b)| {
            a.id == b.id
                && a.feeds
                    .iter()
                    .map(|send| send.target)
                    .eq(b.feeds.iter().map(|send| send.target))
        })
    }
    pub(in crate::signal_graph) fn history_compatible(&self, other: &Self) -> bool {
        // The delay bank normally still uses its own immutable graph.
        // Rebound banks must retain the full routing and origin checks.
        std::ptr::eq(self, other)
            || self.clock_only_compatible(other)
            || self.pre_main_compatible(other)
    }
    pub(crate) fn pre_main_compatible(&self, other: &Self) -> bool {
        let owner_key = |graph: &Self, owner| match owner {
            Owner::Track(index) => graph.tracks.get(index).map(|track| {
                track
                    .id
                    .map_or((0_u8, index as u64), |id| (1_u8, id.value()))
            }),
            Owner::Return(index) => graph.returns.get(index).map(|bus| (2_u8, bus.id.value())),
        };
        if !self.same_sidechain_routes(other)
            || self.tracks.len() != other.tracks.len()
            || self.track_indices.len() != other.track_indices.len()
            || self.returns.len() != other.returns.len()
            || self.owner_order.len() != other.owner_order.len()
            || !self
                .owner_order
                .iter()
                .map(|&owner| owner_key(self, owner))
                .eq(other
                    .owner_order
                    .iter()
                    .map(|&owner| owner_key(other, owner)))
            || self.pre_main_edges.len() != other.pre_main_edges.len()
        {
            return false;
        }
        // Gain changes affect newly entering samples, not topology or the
        // identity of pending PCM already held in an unchanged delay edge.
        // Visual track reorders may shift local track indices while leaving
        // every typed pre-Main edge position and delay identical.
        let same_return_edges = |a: &[Send], b: &[Send]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| (a.target, a.edge) == (b.target, b.edge))
        };
        let same_edge_slots = |a: &[Send], b: &[Send]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.edge == b.edge)
        };
        let same_output = |a: TrackOutput, b: TrackOutput| match (a, b) {
            (TrackOutput::Main { edge: a }, TrackOutput::Main { edge: b })
            | (TrackOutput::Group { edge: a, .. }, TrackOutput::Group { edge: b, .. })
            | (TrackOutput::Track { edge: a, .. }, TrackOutput::Track { edge: b, .. }) => a == b,
            (
                TrackOutput::Return {
                    target: ta,
                    edge: a,
                },
                TrackOutput::Return {
                    target: tb,
                    edge: b,
                },
            ) => ta == tb && a == b,
            (TrackOutput::SendsOnly, TrackOutput::SendsOnly) => true,
            _ => false,
        };
        if !self.tracks.iter().enumerate().all(|(index, a)| {
            let Some(b) = other.matching_track(index, a.id) else {
                return false;
            };
            same_output(a.output, b.output)
                && same_return_edges(&a.sends, &b.sends)
                && same_edge_slots(&a.audio_feeds, &b.audio_feeds)
        }) || !self.returns.iter().zip(&other.returns).all(|(a, b)| {
            a.id == b.id
                && same_return_edges(&a.feeds, &b.feeds)
                && same_edge_slots(&a.audio_feeds, &b.audio_feeds)
        }) {
            return false;
        }
        let current = self
            .typed
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.main_devices.contains(i));
        let previous = other
            .typed
            .iter()
            .enumerate()
            .filter(|(i, _)| !other.main_devices.contains(i));
        if !current
            .clone()
            .map(|(_, id)| id)
            .eq(previous.clone().map(|(_, id)| id))
        {
            return false;
        }
        if !current.zip(previous).all(|((i, _), (j, _))| {
            let (a, b) = (self.plan.nodes()[i], other.plan.nodes()[j]);
            (
                a.latency_frames,
                a.input_arrival_frames,
                a.output_arrival_frames,
            ) == (
                b.latency_frames,
                b.input_arrival_frames,
                b.output_arrival_frames,
            )
        }) {
            return false;
        }
        self.pre_main_edges
            .iter()
            .zip(&other.pre_main_edges)
            .all(|(i, j)| {
                let (a, b) = (self.plan.edges()[*i], other.plan.edges()[*j]);
                (
                    self.typed[a.from_index],
                    self.typed[a.to_index],
                    a.delay_frames,
                ) == (
                    other.typed[b.from_index],
                    other.typed[b.to_index],
                    b.delay_frames,
                )
            })
    }
    pub(crate) fn compatible(&self, other: &Self) -> bool {
        self.plan == other.plan
            && self.typed == other.typed
            && self
                .tracks
                .iter()
                .map(|track| track.id)
                .eq(other.tracks.iter().map(|track| track.id))
            && self
                .returns
                .iter()
                .map(|bus| bus.id)
                .eq(other.returns.iter().map(|bus| bus.id))
    }
}
