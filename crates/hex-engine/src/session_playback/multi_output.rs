//! Control-prepared, allocation-free wiring of [`MultiOutputRouter`] into live
//! [`SessionPlayback`] and offline export rendering.
//!
//! Captures discrete auxiliary stereo output buses (`bus_index >= 1`, plus any
//! redirected/deactivated bus 0) from multi-output hosted VST3 instruments via
//! [`ForeignProcessors::read_auxiliary_output`] and delivers them to their
//! designated Hex destinations (`Main`, `Track`, `Return`) with exact PDC
//! phase alignment, per-bus peak metering, and inactive/removed bus isolation.

use super::{
    MAX_TRACKS, OutputCaptureId, SessionPlayback, SessionPlaybackError, capture::CaptureSink,
};
use crate::Frame;
use crate::multi_output_routing::{
    MAX_MULTI_OUTPUT_BUSES, MultiOutputBusMeter, MultiOutputDestination, MultiOutputRouteTable,
    MultiOutputRouter,
};
use crate::signal_graph::{SignalGraph, TrackOutput};
use hex_lattice::{
    NativeInstrumentClock, StereoFrame,
    foreign::{
        ForeignModulationSamples, ForeignNote, ForeignOutputEvents, ForeignProcessorNode,
        ForeignProcessors,
    },
};
use hex_lattice_contract::{DeviceContractError, ForeignParameterPoint};
use hex_project::{ReturnId, TrackId};

const BITSET_WORDS: usize = MAX_TRACKS.div_ceil(64);
const MAX_BLOCK_FRAMES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedDestination {
    Main,
    Track {
        track_index: usize,
        track_id: TrackId,
    },
    Return {
        return_index: usize,
        return_id: ReturnId,
    },
}

/// Preallocated, callback-safe per-instrument multi-output routing slot.
pub(super) struct MultiOutputDeviceSlot {
    pub(super) track_index: usize,
    pub(super) device_id: u64,
    pub(super) generator_arrival_frames: u32,
    pub(super) router: MultiOutputRouter,
    pub(super) bus_scratch: Vec<[Frame; MAX_BLOCK_FRAMES]>,
    pub(super) staged_frames: usize,
    resolved_destinations: [Option<ResolvedDestination>; MAX_MULTI_OUTPUT_BUSES],
    bus0_carried_by_source_track: bool,
    suppress_source_track_bus0: bool,
    active_aux_mask: u32,
}

impl MultiOutputDeviceSlot {
    fn storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(self.router.storage_bytes()?)?
            .checked_add(
                self.bus_scratch
                    .capacity()
                    .checked_mul(std::mem::size_of::<[Frame; MAX_BLOCK_FRAMES]>())?,
            )
    }
}

/// Preallocated, callback-safe multi-output routing state owned by [`SessionPlayback`].
pub(super) struct MultiOutputState {
    pub(super) slots: Vec<MultiOutputDeviceSlot>,
    active_tracks: [u64; BITSET_WORDS],
    dest_buf: [Frame; MAX_BLOCK_FRAMES],
    send_buf: [Frame; MAX_BLOCK_FRAMES],
}

impl MultiOutputState {
    pub(super) fn prepare(
        table: &MultiOutputRouteTable,
        tracks: &[crate::Track],
        return_buses: &[crate::ReturnBus],
        signal_graph: Option<&SignalGraph>,
    ) -> Result<Option<Box<Self>>, SessionPlaybackError> {
        if table.routes().is_empty() {
            return Ok(None);
        }
        let mut slots = Vec::new();
        let mut active_tracks = [0_u64; BITSET_WORDS];

        let mut prev_device: Option<u64> = None;
        for route in table.routes() {
            if prev_device == Some(route.device_id) {
                continue;
            }
            prev_device = Some(route.device_id);
            let device_id = route.device_id;

            let Some(track_index) = tracks.iter().position(|track| {
                track
                    .foreign_instrument
                    .as_ref()
                    .is_some_and(|node| node.device_id == device_id)
            }) else {
                continue;
            };

            let (generator_arrival_frames, main_input_arrival, src_routes_to_main) =
                match signal_graph {
                    Some(graph) => {
                        let gen_arrival = graph
                            .tracks
                            .get(track_index)
                            .and_then(|t| t.generator)
                            .and_then(|node| graph.plan.nodes().get(node))
                            .map_or(0, |n| n.output_arrival_frames);
                        let main_in = graph.main_input_arrival();
                        let to_main = graph
                            .tracks
                            .get(track_index)
                            .is_some_and(|t| matches!(t.output, TrackOutput::Main { .. }));
                        (gen_arrival, main_in, to_main)
                    }
                    None => (0, 0, true),
                };

            let pdc_frames =
                usize::try_from(main_input_arrival.saturating_sub(generator_arrival_frames))
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?;

            let router = MultiOutputRouter::prepare(device_id, table, pdc_frames)
                .map_err(SessionPlaybackError::MultiOutputRouting)?;

            let mut resolved_destinations = [None; MAX_MULTI_OUTPUT_BUSES];
            let mut active_aux_mask = 0_u32;
            for (bus, slot_dest) in resolved_destinations.iter_mut().enumerate() {
                let Some(bus_route) = router.route_for_bus(bus as u16) else {
                    continue;
                };
                if !bus_route.active {
                    continue;
                }
                *slot_dest = match bus_route.destination {
                    MultiOutputDestination::Main => Some(ResolvedDestination::Main),
                    MultiOutputDestination::Track(target_id) => {
                        tracks.iter().enumerate().find_map(|(idx, track)| {
                            let id = track.canonical_track_id()?;
                            (id.value() == target_id).then_some(ResolvedDestination::Track {
                                track_index: idx,
                                track_id: id,
                            })
                        })
                    }
                    MultiOutputDestination::Return(target_id) => {
                        return_buses.iter().enumerate().find_map(|(idx, bus)| {
                            (bus.id.value() == target_id).then_some(ResolvedDestination::Return {
                                return_index: idx,
                                return_id: bus.id,
                            })
                        })
                    }
                };
                if bus >= 1 {
                    active_aux_mask |= 1_u32 << bus;
                }
            }

            let src_track_id = tracks[track_index].canonical_track_id().map(TrackId::value);
            let (bus0_carried_by_source_track, suppress_source_track_bus0) =
                match router.route_for_bus(0) {
                    None => (true, false),
                    Some(r) if !r.active => (false, true),
                    Some(r) => {
                        let carried = match r.destination {
                            MultiOutputDestination::Main => src_routes_to_main,
                            MultiOutputDestination::Track(id) => src_track_id == Some(id),
                            MultiOutputDestination::Return(_) => false,
                        };
                        (carried, !carried)
                    }
                };

            let required = router.required_bus_buffers();
            let mut bus_scratch = Vec::new();
            bus_scratch
                .try_reserve_exact(required)
                .map_err(|_| SessionPlaybackError::Allocation)?;
            bus_scratch.resize(required, [[0.0; 2]; MAX_BLOCK_FRAMES]);

            set_track_bit(&mut active_tracks, track_index);
            slots.push(MultiOutputDeviceSlot {
                track_index,
                device_id,
                generator_arrival_frames,
                router,
                bus_scratch,
                staged_frames: 0,
                resolved_destinations,
                bus0_carried_by_source_track,
                suppress_source_track_bus0,
                active_aux_mask,
            });
        }

        if slots.is_empty() {
            return Ok(None);
        }

        Ok(Some(Box::new(Self {
            slots,
            active_tracks,
            dest_buf: [[0.0; 2]; MAX_BLOCK_FRAMES],
            send_buf: [[0.0; 2]; MAX_BLOCK_FRAMES],
        })))
    }

    pub(super) fn begin_block(&mut self) {
        for slot in &mut self.slots {
            slot.router.begin_block();
            slot.staged_frames = 0;
        }
    }

    pub(super) fn begin_chunk(&mut self) {
        for slot in &mut self.slots {
            slot.staged_frames = 0;
        }
    }

    pub(super) fn commit_block(&mut self) {
        for slot in &mut self.slots {
            slot.router.commit_block();
            slot.staged_frames = 0;
        }
    }

    pub(super) fn rollback_block(&mut self) {
        for slot in &mut self.slots {
            slot.router.rollback_block();
            slot.staged_frames = 0;
        }
    }

    pub(super) fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.router.reset();
            slot.staged_frames = 0;
        }
    }

    #[inline]
    pub(super) fn is_source_track(&self, index: usize) -> bool {
        track_bit(&self.active_tracks, index)
    }

    pub(super) fn slot_for_track_mut(
        &mut self,
        index: usize,
    ) -> Option<&mut MultiOutputDeviceSlot> {
        self.slots.iter_mut().find(|slot| slot.track_index == index)
    }

    pub(super) fn meter(&self, device_id: u64, bus_index: u16) -> Option<MultiOutputBusMeter> {
        self.slots
            .iter()
            .find(|slot| slot.device_id == device_id)?
            .router
            .meter(bus_index)
    }

    pub(super) fn pdc_frames(&self, device_id: u64) -> Option<usize> {
        self.slots
            .iter()
            .find(|slot| slot.device_id == device_id)
            .map(|slot| slot.router.pdc_frames())
    }

    pub(super) fn storage_bytes(&self) -> Option<usize> {
        let mut total = std::mem::size_of::<Self>().checked_add(
            self.slots
                .capacity()
                .checked_mul(std::mem::size_of::<MultiOutputDeviceSlot>())?,
        )?;
        for slot in &self.slots {
            total = total.checked_add(slot.storage_bytes()?)?;
        }
        Some(total)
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

/// Zero-allocation [`ForeignProcessors`] wrapper that captures bus 0 and active
/// auxiliary stereo outputs (`bus_index >= 1`) immediately after a multi-output
/// instrument segment stages.
pub(super) struct MultiOutputForeign<'a> {
    pub(super) inner: &'a mut dyn ForeignProcessors,
    pub(super) slot: &'a mut MultiOutputDeviceSlot,
    pub(super) local_offset: usize,
    pub(super) chunk_len: usize,
}

impl MultiOutputForeign<'_> {
    fn capture_after_segment(
        &mut self,
        node: ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [StereoFrame],
    ) -> Result<(), DeviceContractError> {
        if node.device_id != self.slot.device_id {
            return Ok(());
        }
        let end = self
            .local_offset
            .checked_add(frames.len())
            .ok_or(DeviceContractError::RuntimeBudgetExceeded)?;
        if end > self.chunk_len || end > MAX_BLOCK_FRAMES {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        if let Some(bus0) = self.slot.bus_scratch.get_mut(0) {
            if node.bypassed {
                bus0[self.local_offset..end].fill([0.0; 2]);
            } else {
                bus0[self.local_offset..end].copy_from_slice(frames);
            }
        }
        if self.slot.suppress_source_track_bus0 {
            frames.fill([0.0; 2]);
        }
        let mut mask = self.slot.active_aux_mask;
        while mask != 0 {
            let bus = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(buf) = self.slot.bus_scratch.get_mut(bus) {
                let dst = &mut buf[self.local_offset..end];
                dst.fill([0.0; 2]);
                if !node.bypassed {
                    let present = self
                        .inner
                        .read_auxiliary_output(node, bus, frame_offset, dst)?;
                    if !present {
                        dst.fill([0.0; 2]);
                    }
                }
            }
        }
        self.slot.staged_frames = self.slot.staged_frames.max(end);
        Ok(())
    }
}

impl ForeignProcessors for MultiOutputForeign<'_> {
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
        self.capture_after_segment(node, frame_offset, frames)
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
        self.capture_after_segment(node, frame_offset, frames)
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
        self.capture_after_segment(node, frame_offset, frames)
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
        self.capture_after_segment(node, frame_offset, frames)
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
        self.capture_after_segment(node, frame_offset, frames)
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
        self.capture_after_segment(node, frame_offset, frames)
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

#[inline]
fn apply_static_return_mix(buf: &mut [Frame], bus: &crate::ReturnBus) {
    if let Some(matrix) = bus.matrix {
        for frame in buf.iter_mut() {
            *frame = matrix.apply(*frame);
        }
    }
    if bus.muted {
        buf.fill([0.0; 2]);
    } else {
        for frame in buf.iter_mut() {
            frame[0] *= bus.gain;
            frame[1] *= bus.gain;
        }
    }
}

#[inline]
fn add_frames(dst: &mut [Frame], src: &[Frame]) {
    for (out, &sample) in dst.iter_mut().zip(src.iter()) {
        out[0] += sample[0];
        out[1] += sample[1];
    }
}

impl SessionPlayback {
    /// Prepare and install a validated [`MultiOutputRouteTable`] on control
    /// before live or offline callback rendering. Passing an empty table clears
    /// any active multi-output router.
    ///
    /// Per-instrument PDC alignment delays are derived automatically from the
    /// prepared signal graph's Main arrival minus the instrument generator's
    /// latency so all routed buses land phase-aligned with Bus 0 and parallel
    /// tracks. Rejects while transport is playing.
    pub fn install_multi_output_routes_on_control(
        &mut self,
        table: &MultiOutputRouteTable,
    ) -> Result<(), SessionPlaybackError> {
        if self.clocks.playing {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let tracks = self.revision.arrangement().tracks();
        let return_buses = self.revision.arrangement().return_buses();
        let signal_graph = self
            .compensation
            .as_ref()
            .map(|runtime| runtime.graph.as_ref());
        self.aux_routers.multi_output_router =
            MultiOutputState::prepare(table, tracks, return_buses, signal_graph)?;
        Ok(())
    }

    /// Project canonical `hex_project::Project::device_output_routes()` against
    /// each hosted instrument's active bus inventory and install it on control.
    pub fn install_project_multi_output_routes_on_control(
        &mut self,
        project: &hex_project::Project,
        active_inventory: &[(u64, &[u16])],
    ) -> Result<(), SessionPlaybackError> {
        let table = MultiOutputRouteTable::from_project(project, active_inventory)
            .map_err(SessionPlaybackError::MultiOutputRouting)?;
        self.install_multi_output_routes_on_control(&table)
    }

    /// Latest committed peak stereo meter for `(device_id, bus_index)`.
    pub fn multi_output_bus_meter(
        &self,
        device_id: u64,
        bus_index: u16,
    ) -> Option<MultiOutputBusMeter> {
        self.aux_routers
            .multi_output_router
            .as_deref()?
            .meter(device_id, bus_index)
    }

    /// Control-computed PDC alignment delay (in frames) applied to routed
    /// auxiliary buses of `device_id`.
    pub fn multi_output_pdc_frames(&self, device_id: u64) -> Option<usize> {
        self.aux_routers
            .multi_output_router
            .as_deref()?
            .pdc_frames(device_id)
    }

    /// Route all staged multi-output instrument buses for the current chunk of
    /// `count` frames into `output` (Main input before `main_chain`) and
    /// `capture` (`OutputCapture` / `MeterCapture` / `ProjectOutputTap`) with
    /// zero callback heap allocations.
    pub(super) fn flush_multi_output_routes(
        &mut self,
        count: usize,
        frame_offset: usize,
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
        check_preroll_stamps: bool,
    ) -> Result<(), SessionPlaybackError> {
        let Some(mut state) = self.aux_routers.multi_output_router.take() else {
            return Ok(());
        };
        let result = self.flush_multi_output_routes_inner(
            &mut state,
            count,
            frame_offset,
            output,
            capture,
            check_preroll_stamps,
        );
        self.aux_routers.multi_output_router = Some(state);
        result
    }

    fn flush_multi_output_routes_inner(
        &self,
        state: &mut MultiOutputState,
        count: usize,
        frame_offset: usize,
        output: &mut [Frame],
        capture: &mut Option<&mut dyn CaptureSink>,
        check_preroll_stamps: bool,
    ) -> Result<(), SessionPlaybackError> {
        if count == 0 || count > MAX_BLOCK_FRAMES || output.len() < count {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        let tracks = self.revision.arrangement().tracks();
        let return_buses = self.revision.arrangement().return_buses();
        let compensation = self.compensation.as_ref();

        let MultiOutputState {
            slots,
            dest_buf,
            send_buf,
            ..
        } = state;

        let mut delivery_error: Option<SessionPlaybackError> = None;

        for slot in slots.iter_mut() {
            let required = slot.router.required_bus_buffers();
            let preroll_muted = check_preroll_stamps
                && compensation.is_some_and(|comp| {
                    comp.delays
                        .stamp_at_delay(slot.generator_arrival_frames)
                        .is_none()
                });
            if preroll_muted {
                for buf in &mut slot.bus_scratch[..required] {
                    buf[..count].fill([0.0; 2]);
                }
            } else if slot.staged_frames < count {
                for buf in &mut slot.bus_scratch[..required] {
                    buf[slot.staged_frames..count].fill([0.0; 2]);
                }
            }

            let mut slices: [&mut [Frame]; MAX_MULTI_OUTPUT_BUSES] = Default::default();
            for (dst_slice, buf) in slices.iter_mut().zip(slot.bus_scratch.iter_mut()) {
                *dst_slice = &mut buf[..count];
            }

            let carried_bus0 = slot.bus0_carried_by_source_track;
            let resolved = &slot.resolved_destinations;
            let route_res = slot.router.route_block_indexed(
                &mut slices[..required],
                count,
                |bus_index, _destination, pcm| {
                    if delivery_error.is_some() {
                        return;
                    }
                    if bus_index == 0 && carried_bus0 {
                        return;
                    }
                    let Some(target) = resolved.get(usize::from(bus_index)).copied().flatten()
                    else {
                        return;
                    };
                    match target {
                        ResolvedDestination::Main => {
                            add_frames(&mut output[..count], pcm);
                        }
                        ResolvedDestination::Return {
                            return_index,
                            return_id,
                        } => {
                            let Some(bus) = return_buses.get(return_index) else {
                                return;
                            };
                            let buf = &mut dest_buf[..count];
                            buf.copy_from_slice(pcm);
                            apply_static_return_mix(buf, bus);
                            if let Some(sink) = capture.as_mut()
                                && let Err(err) =
                                    sink.add(OutputCaptureId::Return(return_id), frame_offset, buf)
                            {
                                delivery_error = Some(err);
                                return;
                            }
                            add_frames(&mut output[..count], buf);
                        }
                        ResolvedDestination::Track {
                            track_index,
                            track_id,
                        } => {
                            let Some(track) = tracks.get(track_index) else {
                                return;
                            };
                            let Some(fader) = self.scratch.track_faders.get(track_index) else {
                                return;
                            };
                            let buf = &mut dest_buf[..count];
                            buf.copy_from_slice(pcm);
                            track
                                .mix()
                                .with_channel_gain(fader.current())
                                .apply_block(buf);
                            if let Some(sink) = capture.as_mut()
                                && let Err(err) =
                                    sink.add(OutputCaptureId::Track(track_id), frame_offset, buf)
                            {
                                delivery_error = Some(err);
                                return;
                            }
                            if let Some(comp) = compensation
                                && let Some(plan_track) = comp.graph.tracks.get(track_index)
                            {
                                for send in &plan_track.sends {
                                    let Some(bus) = return_buses.get(send.target) else {
                                        continue;
                                    };
                                    let sbuf = &mut send_buf[..count];
                                    for (dst, &src) in sbuf.iter_mut().zip(buf.iter()) {
                                        *dst = [src[0] * send.gain, src[1] * send.gain];
                                    }
                                    apply_static_return_mix(sbuf, bus);
                                    if let Some(sink) = capture.as_mut()
                                        && let Err(err) = sink.add(
                                            OutputCaptureId::Return(bus.id),
                                            frame_offset,
                                            sbuf,
                                        )
                                    {
                                        delivery_error = Some(err);
                                        return;
                                    }
                                    add_frames(&mut output[..count], sbuf);
                                }
                                let mut current_idx = track_index;
                                for _ in 0..=MAX_TRACKS {
                                    let Some(cur_plan) = comp.graph.tracks.get(current_idx) else {
                                        break;
                                    };
                                    match cur_plan.output {
                                        TrackOutput::Main { .. } => {
                                            add_frames(&mut output[..count], buf);
                                            break;
                                        }
                                        TrackOutput::SendsOnly => break,
                                        TrackOutput::Return { target, .. } => {
                                            if let Some(bus) = return_buses.get(target) {
                                                apply_static_return_mix(buf, bus);
                                                if let Some(sink) = capture.as_mut()
                                                    && let Err(err) = sink.add(
                                                        OutputCaptureId::Return(bus.id),
                                                        frame_offset,
                                                        buf,
                                                    )
                                                {
                                                    delivery_error = Some(err);
                                                }
                                                add_frames(&mut output[..count], buf);
                                            }
                                            break;
                                        }
                                        TrackOutput::Group { target, .. }
                                        | TrackOutput::Track { target, .. } => {
                                            let Some(parent_track) = tracks.get(target) else {
                                                break;
                                            };
                                            let Some(parent_fader) =
                                                self.scratch.track_faders.get(target)
                                            else {
                                                break;
                                            };
                                            parent_track
                                                .mix()
                                                .with_channel_gain(parent_fader.current())
                                                .apply_block(buf);
                                            if let Some(parent_id) =
                                                parent_track.canonical_track_id()
                                                && let Some(sink) = capture.as_mut()
                                                && let Err(err) = sink.add(
                                                    OutputCaptureId::Track(parent_id),
                                                    frame_offset,
                                                    buf,
                                                )
                                            {
                                                delivery_error = Some(err);
                                                return;
                                            }
                                            current_idx = target;
                                        }
                                    }
                                }
                            } else {
                                add_frames(&mut output[..count], buf);
                            }
                        }
                    }
                },
            );
            slot.staged_frames = 0;
            if let Err(err) = route_res {
                return Err(SessionPlaybackError::MultiOutputRouting(err));
            }
            if let Some(err) = delivery_error {
                return Err(err);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
