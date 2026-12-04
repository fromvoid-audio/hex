//! Audio-thread compensation runtime execution and frame-local origin clock.

use super::*;

#[derive(Debug)]
pub(crate) struct SignalRuntime {
    pub graph: Arc<SignalGraph>,
    pub(super) delay_graph: Arc<SignalGraph>,
    pub delays: CompensationRuntime,
    pub inputs: Vec<Frame>,
    pub main: Vec<Frame>,
    pub(super) key_taps: Vec<Frame>,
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
        let runtime = Self {
            key_taps,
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
        // A fresh runtime has both original fields pointing at this actual
        // constructor graph. Later history rebinds retain separate origins.
        if !Arc::ptr_eq(graph, &self.graph) || !Arc::ptr_eq(graph, &self.delay_graph) {
            return Err(crate::AudioStorageError::SourceMismatch);
        }
        ledger.existing_shared(
            &self.graph,
            Owner::exclusive(self),
            Location("compensation-graph", 0),
        )?;
        ledger.existing_shared(
            &self.delay_graph,
            Owner::exclusive(self),
            Location("compensation-delay-graph", 0),
        )?;
        ledger.vec(&self.inputs)?;
        ledger.vec(&self.main)?;
        ledger.vec(&self.key_taps)?;
        self.delays.visit_owned_candidate_storage(ledger)
    }
    pub(crate) fn can_continue_pre_main(&self, other: &Self) -> bool {
        (self.graph.history_compatible(&other.graph)
            || self.graph.pre_main_history_maps_from(&other.graph))
            && self.delays.is_closed()
            && other.delays.is_closed()
            && self.delay_graph.history_compatible(&self.graph)
            && other.delay_graph.history_compatible(&other.graph)
    }

    /// Snapshot only the committed Fader→Main PCM of an unshifted direct
    /// track. The caller still proves which routings survive the graph cut.
    pub(crate) fn committed_resident_main_alignment(
        &self,
        track: usize,
        latency: u32,
    ) -> Option<hex_lattice::MainPassDelay> {
        self.delays
            .committed_main_pass_edge(self.resident_main_pass_edge(track)?, latency)
    }

    /// Sum the committed Fader→Main alignment rings of `0..track_count` direct
    /// resident tracks at any bounded `latency` (`1..=MAX_MAIN_PASS_DELAY_FRAMES`)
    /// into one `MainPassDelay` without heap allocation.
    pub(crate) fn committed_resident_main_sum(
        &self,
        track_count: usize,
        latency: u32,
    ) -> Option<hex_lattice::MainPassDelay> {
        if track_count == 0 {
            return None;
        }
        if track_count == 1 {
            return self.committed_resident_main_alignment(0, latency);
        }
        let mut sum = hex_lattice::MainPassDelay::zeroed(usize::try_from(latency).ok()?)?;
        for track in 0..track_count {
            let edge = self.resident_main_pass_edge(track)?;
            let (frames, next) = self.delays.committed_main_pass_pcm_at(edge, latency)?;
            if !sum.add_committed_ring(frames, next) {
                return None;
            }
        }
        Some(sum)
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
        let compatible = if let Some(owner) = fresh {
            self.graph
                .retained_pre_main_history_maps_from(&other.graph, Some(owner))
                && self.delays.is_closed()
                && other.delays.is_closed()
                && self.delay_graph.history_compatible(&self.graph)
                && other.delay_graph.history_compatible(&other.graph)
                && self.owner_history_is_silent(owner)
                && (matches!(
                    owner,
                    FreshHistory::RemovedTrack { .. }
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
            self.can_continue_pre_main(other)
        };
        compatible
            && self.horizon() >= other.horizon()
            && ((fresh.is_none() && self.delay_graph.clock_only_compatible(&other.delay_graph))
                || {
                    let mut copyable = true;
                    let mapped = self.delay_graph.pair_retained_pre_main_edges(
                        &other.delay_graph,
                        fresh,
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
    pub(crate) fn copy_from(
        &mut self,
        other: &Self,
        fresh: Option<FreshHistory>,
    ) -> Result<(), Invalid> {
        if !self.can_copy_from(other, fresh) {
            return Err(Invalid("signal history mapping is incompatible"));
        }
        if fresh.is_some() || !self.delay_graph.clock_only_compatible(&other.delay_graph) {
            // Paired by typed endpoints; can_copy_from proved every pair.
            let (delay_graph, delays) = (&self.delay_graph, &mut self.delays);
            let mut result = Ok(());
            delay_graph.pair_retained_pre_main_edges(&other.delay_graph, fresh, |to, from| {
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
        } = self;
        delays
            .storage_bytes()
            .checked_add(graph.table_bytes()?)?
            .checked_add(if Arc::ptr_eq(graph, delay_graph) {
                0
            } else {
                delay_graph.table_bytes()?
            })?
            .checked_add(inputs.capacity().checked_mul(size_of::<Frame>())?)?
            .checked_add(main.capacity().checked_mul(size_of::<Frame>())?)?
            .checked_add(key_taps.capacity().checked_mul(size_of::<Frame>())?)
    }
    pub(crate) fn rebind_graph(&mut self, graph: Arc<SignalGraph>) -> Result<(), Invalid> {
        if !self.can_rebind_graph(&graph) {
            return Err(Invalid("signal history rebind is incompatible"));
        }
        self.graph = graph;
        Ok(())
    }
    pub(crate) fn route_track_output(
        &mut self,
        index: usize,
        frame: Frame,
    ) -> Result<Frame, Invalid> {
        if let Some(tap) = self.key_taps.get_mut(index) {
            *tap = frame;
        }
        let output = self.graph.tracks[index].output;
        let routed = match output {
            TrackOutput::Main { edge }
            | TrackOutput::Group { edge, .. }
            | TrackOutput::Track { edge, .. }
            | TrackOutput::Return { edge, .. } => self.edge(edge, frame)?,
            TrackOutput::SendsOnly => frame,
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
    pub(crate) fn edge(&mut self, index: usize, frame: Frame) -> Result<Frame, Invalid> {
        let mut frames = [frame];
        self.edge_block(index, &mut frames)?;
        Ok(frames[0])
    }
    pub(crate) fn edge_block(&mut self, index: usize, frames: &mut [Frame]) -> Result<(), Invalid> {
        let index = *self
            .delay_graph
            .pre_main_edges
            .get(index)
            .ok_or(Invalid("mapped delay edge is missing"))?;
        self.delays
            .process_edge_in_place(index, frames)
            .map_err(error)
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
    pub(crate) fn fader(
        &self,
        track: &Track,
        index: usize,
        override_gain: Option<f32>,
        frame: Frame,
    ) -> Result<Frame, Invalid> {
        Ok(self
            .fader_mix(track, index, override_gain)
            .map_or([0.0; 2], |mix| mix.apply_frame(frame)))
    }
    pub(crate) fn fader_mix(
        &self,
        track: &Track,
        index: usize,
        override_gain: Option<f32>,
    ) -> Option<crate::PreparedTrackMix> {
        let stamp = self.fader_content_stamp(index)?;
        let frame = stamp.arrangement_frame;
        let mut mix =
            override_gain.map_or_else(|| track.mix_at(frame), |gain| track.recording_mix(gain));
        // Apply after devices while retaining the mixer coefficients so live
        // smoothing and automation still advance through the muted interval.
        let ranges = &self.graph.tracks[index].group_output_mutes;
        if stamp.transport_is_running && !ranges.is_empty() {
            let next = ranges.partition_point(|range| range.end() <= frame);
            if ranges.get(next).is_some_and(|range| range.contains(frame)) {
                mix.muted = true;
            }
        }
        Some(mix)
    }
    pub(crate) fn fader_mix_override(
        &self,
        track: &Track,
        index: usize,
        gain_override: Option<f32>,
        balance_override: Option<f32>,
    ) -> Option<crate::PreparedTrackMix> {
        let stamp = self.fader_content_stamp(index)?;
        let frame = stamp.arrangement_frame;
        let mut mix = track.mix_with_live_override(frame, gain_override, balance_override);
        let ranges = &self.graph.tracks[index].group_output_mutes;
        if stamp.transport_is_running && !ranges.is_empty() {
            let next = ranges.partition_point(|range| range.end() <= frame);
            if ranges.get(next).is_some_and(|range| range.contains(frame)) {
                mix.muted = true;
            }
        }
        Some(mix)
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
    pub(crate) fn process_main(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.process_main_with_foreign(
            chain,
            frames,
            offset,
            &mut hex_lattice::RefuseForeign,
            observer,
            None,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_main_with_foreign(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        mut input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<(), Invalid> {
        if frames.len() != 1 || chain.len() != self.graph.main_devices.len() {
            return Err(Invalid("main content-origin plan does not match runtime"));
        }
        for index in 0..self.graph.main_devices.len() {
            let node = self.graph.main_devices[index];
            self.process_effect_stage(
                node,
                index,
                chain,
                &mut frames[0],
                offset,
                foreign,
                observer,
                input.as_deref_mut(),
                external,
            )?;
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_track(
        &mut self,
        index: usize,
        track: &Track,
        chain: &mut hex_lattice::NativeRuntimeChain,
        audio: Frame,
        generator: Frame,
        offset: usize,
        metered: bool,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<Frame, Invalid> {
        self.process_track_with_foreign(
            index,
            track,
            chain,
            audio,
            generator,
            offset,
            metered,
            &mut hex_lattice::RefuseForeign,
            observer,
            None,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_track_with_foreign(
        &mut self,
        index: usize,
        track: &Track,
        chain: &mut hex_lattice::NativeRuntimeChain,
        mut audio: Frame,
        mut generator: Frame,
        offset: usize,
        metered: bool,
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        mut input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<Frame, Invalid> {
        let printed = if self.graph.tracks[index].printed_merge.is_some() {
            std::mem::replace(&mut audio, [0.0; 2])
        } else {
            [0.0; 2]
        };
        audio = self.edge(self.graph.tracks[index].source_input, audio)?;
        audio[0] += self.inputs[index][0];
        audio[1] += self.inputs[index][1];
        let slot = track.instrument_position();
        self.effects_with_foreign(
            Owner::Track(index),
            0..slot,
            chain,
            &mut audio,
            offset,
            foreign,
            observer,
            input.as_deref_mut(),
            external,
        )?;
        track.apply_instrument_input_gain(std::slice::from_mut(&mut audio));
        if metered {
            track.instrument_meter.observe_input(&[audio]);
        }
        audio = self.edge(self.graph.tracks[index].audio_merge, audio)?;
        if let Some(node) = self.graph.tracks[index].generator
            && self
                .delays
                .stamp_at_delay(self.graph.plan.nodes()[node].output_arrival_frames)
                .is_none()
        {
            generator = [0.0; 2];
        }
        if let Some(edge) = self.graph.tracks[index].generator_merge {
            generator = self.edge(edge, generator)?;
        }
        let mut mixed = [audio[0] + generator[0], audio[1] + generator[1]];
        track.apply_instrument_output_gain(std::slice::from_mut(&mut mixed));
        if metered {
            track.instrument_meter.observe_output(&[mixed]);
        }
        self.effects_with_foreign(
            Owner::Track(index),
            slot..self.graph.tracks[index].devices.len(),
            chain,
            &mut mixed,
            offset,
            foreign,
            observer,
            input,
            external,
        )?;
        if let Some((processed_edge, printed_edge)) = self.graph.tracks[index].printed_merge {
            let processed = self.edge(processed_edge, mixed)?;
            let printed = self.edge(printed_edge, printed)?;
            mixed = [processed[0] + printed[0], processed[1] + printed[1]];
        }
        Ok(mixed)
    }
    pub(crate) fn process_return(
        &mut self,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
    ) -> Result<(), Invalid> {
        self.effects_with_foreign(
            Owner::Return(index),
            0..self.graph.returns[index].devices.len(),
            chain,
            frame,
            offset,
            &mut hex_lattice::RefuseForeign,
            observer,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn effects_with_foreign(
        &mut self,
        owner: Owner,
        stages: std::ops::Range<usize>,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        mut input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<(), Invalid> {
        for index in stages {
            let node = match owner {
                Owner::Track(track) => self.graph.tracks[track].devices[index],
                Owner::Return(bus) => self.graph.returns[bus].devices[index],
            };
            self.process_effect_stage(
                node,
                index,
                chain,
                frame,
                offset,
                foreign,
                observer,
                input.as_deref_mut(),
                external,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_effect_stage(
        &mut self,
        node: usize,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frame: &mut Frame,
        offset: usize,
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<(), Invalid> {
        let key = if let Some(stage) = self.graph.key_stages.get(node).copied().flatten() {
            *frame = self.edge(stage.main_edge, *frame)?;
            Some(self.edge(stage.key_edge, self.key_taps[stage.source_track])?)
        } else {
            None
        };
        let planned = &self.graph.plan.nodes()[node];
        let input_stamp = self.delays.stamp_at_delay(planned.input_arrival_frames);
        let clock = OriginClock(input_stamp.as_ref());
        let output_stamp = if planned.input_arrival_frames == planned.output_arrival_frames {
            input_stamp
        } else {
            self.delays.stamp_at_delay(planned.output_arrival_frames)
        };
        let output_clock = OriginClock(output_stamp.as_ref());
        crate::native_parameter_input::process_range_with_key(
            input,
            external,
            chain,
            index..index + 1,
            std::slice::from_mut(frame),
            offset,
            Some(&clock),
            Some(&output_clock),
            planned.input_arrival_frames,
            planned.output_arrival_frames,
            foreign,
            key.as_ref().map(std::slice::from_ref),
            observer,
        )?;
        if output_stamp.is_none() {
            *frame = [0.0; 2];
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_effect_stage_block(
        &mut self,
        node: usize,
        index: usize,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        stamps: crate::compensation::IncomingStamps<'_>,
        stamp_summary: Option<crate::compensation::IncomingStampSummary>,
        key_taps: &[[Frame; 256]],
        key_buf: &mut [Frame; 256],
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<(), Invalid> {
        let count = frames.len();
        let has_key = if let Some(stage) = self.graph.key_stages.get(node).copied().flatten() {
            self.edge_block(stage.main_edge, frames)?;
            let source = key_taps
                .get(stage.source_track)
                .ok_or(Invalid("sidechain key source is missing"))?;
            key_buf[..count].copy_from_slice(&source[..count]);
            self.edge_block(stage.key_edge, &mut key_buf[..count])?;
            true
        } else {
            false
        };
        let planned = &self.graph.plan.nodes()[node];
        let input_clock = crate::compensation::OriginWindow::from_incoming(
            &self.delays,
            stamps,
            planned.input_arrival_frames,
            stamp_summary,
        );
        let output_clock = crate::compensation::OriginWindow::from_incoming(
            &self.delays,
            stamps,
            planned.output_arrival_frames,
            stamp_summary,
        );
        crate::native_parameter_input::process_range_with_key(
            input,
            external,
            chain,
            index..index + 1,
            frames,
            offset,
            Some(&input_clock),
            Some(&output_clock),
            planned.input_arrival_frames,
            planned.output_arrival_frames,
            foreign,
            has_key.then_some(&key_buf[..count]),
            observer,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process_main_block(
        &mut self,
        chain: &mut hex_lattice::NativeRuntimeChain,
        frames: &mut [Frame],
        offset: usize,
        stamps: crate::compensation::IncomingStamps<'_>,
        stamp_summary: Option<crate::compensation::IncomingStampSummary>,
        key_taps: &[[Frame; 256]],
        key_buf: &mut [Frame; 256],
        foreign: &mut dyn hex_lattice::ForeignProcessors,
        observer: &mut Option<&mut crate::NodeSignalObserver<'_>>,
        mut input: Option<&mut crate::native_parameter_input::Processing>,
        external: Option<&dyn hex_lattice::NativeExternalAutomationSet>,
    ) -> Result<(), Invalid> {
        if chain.len() != self.graph.main_devices.len() {
            return Err(Invalid("main content-origin plan does not match runtime"));
        }
        for index in 0..self.graph.main_devices.len() {
            let node = self.graph.main_devices[index];
            self.process_effect_stage_block(
                node,
                index,
                chain,
                frames,
                offset,
                stamps,
                stamp_summary,
                key_taps,
                key_buf,
                foreign,
                observer,
                input.as_deref_mut(),
                external,
            )?;
        }
        Ok(())
    }
}

/// A frame-local clock borrowed from the current compensation transaction.
pub(crate) struct OriginClock<'a>(pub(crate) Option<&'a TransportStamp>);
impl hex_lattice::NativeInstrumentClock for OriginClock<'_> {
    fn arrangement_meter_at_offset(&self, offset: usize) -> Option<(u8, u8)> {
        if offset != 0 {
            return None;
        }
        let meter = self.0?.meter?;
        Some((meter.numerator(), meter.denominator()))
    }
    fn arrangement_cycle_at_offset(&self, offset: usize) -> Option<(u64, u64)> {
        if offset != 0 {
            return None;
        }
        self.0?.cycle_beats_raw
    }
    fn tempo_micro_bpm_at_offset(&self, offset: usize) -> Option<u32> {
        if offset != 0 {
            return None;
        }
        self.0.and_then(|stamp| stamp.tempo_micro_bpm)
    }
    fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.and_then(|stamp| stamp.arrangement_beat_raw)
    }
    fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0
            .filter(|stamp| stamp.transport_is_running)
            .map(|stamp| stamp.performance_frame)
    }
    fn transport_is_running(&self) -> Option<bool> {
        self.0.map(|stamp| stamp.transport_is_running)
    }
    fn beat_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.performance_beat_raw)
    }
    fn arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.arrangement_frame)
    }
    fn authored_clock_epoch_at_offset(&self, offset: usize) -> Option<std::num::NonZeroU64> {
        if offset != 0 {
            return None;
        }
        self.0?.authored_clock_epoch
    }
    fn authored_arrangement_frame_at_offset(&self, offset: usize) -> Option<u64> {
        self.performance_frame_at_offset(offset)?;
        self.arrangement_frame_at_offset(offset)
    }
    fn loop_pass_at_offset(&self, offset: usize) -> Option<u64> {
        if offset != 0 {
            return None;
        }
        self.0.map(|stamp| stamp.loop_pass)
    }
}
