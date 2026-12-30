//! Prepared, bounded parameter composition over borrowed source sample blocks.
//!
//! This is a value-delivery primitive, not source, project, clock, graph or
//! eligibility ownership. The host must admit only targets whose actual runtime
//! supports the requested rate. Base values and routes are prepared on control;
//! rendering borrows all storage and never changes authored values. Upstream
//! manual/automation selection wins over base. Source contributions are summed in
//! normalized units, then clamped and converted to canonical units once.
//! Linear-amplitude gains use dB dial travel for depth. Their upstream
//! automation and provider values retain linear amplitude units.
//! An already admitted structural automation lane retains its exact typed value
//! and can coexist with routes to other parameters.
use crate::parameter_automation::Mapping;
use crate::{NativeParameterAutomation, NormalizedAutomationValue};
use hex_lattice_contract::{
    DeviceContractError as Error, HostGain, ParameterAccess, ParameterAutomation,
    ParameterChangeImpact, ParameterDescriptor, ParameterId, ParameterModulation,
    ParameterSemantics, ParameterStepping, ParameterValue,
};

/// Bounds apply to one device-local prepared program and its borrowed blocks.
pub const MAX_MODULATION_SOURCES: usize = 32;
pub const MAX_MODULATION_ROUTES: usize = 512;
pub const MAX_MODULATION_BLOCK_FRAMES: usize = 8192;

/// One real provider target and its immutable authored base value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationTarget {
    pub descriptor: ParameterDescriptor,
    pub semantics: ParameterSemantics,
    pub base: ParameterValue,
}

/// Map the bipolar sample to the given range, then apply the signed amount.
/// The source index is local to this prepared program; it is not a persistent
/// identity and must be resolved from the canonical route by the host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModulationRoute {
    pub source: usize,
    pub target: ParameterId,
    pub amount: f32,
    pub range: [f32; 2],
}

/// A signed normalized offset to the one foreign target of a single-target prepared bank.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForeignModulationRoute {
    pub source: usize,
    pub amount: f32,
    pub range: [f32; 2],
}

/// A signed normalized offset to a specific raw foreign parameter ID in a multi-target bank.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForeignTargetModulationRoute {
    pub target: u32,
    pub source: usize,
    pub amount: f32,
    pub range: [f32; 2],
}

/// A device-local source route to one of the two host gain stages.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HostGainModulationRoute {
    pub source: usize,
    pub amount: f32,
    pub range: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HostGainTarget {
    base: HostGain,
    route_start: usize,
    route_end: usize,
}
type HostGainRoutes<'a> = Option<(HostGain, &'a [HostGainModulationRoute])>;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Target {
    authored: ModulationTarget,
    normalized_base: f32,
    base_position: f64,
    gain_scale: Option<gain::GainScale>,
    mapping: Mapping,
    route_start: usize,
    db_start: usize,
    route_end: usize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Route {
    source: usize,
    target_index: usize,
    order: usize,
    contribution: RangeContribution,
}

/// Shared signed excursion for device, source, mixer, host and display routes.
///
/// Outputs already have their own polarity in the dimensionless -1..=1 domain.
/// A new identity range preserves zero and applies the signed depth once.
/// Explicit endpoint offsets in older projects are part of their authored sound.
/// Sum in f64 before the destination applies its taper, bounds and quantization.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeContribution {
    scale: f64,
    offset: f64,
}

impl RangeContribution {
    pub fn prepare(amount: f32, range: [f32; 2]) -> Result<Self, Error> {
        if !(-1.0..=1.0).contains(&amount) || range.iter().any(|v| !(-1.0..=1.0).contains(v)) {
            return Err(Error::InvalidParameterValue);
        }
        let [start, end] = range.map(f64::from);
        let half_amount = f64::from(amount) * 0.5;
        Ok(Self {
            scale: half_amount * (end - start),
            offset: half_amount * (end + start),
        })
    }

    /// Invalid observations cannot introduce a DC offset into other mappings.
    #[inline]
    pub fn sample(self, signal: f32) -> f64 {
        if !signal.is_finite() {
            return 0.;
        }
        self.sample_validated(signal.clamp(-1., 1.))
    }

    /// The bank produces bounded samples. Public block construction validates
    /// borrowed inputs once, before fan-out to many destinations.
    #[inline]
    pub(crate) fn sample_validated(self, signal: f32) -> f64 {
        debug_assert!((-1.0..=1.0).contains(&signal));
        f64::from(signal) * self.scale + self.offset
    }
}

mod block;
mod gain;
mod prepared;
#[cfg(test)]
mod tests;

pub use block::ModulationBlock;
pub use gain::{GAIN_DEPTH_DB, GainScale as GainModulationScale, apply_gain_depth};
pub use prepared::PreparedModulation;
