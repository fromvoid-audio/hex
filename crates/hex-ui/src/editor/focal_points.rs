//! Visual Arrangement track marks:
//! - Tap `'` to toggle mark brush mode on/off (click/drag track lanes to paint,
//!   click same-type mark or Alt-click/drag to erase).
//! - Hold `'` to open the lightweight brush selector and pick the active mark type.
//! - Left-click the toolbar `'` toggle to show/hide track marks; right-click it to
//!   open the mark-type editor modal (add, rename, recolor, delete).
//! - Color-coded lane overlays with labels and live playhead/play-mark track-header
//!   spotlighting.
mod brush;
mod interaction;
mod menu;

use super::{EditorMode, EditorView, ViewState, transport::MiniTooltip, viewport::Viewport};
use crate::theme;
use gpui::{
    AnyElement, Context, Div, Entity, Hsla, KeyDownEvent, KeyUpEvent, MouseButton, Pixels, Point,
    Subscription, Task, Window, div, prelude::*, px, relative, rgb,
};
use hex_project::{
    ElementColor, FocalMarkTarget, FocalRange, MarkType, MarkTypeId, Track, TrackId,
};
use hex_widgets::{TextInput, Toggle, ToggleAppearance, ToggleChanged, ToggleConfig};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Delay before holding `'` opens the floating brush selector instead of acting as a quick tap.
pub(super) const HOLD_PICKER_DELAY: Duration = Duration::from_millis(180);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FocalRangeTarget {
    pub(super) track: TrackId,
    pub(super) range: FocalRange,
}

#[derive(Clone, Debug)]
pub(super) struct MarkMenuEntry {
    pub(super) target: FocalMarkTarget,
    pub(super) name: String,
    pub(super) color: ElementColor,
}

pub(super) enum MarkTypeInlineEdit {
    Add {
        color: ElementColor,
        input: Entity<TextInput>,
    },
    Rename {
        mark_type: MarkTypeId,
        color: ElementColor,
        input: Entity<TextInput>,
    },
}

pub(super) enum PendingStarterAction {
    Edit(usize),
    Delete(usize),
    Add { name: String, color: ElementColor },
}

pub(super) struct FocalKeyHold {
    pub(super) anchor: Point<Pixels>,
    pub(super) picker_open: bool,
    pub(super) highlighted: usize,
    pub(super) committed: bool,
    pub(super) generation: u64,
    pub(super) _hold_task: Option<Task<()>>,
}

pub(super) struct MarkTypeEditorModal {
    pub(super) focus: gpui::FocusHandle,
    pub(super) editing: Option<MarkTypeInlineEdit>,
}

pub(super) struct FocalDeleteState {
    pub(super) show_marks: bool,
    pub(super) brush_active: bool,
    marks_toggle: Option<Entity<Toggle>>,
    marks_toggle_subscription: Option<Subscription>,
    pub(super) active_mark_type: Option<MarkTypeId>,
    pub(super) pending_active_starter: Option<usize>,
    pub(super) pending_starter_action: Option<PendingStarterAction>,
    hold_generation: u64,
    pub(super) key_hold: Option<FocalKeyHold>,
    pub(super) editor_modal: Option<MarkTypeEditorModal>,
    brush_stroke: Option<brush::FocalBrushStroke>,
    pub(super) hovered: Option<FocalRangeTarget>,
    pub(super) consumed_mouse_down: bool,
}

impl Default for FocalDeleteState {
    fn default() -> Self {
        Self {
            show_marks: true,
            brush_active: false,
            marks_toggle: None,
            marks_toggle_subscription: None,
            active_mark_type: None,
            pending_active_starter: None,
            pending_starter_action: None,
            hold_generation: 0,
            key_hold: None,
            editor_modal: None,
            brush_stroke: None,
            hovered: None,
            consumed_mouse_down: false,
        }
    }
}

impl FocalDeleteState {
    pub(super) fn is_picker_open(&self) -> bool {
        self.key_hold.as_ref().is_some_and(|hold| hold.picker_open)
    }

    pub(super) fn is_editor_open(&self) -> bool {
        self.editor_modal.is_some()
    }

    pub(super) fn is_editing(&self) -> bool {
        self.editor_modal
            .as_ref()
            .is_some_and(|modal| modal.editing.is_some())
    }
}

pub(super) fn focal_color(theme: impl theme::ThemeSource) -> u32 {
    theme::color_in(theme, theme::PaletteRole::Secondary)
}

pub(super) fn mark_type_accent(
    theme: impl theme::ThemeSource,
    project: &hex_project::Project,
    mark_type: MarkTypeId,
) -> u32 {
    let active_theme = theme.active_theme();
    project.mark_type(mark_type).map_or_else(
        || focal_color(active_theme),
        |mt| theme::element_colors(active_theme, mt.color()).accent,
    )
}

pub(super) fn focal_hover_color(accent: u32) -> u32 {
    let blend = |shift: u32| {
        let channel = ((accent >> shift) & 0xff) as f32;
        (channel + (255.0 - channel) * 0.45)
            .round()
            .clamp(0.0, 255.0) as u32
    };
    (blend(16) << 16) | (blend(8) << 8) | blend(0)
}

/// Build the visual track-header highlight overlay for a currently marked track.
/// Used identically by both the 60 Hz sibling `FocalHeadersView` and inline fallback.
pub(super) fn build_header_focal_overlay(track_id: TrackId, accent: u32) -> gpui::Div {
    div()
        .debug_selector(move || format!("focal-track-header-{}", track_id.value()))
        .size_full()
        .relative()
        .overflow_hidden()
        .bg(Hsla::from(rgb(accent)).alpha(0.20))
        // Crisp 3px left glowing rail.
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(3.0))
                .bg(rgb(accent)),
        )
        // Top & bottom accent rules so marked headers pop in tall mixes.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(1.5))
                .bg(Hsla::from(rgb(accent)).alpha(0.85)),
        )
}

impl EditorView {
    pub(in crate::editor) fn is_focal_mark_editor_open(&self) -> bool {
        self.interaction.focal_delete.is_editor_open()
    }

    pub(in crate::editor) fn is_mark_brush_mode(&self) -> bool {
        self.interaction.focal_delete.brush_active
            && self.mode == EditorMode::Arrangement
            && !self.has_blocking_overlay()
            && !self.interaction.focal_delete.is_picker_open()
    }

    pub(super) fn remember_active_mark_target(&mut self, target: FocalMarkTarget) {
        match target {
            FocalMarkTarget::Existing(id) => {
                self.interaction.focal_delete.active_mark_type = Some(id);
                self.interaction.focal_delete.pending_active_starter = None;
            }
            FocalMarkTarget::Starter(index) => {
                self.interaction.focal_delete.active_mark_type = None;
                self.interaction.focal_delete.pending_active_starter = Some(index);
            }
        }
    }

    pub(super) fn select_mark_brush_target(
        &mut self,
        target: FocalMarkTarget,
        activate_brush: bool,
        cx: &mut Context<Self>,
    ) {
        self.remember_active_mark_target(target);
        if activate_brush {
            self.set_mark_brush_active(true, cx);
        } else {
            cx.notify();
        }
    }

    pub(super) fn set_mark_brush_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            if !self.interaction.focal_delete.show_marks {
                self.set_track_marks_visible(true, cx);
            }
            self.interaction.focal_delete.brush_active = true;
            let (_, _, name) = self.active_brush_visual(&*cx);
            self.status = format!("mark brush: {name} · drag to paint · hold ' to pick");
        } else {
            self.interaction.focal_delete.brush_active = false;
            self.cancel_focal_brush();
            self.interaction.focal_delete.hovered = None;
        }
        cx.notify();
    }

    pub(super) fn active_brush_visual(
        &self,
        theme: impl theme::ThemeSource,
    ) -> (FocalMarkTarget, u32, String) {
        let active_theme = theme.active_theme();
        let items = self.mark_menu_items();
        let index = self.active_mark_menu_index(&items);
        if let Some(entry) = items.get(index) {
            return (
                entry.target,
                theme::element_colors(active_theme, entry.color).accent,
                entry.name.clone(),
            );
        }
        let target = self.default_focal_mark_target();
        (target, focal_color(active_theme), String::new())
    }

    /// Toolbar toggle button to show or hide all visual track marks (left-click),
    /// open the mark-type editor modal (right-click), and indicate active brush mode.
    pub(super) fn track_marks_toggle(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        if self.interaction.focal_delete.marks_toggle.is_none() {
            let Ok(config) = ToggleConfig::new(
                "track-marks-toggle",
                theme::text("'"),
                self.interaction.focal_delete.show_marks,
                theme::control_style(active_theme),
            ) else {
                return div().id("track-marks-toolbar-group");
            };
            let toggle = cx.new(|cx| {
                Toggle::from_config(cx, config.with_appearance(ToggleAppearance::CompactButton))
            });
            toggle.update(cx, |toggle, cx| toggle.set_tab_navigation(true, cx));
            let sub = cx.subscribe(&toggle, |view, _, event: &ToggleChanged, cx| {
                if view.interaction.focal_delete.show_marks != event.checked {
                    view.set_track_marks_visible(event.checked, cx);
                }
            });
            self.interaction.focal_delete.marks_toggle = Some(toggle);
            self.interaction.focal_delete.marks_toggle_subscription = Some(sub);
        }
        if let Some(toggle) = &self.interaction.focal_delete.marks_toggle {
            toggle.update(cx, |toggle, cx| {
                toggle.set_checked(self.interaction.focal_delete.show_marks, cx);
                let _ = toggle.set_external_style(theme::control_style(active_theme), cx);
            });
        }
        let tooltip_label = if self.interaction.focal_delete.show_marks {
            "hide track marks · ' brush · hold ' pick · right-click edit"
        } else {
            "show track marks · ' brush · hold ' pick · right-click edit"
        };
        let brush_mode = self.is_mark_brush_mode();
        let (_, brush_accent, brush_name) = self.active_brush_visual(active_theme);
        let toggle_button = div()
            .id("track-marks-control")
            .debug_selector(|| "track-marks-control".into())
            .flex()
            .items_center()
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .when(brush_mode, |el| {
                el.rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                    .border_1()
                    .border_color(rgb(brush_accent))
            })
            .children(self.interaction.focal_delete.marks_toggle.clone())
            .tooltip(move |_, cx| {
                cx.new(|_| MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(tooltip_label),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, _, window, cx| {
                    cx.stop_propagation();
                    view.open_mark_type_editor(window, cx);
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation());

        let brush_pill = brush_mode.then(|| {
            let text_color = theme::color_in(active_theme, theme::PaletteRole::Text);
            div()
                .id("track-marks-brush-pill")
                .debug_selector(|| "track-marks-brush-pill".into())
                .flex()
                .items_center()
                .gap(px(4.0))
                .h(px(20.0))
                .max_w(px(110.0))
                .px(px(5.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .bg(Hsla::from(rgb(brush_accent)).alpha(0.20))
                .border_1()
                .border_color(Hsla::from(rgb(brush_accent)).alpha(0.75))
                .cursor_pointer()
                .flex_shrink_0()
                .child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(brush_accent)),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(10.0))
                        .text_color(rgb(text_color))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(theme::text(brush_name)),
                )
                .tooltip(|_, cx| {
                    cx.new(|_| MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: theme::text(
                            "mark brush active · click or ' to exit · right-click edit",
                        ),
                    })
                    .into()
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.open_mark_type_editor(window, cx);
                    }),
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.set_mark_brush_active(false, cx);
                }))
        });

        div()
            .id("track-marks-toolbar-group")
            .flex()
            .items_center()
            .gap(px(3.0))
            .flex_shrink_0()
            .child(toggle_button)
            .children(brush_pill)
    }

    pub(super) fn set_track_marks_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.interaction.focal_delete.show_marks == visible {
            return;
        }
        self.interaction.focal_delete.show_marks = visible;
        if !visible {
            self.interaction.focal_delete.brush_active = false;
            self.cancel_focal_brush();
            self.interaction.focal_delete.hovered = None;
        }
        let active_theme = theme::ActiveTheme::get(cx);
        let focal_entity = self.audio_pub.playback_subviews.focal_headers.clone();
        focal_entity.update(cx, |view, cx| {
            if self.sync_active_focal_headers(active_theme, view) {
                cx.notify();
            }
        });
        cx.notify();
    }

    /// Reference timeline frame used to highlight marked track headers:
    /// the live playhead while playing, or the active play mark / cursor while stopped.
    pub(super) fn focal_reference_frame(&self) -> Option<u64> {
        self.state.as_ref()?;
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(Ordering::Acquire));
        if playing {
            return Some(self.audible_cursor_position());
        }
        let has_play_mark = self.interaction.play_start_at_beginning
            || self.valid_locked_play_start().is_some()
            || self.normalized_time_selection().is_some()
            || self
                .interaction
                .edit_cursor
                .is_some_and(|cursor| cursor.generation == self.project_generation);
        if has_play_mark {
            Some(self.playback_start_frame())
        } else {
            Some(self.audible_cursor_position())
        }
    }

    /// Sync active marked tracks directly into `FocalHeadersView` without
    /// allocating a `BTreeMap` on unchanged 60 Hz ticks.
    pub(super) fn sync_active_focal_headers(
        &self,
        theme: impl theme::ThemeSource,
        view: &mut super::playback_subviews::FocalHeadersView,
    ) -> bool {
        let active_theme = theme.active_theme();
        if !self.interaction.focal_delete.show_marks {
            return view.clear();
        }
        let Some(state) = self.state.as_ref() else {
            return view.clear();
        };
        if !state
            .project
            .tracks()
            .iter()
            .any(|track| !track.focal_ranges().is_empty())
        {
            return view.clear();
        }
        let Some(frame) = self.focal_reference_frame() else {
            return view.clear();
        };
        let Ok(beat) = state.project.tempo_map().frame_to_beat(frame) else {
            return view.clear();
        };
        let entries = state
            .project
            .tracks()
            .iter()
            .filter(|track| !track.focal_ranges().is_empty())
            .filter_map(|track| {
                let mark_type = track.focal_mark_at(beat)?;
                Some((
                    track.id(),
                    mark_type_accent(active_theme, &state.project, mark_type),
                ))
            });
        view.sync_entries(entries)
    }

    pub(super) fn current_track_focal_color(
        &self,
        track_id: TrackId,
        theme: impl theme::ThemeSource,
    ) -> Option<u32> {
        if !self.interaction.focal_delete.show_marks {
            return None;
        }
        let state = self.state.as_ref()?;
        let track = state.project.track(track_id)?;
        if track.focal_ranges().is_empty() {
            return None;
        }
        let frame = self.focal_reference_frame()?;
        let beat = state.project.tempo_map().frame_to_beat(frame).ok()?;
        let mark_type = track.focal_mark_at(beat)?;
        Some(mark_type_accent(theme, &state.project, mark_type))
    }

    fn default_focal_mark_target(&self) -> FocalMarkTarget {
        if let Some(state) = self.state.as_ref() {
            if let Some(active) = self.interaction.focal_delete.active_mark_type
                && state.project.mark_type(active).is_some()
            {
                return FocalMarkTarget::Existing(active);
            }
            if let Some(starter) = self.interaction.focal_delete.pending_active_starter
                && state.project.mark_types().is_empty()
                && starter < hex_project::DEFAULT_MARK_TYPES.len()
            {
                return FocalMarkTarget::Starter(starter);
            }
            if let Some(first) = state.project.mark_types().first() {
                return FocalMarkTarget::Existing(first.id());
            }
        }
        FocalMarkTarget::Starter(
            self.interaction
                .focal_delete
                .pending_active_starter
                .unwrap_or(0),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

#[cfg(test)]
mod unit_tests {
    use super::*;
    use hex_preferences::{RgbColor, ThemePreferences};

    #[test]
    fn focal_color_tracks_theme_secondary_color() {
        let defaults = ThemePreferences::default();
        let default_theme = theme::ActiveTheme::from_preferences(defaults);
        assert_eq!(focal_color(default_theme), defaults.secondary.packed());
        assert_eq!(
            focal_color(default_theme),
            theme::color_in(default_theme, theme::PaletteRole::Secondary)
        );

        let custom = ThemePreferences {
            secondary: RgbColor::new(0x61, 0xdf, 0xd5),
            ..defaults
        };
        let custom_theme = theme::ActiveTheme::from_preferences(custom);
        assert_eq!(focal_color(custom_theme), 0x61dfd5);
    }

    #[test]
    fn focal_hover_color_brightens_accent_toward_white() {
        let base = 0x4080c0;
        let hovered = focal_hover_color(base);
        assert!((hovered >> 16) & 0xff > (base >> 16) & 0xff);
        assert!((hovered >> 8) & 0xff > (base >> 8) & 0xff);
        assert!(hovered & 0xff > base & 0xff);
    }
}
