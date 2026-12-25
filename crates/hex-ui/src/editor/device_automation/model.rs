//! Device automation lane target identity, parameter metadata, display-scale
//! projection, quantization, and value formatting.
use super::*;
use hex_lattice_contract::AutomationScale;
use hex_project::TrackId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct Target {
    pub(in crate::editor) generation: u64,
    pub(in crate::editor) owner: Owner,
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) kind: DeviceAutomationTarget,
    pub(in crate::editor) class: NativeDeviceClass,
    pub(super) provider: Option<DeviceTypeId>,
    pub(super) vst3_class: Option<[u8; 16]>,
    /// The track inside a group that this lane belongs to, when `device` is the group's.
    pub(in crate::editor) inside: Option<TrackId>,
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
    /// Added to a group's control. Half way up the lane changes nothing.
    Offset,
    Vst3 {
        steps: u32,
    },
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct TargetKey(
    pub(super) DeviceAutomationTarget,
    pub(super) Option<TrackId>,
);
impl std::fmt::Display for TargetKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(track) = self.1 {
            write!(f, "track-{}-", track.value())?;
        }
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

/// The track inside a group, when `owner` is one and `device` is the group's.
pub(super) fn inside_group(project: &Project, owner: Owner, device: DeviceId) -> Option<TrackId> {
    match owner {
        Owner::Track(track) if project.automates_group_device(track, device) => Some(track),
        _ => None,
    }
}

/// Every device `owner` can automate. A track inside a group also reaches the
/// devices of the group it plays.
pub(in crate::editor) fn devices(
    project: &Project,
    owner: Owner,
) -> Vec<(&Device, NativeDeviceClass)> {
    let mut found = own_devices(project, owner);
    if let Owner::Track(id) = owner
        && let Some(group) = project.group_instrument_owner(id)
    {
        for entry in own_devices(project, Owner::Track(group)) {
            if !found.iter().any(|(device, _)| device.id() == entry.0.id()) {
                found.push(entry);
            }
        }
    }
    found
}

fn own_devices(project: &Project, owner: Owner) -> Vec<(&Device, NativeDeviceClass)> {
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
        if inside_group(project, self.owner, self.device) != self.inside {
            return None;
        }
        let (device, class) = match self.owner {
            Owner::Track(_) if self.inside.is_some() => devices(project, self.owner)
                .into_iter()
                .find(|(device, _)| device.id() == self.device)?,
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

    /// The canonical lane: the device's own, or this track's lane for a group's device.
    pub(super) fn lane(self, project: &Project) -> Option<&DeviceAutomation> {
        match self.inside {
            Some(track) => project
                .track(track)?
                .group_device_lane(self.device, self.kind),
            None => project.device(self.device)?.automation_target(self.kind),
        }
    }

    /// Whether this is a group's control that tracks inside the group automate.
    pub(super) fn is_changed_by_tracks(self, project: &Project) -> bool {
        self.inside.is_none()
            && project
                .tracks_automating(self.device, self.kind)
                .next()
                .is_some()
    }

    pub(in crate::editor) fn key(self) -> TargetKey {
        TargetKey(self.kind, self.inside)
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
        let inside = inside_group(project, owner, device);
        // Number a group's device by its place on the group.
        let index = inside
            .and_then(|track| project.group_instrument_owner(track))
            .and_then(|group| {
                own_devices(project, Owner::Track(group))
                    .iter()
                    .position(|(entry, _)| entry.id() == device)
            })
            .unwrap_or(index);
        if kind == DeviceAutomationTarget::HostBypass {
            let name = device_display_name(*class, source);
            let target = Target {
                generation,
                owner,
                device,
                kind,
                class: *class,
                provider: None,
                vst3_class: None,
                inside,
            };
            return Some(Self {
                target,
                label: format!("{name} {} · on/off", index + 1).into(),
                metadata: EntryMetadata::HostBypass,
                base: if source.bypassed() { 1.0 } else { 0.0 },
                end: target.lane(project).and_then(automation_extent),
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
        let target = Target {
            generation,
            owner,
            device,
            kind,
            class: *class,
            provider: kind.provider_parameter().map(|_| source.state().type_id()),
            vst3_class: None,
            inside,
        };
        let offset = inside.is_some() && project.automation_adds_offsets(device, kind);
        let (entry_metadata, base, label) = if offset {
            (EntryMetadata::Offset, 0.5, format!("{label} offset"))
        } else {
            (entry_metadata, base, label.to_string())
        };
        Some(Self {
            target,
            label: format!("{} {} · {}", metadata.name, index + 1, label).into(),
            metadata: entry_metadata,
            base,
            end: target.lane(project).and_then(automation_extent),
        })
    }

    pub(super) fn refreshed(&self, project: &Project, generation: u64) -> Option<Self> {
        self.target.identity_current(project, generation)?;
        if matches!(self.metadata, EntryMetadata::Vst3 { .. }) {
            let mut entry = self.clone();
            entry.end = self.target.lane(project).and_then(automation_extent);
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
                EntryMetadata::HostGain
                | EntryMetadata::HostBypass
                | EntryMetadata::Offset
                | EntryMetadata::Vst3 { .. },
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

    pub(super) fn display_scale(&self) -> AutomationScale {
        match self.metadata {
            EntryMetadata::Provider {
                descriptor,
                semantics,
            } => AutomationScale::for_parameter(descriptor, semantics.normalization),
            EntryMetadata::HostGain => AutomationScale::HOST_GAIN,
            EntryMetadata::Vst3 { .. } | EntryMetadata::HostBypass | EntryMetadata::Offset => {
                AutomationScale::IDENTITY
            }
        }
    }

    pub(in crate::editor) fn display_position(&self, canonical: f32) -> f32 {
        if !canonical.is_finite() {
            return 0.0;
        }
        // The lane shows power, while the stored switch represents bypass.
        if matches!(self.metadata, EntryMetadata::HostBypass) {
            return 1.0 - canonical.clamp(0.0, 1.0);
        }
        self.display_scale().position(f64::from(canonical)) as f32
    }

    pub(super) fn canonical_from_display(&self, display: f32) -> Option<f32> {
        if !display.is_finite() {
            return None;
        }
        if matches!(self.metadata, EntryMetadata::HostBypass) {
            return Some(1.0 - display.clamp(0.0, 1.0));
        }
        Some(self.display_scale().normalized(f64::from(display)) as f32)
    }

    pub(super) fn quantize(&self, value: f32) -> Option<f32> {
        match self.metadata {
            EntryMetadata::HostGain => HostGain::from_normalized(value)
                .ok()
                .map(HostGain::normalized),
            EntryMetadata::HostBypass => (value.is_finite() && (0.0..=1.0).contains(&value))
                .then_some(if value >= 0.5 { 1.0 } else { 0.0 }),
            // Tenths of a percent, so that no change can be hit exactly.
            EntryMetadata::Offset => Some((value.clamp(0.0, 1.0) * 2000.0).round() / 2000.0),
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
        if matches!(self.metadata, EntryMetadata::Offset) {
            let offset = (value - 0.5) * 200.0;
            return if offset.abs() < 0.05 {
                "0%".into()
            } else {
                format!("{offset:+.1}%")
            };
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
