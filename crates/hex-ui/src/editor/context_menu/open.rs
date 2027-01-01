//! Context-menu builders, opening guards, and dismissal for `EditorView`.
use super::*;

fn normalize_item(
    generation: u64,
    revision: u64,
    clip: ClipId,
    event: Option<u64>,
    intent: Option<(u64, u64)>,
) -> MenuItem<EditorContextAction> {
    MenuItem {
        label: "normalize",
        swatch: None,
        checked: false,
        action: EditorContextAction::NormalizeAudio {
            generation,
            revision,
            clip,
            event,
            intent,
        },
    }
}

/// Off and the usual phrase lengths, with the scene's current rule checked.
fn scene_follow_items(
    generation: u64,
    revision: u64,
    scene: &hex_project::Scene,
) -> impl Iterator<Item = MenuItem<EditorContextAction>> {
    use hex_project::SceneFollowAction::{NextScene, None};
    let current = scene.follow_action();
    let scene = scene.id();
    [
        ("do not follow with next scene", None),
        ("next scene after 1 bar", NextScene { after_bars: 1 }),
        ("next scene after 2 bars", NextScene { after_bars: 2 }),
        ("next scene after 4 bars", NextScene { after_bars: 4 }),
        ("next scene after 8 bars", NextScene { after_bars: 8 }),
        ("next scene after 16 bars", NextScene { after_bars: 16 }),
        ("next scene after 32 bars", NextScene { after_bars: 32 }),
        ("next scene after 64 bars", NextScene { after_bars: 64 }),
    ]
    .into_iter()
    .map(move |(label, action)| MenuItem {
        label,
        swatch: Option::None,
        checked: action == current,
        action: EditorContextAction::SceneFollow {
            generation,
            revision,
            scene,
            action,
        },
    })
}

impl EditorView {
    pub(in super::super) fn open_console_scene_context_menu(
        &mut self,
        position: Point<Pixels>,
        before: Option<SceneId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != super::super::EditorMode::Session
            || self.edit_pending()
            || !device_panel::finalize_controls(self, cx)
        {
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let scene = before.map(|id| state.project.scenes().iter().find(|scene| scene.id() == id));
        if scene == Some(None) {
            return;
        }
        let revision = state.revision;
        let mut items = vec![MenuItem {
            label: "add scene",
            swatch: None,
            checked: false,
            action: EditorContextAction::InsertScene {
                generation: self.project_generation,
                revision,
                before,
            },
        }];
        if let Some(scene) = scene.flatten() {
            items.extend(scene_follow_items(self.project_generation, revision, scene));
            items.extend(self.scene_lead_in_item(scene, position));
            items.extend(self.scene_recall_values_item(scene, position));
            let launch = hex_project::ConsolePadAction::LaunchScene(scene.id());
            items.extend(self.console_pad_items(launch));
            items.push(self.scene_metronome_item(
                hex_session::service::MetronomeScene::Console(scene.id()),
                revision,
            ));
        }
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items,
        });
        cx.notify();
    }
    pub(in super::super) fn open_track_context_menu(
        &mut self,
        position: Point<Pixels>,
        after_track: Option<TrackId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_active_time_selection_gesture();
        let Some(state) = &self.state else {
            return;
        };
        let before_track = insertion_anchor(state, after_track);
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items: vec![
                MenuItem {
                    label: "insert track",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::InsertTrack(InsertTrackAction {
                        generation: self.project_generation,
                        before_track,
                    }),
                },
                MenuItem {
                    label: "insert return track",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::InsertReturn {
                        generation: self.project_generation,
                    },
                },
            ],
        });
        let revision = state.revision;
        let generation = self.project_generation;
        if let Some(menu) = &mut self.interaction.context_menu {
            if let Some(track) = after_track
                && state
                    .project
                    .track(track)
                    .is_some_and(|t| !t.is_group() && !t.is_frozen())
            {
                menu.items.push(MenuItem {
                    label: "save as default track",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::SaveDefaultTrack {
                        track,
                        generation,
                        revision,
                    },
                });
            }
            if self.settings.track_defaults.has_template {
                menu.items.push(MenuItem {
                    label: "clear default track",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::ClearDefaultTrack,
                });
            }
        }
        if let Some(track) = after_track
            && let Some(menu) = &mut self.interaction.context_menu
        {
            if self.mode == super::super::EditorMode::Arrangement
                && state
                    .project
                    .track(track)
                    .is_some_and(|t| !t.is_group() && !t.is_frozen())
            {
                menu.items.push(MenuItem {
                    label: "add take lane",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::TakeLane {
                        track,
                        generation,
                        revision,
                        promotion: None,
                    },
                });
            }
            menu.items.push(MenuItem {
                label: "why is this track silent?",
                swatch: None,
                checked: false,
                action: EditorContextAction::ExplainTrack {
                    track,
                    generation,
                    revision,
                },
            });
        }
        let paste_before = if after_track.is_some_and(|id| self.tracks.selection.contains(id)) {
            self.track_paste_anchor()
        } else {
            before_track
        };
        if let Some(tracks) = after_track.and_then(|id| self.track_membership(Some(id))) {
            use hex_session::service::TrackClipboardAction as Action;
            let group_tracks = self.track_group_membership(after_track);
            let move_to_group_available =
                has_available_move_to_group_target(&state.project, &tracks);
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items.extend(group_tracks.map(|tracks| MenuItem {
                    label: "group tracks",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::TrackGroup {
                        generation,
                        revision,
                        command: Box::new(Command::from(hex_project::TrackCommand::GroupTracks {
                            tracks,
                            name: "group".into(),
                        })),
                    },
                }));
                if move_to_group_available {
                    menu.items.push(MenuItem {
                        label: "move to group…",
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::MoveTracksToGroup(
                            MoveTracksToGroupAction::Open {
                                generation,
                                revision,
                                tracks: tracks.clone(),
                                position,
                            },
                        ),
                    });
                }
                if let Some(group_track) = after_track
                    .and_then(|id| state.project.track(id))
                    .filter(|track| track.is_group())
                {
                    let track = group_track.id();
                    let active_theme = crate::theme::ActiveTheme::get(cx);
                    menu.items.push(MenuItem {
                        label: "ungroup tracks",
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::TrackGroup {
                            generation,
                            revision,
                            command: Box::new(Command::from(
                                hex_project::TrackCommand::UngroupTrack(track),
                            )),
                        },
                    });
                    menu.items.push(MenuItem {
                        label: "apply group color to tracks",
                        swatch: Some(
                            crate::theme::element_colors(active_theme, group_track.color()).accent,
                        ),
                        checked: false,
                        action: EditorContextAction::TrackGroup {
                            generation,
                            revision,
                            command: Box::new(Command::from(
                                hex_project::TrackCommand::ApplyGroupColorToTracks(track),
                            )),
                        },
                    });
                    menu.items.push(MenuItem {
                        label: "delete group and tracks",
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::TrackGroup {
                            generation,
                            revision,
                            command: Box::new(Command::from(
                                hex_project::TrackCommand::RemoveTrack(track),
                            )),
                        },
                    });
                }
            }
            let choices = [
                (
                    shortcut!("cut tracks · ", cmd, "+x"),
                    Action::Cut(tracks.clone()),
                ),
                (
                    shortcut!("copy tracks · ", cmd, "+c"),
                    Action::Copy(tracks.clone()),
                ),
                (
                    shortcut!("duplicate tracks · ", cmd, "+d"),
                    Action::Duplicate {
                        tracks: tracks.clone(),
                        without_clips: false,
                    },
                ),
                (
                    "duplicate tracks without clips · shift+d",
                    Action::Duplicate {
                        tracks,
                        without_clips: true,
                    },
                ),
                (
                    shortcut!("paste tracks · ", cmd, "+v"),
                    Action::Paste {
                        before: paste_before,
                    },
                ),
            ];
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items
                    .extend(choices.into_iter().map(|(label, action)| MenuItem {
                        label,
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::TrackClipboard {
                            generation,
                            revision,
                            action,
                        },
                    }));
            }
        } else if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.push(MenuItem {
                label: shortcut!("paste tracks · ", cmd, "+v"),
                swatch: None,
                checked: false,
                action: EditorContextAction::TrackClipboard {
                    generation,
                    revision,
                    action: hex_session::service::TrackClipboardAction::Paste {
                        before: before_track,
                    },
                },
            });
        }
        if let Some(track) = after_track
            && let Some(tracks) = self.track_membership(Some(track))
            && let Some(menu) = &mut self.interaction.context_menu
        {
            menu.items.push(MenuItem {
                label: "bounce in place",
                swatch: None,
                checked: false,
                action: EditorContextAction::BounceTracks {
                    generation,
                    revision,
                    tracks: tracks.clone(),
                },
            });
            let clear_scope = match self.mode {
                super::super::EditorMode::Arrangement => {
                    hex_project::ClearMutedClipsScope::Arrangement
                }
                super::super::EditorMode::Session => hex_project::ClearMutedClipsScope::Session,
            };
            if state
                .project
                .muted_clip_count(&tracks, clear_scope)
                .unwrap_or(0)
                > 0
            {
                menu.items.push(MenuItem {
                    label: "clear muted clips",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::ClearMutedClips {
                        generation,
                        revision,
                        tracks,
                        scope: clear_scope,
                    },
                });
            }
        }
        if self.mode == super::super::EditorMode::Arrangement {
            let silence_target = self
                .normalized_time_selection()
                .and_then(|range| {
                    let clips = self.time_range_remove_silence_targets(&state.project, &range);
                    (!clips.is_empty()).then_some((clips, Some((range.start(), range.end()))))
                })
                .or_else(|| {
                    let selected = self.selected_clip_ids();
                    let fallback_tracks =
                        after_track.and_then(|id| self.track_membership(Some(id)));
                    let clips = track_menu_remove_silence_targets(
                        &state.project,
                        &selected,
                        fallback_tracks.as_ref().map(|tracks| tracks.ids()),
                    );
                    (!clips.is_empty()).then_some((clips, None))
                });
            if let Some((silence_clips, time_range)) = silence_target
                && let Some(menu) = &mut self.interaction.context_menu
            {
                menu.items
                    .extend(crate::editor::context_menu::silence_items(
                        generation,
                        revision,
                        silence_clips,
                        time_range,
                    ));
            }
        }
        if let Some(track) = after_track {
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items.push(MenuItem {
                    label: "track tag…",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::Tags(super::super::track_tags::Action::Edit {
                        generation,
                        revision,
                        track,
                    }),
                });
            }
            self.append_automation_menu(device_panel::DevicePanelOwner::Track(track));
        }
        self.append_adaptive_grid_choices();
        cx.notify();
    }

    pub(in super::super) fn open_track_color_context_menu(
        &mut self,
        position: Point<Pixels>,
        track: TrackId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !device_panel::finalize_controls(self, cx) {
            return;
        }
        let Some(color) = self
            .state
            .as_ref()
            .and_then(|s| s.project.track(track))
            .map(|t| t.color())
        else {
            return;
        };
        let active_theme = crate::theme::ActiveTheme::get(cx);
        self.open_track_context_menu(position, Some(track), window, cx);
        let recall = self.track_recall_item(track, position);
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.extend(recall);
            menu.items.push(MenuItem {
                label: shortcut!("rename track · ", cmd, "+r"),
                swatch: None,
                checked: false,
                action: EditorContextAction::RenameTrackName {
                    generation: self.project_generation,
                    revision: self.state.as_ref().map_or(0, |state| state.revision),
                    target: super::super::track_name::Target::Track(track),
                },
            });
            menu.items.extend(
                ElementColor::TRACK_CHOICES
                    .into_iter()
                    .map(|choice| MenuItem {
                        label: crate::editor::theme_settings::palette_slot(choice),
                        swatch: Some(crate::theme::element_colors(active_theme, choice).accent),
                        checked: color == choice,
                        action: EditorContextAction::TrackColor {
                            generation: self.project_generation,
                            track,
                            color: choice,
                        },
                    }),
            );
        }
        self.append_adaptive_grid_choices();
    }

    pub(in super::super) fn open_return_name_context_menu(
        &mut self,
        position: Point<Pixels>,
        id: hex_project::ReturnId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_pending() || !device_panel::finalize_controls(self, cx) {
            return;
        }
        let target = super::super::track_name::Target::Return(id);
        let Some(state) = &self.state else {
            return;
        };
        if target.name(&state.project).is_none() {
            return;
        }
        let revision = state.revision;
        self.open_track_context_menu(position, None, window, cx);
        self.append_automation_menu(device_panel::DevicePanelOwner::Return(id));
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.push(MenuItem {
                label: shortcut!("rename track · ", cmd, "+r"),
                swatch: None,
                checked: false,
                action: EditorContextAction::RenameTrackName {
                    generation: self.project_generation,
                    revision,
                    target,
                },
            });
        }
        cx.notify();
    }

    pub(in super::super) fn open_audio_event_menu(
        &mut self,
        position: Point<Pixels>,
        event: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_pending() || !device_panel::finalize_controls(self, cx) {
            return;
        }
        let Some(clip) = self.detail_clip_id() else {
            return;
        };
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items: self
                .audio_loop_time_selection()
                .is_none()
                .then(|| {
                    normalize_item(
                        self.project_generation,
                        state.revision,
                        clip,
                        Some(event),
                        self.audio_event_selection_intent(),
                    )
                })
                .into_iter()
                .chain(
                    self.event_menu_actions()
                        .into_iter()
                        .map(|(label, action)| MenuItem {
                            label,
                            swatch: None,
                            checked: false,
                            action: EditorContextAction::AudioEvent(action),
                        }),
                )
                .chain(reveal_sample::clip_item(state, clip, Some(event)))
                .collect(),
        });
        cx.notify();
    }

    pub(in super::super) fn open_clip_context_menu(
        &mut self,
        position: Point<Pixels>,
        track: TrackId,
        clip: ClipId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !device_panel::finalize_controls(self, cx) {
            return;
        }
        self.cancel_active_time_selection_gesture();
        let Some(flavor) = self
            .state
            .as_ref()
            .filter(|s| clip_belongs_to_track(&s.project, track, clip))
            .and_then(|s| s.project.clip_flavor(clip))
        else {
            return;
        };
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|m| m.previous_focus)
            .or_else(|| window.focused(cx));
        let active_theme = crate::theme::ActiveTheme::get(cx);
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items: vec![MenuItem {
                label: "clip color…",
                swatch: self
                    .state
                    .as_ref()
                    .and_then(|s| s.project.track(track))
                    .map(|t| crate::theme::clip_fill(active_theme, t.color(), flavor, false)),
                checked: false,
                action: EditorContextAction::ClipColor {
                    generation: self.project_generation,
                    track,
                    clip,
                    choice: ClipColorChoice::Open,
                },
            }],
        });
        if let Some(state) = &self.state {
            let generation = self.project_generation;
            let revision = state.revision;
            let linked = state.project.clip_alias(clip).is_some();
            if let Some(looping) =
                super::super::session_grid::console_clip_loops(&state.project, clip)
                && let Some(menu) = &mut self.interaction.context_menu
            {
                menu.items.push(MenuItem {
                    label: "loop",
                    swatch: None,
                    checked: looping,
                    action: EditorContextAction::ConsoleClipLoop {
                        generation,
                        revision,
                        clip,
                    },
                });
            }
            let follow = self.clip_follow_item(clip, position);
            let pads = follow
                .is_some()
                .then(|| self.console_pad_items(hex_project::ConsolePadAction::LaunchClip(clip)));
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items.extend(follow);
                menu.items.extend(pads.into_iter().flatten());
            }
            let mut entries = vec![
                (
                    "duplicate · d",
                    ClipAliasOperation::Duplicate(
                        super::super::duplicate::DuplicateKind::Independent,
                    ),
                ),
                (
                    shortcut!("create instance · ", cmd, "+d"),
                    ClipAliasOperation::Duplicate(super::super::duplicate::DuplicateKind::Alias),
                ),
            ];
            if linked {
                entries.push(("make unique · shift+i", ClipAliasOperation::MakeUnique));
                entries.push((
                    "apply settings to instances",
                    ClipAliasOperation::ApplySettings,
                ));
            }
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items
                    .extend(entries.into_iter().map(|(label, operation)| MenuItem {
                        label,
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::ClipAlias(ClipAliasAction {
                            generation,
                            revision,
                            track,
                            clip,
                            operation,
                        }),
                    }));
            }
            let intent = self.audio_event_selection_intent();
            if let Some(menu) = &mut self.interaction.context_menu
                && (state.project.clip(clip).is_some()
                    || state.project.session_audio_clip(clip).is_some())
            {
                menu.items
                    .extend(reveal_sample::clip_item(state, clip, None));
                menu.items
                    .push(normalize_item(generation, revision, clip, None, intent));
                menu.items.push(MenuItem {
                    label: "slice transients to sampler",
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::SliceSampler {
                        generation,
                        revision,
                        clip,
                    },
                });
            }
            if self.mode == super::super::EditorMode::Arrangement {
                if let Some(menu) = &mut self.interaction.context_menu {
                    menu.items.push(MenuItem {
                        label: "clip variations…",
                        swatch: None,
                        checked: false,
                        action: EditorContextAction::Variations {
                            generation,
                            revision,
                            clip,
                        },
                    });
                    super::super::midi::groove::append(
                        &mut menu.items,
                        state,
                        &self.midi_editor.groove,
                        generation,
                        clip,
                    );
                }
                if let Some(row) = state.project.track(track)
                    && row.muted()
                    && !row.is_frozen()
                    && !row.is_group()
                    && let hex_project::TrackOutputDestination::Track(target) =
                        row.output_destination()
                    && state
                        .project
                        .track(target)
                        .is_some_and(|dest| !dest.is_group() && !dest.is_frozen())
                    && let Some(take) = row.clips().iter().find(|c| c.id() == clip && c.active())
                {
                    let selection = self
                        .normalized_time_selection()
                        .filter(|r| clip_overlaps_time_range(&state.project, track, clip, r));
                    let (label, start, end) = match selection.as_ref() {
                        Some(range) => ("comp selected range", range.start(), range.end()),
                        None => (
                            "comp whole take",
                            take.start(),
                            take.start().saturating_add(take.duration()),
                        ),
                    };
                    if let Some(menu) = &mut self.interaction.context_menu {
                        menu.items.push(MenuItem {
                            label,
                            swatch: None,
                            checked: false,
                            action: EditorContextAction::TakeLane {
                                track,
                                generation,
                                revision,
                                promotion: Some((target, start, end)),
                            },
                        });
                    }
                }
                let silence_target = self
                    .normalized_time_selection()
                    .filter(|range| clip_overlaps_time_range(&state.project, track, clip, range))
                    .and_then(|range| {
                        let clips = self.time_range_remove_silence_targets(&state.project, &range);
                        (!clips.is_empty()).then_some((clips, Some((range.start(), range.end()))))
                    })
                    .or_else(|| {
                        let selected = self.selected_clip_ids();
                        let clips =
                            clip_menu_remove_silence_targets(&state.project, clip, &selected);
                        (!clips.is_empty()).then_some((clips, None))
                    });
                if let Some((silence_clips, time_range)) = silence_target
                    && let Some(menu) = &mut self.interaction.context_menu
                {
                    menu.items
                        .extend(crate::editor::context_menu::silence_items(
                            generation,
                            revision,
                            silence_clips,
                            time_range,
                        ));
                }
            }
        }
        if self.mode == super::super::EditorMode::Arrangement {
            self.append_adaptive_grid_choices();
        }
        cx.notify();
    }

    pub(in super::super) fn append_utility_mode_choice(
        &mut self,
        device: DeviceId,
        mid_side: bool,
    ) {
        let Some(owner) = self.device_panel.owner else {
            return;
        };
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.push(MenuItem {
                label: if mid_side {
                    "switch to width"
                } else {
                    "switch to mid/side"
                },
                swatch: None,
                checked: false,
                action: EditorContextAction::UtilityMode(UtilityModeAction {
                    generation: self.project_generation,
                    owner,
                    device,
                    mid_side: !mid_side,
                }),
            });
        }
    }

    pub(in super::super) fn open_utility_mode_context_menu(
        &mut self,
        position: Point<Pixels>,
        device: DeviceId,
        enabled: bool,
        mid_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !enabled || !device_panel::finalize_controls(self, cx) {
            return;
        }
        let Some(owner) = self.device_panel.owner else {
            return;
        };
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        let (label, target_mode) = if mid_side {
            ("switch to width", false)
        } else {
            ("switch to mid/side", true)
        };
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            items: vec![MenuItem {
                label,
                swatch: None,
                checked: false,
                action: EditorContextAction::UtilityMode(UtilityModeAction {
                    generation: self.project_generation,
                    owner,
                    device,
                    mid_side: target_mode,
                }),
            }],
            selected: 0,
            focus,
            previous_focus,
        });
        cx.notify();
    }

    pub(in super::super) fn time_range_remove_silence_targets(
        &self,
        project: &hex_project::Project,
        range: &hex_project::TimeRange,
    ) -> Vec<ClipId> {
        let filtering = self.timeline_nav.arrangement_focus.projection.enabled
            || self.timeline_nav.arrangement_focus.projection.filtering();
        time_range_remove_silence_targets_with_filter(project, range, |track_id, clip_id| {
            !filtering
                || (self.arrangement_track_visible(track_id)
                    && self.arrangement_clip_visible(clip_id))
        })
    }

    pub(in super::super) fn dismiss_context_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(menu) = self.interaction.context_menu.take() {
            window.focus(menu.previous_focus.as_ref().unwrap_or(&self.focus));
            cx.notify();
        }
    }
}

/// Resolve Arrangement audio clips overlapping a `TimeRange`, respecting a
/// caller-provided visibility predicate when Arrangement focus filtering is active.
pub(super) fn time_range_remove_silence_targets_with_filter(
    project: &hex_project::Project,
    range: &hex_project::TimeRange,
    mut visible: impl FnMut(TrackId, ClipId) -> bool,
) -> Vec<ClipId> {
    let range_start = range.start();
    let range_end = range.end();
    if range_start >= range_end {
        return Vec::new();
    }
    range
        .tracks()
        .iter()
        .copied()
        .filter_map(|track_id| project.track(track_id))
        .flat_map(|track| {
            let track_id = track.id();
            track.clips().iter().filter_map(move |clip| {
                let clip_start = clip.start();
                let clip_end = clip_start.saturating_add(clip.duration());
                (clip_start < range_end && clip_end > range_start).then_some((track_id, clip.id()))
            })
        })
        .filter(|&(track_id, clip_id)| visible(track_id, clip_id))
        .map(|(_, clip_id)| clip_id)
        .take(hex_project::MAX_CLIPS)
        .collect()
}

/// Returns whether `(track, clip)` belongs to `range`'s tracks and overlaps
/// `[range.start(), range.end())` on the timeline.
pub(super) fn clip_overlaps_time_range(
    project: &hex_project::Project,
    track: TrackId,
    clip: ClipId,
    range: &hex_project::TimeRange,
) -> bool {
    if !range.tracks().contains(&track) {
        return false;
    }
    let Some(track_ref) = project.track(track) else {
        return false;
    };
    if let Some(audio) = track_ref.clips().iter().find(|c| c.id() == clip) {
        let start = audio.start();
        let end = start.saturating_add(audio.duration());
        return start < range.end() && end > range.start();
    }
    if let Some(midi) = track_ref.midi_clips().iter().find(|c| c.id() == clip)
        && let Ok(start) = project.tempo_map().beat_to_frame(midi.start())
        && let Some(end_raw) = midi.start().raw().checked_add(midi.length().raw())
        && let Ok(end) = project
            .tempo_map()
            .beat_to_frame(hex_project::BeatTime::from_raw(end_raw))
    {
        return start < range.end() && end > range.start();
    }
    false
}

/// Resolve Arrangement audio clips targeted by "remove silence" from a track
/// header or arrangement-lane context menu. Prefers any currently selected
/// Arrangement audio clips; otherwise falls back to all Arrangement audio clips
/// on the targeted track(s).
pub(super) fn track_menu_remove_silence_targets(
    project: &hex_project::Project,
    selected_clips: &[ClipId],
    fallback_tracks: Option<&[TrackId]>,
) -> Vec<ClipId> {
    let selected_audio: Vec<ClipId> = selected_clips
        .iter()
        .copied()
        .filter(|id| project.clip(*id).is_some())
        .take(hex_project::MAX_CLIPS)
        .collect();
    if !selected_audio.is_empty() {
        return selected_audio;
    }
    let Some(tracks) = fallback_tracks else {
        return Vec::new();
    };
    tracks
        .iter()
        .filter_map(|id| project.track(*id))
        .flat_map(|track| track.clips().iter().map(|clip| clip.id()))
        .take(hex_project::MAX_CLIPS)
        .collect()
}

/// Resolve Arrangement audio clips targeted by "remove silence" from a clip
/// context menu. Returns empty for MIDI/session clips; targets all selected
/// Arrangement audio clips when the clicked clip is part of the selection, or
/// only the clicked clip otherwise.
pub(super) fn clip_menu_remove_silence_targets(
    project: &hex_project::Project,
    clicked_clip: ClipId,
    selected_clips: &[ClipId],
) -> Vec<ClipId> {
    if project.clip(clicked_clip).is_none() {
        return Vec::new();
    }
    if selected_clips.contains(&clicked_clip) {
        selected_clips
            .iter()
            .copied()
            .filter(|id| project.clip(*id).is_some())
            .take(hex_project::MAX_CLIPS)
            .collect()
    } else {
        vec![clicked_clip]
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_project::{
        BeatTime, ClipCommand, Command, Created, Editor, MidiCommand, Project, TrackCommand,
    };
    use std::path::PathBuf;

    #[test]
    fn remove_silence_target_resolution_handles_multi_select_track_fallback_and_midi() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(t1) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "a1".into() }))
            .unwrap()
        else {
            panic!("t1")
        };
        let Created::Track(t2) = editor
            .execute(Command::from(TrackCommand::AddTrack { name: "a2".into() }))
            .unwrap()
        else {
            panic!("t2")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(ClipCommand::AddAsset {
                path: PathBuf::from("stem.wav"),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Clip(a1) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track: t1,
                asset,
                start: 0,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("a1")
        };
        let Created::Clip(a2) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track: t1,
                asset,
                start: 24_000,
                duration: 24_000,
                source_offset: 24_000,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("a2")
        };
        let Created::Clip(a3) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track: t2,
                asset,
                start: 0,
                duration: 24_000,
                source_offset: 0,
                source_length: 24_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("a3")
        };
        let Created::Clip(midi) = editor
            .execute(Command::from(MidiCommand::PlaceMidiClip {
                track: t2,
                start: BeatTime::from_quarters(4).unwrap(),
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi")
        };
        let project = editor.project();

        // Multi-clip audio selection across tracks filters out MIDI and keeps audio clips.
        assert_eq!(
            track_menu_remove_silence_targets(project, &[a1, a3, midi], Some(&[t1])),
            vec![a1, a3]
        );
        // Empty selection on a track header falls back to all Arrangement audio clips on that track.
        assert_eq!(
            track_menu_remove_silence_targets(project, &[], Some(&[t1])),
            vec![a1, a2]
        );
        // Empty selection on empty arrangement lane offers no targets.
        assert!(track_menu_remove_silence_targets(project, &[], None).is_empty());

        // Clip context menu on a selected audio clip operates on the full audio selection.
        assert_eq!(
            clip_menu_remove_silence_targets(project, a1, &[a1, a3, midi]),
            vec![a1, a3]
        );
        // Clip context menu on an unselected audio clip targets only that clip.
        assert_eq!(
            clip_menu_remove_silence_targets(project, a2, &[a1, a3]),
            vec![a2]
        );
        // Clip context menu on a MIDI clip never offers remove silence.
        assert!(clip_menu_remove_silence_targets(project, midi, &[a1, midi]).is_empty());

        // Time-range targets select only Arrangement audio clips overlapping the range across tracks.
        let cross_range = hex_project::TimeRange::new(vec![t1, t2], 12_000, 30_000).unwrap();
        assert_eq!(
            time_range_remove_silence_targets_with_filter(project, &cross_range, |_, _| true),
            vec![a1, a2, a3]
        );
        let single_track_range = hex_project::TimeRange::new(vec![t1], 24_000, 36_000).unwrap();
        assert_eq!(
            time_range_remove_silence_targets_with_filter(project, &single_track_range, |_, _| {
                true
            }),
            vec![a2]
        );
        let midi_only_range = hex_project::TimeRange::new(vec![t2], 96_000, 144_000).unwrap();
        assert!(
            time_range_remove_silence_targets_with_filter(project, &midi_only_range, |_, _| true)
                .is_empty()
        );
        assert!(clip_overlaps_time_range(project, t1, a1, &cross_range));
        assert!(clip_overlaps_time_range(project, t2, a3, &cross_range));
        assert!(!clip_overlaps_time_range(
            project,
            t2,
            a3,
            &single_track_range
        ));
    }
}
