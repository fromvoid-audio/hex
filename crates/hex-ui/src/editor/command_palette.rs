//! Searchable Command Palette and Shortcut Reference overlay (`cmd+shift+p` / `cmd+/`).
//! Dispatches canonical editor actions and methods after restoring editor focus.
use super::*;
use crate::theme::{self, PaletteRole};
use gpui::{
    Action, AppContext, Context, Div, Entity, FocusHandle, Subscription, Window, div, prelude::*,
    px, rgb,
};
use hex_widgets::{TextInput, TextInputChanged, TextInputConfig, TextInputKind};

const MAX_VISIBLE_ROWS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Category {
    All,
    Transport,
    File,
    Edit,
    Track,
    Clip,
    View,
    Tools,
}

impl Category {
    const ALL: [Self; 8] = [
        Self::All,
        Self::Transport,
        Self::File,
        Self::Edit,
        Self::Track,
        Self::Clip,
        Self::View,
        Self::Tools,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Transport => "transport",
            Self::File => "file",
            Self::Edit => "edit",
            Self::Track => "track",
            Self::Clip => "clip",
            Self::View => "view",
            Self::Tools => "tools",
        }
    }
}

#[derive(Clone, Copy)]
enum Execution {
    Action(fn() -> Box<dyn Action>),
    View(fn(&mut EditorView, &mut Window, &mut Context<EditorView>)),
}

#[derive(Clone, Copy)]
struct CommandEntry {
    id: &'static str,
    category: Category,
    title: &'static str,
    shortcut: &'static str,
    keywords: &'static str,
    exec: Execution,
}

macro_rules! action_cmd {
    ($id:expr, $cat:ident, $title:expr, $shortcut:expr, $keywords:expr, $action:expr) => {
        CommandEntry {
            id: $id,
            category: Category::$cat,
            title: $title,
            shortcut: $shortcut,
            keywords: $keywords,
            exec: Execution::Action(|| Box::new($action)),
        }
    };
}

const COMMANDS: &[CommandEntry] = &[
    // Transport
    action_cmd!(
        "toggle-play",
        Transport,
        "play / pause",
        "space",
        "transport start playback",
        TogglePlay
    ),
    CommandEntry {
        id: "lock-play-start-and-play",
        category: Category::Transport,
        title: "lock the play start at the cursor and play",
        shortcut: "shift-space",
        keywords: "transport playback pin marker",
        exec: Execution::View(|view, _, cx| {
            view.lock_play_start_and_play(None, cx);
        }),
    },
    CommandEntry {
        id: "unlock-play-start",
        category: Category::Transport,
        title: "unlock the play start",
        shortcut: "u",
        keywords: "transport playback pin marker",
        exec: Execution::View(|view, _, cx| {
            view.interaction.locked_play_start = None;
            cx.notify();
        }),
    },
    action_cmd!(
        "toggle-record",
        Transport,
        "toggle record",
        "`",
        "transport audio midi recording",
        ToggleRecord
    ),
    action_cmd!(
        "stop-playback",
        Transport,
        "stop and return to start",
        "esc",
        "transport rewind zero",
        Stop {
            return_to_beginning: true,
        }
    ),
    action_cmd!(
        "toggle-metronome",
        Transport,
        "toggle metronome",
        shortcut!(cmd, "+k / §"),
        "click count rhythm",
        ToggleMetronome
    ),
    action_cmd!(
        "toggle-loop",
        Transport,
        "toggle loop playback",
        shortcut!(cmd, "+l"),
        "cycle repeat region",
        ToggleLoop
    ),
    action_cmd!(
        "loop-selection",
        Transport,
        "loop current selection",
        "w",
        "cycle set loop bounds",
        LoopSelection
    ),
    action_cmd!(
        "capture-midi",
        Transport,
        "capture recent midi",
        shortcut!(cmd, "+alt+c"),
        "retrospective record notes",
        CaptureMidi
    ),
    action_cmd!(
        "capture-automation",
        Transport,
        "capture recent automation",
        shortcut!(cmd, "+alt+a"),
        "retrospective parameter recording",
        CaptureAutomation
    ),
    action_cmd!(
        "keep-rolling-audio",
        Transport,
        "keep rolling audio capture",
        shortcut!(cmd, "+shift+k"),
        "retrospective audio buffer",
        KeepRollingAudioCapture
    ),
    action_cmd!(
        "toggle-reference-ab",
        Transport,
        "toggle reference / mix a/b",
        "shift+r",
        "compare reference track audition",
        ToggleReferenceAudition
    ),
    // File
    action_cmd!(
        "new-project",
        File,
        "new project",
        shortcut!(cmd, "+n"),
        "create document blank",
        NewProject
    ),
    action_cmd!(
        "open-project",
        File,
        "open project…",
        shortcut!(cmd, "+o"),
        "load file document",
        OpenProject
    ),
    action_cmd!(
        "save-project",
        File,
        "save project",
        shortcut!(cmd, "+s"),
        "write document disk",
        SaveProject
    ),
    action_cmd!(
        "save-as-project",
        File,
        "save project as…",
        shortcut!(cmd, "+shift+s"),
        "duplicate copy document",
        SaveAsProject
    ),
    action_cmd!(
        "collect-samples",
        File,
        "collect samples",
        "",
        "save copy external audio media portable project folder",
        CollectSamples
    ),
    action_cmd!(
        "import-audio",
        File,
        "import audio…",
        "",
        "load wav flac mp3 sample",
        ImportAudio
    ),
    action_cmd!(
        "export-project",
        File,
        "export audio…",
        shortcut!(cmd, "+shift+e"),
        "render bounce mixdown wav flac stems",
        ExportProject
    ),
    action_cmd!(
        "close-window",
        File,
        "close window",
        shortcut!(cmd, "+w"),
        "dismiss editor window",
        CloseWindow
    ),
    // Edit
    action_cmd!(
        "undo",
        Edit,
        "undo",
        shortcut!(cmd, "+z"),
        "history revert",
        Undo
    ),
    action_cmd!(
        "redo",
        Edit,
        "redo",
        shortcut!(cmd, "+shift+z"),
        "history reapply",
        Redo
    ),
    action_cmd!(
        "toggle-undo-history",
        Edit,
        "open undo history",
        shortcut!(cmd, "+alt+z"),
        "stack steps timeline revisions",
        ToggleUndoHistory
    ),
    action_cmd!(
        "cut-selection",
        Edit,
        "cut time selection",
        shortcut!(cmd, "+x"),
        "clipboard remove",
        CutTimeSelection
    ),
    action_cmd!(
        "copy-selection",
        Edit,
        "copy time selection",
        shortcut!(cmd, "+c"),
        "clipboard clone",
        CopyTimeSelection
    ),
    action_cmd!(
        "paste-selection",
        Edit,
        "paste time selection",
        shortcut!(cmd, "+v"),
        "clipboard insert",
        PasteTimeSelection
    ),
    action_cmd!(
        "paste-over-selection",
        Edit,
        "paste over arrangement selection",
        shortcut!(cmd, "+y"),
        "clipboard clips time range",
        PasteOverSelection
    ),
    action_cmd!(
        "toggle-object-time-selection",
        Edit,
        "toggle object / time selection",
        "y",
        "marquee range cursor mode",
        ToggleObjectTimeSelection
    ),
    action_cmd!(
        "insert-arrangement-time",
        Edit,
        "insert arrangement time",
        shortcut!(cmd, "+i"),
        "ripple silence space",
        InsertArrangementTime
    ),
    action_cmd!(
        "duplicate-arrangement-time",
        Edit,
        "duplicate arrangement time",
        shortcut!(cmd, "+shift+d"),
        "ripple repeat bar section",
        DuplicateArrangementTime
    ),
    action_cmd!(
        "delete-arrangement-time",
        Edit,
        "delete arrangement time",
        shortcut!(cmd, "+shift+backspace"),
        "ripple cut remove bars",
        DeleteArrangementTime
    ),
    action_cmd!(
        "search-project",
        Edit,
        "search project items…",
        shortcut!(cmd, "+shift+f"),
        "find track clip device parameter jump",
        SearchProject
    ),
    // Track
    action_cmd!(
        "add-audio-track",
        Track,
        "add audio track",
        "t",
        "new lane channel",
        AddTrack
    ),
    action_cmd!(
        "add-midi-track",
        Track,
        "add midi track",
        shortcut!(cmd, "+shift+t"),
        "new instrument synth lane",
        AddMidiTrack
    ),
    action_cmd!(
        "remove-track",
        Track,
        "remove selected track",
        "",
        "delete channel lane",
        RemoveTrack
    ),
    action_cmd!(
        "remove-empty-tracks",
        Track,
        "remove empty and muted-only tracks…",
        "",
        "cleanup delete inactive clips",
        RemoveEmptyTracks
    ),
    action_cmd!(
        "group-selection",
        Track,
        "group selected tracks",
        "g",
        "bus folder submix",
        GroupSelection
    ),
    action_cmd!(
        "toggle-mute",
        Track,
        "mute / unmute selected tracks",
        "\\",
        "silence channel",
        ToggleMute
    ),
    action_cmd!(
        "isolate-solo",
        Track,
        "solo selected tracks (exclusive)",
        "s",
        "isolate monitor listen",
        IsolateSolo
    ),
    action_cmd!(
        "toggle-solo",
        Track,
        "solo selected tracks (additive)",
        "shift+s",
        "multi solo listen",
        ToggleSolo
    ),
    action_cmd!(
        "clear-solo",
        Track,
        "clear all solos",
        "alt+s",
        "unsolo reset",
        ClearSolo
    ),
    action_cmd!(
        "add-locator",
        Track,
        "add locator at playhead",
        "i",
        "marker cue section",
        AddLocator
    ),
    action_cmd!(
        "previous-locator",
        Track,
        "jump to previous locator",
        shortcut!(cmd, "+alt+left"),
        "marker cue back",
        PreviousLocator
    ),
    action_cmd!(
        "next-locator",
        Track,
        "jump to next locator",
        shortcut!(cmd, "+alt+right"),
        "marker cue forward",
        NextLocator
    ),
    // Clip
    action_cmd!(
        "add-midi-clip",
        Clip,
        "insert midi clip",
        shortcut!(cmd, "+shift+m"),
        "new pattern region notes",
        AddMidiClip
    ),
    action_cmd!(
        "split-clip",
        Clip,
        "split clip at cursor",
        "e",
        "slice cut divide",
        SplitClip
    ),
    action_cmd!(
        "duplicate-clip",
        Clip,
        "duplicate clip",
        "d",
        "repeat copy region",
        DuplicateClip
    ),
    action_cmd!(
        "duplicate-alias-clip",
        Clip,
        "create clip instance",
        shortcut!(cmd, "+d"),
        "alias linked shared copy",
        DuplicateAliasClip
    ),
    action_cmd!(
        "make-clip-unique",
        Clip,
        "make clip unique",
        "shift+i",
        "unlink detach instance copy",
        MakeClipUnique
    ),
    action_cmd!(
        "consolidate-selection",
        Clip,
        "consolidate selection",
        "alt+g",
        "join merge flatten clips",
        ConsolidateSelection
    ),
    action_cmd!(
        "apply-clip-fades",
        Clip,
        "apply clip fades",
        "alt+f",
        "crossfade edge declick",
        ApplyClipFades
    ),
    action_cmd!(
        "create-selection-fades",
        Clip,
        "create selection fades",
        shortcut!(cmd, "+alt+f"),
        "crossfade range ramp",
        CreateSelectionFades
    ),
    action_cmd!(
        "bounce-and-mute",
        Clip,
        "bounce selection and mute sources",
        "b",
        "render audio print stem",
        BounceAndMuteSources
    ),
    action_cmd!(
        "bounce-to-new-tracks",
        Clip,
        "bounce selection to new tracks",
        shortcut!(cmd, "+b"),
        "render audio keep original",
        BounceToNewTracks
    ),
    action_cmd!(
        "bounce-mixed-range",
        Clip,
        "bounce mixed range",
        shortcut!(cmd, "+shift+b"),
        "resample stereo print",
        BounceMixedRange
    ),
    action_cmd!(
        "delete-clip",
        Clip,
        "delete selected clip",
        "backspace / x",
        "remove clear",
        DeleteClip
    ),
    // View
    CommandEntry {
        id: "switch-workspace-view",
        category: Category::View,
        title: "switch arrangement / console view",
        shortcut: "tab",
        keywords: "mixer session arrange toggle mode",
        exec: Execution::View(|view, _, cx| {
            let next = match view.mode {
                EditorMode::Arrangement => EditorMode::Session,
                EditorMode::Session => EditorMode::Arrangement,
            };
            view.set_mode_revealing_track(next);
            cx.notify();
        }),
    },
    action_cmd!(
        "toggle-browser",
        View,
        "toggle browser sidebar",
        shortcut!(cmd, "+alt+b"),
        "files samples plugins library",
        ToggleBrowser
    ),
    action_cmd!(
        "search-browser",
        View,
        "focus browser search",
        shortcut!(cmd, "+f"),
        "find sample device plugin",
        SearchBrowser
    ),
    action_cmd!(
        "open-device-chain",
        View,
        "open / focus device chain",
        "",
        "effects rack synth instruments",
        OpenDeviceChain
    ),
    CommandEntry {
        id: "toggle-automation-view",
        category: Category::View,
        title: "toggle automation view",
        shortcut: "a",
        keywords: "envelopes curves gain lanes",
        exec: Execution::View(|view, _, cx| {
            view.toggle_automation_view(cx);
        }),
    },
    CommandEntry {
        id: "toggle-spectrum-pane",
        category: Category::View,
        title: "toggle spectrum and waveform dock",
        shortcut: "",
        keywords: "analyzer scope metering visual",
        exec: Execution::View(|view, _, cx| {
            view.toggle_project_spectrum_pane(cx);
        }),
    },
    action_cmd!(
        "toggle-snap-grid",
        View,
        "toggle snap to grid",
        "",
        "quantize magnetic grid",
        ToggleSnapGrid
    ),
    action_cmd!(
        "zoom-in",
        View,
        "zoom in timeline",
        "",
        "magnify horizontal closer",
        ZoomIn
    ),
    action_cmd!(
        "zoom-out",
        View,
        "zoom out timeline",
        "",
        "shrink horizontal wider",
        ZoomOut
    ),
    action_cmd!(
        "zoom-to-fit",
        View,
        "zoom to fit selection or song",
        "",
        "overview frame entire arrangement",
        ZoomToFit
    ),
    action_cmd!(
        "toggle-track-performance",
        View,
        "toggle track performance indicators",
        "",
        "cpu meters dsp load",
        ToggleTrackPerformance
    ),
    action_cmd!(
        "toggle-track-latency",
        View,
        "toggle track latency indicators",
        "",
        "pdc delay compensation samples",
        ToggleTrackLatency
    ),
    action_cmd!(
        "toggle-fullscreen",
        View,
        "toggle fullscreen window",
        "",
        "maximize screen",
        ToggleFullscreen
    ),
    // Tools
    action_cmd!(
        "open-settings",
        Tools,
        "open settings…",
        shortcut!(cmd, "+,"),
        "preferences audio theme scale midi plugins",
        OpenSettings
    ),
    action_cmd!(
        "open-tuning",
        Tools,
        "open tuning and microtonality…",
        shortcut!(cmd, "+alt+t"),
        "scale scl kbm mts temperaments",
        OpenTuning
    ),
    CommandEntry {
        id: "toggle-computer-keyboard",
        category: Category::Tools,
        title: "toggle computer midi keyboard",
        shortcut: "m",
        keywords: "qwerty typing play notes piano",
        exec: Execution::View(|view, window, cx| {
            view.toggle_computer_keyboard(window, cx);
        }),
    },
    CommandEntry {
        id: "open-cpu-profiler",
        category: Category::Tools,
        title: "toggle cpu profiler overlay",
        shortcut: "",
        keywords: "diagnostics dsp callback telemetry performance",
        exec: Execution::View(|view, window, cx| {
            view.toggle_cpu_profiler(window, cx);
        }),
    },
    action_cmd!(
        "open-issue-report",
        Tools,
        "report issue or feature request…",
        "",
        "bug feedback log diagnostics",
        super::issue_report::OpenIssueReport
    ),
];

fn filter_commands(query: &str, category: Category) -> Vec<usize> {
    let trimmed = query.trim().to_lowercase();
    let terms: Vec<&str> = trimmed.split_whitespace().collect();
    let mut scored: Vec<(u8, usize)> = COMMANDS
        .iter()
        .enumerate()
        .filter(|(_, cmd)| category == Category::All || cmd.category == category)
        .filter_map(|(idx, cmd)| {
            if terms.is_empty() {
                return Some((0, idx));
            }
            let title = cmd.title;
            let shortcut = cmd.shortcut;
            let cat = cmd.category.label();
            let keywords = cmd.keywords;
            let all_match = terms.iter().all(|term| {
                title.contains(term)
                    || shortcut.contains(term)
                    || cat.contains(term)
                    || keywords.contains(term)
            });
            if !all_match {
                return None;
            }
            let rank = if title.starts_with(&trimmed) {
                0
            } else if title.contains(&trimmed) {
                1
            } else if shortcut.contains(&trimmed) {
                2
            } else {
                3
            };
            Some((rank, idx))
        })
        .collect();
    scored.sort_by_key(|(rank, idx)| (*rank, *idx));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

pub(super) struct Palette {
    input: Entity<TextInput>,
    previous: Option<FocusHandle>,
    _changed: Subscription,
    category: Category,
    matches: Vec<usize>,
    selected: usize,
}

impl Palette {
    fn refresh(&mut self, cx: &Context<EditorView>) {
        let query = self.input.read(cx).text();
        self.matches = filter_commands(query, self.category);
        if self.matches.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.matches.len() - 1);
        }
    }

    fn selected_command(&self) -> Option<CommandEntry> {
        self.matches.get(self.selected).map(|&idx| COMMANDS[idx])
    }
}

impl EditorView {
    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.is_some() {
            self.close_command_palette(window, cx);
            return;
        }
        if self.has_strict_blocking_modal() {
            return;
        }
        self.close_non_strict_overlays(window, cx);
        let active = theme::ActiveTheme::get(cx);
        let previous = window.focused(cx);
        let input = cx.new(|cx| {
            TextInput::new(
                cx,
                TextInputConfig {
                    id: "command-palette-input".into(),
                    kind: TextInputKind::Search,
                    style: theme::control_style(active),
                    action_style: theme::action_style(active),
                    font_family: theme::FONT_FAMILY.into(),
                    placeholder: theme::text("search commands or shortcuts…"),
                    clear_name: theme::text("clear search"),
                    clear_glyph: theme::text("×"),
                    max_bytes: 128,
                },
            )
        });
        let changed = cx.subscribe(&input, |view: &mut Self, _, _: &TextInputChanged, cx| {
            if let Some(palette) = &mut view.command_palette {
                palette.selected = 0;
                palette.refresh(cx);
                cx.notify();
            }
        });
        input.read(cx).focus(window);
        let matches = filter_commands("", Category::All);
        self.command_palette = Some(Palette {
            input,
            previous,
            _changed: changed,
            category: Category::All,
            matches,
            selected: 0,
        });
        cx.notify();
    }

    pub(super) fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = self.command_palette.take() {
            if let Some(previous) = palette.previous {
                previous.focus(window);
            } else {
                self.focus.focus(window);
            }
            cx.notify();
        }
    }

    fn execute_palette_command(
        &mut self,
        entry: CommandEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_palette = None;
        self.focus.focus(window);
        match entry.exec {
            Execution::Action(build_action) => {
                let action = build_action();
                cx.defer_in(window, move |_, window, cx| {
                    window.dispatch_action(action, cx);
                });
            }
            Execution::View(handler) => {
                handler(self, window, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn command_palette_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let palette = self.command_palette.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let control = theme::control_style(active);
        let input_id = palette.input.entity_id();
        let count = palette.matches.len();

        let mut category_row = div().flex().items_center().flex_wrap().gap_1();
        for (cat_idx, cat) in Category::ALL.into_iter().enumerate() {
            let selected = palette.category == cat;
            category_row = category_row.child(
                div()
                    .id(("command-palette-cat", cat_idx))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .bg(rgb(if selected {
                        control.accent
                    } else {
                        active.color(PaletteRole::Surface)
                    }))
                    .text_color(rgb(if selected {
                        control.accent_text
                    } else {
                        active.color(PaletteRole::Muted)
                    }))
                    .child(theme::text(cat.label()))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(palette) = &mut view.command_palette {
                            palette.category = cat;
                            palette.selected = 0;
                            palette.refresh(cx);
                            cx.notify();
                        }
                    })),
            );
        }

        let mut list = div().flex().flex_col().gap(px(2.0));
        let start = palette
            .selected
            .saturating_sub(4)
            .min(count.saturating_sub(MAX_VISIBLE_ROWS));
        for (visible_idx, &cmd_idx) in palette
            .matches
            .iter()
            .enumerate()
            .skip(start)
            .take(MAX_VISIBLE_ROWS)
        {
            let entry = COMMANDS[cmd_idx];
            let is_selected = visible_idx == palette.selected;
            let row_text = if is_selected {
                control.accent_text
            } else {
                active.color(PaletteRole::Text)
            };
            let row_muted = if is_selected {
                control.accent_text
            } else {
                active.color(PaletteRole::Muted)
            };
            let mut row = div()
                .id(("command-palette-row", cmd_idx))
                .debug_selector(move || format!("command-palette-row-{}", entry.id))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py(px(4.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .cursor_pointer()
                .when(is_selected, |row| row.bg(rgb(control.accent)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(74.0))
                                .text_size(px(10.0))
                                .text_color(rgb(row_muted))
                                .child(theme::text(entry.category.label())),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(rgb(row_text))
                                .child(theme::text(entry.title)),
                        ),
                );
            if !entry.shortcut.is_empty() {
                row = row.child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                        .border_1()
                        .border_color(rgb(if is_selected {
                            control.accent_text
                        } else {
                            active.color(PaletteRole::Border)
                        }))
                        .bg(rgb(active.color(if is_selected {
                            PaletteRole::PrimaryDark
                        } else {
                            PaletteRole::Surface
                        })))
                        .text_size(px(10.5))
                        .text_color(rgb(active.color(PaletteRole::Text)))
                        .child(theme::text(entry.shortcut)),
                );
            }
            list = list.child(row.on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.execute_palette_command(entry, window, cx);
            })));
        }

        let status = if count == 0 {
            "no matching commands".into()
        } else {
            format!(
                "{} / {count} · ↑ ↓ select · enter run · esc close",
                palette.selected + 1
            )
        };

        let panel = div()
            .id("command-palette-panel")
            .debug_selector(|| "command-palette-panel".into())
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .w(px(600.0))
            .max_w_full()
            .p_3()
            .gap_2()
            .rounded(px(4.0))
            .border_1()
            .border_color(rgb(active.color(PaletteRole::Border)))
            .bg(rgb(active.color(PaletteRole::Raised)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(active.color(PaletteRole::Text)))
                            .child(theme::text("command palette & shortcuts")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(active.color(PaletteRole::Muted)))
                            .child(theme::text(shortcut!(cmd, "+shift+p · ", cmd, "+/"))),
                    ),
            )
            .child(palette.input.clone())
            .child(category_row)
            .child(list)
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgb(active.color(PaletteRole::Muted)))
                    .child(theme::text(status)),
            );

        Some(
            div()
                .modal_mouse()
                .id("command-palette")
                .debug_selector(|| "command-palette".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_command_palette(window, cx);
                }))
                .capture_key_down(cx.listener(
                    move |view, event: &gpui::KeyDownEvent, window, cx| {
                        let Some(palette) = view
                            .command_palette
                            .as_mut()
                            .filter(|p| p.input.entity_id() == input_id)
                        else {
                            return;
                        };
                        let count = palette.matches.len();
                        match event.keystroke.key.as_str() {
                            "escape" => {
                                view.close_command_palette(window, cx);
                            }
                            "up" if count > 0 => {
                                palette.selected =
                                    palette.selected.checked_sub(1).unwrap_or(count - 1);
                                cx.notify();
                            }
                            "down" if count > 0 => {
                                palette.selected = (palette.selected + 1) % count;
                                cx.notify();
                            }
                            "enter" => {
                                if let Some(entry) = palette.selected_command() {
                                    view.execute_palette_command(entry, window, cx);
                                }
                            }
                            "up" | "down" | "tab" => {}
                            _ => return,
                        }
                        cx.stop_propagation();
                        window.prevent_default();
                    },
                ))
                .child(panel),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn command_catalog_has_unique_ids_and_lowercase_copy() {
        let mut ids = HashSet::new();
        assert!(!COMMANDS.is_empty());
        for entry in COMMANDS {
            assert!(ids.insert(entry.id), "duplicate command id: {}", entry.id);
            assert!(!entry.title.is_empty());
            assert_eq!(entry.title, theme::text(entry.title).as_ref());
            assert_eq!(entry.shortcut, theme::text(entry.shortcut).as_ref());
            assert_eq!(entry.keywords, theme::text(entry.keywords).as_ref());
        }
    }

    #[test]
    fn filter_matches_by_title_shortcut_keywords_and_category() {
        let all = filter_commands("", Category::All);
        assert_eq!(all.len(), COMMANDS.len());

        let metronome_by_shortcut = filter_commands(shortcut!(cmd, "+k"), Category::All);
        assert!(
            metronome_by_shortcut
                .iter()
                .any(|&idx| COMMANDS[idx].id == "toggle-metronome")
        );

        let console_by_keyword = filter_commands("mixer", Category::View);
        assert_eq!(
            console_by_keyword.first().map(|&idx| COMMANDS[idx].id),
            Some("switch-workspace-view")
        );

        let instances = filter_commands("instance", Category::Clip);
        for title in ["create clip instance", "make clip unique"] {
            assert!(instances.iter().any(|&idx| COMMANDS[idx].title == title));
        }
        assert!(
            filter_commands("alias", Category::Clip)
                .iter()
                .any(|&idx| COMMANDS[idx].title == "create clip instance")
        );

        let multi_term = filter_commands("midi clip", Category::Clip);
        assert_eq!(
            multi_term.first().map(|&idx| COMMANDS[idx].id),
            Some("add-midi-clip")
        );

        assert!(filter_commands("nonexistent-xyz-command", Category::All).is_empty());
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use std::sync::Arc;

    #[gpui::test]
    fn command_palette_opens_filters_executes_and_dismisses(cx: &mut TestAppContext) {
        cx.update(keybindings::bind_editor_keys);
        let (handle, editor) = super::super::clip_drag_ui_test::editor_window(
            cx,
            hex_project::Project::new(48_000).unwrap(),
            Arc::default(),
        );
        let visual = &mut VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        visual.update(|window, cx| editor.read(cx).focus.focus(window));

        // Open with cmd-shift-p and dismiss with escape.
        visual.simulate_keystrokes("secondary-shift-p");
        visual.run_until_parked();
        assert!(visual.debug_bounds("command-palette-panel").is_some());
        editor.read_with(visual, |view, _| {
            assert_eq!(
                view.active_overlay_kind(),
                Some(overlays::ActiveOverlayKind::CommandPalette)
            );
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(visual.debug_bounds("command-palette-panel").is_none());

        // Open with cmd-/ shortcut reference chord, filter to console view, and run with enter.
        visual.simulate_keystrokes("secondary-/");
        visual.run_until_parked();
        assert!(visual.debug_bounds("command-palette-panel").is_some());
        visual.simulate_input("console");
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();

        assert!(visual.debug_bounds("command-palette-panel").is_none());
        editor.read_with(visual, |view, _| {
            assert_eq!(view.mode, EditorMode::Session);
        });
    }
}
