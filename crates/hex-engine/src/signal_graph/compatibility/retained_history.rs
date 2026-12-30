//! Typed pre-Main edge pairing, fresh-history isolation, and retained history mapping.

use super::super::runtime::RetainedFaderCut;
use super::super::*;

impl SignalGraph {
    /// Typed endpoints of the pre-Main edge at `position`.
    pub(in crate::signal_graph) fn pre_main_endpoints(
        &self,
        position: usize,
    ) -> Option<(NodeId, NodeId)> {
        let edge = self.plan.edges().get(*self.pre_main_edges.get(position)?)?;
        Some((
            *self.typed.get(edge.from_index)?,
            *self.typed.get(edge.to_index)?,
        ))
    }
    /// A retained compressor's key and program inputs must keep their typed
    /// endpoints. Stages are ordered by typed destination, while their local
    /// node, source-track and edge indices can shift in a cold-track edit.
    pub(in crate::signal_graph) fn same_sidechain_routes(&self, other: &Self) -> bool {
        let mut previous = other.key_stages.iter().flatten();
        self.key_stages.iter().flatten().all(|stage| {
            let Some(old) = previous.next() else {
                return false;
            };
            stage.bindings == old.bindings
                && stage.sidechain == old.sidechain
                && stage.taps.len() == old.taps.len()
                && std::iter::once((stage.main_edge, old.main_edge))
                    .chain(
                        stage
                            .taps
                            .iter()
                            .zip(&old.taps)
                            .map(|(a, b)| (a.key_edge, b.key_edge)),
                    )
                    .all(|(edge, old)| {
                        self.pre_main_endpoints(edge)
                            .is_some_and(|ends| other.pre_main_endpoints(old) == Some(ends))
                    })
        }) && previous.next().is_none()
    }
    /// Whether the pre-Main edge at `position` is a sidechain detector key edge.
    /// Key edges drive detector and modulation inputs only and never sum directly into audible output.
    pub(in crate::signal_graph) fn is_sidechain_key_edge(&self, position: usize) -> bool {
        self.pre_main_edges
            .get(position)
            .and_then(|&edge_index| self.plan.edges().get(edge_index))
            .and_then(|edge| self.key_stages.get(edge.to_index))
            .and_then(Option::as_ref)
            .is_some_and(|stage| stage.taps.iter().any(|tap| tap.key_edge == position))
    }

    /// Visit the pre-Main edges of `self` and `other` that join the same typed
    /// endpoints, as `(self plan edge, other plan edge)`. Both lists are sorted
    /// by typed endpoints (stable keys follow `NodeId` order), so this is one
    /// bounded merge walk. An edge present on only one side must carry no
    /// delay, so it holds no in-flight PCM—except when `fresh` is `None` and
    /// the edge is a sidechain detector key edge (a newly added key ring starts
    /// silent and a removed key ring never fed audible audio). A paired edge
    /// must keep its delay. A primed fader cut replaces only the two serial
    /// connections through the removed processor with its exact dry history.
    pub(in crate::signal_graph) fn pair_retained_pre_main_edges(
        &self,
        other: &Self,
        fresh: Option<FreshHistory>,
        cut: Option<RetainedFaderCut>,
        mut visit: impl FnMut(usize, usize),
    ) -> bool {
        let key = |graph: &Self, position: usize| {
            graph
                .pre_main_endpoints(position)
                .zip(graph.pre_main_edges.get(position).copied())
        };
        let delay = |graph: &Self, index: usize| graph.plan.edges()[index].delay_frames;
        let allow_key_edge_diff = fresh.is_none();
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
                    if let Some(cut) = cut {
                        if ia != cut.edge {
                            return false;
                        }
                    } else if delay(self, ia) != 0
                        && !(allow_key_edge_diff && self.is_sidechain_key_edge(a))
                    {
                        return false;
                    }
                    a += 1;
                }
                (_, Some((_, ib))) => {
                    if let Some(cut) = cut {
                        let edge = other.plan.edges()[ib];
                        if edge.delay_frames != 0
                            || (edge.from_index != cut.removed && edge.to_index != cut.removed)
                        {
                            return false;
                        }
                    } else if delay(other, ib) != 0
                        && !(allow_key_edge_diff && other.is_sidechain_key_edge(b))
                    {
                        return false;
                    }
                    b += 1;
                }
                (Some(_), None) => return false,
            }
        }
    }
    pub(in crate::signal_graph) fn pre_main_edge_touches_owner(
        &self,
        position: usize,
        owner: FreshHistory,
    ) -> bool {
        self.pre_main_endpoints(position)
            .is_some_and(|(from, to)| owner.contains(from) || owner.contains(to))
    }

    /// Independent added/removed audio tracks and cold tracks may have
    /// a Group output. Cold tracks and staged removals may have ordinary Return
    /// sends. Incoming routes, authored feeds and keys still need their own proof.
    fn is_independent_track(&self, id: TrackId, owner: FreshHistory, new_audio: bool) -> bool {
        let cold = matches!(owner, FreshHistory::ColdTrack(_));
        let allow_group = matches!(
            owner,
            FreshHistory::Track(_) | FreshHistory::ColdTrack(_) | FreshHistory::RemovedTrack { .. }
        );
        let allow_sends = cold || matches!(owner, FreshHistory::RemovedTrack { staged: true, .. });
        let local = self.tracks.iter().find(|track| track.id == Some(id));
        let group_edge = if let Some(track) = local {
            // Only a new track can own new local latency. A staged removal
            // drains its fader first and still requires zero-latency inserts.
            if !track.devices.is_empty()
                && (!matches!(
                    owner,
                    FreshHistory::Track(_) | FreshHistory::RemovedTrack { staged: true, .. }
                ) || (!new_audio
                    && track
                        .devices
                        .iter()
                        .any(|&node| self.plan.nodes()[node].latency_frames != 0)))
            {
                return false;
            }
            match track.output {
                TrackOutput::Main { .. } => None,
                TrackOutput::Group { edge, .. } if allow_group => Some(edge),
                TrackOutput::Group { .. }
                | TrackOutput::Track { .. }
                | TrackOutput::Return { .. }
                | TrackOutput::SendsOnly => return false,
            }
        } else {
            None
        };
        self.pre_main_edges.iter().enumerate().all(|(index, _)| {
            let Some((from, to)) = self.pre_main_endpoints(index) else {
                return false;
            };
            let belongs = |node: NodeId| {
                node.belongs_to_track(id)
                    || (matches!(node, NodeId::Device(_))
                        && local.is_some_and(|track| {
                            track.devices.iter().any(|&i| self.typed[i] == node)
                        }))
            };
            match (belongs(from), belongs(to)) {
                (true, false) => {
                    from == NodeId::Fader(id.value())
                        && (to == NodeId::Main
                            || (allow_sends && matches!(to, NodeId::ReturnInput(_)))
                            || (group_edge == Some(index) && matches!(to, NodeId::TrackInput(_))))
                }
                (false, true) => false,
                _ => true,
            }
        })
    }

    /// An instrument can change the input latency of its empty recording
    /// track. Both faders must lead directly to Main, with no other input,
    /// send, sidechain or effect across the boundary. Runtime checks both
    /// delay banks for silence before discarding any of these edges.
    fn isolated_input_pair(&self, source: TrackId, destination: TrackId) -> bool {
        let Some((a, b)) = self.track_index(source).zip(self.track_index(destination)) else {
            return false;
        };
        let input = &self.tracks[a];
        let output = &self.tracks[b];
        if !matches!(input.audio_feeds.as_slice(), [feed] if feed.target == b)
            || !output.audio_feeds.is_empty()
            || output.generator.is_some()
            || [input, output].into_iter().any(|track| {
                !track.devices.is_empty()
                    || track.printed_merge.is_some()
                    || !track.sends.is_empty()
                    || !matches!(track.output, TrackOutput::Main { .. })
            })
        {
            return false;
        }
        let pair = FreshHistory::RoutedInstrument {
            source,
            destination,
        };
        (0..self.pre_main_edges.len()).all(|index| {
            let Some((from, to)) = self.pre_main_endpoints(index) else {
                return false;
            };
            match (pair.contains(from), pair.contains(to)) {
                (false, true) => false,
                (true, false) => to == NodeId::Main,
                _ => true,
            }
        })
    }

    /// Validate every changed leaf in one edge traversal. No retained track
    /// may fall in the excluded range, even when Undo reverses the mapping.
    fn independent_audio_batch(&self, retained: &Self, first: TrackId) -> bool {
        if retained
            .tracks
            .iter()
            .any(|t| t.id.is_none_or(|id| id >= first))
        {
            return false;
        }
        let mut count = 0;
        for track in self
            .tracks
            .iter()
            .filter(|t| t.id.is_some_and(|id| id >= first))
        {
            count += 1;
            if track.generator.is_some()
                || !track.devices.is_empty()
                || !track.sends.is_empty()
                || !track.audio_feeds.is_empty()
                || !matches!(
                    track.output,
                    TrackOutput::Main { .. } | TrackOutput::Group { .. }
                )
            {
                return false;
            }
        }
        if count < 2 || retained.tracks.len() + count != self.tracks.len() {
            return false;
        }
        let changed = |node: NodeId| node.track_value().filter(|&id| id >= first.value());
        self.pre_main_edges.iter().enumerate().all(|(index, _)| {
            let Some((from, to)) = self.pre_main_endpoints(index) else {
                return false;
            };
            match (changed(from), changed(to)) {
                (Some(id), None) if from == NodeId::Fader(id) => {
                    // Only the authored output edge may enter the retained mix.
                    let output = self.track_indices
                        .binary_search_by_key(&id, |(key, _)| key.value())
                        .ok()
                        .and_then(|slot| self.track_indices.get(slot))
                        .and_then(|&(_, slot)| self.tracks.get(slot))
                        .map(|track| track.output);
                    matches!(output, Some(TrackOutput::Main { edge } | TrackOutput::Group { edge, .. }) if edge == index)
                }
                (a, b) => a == b,
            }
        })
    }

    /// Boundary edges belong to the leaf's outgoing Main/Group and Return paths.
    /// The shared destination nodes and their edges remain in the history proof.
    pub(in crate::signal_graph) fn changed_track_owns_local_history(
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
    pub(in crate::signal_graph) fn changed_return_owns_local_history(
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
    pub(in crate::signal_graph) fn pre_main_history_maps_from(
        &self,
        other: &Self,
        cut: Option<RetainedFaderCut>,
    ) -> bool {
        self.retained_pre_main_history_maps_from(other, None, cut)
    }
    /// A changed owner is excluded only after the handoff proves its source
    /// contract. Removed tracks and approved cuts may retire outgoing PCM;
    /// all other excluded edges must be silent in both runtimes.
    pub(in crate::signal_graph) fn retained_pre_main_history_maps_from(
        &self,
        other: &Self,
        fresh: Option<FreshHistory>,
        cut: Option<RetainedFaderCut>,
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
                        FreshHistory::RoutedInstrument {
                            source,
                            destination,
                        } => {
                            return key != Some((false, source.value()))
                                && key != Some((false, destination.value()));
                        }
                        FreshHistory::AudioBatch { first, .. } => {
                            return !matches!(key, Some((false, id)) if id >= first.value());
                        }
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
        let track_indices_can_shift = fresh.is_none()
            || matches!(
                fresh,
                Some(
                    FreshHistory::Track(_)
                        | FreshHistory::RoutedInstrument { .. }
                        | FreshHistory::AudioBatch { .. }
                        | FreshHistory::ColdTrack(_)
                        | FreshHistory::RemovedTrack { .. }
                )
            );
        let same_keys = if track_indices_can_shift {
            self.same_sidechain_routes(other)
        } else {
            self.key_stages == other.key_stages
        };
        // Sidechain key edges feed detector inputs only. When no track/return
        // owner is added/removed/changed (`fresh.is_none()`), adding, changing,
        // or removing a sidechain route can preserve all existing pre-Main
        // delay rings and transport stamps as long as every node (including
        // Main devices) keeps its exact latency and arrival frames and every
        // surviving edge keeps its exact delay.
        let sidechain_key_change_allowed = fresh.is_none()
            && !same_keys
            && self.main_latency() == other.main_latency()
            && self.plan.max_latency_frames() == other.plan.max_latency_frames()
            && self.main_devices.len() == other.main_devices.len()
            && self
                .main_devices
                .iter()
                .zip(&other.main_devices)
                .all(|(&a, &b)| {
                    let (na, nb) = (self.plan.nodes()[a], other.plan.nodes()[b]);
                    self.typed[a] == other.typed[b]
                        && (
                            na.latency_frames,
                            na.input_arrival_frames,
                            na.output_arrival_frames,
                        ) == (
                            nb.latency_frames,
                            nb.input_arrival_frames,
                            nb.output_arrival_frames,
                        )
                });
        // Only a wholly new track with fresh device identities can start its
        // processors empty. Group, Main and every surviving edge still have
        // to keep their arrival times and delays.
        let inserted: &[usize] = match fresh {
            Some(FreshHistory::Track(id)) if other.track_index(id).is_none() => {
                let Some(index) = self.track_index(id) else {
                    return false;
                };
                let track = &self.tracks[index];
                let devices = &track.devices;
                if devices
                    .iter()
                    .any(|&node| other.typed.binary_search(&self.typed[node]).is_ok())
                {
                    return false;
                }
                if track.generator.is_none() && track.printed_merge.is_none() {
                    devices
                } else {
                    &[]
                }
            }
            _ => &[],
        };
        if (!same_keys && !sidechain_key_change_allowed)
            || match fresh {
                Some(
                    FreshHistory::Track(_)
                    | FreshHistory::RoutedInstrument { .. }
                    | FreshHistory::AudioBatch { .. }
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
                        FreshHistory::AudioBatch { first, removing } => {
                            if removing {
                                !other.independent_audio_batch(self, first)
                            } else {
                                !self.independent_audio_batch(other, first)
                            }
                        }
                        FreshHistory::RoutedInstrument {
                            source,
                            destination,
                        } => {
                            !self.isolated_input_pair(source, destination)
                                || !other.isolated_input_pair(source, destination)
                        }
                        FreshHistory::Track(track) | FreshHistory::ColdTrack(track) => {
                            !self.is_independent_track(track, owner, !inserted.is_empty())
                                || !other.is_independent_track(track, owner, false)
                        }
                        FreshHistory::RemovedTrack { track, .. } => {
                            self.tracks.iter().any(|entry| entry.id == Some(track))
                                || !other.tracks.iter().any(|entry| entry.id == Some(track))
                                || !other.is_independent_track(track, owner, false)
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
                    || self.track_indices.len() != other.track_indices.len()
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
        // A track input edits the mix downstream of the generators. With the
        // same nodes and no owner cut, let the arrival check and typed edge
        // walk below prove continuity. Added or removed feeds must have zero
        // delay, and every surviving delay line must keep its exact length.
        // Clock-only history has no upstream delay bank to remap.
        let allow_input_edit = fresh.is_none()
            && self.needs_upstream_frame_routing()
            && other.needs_upstream_frame_routing()
            && self.typed == other.typed;
        let compatible_audio_feeds = |a: &[Send], b: &[Send]| {
            allow_input_edit
                || same_sends(a, b, track_indices_can_shift || return_indices_can_shift)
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
        let retained = |track: &&TrackPlan| match fresh {
            Some(
                FreshHistory::Track(id)
                | FreshHistory::ColdTrack(id)
                | FreshHistory::RemovedTrack { track: id, .. },
            ) => track.id != Some(id),
            Some(FreshHistory::RoutedInstrument {
                source,
                destination,
            }) => track.id != Some(source) && track.id != Some(destination),
            Some(FreshHistory::AudioBatch { first, .. }) => track.id.is_some_and(|id| id < first),
            _ => true,
        };
        let retained_return = |bus: &&ReturnPlan| {
            !matches!(
                fresh,
                Some(FreshHistory::Return(id) | FreshHistory::ChangedReturn { bus: id, .. })
                if bus.id == id
            )
        };
        let tracks_match = if fresh.is_none() {
            self.tracks.iter().enumerate().all(|(index, a)| {
                let Some(b) = other.matching_track(index, a.id) else {
                    return false;
                };
                same_output(a.output, b.output)
                    && same_sends(&a.sends, &b.sends, return_indices_can_shift)
                    && compatible_audio_feeds(&a.audio_feeds, &b.audio_feeds)
            })
        } else {
            self.tracks
                .iter()
                .filter(retained)
                .zip(other.tracks.iter().filter(retained))
                .all(|(a, b)| {
                    a.id == b.id
                        && same_output(a.output, b.output)
                        && same_sends(&a.sends, &b.sends, return_indices_can_shift)
                        && compatible_audio_feeds(&a.audio_feeds, &b.audio_feeds)
                        && (!matches!(fresh, Some(FreshHistory::ChangedTrack { track, .. }) if a.id == Some(track))
                            || a.group_output_mutes == b.group_output_mutes)
                })
        };
        if !tracks_match
            || !self
                .returns
                .iter()
                .filter(retained_return)
                .zip(other.returns.iter().filter(retained_return))
                .all(|(a, b)| {
                    a.id == b.id
                        && same_edge(a.main, b.main)
                        && same_sends(&a.feeds, &b.feeds, return_indices_can_shift)
                        && compatible_audio_feeds(&a.audio_feeds, &b.audio_feeds)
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
                    if na.latency_frames != 0 && !inserted.contains(&i) {
                        return false;
                    }
                    i += 1;
                }
                (_, Some((_, nb))) => {
                    if nb.latency_frames != 0 && cut.is_none_or(|cut| cut.removed != j) {
                        return false;
                    }
                    j += 1;
                }
                (Some(_), None) | (None, None) => return false,
            }
        }
        self.pair_retained_pre_main_edges(other, fresh, cut, |_, _| {})
    }
}
