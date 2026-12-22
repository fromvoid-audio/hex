//! Editor keyboard shortcut bindings and key-context constants.

use super::*;

// Text drafts and TextInput fields own printable keys; modified commands retain their finalization paths.
const EDITOR_PRINTABLE_KEY_CONTEXT: &str = "hex_editor && !hex_text_editing && !hex_text_input";
const TOGGLE_LOOP_KEY_CONTEXT: &str = "hex_editor && !hex_text_editing";
const TRANSPORT_KEY_CONTEXT: &str =
    "hex_editor && !hex_text_editing && !hex_text_input && !hex_numeric_control";
const ARRANGEMENT_EDIT_KEY_CONTEXT: &str = "hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection";
const ARRANGEMENT_GROUP_KEY_CONTEXT: &str =
    "hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_device_selection";

pub(super) fn bind_editor_keys(cx: &mut App) {
    crate::tooltips::bind_keys(cx);
    changelog::bind_keys(cx);
    cpu_profiler::bind_keys(cx);
    issue_report::bind_keys(cx);
    hex_widgets::bind_response_graph_keys(cx);
    hex_widgets::bind_bar_editor_keys(cx);
    device_panel::bind_operator_keys(cx);
    device_panel::bind_picker_keys(cx);
    device_panel::bind_source_picker_keys(cx);
    device_panel::bind_source_manager_keys(cx);
    device_panel::bind_keyboard_keys(cx);
    plugin_effect::bind_keys(cx);
    section_launch::bind_keys(cx);
    clip_name::bind_keys(cx);
    track_name::bind_keys(cx);
    console_returns::bind_keys(cx);
    device_panel::bind_modulator_keys(cx);
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("escape", ThemeSettingsEscape, Some("hex_theme_settings")),
        KeyBinding::new("`", ToggleRecord, Some(TRANSPORT_KEY_CONTEXT)),
        KeyBinding::new("§", ToggleMetronome, Some(TRANSPORT_KEY_CONTEXT)),
        KeyBinding::new("§", ToggleMetronome, Some("hex_browser")),
        KeyBinding::new("cmd-k", ToggleMetronome, Some(TRANSPORT_KEY_CONTEXT)),
        KeyBinding::new("cmd-k", ToggleMetronome, Some("hex_browser")),
        // `s` (toggle isolated solo for selected track(s)), `shift-s`
        // (additively toggle selected track(s) solo), `alt-s` (clear regular
        // solos while retaining locked solos), `shift-alt-s` (toggle locked
        // solo for selected track(s)), `\` (mute/unmute selected track(s)
        // or focused Return), and `shift-r` (global reference/mix A/B toggle)
        // are primary capture-phase hotkeys handled in `EditorView::handle_solo_key_down`,
        // `EditorView::handle_mute_key_down`, `EditorView::handle_reference_audition_key_down`,
        // `DeviceOverlaysView`, and `intercept_keystrokes` so they work from anywhere
        // (including device parameter adjustments, browser, overlays, and unmounted focus).
        // `s`/`shift-s`/`alt-s` yield to automation snapping (`s`/`shift-s`),
        // computer MIDI keyboard / tuning audition, active text editing (including
        // numeric text entry), and blocking modals; `\` yields to free-text inputs
        // and blocking modals; `shift-r` yields only to free-text inputs.
        KeyBinding::new("cmd-shift-i", ToggleRollingRecorderIsolation, Some("hex_editor")),
        KeyBinding::new("cmd-shift-k", KeepRollingAudioCapture, Some("hex_editor")),
        KeyBinding::new(
            "up",
            PreviousTrack,
            Some("hex_editor && !hex_mark_menu && !hex_text_input"),
        ),
        KeyBinding::new(
            "down",
            NextTrack,
            Some("hex_editor && !hex_mark_menu && !hex_text_input"),
        ),
        KeyBinding::new(
            "enter",
            LaunchSessionSelection,
            Some("hex_editor && !hex_mark_menu && !hex_text_input"),
        ),
        escape_binding(),
        KeyBinding::new("escape", CancelDragOrStop, Some("hex_track_io_menu")),
        KeyBinding::new("escape", CancelDragOrStop, Some("hex_send_menu")),
        KeyBinding::new("t", AddTrack, Some(EDITOR_PRINTABLE_KEY_CONTEXT)),
        KeyBinding::new("cmd-alt-b", ToggleBrowser, None),
        KeyBinding::new("cmd-shift-f", SearchProject, None),
        KeyBinding::new("cmd-shift-p", OpenCommandPalette, None),
        KeyBinding::new("cmd-/", OpenCommandPalette, None),
        KeyBinding::new("cmd-alt-z", ToggleUndoHistory, None),
        KeyBinding::new("cmd-f", SearchBrowser, None),
        KeyBinding::new("alt-f", ApplyClipFades, Some(EDITOR_PRINTABLE_KEY_CONTEXT)),
        KeyBinding::new("cmd-alt-f", CreateSelectionFades, None),
        KeyBinding::new("up", BrowserPrevious, Some("hex_browser")),
        KeyBinding::new("down", BrowserNext, Some("hex_browser")),
        KeyBinding::new("right", BrowserPreviewSelected, Some("hex_browser")),
        KeyBinding::new("r", BrowserRandomSample, Some("hex_browser")),
        KeyBinding::new("cmd-r", BrowserRenameSelected, Some("hex_browser")),
        KeyBinding::new("cmd-alt-r", BrowserRandomSampleInContext, Some("hex_browser")),
        KeyBinding::new("left", BrowserCollapseFolder, Some("hex_browser")),
        KeyBinding::new("escape", BrowserEscape, Some("hex_browser")),
        KeyBinding::new("up", BrowserPrevious, Some("hex_browser_search")),
        KeyBinding::new("down", BrowserNext, Some("hex_browser_search")),
        KeyBinding::new("enter", BrowserActivate, Some("hex_browser_search")),
        KeyBinding::new(
            "cmd-alt-r",
            BrowserRandomSampleInContext,
            Some("hex_browser_search"),
        ),
        KeyBinding::new("escape", BrowserEscape, Some("hex_browser_search")),
        KeyBinding::new("cmd-shift-t", AddMidiTrack, Some("hex_editor")),
        KeyBinding::new("cmd-shift-m", AddMidiClip, Some("hex_editor")),
        KeyBinding::new("cmd-o", OpenProject, Some("hex_editor")),
        KeyBinding::new("cmd-n", NewProject, Some("hex_editor")),
        KeyBinding::new("cmd-s", SaveProject, Some("hex_editor")),
        KeyBinding::new("cmd-shift-s", SaveAsProject, Some("hex_editor")),
        KeyBinding::new("cmd-shift-e", ExportProject, Some("hex_editor")),
        KeyBinding::new("cmd-alt-t", OpenTuning, None),
        KeyBinding::new("escape", CloseTuning, Some("hex_tuning")),
        KeyBinding::new("enter", CommitTuningName, Some("hex_tuning_name")),
        KeyBinding::new("escape", CancelTuningName, Some("hex_tuning_name")),
        KeyBinding::new("cmd-z", Undo, Some("hex_tuning")),
        KeyBinding::new("cmd-shift-z", Redo, Some("hex_tuning")),
        KeyBinding::new("cmd-z", Undo, Some("hex_editor")),
        KeyBinding::new("cmd-z", Undo, Some("hex_gain_numeric_editor")),
        KeyBinding::new("cmd-shift-z", Redo, Some("hex_editor")),
        KeyBinding::new("cmd-shift-z", Redo, Some("hex_gain_numeric_editor")),
        KeyBinding::new("cmd-z", Undo, Some("hex_device_overlay > hex_response_graph")),
        KeyBinding::new("cmd-shift-z", Redo, Some("hex_device_overlay > hex_response_graph")),
        KeyBinding::new("left", MoveLeft, Some("hex_editor")),
        KeyBinding::new("right", MoveRight, Some("hex_editor")),
        KeyBinding::new("shift-left", TrimLeft, Some("hex_editor")),
        KeyBinding::new("shift-right", TrimRight, Some("hex_editor")),
        KeyBinding::new("backspace", DeleteClip, Some("hex_editor")),
        KeyBinding::new("delete", DeleteClip, Some("hex_editor")),
        KeyBinding::new(
            "x",
            DeleteClip,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_device_selection && !hex_response_graph_remove && !hex_track_header"),
        ),
        KeyBinding::new("alt-cmd-backspace", DeleteSectionMarker, Some("hex_editor")),
        KeyBinding::new("alt-cmd-delete", DeleteSectionMarker, Some("hex_editor")),
        KeyBinding::new("shift-g", RegroupAudioLoop, Some(ARRANGEMENT_GROUP_KEY_CONTEXT)),
        KeyBinding::new("g", GroupSelection, Some(ARRANGEMENT_GROUP_KEY_CONTEXT)),
        KeyBinding::new(
            "secondary-g",
            ConsolidateSelection,
            Some(ARRANGEMENT_GROUP_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "alt-g",
            ConsolidateSelection,
            Some(ARRANGEMENT_GROUP_KEY_CONTEXT),
        ),
        KeyBinding::new("cmd-c", CopyTimeSelection, Some("hex_editor")),
        KeyBinding::new("cmd-shift-c", CopyArrangementTime, Some("hex_editor")),
        KeyBinding::new(
            "cmd-alt-c",
            CaptureMidi,
            Some("hex_editor && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new(
            "cmd-alt-a",
            CaptureAutomation,
            Some("hex_editor && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new("cmd-x", CutTimeSelection, Some("hex_editor")),
        KeyBinding::new("cmd-shift-x", CutArrangementTime, Some("hex_editor")),
        KeyBinding::new("cmd-v", PasteTimeSelection, Some("hex_editor")),
        KeyBinding::new("cmd-shift-v", InsertTimeSelection, Some("hex_editor")),
        KeyBinding::new("cmd-shift-d", DuplicateArrangementTime, Some("hex_editor")),
        KeyBinding::new("cmd-shift-backspace", DeleteArrangementTime, Some("hex_editor")),
        KeyBinding::new("cmd-shift-delete", DeleteArrangementTime, Some("hex_editor")),
        KeyBinding::new(
            "cmd-i",
            InsertArrangementTime,
            Some("hex_editor && !hex_text_editing && !hex_text_input"),
        ),
        // `'` (track marks brush mode toggle / hold-`'` brush selector) is
        // handled directly in `capture_key_down`/`capture_key_up` (`focal_points`)
        // so tapping `'` toggles brush mode on/off and holding `'` picks the active brush.
        KeyBinding::new("cmd-d", DuplicateAliasClip, Some("hex_editor && !hex_midi")),
        KeyBinding::new("cmd-d", DuplicateClip, Some("hex_audio_events")),
        KeyBinding::new("d", DuplicateAudioEvent, Some("hex_audio_events && !hex_text_editing && !hex_text_input")),
        KeyBinding::new("shift-d", DuplicateTracksWithoutClips, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_numeric_control && !hex_midi && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("d", DuplicateClip, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("i", AddLocator, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("cmd-alt-left", PreviousLocator, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("cmd-alt-right", NextLocator, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("shift-i", MakeClipUnique, Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection")),
        KeyBinding::new("cmd-alt-up", MoveSceneUp, Some("hex_editor")),
        KeyBinding::new("cmd-alt-down", MoveSceneDown, Some("hex_editor")),
        KeyBinding::new("e", SplitClip, Some(EDITOR_PRINTABLE_KEY_CONTEXT)),
        KeyBinding::new(
            "y",
            ToggleObjectTimeSelection,
            Some(EDITOR_PRINTABLE_KEY_CONTEXT),
        ),
        KeyBinding::new("cmd-y", PasteOverSelection, Some(ARRANGEMENT_EDIT_KEY_CONTEXT)),
        KeyBinding::new("cmd-l", ToggleLoop, Some(TOGGLE_LOOP_KEY_CONTEXT)),
        // `b` toggles draw mode inside the midi editor (`hex_midi`).
        // Arrangement has no draw mode, so `b` bounces and mutes sources there,
        // while `cmd-b` bounces while retaining the originals unmuted.
        KeyBinding::new(
            "b",
            BounceAndMuteSources,
            Some(ARRANGEMENT_EDIT_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "cmd-b",
            BounceToNewTracks,
            Some("hex_editor && !hex_text_editing && !hex_midi && !hex_audio_events"),
        ),
        KeyBinding::new(
            "shift-b",
            BounceMixedRangeAndMute,
            Some(ARRANGEMENT_EDIT_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "cmd-shift-b",
            BounceMixedRange,
            Some(ARRANGEMENT_EDIT_KEY_CONTEXT),
        ),
        // `l` is handled directly in `capture_key_down`/`capture_key_up`
        // (`arrangement_locators::review_markers`) for project review bookmarks:
        // tap `l` to bookmark the play point, hold `l` to drag or remove bookmarks.
        // `w` is intercepted by `section_loop_key_down` when `hex_arrangement_sections`
        // is active (hold `w` + click section loops it; tap `w` loops the selection),
        // and fires here directly in clip/MIDI editors or when no sections exist.
        KeyBinding::new(
            "w",
            LoopSelection,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_arrangement_sections"),
        ),
        KeyBinding::new(
            "[",
            SetScopeStart,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_numeric_control"),
        ),
        KeyBinding::new(
            "]",
            SetScopeEnd,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_numeric_control"),
        ),
        KeyBinding::new("cmd-=", ZoomIn, Some("hex_editor")),
        KeyBinding::new(
            "+",
            CoarserGrid,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi"),
        ),
        KeyBinding::new(
            "-",
            FinerGrid,
            Some("hex_editor && !hex_text_editing && !hex_text_input && !hex_midi"),
        ),
        KeyBinding::new("cmd-+", ZoomIn, Some("hex_editor")),
        KeyBinding::new("cmd--", ZoomOut, Some("hex_editor")),
        KeyBinding::new("cmd-alt-=", WaveformZoomIn, Some("hex_editor")),
        KeyBinding::new("cmd-alt-+", WaveformZoomIn, Some("hex_editor")),
        KeyBinding::new("cmd-alt--", WaveformZoomOut, Some("hex_editor")),
        KeyBinding::new("cmd-alt-0", WaveformZoomReset, Some("hex_editor")),
        KeyBinding::new("cmd-0", FitTimeline, Some("hex_editor")),
        KeyBinding::new(
            "z",
            ZoomToFit,
            Some("hex_editor && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new(
            "v",
            PasteInPlace,
            Some(
                "hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection",
            ),
        ),
        KeyBinding::new(
            "shift-v",
            PasteBounce,
            Some(
                "hex_editor && !hex_text_editing && !hex_text_input && !hex_midi && !hex_audio_events && !hex_device_selection",
            ),
        ),
        KeyBinding::new("alt-left", PanTimelineLeft, Some("hex_editor")),
        KeyBinding::new("alt-right", PanTimelineRight, Some("hex_editor")),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new(
            "q",
            QuantizeMidiNotes,
            Some("hex_midi && !hex_text_editing && !hex_text_input && !hex_numeric_control"),
        ),
        KeyBinding::new(
            "alt-q",
            QuantizeArrangementClip,
            Some("hex_arrangement_clip_selection && !hex_text_editing && !hex_text_input && !hex_numeric_control"),
        ),
        #[cfg(target_os = "windows")]
        KeyBinding::new("f11", ToggleFullscreen, None),
        KeyBinding::new(
            "cmd-a",
            SelectAllTrackClips,
            Some("hex_arrangement_clip_selection"),
        ),
        KeyBinding::new("cmd-a", SelectAllMidiNotes, Some("hex_midi")),
        KeyBinding::new("cmd-a", SelectAllMidiNotes, Some("hex_audio_events")),
        KeyBinding::new("cmd-4", ToggleSnapGrid, Some("hex_editor")),
        KeyBinding::new("b", ToggleMidiDrawMode, Some("hex_midi && !hex_text_input")),
        KeyBinding::new("shift-up", MidiOctaveUp, Some("hex_midi")),
        KeyBinding::new("shift-down", MidiOctaveDown, Some("hex_midi")),
    ]);
    hex_widgets::bind_numeric_control_keys(cx);
    hex_widgets::bind_selector_keys(cx);
    // GPUI resolves actions before raw key capture. Leave Space unbound here
    // so the editor's repeat-aware transport handler gets it even in a popup.
    cx.bind_keys([KeyBinding::new(
        "space",
        gpui::NoAction,
        Some("hex_selector"),
    )]);
    hex_widgets::bind_text_input_keys(cx);
    // Foreground automation handles clipboard and duplicate actions. Other
    // background clip shortcuts have no target while automation owns focus.
    cx.bind_keys(
        [
            "left",
            "right",
            "shift-left",
            "shift-right",
            "cmd-shift-m",
            "cmd-r",
            "i",
            "e",
            "b",
            "cmd-b",
            "r",
            "g",
            "secondary-g",
            "alt-g",
            "v",
            "y",
        ]
        .map(|key| KeyBinding::new(key, gpui::NoAction, Some("hex_arrangement_automation"))),
    );
    // Header commands retain track clipboard/rename semantics; these general
    // Arrangement commands would otherwise edit the retained background clips.
    cx.bind_keys(
        [
            "left",
            "right",
            "shift-left",
            "shift-right",
            "cmd-shift-m",
            "b",
            "cmd-b",
            "secondary-g",
            "alt-g",
            "i",
            "v",
            "y",
        ]
        .map(|key| KeyBinding::new(key, gpui::NoAction, Some("hex_automation_track_header"))),
    );
    // Strict blocking modals must not allow global workspace/panel shortcuts to
    // open hidden panels behind them or steal modal focus.
    for context in [
        "hex_update_preparing",
        "hex_device_confirmation",
        "hex_missing_media",
    ] {
        cx.bind_keys(
            [
                "cmd-f",
                "cmd-alt-b",
                "cmd-alt-f",
                "cmd-,",
                "cmd-alt-t",
                "cmd-shift-l",
                "cmd-shift-r",
            ]
            .map(|key| KeyBinding::new(key, gpui::NoAction, Some(context))),
        );
    }
}

pub(super) fn escape_binding() -> KeyBinding {
    KeyBinding::new(
        "escape",
        CancelDragOrStop,
        Some("hex_editor && !hex_mark_menu"),
    )
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    #[test]
    fn metronome_bindings_parse_for_ansi_and_iso_and_respect_text_and_numeric_contexts() {
        let iso = gpui::Keystroke::parse("§").expect("§ keystroke must parse");
        assert_eq!(iso.key, "§");
        assert_eq!(iso.modifiers, gpui::Modifiers::none());
        let ansi = gpui::Keystroke::parse("cmd-k").expect("cmd-k keystroke must parse");
        assert_eq!(ansi.key, "k");
        assert_eq!(ansi.modifiers, gpui::Modifiers::command());

        let editor_predicate =
            gpui::KeyBindingContextPredicate::parse(TRANSPORT_KEY_CONTEXT).unwrap();
        let browser_predicate = gpui::KeyBindingContextPredicate::parse("hex_browser").unwrap();
        let matches = |predicate: &gpui::KeyBindingContextPredicate, stack: &[&str]| {
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            predicate.depth_of(&contexts).is_some()
        };

        assert!(matches(&editor_predicate, &["hex_editor"]));
        assert!(matches(&editor_predicate, &["hex_editor", "hex_midi"]));
        assert!(!matches(
            &editor_predicate,
            &["hex_editor hex_text_editing"]
        ));
        assert!(!matches(
            &editor_predicate,
            &["hex_editor", "hex_text_input"]
        ));
        assert!(!matches(
            &editor_predicate,
            &["hex_editor", "hex_numeric_control"]
        ));
        assert!(!matches(&editor_predicate, &["hex_browser_search"]));

        assert!(matches(&browser_predicate, &["hex_browser"]));
        assert!(!matches(&browser_predicate, &["hex_browser_search"]));
        assert!(!matches(
            &browser_predicate,
            &["hex_browser_inline_edit hex_text_editing"]
        ));

        for chord in ["§", "cmd-k"] {
            let editor_binding =
                KeyBinding::new(chord, ToggleMetronome, Some(TRANSPORT_KEY_CONTEXT));
            let browser_binding = KeyBinding::new(chord, ToggleMetronome, Some("hex_browser"));
            assert_eq!(editor_binding.keystrokes().len(), 1);
            assert_eq!(browser_binding.keystrokes().len(), 1);
        }
    }

    #[test]
    fn printable_and_bounce_editor_contexts_exclude_hex_text_input() {
        let matches = |expr: &str, stack: &[&str]| {
            let predicate = gpui::KeyBindingContextPredicate::parse(expr).unwrap();
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            predicate.depth_of(&contexts).is_some()
        };

        for expr in [
            EDITOR_PRINTABLE_KEY_CONTEXT,
            ARRANGEMENT_EDIT_KEY_CONTEXT,
            "hex_editor && !hex_mark_menu && !hex_text_input",
            "hex_editor && !hex_text_editing && !hex_text_input && !hex_arrangement_sections",
            "hex_editor && !hex_text_editing && !hex_text_input && !hex_midi",
        ] {
            assert!(
                matches(expr, &["hex_editor"]),
                "context {expr:?} must match plain hex_editor"
            );
            assert!(
                !matches(expr, &["hex_editor", "hex_text_input"]),
                "context {expr:?} must NOT match while a hex_text_input (e.g. VST3 search) is focused"
            );
        }
    }

    #[test]
    fn command_l_loop_toggle_binding_parses_and_respects_text_editing_context() {
        let keystroke = gpui::Keystroke::parse("cmd-l").expect("cmd-l keystroke must parse");
        assert_eq!(keystroke.key, "l");
        assert_eq!(keystroke.modifiers, gpui::Modifiers::command());

        let predicate = gpui::KeyBindingContextPredicate::parse(TOGGLE_LOOP_KEY_CONTEXT).unwrap();
        let matches = |stack: &[&str]| {
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            predicate.depth_of(&contexts).is_some()
        };

        assert!(matches(&["hex_editor"]));
        assert!(matches(&["hex_editor", "hex_midi"]));
        assert!(!matches(&["hex_editor hex_text_editing"]));
        assert!(!matches(&["hex_editor", "hex_text_editing"]));
        assert!(!matches(&["hex_project_tempo_editor hex_text_editing"]));
        assert!(!matches(&["hex_browser_search"]));

        let binding = KeyBinding::new("cmd-l", ToggleLoop, Some(TOGGLE_LOOP_KEY_CONTEXT));
        assert_eq!(binding.keystrokes().len(), 1);
    }

    #[test]
    fn mute_key_context_allows_device_and_workspace_surfaces_but_blocks_free_text_and_modals() {
        let blocked = |stack: &[&str]| {
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            super::super::render::mute_key_blocked_by_context(&contexts)
        };

        for allowed in [
            &["hex_editor"][..],
            &["hex_editor", "hex_numeric_control"],
            &["hex_editor", "hex_device_selection", "hex_numeric_control"],
            &[
                "hex_editor",
                "hex_device_selection",
                "hex_numeric_control hex_text_editing",
            ],
            &["hex_gain_numeric_editor", "hex_numeric_control"],
            &[
                "hex_gain_numeric_editor",
                "hex_numeric_control hex_text_editing",
            ],
            &[
                "hex_project_tempo_editor hex_text_editing",
                "hex_numeric_control hex_text_editing",
            ],
            &["hex_response_graph_remove"],
            &["hex_response_graph"],
            &["hex_editor", "hex_device_selection", "hex_bar_editor"],
            &["hex_editor", "hex_device_selection", "hex_selector_open"],
            &["hex_editor", "hex_device_selection", "hex_modulator_slot"],
            &["hex_browser"],
            &["hex_tuning"],
            &["hex_theme_settings"],
            &["hex_cpu_profiler"],
            &["hex_controller_input"],
        ] {
            assert!(
                !blocked(allowed),
                "primary `\\` mute shortcut must work in context stack {allowed:?}"
            );
        }

        for disallowed in [
            &["hex_editor", "hex_text_input"][..],
            &["hex_browser_search"],
            &["hex_browser_inline_edit hex_text_editing"],
            &["hex_track_name hex_text_editing"],
            &["hex_clip_name hex_text_editing"],
            &["hex_source_name hex_text_editing"],
            &["hex_tuning_name hex_text_editing"],
            &["hex_device_picker hex_text_editing"],
            &["hex_update_preparing"],
            &["hex_device_confirmation"],
            &["hex_missing_media"],
            &["hex_issue_report"],
        ] {
            assert!(
                blocked(disallowed),
                "primary `\\` mute shortcut must yield in context stack {disallowed:?}"
            );
        }
    }

    #[test]
    fn solo_key_context_allows_non_editing_surfaces_but_blocks_text_editing_and_modals() {
        let blocked = |stack: &[&str]| {
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            super::super::render::solo_key_blocked_by_context(&contexts)
        };

        for allowed in [
            &["hex_editor"][..],
            &["hex_editor", "hex_numeric_control"],
            &["hex_editor", "hex_device_selection", "hex_numeric_control"],
            &["hex_gain_numeric_editor", "hex_numeric_control"],
            &["hex_response_graph_remove"],
            &["hex_response_graph"],
            &["hex_editor", "hex_device_selection", "hex_bar_editor"],
            &["hex_editor", "hex_device_selection", "hex_selector_open"],
            &["hex_editor", "hex_device_selection", "hex_modulator_slot"],
            &["hex_editor", "hex_midi"],
            &["hex_editor", "hex_audio_events"],
            &["hex_browser"],
            &["hex_tuning"],
            &["hex_theme_settings"],
            &["hex_cpu_profiler"],
            &["hex_controller_input"],
        ] {
            assert!(
                !blocked(allowed),
                "primary `s` solo shortcut must work in context stack {allowed:?}"
            );
        }

        for disallowed in [
            &["hex_editor", "hex_text_input"][..],
            &["hex_browser_search"],
            &["hex_browser_inline_edit hex_text_editing"],
            &["hex_track_name hex_text_editing"],
            &["hex_clip_name hex_text_editing"],
            &["hex_source_name hex_text_editing"],
            &["hex_tuning_name hex_text_editing"],
            &["hex_device_picker hex_text_editing"],
            &[
                "hex_editor",
                "hex_device_selection",
                "hex_numeric_control hex_text_editing",
            ],
            &[
                "hex_gain_numeric_editor",
                "hex_numeric_control hex_text_editing",
            ],
            &[
                "hex_project_tempo_editor hex_text_editing",
                "hex_numeric_control hex_text_editing",
            ],
            &["hex_update_preparing"],
            &["hex_device_confirmation"],
            &["hex_missing_media"],
            &["hex_issue_report"],
        ] {
            assert!(
                blocked(disallowed),
                "primary `s` solo shortcut must yield in context stack {disallowed:?}"
            );
        }
    }

    #[test]
    fn toggle_object_time_selection_key_respects_text_contexts() {
        let keystroke = gpui::Keystroke::parse("y").expect("y keystroke must parse");
        assert_eq!(keystroke.key, "y");
        assert_eq!(keystroke.modifiers, gpui::Modifiers::none());

        let predicate =
            gpui::KeyBindingContextPredicate::parse(EDITOR_PRINTABLE_KEY_CONTEXT).unwrap();
        let matches = |stack: &[&str]| {
            let contexts: Vec<_> = stack
                .iter()
                .map(|ctx| gpui::KeyContext::parse(ctx).unwrap())
                .collect();
            predicate.depth_of(&contexts).is_some()
        };

        assert!(matches(&["hex_editor"]));
        assert!(matches(&["hex_editor", "hex_midi"]));
        assert!(!matches(&["hex_editor hex_text_editing"]));
        assert!(!matches(&["hex_editor", "hex_text_input"]));
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod metronome_shortcut_ui_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use hex_engine::PlaybackAction;
    use std::sync::Arc;

    #[gpui::test]
    fn metronome_shortcuts_toggle_in_editor_and_browser_but_section_key_types_in_search(
        cx: &mut TestAppContext,
    ) {
        cx.update(bind_editor_keys);
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        let _output_serial = hex_audio::worker_fixture::serial_output();
        let (mut output, _backend) =
            hex_audio::worker_fixture::open_after_retirement(48_000, true).unwrap();
        let client = output.take_client().unwrap();
        editor.update(cx, |view, _| {
            view.audio = Some(crate::EditorAudio {
                control: client,
                sample_rate: 48_000,
                label: "test".into(),
                spectrum_error: None,
                mode: hex_session::DocumentAudioMode::Resident,
            });
        });
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        // Editor focus: both `§` (ISO) and `cmd-k` (ANSI) queue a metronome toggle.
        visual.update(|window, cx| editor.read(cx).focus.focus(window));
        for chord in ["§", "cmd-k"] {
            visual.simulate_keystrokes(chord);
            visual.run_until_parked();
            editor.update(visual, |view, _| {
                assert!(
                    view.audio_pub
                        .pending_audio_commands
                        .iter()
                        .any(|pending| matches!(
                            pending.action,
                            PlaybackAction::SetMetronome(true)
                        )),
                    "pressing {chord} in editor must queue metronome enable"
                );
                view.audio_pub.pending_audio_commands.clear();
                view.audio_pub.desired_metronome = None;
            });
        }

        // Browser results focus: both `§` and `cmd-k` toggle the metronome.
        editor.update(visual, |view, cx| {
            view.browser.open = true;
            view.browser.section = super::super::browser::BrowserSection::Instruments;
            cx.notify();
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            editor.update(cx, |view, cx| view.browser_next(window, cx));
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(
                editor.read(cx).browser_key_context(window, cx),
                "hex_browser"
            );
        });
        for chord in ["§", "cmd-k"] {
            visual.simulate_keystrokes(chord);
            visual.run_until_parked();
            editor.update(visual, |view, _| {
                assert!(
                    view.audio_pub
                        .pending_audio_commands
                        .iter()
                        .any(|pending| matches!(
                            pending.action,
                            PlaybackAction::SetMetronome(true)
                        )),
                    "pressing {chord} in browser results must queue metronome enable"
                );
                view.audio_pub.pending_audio_commands.clear();
                view.audio_pub.desired_metronome = None;
            });
        }

        // Browser search focus: `§` types into search and does not toggle metronome.
        let search = visual.debug_bounds("browser-search").unwrap().center();
        visual.simulate_click(search, Modifiers::default());
        visual.simulate_keystrokes("§");
        visual.run_until_parked();
        editor.read_with(visual, |view, cx| {
            assert_eq!(view.browser.search.read(cx).text(), "§");
            assert!(
                view.audio_pub.pending_audio_commands.is_empty(),
                "pressing § in search must not toggle metronome"
            );
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod loop_toggle_shortcut_ui_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use std::sync::Arc;

    #[gpui::test]
    fn command_l_toggles_loop_on_and_off_across_modes_and_respects_text_editing(
        cx: &mut TestAppContext,
    ) {
        cx.update(bind_editor_keys);
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| editor.read(cx).focus.focus(window));

        // Seed a disabled loop region so we verify toggle on -> off while preserving bounds.
        editor.update(visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 24_000,
                    end: 48_000,
                    enabled: false,
                })
            )));
        });
        super::super::loop_selection_ui_test::pump(&editor, visual);

        let loop_region = |visual: &VisualTestContext| {
            editor.read_with(visual, |view, _| {
                view.state.as_ref().unwrap().project.loop_region()
            })
        };

        // Arrangement: cmd-l toggles loop on, preserving bounds.
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        let region = loop_region(visual).unwrap();
        assert_eq!(
            (region.start(), region.end(), region.enabled()),
            (24_000, 48_000, true)
        );

        // Arrangement: cmd-l toggles loop off, preserving bounds.
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        let region = loop_region(visual).unwrap();
        assert_eq!(
            (region.start(), region.end(), region.enabled()),
            (24_000, 48_000, false)
        );

        // Computer MIDI keyboard enabled: cmd-l still toggles loop on (unlike plain `w`).
        editor.update(visual, |view, _| {
            view.recording.computer_keyboard.enabled = true;
        });
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        assert!(loop_region(visual).unwrap().enabled());

        // Session mode: cmd-l toggles loop off.
        editor.update(visual, |view, cx| {
            view.recording.computer_keyboard.enabled = false;
            view.mode = EditorMode::Session;
            cx.notify();
        });
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        assert!(!loop_region(visual).unwrap().enabled());

        // Text editing (tempo field): cmd-l must not toggle loop.
        let revision = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().revision);
        let tempo = visual.debug_bounds("project-tempo-value").unwrap().center();
        visual.simulate_click(tempo, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        editor.read_with(visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().revision,
                revision,
                "numeric text editing must prevent cmd-l loop toggle"
            );
        });
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| editor.read(cx).focus.focus(window));

        // No loop region present: cmd-l is a no-op and does not create one.
        editor.update(visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::ClearLoopRegion)
            )));
        });
        super::super::loop_selection_ui_test::pump(&editor, visual);
        let revision = editor.read_with(visual, |view, _| view.state.as_ref().unwrap().revision);
        visual.simulate_keystrokes("cmd-l");
        super::super::loop_selection_ui_test::pump(&editor, visual);
        assert!(loop_region(visual).is_none());
        editor.read_with(visual, |view, _| {
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
        });
    }

    #[gpui::test]
    fn command_w_triggers_close_window_instead_of_loop_toggle(cx: &mut TestAppContext) {
        cx.update(bind_editor_keys);
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| editor.read(cx).focus.focus(window));

        // Seed a disabled loop region so the project is dirty and close prompts
        // instead of closing immediately; verify cmd-w does NOT toggle looping.
        editor.update(visual, |view, _| {
            assert!(view.enqueue(hex_session::service::Request::Edit(
                hex_project::Command::from(hex_project::TrackCommand::SetLoopRegion {
                    start: 24_000,
                    end: 48_000,
                    enabled: false,
                })
            )));
        });
        super::super::loop_selection_ui_test::pump(&editor, visual);

        visual.simulate_keystrokes("cmd-w");
        visual.run_until_parked();
        editor.read_with(visual, |view, _| {
            let region = view.state.as_ref().unwrap().project.loop_region().unwrap();
            assert!(!region.enabled(), "cmd-w must not toggle loop playback");
            assert!(
                view.persistence.close_prompt_open
                    || view.persistence.automation_close_preflight.frozen(),
                "cmd-w must route through window close guard on dirty project"
            );
        });
    }
}
