//! Signal graph routing queries, storage/tail budgets, and history compatibility.

mod budgets;
mod history;
mod retained_history;

use super::*;

impl SignalGraph {
    /// Retain immutable topology even at zero arrival; runtime allocation and
    /// compensated execution follow the actual latency/typed-routing requirement.
    pub(crate) fn needs_runtime(&self) -> bool {
        self.plan.max_latency_frames() != 0 || self.requires_routed_mix()
    }

    /// Output mute intervals are evaluated by the stamped post-device fader,
    /// even on an otherwise flat, zero-latency Arrangement.
    fn requires_routed_mix(&self) -> bool {
        !self.key_stages.is_empty()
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
    /// Arrival at one track's post-fader output.
    pub(crate) fn track_output_arrival(&self, index: usize) -> Option<u32> {
        let track = self.tracks.get(index)?;
        Some(self.plan.nodes().get(track.fader)?.output_arrival_frames)
    }
    pub(crate) fn main_latency(&self) -> u32 {
        self.plan.nodes()[self.main].output_arrival_frames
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
        self.key_stages.get(node).is_some_and(Option::is_some)
    }
    /// Every source fader must finish before this stage can run.
    pub(crate) fn key_source_tracks(&self, node: usize) -> impl Iterator<Item = usize> + '_ {
        self.key_stages
            .get(node)
            .and_then(Option::as_ref)
            .into_iter()
            .flat_map(|stage| stage.taps.iter().map(|tap| tap.source_track))
    }
    /// Stable ID lookup is prepared off callback; the returned slot belongs to
    /// this exact immutable graph and its matching Arrangement track inventory.
    pub(crate) fn track_index(&self, id: TrackId) -> Option<usize> {
        self.track_indices
            .binary_search_by_key(&id, |(track, _)| *track)
            .ok()
            .and_then(|index| self.track_indices.get(index).map(|(_, slot)| *slot))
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
        self.main_latency() != 0 || self.requires_routed_mix()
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
    /// Acyclic tracks (including group buses, track/return audio feeds, custom
    /// track outputs, active clip-cut audio releases, gain recording, and
    /// recorded scalar automation), sidechains, return buses, and Main chains
    /// can run whole compensated blocks in topological `owner_order` once the
    /// stamp ring covers `plan.max_latency_frames()` consecutive running frames.
    /// Tracks with `printed_merge` (retained in-place bounce sources) stay on
    /// the per-frame kernel.
    pub(crate) fn supports_block_compensated_routing(&self) -> bool {
        self.tracks
            .iter()
            .all(|track| track.printed_merge.is_none())
    }
    /// Visit every track index that receives routed audio from an upstream
    /// track output (`Group` or `Track`) or from a track/return `audio_feed`.
    pub(crate) fn visit_routed_track_inputs(&self, mut visit: impl FnMut(usize)) {
        for track in &self.tracks {
            if let TrackOutput::Group { target, .. } | TrackOutput::Track { target, .. } =
                track.output
            {
                visit(target);
            }
            for feed in &track.audio_feeds {
                visit(feed.target);
            }
        }
        for bus in &self.returns {
            for feed in &bus.audio_feeds {
                visit(feed.target);
            }
        }
    }

    /// Reserve output and authorized send planes, separating pre and post taps
    /// only for grouped graphs that can use block routing.
    pub(crate) fn grouped_tail_windows(&self, buses: &[crate::ReturnBus]) -> usize {
        if self.has_group_outputs() && self.supports_block_compensated_routing() {
            self.tracks.len() * (2 + usize::from(buses.iter().any(|b| b.pre_fader)))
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

    /// One direct fader feeds the sole Return. Other tracks feed only Main.
    pub(crate) fn direct_return_send(&self, id: ReturnId) -> Option<(usize, f32)> {
        let [bus] = self.returns.as_slice() else {
            return None;
        };
        if bus.id != id
            || !bus.feeds.is_empty()
            || !bus.audio_feeds.is_empty()
            || self.has_group_outputs
            || !self.key_stages.is_empty()
        {
            return None;
        }
        let mut source = None;
        for (index, track) in self.tracks.iter().enumerate() {
            if !track.audio_feeds.is_empty() {
                return None;
            }
            if track.sends.is_empty() {
                continue;
            }
            let [send] = track.sends.as_slice() else {
                return None;
            };
            let edge = *self.pre_main_edges.get(send.edge)?;
            if source.is_some()
                || send.target != 0
                || send.gain <= 0.0
                || self.plan.edges().get(edge)?.delay_frames != 0
            {
                return None;
            }
            source = Some((index, send.gain));
        }
        source
    }
}
