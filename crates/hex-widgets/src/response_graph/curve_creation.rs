//! Opt-in hover preview and plain-drag node creation on the primary response curve.
use super::*;

pub(super) const CURVE_HIT_RADIUS: f32 = NODE_RADIUS;
pub(super) const CURVE_PREVIEW_RADIUS: f32 = 3.0;

/// Closest normalized point on `points` within `radius_px` pixels of `pointer`
/// in `plot` coordinates.
pub(super) fn closest_point_on_curve(
    points: &[[f32; 2]],
    plot: Bounds<Pixels>,
    pointer: Point<Pixels>,
    radius_px: f32,
) -> Option<[f32; 2]> {
    let width = f32::from(plot.size.width);
    let height = f32::from(plot.size.height);
    if points.len() < 2
        || !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !radius_px.is_finite()
        || radius_px < 0.0
    {
        return None;
    }
    let px = f32::from(pointer.x - plot.left());
    let py = f32::from(pointer.y - plot.top());
    if !px.is_finite() || !py.is_finite() {
        return None;
    }
    let max_dist_sq = radius_px * radius_px;
    let mut best: Option<(f32, [f32; 2])> = None;
    for segment in points.windows(2) {
        let [x0, y0] = segment[0];
        let [x1, y1] = segment[1];
        let ax = x0 * width;
        let ay = (1.0 - y0) * height;
        let bx = x1 * width;
        let by = (1.0 - y1) * height;
        if px < ax.min(bx) - radius_px
            || px > ax.max(bx) + radius_px
            || py < ay.min(by) - radius_px
            || py > ay.max(by) + radius_px
        {
            continue;
        }
        let abx = bx - ax;
        let aby = by - ay;
        let len_sq = abx.mul_add(abx, aby * aby);
        let t = if len_sq <= f32::EPSILON {
            0.0
        } else {
            (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0)
        };
        let qx = ax + t * abx;
        let qy = ay + t * aby;
        let dx = px - qx;
        let dy = py - qy;
        let dist_sq = dx.mul_add(dx, dy * dy);
        if dist_sq <= max_dist_sq && best.is_none_or(|(best_dist, _)| dist_sq < best_dist) {
            best = Some((
                dist_sq,
                [
                    (x0 + t * (x1 - x0)).clamp(0.0, 1.0),
                    (y0 + t * (y1 - y0)).clamp(0.0, 1.0),
                ],
            ));
        }
    }
    best.map(|(_, position)| position)
}

pub(super) fn curve_preview_quad(
    center: Point<Pixels>,
    grabbed: bool,
    style: ControlStyle,
) -> gpui::PaintQuad {
    let radius = px(CURVE_PREVIEW_RADIUS);
    let color: gpui::Hsla = rgb(style.accent).into();
    let fill = if grabbed { color } else { color.opacity(0.45) };
    quad(
        Bounds::new(
            point(center.x - radius, center.y - radius),
            size(radius * 2.0, radius * 2.0),
        ),
        radius,
        fill,
        px(1.0),
        color,
        Default::default(),
    )
}

impl ResponseGraph {
    /// Opt into hovering the primary curve to preview a provisional node and
    /// grabbing it with a plain drag to create and position a node without
    /// holding Command. Disabled by default. Identical calls preserve hover
    /// through redraws, including live analyzer updates.
    pub fn set_curve_creation_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.curve_creation_enabled == enabled {
            return;
        }
        self.curve_creation_enabled = enabled;
        if enabled {
            self.refresh_curve_hover(cx);
        } else {
            self.clear_deferred_curve_press(cx);
            self.clear_curve_hover(cx);
        }
    }

    /// Normalized position of the currently displayed curve preview node,
    /// whether hovered or held before the drag threshold.
    pub fn curve_preview_position(&self) -> Option<[f32; 2]> {
        self.curve_preview_paint_state()
            .map(|(position, _)| position)
    }

    pub(super) fn curve_preview_paint_state(&self) -> Option<([f32; 2], bool)> {
        if let Some(press) = self
            .press
            .filter(|press| press.deferred_create == model::DeferredCreate::Curve)
        {
            return Some((press.node_origin, true));
        }
        self.curve_hover.map(|position| (position, false))
    }

    pub(super) fn resolve_curve_hover(&self, pointer: Point<Pixels>) -> Option<[f32; 2]> {
        if !self.editable
            || !self.creation_enabled
            || !self.creation_drag_enabled
            || !self.curve_creation_enabled
            || self.drag.is_some()
            || self.press.is_some()
            || self.marquee.is_some()
            || self.scroll.active()
            || self.hit_spectrum_peak(pointer).is_some()
        {
            return None;
        }
        let (_, creation_hint::Hit::Blank { inside_plot: true }) = self.pointer_hit(pointer)?
        else {
            return None;
        };
        let plot = self.plot_bounds()?;
        closest_point_on_curve(&self.model.primary, plot, pointer, CURVE_HIT_RADIUS)
    }

    pub(super) fn reset_curve_creation_state(&mut self) {
        self.curve_hover = None;
        self.curve_hover_pointer = None;
        if self
            .press
            .is_some_and(|press| press.deferred_create == model::DeferredCreate::Curve)
        {
            self.press = None;
        }
    }

    pub(super) fn clear_curve_hover(&mut self, cx: &mut Context<Self>) {
        self.curve_hover_pointer = None;
        if self.curve_hover.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn clear_deferred_curve_press(&mut self, cx: &mut Context<Self>) {
        if self
            .press
            .is_some_and(|press| press.deferred_create != model::DeferredCreate::None)
        {
            self.press = None;
            cx.notify();
        }
    }

    pub(super) fn refresh_curve_hover(&mut self, cx: &mut Context<Self>) {
        let next = self
            .curve_hover_pointer
            .and_then(|pointer| self.resolve_curve_hover(pointer));
        if next != self.curve_hover {
            self.curve_hover = next;
            cx.notify();
        }
    }

    pub(super) fn refresh_curve_hover_at(
        &mut self,
        pointer: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.curve_hover_pointer = Some(pointer);
        self.refresh_curve_hover(cx);
    }

    pub(super) fn hover_curve_preview(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button.is_none() && event.modifiers == Modifiers::default() {
            self.refresh_curve_hover_at(event.position, cx);
        } else {
            self.clear_curve_hover(cx);
        }
    }

    pub(super) fn curve_preview_element(&self) -> Option<gpui::Div> {
        let position = self.curve_preview_position()?;
        let bounds = self.bounds?;
        let plot = self.plot_bounds()?;
        if plot.size.width <= px(0.0) || plot.size.height <= px(0.0) {
            return None;
        }
        let radius = px(CURVE_PREVIEW_RADIUS);
        let center_x = plot.left() + plot.size.width * position[0];
        let center_y = plot.top() + plot.size.height * (1.0 - position[1]);
        let id = self.id.clone();
        Some(
            div()
                .debug_selector(move || format!("{id}-curve-preview"))
                .absolute()
                .left(center_x - radius - bounds.left())
                .top(center_y - radius - bounds.top())
                .w(radius * 2.0)
                .h(radius * 2.0),
        )
    }
}

#[cfg(test)]
mod tests;
