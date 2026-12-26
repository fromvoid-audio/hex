//! Pointer scrubbing, drag gestures, and readout mouse selection for [`NumericControl`].
use super::super::*;
use super::{NumericControl, PendingBusyPress, Press, PressTarget, TextMouseSelection};

impl NumericControl {
    pub(super) fn promote_pending_busy_press(
        &mut self,
        pending: PendingBusyPress,
        cx: &mut Context<Self>,
    ) {
        if self.editing.is_editing() || self.press.is_some() {
            return;
        }
        self.press = Some(Press {
            origin: pending.origin,
            last_position: pending.origin,
            start_value: self.draft,
            integer_pointer_position: None,
            unit_pointer_value: self.draft,
            target: pending.target,
            dragging: false,
            value_changed: false,
        });
        let moved_x = f32::from(pending.last_position.x - pending.origin.x);
        let moved_y = f32::from(pending.last_position.y - pending.origin.y);
        if moved_x.hypot(moved_y) >= 3.0 {
            let synthetic_move = MouseMoveEvent {
                position: pending.last_position,
                pressed_button: Some(MouseButton::Left),
                modifiers: pending.modifiers,
            };
            self.pointer_move(&synthetic_move, cx);
        }
    }

    pub(in crate::numeric_control) fn begin_press(
        &mut self,
        target: PressTarget,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        if !self.availability.interactive() {
            if self.availability == crate::ControlAvailability::Busy
                && !self.editing.is_editing()
                && event.click_count == 1
                && self.capture_pointer(target, window, cx)
            {
                self.pending_busy_press = Some(PendingBusyPress {
                    origin: event.position,
                    last_position: event.position,
                    modifiers: event.modifiers,
                    target,
                });
                cx.notify();
            }
            return;
        }
        self.pending_busy_press = None;
        self.finish_wheel(false, cx);
        if ((self.device_gestures
            && !event.modifiers.shift
            && !matches!(target, PressTarget::Value))
            || (matches!(self.kind, NumericControlKind::Knob)
                && matches!(target, PressTarget::Control))
            || (self.appearance == NumericControlAppearance::MixerFader
                && matches!(target, PressTarget::Fader)))
            && event.click_count >= 2
        {
            self.reset(cx);
            return;
        }
        if !self.capture_pointer(target, window, cx) {
            return;
        }
        self.press = Some(Press {
            origin: event.position,
            last_position: event.position,
            start_value: self.draft,
            integer_pointer_position: None,
            unit_pointer_value: self.draft,
            target,
            dragging: false,
            value_changed: false,
        });
        cx.notify();
    }

    pub(in crate::numeric_control) fn value_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        cx.stop_propagation();
        if !self.availability.interactive() {
            self.begin_press(PressTarget::Value, event, window, cx);
            if self.pending_busy_press.is_some() {
                self.focus.focus(window);
            }
            return;
        }
        self.finish_wheel(false, cx);
        if self.reset_on_value_double_click
            && event.click_count >= 2
            && !event.modifiers.shift
            && (!self.editing.is_editing() || !self.text_modified)
        {
            self.reset(cx);
            self.focus.focus(window);
            return;
        }
        let focused = self.focus.is_focused(window);
        if !focused || event.modifiers.shift {
            self.text_click.clear();
        }
        let mut gesture = self.text_click;
        let toggle = (!event.modifiers.shift)
            .then(|| {
                gesture.selection_for_down(
                    event.click_count,
                    focused && self.editing.is_editing() && self.edit.is_all_selected(),
                )
            })
            .flatten();
        if self.editing.is_editing() {
            if !self.capture_pointer(PressTarget::Value, window, cx) {
                return;
            }
            let offset = self.text_index_for_point(event.position);
            let anchor = if event.modifiers.shift && focused {
                self.edit.anchor()
            } else {
                offset
            };
            self.edit.unmark_text();
            if !focused || toggle == Some(true) {
                self.edit.select_all();
            } else if event.modifiers.shift {
                self.select_to(offset);
            } else {
                self.move_to(offset);
            }
            self.press = None;
            self.pending_busy_press = None;
            self.active_gesture = None;
            self.text_mouse = Some(TextMouseSelection {
                anchor,
                origin: event.position,
                dragging: false,
            });
            self.text_click = gesture;
            self.focus.focus(window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.text_mouse = None;
        self.text_click = gesture;
        self.begin_press(PressTarget::Value, event, window, cx);
        self.focus.focus(window);
    }

    /// Forward a press from an associated visualization to this mounted
    /// control. Focus, availability, pointer capture and cancellation stay here.
    pub fn control_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.visualization_press(PressTarget::Control, event, window, cx);
    }

    /// Drag a horizontal graph handle by the distance covering this parameter's
    /// normalized range. The associated readout keeps its usual vertical scrub.
    pub fn horizontal_handle_mouse_down(
        &mut self,
        travel: Pixels,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let travel = f32::from(travel);
        if travel.is_finite() && travel > 0. {
            self.visualization_press(PressTarget::Horizontal { travel }, event, window, cx);
        }
    }

    fn visualization_press(
        &mut self,
        target: PressTarget,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        cx.stop_propagation();
        self.text_mouse = None;
        self.text_click.clear();
        self.begin_press(target, event, window, cx);
        if self.availability.interactive() || self.pending_busy_press.is_some() {
            self.focus.focus(window);
        }
    }

    pub(in crate::numeric_control) fn capture_pointer(
        &self,
        target: PressTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            if matches!(target, PressTarget::Value) {
                CursorStyle::Arrow
            } else {
                CursorStyle::PointingHand
            },
            move |event, window, cx| {
                let _ = owner.update(cx, |control, cx| {
                    if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
                        control.pointer_move(event, cx);
                    } else if let Some(event) = event.downcast_ref::<MouseUpEvent>() {
                        control.pointer_up(event, window, cx);
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |control, cx| {
                    if control.press.is_some() || control.pending_busy_press.is_some() {
                        control.cancel(cx);
                    } else if control.text_mouse.take().is_some() {
                        // Losing a selection anchor must not discard a newer
                        // keyboard/IME draft or an already accepted owner edit.
                        control.text_click.clear();
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }

    pub(in crate::numeric_control) fn pointer_move(
        &mut self,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> (bool, bool) {
        if let Some(mut selection) = self.text_mouse {
            if !self.editing.is_editing() || event.pressed_button != Some(MouseButton::Left) {
                self.text_mouse = None;
                self.text_click.clear();
                return (true, false);
            }
            if !selection.dragging
                && f32::from(event.position.x - selection.origin.x)
                    .hypot(f32::from(event.position.y - selection.origin.y))
                    < 2.0
            {
                return (true, false);
            }
            selection.dragging = true;
            self.text_mouse = Some(selection);
            self.text_click.clear();
            let offset = self.text_index_for_point(event.position);
            let changed = self
                .edit
                .set_selection_from_anchor(selection.anchor, offset);
            if changed {
                cx.notify();
            }
            return (true, changed);
        }
        if let Some(mut pending) = self.pending_busy_press {
            if event.pressed_button != Some(MouseButton::Left)
                || self.availability != crate::ControlAvailability::Busy
            {
                self.pending_busy_press = None;
                return (true, false);
            }
            pending.last_position = event.position;
            pending.modifiers = event.modifiers;
            self.pending_busy_press = Some(pending);
            return (true, false);
        }
        let Some(mut press) = self.press else {
            return (false, false);
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.press = None;
            if press.dragging {
                self.value = press.start_value;
                self.draft = press.start_value;
                self.edit
                    .set_plain_text(self.spec.format(self.draft).unwrap_or_default());
                cx.emit(NumericControlEvent {
                    phase: NumericEventPhase::Cancel,
                    value: self.draft,
                    gesture: self.active_gesture.clone(),
                });
                self.active_gesture = None;
                cx.notify();
                return (true, true);
            }
            return (true, false);
        }
        let total_x = f32::from(event.position.x - press.origin.x);
        let total_y = f32::from(event.position.y - press.origin.y);
        if !press.dragging && total_x.hypot(total_y) >= 3.0 {
            self.invalidate_pending_text();
            press.dragging = true;
            self.active_gesture = Some(NumericGestureId(Rc::new(())));
            // Cursor visibility changes even at a value bound or on horizontal motion.
            cx.notify();
            self.end_text_edit();
            self.edit
                .set_plain_text(self.spec.format(press.start_value).unwrap_or_default());
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Begin,
                value: press.start_value,
                gesture: self.active_gesture.clone(),
            });
        }
        if !press.dragging {
            return (true, false);
        }
        let primary_delta = match press.target {
            PressTarget::Horizontal { .. } => f32::from(event.position.x - press.last_position.x),
            _ => f32::from(press.last_position.y - event.position.y),
        };
        press.last_position = event.position;
        self.press = Some(press);
        let shift = event.modifiers.shift;
        if primary_delta == 0.0 {
            return (true, false);
        }
        let mixer_fader_drag = self.appearance == NumericControlAppearance::MixerFader
            && matches!(press.target, PressTarget::Fader);
        let travel = if let PressTarget::Horizontal { travel } = press.target {
            f64::from(travel)
        } else if mixer_fader_drag {
            f64::from(self.fader_travel_px.get().clamp(48.0, 1000.0))
        } else {
            120.0
        };
        let sensitivity = if shift { travel * 10.0 } else { travel };
        let delta = f64::from(primary_delta) / sensitivity;
        let adjusted = if mixer_fader_drag {
            let pos = (mixer_fader::fader_position_for_value(&self.spec, self.draft) + delta)
                .clamp(0.0, 1.0);
            mixer_fader::value_for_fader_position(&self.spec, pos)
        } else if self.value_drag_steps
            && matches!(press.target, PressTarget::Value | PressTarget::Fader)
        {
            // Accumulate each movement with its current modifier, preserving
            // fractional motion. Clamping here prevents overshoot debt.
            match self
                .spec
                .step(press.unit_pointer_value, f64::from(primary_delta), shift)
            {
                Ok(value) => {
                    press.unit_pointer_value = value;
                    self.press = Some(press);
                    Ok(value)
                }
                Err(error) => Err(error),
            }
        } else if self.spec.integer_values() {
            let position = match press.integer_pointer_position {
                Some(position) => position,
                None => match self.spec.to_normalized(press.start_value) {
                    Ok(position) => position,
                    Err(_) => return (true, false),
                },
            };
            let position = (position + delta).clamp(0.0, 1.0);
            press.integer_pointer_position = Some(position);
            self.press = Some(press);
            self.spec.from_normalized(position)
        } else {
            self.spec.adjust(self.draft, delta)
        };
        let next = match adjusted {
            Ok(value) => value,
            Err(_) => return (true, false),
        };
        if next != self.draft {
            press.value_changed = true;
            self.press = Some(press);
            self.preview_change(next, cx);
            (true, true)
        } else {
            (true, false)
        }
    }

    pub(in crate::numeric_control) fn pointer_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.button != MouseButton::Left {
            return false;
        }
        if self.text_mouse.take().is_some() {
            cx.notify();
            return true;
        }
        if self.pending_busy_press.take().is_some() {
            cx.notify();
            return true;
        }
        let Some(press) = self.press.take() else {
            return false;
        };
        if press.dragging {
            self.value = self.draft;
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Commit,
                value: self.draft,
                gesture: self.active_gesture.clone(),
            });
            self.active_gesture = None;
        } else if matches!(press.target, PressTarget::Value)
            && f32::from(event.position.x - press.origin.x)
                .hypot(f32::from(event.position.y - press.origin.y))
                < 3.0
        {
            let text = if self.deferred_text {
                self.external_display
                    .as_ref()
                    .filter(|(value, _)| *value == self.draft)
                    .map(|(_, text)| text.clone())
                    .unwrap_or_else(|| self.spec.format(self.draft).unwrap_or_default())
            } else {
                self.spec.format(self.draft).unwrap_or_default()
            };
            self.editing.0.set(true);
            self.text_modified = false;
            self.invalid_text = false;
            self.edit.set_text_select_all(text);
            self.focus.focus(window);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
        true
    }
}
