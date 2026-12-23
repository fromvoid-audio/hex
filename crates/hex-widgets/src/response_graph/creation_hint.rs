//! Bounded owner-resolved blank-plot guidance, sharing press hit arbitration.
use super::*;

/// Small owner-authored curve icon in graph coordinates: x increases right and
/// y increases up. Paths have 2..=16 finite normalized points. IDs are nonempty
/// ASCII letters/digits/hyphens/underscores, at most 48 bytes, for debug selectors.
/// Invalid hints are omitted; they never alter the underlying creation protocol.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResponseGraphCreationHint {
    pub id: &'static str,
    pub points: &'static [[f32; 2]],
}

impl ResponseGraphCreationHint {
    fn valid(self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 48
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            && (2..=16).contains(&self.points.len())
            && self
                .points
                .iter()
                .flatten()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Hover {
    pointer: Point<Pixels>,
    modifiers: Modifiers,
    hint: ResponseGraphCreationHint,
}

#[derive(Clone, Copy)]
pub(super) enum Hit {
    Node(u32),
    Blank { inside_plot: bool },
}

impl ResponseGraph {
    /// Opt into owner-authored blank creation guidance. This does not enable
    /// creation or change click/drag events. Identical setters preserve stable
    /// hover through owner redraws, including live analyzer model updates.
    pub fn set_creation_hint_resolver(
        &mut self,
        resolver: Option<fn([f32; 2], ResponseGraphCreationTrigger) -> ResponseGraphCreationHint>,
        cx: &mut Context<Self>,
    ) {
        let same = match (self.creation_hint_resolver, resolver) {
            (None, None) => true,
            (Some(left), Some(right)) => std::ptr::fn_addr_eq(left, right),
            _ => false,
        };
        if !same {
            self.creation_hint_resolver = resolver;
            self.refresh_creation_hint(cx);
        }
    }

    /// Node radius wins even in axis margins; blank creation retains its legacy
    /// clamping behavior, while hover guidance is restricted to the actual plot.
    pub(super) fn pointer_hit(&self, pointer: Point<Pixels>) -> Option<([f32; 2], Hit)> {
        let raw = self.unclamped_position(pointer)?;
        if !raw.iter().all(|value| value.is_finite()) {
            return None;
        }
        let plot = self.plot_bounds()?;
        let width = f32::from(plot.size.width);
        let height = f32::from(plot.size.height);
        let hit = self
            .model
            .nodes
            .iter()
            .filter_map(|node| {
                let dx = (node.position[0] - raw[0]) * width;
                let dy = (node.position[1] - raw[1]) * height;
                let distance = dx.mul_add(dx, dy * dy);
                (distance <= NODE_RADIUS * NODE_RADIUS).then_some((distance, node.id))
            })
            .min_by(|left, right| left.0.total_cmp(&right.0));
        Some((
            raw.map(|value| value.clamp(0.0, 1.0)),
            hit.map_or(
                Hit::Blank {
                    inside_plot: plot.contains(&pointer),
                },
                |(_, id)| Hit::Node(id),
            ),
        ))
    }

    fn resolve_creation_hint(&self, pointer: Point<Pixels>, modifiers: Modifiers) -> Option<Hover> {
        if !self.editable
            || !self.creation_enabled
            || self.drag.is_some()
            || self.press.is_some()
            || self.scroll.active()
        {
            return None;
        }
        let resolver = self.creation_hint_resolver?;
        let (position, Hit::Blank { inside_plot: true }) = self.pointer_hit(pointer)? else {
            return None;
        };
        let (hint_position, trigger) = if modifiers == Modifiers::default()
            && let Some((_, peak_position)) = self.hit_spectrum_peak(pointer)
        {
            (peak_position, ResponseGraphCreationTrigger::SpectrumPeak)
        } else if modifiers == Modifiers::default()
            && let Some(curve_position) = self.resolve_curve_hover(pointer)
        {
            (curve_position, ResponseGraphCreationTrigger::Grab)
        } else if self.marquee_start == MarqueeStart::Blank
            && self.creation_drag_enabled
            && modifiers == Modifiers::secondary_key()
        {
            (position, ResponseGraphCreationTrigger::Grab)
        } else {
            (position, ResponseGraphCreationTrigger::Click)
        };
        let hint = resolver(hint_position, trigger);
        hint.valid().then_some(Hover {
            pointer,
            modifiers,
            hint,
        })
    }

    pub(super) fn clear_creation_hint(&mut self, cx: &mut Context<Self>) {
        if self.creation_hover.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn refresh_creation_hint(&mut self, cx: &mut Context<Self>) {
        let next = self
            .creation_hover
            .and_then(|hover| self.resolve_creation_hint(hover.pointer, hover.modifiers));
        if next != self.creation_hover {
            self.creation_hover = next;
            cx.notify();
        }
    }

    pub(super) fn hover_creation_hint(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let next = event
            .pressed_button
            .is_none()
            .then(|| self.resolve_creation_hint(event.position, event.modifiers))
            .flatten();
        if next != self.creation_hover {
            self.creation_hover = next;
            cx.notify();
        }
    }

    /// Refresh active hover guidance and curve preview when window-level
    /// modifiers change while the graph itself may not hold keyboard focus.
    pub fn set_hover_modifiers(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        self.hover_modifiers_changed(modifiers, cx);
    }

    pub(super) fn hover_modifiers_changed(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        if let Some(hover) = self.creation_hover {
            if modifiers == Modifiers::default() {
                self.refresh_curve_hover_at(hover.pointer, cx);
            } else {
                self.clear_curve_hover(cx);
                self.reset_spectrum_grab(cx);
            }
            let next = self.resolve_creation_hint(hover.pointer, modifiers);
            if next != self.creation_hover {
                self.creation_hover = next;
                cx.notify();
            }
        } else if modifiers != Modifiers::default() {
            self.clear_curve_hover(cx);
            self.reset_spectrum_grab(cx);
        }
    }

    pub(super) fn creation_hint_element(&self) -> Option<gpui::Div> {
        let hover = self.creation_hover?;
        let bounds = self.bounds?;
        let width = 24.0;
        let height = 16.0;
        if bounds.size.width < px(width) || bounds.size.height < px(height) {
            return None;
        }
        let left = (hover.pointer.x - bounds.left() + px(10.0))
            .clamp(px(0.0), bounds.size.width - px(width));
        let top = (hover.pointer.y - bounds.top() + px(10.0))
            .clamp(px(0.0), bounds.size.height - px(height));
        let id = self.id.clone();
        let hint_id = hover.hint.id;
        let style = self.style;
        Some(
            div()
                .debug_selector(move || format!("{id}-creation-hint-{hint_id}"))
                .absolute()
                .left(left)
                .top(top)
                .w(px(width))
                .h(px(height))
                .rounded(px(2.0))
                .bg(rgb(style.background))
                .border_1()
                .border_color(rgb(style.border))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let points = hover.hint.points;
                            let pad = px(3.0);
                            let inner_w = bounds.size.width - pad * 2.0;
                            let inner_h = bounds.size.height - pad * 2.0;
                            let map = |[x, y]: [f32; 2]| {
                                point(
                                    bounds.left() + pad + inner_w * x,
                                    bounds.top() + pad + inner_h * (1.0 - y),
                                )
                            };
                            if let (Some(&first), Some(&last)) = (points.first(), points.last()) {
                                let floor = bounds.bottom() - pad;
                                let mut fill = PathBuilder::fill();
                                fill.move_to(point(map(first).x, floor));
                                for &pt in points {
                                    fill.line_to(map(pt));
                                }
                                fill.line_to(point(map(last).x, floor));
                                fill.close();
                                if let Ok(path) = fill.build() {
                                    window.paint_path(path, gpui::rgba((style.accent << 8) | 0x33));
                                }
                            }
                            let mut stroke = PathBuilder::stroke(px(1.5));
                            for (index, &pt) in points.iter().enumerate() {
                                let p = map(pt);
                                if index == 0 {
                                    stroke.move_to(p);
                                } else {
                                    stroke.line_to(p);
                                }
                            }
                            if let Ok(path) = stroke.build() {
                                window.paint_path(path, rgb(style.accent));
                            }
                        },
                    )
                    .size_full(),
                ),
        )
    }
}

#[cfg(test)]
mod tests;
