//! Ableton Live–style 8-handle transformation box for Arrangement device
//! automation time selections (`RangeSelection`).
//!
//! Geometry, hit-testing, and point transforms live here as pure functions of
//! the lane's display projection and validated `AutomationPoint` list so every
//! handle and boundary invariant is covered by fast unit tests without GPUI.

use super::{Entry, RangeSelection};
use hex_lattice_contract::AutomationScale;
use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
    MAX_DEVICE_AUTOMATION_POINTS_PER_LANE,
};

/// Pixel radius around each handle center for pointer hit-testing.
pub(super) const HANDLE_HIT_RADIUS: f32 = 7.0;
/// Visual half-size of each square handle in logical pixels.
pub(super) const HANDLE_HALF_SIZE: f32 = 3.0;
/// Minimum width in logical pixels before top/bottom center handles are hidden
/// to prevent colliding with corner handles.
const MIN_CENTER_HANDLE_WIDTH: f32 = 12.0;
/// Vertical plot inset matching `paint.rs` (`4.0` px top and bottom).
const PLOT_INSET_Y: f32 = 4.0;
/// Maximum upward amplification factor when dragging a top/bottom handle beyond
/// the resting box edge.
const MAX_VERTICAL_SCALE: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Handle {
    TopLeft,
    TopCenter,
    TopRight,
    RightCenter,
    BottomRight,
    BottomCenter,
    BottomLeft,
    LeftCenter,
}

impl Handle {
    pub(super) const ALL: [Self; 8] = [
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::RightCenter,
        Self::BottomRight,
        Self::BottomCenter,
        Self::BottomLeft,
        Self::LeftCenter,
    ];

    pub(super) const fn is_horizontal(self) -> bool {
        matches!(self, Self::LeftCenter | Self::RightCenter)
    }

    pub(super) const fn cursor(self) -> gpui::CursorStyle {
        if self.is_horizontal() {
            gpui::CursorStyle::ResizeLeftRight
        } else {
            gpui::CursorStyle::ResizeUpDown
        }
    }
}

/// Visual cage coordinates in window logical pixels. Corners can tilt
/// independently while dragging a corner ramp handle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct BoxGeometry {
    pub(super) x_left: f32,
    pub(super) x_right: f32,
    pub(super) y_top_left: f32,
    pub(super) y_top_right: f32,
    pub(super) y_bottom_left: f32,
    pub(super) y_bottom_right: f32,
}

impl BoxGeometry {
    pub(super) fn resting(x_left: f32, x_right: f32, rect: [f32; 4]) -> Option<Self> {
        Self::from_normalized(x_left, x_right, rect, 1.0, 1.0, 0.0, 0.0)
    }

    pub(super) fn from_normalized(
        x_left: f32,
        x_right: f32,
        rect: [f32; 4],
        top_left: f64,
        top_right: f64,
        bottom_left: f64,
        bottom_right: f64,
    ) -> Option<Self> {
        let plot_height = rect[3] - 2.0 * PLOT_INSET_Y;
        if !x_left.is_finite()
            || !x_right.is_finite()
            || !rect.iter().all(|v| v.is_finite())
            || rect[2] <= 0.0
            || plot_height <= 0.0
            || x_right <= x_left
            || x_right < rect[0]
            || x_left > rect[0] + rect[2]
        {
            return None;
        }
        let y_of = |display: f64| {
            let clamped = display.clamp(0.0, 1.0) as f32;
            rect[1] + PLOT_INSET_Y + (1.0 - clamped) * plot_height
        };
        Some(Self {
            x_left,
            x_right,
            y_top_left: y_of(top_left),
            y_top_right: y_of(top_right),
            y_bottom_left: y_of(bottom_left),
            y_bottom_right: y_of(bottom_right),
        })
    }

    pub(super) fn show_center_horizontal(self) -> bool {
        (self.x_right - self.x_left) >= MIN_CENTER_HANDLE_WIDTH
    }

    pub(super) fn handle_position(self, handle: Handle) -> [f32; 2] {
        let x_mid = 0.5 * (self.x_left + self.x_right);
        match handle {
            Handle::TopLeft => [self.x_left, self.y_top_left],
            Handle::TopCenter => [x_mid, 0.5 * (self.y_top_left + self.y_top_right)],
            Handle::TopRight => [self.x_right, self.y_top_right],
            Handle::RightCenter => [self.x_right, 0.5 * (self.y_top_right + self.y_bottom_right)],
            Handle::BottomRight => [self.x_right, self.y_bottom_right],
            Handle::BottomCenter => [x_mid, 0.5 * (self.y_bottom_left + self.y_bottom_right)],
            Handle::BottomLeft => [self.x_left, self.y_bottom_left],
            Handle::LeftCenter => [self.x_left, 0.5 * (self.y_top_left + self.y_bottom_left)],
        }
    }

    /// Return the closest transformation-box handle within `HANDLE_HIT_RADIUS`.
    pub(super) fn hit_test(self, pos: [f32; 2], rect: [f32; 4]) -> Option<Handle> {
        if !pos[0].is_finite() || !pos[1].is_finite() {
            return None;
        }
        let vis_left = rect[0] - HANDLE_HIT_RADIUS;
        let vis_right = rect[0] + rect[2] + HANDLE_HIT_RADIUS;
        let max_sq = HANDLE_HIT_RADIUS * HANDLE_HIT_RADIUS;
        let show_center = self.show_center_horizontal();
        Handle::ALL
            .into_iter()
            .filter(|handle| {
                show_center || !matches!(handle, Handle::TopCenter | Handle::BottomCenter)
            })
            .filter_map(|handle| {
                let [hx, hy] = self.handle_position(handle);
                if hx < vis_left || hx > vis_right {
                    return None;
                }
                let dx = hx - pos[0];
                let dy = hy - pos[1];
                let d2 = dx * dx + dy * dy;
                (d2 <= max_sq).then_some((handle, d2))
            })
            .min_by(|(_, a), (_, b)| a.total_cmp(b))
            .map(|(handle, _)| handle)
    }
}

#[derive(Clone, Copy, Debug)]
struct InteriorPoint {
    beat: BeatTime,
    t_norm: f64,
    display: f64,
    original_value: AutomationValue,
    outgoing: AutomationInterpolation,
}

/// Captured snapshot of a lane's automation over a time selection so every
/// pointer move during a handle drag transforms deterministically from the
/// original points with zero cumulative rounding drift.
#[derive(Clone, Debug)]
pub(super) struct Snapshot {
    start: BeatTime,
    end: BeatTime,
    initial_points: Vec<AutomationPoint>,
    base: f32,
    scale: AutomationScale,
    prefix: Vec<AutomationPoint>,
    suffix: Vec<AutomationPoint>,
    left_outside: Option<AutomationPoint>,
    had_explicit_left_pair: bool,
    right_outside: Option<AutomationPoint>,
    had_explicit_right_pair: bool,
    interior: Vec<InteriorPoint>,
}

impl Snapshot {
    pub(super) fn capture(
        start: BeatTime,
        end: BeatTime,
        points: &[AutomationPoint],
        base: f32,
        scale: AutomationScale,
    ) -> Option<Self> {
        let span = end.raw().checked_sub(start.raw())?;
        if span == 0 {
            return None;
        }
        let prefix: Vec<AutomationPoint> =
            points.iter().copied().filter(|p| p.beat < start).collect();
        let suffix: Vec<AutomationPoint> =
            points.iter().copied().filter(|p| p.beat > end).collect();

        let at_start: Vec<AutomationPoint> =
            points.iter().copied().filter(|p| p.beat == start).collect();
        let at_end: Vec<AutomationPoint> =
            points.iter().copied().filter(|p| p.beat == end).collect();

        let (left_outside, had_explicit_left_pair, start_interior) = match at_start.as_slice() {
            [first, second, ..] => (Some(*first), true, *second),
            [only] => {
                let outer = (start > BeatTime::ZERO).then_some(AutomationPoint {
                    beat: start,
                    value: only.value,
                    outgoing: AutomationInterpolation::Linear,
                });
                (outer, false, *only)
            }
            [] => {
                let (val, interp) = sample_points_at_beat(points, start, true, base, scale)?;
                let outer = (start > BeatTime::ZERO).then_some(AutomationPoint {
                    beat: start,
                    value: val,
                    outgoing: AutomationInterpolation::Linear,
                });
                let inner_outgoing = if interp == AutomationInterpolation::Step {
                    AutomationInterpolation::Step
                } else {
                    AutomationInterpolation::Linear
                };
                (
                    outer,
                    false,
                    AutomationPoint {
                        beat: start,
                        value: val,
                        outgoing: inner_outgoing,
                    },
                )
            }
        };

        let (end_interior, right_outside, had_explicit_right_pair) = match at_end.as_slice() {
            [first, second, ..] => (*first, Some(*second), true),
            [only] => (*only, Some(*only), false),
            [] => {
                let (val, interp) = sample_points_at_beat(points, end, false, base, scale)?;
                let outer_outgoing = if interp == AutomationInterpolation::Step {
                    AutomationInterpolation::Step
                } else {
                    AutomationInterpolation::Linear
                };
                (
                    AutomationPoint {
                        beat: end,
                        value: val,
                        outgoing: AutomationInterpolation::Linear,
                    },
                    Some(AutomationPoint {
                        beat: end,
                        value: val,
                        outgoing: outer_outgoing,
                    }),
                    false,
                )
            }
        };

        let mut interior = Vec::new();
        let push_interior = |list: &mut Vec<InteriorPoint>, point: AutomationPoint| {
            let t_norm =
                (point.beat.raw().saturating_sub(start.raw()) as f64 / span as f64).clamp(0.0, 1.0);
            list.push(InteriorPoint {
                beat: point.beat,
                t_norm,
                display: scale.position(f64::from(point.value.get())),
                original_value: point.value,
                outgoing: point.outgoing,
            });
        };
        push_interior(&mut interior, start_interior);
        for &point in points {
            if point.beat > start && point.beat < end {
                push_interior(&mut interior, point);
            }
        }
        push_interior(&mut interior, end_interior);

        Some(Self {
            start,
            end,
            initial_points: points.to_vec(),
            base,
            scale,
            prefix,
            suffix,
            left_outside,
            had_explicit_left_pair,
            right_outside,
            had_explicit_right_pair,
            interior,
        })
    }

    pub(super) fn initial_points(&self) -> &[AutomationPoint] {
        &self.initial_points
    }

    pub(super) fn range_for(&self, target: super::Target) -> RangeSelection {
        RangeSelection {
            target,
            start: self.start,
            end: self.end,
        }
    }

    /// Transform interior values using the 4 corner heights in display space
    /// (`top_left`, `top_right`, `bottom_left`, `bottom_right`).
    pub(super) fn apply_vertical(
        &self,
        top_left: f64,
        top_right: f64,
        bottom_left: f64,
        bottom_right: f64,
        from_display: impl Fn(f32) -> Option<f32>,
    ) -> Option<Vec<AutomationPoint>> {
        if !top_left.is_finite()
            || !top_right.is_finite()
            || !bottom_left.is_finite()
            || !bottom_right.is_finite()
        {
            return None;
        }
        let mut transformed = Vec::with_capacity(self.interior.len());
        for pt in &self.interior {
            let local_top = top_left * (1.0 - pt.t_norm) + top_right * pt.t_norm;
            let local_bottom = bottom_left * (1.0 - pt.t_norm) + bottom_right * pt.t_norm;
            let value = if (local_top - 1.0).abs() < 1e-9 && local_bottom.abs() < 1e-9 {
                pt.original_value
            } else {
                let d = (local_bottom + pt.display * (local_top - local_bottom)).clamp(0.0, 1.0);
                let canonical = from_display(d as f32)?;
                AutomationValue::new(canonical).ok()?
            };
            transformed.push(AutomationPoint {
                beat: pt.beat,
                value,
                outgoing: pt.outgoing,
            });
        }
        let mut out =
            Vec::with_capacity(self.prefix.len() + transformed.len() + self.suffix.len() + 2);
        out.extend_from_slice(&self.prefix);
        if let Some(left) = self.left_outside
            && let Some(first) = transformed.first()
            && (self.had_explicit_left_pair || left.value != first.value)
        {
            out.push(AutomationPoint {
                beat: self.start,
                value: left.value,
                outgoing: AutomationInterpolation::Linear,
            });
        }
        let emit_right_outer = self.right_outside.is_some_and(|right| {
            transformed
                .last()
                .is_some_and(|last| self.had_explicit_right_pair || right.value != last.value)
        });
        if let Some(last) = transformed.last_mut()
            && let Some(right) = self.right_outside
        {
            last.outgoing = if emit_right_outer {
                AutomationInterpolation::Linear
            } else {
                right.outgoing
            };
        }
        out.extend(transformed);
        if emit_right_outer && let Some(right) = self.right_outside {
            out.push(right);
        }
        out.extend_from_slice(&self.suffix);
        normalize_points(out)
    }

    /// Stretch or compress interior points horizontally into `[new_start, new_end]`.
    pub(super) fn apply_horizontal(
        &self,
        new_start: BeatTime,
        new_end: BeatTime,
    ) -> Option<Vec<AutomationPoint>> {
        let new_span = new_end.raw().checked_sub(new_start.raw())?;
        if new_span == 0 {
            return None;
        }
        let orig_start = self.start;
        let orig_end = self.end;

        let mut transformed = Vec::with_capacity(self.interior.len());
        for pt in &self.interior {
            let offset = ((pt.t_norm * new_span as f64).round() as u64).min(new_span);
            let beat = BeatTime::from_raw(new_start.raw().checked_add(offset)?);
            transformed.push(AutomationPoint {
                beat,
                value: pt.original_value,
                outgoing: pt.outgoing,
            });
        }

        let mut out = Vec::with_capacity(self.initial_points.len() + transformed.len() + 4);

        // Left side outside the transformed region.
        let keep_before = orig_start.min(new_start);
        out.extend(
            self.initial_points
                .iter()
                .copied()
                .filter(|p| p.beat < keep_before),
        );
        if new_start < orig_start {
            // Stretched left: overwrite [new_start, orig_start) and preserve
            // incoming value right at `new_start` when there is prior timeline.
            if new_start > BeatTime::ZERO
                && let Some((val, _)) = sample_points_at_beat(
                    &self.initial_points,
                    new_start,
                    true,
                    self.base,
                    self.scale,
                )
                && transformed.first().is_some_and(|first| first.value != val)
            {
                out.push(AutomationPoint {
                    beat: new_start,
                    value: val,
                    outgoing: AutomationInterpolation::Linear,
                });
            }
        } else if new_start > orig_start {
            // Compressed right: preserve outer anchor at `orig_start` so prior
            // automation remains untouched across the vacated [orig_start, new_start).
            if let Some(left) = self.left_outside {
                out.push(AutomationPoint {
                    beat: orig_start,
                    value: left.value,
                    outgoing: AutomationInterpolation::Linear,
                });
            }
        } else if let Some(left) = self.left_outside
            && transformed
                .first()
                .is_some_and(|first| self.had_explicit_left_pair || left.value != first.value)
        {
            out.push(AutomationPoint {
                beat: orig_start,
                value: left.value,
                outgoing: AutomationInterpolation::Linear,
            });
        }

        // Right side anchor & suffix outside the transformed region.
        let right_anchor = if new_end > orig_end {
            // Stretched right: overwrite (orig_end, new_end] and restore the
            // original lane value right at `new_end`.
            let (val, interp) =
                sample_points_at_beat(&self.initial_points, new_end, false, self.base, self.scale)?;
            let outgoing = if interp == AutomationInterpolation::Step {
                AutomationInterpolation::Step
            } else {
                AutomationInterpolation::Linear
            };
            Some((
                AutomationPoint {
                    beat: new_end,
                    value: val,
                    outgoing,
                },
                false,
            ))
        } else if new_end < orig_end {
            // Compressed left: hold/connect from `new_end` to original `orig_end`.
            self.right_outside.map(|right| (right, true))
        } else {
            self.right_outside
                .map(|right| (right, self.had_explicit_right_pair))
        };

        let emit_right_outer = right_anchor.is_some_and(|(right, force)| {
            right.beat > new_end
                || force
                || transformed
                    .last()
                    .is_some_and(|last| last.value != right.value)
        });
        if let Some(last) = transformed.last_mut() {
            if let Some((right, _)) = right_anchor {
                last.outgoing = if emit_right_outer {
                    AutomationInterpolation::Linear
                } else {
                    right.outgoing
                };
            } else {
                last.outgoing = AutomationInterpolation::Linear;
            }
        }

        out.extend(transformed);
        if emit_right_outer && let Some((right, _)) = right_anchor {
            out.push(right);
        }
        let keep_after = orig_end.max(new_end);
        out.extend(
            self.initial_points
                .iter()
                .copied()
                .filter(|p| p.beat > keep_after),
        );
        normalize_points(out)
    }
}

/// Active pointer drag on one of the 8 transformation-box handles.
#[derive(Clone)]
pub(in crate::editor) struct TransformDraft {
    pub(super) target: super::Target,
    pub(super) revision: u64,
    pub(super) handle: Handle,
    pub(super) snapshot: Snapshot,
    pub(super) points: Vec<AutomationPoint>,
    pub(super) active_range: RangeSelection,
    pub(super) top_left: f64,
    pub(super) top_right: f64,
    pub(super) bottom_left: f64,
    pub(super) bottom_right: f64,
    pub(super) origin: [f32; 2],
    pub(super) viewport: crate::editor::viewport::Viewport,
    pub(super) rect: [f32; 4],
}

/// Target, range, and viewport geometry needed to begin a transform-box drag.
pub(super) struct TransformDraftStart<'a> {
    pub(super) target: super::Target,
    pub(super) revision: u64,
    pub(super) handle: Handle,
    pub(super) range: RangeSelection,
    pub(super) entry: &'a Entry,
    pub(super) points: &'a [AutomationPoint],
    pub(super) origin: [f32; 2],
    pub(super) viewport: crate::editor::viewport::Viewport,
    pub(super) rect: [f32; 4],
}

impl TransformDraft {
    pub(super) fn begin(start: TransformDraftStart<'_>) -> Option<Self> {
        let TransformDraftStart {
            target,
            revision,
            handle,
            range,
            entry,
            points,
            origin,
            viewport,
            rect,
        } = start;
        let snapshot = Snapshot::capture(
            range.start,
            range.end,
            points,
            entry.base,
            entry.display_scale(),
        )?;
        Some(Self {
            target,
            revision,
            handle,
            snapshot,
            points: points.to_vec(),
            active_range: range,
            top_left: 1.0,
            top_right: 1.0,
            bottom_left: 0.0,
            bottom_right: 0.0,
            origin,
            viewport,
            rect,
        })
    }

    pub(super) fn original_range(&self) -> RangeSelection {
        self.snapshot.range_for(self.target)
    }

    pub(super) fn box_geometry(
        &self,
        x_left: f32,
        x_right: f32,
        rect: [f32; 4],
    ) -> Option<BoxGeometry> {
        BoxGeometry::from_normalized(
            x_left,
            x_right,
            rect,
            self.top_left,
            self.top_right,
            self.bottom_left,
            self.bottom_right,
        )
    }

    pub(super) fn update_vertical(&mut self, y: f32, entry: &Entry) {
        let plot_height = f64::from((self.rect[3] - 2.0 * PLOT_INSET_Y).max(1.0));
        let y_bottom = f64::from(self.rect[1] + self.rect[3] - PLOT_INSET_Y);
        let dy = f64::from(y - self.origin[1]);
        if dy.abs() < 1.5 {
            self.top_left = 1.0;
            self.top_right = 1.0;
            self.bottom_left = 0.0;
            self.bottom_right = 0.0;
            self.points = self.snapshot.initial_points().to_vec();
            return;
        }
        let target_display = (y_bottom - f64::from(y)) / plot_height;
        let top_val = target_display.clamp(0.0, MAX_VERTICAL_SCALE);
        let bottom_val = target_display.clamp(-(MAX_VERTICAL_SCALE - 1.0), 1.0);
        let (tl, tr, bl, br) = match self.handle {
            Handle::TopCenter => (top_val, top_val, 0.0, 0.0),
            Handle::BottomCenter => (1.0, 1.0, bottom_val, bottom_val),
            Handle::TopLeft => (top_val, 1.0, 0.0, 0.0),
            Handle::TopRight => (1.0, top_val, 0.0, 0.0),
            Handle::BottomLeft => (1.0, 1.0, bottom_val, 0.0),
            Handle::BottomRight => (1.0, 1.0, 0.0, bottom_val),
            Handle::LeftCenter | Handle::RightCenter => return,
        };
        if let Some(next) = self.snapshot.apply_vertical(tl, tr, bl, br, |d| {
            entry.quantize(entry.canonical_from_display(d)?)
        }) {
            self.top_left = tl;
            self.top_right = tr;
            self.bottom_left = bl;
            self.bottom_right = br;
            self.points = next;
        }
    }

    pub(super) fn update_horizontal(&mut self, beat: BeatTime) {
        let orig = self.original_range();
        let (new_start, new_end) = match self.handle {
            Handle::LeftCenter => {
                if beat >= orig.end {
                    let Some(clamped) = orig.end.raw().checked_sub(1).map(BeatTime::from_raw)
                    else {
                        return;
                    };
                    (clamped, orig.end)
                } else {
                    (beat, orig.end)
                }
            }
            Handle::RightCenter => {
                if beat <= orig.start {
                    let Some(clamped) = orig.start.raw().checked_add(1).map(BeatTime::from_raw)
                    else {
                        return;
                    };
                    (orig.start, clamped)
                } else {
                    (orig.start, beat)
                }
            }
            _ => return,
        };
        if new_start == orig.start && new_end == orig.end {
            self.active_range = orig;
            self.points = self.snapshot.initial_points().to_vec();
            return;
        }
        if let Some(next) = self.snapshot.apply_horizontal(new_start, new_end) {
            self.active_range = RangeSelection {
                target: orig.target,
                start: new_start,
                end: new_end,
            };
            self.points = next;
        }
    }
}

/// Evaluate a slice of canonical `AutomationPoint`s at `beat` without needing
/// frame conversion, matching `hex_project::device_automation::base_sample`.
fn sample_points_at_beat(
    points: &[AutomationPoint],
    beat: BeatTime,
    incoming: bool,
    base: f32,
    scale: AutomationScale,
) -> Option<(AutomationValue, AutomationInterpolation)> {
    if points.is_empty() {
        return Some((
            AutomationValue::new(base.clamp(0.0, 1.0)).ok()?,
            AutomationInterpolation::Linear,
        ));
    }
    let next = if incoming {
        points.partition_point(|point| point.beat < beat)
    } else {
        points.partition_point(|point| point.beat <= beat)
    };
    if next == 0 {
        return Some((points[0].value, AutomationInterpolation::Linear));
    }
    let left = &points[next - 1];
    if beat == left.beat {
        return Some((left.value, left.outgoing));
    }
    let Some(right) = points.get(next) else {
        return Some((left.value, AutomationInterpolation::Linear));
    };
    if left.outgoing == AutomationInterpolation::Step {
        return Some((left.value, AutomationInterpolation::Step));
    }
    let span = right.beat.raw().checked_sub(left.beat.raw())?;
    if span == 0 {
        return Some((left.value, left.outgoing));
    }
    let elapsed = beat.raw().checked_sub(left.beat.raw())?;
    let fraction = elapsed as f64 / span as f64;
    let value = left.outgoing.interpolate_on_scale(
        f64::from(left.value.get()),
        f64::from(right.value.get()),
        fraction,
        scale,
    ) as f32;
    Some((
        AutomationValue::new(value.clamp(0.0, 1.0)).ok()?,
        left.outgoing,
    ))
}

/// Collapse runs of coincident points so every beat has at most two points
/// (incoming then outgoing, or one if values are equal) and enforce lane limits.
fn normalize_points(points: Vec<AutomationPoint>) -> Option<Vec<AutomationPoint>> {
    if points.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(points.len());
    let mut i = 0;
    while i < points.len() {
        let beat = points[i].beat;
        let mut end = i + 1;
        while end < points.len() && points[end].beat == beat {
            end += 1;
        }
        let first = points[i];
        let last = points[end - 1];
        if end - i == 1 || first.value == last.value {
            out.push(last);
        } else {
            out.push(AutomationPoint {
                beat,
                value: first.value,
                outgoing: AutomationInterpolation::Linear,
            });
            out.push(last);
        }
        i = end;
    }
    if out.is_empty() || out.len() > MAX_DEVICE_AUTOMATION_POINTS_PER_LANE {
        return None;
    }
    Some(out)
}

#[cfg(all(test, any(feature = "ui-unit-tier", not(feature = "ui-test-support"))))]
mod tests {
    use super::*;

    fn q(beats: u64) -> BeatTime {
        BeatTime::from_quarters(beats).unwrap()
    }

    fn pt(beats: u64, value: f32) -> AutomationPoint {
        AutomationPoint {
            beat: q(beats),
            value: AutomationValue::new(value).unwrap(),
            outgoing: AutomationInterpolation::Linear,
        }
    }

    fn valid_envelope(points: &[AutomationPoint]) {
        assert!(!points.is_empty());
        assert!(points.len() <= MAX_DEVICE_AUTOMATION_POINTS_PER_LANE);
        assert!(!points.windows(2).any(|w| w[0].beat > w[1].beat));
        assert!(!points.windows(3).any(|w| w[0].beat == w[2].beat));
    }

    #[test]
    fn box_geometry_places_and_hit_tests_all_eight_handles() {
        let rect = [100.0, 20.0, 400.0, 88.0];
        let geom = BoxGeometry::resting(160.0, 360.0, rect).unwrap();
        assert_eq!(geom.handle_position(Handle::TopLeft), [160.0, 24.0]);
        assert_eq!(geom.handle_position(Handle::TopCenter), [260.0, 24.0]);
        assert_eq!(geom.handle_position(Handle::TopRight), [360.0, 24.0]);
        assert_eq!(geom.handle_position(Handle::RightCenter), [360.0, 64.0]);
        assert_eq!(geom.handle_position(Handle::BottomRight), [360.0, 104.0]);
        assert_eq!(geom.handle_position(Handle::BottomCenter), [260.0, 104.0]);
        assert_eq!(geom.handle_position(Handle::BottomLeft), [160.0, 104.0]);
        assert_eq!(geom.handle_position(Handle::LeftCenter), [160.0, 64.0]);

        for handle in Handle::ALL {
            let pos = geom.handle_position(handle);
            assert_eq!(geom.hit_test(pos, rect), Some(handle));
            assert_eq!(
                geom.hit_test([pos[0] + 3.0, pos[1] - 3.0], rect),
                Some(handle)
            );
        }
        assert_eq!(geom.hit_test([260.0, 64.0], rect), None);
    }

    #[test]
    fn selection_boundaries_sample_the_bent_control_position() {
        let scale = AutomationScale::HOST_GAIN;
        let tension = hex_project::CurveTension::from_millis(570).unwrap();
        let mut points = [pt(0, 0.0), pt(4, 1.0)];
        points[0].outgoing = AutomationInterpolation::Curve(tension);
        let snap = Snapshot::capture(q(1), q(3), &points, 0.5, scale).unwrap();
        assert_eq!(snap.interior.len(), 2);
        for (point, fraction) in snap.interior.iter().zip([0.25, 0.75]) {
            assert!((point.display - tension.shape(fraction)).abs() < 1e-6);
        }
    }

    #[test]
    fn top_and_bottom_center_scale_entire_section_preserving_outside() {
        let points = vec![pt(0, 0.8), pt(2, 0.8), pt(4, 0.4), pt(6, 0.8), pt(8, 0.8)];
        let snap = Snapshot::capture(q(2), q(6), &points, 0.5, AutomationScale::IDENTITY).unwrap();

        // Top-Center pulled halfway down -> scales entire [2..6] by 0.5, keeping outside at 0.8.
        let scaled_down = snap.apply_vertical(0.5, 0.5, 0.0, 0.0, Some).unwrap();
        valid_envelope(&scaled_down);
        let at = |b: u64, incoming: bool| {
            sample_points_at_beat(&scaled_down, q(b), incoming, 0.5, AutomationScale::IDENTITY)
                .unwrap()
                .0
                .get()
        };
        assert!((at(1, false) - 0.8).abs() < 1e-5, "before range stays 0.8");
        assert!((at(2, true) - 0.8).abs() < 1e-5, "incoming edge stays 0.8");
        assert!((at(2, false) - 0.4).abs() < 1e-5, "start scaled to 0.4");
        assert!((at(4, false) - 0.2).abs() < 1e-5, "mid scaled to 0.2");
        assert!((at(6, true) - 0.4).abs() < 1e-5, "end scaled to 0.4");
        assert!((at(6, false) - 0.8).abs() < 1e-5, "outgoing edge stays 0.8");
        assert!((at(7, false) - 0.8).abs() < 1e-5, "after range stays 0.8");

        // Bottom-Center lifted to 0.5 -> maps [0..1] into [0.5..1.0].
        let lifted = snap.apply_vertical(1.0, 1.0, 0.5, 0.5, Some).unwrap();
        valid_envelope(&lifted);
        let at_lifted = |b: u64, incoming: bool| {
            sample_points_at_beat(&lifted, q(b), incoming, 0.5, AutomationScale::IDENTITY)
                .unwrap()
                .0
                .get()
        };
        assert!((at_lifted(2, false) - 0.9).abs() < 1e-5);
        assert!((at_lifted(4, false) - 0.7).abs() < 1e-5);
        assert!((at_lifted(6, true) - 0.9).abs() < 1e-5);
        assert!((at_lifted(7, false) - 0.8).abs() < 1e-5);
    }

    #[test]
    fn corner_handles_create_smooth_ramps_leaving_opposite_edge_untouched() {
        // Flat line at 0.8 across [0..8], time selection [2..6] with no interior points.
        let points = vec![pt(0, 0.8), pt(8, 0.8)];
        let snap = Snapshot::capture(q(2), q(6), &points, 0.5, AutomationScale::IDENTITY).unwrap();

        // Pull Top-Left corner down to 0.0 -> ramps from 0.0 at beat 2 up to 0.8 at beat 6.
        let ramp_up = snap.apply_vertical(0.0, 1.0, 0.0, 0.0, Some).unwrap();
        valid_envelope(&ramp_up);
        let at = |b: u64, incoming: bool| {
            sample_points_at_beat(&ramp_up, q(b), incoming, 0.5, AutomationScale::IDENTITY)
                .unwrap()
                .0
                .get()
        };
        assert!((at(1, false) - 0.8).abs() < 1e-5);
        assert!((at(2, false) - 0.0).abs() < 1e-5);
        assert!((at(4, false) - 0.4).abs() < 1e-5);
        assert!((at(6, false) - 0.8).abs() < 1e-5);
        assert!((at(7, false) - 0.8).abs() < 1e-5);

        // Pull Top-Right corner down to 0.25 -> ramps from 0.8 at beat 2 down to 0.2 at beat 6.
        let ramp_down = snap.apply_vertical(1.0, 0.25, 0.0, 0.0, Some).unwrap();
        valid_envelope(&ramp_down);
        let at_down = |b: u64, incoming: bool| {
            sample_points_at_beat(&ramp_down, q(b), incoming, 0.5, AutomationScale::IDENTITY)
                .unwrap()
                .0
                .get()
        };
        assert!((at_down(2, false) - 0.8).abs() < 1e-5);
        assert!((at_down(4, false) - 0.5).abs() < 1e-5);
        assert!((at_down(6, true) - 0.2).abs() < 1e-5);
        assert!((at_down(6, false) - 0.8).abs() < 1e-5);
    }

    #[test]
    fn horizontal_handles_compress_and_stretch_safely_within_coincident_limit() {
        let points = vec![
            pt(0, 0.1),
            pt(2, 0.2),
            pt(3, 0.9),
            pt(4, 0.3),
            pt(5, 0.8),
            pt(6, 0.2),
            pt(8, 0.1),
        ];
        let snap = Snapshot::capture(q(2), q(6), &points, 0.5, AutomationScale::IDENTITY).unwrap();

        // Compress [2..6] to [2..4].
        let compressed = snap.apply_horizontal(q(2), q(4)).unwrap();
        valid_envelope(&compressed);
        assert!(
            compressed
                .iter()
                .any(|p| p.beat == q(3) && (p.value.get() - 0.3).abs() < 1e-5)
        );
        assert!(
            compressed
                .iter()
                .any(|p| p.beat == q(8) && (p.value.get() - 0.1).abs() < 1e-5)
        );

        // Extreme compression to a single raw tick must still respect <= 2 points per beat.
        let extreme = snap
            .apply_horizontal(q(2), BeatTime::from_raw(q(2).raw() + 1))
            .unwrap();
        valid_envelope(&extreme);

        // Stretch [2..6] rightward to [2..10], overwriting beat 8 cleanly.
        let stretched = snap.apply_horizontal(q(2), q(10)).unwrap();
        valid_envelope(&stretched);
        assert!(
            stretched
                .iter()
                .any(|p| p.beat == q(6) && (p.value.get() - 0.3).abs() < 1e-5)
        );
        assert!(stretched.iter().any(|p| p.beat == q(10)));
    }
}
