//! Audio-thread compensation runtime execution and frame-local origin clock.

use super::*;

mod keys;
mod process;
mod retained_input;
pub(crate) use process::{BlockStageWindow, OriginClock, TrackFrameInput};
use retained_input::RetainedInput;

/// The retiring final processor has already supplied the new delay's PCM.
/// These are plan indices in the candidate and predecessor respectively.
#[derive(Clone, Copy)]
pub(super) struct RetainedFaderCut {
    pub(super) edge: usize,
    pub(super) removed: usize,
}

#[derive(Debug)]
pub(crate) struct SignalRuntime {
    pub graph: Arc<SignalGraph>,
    pub(super) delay_graph: Arc<SignalGraph>,
    pub delays: CompensationRuntime,
    pub inputs: Vec<Frame>,
    pub main: Vec<Frame>,
    pub(super) key_taps: Vec<Frame>,
    extra_keys: Vec<[Frame; 256]>,
    retained_input: Option<Box<RetainedInput>>,
}
impl SignalRuntime {
    /// Check graph-wide conditions once before classifying individual tracks.
    pub(crate) fn resident_return_graph_is_passthrough(&self) -> bool {
        !(self.graph.returns.is_empty()
            || self.graph.has_group_outputs
            || self.graph.has_custom_outputs
            || !self.graph.key_stages.is_empty()
            || self
                .graph
                .tracks
                .iter()
                .any(|track| !track.audio_feeds.is_empty())
            || self
                .graph
                .returns
                .iter()
                .any(|bus| !bus.audio_feeds.is_empty()))
    }

    /// A zero-delay send has no ring history; Return-to-Return feeds would
    /// interleave with track sends and must keep the frame-wise summation order.
    pub(crate) fn resident_return_sends_are_independent(&self) -> bool {
        self.delays.transaction_active()
            && self.graph.returns.iter().all(|bus| bus.feeds.is_empty())
            && self
                .graph
                .tracks
                .iter()
                .any(|track| !track.sends.is_empty())
            && self
                .graph
                .tracks
                .iter()
                .flat_map(|track| &track.sends)
                .all(|send| {
                    send.target < self.graph.returns.len()
                        && self
                            .delay_graph
                            .pre_main_edges
                            .get(send.edge)
                            .and_then(|edge| self.delay_graph.plan.edges().get(*edge))
                            .is_some_and(|edge| edge.delay_frames == 0)
                })
    }

    /// Check a leaf after its graph and incoming routes have been qualified.
    /// Its output edge and sends still advance in graph order.
    pub(crate) fn resident_track_is_passthrough(&self, index: usize) -> bool {
        let Some(track) = self.graph.tracks.get(index) else {
            return false;
        };
        let zero_edge = |edge: usize| {
            self.delay_graph
                .pre_main_edges
                .get(edge)
                .and_then(|&mapped| self.delay_graph.plan.edges().get(mapped))
                .is_some_and(|edge| edge.delay_frames == 0)
        };
        matches!(
            track.output,
            TrackOutput::Main { .. } | TrackOutput::Group { .. }
        ) && track.devices.is_empty()
            && track.generator.is_none()
            && track.printed_merge.is_none()
            && track.group_output_mutes.is_empty()
            && self.graph.plan.nodes()[track.fader].output_arrival_frames == 0
            && zero_edge(track.source_input)
            && zero_edge(track.audio_merge)
    }
    pub(crate) fn new(graph: Arc<SignalGraph>) -> Result<Self, Invalid> {
        let scratch_bytes = graph
            .tracks
            .len()
            .checked_mul(size_of::<Frame>())
            .and_then(|n| n.checked_mul(2 + usize::from(!graph.key_stages.is_empty())))
            .and_then(|n| {
                n.checked_add(
                    graph
                        .extra_key_lanes()
                        .checked_mul(size_of::<[Frame; 256]>())?,
                )
            })
            .ok_or(Invalid("signal scratch count overflow"))?;
        let table_bytes = graph
            .table_bytes()
            .ok_or(Invalid("signal graph storage count overflow"))?;
        let limits = CompensationLimits {
            max_storage_bytes: MAX_COMPENSATION_BYTES
                .checked_sub(table_bytes)
                .and_then(|n| n.checked_sub(scratch_bytes))
                .ok_or(Invalid("signal graph storage exceeds its budget"))?,
            ..CompensationLimits::default()
        };
        let delays = CompensationRuntime::new(graph.plan.try_clone().map_err(error)?, limits)
            .map_err(error)?;
        let mut inputs = Vec::new();
        let mut main = Vec::new();
        inputs
            .try_reserve_exact(graph.tracks.len())
            .map_err(|_| Invalid("could not reserve signal inputs"))?;
        main.try_reserve_exact(graph.tracks.len())
            .map_err(|_| Invalid("could not reserve signal contributions"))?;
        inputs.resize(graph.tracks.len(), [0.0; 2]);
        main.resize(graph.tracks.len(), [0.0; 2]);
        let mut key_taps = Vec::new();
        if !graph.key_stages.is_empty() {
            key_taps
                .try_reserve_exact(graph.tracks.len())
                .map_err(|_| Invalid("could not reserve sidechain tap scratch"))?;
            key_taps.resize(graph.tracks.len(), [0.0; 2]);
        }
        let mut extra_keys = Vec::new();
        extra_keys
            .try_reserve_exact(graph.extra_key_lanes())
            .map_err(|_| Invalid("could not reserve effect input scratch"))?;
        extra_keys.resize(graph.extra_key_lanes(), [[0.; 2]; 256]);
        let runtime = Self {
            retained_input: None,
            key_taps,
            extra_keys,
            delay_graph: Arc::clone(&graph),
            graph,
            delays,
            inputs,
            main,
        };
        if runtime
            .storage_bytes()
            .is_none_or(|bytes| bytes > MAX_COMPENSATION_BYTES)
        {
            return Err(Invalid("signal runtime exceeds its storage budget"));
        }
        Ok(runtime)
    }
    #[cfg(test)]
    pub(crate) fn test_input_address(&self) -> usize {
        self.inputs.as_ptr() as usize
    }
    pub(crate) fn storage_bytes(&self) -> Option<usize> {
        self.storage_bytes_with_graph(&self.graph)
    }
    pub(crate) fn visit_fresh_candidate_storage<'a>(
        &'a self,
        graph: &'a Arc<SignalGraph>,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        use crate::audio_storage::{Location, Owner};
        if !Arc::ptr_eq(&self.graph, &self.delay_graph) {
            return Err(crate::AudioStorageError::SourceMismatch);
        }
        if let Some(retained) = self.retained_input.as_deref() {
            retained.visit_storage(graph, &self.graph, ledger)?;
        } else {
            if !Arc::ptr_eq(graph, &self.graph) {
                return Err(crate::AudioStorageError::SourceMismatch);
            }
            ledger.existing_shared(
                &self.graph,
                Owner::exclusive(self),
                Location("compensation-graph", 0),
            )?;
        }
        ledger.existing_shared(
            &self.delay_graph,
            Owner::exclusive(self),
            Location("compensation-delay-graph", 0),
        )?;
        ledger.vec(&self.inputs)?;
        ledger.vec(&self.main)?;
        ledger.vec(&self.key_taps)?;
        ledger.vec(&self.extra_keys)?;
        self.delays.visit_owned_candidate_storage(ledger)
    }
    fn can_continue_pre_main(&self, other: &Self, cut: Option<RetainedFaderCut>) -> bool {
        (self.graph.history_compatible(&other.graph)
            || self.graph.pre_main_history_maps_from(&other.graph, cut))
            && self.delays.is_closed()
            && other.delays.is_closed()
            && self.delay_graph.history_compatible(&self.graph)
            && other.delay_graph.history_compatible(&other.graph)
    }

    /// Snapshot only the committed Fader→Main PCM of an unshifted direct
    /// track directly into `out`. The caller still proves which routings
    /// survive the graph cut.
    pub(crate) fn write_committed_resident_main_alignment(
        &self,
        track: usize,
        latency: u32,
        out: &mut Option<hex_lattice::MainPassDelay>,
    ) -> bool {
        let Some(edge) = self.resident_main_pass_edge(track) else {
            *out = None;
            return false;
        };
        let Some((frames, next)) = self.delays.committed_main_pass_pcm_at(edge, latency) else {
            *out = None;
            return false;
        };
        hex_lattice::MainPassDelay::copy_committed_ring_into(out, frames, next)
    }

    /// Snapshot only the committed Fader→Main PCM of an unshifted direct
    /// track. The caller still proves which routings survive the graph cut.
    #[cfg(test)]
    pub(crate) fn committed_resident_main_alignment(
        &self,
        track: usize,
        latency: u32,
    ) -> Option<hex_lattice::MainPassDelay> {
        let mut out = None;
        self.write_committed_resident_main_alignment(track, latency, &mut out)
            .then_some(())?;
        out
    }

    /// Sum the surviving direct Fader→Main alignment rings in track order
    /// at any bounded `latency` (`1..=MAX_MAIN_PASS_DELAY_FRAMES`)
    /// directly into `out` without heap allocation or 32 KiB stack returns.
    pub(crate) fn write_committed_resident_main_sum(
        &self,
        track_count: usize,
        removed: Option<usize>,
        latency: u32,
        out: &mut Option<hex_lattice::MainPassDelay>,
    ) -> bool {
        if track_count == 0 || removed.is_some_and(|index| index >= track_count || track_count == 1)
        {
            *out = None;
            return false;
        }
        if track_count == 1 {
            return self.write_committed_resident_main_alignment(0, latency, out);
        }
        let Ok(len) = usize::try_from(latency) else {
            *out = None;
            return false;
        };
        if !hex_lattice::MainPassDelay::zeroed_into(out, len) {
            return false;
        }
        let Some(sum) = out.as_mut() else {
            return false;
        };
        for track in 0..track_count {
            if removed == Some(track) {
                continue;
            }
            let Some(edge) = self.resident_main_pass_edge(track) else {
                *out = None;
                return false;
            };
            let Some((frames, next)) = self.delays.committed_main_pass_pcm_at(edge, latency) else {
                *out = None;
                return false;
            };
            if !sum.add_committed_ring(frames, next) {
                *out = None;
                return false;
            }
        }
        true
    }

    /// Restore the bypassed send from its own fader history, never from
    /// the mixed dry bed. Multi-track sums are in chronological order.
    pub(crate) fn write_committed_return_bypass(
        &self,
        source: usize,
        send_gain: f32,
        bus_gain: f32,
        latency: u32,
        out: &mut Option<hex_lattice::MainPassDelay>,
    ) -> bool {
        let tracks = self.graph.tracks.len();
        let Some(edge) = self.resident_main_pass_edge(source) else {
            return false;
        };
        let Some((frames, next)) = self.delays.committed_main_pass_pcm_at(edge, latency) else {
            return false;
        };
        if !self.write_committed_resident_main_sum(tracks, None, latency, out) {
            return false;
        }
        let Some(pass) = out.as_mut() else {
            return false;
        };
        // A single track keeps the original ring cursor. Summed rings start
        // at zero, with the oldest source sample at the committed cursor.
        let mut cursor = if tracks == 1 { 0 } else { next };
        pass.map_frames(|dry| {
            let wet = frames[cursor];
            cursor += 1;
            if cursor == frames.len() {
                cursor = 0;
            }
            [
                dry[0] + (wet[0] * send_gain) * bus_gain,
                dry[1] + (wet[1] * send_gain) * bus_gain,
            ]
        });
        true
    }

    pub(crate) fn has_committed_main_alignment(&self, track: usize, latency: u32) -> bool {
        self.resident_main_pass_edge(track)
            .and_then(|edge| self.delays.committed_main_pass_pcm_at(edge, latency))
            .is_some()
    }

    pub(super) fn resident_main_pass_edge(&self, track: usize) -> Option<usize> {
        if !Arc::ptr_eq(&self.graph, &self.delay_graph) {
            return None;
        }
        let (edge, 0) = self.graph.resident_main_alignment(track)? else {
            return None;
        };
        self.delay_graph.pre_main_edges.get(edge).copied()
    }

    pub(crate) fn horizon(&self) -> u32 {
        self.delays.history_horizon()
    }

    /// Whether the bounded edge table holds any PCM for the departing owner.
    /// Delay pairs report their committed nonzero count without scanning PCM.
    pub(crate) fn owner_history_is_silent(&self, owner: FreshHistory) -> bool {
        self.delay_graph
            .pre_main_edges
            .iter()
            .enumerate()
            .all(|(position, &edge)| {
                !self
                    .delay_graph
                    .pre_main_edge_touches_owner(position, owner)
                    || self.delays.edge_history_is_silent(edge)
            })
    }

    pub(crate) fn can_copy_from(&self, other: &Self, fresh: Option<FreshHistory>) -> bool {
        let cut = if fresh.is_none() {
            self.retained_fader_cut(other, false)
        } else {
            None
        };
        self.can_copy_history_from(other, fresh, cut)
    }

    /// A removal has to prove continuity before it can start fading.
    /// The endpoint's dry samples become available only after that fade.
    pub(crate) fn can_preview_fader_cut(&self, other: &Self) -> bool {
        self.retained_fader_cut(other, true)
            .is_some_and(|cut| self.can_copy_history_from(other, None, Some(cut)))
    }

    fn can_copy_history_from(
        &self,
        other: &Self,
        fresh: Option<FreshHistory>,
        cut: Option<RetainedFaderCut>,
    ) -> bool {
        let compatible = if let Some(owner) = fresh {
            self.graph
                .retained_pre_main_history_maps_from(&other.graph, Some(owner), None)
                && self.delays.is_closed()
                && other.delays.is_closed()
                && self.delay_graph.history_compatible(&self.graph)
                && other.delay_graph.history_compatible(&other.graph)
                && self.owner_history_is_silent(owner)
                && (matches!(
                    owner,
                    FreshHistory::RemovedTrack { .. }
                        | FreshHistory::AudioBatch { removing: true, .. }
                        | FreshHistory::ChangedTrack {
                            cut_predecessor_pcm: true,
                            ..
                        }
                        | FreshHistory::ChangedReturn {
                            cut_predecessor_pcm: true,
                            ..
                        }
                ) || other.owner_history_is_silent(owner))
        } else {
            self.can_continue_pre_main(other, cut)
        };
        let new_sidechain_keys_silent = fresh.is_some()
            || self.delay_graph.key_stages == other.delay_graph.key_stages
            || self
                .delay_graph
                .key_stages
                .iter()
                .flatten()
                .flat_map(|stage| &stage.taps)
                .all(|tap| {
                    let Some(ends) = self.delay_graph.pre_main_endpoints(tap.key_edge) else {
                        return false;
                    };
                    let matched = other
                        .delay_graph
                        .key_stages
                        .iter()
                        .flatten()
                        .flat_map(|stage| &stage.taps)
                        .any(|old| {
                            other.delay_graph.pre_main_endpoints(old.key_edge) == Some(ends)
                        });
                    matched
                        || self
                            .delays
                            .edge_history_is_silent(self.delay_graph.pre_main_edges[tap.key_edge])
                });
        compatible
            && new_sidechain_keys_silent
            && self.horizon() >= other.horizon()
            && ((fresh.is_none() && self.delay_graph.clock_only_compatible(&other.delay_graph))
                || {
                    let mut copyable = true;
                    let mapped = self.delay_graph.pair_retained_pre_main_edges(
                        &other.delay_graph,
                        fresh,
                        cut,
                        |to, from| {
                            copyable &=
                                self.delays
                                    .can_copy_edge_history_from(to, &other.delays, from);
                        },
                    );
                    mapped && copyable
                })
    }
    /// A fresh candidate can retain only the transport stamps when one
    /// zero-delay send disappears. No donor delay storage is rebound.
    pub(crate) fn removed_send_clock_from(&self, other: &Self) -> Option<ReturnId> {
        if !Arc::ptr_eq(&self.graph, &self.delay_graph)
            || !self.delays.is_closed()
            || !other.delays.is_closed()
            || !other.delay_graph.clock_only_compatible(&other.graph)
            || self.horizon() < other.horizon()
        {
            return None;
        }
        self.graph.removed_flat_send_from(&other.graph)
    }
    pub(crate) fn copy_removed_send_clock_from(&mut self, other: &Self) -> Result<(), Invalid> {
        if self.removed_send_clock_from(other).is_none() {
            return Err(Invalid("removed send clock is incompatible"));
        }
        self.delays
            .copy_stamp_history_from(&other.delays)
            .map_err(error)
    }
    /// During an admitted full-history transfer, reuse the running delay banks
    /// only for identical, unmodified layouts. Rebound clocks, offline banks
    /// and different storage reservations still use the mapped copy.
    pub(crate) fn try_swap_history(
        &mut self,
        old: &mut Self,
        groups: Option<&mut crate::audio_candidate::groups::Transfer<'_>>,
    ) -> bool {
        if !Arc::ptr_eq(&self.graph, &self.delay_graph)
            || !Arc::ptr_eq(&old.graph, &old.delay_graph)
            || !self.delays.can_swap_history()
            || !old.delays.can_swap_history()
            || self.graph != old.graph
            || self
                .storage_bytes()
                .is_none_or(|bytes| old.storage_bytes() != Some(bytes))
        {
            return false;
        }
        // Journal the entire runtime allocation group before exchanging it.
        // If the journal cannot admit another owner, keep the copy path.
        if let Some(groups) = groups
            && groups
                .plan_compensation_swap(old, Some(self), &old.graph)
                .is_err()
        {
            return false;
        }
        // Keep both immutable graph references bound to their own revision.
        std::mem::swap(&mut self.delays, &mut old.delays);
        std::mem::swap(&mut self.inputs, &mut old.inputs);
        std::mem::swap(&mut self.main, &mut old.main);
        std::mem::swap(&mut self.key_taps, &mut old.key_taps);
        std::mem::swap(&mut self.extra_keys, &mut old.extra_keys);
        true
    }

    pub(crate) fn copy_from(
        &mut self,
        other: &Self,
        fresh: Option<FreshHistory>,
    ) -> Result<(), Invalid> {
        let cut = if fresh.is_none() {
            self.retained_fader_cut(other, false)
        } else {
            None
        };
        if !self.can_copy_history_from(other, fresh, cut) {
            return Err(Invalid("signal history mapping is incompatible"));
        }
        if fresh.is_some() || !self.delay_graph.clock_only_compatible(&other.delay_graph) {
            // Paired by typed endpoints; can_copy_from proved every pair.
            let (delay_graph, delays) = (&self.delay_graph, &mut self.delays);
            let mut result = Ok(());
            delay_graph.pair_retained_pre_main_edges(&other.delay_graph, fresh, cut, |to, from| {
                if result.is_ok() {
                    result = delays.copy_edge_history_from(to, &other.delays, from);
                }
            });
            result.map_err(error)?;
        }
        self.delays
            .copy_stamp_history_from(&other.delays)
            .map_err(error)
    }
    pub(crate) fn can_rebind_graph(&self, graph: &Arc<SignalGraph>) -> bool {
        self.delays.is_closed()
            && self.graph.history_compatible(graph)
            && self.delay_graph.history_compatible(graph)
            && graph.plan.max_latency_frames() <= self.horizon()
    }
    pub(crate) fn storage_bytes_with_graph(&self, graph: &Arc<SignalGraph>) -> Option<usize> {
        // Exhaustive owning projection: both Arc fields live in Self even when
        // they share a body. A distinct retained delay plan owns its own tables.
        let Self {
            graph: _,
            delay_graph,
            delays,
            inputs,
            main,
            key_taps,
            extra_keys,
            retained_input,
        } = self;
        delays
            .storage_bytes()
            .checked_add(match retained_input {
                Some(held) => held.storage_bytes()?,
                None => 0,
            })?
            .checked_add(graph.table_bytes()?)?
            .checked_add(if Arc::ptr_eq(graph, delay_graph) {
                0
            } else {
                delay_graph.table_bytes()?
            })?
            .checked_add(inputs.capacity().checked_mul(size_of::<Frame>())?)?
            .checked_add(main.capacity().checked_mul(size_of::<Frame>())?)?
            .checked_add(
                extra_keys
                    .capacity()
                    .checked_mul(size_of::<[Frame; 256]>())?,
            )?
            .checked_add(key_taps.capacity().checked_mul(size_of::<Frame>())?)
    }
    pub(crate) fn rebind_graph(&mut self, graph: Arc<SignalGraph>) -> Result<(), Invalid> {
        if !self.can_rebind_graph(&graph) {
            return Err(Invalid("signal history rebind is incompatible"));
        }
        self.graph = graph;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn route_track_output(
        &mut self,
        index: usize,
        frame: Frame,
    ) -> Result<Frame, Invalid> {
        self.route_track_output_split(index, frame, frame, false)
    }
    pub(crate) fn route_track_output_split(
        &mut self,
        index: usize,
        audible: Frame,
        key: Frame,
        target_preserves_key: bool,
    ) -> Result<Frame, Invalid> {
        if let Some(tap) = self.key_taps.get_mut(index) {
            *tap = key;
        }
        let output = self.graph.tracks[index].output;
        let routed = match output {
            TrackOutput::Main { edge } | TrackOutput::Return { edge, .. } => {
                self.edge(edge, audible)?
            }
            TrackOutput::Group { edge, .. } | TrackOutput::Track { edge, .. } => {
                let signal = if target_preserves_key { key } else { audible };
                self.edge(edge, signal)?
            }
            TrackOutput::SendsOnly => audible,
        };
        match output {
            TrackOutput::Main { .. } => self.main[index] = routed,
            TrackOutput::Group { target, .. } | TrackOutput::Track { target, .. } => {
                self.inputs[target][0] += routed[0];
                self.inputs[target][1] += routed[1];
            }
            TrackOutput::Return { .. } | TrackOutput::SendsOnly => {}
        }
        Ok(routed)
    }
    /// Delay from the target's local audio clip to its aligned input sum.
    pub(crate) fn track_input_delay(&self, target: usize) -> u32 {
        let edge = self.graph.tracks[target].source_input;
        self.graph.plan.edges()[self.graph.pre_main_edges[edge]].delay_frames
    }

    pub(crate) fn edge(&mut self, index: usize, frame: Frame) -> Result<Frame, Invalid> {
        let mut frames = [frame];
        self.edge_block(index, &mut frames)?;
        Ok(frames[0])
    }
    pub(crate) fn edge_block(&mut self, index: usize, frames: &mut [Frame]) -> Result<(), Invalid> {
        keys::process_edge(&self.delay_graph, &mut self.delays, index, frames)
    }
    pub(crate) fn edge_add_block(
        &mut self,
        index: usize,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        let index = *self
            .delay_graph
            .pre_main_edges
            .get(index)
            .ok_or(Invalid("mapped delay edge is missing"))?;
        self.delays
            .process_edge_add(index, input, output)
            .map_err(error)
    }
    pub(crate) fn edge_scaled_add_block(
        &mut self,
        index: usize,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        let index = *self
            .delay_graph
            .pre_main_edges
            .get(index)
            .ok_or(Invalid("mapped delay edge is missing"))?;
        self.delays
            .process_edge_scaled_add(index, input, gain, output)
            .map_err(error)
    }
    pub(crate) fn edge_scaled_write_block(
        &mut self,
        index: usize,
        input: &[Frame],
        gain: f32,
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        let index = *self
            .delay_graph
            .pre_main_edges
            .get(index)
            .ok_or(Invalid("mapped delay edge is missing"))?;
        self.delays
            .process_edge_scaled_write(index, input, gain, output)
            .map_err(error)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub(crate) fn fader(
        &self,
        track: &Track,
        index: usize,
        override_gain: Option<f32>,
        frame: Frame,
    ) -> Result<Frame, Invalid> {
        self.fader_split(track, index, override_gain, frame)
            .map(|(audible, _)| audible)
    }
    pub(crate) fn fader_split(
        &self,
        track: &Track,
        index: usize,
        override_gain: Option<f32>,
        frame: Frame,
    ) -> Result<(Frame, Frame), Invalid> {
        Ok(self
            .fader_mix_split(track, index, override_gain)
            .map_or(([0.0; 2], [0.0; 2]), |(audible, key)| {
                (audible.apply_frame(frame), key.apply_frame(frame))
            }))
    }
    pub(crate) fn fader_mix_split(
        &self,
        track: &Track,
        index: usize,
        override_gain: Option<f32>,
    ) -> Option<(crate::PreparedTrackMix, crate::PreparedTrackMix)> {
        let stamp = self.fader_content_stamp(index)?;
        let frame = stamp.arrangement_frame;
        let audible = override_gain.map_or_else(
            || track.mix_at(frame),
            |gain| track.recording_mix(frame, gain),
        );
        Some(self.finish_fader_mix_split(track, index, stamp, audible))
    }
    pub(crate) fn fader_mix_override_split(
        &self,
        track: &Track,
        index: usize,
        gain_override: Option<f32>,
        balance_override: Option<f32>,
        mute_override: Option<bool>,
    ) -> Option<(crate::PreparedTrackMix, crate::PreparedTrackMix)> {
        let stamp = self.fader_content_stamp(index)?;
        let audible = track.mix_with_live_override(
            stamp.arrangement_frame,
            gain_override,
            balance_override,
            mute_override,
        );
        Some(self.finish_fader_mix_split(track, index, stamp, audible))
    }
    fn finish_fader_mix_split(
        &self,
        track: &Track,
        index: usize,
        stamp: TransportStamp,
        mut audible: crate::PreparedTrackMix,
    ) -> (crate::PreparedTrackMix, crate::PreparedTrackMix) {
        // Apply after devices while retaining the mixer coefficients so live
        // smoothing and automation still advance through the muted interval.
        let frame = stamp.arrangement_frame;
        let ranges = &self.graph.tracks[index].group_output_mutes;
        let group_muted = stamp.transport_is_running && !ranges.is_empty() && {
            let next = ranges.partition_point(|range| range.end() <= frame);
            ranges.get(next).is_some_and(|range| range.contains(frame))
        };
        if group_muted {
            audible.muted = true;
        }
        let key = if track.solo_muted_key_source() {
            audible.with_muted(group_muted || track.key_muted_at(frame))
        } else {
            audible
        };
        (audible, key)
    }
    pub(crate) fn fader_content_frame(&self, index: usize) -> Option<u64> {
        self.fader_content_stamp(index)
            .map(|origin| origin.arrangement_frame)
    }
    pub(super) fn fader_content_stamp(&self, index: usize) -> Option<TransportStamp> {
        self.delays.stamp_at_delay(
            self.graph.plan.nodes()[self.graph.tracks[index].fader].output_arrival_frames,
        )
    }
}
