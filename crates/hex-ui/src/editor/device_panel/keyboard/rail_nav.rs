//! Device rail keyboard navigation, removal dispatch, and focusable card wrappers.
use super::*;

/// Select every device in the active chain and keep/move focus on the primary card.
/// Selection is view state; no parameter draft is finalized or dispatched.
pub(super) fn select_all_devices(
    view: &mut EditorView,
    primary_hint: Option<DeviceId>,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let Some(owner) = view.device_panel.owner else {
        return;
    };
    let Some(state) = view.state.as_ref() else {
        return;
    };
    if !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || selected_owner(view, state) != Some(owner)
    {
        return;
    }
    let order = if view.device_panel.out_section.open {
        chain_ids(&state.project, owner)
    } else {
        section_chain_ids(&state.project, owner, hex_project::DeviceChainSection::Main)
    };
    let Some(&first) = order.first() else {
        return;
    };
    let primary = primary_hint
        .or(view.device_panel.selected_device)
        .filter(|id| order.contains(id))
        .unwrap_or(first);
    view.device_panel.select_only(Some(primary));
    view.device_panel
        .selected_others
        .extend(order.iter().copied().filter(|id| *id != primary));
    view.device_panel.selection_anchor = Some(first);
    view.device_panel.focus_device(primary, cx).focus(window);
    cx.notify();
}

/// Select the neighboring device and move keyboard focus to its card.
/// Selection is view state; no parameter draft is finalized or dispatched.
pub(super) fn step(
    view: &mut EditorView,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let Some(owner) = view.device_panel.owner else {
        return;
    };
    let Some(state) = view.state.as_ref() else {
        return;
    };
    if selected_owner(view, state) != Some(owner) {
        return;
    }
    let order = if view.device_panel.out_section.open {
        chain_ids(&state.project, owner)
    } else {
        section_chain_ids(&state.project, owner, hex_project::DeviceChainSection::Main)
    };
    let Some(device) = view.device_panel.step_target(&order, forward) else {
        return;
    };
    view.device_panel.select_only(Some(device));
    view.device_panel.reveal_device(device);
    view.device_panel.focus_device(device, cx).focus(window);
    cx.notify();
}

pub(in super::super) fn rail(view: &mut EditorView, cx: &Context<EditorView>, rail: Div) -> Div {
    let focus = view.device_panel.chain_window.selection_focus(cx);
    let duplicate_focus = focus.clone();
    let painted = ChainStamp::current(view);
    rail.track_focus(&focus)
        .key_context("hex_device_selection")
        // Other actions, including Undo and transport, still reach the editor.
        .on_action(cx.trace(|_, _: &RemoveSelectedDevice, _, cx| cx.stop_propagation()))
        .on_action(cx.trace(|_, _: &RemoveSelectedDeviceX, _, cx| cx.stop_propagation()))
        .on_action(cx.trace(|view, _: &CopyDevices, window, cx| {
            if view
                .device_panel
                .chain_window
                .selection_focus(cx)
                .is_focused(window)
            {
                clipboard(view, ClipboardIntent::Copy, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &CutDevices, window, cx| {
            if view
                .device_panel
                .chain_window
                .selection_focus(cx)
                .is_focused(window)
            {
                clipboard(view, ClipboardIntent::Cut, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &PasteDevices, window, cx| {
            if view
                .device_panel
                .chain_window
                .selection_focus(cx)
                .is_focused(window)
            {
                clipboard(view, ClipboardIntent::Paste, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &DuplicateDevices, window, cx| {
            if duplicate_focus.is_focused(window) {
                duplicate(view, painted, None, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(
            cx.trace(|view, _: &SelectPreviousDevice, window, cx| {
                rail_step(view, false, window, cx)
            }),
        )
        .on_action(
            cx.trace(|view, _: &SelectNextDevice, window, cx| rail_step(view, true, window, cx)),
        )
        .on_action(cx.trace(|view, _: &SelectAllDevices, window, cx| {
            if view
                .device_panel
                .chain_window
                .selection_focus(cx)
                .is_focused(window)
            {
                select_all_devices(view, None, window, cx);
            } else {
                cx.propagate();
            }
        }))
}

fn rail_step(
    view: &mut EditorView,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if view
        .device_panel
        .chain_window
        .selection_focus(cx)
        .is_focused(window)
    {
        step(view, forward, window, cx);
    } else {
        cx.propagate();
    }
}

/// Observe release even after focus moved from the neutral rail into text.
/// This is bookkeeping only; never consume the destination editor's key event.
pub(in crate::editor) fn key_up(
    view: &mut EditorView,
    event: &gpui::KeyUpEvent,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let key = match event.keystroke.key.as_str() {
        "backspace" => DeleteKey::Backspace,
        "x" => DeleteKey::X,
        _ => return,
    };
    if !view
        .device_panel
        .chain_window
        .refused_delete
        .is_some_and(|intent| intent.key == key)
    {
        return;
    }
    let Some(intent) = view.device_panel.chain_window.refused_delete.take() else {
        return;
    };
    let live = intent.generation == view.project_generation
        && intent.owner == view.device_panel.owner
        && view.device_panel.selected_device == Some(intent.device)
        && view.audio_detail.clip_view_open
        && view.device_panel.active
        && intent.owner.is_some_and(|owner| {
            view.state
                .as_ref()
                .is_some_and(|state| removal(&state.project, owner, intent.device).is_some())
        });
    let focus = view.device_panel.chain_window.selection_focus(cx);
    // A new text/graph focus or changed project/selection always wins.
    if live && focus.is_focused(window) {
        view.device_panel
            .chain_window
            .focus(intent.device, cx)
            .focus(window);
    }
    cx.notify();
}

pub(super) fn owned_device(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
    device: DeviceId,
) -> Option<&hex_project::Device> {
    match owner {
        DevicePanelOwner::Main => project
            .main_devices()
            .iter()
            .find(|item| item.id() == device),
        DevicePanelOwner::Track(id) => {
            project
                .own_device_chain(project.track(id)?)
                .find_map(|item| {
                    let item = match item {
                        hex_project::TrackDeviceRef::MidiProcessor(item)
                        | hex_project::TrackDeviceRef::Instrument(item)
                        | hex_project::TrackDeviceRef::Effect(item) => item,
                    };
                    (item.id() == device).then_some(item)
                })
        }
        DevicePanelOwner::Return(id) => project
            .return_tracks()
            .iter()
            .find(|track| track.id() == id)?
            .devices()
            .iter()
            .find(|item| item.id() == device),
        DevicePanelOwner::Source(_) => None,
    }
}

fn removal(
    project: &hex_project::Project,
    owner: DevicePanelOwner,
    device: DeviceId,
) -> Option<Command> {
    owned_device(project, owner, device)?;
    if let DevicePanelOwner::Track(id) = owner
        && project
            .track(id)?
            .instrument()
            .is_some_and(|item| item.id() == device)
    {
        Some(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track: id },
        ))
    } else {
        Some(Command::from(hex_project::DeviceCommand::RemoveDevice(
            device,
        )))
    }
}

pub(super) fn remove_selected_device(
    view: &mut EditorView,
    intent: RefusedDelete,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let RefusedDelete {
        generation,
        owner,
        device,
        ..
    } = intent;
    cx.stop_propagation();
    if !focus.is_focused(window) {
        return;
    }
    if generation != view.project_generation
        || owner != view.device_panel.owner
        || view.device_panel.selected_device != Some(device)
        || !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || view.device_panel.chain_window.refused_delete.is_some()
    {
        suspend_until_release(view, intent, focus, window, cx);
        return;
    }
    // Refuse unrelated work; an active numeric gesture may be finalized
    // through its existing terminal barrier before this exact removal.
    let latch = view.can_queue_latch_edit();
    if view.persistence.opening_project
        || view.persistence.close_prompt_open
        || (view.any_recording_blocks_edits() && !latch)
        || !view.pending_requests.is_empty()
        || !view.device_panel.gesture_barriers.is_empty()
        || view.worker_requests_pending > 1
        || (view.worker_requests_pending != 0
            && view.device_panel.gesture.snapshot().is_none()
            && !latch)
    {
        view.error = Some("finish pending edits before removing the selected device".into());
        suspend_until_release(view, intent, focus, window, cx);
        cx.notify();
        return;
    }
    let command = owner.and_then(|owner| {
        let state = view.state.as_ref()?;
        if selected_owner(view, state) != Some(owner) {
            return None;
        }
        if view.device_panel.selected_others.is_empty() {
            return removal(&state.project, owner, device);
        }
        let project_owner = project_owner(owner)?;
        let selected: Vec<_> = chain_ids(&state.project, owner)
            .into_iter()
            .filter(|id| view.device_panel.is_selected(*id))
            .collect();
        if !selected.contains(&device)
            || selected.len() != 1 + view.device_panel.selected_others.len()
        {
            return None;
        }
        let selected = DeviceSelectionIds::new(&selected).ok()?;
        Some(Command::from(hex_project::DeviceCommand::RemoveDevices {
            owner: project_owner,
            selected,
        }))
    });
    let Some(command) = command else {
        suspend_until_release(view, intent, focus, window, cx);
        return;
    };
    if finalize_controls(view, cx) {
        // Canonical reconciliation clears selection only after removal.
        // Pending work refuses repeat; no next device is selected.
        if view.enqueue_device_barrier(Request::Edit(command)) {
            view.device_panel.chain_window.refused_delete = None;
            view.device_panel
                .chain_window
                .selection_focus(cx)
                .focus(window);
        } else {
            suspend_until_release(view, intent, focus, window, cx);
        }
    } else {
        suspend_until_release(view, intent, focus, window, cx);
    }
    cx.notify();
}

pub(in super::super) fn activation_card(
    view: &EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    class: NativeDeviceClass,
    focus: FocusHandle,
    card: Stateful<Div>,
) -> Stateful<Div> {
    let generation = view.project_generation;
    let owner = view.device_panel.owner;
    let type_id = view.state.as_ref().and_then(|state| {
        crate::editor::device_action_owner::device_in_panel(owner?, &state.project, device, class)
            .map(|item| item.state().type_id())
    });
    card
        // Slash auditions bypass from the selected card's parameter controls, even
        // during numeric entry. Free-text controls and other cards keep their input.
        .capture_key_down(
            cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                if !crate::editor::activation::is_activation_key(event) {
                    return;
                }
                if !focus.is_focused(window)
                    && (event.keystroke.key != "/"
                        || view.device_panel.selected_device != Some(device)
                        || !focus.contains_focused(window, cx)
                        || window.context_stack().iter().any(|context| {
                            context.contains("hex_text_input")
                                || (context.contains("hex_text_editing")
                                    && !context.contains("hex_numeric_control"))
                        }))
                {
                    return;
                }
                cx.stop_propagation();
                if generation != view.project_generation
                    || owner != view.device_panel.owner
                    || view.device_panel.selected_device != Some(device)
                    || !view.audio_detail.clip_view_open
                    || !view.device_panel.active
                {
                    return;
                }
                if view.persistence.opening_project
                    || view.persistence.close_prompt_open
                    || view.any_recording_blocks_edits()
                    || ((!view.pending_requests.is_empty()
                        || !view.device_panel.gesture_barriers.is_empty()
                        || view.worker_requests_pending > 1
                        || (view.worker_requests_pending != 0
                            && view.device_panel.gesture.snapshot().is_none()))
                        && !view.only_bypass_requests_pending())
                {
                    view.error =
                        Some("finish pending edits before toggling the selected device".into());
                    cx.notify();
                    return;
                }
                let targets = view.state.as_ref().and_then(|state| {
                    let owner = owner?;
                    if selected_owner(view, state) != Some(owner) {
                        return None;
                    }
                    let item = crate::editor::device_action_owner::device_in_panel(
                        owner,
                        &state.project,
                        device,
                        class,
                    )?;
                    if Some(item.state().type_id()) != type_id {
                        return None;
                    }
                    if view.device_panel.selected_others.is_empty() {
                        let bypassed = view.device_panel.bypass.displayed(device, item.bypassed());
                        return Some(vec![(device, bypassed)]);
                    }
                    let selected: Vec<_> = chain_ids(&state.project, owner)
                        .into_iter()
                        .filter(|id| view.device_panel.is_selected(*id))
                        .filter_map(|id| {
                            let dev = state.project.device(id)?;
                            let bypassed = view.device_panel.bypass.displayed(id, dev.bypassed());
                            Some((id, bypassed))
                        })
                        .collect();
                    (selected.iter().any(|(id, _)| *id == device)
                        && selected.len() == 1 + view.device_panel.selected_others.len())
                    .then_some(selected)
                });
                if let Some(targets) = targets
                    && finalize_controls(view, cx)
                {
                    let target_bypassed = targets.iter().any(|(_, bypassed)| !*bypassed);
                    let to_change: Vec<_> = targets
                        .into_iter()
                        .filter(|(_, bypassed)| *bypassed != target_bypassed)
                        .map(|(id, _)| id)
                        .collect();
                    view.set_devices_bypass(to_change, target_bypassed);
                    cx.notify();
                }
            }),
        )
}

pub(in super::super) fn card(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    class: NativeDeviceClass,
    focus: FocusHandle,
    card: Stateful<Div>,
) -> Stateful<Div> {
    let generation = view.project_generation;
    let owner = view.device_panel.owner;
    let intent = RefusedDelete {
        key: DeleteKey::Backspace,
        generation,
        owner,
        device,
    };
    let x_focus = focus.clone();
    let copy_focus = focus.clone();
    let cut_focus = focus.clone();
    let paste_focus = focus.clone();
    let duplicate_focus = focus.clone();
    let painted = ChainStamp::current(view);
    let previous_focus = focus.clone();
    let next_focus = focus.clone();
    let collapse_focus = focus.clone();
    let expand_focus = focus.clone();
    let select_all_focus = focus.clone();
    activation_card(view, cx, device, class, focus.clone(), card)
        .key_context("hex_device_selection")
        .on_action(cx.trace(move |view, _: &SelectAllDevices, window, cx| {
            if select_all_focus.is_focused(window) {
                if generation == view.project_generation && owner == view.device_panel.owner {
                    select_all_devices(view, Some(device), window, cx);
                }
            } else {
                cx.propagate();
            }
        }))
        .on_action(
            cx.trace(move |view, _: &CollapseSelectedDevices, window, cx| {
                if collapse_focus.is_focused(window) {
                    if generation == view.project_generation && owner == view.device_panel.owner {
                        fold::toggle_selected(view, device, cx);
                    }
                } else {
                    cx.propagate();
                }
            }),
        )
        .on_action(
            cx.trace(move |view, _: &ExpandSelectedDevices, window, cx| {
                if expand_focus.is_focused(window) {
                    if generation == view.project_generation && owner == view.device_panel.owner {
                        fold::set_selected(view, device, false, cx);
                    }
                } else {
                    cx.propagate();
                }
            }),
        )
        .on_action(cx.trace(move |view, _: &SelectPreviousDevice, window, cx| {
            if previous_focus.is_focused(window) {
                step(view, false, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &SelectNextDevice, window, cx| {
            if next_focus.is_focused(window) {
                step(view, true, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &CopyDevices, window, cx| {
            if copy_focus.is_focused(window) {
                clipboard(view, ClipboardIntent::Copy, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &CutDevices, window, cx| {
            if cut_focus.is_focused(window) {
                clipboard(view, ClipboardIntent::Cut, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &PasteDevices, window, cx| {
            if paste_focus.is_focused(window) {
                clipboard(view, ClipboardIntent::Paste, window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &DuplicateDevices, window, cx| {
            if duplicate_focus.is_focused(window) {
                duplicate(view, painted, Some(device), window, cx);
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(move |view, _: &RemoveSelectedDevice, window, cx| {
            remove_selected_device(view, intent, &focus, window, cx);
        }))
        .on_action(
            cx.trace(move |view, _: &RemoveSelectedDeviceX, window, cx| {
                remove_selected_device(
                    view,
                    RefusedDelete {
                        key: DeleteKey::X,
                        ..intent
                    },
                    &x_focus,
                    window,
                    cx,
                );
            }),
        )
}

impl EditorView {
    /// Route plain `/` in capture phase to enable/disable selected EQ or EQ8
    /// nodes when their response graph has focus (whether mounted inline or in
    /// the sibling `DeviceOverlaysView`), leaving card-level `/` bypass intact
    /// when no EQ node is selected or focus is outside the graph.
    pub(in crate::editor) fn handle_eq_node_activation_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "/" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if !self.audio_detail.clip_view_open
            || !self.device_panel.active
            || self.selection_delete_blocked()
            || self.has_strict_blocking_modal()
            || self.interaction.focal_delete.key_hold.is_some()
            || window.context_stack().iter().any(|context| {
                context.contains("hex_text_input") || context.contains("hex_text_editing")
            })
            || self.device_panel.has_pending_text_edit(cx)
            || super::super::source_naming(self)
        {
            return false;
        }
        let Some(owner) = self.device_panel.owner else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if selected_owner(self, state) != Some(owner) {
            return false;
        }
        let focused_in_panel = |device: DeviceId, handle: gpui::FocusHandle| {
            (handle.is_focused(window) || handle.contains_focused(window, cx))
                && crate::editor::device_action_owner::device_in_panel(
                    owner,
                    &state.project,
                    device,
                    NativeDeviceClass::Effect,
                )
                .is_some()
        };
        let eq_device = self
            .device_panel
            .eq_panels
            .iter()
            .find_map(|(&device, panel)| {
                focused_in_panel(device, panel.entity_focus_handle(cx)).then_some(device)
            });
        if let Some(device) = eq_device {
            return super::super::eq_panel::toggle_selected_nodes_enabled(
                self,
                cx,
                device,
                !event.is_held,
            );
        }
        let eq8_device = self
            .device_panel
            .eq8_graphs
            .iter()
            .find_map(|(&device, graph)| {
                focused_in_panel(device, graph.entity_focus_handle(cx)).then_some(device)
            });
        if let Some(device) = eq8_device {
            return super::super::eq8_panel::toggle_selected_bands_enabled(
                self,
                cx,
                device,
                !event.is_held,
            );
        }
        false
    }
}
