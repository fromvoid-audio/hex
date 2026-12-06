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

mod flush;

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

#[cfg(test)]
mod tests;
