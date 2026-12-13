//! Keyboard stepping and platform accessibility bindings/actions for [`NumericControl`].
use super::super::*;
use super::NumericControl;

impl NumericControl {
    /// Format an acknowledged value using this control's actual canonical codec.
    pub fn accessibility_value(
        &self,
        value: f64,
    ) -> Result<gpui::AccessibilityValue, NumericError> {
        Ok(gpui::AccessibilityValue::Number {
            value: self.spec.validate(value)?,
            min: self.spec.bounds().0,
            max: self.spec.bounds().1,
            text: self.spec.format(value)?.into(),
        })
    }

    /// Bind real acknowledged owner state without altering pointer/keyboard behavior.
    pub fn set_accessibility_binding(
        &mut self,
        binding: gpui::AccessibilityBinding,
        cx: &mut Context<Self>,
    ) {
        let changed = self.accessibility_binding.as_ref().is_none_or(|old| {
            old.name != binding.name
                || old.revision != binding.revision
                || old.value != binding.value
                || old.pending != binding.pending
        }) || self.accessibility_pending;
        self.accessibility_pending = false;
        self.accessibility_binding = Some(binding);
        if changed {
            cx.notify();
        }
    }

    pub(in crate::numeric_control) fn emit_step(
        &mut self,
        direction: f64,
        fine: bool,
        cx: &mut Context<Self>,
    ) {
        if self.wheel.is_some()
            || !self.availability.interactive()
            || self.press.is_some()
            || self.pending_busy_press.is_some()
        {
            return;
        }
        if self.editing.is_editing() {
            // A composing or invalid draft must never be replaced with the old
            // canonical value. Stepping remains local until Enter/blur commits.
            if self.edit.marked().is_some() || self.deferred_text {
                return;
            }
            if let Ok(current) = self
                .spec
                .parse_with_current(self.edit.text(), Some(self.value))
                && let Ok(value) = self.spec.step(current, direction, fine)
                && let Ok(text) = self.spec.format(value)
            {
                self.edit.set_text_select_all(text);
                self.text_modified = true;
                self.invalid_text = false;
                cx.notify();
            }
            return;
        }
        if let Ok(value) = self.spec.step(self.draft, direction, fine) {
            self.emit_accessible_value(value, cx);
        }
    }

    pub(in crate::numeric_control) fn emit_accessible_value(
        &mut self,
        value: f64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.availability.interactive()
            || self.editing.is_editing()
            || self.press.is_some()
            || self.pending_busy_press.is_some()
        {
            return false;
        }
        let Ok(value) = self.spec.validate(value) else {
            return false;
        };
        if value != self.draft {
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Begin,
                value: self.draft,
                gesture: None,
            });
            self.draft = value;
            self.value = value;
            self.edit
                .set_plain_text(self.spec.format(value).unwrap_or_default());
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
            cx.notify();
        }
        true
    }

    pub(in crate::numeric_control) fn accessibility_action(
        &mut self,
        action: &gpui::AccessibilityAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use gpui::AccessibilityAction;
        if !self.availability.interactive() {
            return false;
        }
        if matches!(action, AccessibilityAction::Focus) {
            self.focus.focus(window);
            return true;
        }
        if self.is_interacting()
            || self.accessibility_pending
            || self
                .accessibility_binding
                .as_ref()
                .is_some_and(|binding| binding.pending || !(binding.guard)(cx))
        {
            return false;
        }
        let value = match action {
            AccessibilityAction::SetNumber(value) => Ok(*value),
            AccessibilityAction::Increment => self.spec.step(self.draft, 1., false),
            AccessibilityAction::Decrement => self.spec.step(self.draft, -1., false),
            _ => return false,
        };
        value.is_ok_and(|value| {
            let previous = self.draft;
            let accepted = self.emit_accessible_value(value, cx);
            if accepted && self.draft != previous && self.accessibility_binding.is_some() {
                self.accessibility_pending = true;
                cx.notify();
            }
            accepted
        })
    }
}
