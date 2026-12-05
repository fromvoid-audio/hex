//! Pitch-line pointer capture and drag interaction for the project tuning editor.

use super::*;

impl EditorView {
    fn capture_tuning_pointer(&self, window: &mut Window, cx: &Context<Self>) -> bool {
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        let generation = self.project_generation;
        window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            gpui::CursorStyle::ResizeLeftRight,
            move |event, window, cx| {
                let _ = owner.update(cx, |view, cx| {
                    if view.project_generation != generation || view.settings.tuning.drag.is_none()
                    {
                        return;
                    }
                    // Focus may change before the next completed paint/blur.
                    // Do not let that press finish a now-unfocused edit.
                    if !view.settings.tuning.open || !view.settings.tuning.focus.is_focused(window)
                    {
                        view.tuning_change(view.settings.tuning.value, NumericEventPhase::Cancel);
                        cx.notify();
                        return;
                    }
                    if let Some(event) = event.downcast_ref::<MouseMoveEvent>() {
                        view.tuning_pointer_move(event, cx);
                    } else if let Some(event) = event.downcast_ref::<MouseUpEvent>()
                        && event.button == MouseButton::Left
                    {
                        view.tuning_pointer_up(event, cx);
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if view.project_generation == generation && view.settings.tuning.drag.is_some()
                    {
                        view.tuning_change(view.settings.tuning.value, NumericEventPhase::Cancel);
                        cx.notify();
                    }
                });
            },
            cx,
        )
    }

    pub(super) fn tuning_pointer_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds) = self.settings.tuning.pitch_bounds else {
            return;
        };
        let s = self.settings.tuning.value.scale();
        let x = f32::from(event.position.x);
        let left = f32::from(bounds.left());
        let width = f32::from(bounds.size.width).max(1.0);
        let cents = ((x - left) / width).clamp(0.0, 1.0) * s.period_cents();
        let closest = (0..s.count()).min_by(|a, b| {
            (s.cents()[*a] - cents)
                .abs()
                .total_cmp(&(s.cents()[*b] - cents).abs())
        });
        let hit =
            closest.filter(|i| (s.cents()[*i] - cents).abs() / s.period_cents() * width < 10.0);
        if event.button == MouseButton::Right {
            if let Some(index) = hit {
                self.settings.tuning.selected = index;
            }
            self.settings.tuning.context = hit;
            cx.notify();
            return;
        }
        if self.settings.tuning.client.is_recovery_pending() {
            self.settings.tuning.error = self
                .settings
                .tuning
                .client
                .begin(self.project_generation, self.settings.tuning.value)
                .err()
                .map(str::to_owned);
            self.settings.tuning.drag = None;
            cx.notify();
            return;
        }
        if self.settings.tuning.client.snapshot().is_none() && self.edit_pending() {
            self.settings.tuning.error = Some("wait for pending project changes".into());
            cx.notify();
            return;
        }
        if self.settings.tuning.client.has_pending_terminal() {
            // The admitted terminal keeps canonical custody, but no pointer.
            return;
        }
        self.settings.tuning.focus.focus(window);
        if event.click_count >= 2 {
            if let Some(i) = hit {
                self.settings.tuning.selected = i;
                self.tuning_scale_action(4, cx);
                return;
            }
            let mut next = s;
            if let Some(i) = next.insert_degree(cents) {
                self.settings.tuning.selected = i;
                if let Ok(tuning) = ProjectTuning::new(
                    self.settings.tuning.value.enabled(),
                    next,
                    self.settings.tuning.value.audition(),
                ) {
                    if !self.capture_tuning_pointer(window, cx) {
                        return;
                    }
                    self.tuning_change(tuning, NumericEventPhase::Change);
                    self.settings.tuning.drag = Some(Drag {
                        degree: i,
                        anchor_x: x,
                        anchor_cents: cents,
                    });
                }
            }
        } else if let Some(i) = hit {
            if !self.capture_tuning_pointer(window, cx) {
                return;
            }
            self.settings.tuning.selected = i;
            self.settings.tuning.pair = s.root_degree();
            self.tuning_change(self.settings.tuning.value, NumericEventPhase::Begin);
            self.settings.tuning.drag = Some(Drag {
                degree: i,
                anchor_x: x,
                anchor_cents: s.cents()[i],
            });
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn tuning_pointer_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let (Some(drag), Some(bounds)) =
            (self.settings.tuning.drag, self.settings.tuning.pitch_bounds)
        else {
            return;
        };
        let mut s = self.settings.tuning.value.scale();
        let speed = if event.modifiers.shift { 0.1 } else { 1.0 };
        let cents = drag.anchor_cents
            + (f32::from(event.position.x) - drag.anchor_x) / f32::from(bounds.size.width).max(1.0)
                * s.period_cents()
                * speed;
        let cents = if self.settings.tuning.snap {
            edits::snap_node_cents(cents, s.cents()[s.root_degree()])
        } else {
            cents
        };
        s.move_degree(drag.degree, cents);
        if let Ok(next) = ProjectTuning::new(
            self.settings.tuning.value.enabled(),
            s,
            self.settings.tuning.value.audition(),
        ) {
            self.tuning_change(next, NumericEventPhase::Change);
        }
        if self.settings.tuning.last_variations.elapsed() > Duration::from_millis(80) {
            self.refresh_tuning_variations(cx);
        }
        cx.notify();
    }

    fn tuning_pointer_up(&mut self, _: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.settings.tuning.drag.take().is_some() {
            self.tuning_change(self.settings.tuning.value, NumericEventPhase::Commit);
            self.refresh_tuning_variations(cx);
            cx.notify();
        }
    }
}
