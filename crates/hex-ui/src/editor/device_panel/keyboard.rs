//! Selection keys belong to the directly focused card. Slash also auditions
//! bypass from its selected parameter controls through the pointer bypass barrier.
//! Rendered generation, owner and type identity refuse retired card handlers.
//! Left/right step the selection through the chain, and paste targets a chosen
//! insertion gap, else the position after the selection. Duplicate uses the
//! worker clipboard edit and follows only its own committed insertion.
use super::*;
use crate::diagnostics::ActionTraceContext as _;
use crate::editor::pending_edit::{Disposition, Receipt};
use gpui::{FocusHandle, KeyBinding};
use hex_project::{Created, DeviceSelectionIds};
use hex_session::service::{DeviceClipboardAction, Event};

gpui::actions!(
    hex_device_selection,
    [
        RemoveSelectedDevice,
        RemoveSelectedDeviceX,
        CopyDevices,
        CutDevices,
        PasteDevices,
        DuplicateDevices,
        CollapseSelectedDevices,
        ExpandSelectedDevices,
        SelectAllDevices,
        SelectPreviousDevice,
        SelectNextDevice
    ]
);

mod rail_nav;
pub(in crate::editor) use rail_nav::key_up;
use rail_nav::owned_device;
pub(super) use rail_nav::{activation_card, card, rail};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeleteKey {
    Backspace,
    X,
}

#[derive(Clone, Copy)]
pub(super) struct RefusedDelete {
    key: DeleteKey,
    generation: u64,
    owner: Option<DevicePanelOwner>,
    device: DeviceId,
}

fn suspend_until_release(
    view: &mut EditorView,
    intent: RefusedDelete,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &Context<EditorView>,
) {
    if focus.is_focused(window) {
        view.device_panel.chain_window.refused_delete = Some(intent);
        view.device_panel
            .chain_window
            .selection_focus(cx)
            .focus(window);
    }
}

/// Keep the editor's keyboard route before an accepted pointer removal retires
/// its directly focused card. Nested numeric/graph focus is never redirected.
pub(super) fn after_pointer_removal(
    view: &mut EditorView,
    device: DeviceId,
    window: &mut Window,
    cx: &Context<EditorView>,
) {
    if view.device_panel.device_is_focused(device, window) {
        view.device_panel.chain_window.refused_delete = None;
        view.device_panel
            .chain_window
            .selection_focus(cx)
            .focus(window);
    }
}

pub(in crate::editor) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(
            "backspace",
            RemoveSelectedDevice,
            Some("hex_device_selection"),
        ),
        KeyBinding::new(
            "x",
            RemoveSelectedDeviceX,
            Some("hex_device_selection && !hex_text_editing && !hex_text_input && !hex_response_graph_remove"),
        ),
        KeyBinding::new("secondary-c", CopyDevices, Some("hex_device_selection")),
        KeyBinding::new("secondary-x", CutDevices, Some("hex_device_selection")),
        KeyBinding::new("secondary-v", PasteDevices, Some("hex_device_selection")),
        KeyBinding::new(
            "d",
            DuplicateDevices,
            Some("hex_device_selection && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new(
            "-",
            CollapseSelectedDevices,
            Some("hex_device_selection && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new(
            "+",
            ExpandSelectedDevices,
            Some("hex_device_selection && !hex_text_editing && !hex_text_input"),
        ),
        KeyBinding::new(
            "secondary-a",
            SelectAllDevices,
            Some(
                "hex_device_selection && !hex_text_editing && !hex_text_input && !hex_numeric_control",
            ),
        ),
        // Deeper than the editor's clip/session arrows; nested controls that
        // own focus receive them through propagation.
        KeyBinding::new("left", SelectPreviousDevice, Some("hex_device_selection")),
        KeyBinding::new("right", SelectNextDevice, Some("hex_device_selection")),
    ]);
}

#[derive(Clone, Copy)]
enum ClipboardIntent {
    Copy,
    Cut,
    Paste,
}

fn clipboard(
    view: &mut EditorView,
    intent: ClipboardIntent,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    use hex_session::service::DeviceClipboardAction as Action;
    if view.edit_pending()
        || view.persistence.export_pending
        || view.device_panel.has_pending_draft(cx)
    {
        view.error = Some("finish pending edits before copying devices".into());
        cx.notify();
        return;
    }
    let Some(owner) = view.device_panel.owner else {
        return;
    };
    let Some(state) = view.state.as_ref() else {
        return;
    };
    if selected_owner(view, state) != Some(owner) {
        return;
    }
    let Some(project_owner) = project_owner(owner) else {
        return;
    };
    let order = chain_ids(&state.project, owner);
    let selected: Vec<_> = order
        .iter()
        .copied()
        .filter(|id| view.device_panel.is_selected(*id))
        .collect();
    let (section, before) = view
        .device_panel
        .insertion_target(&order)
        .unwrap_or_else(|| {
            let last_selected = order.iter().rposition(|id| selected.contains(id));
            let section = last_selected
                .and_then(|idx| state.project.device_section(project_owner, order[idx]))
                .unwrap_or(hex_project::DeviceChainSection::Main);
            let section_order = section_chain_ids(&state.project, owner, section);
            let before = last_selected
                .and_then(|idx| section_order.iter().position(|id| *id == order[idx]))
                .and_then(|idx| section_order.get(idx + 1).copied());
            (section, before)
        });
    let action = match intent {
        ClipboardIntent::Copy | ClipboardIntent::Cut => {
            let Ok(selected) = hex_project::DeviceSelectionIds::new(&selected) else {
                return;
            };
            match intent {
                ClipboardIntent::Copy => Action::Copy {
                    owner: project_owner,
                    selected,
                },
                ClipboardIntent::Cut => Action::Cut {
                    owner: project_owner,
                    selected,
                },
                ClipboardIntent::Paste => return,
            }
        }
        ClipboardIntent::Paste => {
            if section == hex_project::DeviceChainSection::Out {
                Action::PasteInSection {
                    owner: project_owner,
                    section,
                    before,
                }
            } else {
                Action::Paste {
                    owner: project_owner,
                    before,
                }
            }
        }
    };
    let request = Request::DeviceClipboard {
        project_generation: view.project_generation,
        revision: state.revision,
        action,
    };
    if view.enqueue_device_barrier(request) && matches!(intent, ClipboardIntent::Cut) {
        view.device_panel
            .chain_window
            .selection_focus(cx)
            .focus(window);
    }
    cx.notify();
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ChainStamp {
    generation: u64,
    revision: u64,
    owner: DevicePanelOwner,
}

impl ChainStamp {
    fn current(view: &EditorView) -> Option<Self> {
        Some(Self {
            generation: view.project_generation,
            revision: view.state.as_ref()?.revision,
            owner: view.device_panel.owner?,
        })
    }
}

const MAX_DELETED_SELECTIONS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DeletedDeviceSelection {
    generation: u64,
    owner: DevicePanelOwner,
    primary: DeviceId,
    others: Vec<DeviceId>,
    anchor: Option<DeviceId>,
}

pub(in crate::editor) struct PendingDuplicate {
    stamp: ChainStamp,
    action: DeviceClipboardAction,
    receipt: Receipt,
    select_copies: bool,
}

impl DevicePanelState {
    pub(super) fn cancel_duplicate_selection_update(&mut self) {
        if let Some(pending) = &mut self.pending_duplicate {
            pending.select_copies = false;
        }
    }

    pub(in crate::editor) fn pending_duplicate_matches(&self, request: &Request) -> bool {
        self.pending_duplicate.as_ref().is_some_and(|pending| {
            pending.receipt.is_queued()
                && matches!(request, Request::DeviceClipboard { project_generation, revision, action }
                    if *project_generation == pending.stamp.generation
                        && *revision == pending.stamp.revision
                        && *action == pending.action)
        })
    }

    pub(in crate::editor) fn rebase_pending_duplicate(
        &mut self,
        generation: u64,
        from_revision: u64,
        to_revision: u64,
    ) {
        if let Some(pending) = &mut self.pending_duplicate
            && pending.receipt.is_queued()
            && pending.stamp.generation == generation
            && pending.stamp.revision == from_revision
        {
            pending.stamp.revision = to_revision;
        }
    }

    pub(in crate::editor) fn duplicate_submitted(&mut self, pending_count: usize) {
        if let Some(pending) = &mut self.pending_duplicate {
            pending.receipt.submitted(pending_count);
        }
    }
}

fn duplicate(
    view: &mut EditorView,
    painted: Option<ChainStamp>,
    focused_device: Option<DeviceId>,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    const STALE: &str = "device copy canceled · selection changed";
    let Some(primary) = view.device_panel.selected_device else {
        return;
    };
    let current = ChainStamp::current(view);
    let (Some(stamp), Some(state)) = (current, view.state.as_ref()) else {
        return;
    };
    if painted != current
        || view.device_panel.generation != stamp.generation
        || focused_device.is_some_and(|device| device != primary)
        || !view.audio_detail.clip_view_open
        || !view.device_panel.active
        || selected_owner(view, state) != Some(stamp.owner)
    {
        view.error = Some(STALE.into());
        cx.notify();
        return;
    }
    if view.edit_pending()
        || view.persistence.export_pending
        || view.device_panel.pending_duplicate.is_some()
        || view.device_panel.has_pending_draft(cx)
    {
        view.error = Some("finish pending edits before copying devices".into());
        cx.notify();
        return;
    }
    let order = chain_ids(&state.project, stamp.owner);
    let selected: Vec<_> = order
        .iter()
        .copied()
        .filter(|id| view.device_panel.is_selected(*id))
        .collect();
    if !selected.contains(&primary) || selected.len() != 1 + view.device_panel.selected_others.len()
    {
        view.error = Some(STALE.into());
        cx.notify();
        return;
    }
    let Ok(selected) = DeviceSelectionIds::new(&selected) else {
        view.error = Some(STALE.into());
        cx.notify();
        return;
    };
    let Some(destination) = project_owner(stamp.owner) else {
        return;
    };
    let last = order.iter().rposition(|id| selected.ids().contains(id));
    let section = last
        .and_then(|index| state.project.device_section(destination, order[index]))
        .unwrap_or(hex_project::DeviceChainSection::Main);
    let section_order = section_chain_ids(&state.project, stamp.owner, section);
    // Clipboard copies are roots at the destination. Use the next gap
    // outside the enclosing serial unit within the same section.
    let before = last
        .and_then(|index| section_order.iter().position(|id| *id == order[index]))
        .and_then(|index| {
            section_order[index + 1..].iter().copied().find(|id| {
                owned_device(&state.project, stamp.owner, *id)
                    .is_some_and(|device| device.parent().is_none())
            })
        });
    let action = match duplicate_device_action_in_section(
        &state.project,
        stamp.owner,
        selected,
        destination,
        section,
        before,
    ) {
        Ok(action) => action,
        Err(reason) => {
            view.error = Some(reason.into());
            cx.notify();
            return;
        }
    };
    view.device_panel.pending_duplicate = Some(PendingDuplicate {
        stamp,
        action: action.clone(),
        receipt: Receipt::new(stamp.generation),
        select_copies: true,
    });
    if view.enqueue_device_barrier(Request::DeviceClipboard {
        project_generation: stamp.generation,
        revision: stamp.revision,
        action,
    }) {
        // Keep keyboard ownership stable even when the new cards land outside
        // the old scroll window. A subsequent user focus change wins.
        view.device_panel
            .chain_window
            .selection_focus(cx)
            .focus(window);
    } else {
        view.device_panel.pending_duplicate = None;
    }
    cx.notify();
}

impl EditorView {
    pub(in crate::editor) fn retire_abandoned_device_duplicate(&mut self) -> bool {
        if self
            .device_panel
            .pending_duplicate
            .as_ref()
            .is_some_and(|p| p.receipt.is_queued())
            && !self
                .queued_requests()
                .any(|request| self.device_panel.pending_duplicate_matches(request))
        {
            return self.device_panel.pending_duplicate.take().is_some();
        }
        false
    }

    pub(in crate::editor) fn complete_device_duplicate(&mut self, event: &Event) {
        let Some(pending) = &mut self.device_panel.pending_duplicate else {
            return;
        };
        let disposition = pending.receipt.observe(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
        );
        if disposition == Disposition::Waiting {
            return;
        }
        let Some(pending) = self.device_panel.pending_duplicate.take() else {
            return;
        };
        let stamp = pending.stamp;
        if disposition != Disposition::Terminal
            || !pending.select_copies
            || event.error.is_some()
            || stamp.revision.checked_add(1) != Some(event.state.revision)
            || self.device_panel.owner != Some(stamp.owner)
            || selected_owner(self, &event.state) != Some(stamp.owner)
            || !self.device_panel.active
            || !self.audio_detail.clip_view_open
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
        {
            return;
        }
        let (Some(Created::Device(first)), section, before) = (match pending.action {
            DeviceClipboardAction::Duplicate { before, .. } => (
                &event.created,
                hex_project::DeviceChainSection::Main,
                before,
            ),
            DeviceClipboardAction::DuplicateInSection {
                section, before, ..
            } => (&event.created, section, before),
            _ => return,
        }) else {
            return;
        };
        // Paste creates one contiguous run within `section`. Its first birth and
        // the retained destination gap identify every inserted card, including
        // descendants, without crossing into a sibling section (e.g. collapsed Out).
        let order = section_chain_ids(&event.state.project, stamp.owner, section);
        let Some(start) = order.iter().position(|id| id == first) else {
            return;
        };
        let Some(end) = before.map_or(Some(order.len()), |before| {
            order.iter().position(|id| *id == before)
        }) else {
            return;
        };
        let Some((primary, rest)) = order.get(start..end).and_then(<[DeviceId]>::split_first)
        else {
            return;
        };
        self.device_panel.select_only(Some(*primary));
        self.device_panel.selected_others.extend(rest);
        self.device_panel
            .reveal_and_focus_after_prepare_in_section(section, *primary);
    }

    pub(in crate::editor) fn reconcile_deleted_device_selection(&mut self, event: &Event) {
        if event.project_replaced {
            self.device_panel.deleted_selections.clear();
            return;
        }
        if event.error.is_some() || !event.request_complete {
            return;
        }
        let Some(previous) = self.state.as_ref() else {
            return;
        };
        if previous.revision == event.state.revision {
            return;
        }
        let Some(owner) = self.device_panel.owner else {
            return;
        };
        if selected_owner(self, previous) != Some(owner)
            || selected_owner(self, &event.state) != Some(owner)
        {
            return;
        }
        let before_ids = chain_ids(&previous.project, owner);
        let after_ids = chain_ids(&event.state.project, owner);
        let removed_ids: Vec<_> = before_ids
            .iter()
            .copied()
            .filter(|id| !after_ids.contains(id))
            .collect();
        let added_ids: Vec<_> = after_ids
            .iter()
            .copied()
            .filter(|id| !before_ids.contains(id))
            .collect();

        if !removed_ids.is_empty() && added_ids.is_empty() {
            let removed_selected: Vec<_> = removed_ids
                .into_iter()
                .filter(|id| self.device_panel.is_selected(*id))
                .collect();
            let Some(&first) = removed_selected.first() else {
                return;
            };
            let primary = self
                .device_panel
                .selected_device
                .filter(|id| removed_selected.contains(id))
                .unwrap_or(first);
            let others: Vec<_> = removed_selected
                .into_iter()
                .filter(|id| *id != primary)
                .collect();
            let anchor = self
                .device_panel
                .selection_anchor
                .filter(|id| *id == primary || others.contains(id));
            let entry = DeletedDeviceSelection {
                generation: self.project_generation,
                owner,
                primary,
                others,
                anchor,
            };
            self.device_panel.deleted_selections.retain(|existing| {
                existing.generation == self.project_generation && existing != &entry
            });
            if self.device_panel.deleted_selections.len() >= MAX_DELETED_SELECTIONS {
                self.device_panel.deleted_selections.pop_front();
            }
            self.device_panel.deleted_selections.push_back(entry);
            return;
        }

        if !added_ids.is_empty() && removed_ids.is_empty() {
            if !self.device_panel.active
                || !self.audio_detail.clip_view_open
                || self.persistence.opening_project
                || self.persistence.close_prompt_open
            {
                return;
            }
            let Some(index) = self
                .device_panel
                .deleted_selections
                .iter()
                .rposition(|entry| {
                    entry.generation == self.project_generation
                        && entry.owner == owner
                        && added_ids.contains(&entry.primary)
                        && entry.others.iter().all(|id| added_ids.contains(id))
                        && added_ids.iter().all(|id| {
                            *id == entry.primary
                                || entry.others.contains(id)
                                || event
                                    .state
                                    .project
                                    .device(*id)
                                    .and_then(|device| device.parent())
                                    .is_some_and(|parent| added_ids.contains(&parent))
                        })
                })
            else {
                return;
            };
            let Some(entry) = self.device_panel.deleted_selections.remove(index) else {
                return;
            };
            let primary_section = project_owner(owner)
                .and_then(|project_owner| {
                    event
                        .state
                        .project
                        .device_section(project_owner, entry.primary)
                })
                .unwrap_or(hex_project::DeviceChainSection::Main);
            if primary_section == hex_project::DeviceChainSection::Out
                && !self.device_panel.out_section.open
            {
                self.device_panel.out_section.open = true;
            }
            self.device_panel.select_only(Some(entry.primary));
            self.device_panel.selected_others.extend(entry.others);
            self.device_panel.selection_anchor = entry.anchor.or(Some(entry.primary));
            self.device_panel
                .reveal_and_focus_after_prepare_in_section(primary_section, entry.primary);
        }
    }
}
