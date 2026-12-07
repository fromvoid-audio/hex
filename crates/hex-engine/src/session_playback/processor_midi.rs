//! Control-prepared, allocation-free wiring of [`ProcessorMidiRouter`] into
//! live [`SessionPlayback`] rendering.
//!
//! Routes validated MIDI output events emitted by hosted VST3 processors
//! (instruments and track effects) to subscribed destination tracks in merged
//! topological order (respecting both audio signal-graph dependencies and
//! cycle-free processor MIDI routes) with zero callback heap allocations.
use super::{MAX_TRACKS, SessionPlayback, SessionPlaybackError};
use crate::mutable_instrument::{LiveInputId, MutableInstrumentTrackRuntime};
use crate::processor_midi_routing::{
    ProcessorMidiRouteTable, ProcessorMidiRouter, ProcessorMidiRoutingError, ProcessorMidiSource,
};
use crate::signal_graph::{Owner, SignalGraph, TrackOutput};
use hex_lattice::{
    NativeInstrumentClock, NativeInstrumentEvent, NativeInstrumentExpression, ProcessorChainOwner,
    StereoFrame,
    foreign::{
        ForeignModulationSamples, ForeignNote, ForeignNoteKind, ForeignOutputEvents,
        ForeignProcessorNode, ForeignProcessors, MAX_FOREIGN_OUTPUT_NOTES,
    },
};
use hex_lattice_contract::{DeviceContractError, ForeignParameterPoint};
use hex_project::TrackId;
use std::num::NonZeroU64;

const BITSET_WORDS: usize = MAX_TRACKS.div_ceil(64);
/// Dedicated live-input generation reserved for processor-MIDI-routed events
/// delivered to native mutable instruments (disjoint from keyboard/hardware).
const PROCESSOR_MIDI_LIVE_GENERATION: u64 = u64::MAX;

/// Preallocated, callback-safe runtime state for processor MIDI output routing.
pub(super) struct ProcessorMidiState {
    pub(super) router: ProcessorMidiRouter,
    pub(super) owner_order: Vec<Owner>,
    pub(super) owner_waves: Vec<crate::signal_graph::OwnerWave>,
    pub(super) delivered: ForeignOutputEvents,
    pub(super) delivered_tokens: [u64; MAX_FOREIGN_OUTPUT_NOTES],
    flush_releases: bool,
    scratch_flush_releases: bool,
    enabled_sources: [u64; BITSET_WORDS],
    enabled_destinations: [u64; BITSET_WORDS],
}

impl ProcessorMidiState {
    pub(super) fn prepare(
        table: &ProcessorMidiRouteTable,
        tracks: &[crate::Track],
        signal_graph: Option<&SignalGraph>,
    ) -> Result<Option<Box<Self>>, SessionPlaybackError> {
        if !table.routes().iter().any(|route| route.enabled) {
            return Ok(None);
        }
        let mut enabled_sources = [0_u64; BITSET_WORDS];
        let mut enabled_destinations = [0_u64; BITSET_WORDS];
        let mut midi_edges: Vec<(usize, usize)> = Vec::new();
        for route in table.routes().iter().filter(|route| route.enabled) {
            let source_index = tracks.iter().position(|track| {
                track
                    .canonical_track_id()
                    .is_some_and(|id| id.value() == route.source.track_id)
            });
            let destination_index = tracks.iter().position(|track| {
                track
                    .canonical_track_id()
                    .is_some_and(|id| id.value() == route.destination_track)
            });
            if let Some(src) = source_index {
                set_track_bit(&mut enabled_sources, src);
            }
            if let Some(dst) = destination_index {
                set_track_bit(&mut enabled_destinations, dst);
            }
            if let (Some(src), Some(dst)) = (source_index, destination_index) {
                midi_edges.push((src, dst));
            }
        }
        let (owner_order, owner_waves) = match signal_graph {
            Some(graph) => build_merged_owner_schedule(graph, &midi_edges)?,
            None => (Vec::new(), Vec::new()),
        };
        let router = ProcessorMidiRouter::prepare(table);
        Ok(Some(Box::new(Self {
            router,
            owner_order,
            owner_waves,
            delivered: ForeignOutputEvents::new(),
            delivered_tokens: [0; MAX_FOREIGN_OUTPUT_NOTES],
            flush_releases: false,
            scratch_flush_releases: false,
            enabled_sources,
            enabled_destinations,
        })))
    }

    pub(super) fn begin_block(&mut self) {
        self.router.begin_block();
        self.delivered.clear();
        self.scratch_flush_releases = self.flush_releases;
        if self.scratch_flush_releases {
            self.scratch_flush_releases = self.router.flush_all_releases_to_pending_bounded();
        }
    }

    pub(super) fn commit_block(&mut self) {
        self.flush_releases = self.scratch_flush_releases;
    }

    pub(super) fn rollback_block(&mut self) {
        self.router.rollback_block();
        self.delivered.clear();
        self.scratch_flush_releases = self.flush_releases;
    }

    pub(super) fn request_release_flush(&mut self) {
        if self.router.total_held_notes() > 0 {
            self.flush_releases = true;
        }
    }

    pub(super) fn has_pending_releases(&self) -> bool {
        (self.flush_releases && self.router.total_held_notes() > 0)
            || self.router.has_pending_events()
    }

    #[inline]
    pub(super) fn is_source_track(&self, index: usize) -> bool {
        track_bit(&self.enabled_sources, index)
    }

    #[inline]
    pub(super) fn is_destination_track(&self, index: usize) -> bool {
        track_bit(&self.enabled_destinations, index)
    }

    #[inline]
    pub(super) fn participates_in_routing(&self, index: usize) -> bool {
        self.is_source_track(index) || self.is_destination_track(index)
    }

    pub(super) fn deliver_for_track(
        &mut self,
        destination_track: u64,
    ) -> Result<usize, SessionPlaybackError> {
        self.delivered.clear();
        self.router
            .deliver_to_destination_with_tokens(
                destination_track,
                &mut self.delivered,
                &mut self.delivered_tokens,
            )
            .map_err(SessionPlaybackError::ProcessorMidiRouting)
    }

    pub(super) fn storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(self.router.storage_bytes()?)?
            .checked_add(
                self.owner_order
                    .capacity()
                    .checked_mul(std::mem::size_of::<Owner>())?,
            )?
            .checked_add(
                self.owner_waves
                    .capacity()
                    .checked_mul(std::mem::size_of::<crate::signal_graph::OwnerWave>())?,
            )
    }
}

#[inline]
fn set_track_bit(bits: &mut [u64; BITSET_WORDS], index: usize) {
    if let Some(word) = bits.get_mut(index / 64) {
        *word |= 1_u64 << (index % 64);
    }
}

#[inline]
fn track_bit(bits: &[u64; BITSET_WORDS], index: usize) -> bool {
    bits.get(index / 64)
        .is_some_and(|word| (word & (1_u64 << (index % 64))) != 0)
}

/// Merge audio `SignalGraph` owner edges and enabled processor-MIDI track edges
/// into deterministic levelized topological waves on control so unrelated tracks
/// remain eligible for parallel wave execution while MIDI dependencies cross waves.
fn build_merged_owner_schedule(
    graph: &SignalGraph,
    midi_edges: &[(usize, usize)],
) -> Result<(Vec<Owner>, Vec<crate::signal_graph::OwnerWave>), SessionPlaybackError> {
    let n = graph.owner_order.len();
    if n == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut track_slot = vec![None; graph.tracks.len()];
    let mut return_slot = vec![None; graph.returns.len()];
    for (slot, &owner) in graph.owner_order.iter().enumerate() {
        match owner {
            Owner::Track(index) => {
                if let Some(entry) = track_slot.get_mut(index) {
                    *entry = Some(slot);
                }
            }
            Owner::Return(index) => {
                if let Some(entry) = return_slot.get_mut(index) {
                    *entry = Some(slot);
                }
            }
        }
    }
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree = vec![0_usize; n];
    let mut add_edge = |from: Option<usize>, to: Option<usize>| {
        if let (Some(u), Some(v)) = (from, to)
            && u != v
            && !adj[u].contains(&v)
        {
            adj[u].push(v);
            indegree[v] += 1;
        }
    };
    for (index, track) in graph.tracks.iter().enumerate() {
        let from = track_slot.get(index).copied().flatten();
        match track.output {
            TrackOutput::Group { target, .. } | TrackOutput::Track { target, .. } => {
                add_edge(from, track_slot.get(target).copied().flatten());
            }
            TrackOutput::Return { target, .. } => {
                add_edge(from, return_slot.get(target).copied().flatten());
            }
            TrackOutput::Main { .. } | TrackOutput::SendsOnly => {}
        }
        for send in &track.sends {
            add_edge(from, return_slot.get(send.target).copied().flatten());
        }
        for feed in &track.audio_feeds {
            add_edge(from, track_slot.get(feed.target).copied().flatten());
        }
        for &node in &track.devices {
            if let Some(key_src) = graph.key_source_track(node) {
                add_edge(track_slot.get(key_src).copied().flatten(), from);
            }
        }
    }
    for (index, bus) in graph.returns.iter().enumerate() {
        let from = return_slot.get(index).copied().flatten();
        for feed in &bus.feeds {
            add_edge(from, return_slot.get(feed.target).copied().flatten());
        }
        for feed in &bus.audio_feeds {
            add_edge(from, track_slot.get(feed.target).copied().flatten());
        }
        for &node in &bus.devices {
            if let Some(key_src) = graph.key_source_track(node) {
                add_edge(track_slot.get(key_src).copied().flatten(), from);
            }
        }
    }
    for &(src, dst) in midi_edges {
        add_edge(
            track_slot.get(src).copied().flatten(),
            track_slot.get(dst).copied().flatten(),
        );
    }

    let mut ready: Vec<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(slot, &deg)| (deg == 0).then_some(slot))
        .collect();
    let mut next_ready = Vec::new();
    let mut order = Vec::with_capacity(n);
    let mut waves = Vec::new();
    while !ready.is_empty() {
        ready.sort_unstable();
        let start = order.len();
        next_ready.clear();
        for &u in &ready {
            order.push(graph.owner_order[u]);
            for &v in &adj[u] {
                indegree[v] -= 1;
                if indegree[v] == 0 {
                    next_ready.push(v);
                }
            }
        }
        waves.push(crate::signal_graph::OwnerWave {
            start,
            end: order.len(),
        });
        std::mem::swap(&mut ready, &mut next_ready);
    }
    if order.len() != n {
        return Err(SessionPlaybackError::ProcessorMidiRouting(
            ProcessorMidiRoutingError::CycleDetected,
        ));
    }
    Ok((order, waves))
}

/// Zero-allocation [`ForeignProcessors`] wrapper that drains emitted MIDI output
/// events from subscribed track processors immediately after each segment stages.
pub(super) struct CollectingForeign<'a> {
    pub(super) inner: &'a mut dyn ForeignProcessors,
    pub(super) router: &'a mut ProcessorMidiRouter,
    pub(super) block_frames: usize,
    pub(super) routing_error: &'a mut Option<ProcessorMidiRoutingError>,
}

impl CollectingForeign<'_> {
    fn collect_after_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
    ) -> Result<(), DeviceContractError> {
        let ProcessorChainOwner::Track(track_id) = node.owner else {
            return Ok(());
        };
        let source = ProcessorMidiSource {
            track_id,
            device_id: node.device_id,
        };
        if !self.router.has_enabled_source(source) {
            return Ok(());
        }
        if node.bypassed {
            let _ = self.router.flush_source_releases_to_pending_bounded(source);
            return Ok(());
        }
        match self
            .router
            .collect_from_foreign(source, node, self.inner, self.block_frames)
        {
            Ok(_) => Ok(()),
            Err(error) => {
                *self.routing_error = Some(error);
                Err(DeviceContractError::ForeignProcessingFailed)
            }
        }
    }
}

impl ForeignProcessors for CollectingForeign<'_> {
    fn returns_post_trim(&self, node: ForeignProcessorNode<'_>) -> bool {
        self.inner.returns_post_trim(node)
    }

    fn process_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner
            .process_segment(node, frame_offset, frames, clock)?;
        self.collect_after_segment(node)
    }

    fn process_segment_with_parameters(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_parameters(
            node,
            frame_offset,
            frames,
            parameters,
            clock,
        )?;
        self.collect_after_segment(node)
    }

    fn process_segment_with_modulation(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        lane: ForeignModulationSamples<'_>,
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner
            .process_segment_with_modulation(node, frame_offset, frames, lane, clock)?;
        self.collect_after_segment(node)
    }

    fn process_segment_with_modulations(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        lanes: &[ForeignModulationSamples<'_>],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_modulations(
            node,
            frame_offset,
            frames,
            lanes,
            notes,
            clock,
        )?;
        self.collect_after_segment(node)
    }

    fn process_segment_with_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        parameters: &[ForeignParameterPoint],
        notes: &[ForeignNote],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_notes(
            node,
            frame_offset,
            frames,
            parameters,
            notes,
            clock,
        )?;
        self.collect_after_segment(node)
    }

    fn process_segment_with_sidechain(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
        sidechain: &[StereoFrame],
        parameters: &[ForeignParameterPoint],
        clock: Option<&dyn NativeInstrumentClock>,
    ) -> Result<(), DeviceContractError> {
        self.inner.process_segment_with_sidechain(
            node,
            frame_offset,
            frames,
            sidechain,
            parameters,
            clock,
        )?;
        self.collect_after_segment(node)
    }

    fn drain_output_notes(
        &mut self,
        node: ForeignProcessorNode<'_>,
        out: &mut ForeignOutputEvents,
    ) -> Result<usize, DeviceContractError> {
        self.inner.drain_output_notes(node, out)
    }

    fn read_auxiliary_output(
        &mut self,
        node: ForeignProcessorNode<'_>,
        bus_index: usize,
        frame_offset: usize,
        dst: &mut [StereoFrame],
    ) -> Result<bool, DeviceContractError> {
        self.inner
            .read_auxiliary_output(node, bus_index, frame_offset, dst)
    }

    fn committed_tail_is_drained(&self, node: ForeignProcessorNode<'_>) -> bool {
        self.inner.committed_tail_is_drained(node)
    }

    fn reject_callback(&mut self) {
        self.inner.reject_callback();
    }
}

/// Advance `cursor` across the contiguous prefix of sorted `delivered` notes
/// whose chunk-relative offset matches `frame_index`.
#[inline]
pub(super) fn routed_notes_for_frame<'a>(
    delivered: &'a [ForeignNote],
    cursor: &mut usize,
    chunk_offset: usize,
    chunk_len: usize,
    frame_index: usize,
) -> &'a [ForeignNote] {
    let max_rel = chunk_len.saturating_sub(1);
    let start = *cursor;
    while let Some(&note) = delivered.get(*cursor) {
        let rel = usize::from(note.frame)
            .saturating_sub(chunk_offset)
            .min(max_rel);
        if rel != frame_index {
            break;
        }
        *cursor += 1;
    }
    &delivered[start..*cursor]
}

/// Stage delivered processor-MIDI events into a native mutable instrument
/// track without heap allocation.
pub(super) fn stage_delivered_to_mutable_instrument(
    runtime: &mut MutableInstrumentTrackRuntime,
    track: TrackId,
    delivered: &[ForeignNote],
    delivered_tokens: &[u64],
    chunk_offset: usize,
    chunk_len: usize,
) -> Result<(), SessionPlaybackError> {
    if delivered.is_empty() {
        return Ok(());
    }
    let max_rel = chunk_len.saturating_sub(1);
    let placeholder = NativeInstrumentEvent::ControlChange {
        frame_offset: 0,
        cc: 0,
        value: 0,
    };
    let mut native = [placeholder; MAX_FOREIGN_OUTPUT_NOTES];
    let mut len = 0_usize;
    for (index, &note) in delivered.iter().enumerate() {
        if len >= MAX_FOREIGN_OUTPUT_NOTES {
            return Err(SessionPlaybackError::ProcessorMidiRouting(
                ProcessorMidiRoutingError::OutputBufferOverflow,
            ));
        }
        let frame_offset = usize::from(note.frame)
            .saturating_sub(chunk_offset)
            .min(max_rel);
        let token = delivered_tokens.get(index).copied().unwrap_or(0);
        let event = match note.kind {
            ForeignNoteKind::On => NativeInstrumentEvent::NoteOn {
                frame_offset,
                occurrence_id: token,
                pitch: note.pitch,
                velocity: note.value,
            },
            ForeignNoteKind::Off => NativeInstrumentEvent::NoteOff {
                frame_offset,
                occurrence_id: token,
            },
            ForeignNoteKind::PolyPressure => {
                let Some(occurrence_id) = NonZeroU64::new(token) else {
                    continue;
                };
                NativeInstrumentEvent::NotePressure {
                    frame_offset,
                    occurrence_id,
                    value: note.value,
                }
            }
            ForeignNoteKind::ControlChange => NativeInstrumentEvent::ControlChange {
                frame_offset,
                cc: note.pitch,
                value: note.value,
            },
            ForeignNoteKind::PitchBend => {
                let raw = (i16::from(note.value & 0x7f) << 7) | i16::from(note.pitch & 0x7f);
                NativeInstrumentEvent::PitchBend {
                    frame_offset,
                    value: raw - 8192,
                }
            }
            ForeignNoteKind::ChannelPressure => NativeInstrumentEvent::Expression {
                frame_offset,
                expression: NativeInstrumentExpression::ChannelPressure(note.value & 0x7f),
            },
        };
        native[len] = event;
        len += 1;
    }
    if len == 0 {
        return Ok(());
    }
    runtime
        .stage_live_events(
            LiveInputId {
                track,
                generation: PROCESSOR_MIDI_LIVE_GENERATION,
            },
            &native[..len],
            None,
        )
        .map_err(|error| error.render_error())
}

impl SessionPlayback {
    /// Prepare and install a validated [`ProcessorMidiRouteTable`] on control
    /// before live callback rendering. Passing an empty or all-disabled table
    /// clears any active router.
    ///
    /// Rejects while transport is playing or if combining processor MIDI routes
    /// with the signal graph's audio routing creates a directed track cycle.
    pub fn install_processor_midi_routes_on_control(
        &mut self,
        table: &ProcessorMidiRouteTable,
    ) -> Result<(), SessionPlaybackError> {
        if self.clocks.playing {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let tracks = self.revision.arrangement().tracks();
        let signal_graph = self
            .compensation
            .as_ref()
            .map(|runtime| runtime.graph.as_ref());
        let state = ProcessorMidiState::prepare(table, tracks, signal_graph)?;
        if let Some(ref prepared) = state {
            for (index, runtime) in self.mutable_instruments.iter_mut().enumerate() {
                if prepared.is_destination_track(index)
                    && let Some(runtime) = runtime
                {
                    runtime.enable_source_live();
                }
            }
        }
        self.aux_routers.processor_midi_router = state;
        Ok(())
    }

    /// Number of currently held processor-routed notes targeting `destination_track`.
    pub fn processor_midi_held_note_count(&self, destination_track: TrackId) -> usize {
        self.aux_routers
            .processor_midi_router
            .as_deref()
            .map_or(0, |state| {
                state.router.held_note_count(destination_track.value())
            })
    }

    pub(super) fn has_pending_processor_midi_releases(&self) -> bool {
        self.aux_routers
            .processor_midi_router
            .as_deref()
            .is_some_and(ProcessorMidiState::has_pending_releases)
    }
}

#[cfg(test)]
mod tests;
