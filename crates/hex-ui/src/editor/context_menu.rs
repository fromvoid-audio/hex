#[path = "adaptive_grid_menu.rs"]
mod adaptive_grid_menu;
mod clip_color;
mod clip_start;
use clip_color::ClipColorChoice;
pub(super) use clip_start::{ClipStart, ClipStartAction};
mod clip_follow;
mod scene_lead_in;
mod scene_recall;
pub(super) use clip_follow::ClipFollowMenuAction;
pub(super) use scene_lead_in::SceneLeadInMenuAction;
pub(super) use scene_recall::SceneRecallMenuAction;
mod dispatch;
mod metronome;
mod metronome_pattern;
pub(super) use metronome_pattern::PatternEditor;
mod scene_metronome;
pub(super) use scene_metronome::SceneMetronome;
mod move_to_group;
mod open;
mod reveal_sample;
pub(super) use reveal_sample::{reveal_path_item, sample_path};
#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use dispatch::context_item_label;
use dispatch::{clip_belongs_to_track, insertion_anchor};
pub(super) use move_to_group::MoveTracksToGroupAction;
use move_to_group::has_available_move_to_group_target;

use super::{EditorView, ViewState, device_panel};
use crate::context_menu::{MenuItem, PopupMenu};
use gpui::{Context, Div, Pixels, Point, Window};
use hex_lattice_contract::{ParameterId, ParameterValue};
use hex_project::{ClipFlavor, ClipId, Command, DeviceId, ElementColor, SceneId, TrackId};
use hex_session::service::Request;

#[derive(Clone)]
pub(super) struct InsertTrackAction {
    generation: u64,
    before_track: Option<TrackId>,
}

#[derive(Clone)]
pub(super) struct UtilityModeAction {
    generation: u64,
    owner: device_panel::DevicePanelOwner,
    device: DeviceId,
    mid_side: bool,
}

#[derive(Clone, Copy)]
enum ClipAliasOperation {
    Duplicate(super::duplicate::DuplicateKind),
    MakeUnique,
    ApplySettings,
}

#[derive(Clone)]
pub(super) struct ClipAliasAction {
    generation: u64,
    revision: u64,
    track: TrackId,
    clip: ClipId,
    operation: ClipAliasOperation,
}

#[derive(Clone)]
pub(super) enum EditorContextAction {
    AudioEvent(super::audio_event_editor::EventAction),
    SetClipStart(ClipStartAction),
    FollowClipScope(clip_start::ClipScopeAction),
    TakeLane {
        track: TrackId,
        generation: u64,
        revision: u64,
        promotion: Option<(TrackId, u64, u64)>,
    },
    SaveDefaultTrack {
        track: TrackId,
        generation: u64,
        revision: u64,
    },
    ClearDefaultTrack,
    ExplainTrack {
        track: TrackId,
        generation: u64,
        revision: u64,
    },
    RestartAudioEngine,
    SetSceneMetronome {
        generation: u64,
        revision: u64,
        source: hex_session::service::MetronomeScene,
    },
    Metronome {
        custom_label: Option<gpui::SharedString>,
        sound: hex_engine::playback::MetronomeSound,
        volume: gpui::Entity<hex_widgets::NumericControl>,
    },
    HistoryPlayback(super::history_playback::MenuAction),
    NoteChase(super::history_playback::NoteChaseAction),
    Tags(super::track_tags::Action),
    Automation(super::device_automation::Action),
    Groove(super::midi::groove::Action),
    Variations {
        generation: u64,
        revision: u64,
        clip: hex_project::ClipId,
    },
    NormalizeAudio {
        generation: u64,
        revision: u64,
        clip: ClipId,
        event: Option<u64>,
        intent: Option<(u64, u64)>,
    },
    SliceSampler {
        generation: u64,
        revision: u64,
        clip: ClipId,
    },
    ClipAlias(ClipAliasAction),
    Section(super::arrangement_sections::MenuAction),
    BounceTracks {
        generation: u64,
        revision: u64,
        tracks: hex_project::TrackSelectionIds,
    },
    RemoveClipSilence {
        preview: bool,
        generation: u64,
        revision: u64,
        clips: Vec<ClipId>,
        time_range: Option<(u64, u64)>,
    },
    ClearMutedClips {
        generation: u64,
        revision: u64,
        tracks: hex_project::TrackSelectionIds,
        scope: hex_project::ClearMutedClipsScope,
    },
    TrackClipboard {
        generation: u64,
        revision: u64,
        action: hex_session::service::TrackClipboardAction,
    },
    TrackGroup {
        generation: u64,
        revision: u64,
        command: Box<Command>,
    },
    MoveTracksToGroup(MoveTracksToGroupAction),
    BrowserEntry(super::browser::EntryAction, std::path::PathBuf, u64),
    BrowserRating(
        std::path::PathBuf,
        hex_library::EntryKind,
        hex_preferences::browser_ratings::Change,
    ),
    NormalizeSample(std::path::PathBuf),
    RevealPath(std::path::PathBuf),
    ProjectStage(
        std::sync::Arc<[std::path::PathBuf]>,
        Option<hex_preferences::ProjectStage>,
    ),
    LoadFirstSampler(super::sampler_load::Target),
    CancelSamplerLoad {
        request_id: u64,
    },
    RemoveBrowserSource(super::browser::BrowserSection),
    RelocateBrowserPlace(std::path::PathBuf),
    AdaptiveGrid {
        generation: u64,
        density: super::musical_time::AdaptiveGridDensity,
    },
    WaveformDecibels {
        generation: u64,
        enabled: bool,
    },
    WaveformZoomToggle {
        generation: u64,
    },
    FollowScopeBar {
        generation: u64,
    },
    InputQuantization {
        generation: u64,
        policy: hex_project::InputQuantization,
    },
    LaunchQuantization {
        generation: u64,
        quantization: hex_engine::LaunchQuantization,
    },
    PlaceIcon {
        path: std::path::PathBuf,
        id: Option<&'static str>,
    },
    SectionIcon {
        index: usize,
        id: Option<&'static str>,
    },
    BrowserCollection {
        target: super::browser::CollectionTarget,
        action: super::browser::CollectionMenuAction,
    },
    InsertTrack(InsertTrackAction),
    InsertReturn {
        generation: u64,
    },
    InsertScene {
        generation: u64,
        revision: u64,
        before: Option<SceneId>,
    },
    SceneFollow {
        generation: u64,
        revision: u64,
        scene: SceneId,
        action: hex_project::SceneFollowAction,
    },
    ConsoleClipLoop {
        generation: u64,
        revision: u64,
        clip: ClipId,
    },
    ClipFollow(ClipFollowMenuAction),
    SceneLeadIn(SceneLeadInMenuAction),
    SceneRecall(SceneRecallMenuAction),
    ConsolePad(super::controller_input::ConsolePadMenuAction),
    UtilityMode(UtilityModeAction),
    AddModulator(device_panel::AddModulatorAction),
    AudioRateInput(device_panel::AudioRateInputAction),
    DeviceComparison(super::device_comparison::Intent),
    DevicePreset(super::device_preset::Intent),
    RenameTrackName {
        generation: u64,
        revision: u64,
        target: super::track_name::Target,
    },
    TrackColor {
        generation: u64,
        track: TrackId,
        color: ElementColor,
    },
    ClipColor {
        generation: u64,
        track: TrackId,
        clip: ClipId,
        choice: ClipColorChoice,
    },
    ProjectTargetGain {
        generation: u64,
        target_db: Option<f32>,
        open_settings: bool,
    },
}

impl EditorView {
    pub(super) fn open_scope_bar_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_context_menu(
            position,
            vec![MenuItem {
                label: "follow scope bar",
                swatch: None,
                checked: self.interaction.scope_follow.enabled(),
                action: EditorContextAction::FollowScopeBar {
                    generation: self.project_generation,
                },
            }],
            window,
            cx,
        );
        cx.notify();
    }
}

pub(super) fn silence_items(
    generation: u64,
    revision: u64,
    clips: Vec<ClipId>,
    time_range: Option<(u64, u64)>,
) -> [MenuItem<EditorContextAction>; 2] {
    [false, true].map(|preview| MenuItem {
        label: if preview {
            "preview silence removal…"
        } else {
            "remove silence"
        },
        swatch: None,
        checked: false,
        action: EditorContextAction::RemoveClipSilence {
            generation,
            revision,
            clips: clips.clone(),
            time_range,
            preview,
        },
    })
}
