//! Device automation context menus, parameter picker navigation, staleness
//! guards, and action dispatch on `EditorView`.
use super::*;

impl EditorView {
    pub(in crate::editor) fn toggle_node_hold(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(selected) = &self.tracks.automation_view.devices.selected else {
            return false;
        };
        self.set_node_shape(selected.target, None, cx);
        true
    }

    fn set_node_shape(
        &mut self,
        target: Target,
        shape: Option<AutomationInterpolation>,
        cx: &mut Context<Self>,
    ) {
        let lanes = &self.tracks.automation_view.devices;
        let Some(selected) = lanes.selected.as_ref().filter(|s| s.target == target) else {
            return;
        };
        let Some(state) = &self.state else { return };
        if lanes.pointer_active()
            || lanes.pending.is_some()
            || lanes.read_pending.is_some()
            || lanes.entry(target).is_none_or(|entry| entry.is_discrete())
            || !paint::recorded_spans(&state.project, target).is_empty()
        {
            return;
        }
        let mut points = lanes.points(state, target);
        let indices: Vec<_> = (0..points.len())
            .filter(|&i| selected.contains(target, PointKey::at(&points, i)))
            .collect();
        let shape = shape.unwrap_or_else(|| {
            if indices
                .iter()
                .all(|&i| points[i].outgoing == AutomationInterpolation::Step)
            {
                AutomationInterpolation::Linear
            } else {
                AutomationInterpolation::Step
            }
        });
        for i in indices {
            points[i].outgoing = shape;
        }
        self.commit_device_automation(target, points, cx);
    }

    pub(in crate::editor) fn open_parameter_automation_menu(
        &mut self,
        position: Point<Pixels>,
        device: DeviceId,
        kind: DeviceAutomationTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = self.device_panel.owner else {
            return false;
        };
        let Some(state) = &self.state else {
            return false;
        };
        let Some(owner) = lane_owner(&state.project, owner) else {
            return false;
        };
        let Some(entry) = Entry::read(&state.project, self.project_generation, owner, device, kind)
        else {
            return false;
        };
        if !crate::editor::device_panel::finalize_controls(self, cx) {
            return false;
        }
        let utility_mode = entry.target.provider == Some(DeviceTypeId::from_static("hex.utility"))
            && kind
                .provider_parameter()
                .is_some_and(|parameter| matches!(parameter.value(), 3 | 10));
        let target = entry.target;
        let arm = self.native_automation_arm_action(&entry);
        let mut actions = self.parameter_automation_actions(entry);
        actions.extend(arm);
        if let Owner::Track(track) = owner
            && target.inside.is_none()
            && kind.provider_parameter().is_some()
            && let Some(state) = &self.state
        {
            for (slot, label) in [
                (hex_project::DeviceVariant::A, "value from sound a"),
                (hex_project::DeviceVariant::B, "value from sound b"),
            ] {
                if state.project.track_sound(track, slot).is_some() {
                    actions.push((
                        label,
                        Action::RecallParameter {
                            target,
                            slot,
                            revision: state.revision,
                        },
                    ));
                }
            }
        }
        self.open_automation_menu(position, actions, window, cx);
        let recall = hex_project::SceneRecallTarget::Device(device, kind);
        let recall = self.control_recall_item(recall, position);
        if let Some(menu) = &mut self.interaction.context_menu {
            menu.items.extend(recall);
        }
        if utility_mode {
            self.append_utility_mode_choice(
                device,
                kind.provider_parameter()
                    .is_some_and(|parameter| parameter.value() == 10),
            );
        }
        true
    }

    fn parameter_automation_actions(&self, entry: Entry) -> Vec<(&'static str, Action)> {
        let target = entry.target;
        let has_automation = entry.end.is_some();
        let mut actions = vec![
            (
                "show automation",
                Action::Show(Box::new(entry.clone()), false),
            ),
            (
                "add new automation lane",
                Action::Show(Box::new(entry), true),
            ),
        ];
        actions.extend(self.device_automation_read_action(target));
        if has_automation {
            actions.push(("delete automation", Action::Clear(target)));
        }
        actions
    }

    pub(super) fn native_automation_arm_action(
        &self,
        entry: &Entry,
    ) -> Option<(&'static str, Action)> {
        let target = entry.target;
        let supported = matches!(
            entry.metadata,
            EntryMetadata::HostGain | EntryMetadata::HostBypass | EntryMetadata::Provider { .. }
        );
        (supported
            && self.state.as_ref().is_some_and(|state| {
                hex_engine::native_parameter_input_target(
                    &state.project,
                    target.device,
                    target.kind,
                )
                .is_ok()
            }))
        .then(|| {
            let label = if self.native_automation_arm_selected(target.device, target.kind) {
                "disarm automation recording"
            } else {
                "arm automation recording"
            };
            (label, Action::ToggleNativeArm(target))
        })
    }

    pub(in crate::editor) fn open_vst3_automation_menu(
        &mut self,
        position: Point<Pixels>,
        device: DeviceId,
        row: &PluginParameterRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = self.device_panel.owner else {
            return false;
        };
        let Some((entry, revision)) = self.state.as_ref().and_then(|state| {
            Entry::vst3(&state.project, self.project_generation, owner, device, row)
                .map(|entry| (entry, state.revision))
        }) else {
            return false;
        };
        if !crate::editor::device_panel::finalize_controls(self, cx) {
            return false;
        }
        let target = entry.target;
        let mut actions = self.parameter_automation_actions(entry);
        if let (Some(class), DeviceAutomationTarget::Vst3 { parameter }) =
            (target.vst3_class, target.kind)
        {
            let label = if self.vst3_automation_arm_selected(device, class, parameter) {
                "disarm automation recording"
            } else {
                "arm automation recording"
            };
            actions.push((label, Action::ToggleVst3Arm { target, revision }));
            let editor_label = if self.vst3_editor_arm_selected(device, class, parameter) {
                "disarm plug-in editor recording"
            } else {
                "arm plug-in editor recording"
            };
            actions.push((
                editor_label,
                Action::ToggleVst3EditorArm { target, revision },
            ));
            if let Some((member, arm)) = self.vst3_editor_group_menu(device, class, parameter) {
                actions.push((
                    member,
                    Action::ToggleVst3EditorGroupMember { target, revision },
                ));
                if let Some(label) = arm {
                    actions.push((label, Action::ToggleVst3EditorGroupArm { target, revision }));
                }
            }
        }
        self.open_automation_menu(position, actions, window, cx);
        true
    }

    pub(in crate::editor) fn open_automation_owner_menu(
        &mut self,
        owner: Owner,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_automation_menu(position, Vec::new(), window, cx);
        self.append_automation_menu(owner);
    }

    pub(super) fn open_automation_menu(
        &mut self,
        position: Point<Pixels>,
        actions: Vec<(&'static str, Action)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let focus = cx.focus_handle();
        window.focus(&focus);
        self.interaction.context_menu = Some(PopupMenu {
            scroll: Default::default(),
            position,
            icon_grid: None,
            selected: 0,
            focus,
            previous_focus,
            items: actions
                .into_iter()
                .map(|(label, action)| MenuItem {
                    label,
                    checked: matches!(&action, Action::Show(entry, _) if self.state.as_ref().is_some_and(|state| entry.target.lane(&state.project).is_some())),
                    swatch: None,
                    action: crate::editor::context_menu::EditorContextAction::Automation(action),
                })
                .collect(),
        });
        cx.notify();
    }

    pub(in crate::editor) fn append_automation_menu(&mut self, owner: Owner) {
        let generation = self.project_generation;
        if let Some(menu) = &mut self.interaction.context_menu {
            for (label, action) in [
                (
                    "automatable parameters…",
                    Action::Pick { generation, owner },
                ),
                (
                    "show used automation lanes",
                    Action::Reveal {
                        generation,
                        owner,
                        used_only: true,
                    },
                ),
                (
                    "show all automation lanes",
                    Action::Reveal {
                        generation,
                        owner,
                        used_only: false,
                    },
                ),
            ] {
                menu.items.push(MenuItem {
                    label,
                    checked: false,
                    swatch: None,
                    action: crate::editor::context_menu::EditorContextAction::Automation(action),
                });
            }
        }
    }

    pub(in crate::editor) fn automation_action_stale(&self, action: &Action) -> bool {
        match action {
            Action::Show(entry, _) => self.state.as_ref().is_none_or(|state| {
                entry
                    .target
                    .identity_current(&state.project, self.project_generation)
                    .is_none()
            }),
            Action::Simplify { range, revision } => {
                self.tracks.automation_view.devices.range != Some(*range)
                    || self.state.as_ref().is_none_or(|state| {
                        state.revision != *revision
                            || range
                                .target
                                .current(&state.project, self.project_generation)
                                .is_none()
                    })
            }
            Action::Hide(target)
            | Action::HidePreview(target)
            | Action::Clear(target)
            | Action::Reenable(target)
            | Action::Override(target)
            | Action::ToggleNativeArm(target)
            | Action::Shape(target, _) => self.state.as_ref().is_none_or(|state| {
                target
                    .identity_current(&state.project, self.project_generation)
                    .is_none()
            }),
            Action::RecallParameter {
                target, revision, ..
            }
            | Action::ToggleVst3Arm { target, revision }
            | Action::ToggleVst3EditorArm { target, revision }
            | Action::ToggleVst3EditorGroupMember { target, revision }
            | Action::ToggleVst3EditorGroupArm { target, revision } => {
                self.state.as_ref().is_none_or(|state| {
                    state.revision != *revision
                        || target
                            .identity_current(&state.project, self.project_generation)
                            .is_none()
                })
            }
            Action::Pick { generation, owner }
            | Action::Reveal {
                generation, owner, ..
            } => {
                *generation != self.project_generation
                    || self
                        .state
                        .as_ref()
                        .is_none_or(|state| !owner_exists(&state.project, *owner))
            }
            Action::Device {
                generation,
                owner,
                device,
                class,
                provider,
                ..
            } => {
                *generation != self.project_generation
                    || self.state.as_ref().is_none_or(|state| {
                        !devices(&state.project, *owner)
                            .iter()
                            .any(|(source, kind)| {
                                source.id() == *device
                                    && kind == class
                                    && source.state().type_id() == *provider
                            })
                    })
            }
        }
    }

    pub(in crate::editor) fn automation_menu_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.automation_action_stale(&action) {
            return;
        }
        let position = window.mouse_position();
        match action {
            Action::Show(entry, extra) => {
                if !crate::editor::device_panel::finalize_controls(self, cx) {
                    return;
                }
                let Some(state) = &self.state else {
                    return;
                };
                let Some(entry) = entry.refreshed(&state.project, self.project_generation) else {
                    return;
                };
                let target = entry.target;
                self.set_mode(crate::editor::EditorMode::Arrangement);
                self.tracks.automation_view.enabled = true;
                self.tracks.gain_lane.selected = None;
                let lanes = &mut self.tracks.automation_view.devices;
                lanes.selected = None;
                lanes.replace_main(entry.clone());
                if !lanes.known.iter().any(|old| old.target == target) {
                    lanes.known.push(entry.clone());
                }
                if extra && !lanes.extra.iter().any(|old| old.target == target) {
                    lanes.extra.push(entry);
                }
                self.focus.focus(window);
                self.tracks.scroll.remeasure();
            }
            Action::Pick { owner, .. } => {
                let Some(state) = &self.state else {
                    return;
                };
                let Some(owner) = lane_owner(&state.project, owner) else {
                    return;
                };
                let mut actions = Vec::new();
                for (index, (device, class)) in
                    devices(&state.project, owner).into_iter().enumerate()
                {
                    let metadata =
                        hex_engine::native_device_view_for_class(class, device.state()).ok();
                    if [
                        DeviceAutomationTarget::HostBypass,
                        DeviceAutomationTarget::HostInputGain,
                        DeviceAutomationTarget::HostOutputGain,
                    ]
                    .into_iter()
                    .any(|target| {
                        hex_engine::project_device_automation_target_supported(
                            &state.project,
                            device.id(),
                            target,
                        )
                    }) || metadata.as_ref().is_some_and(|metadata| {
                        metadata.parameters.iter().any(|parameter| {
                            hex_engine::project_device_automation_target_supported(
                                &state.project,
                                device.id(),
                                DeviceAutomationTarget::Parameter(parameter.descriptor.id),
                            )
                        })
                    }) {
                        let name = metadata
                            .as_ref()
                            .map(|view| view.name.to_string())
                            .unwrap_or_else(|| model::device_display_name(class, device));
                        actions.push((
                            "device",
                            Action::Device {
                                generation: self.project_generation,
                                owner,
                                device: device.id(),
                                class,
                                provider: device.state().type_id(),
                                label: format!("{name} {}", index + 1).into(),
                            },
                        ));
                    }
                }
                if actions.is_empty() {
                    self.error = Some("no implemented automatable parameters on this track".into());
                } else {
                    self.open_automation_menu(position, actions, window, cx);
                }
            }
            Action::Device {
                owner,
                device,
                class,
                ..
            } => {
                let Some(state) = &self.state else {
                    return;
                };
                let Some(owner) = lane_owner(&state.project, owner) else {
                    return;
                };
                let Some((source, _)) = devices(&state.project, owner)
                    .into_iter()
                    .find(|(source, kind)| source.id() == device && *kind == class)
                else {
                    return;
                };
                let metadata = hex_engine::native_device_view_for_class(class, source.state()).ok();
                let mut actions = Vec::new();
                if let Some(entry) = Entry::read(
                    &state.project,
                    self.project_generation,
                    owner,
                    device,
                    DeviceAutomationTarget::HostBypass,
                ) {
                    actions.push(("parameter", Action::Show(Box::new(entry), true)));
                }
                if let Some(metadata) = &metadata {
                    actions.extend(metadata.parameters.iter().filter_map(|parameter| {
                        Entry::read(
                            &state.project,
                            self.project_generation,
                            owner,
                            device,
                            DeviceAutomationTarget::Parameter(parameter.descriptor.id),
                        )
                        .map(|entry| ("parameter", Action::Show(Box::new(entry), true)))
                    }));
                }
                actions.extend(
                    [
                        DeviceAutomationTarget::HostInputGain,
                        DeviceAutomationTarget::HostOutputGain,
                    ]
                    .into_iter()
                    .filter_map(|target| {
                        Entry::read(
                            &state.project,
                            self.project_generation,
                            owner,
                            device,
                            target,
                        )
                        .map(|entry| ("parameter", Action::Show(Box::new(entry), true)))
                    }),
                );
                self.open_automation_menu(position, actions, window, cx);
            }
            Action::Reveal {
                owner, used_only, ..
            } => {
                let Some(state) = &self.state else {
                    return;
                };
                self.tracks.automation_view.devices.reveal(
                    &state.project,
                    self.project_generation,
                    Some(owner),
                    used_only,
                );
                self.set_mode(crate::editor::EditorMode::Arrangement);
                self.tracks.automation_view.enabled = true;
                self.tracks.scroll.remeasure();
            }
            Action::HidePreview(target) => {
                if self.selected_automation_trim() == Some(target)
                    && !crate::editor::device_panel::finalize_controls(self, cx)
                {
                    return;
                }
                self.tracks.automation_view.devices.clear_main(target.owner);
            }
            Action::Hide(target) => {
                self.tracks.automation_view.devices.group.span = None;
                if self
                    .tracks
                    .automation_view
                    .devices
                    .selected
                    .as_ref()
                    .is_some_and(|selected| selected.target == target)
                {
                    self.tracks.automation_view.devices.selected = None;
                }
                self.tracks
                    .automation_view
                    .devices
                    .extra
                    .retain(|entry| entry.target != target);
                self.tracks.scroll.remeasure();
            }
            Action::Reenable(target) => self.reenable_device_automation(Some(target), cx),
            Action::Override(target) => self.select_device_automation_read(
                Some(target),
                hex_project::AutomationReadSelection::Base,
                cx,
            ),
            Action::RecallParameter { target, slot, .. } => {
                let Owner::Track(track) = target.owner else {
                    return;
                };
                let Some(parameter) = target.kind.provider_parameter() else {
                    return;
                };
                if self.edit_pending()
                    || self.any_recording_blocks_edits()
                    || self.device_gesture_pending()
                {
                    self.error = Some("finish the current edit before recalling a value".into());
                    return;
                }
                let Some(state) = self.state.as_ref() else {
                    return;
                };
                let value = state
                    .project
                    .compatible_track_sound(track, slot)
                    .and_then(|sound| {
                        let node = sound
                            .devices
                            .iter()
                            .position(|&id| id == target.device.value())
                            .and_then(|i| sound.unit.nodes().get(i))
                            .ok_or(hex_project::Invalid("device is outside this track sound"))?;
                        hex_engine::native_device_parameter_for_class(
                            target.class,
                            &node.state,
                            parameter,
                        )
                        .map_err(|_| hex_project::Invalid("parameter is unavailable in this sound"))
                    });
                match value {
                    Ok(value) => {
                        if self.enqueue_device_barrier(
                            hex_session::service::Request::SetDeviceParameter {
                                device: target.device,
                                parameter,
                                value,
                            },
                        ) {
                            self.error = None;
                        }
                    }
                    Err(error) => self.error = Some(error.0.into()),
                }
            }
            Action::ToggleNativeArm(target) => {
                self.toggle_native_automation_arm(target.device, target.kind);
            }
            Action::ToggleVst3Arm { target, .. } => {
                if let (Some(class), DeviceAutomationTarget::Vst3 { parameter }) =
                    (target.vst3_class, target.kind)
                {
                    self.toggle_vst3_automation_arm(target.device, class, parameter);
                }
            }
            Action::ToggleVst3EditorArm { target, .. } => {
                if let (Some(class), DeviceAutomationTarget::Vst3 { parameter }) =
                    (target.vst3_class, target.kind)
                {
                    self.toggle_vst3_editor_arm(target.device, class, parameter);
                }
            }
            Action::ToggleVst3EditorGroupMember { target, .. } => {
                if let (Some(class), DeviceAutomationTarget::Vst3 { parameter }) =
                    (target.vst3_class, target.kind)
                {
                    self.toggle_vst3_editor_group_member(target.device, class, parameter);
                }
            }
            Action::ToggleVst3EditorGroupArm { target, .. } => {
                if let Some(class) = target.vst3_class {
                    self.toggle_vst3_editor_group_arm(target.device, class);
                }
            }
            Action::Clear(target) => {
                self.commit_device_automation(target, Vec::new(), cx);
            }
            Action::Simplify { range, .. } => {
                if let Err(reason) =
                    self.apply_automation_range_edit(RangeEdit::Simplify, range, cx)
                {
                    self.error = Some(reason.into());
                }
            }
            Action::Shape(target, shape) => {
                self.set_node_shape(target, Some(shape), cx);
            }
        }
        cx.notify();
    }
}
