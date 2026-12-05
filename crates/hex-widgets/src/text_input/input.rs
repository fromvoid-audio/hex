//! Keyboard actions, pointer selection, clipboard, and platform UTF-16 IME for [`TextInput`].
use super::*;
use crate::text_grapheme;
use gpui::{
    Bounds, ClipboardItem, Context, CursorStyle, EntityInputHandler, MouseButton, MouseDownEvent,
    Pixels, Point, UTF16Selection, Window, point,
};
use std::ops::Range;

#[derive(Clone, Copy)]
pub(super) struct MouseSelection {
    anchor: usize,
    origin: Point<Pixels>,
    dragging: bool,
}

impl TextInput {
    fn bump_caret_and_clear_mouse(&mut self) {
        self.caret_activity = self.caret_activity.wrapping_add(1);
        self.mouse_selection = None;
        self.text_click.clear();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.bump_caret_and_clear_mouse();
        self.edit.select_to(offset);
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.bump_caret_and_clear_mouse();
        self.edit.move_to(offset);
        cx.notify();
    }

    fn replace(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_text_in_range(None, text, window, cx);
    }

    pub(super) fn backspace(&mut self, _: &TextBackspace, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.mouse_selection = None;
        self.text_click.clear();
        if self.edit.backspace(self.edit_policy()).is_ok() {
            cx.emit(TextInputChanged);
            cx.notify();
        }
    }

    pub(super) fn delete(&mut self, _: &TextDelete, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.mouse_selection = None;
        self.text_click.clear();
        if self.edit.delete(self.edit_policy()).is_ok() {
            cx.emit(TextInputChanged);
            cx.notify();
        }
    }

    pub(super) fn left(&mut self, _: &TextLeft, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.left();
        cx.notify();
    }

    pub(super) fn right(&mut self, _: &TextRight, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.right();
        cx.notify();
    }

    pub(super) fn select_left(
        &mut self,
        _: &TextSelectLeft,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.select_left();
        cx.notify();
    }

    pub(super) fn select_right(
        &mut self,
        _: &TextSelectRight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.select_right();
        cx.notify();
    }

    pub(super) fn select_all(&mut self, _: &TextSelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.mouse_selection = None;
        self.text_click.clear();
        self.edit.select_all();
        cx.notify();
    }

    pub(super) fn home(&mut self, _: &TextHome, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.home();
        cx.notify();
    }

    pub(super) fn end(&mut self, _: &TextEnd, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        self.bump_caret_and_clear_mouse();
        self.edit.end();
        cx.notify();
    }

    pub(super) fn paste(&mut self, _: &TextPaste, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace(&text, window, cx);
        }
    }

    pub(super) fn copy(&mut self, _: &TextCopy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        if let Some(text) = self.edit.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    pub(super) fn cut(&mut self, _: &TextCut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        if let Some(text) = self.edit.selected_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            self.replace("", window, cx);
        }
    }

    pub(super) fn index_for_point(&self, point: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_layout.as_ref()) else {
            return 0;
        };
        if point.y < bounds.top() {
            return 0;
        }
        if point.y > bounds.bottom() {
            return self.edit.len();
        }
        let index = line.closest_index_for_x(point.x - self.last_origin_x.unwrap_or(bounds.left()));
        let index = self
            .config
            .style
            .text_case
            .source_offset(self.edit.text(), index);
        text_grapheme::hit(self.edit.text(), index)
    }

    pub(super) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::IBeam,
            move |event, window, cx| {
                let _ = owner.update(cx, |input, cx| {
                    if let Some(event) = event.downcast_ref::<gpui::MouseMoveEvent>() {
                        input.mouse_move(event, window, cx);
                    } else if let Some(event) = event.downcast_ref::<gpui::MouseUpEvent>()
                        && event.button == MouseButton::Left
                        && input.mouse_selection.take().is_some()
                    {
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |input, cx| input.cancel_mouse_selection(cx));
            },
            cx,
        ) {
            return;
        }
        let focused = self.focus.is_focused(window);
        let mut gesture = self.text_click;
        if !focused || event.modifiers.shift {
            gesture.clear();
        }
        let toggle = (!event.modifiers.shift)
            .then(|| {
                gesture
                    .selection_for_down(event.click_count, focused && self.edit.is_all_selected())
            })
            .flatten();
        let offset = self.index_for_point(event.position);
        let anchor = if event.modifiers.shift && focused {
            self.edit.anchor()
        } else {
            offset
        };
        self.unmark_text(window, cx);
        if !self.preserve_source && !focused {
            self.focus_and_select_all(window, cx);
        } else if let Some(all) = toggle {
            if all {
                self.select_all(&TextSelectAll, window, cx);
            } else {
                self.move_to(offset, cx);
            }
        } else if event.modifiers.shift {
            self.select_to(offset, cx);
        } else {
            self.move_to(offset, cx);
        }
        self.text_click = gesture;
        self.focus.focus(window);
        self.mouse_selection = Some(MouseSelection {
            anchor,
            origin: event.position,
            dragging: false,
        });
        // A stationary press still needs a held witness in cached paint.
        cx.notify();
        // The field owns this click; its browser parent owns non-text clicks.
        cx.stop_propagation();
    }

    fn cancel_mouse_selection(&mut self, cx: &mut Context<Self>) {
        if self.mouse_selection.take().is_some() {
            self.text_click.clear();
            cx.notify();
        }
    }

    fn mouse_move(
        &mut self,
        event: &gpui::MouseMoveEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        let Some(selection) = self.mouse_selection else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) || !self.focus.is_focused(window) {
            self.cancel_mouse_selection(cx);
            return;
        }
        // A focus click stays Select All through ordinary pointer jitter. A
        // deliberate held drag selects from its down-point, even outside bounds.
        if !selection.dragging
            && f32::from(event.position.x - selection.origin.x).abs() < 2.0
            && f32::from(event.position.y - selection.origin.y).abs() < 2.0
        {
            return;
        }
        self.text_click.clear();
        if let Some(selection) = self.mouse_selection.as_mut() {
            selection.dragging = true;
        }
        let offset = self.index_for_point(event.position);
        if self
            .edit
            .set_selection_from_anchor(selection.anchor, offset)
        {
            cx.notify();
        }
        cx.stop_propagation();
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (actual_utf16, text) = self.edit.text_for_range(range);
        actual.replace(actual_utf16);
        text
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(self.edit.selected_utf16_range())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.edit.marked_utf16_range()
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.edit.unmark_text();
        self.text_click.clear();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        let policy = self.edit_policy();
        if text.len() > policy.max_bytes || range.as_ref().is_some_and(|r| r.start > r.end) {
            return;
        }
        self.mouse_selection = None;
        self.text_click.clear();
        if self.edit.replace_text_in_range(range, text, policy).is_ok() {
            cx.emit(TextInputChanged);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        let policy = self.edit_policy();
        if text.len() > policy.max_bytes
            || range.as_ref().is_some_and(|r| r.start > r.end)
            || selected.as_ref().is_some_and(|r| r.start > r.end)
            || text.contains(['\n', '\r'])
        {
            return;
        }
        self.mouse_selection = None;
        self.text_click.clear();
        if self
            .edit
            .replace_and_mark_text_in_range(range, text, selected, policy)
            .is_ok()
        {
            cx.emit(TextInputChanged);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let origin_x = self.last_origin_x.unwrap_or(bounds.left());
        let range = self.edit.byte_range_for_utf16(range);
        Some(Bounds::from_corners(
            point(
                origin_x
                    + line.x_for_index(
                        self.config
                            .style
                            .text_case
                            .display_offset(self.edit.text(), range.start),
                    ),
                bounds.top(),
            ),
            point(
                origin_x
                    + line.x_for_index(
                        self.config
                            .style
                            .text_case
                            .display_offset(self.edit.text(), range.end),
                    ),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let origin_x = self.last_origin_x.unwrap_or(bounds.left());
        let index = self.last_layout.as_ref()?.index_for_x(point.x - origin_x)?;
        let source = self
            .config
            .style
            .text_case
            .source_offset(self.edit.text(), index);
        Some(self.edit.utf16_offset_for_byte(source))
    }
}
