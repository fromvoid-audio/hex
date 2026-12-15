//! Prepared, bounded parameter composition over borrowed source sample blocks.
//!
//! This is a value-delivery primitive, not source, project, clock, graph or
//! eligibility ownership. The host must admit only targets whose actual runtime
//! supports the requested rate. Base values and routes are prepared on control;
//! rendering borrows all storage and never changes authored values. Upstream
//! manual/automation selection wins over base; bipolar sources are summed in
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
    route_end: usize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Route {
    source: usize,
    target_index: usize,
    order: usize,
    contribution: RangeContribution,
}

/// A validated affine mapping from bipolar samples to normalized offsets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RangeContribution {
    scale: f64,
    offset: f64,
}

impl RangeContribution {
    pub(crate) fn prepare(amount: f32, range: [f32; 2]) -> Result<Self, Error> {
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

    pub(crate) fn sample(self, bipolar: f32) -> f64 {
        f64::from(bipolar) * self.scale + self.offset
    }
}

/// One inline route for an occurrence-owned pressure input. The provider
/// admits the real destination and owns the pressure and its lifetime.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedPressureRoute {
    amount: f32,
    range: [f32; 2],
    descriptor: ParameterDescriptor,
    semantics: ParameterSemantics,
    mapping: Mapping,
    gain_scale: Option<gain::GainScale>,
    contribution: RangeContribution,
}

impl PreparedPressureRoute {
    pub fn new(
        descriptor: ParameterDescriptor,
        semantics: ParameterSemantics,
        amount: f32,
        range: [f32; 2],
    ) -> Result<Self, Error> {
        semantics.validate(descriptor)?;
        if semantics.access != ParameterAccess::ReadWrite
            || semantics.change_impact != ParameterChangeImpact::ValueOnly
            || semantics.modulation != ParameterModulation::SampleRate
            || semantics.stepping == ParameterStepping::Unspecified
        {
            return Err(Error::InvalidDescriptor);
        }
        Ok(Self {
            descriptor,
            semantics,
            mapping: Mapping::prepare(descriptor, semantics)?,
            gain_scale: gain::GainScale::prepare(descriptor, semantics),
            amount,
            range,
            contribution: RangeContribution::prepare(amount, range)?,
        })
    }

    pub const fn descriptor(&self) -> ParameterDescriptor {
        self.descriptor
    }

    pub const fn semantics(&self) -> ParameterSemantics {
        self.semantics
    }

    /// Original normalized inputs for control-side external voice preparation.
    pub const fn amount_and_range(&self) -> (f32, [f32; 2]) {
        (self.amount, self.range)
    }

    /// A pressure of 0/127 selects the first/last authored range endpoint.
    /// Add its signed contribution to the source-global value before the
    /// final clamp. Absent a global route, normalize the provider's base.
    pub fn compose(
        &self,
        base: ParameterValue,
        normalized_before_clamp: Option<f64>,
        pressure: u8,
    ) -> Result<ParameterValue, Error> {
        if pressure > 127 || normalized_before_clamp.is_some_and(|value| !value.is_finite()) {
            return Err(Error::InvalidParameterValue);
        }
        self.descriptor.validate(base)?;
        let bipolar = f32::from(pressure) * (2.0 / 127.0) - 1.0;
        let contribution = self.contribution.sample(bipolar);
        if contribution == 0.0 {
            return Ok(base);
        }
        let position = match normalized_before_clamp {
            Some(value) => value,
            None => match (self.gain_scale, base) {
                (Some(scale), ParameterValue::Float(amplitude)) => {
                    scale.position(f64::from(amplitude))
                }
                _ => f64::from(
                    self.semantics
                        .normalization
                        .normalize_validated(self.descriptor, base)?,
                ),
            },
        };
        let position = (position + contribution).clamp(0.0, 1.0);
        let normalized = self
            .gain_scale
            .map_or(position, |scale| scale.normalized(position));
        self.mapping
            .value(normalized as f32)?
            .provider()
            .ok_or(Error::InvalidDescriptor)
    }
}

mod block;
mod gain;
mod prepared;
#[cfg(test)]
mod tests;

pub use block::ModulationBlock;
pub use prepared::PreparedModulation;
