//! Track mixer automation, frozen track, track I/O, and device automation lane DTOs.
use super::*;

// ---------------------------------------------------------------------------
// Device automation (authored points including coincident pairs + touch spans)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReadSelectionDto {
    Authored,
    Base,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum AutomationTargetDto {
    Parameter { parameter: u32 },
    HostInputGain,
    HostOutputGain,
    HostBypass,
    Vst3 { parameter: u32, class: [u8; 16] },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum InterpolationDto {
    Step,
    Linear,
    Curve { tension_millis: i16 },
}

impl InterpolationDto {
    fn from_model(value: AutomationInterpolation) -> Self {
        match value {
            AutomationInterpolation::Step => Self::Step,
            AutomationInterpolation::Linear => Self::Linear,
            AutomationInterpolation::Curve(tension) => Self::Curve {
                tension_millis: tension.millis(),
            },
        }
    }

    fn into_model(self) -> Result<AutomationInterpolation, StorageError> {
        match self {
            Self::Step => Ok(AutomationInterpolation::Step),
            Self::Linear => Ok(AutomationInterpolation::Linear),
            Self::Curve { tension_millis } => {
                hex_project::CurveTension::from_millis(tension_millis)
                    .map(AutomationInterpolation::Curve)
                    .map_err(invalid)
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MixerPointDto {
    beat_raw: u64,
    value: f32,
    outgoing: InterpolationDto,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SendAutomationDto {
    return_track: u64,
    #[serde(deserialize_with = "read_mixer_points")]
    points: Vec<MixerPointDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct TrackMixerAutomationDto {
    pub(in super::super) track: u64,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_mixer_points"
    )]
    balance: Vec<MixerPointDto>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_mixer_points"
    )]
    mute: Vec<MixerPointDto>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "read_send_lanes"
    )]
    sends: Vec<SendAutomationDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct FrozenTrackDto {
    pub(in super::super) track: u64,
    asset: u64,
    start: u64,
    duration: u64,
    source_frames: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum TrackOutputDestinationDto {
    Default,
    Track { id: u64 },
    Return { id: u64 },
    Main,
    SendsOnly,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum InputMonitoringDto {
    In,
    Auto,
    Off,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct TrackIoDto {
    pub(in super::super) track: u64,
    output: TrackOutputDestinationDto,
    monitoring: InputMonitoringDto,
}

impl TrackIoDto {
    pub(in super::super) fn from_model(track: &Track) -> Option<Self> {
        track.has_custom_io().then(|| Self {
            track: track.id().value(),
            output: match track.output_destination() {
                hex_project::TrackOutputDestination::Default => TrackOutputDestinationDto::Default,
                hex_project::TrackOutputDestination::Track(id) => {
                    TrackOutputDestinationDto::Track { id: id.value() }
                }
                hex_project::TrackOutputDestination::Return(id) => {
                    TrackOutputDestinationDto::Return { id: id.value() }
                }
                hex_project::TrackOutputDestination::Main => TrackOutputDestinationDto::Main,
                hex_project::TrackOutputDestination::SendsOnly => {
                    TrackOutputDestinationDto::SendsOnly
                }
            },
            monitoring: match track.input_monitoring() {
                hex_project::InputMonitoring::In => InputMonitoringDto::In,
                hex_project::InputMonitoring::Auto => InputMonitoringDto::Auto,
                hex_project::InputMonitoring::Off => InputMonitoringDto::Off,
            },
        })
    }
}

impl From<TrackIoDto> for hex_project::TrackIoSnapshot {
    fn from(dto: TrackIoDto) -> Self {
        Self {
            track: dto.track,
            output: match dto.output {
                TrackOutputDestinationDto::Default => hex_project::TrackOutputDestination::Default,
                TrackOutputDestinationDto::Track { id } => {
                    hex_project::TrackOutputDestination::track_from_raw(id)
                }
                TrackOutputDestinationDto::Return { id } => {
                    hex_project::TrackOutputDestination::return_from_raw(id)
                }
                TrackOutputDestinationDto::Main => hex_project::TrackOutputDestination::Main,
                TrackOutputDestinationDto::SendsOnly => {
                    hex_project::TrackOutputDestination::SendsOnly
                }
            },
            monitoring: match dto.monitoring {
                InputMonitoringDto::In => hex_project::InputMonitoring::In,
                InputMonitoringDto::Auto => hex_project::InputMonitoring::Auto,
                InputMonitoringDto::Off => hex_project::InputMonitoring::Off,
            },
        }
    }
}

pub(in super::super) fn read_track_io<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<TrackIoDto>, D::Error> {
    bounded(d, hex_project::MAX_TRACKS)
}

fn read_mixer_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<MixerPointDto>, D::Error> {
    bounded(d, hex_project::MAX_MIXER_AUTOMATION_POINTS_PER_LANE)
}

fn read_send_lanes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<SendAutomationDto>, D::Error> {
    bounded(d, hex_project::MAX_RETURN_SENDS_PER_TRACK)
}

pub(in super::super) fn read_mixer_automation<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<TrackMixerAutomationDto>, D::Error> {
    bounded(d, hex_project::MAX_TRACKS)
}

pub(in super::super) fn read_frozen_tracks<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<FrozenTrackDto>, D::Error> {
    bounded(d, hex_project::MAX_TRACKS)
}

impl TrackMixerAutomationDto {
    pub(in super::super) fn from_model(track: &Track) -> Self {
        let map_pts = |points: &[hex_project::MixerAutomationPoint]| {
            points
                .iter()
                .map(|p| MixerPointDto {
                    beat_raw: p.beat.raw(),
                    value: p.value,
                    outgoing: InterpolationDto::from_model(p.outgoing),
                })
                .collect()
        };
        Self {
            track: track.id().value(),
            balance: map_pts(track.balance_lane().points()),
            mute: map_pts(track.mute_lane().points()),
            sends: track
                .send_lanes()
                .iter()
                .map(|(return_id, lane)| SendAutomationDto {
                    return_track: return_id.value(),
                    points: map_pts(lane.points()),
                })
                .collect(),
        }
    }

    pub(in super::super) fn into_snapshot(
        self,
    ) -> Result<hex_project::TrackMixerAutomationSnapshot, StorageError> {
        let map_pts = |points: Vec<MixerPointDto>| {
            points
                .into_iter()
                .map(|p| {
                    Ok(hex_project::MixerAutomationPoint {
                        beat: BeatTime::from_raw(p.beat_raw),
                        value: p.value,
                        outgoing: p.outgoing.into_model()?,
                    })
                })
                .collect::<Result<Vec<_>, StorageError>>()
        };
        let sends = self
            .sends
            .into_iter()
            .map(|send| {
                Ok(hex_project::SendAutomationSnapshot {
                    return_track: send.return_track,
                    points: map_pts(send.points)?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(hex_project::TrackMixerAutomationSnapshot {
            track: self.track,
            balance: map_pts(self.balance)?,
            mute: map_pts(self.mute)?,
            sends,
        })
    }
}

impl FrozenTrackDto {
    pub(in super::super) fn from_model(track: &Track) -> Option<Self> {
        track.frozen().map(|freeze| Self {
            track: track.id().value(),
            asset: freeze.asset.value(),
            start: freeze.start,
            duration: freeze.duration,
            source_frames: freeze.source_frames,
        })
    }
}

impl From<FrozenTrackDto> for hex_project::FrozenTrackSnapshot {
    fn from(dto: FrozenTrackDto) -> Self {
        Self {
            track: dto.track,
            asset: dto.asset,
            start: dto.start,
            duration: dto.duration,
            source_frames: dto.source_frames,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AutomationPointDto {
    beat_raw: u64,
    value: f32,
    outgoing: InterpolationDto,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TouchStepDto {
    beat_raw: u64,
    value: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TouchSpanDto {
    start_raw: u64,
    end_raw: u64,
    #[serde(deserialize_with = "read_touch_steps")]
    steps: Vec<TouchStepDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceAutomationDto {
    read_selection: ReadSelectionDto,
    target: AutomationTargetDto,
    #[serde(deserialize_with = "read_auto_points")]
    points: Vec<AutomationPointDto>,
    #[serde(deserialize_with = "read_touch_spans")]
    touch: Vec<TouchSpanDto>,
}

fn read_auto_points<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<AutomationPointDto>, D::Error> {
    bounded(d, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE)
}

fn read_touch_spans<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TouchSpanDto>, D::Error> {
    bounded(d, MAX_DEVICE_AUTOMATION_TOUCH_SPANS)
}

fn read_touch_steps<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<TouchStepDto>, D::Error> {
    bounded(d, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE)
}

pub(super) fn read_automation_lanes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<DeviceAutomationDto>, D::Error> {
    bounded(d, MAX_DEVICE_AUTOMATION_LANES)
}

impl DeviceAutomationDto {
    pub(super) fn from_model(lane: &DeviceAutomation) -> Result<Self, StorageError> {
        let target = match lane.target {
            DeviceAutomationTarget::Parameter(id) => AutomationTargetDto::Parameter {
                parameter: id.value(),
            },
            DeviceAutomationTarget::HostInputGain => AutomationTargetDto::HostInputGain,
            DeviceAutomationTarget::HostOutputGain => AutomationTargetDto::HostOutputGain,
            DeviceAutomationTarget::HostBypass => AutomationTargetDto::HostBypass,
            DeviceAutomationTarget::Vst3 { parameter } => AutomationTargetDto::Vst3 {
                parameter,
                class: lane
                    .vst3_class
                    .ok_or(StorageError::Invalid("vst3 automation class missing"))?,
            },
        };
        Ok(Self {
            read_selection: match lane.read_selection {
                AutomationReadSelection::Authored => ReadSelectionDto::Authored,
                AutomationReadSelection::Base => ReadSelectionDto::Base,
            },
            target,
            points: lane
                .points
                .iter()
                .map(|p| AutomationPointDto {
                    beat_raw: p.beat.raw(),
                    value: p.value.get(),
                    outgoing: InterpolationDto::from_model(p.outgoing),
                })
                .collect(),
            touch: lane
                .touch
                .iter()
                .map(|s| TouchSpanDto {
                    start_raw: s.start.raw(),
                    end_raw: s.end.raw(),
                    steps: s
                        .steps
                        .iter()
                        .map(|step| TouchStepDto {
                            beat_raw: step.beat.raw(),
                            value: step.value.get(),
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    pub(super) fn into_model(self) -> Result<DeviceAutomation, StorageError> {
        let (target, vst3_class) = match self.target {
            AutomationTargetDto::Parameter { parameter } => (
                DeviceAutomationTarget::Parameter(
                    ParameterId::new(parameter)
                        .map_err(|_| StorageError::Invalid("invalid automation parameter id"))?,
                ),
                None,
            ),
            AutomationTargetDto::HostInputGain => (DeviceAutomationTarget::HostInputGain, None),
            AutomationTargetDto::HostOutputGain => (DeviceAutomationTarget::HostOutputGain, None),
            AutomationTargetDto::HostBypass => (DeviceAutomationTarget::HostBypass, None),
            AutomationTargetDto::Vst3 { parameter, class } => {
                (DeviceAutomationTarget::Vst3 { parameter }, Some(class))
            }
        };
        let points = self
            .points
            .into_iter()
            .map(|p| {
                Ok(AutomationPoint {
                    beat: BeatTime::from_raw(p.beat_raw),
                    value: AutomationValue::new(p.value).map_err(invalid)?,
                    outgoing: p.outgoing.into_model()?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let mut total_steps = 0usize;
        let touch = self
            .touch
            .into_iter()
            .map(|s| {
                total_steps = total_steps
                    .checked_add(s.steps.len())
                    .filter(|&n| n <= MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE)
                    .ok_or(StorageError::Invalid(
                        "device automation touch points exceed lane budget",
                    ))?;
                let steps = s
                    .steps
                    .into_iter()
                    .map(|step| {
                        Ok(DeviceAutomationTouchStep {
                            beat: BeatTime::from_raw(step.beat_raw),
                            value: AutomationValue::new(step.value).map_err(invalid)?,
                        })
                    })
                    .collect::<Result<Vec<_>, StorageError>>()?;
                Ok(DeviceAutomationTouchSpan {
                    start: BeatTime::from_raw(s.start_raw),
                    end: BeatTime::from_raw(s.end_raw),
                    steps,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(DeviceAutomation {
            read_selection: match self.read_selection {
                ReadSelectionDto::Authored => AutomationReadSelection::Authored,
                ReadSelectionDto::Base => AutomationReadSelection::Base,
            },
            target,
            vst3_class,
            points,
            touch,
        })
    }
}

/// The lanes a track inside a group has for one of the group's devices.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct GroupDeviceAutomationDto {
    pub(in super::super) track: u64,
    pub(in super::super) device: u64,
    #[serde(deserialize_with = "read_automation_lanes")]
    lanes: Vec<DeviceAutomationDto>,
}

pub(in super::super) fn read_group_device_automation<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<GroupDeviceAutomationDto>, D::Error> {
    bounded(d, hex_project::MAX_DEVICES)
}

impl GroupDeviceAutomationDto {
    pub(in super::super) fn from_model(
        track: hex_project::TrackId,
        entry: &hex_project::TrackDeviceAutomation,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            track: track.value(),
            device: entry.device.value(),
            lanes: entry
                .lanes
                .iter()
                .map(DeviceAutomationDto::from_model)
                .collect::<Result<_, _>>()?,
        })
    }

    pub(in super::super) fn into_snapshot(
        self,
    ) -> Result<hex_project::TrackDeviceAutomationSnapshot, StorageError> {
        Ok(hex_project::TrackDeviceAutomationSnapshot {
            track: self.track,
            device: self.device,
            lanes: self
                .lanes
                .into_iter()
                .map(DeviceAutomationDto::into_model)
                .collect::<Result<_, _>>()?,
        })
    }
}
