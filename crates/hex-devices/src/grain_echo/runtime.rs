use super::{
    COUNT,
    dsp::Voice,
    settings::{BINDINGS, Settings},
};
use crate::{parameter_binding::Controls, transactional_ring::TransactionalRing};
use hex_lattice::{
    DeviceResources, NativeInstrumentClock, NativeParameterAutomation, OwnedProcessorRuntime,
    StereoFrame,
};
use hex_lattice_contract::{DeviceContractError as Error, ParameterId};
use std::any::Any;

#[derive(Clone, Copy)]
struct State {
    controls: Controls<Settings, COUNT>,
    voice: Voice,
}

pub struct GrainEchoRuntime {
    rate: u32,
    ring: TransactionalRing<StereoFrame>,
    committed: State,
    pending: State,
    open: bool,
}

impl GrainEchoRuntime {
    pub(super) fn new(
        settings: Settings,
        rate: u32,
        admitted: [bool; COUNT],
        len: usize,
    ) -> Result<Self, Error> {
        let state = State {
            controls: Controls::new(settings, admitted),
            voice: Voice::new(settings),
        };
        Ok(Self {
            rate,
            ring: TransactionalRing::try_new(len, [0.; 2])?,
            committed: state,
            pending: state,
            open: false,
        })
    }

    /// The engine charges the inline owner and both preallocated histories.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((size_of::<Self>(), self.ring.storage_bytes()?))
    }

    fn process(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        bypassed: bool,
    ) {
        if !self.open {
            self.begin_block();
        }
        let settings = self.pending.controls.base();
        for (i, frame) in frames.iter_mut().enumerate() {
            let output =
                self.pending
                    .voice
                    .process(&mut self.ring, *frame, settings, self.rate, clock, i);
            if !bypassed {
                *frame = output;
            }
        }
    }

    fn process_automation(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), Error> {
        if !self.open {
            self.begin_block();
        }
        let controls = &mut self.pending.controls;
        let mut resolved = controls.resolve_block(&BINDINGS, values, frames.len())?;
        for (i, frame) in frames.iter_mut().enumerate() {
            if (i == 0 || !resolved.is_constant_block())
                && let Some(next) = controls.sample(&BINDINGS, &mut resolved, values, i)?
            {
                controls.install(next);
            }
            let output = self.pending.voice.process(
                &mut self.ring,
                *frame,
                controls.effective(),
                self.rate,
                clock,
                i,
            );
            if !bypassed {
                *frame = output;
            }
        }
        Ok(())
    }

    fn inherit_voice(&mut self, source: State) {
        self.committed.voice = source.voice;
        self.committed.controls.inherit(&source.controls);
        self.pending = self.committed;
        self.ring.reset_tracking(self.committed.voice.next);
    }
}

impl OwnedProcessorRuntime for GrainEchoRuntime {
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.committed.controls.supports(&BINDINGS, id)
    }
    crate::parameter_binding::delegate_automated_block_processing!(with_clock process_automation);

    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [a, b]) = self.control_storage()?;
        inline.checked_add(a)?.checked_add(b)
    }
    fn begin_block(&mut self) {
        if self.open {
            self.rollback_block();
        }
        self.ring.begin_block(self.committed.voice.next);
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
        self.process(frames, None, false);
    }
    fn process_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, clock, false);
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        _: &dyn DeviceResources,
    ) {
        self.process(frames, clock, true);
    }
    fn commit_block(&mut self) {
        if self.open {
            self.ring.commit();
            self.committed = self.pending;
            self.open = false;
        }
    }
    fn rollback_block(&mut self) {
        if self.open {
            self.ring.rollback();
            self.pending = self.committed;
            self.open = false;
        }
    }
    fn reset(&mut self) {
        self.committed.controls.reset();
        self.committed.voice = Voice::new(self.committed.controls.base());
        self.pending = self.committed;
        self.ring.reset_tracking(0);
        self.open = false;
    }
    fn committed_is_quiescent(&self) -> bool {
        self.committed.voice.valid == 0
    }
    fn speculative_is_quiescent(&self) -> bool {
        self.pending.voice.valid == 0
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any()
            .downcast_ref::<Self>()
            .is_some_and(|old| !self.open && !old.open && self.rate == old.rate)
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if self.can_inherit_from(old)
            && let Some(old) = old.as_any().downcast_ref::<Self>()
        {
            let voice = old.committed.voice;
            let len = old.ring.len();
            let start = (voice.next + len - voice.valid) % len;
            self.ring
                .copy_committed_range_from(&old.ring, start, voice.valid);
            self.inherit_voice(old.committed);
        }
    }
    fn transfer_history_from(&mut self, old: &mut dyn OwnedProcessorRuntime) {
        if self.can_inherit_from(old)
            && let Some(old) = old.as_any_mut().and_then(|v| v.downcast_mut::<Self>())
        {
            self.ring.swap_buffers(&mut old.ring);
            self.inherit_voice(old.committed);
            old.reset();
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}
