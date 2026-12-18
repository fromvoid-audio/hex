//! Device automation lane target identity, parameter metadata, display-scale
//! projection, quantization, and value formatting.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct Target {
    pub(in crate::editor) generation: u64,
    pub(in crate::editor) owner: Owner,
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) kind: DeviceAutomationTarget,
    pub(in crate::editor) class: NativeDeviceClass,
    pub(super) provider: Option<DeviceTypeId>,
    pub(super) vst3_class: Option<[u8; 16]>,
}

#[derive(Clone)]
pub(in crate::editor) struct Entry {
    pub(in crate::editor) target: Target,
    pub(in crate::editor) label: SharedString,
    pub(super) metadata: EntryMetadata,
    pub(in crate::editor) base: f32,
    pub(super) end: Option<BeatTime>,
}

pub(super) fn automation_extent(lane: &DeviceAutomation) -> Option<BeatTime> {
    lane.points
        .last()
        .map(|point| point.beat)
        .max(lane.touch.last().map(|span| span.end))
}

#[derive(Clone, Copy)]
pub(super) enum EntryMetadata {
    Provider {
        descriptor: ParameterDescriptor,
        semantics: ParameterSemantics,
    },
    HostGain,
    HostBypass,
    Vst3 {
        steps: u32,
    },
}

#[derive(Clone, Copy)]
enum DisplayScale {
    /// Display position equals canonical `AutomationValue` (`0.0..=1.0`).
    Identity,
    /// Host automation stores bypass (1 = off), but the lane shows device power.
    DevicePower,
    /// Non-identity float projection using `hex_widgets::NumericScale` so the
    /// automation lane matches the parameter's control scale.
    Float {
        min: f64,
        max: f64,
        canonical_log: bool,
        scale: hex_widgets::NumericScale,
    },
}

impl DisplayScale {
    fn for_metadata(metadata: EntryMetadata) -> Self {
        match metadata {
            EntryMetadata::Vst3 { .. } => Self::Identity,
            EntryMetadata::HostBypass => Self::DevicePower,
            EntryMetadata::HostGain => Self::Float {
                min: f64::from(HostGain::MIN_DB),
                max: f64::from(HostGain::MAX_DB),
                canonical_log: false,
                scale: hex_widgets::NumericScale::Bipolar,
            },
            EntryMetadata::Provider {
                descriptor,
                semantics,
            } => {
                let ParameterKind::Float { min, max, .. } = descriptor.kind else {
                    return Self::Identity;
                };
                if !min.is_finite() || !max.is_finite() || min >= max {
                    return Self::Identity;
                }
                let canonical_log = semantics.normalization
                    == hex_lattice_contract::ParameterNormalization::PositiveLogarithmic;
                let scale = match descriptor.presentation {
                    hex_lattice_contract::ParameterPresentation::LinearAmplitudeDecibels => {
                        hex_widgets::NumericScale::LinearAmplitudeDecibels
                    }
                    hex_lattice_contract::ParameterPresentation::Logarithmic => {
                        if canonical_log {
                            return Self::Identity;
                        }
                        hex_widgets::NumericScale::Logarithmic
                    }
                    hex_lattice_contract::ParameterPresentation::Linear
                        if min < 0.0 && max > 0.0 =>
                    {
                        if !canonical_log && (f64::from(min) + f64::from(max)).abs() <= 1.0e-6 {
                            return Self::Identity;
                        }
                        hex_widgets::NumericScale::Bipolar
                    }
                    hex_lattice_contract::ParameterPresentation::Linear => {
                        if !canonical_log {
                            return Self::Identity;
                        }
                        hex_widgets::NumericScale::Linear
                    }
                };
                Self::Float {
                    min: f64::from(min),
                    max: f64::from(max),
                    canonical_log,
                    scale,
                }
            }
        }
    }

    fn bipolar_zero_canonical(self) -> Option<f32> {
        match self {
            Self::Float {
                min,
                max,
                canonical_log: false,
                scale: hex_widgets::NumericScale::Bipolar,
            } if min < 0.0 && max > 0.0 => Some((-min / (max - min)) as f32),
            _ => None,
        }
    }

    fn spec(self) -> Option<hex_widgets::NumericSpec> {
        let Self::Float {
            min, max, scale, ..
        } = self
        else {
            return None;
        };
        let default = if scale == hex_widgets::NumericScale::Bipolar {
            0.0
        } else {
            min
        };
        hex_widgets::NumericSpec::new(min, max, default, scale, 2, None::<&str>).ok()
    }

    fn to_display(self, canonical: f32) -> f32 {
        if !canonical.is_finite() {
            return 0.0;
        }
        let clamped = f64::from(canonical.clamp(0.0, 1.0));
        if matches!(self, Self::DevicePower) {
            return 1.0 - clamped as f32;
        }
        let Self::Float {
            min,
            max,
            canonical_log,
            ..
        } = self
        else {
            return clamped as f32;
        };
        let Some(spec) = self.spec() else {
            return clamped as f32;
        };
        let value = if clamped == 0.0 {
            min
        } else if clamped == 1.0 {
            max
        } else if canonical_log {
            (min * (max / min).powf(clamped)).clamp(min, max)
        } else {
            (min * (1.0 - clamped) + max * clamped).clamp(min, max)
        };
        spec.to_normalized(value)
            .map(|position| position.clamp(0.0, 1.0) as f32)
            .unwrap_or(clamped as f32)
    }

    fn to_canonical(self, display: f32) -> Option<f32> {
        if !display.is_finite() {
            return None;
        }
        let clamped = f64::from(display.clamp(0.0, 1.0));
        if matches!(self, Self::DevicePower) {
            return Some(1.0 - clamped as f32);
        }
        let Self::Float {
            min,
            max,
            canonical_log,
            ..
        } = self
        else {
            return Some(clamped as f32);
        };
        let spec = self.spec()?;
        let value = spec.from_normalized(clamped).ok()?;
        let canonical = if value <= min {
            0.0
        } else if value >= max {
            1.0
        } else if canonical_log {
            ((value / min).ln() / (max / min).ln()).clamp(0.0, 1.0)
        } else {
            ((value - min) / (max - min)).clamp(0.0, 1.0)
        };
        Some(canonical as f32)
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct TargetKey(pub(super) DeviceAutomationTarget);
impl std::fmt::Display for TargetKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            DeviceAutomationTarget::Parameter(id) => write!(f, "{}", id.value()),
            DeviceAutomationTarget::HostInputGain => f.write_str("host-input"),
            DeviceAutomationTarget::HostOutputGain => f.write_str("host-output"),
            DeviceAutomationTarget::HostBypass => f.write_str("host-bypass"),
            DeviceAutomationTarget::Vst3 { parameter, .. } => write!(f, "vst3-{parameter}"),
        }
    }
}

pub(in crate::editor) fn device_display_name(class: NativeDeviceClass, device: &Device) -> String {
    if let Ok(view) = hex_engine::native_device_view_for_class(class, device.state()) {
        return view.name.to_string();
    }
    if device.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
        return "vst3".to_string();
    }
    if device.state().type_id().as_str() == Ok("hex.clap") {
        return "clap".to_string();
    }
    device
        .state()
        .type_id()
        .as_str()
        .map(|raw| raw.strip_prefix("hex.").unwrap_or(raw).to_ascii_lowercase())
        .unwrap_or_else(|_| "device".to_string())
}

fn source_prefix_devices(source: &hex_project::NativeSource) -> &[Device] {
    if source.has_valid_midi_prefix() {
        source.pre_instrument_devices()
    } else {
        &[]
    }
}

/// Arrangement lane row owner for a panel owner: a bound `Owner::Source(id)`
/// resolves to its receiving `Owner::Track(receiver)`; an unassigned source
/// has no Arrangement lane row.
pub(super) fn lane_owner(project: &Project, owner: Owner) -> Option<Owner> {
    match owner {
        Owner::Main => Some(Owner::Main),
        Owner::Track(id) => project.track(id).map(|_| Owner::Track(id)),
        Owner::Return(id) => project
            .return_tracks()
            .iter()
            .any(|track| track.id() == id)
            .then_some(Owner::Return(id)),
        Owner::Source(id) => project
            .native_source(id)
            .and_then(hex_project::NativeSource::receiver)
            .map(Owner::Track),
    }
}

pub(in crate::editor) fn devices(
    project: &Project,
    owner: Owner,
) -> Vec<(&Device, NativeDeviceClass)> {
    match owner {
        Owner::Track(id) => project
            .track(id)
            .map(|track| {
                let source = track
                    .source_id()
                    .and_then(|source_id| project.native_source(source_id));
                let source_prefix = source.map_or(&[][..], source_prefix_devices);
                let source_effects =
                    source.map_or(&[][..], hex_project::NativeSource::post_instrument_effects);
                track
                    .devices()
                    .iter()
                    .map(|device| (device, NativeDeviceClass::Effect))
                    .chain(
                        track
                            .instrument()
                            .map(|device| (device, NativeDeviceClass::Instrument)),
                    )
                    .chain(
                        track
                            .midi_processors()
                            .iter()
                            .map(|device| (device, NativeDeviceClass::MidiProcessor)),
                    )
                    .chain(
                        source_prefix
                            .iter()
                            .map(|device| (device, NativeDeviceClass::MidiProcessor)),
                    )
                    .chain(
                        source_effects
                            .iter()
                            .map(|device| (device, NativeDeviceClass::Effect)),
                    )
                    .collect()
            })
            .unwrap_or_default(),
        Owner::Main => project
            .main_devices()
            .iter()
            .map(|device| (device, NativeDeviceClass::Effect))
            .collect(),
        Owner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|track| track.id() == id)
            .map(|track| {
                track
                    .devices()
                    .iter()
                    .map(|device| (device, NativeDeviceClass::Effect))
                    .collect()
            })
            .unwrap_or_default(),
        Owner::Source(id) => project
            .native_source(id)
            .filter(|source| source.receiver().is_some())
            .map(|source| {
                source_prefix_devices(source)
                    .iter()
                    .map(|device| (device, NativeDeviceClass::MidiProcessor))
                    .chain(std::iter::once((
                        source.instrument(),
                        NativeDeviceClass::Instrument,
                    )))
                    .chain(
                        source
                            .post_instrument_effects()
                            .iter()
                            .map(|device| (device, NativeDeviceClass::Effect)),
                    )
                    .collect()
            })
            .unwrap_or_default(),
    }
}

pub(super) fn owner_exists(project: &Project, owner: Owner) -> bool {
    lane_owner(project, owner).is_some()
}

impl Target {
    pub(super) fn identity_current(self, project: &Project, generation: u64) -> Option<&Device> {
        if self.generation != generation {
            return None;
        }
        let (device, class) = match self.owner {
            Owner::Track(id) => {
                let track = project.track(id)?;
                if let Some(device) = track
                    .devices()
                    .iter()
                    .find(|device| device.id() == self.device)
                {
                    (device, NativeDeviceClass::Effect)
                } else if let Some(device) = track
                    .instrument()
                    .filter(|device| device.id() == self.device)
                {
                    (device, NativeDeviceClass::Instrument)
                } else if let Some(device) = track
                    .midi_processors()
                    .iter()
                    .find(|device| device.id() == self.device)
                {
                    (device, NativeDeviceClass::MidiProcessor)
                } else {
                    let source = project.native_source(track.source_id()?)?;
                    if let Some(device) = source_prefix_devices(source)
                        .iter()
                        .find(|device| device.id() == self.device)
                    {
                        (device, NativeDeviceClass::MidiProcessor)
                    } else {
                        (
                            source
                                .post_instrument_effects()
                                .iter()
                                .find(|device| device.id() == self.device)?,
                            NativeDeviceClass::Effect,
                        )
                    }
                }
            }
            Owner::Main => (
                project
                    .main_devices()
                    .iter()
                    .find(|device| device.id() == self.device)?,
                NativeDeviceClass::Effect,
            ),
            Owner::Return(id) => (
                project
                    .return_tracks()
                    .iter()
                    .find(|track| track.id() == id)?
                    .devices()
                    .iter()
                    .find(|device| device.id() == self.device)?,
                NativeDeviceClass::Effect,
            ),
            Owner::Source(id) => {
                let source = project
                    .native_source(id)
                    .filter(|source| source.receiver().is_some())?;
                if source.instrument().id() == self.device {
                    (source.instrument(), NativeDeviceClass::Instrument)
                } else if let Some(device) = source_prefix_devices(source)
                    .iter()
                    .find(|device| device.id() == self.device)
                {
                    (device, NativeDeviceClass::MidiProcessor)
                } else {
                    (
                        source
                            .post_instrument_effects()
                            .iter()
                            .find(|device| device.id() == self.device)?,
                        NativeDeviceClass::Effect,
                    )
                }
            }
        };
        (class == self.class
            && self
                .provider
                .is_none_or(|provider| device.state().type_id() == provider)
            && self
                .vst3_class
                .is_none_or(|class| vst3_automation_class(device.state()) == Some(class)))
        .then_some(device)
    }

    pub(in crate::editor) fn current(self, project: &Project, generation: u64) -> Option<&Device> {
        let device = self.identity_current(project, generation)?;
        match self.kind {
            DeviceAutomationTarget::Vst3 { .. } => self.vst3_class.is_some().then_some(device),
            _ => hex_engine::project_device_automation_target_supported(
                project,
                self.device,
                self.kind,
            )
            .then_some(device),
        }
    }

    pub(in crate::editor) fn key(self) -> TargetKey {
        TargetKey(self.kind)
    }
}

impl Entry {
    pub(in crate::editor) fn read(
        project: &Project,
        generation: u64,
        owner: Owner,
        device: DeviceId,
        kind: DeviceAutomationTarget,
    ) -> Option<Self> {
        let inventory = devices(project, owner);
        let (index, (source, class)) = inventory
            .iter()
            .enumerate()
            .find(|(_, (source, _))| source.id() == device)?;
        if !hex_engine::project_device_automation_target_supported(project, device, kind) {
            return None;
        }
        if kind == DeviceAutomationTarget::HostBypass {
            let name = device_display_name(*class, source);
            return Some(Self {
                target: Target {
                    generation,
                    owner,
                    device,
                    kind,
                    class: *class,
                    provider: None,
                    vst3_class: None,
                },
                label: format!("{name} {} · on/off", index + 1).into(),
                metadata: EntryMetadata::HostBypass,
                base: if source.bypassed() { 1.0 } else { 0.0 },
                end: source.automation_target(kind).and_then(automation_extent),
            });
        }
        let metadata = hex_engine::native_device_view_for_class(*class, source.state()).ok()?;
        let (entry_metadata, base, label) = match kind {
            DeviceAutomationTarget::Vst3 { .. } | DeviceAutomationTarget::HostBypass => {
                return None;
            }
            DeviceAutomationTarget::Parameter(parameter) => {
                let value = metadata
                    .parameters
                    .iter()
                    .find(|value| value.descriptor.id == parameter)?;
                let semantics = value.semantics?;
                (
                    EntryMetadata::Provider {
                        descriptor: value.descriptor,
                        semantics,
                    },
                    semantics
                        .normalization
                        .normalize(value.descriptor, value.value)
                        .ok()?,
                    value.descriptor.label.as_str(),
                )
            }
            DeviceAutomationTarget::HostInputGain | DeviceAutomationTarget::HostOutputGain => {
                let (millidb, label) = if kind == DeviceAutomationTarget::HostInputGain {
                    (source.state().input_gain_millidb(), "input gain")
                } else {
                    (source.state().output_gain_millidb(), "output gain")
                };
                (
                    EntryMetadata::HostGain,
                    HostGain::from_millidb(millidb).ok()?.normalized(),
                    label,
                )
            }
        };
        Some(Self {
            target: Target {
                generation,
                owner,
                device,
                kind,
                class: *class,
                provider: kind.provider_parameter().map(|_| source.state().type_id()),
                vst3_class: None,
            },
            label: format!("{} {} · {}", metadata.name, index + 1, label).into(),
            metadata: entry_metadata,
            base,
            end: source.automation_target(kind).and_then(automation_extent),
        })
    }

    pub(super) fn refreshed(&self, project: &Project, generation: u64) -> Option<Self> {
        let source = self.target.identity_current(project, generation)?;
        if matches!(self.metadata, EntryMetadata::Vst3 { .. }) {
            let mut entry = self.clone();
            entry.end = source
                .automation_target(self.target.kind)
                .and_then(automation_extent);
            return Some(entry);
        }
        Self::read(
            project,
            generation,
            self.target.owner,
            self.target.device,
            self.target.kind,
        )
    }

    /// Lane position of a control-space value; host gains travel in decibels.
    pub(super) fn normalized(&self, value: ParameterValue) -> Option<f32> {
        match (self.metadata, value) {
            (EntryMetadata::HostGain, ParameterValue::Float(db)) => {
                HostGain::from_db(db).ok().map(HostGain::normalized)
            }
            (EntryMetadata::HostBypass, ParameterValue::Bool(bypassed)) => {
                Some(if bypassed { 1.0 } else { 0.0 })
            }
            (
                EntryMetadata::HostGain | EntryMetadata::HostBypass | EntryMetadata::Vst3 { .. },
                _,
            ) => None,
            (
                EntryMetadata::Provider {
                    descriptor,
                    semantics,
                },
                value,
            ) => semantics.normalization.normalize(descriptor, value).ok(),
        }
    }

    pub(in crate::editor) fn is_discrete(&self) -> bool {
        if let EntryMetadata::Vst3 { steps } = self.metadata {
            return steps != 0;
        }
        matches!(
            self.metadata,
            EntryMetadata::HostBypass
                | EntryMetadata::Provider {
                    descriptor: ParameterDescriptor {
                        kind: ParameterKind::Bool | ParameterKind::Choice { .. },
                        ..
                    },
                    ..
                }
        )
    }

    fn display_scale(&self) -> DisplayScale {
        DisplayScale::for_metadata(self.metadata)
    }

    pub(in crate::editor) fn display_position(&self, canonical: f32) -> f32 {
        self.display_scale().to_display(canonical)
    }

    pub(super) fn canonical_from_display(&self, display: f32) -> Option<f32> {
        self.display_scale().to_canonical(display)
    }

    pub(super) fn is_display_linear(&self) -> bool {
        matches!(
            self.display_scale(),
            DisplayScale::Identity | DisplayScale::DevicePower
        )
    }

    pub(super) fn bipolar_zero_canonical(&self) -> Option<f32> {
        self.display_scale().bipolar_zero_canonical()
    }

    pub(super) fn quantize(&self, value: f32) -> Option<f32> {
        match self.metadata {
            EntryMetadata::HostGain => HostGain::from_normalized(value)
                .ok()
                .map(HostGain::normalized),
            EntryMetadata::HostBypass => (value.is_finite() && (0.0..=1.0).contains(&value))
                .then_some(if value >= 0.5 { 1.0 } else { 0.0 }),
            EntryMetadata::Vst3 { steps: 0 } => Some(value.clamp(0.0, 1.0)),
            EntryMetadata::Vst3 { steps } => {
                let steps = f64::from(steps);
                Some(((f64::from(value).clamp(0.0, 1.0) * steps).round() / steps) as f32)
            }
            EntryMetadata::Provider {
                descriptor,
                semantics,
            } => {
                let mut canonical = semantics
                    .normalization
                    .denormalize(descriptor, value.clamp(0.0, 1.0))
                    .ok()?;
                if let (
                    hex_lattice_contract::ParameterStepping::Increment(step),
                    ParameterKind::Float { min, max, .. },
                    ParameterValue::Float(value),
                ) = (semantics.stepping, descriptor.kind, canonical)
                {
                    canonical = ParameterValue::Float(
                        (min + ((value - min) / step).round() * step).clamp(min, max),
                    );
                }
                semantics
                    .normalization
                    .normalize(descriptor, canonical)
                    .ok()
            }
        }
    }

    pub(super) fn format(&self, value: f32) -> String {
        if matches!(self.metadata, EntryMetadata::Vst3 { .. }) {
            return format!("{:.1}%", value * 100.0);
        }
        if matches!(self.metadata, EntryMetadata::HostBypass) {
            return if value >= 0.5 { "off" } else { "on" }.into();
        }
        let EntryMetadata::Provider {
            descriptor,
            semantics,
        } = self.metadata
        else {
            return HostGain::from_normalized(value)
                .map(|gain| format!("{:.3} db", gain.db()))
                .unwrap_or_else(|_| "unavailable".into());
        };
        let Ok(value) = semantics.normalization.denormalize(descriptor, value) else {
            return "unavailable".into();
        };
        match (value, descriptor.kind) {
            (ParameterValue::Bool(value), _) => if value { "on" } else { "off" }.into(),
            (ParameterValue::Choice(index), ParameterKind::Choice { labels }) => labels
                .get(index as usize)
                .copied()
                .unwrap_or("unavailable")
                .into(),
            (ParameterValue::Float(value), ParameterKind::Float { unit, .. }) => {
                if descriptor.presentation
                    == hex_lattice_contract::ParameterPresentation::LinearAmplitudeDecibels
                {
                    if value == 0.0 {
                        "-inf db".into()
                    } else {
                        format!("{:.1} db", 20.0 * value.log10())
                    }
                } else {
                    format!(
                        "{value:.3}{}",
                        unit.map(|unit| format!(" {unit}")).unwrap_or_default()
                    )
                }
            }
            _ => "unavailable".into(),
        }
    }
}
