//! Canonical value state, configuration, availability, and lifecycle transitions for `NumericControl`.
mod accessibility;
mod deferred;
mod pointer;
mod wheel;

use super::*;
use crate::text_edit_core::{TextEditCore, TextEditPolicy};

#[derive(Clone, Copy)]
pub(in crate::numeric_control) enum PressTarget {
    Control,
    Horizontal { travel: f32 },
    Value,
    // A slider handle scrubs like a readout but does not enter text on click.
    Fader,
}

#[derive(Clone, Copy)]
pub(in crate::numeric_control) struct Press {
    pub(in crate::numeric_control) origin: Point<Pixels>,
    pub(in crate::numeric_control) last_position: Point<Pixels>,
    pub(in crate::numeric_control) start_value: f64,
    // Pointer position, not an authored/draft value. Retains sub-frame motion
    // between integer grid crossings without emitting a fractional value.
    pub(in crate::numeric_control) integer_pointer_position: Option<f64>,
    pub(in crate::numeric_control) unit_pointer_value: f64,
    pub(in crate::numeric_control) target: PressTarget,
    pub(in crate::numeric_control) dragging: bool,
    pub(in crate::numeric_control) value_changed: bool,
}

#[derive(Clone, Copy)]
pub(super) struct PendingBusyPress {
    pub(super) origin: Point<Pixels>,
    pub(super) last_position: Point<Pixels>,
    pub(super) modifiers: gpui::Modifiers,
    pub(super) target: PressTarget,
}

/// One reusable knob/slider and its independently editable numeric value.
#[derive(Clone, Copy)]
pub(in crate::numeric_control) struct TextMouseSelection {
    pub(in crate::numeric_control) anchor: usize,
    pub(in crate::numeric_control) origin: Point<Pixels>,
    pub(in crate::numeric_control) dragging: bool,
}

/// A read-only view of a numeric control's current text-edit state.
/// This shares only the boolean state, not the control or its GPUI entity.
#[derive(Clone)]
pub struct NumericEditState(pub(in crate::numeric_control) Rc<Cell<bool>>);

impl NumericEditState {
    /// Whether the control currently owns a text-edit draft.
    pub fn is_editing(&self) -> bool {
        self.0.get()
    }
}

pub struct NumericControl {
    pub(in crate::numeric_control) accessibility_binding: Option<gpui::AccessibilityBinding>,
    pub(in crate::numeric_control) accessibility_pending: bool,
    pub(in crate::numeric_control) accessibility_lifetime: gpui::AccessibilityLifetime,
    pub(in crate::numeric_control) id: SharedString,
    pub(in crate::numeric_control) label: SharedString,
    pub(in crate::numeric_control) kind: NumericControlKind,
    pub(crate) spec: NumericSpec,
    pub(crate) value: f64,
    pub(crate) draft: f64,
    pub(in crate::numeric_control) availability: crate::ControlAvailability,
    pub(in crate::numeric_control) commit_unchanged_text: bool,
    pub(in crate::numeric_control) deferred_text: bool,
    pub(in crate::numeric_control) pending_text: Option<NumericTextRequestId>,
    pub(in crate::numeric_control) pending_text_request: Option<NumericTextRequest>,
    pub(in crate::numeric_control) external_display: Option<(f64, String)>,
    pub(crate) editing: NumericEditState,
    pub(crate) invalid_text: bool,
    pub(crate) edit: TextEditCore,
    pub(crate) text_modified: bool,
    pub(crate) caret_activity: u64,
    pub(crate) last_layout: Option<ShapedLine>,
    pub(crate) last_bounds: Option<Bounds<Pixels>>,
    pub(crate) last_origin_x: Option<Pixels>,
    pub(in crate::numeric_control) device_gestures: bool,
    pub(in crate::numeric_control) wheel: Option<wheel::Wheel>,
    pub(in crate::numeric_control) press: Option<Press>,
    pub(in crate::numeric_control) pending_busy_press: Option<PendingBusyPress>,
    pub(in crate::numeric_control) active_gesture: Option<NumericGestureId>,
    pub(in crate::numeric_control) text_mouse: Option<TextMouseSelection>,
    pub(crate) text_click: crate::TextClickSelection,
    pub(crate) style: ControlStyle,
    pub(in crate::numeric_control) meter_readout: crate::DeviceMeterReadout,
    pub(in crate::numeric_control) inline_value_width: Option<f32>,
    pub(in crate::numeric_control) fader_travel_px: Rc<Cell<f32>>,
    pub(in crate::numeric_control) appearance: NumericControlAppearance,
    pub(in crate::numeric_control) dial_layout: DialLayout,
    pub(in crate::numeric_control) tab_navigation: bool,
    pub(in crate::numeric_control) command_fine_steps: bool,
    pub(in crate::numeric_control) value_drag_steps: bool,
    pub(in crate::numeric_control) slider_center_mark: bool,
    pub(in crate::numeric_control) reset_on_value_double_click: bool,
    pub(crate) strict_numeric_text: bool,
    pub(in crate::numeric_control) revert_invalid_on_blur: bool,
    pub(crate) focus: FocusHandle,
    pub(in crate::numeric_control) focus_blur: Option<gpui::Subscription>,
    pub(in crate::numeric_control) window_activation: Option<gpui::Subscription>,
}

impl Drop for NumericControl {
    fn drop(&mut self) {
        self.editing.0.set(false);
    }
}

impl NumericControl {
    pub fn new(
        cx: &mut Context<Self>,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        kind: NumericControlKind,
        spec: NumericSpec,
        value: f64,
        style: ControlStyle,
    ) -> Result<Self, NumericError> {
        Ok(Self::from_config(
            cx,
            NumericControlConfig::new(id, label, kind, spec, value, style)?,
        ))
    }

    pub fn from_config(cx: &mut Context<Self>, config: NumericControlConfig) -> Self {
        let NumericControlConfig {
            id,
            label,
            kind,
            spec,
            value,
            text,
            style,
            appearance,
            dial_layout,
            command_fine_steps,
            value_drag_steps,
            slider_center_mark,
            device_gestures,
            reset_on_value_double_click,
            strict_numeric_text,
            revert_invalid_on_blur,
        } = config;
        Self {
            accessibility_binding: None,
            accessibility_pending: false,
            accessibility_lifetime: Default::default(),
            id,
            label,
            kind,
            spec,
            value,
            draft: value,
            availability: crate::ControlAvailability::Available,
            commit_unchanged_text: false,
            deferred_text: false,
            pending_text: None,
            pending_text_request: None,
            external_display: None,
            editing: NumericEditState(Rc::new(Cell::new(false))),
            text_modified: false,
            caret_activity: 0,
            invalid_text: false,
            edit: TextEditCore::new(text),
            last_layout: None,
            last_bounds: None,
            last_origin_x: None,
            press: None,
            pending_busy_press: None,
            device_gestures,
            wheel: None,
            active_gesture: None,
            text_mouse: None,
            text_click: crate::TextClickSelection::default(),
            style,
            appearance,
            dial_layout,
            meter_readout: Default::default(),
            inline_value_width: None,
            fader_travel_px: Rc::new(Cell::new(120.0)),
            tab_navigation: false,
            command_fine_steps,
            value_drag_steps,
            slider_center_mark,
            reset_on_value_double_click,
            strict_numeric_text,
            revert_invalid_on_blur,
            focus: cx.focus_handle(),
            focus_blur: None,
            window_activation: None,
        }
    }

    /// Switch visual presentation on an existing control entity without
    /// replacing its focus handle, active draft, or subscriptions.
    pub fn set_presentation(
        &mut self,
        presentation: NumericControlPresentation,
        cx: &mut Context<Self>,
    ) {
        let kind = presentation.kind();
        let appearance = presentation.appearance();
        if self.kind != kind || self.appearance != appearance {
            self.kind = kind;
            self.appearance = appearance;
            cx.notify();
        }
    }

    /// Update dial rail orientation (e.g. `DialLayout::Pan` or `BottomGap`)
    /// without replacing the control entity.
    pub fn set_dial_layout(&mut self, layout: DialLayout, cx: &mut Context<Self>) {
        if self.dial_layout != layout {
            self.dial_layout = layout;
            cx.notify();
        }
    }

    /// Update the painted label without altering the control's numeric state.
    pub fn set_label(&mut self, label: impl Into<SharedString>, cx: &mut Context<Self>) {
        let label = label.into();
        if self.label != label {
            self.label = label;
            cx.notify();
        }
    }

    /// Size a compact numeric field without changing its codec or input protocol.
    /// Existing owners retain the forty-six-pixel default.
    pub fn set_inline_value_width(
        &mut self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Result<(), NumericError> {
        if !width.is_finite() || !(24.0..=256.0).contains(&width) {
            return Err(NumericError::InvalidStyle);
        }
        if self.inline_value_width != Some(width) {
            self.inline_value_width = Some(width);
            cx.notify();
        }
        Ok(())
    }

    pub fn set_meter_readout(
        &mut self,
        readout: crate::DeviceMeterReadout,
        cx: &mut Context<Self>,
    ) {
        if self.meter_readout != readout {
            self.meter_readout = readout;
            cx.notify();
        }
    }

    pub fn value(&self) -> f64 {
        self.value
    }

    /// Update the control's reset/default target within its validated domain
    /// without disrupting an active drag or text edit.
    pub fn set_default(
        &mut self,
        default: f64,
        cx: &mut Context<Self>,
    ) -> Result<(), NumericError> {
        let prev = self.spec.default();
        self.spec.set_default(default)?;
        if self.spec.default() != prev {
            cx.notify();
        }
        Ok(())
    }

    /// Original editable draft, preserving parser and clipboard semantics.
    pub fn display_text(&self) -> &str {
        self.edit.text()
    }

    /// Exact text painted by this control, including any matching external display.
    pub fn presented_text(&self) -> String {
        self.value_string()
    }

    /// Update caller-owned styling without replacing this control or its draft.
    pub fn set_external_style(
        &mut self,
        style: ControlStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), NumericError> {
        let style = style.validate().map_err(|_| NumericError::InvalidStyle)?;
        if self.style != style {
            self.style = style;
            cx.notify();
        }
        Ok(())
    }

    pub fn is_interacting(&self) -> bool {
        self.wheel.is_some() || self.press.is_some() || self.editing.is_editing()
    }

    pub fn is_editing(&self) -> bool {
        self.editing.is_editing()
    }

    /// Read the live text-edit state without borrowing the GPUI entity.
    pub fn edit_state(&self) -> NumericEditState {
        self.editing.clone()
    }

    /// Synchronize from caller state without disrupting an active local draft.
    pub fn set_external_value(
        &mut self,
        value: f64,
        cx: &mut Context<Self>,
    ) -> Result<(), NumericError> {
        let value = self.spec.validate(value)?;
        if !self.is_interacting() && self.value != value {
            self.value = value;
            self.draft = value;
            self.edit.set_plain_text(self.spec.format(value)?);
            self.invalid_text = false;
            cx.notify();
        }
        Ok(())
    }

    /// Opt into rendered-order Tab traversal; unavailable controls are skipped.
    /// Owners choose participation without changing pointer or edit semantics.
    pub fn set_tab_navigation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.tab_navigation = enabled;
        let tab_stop = self.tab_navigation && self.availability.interactive();
        if self.focus.tab_stop != tab_stop {
            self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
            cx.notify();
        }
    }

    /// Opt into a Commit for explicitly modified, accepted text even when its
    /// number is unchanged. This serves semantic owners such as replacing a
    /// tempo map. Defaults off; cancellation and untouched text never commit.
    pub fn set_commit_unchanged_text(&mut self, enabled: bool) {
        self.commit_unchanged_text = enabled;
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.set_availability(crate::ControlAvailability::for_edit(enabled, false), cx);
    }

    /// Suspend input for a transient operation while retaining the current palette.
    pub fn suspend_input(&mut self, cx: &mut Context<Self>) {
        let availability =
            crate::ControlAvailability::for_edit(self.availability.painted_enabled(), true);
        self.set_availability(availability, cx);
    }

    /// Update input admission without making transient worker activity dim the
    /// control. Busy cancels unsubmitted drafts; it does not commit owner state.
    pub fn set_availability(
        &mut self,
        availability: crate::ControlAvailability,
        cx: &mut Context<Self>,
    ) {
        if self.availability == availability {
            return;
        }
        let enabled = availability.interactive();
        self.availability = availability;
        let tab_stop = self.tab_navigation && enabled;
        if self.focus.tab_stop != tab_stop {
            self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
        }
        if !enabled {
            self.cancel(cx);
        } else if let Some(pending) = self.pending_busy_press.take() {
            self.promote_pending_busy_press(pending, cx);
        }
        cx.notify();
    }

    fn preview_change(&mut self, next: f64, cx: &mut Context<Self>) {
        self.draft = next;
        self.value = next;
        self.edit
            .set_plain_text(self.spec.format(next).unwrap_or_default());
        self.invalid_text = false;
        cx.emit(NumericControlEvent {
            phase: NumericEventPhase::Change,
            value: next,
            gesture: self.active_gesture.clone(),
        });
        cx.notify();
    }

    /// Call before removing an active control so its caller can cancel the edit.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.finish_wheel(true, cx);
        self.invalidate_pending_text();
        self.pending_busy_press = None;
        self.text_mouse = None;
        self.text_click.clear();
        if let Some(press) = self.press.take()
            && press.dragging
        {
            self.value = press.start_value;
            self.draft = press.start_value;
            self.edit
                .set_plain_text(self.spec.format(self.draft).unwrap_or_default());
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Cancel,
                value: self.draft,
                gesture: self.active_gesture.clone(),
            });
        }
        self.active_gesture = None;
        if self.editing.is_editing() {
            self.end_text_edit();
            self.edit
                .set_plain_text(self.spec.format(self.value).unwrap_or_default());
        }
        cx.notify();
    }

    pub(in crate::numeric_control) fn reset(&mut self, cx: &mut Context<Self>) {
        self.finish_wheel(false, cx);
        self.invalidate_pending_text();
        self.pending_busy_press = None;
        self.text_mouse = None;
        self.text_click.clear();
        let start = self.draft;
        let value = self.spec.default();
        // Reset finishes the local edit even when the value is already at its
        // default. A pending invalid text/IME draft must not retain focus-mode
        // or pointer capture and block later keyboard/external updates.
        self.press = None;
        self.active_gesture = None;
        self.end_text_edit();
        self.edit
            .set_plain_text(self.spec.format(value).unwrap_or_default());
        if start != value {
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Begin,
                value: start,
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
        }
        cx.notify();
    }

    pub(crate) fn text_edit_policy(&self) -> TextEditPolicy {
        // A 127-unit VST UTF-16 string may require up to 381 UTF-8 bytes.
        const MAX_NUMERIC_TEXT_BYTES: usize = 256;
        const MAX_DEFERRED_TEXT_BYTES: usize = 512;
        TextEditPolicy {
            max_bytes: if self.deferred_text {
                MAX_DEFERRED_TEXT_BYTES
            } else {
                MAX_NUMERIC_TEXT_BYTES
            },
            normalize_case: crate::TextCase::Preserve,
            reject_control_chars: false,
            reject_marked_line_breaks: false,
        }
    }
}
