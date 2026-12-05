//! Floating hold-`'` brush selector and centered right-click mark-type editor modal.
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
        if !types.is_empty() {
            return types
                .iter()
                .map(|mt| MarkMenuEntry {
                    target: FocalMarkTarget::Existing(mt.id()),
                    name: mt.name().to_owned(),
                    color: mt.color(),
                })
                .collect();
        }
        hex_project::DEFAULT_MARK_TYPES
            .iter()
            .enumerate()
            .map(|(index, &(name, color))| MarkMenuEntry {
                target: FocalMarkTarget::Starter(index),
                name: name.to_owned(),
                color,
            })
            .collect()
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
        if self.state.is_none() {
            return;
        }
        self.cancel_focal_transient();
        self.interaction.context_menu = None;
        self.interaction.focal_delete.editor_modal = Some(MarkTypeEditorModal { editing: None });
        self.focus.focus(window);
        cx.notify();
    }

    pub(super) fn close_mark_type_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_modal = self.interaction.focal_delete.editor_modal.take().is_some();
        self.interaction.focal_delete.pending_starter_action = None;
        if had_modal {
            self.focus.focus(window);
            cx.notify();
        }
    }

    pub(super) fn begin_add_mark_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.mark_menu_items();
        if items.len() >= MAX_MARK_TYPES {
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

    pub(super) fn delete_mark_type_at(&mut self, index: usize, cx: &mut Context<Self>) {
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
        }
        self.focus.focus(window);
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
        self.focus.focus(window);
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

    /// Lightweight floating brush selector shown while holding `'`.
    pub(in crate::editor) fn focal_mark_menu_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let hold = self
            .interaction
            .focal_delete
            .key_hold
            .as_ref()
            .filter(|hold| hold.picker_open)?;
        let items = self.mark_menu_items();
        let (left, top) = Self::clamped_picker_origin(hold.anchor, items.len(), window);
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
        let highlighted = hold.highlighted.min(items.len().saturating_sub(1));

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(4.0))
            .pb(px(4.0))
            .border_b_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.6))
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(muted))
                    .child(theme::text("mark brush")),
            );

        let mut rows = div().flex().flex_col().gap(px(2.0)).pt(px(4.0));
        for (index, entry) in items.iter().enumerate() {
            let accent = theme::element_colors(active_theme, entry.color).accent;
            let is_highlighted = index == highlighted;
            let row = div()
                .id(("mark-type-row", index))
                .debug_selector(move || format!("mark-type-row-{index}"))
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .when(is_highlighted, |el| {
                    el.bg(Hsla::from(rgb(accent)).alpha(0.22))
                        .border_l_2()
                        .border_color(rgb(accent))
                })
                .when(!is_highlighted, |el| {
                    el.border_l_2().border_color(gpui::transparent_black())
                })
                .on_mouse_move(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    view.highlight_mark_menu_index(index, cx);
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.select_brush_from_picker(index, cx);
                    }),
                )
                .child(
                    div()
                        .w(px(9.0))
                        .h(px(9.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(accent)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_xs()
                        .text_color(rgb(text_color))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(theme::text(&entry.name)),
                )
                .when(is_highlighted, |el| {
                    el.child(
                        div()
                            .debug_selector(move || format!("mark-type-row-active-{index}"))
                            .w(px(0.0))
                            .h(px(0.0)),
                    )
                });
            rows = rows.children([row]);
        }

        let footer_hint = div()
            .mt(px(4.0))
            .pt(px(4.0))
            .border_t_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.4))
            .text_size(px(9.0))
            .text_color(rgb(muted))
            .child(theme::text("↑/↓ or hover · release ' to select"));

        Some(
            div()
                .id("focal-mark-menu")
                .debug_selector(|| "focal-mark-menu".into())
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(PICKER_WIDTH))
                .p(px(6.0))
                .rounded(px(6.0))
                .bg(rgb(surface))
                .border_1()
                .border_color(rgb(border))
                .shadow_md()
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .children([header, rows, footer_hint])
                .into_any_element(),
        )
    }

    /// Centered modal for adding, renaming, recoloring, and deleting mark types
    /// (opened by right-clicking the toolbar `'` button).
    pub(in crate::editor) fn focal_mark_editor_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let modal = self.interaction.focal_delete.editor_modal.as_ref()?;
        let items = self.mark_menu_items();
        let active_index = self.active_mark_menu_index(&items);
        let active_theme = theme::ActiveTheme::get(cx);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
        let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
        let can_add = items.len() < MAX_MARK_TYPES && modal.editing.is_none();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .pb(px(6.0))
            .border_b_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.6))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(text_color))
                    .child(theme::text("track mark types")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(can_add, |el| {
                        el.child(
                            div()
                                .id("mark-type-add-button")
                                .debug_selector(|| "mark-type-add-button".into())
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(text_color))
                                .border_1()
                                .border_color(Hsla::from(rgb(border)).alpha(0.75))
                                .hover(|s| s.bg(Hsla::from(rgb(border)).alpha(0.45)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.begin_add_mark_type(window, cx);
                                    }),
                                )
                                .child(theme::text("+ add")),
                        )
                    })
                    .child(
                        div()
                            .id("mark-type-editor-close")
                            .debug_selector(|| "mark-type-editor-close".into())
                            .cursor_pointer()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .text_xs()
                            .text_color(rgb(muted))
                            .hover(|s| s.text_color(rgb(text_color)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.close_mark_type_editor(window, cx);
                                }),
                            )
                            .child(theme::text("×")),
                    ),
            );

        let mut rows = div()
            .id("mark-type-editor-rows")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pt(px(6.0))
            .max_h(px(280.0))
            .overflow_y_scroll();
        for (index, entry) in items.iter().enumerate() {
            let accent = theme::element_colors(active_theme, entry.color).accent;
            let is_active = index == active_index;
            let row = div()
                .id(("mark-type-editor-row", index))
                .debug_selector(move || format!("mark-type-editor-row-{index}"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .when(is_active, |el| {
                    el.bg(Hsla::from(rgb(accent)).alpha(0.18))
                        .border_l_2()
                        .border_color(rgb(accent))
                })
                .when(!is_active, |el| {
                    el.border_l_2()
                        .border_color(gpui::transparent_black())
                        .hover(|s| s.bg(Hsla::from(rgb(border)).alpha(0.25)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.select_brush_in_editor(index, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(rgb(accent)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_xs()
                                .text_color(rgb(text_color))
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(theme::text(&entry.name)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(3.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id(("mark-type-edit", index))
                                .debug_selector(move || format!("mark-type-edit-{index}"))
                                .cursor_pointer()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(muted))
                                .hover(|s| {
                                    s.text_color(rgb(text_color))
                                        .bg(Hsla::from(rgb(border)).alpha(0.45))
                                })
                                .tooltip(|_, cx| {
                                    cx.new(|_| MiniTooltip {
                                        kind: crate::tooltips::Kind::Identification,
                                        description: theme::text("edit mark type"),
                                    })
                                    .into()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.begin_edit_mark_type(index, window, cx);
                                    }),
                                )
                                .child(theme::text("edit")),
                        )
                        .child(
                            div()
                                .id(("mark-type-delete", index))
                                .debug_selector(move || format!("mark-type-delete-{index}"))
                                .cursor_pointer()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(muted))
                                .hover(|s| {
                                    s.text_color(rgb(text_color))
                                        .bg(Hsla::from(rgb(border)).alpha(0.45))
                                })
                                .tooltip(|_, cx| {
                                    cx.new(|_| MiniTooltip {
                                        kind: crate::tooltips::Kind::Identification,
                                        description: theme::text("delete mark type"),
                                    })
                                    .into()
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, _, cx| {
                                        cx.stop_propagation();
                                        view.delete_mark_type_at(index, cx);
                                    }),
                                )
                                .child(theme::text("×")),
                        ),
                );
            rows = rows.children([row]);
        }

        let editor_panel = modal.editing.as_ref().map(|editing| {
            let (title, selected_color, input) = match editing {
                MarkTypeInlineEdit::Add { color, input } => ("new mark type", *color, input),
                MarkTypeInlineEdit::Rename { color, input, .. } => {
                    ("edit mark type", *color, input)
                }
            };
            let mut swatches = div().flex().items_center().gap(px(5.0)).py(px(2.0));
            for (swatch_index, color) in ElementColor::TRACK_CHOICES.into_iter().enumerate() {
                let swatch_rgb = theme::element_colors(active_theme, color).accent;
                let selected = color == selected_color;
                let swatch_key = color.key();
                let swatch = div()
                    .id(("mark-type-swatch", swatch_index))
                    .debug_selector(move || format!("mark-type-swatch-{swatch_key}"))
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(rgb(swatch_rgb))
                    .when(selected, |el| el.border_2().border_color(rgb(text_color)))
                    .when(!selected, |el| {
                        el.border_1()
                            .border_color(Hsla::from(rgb(border)).alpha(0.6))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.set_editing_mark_color(color, cx);
                        }),
                    );
                swatches = swatches.children([swatch]);
            }

            div()
                .debug_selector(|| "mark-type-inline-editor".into())
                .mt(px(8.0))
                .pt(px(8.0))
                .border_t_1()
                .border_color(Hsla::from(rgb(border)).alpha(0.6))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(rgb(muted))
                        .child(theme::text(title)),
                )
                .child(
                    div()
                        .h(px(24.0))
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Background,
                        )))
                        .border_1()
                        .border_color(rgb(border))
                        .flex()
                        .items_center()
                        .children([input.clone()]),
                )
                .children([swatches])
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("mark-type-edit-cancel")
                                .debug_selector(|| "mark-type-edit-cancel".into())
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .text_xs()
                                .text_color(rgb(muted))
                                .hover(|s| s.text_color(rgb(text_color)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.cancel_mark_type_edit(window, cx);
                                    }),
                                )
                                .child(theme::text("cancel")),
                        )
                        .child(
                            div()
                                .id("mark-type-edit-save")
                                .debug_selector(|| "mark-type-edit-save".into())
                                .cursor_pointer()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(3.0))
                                .bg(rgb(
                                    theme::element_colors(active_theme, selected_color).accent
                                ))
                                .text_xs()
                                .text_color(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::Background,
                                )))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.commit_mark_type_edit(window, cx);
                                    }),
                                )
                                .child(theme::text("save")),
                        ),
                )
        });

        let footer_hint = div()
            .mt(px(8.0))
            .pt(px(6.0))
            .border_t_1()
            .border_color(Hsla::from(rgb(border)).alpha(0.4))
            .text_size(px(9.0))
            .text_color(rgb(muted))
            .child(theme::text(
                "tap ' brush mode · hold ' select brush · esc close",
            ));

        let card = div()
            .id("mark-type-editor-modal")
            .debug_selector(|| "mark-type-editor-modal".into())
            .w(px(EDITOR_WIDTH))
            .p(px(10.0))
            .rounded(px(6.0))
            .bg(rgb(surface))
            .border_1()
            .border_color(rgb(border))
            .shadow_md()
            .flex()
            .flex_col()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .child(header)
            .child(rows)
            .children(editor_panel)
            .child(footer_hint);

        Some(
            div()
                .id("mark-type-editor-backdrop")
                .debug_selector(|| "mark-type-editor-backdrop".into())
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::modal_backdrop(active_theme))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_mark_type_editor(window, cx);
                    }),
                )
                .child(card)
                .into_any_element(),
        )
    }
}
