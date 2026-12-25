//! Unified schema 126 DTOs for devices, tracks, routing, tuning, and provenance.
use super::audio::{AudioClipDtoDe, AudioClipDtoSer, MidiClipDtoDe, MidiClipDtoSer};
use super::{bounded, invalid, required_option};
use crate::StorageError;
use base64::{Engine, engine::general_purpose::STANDARD};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceAutomationTarget, DeviceTypeId,
    MAX_DEVICE_ASSET_REFERENCES, NativeDeviceState, ParameterId,
};
use hex_project::{
    ArrangementLocator, ArrangementLocatorSnapshot, ArrangementSection, ArrangementSectionSnapshot,
    Asset, AssetSnapshot, AudioFeed, AudioFeedSnapshot, AutomationInterpolation, AutomationPoint,
    AutomationReadSelection, AutomationValue, BeatTime, Device, DeviceAutomation,
    DeviceAutomationTouchSpan, DeviceAutomationTouchStep, DeviceComparison, DeviceModulation,
    DeviceModulationRoute, DeviceOutputDestination, DeviceOutputRoute, DeviceOutputRouteSnapshot,
    DeviceSnapshot, DeviceVariant, ElementColor, GainInterpolation, GainPoint, GainTouchContext,
    GainTouchSpan, GainTouchStep, GroupOutputMuteRange, ImportProvenance, LoopRegion,
    MAX_ARRANGEMENT_LOCATORS, MAX_ARRANGEMENT_SECTIONS, MAX_AUDIO_FEEDS, MAX_CLIPS,
    MAX_DEVICE_AUTOMATION_LANES, MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE,
    MAX_DEVICE_OUTPUT_ROUTES, MAX_DEVICES, MAX_DEVICES_PER_TRACK, MAX_GAIN_POINTS_PER_TRACK,
    MAX_GAIN_TOUCH_SPANS_PER_TRACK, MAX_GAIN_TOUCH_STEPS_PER_SPAN, MAX_GROUP_OUTPUT_MUTE_RANGES,
    MAX_IMPORT_DOCUMENT_BYTES, MAX_MIDI_ROUTES, MAX_MODULATION_ROUTES_PER_DEVICE,
    MAX_MODULATORS_PER_DEVICE, MAX_PROJECT_MODULATOR_STATE_BYTES, MAX_RETURN_FEEDS,
    MAX_RETURN_SENDS_PER_TRACK, MAX_SIDECHAIN_ROUTES, MAX_SOURCE_DEVICES, MAX_TRACK_TAGS, Meter,
    MeterPoint, MidiRoute, MidiRouteSnapshot, ModulationAmount, ModulationDestination,
    ModulationOutputId, ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
    NativeSource, NativeSourceSnapshot, OriginalSourceFacts, Project, ReturnFeed,
    ReturnFeedSnapshot, ReturnTrack, ReturnTrackSnapshot, RoutingOwner, SampleRateMode,
    SendLevelSnapshot, SidechainRoute, SidechainRouteSnapshot, Tempo, TempoPoint, Track,
    TrackContentSnapshot, TrackId, TrackKind, TrackSnapshot,
};
use hex_tuning::{Audition, ProjectTuning, Scale, Waveform};
use serde::{Deserialize, Serialize};
use std::{borrow::Cow, collections::BTreeMap, path::PathBuf};

mod automation;
mod modulation;
mod project_meta;
mod state;
mod tracks;

use automation::{DeviceAutomationDto, read_automation_lanes};
pub(super) use automation::{
    FrozenTrackDto, GroupDeviceAutomationDto, TrackIoDto, TrackMixerAutomationDto,
    read_frozen_tracks, read_group_device_automation, read_mixer_automation, read_track_io,
};
pub(super) use modulation::{DeviceDe, DeviceSer, NativeSourceDe, NativeSourceSer};
pub(super) use project_meta::{
    AudioFeedDto, DeviceOutputRouteDto, LocatorDe, LocatorSer, LoopRegionDto, MeterPointDto,
    MidiRouteDto, ProvenanceDe, ProvenanceSer, ReturnFeedDto, SampleRateModeDto, SectionDe,
    SectionSer, SidechainDto, TempoPointDto, TuningDto, read_audio_feeds,
    read_device_output_routes, read_locators, read_main_devices, read_midi_routes,
    read_return_feeds, read_sections, read_sidechains,
};
use state::TypeIdSer;
pub(super) use state::{ComparisonDe, ComparisonSer, DeviceStateDe, DeviceStateSer};
pub(super) use tracks::{AssetDe, AssetSer, ReturnTrackDe, ReturnTrackSer, TrackDe, TrackSer};
