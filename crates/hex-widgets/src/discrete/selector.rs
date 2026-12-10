use crate::ControlStyle;
use gpui::{
    AnchoredPositionMode, App, Context, Corner, EventEmitter, FocusHandle, Focusable, KeyBinding,
    MouseButton, MouseDownEvent, ScrollHandle, SharedString, Window, anchored, canvas, deferred,
    div, point, prelude::*, px, rgb,
};

gpui::actions!(
    hex_widgets_selector,
    [
        SelectorToggle,
        SelectorCancel,
        SelectorNext,
        SelectorPrevious
    ]
);

/// Install focused popup shortcuts before the host's more general actions.
/// Closed popups leave Escape and arrows with their host.
pub fn bind_selector_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", SelectorToggle, Some("hex_selector")),
        KeyBinding::new(
            "space",
            SelectorToggle,
            Some("hex_selector && !hex_selector_typing"),
        ),
        KeyBinding::new("escape", SelectorCancel, Some("hex_selector_open")),
        KeyBinding::new("escape", SelectorCancel, Some("hex_selector_dial")),
        KeyBinding::new("down", SelectorNext, Some("hex_selector_open")),
        KeyBinding::new("up", SelectorPrevious, Some("hex_selector_open")),
    ]);
}

const COMPACT_SELECTOR_ROW_HEIGHT: f32 = 12.0;

/// Choice presentations; boolean-only geometry cannot be supplied here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectorAppearance {
    #[default]
    Standard,
    CompactSelector,
    CompactSegments,
    /// A stepped dial; pointer release commits one supported choice.
    CompactDial,
}

#[derive(Debug, Clone)]
pub struct SelectorChanged {
    pub index: usize,
    pub label: SharedString,
}

/// Validated choice construction data for an infallible GPUI entity factory.
/// Boolean-only presentations are rejected by the type system:
/// ```compile_fail
/// use hex_widgets::{SelectorConfig, ToggleAppearance};
/// fn wrong_family(config: SelectorConfig) {
///     config.with_appearance(ToggleAppearance::CompactButton);
/// }
/// ```
pub struct SelectorConfig {
    accessibility_name: SharedString,
    id: SharedString,
    choices: Vec<SharedString>,
    selected: usize,
    style: ControlStyle,
    appearance: SelectorAppearance,
    segment_columns: Option<usize>,
}

impl SelectorConfig {
    pub fn new(
        id: impl Into<SharedString>,
        choices: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        style: ControlStyle,
    ) -> Result<Self, &'static str> {
        let choices: Vec<_> = choices.into_iter().map(Into::into).collect();
        if choices.is_empty() || selected >= choices.len() {
            return Err("selector requires a valid selected option");
        }
        if choices.len() > 257 {
            return Err("selector exceeds 257 options");
        }
        Ok(Self {
            accessibility_name: "choice".into(),
            id: id.into(),
            choices,
            selected,
            style: style.validate()?,
            appearance: SelectorAppearance::Standard,
            segment_columns: None,
        })
    }

    /// Supply the parameter's human-readable name, separately from its machine ID.
    pub fn with_accessibility_name(mut self, name: impl Into<SharedString>) -> Self {
        self.accessibility_name = name.into();
        self
    }

    /// Arrange the same compact choice segments in a bounded keyboard grid.
    pub fn with_segment_columns(mut self, columns: usize) -> Result<Self, &'static str> {
        if !(1..=128).contains(&columns) {
            return Err("selector grid requires 1..128 columns");
        }
        self.appearance = SelectorAppearance::CompactSegments;
        self.segment_columns = Some(columns);
        Ok(self)
    }

    pub fn with_appearance(mut self, appearance: SelectorAppearance) -> Self {
        self.appearance = appearance;
        self
    }
}

#[derive(Clone, Copy)]
struct DialPress {
    origin_y: f32,
    start: usize,
    preview: usize,
}

/// Choice control with popup, segmented or stepped-dial presentation.
pub struct Selector {
    accessibility_binding: Option<gpui::AccessibilityBinding>,
    accessibility_pending: bool,
    accessibility_lifetime: gpui::AccessibilityLifetime,
    accessibility_name: SharedString,
    id: SharedString,
    choices: Vec<SharedString>,
    selected: usize,
    open: bool,
    confirm_on_enter: bool,
    highlighted: Option<usize>,
    typeahead: crate::TypeAheadSearch,
    popup_scroll: ScrollHandle,
    enabled: bool,
    style: ControlStyle,
    appearance: SelectorAppearance,
    segment_columns: Option<usize>,
    tab_navigation: bool,
    focus: FocusHandle,
    focus_blur: Option<gpui::Subscription>,
    measured_bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    dial_press: Option<DialPress>,
}

impl Selector {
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

    pub fn new(
        cx: &mut Context<Self>,
        id: impl Into<SharedString>,
        choices: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        style: ControlStyle,
    ) -> Result<Self, &'static str> {
        Ok(Self::from_config(
            cx,
            SelectorConfig::new(id, choices, selected, style)?,
        ))
    }

    pub fn from_config(cx: &mut Context<Self>, config: SelectorConfig) -> Self {
        Self {
            accessibility_binding: None,
            accessibility_pending: false,
            accessibility_lifetime: Default::default(),
            accessibility_name: config.accessibility_name,
            id: config.id,
            choices: config.choices,
            selected: config.selected,
            open: false,
            confirm_on_enter: false,
            highlighted: None,
            typeahead: crate::TypeAheadSearch::default(),
            popup_scroll: ScrollHandle::new(),
            enabled: true,
            style: config.style,
            appearance: config.appearance,
            segment_columns: config.segment_columns,
            tab_navigation: false,
            focus: cx.focus_handle(),
            focus_blur: None,
            measured_bounds: Default::default(),
            dial_press: None,
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Update caller-owned styling without discarding popup or focus state.
    pub fn set_external_style(
        &mut self,
        style: ControlStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let style = style.validate()?;
        if self.style != style {
            self.style = style;
            cx.notify();
        }
        Ok(())
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Release any active dial drag and close any open dropdown popup without
    /// changing the selected choice or emitting `SelectorChanged`.
    pub fn release_pointer_capture(&mut self, cx: &mut Context<Self>) {
        let changed = self.dial_press.take().is_some()
            | std::mem::take(&mut self.open)
            | self.highlighted.take().is_some()
            | self.typeahead.clear();
        if changed {
            cx.notify();
        }
    }

    pub fn set_selected(
        &mut self,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if selected >= self.choices.len() {
            return Err("selector index is outside its options");
        }
        if selected != self.selected {
            // An external acknowledged choice invalidates a captured local dial draft.
            self.dial_press = None;
            self.selected = selected;
            if self.open {
                self.highlighted = Some(selected);
                self.popup_scroll.scroll_to_item(selected);
            }
            cx.notify();
        }
        Ok(())
    }

    /// Stage popup arrow navigation until Enter/Space confirms. Pointer options
    /// remain immediate; cancellation never emits a choice. Off by default.
    pub fn set_confirm_on_enter(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.confirm_on_enter != enabled {
            self.confirm_on_enter = enabled;
            self.highlighted = self.open.then_some(self.selected);
            cx.notify();
        }
    }

    /// Opt into rendered-order Tab traversal; unavailable controls are skipped.
    /// Owners choose participation without changing pointer or edit semantics.
    pub fn set_tab_navigation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.tab_navigation = enabled;
        let tab_stop = self.tab_navigation && self.enabled;
        if self.focus.tab_stop != tab_stop {
            self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
            cx.notify();
        }
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.open = false;
            self.highlighted = None;
            self.typeahead.clear();
            self.dial_press = None;
            let tab_stop = self.tab_navigation && self.enabled;
            if self.focus.tab_stop != tab_stop {
                self.focus = self.focus.clone().tab_index(0).tab_stop(tab_stop);
            }
            cx.notify();
        }
    }

    fn open_or_close(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_popup(window, cx);
    }

    fn toggle_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled {
            self.open = !self.open;
            self.highlighted = self.open.then_some(self.selected);
            self.typeahead.clear();
            if self.open {
                // The popup has no previous viewport on its first paint.
                self.popup_scroll.scroll_to_top_of_item(self.selected);
            }
            self.focus.focus(window);
            cx.notify();
        }
    }

    fn activate_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open && (self.confirm_on_enter || !self.typeahead.is_empty()) {
            if let Some(target) = self.highlighted {
                self.choose(target, window, cx);
            } else if self.confirm_on_enter && self.typeahead.is_empty() {
                self.choose(self.selected, window, cx);
            }
        } else {
            self.toggle_popup(window, cx);
        }
    }

    fn cancel_popup(&mut self, cx: &mut Context<Self>) {
        if self.open || self.highlighted.is_some() || !self.typeahead.is_empty() {
            self.open = false;
            self.highlighted = None;
            self.typeahead.clear();
            cx.notify();
        }
    }

    fn navigate_popup(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled || !self.open {
            return;
        }
        self.typeahead.clear();
        let current = self.highlighted.unwrap_or(self.selected);
        let next =
            (current + if forward { 1 } else { self.choices.len() - 1 }) % self.choices.len();
        if self.confirm_on_enter {
            self.highlighted = Some(next);
            self.popup_scroll.scroll_to_item(next);
            cx.notify();
        } else {
            self.choose(next, window, cx);
        }
    }

    fn apply_typeahead_match(&mut self) {
        if self.typeahead.is_empty() {
            self.highlighted = Some(self.selected);
            self.popup_scroll.scroll_to_item(self.selected);
            return;
        }
        let matched = crate::best_fuzzy_match(
            self.typeahead.query(),
            self.choices.iter().map(SharedString::as_str),
        );
        self.highlighted = matched;
        if let Some(index) = matched {
            self.popup_scroll.scroll_to_item(index);
        }
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.enabled && index < self.choices.len() {
            self.selected = index;
            self.open = false;
            self.highlighted = None;
            self.typeahead.clear();
            self.focus.focus(window);
            cx.emit(SelectorChanged {
                index,
                label: self.choices[index].clone(),
            });
            cx.notify();
        }
    }

    fn dial_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.enabled {
            return;
        }
        cx.stop_propagation();
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            gpui::CursorStyle::ResizeUpDown,
            move |event, window, cx| {
                let _ = owner.update(cx, |selector, cx| {
                    if let Some(event) = event.downcast_ref::<gpui::MouseMoveEvent>() {
                        if event.pressed_button != Some(MouseButton::Left) {
                            if selector.dial_press.take().is_some() {
                                cx.notify();
                            }
                        } else if let Some(press) = selector.dial_press.as_mut() {
                            let steps = ((press.origin_y - f32::from(event.position.y)) / 24.0)
                                .round() as isize;
                            let next_preview = (press.start as isize + steps)
                                .clamp(0, selector.choices.len() as isize - 1)
                                as usize;
                            if next_preview != press.preview {
                                press.preview = next_preview;
                                cx.notify();
                            }
                        }
                    } else if event
                        .downcast_ref::<gpui::MouseUpEvent>()
                        .is_some_and(|up| up.button == MouseButton::Left)
                        && let Some(press) = selector.dial_press.take()
                    {
                        if press.preview != press.start {
                            selector.choose(press.preview, window, cx);
                        }
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |selector, cx| {
                    selector.dial_press = None;
                    cx.notify();
                });
            },
            cx,
        ) {
            return;
        }
        self.dial_press = Some(DialPress {
            origin_y: event.position.y.into(),
            start: self.selected,
            preview: self.selected,
        });
        self.focus.focus(window);
        cx.notify();
    }

    fn accessible_root(
        &self,
        root: gpui::Stateful<gpui::Div>,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let entity = cx.entity();
        let owner = entity.downgrade();
        root.accessibility(
            gpui::AccessibilityDescriptor {
                id: gpui::AccessibilityId(entity.entity_id().as_u64()),
                revision: self
                    .accessibility_binding
                    .as_ref()
                    .map_or(0, |binding| binding.revision),
                lifetime: self.accessibility_lifetime.weak(),
                name: self.accessibility_binding.as_ref().map_or_else(
                    || self.accessibility_name.clone(),
                    |binding| binding.name.clone(),
                ),
                value: self
                    .accessibility_binding
                    .as_ref()
                    .map(|binding| binding.value.clone())
                    .unwrap_or(gpui::AccessibilityValue::Choice {
                        selected: self.selected,
                        options: self.choices.clone(),
                    }),
                enabled: self.enabled
                    && self.dial_press.is_none()
                    && !self.accessibility_pending
                    && self
                        .accessibility_binding
                        .as_ref()
                        .is_none_or(|binding| !binding.pending && (binding.guard)(cx)),
                focused: self.focus.is_focused(window),
                status: if self.accessibility_pending
                    || self
                        .accessibility_binding
                        .as_ref()
                        .is_some_and(|binding| binding.pending)
                {
                    Some("pending project edit".into())
                } else {
                    None
                },
            },
            move |request, window, cx| {
                owner
                    .update(cx, |control, cx| {
                        if control
                            .accessibility_binding
                            .as_ref()
                            .is_some_and(|binding| binding.revision != request.revision)
                            || control.dial_press.is_some()
                            || !control.enabled
                            || control.accessibility_pending
                            || control
                                .accessibility_binding
                                .as_ref()
                                .is_some_and(|binding| binding.pending || !(binding.guard)(cx))
                        {
                            return false;
                        }
                        match &request.action {
                            gpui::AccessibilityAction::Focus => control.focus.focus(window),
                            gpui::AccessibilityAction::Press => {
                                if !matches!(
                                    control.appearance,
                                    SelectorAppearance::Standard
                                        | SelectorAppearance::CompactSelector
                                ) {
                                    return false;
                                }
                                control.toggle_popup(window, cx);
                            }
                            gpui::AccessibilityAction::Choose(index)
                                if *index < control.choices.len() =>
                            {
                                control.choose(*index, window, cx);
                                if control.accessibility_binding.is_some() {
                                    control.accessibility_pending = true;
                                    cx.notify();
                                }
                            }
                            _ => return false,
                        }
                        true
                    })
                    .unwrap_or(false)
            },
        )
    }

    fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        let modified = event.keystroke.modifiers.modified();
        if self.appearance == SelectorAppearance::CompactDial {
            if self.dial_press.is_some() {
                if event.keystroke.key == "escape" && !modified {
                    self.dial_press = None;
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            if modified {
                return;
            }
            let next = match event.keystroke.key.as_str() {
                "right" | "up" | "space" => (self.selected + 1).min(self.choices.len() - 1),
                "left" | "down" => self.selected.saturating_sub(1),
                _ => return,
            };
            cx.stop_propagation();
            if next != self.selected {
                self.choose(next, window, cx);
            }
            return;
        }
        if self.appearance == SelectorAppearance::CompactSegments {
            if modified {
                return;
            }
            let next = match event.keystroke.key.as_str() {
                "right" | "space" => (self.selected + 1) % self.choices.len(),
                "left" => (self.selected + self.choices.len() - 1) % self.choices.len(),
                "down" => (self.selected + self.segment_columns.unwrap_or(1)) % self.choices.len(),
                "up" => {
                    (self.selected + self.choices.len()
                        - self.segment_columns.unwrap_or(1) % self.choices.len())
                        % self.choices.len()
                }
                _ => return,
            };
            cx.stop_propagation();
            self.choose(next, window, cx);
            return;
        }
        if self.open {
            let now = cx.background_executor().now();
            if event.keystroke.key == "backspace" && !modified {
                if self.typeahead.pop_char(now) {
                    self.apply_typeahead_match();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !(event.keystroke.key == "space" && self.typeahead.is_empty())
                && let Some(text) = crate::printable_keystroke_text(&event.keystroke)
            {
                if self.typeahead.push_str(text, now) {
                    self.apply_typeahead_match();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }
        if modified && !(self.open && event.keystroke.key == "escape") {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if self.open => self.cancel_popup(cx),
            "enter" | "space" => self.activate_popup(window, cx),
            "down" if self.open => self.navigate_popup(true, window, cx),
            "up" if self.open => self.navigate_popup(false, window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl EventEmitter<SelectorChanged> for Selector {}

impl Focusable for Selector {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

mod render;

#[cfg(test)]
#[path = "selector_tests.rs"]
mod selector_tests;
