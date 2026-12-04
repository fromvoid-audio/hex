//! Native canonical editor view and bounded UI intent coordination.
//!
//! Session owns the editable project and prepare-before-commit workers; this module owns
//! display/selection/focus and captured typed requests. Render cached summaries and visible
//! content, never decode or perform filesystem/audio setup in painting. Pending requests preserve
//! captured generation/revision/target identity. Canonical commit and native applied-source
//! acknowledgment are separate states; do not claim current playback from a submitted revision
//! alone. Native keyboard/pointer delivery uses the pinned excluded GPUI dependency boundary, with
//! no unsafe workspace bridge.
#[cfg(all(test, feature = "ui-test-support"))]
mod action_outcome_ui_tests;
mod arrangement;
mod arrangement_audio_panel;
mod arrangement_device_drop;
#[cfg(all(test, feature = "ui-test-support"))]
mod arrangement_device_drop_ui_test;
mod arrangement_focus;
#[cfg(all(test, feature = "ui-test-support"))]
mod arrangement_leading_buffer_ui_test;
mod arrangement_locators;
#[cfg(all(test, feature = "ui-test-support"))]
mod arrangement_main_track_ui_test;
mod arrangement_sections;
mod arrangement_seek;
mod audio_admission;
mod audio_event_editor;
mod audio_unavailable;
mod automation_take_recovery;
mod automation_view;
mod bounce;
mod bounce_visual;
mod browser;
mod browser_input;
mod clip_action_scope;
mod clip_boundary;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_clipboard_ui_test;
mod clip_content_cache;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_drag_ui_test;
mod clip_gain;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_gain_ui_tests;
mod clip_header_loop;
mod clip_name;
mod clip_range_fit;
mod clip_selection;
mod cpu_meter;
mod cpu_profiler;
#[cfg(all(test, feature = "ui-test-support"))]
mod delete_ui_tests;
mod device_automation;
mod elapsed_time;
mod focal_points;
mod history_playback;
mod leftover_recovery;
#[cfg(test)]
mod navigation_metrics;
mod plugin_effect;
mod selection_play_start;
mod truncated_import;
#[cfg(all(test, feature = "ui-test-support"))]
mod worker_ui_fixture;
#[cfg(feature = "ui-test-support")]
pub(crate) use plugin_effect::fixture_catalog as plugin_effect_fixture_catalog;
#[cfg(feature = "ui-test-support")]
pub(crate) use plugin_effect::fixture_view as plugin_effect_fixture_view;
#[cfg(all(test, feature = "ui-test-support"))]
mod project_recovery_ui_test;
mod section_launch;
mod section_layout_preview;
mod track_header;
mod track_header_device_drop;
mod track_hierarchy_indent;
mod track_latency;
mod track_meters;
mod track_performance;
mod workspace_view;
#[cfg(all(test, feature = "ui-test-support"))]
mod workspace_view_ui_test;

mod group_copy;
mod group_selection;
mod midi_pending_drag;
mod pending_clip_move;
mod pending_edit;
mod pending_sample_drop;
#[cfg(test)]
mod test_environment;

mod activation;
#[cfg(all(test, feature = "ui-test-support"))]
mod activation_ui_test;
mod arranger_navigation;
mod audio_device_settings;
mod audio_import_settings;
mod audio_recording;
pub(crate) mod changelog;
mod clip_detail_resize;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_editor_loop_ui_tests;
mod clip_loop;
mod clip_paint;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_paint_ui_test;
mod clip_reverse;
mod clip_view;
#[cfg(all(test, feature = "ui-test-support"))]
mod clip_view_ui_test;
mod close;
mod computer_keyboard;
mod console_columns;
mod console_drop;
#[cfg(all(test, feature = "ui-test-support"))]
mod console_selection_ui_test;
mod console_track_page;
mod context_menu;
mod controller;
mod controller_input;
mod detail_context;
mod device_action_owner;
mod device_comparison;
mod device_gesture;
mod device_panel;
pub use device_panel::package_panel::parse_package_ui_json;
mod capture_automation;
mod capture_history;
mod capture_midi;
mod device_preset;
mod dialogs;
mod disk_overload;
mod display_error;
mod domains;
mod drag;
mod drag_autoscroll;
mod duplicate;
mod edit_cursor;
#[cfg(all(test, feature = "ui-test-support"))]
mod edit_cursor_ui_test;
mod export;
mod external_audio_drop;
#[cfg(all(test, feature = "ui-test-support"))]
mod external_audio_drop_ui_test;
mod fade_calculation;
mod fade_handle_geometry;
mod fade_handles;
mod fades;
mod gain_lane;
mod gain_recording;
mod header;
mod input_quantization;
pub(crate) mod issue_report;
mod loop_rail;
#[cfg(all(test, feature = "ui-test-support"))]
mod loop_rail_ui_test;
mod loop_region;
#[cfg(all(test, feature = "ui-test-support"))]
mod loop_selection_ui_test;
mod menus;
mod midi;
mod midi_audition;
mod midi_canvas;
mod midi_created_selection;
mod midi_creation;
mod midi_cue;
mod midi_drag;
mod midi_draw;
mod midi_group_drag;
mod midi_marquee;
mod midi_note_copy;
mod midi_note_overwrite;
mod midi_origin_view;
mod midi_pan;
mod midi_pitch_zoom;
mod midi_recording;
mod midi_viewport_grid;
mod missing_media;
mod native_automation_recording;
mod playback_settings;
mod track_defaults;
mod user_errors;
#[cfg(feature = "ui-test-support")]
pub(crate) use midi_recording::pressure_fixture::exercise as midi_pressure_fixture;
#[cfg(all(test, feature = "ui-test-support"))]
mod arrangement_chrome_ui_test;
mod arrangement_clip_index;
mod arrangement_map;
mod clip_title_cache;
mod console_mixer;
mod console_mixer_resize;
mod console_returns;
mod frame_timing;
mod group_overview;
mod midi_loop_notes;
#[cfg(all(test, feature = "ui-test-support"))]
mod midi_loop_profile;
mod midi_pitch_viewport;
mod midi_ruler;
mod midi_scene;
mod track_header_cache;
mod track_lane_canvas;
mod waveform_detail_cache;
use midi_pitch_viewport::PitchViewport;
mod midi_expression_ui;
mod midi_selection;
mod midi_source_controls;
mod midi_step;
mod midi_stroke;
mod midi_thumbnail;
mod midi_velocity;
mod midi_velocity_randomize;
mod midi_velocity_ui;
mod midi_wheel;
mod midi_wheel_mapping;
mod mixer;
mod mode;
mod musical_audio_controls;
mod musical_time;
mod musical_time_controls;
#[cfg(all(test, feature = "ui-test-support"))]
mod output_meter_ui_test;
mod overview_waveform;
mod play_intent;
mod playback_subviews;
mod poll_cadence;
mod project_directory;
mod project_rate_settings;
mod project_recovery;
mod project_spectrum;
mod recent_devices;
mod recent_projects;
mod record_mode;
mod recovery;
mod recovery_state;
#[cfg(all(test, feature = "ui-test-support"))]
mod recovery_state_integration_tests;
mod refresh;
mod refresh_state;
mod render;
#[cfg(feature = "ui-test-support")]
mod rendered_test_fixture;
mod return_tracks;
mod routing_controls;
mod sample_recorder;
mod scope_bounds;
#[cfg(feature = "ui-test-support")]
pub(crate) use device_panel::operator_focus_fixture::exercise as operator_focus_fixture;
#[cfg(feature = "ui-test-support")]
pub(crate) use sample_recorder::layout_fixture::exercise as sample_recorder_layout_fixture;
mod construction;
mod keybindings;
#[cfg(feature = "ui-test-support")]
mod sampler_fixtures;
mod sampler_load;
mod sampler_parameter;
mod save;
mod scrub;
mod seek;
mod selection;
mod selection_fades;
mod session_audio_panel;
mod session_grid;
mod session_navigation;
#[cfg(all(test, feature = "ui-test-support"))]
mod session_navigation_ui_test;
mod session_route_view;
#[cfg(all(test, feature = "ui-test-support"))]
mod session_track_reorder_ui_test;
mod signed_frame_viewport;
#[cfg(all(test, feature = "ui-test-support"))]
mod snap_nudge_ui_test;
#[cfg(all(test, feature = "ui-test-support"))]
mod stream_read_failure_ui_test;
mod tempo_input;
#[cfg(all(test, feature = "ui-test-support"))]
mod tempo_input_ui_test;
mod theme_settings;
mod time_gesture;
mod time_move_preview;
mod time_selection;
#[cfg(feature = "profiling-tools")]
pub(super) mod time_selection_profile;
mod time_selection_tool;
mod timeline_strip;
#[cfg(all(test, feature = "ui-test-support"))]
mod timeline_strip_ui_tests;
mod track_clipboard;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_clipboard_ui_test;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_compact_ui_test;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_creation_ui_tests;
mod track_gain;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_group_delete_ui_test;
mod track_io;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_keyboard_ui_test;
mod track_layout;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_layout_ui_test;
mod track_name;
mod track_proposals;
mod track_reorder;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_reorder_ui_test;
#[cfg(all(test, feature = "ui-test-support"))]
mod track_selection_ui_test;
mod track_tags;
mod tracks;
mod transport;
mod transport_selection;
mod trim;
mod tuning;
mod update_flow;
mod viewport;
mod waveform;
mod waveform_columns;
mod waveform_frame;
mod waveform_geometry;
mod waveform_loop;
mod waveform_musical_event;
mod waveform_overrange;
mod waveform_prepared_fade;
mod waveform_source;
mod waveform_stretch;
mod waveform_threshold_settings;
mod waveform_zoom;
mod zoom_fit;

use crate::theme;
use audio_admission::AudioAdmissionStatus;
use duplicate::DuplicateIntent;
use gpui::{
    App, AppContext, Bounds, Context, FocusHandle, KeyBinding, Window, WindowBounds, WindowOptions,
    actions, px, size,
};
use hex_audio::prepared::Status;
use hex_engine::playback::PlaybackCommand;
use hex_project::{ClipId, Command, SceneId, TrackId};
use hex_session::service::{Request, Service, ViewState};
use recent_projects::RecentProjectsState;
use recovery_state::RecoveryState;
use refresh::RedrawGate;
use std::{collections::VecDeque, rc::Rc, sync::Arc};
use viewport::Viewport;

pub(super) const UI_REQUEST_CAPACITY: usize = 32;
pub(super) const UI_EVENT_BUDGET: usize = 64;
const PLAYBACK_CANDIDATE_CAPACITY: usize = 32;

pub(super) use mode::EditorMode;
pub(super) use session_grid::PendingPlaybackAction;

struct PendingResidentPublication {
    token: hex_audio::prepared::ResidentPublicationToken,
    project_revision: u64,
    project_generation: u64,
    state: Arc<ViewState>,
    install_fresh_runtime: bool,
    fresh_runtime_fence: Option<hex_audio::prepared::FreshRuntimeFence>,
    prepared_revision: Option<Arc<hex_engine::PreparedRevision>>,
    seek_request_id: Option<u64>,
    device_preview_identity: Option<hex_session::service::DevicePreviewIdentity>,
    tuning_preview_identity: Option<hex_session::service::TuningPreviewIdentity>,
}

enum PendingEditorAudioResult {
    Opened {
        project_generation: u64,
        restart_request: Option<u64>,
        audio: crate::EditorAudio,
    },
    Unavailable {
        project_generation: u64,
        restart_request: Option<u64>,
        error: hex_audio::OutputOpenError,
    },
    /// The worker kept the held output for a replacement not yet installed.
    Rebound {
        project_generation: u64,
        output_identity: u64,
    },
}

impl PendingEditorAudioResult {
    fn project_generation(&self) -> u64 {
        match self {
            Self::Opened {
                project_generation, ..
            }
            | Self::Unavailable {
                project_generation, ..
            }
            | Self::Rebound {
                project_generation, ..
            } => *project_generation,
        }
    }
    fn close(self) {
        if let Self::Opened { mut audio, .. } = self {
            audio.control.close();
        }
    }
}

struct PendingEditorPublicationObservation {
    context: hex_engine::AudioSourceContext,
    output_identity: u64,
    state: crate::EditorPublicationState,
}

mod playback_candidate;
use playback_candidate::{PendingPlayback, PlaybackCandidate};

#[derive(Clone, Copy)]
pub(super) struct PendingSceneDuplicate {
    pub source_scene: SceneId,
    pub project_generation: u64,
    pub select_on_completion: bool,
}

actions!(
    hex_editor,
    [
        ToggleFullscreen,
        TogglePlay,
        ToggleTrackLatency,
        ToggleBrowser,
        ToggleTrackPerformance,
        SearchBrowser,
        CreateSelectionFades,
        ToggleSnapGrid,
        CoarserGrid,
        FinerGrid,
        ThemeSettingsEscape,
        BrowserPrevious,
        BrowserNext,
        BrowserActivate,
        BrowserPreviewSelected,
        BrowserRandomSample,
        BrowserRandomSampleInContext,
        BrowserCollapseFolder,
        BrowserEscape,
        ToggleMute,
        ToggleSolo,
        ToggleRollingRecorderIsolation,
        KeepRollingAudioCapture,
        AdditiveSolo,
        CancelDragOrStop,
        PreviousTrack,
        NextTrack,
        LaunchSessionSelection,
        ImportAudio,
        NewProject,
        NewStreamingProject,
        OpenProject,
        OpenStreamingProject,
        OpenRelinkedProject,
        RecoverUntitledProject,
        RecoverSavedProject,
        RecoverPreviousSave,
        RecoverKeptSession,
        OpenAutomationRecovery,
        OpenSettings,
        OpenTuning,
        CloseTuning,
        CommitTuningName,
        CancelTuningName,
        SaveProject,
        SaveAsProject,
        InstallUpdateOnQuit,
        SaveAndRestartForUpdate,
        CancelUpdate,
        ExportProject,
        Undo,
        Redo,
        MoveLeft,
        MoveRight,
        MoveSceneUp,
        MoveSceneDown,
        TrimLeft,
        TrimRight,
        DeleteClip,
        DeleteSectionMarker,
        GroupSelection,
        RenameClip,
        RenameTrack,
        SelectPreviousReturn,
        SelectNextReturn,
        CommitTrackName,
        CancelTrackName,
        CommitClipName,
        CancelClipName,
        CopyTimeSelection,
        CutTimeSelection,
        PasteTimeSelection,
        PasteInPlace,
        InsertTimeSelection,
        CopyArrangementTime,
        CutArrangementTime,
        DuplicateArrangementTime,
        DeleteArrangementTime,
        InsertArrangementTime,
        ToggleFocalPoint,
        DuplicateClip,
        DuplicateAudioEvent,
        DuplicateAliasClip,
        AddLocator,
        PreviousLocator,
        NextLocator,
        MakeClipUnique,
        SplitClip,
        LoopSelection,
        SetScopeStart,
        SetScopeEnd,
        BounceToNewTracks,
        BounceAndMuteSources,
        BounceMixedRange,
        BounceMixedRangeAndMute,
        ToggleLoop,
        ZoomIn,
        ZoomOut,
        WaveformZoomIn,
        WaveformZoomOut,
        WaveformZoomReset,
        FitTimeline,
        ZoomToFit,
        PanTimelineLeft,
        PanTimelineRight,
        AddTrack,
        AddMidiTrack,
        AddMidiClip,
        RemoveTrack,
        RemoveHeaderTracks,
        SelectAllHeaderTracks,
        SelectAllMidiNotes,
        ToggleMidiDrawMode,
        CaptureMidi,
        CaptureAutomation,
        MidiOctaveUp,
        MidiOctaveDown,
        Quit
    ]
);

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = hex_editor, no_json)]
pub(super) struct Stop {
    return_to_beginning: bool,
}

#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = hex_editor, no_json)]
pub(super) struct OpenRecentProject {
    pub(super) path: std::path::PathBuf,
}

fn configure_editor_app(cx: &mut App) -> Result<(), String> {
    theme::load_fonts(cx)?;
    bind_editor_keys(cx);
    menus::install(cx, &[]);
    dialogs::install_project_actions(cx);
    cx.on_window_closed(|cx| {
        if cx.windows().is_empty() {
            close::quit_confirmed(cx);
        }
    })
    .detach();
    Ok(())
}

use keybindings::bind_editor_keys;

fn editor_window_options(cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, size(px(1240.0), px(760.0)), cx);
    WindowOptions {
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("hex".into()),
            appears_transparent: true,
            hide_native_window_controls: cfg!(target_os = "macos"),
            ..Default::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(880.0), px(540.0))),
        ..Default::default()
    }
}

pub(super) fn window_editor_entity(window: &Window, cx: &App) -> Option<gpui::Entity<EditorView>> {
    window.root::<EditorView>().flatten().or_else(|| {
        window
            .root::<playback_subviews::EditorWindowRoot>()
            .flatten()
            .map(|root| root.read(cx).editor_entity())
    })
}

fn install_close_guard(window: &mut Window, cx: &mut App, view: gpui::WeakEntity<EditorView>) {
    window.on_window_should_close(cx, move |window, cx| {
        view.update(cx, |view, cx| view.request_window_close(window, cx))
            .unwrap_or(true)
    });
}

pub(super) fn open_backend(cx: &mut App, backend: crate::EditorBackend) -> Result<(), String> {
    configure_editor_app(cx)?;
    close::install_quit_gate(cx);
    cx.open_window(editor_window_options(cx), move |window, cx| {
        let view = cx.new(|cx| EditorView::new_with_backend(window, cx, backend));
        install_close_guard(window, cx, view.downgrade());
        cx.new(|cx| playback_subviews::EditorWindowRoot::new(view, cx))
    })
    .map_err(|error| format!("could not open hex: {error}"))?;
    Ok(())
}

#[cfg(feature = "ui-test-support")]
pub(crate) use sampler_fixtures::{
    sampler_keyboard_fixture_status, sampler_load_fixture, sampler_midi_fixture_ready,
    sampler_source_fixture_view,
};

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EnqueuedNativeDeviceDrop {
    pub(super) project_generation: u64,
    pub(super) revision: u64,
    pub(super) source: hex_session::service::NativeDeviceDropSource,
    pub(super) track: TrackId,
    pub(super) before: Option<hex_project::DeviceId>,
    pub(super) replace: Option<hex_project::DeviceId>,
}

#[derive(Clone, Copy)]
struct DeferredTogglePlay {
    frame: u64,
    generation: u64,
    target: TogglePlayTarget,
}

#[derive(Clone, Copy)]
enum TogglePlayTarget {
    Publication,
    /// Only the matching proposal terminal can advance this intent.
    DeviceProposal {
        output: u64,
    },
    CommittedDevice {
        output: u64,
        revision: u64,
        audio_revision: Option<u64>,
    },
}

pub(super) struct EditorView {
    service: Service,
    track_switch_observation: Option<hex_session::service::TrackSwitchViewObservation>,
    transport_trace: Option<crate::diagnostics::TransportTrace>,
    audio: Option<crate::EditorAudio>,
    audio_events: std::sync::mpsc::Receiver<crate::EditorAudioEvent>,
    leftover_recovery: leftover_recovery::State,
    truncated_import: truncated_import::State,
    pub(in crate::editor) state: Option<Arc<ViewState>>,
    selected_track: Option<TrackId>,
    track_selection: selection::TrackSelection,
    gain_lane: gain_lane::GainLane,
    automation_view: automation_view::AutomationView,
    project_tempo_control: Option<tempo_input::Binding>,
    track_gain_controls: track_gain::Controls,
    gain_recorder: gain_recording::Recorder,
    native_automation_recorder: native_automation_recording::Recorder,
    automation_take_recovery: automation_take_recovery::Recovery,
    pub(in crate::editor) selected_clip: Option<ClipId>,
    clip_selection: clip_selection::ClipSelection,
    submitted_clip_cuts: Vec<pending_edit::Receipt>,
    clip_name_edit: Option<clip_name::NameEdit>,
    sections: arrangement_sections::Sections,
    locators: arrangement_locators::Locators,
    section_autoplay: bool,
    section_loop_key: section_launch::SectionLoopKey,
    focal_delete: focal_points::FocalDeleteState,
    track_name: track_name::TrackNameState,
    track_tags: track_tags::State,
    pub(in crate::editor) mode: EditorMode,
    pub(in crate::editor) browser: browser::BrowserState,
    pub(in crate::editor) device_panel: device_panel::DevicePanelState,
    pub(in crate::editor) midi_editor: domains::MidiEditorState,
    pub(in crate::editor) audio_detail: domains::AudioEventEditorState,
    pub(in crate::editor) session_grid: domains::SessionGridState,
    pub(in crate::editor) settings: domains::SettingsState,
    pub(in crate::editor) persistence: domains::PersistenceState,
    pub(in crate::editor) audio_pub: domains::AudioPublicationState,
    pub(in crate::editor) timeline_caches: domains::TimelineCacheState,
    pub(in crate::editor) interaction: domains::ArrangementInteractionState,
    poll_cadence: poll_cadence::PollCadence,
    pending_requests: VecDeque<Request>,
    audio_recorder: audio_recording::Recorder,
    record_mode: record_mode::RecordMode,
    capture_midi: capture_midi::CaptureMidiState,
    capture_automation: capture_automation::CaptureAutomationState,
    worker_requests_pending: usize,
    viewport: Option<Viewport>,
    arranger_navigation: arranger_navigation::Extent,
    waveform_zoom: waveform_zoom::State,
    zoom_fit: zoom_fit::State,
    show_track_latency: bool,
    track_meters: track_meters::State,
    track_performance: track_performance::State,
    play_intent: play_intent::Tracker,
    duplicate_intent: DuplicateIntent,
    pending_track_clipboard: Option<track_clipboard::Pending>,
    pending_empty_tracks: Vec<track_defaults::PendingEmptyTrack>,
    next_empty_track_id: u64,
    // Input context only: a committed cut can remove its focused header.
    // The next real selection intent or document generation invalidates it.
    track_clipboard_context: Option<(u64, u64)>,
    pending_group_copy: Option<group_copy::Pending>,
    committed_paste_view: Option<Arc<ViewState>>,
    committed_time_range_copy_view: Option<Arc<ViewState>>,
    group_selection_history: group_selection::SelectionHistory,
    pending_clip_move: Option<pending_clip_move::Pending>,
    /// The latest held move intent; only an exact callback revision can make it audible.
    expected_clip_preview: Option<hex_session::service::ClipMovePreviewIdentity>,
    applied_clip_preview: Option<(u64, hex_session::service::ClipMovePreviewIdentity)>,
    // Once a move has been submitted, a callback may outrun its metadata even
    // after input is canceled. Keep conservative revision tracking until reset.
    clip_preview_may_apply: bool,
    status: String,
    pub(in crate::editor) error: Option<display_error::DisplayError>,
    stream_source_warning: bool,
    recovery_failure: Option<Arc<hex_session::service::RecoveryFailure>>,
    recovery_prompt_open: bool,
    computer_keyboard: computer_keyboard::ComputerKeyboard,
    controller_input: controller_input::ControllerInput,
    _computer_keyboard_keys: gpui::Subscription,
    focus: FocusHandle,
    _scrub_focus_lifecycle: gpui::Subscription,
    track_scroll: track_layout::TrackScroll,
    track_layout: track_layout::TrackLayout,
    arrangement_focus: arrangement_focus::State,
    track_hierarchy_indent: track_hierarchy_indent::HierarchyIndent,
    track_reorder: track_reorder::TrackReorder,
    #[cfg(all(test, feature = "ui-test-support"))]
    track_row_builds: usize,
    redraw_gate: RedrawGate,
    cpu_meter: cpu_meter::CpuMeter,
    cpu_profiler: cpu_profiler::State,
    output_meter_frame: Option<refresh::AudioFrame>,
    playback_subviews: playback_subviews::PlaybackSubviews,
    section_marker_only_modifier: bool,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
    disk_overload: disk_overload::DiskOverload,
    pub(in crate::editor) project_generation: u64,
    track_io: track_io::TrackIoUiState,
    #[cfg(test)]
    test_probes: domains::EditorTestProbes,
    snap_grid: musical_time::SnapGrid,
    input_quantization: hex_project::InputQuantization,
    #[cfg(test)]
    test_environment: Arc<test_environment::Environment>,
    context_menu: Option<crate::context_menu::PopupMenu<context_menu::EditorContextAction>>,
}

/// Canonical foreground overlay/popover currently open over the editor workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ActiveOverlayKind {
    ContextMenu,
    TrackIoMenu,
    SendMenu,
    ControllerInput,
    ThemeSettings,
    TuningSettings,
    Changelog,
    CpuProfiler,
    IssueReport,
    MissingMedia,
    DevicePicker,
    SourceNaming,
    DeviceAddMenu,
    DeviceInsertConfirmation,
    MarkTypeEditor,
    UpdatePreparing,
}

impl EditorView {
    /// Single source of truth for any active modal or popover overlay covering
    /// the workspace, including `self.track_io.menu`.
    pub(super) fn active_overlay_kind(&self) -> Option<ActiveOverlayKind> {
        if self.context_menu.is_some() {
            Some(ActiveOverlayKind::ContextMenu)
        } else if self.track_io.menu.is_some() {
            Some(ActiveOverlayKind::TrackIoMenu)
        } else if self.session_grid.send_menu_track.is_some() {
            Some(ActiveOverlayKind::SendMenu)
        } else if self.controller_input_is_open() {
            Some(ActiveOverlayKind::ControllerInput)
        } else if self.settings.theme.open {
            Some(ActiveOverlayKind::ThemeSettings)
        } else if self.settings.tuning.open {
            Some(ActiveOverlayKind::TuningSettings)
        } else if self.settings.changelog.is_open() {
            Some(ActiveOverlayKind::Changelog)
        } else if self.cpu_profiler.is_open() {
            Some(ActiveOverlayKind::CpuProfiler)
        } else if self.settings.issue_report.is_open() {
            Some(ActiveOverlayKind::IssueReport)
        } else if self.settings.missing_media.is_some() {
            Some(ActiveOverlayKind::MissingMedia)
        } else if device_panel::picker_is_open(self) {
            Some(ActiveOverlayKind::DevicePicker)
        } else if device_panel::source_naming(self) {
            Some(ActiveOverlayKind::SourceNaming)
        } else if self.audio_detail.clip_view_open
            && self.device_panel.active
            && self.device_panel.add_menu_is_open(self.state.as_deref())
        {
            Some(ActiveOverlayKind::DeviceAddMenu)
        } else if self.device_panel.insert_confirmation.is_some() {
            Some(ActiveOverlayKind::DeviceInsertConfirmation)
        } else if self.is_focal_mark_editor_open() {
            Some(ActiveOverlayKind::MarkTypeEditor)
        } else if self.update_preparing() {
            Some(ActiveOverlayKind::UpdatePreparing)
        } else {
            None
        }
    }

    pub(super) fn has_blocking_overlay(&self) -> bool {
        self.active_overlay_kind().is_some()
    }

    /// Modal operations retain project selections but must not delete them.
    pub(super) fn selection_delete_blocked(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || self.has_blocking_overlay()
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ArrangementPan {
    generation: u64,
    revision: u64,
    last_x: f32,
    last_y: f32,
    timeline_width: f32,
}

#[cfg(test)]
mod shortcut_tests;

pub(crate) fn user_home_directory() -> Option<std::path::PathBuf> {
    user_home_directory_from(std::env::var_os("HOME"), std::env::var_os("USERPROFILE"))
}

fn user_home_directory_from(
    home: Option<std::ffi::OsString>,
    user_profile: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    home.filter(|value| !value.is_empty())
        .or_else(|| {
            #[cfg(windows)]
            {
                user_profile.filter(|value| !value.is_empty())
            }
            #[cfg(not(windows))]
            {
                let _ = user_profile;
                None
            }
        })
        .map(std::path::PathBuf::from)
}

#[cfg(test)]
mod home_directory_tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;

    #[test]
    fn prefers_nonempty_home_and_uses_userprofile_on_windows() {
        assert_eq!(
            user_home_directory_from(
                Some(OsString::from("/explicit-home")),
                Some(OsString::from("C:\\Users\\profile")),
            ),
            Some(PathBuf::from("/explicit-home"))
        );
        assert_eq!(user_home_directory_from(None, None), None);
        assert_eq!(
            user_home_directory_from(Some(OsString::new()), Some(OsString::new())),
            None
        );
        let fallback = user_home_directory_from(
            Some(OsString::new()),
            Some(OsString::from("C:\\Users\\hex")),
        );
        if cfg!(windows) {
            assert_eq!(fallback, Some(PathBuf::from("C:\\Users\\hex")));
            assert_eq!(
                user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
                Some(PathBuf::from("C:\\Users\\hex"))
            );
            if std::env::var_os("USERPROFILE").is_some_and(|value| !value.is_empty()) {
                assert!(user_home_directory().is_some());
            }
        } else {
            assert_eq!(fallback, None);
            assert_eq!(
                user_home_directory_from(None, Some(OsString::from("C:\\Users\\hex"))),
                None
            );
        }
    }
}
