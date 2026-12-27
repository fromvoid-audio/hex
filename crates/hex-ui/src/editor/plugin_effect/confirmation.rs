//! Playback-interruption confirmation modal state, focus handling, and overlay
//! rendering for live-mode device and track edits.

use super::*;
use gpui::{Div, div, prelude::*, rgb};
use hex_session::service::{DeviceInsertConfirmation, GraphEditOperation, ResidentGraphSubmission};

pub(super) fn device_confirmation_title(operation: GraphEditOperation) -> &'static str {
    match operation {
        GraphEditOperation::InsertDevice => "interrupt playback to insert this device?",
        GraphEditOperation::ReplaceDevice => "interrupt playback to replace this device?",
        GraphEditOperation::RemoveDevice => "interrupt playback to remove this device?",
        GraphEditOperation::MoveDevice => "interrupt playback to move devices?",
        GraphEditOperation::MoveTrack => "interrupt playback to move this track?",
        GraphEditOperation::PowerDevice => "interrupt playback to change device power?",
        GraphEditOperation::RouteSidechain => "interrupt playback to change sidechain routing?",
        GraphEditOperation::RemoveTrack => "interrupt playback to remove this track?",
        GraphEditOperation::RestoreTrack => "interrupt playback to undo track removal?",
    }
}

impl DeviceConfirmation {
    pub(in super::super) fn new(offer: DeviceInsertConfirmation) -> Self {
        Self {
            offer,
            modal_focus: None,
            action_focus: None,
            focused_once: false,
            previous_focus: None,
        }
    }

    fn owns_focus_handle(&self, handle: &gpui::FocusHandle) -> bool {
        self.modal_focus.as_ref().is_some_and(|own| own == handle)
            || self
                .action_focus
                .as_ref()
                .is_some_and(|handles| handles.iter().any(|own| own == handle))
    }

    fn has_focus(&self, window: &Window) -> bool {
        self.modal_focus
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window))
            || self
                .action_focus
                .as_ref()
                .is_some_and(|handles| handles.iter().any(|handle| handle.is_focused(window)))
    }
}

impl EditorView {
    pub(in super::super) fn install_device_confirmation(
        &mut self,
        offer: DeviceInsertConfirmation,
    ) {
        if !self.live_mode_enabled() {
            if offer.is_pending() {
                let _ = offer.proceed();
            }
            return;
        }
        let previous_focus = self
            .device_panel
            .insert_confirmation
            .as_ref()
            .and_then(|current| current.previous_focus.clone());
        let mut next = DeviceConfirmation::new(offer);
        next.previous_focus = previous_focus;
        self.device_panel.confirmation_restore_focus = None;
        self.device_panel.insert_confirmation = Some(next);
    }

    pub(in super::super) fn clear_device_confirmation_on_project_replace(&mut self) {
        if let Some(confirmation) = self.device_panel.insert_confirmation.take() {
            let mut retired = Vec::with_capacity(3);
            if let Some(modal) = &confirmation.modal_focus {
                retired.push(modal.clone());
            }
            if let Some(actions) = &confirmation.action_focus {
                retired.extend(actions.iter().cloned());
            }
            self.device_panel.confirmation_restore_focus = Some(DeviceConfirmationFocusRestore {
                target: self.focus.clone(),
                retired,
            });
        }
    }

    pub(in super::super) fn restore_device_confirmation_focus(
        &mut self,
        window: &mut Window,
        cx: &App,
    ) {
        if self.device_panel.insert_confirmation.is_none()
            && let Some(restore) = self.device_panel.confirmation_restore_focus.take()
            && (window.focused(cx).is_none()
                || restore
                    .retired
                    .iter()
                    .any(|handle| handle.is_focused(window)))
        {
            restore.target.focus(window);
        }
    }

    pub(in super::super) fn reconcile_device_insert_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pending) = self
            .device_panel
            .insert_confirmation
            .as_ref()
            .map(|confirmation| confirmation.offer.is_pending())
        else {
            return false;
        };
        if !pending {
            let retired = self.device_panel.insert_confirmation.take();
            if let Some(confirmation) = retired
                && (confirmation.has_focus(window) || window.focused(cx).is_none())
            {
                let target = confirmation
                    .previous_focus
                    .clone()
                    .unwrap_or_else(|| self.focus.clone());
                target.focus(window);
            }
            self.device_panel.confirmation_restore_focus = None;
            return false;
        }
        if self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.update_preparing()
        {
            if let Some(confirmation) = self.device_panel.insert_confirmation.as_mut() {
                confirmation.focused_once = false;
            }
            return false;
        }
        true
    }

    pub(in super::super) fn device_insert_confirmation_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if !self.reconcile_device_insert_confirmation(window, cx) {
            return None;
        }
        let confirmation = self.device_panel.insert_confirmation.as_mut()?;
        let title = device_confirmation_title(confirmation.offer.operation());
        // Keep the choice on the editor through repaint and native focus
        // changes. Only the matching button/key action answers the worker's offer.
        let submission = confirmation.offer.submission();
        let modal_focus = confirmation
            .modal_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone();
        let [cancel_focus, proceed_focus] = confirmation
            .action_focus
            .get_or_insert_with(|| {
                std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true))
            })
            .clone();
        if !confirmation.focused_once {
            if confirmation.previous_focus.is_none() {
                confirmation.previous_focus = window
                    .focused(cx)
                    .filter(|handle| !confirmation.owns_focus_handle(handle));
            }
            cancel_focus.focus(window);
            confirmation.focused_once = true;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let actions = [false, true].map(|proceed| {
            let (label, id, focus) = if proceed {
                (
                    "proceed",
                    "device-insert-confirmation-proceed",
                    &proceed_focus,
                )
            } else {
                ("cancel", "device-insert-confirmation-cancel", &cancel_focus)
            };
            hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                .id(id)
                .debug_selector(move || id.into())
                .h(px(24.0))
                .px_3()
                .border_1()
                .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                .track_focus(focus)
                .key_context("hex_plugin_proposal")
                .focus(move |style| {
                    style
                        .border_1()
                        .border_color(rgb(active_theme.color(theme::PaletteRole::Text)))
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.answer_device_confirmation(submission, proceed, window, cx);
                }))
                .on_action(
                    cx.listener(move |view, _: &ActivatePluginProposal, window, cx| {
                        view.answer_device_confirmation(submission, proceed, window, cx);
                    }),
                )
        });
        let key_cancel_focus = cancel_focus.clone();
        let key_proceed_focus = proceed_focus.clone();
        let card = div()
            .id("device-insert-confirmation")
            .debug_selector(|| "device-insert-confirmation".into())
            .w(px(420.0))
            .max_w_full()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
            .text_xs()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(theme::text(title)),
            )
            .child(
                div()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(
                        "proceeding will noticeably interrupt playback: audio fades briefly \
                         and resumes from the same position, and held notes or effect tails \
                         may reset.",
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .children(actions),
            );
        Some(
            div()
                .modal_mouse()
                .id("device-insert-confirmation-modal")
                .debug_selector(|| "device-insert-confirmation-modal".into())
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active_theme))
                .track_focus(&modal_focus)
                .key_context("hex_device_confirmation")
                .on_action(
                    cx.listener(move |view, _: &CancelDeviceConfirmation, window, cx| {
                        view.answer_device_confirmation(submission, false, window, cx);
                    }),
                )
                .on_key_down(
                    cx.listener(move |view, event: &gpui::KeyDownEvent, window, cx| {
                        let modifiers = &event.keystroke.modifiers;
                        let plain = !modifiers.modified();
                        let tab_modifiers = !modifiers.control
                            && !modifiers.alt
                            && !modifiers.platform
                            && !modifiers.function;
                        match event.keystroke.key.as_str() {
                            "escape" if plain => {
                                cx.stop_propagation();
                                view.answer_device_confirmation(submission, false, window, cx);
                            }
                            "tab" if tab_modifiers => {
                                if key_cancel_focus.is_focused(window) {
                                    key_proceed_focus.focus(window);
                                } else {
                                    key_cancel_focus.focus(window);
                                }
                                cx.notify();
                                cx.stop_propagation();
                            }
                            "enter" if plain => {
                                cx.stop_propagation();
                                if key_proceed_focus.is_focused(window) {
                                    view.answer_device_confirmation(submission, true, window, cx);
                                } else if key_cancel_focus.is_focused(window) {
                                    view.answer_device_confirmation(submission, false, window, cx);
                                }
                            }
                            _ => {
                                cx.stop_propagation();
                            }
                        }
                    }),
                )
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
    }

    fn answer_device_confirmation(
        &mut self,
        submission: ResidentGraphSubmission,
        proceed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(confirmation) = self.device_panel.insert_confirmation.as_ref()
            && confirmation.offer.submission() == submission
            && confirmation.offer.is_pending()
        {
            if proceed {
                confirmation.offer.proceed();
            } else {
                confirmation.offer.cancel();
            }
            let retired = self.device_panel.insert_confirmation.take();
            self.device_panel.confirmation_restore_focus = None;
            let target = retired
                .and_then(|confirmation| confirmation.previous_focus.clone())
                .unwrap_or_else(|| self.focus.clone());
            target.focus(window);
            cx.notify();
        }
        cx.stop_propagation();
    }
}
