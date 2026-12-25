//! Canonical Arrangement envelopes owned by stable device/parameter identity.
//! The model retains normalized values independently of provider availability.
//! Providers and playback admission validate current parameter capabilities;
//! this neutral owner never interprets device state or constructs DSP. Empty
//! replacement removes an authored envelope: lane visibility and dashed previews
//! are transient UI state, and never override the device's base parameter value.
use crate::{BeatTime, Created, Device, DeviceId, Invalid, Project};
pub use hex_lattice_contract::DeviceAutomationTarget;
use hex_lattice_contract::{AutomationScale, ParameterId};

pub(crate) mod arrangement;
mod replacement;
pub use replacement::DeviceAutomationReplacement;
mod touch;
pub use touch::{
    DeviceAutomationTouchSpan, DeviceAutomationTouchStep, MAX_DEVICE_AUTOMATION_TOUCH_SPANS,
};

/// Use the project document resource ceiling for retained automation too.
/// Each collection can use the available space. The actual row, point, span
/// and step storage is charged together before publication. No caller should
/// preallocate the maxima: reserve only what the edit needs.
pub const MAX_PROJECT_DOCUMENT_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_DEVICE_AUTOMATION_LANES: usize =
    MAX_PROJECT_DOCUMENT_BYTES / size_of::<DeviceAutomation>();
pub const MAX_DEVICE_AUTOMATION_POINTS_PER_LANE: usize =
    MAX_PROJECT_DOCUMENT_BYTES / size_of::<AutomationPoint>();
pub const MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE: usize =
    MAX_PROJECT_DOCUMENT_BYTES / size_of::<DeviceAutomationTouchStep>();
/// Work ceiling for control-side draft readers. Saved points share the
/// byte budget above, including the surrounding lanes and touch spans.
pub const MAX_DEVICE_AUTOMATION_POINTS: usize = MAX_DEVICE_AUTOMATION_POINTS_PER_LANE;

/// Subtract logical payload bytes, independent of temporary Vec capacity.
fn charge_inventory(remaining: &mut usize, lanes: &[DeviceAutomation]) -> Result<(), Invalid> {
    let mut charge = |bytes| {
        *remaining = remaining.checked_sub(bytes).ok_or(Invalid(
            "device automation exceeds the project memory budget",
        ))?;
        Ok::<_, Invalid>(())
    };
    charge(size_of_val(lanes))?;
    for lane in lanes {
        charge(size_of_val(lane.points.as_slice()))?;
        charge(size_of_val(lane.touch.as_slice()))?;
        for span in &lane.touch {
            charge(size_of_val(span.steps.as_slice()))?;
        }
    }
    Ok(())
}

/// A finite normalized parameter value, including a canonical positive zero.
/// Private representation makes Eq sound and prevents NaN entering authored state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomationValue(u32);
impl AutomationValue {
    pub fn new(value: f32) -> Result<Self, Invalid> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(Invalid("automation value must be finite and within 0..1"));
        }
        Ok(Self(if value == 0.0 { 0 } else { value.to_bits() }))
    }
    pub fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}
/// Validated segment C-curve tension in integer milliparts (`-1000..=1000`).
/// Automation supports pure monotonic, inflection-free C-curves only (no S-curves):
/// `0` is linear, positive values bow convexly (ease-in, below the chord), and
/// negative values bow concavely (ease-out, above the chord). Integer storage
/// keeps `Eq` sound and NaN-free.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CurveTension(i16);

impl CurveTension {
    pub const MIN_MILLIS: i16 = -1_000;
    pub const MAX_MILLIS: i16 = 1_000;
    pub const LINEAR: Self = Self(0);
    /// Maximum midpoint bow of the symmetric rational C-curve (`f(0.5)` ranges
    /// linearly across `0.05..=0.95`, keeping endpoint slopes finite with no
    /// vertical cliff).
    pub const MAX_BOW: f64 = 0.90;

    pub fn from_millis(millis: i16) -> Result<Self, Invalid> {
        if !(Self::MIN_MILLIS..=Self::MAX_MILLIS).contains(&millis) {
            return Err(Invalid("curve tension must be within -1000..=1000 millis"));
        }
        Ok(Self(millis))
    }

    pub fn from_f32(value: f32) -> Result<Self, Invalid> {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(Invalid("curve tension must be finite and within -1..1"));
        }
        let millis = (f64::from(value) * 1_000.0).round() as i16;
        Self::from_millis(millis)
    }

    pub const fn millis(self) -> i16 {
        self.0
    }

    pub fn as_f64(self) -> f64 {
        f64::from(self.0) / 1_000.0
    }

    /// Symmetric, inflection-free C-curve shaping over `fraction` in `0.0..=1.0`.
    ///
    /// Uses the rational conic arc `t * (1 - c) / (1 + c * (1 - 2*t))` where
    /// `c = tension * MAX_BOW`. This guarantees:
    /// - Pure C-curve (constant-sign curvature, zero inflection points, no S-curves).
    /// - Exact opposite-sign reflection: `f(t; -u) == 1 - f(1 - t; u)`.
    /// - Exact anti-diagonal self-symmetry: `f(1 - f(t; u); u) == 1 - t`.
    /// - Linear midpoint response: `f(0.5; u) == 0.5 * (1 - u * MAX_BOW)`.
    pub fn shape(self, fraction: f64) -> f64 {
        if !fraction.is_finite() {
            return if fraction == f64::INFINITY { 1.0 } else { 0.0 };
        }
        let t = fraction.clamp(0.0, 1.0);
        if self.0 == 0 || t <= 0.0 || t >= 1.0 {
            return t;
        }
        let c = self.as_f64() * Self::MAX_BOW;
        let denom = 1.0 + c * (1.0 - 2.0 * t);
        ((t * (1.0 - c)) / denom).clamp(0.0, 1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomationInterpolation {
    Step,
    Linear,
    Curve(CurveTension),
}

impl AutomationInterpolation {
    pub const fn curve_tension_millis(self) -> i16 {
        match self {
            Self::Step | Self::Linear => 0,
            Self::Curve(tension) => tension.millis(),
        }
    }

    /// Keep the original arc over the part of a segment retained by a section
    /// edit. The value at each cut is sampled separately from the source lane.
    pub(crate) fn for_section<P>(
        self,
        points: &[P],
        start: BeatTime,
        end: Option<BeatTime>,
        beat: impl Fn(&P) -> BeatTime,
    ) -> Self {
        let Self::Curve(tension) = self else {
            return self;
        };
        let next = points.partition_point(|point| beat(point) <= start);
        let (before, after) = points.split_at(next);
        let (Some(left), Some(right)) = (before.last(), after.first()) else {
            return self;
        };
        let (left, right) = (beat(left), beat(right));
        let stop = end.unwrap_or(right).min(right);
        if start == left && stop == right {
            return self;
        }
        // Normalize the rational arc on [a,b]. Its denominator stays
        // positive because MAX_BOW < 1. Quantize only once, even for two cuts.
        let span = (right.raw() - left.raw()) as f64;
        let a = (start.raw() - left.raw()) as f64 / span;
        let b = (stop.raw() - left.raw()) as f64 / span;
        let scale = (b - a) / (1.0 + tension.as_f64() * CurveTension::MAX_BOW * (1.0 - a - b));
        Self::Curve(CurveTension(
            (f64::from(tension.millis()) * scale).round() as i16
        ))
    }

    /// A straight ramp and its first bend share the same control travel.
    /// Keep exact stored values for holds, constant segments and endpoints.
    pub fn interpolate_on_scale(
        self,
        start: f64,
        end: f64,
        fraction: f64,
        scale: AutomationScale,
    ) -> f64 {
        if self == Self::Step || start == end || fraction <= 0.0 || fraction >= 1.0 {
            return self.interpolate(start, end, fraction);
        }
        scale.normalized(self.interpolate(scale.position(start), scale.position(end), fraction))
    }

    pub fn interpolate(self, start: f64, end: f64, fraction: f64) -> f64 {
        match self {
            Self::Step => start,
            Self::Linear => start + (end - start) * fraction.clamp(0.0, 1.0),
            Self::Curve(tension) => start + (end - start) * tension.shape(fraction),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// At a shared beat, the first point ends the incoming segment and the
/// second starts the outgoing segment and owns the value at that beat.
pub struct AutomationPoint {
    pub beat: BeatTime,
    pub value: AutomationValue,
    pub outgoing: AutomationInterpolation,
}
/// Persisted read selection, independent of the retained authored points.
/// Base selects the ordinary device value; Authored resumes the envelope at the
/// current content origin. It never stores an effective DSP/modulation value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutomationReadSelection {
    #[default]
    Authored,
    Base,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAutomation {
    pub read_selection: AutomationReadSelection,
    pub target: DeviceAutomationTarget,
    /// Exact class for a VST3 lane. Native and host lanes carry no class.
    pub vst3_class: Option<[u8; 16]>,
    pub points: Vec<AutomationPoint>,
    pub touch: Vec<DeviceAutomationTouchSpan>,
}
impl DeviceAutomation {
    /// Both parts share the existing validated lane and project point budgets.
    pub fn point_count(&self) -> usize {
        self.points.len().saturating_add(
            self.touch
                .iter()
                .fold(0usize, |total, span| total.saturating_add(span.steps.len())),
        )
    }

    pub fn is_reading(&self) -> bool {
        self.read_selection == AutomationReadSelection::Authored
    }

    /// Evaluate a validated normalized envelope on canonical Arrangement time.
    /// Endpoint values hold outside the authored range; a preview has no points
    /// and returns None. Host bypass holds the last switch until the next
    /// point, even when stored with a continuous interpolation marker.
    /// This read-only query never allocates or patches DSP.
    pub fn value_at(&self, beat: BeatTime) -> Option<AutomationValue> {
        self.value_at_with_scale(beat, AutomationScale::IDENTITY)
    }

    /// Provider-aware readout. The neutral project has no provider catalogue,
    /// so callers with parameter metadata supply its control projection here.
    pub fn value_at_with_scale(
        &self,
        beat: BeatTime,
        scale: AutomationScale,
    ) -> Option<AutomationValue> {
        if let Some(value) = touch::value_at(&self.touch, beat) {
            return Some(value);
        }
        Some(sample_on_scale(self.target, &self.points, beat, false, scale)?.0)
    }
}

/// The incoming sample at a seam uses the segment ending there. The
/// right-hand sample uses the final point at that beat and its outgoing mode.
/// Host bypass always uses a step, including at newly cut boundaries.
pub(crate) fn base_sample(
    target: DeviceAutomationTarget,
    points: &[AutomationPoint],
    beat: BeatTime,
    incoming: bool,
) -> Option<(AutomationValue, AutomationInterpolation)> {
    sample_on_scale(target, points, beat, incoming, AutomationScale::IDENTITY)
}

/// The recorded value in charge at `beat`, if a touch covers it.
pub(crate) fn touch_value(lane: &DeviceAutomation, beat: BeatTime) -> Option<AutomationValue> {
    touch::value_at(&lane.touch, beat)
}

pub(crate) fn target_scale(
    target: DeviceAutomationTarget,
    provider: AutomationScale,
) -> AutomationScale {
    match target {
        DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
            AutomationScale::HOST_GAIN
        }
        DeviceAutomationTarget::Parameter(_) => provider,
        _ => AutomationScale::IDENTITY,
    }
}

fn sample_on_scale(
    target: DeviceAutomationTarget,
    points: &[AutomationPoint],
    beat: BeatTime,
    incoming: bool,
    scale: AutomationScale,
) -> Option<(AutomationValue, AutomationInterpolation)> {
    if target == DeviceAutomationTarget::HostBypass {
        let held = points.first()?;
        let next = if incoming {
            points.partition_point(|point| point.beat < beat)
        } else {
            points.partition_point(|point| point.beat <= beat)
        };
        let held = next.checked_sub(1).map_or(held, |index| &points[index]);
        return Some((held.value, AutomationInterpolation::Step));
    }
    sample_on_provider_scale(points, beat, incoming, target_scale(target, scale))
}

/// The scale a lane already resolved, without a target's own rules.
pub(crate) fn sample_on_provider_scale(
    points: &[AutomationPoint],
    beat: BeatTime,
    incoming: bool,
    scale: AutomationScale,
) -> Option<(AutomationValue, AutomationInterpolation)> {
    let first = points.first()?;
    let next = if incoming {
        points.partition_point(|point| point.beat < beat)
    } else {
        points.partition_point(|point| point.beat <= beat)
    };
    if next == 0 {
        return Some((first.value, AutomationInterpolation::Step));
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some((left.value, left.outgoing));
    }
    let Some(right) = points.get(next) else {
        return Some((left.value, AutomationInterpolation::Step));
    };
    if left.outgoing == AutomationInterpolation::Step {
        return Some((left.value, left.outgoing));
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return None;
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let fraction = elapsed as f64 / span as f64;
    let value = AutomationValue::new(left.outgoing.interpolate_on_scale(
        f64::from(left.value.get()),
        f64::from(right.value.get()),
        fraction,
        scale,
    ) as f32)
    .ok()?;
    Some((value, left.outgoing))
}

pub fn validate_device_automation(lanes: &[DeviceAutomation]) -> Result<(), Invalid> {
    let mut remaining = MAX_PROJECT_DOCUMENT_BYTES;
    validate_inventory(lanes, &mut remaining)
}

pub(crate) fn validate_inventory(
    lanes: &[DeviceAutomation],
    remaining: &mut usize,
) -> Result<(), Invalid> {
    charge_inventory(remaining, lanes)?;
    let mut previous = None;
    for lane in lanes {
        lane.target
            .validate()
            .map_err(|_| Invalid("invalid automation parameter identity"))?;
        if matches!(lane.target, DeviceAutomationTarget::Vst3 { .. }) != lane.vst3_class.is_some() {
            return Err(Invalid("invalid vst3 automation class stamp"));
        }
        if previous.is_some_and(|target| target >= lane.target) {
            return Err(Invalid(
                "device automation parameters must strictly increase",
            ));
        }
        previous = Some(lane.target);
        if lane.touch.is_empty() || !lane.points.is_empty() {
            validate_points(&lane.points)?;
        }
        touch::validate(&lane.touch)?;
    }
    Ok(())
}
fn validate_points(points: &[AutomationPoint]) -> Result<(), Invalid> {
    if points.is_empty() || points.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return Err(Invalid(
            "device automation envelope is empty or exceeds the project memory budget",
        ));
    }
    if points.windows(2).any(|pair| pair[0].beat > pair[1].beat)
        || points.windows(3).any(|run| run[0].beat == run[2].beat)
    {
        return Err(Invalid(
            "device automation beats must be ordered with at most two points per beat",
        ));
    }
    Ok(())
}
pub(crate) fn automation_class(
    target: DeviceAutomationTarget,
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<Option<[u8; 16]>, Invalid> {
    if !matches!(target, DeviceAutomationTarget::Vst3 { .. }) {
        return Ok(None);
    }
    hex_plugin_state::decode(state)
        .map(|plugin| Some(plugin.identity.class.bytes()))
        .map_err(|_| Invalid("vst3 automation requires a valid vst3 device state"))
}
fn validate_automation_class(
    lane: &DeviceAutomation,
    state: &hex_lattice_contract::NativeDeviceState,
) -> Result<(), Invalid> {
    if lane.vst3_class != automation_class(lane.target, state)? {
        return Err(Invalid("vst3 automation target differs from device class"));
    }
    Ok(())
}
impl Device {
    /// Canonical class stamp for this target, independent of SDK availability.
    /// Native/host targets need no class; VST3 targets require a valid VST3
    /// state. This identity query grants no live capability or capture authority.
    pub fn automation_target_class(
        &self,
        target: DeviceAutomationTarget,
    ) -> Result<Option<[u8; 16]>, Invalid> {
        target
            .validate()
            .map_err(|_| Invalid("invalid automation target identity"))?;
        automation_class(target, self.state())
    }

    pub(crate) fn validate_automation_provider(
        &self,
        state: &hex_lattice_contract::NativeDeviceState,
    ) -> Result<(), Invalid> {
        if self
            .automation
            .iter()
            .any(|lane| matches!(lane.target, DeviceAutomationTarget::Parameter(_)))
            && self.state.type_id() != state.type_id()
        {
            return Err(Invalid(
                "clear automation before replacing a device provider",
            ));
        }
        for lane in &self.automation {
            if !lane.touch.is_empty()
                && state.type_id() == hex_plugin_state::TYPE_ID
                && !matches!(
                    lane.target,
                    DeviceAutomationTarget::Vst3 { .. } | DeviceAutomationTarget::HostBypass
                )
            {
                return Err(Invalid("recorded touch requires a native effect target"));
            }
            validate_automation_class(lane, state)?;
        }
        Ok(())
    }
    /// Only the selected playback envelopes. Authored inventory and budgets
    /// still include overridden lanes, whose points remain editable and saved.
    pub fn reading_automation(&self) -> impl Iterator<Item = &DeviceAutomation> + Clone {
        self.playback_automation()
            .iter()
            .filter(|lane| lane.is_reading())
    }
    pub fn automation(&self) -> &[DeviceAutomation] {
        &self.automation
    }
    pub fn automation_lane(&self, parameter: ParameterId) -> Option<&DeviceAutomation> {
        self.automation_target(DeviceAutomationTarget::Parameter(parameter))
    }
    pub fn automation_target(&self, target: DeviceAutomationTarget) -> Option<&DeviceAutomation> {
        self.automation
            .binary_search_by_key(&target, |lane| lane.target)
            .ok()
            .map(|index| &self.automation[index])
    }
    pub(crate) fn automation_target_mut(
        &mut self,
        target: DeviceAutomationTarget,
    ) -> Option<&mut DeviceAutomation> {
        self.automation
            .binary_search_by_key(&target, |lane| lane.target)
            .ok()
            .map(|index| &mut self.automation[index])
    }
    /// True when this device has an authored `HostBypass` automation lane
    /// currently reading its envelope rather than the static `bypassed` toggle.
    pub fn has_reading_host_bypass_automation(&self) -> bool {
        self.playback_automation_target(DeviceAutomationTarget::HostBypass)
            .is_some_and(DeviceAutomation::is_reading)
    }
}
// Project verifies canonical source order and target shape. Session and
// Engine prove the exact receiver and provider can apply a delivered value.
fn valid_source_touch(
    source: &crate::NativeSource,
    device: &Device,
    target: DeviceAutomationTarget,
) -> bool {
    if matches!(
        target,
        DeviceAutomationTarget::Vst3 { .. } | DeviceAutomationTarget::HostBypass
    ) {
        return true;
    }
    if device.state().type_id() == hex_plugin_state::TYPE_ID {
        return false;
    }
    if device.id() == source.instrument().id() {
        return matches!(target, DeviceAutomationTarget::Parameter(_));
    }
    if !source.has_valid_midi_prefix() {
        return false;
    }
    if source
        .pre_instrument_devices()
        .iter()
        .any(|entry| entry.id() == device.id())
    {
        return matches!(target, DeviceAutomationTarget::Parameter(_));
    }
    source
        .post_instrument_effects()
        .iter()
        .any(|entry| entry.id() == device.id())
}

fn splice_touch_lane(
    entry: &mut Device,
    target: DeviceAutomationTarget,
    vst3_class: Option<[u8; 16]>,
    spans: Vec<DeviceAutomationTouchSpan>,
) -> Result<(), Invalid> {
    if automation_class(target, entry.state())? != vst3_class {
        return Err(Invalid("recorded touch differs from device class"));
    }
    match entry
        .automation
        .binary_search_by_key(&target, |lane| lane.target)
    {
        Ok(index) => {
            let lane = &mut entry.automation[index];
            lane.touch = touch::splice(&lane.touch, spans)?;
            lane.read_selection = AutomationReadSelection::Authored;
        }
        Err(index) => {
            if entry.automation.len() == MAX_DEVICE_AUTOMATION_LANES {
                return Err(Invalid("device automation lane limit reached"));
            }
            entry.automation.insert(
                index,
                DeviceAutomation {
                    target,
                    vst3_class,
                    points: Vec::new(),
                    touch: touch::splice(&[], spans)?,
                    read_selection: AutomationReadSelection::Authored,
                },
            );
        }
    }
    Ok(())
}

impl Project {
    /// Each canonical device is visited once; immutable track source bindings
    /// are views and do not add duplicate authored envelopes to this inventory.
    pub fn automation_devices(&self) -> impl Iterator<Item = &Device> {
        self.devices()
    }
    pub fn has_overridden_device_automation(&self) -> bool {
        self.automation_devices()
            .any(|device| device.automation().iter().any(|lane| !lane.is_reading()))
    }
    pub fn has_device_automation(&self) -> bool {
        self.automation_devices()
            .any(|device| !device.automation.is_empty())
    }
    pub fn has_curved_device_automation(&self) -> bool {
        self.automation_devices().any(|device| {
            device.automation.iter().any(|lane| {
                lane.points
                    .iter()
                    .any(|point| matches!(point.outgoing, AutomationInterpolation::Curve(_)))
            })
        })
    }
    pub(crate) fn validate_device_automation(&self) -> Result<(), Invalid> {
        self.validate_group_device_automation()?;
        if self.native_sources.iter().any(|source| {
            source.devices().any(|device| {
                device.automation().iter().any(|lane| {
                    !lane.touch.is_empty() && !valid_source_touch(source, device, lane.target)
                })
            })
        }) {
            return Err(Invalid("recorded touch requires a native effect target"));
        }
        let mut remaining = MAX_PROJECT_DOCUMENT_BYTES;
        for device in self.automation_devices() {
            validate_inventory(&device.automation, &mut remaining)?;
            for lane in &device.automation {
                if !lane.touch.is_empty()
                    && device.state().type_id() == hex_plugin_state::TYPE_ID
                    && !matches!(
                        lane.target,
                        DeviceAutomationTarget::Vst3 { .. } | DeviceAutomationTarget::HostBypass
                    )
                {
                    return Err(Invalid("recorded touch requires a native effect target"));
                }
                validate_automation_class(lane, device.state())?;
            }
        }
        Ok(())
    }
    pub(crate) fn manual_device_edit(
        &mut self,
        device: DeviceId,
        state: hex_lattice_contract::NativeDeviceState,
        targets: Vec<DeviceAutomationTarget>,
    ) -> Result<Created, Invalid> {
        if targets.is_empty()
            || targets.len() > hex_lattice_contract::MAX_PARAMETERS_PER_DEVICE + 2
            || targets.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Invalid(
                "manual parameter targets must be bounded and strictly ordered",
            ));
        }
        for target in &targets {
            target
                .validate()
                .map_err(|_| Invalid("invalid manual parameter target"))?;
        }
        self.edit_device(device, move |entry| {
            entry.replace_state(state)?;
            for lane in &mut entry.automation {
                if targets.binary_search(&lane.target).is_ok() {
                    lane.read_selection = AutomationReadSelection::Base;
                }
            }
            Ok(())
        })?;
        Ok(Created::None)
    }
    pub(crate) fn set_device_automation_read_selection(
        &mut self,
        device: DeviceId,
        target: DeviceAutomationTarget,
        selection: AutomationReadSelection,
    ) -> Result<Created, Invalid> {
        target
            .validate()
            .map_err(|_| Invalid("invalid automation target identity"))?;
        self.edit_device(device, |entry| {
            let index = entry
                .automation
                .binary_search_by_key(&target, |lane| lane.target)
                .map_err(|_| Invalid("automation lane no longer exists"))?;
            entry.automation[index].read_selection = selection;
            Ok(())
        })?;
        Ok(Created::None)
    }
    pub(crate) fn reenable_device_automation(&mut self) -> Result<Created, Invalid> {
        let count = self
            .automation_devices()
            .filter(|device| device.automation().iter().any(|lane| !lane.is_reading()))
            .count();
        let mut devices = Vec::new();
        devices
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve automation selection edit"))?;
        devices.extend(
            self.automation_devices()
                .filter(|device| device.automation().iter().any(|lane| !lane.is_reading()))
                .map(Device::id),
        );
        for device in devices {
            self.edit_device(device, |entry| {
                for lane in &mut entry.automation {
                    lane.read_selection = AutomationReadSelection::Authored;
                }
                Ok(())
            })?;
        }
        Ok(Created::None)
    }
    pub(crate) fn splice_device_automation_touch(
        &mut self,
        device: DeviceId,
        target: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
        spans: Vec<DeviceAutomationTouchSpan>,
    ) -> Result<Created, Invalid> {
        target
            .validate()
            .map_err(|_| Invalid("invalid automation target identity"))?;
        if let Some((source, entry)) = self.native_sources.iter().find_map(|source| {
            source
                .devices()
                .find(|entry| entry.id() == device)
                .map(|entry| (source, entry))
        }) {
            if !valid_source_touch(source, entry, target) {
                return Err(Invalid(
                    "recorded touch requires a supported source device target",
                ));
            }
            if !matches!(target, DeviceAutomationTarget::Vst3 { .. })
                && entry.id() != source.instrument().id()
                && source.receiver().is_none()
            {
                return Err(Invalid(
                    "recorded source effect touch requires a bound receiver",
                ));
            }
        }
        self.edit_device(device, |entry| {
            splice_touch_lane(entry, target, vst3_class, spans)
        })?;
        self.validate_device_automation()?;
        Ok(Created::None)
    }

    /// Use the same candidate for every lane so its preparation and history
    /// can succeed only for the complete group. The wire/worker admits and
    /// clocks the group before Project sees this edit.
    pub(crate) fn splice_vst3_automation_touch_group(
        &mut self,
        device: DeviceId,
        class: [u8; 16],
        lanes: Vec<(u32, Vec<DeviceAutomationTouchSpan>)>,
    ) -> Result<Created, Invalid> {
        const MAX_GROUP_LANES: usize = 8;
        if !(2..=MAX_GROUP_LANES).contains(&lanes.len())
            || lanes.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        {
            return Err(Invalid(
                "vst3 touch group needs distinct ordered parameters",
            ));
        }
        self.edit_device(device, |entry| {
            for (parameter, spans) in lanes {
                let target = DeviceAutomationTarget::Vst3 { parameter };
                target
                    .validate()
                    .map_err(|_| Invalid("invalid grouped vst3 target"))?;
                splice_touch_lane(entry, target, Some(class), spans)?;
            }
            Ok(())
        })?;
        self.validate_device_automation()?;
        Ok(Created::None)
    }

    pub(crate) fn replace_device_automation(
        &mut self,
        device: DeviceId,
        parameter: ParameterId,
        points: Vec<AutomationPoint>,
    ) -> Result<Created, Invalid> {
        self.replace_device_automation_target(
            device,
            DeviceAutomationTarget::Parameter(parameter),
            points,
        )
    }
    pub(crate) fn replace_device_automation_target(
        &mut self,
        device: DeviceId,
        target: DeviceAutomationTarget,
        points: Vec<AutomationPoint>,
    ) -> Result<Created, Invalid> {
        target
            .validate()
            .map_err(|_| Invalid("invalid automation target identity"))?;
        if !points.is_empty() {
            validate_points(&points)?;
        }
        self.edit_device(device, move |device| {
            let vst3_class = automation_class(target, device.state())?;
            match device
                .automation
                .binary_search_by_key(&target, |lane| lane.target)
            {
                Ok(index) if points.is_empty() => {
                    device.automation.remove(index);
                }
                Ok(index) => {
                    if !device.automation[index].touch.is_empty() {
                        return Err(Invalid(
                            "clear recorded touch spans before editing the base curve",
                        ));
                    }
                    device.automation[index].points = points;
                }
                Err(index) if !points.is_empty() => {
                    if device.automation.len() == MAX_DEVICE_AUTOMATION_LANES {
                        return Err(Invalid("device automation lane limit reached"));
                    }
                    device.automation.insert(
                        index,
                        DeviceAutomation {
                            touch: Vec::new(),
                            read_selection: crate::AutomationReadSelection::Authored,
                            target,
                            vst3_class,
                            points,
                        },
                    );
                }
                Err(_) => {}
            }
            Ok(())
        })?;
        self.validate_device_automation()?;
        Ok(Created::None)
    }
}

#[cfg(test)]
mod tests;
