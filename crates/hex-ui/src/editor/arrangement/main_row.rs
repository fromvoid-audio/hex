//! Arrangement Main track row, automation foldout, and header controls.
use super::ruler_and_grid::{ArrangementGridData, main_track_grid_layer};
use crate::editor::EditorView;
use crate::editor::viewport::Viewport;
use crate::theme;
use gpui::{
    Context, Div, MouseButton, MouseDownEvent, ScrollWheelEvent, Window, canvas, div, prelude::*,
    px, rgb,
};

impl EditorView {
    pub(super) fn main_track_row(
        &mut self,
        viewport: Viewport,
        grid: ArrangementGridData<'_>,
        routing_open: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let scale = window.scale_factor();
        let active_theme = theme::ActiveTheme::get(cx);
        let state = self.state.clone();
        let automation = state.as_ref().and_then(|state| {
            crate::editor::device_automation::overlay(
                self,
                state,
                crate::editor::device_panel::DevicePanelOwner::Main,
                viewport,
                cx,
            )
        });
        let lane_entity = cx.entity();
        let section_coverage = state
            .as_ref()
            .filter(|state| !state.project.arrangement_sections().is_empty())
            .map(|_| crate::section_surface::SectionCoverage::default());
        let section_elements =
            self.section_elements(viewport, scale, window, cx, section_coverage.as_ref());
        let scene_drop_move_entity = cx.entity();
        let lane = div()
            .id("main-track-lane")
            .debug_selector(|| "main-track-lane".to_owned())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .on_drag_move::<crate::editor::arrangement_sections::ConsoleSceneDrag>(
                move |event, _, cx| {
                    if let Some(drag) = event
                        .dragged_item()
                        .downcast_ref::<crate::editor::arrangement_sections::ConsoleSceneDrag>(
                    ) {
                        let pos = event.event.position;
                        let modifiers = event.event.modifiers;
                        scene_drop_move_entity.update(cx, |view, cx| {
                            if view.hover_console_scene_on_main_track(
                                drag,
                                f32::from(pos.x),
                                f32::from(pos.y),
                                modifiers,
                            ) {
                                cx.notify();
                            }
                        });
                    }
                },
            )
            .on_drop(cx.listener(
                |view, drag: &crate::editor::arrangement_sections::ConsoleSceneDrag, window, cx| {
                    let pos = window.mouse_position();
                    let modifiers = window.modifiers();
                    view.drop_console_scene_on_main_track(
                        drag,
                        f32::from(pos.x),
                        f32::from(pos.y),
                        modifiers,
                    );
                    cx.notify();
                },
            ))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.section_lane_menu(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                        event.position,
                        event.modifiers,
                        window,
                        cx,
                    );
                    cx.stop_propagation();
                }),
            )
            .children([main_track_grid_layer(grid, viewport, scale)])
            .child(crate::editor::arrangement_map::view(
                self,
                viewport,
                section_coverage,
            ))
            .children(self.main_time_selection_overlay(viewport, active_theme))
            .children(section_elements)
            .children([self.section_pointer_events(cx)])
            .children(automation)
            .child(
                canvas(
                    {
                        let slots = std::rc::Rc::clone(&self.audio_pub.playback_subviews.slots);
                        move |bounds, _, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.arrangement_main_top = Some(f32::from(bounds.origin.y));
                            }
                        }
                    },
                    move |bounds, _, window, cx| {
                        let visible =
                            super::clip_bounds_to_mask(bounds, window.content_mask().bounds);
                        lane_entity.update(cx, |view, _| {
                            view.timeline_caches.main_track_lane_bounds =
                                (visible.size.width > px(0.0) && visible.size.height > px(0.0))
                                    .then_some(crate::editor::drag::LaneBounds {
                                        left: f32::from(visible.origin.x),
                                        width: f32::from(visible.size.width),
                                        top: f32::from(visible.origin.y),
                                        height: f32::from(visible.size.height),
                                    });
                            view.timeline_caches.main_track_lane_epoch =
                                view.timeline_caches.drag_layout_generation;
                        });
                    },
                )
                .absolute()
                .inset_0(),
            )
            .children(self.arrangement_tool_cursor_layer())
            .children([self.locator_lines(viewport, 0.0, "locator-main-line", active_theme)]);
        let row = div()
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _, cx| {
                view.resize_row_wheel(None, event, cx);
            }))
            .debug_selector(|| "pinned-main-track".to_owned())
            .h(px(self.main_track_height()))
            .min_h(px(crate::editor::track_layout::HEADER_ONLY_HEIGHT))
            .flex_shrink()
            .flex()
            .border_t_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )))
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )))
            .child(lane)
            .child(
                div()
                    .id("main-track-header")
                    .relative()
                    .children(self.signal_path_marker(hex_project::RoutingOwner::Main, cx))
                    .on_drop(crate::editor::sampler_load::track_drop_listener(
                        cx,
                        None,
                        hex_project::InstrumentLoadPlacement::First,
                    ))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|view, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            view.open_automation_owner_menu(
                                crate::editor::device_panel::DevicePanelOwner::Main,
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        crate::editor::device_panel::select_main(view, window, cx)
                    }))
                    .relative()
                    .children(self.main_track_resize_handles(cx))
                    .debug_selector(|| "main-track-header".to_owned())
                    .w(px(self.track_header_width()))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .pt(px(3.))
                    .pb(px(3.))
                    .gap_1()
                    .px_1()
                    .border_l_1()
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Border,
                    )))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Raised,
                    )))
                    .hover(move |style| {
                        style.bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Hover,
                        )))
                    })
                    .text_xs()
                    .child(
                        div()
                            .debug_selector(|| "main-track-name".into())
                            .child(theme::text("main")),
                    )
                    .child(div().flex_1())
                    .children(self.track_latency_indicator(
                        active_theme,
                        crate::editor::track_latency::Owner::Main,
                    ))
                    .child(self.routing_toggle_button(routing_open, cx))
                    .child(self.main_mono_button(active_theme, 28.0, false, cx))
                    .child(self.main_processing_bypass_button(active_theme, 18.0, false, cx))
                    .child(self.automation_mode_pill(
                        hex_project::AutomationModeOwner::Main,
                        false,
                        cx,
                    ))
                    .child(self.sample_arm_button(crate::editor::sample_recorder::Arm::Main, cx))
                    .children(
                        (self.main_track_height()
                            > crate::editor::track_layout::HEADER_ONLY_HEIGHT)
                            .then(|| self.main_track_controls(cx)),
                    )
                    .children([self.meter_slot_or_inline(
                        crate::editor::playback_subviews::MeterTarget::Main {
                            height: self.main_track_height(),
                        },
                        &*cx,
                    )]),
            );
        let extra = state.as_ref().map(|state| {
            crate::editor::device_automation::rows(
                self,
                state,
                crate::editor::device_panel::DevicePanelOwner::Main,
                viewport,
                cx,
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_shrink()
            .min_h(px(crate::editor::track_layout::HEADER_ONLY_HEIGHT))
            .child(row)
            .children(extra.map(|rows| {
                div()
                    .id("main-automation-rows")
                    .max_h(px(crate::editor::device_automation::LANE_HEIGHT))
                    .overflow_y_scroll()
                    .child(rows)
            }))
    }
}
