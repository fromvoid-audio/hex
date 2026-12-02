use super::*;

#[derive(Clone, Copy)]
enum Envelope {
    NativeInstrument,
    Extended,
    NativeSourceEffect(u32),
}

impl Envelope {
    const fn version(self) -> u32 {
        match self {
            Self::NativeInstrument => NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION,
            Self::Extended => EXTENDED_AUTOMATION_TOUCH_SCHEMA_VERSION,
            Self::NativeSourceEffect(version) => version,
        }
    }
    const fn fields(self) -> (&'static str, &'static str) {
        match self {
            Self::NativeInstrument => (
                "native_instrument_touch_base_version",
                "native_instrument_touch",
            ),
            Self::NativeSourceEffect(_) => (
                "native_source_effect_touch_base_version",
                "native_source_effect_touch",
            ),
            Self::Extended => (
                "extended_automation_touch_base_version",
                "extended_automation_touch",
            ),
        }
    }
    const fn step_limit(self) -> usize {
        match self {
            Self::NativeInstrument => MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
            Self::Extended | Self::NativeSourceEffect(_) => {
                MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE
            }
        }
    }

    fn owners(self, project: &Project) -> BTreeSet<u64> {
        match self {
            Self::NativeInstrument => project
                .native_sources()
                .iter()
                .map(|source| source.instrument().id().value())
                .collect(),
            Self::NativeSourceEffect(_) => native_source_effects(project)
                .map(|effect| effect.id().value())
                .collect(),
            Self::Extended => BTreeSet::new(),
        }
    }

    fn admits_target(
        self,
        owners: &BTreeSet<u64>,
        device: u64,
        target: DeviceAutomationTarget,
    ) -> bool {
        match self {
            Self::NativeInstrument => {
                owners.contains(&device) && matches!(target, DeviceAutomationTarget::Parameter(_))
            }
            Self::NativeSourceEffect(_) => {
                owners.contains(&device) && !matches!(target, DeviceAutomationTarget::Vst3 { .. })
            }
            Self::Extended => true,
        }
    }
}

fn extended_lane(lane: &DeviceAutomation) -> bool {
    !lane.touch.is_empty() && lane.point_count() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE
}

pub(crate) fn contains_extended(project: &Project) -> bool {
    project
        .automation_devices()
        .any(|device| device.automation().iter().any(extended_lane))
}

pub(crate) fn encode_native_instrument(project: &Project) -> Result<Value, StorageError> {
    encode_envelope(project, Envelope::NativeInstrument)
}

pub(crate) fn encode_extended(project: &Project) -> Result<Value, StorageError> {
    encode_envelope(project, Envelope::Extended)
}

pub(crate) fn source_effect_schema_version(project: &Project) -> u32 {
    if super::super::device_modulation::contains_operator_modulation(project) {
        SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION
    } else if super::super::device_modulation::contains_arrangement_steps(project) {
        SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION
    } else if super::super::device_modulation::contains_steps(project) {
        SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION
    } else if super::super::device_modulation::contains_adsr(project) {
        SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION
    } else if super::super::device_modulation::contains_ahd_release(project) {
        SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION
    } else if super::super::device_modulation::contains_ramp(project) {
        SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION
    } else {
        NATIVE_SOURCE_EFFECT_TOUCH_SCHEMA_VERSION
    }
}

pub(crate) fn encode_native_source_effect(project: &Project) -> Result<Value, StorageError> {
    encode_envelope(
        project,
        Envelope::NativeSourceEffect(source_effect_schema_version(project)),
    )
}

fn encode_envelope(project: &Project, envelope: Envelope) -> Result<Value, StorageError> {
    let mut snapshot = project.snapshot();
    let mut rows = Vec::new();
    let owners = envelope.owners(project);
    for device in device_automation::devices(&mut snapshot) {
        for lane in &mut device.automation {
            let include = !lane.touch.is_empty()
                && envelope.admits_target(&owners, device.id, lane.target)
                && (!matches!(envelope, Envelope::Extended) || extended_lane(lane));
            if include {
                rows.push(((device.id, lane.target), Lane::take(device.id, lane)?));
            }
        }
        device
            .automation
            .retain(|lane| !lane.points.is_empty() || !lane.touch.is_empty());
    }
    rows.sort_unstable_by_key(|(key, _)| *key);
    let core = Project::from_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))?;
    let mut value: Value = serde_json::from_slice(&crate::encode(&core)?)?;
    let base = value["version"].clone();
    value["version"] = envelope.version().into();
    let (base_field, row_field) = envelope.fields();
    value[base_field] = base;
    value[row_field] =
        serde_json::to_value(rows.into_iter().map(|(_, lane)| lane).collect::<Vec<_>>())?;
    Ok(value)
}

pub(crate) fn decode_native_instrument(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_envelope(bytes, Envelope::NativeInstrument)
}

pub(crate) fn decode_extended(bytes: &[u8]) -> Result<Project, StorageError> {
    decode_envelope(bytes, Envelope::Extended)
}

pub(crate) fn decode_native_source_effect(
    bytes: &[u8],
    version: u32,
) -> Result<Project, StorageError> {
    decode_envelope(bytes, Envelope::NativeSourceEffect(version))
}

fn decode_envelope(bytes: &[u8], envelope: Envelope) -> Result<Project, StorageError> {
    let mut value = super::super::audio_events::parse_unique(bytes)?;
    let object = value
        .as_object_mut()
        .ok_or(StorageError::Invalid("invalid automation touch project"))?;
    let (base_field, row_field) = envelope.fields();
    let base = object
        .remove(base_field)
        .and_then(|base| base.as_u64())
        .filter(|base| match envelope.version() {
            SOURCE_EFFECT_TOUCH_WITH_OPERATOR_MODULATION_SCHEMA_VERSION => {
                *base == u64::from(OPERATOR_MODULATION_SCHEMA_VERSION)
            }
            SOURCE_EFFECT_TOUCH_WITH_ARRANGEMENT_STEPS_SCHEMA_VERSION => {
                *base == u64::from(ARRANGEMENT_STEPS_SCHEMA_VERSION)
            }
            SOURCE_EFFECT_TOUCH_WITH_STEPS_SCHEMA_VERSION => {
                *base == u64::from(STEPS_MODULATOR_SCHEMA_VERSION)
            }
            SOURCE_EFFECT_TOUCH_WITH_ADSR_SCHEMA_VERSION => {
                *base == u64::from(ADSR_MODULATOR_SCHEMA_VERSION)
            }
            SOURCE_EFFECT_TOUCH_WITH_AHD_RELEASE_SCHEMA_VERSION => {
                *base == u64::from(AHD_RELEASE_MODULATOR_SCHEMA_VERSION)
            }
            SOURCE_EFFECT_TOUCH_WITH_RAMP_SCHEMA_VERSION => {
                *base == u64::from(RAMP_MODULATOR_SCHEMA_VERSION)
            }
            version => {
                (u64::from(crate::CURRENT_SCHEMA_VERSION)..u64::from(version)).contains(base)
            }
        })
        .ok_or(StorageError::Invalid(
            "invalid automation touch base schema",
        ))?;
    let Rows(rows) = serde_json::from_value(object.remove(row_field).ok_or(
        StorageError::Invalid("automation touch inventory is missing"),
    )?)?;
    if rows.is_empty() {
        return Err(StorageError::Invalid("automation touch inventory is empty"));
    }
    object.insert("version".into(), base.into());
    let core = crate::decode(&serde_json::to_vec(&value)?)?;
    let owners = envelope.owners(&core);
    let mut snapshot = core.snapshot();
    let mut by_device = BTreeMap::<u64, Vec<DeviceAutomation>>::new();
    let mut previous = None;
    for row in rows {
        let (target, class) = row.target.decode_target(envelope.version())?;
        if !envelope.admits_target(&owners, row.device, target) {
            return Err(StorageError::Invalid(match envelope {
                Envelope::NativeInstrument => "native instrument touch owner no longer exists",
                _ => "automation touch source owner or target differs from its format",
            }));
        }
        let key = (row.device, target);
        if previous.is_some_and(|previous| previous >= key)
            || row.spans.is_empty()
            || row.spans.len() > hex_project::MAX_DEVICE_AUTOMATION_TOUCH_SPANS
        {
            return Err(StorageError::Invalid("invalid automation touch lane"));
        }
        previous = Some(key);
        by_device.entry(row.device).or_default().push(row.into_lane(
            target,
            class,
            envelope.step_limit(),
        )?);
    }
    for device in device_automation::devices(&mut snapshot) {
        if let Some(rows) = by_device.remove(&device.id) {
            for row in rows {
                restore_lane(
                    &mut device.automation,
                    row,
                    match envelope {
                        Envelope::NativeInstrument => Some(false),
                        Envelope::Extended => Some(true),
                        Envelope::NativeSourceEffect(_) => None,
                    },
                )?;
            }
        }
    }
    if !by_device.is_empty() {
        return Err(StorageError::Invalid(
            "device automation touch owner no longer exists",
        ));
    }
    Project::from_snapshot(snapshot).map_err(|error| StorageError::Invalid(error.0))
}
