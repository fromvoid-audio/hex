//! Opens EQ8, which EQ replaced, as an EQ.
//!
//! The conversion runs on control data after loading and never touches a file.
//! It keeps every band, host setting, A/B state, automation lane and modulation
//! route. EQ8 band `n` becomes the EQ node with identity `first + n` in both A/B
//! states, so lanes and routes stay valid when the user switches between them.
//!
//! Two EQ8 behaviors have no exact EQ equivalent, and are reported: a shelf whose
//! type, gain or q moves (EQ8 shapes shelves by slope, not q), and a modulated
//! filter type (EQ lists the types in another order). Moving controls also glide
//! to a new value a few milliseconds differently.
//!
//! Drum pads never accepted an EQ8, so rack states need no conversion.
use hex_devices::eq::eq8::EQ8_TYPE_ID;
use hex_devices::eq::{EQ_TYPE_ID, EqState, NodeId, NodeKind, NodeParameter};
use hex_lattice_contract::{
    DeviceAutomationTarget as Target, NativeDeviceState, ParameterId, ParameterValue,
};
use hex_project::{
    AutomationInterpolation, AutomationValue, DeviceAutomation, DeviceComparison, DeviceModulation,
    DeviceSnapshot, Invalid, ModulationDestination, PortableDeviceNode, PortableDeviceUnit,
    Project, Snapshot, TrackTemplate,
};
use std::{collections::BTreeMap, sync::Arc};

const BANDS: u64 = 40;
/// EQ8 parameters per band: enabled, type, frequency, gain, q.
const FIELDS: [NodeParameter; 5] = [
    NodeParameter::Enabled,
    NodeParameter::Kind,
    NodeParameter::Frequency,
    NodeParameter::Gain,
    NodeParameter::Q,
];
/// EQ8 filter types in their stored order, as an EQ type and slope.
const KINDS: [(NodeKind, u32); 8] = [
    (NodeKind::Bell, 0),
    (NodeKind::LowShelf, 0),
    (NodeKind::HighShelf, 0),
    (NodeKind::LowCut, 0),
    (NodeKind::LowCut, 3),
    (NodeKind::HighCut, 0),
    (NodeKind::HighCut, 3),
    (NodeKind::Notch, 0),
];

/// What [`project_with_eq`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Eq8Conversion {
    pub converted: usize,
    /// Tracks holding a converted device whose sound can differ, in song order.
    pub changed_sound: Vec<String>,
}

/// The band and field that an EQ8 parameter addresses. `None` for the channel
/// mode and output gain, whose identities both devices share.
fn band_field(id: ParameterId) -> Result<Option<(usize, NodeParameter)>, Invalid> {
    if matches!(id, hex_devices::eq::MODE | hex_devices::eq::OUTPUT_GAIN) {
        return Ok(None);
    }
    let raw = id.value() as usize;
    if !(1..=BANDS as usize * FIELDS.len()).contains(&raw) {
        return Err(Invalid("unknown eq8 parameter"));
    }
    Ok(Some((
        (raw - 1) / FIELDS.len(),
        FIELDS[(raw - 1) % FIELDS.len()],
    )))
}

fn kind_index(value: AutomationValue) -> usize {
    (value.get() * (KINDS.len() - 1) as f32).round() as usize
}

/// One EQ8 and everything that addresses it.
struct Device {
    first: u64,
    /// Bands whose type, gain or q is automated or modulated.
    shape_moves: [bool; BANDS as usize],
    /// Bands switched on, or able to switch on, in either A/B state.
    audible: [bool; BANDS as usize],
    changed_sound: bool,
}

impl Device {
    fn new(first: u64) -> Self {
        Self {
            first,
            shape_moves: [false; BANDS as usize],
            audible: [false; BANDS as usize],
            changed_sound: false,
        }
    }

    fn observe(&mut self, target: Target) -> Result<(), Invalid> {
        if let Target::Parameter(id) = target
            && let Some((band, field)) = band_field(id)?
        {
            match field {
                NodeParameter::Enabled => self.audible[band] = true,
                NodeParameter::Kind | NodeParameter::Gain | NodeParameter::Q => {
                    self.shape_moves[band] = true;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn observe_routes(&mut self, modulation: &DeviceModulation) -> Result<(), Invalid> {
        modulation
            .routes()
            .iter()
            .try_for_each(|route| match route.destination {
                ModulationDestination::Device {
                    device_type,
                    target,
                    ..
                } if device_type == EQ8_TYPE_ID => self.observe(target),
                _ => Ok(()),
            })
    }

    fn observe_state(&mut self, state: &NativeDeviceState) -> Result<(), Invalid> {
        for (band, node) in decode(state, self.first)?.nodes.iter().enumerate() {
            self.audible[band] |= node.enabled;
        }
        Ok(())
    }

    fn state(&mut self, state: &NativeDeviceState) -> Result<NativeDeviceState, Invalid> {
        let mut eq = decode(state, self.first)?;
        for (band, node) in eq.nodes.iter_mut().enumerate() {
            if self.shape_moves[band] && node.use_q_shelf() {
                self.changed_sound |= self.audible[band];
            }
        }
        eq.encode()
            .and_then(|eq| eq.with_input_gain_millidb(state.input_gain_millidb()))
            .and_then(|eq| eq.with_output_gain_millidb(state.output_gain_millidb()))
            .map_err(|_| Invalid("eq8 cannot be opened as eq"))
    }

    fn body(
        &mut self,
        state: &mut NativeDeviceState,
        comparison: &mut Option<DeviceComparison>,
        modulation: &mut DeviceModulation,
    ) -> Result<(), Invalid> {
        *state = self.state(state)?;
        if let Some(stored) = comparison {
            *stored = DeviceComparison::new(stored.active(), self.state(stored.inactive())?);
        }
        *modulation = self.own_routes(modulation)?;
        Ok(())
    }

    fn node_target(&self, band: usize, field: NodeParameter) -> Result<Target, Invalid> {
        NodeId::new(self.first + band as u64)
            .and_then(|node| node.parameter(field))
            .map(Target::Parameter)
            .map_err(|_| Invalid("eq node identity is outside its range"))
    }

    fn target(&self, target: Target) -> Result<Target, Invalid> {
        match target {
            Target::Parameter(id) => {
                band_field(id)?.map_or(Ok(target), |(band, field)| self.node_target(band, field))
            }
            Target::Vst3 { .. } => Err(Invalid("eq8 has no plug-in parameters")),
            _ => Ok(target),
        }
    }

    /// Lanes stay normalized to the same ranges, except for the filter type.
    fn lanes(&mut self, lanes: &[DeviceAutomation]) -> Result<Vec<DeviceAutomation>, Invalid> {
        let mut converted = Vec::with_capacity(lanes.len());
        for lane in lanes {
            let kind_band = match lane.target {
                Target::Parameter(id) => {
                    band_field(id)?.filter(|(_, field)| *field == NodeParameter::Kind)
                }
                _ => None,
            };
            let Some((band, _)) = kind_band else {
                converted.push(DeviceAutomation {
                    target: self.target(lane.target)?,
                    ..lane.clone()
                });
                continue;
            };
            let reaches_shelf = lane
                .points
                .iter()
                .map(|point| point.value)
                .chain(
                    lane.touch
                        .iter()
                        .flat_map(|span| span.steps.iter().map(|step| step.value)),
                )
                .any(|value| {
                    matches!(
                        KINDS[kind_index(value)].0,
                        NodeKind::LowShelf | NodeKind::HighShelf
                    )
                });
            self.changed_sound |= reaches_shelf && self.audible[band];
            for field in [NodeParameter::Kind, NodeParameter::Slope] {
                let value = |old: AutomationValue| {
                    let (kind, slope) = KINDS[kind_index(old)];
                    let choice = if field == NodeParameter::Kind {
                        kind as u32
                    } else {
                        slope
                    };
                    let normalized = field
                        .normalized(ParameterValue::Choice(choice))
                        .map_err(|_| Invalid("eq filter type is outside its range"))?;
                    AutomationValue::new(normalized)
                };
                let mut mapped = DeviceAutomation {
                    target: self.node_target(band, field)?,
                    ..lane.clone()
                };
                for point in &mut mapped.points {
                    // Both devices hold a type until the next point.
                    point.outgoing = AutomationInterpolation::Step;
                    point.value = value(point.value)?;
                }
                for step in mapped.touch.iter_mut().flat_map(|span| &mut span.steps) {
                    step.value = value(step.value)?;
                }
                converted.push(mapped);
            }
        }
        converted.sort_by_key(|lane| lane.target);
        Ok(converted)
    }

    fn route_target(&mut self, target: Target) -> Result<Target, Invalid> {
        if let Target::Parameter(id) = target
            && let Some((band, NodeParameter::Kind)) = band_field(id)?
        {
            self.changed_sound |= self.audible[band];
        }
        self.target(target)
    }

    /// Routes from a device's own modulators to that device.
    fn own_routes(&mut self, modulation: &DeviceModulation) -> Result<DeviceModulation, Invalid> {
        map_routes(modulation, |destination| {
            if let ModulationDestination::Device {
                device_type,
                target,
                ..
            } = destination
                && *device_type == EQ8_TYPE_ID
            {
                *target = self.route_target(*target)?;
                *device_type = EQ_TYPE_ID;
            }
            Ok(())
        })
    }
}

fn decode(state: &NativeDeviceState, first: u64) -> Result<EqState, Invalid> {
    EqState::upgrade_legacy(state, first).map_err(|_| Invalid("eq8 state is malformed"))
}

fn map_routes(
    modulation: &DeviceModulation,
    mut map: impl FnMut(&mut ModulationDestination) -> Result<(), Invalid>,
) -> Result<DeviceModulation, Invalid> {
    let mut routes = modulation.routes().to_vec();
    for route in &mut routes {
        map(&mut route.destination)?;
    }
    DeviceModulation::new(modulation.sources().to_vec(), routes)
}

fn is_eq8(state: &NativeDeviceState) -> bool {
    state.type_id() == EQ8_TYPE_ID
}

fn project_holds_eq8(project: &Project) -> bool {
    project
        .devices()
        .flat_map(|device| device.authored_states())
        .chain(
            project
                .track_sounds()
                .iter()
                .flat_map(|sound| sound.unit.nodes().iter().map(|node| &node.state)),
        )
        .any(is_eq8)
}

/// Every stored device once.
fn stored_devices(snapshot: &mut Snapshot) -> impl Iterator<Item = &mut DeviceSnapshot> {
    snapshot
        .tracks
        .iter_mut()
        .flat_map(|track| &mut track.devices)
        .chain(
            snapshot
                .track_midi_processors
                .iter_mut()
                .map(|entry| &mut entry.device),
        )
        .chain(
            snapshot
                .return_tracks
                .iter_mut()
                .flat_map(|track| &mut track.devices),
        )
        .chain(&mut snapshot.main_devices)
        .chain(
            snapshot
                .native_sources
                .iter_mut()
                .flat_map(|source| &mut source.devices),
        )
}

/// Where the user finds a device.
fn owner_name(project: &Project, id: u64) -> &str {
    let holds = |device: &hex_project::Device| device.id().value() == id;
    project
        .tracks()
        .iter()
        .find(|track| {
            track.devices().iter().any(holds)
                || project
                    .track_sounds()
                    .iter()
                    .any(|sound| sound.track == track.id().value() && sound.devices.contains(&id))
        })
        .map(|track| track.name())
        .or_else(|| {
            project
                .return_tracks()
                .iter()
                .find(|track| track.devices().iter().any(holds))
                .map(|track| track.name())
        })
        .unwrap_or("main")
}

/// Open every EQ8 in `project` as an EQ. `None` when it holds no EQ8.
pub fn project_with_eq(project: &Project) -> Result<Option<(Project, Eq8Conversion)>, Invalid> {
    if !project_holds_eq8(project) {
        return Ok(None);
    }
    let mut report = Eq8Conversion::default();
    let mut snapshot = project.snapshot();
    let mut ids: Vec<u64> = project
        .devices()
        .filter(|device| device.state().type_id() == EQ8_TYPE_ID)
        .map(|device| device.id().value())
        .collect();
    // A stored A/B track sound uses the same device identities as the live chain.
    for sound in project.track_sounds() {
        for (id, node) in sound.devices.iter().zip(sound.unit.nodes()) {
            if node.state.type_id() == EQ8_TYPE_ID && !ids.contains(id) {
                ids.push(*id);
            }
        }
    }
    let mut devices = BTreeMap::new();
    for &id in &ids {
        devices.insert(id, Device::new(snapshot.next_id));
        snapshot.next_id = snapshot
            .next_id
            .checked_add(BANDS)
            .ok_or(Invalid("project identity space is exhausted"))?;
    }

    // Find everything that moves a band before settling any band's shape.
    for entry in stored_devices(&mut snapshot) {
        for route in entry.modulation.routes() {
            if let ModulationDestination::PeerDevice {
                device,
                device_type,
                target,
                ..
            } = route.destination
                && device_type == EQ8_TYPE_ID
                && let Some(peer) = devices.get_mut(&device.value())
            {
                peer.observe(target)?;
            }
        }
        if entry.state.type_id() == EQ8_TYPE_ID
            && let Some(device) = devices.get_mut(&entry.id)
        {
            device.observe_state(&entry.state)?;
            if let Some(comparison) = &entry.comparison {
                device.observe_state(comparison.inactive())?;
            }
            device.observe_routes(&entry.modulation)?;
            for lane in &entry.automation {
                device.observe(lane.target)?;
            }
        }
    }
    for entry in &snapshot.group_device_automation {
        if let Some(device) = devices.get_mut(&entry.device) {
            for lane in &entry.lanes {
                device.observe(lane.target)?;
            }
        }
    }
    for sound in &snapshot.track_sounds {
        for (id, node) in sound.devices.iter().zip(sound.unit.nodes()) {
            if node.state.type_id() == EQ8_TYPE_ID
                && let Some(device) = devices.get_mut(id)
            {
                device.observe_state(&node.state)?;
                device.observe_routes(&node.modulation)?;
            }
        }
    }

    for entry in stored_devices(&mut snapshot) {
        if entry.state.type_id() == EQ8_TYPE_ID
            && let Some(device) = devices.get_mut(&entry.id)
        {
            entry.automation = device.lanes(&entry.automation)?;
            device.body(
                &mut entry.state,
                &mut entry.comparison,
                &mut entry.modulation,
            )?;
        }
        entry.modulation = map_routes(&entry.modulation, |destination| {
            if let ModulationDestination::PeerDevice {
                device,
                device_type,
                target,
                ..
            } = destination
                && *device_type == EQ8_TYPE_ID
                && let Some(peer) = devices.get_mut(&device.value())
            {
                *target = peer.route_target(*target)?;
                *device_type = EQ_TYPE_ID;
            }
            Ok(())
        })?;
    }
    for entry in &mut snapshot.group_device_automation {
        if let Some(device) = devices.get_mut(&entry.device) {
            entry.lanes = device.lanes(&entry.lanes)?;
        }
    }
    for sound in &mut snapshot.track_sounds {
        let ids = &sound.devices;
        sound.unit = Arc::new(map_unit(&sound.unit, |index, node| {
            match ids.get(index).and_then(|id| devices.get_mut(id)) {
                Some(device) if node.state.type_id() == EQ8_TYPE_ID => {
                    device.body(&mut node.state, &mut node.comparison, &mut node.modulation)
                }
                _ => Ok(()),
            }
        })?);
    }

    report.converted = ids.len();
    for (id, _) in devices.iter().filter(|(_, device)| device.changed_sound) {
        let name = owner_name(project, *id).to_owned();
        if !report.changed_sound.contains(&name) {
            report.changed_sound.push(name);
        }
    }
    Ok(Some((Project::from_snapshot(snapshot)?, report)))
}

/// Convert one preset device. Its nodes start at identity 1, as in a new EQ.
fn preset_body(
    state: &mut NativeDeviceState,
    comparison: &mut Option<DeviceComparison>,
    modulation: &mut DeviceModulation,
) -> Result<(), Invalid> {
    if state.type_id() != EQ8_TYPE_ID {
        return Ok(());
    }
    let mut device = Device::new(1);
    device.observe_routes(modulation)?;
    device.body(state, comparison, modulation)
}

fn map_unit(
    unit: &PortableDeviceUnit,
    mut map: impl FnMut(usize, &mut PortableDeviceNode) -> Result<(), Invalid>,
) -> Result<PortableDeviceUnit, Invalid> {
    let mut nodes = unit.nodes().to_vec();
    for (index, node) in nodes.iter_mut().enumerate() {
        map(index, node)?;
    }
    let assets = unit.assets().to_vec();
    match unit.roots() {
        [root] => PortableDeviceUnit::new(*root, nodes, assets),
        roots => PortableDeviceUnit::new_chain(roots.to_vec(), nodes, assets),
    }
}

/// Open every EQ8 in a device or chain preset as an EQ.
pub fn unit_with_eq(unit: PortableDeviceUnit) -> Result<PortableDeviceUnit, Invalid> {
    if !unit.nodes().iter().any(|node| {
        std::iter::once(&node.state)
            .chain(node.comparison.iter().map(DeviceComparison::inactive))
            .any(is_eq8)
    }) {
        return Ok(unit);
    }
    map_unit(&unit, |_, node| {
        preset_body(&mut node.state, &mut node.comparison, &mut node.modulation)
    })
}

/// Open an EQ8 state preset as an EQ.
pub fn states_with_eq(
    mut state: NativeDeviceState,
    mut comparison: Option<DeviceComparison>,
) -> Result<(NativeDeviceState, Option<DeviceComparison>), Invalid> {
    preset_body(
        &mut state,
        &mut comparison,
        &mut DeviceModulation::default(),
    )?;
    Ok((state, comparison))
}

/// Open every EQ8 in a default track as an EQ.
pub fn track_template_with_eq(template: TrackTemplate) -> Result<TrackTemplate, Invalid> {
    TrackTemplate::new(
        template
            .units()
            .iter()
            .map(|(section, unit)| Ok((*section, unit_with_eq(unit.clone())?)))
            .collect::<Result<_, Invalid>>()?,
    )
}
