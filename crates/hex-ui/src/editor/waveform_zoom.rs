//! Ableton Live-style global vertical waveform zoom control and state.
//! Display-only vertical scaling (`0..+48 dB`) synced across Arrangement,
//! Audio Clip Detail, and loading import clips; never mutates audio or project state.
use super::{EditorView, waveform::WaveformVerticalZoom};
use crate::theme::{self, PaletteRole as Color};
use gpui::{
    Bounds, Context, CursorStyle, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ScrollWheelEvent, canvas, div, point, prelude::*, px, relative, rgb, rgba, size,
};

/// Pixels of vertical or horizontal drag spanning the full `0..+48 dB` zoom range.
const DRAG_SPAN_PX: f32 = 240.0;
const FINE_DRAG_FACTOR: f32 = 0.25;

#[derive(Clone, Copy, Debug)]
struct ZoomDrag {
    start_x: f32,
    start_y: f32,
    start_tenths: u16,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    current: WaveformVerticalZoom,
    remembered: WaveformVerticalZoom,
    drag: Option<ZoomDrag>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            current: WaveformVerticalZoom::UNITY,
            remembered: WaveformVerticalZoom::DEFAULT_TOGGLE,
            drag: None,
        }
    }
}

impl State {
    pub(super) const fn current(self) -> WaveformVerticalZoom {
        self.current
    }
}

fn drag_zoom(start_tenths: u16, dx: f32, dy: f32, fine: bool) -> WaveformVerticalZoom {
    if !dx.is_finite() || !dy.is_finite() {
        return WaveformVerticalZoom::from_tenths_db(start_tenths);
    }
    // Upward vertical drag (`-dy`) or rightward horizontal drag (`+dx`) increases zoom.
    let delta_px = if dy.abs() >= dx.abs() { -dy } else { dx };
    let scale = if fine { FINE_DRAG_FACTOR } else { 1.0 };
    let delta_tenths =
        (delta_px * scale / DRAG_SPAN_PX) * f32::from(WaveformVerticalZoom::MAX.tenths_db());
    let next = (f32::from(start_tenths) + delta_tenths)
        .round()
        .clamp(0.0, f32::from(WaveformVerticalZoom::MAX.tenths_db())) as u16;
    WaveformVerticalZoom::from_tenths_db(next)
}

impl EditorView {
    pub(super) fn global_waveform_zoom(&self) -> WaveformVerticalZoom {
        self.timeline_nav.waveform_zoom.current()
    }

    /// Update global vertical waveform zoom across both Arrangement and Clip Detail views.
    /// Keeps each view's independent Linear/Decibel scale untouched.
    pub(super) fn set_global_waveform_zoom(&mut self, zoom: WaveformVerticalZoom) {
        self.timeline_nav.waveform_zoom.current = zoom;
        if zoom.is_zoomed() {
            self.timeline_nav.waveform_zoom.remembered = zoom;
        }
        self.timeline_caches
            .waveform_geometry_cache
            .set_vertical_zoom(zoom);
        self.audio_detail
            .waveform_geometry_cache
            .set_vertical_zoom(zoom);
        self.status = if zoom.is_zoomed() {
            format!("waveform zoom · {}", zoom.label())
        } else {
            "waveform zoom · off".into()
        };
    }

    /// Toggle vertical zoom on/off, remembering the last non-unity zoom level
    /// (defaulting to `+12 dB` on first activation, matching Ableton Live).
    pub(super) fn toggle_global_waveform_zoom(&mut self) {
        if self.timeline_nav.waveform_zoom.current.is_zoomed() {
            self.timeline_nav.waveform_zoom.remembered = self.timeline_nav.waveform_zoom.current;
            self.set_global_waveform_zoom(WaveformVerticalZoom::UNITY);
        } else {
            let target = if self.timeline_nav.waveform_zoom.remembered.is_zoomed() {
                self.timeline_nav.waveform_zoom.remembered
            } else {
                WaveformVerticalZoom::DEFAULT_TOGGLE
            };
            self.set_global_waveform_zoom(target);
        }
    }

    pub(super) fn step_global_waveform_zoom(&mut self, increase: bool) {
        self.set_global_waveform_zoom(self.timeline_nav.waveform_zoom.current.stepped(increase));
    }

    pub(super) fn reset_global_waveform_zoom(&mut self) {
        self.set_global_waveform_zoom(WaveformVerticalZoom::UNITY);
    }

    fn begin_waveform_zoom_drag(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.timeline_nav.waveform_zoom.drag = Some(ZoomDrag {
            start_x: x,
            start_y: y,
            start_tenths: self.timeline_nav.waveform_zoom.current.tenths_db(),
        });
    }

    fn update_waveform_zoom_drag(&mut self, x: f32, y: f32, fine: bool) -> bool {
        let Some(drag) = self.timeline_nav.waveform_zoom.drag else {
            return false;
        };
        let next = drag_zoom(drag.start_tenths, x - drag.start_x, y - drag.start_y, fine);
        if next != self.timeline_nav.waveform_zoom.current {
            self.set_global_waveform_zoom(next);
            return true;
        }
        false
    }

    fn finish_waveform_zoom_drag(&mut self) -> bool {
        self.timeline_nav.waveform_zoom.drag.take().is_some()
    }

    fn wheel_waveform_zoom(&mut self, delta_y: f32) -> bool {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return false;
        }
        let step = WaveformVerticalZoom::WHEEL_STEP_TENTHS;
        let current = self.timeline_nav.waveform_zoom.current.tenths_db();
        let next = if delta_y > 0.0 {
            WaveformVerticalZoom::from_tenths_db(current.saturating_add(step))
        } else {
            WaveformVerticalZoom::from_tenths_db(current.saturating_sub(step))
        };
        if next != self.timeline_nav.waveform_zoom.current {
            self.set_global_waveform_zoom(next);
            true
        } else {
            false
        }
    }

    /// Compact Ableton Live-style vertical waveform zoom toggle + scrub control
    /// mounted in the Arrangement ruler header corner above the track headers.
    pub(super) fn waveform_zoom_control(&self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let zoom = self.timeline_nav.waveform_zoom.current;
        let zoomed = zoom.is_zoomed();
        let accent = theme::color_in(active_theme, Color::Primary);
        let style = theme::action_style(active_theme);
        let icon_color = if zoomed {
            theme::readable_text(accent, theme::color_in(active_theme, Color::Background))
        } else {
            style.text
        };

        // 3-bar mini waveform glyph that expands vertically when zoom is active.
        let glyph = canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let cx_pos = f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.5;
                let cy_pos = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
                let heights = if zoomed {
                    [5.0_f32, 11.0, 7.0]
                } else {
                    [3.0_f32, 7.0, 4.0]
                };
                let offsets = [-4.0_f32, 0.0, 4.0];
                let color = rgb(icon_color);
                for (dx, h) in offsets.into_iter().zip(heights) {
                    window.paint_quad(gpui::fill(
                        Bounds::new(
                            point(px(cx_pos + dx - 1.0), px(cy_pos - h * 0.5)),
                            size(px(2.0), px(h)),
                        ),
                        color,
                    ));
                }
            },
        )
        .w(px(14.0))
        .h(px(13.0));

        let toggle = div()
            .id("waveform-zoom-toggle")
            .debug_selector(|| "waveform-zoom-toggle".into())
            .w(px(22.0))
            .h(px(super::arrangement::ARRANGEMENT_RULER_CONTROL_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(rgb(if zoomed { accent } else { style.background }))
            .border_1()
            .border_color(rgb(if zoomed {
                accent
            } else {
                theme::color_in(active_theme, Color::Border)
            }))
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("waveform vertical zoom"),
                    description: shortcut!(
                        "click to toggle · ",
                        option,
                        "-click to reset · ",
                        cmd,
                        "-alt-+/−/0 (display only)"
                    )
                    .into(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.modifiers.alt {
                        view.reset_global_waveform_zoom();
                    } else {
                        view.toggle_global_waveform_zoom();
                    }
                    cx.notify();
                }),
            )
            .child(glyph);

        let entity = cx.entity();
        let drag_active = self.timeline_nav.waveform_zoom.drag.is_some();
        let slider = div()
            .id("waveform-zoom-slider")
            .debug_selector(|| "waveform-zoom-slider".into())
            .relative()
            .w(px(56.0))
            .h(px(super::arrangement::ARRANGEMENT_RULER_CONTROL_HEIGHT))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .cursor(CursorStyle::ResizeUpDown)
            .bg(rgb(style.background))
            .border_1()
            .border_l_0()
            .border_color(rgb(if zoomed || drag_active {
                accent
            } else {
                theme::color_in(active_theme, Color::Border)
            }))
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("waveform zoom level"),
                    description: shortcut!(
                        "drag up/down or scroll to zoom 0..+48 db · shift fine · double-click or ",
                        option,
                        "-click to reset"
                    )
                    .into(),
                })
                .into()
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.modifiers.alt || event.click_count >= 2 {
                        view.timeline_nav.waveform_zoom.drag = None;
                        view.reset_global_waveform_zoom();
                        cx.notify();
                        return;
                    }
                    view.begin_waveform_zoom_drag(
                        f32::from(event.position.x),
                        f32::from(event.position.y),
                    );
                    cx.notify();
                }),
            )
            .on_scroll_wheel(cx.listener(|view, event: &ScrollWheelEvent, _, cx| {
                let delta_y = f32::from(event.physical_delta().pixel_delta(px(24.0)).y);
                if view.wheel_waveform_zoom(delta_y) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .when(zoomed, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(relative(zoom.fraction()))
                        .bg(rgba((accent << 8) | 0x38)),
                )
            })
            .child(
                div()
                    .relative()
                    .text_xs()
                    .text_color(rgb(if zoomed {
                        theme::color_in(active_theme, Color::Text)
                    } else {
                        theme::color_in(active_theme, Color::Muted)
                    }))
                    .child(theme::text(zoom.label())),
            )
            .when(drag_active, |el| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |_, _, window, _| {
                            let move_entity = entity.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if !phase.capture() {
                                    return;
                                }
                                let changed = move_entity.update(cx, |view, cx| {
                                    if event.pressed_button != Some(MouseButton::Left) {
                                        let ended = view.finish_waveform_zoom_drag();
                                        if ended {
                                            cx.notify();
                                        }
                                        return ended;
                                    }
                                    let updated = view.update_waveform_zoom_drag(
                                        f32::from(event.position.x),
                                        f32::from(event.position.y),
                                        event.modifiers.shift,
                                    );
                                    if updated {
                                        cx.notify();
                                    }
                                    true
                                });
                                if changed {
                                    cx.stop_propagation();
                                }
                            });
                            let up_entity = entity.clone();
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if !phase.capture() || event.button != MouseButton::Left {
                                    return;
                                }
                                let ended = up_entity.update(cx, |view, cx| {
                                    let ended = view.finish_waveform_zoom_drag();
                                    if ended {
                                        cx.notify();
                                    }
                                    ended
                                });
                                if ended {
                                    cx.stop_propagation();
                                }
                            });
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            });

        div()
            .debug_selector(|| "waveform-zoom-control".into())
            .flex()
            .items_center()
            .children([toggle, slider])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_zoom_supports_vertical_horizontal_and_shift_fine_scrubbing() {
        // Dragging up a quarter of the span from 0 dB reaches +12.0 dB.
        assert_eq!(
            drag_zoom(0, 0.0, -60.0, false),
            WaveformVerticalZoom::DEFAULT_TOGGLE
        );
        // Dragging down clamps cleanly at 0 dB.
        assert_eq!(
            drag_zoom(60, 0.0, 200.0, false),
            WaveformVerticalZoom::UNITY
        );
        assert_eq!(drag_zoom(0, 240.0, 0.0, false).db(), 48.0);
        // Dragging up beyond max clamps cleanly at +48.0 dB.
        assert_eq!(
            drag_zoom(120, 0.0, -300.0, false),
            WaveformVerticalZoom::MAX
        );
        // Horizontal rightward drag works too.
        assert_eq!(
            drag_zoom(0, 60.0, 0.0, false),
            WaveformVerticalZoom::DEFAULT_TOGGLE
        );
        // Shift fine drag moves at 1/4 sensitivity (+3.0 dB instead of +12.0 dB).
        assert_eq!(
            drag_zoom(0, 0.0, -60.0, true),
            WaveformVerticalZoom::from_tenths_db(30)
        );
        // Non-finite input leaves zoom unchanged.
        assert_eq!(
            drag_zoom(90, f32::NAN, 0.0, false),
            WaveformVerticalZoom::from_tenths_db(90)
        );
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn global_waveform_zoom_toggle_drag_reset_and_shortcuts_sync_all_views(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::waveform::WaveformAmplitudeScale;
        use gpui::{Modifiers, VisualTestContext};

        let (handle, entity, _) = crate::editor::gain_lane::tests::native::window(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();

        // Starts at 0 dB across both Arrangement and Clip Detail caches.
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), WaveformVerticalZoom::UNITY);
            assert_eq!(
                view.timeline_caches.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::UNITY
            );
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::UNITY
            );
        });

        // Clicking toggle activates default +12 dB globally without changing Linear/dB independence.
        let toggle = visual
            .debug_bounds("waveform-zoom-toggle")
            .expect("waveform zoom toggle rendered in arrangement header");
        visual.simulate_mouse_down(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.global_waveform_zoom(),
                WaveformVerticalZoom::DEFAULT_TOGGLE
            );
            assert_eq!(
                view.timeline_caches.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::DEFAULT_TOGGLE
            );
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::DEFAULT_TOGGLE
            );
            assert_eq!(
                view.timeline_caches
                    .waveform_geometry_cache
                    .amplitude_scale(),
                WaveformAmplitudeScale::Linear
            );
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.amplitude_scale(),
                WaveformAmplitudeScale::Linear
            );
            assert_eq!(view.worker_requests_pending, 0);
        });

        // Dragging slider upward increases zoom smoothly and remembers it across toggle off/on.
        let slider = visual
            .debug_bounds("waveform-zoom-slider")
            .expect("waveform zoom slider rendered");
        let start = slider.center();
        let up = point(start.x, start.y - px(30.0)); // +6 dB -> +18 dB
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(up, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(up, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let expected_dragged = WaveformVerticalZoom::from_tenths_db(180);
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), expected_dragged);
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.vertical_zoom(),
                expected_dragged
            );
        });

        // Toggle OFF -> 0 dB; toggle ON -> restores remembered +18 dB.
        visual.simulate_mouse_down(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), WaveformVerticalZoom::UNITY);
        });
        visual.simulate_mouse_down(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(toggle.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), expected_dragged);
        });

        // Option-click slider resets immediately to 0 dB.
        visual.simulate_mouse_down(
            slider.center(),
            MouseButton::Left,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        visual.simulate_mouse_up(
            slider.center(),
            MouseButton::Left,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        );
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), WaveformVerticalZoom::UNITY);
        });

        // Keyboard shortcuts step +3 dB, -3 dB, and reset to 0 dB globally.
        visual.simulate_keystrokes("secondary-alt-=");
        visual.simulate_keystrokes("secondary-alt-=");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.global_waveform_zoom(),
                WaveformVerticalZoom::from_tenths_db(60)
            );
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::from_tenths_db(60)
            );
        });
        visual.simulate_keystrokes("secondary-alt--");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.global_waveform_zoom(),
                WaveformVerticalZoom::from_tenths_db(30)
            );
        });
        visual.simulate_keystrokes("secondary-alt-0");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.global_waveform_zoom(), WaveformVerticalZoom::UNITY);
            assert_eq!(
                view.audio_detail.waveform_geometry_cache.vertical_zoom(),
                WaveformVerticalZoom::UNITY
            );
            assert_eq!(view.worker_requests_pending, 0);
        });
    }
}
