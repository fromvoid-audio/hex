//! Structural limiter phase state and `OwnedProcessorRuntime` implementation.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Stable,
    Warming(u32),
    Fading(u32),
}
pub(super) struct State {
    controls: Controls<Settings, COUNT>,
    branches: [Branch; 2],
    pub(super) layouts: [Layout; 2],
    pub(super) active: usize,
    pub(super) phase: Phase,
    pending: Option<Layout>,
    pristine: bool,
    meter: DynamicsMeter,
}
impl State {
    pub(super) fn new(p: &PreparedStructuralLimiter) -> Result<Self, Error> {
        Ok(Self {
            controls: Controls::new(p.settings, p.admitted),
            branches: [Branch::new(p)?, Branch::new(p)?],
            layouts: [p.base; 2],
            active: 0,
            phase: Phase::Stable,
            pending: None,
            pristine: true,
            meter: DynamicsMeter::default(),
        })
    }
    fn begin_block(&mut self) {
        self.branches[0].begin_block();
        self.branches[1].begin_block();
        self.meter = DynamicsMeter::default();
    }
    fn commit_from(&mut self, scratch: &mut Self, p: &PreparedStructuralLimiter) {
        self.controls = scratch.controls;
        self.layouts = scratch.layouts;
        self.active = scratch.active;
        self.phase = scratch.phase;
        self.pending = scratch.pending;
        self.pristine = scratch.pristine;
        self.meter = scratch.meter;
        for i in 0..2 {
            self.branches[i].commit_from(&mut scratch.branches[i], p, scratch.layouts[i]);
        }
    }
    fn rollback_from(&mut self, committed: &Self, p: &PreparedStructuralLimiter) {
        for i in 0..2 {
            // If a layout reset changed `self.layouts[i]` mid-block, `dirty_full`
            // is already set on both history and padding so `committed.layouts[i]`
            // safely restores the entire committed branch storage.
            self.branches[i].rollback_from(&committed.branches[i], p, committed.layouts[i]);
        }
        self.controls = committed.controls;
        self.layouts = committed.layouts;
        self.active = committed.active;
        self.phase = committed.phase;
        self.pending = committed.pending;
        self.pristine = committed.pristine;
        self.meter = committed.meter;
    }
    fn copy_from(&mut self, old: &Self) {
        self.controls = old.controls;
        self.layouts = old.layouts;
        self.active = old.active;
        self.phase = old.phase;
        self.pending = old.pending;
        self.pristine = old.pristine;
        self.meter = old.meter;
        self.branches[0].copy_from(&old.branches[0]);
        self.branches[1].copy_from(&old.branches[1]);
    }
    fn start(&mut self, p: &PreparedStructuralLimiter, layout: Layout, settings: Settings) {
        let next = 1 - self.active;
        let gain = self.branches[self.active].history.gain;
        let output = self.branches[self.active].history.output;
        self.branches[next].reset(p, layout, settings, gain, output);
        self.layouts[next] = layout;
        self.phase = Phase::Warming(p.latency);
    }
    fn targets(
        &mut self,
        p: &PreparedStructuralLimiter,
        settings: Settings,
        layout: Layout,
        scalars_changed: bool,
    ) {
        if scalars_changed {
            let parameters = p.parameters(self.layouts[self.active], settings);
            self.branches[self.active].touched = true;
            self.branches[self.active].history.parameters = parameters;
            if self.phase != Phase::Stable {
                let next = 1 - self.active;
                // Rate and value controls are shared; each branch projects its
                // own mode ceiling and routing link without repeating exp/pow.
                let mut branch_settings = settings;
                branch_settings.0[5..8]
                    .copy_from_slice(&p.config(self.layouts[next]).settings.0[5..8]);
                let parameters = parameters.for_layout(branch_settings);
                self.branches[next].touched = true;
                self.branches[next].history.parameters = parameters;
            }
        }
        if self.pristine {
            if layout != self.layouts[self.active] {
                let gain = self.branches[self.active].history.gain;
                let output = self.branches[self.active].history.output;
                self.branches[self.active].reset(p, layout, settings, gain, output);
                self.layouts[self.active] = layout;
            }
        } else if self.phase == Phase::Stable {
            if layout != self.layouts[self.active] {
                self.start(p, layout, settings);
            }
        } else {
            self.pending = (layout != self.layouts[1 - self.active]).then_some(layout);
        }
    }
    fn frame(
        &mut self,
        p: &PreparedStructuralLimiter,
        frame: &mut StereoFrame,
        stats: &mut BlockStats,
    ) {
        self.pristine = false;
        let signal = PlainRuntime::prepare_input(
            p.config(self.layouts[self.active]),
            &mut self.branches[self.active].history,
            *frame,
            stats,
        );
        let gain = self.branches[self.active].history.gain;
        let output = self.branches[self.active].history.output;
        let old = self.branches[self.active].render(p, self.layouts[self.active], signal);
        let mut record = old;
        if self.phase != Phase::Stable {
            let next = 1 - self.active;
            self.branches[next].history.gain = gain;
            self.branches[next].history.output = output;
            let new = self.branches[next].render(p, self.layouts[next], signal);
            match self.phase {
                Phase::Warming(left) => {
                    self.phase = if left == 1 {
                        Phase::Fading(0)
                    } else {
                        Phase::Warming(left - 1)
                    }
                }
                Phase::Fading(position) => {
                    let weight = (position + 1) as f32 / FADE as f32;
                    record.frame = std::array::from_fn(|i| {
                        old.frame[i] * (1.0 - weight) + new.frame[i] * weight
                    });
                    record.attenuation = std::array::from_fn(|i| {
                        old.attenuation[i] * (1.0 - f64::from(weight))
                            + new.attenuation[i] * f64::from(weight)
                    });
                    record.clipped = (weight < 1.0 && old.clipped) || new.clipped;
                    if position + 1 == FADE {
                        self.active = next;
                        self.phase = Phase::Stable;
                        if let Some(layout) = self.pending.take()
                            && layout != self.layouts[next]
                        {
                            self.start(p, layout, *self.controls.effective_ref());
                        }
                    } else {
                        self.phase = Phase::Fading(position + 1);
                    }
                }
                Phase::Stable => {}
            }
        }
        *frame = record.frame;
        self.meter.clipped |= record.clipped;
        for (minimum, attenuation) in stats.min_attenuation.iter_mut().zip(record.attenuation) {
            *minimum = minimum.min(attenuation);
        }
    }
    fn quiet(&self) -> bool {
        self.branches[self.active].quiet()
            && (self.phase == Phase::Stable || self.branches[1 - self.active].quiet())
    }
    fn reset(&mut self, p: &PreparedStructuralLimiter) {
        for branch in &mut self.branches {
            branch.reset(
                p,
                p.base,
                p.settings,
                p.config(p.base).parameters.gain,
                p.config(p.base).parameters.output,
            );
        }
        self.controls.reset();
        self.layouts = [p.base; 2];
        self.active = 0;
        self.phase = Phase::Stable;
        self.pending = None;
        self.pristine = true;
        self.meter = DynamicsMeter::default();
    }
    fn bytes(&self) -> Option<usize> {
        self.branches[0]
            .bytes()?
            .checked_add(self.branches[1].bytes()?)
    }
}
fn scalar_change(a: &Settings, b: &Settings) -> bool {
    a.0[..5] != b.0[..5] || a.0[8..] != b.0[8..]
}
/// Original structural Limiter runtime; history custody remains private.
pub struct Runtime {
    pub(super) prepared: PreparedStructuralLimiter,
    pub(super) primary: State,
    pub(super) scratch: State,
    pub(super) open: bool,
    pub(super) releasing: bool,
    pub(super) direct_commit: bool,
}
impl Runtime {
    /// Borrow exact inline and committed/scratch heap storage on control.
    /// This observation transfers no runtime or buffer ownership.
    pub fn control_storage(&self) -> Option<(usize, [usize; 2])> {
        Some((
            size_of::<Self>(),
            [self.primary.bytes()?, self.scratch.bytes()?],
        ))
    }
    fn plain(&mut self, frames: &mut [StereoFrame], bypassed: bool) {
        if !self.open {
            return;
        }
        if !frames.is_empty() && !self.releasing {
            let base = self.scratch.controls.base();
            let changed = scalar_change(&base, self.scratch.controls.effective_ref());
            self.scratch.controls.reset();
            self.scratch
                .targets(&self.prepared, base, self.prepared.base, changed);
        }
        let mut stats = BlockStats::new();
        for frame in frames {
            let dry = *frame;
            self.scratch.frame(&self.prepared, frame, &mut stats);
            if bypassed {
                *frame = dry;
            }
        }
        stats.finish_meter(&mut self.scratch.meter);
    }
    fn automated(
        &mut self,
        frames: &mut [StereoFrame],
        values: &dyn NativeParameterAutomation,
        bypassed: bool,
    ) -> Result<(), Error> {
        if !self.open {
            self.begin_block();
        }
        let mut map = self
            .scratch
            .controls
            .resolve_block(&BINDINGS, values, frames.len())?;
        let mut stats = BlockStats::new();
        for (offset, frame) in frames.iter_mut().enumerate() {
            if let Some(next) = self
                .scratch
                .controls
                .sample(&BINDINGS, &mut map, values, offset)?
            {
                let settings = *next.effective_ref();
                let layout = Layout::from_settings(settings)?;
                let changed = scalar_change(&settings, self.scratch.controls.effective_ref());
                self.scratch
                    .targets(&self.prepared, settings, layout, changed);
                self.scratch.controls.install(next);
            }
            let dry = *frame;
            self.scratch.frame(&self.prepared, frame, &mut stats);
            if bypassed {
                *frame = dry;
            }
        }
        stats.finish_meter(&mut self.scratch.meter);
        Ok(())
    }
}

impl OwnedProcessorRuntime for Runtime {
    fn fixed_storage_pair_bytes(&self) -> Option<usize> {
        let (inline, [committed, scratch]) = self.control_storage()?;
        inline.checked_add(committed)?.checked_add(scratch)
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        self.primary.controls.supports(&BINDINGS, id)
    }
    fn begin_block(&mut self) {
        if self.direct_commit {
            return;
        }
        if self.open {
            self.rollback_block();
        }
        self.scratch.begin_block();
        self.open = true;
    }
    fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn hex_lattice::DeviceResources) {
        // Plain processing uses only the immutable validated base and typed
        // layout. No borrowed values exist here, so this path cannot refuse.
        self.plain(frames, false);
    }
    fn process_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), Error> {
        self.automated(frames, values, false)
    }
    fn process_bypassed_block_with_automation(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        values: &dyn NativeParameterAutomation,
        _: &dyn hex_lattice::DeviceResources,
    ) -> Result<(), Error> {
        self.automated(frames, values, true)
    }
    fn process_bypassed_block_with_clock(
        &mut self,
        frames: &mut [StereoFrame],
        _: Option<&dyn hex_lattice::NativeInstrumentClock>,
        _: &dyn hex_lattice::DeviceResources,
    ) {
        self.plain(frames, true);
    }
    fn commit_block(&mut self) {
        if !self.direct_commit && self.open {
            self.primary.commit_from(&mut self.scratch, &self.prepared);
            self.open = false;
        }
    }
    fn rollback_block(&mut self) {
        if !self.direct_commit && self.open {
            self.scratch.rollback_from(&self.primary, &self.prepared);
            self.open = false;
        }
    }
    fn set_direct_commit(&mut self, enabled: bool) -> bool {
        if enabled {
            if !self.direct_commit {
                if !self.open {
                    self.begin_block();
                }
                self.direct_commit = true;
            }
        } else if self.direct_commit {
            self.direct_commit = false;
            if self.open {
                self.primary.copy_from(&self.scratch);
                self.scratch.begin_block();
                self.open = false;
            }
        }
        true
    }
    fn begin_output_tail(&mut self) {
        self.releasing = true;
        self.primary.pending = None;
        self.scratch.pending = None;
    }
    fn reset(&mut self) {
        self.primary.reset(&self.prepared);
        self.scratch.reset(&self.prepared);
        if self.direct_commit {
            self.scratch.begin_block();
            self.open = true;
        } else {
            self.open = false;
        }
        self.releasing = false;
    }
    fn committed_is_quiescent(&self) -> bool {
        if self.direct_commit {
            self.scratch.quiet()
        } else {
            self.primary.quiet()
        }
    }
    fn speculative_is_quiescent(&self) -> bool {
        if self.open {
            self.scratch.quiet()
        } else {
            self.primary.quiet()
        }
    }
    fn can_inherit_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        old.as_any().downcast_ref::<Self>().is_some_and(|old| {
            !self.open
                && !old.open
                && self.prepared.latency == old.prepared.latency
                && self.prepared.capacity == old.prepared.capacity
                && self.prepared.pad_capacity == old.prepared.pad_capacity
                && self.prepared.reserve_final_stage == old.prepared.reserve_final_stage
                && self.prepared.admitted[5..8] == old.prepared.admitted[5..8]
                && (self.prepared.admitted[5]
                    || self.prepared.settings.choice(LOOKAHEAD)
                        == old.prepared.settings.choice(LOOKAHEAD))
                && (self.prepared.admitted[6]
                    || self.prepared.settings.choice(ROUTING)
                        == old.prepared.settings.choice(ROUTING))
                && (self.prepared.admitted[7]
                    || self.prepared.settings.choice(MODE) == old.prepared.settings.choice(MODE))
                && self.prepared.config(self.prepared.base).rate
                    == old.prepared.config(old.prepared.base).rate
        })
    }
    fn inherit_from(&mut self, old: &dyn OwnedProcessorRuntime) {
        if !self.can_inherit_from(old) {
            return;
        }
        if let Some(old) = old.as_any().downcast_ref::<Self>() {
            let mut controls = self.primary.controls;
            controls.inherit(&old.primary.controls);
            self.primary.copy_from(&old.primary);
            self.primary.controls = controls;
            self.scratch.copy_from(&self.primary);
            self.releasing = false;
        }
    }
    fn can_retarget_parameters_from(&self, old: &dyn OwnedProcessorRuntime) -> bool {
        self.can_inherit_from(old)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn take_dynamics_meter(&mut self) -> Option<DynamicsMeter> {
        let meter = if self.direct_commit {
            &mut self.scratch.meter
        } else {
            &mut self.primary.meter
        };
        let result = *meter;
        *meter = DynamicsMeter::default();
        Some(result)
    }
}
