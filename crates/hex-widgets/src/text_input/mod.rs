//! Native single-line text entry with pointer selection, UTF-16 IME and clipboard.
//! Search mode normalizes typed queries through the supplied text case; value mode
//! preserves source spelling while rendering through that case. Callers own domain
//! validation, canonical commits and external content. Only search reserves a clear
//! action slot; its accessibility receipt cannot edit a newer composition.
//! Pointer selection uses the shared Window lease, independently of content or
//! canonical edit acknowledgements. Input loss clears only the held anchor;
//! newer text/IME drafts and the last valid selection remain owned by this field.
mod input;
#[cfg(test)]
mod name_case_tests;
mod render;
#[cfg(test)]
mod tests;

#[cfg(test)]
use render::TextInputElement;

use crate::text_edit_core::{TextEditCore, TextEditPolicy};
use crate::{ActionStyle, ControlStyle, TextCase, TextClickSelection, action};
use gpui::{
    App, Bounds, Context, EntityInputHandler, FocusHandle, Focusable, MouseButton, Pixels,
    ShapedLine, Window, div, prelude::*, px,
};
use input::MouseSelection;
use std::ops::Range;

/// Search queries and case-preserving source values share one input implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInputKind {
    Search,
    Value,
}

/// Caller-supplied typography, labels and bounds. The native editor does not own
/// names, filters, project validation or persistence. Styles come from the owner.
#[derive(Clone)]
pub struct TextInputConfig {
    pub id: gpui::SharedString,
    pub kind: TextInputKind,
    pub style: ControlStyle,
    pub action_style: ActionStyle,
    pub font_family: gpui::SharedString,
    pub placeholder: gpui::SharedString,
    pub clear_name: gpui::SharedString,
    pub clear_glyph: gpui::SharedString,
    /// Maximum resulting bytes admitted from native typing/paste/composition.
    /// External state still belongs to its validating owner.
    pub max_bytes: usize,
}

/// Native text/composition edits and explicit clear notify the owner. Caret-only
/// changes and external set_text only repaint; this is not a canonical commit.
#[derive(Clone, Copy, Debug)]
pub struct TextInputChanged;

impl gpui::EventEmitter<TextInputChanged> for TextInput {}

/// Install text editing once; the containing app retains Enter/Escape/navigation.
pub fn bind_text_input_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("backspace", TextBackspace, Some("hex_text_input")),
        gpui::KeyBinding::new("delete", TextDelete, Some("hex_text_input")),
        gpui::KeyBinding::new("left", TextLeft, Some("hex_text_input")),
        gpui::KeyBinding::new("right", TextRight, Some("hex_text_input")),
        gpui::KeyBinding::new("shift-left", TextSelectLeft, Some("hex_text_input")),
        gpui::KeyBinding::new("shift-right", TextSelectRight, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-a", TextSelectAll, Some("hex_text_input")),
        gpui::KeyBinding::new("home", TextHome, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-left", TextHome, Some("hex_text_input")),
        gpui::KeyBinding::new("end", TextEnd, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-right", TextEnd, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-v", TextPaste, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-c", TextCopy, Some("hex_text_input")),
        gpui::KeyBinding::new("secondary-x", TextCut, Some("hex_text_input")),
    ]);
}

gpui::actions!(
    hex_text_input,
    [
        TextBackspace,
        TextDelete,
        TextLeft,
        TextRight,
        TextSelectLeft,
        TextSelectRight,
        TextSelectAll,
        TextHome,
        TextEnd,
        TextPaste,
        TextCopy,
        TextCut,
    ]
);

pub struct TextInput {
    edit: TextEditCore,
    caret_activity: u64,
    config: TextInputConfig,
    enabled: bool,
    tab_navigation: bool,
    preserve_source: bool,
    focus: FocusHandle,
    mouse_selection: Option<MouseSelection>,
    text_click: TextClickSelection,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    last_origin_x: Option<Pixels>,
    // Display-only semantic receipt; filtering still reads `edit.text()` directly.
    // Revisions distinguish native button actions from an older text/composition.
    clear_accessibility_lifetime: gpui::AccessibilityLifetime,
    clear_accessibility_revision: Option<u64>,
    clear_accessibility_source: (String, Option<Range<usize>>),
}

impl TextInput {
    pub fn new(cx: &mut Context<Self>, config: TextInputConfig) -> Self {
        Self {
            edit: TextEditCore::default(),
            caret_activity: 0,
            preserve_source: config.kind == TextInputKind::Value,
            config,
            enabled: true,
            tab_navigation: false,
            focus: cx.focus_handle(),
            mouse_selection: None,
            text_click: TextClickSelection::default(),
            last_layout: None,
            last_bounds: None,
            last_origin_x: None,
            clear_accessibility_lifetime: gpui::AccessibilityLifetime::default(),
            clear_accessibility_revision: Some(0),
            clear_accessibility_source: (String::new(), None),
        }
    }

    pub fn text(&self) -> &str {
        self.edit.text()
    }

    /// Installs caller-validated external state, preserving its bytes and casing.
    /// Repaints without emitting a native edit notification.
    pub fn set_text(&mut self, content: &str, cx: &mut Context<Self>) {
        let had_mouse = self.mouse_selection.is_some();
        let edit_changed = self.edit.set_text_collapsed_end(content);
        self.text_click.clear();
        if edit_changed || had_mouse {
            self.mouse_selection = None;
            cx.notify();
        }
    }

    pub fn select_all_text(&mut self, cx: &mut Context<Self>) {
        self.edit.select_all();
        cx.notify();
    }

    pub fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.enabled != enabled {
            self.enabled = enabled;
            self.focus = self
                .focus
                .clone()
                .tab_index(0)
                .tab_stop(self.tab_navigation && enabled);
            self.mouse_selection = None;
            self.edit.unmark_text();
            cx.notify();
        }
    }

    pub fn set_tab_navigation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.tab_navigation != enabled {
            self.tab_navigation = enabled;
            self.focus = self
                .focus
                .clone()
                .tab_index(0)
                .tab_stop(enabled && self.enabled);
            cx.notify();
        }
    }

    pub fn set_external_style(
        &mut self,
        style: ControlStyle,
        action_style: ActionStyle,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let style = style.validate()?;
        if self.config.style != style || self.config.action_style != action_style {
            self.config.style = style;
            self.config.action_style = action_style;
            cx.notify();
        }
        Ok(())
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn focus(&self, window: &mut Window) {
        if self.enabled {
            self.focus.focus(window);
        }
    }

    pub fn focus_and_select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mouse_selection = None;
        self.text_click.clear();
        self.focus(window);
        self.unmark_text(window, cx);
        self.select_all(&TextSelectAll, window, cx);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.mouse_selection = None;
        self.text_click.clear();
        self.edit.clear();
        cx.emit(TextInputChanged);
        cx.notify();
    }

    /// Most recent shaped display text; source spelling remains available via text.
    pub fn painted_text(&self) -> Option<&str> {
        self.last_layout.as_ref().map(|line| line.text.as_ref())
    }

    pub(super) fn edit_policy(&self) -> TextEditPolicy {
        TextEditPolicy {
            max_bytes: self.config.max_bytes,
            normalize_case: if self.preserve_source {
                TextCase::Preserve
            } else {
                self.config.style.text_case
            },
            reject_control_chars: self.preserve_source,
            reject_marked_line_breaks: true,
        }
    }

    pub(super) fn has_committed_search_text(&self) -> bool {
        self.enabled
            && !self.preserve_source
            && !self.edit.is_empty()
            && self
                .edit
                .marked()
                .is_none_or(|marked| marked.start > 0 || marked.end < self.edit.len())
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_committed_search_text() {
            self.clear(cx);
            self.focus(window);
        }
    }

    pub(super) fn clear_search_slot(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let marked = self.edit.marked();
        if self.clear_accessibility_source.0 != self.edit.text()
            || self.clear_accessibility_source.1 != marked
        {
            // Exhaustion retires native actions rather than reusing a receipt;
            // ordinary pointer/text input remains available on the actual owner.
            self.clear_accessibility_revision = self
                .clear_accessibility_revision
                .and_then(|revision| revision.checked_add(1));
            self.clear_accessibility_source = (self.edit.text().to_owned(), marked);
        }
        let active = self.enabled && self.has_committed_search_text();
        div()
            .debug_selector({
                let id = format!("{}-clear-slot", self.config.id);
                move || id.clone()
            })
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .children(active.then(|| {
                let button = action(self.config.clear_glyph.clone(), self.config.action_style)
                    .id(gpui::SharedString::from(format!(
                        "{}-clear",
                        self.config.id
                    )))
                    .debug_selector({
                        let id = format!("{}-clear", self.config.id);
                        move || id.clone()
                    })
                    .size(px(14.0))
                    .tooltip({
                        let label = self.config.clear_name.clone();
                        let style = self.config.style;
                        let font = self.config.font_family.clone();
                        move |_, cx| {
                            cx.new(|_| render::InputTooltip {
                                label: label.clone(),
                                style,
                                font: font.clone(),
                            })
                            .into()
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|input, _, window, cx| {
                            cx.stop_propagation();
                            input.clear_search(window, cx);
                        }),
                    );
                let Some(revision) = self.clear_accessibility_revision else {
                    return button;
                };
                let entity = cx.entity();
                let owner = entity.downgrade();
                let source = self.clear_accessibility_source.clone();
                button.accessibility(
                    gpui::AccessibilityDescriptor {
                        id: gpui::AccessibilityId(entity.entity_id().as_u64()),
                        revision,
                        lifetime: self.clear_accessibility_lifetime.weak(),
                        name: self.config.clear_name.clone(),
                        value: gpui::AccessibilityValue::Button,
                        enabled: true,
                        focused: self.focus.is_focused(window),
                        status: None,
                    },
                    move |request, window, cx| {
                        owner
                            .update(cx, |input, cx| {
                                if input.clear_accessibility_revision != Some(request.revision)
                                    || (input.edit.text(), input.edit.marked())
                                        != (source.0.as_str(), source.1.clone())
                                    || !input.has_committed_search_text()
                                {
                                    return false;
                                }
                                match request.action {
                                    gpui::AccessibilityAction::Focus => input.focus(window),
                                    gpui::AccessibilityAction::Press => {
                                        input.clear_search(window, cx)
                                    }
                                    _ => return false,
                                }
                                true
                            })
                            .unwrap_or(false)
                    },
                )
            }))
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
