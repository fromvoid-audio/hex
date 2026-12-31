//! Serde wire DTOs and bounded deserializers for the unified capability-manifest schema.
use super::audio::{AliasesDe, AliasesSer, SessionDe, SessionSer};
use super::devices::{
    AssetDe, AssetSer, AudioFeedDto, DeviceDe, DeviceOutputRouteDto, DeviceSer, FrozenTrackDto,
    GroupDeviceAutomationDto, LocatorDe, LocatorSer, LoopRegionDto, MeterPointDto, MidiRouteDto,
    NativeSourceDe, NativeSourceSer, ProvenanceDe, ProvenanceSer, ReturnFeedDto, ReturnTrackDe,
    ReturnTrackSer, SampleRateModeDto, SectionDe, SectionSer, SidechainDto, TempoPointDto, TrackDe,
    TrackIoDto, TrackMixerAutomationDto, TrackSer, TuningDto, read_audio_feeds,
    read_device_output_routes, read_frozen_tracks, read_group_device_automation, read_locators,
    read_main_devices, read_midi_routes, read_mixer_automation, read_return_feeds, read_sections,
    read_sidechains, read_track_io,
};
use super::groove::{GrooveDto, read_links, read_pool};
use super::scene_metronome::{MetronomeSettingsDto, SceneMetronomeDto};
use super::{SliceSeq, bounded, required_option};
use crate::StorageError;
use hex_project::{
    ClipFollowTargetSnapshot, MAX_ASSETS, MAX_METER_POINTS, MAX_NATIVE_SOURCES, MAX_RETURN_TRACKS,
    MAX_TEMPO_POINTS, MAX_TRACKS, MeterPoint, TempoPoint,
};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SoundDto {
    track: u64,
    slot_b: bool,
    #[serde(deserialize_with = "read_sound_ids")]
    devices: Vec<u64>,
    unit: crate::preset::unit::Envelope,
}
fn read_sounds<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<SoundDto>, D::Error> {
    bounded(d, 2 * MAX_TRACKS)
}
fn read_review_markers<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    let markers = bounded(d, hex_project::MAX_ARRANGEMENT_LOCATORS)?;
    if markers.is_empty() {
        return Err(serde::de::Error::custom(
            "empty review marker lists must be omitted",
        ));
    }
    Ok(markers)
}
fn read_sound_ids<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    bounded(d, hex_project::MAX_PORTABLE_DEVICE_UNIT_NODES)
}
impl SoundDto {
    pub(super) fn from_model(sound: &hex_project::TrackSound) -> Result<Self, crate::StorageError> {
        Ok(Self {
            track: sound.track,
            slot_b: sound.slot == hex_project::DeviceVariant::B,
            devices: sound.devices.clone(),
            unit: crate::preset::unit::envelope_for(&sound.unit)
                .map_err(|_| crate::StorageError::Invalid("cannot encode track sound"))?,
        })
    }
    pub(super) fn into_model(self) -> Result<hex_project::TrackSound, crate::StorageError> {
        use hex_project::DeviceVariant;
        Ok(hex_project::TrackSound {
            track: self.track,
            slot: if self.slot_b {
                DeviceVariant::B
            } else {
                DeviceVariant::A
            },
            devices: self.devices,
            unit: std::sync::Arc::new(
                crate::preset::unit::unit_from(self.unit)
                    .map_err(|_| crate::StorageError::Invalid("invalid track sound unit"))?,
            ),
        })
    }
}

fn read_capabilities<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    bounded(d, 256)
}

fn read_assets<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AssetDe<'de>>, D::Error> {
    bounded(d, MAX_ASSETS)
}

fn read_tracks<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<TrackDe<'de>>, D::Error> {
    bounded(d, MAX_TRACKS)
}

fn read_return_tracks<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<ReturnTrackDe<'de>>, D::Error> {
    bounded(d, MAX_RETURN_TRACKS)
}

fn read_native_sources<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<NativeSourceDe<'de>>, D::Error> {
    bounded(d, MAX_NATIVE_SOURCES)
}

pub(super) fn read_tempo_points<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Vec<TempoPointDto>, D::Error> {
    bounded(d, MAX_TEMPO_POINTS)
}

fn read_meter_points<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<MeterPointDto>, D::Error> {
    bounded(d, MAX_METER_POINTS)
}

/// Every non-default [`hex_project::AutomationWriteStyle`]; touch is omitted.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AutomationWriteStyleDto {
    Latch,
}

impl AutomationWriteStyleDto {
    pub(super) fn saved(style: hex_project::AutomationWriteStyle) -> Option<Self> {
        match style {
            hex_project::AutomationWriteStyle::Touch => None,
            hex_project::AutomationWriteStyle::Latch => Some(Self::Latch),
        }
    }
}

impl From<AutomationWriteStyleDto> for hex_project::AutomationWriteStyle {
    fn from(style: AutomationWriteStyleDto) -> Self {
        match style {
            AutomationWriteStyleDto::Latch => Self::Latch,
        }
    }
}

#[derive(Serialize)]
pub(super) struct ProjectSer<'a> {
    pub(super) sample_rate: u32,
    pub(super) sample_rate_mode: SampleRateModeDto,
    pub(super) next_id: u64,
    pub(super) master_gain: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) target_gain_db: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) automation_write_style: Option<AutomationWriteStyleDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) metronome_settings: Option<MetronomeSettingsDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) scene_metronome: Option<SceneMetronomeDto<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) groove_pool: Vec<GrooveDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) groove_links: Vec<(u64, usize)>,
    pub(super) loop_region: Option<LoopRegionDto>,
    pub(super) tempo_points: SliceSeq<'a, TempoPoint, TempoPointDto>,
    pub(super) meter_points: SliceSeq<'a, MeterPoint, MeterPointDto>,
    pub(super) tuning: TuningDto,
    pub(super) import_provenance: Option<ProvenanceSer<'a>>,
    pub(super) assets: Vec<AssetSer<'a>>,
    pub(super) native_sources: Vec<NativeSourceSer<'a>>,
    pub(super) tracks: Vec<TrackSer<'a>>,
    pub(super) return_tracks: Vec<ReturnTrackSer<'a>>,
    pub(super) main_devices: Vec<DeviceSer>,
    pub(super) session: SessionSer<'a>,
    pub(super) aliases: AliasesSer<'a>,
    pub(super) return_feeds: SliceSeq<'a, hex_project::ReturnFeed, ReturnFeedDto>,
    pub(super) audio_feeds: SliceSeq<'a, hex_project::AudioFeed, AudioFeedDto>,
    pub(super) midi_routes: SliceSeq<'a, hex_project::MidiRoute, MidiRouteDto>,
    pub(super) sidechains: SliceSeq<'a, hex_project::SidechainRoute, SidechainDto>,
    pub(super) arrangement_sections: SliceSeq<'a, hex_project::ArrangementSection, SectionSer<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) track_sounds: Vec<SoundDto>,
    #[serde(skip_serializing_if = "<[u64]>::is_empty")]
    pub(super) review_markers: &'a [u64],
    pub(super) arrangement_locators: SliceSeq<'a, hex_project::ArrangementLocator, LocatorSer<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) mixer_automation: Vec<TrackMixerAutomationDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) group_device_automation: Vec<GroupDeviceAutomationDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) frozen_tracks: Vec<FrozenTrackDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) track_io: Vec<TrackIoDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) scene_follow_actions: Vec<SceneFollowActionDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) clip_follow_actions: Vec<ClipFollowActionDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) scene_lead_ins: Vec<SceneLeadInDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) scene_recalls: Vec<SceneRecallDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) console_pads: Vec<ConsolePadDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) track_midi_processors: Vec<TrackMidiProcessorSer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) device_chain_out_sections: Vec<DeviceChainOutSectionDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) group_track_limits: Vec<GroupTrackLimitDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) solo_locked_tracks: Vec<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) processing_bypassed_tracks: Vec<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) main_processing_bypassed: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) main_mono: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) automation_modes: Vec<AutomationModeEntryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reference_track: Option<ReferenceTrackDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) device_output_routes: Vec<DeviceOutputRouteDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) auto_first_section: Option<AutoFirstSectionDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) tag_colors: Vec<(&'a str, &'static str)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) mark_types: Vec<MarkTypeDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) track_focal_ranges: Vec<TrackFocalRangesDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DeviceChainOwnerDto {
    Main,
    Return { id: u64 },
    Track { id: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeviceChainOutSectionDto {
    pub(super) owner: DeviceChainOwnerDto,
    pub(super) count: usize,
}

impl From<hex_project::DeviceChainOutSectionSnapshot> for DeviceChainOutSectionDto {
    fn from(entry: hex_project::DeviceChainOutSectionSnapshot) -> Self {
        let owner = match entry.owner {
            hex_project::DeviceChainOwnerSnapshot::Main => DeviceChainOwnerDto::Main,
            hex_project::DeviceChainOwnerSnapshot::Return(id) => DeviceChainOwnerDto::Return { id },
            hex_project::DeviceChainOwnerSnapshot::Track(id) => DeviceChainOwnerDto::Track { id },
        };
        Self {
            owner,
            count: entry.count,
        }
    }
}

impl From<DeviceChainOutSectionDto> for hex_project::DeviceChainOutSectionSnapshot {
    fn from(entry: DeviceChainOutSectionDto) -> Self {
        let owner = match entry.owner {
            DeviceChainOwnerDto::Main => hex_project::DeviceChainOwnerSnapshot::Main,
            DeviceChainOwnerDto::Return { id } => hex_project::DeviceChainOwnerSnapshot::Return(id),
            DeviceChainOwnerDto::Track { id } => hex_project::DeviceChainOwnerSnapshot::Track(id),
        };
        Self {
            owner,
            count: entry.count,
        }
    }
}

fn read_device_chain_out_sections<'de, D>(
    deserializer: D,
) -> Result<Vec<DeviceChainOutSectionDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(
        deserializer,
        hex_project::MAX_TRACKS + hex_project::MAX_RETURN_TRACKS + 1,
    )
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AutomationModeDto {
    Off,
    Read,
    Touch,
    Latch,
    Write,
}

impl From<hex_project::AutomationMode> for AutomationModeDto {
    fn from(mode: hex_project::AutomationMode) -> Self {
        match mode {
            hex_project::AutomationMode::Off => Self::Off,
            hex_project::AutomationMode::Read => Self::Read,
            hex_project::AutomationMode::Touch => Self::Touch,
            hex_project::AutomationMode::Latch => Self::Latch,
            hex_project::AutomationMode::Write => Self::Write,
        }
    }
}

impl From<AutomationModeDto> for hex_project::AutomationMode {
    fn from(mode: AutomationModeDto) -> Self {
        match mode {
            AutomationModeDto::Off => Self::Off,
            AutomationModeDto::Read => Self::Read,
            AutomationModeDto::Touch => Self::Touch,
            AutomationModeDto::Latch => Self::Latch,
            AutomationModeDto::Write => Self::Write,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AutomationModeEntryDto {
    pub(super) owner: DeviceChainOwnerDto,
    pub(super) mode: AutomationModeDto,
}

impl From<hex_project::AutomationModeSnapshot> for AutomationModeEntryDto {
    fn from(entry: hex_project::AutomationModeSnapshot) -> Self {
        let owner = match entry.owner {
            hex_project::AutomationModeOwnerSnapshot::Main => DeviceChainOwnerDto::Main,
            hex_project::AutomationModeOwnerSnapshot::Return(id) => {
                DeviceChainOwnerDto::Return { id }
            }
            hex_project::AutomationModeOwnerSnapshot::Track(id) => {
                DeviceChainOwnerDto::Track { id }
            }
        };
        Self {
            owner,
            mode: entry.mode.into(),
        }
    }
}

impl From<AutomationModeEntryDto> for hex_project::AutomationModeSnapshot {
    fn from(entry: AutomationModeEntryDto) -> Self {
        let owner = match entry.owner {
            DeviceChainOwnerDto::Main => hex_project::AutomationModeOwnerSnapshot::Main,
            DeviceChainOwnerDto::Return { id } => {
                hex_project::AutomationModeOwnerSnapshot::Return(id)
            }
            DeviceChainOwnerDto::Track { id } => {
                hex_project::AutomationModeOwnerSnapshot::Track(id)
            }
        };
        Self {
            owner,
            mode: entry.mode.into(),
        }
    }
}

fn read_automation_modes<'de, D>(deserializer: D) -> Result<Vec<AutomationModeEntryDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_AUTOMATION_MODE_ENTRIES)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GroupTrackLimitDto {
    pub(super) track: u64,
    pub(super) limit: u16,
}

impl From<hex_project::GroupTrackLimitSnapshot> for GroupTrackLimitDto {
    fn from(entry: hex_project::GroupTrackLimitSnapshot) -> Self {
        Self {
            track: entry.track,
            limit: entry.limit,
        }
    }
}

impl From<GroupTrackLimitDto> for hex_project::GroupTrackLimitSnapshot {
    fn from(entry: GroupTrackLimitDto) -> Self {
        Self {
            track: entry.track,
            limit: entry.limit,
        }
    }
}

fn read_group_track_limits<'de, D>(deserializer: D) -> Result<Vec<GroupTrackLimitDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, MAX_TRACKS)
}

fn read_solo_locked_tracks<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, MAX_TRACKS)
}

fn read_processing_bypassed_tracks<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, MAX_TRACKS)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MarkTypeDto {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) color: String,
}

fn read_tag_colors<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    bounded(d, hex_project::MAX_PROJECT_TAG_COLORS)
}

fn read_mark_types<'de, D>(deserializer: D) -> Result<Vec<MarkTypeDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_MARK_TYPES)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FocalRangeDto {
    pub(super) start_raw: u64,
    pub(super) end_raw: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mark_type: Option<u64>,
}

fn read_focal_ranges<'de, D>(deserializer: D) -> Result<Vec<FocalRangeDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_FOCAL_RANGES_PER_TRACK)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackFocalRangesDto {
    pub(super) track: u64,
    #[serde(deserialize_with = "read_focal_ranges")]
    pub(super) ranges: Vec<FocalRangeDto>,
}

fn read_track_focal_ranges<'de, D>(deserializer: D) -> Result<Vec<TrackFocalRangesDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, MAX_TRACKS)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum AutoFirstSectionDto {
    Armed,
    Active { section: u64 },
}

impl AutoFirstSectionDto {
    pub(super) fn from_model(state: hex_project::AutoFirstSection) -> Option<Self> {
        match state {
            hex_project::AutoFirstSection::Manual => None,
            hex_project::AutoFirstSection::Armed => Some(Self::Armed),
            hex_project::AutoFirstSection::Active(id) => Some(Self::Active {
                section: id.value(),
            }),
        }
    }

    pub(super) fn into_snapshot(self) -> hex_project::AutoFirstSectionSnapshot {
        match self {
            Self::Armed => hex_project::AutoFirstSectionSnapshot::Armed,
            Self::Active { section } => hex_project::AutoFirstSectionSnapshot::Active(section),
        }
    }
}

#[derive(Serialize)]
pub(super) struct TrackMidiProcessorSer {
    pub(super) track: u64,
    pub(super) device: DeviceSer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackMidiProcessorDe<'a> {
    pub(super) track: u64,
    #[serde(borrow)]
    pub(super) device: DeviceDe<'a>,
}

fn read_track_midi_processors<'de, D>(
    deserializer: D,
) -> Result<Vec<TrackMidiProcessorDe<'de>>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(
        deserializer,
        MAX_TRACKS * hex_project::MAX_MIDI_PROCESSORS_PER_TRACK,
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneFollowActionDto {
    pub(super) scene: u64,
    pub(super) after_bars: u16,
}

/// With neither `target` nor `pool` the clip starts the next one on its track.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClipFollowActionDto {
    pub(super) clip: u64,
    pub(super) passes: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pool: Option<ClipFollowPoolDto>,
}

/// Which clips of the pool can start: every one, or every other one.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClipFollowPoolDto {
    Any,
    Other,
}

impl ClipFollowActionDto {
    pub(super) fn new(entry: hex_project::ClipFollowActionSnapshot) -> Self {
        let (target, pool) = match entry.target {
            ClipFollowTargetSnapshot::Next => (None, None),
            ClipFollowTargetSnapshot::Clip(clip) => (Some(clip), None),
            ClipFollowTargetSnapshot::Pool { repeat: true } => (None, Some(ClipFollowPoolDto::Any)),
            ClipFollowTargetSnapshot::Pool { repeat: false } => {
                (None, Some(ClipFollowPoolDto::Other))
            }
        };
        Self {
            clip: entry.clip,
            passes: entry.passes,
            target,
            pool,
        }
    }

    pub(super) fn into_snapshot(
        self,
    ) -> Result<hex_project::ClipFollowActionSnapshot, StorageError> {
        let target = match (self.target, self.pool) {
            (None, None) => ClipFollowTargetSnapshot::Next,
            (Some(clip), None) => ClipFollowTargetSnapshot::Clip(clip),
            (None, Some(pool)) => ClipFollowTargetSnapshot::Pool {
                repeat: matches!(pool, ClipFollowPoolDto::Any),
            },
            (Some(_), Some(_)) => {
                return Err(StorageError::Invalid(
                    "a clip follow action has both a clip and a pool",
                ));
            }
        };
        Ok(hex_project::ClipFollowActionSnapshot {
            clip: self.clip,
            passes: self.passes,
            target,
        })
    }
}

fn read_clip_follow_actions<'de, D>(deserializer: D) -> Result<Vec<ClipFollowActionDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_SESSION_CELLS)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneLeadInDto {
    pub(super) scene: u64,
    pub(super) clip: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConsolePadControlDto {
    Note(u8),
    Controller(u8),
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConsolePadActionDto {
    LaunchScene(u64),
    LaunchClip(u64),
    LaunchSelected,
    RecordSelected,
    StopSelected,
    CancelSelected,
    StopAll,
    CancelQueued,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConsolePadDto {
    port: u32,
    port_name: String,
    channel: u8,
    control: ConsolePadControlDto,
    action: ConsolePadActionDto,
}

impl From<hex_project::ConsolePadSnapshot> for ConsolePadDto {
    fn from(pad: hex_project::ConsolePadSnapshot) -> Self {
        use hex_project::{ConsolePadAction as Action, ConsolePadControl as Control};
        Self {
            port: pad.port,
            port_name: pad.port_name,
            channel: pad.channel,
            control: match pad.control {
                Control::Note(number) => ConsolePadControlDto::Note(number),
                Control::Controller(number) => ConsolePadControlDto::Controller(number),
            },
            action: match pad.action {
                Action::LaunchScene(scene) => ConsolePadActionDto::LaunchScene(scene),
                Action::LaunchClip(clip) => ConsolePadActionDto::LaunchClip(clip),
                Action::LaunchSelected => ConsolePadActionDto::LaunchSelected,
                Action::RecordSelected => ConsolePadActionDto::RecordSelected,
                Action::StopSelected => ConsolePadActionDto::StopSelected,
                Action::CancelSelected => ConsolePadActionDto::CancelSelected,
                Action::StopAll => ConsolePadActionDto::StopAll,
                Action::CancelQueued => ConsolePadActionDto::CancelQueued,
            },
        }
    }
}

impl From<ConsolePadDto> for hex_project::ConsolePadSnapshot {
    fn from(pad: ConsolePadDto) -> Self {
        use hex_project::{ConsolePadAction as Action, ConsolePadControl as Control};
        Self {
            port: pad.port,
            port_name: pad.port_name,
            channel: pad.channel,
            control: match pad.control {
                ConsolePadControlDto::Note(number) => Control::Note(number),
                ConsolePadControlDto::Controller(number) => Control::Controller(number),
            },
            action: match pad.action {
                ConsolePadActionDto::LaunchScene(scene) => Action::LaunchScene(scene),
                ConsolePadActionDto::LaunchClip(clip) => Action::LaunchClip(clip),
                ConsolePadActionDto::LaunchSelected => Action::LaunchSelected,
                ConsolePadActionDto::RecordSelected => Action::RecordSelected,
                ConsolePadActionDto::StopSelected => Action::StopSelected,
                ConsolePadActionDto::CancelSelected => Action::CancelSelected,
                ConsolePadActionDto::StopAll => Action::StopAll,
                ConsolePadActionDto::CancelQueued => Action::CancelQueued,
            },
        }
    }
}

fn read_console_pads<'de, D>(deserializer: D) -> Result<Vec<ConsolePadDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_CONSOLE_PADS)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SceneRecallTargetDto {
    Gain(u64),
    Balance(u64),
    Mute(u64),
    Send { track: u64, to: u64 },
    Parameter { device: u64, id: u32 },
    InputGain(u64),
    OutputGain(u64),
    Bypass(u64),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneRecallValueDto {
    target: SceneRecallTargetDto,
    value: f32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneRecallDto {
    scene: u64,
    #[serde(deserialize_with = "read_scene_recall_values")]
    values: Vec<SceneRecallValueDto>,
    #[serde(default, skip_serializing_if = "no_bars")]
    pub(super) morph_bars: u16,
}

fn no_bars(bars: &u16) -> bool {
    *bars == 0
}

impl SceneRecallDto {
    pub(super) fn from_model(
        entry: hex_project::SceneRecallSnapshot,
    ) -> Result<Self, StorageError> {
        use SceneRecallTargetDto as Dto;
        use hex_lattice_contract::DeviceAutomationTarget as Control;
        use hex_project::SceneRecallTarget as Target;
        let values = entry.values.into_iter().map(|value| {
            let target = match value.target {
                Target::Gain(track) => Dto::Gain(track),
                Target::Balance(track) => Dto::Balance(track),
                Target::Mute(track) => Dto::Mute(track),
                Target::Send(track, to) => Dto::Send { track, to },
                Target::Device(device, Control::Parameter(id)) => Dto::Parameter {
                    device,
                    id: id.value(),
                },
                Target::Device(device, Control::HostInputGain) => Dto::InputGain(device),
                Target::Device(device, Control::HostOutputGain) => Dto::OutputGain(device),
                Target::Device(device, Control::HostBypass) => Dto::Bypass(device),
                Target::Device(_, Control::Vst3 { .. }) => {
                    return Err(StorageError::Invalid(
                        "scenes cannot set plug-in parameters",
                    ));
                }
            };
            Ok(SceneRecallValueDto {
                target,
                value: value.value,
            })
        });
        Ok(Self {
            scene: entry.scene,
            values: values.collect::<Result<_, _>>()?,
            morph_bars: entry.morph_bars,
        })
    }

    pub(super) fn into_model(self) -> Result<hex_project::SceneRecallSnapshot, StorageError> {
        use SceneRecallTargetDto as Dto;
        use hex_lattice_contract::DeviceAutomationTarget as Control;
        use hex_project::SceneRecallTarget as Target;
        let values = self.values.into_iter().map(|value| {
            let target = match value.target {
                Dto::Gain(track) => Target::Gain(track),
                Dto::Balance(track) => Target::Balance(track),
                Dto::Mute(track) => Target::Mute(track),
                Dto::Send { track, to } => Target::Send(track, to),
                Dto::Parameter { device, id } => {
                    let id = hex_lattice_contract::ParameterId::new(id)
                        .map_err(|_| StorageError::Invalid("invalid scene value parameter"))?;
                    Target::Device(device, Control::Parameter(id))
                }
                Dto::InputGain(device) => Target::Device(device, Control::HostInputGain),
                Dto::OutputGain(device) => Target::Device(device, Control::HostOutputGain),
                Dto::Bypass(device) => Target::Device(device, Control::HostBypass),
            };
            Ok(hex_project::SceneRecallValueSnapshot {
                target,
                value: value.value,
            })
        });
        Ok(hex_project::SceneRecallSnapshot {
            scene: self.scene,
            values: values.collect::<Result<_, StorageError>>()?,
            morph_bars: self.morph_bars,
        })
    }
}

fn read_scene_recall_values<'de, D>(deserializer: D) -> Result<Vec<SceneRecallValueDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_SCENE_RECALL_VALUES)
}

fn read_scene_recalls<'de, D>(deserializer: D) -> Result<Vec<SceneRecallDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_SCENES)
}

fn read_scene_lead_ins<'de, D>(deserializer: D) -> Result<Vec<SceneLeadInDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_SCENES)
}

fn read_scene_follow_actions<'de, D>(deserializer: D) -> Result<Vec<SceneFollowActionDto>, D::Error>
where
    D: Deserializer<'de>,
{
    bounded(deserializer, hex_project::MAX_SCENES)
}

#[derive(Serialize)]
pub(super) struct DocumentSer<'a> {
    pub(super) format: &'static str,
    pub(super) version: u32,
    pub(super) capabilities: Vec<&'static str>,
    pub(super) project: ProjectSer<'a>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectDe<'a> {
    pub(super) sample_rate: u32,
    pub(super) sample_rate_mode: SampleRateModeDto,
    pub(super) next_id: u64,
    pub(super) master_gain: f32,
    #[serde(default)]
    pub(super) target_gain_db: Option<f32>,
    #[serde(default)]
    pub(super) automation_write_style: Option<AutomationWriteStyleDto>,
    #[serde(default)]
    pub(super) metronome_settings: Option<MetronomeSettingsDto>,
    #[serde(default, borrow)]
    pub(super) scene_metronome: Option<SceneMetronomeDto<'a>>,
    #[serde(default, deserialize_with = "read_pool")]
    pub(super) groove_pool: Vec<GrooveDto>,
    #[serde(default, deserialize_with = "read_links")]
    pub(super) groove_links: Vec<(u64, usize)>,
    #[serde(deserialize_with = "required_option")]
    pub(super) loop_region: Option<LoopRegionDto>,
    #[serde(deserialize_with = "read_tempo_points")]
    pub(super) tempo_points: Vec<TempoPointDto>,
    #[serde(deserialize_with = "read_meter_points")]
    pub(super) meter_points: Vec<MeterPointDto>,
    pub(super) tuning: TuningDto,
    #[serde(borrow, deserialize_with = "required_option")]
    pub(super) import_provenance: Option<ProvenanceDe<'a>>,
    #[serde(borrow, deserialize_with = "read_assets")]
    pub(super) assets: Vec<AssetDe<'a>>,
    #[serde(borrow, deserialize_with = "read_native_sources")]
    pub(super) native_sources: Vec<NativeSourceDe<'a>>,
    #[serde(borrow, deserialize_with = "read_tracks")]
    pub(super) tracks: Vec<TrackDe<'a>>,
    #[serde(borrow, deserialize_with = "read_return_tracks")]
    pub(super) return_tracks: Vec<ReturnTrackDe<'a>>,
    #[serde(borrow, deserialize_with = "read_main_devices")]
    pub(super) main_devices: Vec<DeviceDe<'a>>,
    pub(super) session: SessionDe,
    pub(super) aliases: AliasesDe,
    #[serde(deserialize_with = "read_return_feeds")]
    pub(super) return_feeds: Vec<ReturnFeedDto>,
    #[serde(deserialize_with = "read_audio_feeds")]
    pub(super) audio_feeds: Vec<AudioFeedDto>,
    #[serde(deserialize_with = "read_midi_routes")]
    pub(super) midi_routes: Vec<MidiRouteDto>,
    #[serde(deserialize_with = "read_sidechains")]
    pub(super) sidechains: Vec<SidechainDto>,
    #[serde(borrow, deserialize_with = "read_sections")]
    pub(super) arrangement_sections: Vec<SectionDe<'a>>,
    #[serde(default, deserialize_with = "read_sounds")]
    pub(super) track_sounds: Vec<SoundDto>,
    #[serde(default, deserialize_with = "read_review_markers")]
    pub(super) review_markers: Vec<u64>,
    #[serde(borrow, deserialize_with = "read_locators")]
    pub(super) arrangement_locators: Vec<LocatorDe<'a>>,
    #[serde(default, deserialize_with = "read_group_device_automation")]
    pub(super) group_device_automation: Vec<GroupDeviceAutomationDto>,
    #[serde(default, deserialize_with = "read_mixer_automation")]
    pub(super) mixer_automation: Vec<TrackMixerAutomationDto>,
    #[serde(default, deserialize_with = "read_frozen_tracks")]
    pub(super) frozen_tracks: Vec<FrozenTrackDto>,
    #[serde(default, deserialize_with = "read_track_io")]
    pub(super) track_io: Vec<TrackIoDto>,
    #[serde(default, deserialize_with = "read_scene_follow_actions")]
    pub(super) scene_follow_actions: Vec<SceneFollowActionDto>,
    #[serde(default, deserialize_with = "read_clip_follow_actions")]
    pub(super) clip_follow_actions: Vec<ClipFollowActionDto>,
    #[serde(default, deserialize_with = "read_scene_recalls")]
    pub(super) scene_recalls: Vec<SceneRecallDto>,
    #[serde(default, deserialize_with = "read_console_pads")]
    pub(super) console_pads: Vec<ConsolePadDto>,
    #[serde(default, deserialize_with = "read_scene_lead_ins")]
    pub(super) scene_lead_ins: Vec<SceneLeadInDto>,
    #[serde(default, borrow, deserialize_with = "read_track_midi_processors")]
    pub(super) track_midi_processors: Vec<TrackMidiProcessorDe<'a>>,
    #[serde(default, deserialize_with = "read_device_chain_out_sections")]
    pub(super) device_chain_out_sections: Vec<DeviceChainOutSectionDto>,
    #[serde(default, deserialize_with = "read_group_track_limits")]
    pub(super) group_track_limits: Vec<GroupTrackLimitDto>,
    #[serde(default, deserialize_with = "read_solo_locked_tracks")]
    pub(super) solo_locked_tracks: Vec<u64>,
    #[serde(default, deserialize_with = "read_processing_bypassed_tracks")]
    pub(super) processing_bypassed_tracks: Vec<u64>,
    #[serde(default)]
    pub(super) main_processing_bypassed: bool,
    #[serde(default)]
    pub(super) main_mono: bool,
    #[serde(default, deserialize_with = "read_automation_modes")]
    pub(super) automation_modes: Vec<AutomationModeEntryDto>,
    #[serde(default)]
    pub(super) reference_track: Option<ReferenceTrackDto>,
    #[serde(default, deserialize_with = "read_device_output_routes")]
    pub(super) device_output_routes: Vec<DeviceOutputRouteDto>,
    #[serde(default)]
    pub(super) auto_first_section: Option<AutoFirstSectionDto>,
    #[serde(default, deserialize_with = "read_tag_colors")]
    pub(super) tag_colors: Vec<(String, String)>,
    #[serde(default, deserialize_with = "read_mark_types")]
    pub(super) mark_types: Vec<MarkTypeDto>,
    #[serde(default, deserialize_with = "read_track_focal_ranges")]
    pub(super) track_focal_ranges: Vec<TrackFocalRangesDto>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReferenceSlotDto {
    pub(super) start_frame: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) end_frame: Option<u64>,
    #[serde(default)]
    pub(super) loop_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) label: String,
}

impl From<&hex_project::ReferenceSlot> for ReferenceSlotDto {
    fn from(slot: &hex_project::ReferenceSlot) -> Self {
        Self {
            start_frame: slot.start_frame,
            end_frame: slot.end_frame,
            loop_enabled: slot.loop_enabled,
            label: slot.label.clone(),
        }
    }
}

impl From<ReferenceSlotDto> for hex_project::ReferenceSlot {
    fn from(dto: ReferenceSlotDto) -> Self {
        Self {
            start_frame: dto.start_frame,
            end_frame: dto.end_frame,
            loop_enabled: dto.loop_enabled,
            label: dto.label,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReferenceTrackDto {
    pub(super) asset: u64,
    pub(super) name: String,
    #[serde(default)]
    pub(super) gain_millidb: i32,
    #[serde(default)]
    pub(super) slots: [Option<ReferenceSlotDto>; hex_project::REFERENCE_SLOT_COUNT],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) active_slot: Option<u8>,
}

impl From<&hex_project::ReferenceTrack> for ReferenceTrackDto {
    fn from(track: &hex_project::ReferenceTrack) -> Self {
        Self {
            asset: track.asset.value(),
            name: track.name.clone(),
            gain_millidb: track.gain_millidb,
            slots: std::array::from_fn(|i| track.slots[i].as_ref().map(ReferenceSlotDto::from)),
            active_slot: track.active_slot,
        }
    }
}

impl From<ReferenceTrackDto> for hex_project::ReferenceTrackSnapshot {
    fn from(dto: ReferenceTrackDto) -> Self {
        Self {
            asset: dto.asset,
            name: dto.name,
            gain_millidb: dto.gain_millidb,
            slots: dto.slots.map(|slot| slot.map(Into::into)),
            active_slot: dto.active_slot,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DocumentDe<'a> {
    pub(super) format: &'a str,
    pub(super) version: u32,
    #[serde(deserialize_with = "read_capabilities")]
    pub(super) capabilities: Vec<String>,
    #[serde(borrow)]
    pub(super) project: ProjectDe<'a>,
}
