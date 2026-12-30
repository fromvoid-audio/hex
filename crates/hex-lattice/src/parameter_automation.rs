//! Control-prepared normalized Arrangement envelopes and borrowed runtime queries.
//! Programs own only bounded flat metadata/point vectors. Providers never retain
//! these borrows; the existing prepared/runtime owner inventories their backing.
//! Missing content-origin clocks use base values (None), never performance beats.
use crate::{NativeInstrumentClock, foreign::PreparedForeignAutomation};
use hex_lattice_contract::{
    AutomationScale, DeviceAutomationTarget, DeviceContractError as Error, HostGain,
    ParameterAccess, ParameterAutomation, ParameterDescriptor, ParameterId, ParameterKind,
    ParameterSemantics, ParameterStepping, ParameterValue,
};

/// Live playback readies every parameter, so a device may have a lane for each.
pub const MAX_AUTOMATION_LANES: usize = hex_lattice_contract::MAX_PARAMETERS_PER_DEVICE;
pub const MAX_AUTOMATION_POINTS: usize = 65_536;
pub const MAX_AUTOMATION_POINTS_PER_LANE: usize = 1_024;
const MAX_AUTOMATION_TOUCH_STEPS_PER_LANE: usize = 16_384;

/// Validated normalized scalar, independent of project storage and device units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedAutomationValue(f32);
impl NormalizedAutomationValue {
    pub fn new(value: f32) -> Result<Self, Error> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(Error::InvalidParameterValue);
        }
        Ok(Self(value))
    }
    pub fn get(self) -> f32 {
        self.0
    }
}
/// Borrowed, fully available normalized samples. None means uncovered, not a
/// missing page. Targets must remain sorted and unique throughout the borrow.
pub trait ExternalParameterAutomation {
    fn frames(&self) -> usize;
    fn targets(&self) -> &[DeviceAutomationTarget];
    fn value_at(
        &self,
        target: DeviceAutomationTarget,
        offset: usize,
    ) -> Option<NormalizedAutomationValue>;
}

/// One checked canonical transient control. Host gains never use provider IDs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NativeTransientValue {
    Parameter {
        id: ParameterId,
        value: ParameterValue,
    },
    HostInputGain(HostGain),
    HostOutputGain(HostGain),
    HostBypass(bool),
}
impl NativeTransientValue {
    pub fn target(self) -> DeviceAutomationTarget {
        match self {
            Self::Parameter { id, .. } => DeviceAutomationTarget::Parameter(id),
            Self::HostInputGain(_) => DeviceAutomationTarget::HostInputGain,
            Self::HostOutputGain(_) => DeviceAutomationTarget::HostOutputGain,
            Self::HostBypass(_) => DeviceAutomationTarget::HostBypass,
        }
    }
}

/// Explicit terminal restoration is distinct from having no monitored request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NativeTransientOperation {
    Set(NativeTransientValue),
    Clear(DeviceAutomationTarget),
}
impl NativeTransientOperation {
    pub fn target(self) -> DeviceAutomationTarget {
        match self {
            Self::Set(value) => value.target(),
            Self::Clear(target) => target,
        }
    }
    pub fn value(self) -> Option<NativeTransientValue> {
        match self {
            Self::Set(value) => Some(value),
            Self::Clear(_) => None,
        }
    }
}

/// Borrowed final canonical values from the host's shared composition seam.
/// Providers receive typed values and route presence while the host owns the
/// envelopes, modulator graph, and clocks. IDs stay stable during this borrow.
/// None selects immutable base.
pub trait NativeParameterAutomation {
    fn parameter_ids(&self) -> &[ParameterId];

    /// Only providers with voice-local destinations need to opt into these
    /// additional reads. Ordinary lanes stay on the shared path.
    fn has_voice_modulation(&self) -> bool {
        false
    }

    /// Compose an individual occurrence at the same offset as its shared
    /// automation. All base, depth and mapping rules remain unchanged.
    fn voice_value_at(
        &self,
        parameter: ParameterId,
        offset: usize,
        _voice: crate::ModulationVoice,
    ) -> Option<ParameterValue> {
        self.value_at(parameter, offset)
    }

    /// Whether an active sample-rate route targets this value in the block.
    /// A route remains present at zero offset. Authored automation alone
    /// never reports a modulation route.
    fn has_sample_rate_modulation(&self, _parameter: ParameterId) -> bool {
        false
    }

    /// Whether `parameter` is supplied as a live transient override rather than
    /// a compile-time authored automation lane. Providers that support ungranted
    /// live retargeting validate and apply only parameters flagged here.
    fn is_live_transient_override(&self, _parameter: ParameterId) -> bool {
        false
    }

    /// Returns `true` when this provider is backed by a control-prepared
    /// mapping whose emitted values are guaranteed valid against `descriptors`
    /// across `0..frames`, allowing the host to skip redundant full-block
    /// pre-evaluation before provider processing.
    fn guarantees_valid_values(
        &self,
        _descriptors: &[ParameterDescriptor],
        _frames: usize,
    ) -> bool {
        false
    }

    /// Canonical units at this segment's sample offset. None means no authored
    /// lane or unavailable content origin; callers use their immutable base.
    fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue>;

    /// Normalized scalar value in `0.0..=1.0` at `sample_offset` when the
    /// provider can supply it directly without canonical-to-normalized
    /// round-trips (`powf`/`ln`). Returns `None` if unavailable or unsupported.
    fn normalized_value_at(&self, _parameter: ParameterId, _sample_offset: usize) -> Option<f32> {
        None
    }

    /// Fill `output` with normalized values (`Some(0.0..=1.0)` or `None` for
    /// base fallback) across `0..output.len()` in one chunk pass, amortizing
    /// lane lookup and curve search. Returns `true` when filled directly in
    /// normalized space; callers fall back to `value_at` when `false`.
    fn fill_normalized_slice(&self, _parameter: ParameterId, _output: &mut [Option<f32>]) -> bool {
        false
    }

    /// Fill `output` with canonical values for `parameter` across
    /// `0..output.len()` in one block pass, amortizing per-sample virtual
    /// dispatch and binary searches.
    fn fill_values(
        &self,
        parameter: ParameterId,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), Error> {
        for (offset, slot) in output.iter_mut().enumerate() {
            *slot = self.value_at(parameter, offset);
        }
        Ok(())
    }
    /// Optional block-level fast query: when every parameter in `parameter_ids()`
    /// evaluates to an identical `Option<ParameterValue>` across all offsets
    /// `0..frames`, writes those values into `output` (exact length
    /// `parameter_ids().len()`) and returns `Ok(true)`. Returns `Ok(false)` when
    /// any lane may vary across `0..frames` or constancy cannot be proven cheaply.
    fn constant_block_values(
        &self,
        _frames: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<bool, Error> {
        if output.len() != self.parameter_ids().len() {
            return Err(Error::InvalidParameterValue);
        }
        Ok(false)
    }
    /// Optional per-lane block constancy query: for each lane `i` in
    /// `0..parameter_ids().len()`, if lane `i` evaluates to an identical
    /// `Option<ParameterValue>` across all offsets `0..frames`, writes that
    /// value to `output[i]` and sets `is_constant[i] = true`; otherwise sets
    /// `is_constant[i] = false`. Default delegates to [`Self::constant_block_values`].
    fn classify_block_lanes(
        &self,
        frames: usize,
        output: &mut [Option<ParameterValue>],
        is_constant: &mut [bool],
    ) -> Result<(), Error> {
        let len = self.parameter_ids().len();
        if output.len() != len || is_constant.len() != len {
            return Err(Error::InvalidParameterValue);
        }
        let all_constant = self.constant_block_values(frames, output)?;
        is_constant.fill(all_constant);
        Ok(())
    }
    /// Query in parameter_ids order, overwriting every output slot. Exact length
    /// is required; a malformed buffer/offset is an error. Unavailable values
    /// are None; the current Arrangement block requires a content origin.
    /// Compatibility providers
    /// may retain scalar implementation; prepared production overrides this.
    fn values_at(
        &self,
        sample_offset: usize,
        output: &mut [Option<ParameterValue>],
    ) -> Result<(), Error> {
        if output.len() != self.parameter_ids().len() {
            return Err(Error::InvalidParameterValue);
        }
        for (slot, &parameter) in output.iter_mut().zip(self.parameter_ids()) {
            *slot = self.value_at(parameter, sample_offset);
        }
        Ok(())
    }
}

impl dyn NativeParameterAutomation + '_ {
    /// Whether a device with at most `N` controls can reuse canonical targets
    /// for the whole block. This says nothing about unclamped modulation,
    /// smoothing or events. Fall back to scalar reads if proof is unavailable.
    pub fn has_constant_values<const N: usize>(&self, frames: usize) -> bool {
        if frames <= 1 {
            return false;
        }
        let mut scratch = [None; N];
        scratch
            .get_mut(..self.parameter_ids().len())
            .is_some_and(|out| matches!(self.constant_block_values(frames, out), Ok(true)))
    }
}

/// Symmetric, inflection-free C-curve shaping matching `hex_project::CurveTension::shape`.
///
/// Automation supports pure monotonic C-curves only (no S-curves). Uses basic
/// arithmetic with bounded denominator (`>= 0.10`) so per-sample callback
/// evaluation is branch-light and transcendental-free.
#[inline]
pub fn curve_shape(fraction: f64, tension_millis: i16) -> f64 {
    const MAX_BOW: f64 = 0.90;
    if !fraction.is_finite() {
        return if fraction == f64::INFINITY { 1.0 } else { 0.0 };
    }
    let t = fraction.clamp(0.0, 1.0);
    let clamped = tension_millis.clamp(-1_000, 1_000);
    if clamped == 0 || t <= 0.0 || t >= 1.0 {
        return t;
    }
    let c = (f64::from(clamped) / 1_000.0) * MAX_BOW;
    let denom = 1.0 + c * (1.0 - 2.0 * t);
    ((t * (1.0 - c)) / denom).clamp(0.0, 1.0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParameterAutomationPoint {
    pub beat_raw: u64,
    pub normalized: f32,
    pub step: bool,
    pub curve_tension_millis: i16,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ParameterAutomationLane {
    pub descriptor: ParameterDescriptor,
    pub semantics: ParameterSemantics,
    pub points: std::ops::Range<usize>,
}
/// Host gain staging is independent of the provider parameter ID space.
#[derive(Clone, Debug, PartialEq)]
pub struct HostAutomationLane {
    pub target: DeviceAutomationTarget,
    pub points: std::ops::Range<usize>,
}
/// Exact half-open step range over one native parameter or host trim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterAutomationTouchSpan {
    pub target: DeviceAutomationTarget,
    pub start_beat: u64,
    pub end_beat: u64,
    pub points: std::ops::Range<usize>,
}

/// Opaque, validated runtime mapping. Descriptor text is retained only for
/// control admission; sample queries use this compiled scalar law exclusively.
#[derive(Clone, Debug)]
pub struct PreparedParameterAutomationLane {
    // Runtime history is excluded from comparisons of authored programs.
    edit_delta: f32,
    descriptor: Option<ParameterDescriptor>,
    mapping: Mapping,
    source: PreparedLaneSource,
    touch: std::ops::Range<usize>,
}
/// BaseFallback is runtime delivery metadata, not an authored empty curve.
/// It keeps a cleared transient target in the provider's stable query inventory.
#[derive(Clone, Debug, PartialEq)]
enum PreparedLaneSource {
    Curve {
        points: std::ops::Range<usize>,
        constant: Option<CanonicalValue>,
    },
    BaseFallback,
}
/// Private validated point payload; canonical held values are prepared once.
/// The public opaque type permits physical backing observations by the existing
/// storage ledger without exposing a second editable envelope representation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedParameterAutomationPoint {
    point: ParameterAutomationPoint,
    canonical: CanonicalValue,
    // Either neighbour can be bent in a live preview. Cache both ends up front.
    position: f32,
}
/// Private cache units stay explicit. Host amplitude can never leave the
/// provider query seam as a forged ParameterValue or ParameterId. Its value is
/// prepared by the canonical integer-millidB HostGain law exactly once for each
/// authored held/constant point; interpolated host values use that same law.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CanonicalValue {
    Provider(ParameterValue),
    HostGain {
        normalized: NormalizedAutomationValue,
        linear: f32,
    },
    HostBypass(bool),
}
impl CanonicalValue {
    pub(crate) fn provider(self) -> Option<ParameterValue> {
        match self {
            Self::Provider(value) => Some(value),
            Self::HostGain { .. } | Self::HostBypass(_) => None,
        }
    }
    fn host_gain(self) -> Option<(NormalizedAutomationValue, f32)> {
        match self {
            Self::HostGain { normalized, linear } => Some((normalized, linear)),
            Self::Provider(_) | Self::HostBypass(_) => None,
        }
    }
    fn host_bypass(self) -> Option<bool> {
        match self {
            Self::HostBypass(bypassed) => Some(bypassed),
            Self::Provider(_) | Self::HostGain { .. } => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Mapping {
    HostGain,
    HostBypass,
    Float {
        min: f64,
        max: f64,
        ratio: Option<f64>,
        increment: Option<f64>,
        scale: AutomationScale,
    },
    Bool,
    Choice {
        last: u32,
    },
}
impl Mapping {
    pub(crate) fn prepare(
        descriptor: ParameterDescriptor,
        semantics: ParameterSemantics,
    ) -> Result<Self, Error> {
        use hex_lattice_contract::ParameterNormalization as N;
        match (descriptor.kind, semantics.normalization) {
            (
                ParameterKind::Float { min, max, .. },
                normalization @ (N::Linear | N::PositiveLogarithmic),
            ) => Ok(Self::Float {
                scale: AutomationScale::for_parameter(descriptor, normalization),
                min: f64::from(min),
                max: f64::from(max),
                ratio: if normalization == N::PositiveLogarithmic {
                    Some(f64::from(max) / f64::from(min))
                } else {
                    None
                },
                increment: if let ParameterStepping::Increment(step) = semantics.stepping {
                    Some(f64::from(step))
                } else {
                    None
                },
            }),
            (ParameterKind::Bool, N::Discrete) => Ok(Self::Bool),
            (ParameterKind::Choice { labels }, N::Discrete) => Ok(Self::Choice {
                last: u32::try_from(
                    labels
                        .len()
                        .checked_sub(1)
                        .ok_or(Error::InvalidDescriptor)?,
                )
                .map_err(|_| Error::InvalidDescriptor)?,
            }),
            _ => Err(Error::InvalidDescriptor),
        }
    }
    fn scale(&self) -> AutomationScale {
        match self {
            Self::HostGain => AutomationScale::HOST_GAIN,
            Self::Float { scale, .. } => *scale,
            _ => AutomationScale::IDENTITY,
        }
    }

    fn prepare_point(
        self,
        point: ParameterAutomationPoint,
    ) -> Result<PreparedParameterAutomationPoint, Error> {
        Ok(PreparedParameterAutomationPoint {
            point,
            canonical: self.value(point.normalized)?,
            position: self.scale().position(f64::from(point.normalized)) as f32,
        })
    }

    fn discrete(self) -> bool {
        matches!(self, Self::Bool | Self::Choice { .. } | Self::HostBypass)
    }
    pub(crate) fn matches_descriptor(self, descriptor: ParameterDescriptor) -> bool {
        match (self, descriptor.kind) {
            (
                Self::Float { min, max, .. },
                ParameterKind::Float {
                    min: dmin,
                    max: dmax,
                    ..
                },
            ) => min >= f64::from(dmin) && max <= f64::from(dmax),
            (Self::Bool, ParameterKind::Bool) => true,
            (Self::Choice { last }, ParameterKind::Choice { labels }) => {
                (last as usize) < labels.len()
            }
            _ => false,
        }
    }
    pub(crate) fn value(self, normalized: f32) -> Result<CanonicalValue, Error> {
        Ok(match self {
            Self::HostGain => CanonicalValue::HostGain {
                normalized: NormalizedAutomationValue(normalized),
                linear: HostGain::from_normalized(normalized)?.linear(),
            },
            Self::HostBypass => CanonicalValue::HostBypass(normalized >= 0.5),
            Self::Bool => CanonicalValue::Provider(ParameterValue::Bool(normalized >= 0.5)),
            Self::Choice { last } => CanonicalValue::Provider(ParameterValue::Choice(
                (normalized * last as f32).round() as u32,
            )),
            Self::Float {
                min,
                max,
                ratio,
                increment,
                ..
            } => {
                let value = if normalized == 0.0 {
                    min
                } else if normalized == 1.0 {
                    max
                } else if let Some(ratio) = ratio {
                    min * ratio.powf(f64::from(normalized))
                } else {
                    min * (1.0 - f64::from(normalized)) + max * f64::from(normalized)
                };
                let value = increment.map_or(value, |step| {
                    (min + ((value - min) / step).round() * step).clamp(min, max)
                });
                CanonicalValue::Provider(ParameterValue::Float(value as f32))
            }
        })
    }
}
fn compile_points(
    mapping: Mapping,
    points: &[ParameterAutomationPoint],
    compiled: &mut Vec<PreparedParameterAutomationPoint>,
    allow_coincident: bool,
) -> Result<Option<CanonicalValue>, Error> {
    let Some(first) = points.first() else {
        return Ok(None);
    };
    if points.iter().any(|point| {
        !point.normalized.is_finite()
            || !(0.0..=1.0).contains(&point.normalized)
            || !(-1_000..=1_000).contains(&point.curve_tension_millis)
    }) || points.windows(2).any(|pair| {
        pair[0].beat_raw > pair[1].beat_raw
            || (!allow_coincident && pair[0].beat_raw == pair[1].beat_raw)
    }) || points
        .windows(3)
        .any(|run| run[0].beat_raw == run[2].beat_raw)
    {
        return Err(Error::InvalidParameterValue);
    }
    let canonical = mapping.value(first.normalized)?;
    let constant = points
        .iter()
        .all(|point| point.normalized == first.normalized)
        .then_some(canonical);
    for &point in points {
        compiled.push(mapping.prepare_point(point)?);
    }
    Ok(constant)
}

mod block;
mod edit;
pub(crate) use edit::EditCursor;
mod prepared;
mod preview;
pub use block::ParameterAutomationBlock;
pub use prepared::PreparedParameterAutomation;
pub use preview::CurvePreview;

#[cfg(test)]
mod tests;
