//! A mapping control has its own hit target, keyboard focus and accessible
//! action. The scope and the slot body never start a mapping gesture.
use super::super::*;

struct State {
    focus: gpui::FocusHandle,
    lifetime: gpui::AccessibilityLifetime,
}

#[derive(IntoElement)]
pub(super) struct MapButton {
    editor: gpui::WeakEntity<EditorView>,
    generation: u64,
    device: DeviceId,
    output: MappingOutput,
    key: SharedString,
    armed: bool,
    name: SharedString,
    color: u32,
    icon: AnyElement,
    slot_focus: Option<gpui::FocusHandle>,
}

impl MapButton {
    pub(super) fn new(
        view: &EditorView,
        cx: &mut Context<EditorView>,
        device: DeviceId,
        output: MappingOutput,
        key: String,
        color: u32,
    ) -> Self {
        let armed = view.device_panel.mapping_source == Some((device, output));
        let style = theme::device_style(&*cx, theme::DeviceStyleRole::Control);
        let source = view
            .state
            .as_ref()
            .and_then(|s| s.project.device(device))
            .and_then(|d| {
                d.modulation()
                    .sources()
                    .iter()
                    .find(|s| s.id == output.source)
            });
        let label = source
            .and_then(|s| SourceKind::from_state(&s.state))
            .map_or("source", SourceKind::label);
        let name = theme::text(format!(
            "{} {label} · output {}",
            if armed { "stop mapping" } else { "map" },
            output.output.value()
        ));
        Self {
            editor: cx.weak_entity(),
            generation: view.project_generation,
            device,
            output,
            key: key.into(),
            armed,
            name,
            color,
            icon: live::map_icon(
                view,
                cx,
                device,
                output,
                if armed { style.rail } else { color },
            ),
            slot_focus: None,
        }
    }

    pub(super) fn in_slot(mut self, focus: gpui::FocusHandle) -> Self {
        self.slot_focus = Some(focus);
        self
    }
}

impl gpui::RenderOnce for MapButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            editor,
            generation,
            device,
            output,
            key,
            armed,
            name,
            color,
            icon,
            slot_focus,
        } = self;
        let owner = window.use_keyed_state(key.clone(), cx, |_, cx| State {
            focus: cx.focus_handle().tab_stop(true).tab_index(0),
            lifetime: gpui::AccessibilityLifetime::default(),
        });
        let state = owner.read(cx);
        let focus = state.focus.clone();
        let in_slot = slot_focus.is_some();
        let descriptor = gpui::AccessibilityDescriptor {
            id: gpui::AccessibilityId(owner.entity_id().as_u64()),
            revision: u64::from(armed),
            lifetime: state.lifetime.weak(),
            name: name.clone(),
            value: gpui::AccessibilityValue::Toggle(armed),
            enabled: true,
            focused: focus.is_focused(window),
            status: None,
        };
        let return_focus = slot_focus.unwrap_or_else(|| focus.clone());
        let press = move |window: &mut Window, cx: &mut App| {
            editor
                .update(cx, |view, cx| {
                    if view.project_generation != generation
                        || (view.device_panel.mapping_source == Some((device, output))) != armed
                    {
                        return false;
                    }
                    let Some(source) = view
                        .state
                        .as_ref()
                        .and_then(|s| s.project.device(device))
                        .and_then(|d| {
                            d.modulation()
                                .sources()
                                .iter()
                                .find(|s| output.valid_for(s))
                        })
                    else {
                        return false;
                    };
                    let reveal = in_slot
                        && SourceKind::from_state(&source.state)
                            .is_some_and(super::slots::is_macro_kind);
                    return_focus.focus(window);
                    toggle_mapping(view, device, output);
                    if reveal {
                        window.dispatch_action(Box::new(hex_widgets::ShowModulators), cx);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false)
        };
        let mouse = press.clone();
        let keyboard = press.clone();
        let style = theme::device_style(&*cx, theme::DeviceStyleRole::Control);
        div()
            .id(ElementId::Name(key.clone()))
            .debug_selector(move || key.to_string())
            .when(in_slot, |e| e.size_full())
            .when(!in_slot, |e| e.w(px(25.)).h(px(15.)).rounded(px(2.)))
            .track_focus(&focus)
            .cursor_pointer()
            .bg(rgb(if armed { color } else { style.rail }))
            .focus(move |s| s.border_1().border_color(rgb(style.focus_marker)))
            .child(icon)
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control(name.clone()),
                    description: "click to start or stop assigning this output".into(),
                })
                .into()
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                mouse(window, cx);
            })
            .on_key_down(move |event, window, cx| {
                let key = &event.keystroke;
                if key.modifiers.platform || key.modifiers.control || key.modifiers.alt {
                    return;
                }
                match key.key.as_str() {
                    "tab" if key.modifiers.shift => window.focus_prev(),
                    "tab" => window.focus_next(),
                    "space" | "enter" => {
                        keyboard(window, cx);
                    }
                    "escape" if armed => {
                        keyboard(window, cx);
                    }
                    _ => return,
                }
                cx.stop_propagation();
            })
            .accessibility(descriptor, move |request, window, cx| {
                match request.action {
                    gpui::AccessibilityAction::Focus => {
                        focus.focus(window);
                        true
                    }
                    gpui::AccessibilityAction::Press if request.revision == u64::from(armed) => {
                        press(window, cx)
                    }
                    _ => false,
                }
            })
    }
}
