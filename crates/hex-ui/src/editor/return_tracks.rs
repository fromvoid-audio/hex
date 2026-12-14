//! Compact pinned return/mix controls shared by Arrangement and track headers.
use super::EditorView;
use crate::theme;
use gpui::{Context, Div, ElementId, div, prelude::*, px, rgb};
use hex_project::{Command, Track};

const RETURN_ROW_HEIGHT: f32 = super::tracks::TRACK_ROW_HEIGHT;
const RETURN_SECTION_MAX_HEIGHT: f32 = 2.0 * RETURN_ROW_HEIGHT;

pub(super) fn section_height(count: usize) -> f32 {
    (count as f32 * RETURN_ROW_HEIGHT).min(RETURN_SECTION_MAX_HEIGHT)
}

impl EditorView {
    pub(super) fn return_tap_button(
        &self,
        track: &hex_project::ReturnTrack,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active = theme::ActiveTheme::get(cx);
        let id = track.id();
        let pre = track.pre_fader();
        let generation = self.project_generation;
        let (fill, text) = super::track_gain::activator_colors(active, pre);
        super::waveform::toggle_button_with_style(
            if pre { "pre" } else { "post" },
            if pre {
                "sends before track volume and pan · click for post"
            } else {
                "sends after track volume and pan · click for pre"
            },
            ("return-tap", id.value()),
            theme::action_style(active).with_state_colors(fill, text),
        )
        .debug_selector(move || format!("return-tap-{}", id.value()))
        .w(px(34.0))
        .h(px(15.0))
        .text_size(px(10.0))
        .flex_shrink_0()
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            if view.project_generation == generation
                && view.state.as_ref().is_some_and(|s| {
                    s.project
                        .return_tracks()
                        .iter()
                        .any(|r| r.id() == id && r.pre_fader() == pre)
                })
            {
                super::device_panel::enqueue_return_edit(
                    view,
                    Command::from(hex_project::TrackCommand::SetReturnPreFader {
                        return_track: id,
                        pre_fader: !pre,
                    }),
                    cx,
                );
                cx.notify();
            }
        }))
    }

    pub(super) fn return_send_menu_overlay(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if self.mode != super::EditorMode::Arrangement {
            if self.session_grid.send_menu_track.take().is_some() {
                super::device_panel::retire_removed_send_controls(self, cx);
                cx.notify();
            }
            return None;
        }
        let track_id = self.session_grid.send_menu_track?;
        let state = self.state.as_ref().cloned()?;
        let Some(track) = state.project.track(track_id).cloned() else {
            super::device_panel::retire_removed_send_controls(self, cx);
            self.session_grid.send_menu_track = None;
            self.focus.focus(window);
            cx.notify();
            return None;
        };
        let Some(track_index) = state
            .project
            .tracks()
            .iter()
            .position(|candidate| candidate.id() == track_id)
        else {
            super::device_panel::retire_removed_send_controls(self, cx);
            self.session_grid.send_menu_track = None;
            self.focus.focus(window);
            cx.notify();
            return None;
        };
        let Some(row_index) = self.arrangement_row_index(track_index) else {
            // A section selection change can hide an open menu's track. Finalize
            // through its existing owner before retiring that input surface.
            if super::device_panel::finalize_send_controls_for_track(self, cx, track_id) {
                self.session_grid.send_menu_track = None;
                self.focus.focus(window);
            }
            cx.notify();
            return None;
        };
        let row_index = self.arrangement_list_row(row_index);
        let body = self.timeline_caches.arrangement_bounds?;
        let scroll_y = f32::from(self.tracks.scroll.offset().y);
        let expected_top = body.top
            + (0..row_index)
                .filter_map(|row| self.arrangement_list_row_height(row))
                .sum::<f32>()
            + scroll_y;
        let expected_bottom = expected_top + self.track_height(track_id);
        let body_bottom = body.top + body.height;
        let row_is_visible = expected_bottom > body.top && expected_top < body_bottom;
        if !row_is_visible {
            if super::device_panel::finalize_send_controls_for_track(self, cx, track_id) {
                self.session_grid.send_menu_track = None;
                self.focus.focus(window);
            } else {
                self.tracks
                    .scroll
                    .scroll_to_item(row_index, gpui::ScrollStrategy::Top);
            }
            cx.notify();
            return None;
        }
        if self.timeline_caches.arrangement_bounds_epoch
            != self.timeline_caches.drag_layout_generation.wrapping_sub(1)
        {
            return None;
        }
        let lane = self.timeline_caches.drag_lanes.get(&track_id).copied()?;
        if self
            .timeline_caches
            .drag_lane_epochs
            .get(&track_id)
            .copied()
            != Some(self.timeline_caches.drag_layout_generation.wrapping_sub(1))
            || (lane.top - expected_top).abs() > 1.0
        {
            return None;
        }
        let return_count = state.project.return_tracks().len();
        let menu_height = if return_count == 0 {
            34.0
        } else {
            (6.0 + (return_count as f32 * 26.0)).min(140.0)
        };
        let window_bounds = window.bounds();
        let window_width = f32::from(window_bounds.size.width);
        let window_height = f32::from(window_bounds.size.height);
        let left = (lane.left + lane.width + self.track_header_width() - 245.0)
            .clamp(0.0, (window_width - 245.0).max(0.0));
        let above = lane.top - menu_height - 1.0;
        let top = if above >= 0.0 {
            above
        } else {
            lane.top + self.track_height(track_id) + 1.0
        }
        .clamp(0.0, (window_height - menu_height).max(0.0));
        Some(
            div()
                .modal_mouse()
                .id("return-send-menu-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        if super::device_panel::finalize_send_controls_for_track(view, cx, track_id)
                        {
                            view.session_grid.send_menu_track = None;
                            view.focus.focus(window);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        if super::device_panel::finalize_send_controls_for_track(view, cx, track_id)
                        {
                            view.session_grid.send_menu_track = None;
                            view.focus.focus(window);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Middle,
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        if super::device_panel::finalize_send_controls_for_track(view, cx, track_id)
                        {
                            view.session_grid.send_menu_track = None;
                            view.focus.focus(window);
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_up(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .absolute()
                        .left(px(left.max(0.0)))
                        .top(px(top))
                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(gpui::MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                        .child(self.return_send_menu(&track, cx)),
                ),
        )
    }

    pub(super) fn return_tracks_view(&mut self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let Some(state) = self.state.as_ref().cloned() else {
            return div()
                .id("pinned-return-tracks-empty")
                .h(px(0.0))
                .flex_shrink_0();
        };
        let returns = state.project.return_tracks();
        let viewport = self.visible_viewport(state.timeline_frames);
        let extra = if self.tracks.automation_view.enabled {
            returns
                .iter()
                .map(|track| {
                    self.tracks
                        .automation_view
                        .devices
                        .extra_height(super::device_panel::DevicePanelOwner::Return(track.id()))
                })
                .sum::<f32>()
        } else {
            0.0
        };
        let height = (section_height(returns.len()) + extra).min(RETURN_SECTION_MAX_HEIGHT);
        let mut rows = div()
            .id("pinned-return-tracks")
            .debug_selector(|| "pinned-return-tracks".to_owned())
            .h(px(height))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .bg(rgb(theme::color_in(&*cx, theme::PaletteRole::Background)))
            .border_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Border)));
        let active_theme = theme::ActiveTheme::get(cx);
        for (index, track) in returns.iter().enumerate() {
            let id = track.id();
            let selected = self.session_grid.focused_return == Some(id);
            let muted = track.muted();
            let (active_background, active_text) =
                super::track_gain::activator_colors(active_theme, !muted);
            let gain_control = div()
                .w(px(82.0))
                .flex()
                .flex_shrink_0()
                .child(self.return_volume(track, cx));
            let track_name_view = super::track_header::name(active_theme)
                .id(ElementId::Name(
                    format!("return-track-focus-{}", id.value()).into(),
                ))
                .debug_selector(move || format!("return-track-focus-{}", id.value()))
                .relative()
                .children(self.signal_path_marker(hex_project::RoutingOwner::Return(id), cx))
                .child(theme::text(format!(
                    "{} · ",
                    char::from(b'a' + index as u8)
                )))
                .child(self.track_name_label(
                    super::track_name::Target::Return(id),
                    track.name(),
                    cx,
                ));
            let controls = div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(gain_control)
                .child(self.return_tap_button(track, cx))
                .child(self.automation_mode_pill(
                    hex_project::AutomationModeOwner::Return(id),
                    false,
                    cx,
                ))
                .child(self.sample_arm_button(
                    super::sample_recorder::Arm::Output(hex_engine::OutputCaptureId::Return(id)),
                    cx,
                ))
                .child(
                    super::waveform::toggle_button_with_style(
                        if muted { "○" } else { "●" },
                        if muted {
                            "activate return"
                        } else {
                            "deactivate return"
                        },
                        ("return-mute", id.value()),
                        theme::action_style(active_theme)
                            .with_state_colors(active_background, active_text),
                    )
                    .debug_selector(move || format!("return-mute-{}", id.value()))
                    .w(px(20.0))
                    .h(px(14.0))
                    .text_size(px(10.0))
                    .border_1()
                    .border_color(rgb(theme::control_style(active_theme).border))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        super::device_panel::enqueue_return_edit(
                            view,
                            Command::from(hex_project::TrackCommand::ReturnMute {
                                return_track: id,
                                muted: !muted,
                            }),
                            cx,
                        );
                        cx.notify();
                    })),
                )
                .child(
                    return_button(
                        active_theme,
                        format!("return-remove-{}", id.value()),
                        "×",
                        "remove return track",
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        super::device_panel::enqueue_return_edit(
                            view,
                            Command::from(hex_project::TrackCommand::RemoveReturnTrack(id)),
                            cx,
                        );
                        cx.notify();
                    })),
                );
            let header = super::track_header::surface(
                active_theme,
                ElementId::Name(format!("return-track-header-{}", id.value()).into()),
                self.track_header_width(),
                RETURN_ROW_HEIGHT,
                selected,
                None,
            )
            .debug_selector(move || format!("return-track-header-{}", id.value()))
            .on_drop(super::sampler_load::track_drop_listener(
                cx,
                None,
                hex_project::InstrumentLoadPlacement::First,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(track_name_view)
                            .child(controls),
                    )
                    .children(self.track_performance_indicator(
                        active_theme,
                        hex_engine::OutputCaptureId::Return(id),
                    ))
                    .children(self.track_latency_indicator(
                        active_theme,
                        super::track_latency::Owner::Return(id),
                    ))
                    .children([self.meter_slot_or_inline(
                        super::playback_subviews::MeterTarget::Return {
                            id,
                            height: RETURN_ROW_HEIGHT,
                        },
                        &*cx,
                    )]),
            )
            .children(selected.then(|| {
                super::track_header::selection_outline(
                    active_theme,
                    format!("return-selection-outline-{}", id.value()),
                )
            }));
            let automation = super::device_automation::overlay(
                self,
                &state,
                super::device_panel::DevicePanelOwner::Return(id),
                viewport,
                cx,
            );
            let row = div()
                .id(ElementId::Name(
                    format!("return-track-{}", id.value()).into(),
                ))
                .debug_selector(move || format!("return-track-row-{}", id.value()))
                .h(px(RETURN_ROW_HEIGHT))
                .w_full()
                .flex_shrink_0()
                .flex()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .relative()
                        .h_full()
                        .children(automation)
                        .border_b_1()
                        .border_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Border,
                        ))),
                )
                .child(header)
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_return_name_context_menu(event.position, id, window, cx);
                    }),
                );
            let panel = super::device_automation::rows(
                self,
                &state,
                super::device_panel::DevicePanelOwner::Return(id),
                viewport,
                cx,
            );
            rows = rows.child(row).child(panel);
        }
        rows
    }

    pub(super) fn return_send_menu(
        &mut self,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let track_id = track.id();
        let mut menu = div()
            .id(("return-send-menu", track_id.value()))
            .debug_selector(|| format!("return-send-menu-{}", track_id.value()))
            .w(px(245.0))
            .max_h(px(140.0))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .p(px(3.0))
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Raised,
            )))
            .border_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .shadow_lg();
        let Some(state) = self.state.as_ref().cloned() else {
            return menu;
        };
        let returns = state.project.return_tracks();
        if returns.is_empty() {
            return menu.child(
                div()
                    .h(px(20.0))
                    .flex()
                    .items_center()
                    .px(px(4.0))
                    .text_xs()
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text(RETURN_SEND_EMPTY_TEXT)),
            );
        }
        for return_track in returns {
            let return_id = return_track.id();
            let gain = track
                .sends()
                .iter()
                .find(|send| send.return_track() == return_id)
                .map_or(0.0, hex_project::SendLevel::gain);
            let mut row = div()
                .id(ElementId::Name(
                    format!("return-send-row-{}-{}", track_id.value(), return_id.value()).into(),
                ))
                .debug_selector(|| {
                    format!("return-send-row-{}-{}", track_id.value(), return_id.value())
                })
                .h(px(26.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(3.0))
                .px(px(3.0))
                .text_xs()
                .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(theme::text(return_send_row_text(return_track.name()))),
                )
                .child(super::device_panel::return_send_numeric_control(
                    self, cx, track_id, return_id, gain,
                ));
            if gain > 0.0 {
                row = row.bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Surface,
                )));
            }
            menu = menu.child(row);
        }
        menu
    }
}

const RETURN_SEND_EMPTY_TEXT: &str = "no return tracks";

fn return_send_row_text(name: &str) -> String {
    hex_session::service::text::verbatim(name)
}

fn return_button(
    active_theme: theme::ActiveTheme,
    id: String,
    icon: &'static str,
    tooltip: &'static str,
) -> gpui::Stateful<Div> {
    hex_widgets::action(theme::text(icon), theme::action_style(active_theme))
        .id(ElementId::Name(id.clone().into()))
        .debug_selector(move || id.clone())
        .size(px(15.0))
        .text_xs()
        .text_color(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::SecondaryText,
        )))
        .cursor(gpui::CursorStyle::PointingHand)
        .tooltip(move |_, cx| {
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: tooltip.into(),
            })
            .into()
        })
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn return_send_row_label_preserves_saved_return_capitalization() {
        assert_eq!(theme::text(return_send_row_text("FX A")).as_ref(), "FX A");
        assert_eq!(
            theme::text(return_send_row_text("PlateReverb_FX 2")).as_ref(),
            "PlateReverb_FX 2"
        );
        assert_eq!(
            theme::text(RETURN_SEND_EMPTY_TEXT).as_ref(),
            "no return tracks"
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{TestAppContext, VisualTestContext};

    #[gpui::test]
    fn pinned_return_gain_uses_one_compact_slider_in_both_audio_modes(cx: &mut TestAppContext) {
        let (project, _, _, _) = audio_project();
        let mut model = hex_project::Editor::new(project, 8).unwrap();
        model
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "bus".into(),
            }))
            .unwrap();
        let id = model.project().return_tracks()[0].id();
        let (handle, editor) = editor_window(cx, model.project().clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        let selector = |prefix: &str, suffix: &str| {
            Box::leak(format!("{prefix}-{}{suffix}", id.value()).into_boxed_str()) as &'static str
        };
        for mode in [
            hex_session::DocumentAudioMode::Resident,
            hex_session::DocumentAudioMode::VerifiedStreaming,
        ] {
            editor.update(&mut visual, |view, cx| {
                view.audio_pub.document_audio_mode = mode;
                cx.notify();
            });
            visual.run_until_parked();
            let header = visual
                .debug_bounds(selector("return-track-header", ""))
                .unwrap();
            let slider = visual
                .debug_bounds(selector("return-volume", "-slider"))
                .unwrap();
            assert_eq!(slider.size.height, px(14.0));
            assert_eq!(
                visual
                    .debug_bounds(selector("return-volume", ""))
                    .unwrap()
                    .size
                    .height,
                px(18.0)
            );
            assert!(slider.left() >= header.left() && slider.right() <= header.right());
            assert!(slider.top() >= header.top() && slider.bottom() <= header.bottom());
            assert!(
                visual
                    .debug_bounds(selector("return-gain-up", ""))
                    .is_none()
            );
            assert!(
                visual
                    .debug_bounds(selector("return-gain-down", ""))
                    .is_none()
            );
        }
    }
}
