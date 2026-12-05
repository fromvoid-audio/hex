//! Signal graph routing queries, storage/tail budgets, and history compatibility.

use super::*;

impl SignalGraph {
    pub(crate) fn table_bytes(&self) -> Option<usize> {
        size_of::<Self>()
            .checked_add(2 * size_of::<usize>())?
            .checked_add(self.nested_bytes()?)
    }
    pub(crate) fn nested_bytes(&self) -> Option<usize> {
        let Self {
            plan,
            tracks,
            returns,
            owner_order,
            owner_waves,
            track_indices,
            has_group_outputs: _,
            has_custom_outputs: _,
            main: _,
            main_devices,
            pre_main_edges,
            key_stages,
            typed,
        } = self;
        let mut total = plan
            .storage_bytes()
            .ok()?
            .checked_add(typed.capacity().checked_mul(size_of::<NodeId>())?)?
            .checked_add(tracks.capacity().checked_mul(size_of::<TrackPlan>())?)?
            .checked_add(returns.capacity().checked_mul(size_of::<ReturnPlan>())?)?
            .checked_add(owner_order.capacity().checked_mul(size_of::<Owner>())?)?
            .checked_add(owner_waves.capacity().checked_mul(size_of::<OwnerWave>())?)?
            .checked_add(
                track_indices
                    .capacity()
                    .checked_mul(size_of::<(TrackId, usize)>())?,
            )?;
        total = total.checked_add(main_devices.capacity().checked_mul(size_of::<usize>())?)?;
        total = total.checked_add(pre_main_edges.capacity().checked_mul(size_of::<usize>())?)?;
        total = total.checked_add(
            key_stages
                .capacity()
                .checked_mul(size_of::<Option<KeyStage>>())?,
        )?;
        for track in tracks {
            total = total
                .checked_add(track.devices.capacity().checked_mul(size_of::<usize>())?)?
                .checked_add(track.sends.capacity().checked_mul(size_of::<Send>())?)?
                .checked_add(
                    track
                        .group_output_mutes
                        .capacity()
                        .checked_mul(size_of::<GroupOutputMuteRange>())?,
                )?
                .checked_add(
                    track
                        .audio_feeds
                        .capacity()
                        .checked_mul(size_of::<Send>())?,
                )?;
        }
        for bus in returns {
            total = total
                .checked_add(bus.devices.capacity().checked_mul(size_of::<usize>())?)?
                .checked_add(bus.feeds.capacity().checked_mul(size_of::<Send>())?)?
                .checked_add(bus.audio_feeds.capacity().checked_mul(size_of::<Send>())?)?;
        }
        Some(total)
    }
    /// Retain immutable topology even at zero arrival; runtime allocation and
    /// compensated execution follow the actual latency/typed-routing requirement.
    pub(crate) fn needs_runtime(&self) -> bool {
        self.plan.max_latency_frames() != 0
            || !self.key_stages.is_empty()
            || self.has_group_outputs
            || self.has_custom_outputs
            || self.tracks.iter().any(|track| {
                !track.audio_feeds.is_empty()
                    || track.printed_merge.is_some()
                    || !track.group_output_mutes.is_empty()
            })
            || self.returns.iter().any(|bus| !bus.audio_feeds.is_empty())
    }
    /// Main's input arrival: the frame at which every aligned path is summed.
    pub(crate) fn main_input_arrival(&self) -> u32 {
        self.plan.nodes()[self.main].input_arrival_frames
    }

    /// A serial audio prefix can continue after a delay epoch reset if its
    /// retained stages use the current origin throughout. Delayed, key and
    /// printed paths may need samples or origin stamps from the old epoch.
    /// A generator contribution requires the caller to retain that generator.
    pub(crate) fn track_prefix_has_unbuffered_input(
        &self,
        index: usize,
        length: usize,
        retained_generator: bool,
    ) -> bool {
        let Some(track) = self.tracks.get(index) else {
            return false;
        };
        let Some(stages) = track.devices.get(..length) else {
            return false;
        };
        track.generator.is_some() == retained_generator
            && track.printed_merge.is_none()
            && self.stages_use_current_origin(stages)
    }

    /// All Return stages can run immediately after a delay epoch reset when
    /// neither the send alignment nor the chain needs older origin stamps.
    pub(crate) fn return_chain_has_unbuffered_input(&self, index: usize) -> bool {
        self.returns
            .get(index)
            .is_some_and(|bus| self.stages_use_current_origin(&bus.devices))
    }

    pub(super) fn stages_use_current_origin(&self, stages: &[usize]) -> bool {
        !stages.is_empty()
            && stages.iter().all(|&index| {
                self.key_stages.get(index).is_none_or(Option::is_none)
                    && self.plan.nodes().get(index).is_some_and(|stage| {
                        stage.input_arrival_frames == 0 && stage.output_arrival_frames == 0
                    })
            })
    }

    /// A detached copy of `track`'s instrument suffix, rendered from the
    /// source origin and summed straight into Main's input, lands on Main's
    /// clock (Pulse #4188). That holds when the instrument output arrives at
    /// the origin and the track's own edge to Main carries no compensation
    /// delay, so the suffix latency alone reaches Main and that edge buffers
    /// none of the track's PCM.
    pub(crate) fn detached_suffix_reaches_main_aligned(&self, track: usize) -> bool {
        let Some(plan) = self.tracks.get(track) else {
            return false;
        };
        let TrackOutput::Main { edge } = plan.output else {
            return false;
        };
        let generator_at_origin = plan
            .generator
            .and_then(|node| self.plan.nodes().get(node))
            .is_some_and(|node| node.output_arrival_frames == 0);
        let undelayed = self
            .pre_main_edges
            .get(edge)
            .and_then(|index| self.plan.edges().get(*index))
            .is_some_and(|edge| edge.delay_frames == 0);
        generator_at_origin && undelayed
    }
    pub(crate) fn has_group_outputs(&self) -> bool {
        self.has_group_outputs
    }
    /// Contiguous slices of `owner_order` partitioned into dependency-free waves.
    pub(crate) fn owner_waves(&self) -> &[OwnerWave] {
        &self.owner_waves
    }
    /// Whether `node` consumes a sidechain key tap from another track.
    pub(crate) fn stage_has_key(&self, node: usize) -> bool {
        self.key_stages.get(node).and_then(|stage| *stage).is_some()
    }
    /// Source track index feeding `node`'s sidechain key input, if any.
    pub(crate) fn key_source_track(&self, node: usize) -> Option<usize> {
        self.key_stages
            .get(node)
            .and_then(|stage| *stage)
            .map(|stage| stage.source_track)
    }
    /// Stable ID lookup is prepared off callback; the returned slot belongs to
    /// this exact immutable graph and its matching Arrangement track inventory.
    pub(crate) fn track_index(&self, id: TrackId) -> Option<usize> {
        self.track_indices
            .binary_search_by_key(&id, |(track, _)| *track)
            .ok()
            .and_then(|index| self.track_indices.get(index).map(|(_, slot)| *slot))
    }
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
    /// The original zero-latency group class excludes authored feeds; the
    /// audio-only compensated class below handles them under tighter checks.
    pub(crate) fn supports_closed_group_stream(&self) -> bool {
        self.plan.max_latency_frames() == 0
            && self.has_group_outputs
            && self
                .tracks
                .iter()
                .all(|track| track.audio_feeds.is_empty() && track.printed_merge.is_none())
            && self.returns.iter().all(|bus| bus.audio_feeds.is_empty())
    }
    /// Grouped audio and track feeds read local sources at the current
    /// transport frontier; edge delays retain PCM, not additional pages.
    pub(crate) fn supports_closed_compensated_audio_groups(&self) -> bool {
        self.has_group_outputs
            && self.key_stages.is_empty()
            && self.returns.is_empty()
            && self.tracks.iter().all(|track| {
                track.generator.is_none()
                    && track.printed_merge.is_none()
                    && track.group_output_mutes.is_empty()
            })
    }
    /// Flat authored track feeds carry rendered PCM through graph edges; they
    /// do not fetch additional pages beyond the local track source frontier.
    pub(crate) fn supports_closed_compensated_track_feeds(&self) -> bool {
        !self.has_group_outputs
            && self.key_stages.is_empty()
            && self.returns.is_empty()
            && self
                .tracks
                .iter()
                .any(|track| !track.audio_feeds.is_empty())
            && self.tracks.iter().all(|track| {
                track.generator.is_none()
                    && track.printed_merge.is_none()
                    && track.group_output_mutes.is_empty()
                    && matches!(track.output, TrackOutput::Main { .. })
            })
    }
    /// Return sends and feeds carry PCM rendered from the current source
    /// frontier; their graph edges retain samples rather than stream pages.
    pub(crate) fn supports_closed_compensated_audio_returns(&self) -> bool {
        self.key_stages.is_empty()
            && !self.returns.is_empty()
            && self.tracks.iter().all(|track| {
                track.generator.is_none()
                    && track.printed_merge.is_none()
                    && track.group_output_mutes.is_empty()
            })
    }
    /// Serial Main latency needs clock history, but does not require rendering
    /// all upstream sources and effects one sample at a time. Typed audio feeds
    /// and pre-Main latency still use the general compensated routing kernel.
    pub(crate) fn needs_upstream_frame_routing(&self) -> bool {
        self.main_latency() != 0
            || !self.key_stages.is_empty()
            || self.has_group_outputs
            || self.has_custom_outputs
            || self
                .tracks
                .iter()
                .any(|track| !track.audio_feeds.is_empty() || track.printed_merge.is_some())
            || self.returns.iter().any(|bus| !bus.audio_feeds.is_empty())
    }
    /// A flat graph has no consumer of a track's unaligned fader output.
    /// Its independent Main alignment edges can advance in a different owner
    /// order as long as each edge preserves its own frame order.
    pub(crate) fn independent_main_routes(&self) -> bool {
        !self.has_group_outputs
            && !self.has_custom_outputs
            && self.key_stages.is_empty()
            && self.returns.is_empty()
            && self.tracks.iter().all(|track| track.audio_feeds.is_empty())
    }
    /// Acyclic tracks (including group buses, active clip-cut audio releases,
    /// gain recording, and recorded scalar automation), sidechains, return
    /// buses, and Main chains can run whole compensated blocks in topological
    /// `owner_order` once the stamp ring covers `plan.max_latency_frames()`
    /// consecutive running frames.
    pub(crate) fn supports_block_compensated_routing(&self) -> bool {
        !self.has_custom_outputs
            && self
                .tracks
                .iter()
                .all(|track| track.audio_feeds.is_empty() && track.printed_merge.is_none())
            && self.returns.iter().all(|bus| bus.audio_feeds.is_empty())
    }
    /// Reserve a default-output plane and a separately authorized send plane
    /// only for grouped graphs that can use block routing.
    pub(crate) fn grouped_tail_windows(&self) -> usize {
        if self.has_group_outputs() && self.supports_block_compensated_routing() {
            self.tracks.len() * 2
        } else {
            0
        }
    }

    pub(crate) fn resident_main_alignment(&self, index: usize) -> Option<(usize, u32)> {
        let track = self.tracks.get(index)?;
        let TrackOutput::Main { edge } = track.output else {
            return None;
        };
        (track.generator.is_none()
            && track.printed_merge.is_none()
            && track.group_output_mutes.is_empty()
            && self.plan.edges()[self.pre_main_edges[track.source_input]].delay_frames == 0
            && self.plan.edges()[self.pre_main_edges[track.audio_merge]].delay_frames == 0)
            .then_some((edge, self.plan.nodes()[track.fader].output_arrival_frames))
    }

    /// One fader feeds both Main and a single Return input at the same origin.
    pub(crate) fn direct_return_send(&self, id: ReturnId, gain: f32) -> bool {
        let ([track], [bus]) = (self.tracks.as_slice(), self.returns.as_slice()) else {
            return false;
        };
        let [send] = track.sends.as_slice() else {
            return false;
        };
        bus.id == id
            && send.target == 0
            && send.gain == gain
            && bus.feeds.is_empty()
            && bus.audio_feeds.is_empty()
            && track.audio_feeds.is_empty()
            && !self.has_group_outputs
            && self.key_stages.is_empty()
            && self
                .resident_main_alignment(0)
                .is_some_and(|(_, arrival)| arrival == 0)
            && self
                .plan
                .edges()
                .get(send.edge)
                .is_some_and(|edge| edge.delay_frames == 0)
    }
    /// With no pre-Main latency or typed feeds, these graphs retain transport
    /// stamps only: every pre-Main edge has zero delay and owns no pending PCM.
    /// Inserting/removing zero-latency effects may change node/edge indices, but
    /// cannot invalidate those stamps. DSP history still follows device owners
    /// in the Session handoff; this is only compensation-history compatibility.
    /// Independent owners may also acquire different topological ranks when a
    /// serial node is added. Compare semantic routing, not those generated ranks.
    pub(super) fn clock_only_compatible(&self, other: &Self) -> bool {
        !self.needs_upstream_frame_routing()
            && !other.needs_upstream_frame_routing()
            && self.same_routing(other)
    }
    /// Identify exactly one removed send in an otherwise unchanged flat graph.
    /// Both graphs have zero-delay upstream edges, so the removed edge has no
    /// queued samples; its future input is deliberately disconnected.
    pub(super) fn removed_flat_send_from(&self, old: &Self) -> Option<ReturnId> {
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
    pub(super) fn same_routing(&self, other: &Self) -> bool {
        self.key_stages == other.key_stages
            && self.tracks.len() == other.tracks.len()
            && self.returns.len() == other.returns.len()
            && self.tracks.iter().zip(&other.tracks).all(|(a, b)| {
                a.id == b.id
                    && std::mem::discriminant(&a.output) == std::mem::discriminant(&b.output)
                    && match (a.output, b.output) {
                        (
                            TrackOutput::Group { target: a, .. },
                            TrackOutput::Group { target: b, .. },
                        )
                        | (
                            TrackOutput::Track { target: a, .. },
                            TrackOutput::Track { target: b, .. },
                        )
                        | (
                            TrackOutput::Return { target: a, .. },
                            TrackOutput::Return { target: b, .. },
                        ) => a == b,
                        _ => true,
                    }
                    && a.sends
                        .iter()
                        .map(|send| send.target)
                        .eq(b.sends.iter().map(|send| send.target))
            })
            && self.returns.iter().zip(&other.returns).all(|(a, b)| {
                a.id == b.id
                    && a.feeds
                        .iter()
                        .map(|send| send.target)
                        .eq(b.feeds.iter().map(|send| send.target))
            })
    }
    pub(super) fn history_compatible(&self, other: &Self) -> bool {
        self.clock_only_compatible(other) || self.pre_main_compatible(other)
    }
    pub(crate) fn pre_main_compatible(&self, other: &Self) -> bool {
        if self.key_stages != other.key_stages
            || self.tracks.len() != other.tracks.len()
            || self.returns.len() != other.returns.len()
            || self.owner_order != other.owner_order
            || self.pre_main_edges.len() != other.pre_main_edges.len()
        {
            return false;
        }
        // Gain changes affect newly entering samples, not topology or the
        // identity of pending PCM already held in an unchanged delay edge.
        let same_edges = |a: &[Send], b: &[Send]| {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(a, b)| (a.target, a.edge) == (b.target, b.edge))
        };
        if !self.tracks.iter().zip(&other.tracks).all(|(a, b)| {
            a.id == b.id
                && a.output == b.output
                && same_edges(&a.sends, &b.sends)
                && same_edges(&a.audio_feeds, &b.audio_feeds)
        }) || !self.returns.iter().zip(&other.returns).all(|(a, b)| {
            a.id == b.id
                && same_edges(&a.feeds, &b.feeds)
                && same_edges(&a.audio_feeds, &b.audio_feeds)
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
    /// Typed endpoints of the pre-Main edge at `position`.
    pub(super) fn pre_main_endpoints(&self, position: usize) -> Option<(NodeId, NodeId)> {
        let edge = self.plan.edges().get(*self.pre_main_edges.get(position)?)?;
        Some((
            *self.typed.get(edge.from_index)?,
            *self.typed.get(edge.to_index)?,
        ))
    }
    /// A retained compressor's key and program inputs must keep their typed
    /// endpoints. Stages are ordered by typed destination, while their local
    /// node, source-track and edge indices can shift in a cold-track edit.
    pub(super) fn same_sidechain_routes(&self, other: &Self) -> bool {
        let mut previous = other.key_stages.iter().flatten();
        self.key_stages.iter().flatten().all(|stage| {
            let Some(old) = previous.next() else {
                return false;
            };
            [
                (stage.key_edge, old.key_edge),
                (stage.main_edge, old.main_edge),
            ]
            .into_iter()
            .all(|(edge, old)| {
                self.pre_main_endpoints(edge)
                    .is_some_and(|ends| other.pre_main_endpoints(old) == Some(ends))
            })
        }) && previous.next().is_none()
    }
    /// Visit the pre-Main edges of `self` and `other` that join the same typed
    /// endpoints, as `(self plan edge, other plan edge)`. Both lists are sorted
    /// by typed endpoints (stable keys follow `NodeId` order), so this is one
    /// bounded merge walk. An edge present on only one side must carry no
    /// delay, so it holds no in-flight PCM; a paired edge must keep its delay.
    /// Returns false on any other mismatch.
    pub(super) fn pair_retained_pre_main_edges(
        &self,
        other: &Self,
        fresh: Option<FreshHistory>,
        mut visit: impl FnMut(usize, usize),
    ) -> bool {
        let key = |graph: &Self, position: usize| {
            graph
                .pre_main_endpoints(position)
                .zip(graph.pre_main_edges.get(position).copied())
        };
        let delay = |graph: &Self, index: usize| graph.plan.edges()[index].delay_frames;
        let (mut a, mut b) = (0, 0);
        loop {
            if fresh.is_some_and(|owner| self.pre_main_edge_touches_owner(a, owner)) {
                a += 1;
                continue;
            }
            if fresh.is_some_and(|owner| other.pre_main_edge_touches_owner(b, owner)) {
                b += 1;
                continue;
            }
            match (key(self, a), key(other, b)) {
                (None, None) => {
                    return a == self.pre_main_edges.len() && b == other.pre_main_edges.len();
                }
                (Some((ka, ia)), Some((kb, ib))) if ka == kb => {
                    if delay(self, ia) != delay(other, ib) {
                        return false;
                    }
                    visit(ia, ib);
                    a += 1;
                    b += 1;
                }
                (Some((ka, ia)), kb) if kb.is_none_or(|(kb, _)| ka < kb) => {
                    if delay(self, ia) != 0 {
                        return false;
                    }
                    a += 1;
                }
                (_, Some((_, ib))) => {
                    if delay(other, ib) != 0 {
                        return false;
                    }
                    b += 1;
                }
                (Some(_), None) => return false,
            }
        }
    }
    pub(super) fn pre_main_edge_touches_owner(&self, position: usize, owner: FreshHistory) -> bool {
        self.pre_main_endpoints(position)
            .is_some_and(|(from, to)| owner.contains(from) || owner.contains(to))
    }

    /// Cold tracks may have a Group output. Cold tracks and staged removals
    /// may have ordinary Return sends. Incoming routes, authored feeds and
    /// keys still need their own proof.
    pub(super) fn is_independent_track(&self, id: TrackId, owner: FreshHistory) -> bool {
        let cold = matches!(owner, FreshHistory::ColdTrack(_));
        let allow_sends = cold || matches!(owner, FreshHistory::RemovedTrack { staged: true, .. });
        let group_edge = if let Some(track) = self.tracks.iter().find(|track| track.id == Some(id))
        {
            if !track.devices.is_empty() {
                return false;
            }
            match track.output {
                TrackOutput::Main { .. } => None,
                TrackOutput::Group { edge, .. } if cold => Some(edge),
                TrackOutput::Group { .. }
                | TrackOutput::Track { .. }
                | TrackOutput::Return { .. }
                | TrackOutput::SendsOnly => return false,
            }
        } else {
            None
        };
        self.pre_main_edges
            .iter()
            .enumerate()
            .all(|(index, &edge)| {
                let Some((from, to)) = self.pre_main_endpoints(index) else {
                    return false;
                };
                match (from.belongs_to_track(id), to.belongs_to_track(id)) {
                    (true, false) => {
                        from == NodeId::Fader(id.value())
                            && (to == NodeId::Main
                                || (allow_sends && matches!(to, NodeId::ReturnInput(_)))
                                || (group_edge == Some(edge)
                                    && matches!(to, NodeId::TrackInput(_))))
                    }
                    (false, true) => false,
                    _ => true,
                }
            })
    }

    /// Boundary edges belong to the leaf's outgoing Main/Group and Return paths.
    /// The shared destination nodes and their edges remain in the history proof.
    pub(super) fn changed_track_owns_local_history(
        &self,
        id: TrackId,
        owner: FreshHistory,
    ) -> bool {
        let Some(track) = self.tracks.iter().find(|track| track.id == Some(id)) else {
            return false;
        };
        let output_edge = match track.output {
            TrackOutput::Main { edge } | TrackOutput::Group { edge, .. } => edge,
            TrackOutput::Track { .. } | TrackOutput::Return { .. } | TrackOutput::SendsOnly => {
                return false;
            }
        };
        self.pre_main_edges.iter().enumerate().all(|(index, _)| {
            let Some((from, to)) = self.pre_main_endpoints(index) else {
                return false;
            };
            match (owner.contains(from), owner.contains(to)) {
                (true, false) => {
                    from == NodeId::Fader(id.value())
                        && (index == output_edge || matches!(to, NodeId::ReturnInput(_)))
                }
                (false, true) => false,
                _ => true,
            }
        })
    }
    /// Boundary edges belong to direct Track sends into this Return and the
    /// Return's own output to Main. No Return-to-Return feeds or sidechains
    /// may leave or enter the changed Return.
    pub(super) fn changed_return_owns_local_history(
        &self,
        id: ReturnId,
        owner: FreshHistory,
    ) -> bool {
        let Some(bus) = self.returns.iter().find(|bus| bus.id == id) else {
            return false;
        };
        if !bus.feeds.is_empty() || !bus.audio_feeds.is_empty() {
            return false;
        }
        self.pre_main_edges.iter().enumerate().all(|(index, _)| {
            let Some((from, to)) = self.pre_main_endpoints(index) else {
                return false;
            };
            match (owner.contains(from), owner.contains(to)) {
                (true, true) => true,
                (true, false) => from == NodeId::ReturnOutput(id.value()) && to == NodeId::Main,
                (false, true) => {
                    matches!(from, NodeId::Fader(_)) && to == NodeId::ReturnInput(id.value())
                }
                (false, false) => true,
            }
        })
    }

    /// One new empty Return may begin with silent history only when retained
    /// Returns keep their order and no edge feeds it or routes it beyond Main.
    pub(crate) fn added_isolated_return_from(&self, other: &Self) -> Option<ReturnId> {
        if self.returns.len() != other.returns.len().checked_add(1)? {
            return None;
        }
        let index = self
            .returns
            .iter()
            .zip(&other.returns)
            .position(|(candidate, old)| candidate.id != old.id)
            .unwrap_or(other.returns.len());
        if !self
            .returns
            .iter()
            .skip(index + 1)
            .map(|bus| bus.id)
            .eq(other.returns.iter().skip(index).map(|bus| bus.id))
        {
            return None;
        }
        let bus = self.returns.get(index)?;
        if !bus.devices.is_empty() || !bus.feeds.is_empty() || !bus.audio_feeds.is_empty() {
            return None;
        }
        let input = NodeId::ReturnInput(bus.id.value());
        let output = NodeId::ReturnOutput(bus.id.value());
        self.pre_main_edges
            .iter()
            .enumerate()
            .all(|(index, _)| {
                let Some((from, to)) = self.pre_main_endpoints(index) else {
                    return false;
                };
                match (from == input || from == output, to == input || to == output) {
                    (true, true) => from == input && to == output,
                    (true, false) => from == output && to == NodeId::Main,
                    (false, true) => false,
                    (false, false) => true,
                }
            })
            .then_some(bus.id)
    }

    /// Relaxed `pre_main_compatible` for copying delay history into a fresh
    /// graph (Pulse #4188). Owners, routing targets and every routed edge's
    /// typed endpoints are unchanged, and nodes on both sides keep their actual
    /// latency and arrivals. Edge positions may shift: a zero-latency node with
    /// only zero-delay edges (for example an unbound source's generator) may
    /// appear or disappear. This can also change the order of independent
    /// owners. Each graph uses its own topological order, while history follows
    /// the unchanged typed edges. History must be copied through
    /// `pair_retained_pre_main_edges`, never by position.
    pub(super) fn pre_main_history_maps_from(&self, other: &Self) -> bool {
        self.retained_pre_main_history_maps_from(other, None)
    }
    /// A changed owner is excluded only after the handoff proves its source
    /// contract. Removed tracks and approved cuts may retire outgoing PCM;
    /// all other excluded edges must be silent in both runtimes.
    pub(super) fn retained_pre_main_history_maps_from(
        &self,
        other: &Self,
        fresh: Option<FreshHistory>,
    ) -> bool {
        let owner_key = |graph: &Self, owner| match owner {
            Owner::Track(index) => graph.tracks[index].id.map(|id| (false, id.value())),
            Owner::Return(index) => Some((true, graph.returns[index].id.value())),
        };
        let retained_order = |graph: &Self, owner| {
            let key = owner_key(graph, owner);
            fresh
                .is_none_or(|owner| {
                    key != Some(match owner {
                        FreshHistory::Track(id)
                        | FreshHistory::ColdTrack(id)
                        | FreshHistory::RemovedTrack { track: id, .. }
                        | FreshHistory::ChangedTrack { track: id, .. } => (false, id.value()),
                        FreshHistory::Return(id) | FreshHistory::ChangedReturn { bus: id, .. } => {
                            (true, id.value())
                        }
                    })
                })
                .then_some(key)
        };
        let track_indices_can_shift = matches!(fresh, Some(FreshHistory::ColdTrack(_)));
        let same_keys = if track_indices_can_shift {
            self.same_sidechain_routes(other)
        } else {
            self.key_stages == other.key_stages
        };
        if !same_keys
            || match fresh {
                Some(
                    FreshHistory::Track(_)
                    | FreshHistory::ColdTrack(_)
                    | FreshHistory::RemovedTrack { .. }
                    | FreshHistory::ChangedTrack { .. }
                    | FreshHistory::ChangedReturn { .. },
                )
                | None => self.returns.len() != other.returns.len(),
                Some(FreshHistory::Return(id)) => {
                    self.added_isolated_return_from(other) != Some(id)
                        && other.added_isolated_return_from(self) != Some(id)
                }
            }
            || if let Some(owner) = fresh {
                self.main_latency() != other.main_latency()
                    || match owner {
                        FreshHistory::Track(track) | FreshHistory::ColdTrack(track) => {
                            !self.is_independent_track(track, owner)
                                || !other.is_independent_track(track, owner)
                        }
                        FreshHistory::RemovedTrack { track, .. } => {
                            self.tracks.iter().any(|entry| entry.id == Some(track))
                                || !other.tracks.iter().any(|entry| entry.id == Some(track))
                                || !other.is_independent_track(track, owner)
                        }
                        FreshHistory::ChangedTrack { track, .. } => {
                            // Shared Group and Return inputs and their downstream nodes
                            // stay in the retained arrival and delay proof.
                            self.tracks.len() != other.tracks.len()
                                || self
                                    .tracks
                                    .iter()
                                    .any(|track| track.printed_merge.is_some())
                                || other
                                    .tracks
                                    .iter()
                                    .any(|track| track.printed_merge.is_some())
                                || !self.changed_track_owns_local_history(track, owner)
                                || !other.changed_track_owns_local_history(track, owner)
                        }
                        FreshHistory::Return(_) => self.tracks.len() != other.tracks.len(),
                        FreshHistory::ChangedReturn { bus, .. } => {
                            self.tracks.len() != other.tracks.len()
                                || !self.changed_return_owns_local_history(bus, owner)
                                || !other.changed_return_owns_local_history(bus, owner)
                        }
                    }
                    || !self
                        .owner_order
                        .iter()
                        .filter_map(|&owner| retained_order(self, owner))
                        .eq(other
                            .owner_order
                            .iter()
                            .filter_map(|&owner| retained_order(other, owner)))
            } else {
                self.tracks.len() != other.tracks.len()
            }
        {
            return false;
        }
        let same_edge = |a: usize, b: usize| {
            self.pre_main_endpoints(a)
                .is_some_and(|ends| other.pre_main_endpoints(b) == Some(ends))
        };
        let return_indices_can_shift = matches!(fresh, Some(FreshHistory::Return(_)));
        let same_sends = |a: &[Send], b: &[Send], indices_can_shift| {
            a.len() == b.len()
                && a.iter().zip(b).all(|(a, b)| {
                    // The typed edge still has to identify the same route
                    // when its local destination index shifts.
                    (indices_can_shift || a.target == b.target) && same_edge(a.edge, b.edge)
                })
        };
        let same_audio_feeds = |a: &[Send], b: &[Send]| {
            same_sends(a, b, track_indices_can_shift || return_indices_can_shift)
        };
        let same_output = |a: TrackOutput, b: TrackOutput| match (a, b) {
            (TrackOutput::Main { edge: a }, TrackOutput::Main { edge: b }) => same_edge(a, b),
            (
                TrackOutput::Group {
                    target: ta,
                    edge: a,
                },
                TrackOutput::Group {
                    target: tb,
                    edge: b,
                },
            ) => {
                // A cold child can shift the target's runtime index. The
                // matched edge still has to name the same canonical group.
                (ta == tb || track_indices_can_shift) && same_edge(a, b)
            }
            (
                TrackOutput::Track {
                    target: ta,
                    edge: a,
                },
                TrackOutput::Track {
                    target: tb,
                    edge: b,
                },
            ) => (ta == tb || track_indices_can_shift) && same_edge(a, b),
            (
                TrackOutput::Return {
                    target: ta,
                    edge: a,
                },
                TrackOutput::Return {
                    target: tb,
                    edge: b,
                },
            ) => (ta == tb || return_indices_can_shift) && same_edge(a, b),
            (TrackOutput::SendsOnly, TrackOutput::SendsOnly) => true,
            _ => false,
        };
        // The existing edited track keeps its typed output and sends even though
        // its local history is excluded.
        let retained = |track: &&TrackPlan| !matches!(fresh, Some(FreshHistory::Track(id) | FreshHistory::ColdTrack(id) | FreshHistory::RemovedTrack { track: id, .. }) if track.id == Some(id));
        let retained_return = |bus: &&ReturnPlan| {
            !matches!(
                fresh,
                Some(FreshHistory::Return(id) | FreshHistory::ChangedReturn { bus: id, .. })
                if bus.id == id
            )
        };
        if !self
            .tracks
            .iter()
            .filter(retained)
            .zip(other.tracks.iter().filter(retained))
            .all(|(a, b)| {
                a.id == b.id
                    && same_output(a.output, b.output)
                    && same_sends(&a.sends, &b.sends, return_indices_can_shift)
                    && same_audio_feeds(&a.audio_feeds, &b.audio_feeds)
                    && (!matches!(fresh, Some(FreshHistory::ChangedTrack { track, .. }) if a.id == Some(track))
                        || a.group_output_mutes == b.group_output_mutes)
            })
            || !self
                .returns
                .iter()
                .filter(retained_return)
                .zip(other.returns.iter().filter(retained_return))
                .all(|(a, b)| {
                    a.id == b.id
                        && same_edge(a.main, b.main)
                        && same_sends(&a.feeds, &b.feeds, return_indices_can_shift)
                        && same_audio_feeds(&a.audio_feeds, &b.audio_feeds)
                })
        {
            return false;
        }
        // Non-Main nodes, merged by sorted typed identity.
        let node = |graph: &Self, index: usize| {
            (index < graph.typed.len() && !graph.main_devices.contains(&index))
                .then(|| (graph.typed[index], graph.plan.nodes()[index]))
        };
        let (mut i, mut j) = (0, 0);
        while i < self.typed.len() || j < other.typed.len() {
            if i < self.typed.len()
                && (self.main_devices.contains(&i)
                    || fresh.is_some_and(|owner| owner.contains(self.typed[i])))
            {
                i += 1;
                continue;
            }
            if j < other.typed.len()
                && (other.main_devices.contains(&j)
                    || fresh.is_some_and(|owner| owner.contains(other.typed[j])))
            {
                j += 1;
                continue;
            }
            match (node(self, i), node(other, j)) {
                (Some((a, na)), Some((b, nb))) if a == b => {
                    if (
                        na.latency_frames,
                        na.input_arrival_frames,
                        na.output_arrival_frames,
                    ) != (
                        nb.latency_frames,
                        nb.input_arrival_frames,
                        nb.output_arrival_frames,
                    ) {
                        return false;
                    }
                    i += 1;
                    j += 1;
                }
                (Some((a, na)), b) if b.is_none_or(|(b, _)| a < b) => {
                    if na.latency_frames != 0 {
                        return false;
                    }
                    i += 1;
                }
                (_, Some((_, nb))) => {
                    if nb.latency_frames != 0 {
                        return false;
                    }
                    j += 1;
                }
                (Some(_), None) | (None, None) => return false,
            }
        }
        self.pair_retained_pre_main_edges(other, fresh, |_, _| {})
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
    pub(crate) fn runtime_preflight_bytes(&self) -> Option<usize> {
        let stamp = (self.plan.max_latency_frames() as usize)
            .checked_add(1)?
            .checked_mul(size_of::<Option<TransportStamp>>())?
            .checked_mul(2)?;
        let rings = self.plan.edges().iter().try_fold(0_usize, |n, edge| {
            n.checked_add(
                (edge.delay_frames as usize)
                    .checked_mul(size_of::<Frame>())?
                    .checked_mul(2)?,
            )
        })?;
        self.table_bytes()?
            .checked_add(
                self.tracks
                    .len()
                    .checked_mul(size_of::<Frame>())?
                    .checked_mul(2 + usize::from(!self.key_stages.is_empty()))?,
            )?
            .checked_add(self.plan.storage_bytes().ok()?)?
            .checked_add(stamp)?
            .checked_add(rings)?
            .checked_add(
                self.plan
                    .edges()
                    .len()
                    .checked_mul(size_of::<DelayPair>())?,
            )
    }
    pub(crate) fn main_latency(&self) -> u32 {
        self.plan.nodes()[self.main].output_arrival_frames
    }

    /// Longest declared residual tail feeding Main, or the selected pre-Main
    /// capture edges. This is a control-side query over the prepared DAG.
    pub(crate) fn output_tail_frames(
        &self,
        project: &Project,
        captures: Option<&[crate::OutputCaptureId]>,
    ) -> Result<u64, Invalid> {
        use hex_lattice::{OutputTail, PreparedProcessorFactory, PreparedRuntimeInstance};

        let mut tails = Vec::new();
        tails
            .try_reserve_exact(self.plan.nodes().len())
            .map_err(|_| Invalid("could not reserve output tail plan"))?;
        tails.resize(self.plan.nodes().len(), Some(0_u64));
        let declared_tail = |device: &PreparedRuntimeInstance| {
            if device.bypassed {
                return Some(0);
            }
            match device.definition.as_ref().map_or(
                OutputTail::Finite { max_tail_frames: 0 },
                PreparedProcessorFactory::output_tail,
            ) {
                OutputTail::Finite { max_tail_frames } => Some(max_tail_frames),
                OutputTail::Unbounded => None,
            }
        };
        let mut assign = |indices: &[usize], chain: &[PreparedRuntimeInstance]| {
            if indices.len() != chain.len() {
                return Err(Invalid("output tail graph does not match device chain"));
            }
            for (&index, device) in indices.iter().zip(chain) {
                *tails
                    .get_mut(index)
                    .ok_or(Invalid("output tail node is missing"))? = declared_tail(device);
            }
            Ok(())
        };
        if self.tracks.len() != project.tracks.len()
            || self.returns.len() != project.return_buses.len()
        {
            return Err(Invalid("output tail graph does not match project"));
        }
        for (plan, track) in self.tracks.iter().zip(&project.tracks) {
            assign(&plan.devices, &track.device_chain)?;
        }
        for (plan, bus) in self.returns.iter().zip(&project.return_buses) {
            assign(&plan.devices, &bus.device_chain)?;
        }
        assign(&self.main_devices, &project.main_device_chain)?;
        for recipe in &project.source_effects {
            let generator = self
                .tracks
                .get(recipe.receiver)
                .and_then(|track| track.generator)
                .ok_or(Invalid("source effect tail has no prepared generator"))?;
            let tail = recipe
                .instances
                .iter()
                .try_fold(0_u64, |sum, device| sum.checked_add(declared_tail(device)?));
            *tails
                .get_mut(generator)
                .ok_or(Invalid("source effect tail node is missing"))? = tail;
        }

        // None means an unbounded or overflowing path. Keeping it in the DAG
        // allows an unrelated selected capture to remain independently valid.
        for &node in self.plan.topological_order() {
            let mut incoming = Some(0_u64);
            for edge in self
                .plan
                .edges()
                .iter()
                .filter(|edge| edge.to_index == node)
            {
                incoming = match (incoming, tails[edge.from_index]) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    _ => None,
                };
            }
            tails[node] =
                incoming.and_then(|frames| tails[node].and_then(|tail| frames.checked_add(tail)));
        }
        let mut maximum = 0_u64;
        if let Some(captures) = captures {
            for capture in captures {
                let edge = match *capture {
                    crate::OutputCaptureId::Track(id) => {
                        let plan = self
                            .tracks
                            .iter()
                            .find(|track| track.id == Some(id))
                            .ok_or(Invalid("capture track is missing"))?;
                        match plan.output {
                            TrackOutput::Main { edge }
                            | TrackOutput::Group { edge, .. }
                            | TrackOutput::Track { edge, .. }
                            | TrackOutput::Return { edge, .. } => edge,
                            TrackOutput::SendsOnly => {
                                maximum = maximum.max(tails[plan.fader].ok_or(Invalid(
                                    "automatic output tail is unbounded or overflows",
                                ))?);
                                continue;
                            }
                        }
                    }
                    crate::OutputCaptureId::Return(id) => {
                        self.returns
                            .iter()
                            .find(|bus| bus.id == id)
                            .ok_or(Invalid("capture return is missing"))?
                            .main
                    }
                };
                let planned = *self
                    .pre_main_edges
                    .get(edge)
                    .ok_or(Invalid("capture edge is missing"))?;
                let node = self
                    .plan
                    .edges()
                    .get(planned)
                    .ok_or(Invalid("capture edge is missing"))?
                    .from_index;
                maximum = maximum.max(
                    tails[node]
                        .ok_or(Invalid("automatic output tail is unbounded or overflows"))?,
                );
            }
        } else {
            let node = self.main_devices.last().copied().unwrap_or(self.main);
            maximum =
                tails[node].ok_or(Invalid("automatic output tail is unbounded or overflows"))?;
        }
        Ok(maximum)
    }
}
