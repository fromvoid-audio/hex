//! Shared compact detail pane for Arrangement and Session audio/MIDI selections.
use super::{EditorMode, EditorView};
use crate::theme;
use gpui::{Context, Div, canvas, div, prelude::*, px, rgb};

pub(super) const CLIP_DETAIL_BODY_HEIGHT: f32 = 228.0;

fn cancel_eq_audition(view: &mut EditorView) {
    if let Some(audio) = view.audio.as_mut() {
        let _ = audio.control.audition_cancel();
    }
}

impl EditorView {
    /// Only the focused, visible Arrangement editor lends its local cursor
    /// to the project transport. The original-source view has a different clock.
    pub(super) fn focused_clip_editor_play_start(&self, window: &gpui::Window) -> Option<u64> {
        if self.mode != EditorMode::Arrangement
            || !self.audio_detail.clip_view_open
            || self.device_panel.active
        {
            return None;
        }
        if self.midi_editor.focus.is_focused(window) {
            self.midi_editor_cursor_play_start()
        } else if self.audio_detail.focus.is_focused(window) {
            self.audio_editor_cursor_play_start()
        } else {
            None
        }
    }

    /// One shared picker in the status bar, leaving the editor surface for content.
    pub(super) fn clip_detail_controls(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let open = self.audio_detail.clip_view_open;
        let mut row = div()
            .id("clip-view-toggle-row")
            .h(px(18.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(2.0))
            .relative()
            .text_xs()
            .debug_selector(|| "clip-view-toggle-row".into());
        row = row.child(
            div()
                .id("clip-detail-tab")
                .debug_selector(|| "clip-detail-tab".into())
                .h(px(18.0))
                .rounded(px(2.0))
                .px(px(5.0))
                .flex()
                .items_center()
                .text_color(rgb(if self.device_panel.active {
                    theme::color_in(active_theme, theme::PaletteRole::Muted)
                } else {
                    theme::color_in(active_theme, theme::PaletteRole::Secondary)
                }))
                .hover(move |style| {
                    style.bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Raised,
                    )))
                })
                .cursor(gpui::CursorStyle::PointingHand)
                .child(theme::text("clip"))
                .on_click(cx.listener(|view, _, window, cx| {
                    if view.focus_clip_details(window, cx) {
                        view.audio_detail.automation = None;
                        view.audio_detail.clip_view_open = true;
                    }
                    cx.notify();
                })),
        );
        row = row.child(
            div()
                .id("device-detail-tab")
                .debug_selector(|| "device-detail-tab".into())
                .h(px(18.0))
                .rounded(px(2.0))
                .px(px(5.0))
                .flex()
                .items_center()
                .text_color(rgb(if self.device_panel.active {
                    theme::color_in(active_theme, theme::PaletteRole::Secondary)
                } else {
                    theme::color_in(active_theme, theme::PaletteRole::Muted)
                }))
                .hover(move |style| {
                    style.bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Raised,
                    )))
                })
                .cursor(gpui::CursorStyle::PointingHand)
                .child(theme::text("devices"))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_device_chain(window, cx);
                })),
        );
        row = row.child(
            div()
                .id("device-panel-bottom-toggle")
                .debug_selector(|| "device-panel-bottom-toggle".into())
                .child(
                    div()
                        .id("clip-view-toggle")
                        .size(px(18.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .hover(move |style| {
                            style.bg(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Raised,
                            )))
                        })
                        .debug_selector(|| "clip-view-toggle".into())
                        .tooltip(move |_, cx| {
                            cx.new(|_| super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: if open { "hide editor" } else { "show editor" }
                                    .into(),
                            })
                            .into()
                        })
                        .child(theme::text(if open { "⌄" } else { "⌃" }))
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.audio_detail.clip_view_open
                                && !super::device_panel::finalize_controls(view, cx)
                            {
                                cx.notify();
                                return;
                            }
                            view.audio_detail.clip_view_open = !view.audio_detail.clip_view_open;
                            if !view.audio_detail.clip_view_open {
                                view.audio_detail.event.gesture = None;
                                view.cancel_midi_note_gesture();
                                cancel_eq_audition(view);
                                if view.midi_editor.focus.is_focused(window)
                                    || view.audio_detail.focus.is_focused(window)
                                {
                                    view.focus.focus(window);
                                }
                            }
                            view.device_panel.navigation.cancel();
                            if view.device_panel.active {
                                view.focus.focus(window);
                            }
                            cx.notify();
                        })),
                ),
        );
        let entity = cx.entity();
        row.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, cx| {
                    entity.update(cx, |view, _| {
                        view.device_panel.navigation.detail_controls_bounds = Some(bounds);
                    });
                },
            )
            .absolute()
            .size_full(),
        )
    }

    /// Clip editor Arrangement audio subject (`detail_clip_id`) and
    /// start/duration/source offset/length in project frames. Workspace
    /// selection remains a separate query.
    pub(super) fn detail_audio_clip_data(
        &self,
    ) -> Option<(
        hex_project::TrackId,
        hex_project::ClipId,
        u64,
        u64,
        u64,
        u64,
    )> {
        if self.selected_clip.is_some() {
            return self.selected_clip_data();
        }
        let clip_id = self.detail_clip_id()?;
        let state = self.state.as_ref()?;
        state.project.tracks().iter().find_map(|track| {
            let clip = track.clips().iter().find(|clip| clip.id() == clip_id)?;
            Some((
                track.id(),
                clip_id,
                clip.start(),
                clip.duration(),
                clip.source_offset(),
                clip.source_length(),
            ))
        })
    }

    /// Change the detail content in response to explicit clip focus. Pane
    /// visibility is a separate user choice and is intentionally untouched.
    pub(super) fn focus_clip_details(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.device_panel.active && !super::device_panel::finalize_controls(self, cx) {
            return false;
        }
        self.cancel_midi_note_gesture();
        cancel_eq_audition(self);
        self.session_grid.focused_return = None;
        self.device_panel.active = false;
        if self.midi_editor.focus.is_focused(window) || self.audio_detail.focus.is_focused(window) {
            self.focus.focus(window);
        }
        true
    }

    /// Open the device chain for the current track or focused return.
    pub(super) fn open_device_chain(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if super::device_panel::finalize_controls(self, cx) {
            if let Some(owner) = self.session_grid.focused_return {
                self.focus_return_details(owner, window, cx);
            } else {
                self.focus_track_details(window);
            }
            self.audio_detail.clip_view_open = true;
        }
        cx.notify();
    }

    /// Track focus selects devices without implicitly opening a closed pane.
    pub(super) fn focus_track_details(&mut self, window: &mut gpui::Window) {
        self.cancel_midi_note_gesture();
        cancel_eq_audition(self);
        self.session_grid.focused_return = None;
        self.device_panel.active = true;
        self.audio_detail.detail_context = None;
        if self.midi_editor.focus.is_focused(window) || self.audio_detail.focus.is_focused(window) {
            self.focus.focus(window);
        }
    }

    /// Return focus changes the device owner without changing the regular-track
    /// selection used by clip and time-range editing.
    pub(super) fn focus_return_details(
        &mut self,
        return_track: hex_project::ReturnId,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.device_panel.active && !super::device_panel::finalize_controls(self, cx) {
            return false;
        }
        self.cancel_midi_note_gesture();
        cancel_eq_audition(self);
        self.session_grid.focused_return = Some(return_track);
        self.device_panel.active = true;
        if self.midi_editor.focus.is_focused(window) || self.audio_detail.focus.is_focused(window) {
            self.focus.focus(window);
        }
        true
    }

    /// An explicit focus with no selected track or clip leaves an open pane
    /// showing its compact empty state.
    pub(super) fn focus_empty_details(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.focus_clip_details(window, cx) {
            return false;
        }
        true
    }

    /// Reconcile bottom detail/device panel height, MIDI viewport, and resize state
    /// before child surface entities render.
    pub(super) fn reconcile_clip_detail_layout(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> super::surface_views::DetailSurfacePlan {
        self.device_panel.compressor_sidechains.clear_visible();
        self.device_panel.device_output_routes.clear_visible();
        self.reconcile_clip_detail_resize(window, cx);
        self.reconcile_velocity_size(window, cx);
        self.reconcile_piano_pan();
        self.reconcile_midi_ruler();
        self.reconcile_audio_loop();
        self.reconcile_seam(cx);
        let open = self.audio_detail.clip_view_open;
        self.reconcile_clip_automation();
        let selected_midi = self.state.as_ref().is_some_and(|state| {
            self.detail_clip_id()
                .is_some_and(|clip| state.project.midi_source(clip).is_some())
        });
        // A conversion can retain ClipId while changing its source kind. Retire
        // that MIDI viewport too, even when no new MIDI editor is rendered.
        if self
            .midi_editor
            .piano_view_clip
            .is_some_and(|(generation, clip)| {
                generation != self.project_generation
                    || self.detail_clip_id() != Some(clip)
                    || !selected_midi
            })
        {
            self.midi_editor.piano_view_clip = None;
            self.midi_editor.piano_zoom_wheel_accum = 0.0;
        }
        let has_session_audio = self.mode == EditorMode::Session
            && self
                .session_grid
                .selected_cell
                .is_some_and(|(track, scene)| {
                    self.state.as_ref().is_some_and(|state| {
                        matches!(
                            state.project.session_cell(track, scene),
                            Some(hex_project::SessionCellContent::Audio(_))
                        )
                    })
                });
        let natural = if has_session_audio {
            super::session_audio_panel::DETAIL_HEIGHT
        } else {
            // Reserve the same space across clip switches and deselection.
            // Expanding velocity must not shrink the piano or move its keys.
            CLIP_DETAIL_BODY_HEIGHT + self.midi_editor.velocity.visible_height()
        };
        let minimum = if has_session_audio {
            super::session_audio_panel::DETAIL_HEIGHT
        } else {
            super::clip_detail_resize::MIN_HEIGHT
                + if selected_midi {
                    self.midi_editor.velocity.visible_height()
                } else {
                    0.0
                }
        };
        let preferred = self.audio_detail.detail_resize.preferred(natural, minimum);
        let chrome = self.project_spectrum_chrome(window, cx);
        let device_panel_active = self.device_panel.active;
        self.device_panel.project_spectrum.detail_height = open.then_some(if device_panel_active {
            super::device_panel::DEVICE_PANEL_HEIGHT
        } else {
            preferred
        });
        // Below a useful content size, keep real controls/canvas intact in the
        // existing scroll viewport rather than letting intrinsic children crush tracks.
        self.audio_detail.detail_body_height = self
            .project_spectrum_detail_height(window, preferred, chrome)
            .max(minimum);
        self.reconcile_piano_pitch_zoom(window, cx);
        let has_detail = open
            && (device_panel_active
                || has_session_audio
                || selected_midi
                || (self.mode == EditorMode::Arrangement
                    && self.detail_audio_clip_data().is_some()));
        if !has_detail {
            self.device_panel.project_spectrum.detail_height = None;
            self.audio_detail.detail_body_height =
                self.project_spectrum_detail_height(window, preferred, chrome);
        }
        super::surface_views::DetailSurfacePlan {
            open,
            device_panel_active,
            has_session_audio,
            selected_midi,
            chrome,
        }
    }

    /// Render the bottom Device Panel or Clip Detail surface inside its child GPUI entity.
    pub(super) fn render_clip_detail_surface(
        &mut self,
        plan: super::surface_views::DetailSurfacePlan,
        device_panel: bool,
        hovered_meter: Option<&mut Option<hex_project::DeviceId>>,
        clip_detail_state: super::surface_views::ClipDetailSurfaceState,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let detail = if plan.open {
            if device_panel {
                let mut fallback_hover = None;
                let hovered = hovered_meter.unwrap_or(&mut fallback_hover);
                Some(
                    super::device_panel::view(self, hovered, Some(window), cx)
                        .map(|element| div().child(element)),
                )
            } else if let Some(lane) = self.midi_automation_panel(cx) {
                Some(lane)
            } else if plan.has_session_audio {
                super::session_audio_panel::view(self, cx).map(|element| div().child(element))
            } else if plan.selected_midi {
                self.midi_editor(window, cx)
                    .map(|element| div().child(element))
            } else if self.mode == EditorMode::Arrangement {
                super::arrangement_audio_panel::view(self, clip_detail_state, window, cx)
                    .map(|element| div().child(element))
            } else {
                None
            }
        } else {
            None
        };
        let mut panel = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )))
            .debug_selector(|| "clip-view".into());
        if plan.open {
            if let Some(detail) = detail {
                let preferred = if device_panel {
                    super::device_panel::DEVICE_PANEL_HEIGHT
                } else {
                    self.audio_detail.detail_body_height
                };
                let height = self.project_spectrum_detail_height(window, preferred, plan.chrome);
                if height < preferred {
                    let scroll = self.audio_detail.detail_viewport_scroll.clone();
                    let thumb_height = ((height / preferred.max(1.0)) * height)
                        .clamp(16.0_f32.min(height), height);
                    let max_scroll = (preferred - height).max(1.0);
                    let scrolled = (-f32::from(scroll.offset().y)).clamp(0.0, max_scroll);
                    let thumb_top = (scrolled / max_scroll) * (height - thumb_height).max(0.0);
                    panel = panel.child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(height))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("clip-detail-viewport")
                                    .debug_selector(|| "clip-detail-viewport".into())
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll)
                                    .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
                                    .child(detail),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "clip-detail-viewport-scrollbar".into())
                                    .absolute()
                                    .top_0()
                                    .right(px(2.0))
                                    .bottom_0()
                                    .w(px(4.0))
                                    .child(
                                        div()
                                            .absolute()
                                            .top(px(thumb_top))
                                            .left_0()
                                            .w(px(4.0))
                                            .h(px(thumb_height))
                                            .rounded(px(2.0))
                                            .bg(rgb(theme::color_in(
                                                active_theme,
                                                theme::PaletteRole::Border,
                                            ))),
                                    ),
                            ),
                    );
                } else {
                    panel = panel.child(detail);
                }
            } else {
                panel = panel.child(
                    div()
                        .h(px(self.project_spectrum_detail_height(
                            window,
                            self.audio_detail.detail_body_height,
                            plan.chrome,
                        )))
                        .flex_shrink_0()
                        .px(px(6.0))
                        .flex()
                        .items_center()
                        .text_xs()
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .child(theme::text("no clip selected"))
                        .debug_selector(|| "clip-detail-empty".into()),
                );
            }
        }
        panel
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "clip_view_resize_tests.rs"]
mod resize_tests;

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "clip_editor_play_start_ui_test.rs"]
mod play_start_tests;
