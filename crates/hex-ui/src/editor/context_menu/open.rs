//! Context-menu builders, opening guards, and dismissal for `EditorView`.
use super::*;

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
        if before.is_some_and(|id| !state.project.scenes().iter().any(|scene| scene.id() == id)) {
            return;
        }
        let revision = state.revision;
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
            items: vec![MenuItem {
                label: "add scene",
                swatch: None,
                checked: false,
                action: EditorContextAction::InsertScene {
                    generation: self.project_generation,
                    revision,
                    before,
                },
            }],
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
        self.cancel_time_selection_gesture();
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
        let paste_before = if after_track.is_some_and(|id| self.tracks.selection.contains(id)) {
            self.track_paste_anchor()
        } else {
            before_track
        };
        if let Some(tracks) = after_track.and_then(|id| self.track_membership(Some(id))) {
            use hex_session::service::TrackClipboardAction as Action;
            let group_tracks = self.track_group_membership(after_track);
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
                if let Some(track) = after_track.filter(|id| {
                    state
                        .project
                        .track(*id)
                        .is_some_and(|track| track.is_group())
                }) {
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
                ("cut tracks · cmd+x", Action::Cut(tracks.clone())),
                ("copy tracks · cmd+c", Action::Copy(tracks.clone())),
                (
                    "duplicate tracks · cmd+d",
                    Action::Duplicate {
                        tracks: tracks.clone(),
                        without_clips: false,
                    },
                ),
                (
                    "duplicate tracks without clips",
                    Action::Duplicate {
                        tracks,
                        without_clips: true,
                    },
                ),
                (
                    "paste tracks · cmd+v",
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
                label: "paste tracks · cmd+v",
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
                    tracks,
                },
            });
        }
        if let Some(track) = after_track {
            if let Some(menu) = &mut self.interaction.context_menu {
                menu.items.push(MenuItem {
                    label: "edit tags · comma separated",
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
        self.open_track_context_menu(position, Some(track), window, cx);
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.push(MenuItem {
                label: "rename track · cmd+r",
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
                        label: choice.key(),
                        swatch: Some(crate::theme::element_colors(choice).accent),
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
                label: "rename track · cmd+r",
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
        self.cancel_time_selection_gesture();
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
        let focus = cx.focus_handle();
        window.focus(&focus);
        let target = flavor.toggled();
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items: vec![MenuItem {
                label: if target == ClipFlavor::Accent {
                    "use accent flavor"
                } else {
                    "use muted flavor"
                },
                swatch: self
                    .state
                    .as_ref()
                    .and_then(|s| s.project.track(track))
                    .map(|t| crate::theme::clip_fill(t.color(), target, false)),
                checked: false,
                action: EditorContextAction::ClipFlavor {
                    generation: self.project_generation,
                    track,
                    clip,
                    flavor: target,
                },
            }],
        });
        if let Some(state) = &self.state {
            let generation = self.project_generation;
            let revision = state.revision;
            let linked = state.project.clip_alias(clip).is_some();
            let mut entries = vec![
                (
                    "duplicate · d",
                    ClipAliasOperation::Duplicate(
                        super::super::duplicate::DuplicateKind::Independent,
                    ),
                ),
                (
                    "duplicate alias · cmd+d",
                    ClipAliasOperation::Duplicate(super::super::duplicate::DuplicateKind::Alias),
                ),
            ];
            if linked {
                entries.push(("make unique · shift+i", ClipAliasOperation::MakeUnique));
                entries.push((
                    "apply settings to aliases",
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
