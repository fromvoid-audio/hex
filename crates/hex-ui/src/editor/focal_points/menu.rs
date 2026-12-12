//! Floating hold-`'` brush selector and centered right-click mark-type editor modal.
mod overlays;
use super::{MarkMenuEntry, MarkTypeEditorModal, MarkTypeInlineEdit, PendingStarterAction};
use crate::editor::{EditorView, browser_input, transport::MiniTooltip};
use crate::theme;
use gpui::{
    AnyElement, Context, Hsla, MouseButton, Pixels, Point, Window, div, prelude::*, px, rgb,
};
use hex_project::{Command, ElementColor, FocalMarkTarget, MAX_MARK_TYPES, MarkTypeId};
use hex_session::service::Request;

const PICKER_WIDTH: f32 = 200.0;
const EDITOR_WIDTH: f32 = 340.0;
const CURSOR_OFFSET: f32 = 14.0;
const EDGE_MARGIN: f32 = 8.0;
const TOP_MARGIN: f32 = 40.0;
const BOTTOM_MARGIN: f32 = 28.0;

fn next_unused_mark_color(entries: &[MarkMenuEntry]) -> ElementColor {
    for color in ElementColor::TRACK_CHOICES {
        if !entries.iter().any(|entry| entry.color == color) {
            return color;
        }
    }
    ElementColor::TRACK_CHOICES[entries.len() % ElementColor::TRACK_CHOICES.len()]
}

impl EditorView {
    pub(super) fn mark_menu_items(&self) -> Vec<MarkMenuEntry> {
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let types = state.project.mark_types();
        let mut items: Vec<_> = if types.is_empty() {
            hex_project::DEFAULT_MARK_TYPES
                .iter()
                .enumerate()
                .map(|(index, &(name, color))| MarkMenuEntry {
                    target: FocalMarkTarget::Starter(index),
                    name: name.to_owned(),
                    color,
                })
                .collect()
        } else {
            types
                .iter()
                .map(|mt| MarkMenuEntry {
                    target: FocalMarkTarget::Existing(mt.id()),
                    name: mt.name().to_owned(),
                    color: mt.color(),
                })
                .collect()
        };
        let mute = hex_project::MarkType::mute();
        items.push(MarkMenuEntry {
            target: FocalMarkTarget::Existing(mute.id()),
            name: if types
                .iter()
                .any(|mt| mt.name().eq_ignore_ascii_case(mute.name()))
            {
                "mute · audio".into()
            } else {
                mute.name().to_owned()
            },
            color: mute.color(),
        });
        items
    }

    pub(super) fn active_mark_menu_index(&self, items: &[MarkMenuEntry]) -> usize {
        if let Some(active) = self.interaction.focal_delete.active_mark_type
            && let Some(index) = items
                .iter()
                .position(|entry| entry.target == FocalMarkTarget::Existing(active))
        {
            return index;
        }
        if let Some(starter) = self.interaction.focal_delete.pending_active_starter
            && let Some(index) = items
                .iter()
                .position(|entry| entry.target == FocalMarkTarget::Starter(starter))
        {
            return index;
        }
        0
    }

    pub(super) fn highlight_mark_menu_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(hold) = &mut self.interaction.focal_delete.key_hold else {
            return;
        };
        if hold.picker_open && hold.highlighted != index {
            hold.highlighted = index;
            cx.notify();
        }
    }

    pub(super) fn step_mark_menu_highlight(&mut self, delta: isize) -> bool {
        let count = self.mark_menu_items().len();
        if count == 0 {
            return false;
        }
        let Some(hold) = &mut self.interaction.focal_delete.key_hold else {
            return false;
        };
        hold.picker_open = true;
        let current = hold.highlighted.min(count.saturating_sub(1));
        hold.highlighted = if delta < 0 {
            if current == 0 { count - 1 } else { current - 1 }
        } else {
            (current + 1) % count
        };
        true
    }

    /// Select brush at `index` from the hold-`'` picker, enable brush mode, and close the picker.
    pub(super) fn select_brush_from_picker(&mut self, index: usize, cx: &mut Context<Self>) {
        let items = self.mark_menu_items();
        let Some(entry) = items.get(index) else {
            return;
        };
        let target = entry.target;
        if let Some(hold) = &mut self.interaction.focal_delete.key_hold {
            hold.picker_open = false;
            hold.committed = true;
            hold._hold_task = None;
        }
        self.select_mark_brush_target(target, true, cx);
    }

    /// Select brush at `index` from inside the mark-type editor modal without closing it.
    fn select_brush_in_editor(&mut self, index: usize, cx: &mut Context<Self>) {
        let items = self.mark_menu_items();
        let Some(entry) = items.get(index) else {
            return;
        };
        self.remember_active_mark_target(entry.target);
        cx.notify();
    }

    pub(super) fn open_mark_type_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_none() || self.has_strict_blocking_modal() {
            return;
        }
        self.close_non_strict_overlays(window, cx);
        let focus = cx.focus_handle();
        self.interaction.focal_delete.editor_modal = Some(MarkTypeEditorModal {
            focus: focus.clone(),
            editing: None,
        });
        focus.focus(window);
        cx.notify();
    }

    pub(in crate::editor) fn close_mark_type_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_modal = self.interaction.focal_delete.editor_modal.take().is_some();
        self.interaction.focal_delete.pending_starter_action = None;
        if had_modal {
            self.focus.focus(window);
            cx.notify();
        }
    }

    fn can_add_mark_type(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.project.mark_types().len() < MAX_MARK_TYPES)
    }

    pub(super) fn begin_add_mark_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.mark_menu_items();
        if !self.can_add_mark_type() {
            self.status = "mark type limit reached".into();
            cx.notify();
            return;
        }
        let color = next_unused_mark_color(&items);
        let input = cx.new(|cx| browser_input::mark_type_name(None, cx));
        let focus = input.read(cx).focus_handle().clone();
        if let Some(modal) = &mut self.interaction.focal_delete.editor_modal {
            modal.editing = Some(MarkTypeInlineEdit::Add { color, input });
        }
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn begin_edit_mark_type(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.mark_menu_items();
        let Some(entry) = items.get(index) else {
            return;
        };
        match entry.target {
            FocalMarkTarget::Existing(mark_type) => {
                self.open_rename_mark_type(mark_type, &entry.name, entry.color, window, cx);
            }
            FocalMarkTarget::Starter(starter_index) => {
                self.interaction.focal_delete.pending_starter_action =
                    Some(PendingStarterAction::Edit(starter_index));
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::SeedDefaultMarkTypes,
                )));
                cx.notify();
            }
        }
    }

    pub(super) fn open_rename_mark_type(
        &mut self,
        mark_type: MarkTypeId,
        name: &str,
        color: ElementColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| browser_input::mark_type_name(Some(name), cx));
        let focus = input.read(cx).focus_handle().clone();
        if let Some(modal) = &mut self.interaction.focal_delete.editor_modal {
            modal.editing = Some(MarkTypeInlineEdit::Rename {
                mark_type,
                color,
                input,
            });
        }
        focus.focus(window);
        cx.notify();
    }

    pub(super) fn delete_mark_type_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.mark_menu_items();
        let Some(entry) = items.get(index) else {
            return;
        };
        if let Some(modal) = &mut self.interaction.focal_delete.editor_modal
            && matches!(
                &modal.editing,
                Some(MarkTypeInlineEdit::Rename { mark_type, .. })
                    if FocalMarkTarget::Existing(*mark_type) == entry.target
            )
        {
            modal.editing = None;
            modal.focus.focus(window);
        }
        match entry.target {
            FocalMarkTarget::Existing(mark_type) => {
                if self.interaction.focal_delete.active_mark_type == Some(mark_type) {
                    self.interaction.focal_delete.active_mark_type = None;
                }
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::RemoveMarkType(mark_type),
                )));
            }
            FocalMarkTarget::Starter(starter_index) => {
                self.interaction.focal_delete.pending_starter_action =
                    Some(PendingStarterAction::Delete(starter_index));
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::SeedDefaultMarkTypes,
                )));
            }
        }
        cx.notify();
    }

    pub(super) fn set_editing_mark_color(&mut self, color: ElementColor, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.interaction.focal_delete.editor_modal else {
            return;
        };
        let Some(editing) = &mut modal.editing else {
            return;
        };
        match editing {
            MarkTypeInlineEdit::Add { color: current, .. }
            | MarkTypeInlineEdit::Rename { color: current, .. } => {
                *current = color;
            }
        }
        cx.notify();
    }

    pub(super) fn cancel_mark_type_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = &mut self.interaction.focal_delete.editor_modal {
            modal.editing = None;
            modal.focus.focus(window);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(super) fn commit_mark_type_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.interaction.focal_delete.editor_modal else {
            return;
        };
        let Some(editing) = modal.editing.take() else {
            return;
        };
        match editing {
            MarkTypeInlineEdit::Add { color, input } => {
                let raw = input.read(cx).text().trim().to_owned();
                if raw.is_empty() {
                    modal.editing = Some(MarkTypeInlineEdit::Add { color, input });
                    self.status = "enter a mark type name".into();
                    cx.notify();
                    return;
                }
                let already_seeded = self
                    .state
                    .as_ref()
                    .is_some_and(|s| !s.project.mark_types().is_empty());
                if !already_seeded {
                    // Preserve starter types when adding the first custom mark type.
                    self.interaction.focal_delete.pending_starter_action =
                        Some(PendingStarterAction::Add { name: raw, color });
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::SeedDefaultMarkTypes,
                    )));
                } else {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::AddMarkType { name: raw, color },
                    )));
                }
            }
            MarkTypeInlineEdit::Rename {
                mark_type,
                color,
                input,
            } => {
                let raw = input.read(cx).text().trim().to_owned();
                if raw.is_empty() {
                    modal.editing = Some(MarkTypeInlineEdit::Rename {
                        mark_type,
                        color,
                        input,
                    });
                    self.status = "enter a mark type name".into();
                    cx.notify();
                    return;
                }
                self.enqueue(Request::Edit(Command::from(
                    hex_project::TrackCommand::UpdateMarkType {
                        mark_type,
                        name: raw,
                        color,
                    },
                )));
            }
        }
        if let Some(modal) = &self.interaction.focal_delete.editor_modal {
            modal.focus.focus(window);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
    }

    pub(in crate::editor) fn reconcile_focal_marks(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal) = &self.interaction.focal_delete.editor_modal
            && let Some(editing) = &modal.editing
        {
            match editing {
                MarkTypeInlineEdit::Add { input, .. }
                | MarkTypeInlineEdit::Rename { input, .. } => {
                    browser_input::restyle(input, cx);
                }
            }
        }

        let Some(state) = self.state.as_ref() else {
            return;
        };
        let types = state.project.mark_types();
        if let Some(starter_index) = self.interaction.focal_delete.pending_active_starter
            && !types.is_empty()
        {
            self.interaction.focal_delete.active_mark_type =
                types.get(starter_index).map(|mt| mt.id());
            self.interaction.focal_delete.pending_active_starter = None;
        }
        if let Some(active) = self.interaction.focal_delete.active_mark_type
            && state.project.mark_type(active).is_none()
        {
            self.interaction.focal_delete.active_mark_type = types.first().map(|mt| mt.id());
        }
        if !types.is_empty()
            && let Some(action) = self.interaction.focal_delete.pending_starter_action.take()
        {
            match action {
                PendingStarterAction::Edit(index) => {
                    if let Some(mt) = types.get(index) {
                        let id = mt.id();
                        let name = mt.name().to_owned();
                        let color = mt.color();
                        self.open_rename_mark_type(id, &name, color, window, cx);
                    }
                }
                PendingStarterAction::Delete(index) => {
                    if let Some(mt) = types.get(index) {
                        let id = mt.id();
                        self.enqueue(Request::Edit(Command::from(
                            hex_project::TrackCommand::RemoveMarkType(id),
                        )));
                    }
                }
                PendingStarterAction::Add { name, color } => {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::AddMarkType { name, color },
                    )));
                }
            }
        }
        let count = self.mark_menu_items().len();
        if let Some(hold) = &mut self.interaction.focal_delete.key_hold {
            if count == 0 {
                hold.highlighted = 0;
            } else if hold.highlighted >= count {
                hold.highlighted = count - 1;
            }
        }
    }

    fn clamped_picker_origin(
        anchor: Point<Pixels>,
        item_count: usize,
        window: &Window,
    ) -> (f32, f32) {
        let viewport = window.viewport_size();
        let win_w = f32::from(viewport.width);
        let win_h = f32::from(viewport.height);
        let est_h = 56.0 + item_count as f32 * 26.0;
        let raw_x = f32::from(anchor.x) + CURSOR_OFFSET;
        let raw_y = f32::from(anchor.y) + CURSOR_OFFSET;
        let max_x = (win_w - PICKER_WIDTH - EDGE_MARGIN).max(EDGE_MARGIN);
        let max_y = (win_h - est_h - BOTTOM_MARGIN).max(TOP_MARGIN);
        (
            raw_x.clamp(EDGE_MARGIN, max_x),
            raw_y.clamp(TOP_MARGIN, max_y),
        )
    }
}
