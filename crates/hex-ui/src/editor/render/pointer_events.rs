//! Root pointer, drag-move, modifier, and raw keyboard event handlers.

use super::super::EditorView;
use gpui::{Context, MouseButton, MouseUpEvent, prelude::*};

fn primary_track_hotkey_blocked_by_context(
    context_stack: &[gpui::KeyContext],
    allow_numeric_text_edit: bool,
) -> bool {
    let numeric_control = allow_numeric_text_edit
        && context_stack
            .iter()
            .any(|context| context.contains("hex_numeric_control"));
    context_stack.iter().any(|context| {
        context.contains("hex_text_input")
            || context.contains("hex_browser_search")
            || context.contains("hex_update_preparing")
            || context.contains("hex_device_confirmation")
            || context.contains("hex_missing_media")
            || context.contains("hex_issue_report")
            || context.contains("hex_device_picker")
            || (context.contains("hex_text_editing") && !numeric_control)
    })
}

/// True when a focused context stack owns `\` (free-text entry or blocking modal)
/// and must not toggle track mute. Numeric parameter controls (including inline
/// numeric entry, which never accepts `\`) do not block track mute.
pub(in crate::editor) fn mute_key_blocked_by_context(context_stack: &[gpui::KeyContext]) -> bool {
    primary_track_hotkey_blocked_by_context(context_stack, true)
}

/// True when `keystroke` is unmodified `shift-r` (global reference/mix A/B toggle).
pub(in crate::editor) fn is_reference_audition_keystroke(keystroke: &gpui::Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    keystroke.key.eq_ignore_ascii_case("r")
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function
}

/// True when a focused context stack is actively editing free text (so typing
/// uppercase `R` must insert a character instead of toggling reference A/B).
/// Non-text panels, overlays, browsers, device controls, and numeric inputs do
/// not block the global `shift-r` reference/mix toggle.
pub(in crate::editor) fn reference_audition_key_blocked_by_context(
    context_stack: &[gpui::KeyContext],
) -> bool {
    let numeric_control = context_stack
        .iter()
        .any(|context| context.contains("hex_numeric_control"));
    context_stack.iter().any(|context| {
        context.contains("hex_text_input")
            || context.contains("hex_browser_search")
            || context.contains("hex_issue_report")
            || (context.contains("hex_text_editing") && !numeric_control)
    })
}

/// True when a focused context stack owns `s` / `shift-s` / `alt-s` (any active
/// text editing — including inline numeric text entry where `s`/`ms`/`st` is
/// typed — or a blocking modal) and must not change track solo. Focused
/// non-editing controls (knobs, sliders, EQ graphs, browser results, piano
/// roll) do not block track solo.
pub(in crate::editor) fn solo_key_blocked_by_context(context_stack: &[gpui::KeyContext]) -> bool {
    primary_track_hotkey_blocked_by_context(context_stack, false)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum SoloShortcut {
    Toggle,
    Isolate,
    ClearAll,
    ToggleLock,
}

impl SoloShortcut {
    pub(in crate::editor) fn action_name(self) -> &'static str {
        match self {
            Self::Toggle => "hex_editor::ToggleSolo",
            Self::Isolate => "hex_editor::IsolateSolo",
            Self::ClearAll => "hex_editor::ClearSolo",
            Self::ToggleLock => "hex_editor::ToggleSoloLock",
        }
    }
}

pub(in crate::editor) fn classify_solo_keystroke(
    keystroke: &gpui::Keystroke,
) -> Option<SoloShortcut> {
    let modifiers = keystroke.modifiers;
    if !keystroke.key.eq_ignore_ascii_case("s")
        || modifiers.platform
        || modifiers.control
        || modifiers.function
    {
        return None;
    }
    match (modifiers.shift, modifiers.alt) {
        (false, false) => Some(SoloShortcut::Isolate),
        (true, false) => Some(SoloShortcut::Toggle),
        (false, true) => Some(SoloShortcut::ClearAll),
        (true, true) => Some(SoloShortcut::ToggleLock),
    }
}

impl EditorView {
    // Capture the physical press so held Option+X cannot remove the next
    // track once the worker acknowledges the original deletion.
    fn handle_remove_tracks_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !event.keystroke.key.eq_ignore_ascii_case("x")
            || event.keystroke.modifiers != gpui::Modifiers::alt()
            || !(self.focus.is_focused(window) || self.focused_header_target(window).is_some())
        {
            return false;
        }
        let contexts = window.context_stack();
        if !contexts
            .iter()
            .any(|context| context.contains("hex_editor"))
            || primary_track_hotkey_blocked_by_context(&contexts, false)
            || self.is_free_text_naming()
        {
            return false;
        }
        if !event.is_held
            && !cx.has_active_drag()
            && self.interaction.time_selection_gesture.is_none()
            && self.interaction.clip_paint_gesture.is_none()
        {
            let _scope = crate::diagnostics::action_scope(cx, "hex_editor::RemoveActiveTracks");
            self.remove_active_tracks(window, cx);
            cx.notify();
        }
        true
    }

    /// Handle Space and Shift+Space transport keys from `EditorView` or a
    /// sibling device overlay without altering keyboard focus.
    pub(in crate::editor) fn handle_space_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if super::super::device_panel::picker_is_open(self)
            || self.has_strict_blocking_modal()
            || self.settings.issue_report.is_open()
        {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        if event.keystroke.key == "space"
            && (modifiers == gpui::Modifiers::default() || modifiers == gpui::Modifiers::shift())
            && !window.context_stack().iter().any(|context| {
                context.contains("hex_text_editing")
                    || context.contains("hex_text_input")
                    || context.contains("hex_browser_search")
                    || context.contains("hex_mix_headphones")
                    || context.contains("hex_device_confirmation")
                    || context.contains("hex_missing_media")
                    || context.contains("hex_issue_report")
            })
        {
            let clip_cursor = self.focused_clip_editor_play_start(window);
            if modifiers.shift {
                return event.is_held || self.lock_play_start_and_play(clip_cursor, cx);
            }
            if !event.is_held {
                let _scope = crate::diagnostics::action_scope(cx, "hex_editor::TogglePlay");
                self.toggle_mix_playback(clip_cursor, cx);
                cx.notify();
            }
            return true;
        }
        false
    }

    /// True when any inline free-text rename draft (track, clip, section,
    /// or locator) is open and owns printable keys.
    pub(in crate::editor) fn is_free_text_naming(&self) -> bool {
        self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.timeline_nav.sections.naming()
            || self.timeline_nav.locators.naming()
    }

    /// Handle global `shift-r` reference/mix A/B audition toggle in capture phase
    /// from any focused Hex surface without altering keyboard focus or
    /// interrupting drags/parameter gestures. Yields only to free-text inputs.
    pub(in crate::editor) fn handle_reference_audition_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !is_reference_audition_keystroke(&event.keystroke)
            || !self.has_reference_track()
            || self.settings.issue_report.is_open()
            || self.is_free_text_naming()
            || reference_audition_key_blocked_by_context(&window.context_stack())
        {
            return false;
        }
        if !event.is_held {
            let _scope =
                crate::diagnostics::action_scope(cx, "hex_editor::ToggleReferenceAudition");
            self.toggle_reference_audition(cx);
        }
        true
    }

    /// Handle unmodified `\` track-mute toggles in capture phase from anywhere
    /// in `EditorView` or a sibling device overlay (including while adjusting
    /// device parameters) without altering keyboard focus or interrupting an
    /// active parameter gesture. Yields only to free-text inputs and blocking
    /// modals.
    pub(in crate::editor) fn handle_mute_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if super::super::device_panel::picker_is_open(self)
            || self.has_strict_blocking_modal()
            || self.settings.issue_report.is_open()
            || self.is_free_text_naming()
        {
            return false;
        }
        if event.keystroke.key == "\\"
            && event.keystroke.modifiers == gpui::Modifiers::default()
            && !mute_key_blocked_by_context(&window.context_stack())
        {
            if !event.is_held {
                let _scope = crate::diagnostics::action_scope(cx, "hex_editor::ToggleMute");
                self.toggle_selected_tracks_mute();
                cx.notify();
            }
            return true;
        }
        false
    }

    /// Mounted surfaces and the fallback for a lost focus use the same rules.
    pub(in crate::editor) fn solo_key_available(&self, contexts: &[gpui::KeyContext]) -> bool {
        !self.has_strict_blocking_modal()
            && !super::super::device_panel::picker_is_open(self)
            && !self.settings.issue_report.is_open()
            && !self.tag_picker_open()
            && !self.is_free_text_naming()
            && !solo_key_blocked_by_context(contexts)
    }

    /// Handle `s` (toggle isolated solo for selected track(s)), `shift-s`
    /// (additively toggle solo for selected track(s)), and `alt-s` (clear all
    /// solos) in capture phase from anywhere in `EditorView` or a sibling
    /// device overlay (including while adjusting device parameters) without
    /// altering keyboard focus or interrupting an active parameter gesture.
    /// Focused tuning takes plain S for its reference tone. Solo also yields to
    /// active automation snapping, active text editing (including numeric text
    /// entry), and blocking modals.
    pub(in crate::editor) fn handle_solo_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(shortcut) = classify_solo_keystroke(&event.keystroke) else {
            return false;
        };
        if !self.solo_key_available(&window.context_stack()) {
            return false;
        }
        if matches!(shortcut, SoloShortcut::Isolate | SoloShortcut::Toggle)
            && self.automation_snap_key_down(event, window)
        {
            cx.notify();
            return true;
        }
        if !event.is_held {
            self.run_solo_shortcut(shortcut, cx);
            cx.notify();
        }
        true
    }

    fn run_solo_shortcut(&mut self, shortcut: SoloShortcut, cx: &gpui::App) {
        let _scope = crate::diagnostics::action_scope(cx, shortcut.action_name());
        self.apply_solo_shortcut(shortcut);
    }

    /// Run a shortcut pressed in a plug-in window and return whether it acted.
    /// The plug-in window has keyboard focus, so text fields and pickers in Hex
    /// do not own the key. Blocking modals still do.
    pub(in crate::editor) fn handle_plugin_editor_shortcut(
        &mut self,
        shortcut: crate::EditorShortcut,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::EditorShortcut;
        let solo = match shortcut {
            EditorShortcut::TransportToggle => {
                let _scope = crate::diagnostics::action_scope(cx, "hex_editor::TogglePlay");
                self.toggle_mix_playback(None, cx);
                return true;
            }
            EditorShortcut::SoloIsolate => SoloShortcut::Isolate,
            EditorShortcut::SoloToggle => SoloShortcut::Toggle,
            EditorShortcut::SoloClearAll => SoloShortcut::ClearAll,
            EditorShortcut::SoloToggleLock => SoloShortcut::ToggleLock,
        };
        if self.has_strict_blocking_modal() || self.settings.issue_report.is_open() {
            return false;
        }
        self.run_solo_shortcut(solo, cx);
        true
    }

    // A release over an occluding surface misses the root's hovered capture.
    // In either case let child drop receivers run before retiring this payload.
    fn defer_drop_cleanup(&self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        if self.mode == super::super::EditorMode::Session
            && self.interaction.time_range_move_gesture.is_some()
        {
            cx.defer_in(window, |view, _, cx| {
                if view.interaction.time_range_move_gesture.is_some()
                    && view.cancel_time_selection_gesture()
                {
                    cx.notify();
                }
            });
        }
        if let Some(drag) = self.browser.active_audio_drag.clone() {
            cx.defer_in(window, move |view, _, cx| {
                view.clear_browser_audio_drag(&drag);
                cx.notify();
            });
        }
    }

    pub(super) fn attach_root_pointer_and_key_handlers(
        root: gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let modifier_entity = cx.entity();
        let console_drag_entity = cx.entity();
        let trim_pointer_entity = cx.entity();
        let midi_trim_pointer_entity = cx.entity();
        root.on_drag_move::<super::super::trim::TrimDrag>(move |event, _, cx| {
            if let Some(drag) = event
                .dragged_item()
                .downcast_ref::<super::super::trim::TrimDrag>()
            {
                trim_pointer_entity.update(cx, |view, cx| {
                    view.refresh_trim_pointer(drag, &event.event, cx);
                });
            }
        })
        .on_drag_move::<super::super::trim::MidiTrimDrag>(move |event, _, cx| {
            if let Some(drag) = event
                .dragged_item()
                .downcast_ref::<super::super::trim::MidiTrimDrag>()
            {
                midi_trim_pointer_entity.update(cx, |view, cx| {
                    view.refresh_midi_trim_pointer(drag, &event.event, cx);
                });
            }
        })
        .on_drag_move::<super::super::console_clip_drag::ConsoleClipDrag>({
            let editor = cx.entity();
            move |event, window, cx| {
                let Some(drag) = event
                    .dragged_item()
                    .downcast_ref::<super::super::console_clip_drag::ConsoleClipDrag>(
                ) else {
                    return;
                };
                let moving = editor.update(cx, |view, cx| {
                    if view.hover_console_clip(*drag, event.event.position, event.event.modifiers) {
                        cx.notify();
                    }
                    view.displayed_console_clip_drop()
                        .is_some_and(|p| p.with_chain)
                });
                cx.set_active_drag_cursor_style(
                    if moving {
                        gpui::CursorStyle::ClosedHand
                    } else {
                        gpui::CursorStyle::DragCopy
                    },
                    window,
                );
            }
        })
        .on_drop(cx.listener(
            |view, drag: &super::super::console_clip_drag::ConsoleClipDrag, window, cx| {
                view.drop_console_clip(*drag, window.mouse_position(), window.modifiers());
                cx.notify();
            },
        ))
        .on_drag_move::<super::super::arrangement_sections::ConsoleSceneDrag>({
            let scene_drag_root = cx.entity();
            move |_, _, cx| {
                scene_drag_root.update(cx, |view, cx| {
                    if view.clear_console_scene_drag_preview() {
                        cx.notify();
                    }
                });
            }
        })
        .on_drag_move::<super::super::drag::BrowserAudioDrag>(move |event, window, cx| {
            // Reset before child receivers refine the cursor for this pointer position.
            cx.set_active_drag_cursor_style(
                super::super::drag::copy_cursor(event.event.modifiers.alt),
                window,
            );
            console_drag_entity.update(cx, |view, cx| {
                if view.mode == super::super::EditorMode::Session
                    && let Some(drag) = view.browser.active_audio_drag.as_ref()
                    && matches!(
                        drag.destination.get(),
                        Some(super::super::drag::BrowserDropDestination::Console(_))
                    )
                {
                    // Capture runs before child receivers: hover is rebuilt
                    // from this event's actual hit surfaces, never old selection.
                    drag.destination.set(None);
                    cx.notify();
                }
            });
        })
        .capture_any_mouse_down(
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                // A fresh primary press cannot coexist with an unretired clip press.
                if event.button == MouseButton::Left {
                    view.interaction.pointer_down = None;
                    if view.clear_scope_selection() {
                        cx.notify();
                    }
                }
                super::super::device_panel::capture_navigation_pointer_down(
                    view, event, window, cx,
                );
            }),
        )
        .capture_any_mouse_up(cx.listener(|view, event: &MouseUpEvent, window, cx| {
            if event.button == MouseButton::Left
                && let Some(drag) = view.session_grid.active_clip_drag
            {
                cx.defer_in(window, move |view, _, cx| {
                    view.clear_console_clip_drag(drag);
                    cx.notify();
                });
            }
            if event.button == MouseButton::Left
                && let Some((generation, scene)) = view.timeline_nav.sections.scene_drag_identity()
            {
                cx.defer_in(window, move |view, _, cx| {
                    view.clear_console_scene_drag(generation, scene);
                    cx.notify();
                });
            }
            if event.button == MouseButton::Left {
                view.defer_drop_cleanup(window, cx);
            }
            if view.finish_trim_pointer_release(event, false, window, cx) {
                cx.stop_active_drag(window);
                cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                cx.stop_propagation();
            }
        }))
        .on_modifiers_changed(move |event, window, cx| {
            modifier_entity.update(cx, |view, cx| {
                if !event.modifiers.shift {
                    view.release_loop_shift();
                }
                if view.interaction.cut_tool.cutting() {
                    // The grid override moves the cut line.
                    cx.notify();
                }
                view.update_external_audio_target(window, cx);
                let marker_only =
                    crate::section_input::EditModifiers::from(event.modifiers).marker_only;
                if view.timeline_nav.section_marker_only_modifier != marker_only {
                    view.timeline_nav.section_marker_only_modifier = marker_only;
                    if view.mode == super::super::EditorMode::Arrangement
                        && view.has_arrangement_sections()
                        && !view.timeline_nav.sections.held()
                        && !view.timeline_nav.sections.pending()
                        && !view.timeline_nav.sections.naming()
                        && view
                            .timeline_caches
                            .main_track_lane_bounds
                            .is_some_and(|lane| {
                                let pos = window.mouse_position();
                                let x = f32::from(pos.x);
                                let y = f32::from(pos.y);
                                x >= lane.left
                                    && x < lane.left + lane.width
                                    && y >= lane.top
                                    && y < lane.top + lane.height
                            })
                    {
                        cx.notify();
                    }
                }
                view.settings.tuning.shift = event.modifiers.shift;
                view.device_panel
                    .set_eq_hover_modifiers(event.modifiers, cx);
                if view.interaction.option_held != event.modifiers.alt {
                    view.interaction.option_held = event.modifiers.alt;
                    let pos = window.mouse_position();
                    let px_x = f32::from(pos.x);
                    let px_y = f32::from(pos.y);
                    let over_track_lane = view.mode == super::super::EditorMode::Arrangement
                        && view.arrangement_body_contains_y(px_y)
                        && view.timeline_caches.drag_lanes.values().any(|lane| {
                            px_x >= lane.left
                                && px_x < lane.left + lane.width
                                && px_y >= lane.top
                                && px_y < lane.top + lane.height
                        });
                    let over_audio_event_editor = view.audio_detail.clip_view_open
                        && !view.device_panel.active
                        && view
                            .audio_detail
                            .event
                            .bounds
                            .is_some_and(|bounds| bounds.contains(&pos));
                    let plugin_browser_open = view.browser.open
                        && view.browser.section == super::super::browser::BrowserSection::Plugins;
                    let option_affects_view = view.interaction.hovered_arrangement_clip.is_some()
                        || view.interaction.hovered_fade_clip.is_some()
                        || view.interaction.hovered_fade_handle.is_some()
                        || view.interaction.time_selection.is_some()
                        || view.interaction.clip_gain.has_displayed()
                        || view.interaction.active_clip_drag.is_some()
                        || view.browser.active_audio_drag.is_some()
                        || view.interaction.active_trim_drag.is_some()
                        || view.midi_editor.active_trim_drag.is_some()
                        || view.device_panel.active_native_drag.is_some()
                        || over_audio_event_editor
                        || over_track_lane
                        || plugin_browser_open;
                    if option_affects_view {
                        cx.notify();
                    }
                }
                if view
                    .device_panel
                    .active_native_drag
                    .as_ref()
                    .is_some_and(|drag| {
                        matches!(
                            drag.source,
                            super::super::drag::NativeDeviceDragSource::Existing { .. }
                        )
                    })
                {
                    cx.set_active_drag_cursor_style(
                        if event.modifiers.alt {
                            gpui::CursorStyle::DragCopy
                        } else {
                            gpui::CursorStyle::ClosedHand
                        },
                        window,
                    );
                }
                if view.timeline_nav.sections.held() {
                    let position = window.mouse_position();
                    if view.update_section_pointer(
                        f32::from(position.x),
                        f32::from(position.y),
                        event.modifiers,
                    ) {
                        cx.notify();
                    }
                }
                if view.refresh_piano_note_modifiers(event.modifiers, window) {
                    cx.notify();
                }
                if view.refresh_loop_rail_modifiers(event.modifiers, window) {
                    cx.notify();
                }
                if view.refresh_locked_play_start_drag_modifiers(event.modifiers) {
                    cx.notify();
                }
                if view.refresh_scrub_modifiers(event.modifiers.secondary()) {
                    cx.notify();
                }
                if view.refresh_timeline_cursor_hover_modifiers(event.modifiers.secondary()) {
                    cx.notify();
                }
                view.refresh_drag_modifiers(event.modifiers, window, cx);
                if view.refresh_review_snap(event.modifiers) {
                    cx.notify();
                }
                if view.refresh_time_gesture_modifiers(
                    event.modifiers.secondary(),
                    event.modifiers.alt,
                ) {
                    cx.notify();
                }
                if view.refresh_audio_event_modifiers(event.modifiers) {
                    cx.notify();
                }
                view.update_fade_gesture(
                    window.mouse_position(),
                    event.modifiers.secondary(),
                    event.modifiers.shift,
                    event.modifiers.alt,
                    cx,
                );
                view.refresh_trim_snap_modifier(
                    event.modifiers.secondary(),
                    event.modifiers.shift,
                    cx,
                );
                view.refresh_midi_trim_snap_modifier(
                    event.modifiers.secondary(),
                    event.modifiers.shift,
                    cx,
                );
            });
        })
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|view, _, window, cx| {
                let device_drag_canceled = view.cancel_active_native_device_drag();
                if device_drag_canceled {
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                    cx.notify();
                }
                if view.retire_active_clip_drag() {
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                    cx.notify();
                }
                if view.interaction.pointer_down.take().is_some() {
                    cx.notify();
                }
                view.cancel_trim_gesture(cx);
                if let Some(drag) = view.midi_editor.active_trim_drag.take() {
                    drag.preview.borrow_mut().take();
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|view, _, window, cx| {
                view.defer_drop_cleanup(window, cx);
                if view.interaction.pointer_down.take().is_some() {
                    cx.notify();
                }
                if view.cancel_trim_gesture(cx) | view.cancel_active_native_device_drag() {
                    cx.stop_active_drag(window);
                    cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                    cx.notify();
                }
            }),
        )
        .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
            if view.tag_picker_open() && !view.has_strict_blocking_modal() {
                view.tag_picker_key(event, window, cx);
                return;
            }
            if view.handle_reference_audition_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if super::super::device_panel::picker_is_open(view) {
                return;
            }
            if view.momentary_zoom_down(event, window, cx)
                || view.review_marker_key_down(event, window, cx)
            {
                cx.stop_propagation();
                return;
            }
            if view.handle_space_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_arrangement_play_start_key(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_remove_tracks_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_mute_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.tuning_audition_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_solo_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_device_comparison_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.handle_eq_node_activation_key_down(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.section_loop_key_down(event, window) {
                cx.stop_propagation();
                return;
            }
            if view.focal_delete_key_down(event, window, cx) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if !view.time_selection_key_down(event, window, cx)
                && !view.clip_gain_key_down(event, cx)
                && !view.fade_key_down(event, window, cx)
            {
                view.computer_keyboard_down(event, window, cx);
            }
        }))
        .capture_key_up(cx.listener(|view, event: &gpui::KeyUpEvent, window, cx| {
            view.midi_nudge_key_up(&event.keystroke.key);
            if event.keystroke.key == "z" && view.interaction.momentary_zoom.take().is_some() {
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if view.review_marker_key_up(event, cx) {
                cx.stop_propagation();
                return;
            }
            if view.section_loop_key_up(event, window, cx) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if view.focal_delete_key_up(event, window, cx) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if view.automation_snap_key_up(event, window) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if view.merge_bounce_key_up(event, window) {
                cx.stop_propagation();
                cx.notify();
            }
            if view.drag_bounce_key_up(event) {
                cx.notify();
            }
            if view.time_selection_key_up(event, cx) {
                cx.stop_propagation();
            }
            super::super::device_panel::selection_key_up(view, event, window, cx);
            if view.tuning_audition_up(&event.keystroke.key) {
                cx.stop_propagation();
                cx.notify();
            }
            if event.keystroke.key == "f" && view.audio_detail.event.release_fade_key() {
                cx.notify();
                cx.stop_propagation();
            }
            if event.keystroke.key == "f" && view.interaction.fade_key_held {
                view.interaction.fade_key_held = false;
                cx.notify();
                cx.stop_propagation();
            }
            if view.computer_keyboard_up(&event.keystroke.key) {
                cx.stop_propagation();
            }
        }))
        .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
            if view.handle_track_io_menu_key_down(event, window, cx) {
                return;
            }
            if view.has_blocking_overlay() || view.browser_inline_text_focused(window, cx) {
                return;
            }
            if view.workspace_tab(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.arrangement_view_key(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.reverse_clip_key(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if view.activation_key(event, window, cx) {
                cx.stop_propagation();
                return;
            }
            if event.keystroke.key == "escape"
                && !event.keystroke.modifiers.modified()
                && (view.cancel_trim_gesture(cx)
                    | view.cancel_active_native_device_drag()
                    | view.device_panel.mapping_source.take().is_some()
                    | view.device_panel.note_snapshot_mapping.take().is_some())
            {
                cx.stop_active_drag(window);
                cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
                cx.stop_propagation();
                cx.notify();
            }
        }))
    }
}

#[cfg(test)]
mod solo_keystroke_tests {
    use super::{SoloShortcut, classify_solo_keystroke};

    #[test]
    fn s_isolates_shift_s_toggles_additively_and_alt_s_clears_all() {
        assert_eq!(
            classify_solo_keystroke(&gpui::Keystroke::parse("s").unwrap()),
            Some(SoloShortcut::Isolate)
        );
        assert_eq!(
            classify_solo_keystroke(&gpui::Keystroke::parse("shift-s").unwrap()),
            Some(SoloShortcut::Toggle)
        );
        assert_eq!(
            classify_solo_keystroke(&gpui::Keystroke::parse("alt-s").unwrap()),
            Some(SoloShortcut::ClearAll)
        );
        assert_eq!(
            classify_solo_keystroke(&gpui::Keystroke::parse("shift-alt-s").unwrap()),
            Some(SoloShortcut::ToggleLock)
        );
        for ignored in ["cmd-s", "cmd-shift-s", "ctrl-s", "a"] {
            assert_eq!(
                classify_solo_keystroke(&gpui::Keystroke::parse(ignored).unwrap()),
                None,
                "unexpected solo classification for `{ignored}`"
            );
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "mute_shortcut_ui_tests.rs"]
mod mute_shortcut_ui_tests;
