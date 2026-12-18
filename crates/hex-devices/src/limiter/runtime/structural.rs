//! Owned lookahead/routing/mode transitions at one immutable, control-declared latency.
//!
//! Eighteen configurations are prepared on control. Exact eligibility
//! selects immutable capacity, latency, padding and final-stage reservation. Only
//! two branches render: the current branch and a reset successor. The successor
//! warms for the declared latency, then receives one 256-frame linear fade.
//! Gain-ramp positions survive its reset; detector/release history starts fresh.
//! A single latest pending choice waits until completion, bounding reset work
//! to at most once per warmup+fade, even with a choice on every input frame.
//!
//! Both histories include controls, selectors, padding and output telemetry.
//! Only live branches need checkpoint copies: an inactive branch is reset
//! before reuse. Rollback never changes committed storage. Padding carries
//! gain-applied input before the limiting stages. Ceiling/output changes remain
//! effective at the current output frame; blends report weighted attenuation
//! and clipping from contributing branches. This is an original transition law,
//! not seamless historical-state reconstruction.
use super::super::{
    decode,
    state::{Settings, parameter::*},
};
use super::automation as scalar;
use super::{BlockStats, Config, History, Parameters, Peak, Runtime as PlainRuntime, Sample};
use crate::parameter_binding::{Binding, CHOICE_ENVELOPE, Controls};
use hex_lattice::{
    DynamicsMeter, NativeParameterAutomation, OutputTail, OwnedProcessorRuntime,
    PreparedOwnedProcessorRuntime, StereoFrame,
};
use hex_lattice_contract::{
    DeviceContractError as Error, NativeDeviceState, ParameterChangeImpact, ParameterDescriptor,
    ParameterId, ParameterSemantics, ParameterSmoothing,
};
use std::{any::Any, mem::size_of};
mod runtime;
#[cfg(test)]
use runtime::Phase;
pub use runtime::Runtime;
use runtime::State;

const COUNT: usize = 12;
const FADE: u32 = 256;
const BINDINGS: [Binding<Settings>; COUNT] = {
    let [
        gain,
        ceiling,
        release,
        auto,
        link,
        maximize,
        threshold,
        output,
        ms_link,
    ] = scalar::BINDINGS;
    [
        gain,
        ceiling,
        release,
        auto,
        link,
        Binding::choice(
            super::super::state::DESCRIPTORS[5],
            ParameterSemantics {
                smoothing: ParameterSmoothing::DeviceManaged,
                change_impact: ParameterChangeImpact::Structural,
                ..CHOICE_ENVELOPE
            },
            |s| s.choice(LOOKAHEAD),
            |s, v| {
                if v > 2 {
                    return Err(Error::InvalidParameterValue);
                }
                s.0[5] = v as f32;
                Ok(())
            },
        ),
        Binding::choice(
            super::super::state::DESCRIPTORS[6],
            ParameterSemantics {
                smoothing: ParameterSmoothing::DeviceManaged,
                change_impact: ParameterChangeImpact::Structural,
                ..CHOICE_ENVELOPE
            },
            |s| s.choice(ROUTING),
            |s, v| {
                if v > 1 {
                    return Err(Error::InvalidParameterValue);
                }
                s.0[6] = v as f32;
                Ok(())
            },
        ),
        Binding::choice(
            super::super::state::DESCRIPTORS[7],
            ParameterSemantics {
                smoothing: ParameterSmoothing::DeviceManaged,
                change_impact: ParameterChangeImpact::Structural,
                ..CHOICE_ENVELOPE
            },
            |s| s.choice(MODE),
            |s, v| {
                if v > 2 {
                    return Err(Error::InvalidParameterValue);
                }
                s.0[7] = v as f32;
                Ok(())
            },
        ),
        maximize,
        threshold,
        output,
        ms_link,
    ]
};
pub(in crate::limiter) fn semantics(id: ParameterId) -> Option<ParameterSemantics> {
    slot(id).map(|i| BINDINGS[i].semantics)
}
fn slot(id: ParameterId) -> Option<usize> {
    BINDINGS.binary_search_by_key(&id, |b| b.descriptor.id).ok()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    Short,
    Medium,
    Long,
}
impl Look {
    fn new(value: u32) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::Short),
            1 => Ok(Self::Medium),
            2 => Ok(Self::Long),
            _ => Err(Error::InvalidParameterValue),
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Short => 0,
            Self::Medium => 1,
            Self::Long => 2,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Routing {
    LeftRight,
    MidSide,
}
impl Routing {
    fn new(value: u32) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::LeftRight),
            1 => Ok(Self::MidSide),
            _ => Err(Error::InvalidParameterValue),
        }
    }
    fn index(self) -> usize {
        match self {
            Self::LeftRight => 0,
            Self::MidSide => 1,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Standard,
    SoftClip,
    TruePeak,
}
impl Mode {
    fn new(value: u32) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::Standard),
            1 => Ok(Self::SoftClip),
            2 => Ok(Self::TruePeak),
            _ => Err(Error::InvalidParameterValue),
        }
    }
    fn index(self) -> usize {
        match self {
            Self::Standard => 0,
            Self::SoftClip => 1,
            Self::TruePeak => 2,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    look: Look,
    routing: Routing,
    mode: Mode,
}
impl Layout {
    fn from_settings(settings: Settings) -> Result<Self, Error> {
        Ok(Self {
            look: Look::new(settings.choice(LOOKAHEAD))?,
            routing: Routing::new(settings.choice(ROUTING))?,
            mode: Mode::new(settings.choice(MODE))?,
        })
    }
    fn index(self) -> usize {
        self.mode.index() * 6 + self.routing.index() * 3 + self.look.index()
    }
}
/// Control-prepared lookahead/routing/mode factory with exact structural eligibility.
/// Each created owner retains its configurations and both histories, independent
/// of factory life.
/// This constructor alone grants no host metadata/publication capability.
#[derive(Clone, Copy)]
pub struct PreparedStructuralLimiter {
    settings: Settings,
    configurations: [Config; 18],
    padding: [usize; 18],
    base: Layout,
    admitted: [bool; COUNT],
    capacity: usize,
    pad_capacity: usize,
    reserve_final_stage: bool,
    latency: u32,
    bytes: usize,
}
impl PreparedStructuralLimiter {
    pub(in crate::limiter) fn new(
        state: &NativeDeviceState,
        rate: u32,
        ids: &[ParameterId],
    ) -> Result<Self, Error> {
        state.require_asset_free_processing()?;
        if !hex_lattice_contract::is_supported_device_sample_rate(rate)
            || ids.is_empty()
            || ids.len() > COUNT
            || ids.windows(2).any(|w| w[0] >= w[1])
        {
            return Err(Error::InvalidParameterValue);
        }
        let settings = decode(state)?;
        let mut admitted = [false; COUNT];
        for &id in ids {
            admitted[slot(id).ok_or(Error::UnsupportedProcessingClass)?] = true;
        }
        if !admitted[5] && !admitted[6] && !admitted[7] {
            return Err(Error::UnsupportedProcessingClass);
        }
        let base = Layout::from_settings(settings)?;
        let configurations: [Config; 18] = std::array::from_fn(|index| {
            let mut s = settings;
            s.0[5] = (index % 3) as f32;
            s.0[6] = (index / 3 % 2) as f32;
            s.0[7] = (index / 6) as f32;
            Config::new(s, rate)
        });
        let enabled = |config: &Config| {
            (admitted[5] || config.settings.choice(LOOKAHEAD) == settings.choice(LOOKAHEAD))
                && (admitted[6] || config.settings.choice(ROUTING) == settings.choice(ROUTING))
                && (admitted[7] || config.settings.choice(MODE) == settings.choice(MODE))
        };
        let latency = configurations
            .iter()
            .filter(|c| enabled(c))
            .map(|c| c.latency())
            .max()
            .ok_or(Error::RuntimeBudgetExceeded)?;
        if latency == 0 || latency > hex_lattice::MAX_RESERVED_BYPASS_FRAMES {
            return Err(Error::RuntimeBudgetExceeded);
        }
        let capacity = configurations
            .iter()
            .filter(|c| enabled(c))
            .map(|c| c.delay)
            .max()
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::RuntimeBudgetExceeded)?;
        let reserve_final_stage = configurations.iter().any(|c| enabled(c) && c.mid_side);
        let mut padding = [0usize; 18];
        for (pad, config) in padding.iter_mut().zip(configurations) {
            if enabled(&config) {
                *pad = usize::try_from(
                    latency
                        .checked_sub(config.latency())
                        .ok_or(Error::RuntimeBudgetExceeded)?,
                )
                .map_err(|_| Error::RuntimeBudgetExceeded)?;
            }
        }
        let pad_capacity = padding
            .iter()
            .copied()
            .max()
            .and_then(|n| n.checked_add(1))
            .ok_or(Error::RuntimeBudgetExceeded)?;
        let history_bytes = capacity
            .checked_mul(size_of::<Sample>() + 2 * size_of::<Peak>())
            .and_then(|n| n.checked_mul(if reserve_final_stage { 2 } else { 1 }))
            .ok_or(Error::RuntimeBudgetExceeded)?;
        let bytes = pad_capacity
            .checked_mul(size_of::<[f64; 2]>())
            .and_then(|n| n.checked_add(history_bytes))
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| n.checked_add(size_of::<Runtime>()))
            .ok_or(Error::RuntimeBudgetExceeded)?;
        Ok(Self {
            settings,
            configurations,
            padding,
            base,
            admitted,
            capacity,
            pad_capacity,
            reserve_final_stage,
            latency,
            bytes,
        })
    }
    fn config(&self, layout: Layout) -> &Config {
        &self.configurations[layout.index()]
    }
    fn parameters(&self, layout: Layout, mut settings: Settings) -> Parameters {
        let config = self.config(layout);
        settings.0[5..8].copy_from_slice(&config.settings.0[5..8]);
        Parameters::new(settings, config.rate)
    }
}
impl PreparedOwnedProcessorRuntime for PreparedStructuralLimiter {
    fn reserved_bypass_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
    // The aligned dry reservation outlives both branches. Reset clears
    // pending layout changes, padding and detector history in place.
    fn supports_power_off(&self) -> bool {
        true
    }
    fn supports_parameter_automation(&self, id: ParameterId) -> bool {
        slot(id).is_some_and(|i| self.admitted[i])
    }
    fn parameter_automation_descriptor(&self, id: ParameterId) -> Option<ParameterDescriptor> {
        slot(id)
            .filter(|&i| self.admitted[i])
            .map(|i| BINDINGS[i].descriptor)
    }
    fn parameter_modulation_semantics(
        &self,
        id: ParameterId,
    ) -> Option<hex_lattice_contract::ParameterSemantics> {
        self.supports_parameter_automation(id)
            .then(|| scalar::modulation_semantics(id))
            .flatten()
    }

    fn runtime_version(&self) -> u32 {
        4
    }
    fn declared_pair_bytes(&self) -> usize {
        self.bytes
    }
    fn create_runtime(&self) -> Result<Box<dyn OwnedProcessorRuntime>, Error> {
        let runtime = Runtime {
            prepared: *self,
            primary: State::new(self)?,
            scratch: State::new(self)?,
            open: false,
            releasing: false,
            direct_commit: false,
        };
        if runtime.fixed_storage_pair_bytes() != Some(self.bytes) {
            return Err(Error::RuntimeBudgetExceeded);
        }
        Ok(Box::new(runtime))
    }
    fn output_tail(&self) -> OutputTail {
        OutputTail::Finite { max_tail_frames: 0 }
    }
    fn algorithmic_latency_frames(&self) -> Option<u32> {
        Some(self.latency)
    }
}
#[derive(Clone, Copy)]
struct Record {
    frame: StereoFrame,
    attenuation: [f64; 2],
    clipped: bool,
}
struct Padding {
    records: Vec<[f64; 2]>,
    next: usize,
    nonzero: usize,
    dirty: crate::transactional_ring::CyclicDirtyTracker,
}
impl Padding {
    fn new(capacity: usize) -> Result<Self, Error> {
        Ok(Self {
            records: super::allocate(capacity)?,
            next: 0,
            nonzero: 0,
            dirty: crate::transactional_ring::CyclicDirtyTracker::default(),
        })
    }
    fn begin_block(&mut self) {
        self.dirty.begin_block(self.next);
    }
    fn reset(&mut self) {
        self.records.fill([0.0; 2]);
        self.next = 0;
        self.nonzero = 0;
        self.dirty.mark_full();
    }
    fn copy_from(&mut self, old: &Self) {
        self.records.copy_from_slice(&old.records);
        self.next = old.next;
        self.nonzero = old.nonzero;
        self.dirty.clear();
    }
    fn sync_from(
        &mut self,
        source: &Self,
        dirty: crate::transactional_ring::CyclicDirtyTracker,
        delay: usize,
    ) {
        dirty.sync_into(&source.records, &mut self.records, delay);
        self.next = source.next;
        self.nonzero = source.nonzero;
        self.dirty.clear();
    }
    fn process(&mut self, record: [f64; 2], delay: usize) -> [f64; 2] {
        if delay == 0 {
            return record;
        }
        self.dirty.record_write(self.next, delay);
        let old = self.records[self.next];
        self.nonzero -= usize::from(old != [0.0; 2]);
        self.nonzero += usize::from(record != [0.0; 2]);
        self.records[self.next] = record;
        self.next = if self.next + 1 == delay {
            0
        } else {
            self.next + 1
        };
        old
    }
}
struct Branch {
    history: History,
    padding: Padding,
    touched: bool,
}
impl Branch {
    fn new(p: &PreparedStructuralLimiter) -> Result<Self, Error> {
        Ok(Self {
            history: History::with_capacity(
                *p.config(p.base),
                [false; scalar::COUNT],
                p.capacity,
                p.reserve_final_stage,
            )?,
            padding: Padding::new(p.pad_capacity)?,
            touched: false,
        })
    }
    fn begin_block(&mut self) {
        self.touched = false;
        self.history.begin_block();
        self.padding.begin_block();
    }
    fn copy_from(&mut self, old: &Self) {
        self.history.copy_from(&old.history);
        self.padding.copy_from(&old.padding);
        self.touched = false;
    }
    fn commit_from(&mut self, scratch: &mut Self, p: &PreparedStructuralLimiter, layout: Layout) {
        if !scratch.touched {
            return;
        }
        let window = p.config(layout).delay + 1;
        let delay = p.padding[layout.index()];
        self.history.commit_from(&mut scratch.history, window);
        let dirty = scratch.padding.dirty;
        self.padding.sync_from(&scratch.padding, dirty, delay);
        scratch.padding.dirty.clear();
        scratch.touched = false;
        self.touched = false;
    }
    fn rollback_from(&mut self, committed: &Self, p: &PreparedStructuralLimiter, layout: Layout) {
        if !self.touched {
            return;
        }
        let window = p.config(layout).delay + 1;
        let delay = p.padding[layout.index()];
        self.history.rollback_from(&committed.history, window);
        let dirty = self.padding.dirty;
        self.padding.sync_from(&committed.padding, dirty, delay);
        self.touched = false;
    }
    fn reset(
        &mut self,
        p: &PreparedStructuralLimiter,
        layout: Layout,
        settings: Settings,
        gain: f64,
        output: f64,
    ) {
        self.touched = true;
        self.history.reset(*p.config(layout));
        self.padding.reset();
        self.history.gain = gain;
        self.history.output = output;
        self.history.parameters = p.parameters(layout, settings);
    }
    fn render(&mut self, p: &PreparedStructuralLimiter, layout: Layout, input: [f64; 2]) -> Record {
        self.touched = true;
        let signal = self.padding.process(input, p.padding[layout.index()]);
        let mut frame = [0.0; 2];
        let mut stats = BlockStats::new();
        self.history.meter.clipped = false;
        PlainRuntime::process_signal(
            p.config(layout),
            &mut self.history,
            signal,
            &mut frame,
            &mut stats,
        );
        Record {
            frame,
            attenuation: stats.min_attenuation,
            clipped: self.history.meter.clipped,
        }
    }
    fn quiet(&self) -> bool {
        self.history.quiet() && self.padding.nonzero == 0
    }
    fn bytes(&self) -> Option<usize> {
        self.padding
            .records
            .capacity()
            .checked_mul(size_of::<[f64; 2]>())?
            .checked_add(self.history.bytes())
    }
}

#[cfg(test)]
mod tests;
