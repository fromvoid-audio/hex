//! Public snapshot data transfer structs/enums and projection helpers.

use crate::{ClipFade, Invalid, LoopRegion, MeterPoint, TempoPoint};
use std::{collections::BTreeSet, path::PathBuf};

/// Transport representation of an editable project, without decoded PCM.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub track_sounds: Vec<crate::TrackSound>,
    pub aliases: crate::ClipAliasesSnapshot,
    pub native_sources: Vec<crate::NativeSourceSnapshot>,
    pub arrangement_sections: Vec<crate::ArrangementSectionSnapshot>,
    pub auto_first_section: crate::AutoFirstSectionSnapshot,
    pub review_markers: Vec<u64>,
    pub arrangement_locators: Vec<crate::ArrangementLocatorSnapshot>,
    pub tuning: hex_tuning::ProjectTuning,
    pub return_feeds: Vec<crate::ReturnFeedSnapshot>,
    /// Strictly ascending IDs of tracks whose name is automatic (hex-generated
    /// default or device-derived). Every listed ID must name a track; omitted
    /// tracks carry user-set names.
    pub automatic_track_names: Vec<u64>,
    /// Strictly ascending receiver track IDs with a retained source path.
    pub retained_source_paths: Vec<u64>,
    /// Strictly ascending track IDs with canonical balance, mute, or send automation lanes.
    pub mixer_automation: Vec<crate::TrackMixerAutomationSnapshot>,
    /// Lanes that tracks inside a group write for its devices, by track and device.
    pub group_device_automation: Vec<crate::TrackDeviceAutomationSnapshot>,
    /// Strictly ascending ordinary track IDs carrying a persisted reversible freeze render.
    pub frozen_tracks: Vec<crate::FrozenTrackSnapshot>,
    /// Strictly ascending track IDs carrying non-default output routing or input monitoring.
    pub track_io: Vec<crate::TrackIoSnapshot>,
    /// Strictly ascending scene IDs carrying a non-default next-scene follow action.
    pub scene_follow_actions: Vec<crate::SceneFollowActionSnapshot>,
    /// Strictly ascending console clip IDs that start another clip after a number of passes.
    pub clip_follow_actions: Vec<crate::ClipFollowActionSnapshot>,
    /// Strictly ascending scene IDs with a clip that plays right before the scene.
    pub scene_lead_ins: Vec<crate::SceneLeadInSnapshot>,
    /// Strictly ascending scene IDs with the mixer and device values they set.
    pub scene_recalls: Vec<crate::SceneRecallSnapshot>,
    /// MIDI pads that trigger console actions.
    pub console_pads: Vec<crate::ConsolePadSnapshot>,
    /// Strictly ascending ordinary track IDs carrying a pre-instrument native MIDI processor.
    pub track_midi_processors: Vec<TrackMidiProcessorSnapshot>,
    /// Strictly ascending device chain owners carrying a nonzero far-right `out` section count.
    pub device_chain_out_sections: Vec<DeviceChainOutSectionSnapshot>,
    /// Strictly ascending group track IDs carrying a visual track-count warning limit (`1..=999`).
    pub group_track_limits: Vec<GroupTrackLimitSnapshot>,
    /// Strictly ascending track IDs carrying locked solo state.
    pub solo_locked_tracks: Vec<u64>,
    /// Strictly ascending track IDs with all non-instrument processing bypassed.
    pub processing_bypassed_tracks: Vec<u64>,
    /// Whether all devices on the Main track are bypassed.
    pub main_processing_bypassed: bool,
    /// Whether the Main track sums stereo output to mono.
    pub main_mono: bool,
    /// Strictly ascending non-`Read` console automation modes across Main, returns, and tracks.
    pub automation_modes: Vec<crate::AutomationModeSnapshot>,
    /// Optional project-stored reference track and cue/loop slots.
    pub reference_track: Option<crate::ReferenceTrackSnapshot>,
    /// Project palette, including reusable tags with no current assignment.
    pub tag_colors: std::collections::BTreeMap<crate::TrackTag, crate::ElementColor>,
    /// Ordered project-defined visual mark types.
    pub mark_types: Vec<crate::MarkTypeSnapshot>,
    /// Strictly ascending track IDs carrying visual Arrangement focal ranges.
    pub track_focal_ranges: Vec<crate::TrackFocalRangesSnapshot>,
    pub audio_feeds: Vec<crate::AudioFeedSnapshot>,
    pub midi_routes: Vec<crate::MidiRouteSnapshot>,
    pub sidechains: Vec<crate::SidechainRouteSnapshot>,
    pub device_output_routes: Vec<crate::DeviceOutputRouteSnapshot>,
    pub import_provenance: Option<crate::ImportProvenance>,
    pub sample_rate: u32,
    pub sample_rate_mode: crate::SampleRateMode,
    pub next_id: u64,
    pub assets: Vec<AssetSnapshot>,
    pub tracks: Vec<TrackSnapshot>,
    pub return_tracks: Vec<ReturnTrackSnapshot>,
    pub session: SessionSnapshot,
    pub loop_region: Option<LoopRegion>,
    pub master_gain: f32,
    pub target_gain_db: Option<f32>,
    pub automation_write_style: crate::AutomationWriteStyle,
    pub groove_pool: crate::GroovePool,
    pub metronome_settings: crate::MetronomeSettings,
    pub scene_metronome: Option<crate::SceneMetronome>,
    pub main_devices: Vec<DeviceSnapshot>,
    pub tempo_points: Vec<TempoPoint>,
    pub meter_points: Vec<MeterPoint>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionSnapshot {
    pub scenes: Vec<SceneSnapshot>,
    pub cells: Vec<SessionCellSnapshot>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct SceneTimelineSnapshot {
    pub length_raw: u64,
    pub frames: u64,
    pub color: crate::ElementColor,
    pub lanes: Vec<(u64, TrackContentSnapshot)>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct SceneSnapshot {
    pub timeline: Option<SceneTimelineSnapshot>,
    pub alternative_origin: Option<u64>,
    pub id: u64,
    pub name: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCellSnapshot {
    pub track: u64,
    pub scene: u64,
    pub content: SessionCellContentSnapshot,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCellContentSnapshot {
    Midi(SessionMidiClipSnapshot),
    Audio(SessionAudioClipSnapshot),
    AudioPlacement(Box<ClipSnapshot>),
    CyclingAudioPlacement(Box<ClipSnapshot>),
    Stop,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAudioClipSnapshot {
    pub active: bool,
    pub flavor: crate::ClipFlavor,
    pub id: u64,
    pub name: String,
    pub asset: u64,
    pub source_start: u64,
    pub source_end: u64,
    pub loop_range: Option<crate::SessionAudioLoop>,
    pub gain: crate::ClipGain,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMidiClipSnapshot {
    pub content_view: Option<crate::ContentWindow>,
    pub return_length_raw: Option<u64>,
    pub active: bool,
    pub playback_offset_raw: u64,
    pub volume: crate::MidiClipVolume,
    pub flavor: crate::ClipFlavor,
    pub id: u64,
    pub name: String,
    pub source: MidiSourceSnapshot,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiSourceSnapshot {
    /// Selected nonrepeating audible end; notes beyond it remain authored metadata.
    pub one_shot_boundary: crate::MidiOneShotBoundary,
    pub pattern_mode: bool,
    pub generator: Option<crate::generator::Generator>,
    pub pattern_lengths: Vec<(u8, u16)>,
    pub source_length_raw: u64,
    pub source_start_raw: u64,
    pub loop_start_raw: u64,
    pub loop_end_raw: u64,
    pub looping: bool,
    pub notes: Vec<MidiNoteSnapshot>,
    pub expression_lanes: Vec<crate::MidiExpressionLane>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetSnapshot {
    pub source_fingerprint: Option<crate::AssetFingerprint>,
    pub original_source: Option<crate::OriginalSourceFacts>,
    pub id: u64,
    pub path: PathBuf,
    pub source_sample_rate: u32,
    pub source_frames: u64,
    pub playback_frames: u64,
    pub conversion_version: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackMidiProcessorSnapshot {
    pub track: u64,
    pub device: DeviceSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceChainOwnerSnapshot {
    Main,
    Return(u64),
    Track(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceChainOutSectionSnapshot {
    pub owner: DeviceChainOwnerSnapshot,
    pub count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupTrackLimitSnapshot {
    pub track: u64,
    pub limit: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackSnapshot {
    pub group_output_mutes: Vec<crate::GroupOutputMuteRange>,
    pub tags: Vec<String>,
    pub kind: crate::TrackKind,
    pub parent_group: Option<u64>,
    pub color: crate::ElementColor,
    pub gain_envelope: Vec<crate::GainPoint>,
    pub gain_touch_spans: Vec<crate::GainTouchSpan>,
    pub gain_touch_epoch: u64,
    pub id: u64,
    pub name: String,
    pub gain: f32,
    pub balance: f32,
    pub muted: bool,
    pub soloed: bool,
    pub devices: Vec<DeviceSnapshot>,
    /// Resolved read projection of the bound source instrument. Identity, state,
    /// bypass and comparison must match its registry device; `automation` and
    /// `modulation` must be empty. NativeSourceSnapshot is the sole source-envelope transport owner,
    /// avoiding one curve copy per shared binding. This is never a second state
    /// owner. Historical inline projections use the explicit legacy adapter.
    pub instrument: Option<DeviceSnapshot>,
    /// Number of effects before `instrument`; required exactly when present.
    pub instrument_position: Option<usize>,
    pub content: TrackContentSnapshot,
    pub sends: Vec<SendLevelSnapshot>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnTrackSnapshot {
    pub pre_fader: bool,
    pub id: u64,
    pub name: String,
    pub gain: f32,
    pub muted: bool,
    pub devices: Vec<DeviceSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SendLevelSnapshot {
    pub return_track: u64,
    pub gain: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSnapshot {
    pub modulation: crate::DeviceModulation,
    pub parent: Option<u64>,
    pub automation: Vec<crate::DeviceAutomation>,
    pub comparison: Option<crate::DeviceComparison>,
    pub id: u64,
    pub bypassed: bool,
    pub state: hex_lattice_contract::NativeDeviceState,
}
impl TrackSnapshot {
    pub fn audio_clips_mut(&mut self) -> Result<&mut Vec<ClipSnapshot>, Invalid> {
        match &mut self.content {
            TrackContentSnapshot::Audio(clips) => Ok(clips),
            TrackContentSnapshot::Instrument(_) => {
                Err(Invalid("track snapshot does not contain audio clips"))
            }
            TrackContentSnapshot::Hybrid { audio_clips, .. } => Ok(audio_clips),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrackContentSnapshot {
    Audio(Vec<ClipSnapshot>),
    Instrument(Vec<MidiClipSnapshot>),
    Hybrid {
        audio_clips: Vec<ClipSnapshot>,
        midi_clips: Vec<MidiClipSnapshot>,
    },
}
impl TrackContentSnapshot {
    pub(super) fn into_parts(self) -> (Vec<ClipSnapshot>, Vec<MidiClipSnapshot>) {
        match self {
            Self::Audio(clips) => (clips, Vec::new()),
            Self::Instrument(clips) => (Vec::new(), clips),
            Self::Hybrid {
                audio_clips,
                midi_clips,
            } => (audio_clips, midi_clips),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiClipSnapshot {
    pub content_view: Option<crate::ContentWindow>,
    pub active: bool,
    pub playback_offset_raw: u64,
    /// Selected nonrepeating audible end; notes beyond it remain authored metadata.
    pub one_shot_boundary: crate::MidiOneShotBoundary,
    pub pattern_mode: bool,
    pub generator: Option<crate::generator::Generator>,
    pub pattern_lengths: Vec<(u8, u16)>,
    pub volume: crate::MidiClipVolume,
    pub name: String,
    pub flavor: crate::ClipFlavor,
    pub id: u64,
    pub start_raw: u64,
    pub length_raw: u64,
    pub source_length_raw: u64,
    pub source_start_raw: u64,
    pub loop_start_raw: u64,
    pub loop_end_raw: u64,
    pub looping: bool,
    pub notes: Vec<MidiNoteSnapshot>,
    pub expression_lanes: Vec<crate::MidiExpressionLane>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiNoteSnapshot {
    pub id: u64,
    pub active: bool,
    pub start_raw: u64,
    pub duration_raw: u64,
    pub pitch: u8,
    pub channel: u8,
    pub velocity: u8,
    pub expression: crate::NoteExpression,
    pub expression_points: Vec<crate::NoteExpressionPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSnapshot {
    pub active: bool,
    pub name: String,
    pub flavor: crate::ClipFlavor,
    pub id: u64,
    pub asset: u64,
    pub start: u64,
    pub duration: u64,
    pub source_offset: u64,
    pub source_length: u64,
    pub looping: bool,
    pub source_phase: u64,
    pub edit: Option<crate::AudioClipEdit>,
    pub fade: ClipFade,
    pub gain: crate::ClipGain,
}

impl Snapshot {
    /// Keep automatic-name origins aligned after an intentional render
    /// projection removed tracks. Surviving tracks keep their origin. Like the
    /// alias projection below, this is not a decoder repair; admit the result
    /// through Project::from_snapshot.
    pub fn retain_automatic_track_names_after_projection(&mut self) {
        let live: BTreeSet<u64> = self.tracks.iter().map(|track| track.id).collect();
        self.automatic_track_names.retain(|id| live.contains(id));
    }

    /// Keep far-right device-chain `out` section metadata aligned after an
    /// intentional render projection removed owners or cleared an owner's
    /// device chain. Owners whose chains remain populated keep their original
    /// count intact so `Project::from_snapshot` still validates every boundary;
    /// this is not a decoder repair or validation substitute.
    pub fn retain_device_chain_out_sections_after_projection(&mut self) {
        if self.device_chain_out_sections.is_empty() {
            return;
        }
        let main_has_devices = !self.main_devices.is_empty();
        let populated_returns: BTreeSet<u64> = self
            .return_tracks
            .iter()
            .filter(|ret| !ret.devices.is_empty())
            .map(|ret| ret.id)
            .collect();
        let populated_tracks: BTreeSet<u64> = self
            .tracks
            .iter()
            .filter(|track| !track.devices.is_empty())
            .map(|track| track.id)
            .collect();
        self.device_chain_out_sections
            .retain(|entry| match entry.owner {
                DeviceChainOwnerSnapshot::Main => main_has_devices,
                DeviceChainOwnerSnapshot::Return(id) => populated_returns.contains(&id),
                DeviceChainOwnerSnapshot::Track(id) => populated_tracks.contains(&id),
            });
    }

    /// Keep alias references aligned after an intentional render projection of
    /// a snapshot captured from a validated Project. Removed placements release
    /// membership; a surviving source keeps its original identity and payload.
    /// This is not a decoder repair or validation substitute. Admit the resulting
    /// snapshot through Project::from_snapshot before preparing playback.
    pub fn retain_clip_aliases_after_projection(&mut self) {
        if self.aliases.members.is_empty() && !self.groove_pool.has_links() {
            return;
        }
        let mut live = BTreeSet::new();
        for track in &self.tracks {
            match &track.content {
                TrackContentSnapshot::Audio(clips) => live.extend(clips.iter().map(|c| c.id)),
                TrackContentSnapshot::Instrument(clips) => live.extend(clips.iter().map(|c| c.id)),
                TrackContentSnapshot::Hybrid {
                    audio_clips,
                    midi_clips,
                } => {
                    live.extend(audio_clips.iter().map(|c| c.id));
                    live.extend(midi_clips.iter().map(|c| c.id));
                }
            }
        }
        self.groove_pool.retain_links(&live);
        live.extend(
            self.session
                .cells
                .iter()
                .filter_map(|cell| match &cell.content {
                    SessionCellContentSnapshot::Audio(clip) => Some(clip.id),
                    SessionCellContentSnapshot::AudioPlacement(clip)
                    | SessionCellContentSnapshot::CyclingAudioPlacement(clip) => Some(clip.id),
                    SessionCellContentSnapshot::Midi(clip) => Some(clip.id),
                    SessionCellContentSnapshot::Stop => None,
                }),
        );
        self.aliases
            .members
            .retain(|member| live.contains(&member.clip));
        let sources: BTreeSet<_> = self
            .aliases
            .members
            .iter()
            .map(|member| member.source)
            .collect();
        self.aliases
            .sources
            .retain(|source| sources.contains(&source.id));
    }

    /// Structural proposal validation is separate from live Project admission.
    pub fn validate_gain_lanes(&self) -> Result<(), Invalid> {
        let mut units = 0_usize;
        for track in &self.tracks {
            let count = crate::validate_gain_lane_parts(
                &track.gain_envelope,
                &track.gain_touch_spans,
                track.gain_touch_epoch,
            )?;
            for span in &track.gain_touch_spans {
                if span.context.sample_rate != self.sample_rate {
                    return Err(Invalid(
                        "gain touch context sample rate differs from project",
                    ));
                }
            }
            units = units
                .checked_add(count)
                .ok_or(Invalid("gain lane count overflow"))?;
            if units > crate::MAX_GAIN_POINTS {
                return Err(Invalid("project gain lane limit reached"));
            }
        }
        Ok(())
    }
}
