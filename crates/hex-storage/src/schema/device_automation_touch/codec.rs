use super::*;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Target {
    Parameter(u32),
    HostInputGain,
    HostOutputGain,
    Vst3 { parameter: u32, class: [u8; 16] },
}
impl Target {
    fn from_lane(lane: &DeviceAutomation) -> Result<Self, StorageError> {
        Ok(match lane.target {
            DeviceAutomationTarget::Parameter(id) => Self::Parameter(id.value()),
            DeviceAutomationTarget::HostInputGain => Self::HostInputGain,
            DeviceAutomationTarget::HostOutputGain => Self::HostOutputGain,
            DeviceAutomationTarget::HostBypass => {
                return Err(StorageError::Invalid(
                    "older schema cannot save device bypass automation",
                ));
            }
            DeviceAutomationTarget::Vst3 { parameter } => Self::Vst3 {
                parameter,
                class: lane
                    .vst3_class
                    .ok_or(StorageError::Invalid("vst3 touch class missing"))?,
            },
        })
    }

    pub(super) fn decode_target(
        &self,
        version: u32,
    ) -> Result<(DeviceAutomationTarget, Option<[u8; 16]>), StorageError> {
        let class = match self {
            Self::Vst3 { class, .. }
                if matches!(
                    version,
                    crate::VST3_AUTOMATION_TOUCH_SCHEMA_VERSION
                        | EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION
                ) =>
            {
                Some(*class)
            }
            Self::Vst3 { .. } => {
                return Err(StorageError::Invalid(
                    "schema78 does not support vst3 touches",
                ));
            }
            _ => None,
        };
        let target = match self {
            Self::Parameter(id) => DeviceAutomationTarget::Parameter(
                ParameterId::new(*id)
                    .map_err(|_| StorageError::Invalid("invalid touch parameter id"))?,
            ),
            Self::HostInputGain => DeviceAutomationTarget::HostInputGain,
            Self::HostOutputGain => DeviceAutomationTarget::HostOutputGain,
            Self::Vst3 { parameter, .. } => DeviceAutomationTarget::Vst3 {
                parameter: *parameter,
            },
        };
        Ok((target, class))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lane {
    pub(super) device: u64,
    pub(super) target: Target,
    read_selection: Selection,
    pub(super) spans: Vec<Span>,
}
impl Lane {
    pub(super) fn take(device: u64, lane: &mut DeviceAutomation) -> Result<Self, StorageError> {
        Ok(Self {
            device,
            target: Target::from_lane(lane)?,
            read_selection: lane.read_selection.into(),
            spans: std::mem::take(&mut lane.touch)
                .into_iter()
                .map(|span| Span {
                    start_raw: span.start.raw(),
                    end_raw: span.end.raw(),
                    steps: span
                        .steps
                        .into_iter()
                        .map(|step| Step {
                            beat_raw: step.beat.raw(),
                            value: step.value.get(),
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    pub(super) fn into_lane(
        self,
        target: DeviceAutomationTarget,
        vst3_class: Option<[u8; 16]>,
        step_limit: usize,
    ) -> Result<DeviceAutomation, StorageError> {
        let mut points = 0usize;
        let touch = self
            .spans
            .into_iter()
            .map(|span| {
                points = points
                    .checked_add(span.steps.len())
                    .filter(|&n| n <= step_limit)
                    .ok_or(StorageError::Invalid(
                        "device automation touch points exceed the lane budget",
                    ))?;
                let steps = span
                    .steps
                    .into_iter()
                    .map(|step| {
                        Ok(DeviceAutomationTouchStep {
                            beat: BeatTime::from_raw(step.beat_raw),
                            value: AutomationValue::new(step.value)
                                .map_err(|error| StorageError::Invalid(error.0))?,
                        })
                    })
                    .collect::<Result<Vec<_>, StorageError>>()?;
                Ok(DeviceAutomationTouchSpan {
                    start: BeatTime::from_raw(span.start_raw),
                    end: BeatTime::from_raw(span.end_raw),
                    steps,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(DeviceAutomation {
            read_selection: self.read_selection.into(),
            target,
            vst3_class,
            points: Vec::new(),
            touch,
        })
    }
}
#[derive(Deserialize)]
pub(super) struct Rows(#[serde(deserialize_with = "rows")] pub(super) Vec<Lane>);

fn rows<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Lane>, D::Error> {
    device_automation::bounded_lanes(deserializer, |lane: &Lane| {
        lane.spans
            .iter()
            .fold(0usize, |sum, span| sum.saturating_add(span.steps.len()))
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Span {
    start_raw: u64,
    end_raw: u64,
    steps: Vec<Step>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    beat_raw: u64,
    value: f32,
}

pub(crate) fn contains(project: &Project) -> bool {
    project.automation_devices().any(|device| {
        device
            .automation()
            .iter()
            .any(|lane| !lane.touch.is_empty())
    })
}

pub(crate) fn contains_vst3(project: &Project) -> bool {
    project.automation_devices().any(|device| {
        device.automation().iter().any(|lane| {
            !lane.touch.is_empty() && matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
        })
    })
}

pub(crate) fn encode(project: &Project) -> Result<Value, StorageError> {
    let mut snapshot = project.snapshot();
    let mut rows = Vec::new();
    for device in device_automation::devices(&mut snapshot) {
        for lane in &mut device.automation {
            if !lane.touch.is_empty() {
                rows.push(((device.id, lane.target), Lane::take(device.id, lane)?));
            }
        }
        device.automation.retain(|lane| !lane.points.is_empty());
    }
    rows.sort_unstable_by_key(|(key, _)| *key);
    let core = Project::from_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))?;
    let mut value = super::super::vst3_automation::encode(&core)?;
    // An outer source or serial envelope owns its own version. Stamp this
    // leaf's layout even when the complete project selects a newer wrapper.
    value["version"] = if contains_vst3(project) {
        VST3_AUTOMATION_TOUCH_SCHEMA_VERSION
    } else {
        DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION
    }
    .into();
    value["device_automation_touch"] =
        serde_json::to_value(rows.into_iter().map(|(_, lane)| lane).collect::<Vec<_>>())?;
    Ok(value)
}

/// Determine the original 78/79 touch leaf from a legacy serial wrapper's
/// bounded rows. The real leaf decoder subsequently checks every row and owner.
pub(crate) fn mislabeled_bound_serial_leaf(value: &Value) -> Result<u32, StorageError> {
    let rows = value
        .as_array()
        .filter(|rows| {
            !rows.is_empty() && rows.len() <= crate::schema::device_automation::LEGACY_TOTAL_POINTS
        })
        .ok_or(StorageError::Invalid(
            "invalid legacy device touch inventory",
        ))?;
    let mut version = DEVICE_AUTOMATION_TOUCH_SCHEMA_VERSION;
    for row in rows {
        let target: Target = serde_json::from_value(
            row.get("target")
                .ok_or(StorageError::Invalid(
                    "legacy device touch target is missing",
                ))?
                .clone(),
        )?;
        if matches!(target, Target::Vst3 { .. }) {
            version = VST3_AUTOMATION_TOUCH_SCHEMA_VERSION;
        }
    }
    Ok(version)
}

pub(crate) fn decode(bytes: &[u8], version: u32) -> Result<Project, StorageError> {
    let mut value = super::super::audio_events::parse_unique(bytes)?;
    let Rows(rows) = serde_json::from_value(
        value
            .as_object_mut()
            .and_then(|root| root.remove("device_automation_touch"))
            .ok_or(StorageError::Invalid(
                "device automation touch inventory is missing",
            ))?,
    )?;
    if rows.is_empty() || rows.len() > crate::schema::device_automation::LEGACY_TOTAL_POINTS {
        return Err(StorageError::Invalid(
            "device automation touch inventory is outside its bound",
        ));
    }
    let core = super::super::vst3_automation::decode_value(value, false)?;
    let mut snapshot = core.snapshot();
    let mut by_device = BTreeMap::<u64, Vec<DeviceAutomation>>::new();
    let mut previous = None;
    for row in rows {
        let (target, vst3_class) = row.target.decode_target(version)?;
        let key = (row.device, target);
        if previous.is_some_and(|previous| previous >= key)
            || row.spans.is_empty()
            || row.spans.len() > device_automation::LEGACY_TOUCH_SPANS
        {
            return Err(StorageError::Invalid(
                "device automation touch inventory is invalid",
            ));
        }
        previous = Some(key);
        by_device.entry(row.device).or_default().push(row.into_lane(
            target,
            vst3_class,
            MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
        )?);
    }
    for source in &snapshot.native_sources {
        if source.devices.iter().any(|device| {
            by_device.get(&device.id).is_some_and(|lanes| {
                lanes
                    .iter()
                    .any(|lane| !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. }))
            })
        }) {
            return Err(StorageError::Invalid(
                "historical schema does not support native source touches",
            ));
        }
    }
    for device in device_automation::devices(&mut snapshot) {
        let Some(lanes) = by_device.remove(&device.id) else {
            continue;
        };
        for row in lanes {
            restore_lane(&mut device.automation, row, Some(false))?;
        }
    }
    if !by_device.is_empty() {
        return Err(StorageError::Invalid(
            "device automation touch device no longer exists",
        ));
    }
    Project::from_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))
}

pub(super) fn restore_lane(
    lanes: &mut Vec<DeviceAutomation>,
    row: DeviceAutomation,
    must_exceed_legacy_bound: Option<bool>,
) -> Result<(), StorageError> {
    let slot = lanes.binary_search_by_key(&row.target, |lane| lane.target);
    let base_points = slot.ok().map_or(0, |index| lanes[index].points.len());
    let exceeds_old = base_points + row.point_count() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE;
    if must_exceed_legacy_bound.is_some_and(|extended| exceeds_old != extended) {
        return Err(StorageError::Invalid(
            "device automation touch length disagrees with project format",
        ));
    }
    match slot {
        Ok(index) => {
            let base = &mut lanes[index];
            if base.read_selection != row.read_selection
                || base.vst3_class != row.vst3_class
                || !base.touch.is_empty()
            {
                return Err(StorageError::Invalid(
                    "device automation touch and base lane differ",
                ));
            }
            base.touch = row.touch;
        }
        Err(index) => lanes.insert(index, row),
    }
    Ok(())
}

pub(super) fn native_source_effects(
    project: &Project,
) -> impl Iterator<Item = &hex_project::Device> {
    project
        .native_sources()
        .iter()
        .filter(|source| source.has_valid_midi_prefix())
        .flat_map(|source| {
            source
                .pre_instrument_devices()
                .iter()
                .chain(source.post_instrument_effects().iter())
        })
}

pub(crate) fn contains_native_source_effect(project: &Project) -> bool {
    // Project validation has already excluded native touch rows on foreign devices.
    native_source_effects(project).any(|effect| {
        effect.automation().iter().any(|lane| {
            !lane.touch.is_empty() && !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
        })
    })
}

pub(crate) fn contains_native_instrument(project: &Project) -> bool {
    project.native_sources().iter().any(|source| {
        source.instrument().automation().iter().any(|lane| {
            !lane.touch.is_empty() && matches!(lane.target, DeviceAutomationTarget::Parameter(_))
        })
    })
}
