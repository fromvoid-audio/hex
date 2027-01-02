//! Unified schema 126 DTOs for audio clips, edits, events, MIDI, session, and aliases.
use super::{SliceSeq, bounded, invalid, required_option};
use crate::StorageError;
use crate::audio_edit::{warp_resampler_from_tag, warp_resampler_tag};
use hex_project::{
    AliasContentSnapshot, AliasMemberSnapshot, AliasSourceSnapshot, AudioClipContent,
    AudioClipDomain, AudioClipEdit, AudioClipFadeClock, AudioClipTiming, AudioContentView,
    AudioDomainClock, AudioEvent, AudioEventFade, AudioEventWarpSource, AudioEvents,
    AudioFadeProjection, AudioProcessingProjection, AudioViewMode, AudioViewPlacement, BeatTime,
    BeatsPreserve, BeatsTail, Clip, ClipAliasesSnapshot, ClipFade, ClipFlavor, ClipGain,
    ClipSnapshot, ContentWindow, FadeCurveLaw, MAX_AUDIO_EVENTS, MAX_AUDIO_POINTS, MAX_CLIPS,
    MAX_MIDI_VOLUME_POINTS_PER_CLIP, MAX_RETAINED_AUDIO_DEPTH, MAX_SCENES, MAX_SESSION_CELLS,
    MAX_TEMPO_POINTS, MidiClip, MidiClipGain, MidiClipSnapshot, MidiClipVolume,
    MidiClipVolumePoint, MidiNote, MidiNoteSnapshot, MidiOneShotBoundary, MidiSource,
    MidiSourceSnapshot, MusicalEventSource, Project, RetainedAudioRoot, SceneSnapshot,
    SessionAudioClipSnapshot, SessionAudioLoop, SessionCellContent, SessionCellContentSnapshot,
    SessionCellSnapshot, SessionMidiClipSnapshot, SessionSnapshot, SourceGainPoint, Tempo,
    TempoMap, TempoPoint, WarpMarker, WarpMode, WarpSettings, midi_note_capacity,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

mod aliases;
mod clips;
mod generator;
mod midi;
mod session;
mod timing;

pub(super) use aliases::{AliasesDe, AliasesSer};
pub(super) use clips::{AudioClipDtoDe, AudioClipDtoSer, AudioContentDe, AudioContentSer};
pub(super) use midi::{MidiClipDtoDe, MidiClipDtoSer, MidiNoteDto};
use midi::{
    MidiExpressionLaneDto, MidiVolumeDto, OneShotBoundaryDto, read_expression_lanes, read_notes,
};
pub(super) use session::{SessionDe, SessionSer};
use timing::{
    AudioContentViewDto, ClockDto, FadeClockDto, FadeProjectionDto, PlacementDto,
    ProcessingProjectionDto, SourceGainPointDto, TempoMapDto, TimingDto, WarpMarkerDto,
    WarpSettingsDto, read_source_gain, read_warp_markers,
};
pub(super) use timing::{ClipFlavorDto, ContentWindowDto, FadeDto};
