//! One physical scroll burst owns one parameter gesture. Keep this independent
//! of window pointer capture, and let ordinary horizontal scrolling pass.
use super::*;
use gpui::{ScrollWheelEvent, TouchPhase};
use std::time::Duration;

pub(in crate::numeric_control) struct Wheel {
    pub(in crate::numeric_control) previous: f64,
    quiet: gpui::Task<()>,
}
impl NumericControl {
    /// Controller bursts share wheel gesture ownership and quiet-time commit.
    /// A step is one integer choice or 1/127 of the control's scaled travel.
    pub fn adjust_from_controller(&mut self, steps: i32, cx: &mut Context<Self>) {
        if steps == 0 || !self.can_adjust_burst() {
            return;
        }
        let delta = f64::from(steps);
        let adjusted = if self.spec.integer_values() {
            self.spec.step(self.draft, delta, false)
        } else {
            self.spec.adjust(self.draft, delta / 127.)
        };
        if let Ok(next) = adjusted {
            self.apply_burst(next, cx);
        }
    }

    /// Absolute CCs select a scaled position independently of the current draft.
    pub fn set_from_controller(&mut self, position: u8, cx: &mut Context<Self>) {
        if self.can_adjust_burst()
            && position <= 127
            && let Ok(next) = self.spec.from_normalized(f64::from(position) / 127.)
        {
            self.apply_burst(next, cx);
        }
    }

    fn can_adjust_burst(&self) -> bool {
        self.availability.interactive()
            && !self.editing.is_editing()
            && self.press.is_none()
            && self.pending_busy_press.is_none()
    }

    pub(in crate::numeric_control) fn finish_wheel(
        &mut self,
        cancel: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(wheel) = self.wheel.take() else {
            return;
        };
        if cancel {
            self.draft = wheel.previous;
            self.edit
                .set_plain_text(self.spec.format(self.draft).unwrap_or_default());
        }
        self.value = self.draft;
        cx.emit(NumericControlEvent {
            phase: if cancel {
                NumericEventPhase::Cancel
            } else {
                NumericEventPhase::Commit
            },
            value: self.draft,
            gesture: self.active_gesture.take(),
        });
        cx.notify();
    }

    pub(in crate::numeric_control) fn wheel_input(
        &mut self,
        event: &ScrollWheelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_adjust_burst() {
            return;
        }
        if matches!(event.touch_phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            if self.wheel.is_some() {
                self.finish_wheel(matches!(event.touch_phase, TouchPhase::Cancelled), cx);
                cx.stop_propagation();
            }
            return;
        }
        let m = event.modifiers;
        if m.control || m.platform || m.alt {
            return;
        }
        let delta = event.physical_wheel_ticks().unwrap_or_else(|| {
            event
                .physical_delta()
                .pixel_delta(px(24.))
                .map(|p| f32::from(p) / 24.)
        });
        let units = if m.shift && delta.y == 0. {
            delta.x
        } else if delta.x.abs() > delta.y.abs() {
            return;
        } else {
            delta.y
        };
        if !units.is_finite() || units == 0. {
            return;
        }
        cx.stop_propagation();
        if event.is_momentum {
            return;
        }
        let units = f64::from(units.clamp(-16., 16.));
        let adjusted = self.spec.wheel_adjust(self.draft, units, m.shift);
        let Ok(next) = adjusted else { return };
        if self.wheel.is_none() && next != self.draft {
            self.focus.focus(window);
        }
        self.apply_burst(next, cx);
    }

    fn apply_burst(&mut self, next: f64, cx: &mut Context<Self>) {
        if self.wheel.is_none() && next == self.draft {
            return;
        }
        if self.wheel.is_none() {
            self.active_gesture = Some(NumericGestureId(Rc::new(())));
            cx.emit(NumericControlEvent {
                phase: NumericEventPhase::Begin,
                value: self.draft,
                gesture: self.active_gesture.clone(),
            });
        }
        let id = self.active_gesture.clone();
        let quiet = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.active_gesture == id {
                    v.finish_wheel(false, cx)
                }
            });
        });
        if let Some(wheel) = &mut self.wheel {
            wheel.quiet = quiet;
        } else {
            self.wheel = Some(Wheel {
                previous: self.draft,
                quiet,
            });
        }
        if self.draft != next {
            self.preview_change(next, cx);
        }
    }
}
