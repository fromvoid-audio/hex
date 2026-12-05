//! Externally resolved (deferred) text-submission protocol for [`NumericControl`].
use super::super::*;
use super::NumericControl;

impl NumericControl {
    /// Delegate typed text to the owner. This mode is opt-in and does not
    /// change pointer, keyboard stepping or ordinary synchronous controls.
    pub fn set_deferred_text(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.deferred_text == enabled {
            return;
        }
        self.cancel(cx);
        self.deferred_text = enabled;
        self.pending_text = None;
        self.pending_text_request = None;
        if !enabled {
            self.external_display = None;
        }
        cx.notify();
    }

    /// Associate a source-owned display string with one validated value.
    /// An active draft is never replaced, even when its value is refreshed.
    pub fn set_external_display(
        &mut self,
        value: f64,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), NumericError> {
        if !self.deferred_text {
            return Err(NumericError::InvalidText);
        }
        let value = self.spec.validate(value)?;
        if text.len() > 512 || text.contains(['\0', '\n', '\r']) {
            return Err(NumericError::InvalidText);
        }
        if self
            .external_display
            .as_ref()
            .is_some_and(|(old_value, old_text)| *old_value == value && old_text == text)
        {
            return Ok(());
        }
        self.external_display = Some((value, text.to_owned()));
        cx.notify();
        Ok(())
    }

    pub(crate) fn invalidate_pending_text(&mut self) {
        self.pending_text = None;
        self.pending_text_request = None;
    }

    pub(crate) fn deferred_text_enabled(&self) -> bool {
        self.deferred_text
    }

    /// Take a newly submitted request once after observing this entity.
    /// The unresolved ID remains current until a reply or cancellation.
    pub fn take_deferred_text_request(&mut self) -> Option<NumericTextRequest> {
        self.pending_text_request.take()
    }

    pub(in crate::numeric_control) fn request_deferred_text(&mut self, cx: &mut Context<Self>) {
        if self.pending_text.is_some() || !self.editing.is_editing() {
            return;
        }
        let id = NumericTextRequestId(Rc::new(()));
        self.pending_text = Some(id.clone());
        self.invalid_text = false;
        self.pending_text_request = Some(NumericTextRequest {
            id,
            text: self.edit.text().to_owned(),
        });
        cx.notify();
    }

    /// Apply only the currently pending parse. A refusal leaves the text
    /// editable; cancellation or a newer draft makes old replies inert.
    pub fn resolve_deferred_text(
        &mut self,
        id: &NumericTextRequestId,
        value: Option<f64>,
        display: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<bool, NumericError> {
        if !self.deferred_text
            || !self.editing.is_editing()
            || self.pending_text.as_ref() != Some(id)
            || !self.availability.interactive()
        {
            return Ok(false);
        }
        self.pending_text = None;
        self.pending_text_request = None;
        let value = match value.and_then(|value| self.spec.validate(value).ok()) {
            Some(value) => value,
            None => {
                self.invalid_text = true;
                cx.notify();
                return Ok(true);
            }
        };
        if let Some(display) = display {
            if let Err(error) = self.set_external_display(value, display, cx) {
                self.invalid_text = true;
                cx.notify();
                return Err(error);
            }
        } else {
            self.external_display = None;
        }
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
        Ok(true)
    }
}
