//! Inline text drafting, cursor/selection motion, clipboard, and commit/cancel for `NumericControl`.
use super::*;
use crate::text_grapheme;

impl NumericControl {
    /// Return to the value readout with no draft selection or IME composition.
    pub(super) fn end_text_edit(&mut self) {
        self.editing.0.set(false);
        self.text_modified = false;
        self.invalid_text = false;
        self.edit.reset_selection();
    }

    pub(super) fn text_index_for_point(&self, at: Point<Pixels>) -> usize {
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_layout.as_ref()) else {
            return 0;
        };
        if at.y < bounds.top() {
            return 0;
        }
        if at.y > bounds.bottom() {
            return self.edit.len();
        }
        let shaped = line.closest_index_for_x(at.x - self.last_origin_x.unwrap_or(bounds.left()));
        let offset = self
            .value_text_case()
            .source_offset(self.edit.text(), shaped);
        text_grapheme::hit(self.edit.text(), offset)
    }

    pub(super) fn enter(&mut self, _: &NumericEnter, _: &mut Window, cx: &mut Context<Self>) {
        self.text_mouse = None;
        self.text_click.clear();
        cx.stop_propagation();
        if !self.editing.is_editing() || self.edit.marked().is_some() {
            return;
        }
        if self.deferred_text {
            if self.text_modified {
                self.request_deferred_text(cx);
            } else {
                self.end_text_edit();
                cx.notify();
            }
            return;
        }
        match self.finalized_text_value() {
            Ok(value) => {
                let old = self.value;
                if old != value {
                    cx.emit(NumericControlEvent {
                        phase: NumericEventPhase::Begin,
                        value: old,
                        gesture: None,
                    });
                    self.value = value;
                    self.draft = value;
                    cx.emit(NumericControlEvent {
                        phase: NumericEventPhase::Change,
                        value,
                        gesture: None,
                    });
                    cx.emit(NumericControlEvent {
                        phase: NumericEventPhase::Commit,
                        value,
                        gesture: None,
                    });
                } else if self.commit_unchanged_text && self.text_modified {
                    cx.emit(NumericControlEvent {
                        phase: NumericEventPhase::Commit,
                        value,
                        gesture: None,
                    });
                }
                self.edit
                    .set_plain_text(self.spec.format(value).unwrap_or_default());
                self.end_text_edit();
                cx.notify();
            }
            Err(_) => {
                self.invalid_text = true;
                cx.notify();
            }
        }
    }

    /// Commit a typed value or finish an active pointer gesture before its
    /// owner hides or removes the control. Provisional IME text and invalid
    /// drafts stay editable so the owner can refuse that lifecycle change.
    pub fn finish_edit(&mut self, cx: &mut Context<Self>) -> Result<(), NumericError> {
        self.finish_wheel(false, cx);
        self.text_mouse = None;
        self.text_click.clear();
        self.pending_busy_press = None;
        if let Some(press) = self.press.take() {
            if press.dragging {
                cx.emit(NumericControlEvent {
                    phase: NumericEventPhase::Commit,
                    value: self.draft,
                    gesture: self.active_gesture.clone(),
                });
            }
            self.active_gesture = None;
            cx.notify();
        }
        if !self.editing.is_editing() {
            return Ok(());
        }
        if self.edit.marked().is_some() {
            return Err(NumericError::InvalidText);
        }
        if self.deferred_text {
            if self.text_modified {
                self.request_deferred_text(cx);
                return Err(NumericError::InvalidText);
            }
            self.end_text_edit();
            cx.notify();
            return Ok(());
        }
        let value = match self.finalized_text_value() {
            Ok(value) => value,
            Err(error) => {
                self.invalid_text = true;
                cx.notify();
                return Err(error);
            }
        };
        let old = self.value;
        if old != value {
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Begin,
                value: old,
                gesture: None,
            });
            self.value = value;
            self.draft = value;
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Change,
                value,
                gesture: None,
            });
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Commit,
                value,
                gesture: None,
            });
        } else if self.commit_unchanged_text && self.text_modified {
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Commit,
                value,
                gesture: None,
            });
        }
        self.edit.set_plain_text(self.spec.format(value)?);
        self.end_text_edit();
        cx.notify();
        Ok(())
    }

    /// Validate and read a local draft without clearing it or emitting events.
    /// Owners use this phase to admit the canonical edit before finalizing UI
    /// state; a refused edit therefore remains available for correction/retry.
    pub fn prepare_finish_edit_for_owner(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<Option<NumericControlFinalValue>, NumericError> {
        if let Some(wheel) = &self.wheel {
            return Ok(Some(NumericControlFinalValue {
                explicit_edit: true,
                previous: wheel.previous,
                value: self.draft,
                gesture: self.active_gesture.clone(),
                formatted: self.spec.format(self.draft)?,
            }));
        }
        if let Some(press) = self.press {
            if press.dragging {
                return Ok(Some(NumericControlFinalValue {
                    explicit_edit: press.value_changed,
                    previous: press.start_value,
                    value: self.draft,
                    gesture: self.active_gesture.clone(),
                    formatted: self.spec.format(self.draft)?,
                }));
            }
            return Ok(Some(NumericControlFinalValue {
                explicit_edit: false,
                previous: self.value,
                value: self.value,
                gesture: None,
                formatted: self.spec.format(self.value)?,
            }));
        }
        if !self.editing.is_editing() {
            return Ok(None);
        }
        if self.edit.marked().is_some() {
            return Err(NumericError::InvalidText);
        }
        if self.deferred_text {
            if self.text_modified {
                return Err(NumericError::InvalidText);
            }
            return Ok(Some(NumericControlFinalValue {
                explicit_edit: false,
                previous: self.value,
                value: self.value,
                gesture: None,
                formatted: self.spec.format(self.value)?,
            }));
        }
        let value = match self.finalized_text_value() {
            Ok(value) => value,
            Err(error) => {
                self.invalid_text = true;
                cx.notify();
                return Err(error);
            }
        };
        let previous = self.value;
        let formatted = self.spec.format(value)?;
        Ok(Some(NumericControlFinalValue {
            explicit_edit: self.text_modified || previous != value,
            previous,
            value,
            gesture: None,
            formatted,
        }))
    }

    pub(super) fn finalized_text_value(&self) -> Result<f64, NumericError> {
        // A display codec may round the exact value. Focusing then leaving its
        // readout is not an edit; explicit input of that same text is an edit.
        if !self.text_modified && self.edit.text() == self.spec.format(self.value)? {
            Ok(self.value)
        } else {
            self.spec
                .parse_with_current(self.edit.text(), Some(self.value))
        }
    }

    /// Complete a previously prepared draft after its owner admitted the
    /// canonical change. This method emits no subscription events.
    pub fn accept_finish_edit_for_owner(
        &mut self,
        finalized: NumericControlFinalValue,
        cx: &mut Context<Self>,
    ) {
        self.text_mouse = None;
        self.text_click.clear();
        if self.wheel.take().is_some() {
            self.active_gesture = None;
            self.value = finalized.value;
            self.draft = finalized.value;
            self.edit.set_plain_text(finalized.formatted);
            cx.notify();
            return;
        }
        if let Some(press) = self.press.take() {
            if press.dragging {
                self.value = finalized.value;
                self.draft = finalized.value;
                self.edit.set_plain_text(finalized.formatted);
            }
            self.end_text_edit();
            self.active_gesture = None;
            cx.notify();
            return;
        }
        if !self.editing.is_editing() {
            return;
        }
        self.value = finalized.value;
        self.draft = finalized.value;
        self.edit.set_plain_text(finalized.formatted);
        self.end_text_edit();
        cx.notify();
    }

    pub(crate) fn finish_text_edit_on_blur(&mut self, cx: &mut Context<Self>) {
        if self.finish_edit(cx).is_err()
            && self.revert_invalid_on_blur
            && self.pending_text.is_none()
        {
            self.invalidate_pending_text();
            self.end_text_edit();
            self.edit
                .set_plain_text(self.spec.format(self.value).unwrap_or_default());
            cx.notify();
        }
    }

    pub(super) fn escape(&mut self, _: &NumericEscape, _: &mut Window, cx: &mut Context<Self>) {
        self.invalidate_pending_text();
        self.text_mouse = None;
        self.text_click.clear();
        if self.wheel.is_some() || self.press.is_some() || self.pending_busy_press.is_some() {
            self.cancel(cx);
        } else if self.editing.is_editing() {
            self.end_text_edit();
            self.edit
                .set_plain_text(self.spec.format(self.value).unwrap_or_default());
            cx.notify();
        } else {
            cx.propagate();
        }
    }

    pub(super) fn edit_left(&mut self, extend: bool, cx: &mut Context<Self>) {
        if self.editing.is_editing() {
            self.caret_activity = self.caret_activity.wrapping_add(1);
            self.invalidate_text_pointer_selection();
            if extend {
                self.edit.select_left();
            } else {
                self.edit.left();
            }
            cx.notify();
        } else {
            self.emit_step(-1.0, false, cx);
        }
    }

    pub(super) fn edit_right(&mut self, extend: bool, cx: &mut Context<Self>) {
        if self.editing.is_editing() {
            self.caret_activity = self.caret_activity.wrapping_add(1);
            self.invalidate_text_pointer_selection();
            if extend {
                self.edit.select_right();
            } else {
                self.edit.right();
            }
            cx.notify();
        } else {
            self.emit_step(1.0, false, cx);
        }
    }

    pub(super) fn select_all(
        &mut self,
        _: &NumericSelectAll,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.invalidate_text_pointer_selection();
        cx.stop_propagation();
        if self.editing.is_editing() {
            self.edit.select_all();
            cx.notify();
        }
    }

    pub(super) fn home(&mut self, _: &NumericHome, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_editing() {
            self.caret_activity = self.caret_activity.wrapping_add(1);
            self.invalidate_text_pointer_selection();
            self.edit.home();
            cx.notify();
        }
    }

    pub(super) fn end(&mut self, _: &NumericEnd, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_editing() {
            self.caret_activity = self.caret_activity.wrapping_add(1);
            self.invalidate_text_pointer_selection();
            self.edit.end();
            cx.notify();
        }
    }

    pub(super) fn backspace(
        &mut self,
        _: &NumericBackspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.editing.is_editing() {
            self.delete_backward(window, cx);
        }
    }

    pub(super) fn delete(
        &mut self,
        _: &NumericDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.editing.is_editing() {
            self.delete_forward(window, cx);
        }
    }

    pub(super) fn copy(&mut self, _: &NumericCopy, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_editing()
            && let Some(text) = self.edit.selected_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        }
    }

    pub(super) fn cut(&mut self, _: &NumericCut, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_editing()
            && let Some(text) = self.edit.selected_text()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    pub(super) fn paste(&mut self, _: &NumericPaste, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.editing.is_editing()
            && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
        {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    pub(crate) fn value_string(&self) -> String {
        if self.editing.is_editing() {
            if self.deferred_text {
                self.edit.text().to_owned()
            } else {
                self.style.text_case.present(self.edit.text())
            }
        } else if let Some((value, text)) = &self.external_display
            && *value == self.draft
        {
            text.clone()
        } else {
            self.style
                .text_case
                .present(&self.spec.format(self.draft).unwrap_or_default())
        }
    }

    pub(crate) fn value_text_case(&self) -> crate::TextCase {
        if self.deferred_text {
            crate::TextCase::Preserve
        } else {
            self.style.text_case
        }
    }

    pub(crate) fn invalidate_text_pointer_selection(&mut self) {
        self.text_mouse = None;
        self.text_click.clear();
    }

    pub(crate) fn move_to(&mut self, offset: usize) {
        self.caret_activity = self.caret_activity.wrapping_add(1);
        self.invalidate_text_pointer_selection();
        self.edit.move_to(offset);
    }

    pub(crate) fn select_to(&mut self, offset: usize) {
        self.caret_activity = self.caret_activity.wrapping_add(1);
        self.invalidate_text_pointer_selection();
        self.edit.select_to(offset);
    }

    pub(crate) fn delete_backward(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_editing() {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.invalidate_text_pointer_selection();
        let policy = self.text_edit_policy();
        if let Ok(outcome) = self.edit.backspace(policy) {
            if outcome.changed {
                self.invalidate_pending_text();
            }
            self.text_modified |= outcome.changed;
            self.invalid_text = false;
        }
    }

    pub(crate) fn delete_forward(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_editing() {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.invalidate_text_pointer_selection();
        let policy = self.text_edit_policy();
        if let Ok(outcome) = self.edit.delete(policy) {
            if outcome.changed {
                self.invalidate_pending_text();
            }
            self.text_modified |= outcome.changed;
            self.invalid_text = false;
        }
    }
}
