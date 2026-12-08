//! Bounded ownership and rendering for residual output from Return and Main chains.
use super::{Frame, MAX_FINITE_EFFECT_TAIL_SECONDS, SessionPlaybackError};
use crate::ReturnBus;
use hex_lattice::{NativeRuntimeChain, OutputTail, PreparedRuntimeInstance, StereoMatrix};
use hex_project::{MAX_RETURN_TRACKS, ReturnId};
use std::fmt;

mod plan;
pub(super) use plan::{MainTailPreflightContext, ReturnTailBudget, ReturnTailPreflightContext};

pub(super) const RETURN_EFFECT_TAIL_CAPACITY: usize = 64;

#[derive(Clone, Copy, Debug)]
enum TailDestination {
    Return(ReturnId),
    Main {
        suffix_start: usize,
        input_arrival: u32,
    },
}

/// Delayed stage clocks read either the already-pushed current stamp or an
/// upcoming window before it advances the retained history.
pub(super) enum MainTailClock<'a> {
    Timeline(&'a dyn hex_lattice::NativeInstrumentClock),
    Current(&'a crate::signal_graph::SignalRuntime),
    Window(
        &'a crate::signal_graph::SignalRuntime,
        crate::compensation::IncomingStamps<'a>,
    ),
}

impl<'a> MainTailClock<'a> {
    pub(super) fn current(
        runtime: Option<&'a crate::signal_graph::SignalRuntime>,
        clock: &'a dyn hex_lattice::NativeInstrumentClock,
    ) -> Self {
        runtime.map_or(Self::Timeline(clock), Self::Current)
    }
}

pub(super) struct ReturnEffectTail {
    pub(super) chain: NativeRuntimeChain,
    destination: TailDestination,
    matrix: Option<StereoMatrix>,
    gain: f32,
    muted: bool,
    pub(super) output_active: bool,
    output_scratch: bool,
}

impl fmt::Debug for ReturnEffectTail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReturnEffectTail")
            .field("destination", &self.destination)
            .field("output_active", &self.output_active)
            .finish_non_exhaustive()
    }
}

impl ReturnEffectTail {
    fn active_start(&self) -> usize {
        match self.destination {
            TailDestination::Return(_) => 0,
            TailDestination::Main { suffix_start, .. } => suffix_start,
        }
    }
    pub(super) fn return_id(&self) -> Option<ReturnId> {
        match self.destination {
            TailDestination::Return(id) => Some(id),
            TailDestination::Main { .. } => None,
        }
    }

    pub(super) fn new(mut chain: NativeRuntimeChain, bus: &ReturnBus) -> Self {
        chain.begin_output_tail();
        Self {
            chain,
            destination: TailDestination::Return(bus.id),
            matrix: bus.matrix,
            gain: bus.gain,
            muted: bus.muted,
            output_active: true,
            output_scratch: true,
        }
    }
}

pub(super) struct ReturnEffectTailBank {
    slots: Vec<Option<ReturnEffectTail>>,
    scratch: [Frame; 256],
}

impl ReturnEffectTailBank {
    pub(super) fn visit_empty_candidate_storage<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        let Self { slots, scratch: _ } = self;
        if slots.iter().any(Option::is_some) {
            return Err(crate::AudioStorageError::UnsupportedGraph);
        }
        ledger.vec(slots)
    }
    pub(super) fn new() -> Result<Self, SessionPlaybackError> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(RETURN_EFFECT_TAIL_CAPACITY)
            .map_err(|_| SessionPlaybackError::Allocation)?;
        if slots.capacity() > RETURN_EFFECT_TAIL_CAPACITY {
            return Err(SessionPlaybackError::ReleaseBankFull);
        }
        slots.resize_with(RETURN_EFFECT_TAIL_CAPACITY, || None);
        Ok(Self {
            slots,
            scratch: [[0.0; 2]; 256],
        })
    }

    pub(super) fn slots(&self) -> &[Option<ReturnEffectTail>] {
        &self.slots
    }

    #[cfg(test)]
    pub(super) fn slots_mut(&mut self) -> &mut [Option<ReturnEffectTail>] {
        &mut self.slots
    }

    pub(super) fn begin_block(&mut self) {
        for tail in self.slots.iter_mut().flatten() {
            if tail.output_active {
                tail.chain.begin_block();
            }
            tail.output_scratch = tail.output_active;
        }
    }

    pub(super) fn rollback_block(&mut self) {
        for tail in self.slots.iter_mut().flatten() {
            tail.chain.rollback_block();
            tail.output_scratch = tail.output_active;
        }
    }

    pub(super) fn commit_block(&mut self) {
        for tail in self.slots.iter_mut().flatten() {
            if tail.output_active || tail.output_scratch {
                tail.chain.commit_block();
            }
            tail.output_active = tail.output_scratch;
        }
    }

    pub(super) fn reset(&mut self) {
        for tail in self.slots.iter_mut().flatten() {
            tail.chain.reset();
            tail.output_active = false;
            tail.output_scratch = false;
        }
    }

    pub(super) fn cancel_all_processor_auditions(&mut self) {
        for tail in self.slots.iter_mut().flatten() {
            tail.chain.cancel_all_processor_auditions();
        }
    }

    /// Render each active old bus exactly once, with zero input, into Main.
    /// The caller invokes this once after current Return processing and before
    /// the current master mix. The reusable chain owns all callback state.
    /// `output.len()` is bounded to 256 by `render_route_chunk`.
    pub(super) fn render_chunk(
        &mut self,
        output: &mut [Frame],
        frame_offset: usize,
        capture: &mut Option<&mut dyn super::capture::CaptureSink>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let (slots, scratch) = (&mut self.slots, &mut self.scratch);
        for tail in slots.iter_mut().flatten() {
            let TailDestination::Return(return_id) = tail.destination else {
                continue;
            };
            if !tail.output_scratch {
                continue;
            }
            let frames = &mut scratch[..output.len()];
            frames.fill([0.0; 2]);
            tail.chain
                .process_range_with_foreign(
                    0..tail.chain.len(),
                    frames,
                    frame_offset,
                    None,
                    None,
                    foreign,
                )
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            tail.output_scratch = !tail
                .chain
                .speculative_range_is_quiescent(0..tail.chain.len());
            if let Some(matrix) = tail.matrix {
                matrix.apply_block(frames);
            }
            if !tail.muted {
                for (destination, source) in output.iter_mut().zip(frames.iter()) {
                    destination[0] += source[0] * tail.gain;
                    destination[1] += source[1] * tail.gain;
                }
            }
            if let Some(capture) = capture.as_mut() {
                for frame in frames.iter_mut() {
                    *frame = if tail.muted {
                        [0.0; 2]
                    } else {
                        [frame[0] * tail.gain, frame[1] * tail.gain]
                    };
                }
                capture.add(
                    super::OutputCaptureId::Return(return_id),
                    frame_offset,
                    frames,
                )?;
            }
        }
        Ok(())
    }

    /// The same shared bank owns post-Main tails, but they never enter Return
    /// captures or current Main. Its callers have already bounded chunk length.
    pub(super) fn render_main_chunk(
        &mut self,
        output: &mut [Frame],
        clocks: MainTailClock<'_>,
        frame_offset: usize,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let (slots, scratch) = (&mut self.slots, &mut self.scratch);
        for tail in slots.iter_mut().flatten() {
            let TailDestination::Main {
                suffix_start,
                input_arrival,
            } = tail.destination
            else {
                continue;
            };
            if !tail.output_scratch {
                continue;
            }
            let frames = &mut scratch[..output.len()];
            frames.fill([0.0; 2]);
            let mut arrival = input_arrival;
            for entry in suffix_start..tail.chain.len() {
                let output_arrival = arrival
                    .checked_add(
                        tail.chain
                            .algorithmic_latency_frames_for_entry(entry)
                            .map_err(|_| SessionPlaybackError::DeviceRuntime)?
                            .ok_or(SessionPlaybackError::DeviceRuntime)?,
                    )
                    .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                let mut process =
                    |input: &dyn hex_lattice::NativeInstrumentClock,
                     output: Option<&dyn hex_lattice::NativeInstrumentClock>| {
                        tail.chain.process_range_with_foreign(
                            entry..entry + 1,
                            frames,
                            frame_offset,
                            Some(input),
                            output,
                            foreign,
                        )
                    };
                match clocks {
                    MainTailClock::Current(runtime) => {
                        if output.len() != 1 {
                            return Err(SessionPlaybackError::DeviceRuntime);
                        }
                        let in_stamp = runtime.delays.stamp_at_delay(arrival);
                        let out_stamp = if output_arrival == arrival {
                            in_stamp
                        } else {
                            runtime.delays.stamp_at_delay(output_arrival)
                        };
                        let in_clock = crate::signal_graph::OriginClock(in_stamp.as_ref());
                        let out_clock = crate::signal_graph::OriginClock(out_stamp.as_ref());
                        process(&in_clock, Some(&out_clock))
                    }
                    MainTailClock::Window(runtime, stamps) => {
                        let in_origin = crate::compensation::OriginWindow::from_incoming(
                            &runtime.delays,
                            stamps,
                            arrival,
                            None,
                        );
                        let out_origin = crate::compensation::OriginWindow::from_incoming(
                            &runtime.delays,
                            stamps,
                            output_arrival,
                            None,
                        );
                        let count = frames.len();
                        let mut sub_start = 0usize;
                        let mut res = Ok(());
                        while sub_start < count {
                            let sub_end = crate::compensation::OriginWindow::next_clock_subrun_end(
                                &in_origin,
                                &out_origin,
                                sub_start,
                                count,
                            );
                            let sub_in = in_origin.subwindow(sub_start);
                            let sub_out = out_origin.subwindow(sub_start);
                            res = tail.chain.process_range_with_foreign(
                                entry..entry + 1,
                                &mut frames[sub_start..sub_end],
                                frame_offset + sub_start,
                                Some(&sub_in),
                                Some(&sub_out),
                                foreign,
                            );
                            if res.is_err() {
                                break;
                            }
                            sub_start = sub_end;
                        }
                        res
                    }
                    MainTailClock::Timeline(clock) => {
                        if arrival != 0 {
                            return Err(SessionPlaybackError::DeviceRuntime);
                        }
                        process(clock, (output_arrival == 0).then_some(clock))
                    }
                }
                .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
                arrival = output_arrival;
            }
            tail.output_scratch = !tail
                .chain
                .speculative_range_is_quiescent(suffix_start..tail.chain.len());
            for (to, from) in output.iter_mut().zip(frames) {
                to[0] += from[0];
                to[1] += from[1];
            }
        }
        Ok(())
    }

    pub(super) fn accounted_storage_bytes(&self) -> Option<usize> {
        let Self { slots, scratch: _ } = self;
        let mut bytes = std::mem::size_of::<Self>().checked_add(
            slots
                .capacity()
                .checked_mul(std::mem::size_of::<Option<ReturnEffectTail>>())?,
        )?;
        for tail in slots.iter().flatten() {
            let ReturnEffectTail {
                chain,
                destination: _,
                matrix: _,
                gain: _,
                muted: _,
                output_active: _,
                output_scratch: _,
            } = tail;
            bytes = bytes.checked_add(chain.accounted_storage_bytes()?)?;
        }
        Some(bytes)
    }

    pub(super) fn preflight_storage_bytes() -> Option<usize> {
        std::mem::size_of::<Self>().checked_add(
            RETURN_EFFECT_TAIL_CAPACITY
                .checked_mul(std::mem::size_of::<Option<ReturnEffectTail>>())?,
        )
    }
}

/// Publication policy for residual output made obsolete by a device edit.
/// Already retained owners and clip releases follow their own handoff proof.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DeviceEditTailPolicy {
    Preserve,
    RequireConfirmation,
    Cut,
    FadedNative(hex_lattice::ProcessorInstanceIdentity),
    FadedReturn(ReturnId),
    PoweredOffReturn(hex_lattice::ProcessorInstanceIdentity),
}

impl DeviceEditTailPolicy {
    /// A changed topology has a different ordered set of stable device IDs.
    /// State-only edits still use the ordinary tail and continuation proofs.
    pub(super) fn for_chain(
        self,
        old: &[PreparedRuntimeInstance],
        new: &[PreparedRuntimeInstance],
    ) -> Self {
        let policy = match self {
            Self::FadedNative(identity) => {
                let matches = |entry: &PreparedRuntimeInstance| {
                    entry.owner == identity.owner() && entry.device_id == identity.device_id()
                };
                if old.iter().any(matches) && !new.iter().any(matches) {
                    Self::Cut
                } else {
                    Self::RequireConfirmation
                }
            }
            Self::FadedReturn(_) | Self::PoweredOffReturn(_) => Self::RequireConfirmation,
            _ => self,
        };
        if policy != Self::Preserve
            && old
                .iter()
                .map(|device| device.device_id)
                .ne(new.iter().map(|device| device.device_id))
        {
            policy
        } else {
            Self::Preserve
        }
    }

    pub(super) fn cut_obsolete_tail(self) -> Result<bool, SessionPlaybackError> {
        match self {
            Self::Preserve => Ok(false),
            Self::RequireConfirmation
            | Self::FadedNative(_)
            | Self::FadedReturn(_)
            | Self::PoweredOffReturn(_) => Err(SessionPlaybackError::DeviceInsertNeedsConfirmation),
            Self::Cut => Ok(true),
        }
    }
}

/// A fully preflighted transfer plan. Its bounded indices and transition
/// choices move history without allocating or dropping the previous chain.
pub(super) struct ReturnEffectTailPlan {
    carry: [Option<(usize, usize)>; RETURN_EFFECT_TAIL_CAPACITY],
    capture: [Option<(usize, usize)>; MAX_RETURN_TRACKS],
    bus_history: [ReturnBusHistory; MAX_RETURN_TRACKS],
    main_capture: Option<(usize, usize, u32)>,
    // A completed suffix needs no old DSP history and no retained tail owner.
    main_quiet_suffix: Option<usize>,
    // A cut suffix retires its old foreign bindings with the donor graph.
    main_cut_suffix: Option<usize>,
    main_insert_transition: Option<hex_lattice::NativeInsertTransition>,
}

#[derive(Clone, Copy)]
enum ReturnBusHistory {
    Fresh,
    Inherit,
    InheritExcluding(usize),
    SmoothInsert(hex_lattice::NativeInsertTransition),
}

impl ReturnEffectTailPlan {
    pub(super) fn empty() -> Self {
        Self {
            carry: [None; RETURN_EFFECT_TAIL_CAPACITY],
            capture: [None; MAX_RETURN_TRACKS],
            bus_history: [ReturnBusHistory::Fresh; MAX_RETURN_TRACKS],
            main_capture: None,
            main_quiet_suffix: None,
            main_cut_suffix: None,
            main_insert_transition: None,
        }
    }

    pub(super) fn reset(&mut self) {
        self.carry.fill(None);
        self.capture.fill(None);
        self.bus_history.fill(ReturnBusHistory::Fresh);
        self.main_capture = None;
        self.main_quiet_suffix = None;
        self.main_cut_suffix = None;
        self.main_insert_transition = None;
    }

    /// Only live Main suffixes need the donor's extended content-origin clock.
    /// Inactive chains stay with the returning donor rather than extending its
    /// constructor's resource custody into another zero-latency revision.
    pub(super) fn requires_main_clock(
        &self,
        old: &ReturnEffectTailBank,
    ) -> Result<bool, SessionPlaybackError> {
        if self.main_capture.is_some() {
            return Ok(true);
        }
        for (source, _) in self.carry.iter().flatten() {
            let tail = old
                .slots
                .get(*source)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            if matches!(tail.destination, TailDestination::Main { .. }) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn plan_candidate_origins(
        &self,
        groups: &mut crate::audio_candidate::groups::Transfer<'_>,
        old: &ReturnEffectTailBank,
        returns: &[NativeRuntimeChain],
        main: &NativeRuntimeChain,
    ) -> Result<(), SessionPlaybackError> {
        use crate::audio_candidate::groups::Location as L;
        for (source, target) in self.carry.iter().flatten().copied() {
            let tail = old
                .slots
                .get(source)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            groups.plan(L::ReturnTail(source), L::ReturnTail(target), &tail.chain)?;
        }
        for (source, target) in self.capture.iter().flatten().copied() {
            let chain = returns
                .get(source)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            groups.plan(L::ReturnChain(source), L::ReturnTail(target), chain)?;
        }
        if let Some((target, _, _)) = self.main_capture {
            groups.plan(L::MainChain, L::ReturnTail(target), main)?;
        }
        Ok(())
    }
    /// Check only the ranges this plan will actually render. An inactive
    /// retained prefix still owns backing, but must not reserve its endpoint
    /// against the current chain. This is refusal-only, never source admission.
    pub(super) fn validate_retained_foreign_sources(
        &self,
        old: &ReturnEffectTailBank,
        returns: &[NativeRuntimeChain],
        main: &NativeRuntimeChain,
        mut validate: impl FnMut(&NativeRuntimeChain, usize) -> Result<(), SessionPlaybackError>,
    ) -> Result<(), SessionPlaybackError> {
        for (source, _) in self.carry.iter().flatten() {
            let tail = old
                .slots
                .get(*source)
                .and_then(Option::as_ref)
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            validate(&tail.chain, tail.active_start())?;
        }
        for (source, _) in self.capture.iter().flatten() {
            validate(
                returns
                    .get(*source)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?,
                0,
            )?;
        }
        if let Some((_, start, _)) = self.main_capture {
            validate(main, start)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
