//! Floating mark-type picker modal (`'` hold-to-select + pinned inline CRUD).
use super::{FocalKeyState, MarkMenuEntry, MarkTypeInlineEdit, PendingStarterAction};
use crate::editor::{EditorView, browser_input, transport::MiniTooltip};
use crate::theme;
use gpui::{
    AnyElement, Context, Hsla, MouseButton, Pixels, Point, Window, div, prelude::*, px, rgb,
};
use hex_project::{Command, ElementColor, FocalMarkTarget, MAX_MARK_TYPES, MarkTypeId};
use hex_session::service::Request;

const MENU_WIDTH: f32 = 236.0;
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
        if let Some(active) = self.focal_delete.active_mark_type
            && let Some(index) = items
                .iter()
                .position(|entry| entry.target == FocalMarkTarget::Existing(active))
        {
            return index;
        }
        0
    }

    pub(super) fn highlight_mark_menu_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.focal_delete.menu else {
            return;
        };
        if menu.highlighted != index {
            menu.highlighted = index;
            cx.notify();
        }
    }

    pub(super) fn step_mark_menu_highlight(&mut self, delta: isize) -> bool {
        let count = self.mark_menu_items().len();
        if count == 0 {
            return false;
        }
        let Some(menu) = &mut self.focal_delete.menu else {
            return false;
        };
        let current = menu.highlighted.min(count.saturating_sub(1));
        menu.highlighted = if delta < 0 {
            if current == 0 { count - 1 } else { current - 1 }
        } else {
            (current + 1) % count
        };
        true
    }

    pub(super) fn apply_mark_menu_index(
        &mut self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.mark_menu_items();
        let Some(entry) = items.get(index) else {
            return;
        };
        let target = entry.target;
        self.focal_delete.menu = None;
        self.focal_delete.hovered = None;
        if self.focal_delete.key == FocalKeyState::Held {
            self.focal_delete.key = FocalKeyState::Used;
        }
        self.toggle_focal_point_with(target, window, cx);
        cx.notify();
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
        if let Some(menu) = &mut self.focal_delete.menu {
            menu.pinned = true;
            menu.editing = Some(MarkTypeInlineEdit::Add { color, input });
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
                if let Some(menu) = &mut self.focal_delete.menu {
                    menu.pinned = true;
                }
                self.focal_delete.pending_starter_action =
                    Some(PendingStarterAction::Edit(starter_index));
                self.enqueue(Request::Edit(Command::SeedDefaultMarkTypes));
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
        if let Some(menu) = &mut self.focal_delete.menu {
            menu.pinned = true;
            menu.editing = Some(MarkTypeInlineEdit::Rename {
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
        if let Some(menu) = &mut self.focal_delete.menu {
            menu.pinned = true;
            if matches!(
                &menu.editing,
                Some(MarkTypeInlineEdit::Rename { mark_type, .. })
                    if FocalMarkTarget::Existing(*mark_type) == entry.target
            ) {
                menu.editing = None;
            }
        }
        match entry.target {
            FocalMarkTarget::Existing(mark_type) => {
                if self.focal_delete.active_mark_type == Some(mark_type) {
                    self.focal_delete.active_mark_type = None;
                }
                self.enqueue(Request::Edit(Command::RemoveMarkType(mark_type)));
            }
            FocalMarkTarget::Starter(starter_index) => {
                self.focal_delete.pending_starter_action =
                    Some(PendingStarterAction::Delete(starter_index));
                self.enqueue(Request::Edit(Command::SeedDefaultMarkTypes));
            }
        }
        cx.notify();
    }

    pub(super) fn set_editing_mark_color(&mut self, color: ElementColor, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.focal_delete.menu else {
            return;
        };
        let Some(editing) = &mut menu.editing else {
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
        if let Some(menu) = &mut self.focal_delete.menu {
            menu.editing = None;
        }
        self.focus.focus(window);
        cx.notify();
    }

    pub(super) fn commit_mark_type_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.focal_delete.menu else {
            return;
        };
        let Some(editing) = menu.editing.take() else {
            return;
        };
        match editing {
            MarkTypeInlineEdit::Add { color, input } => {
                let raw = input.read(cx).text().trim().to_owned();
                if raw.is_empty() {
                    menu.editing = Some(MarkTypeInlineEdit::Add { color, input });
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
                    self.focal_delete.pending_starter_action =
                        Some(PendingStarterAction::Add { name: raw, color });
                    self.enqueue(Request::Edit(Command::SeedDefaultMarkTypes));
                } else {
                    self.enqueue(Request::Edit(Command::AddMarkType { name: raw, color }));
                }
            }
            MarkTypeInlineEdit::Rename {
                mark_type,
                color,
                input,
            } => {
                let raw = input.read(cx).text().trim().to_owned();
                if raw.is_empty() {
                    menu.editing = Some(MarkTypeInlineEdit::Rename {
                        mark_type,
                        color,
                        input,
                    });
                    self.status = "enter a mark type name".into();
                    cx.notify();
                    return;
                }
                self.enqueue(Request::Edit(Command::UpdateMarkType {
                    mark_type,
                    name: raw,
                    color,
                }));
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
        if let Some(menu) = &self.focal_delete.menu
            && let Some(editing) = &menu.editing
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
        if let Some(starter_index) = self.focal_delete.pending_active_starter
            && !types.is_empty()
        {
            self.focal_delete.active_mark_type = types.get(starter_index).map(|mt| mt.id());
            self.focal_delete.pending_active_starter = None;
        }
        if let Some(active) = self.focal_delete.active_mark_type
            && state.project.mark_type(active).is_none()
        {
            self.focal_delete.active_mark_type = types.first().map(|mt| mt.id());
        }
        if !types.is_empty()
            && let Some(action) = self.focal_delete.pending_starter_action.take()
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
                        self.enqueue(Request::Edit(Command::RemoveMarkType(id)));
                    }
                }
                PendingStarterAction::Add { name, color } => {
                    self.enqueue(Request::Edit(Command::AddMarkType { name, color }));
                }
            }
        }
        let count = self.mark_menu_items().len();
        if let Some(menu) = &mut self.focal_delete.menu {
            if count == 0 {
                menu.highlighted = 0;
            } else if menu.highlighted >= count {
                menu.highlighted = count - 1;
            }
        }
    }

    fn clamped_menu_origin(
        anchor: Point<Pixels>,
        item_count: usize,
        editing: bool,
        window: &Window,
    ) -> (f32, f32) {
        let viewport = window.viewport_size();
        let win_w = f32::from(viewport.width);
        let win_h = f32::from(viewport.height);
        let est_h = 56.0 + item_count as f32 * 26.0 + if editing { 94.0 } else { 0.0 };
        let raw_x = f32::from(anchor.x) + CURSOR_OFFSET;
        let raw_y = f32::from(anchor.y) + CURSOR_OFFSET;
        let max_x = (win_w - MENU_WIDTH - EDGE_MARGIN).max(EDGE_MARGIN);
        let max_y = (win_h - est_h - BOTTOM_MARGIN).max(TOP_MARGIN);
        (
            raw_x.clamp(EDGE_MARGIN, max_x),
            raw_y.clamp(TOP_MARGIN, max_y),
        )
    }

    /// Floating mark-type dropdown modal (shown while holding `'` or while pinned for editing).
    pub(in crate::editor) fn focal_mark_menu_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.focal_delete.menu.as_ref()?;
        let items = self.mark_menu_items();
        let (left, top) =
            Self::clamped_menu_origin(menu.anchor, items.len(), menu.editing.is_some(), window);
        let surface = theme::color(theme::PaletteRole::Surface);
        let border = theme::color(theme::PaletteRole::Border);
        let text_color = theme::color(theme::PaletteRole::Text);
        let muted = theme::color(theme::PaletteRole::Muted);
        let highlighted = menu.highlighted.min(items.len().saturating_sub(1));
        let pinned = menu.pinned;
        let can_add = items.len() < MAX_MARK_TYPES && menu.editing.is_none();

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
                    .child(theme::text("track marks")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(can_add, |el| {
                        el.child(
                            div()
                                .id("mark-type-add-button")
                                .debug_selector(|| "mark-type-add-button".into())
                                .cursor_pointer()
                                .px(px(4.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(text_color))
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
                    .when(pinned, |el| {
                        el.child(
                            div()
                                .id("mark-type-menu-close")
                                .debug_selector(|| "mark-type-menu-close".into())
                                .cursor_pointer()
                                .px(px(4.0))
                                .py(px(1.0))
                                .rounded(px(3.0))
                                .text_size(px(10.0))
                                .text_color(rgb(muted))
                                .hover(|s| s.text_color(rgb(text_color)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.cancel_focal_delete();
                                        view.focus.focus(window);
                                        cx.notify();
                                    }),
                                )
                                .child(theme::text("×")),
                        )
                    }),
            );

        let mut rows = div().flex().flex_col().gap(px(2.0)).pt(px(4.0));
        for (index, entry) in items.iter().enumerate() {
            let accent = theme::element_colors(entry.color).accent;
            let is_highlighted = index == highlighted;
            let row = div()
                .id(("mark-type-row", index))
                .debug_selector(move || format!("mark-type-row-{index}"))
                .flex()
                .items_center()
                .justify_between()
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
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.apply_mark_menu_index(index, window, cx);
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
                        ),
                )
                .when(is_highlighted, |el| {
                    el.child(
                        div()
                            .debug_selector(move || format!("mark-type-row-active-{index}"))
                            .w(px(0.0))
                            .h(px(0.0)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .flex_shrink_0()
                        .child(
                            div()
                                .id(("mark-type-edit", index))
                                .debug_selector(move || format!("mark-type-edit-{index}"))
                                .cursor_pointer()
                                .px(px(4.0))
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
                                .px(px(4.0))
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

        let editor_panel = menu.editing.as_ref().map(|editing| {
            let (title, selected_color, input) = match editing {
                MarkTypeInlineEdit::Add { color, input } => ("new mark type", *color, input),
                MarkTypeInlineEdit::Rename { color, input, .. } => {
                    ("edit mark type", *color, input)
                }
            };
            let mut swatches = div().flex().items_center().gap(px(5.0)).py(px(2.0));
            for (swatch_index, color) in ElementColor::TRACK_CHOICES.into_iter().enumerate() {
                let swatch_rgb = theme::element_colors(color).accent;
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
                .mt(px(6.0))
                .pt(px(6.0))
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
                        .bg(rgb(theme::color(theme::PaletteRole::Background)))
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
                                .bg(rgb(theme::element_colors(selected_color).accent))
                                .text_xs()
                                .text_color(rgb(theme::color(theme::PaletteRole::Background)))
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

        let footer_hint = (!pinned).then(|| {
            div()
                .mt(px(4.0))
                .pt(px(4.0))
                .border_t_1()
                .border_color(Hsla::from(rgb(border)).alpha(0.4))
                .text_size(px(9.0))
                .text_color(rgb(muted))
                .child(theme::text("↑/↓ or hover · release ' to mark"))
        });

        let card = div()
            .id("focal-mark-menu")
            .debug_selector(|| "focal-mark-menu".into())
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(MENU_WIDTH))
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
            .children([header, rows])
            .children(editor_panel)
            .children(footer_hint);

        if pinned {
            Some(
                div()
                    .id("focal-mark-menu-backdrop")
                    .debug_selector(|| "focal-mark-menu-backdrop".into())
                    .absolute()
                    .inset_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            view.cancel_focal_delete();
                            view.focus.focus(window);
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|view, _, window, cx| {
                            cx.stop_propagation();
                            view.cancel_focal_delete();
                            view.focus.focus(window);
                            cx.notify();
                        }),
                    )
                    .children([card])
                    .into_any_element(),
            )
        } else {
            Some(card.into_any_element())
        }
    }
}
