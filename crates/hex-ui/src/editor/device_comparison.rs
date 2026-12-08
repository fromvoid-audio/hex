//! Shared authored A/B controls and capture-phase keyboard ownership.
use super::{EditorView, context_menu::EditorContextAction, device_panel};
use crate::context_menu::{MenuItem, PopupMenu};
use crate::theme;
use gpui::{Context, Div, MouseButton, Pixels, Point, Stateful, Window, div, prelude::*, px, rgb};
use hex_engine::NativeDeviceClass;
use hex_project::{DeviceComparisonAction as Action, DeviceId, DeviceVariant as Slot};
use hex_session::{
    device_gesture::GestureTarget,
    service::{Request, preset::Owner},
};

#[derive(Clone, Copy)]
pub(super) struct Intent {
    owner: Owner,
    panel: device_panel::DevicePanelOwner,
    expected: Slot,
    action: Action,
}

fn intent(
    view: &EditorView,
    device: DeviceId,
    class: NativeDeviceClass,
    action: Action,
) -> Option<Intent> {
    let target = super::device_action_owner::Target::capture(view, device, class)?;
    let entry = view.state.as_ref()?.project.device(device)?;
    Some(Intent {
        owner: target.owner,
        panel: target.panel,
        expected: entry.active_variant(),
        action,
    })
}

pub(super) fn current(view: &EditorView, target: &Intent) -> bool {
    intent(view, target.owner.device, target.owner.class, target.action).is_some_and(|now| {
        now.owner.project_generation == target.owner.project_generation
            && now.owner.revision == target.owner.revision
            && now.owner.type_id == target.owner.type_id
            && now.panel == target.panel
            && now.expected == target.expected
    })
}

pub(super) fn actions(
    view: &EditorView,
    device: &hex_project::Device,
    class: NativeDeviceClass,
    selected: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let Some(target) = intent(view, device.id(), class, Action::Switch) else {
        return div();
    };
    let label = match target.expected {
        Slot::A => "a",
        Slot::B => "b",
    };
    let id = device.id();
    let control_id = format!("device-comparison-{}", id.value());
    let active_theme = theme::ActiveTheme::get(cx);
    let button = if target.owner.type_id == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
        device_panel::segment_button(
            active_theme,
            control_id,
            label,
            "click to switch · right-click to copy",
            theme::DeviceActionRole::Normal,
            selected,
        )
    } else {
        // The letter and its position both identify the installed slot. The
        // entire rail remains a single switch, including the unfilled half.
        let active = theme::device_segment_style(active_theme, true);
        let rail = hex_widgets::action_surface(theme::device_segment_style(active_theme, false))
            .w(px(hex_widgets::DEVICE_FRAME_HEADER_WIDTH
                - 2.0 * hex_widgets::DEVICE_FRAME_HEADER_PADDING))
            .h(px(hex_widgets::DEVICE_HEADER_ACTION_SIZE))
            .when_else(
                target.expected == Slot::A,
                |rail| rail.justify_start(),
                |rail| rail.justify_end(),
            )
            .child(
                div()
                    .debug_selector(move || format!("device-comparison-thumb-{}", id.value()))
                    .w(px(10.0))
                    .h_full()
                    .rounded(px(hex_widgets::CONTROL_CORNER_RADIUS))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(rgb(active.background))
                    .text_color(rgb(active.text))
                    .text_size(px(10.0))
                    .child(theme::text(label)),
            );
        device_panel::button_details(
            rail,
            control_id,
            "click to switch · right-click to copy · , selects a · . selects b · ; copies active · opt-, copies a to b · opt-. copies b to a",
        )
    };
    let control = button
        .on_click(cx.listener(move |view, _, _, cx| {
            view.perform_device_comparison(target, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                view.open_device_comparison_menu(target, event.position, window, cx);
            }),
        );
    div().child(control)
}

/// Source housings have no chain drag target to select and focus their device.
pub(super) fn source_title(
    device: DeviceId,
    label: impl AsRef<str>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let selector = format!("device-title-{}", device.value());
    div()
        .id(gpui::ElementId::Name(selector.clone().into()))
        .debug_selector(move || selector.clone())
        .child(theme::text(label))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, _, window, cx| {
                view.device_panel.select_only(Some(device));
                view.device_panel.focus_action_card(device, window, cx);
                cx.notify();
            }),
        )
}

fn gesture_device(target: GestureTarget) -> Option<DeviceId> {
    match target {
        GestureTarget::DeviceParameter { device, .. }
        | GestureTarget::DeviceParameterPair { device, .. }
        | GestureTarget::DeviceParameterSnapshot { device }
        | GestureTarget::EqNodeCreation { device } => Some(device),
        GestureTarget::MainGain
        | GestureTarget::TrackGain { .. }
        | GestureTarget::TrackGains { .. }
        | GestureTarget::TrackBalance { .. }
        | GestureTarget::ReturnGain { .. }
        | GestureTarget::ReturnSend { .. }
        | GestureTarget::PluginParameter { .. } => None,
    }
}

fn is_text_input_focused(view: &EditorView, window: &Window, cx: &gpui::App) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("hex_text_input") || context.contains("hex_text_editing"))
        || view.device_panel.has_pending_text_edit(cx)
        || device_panel::source_naming(view)
}

fn comparison_target_device(
    view: &EditorView,
    window: &Window,
    cx: &gpui::App,
) -> Option<(DeviceId, NativeDeviceClass)> {
    if !view.audio_detail.clip_view_open || !view.device_panel.active {
        return None;
    }
    let state = view.state.as_ref()?;
    let panel = view.device_panel.owner?;
    let resolve = |device: DeviceId| {
        super::device_action_owner::device_class_in_panel(panel, &state.project, device)
            .map(|class| (device, class))
    };

    // 1. An active native parameter adjustment (drag, pair/group drag, slope
    //    scroll, node creation, harmonics paint) always routes A/B to its owner.
    if let Some(device) = view
        .device_panel
        .gesture
        .snapshot()
        .and_then(|snapshot| gesture_device(snapshot.target))
        && let Some(found) = resolve(device)
    {
        return Some(found);
    }

    // 2. Focused sibling device overlay (EQ / EQ8 ResponseGraph) or focused
    //    device card / non-text-editing descendant parameter control.
    view.device_panel
        .focused_device(window, cx)
        .and_then(resolve)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ComparisonShortcut {
    Select(Slot),
    CopyFrom(Slot),
    CopyActive,
}

fn comparison_shortcut(event: &gpui::KeyDownEvent) -> Option<ComparisonShortcut> {
    let modifiers = event.keystroke.modifiers;
    match event.keystroke.key.as_str() {
        "," if !modifiers.modified() => Some(ComparisonShortcut::Select(Slot::A)),
        "." if !modifiers.modified() => Some(ComparisonShortcut::Select(Slot::B)),
        "," if modifiers == gpui::Modifiers::alt() => Some(ComparisonShortcut::CopyFrom(Slot::A)),
        "." if modifiers == gpui::Modifiers::alt() => Some(ComparisonShortcut::CopyFrom(Slot::B)),
        ";" if !modifiers.modified() => Some(ComparisonShortcut::CopyActive),
        _ => None,
    }
}

impl EditorView {
    /// Handle `,`, `.`, `;`, `alt-,`, and `alt-.` A/B comparison shortcuts in
    /// capture phase so they take precedence over any device parameter
    /// adjustment (including sibling-mounted EQ/EQ8 response graphs, dial
    /// drags, bar editors, and knobs), yielding only to text input fields
    /// and blocking modals.
    pub(in crate::editor) fn handle_device_comparison_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(shortcut) = comparison_shortcut(event) else {
            return false;
        };
        if is_text_input_focused(self, window, cx)
            || self.active_overlay_kind().is_some()
            || self.has_strict_blocking_modal()
        {
            return false;
        }
        let Some((device, class)) = comparison_target_device(self, window, cx) else {
            return false;
        };
        let Some(live) = intent(self, device, class, Action::Switch) else {
            return false;
        };
        if live.owner.type_id == hex_lattice_contract::VST3_DEVICE_TYPE_ID {
            return false;
        }
        let action = match shortcut {
            ComparisonShortcut::Select(slot) => (slot != live.expected).then_some(Action::Switch),
            ComparisonShortcut::CopyFrom(slot) => Some(Action::CopyFrom(slot)),
            ComparisonShortcut::CopyActive => Some(Action::CopyFrom(live.expected)),
        };
        if !event.is_held
            && let Some(action) = action
        {
            self.perform_device_comparison(Intent { action, ..live }, cx);
        }
        true
    }

    fn comparison_blocked_by_modal_or_recording(&self) -> bool {
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.preset_dialog_open
            || self.has_blocking_overlay()
            || self.any_recording_blocks_edits()
    }

    fn comparison_ready(
        &mut self,
        target: Intent,
        allow_active_gesture: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !current(self, &target) {
            self.error = Some("device comparison changed · retry from the current device".into());
            cx.notify();
            return false;
        }
        if self.comparison_blocked_by_modal_or_recording() {
            self.error = Some("finish the current action before comparing device settings".into());
            cx.notify();
            return false;
        }
        let has_unrelated_pending = !self.pending_requests.is_empty()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.settings.tuning.client.has_pending_requests()
            || self.settings.tuning.client.snapshot().is_some()
            || if allow_active_gesture {
                self.worker_requests_pending > 1
                    || (self.worker_requests_pending != 0
                        && self.device_panel.gesture.snapshot().is_none())
            } else {
                self.worker_requests_pending != 0 || self.device_panel.gesture.snapshot().is_some()
            };
        if has_unrelated_pending {
            self.error =
                Some("device edit is still applying · retry comparison when finished".into());
            cx.notify();
            return false;
        }
        if !device_panel::finalize_controls(self, cx) {
            return false;
        }
        if allow_active_gesture {
            // Finalizing a live parameter drag leaves its terminal in `device_panel.gesture`
            // so `enqueue_device_barrier` can serialize `CompareDevice` directly behind it.
            if self.device_panel.gesture.snapshot().is_none()
                && (self.worker_requests_pending != 0
                    || !self.pending_requests.is_empty()
                    || !self.device_panel.gesture_barriers.is_empty())
            {
                self.error =
                    Some("device edit is still applying · retry comparison when finished".into());
                cx.notify();
                return false;
            }
        } else if self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.device_panel.gesture.snapshot().is_some()
        {
            self.error =
                Some("device edit is still applying · retry comparison when finished".into());
            cx.notify();
            return false;
        }
        true
    }

    pub(super) fn perform_device_comparison(&mut self, target: Intent, cx: &mut Context<Self>) {
        if self.comparison_ready(target, true, cx) {
            let request = Request::CompareDevice {
                owner: target.owner,
                expected: target.expected,
                action: target.action,
            };
            if self.device_panel.gesture.snapshot().is_some() {
                self.enqueue_device_barrier(request);
            } else {
                self.enqueue(request);
            }
            cx.notify();
        }
    }

    fn open_device_comparison_menu(
        &mut self,
        target: Intent,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.comparison_ready(target, false, cx) {
            return;
        }
        let card_focus = self
            .device_panel
            .comparison_return_focus(target.owner.device, window, cx);
        self.device_panel.select_only(Some(target.owner.device));
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus)
            .or_else(|| window.focused(cx));
        let previous_focus = card_focus.or(previous_focus);
        let focus = cx.focus_handle();
        focus.focus(window);
        let labels = match target.expected {
            Slot::A => ["switch to b", "copy a to b"],
            Slot::B => ["switch to a", "copy b to a"],
        };
        self.interaction.context_menu = Some(PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            icon_grid: None,
            position,
            selected: 0,
            focus,
            previous_focus,
            items: [Action::Switch, Action::CopyToInactive]
                .into_iter()
                .zip(labels)
                .map(|(action, label)| MenuItem {
                    label,
                    swatch: None,
                    checked: false,
                    action: EditorContextAction::DeviceComparison(Intent { action, ..target }),
                })
                .collect(),
        });
        cx.notify();
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::{ComparisonShortcut, comparison_shortcut};
    use hex_project::DeviceVariant as Slot;

    fn key_down(stroke: &str) -> gpui::KeyDownEvent {
        gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(stroke).expect("valid keystroke"),
            is_held: false,
        }
    }

    #[test]
    fn comparison_shortcut_maps_select_copy_and_active_copy_keys() {
        assert_eq!(
            comparison_shortcut(&key_down(",")),
            Some(ComparisonShortcut::Select(Slot::A))
        );
        assert_eq!(
            comparison_shortcut(&key_down(".")),
            Some(ComparisonShortcut::Select(Slot::B))
        );
        assert_eq!(
            comparison_shortcut(&key_down(";")),
            Some(ComparisonShortcut::CopyActive)
        );
        assert_eq!(
            comparison_shortcut(&key_down("alt-,")),
            Some(ComparisonShortcut::CopyFrom(Slot::A))
        );
        assert_eq!(
            comparison_shortcut(&key_down("alt-.")),
            Some(ComparisonShortcut::CopyFrom(Slot::B))
        );
        for ignored in [
            "shift-;", "alt-;", "cmd-;", "ctrl-;", "cmd-,", "cmd-.", "p", ":",
        ] {
            assert_eq!(
                comparison_shortcut(&key_down(ignored)),
                None,
                "{ignored} must not trigger a device comparison shortcut"
            );
        }
    }
}
