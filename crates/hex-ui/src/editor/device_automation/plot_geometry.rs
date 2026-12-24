//! Visible-range selection and pixel-column reduction for automation lane
//! polylines.
//!
//! Painting borrows the displayed lane and binary-searches its visible frame
//! range, keeping one neighbour at each edge so clipped edge segments still
//! interpolate. Dense lanes can hold many more points than the plot has
//! physical pixel columns: [`reduce`] expands held (Step/discrete) segments
//! into explicit vertices and then keeps, per column, the first, lowest,
//! highest and last vertex in their original order. Lines between
//! consecutive kept vertices cover the same vertical extent in every column
//! as the unreduced polyline, so the painted line is unchanged at pixel
//! resolution while its vertex count is bounded by four per column.
//!
//! Markers are kept for retained source points plus every selected point, so
//! selection feedback survives the reduction. Unselected markers of dropped
//! points lie inside their column's retained extent and are not repainted.
//! This module owns no GPUI state; it takes positions in window pixels.

use std::ops::Range;

use hex_project::{
    AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime, DeviceAutomationTouchSpan,
};

/// Clamped dashed-baseline segments `(x0, width)` within `[lane_left, lane_left + lane_width]`.
///
/// Uses an integer dash index over the visible lane width so out-of-viewport sections or
/// overflowing `viewport.end() == None` (`u64::MAX`) projections cannot loop unboundedly or
/// stall at `f32` precision saturation.
pub(in crate::editor) fn dashed_baseline_segments(
    section_start_x: f32,
    section_end_x: f32,
    lane_left: f32,
    lane_width: f32,
) -> impl Iterator<Item = (f32, f32)> {
    const DASH_PERIOD: f32 = 9.0;
    const DASH_LENGTH: f32 = 5.0;
    let valid = section_start_x.is_finite()
        && section_end_x.is_finite()
        && lane_left.is_finite()
        && lane_width.is_finite()
        && lane_width > 0.0;
    let (rel_start, rel_end, index_range) = if valid {
        let rel_start = (section_start_x - lane_left).clamp(0.0, lane_width);
        let rel_end = (section_end_x - lane_left).clamp(0.0, lane_width);
        if rel_end > rel_start {
            let start_idx = (rel_start / DASH_PERIOD).floor().max(0.0) as u32;
            let end_idx = (rel_end / DASH_PERIOD).ceil().max(0.0) as u32;
            (rel_start, rel_end, start_idx..end_idx)
        } else {
            (0.0, 0.0, 0..0)
        }
    } else {
        (0.0, 0.0, 0..0)
    };
    index_range.filter_map(move |idx| {
        let dash = idx as f32 * DASH_PERIOD;
        let start = dash.max(rel_start);
        let end = (dash + DASH_LENGTH).min(rel_end);
        (end > start).then_some((lane_left + start, end - start))
    })
}

/// Visit the visible half-open regions of a canonical device envelope in order.
/// Each recorded span replaces the base only over its own frame interval.
pub(super) fn visible_sections<'a>(
    touch: &'a [DeviceAutomationTouchSpan],
    visible: Range<u64>,
    frame: impl Fn(BeatTime) -> Option<u64>,
    mut visit: impl FnMut(Range<u64>, Option<&'a DeviceAutomationTouchSpan>),
) {
    let first =
        touch.partition_point(|span| frame(span.end).is_some_and(|end| end <= visible.start));
    let mut cursor = visible.start;
    for span in &touch[first..] {
        let (Some(start), Some(end)) = (frame(span.start), frame(span.end)) else {
            continue;
        };
        if start >= visible.end {
            break;
        }
        let start = start.max(cursor);
        let end = end.min(visible.end);
        if start >= end {
            continue;
        }
        if cursor < start {
            visit(cursor..start, None);
        }
        visit(start..end, Some(span));
        cursor = end;
    }
    if cursor < visible.end {
        visit(cursor..visible.end, None);
    }
}

/// Each visible recorded region starts at the value held at its left edge.
/// Following steps exclude the right boundary, where the base or next span owns
/// playback. The caller extends the last held value to that boundary.
pub(super) fn recorded_knots(
    span: &DeviceAutomationTouchSpan,
    visible: Range<u64>,
    frame: impl Fn(BeatTime) -> Option<u64>,
) -> impl Iterator<Item = (u64, AutomationValue)> {
    let first = span
        .steps
        .partition_point(|step| frame(step.beat).is_some_and(|at| at <= visible.start));
    let held = first
        .checked_sub(1)
        .map(|index| (visible.start, span.steps[index].value));
    held.into_iter().chain(
        span.steps[first..]
            .iter()
            .filter_map(move |step| Some((frame(step.beat)?, step.value)))
            .take_while(move |(at, _)| *at < visible.end),
    )
}

/// Indices of the points whose frames intersect `start..=end`, plus one
/// neighbour on each side. Points must be ordered by frame. A point whose
/// frame cannot be resolved counts as neither before `start` nor within
/// `end`, as the former paint search did. Each bound is a binary search:
/// only `O(log n)` points are converted, never the whole lane.
pub(super) fn visible_range<T>(
    points: &[T],
    start: u64,
    end: u64,
    frame: impl Fn(&T) -> Option<u64>,
) -> Range<usize> {
    let first = points
        .partition_point(|point| frame(point).is_some_and(|frame| frame < start))
        .saturating_sub(1);
    let last = points
        .partition_point(|point| frame(point).is_some_and(|frame| frame <= end))
        .saturating_add(1)
        .min(points.len());
    first..last.max(first)
}

/// Sample the same frame-projected step, ramp or bend used by the plot.
pub(super) fn value_at_frame(
    points: &[AutomationPoint],
    at: u64,
    frame: impl Fn(BeatTime) -> Option<u64>,
    discrete: bool,
    base: f32,
    scale: hex_lattice_contract::AutomationScale,
) -> Option<(f32, AutomationInterpolation)> {
    let right = points.partition_point(|point| frame(point.beat).is_some_and(|f| f <= at));
    let Some(left) = right.checked_sub(1).and_then(|index| points.get(index)) else {
        return Some((
            points.first().map_or(base, |point| point.value.get()),
            AutomationInterpolation::Linear,
        ));
    };
    let value = left.value.get();
    if discrete || left.outgoing == AutomationInterpolation::Step {
        return Some((value, left.outgoing));
    }
    let Some(right) = points.get(right) else {
        return Some((value, left.outgoing));
    };
    let start = frame(left.beat)?;
    let end = frame(right.beat)?;
    let fraction = at.saturating_sub(start) as f64 / end.saturating_sub(start).max(1) as f64;
    let interpolated = left.outgoing.interpolate_on_scale(
        f64::from(value),
        f64::from(right.value.get()),
        fraction,
        scale,
    ) as f32;
    Some((interpolated, left.outgoing))
}

/// One displayed automation point in window logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PlotPoint {
    pub(super) x: f32,
    pub(super) y: f32,
    /// The segment leaving this point holds its value (Step interpolation).
    pub(super) step: bool,
    pub(super) selected: bool,
}

/// A reduced lane: the polyline vertices and the markers to paint, both in
/// window logical pixels. `markers` carries whether each point is selected.
#[derive(Debug, Default, PartialEq)]
pub(super) struct PlotPaths {
    pub(super) line: Vec<(f32, f32)>,
    pub(super) markers: Vec<(f32, f32, bool)>,
}

#[derive(Clone, Copy)]
struct Vertex {
    order: usize,
    x: f32,
    y: f32,
    /// `Some(selected)` for a source point, `None` for a step corner.
    marker: Option<bool>,
}

struct Column {
    key: f32,
    first: Vertex,
    low: Vertex,
    high: Vertex,
    last: Vertex,
}

struct Reducer {
    scale: f32,
    order: usize,
    column: Option<Column>,
    paths: PlotPaths,
}

impl Reducer {
    fn push(&mut self, x: f32, y: f32, marker: Option<bool>) {
        let vertex = Vertex {
            order: self.order,
            x,
            y,
            marker,
        };
        self.order += 1;
        if marker == Some(true) {
            self.paths.markers.push((x, y, true));
        }
        // Columns are physical pixels in window space; non-finite keys never
        // compare equal, so such vertices stay their own column.
        let key = (x * self.scale).floor();
        match self.column.as_mut() {
            Some(column) if column.key == key => {
                if y < column.low.y {
                    column.low = vertex;
                }
                if y > column.high.y {
                    column.high = vertex;
                }
                column.last = vertex;
            }
            _ => {
                self.flush();
                self.column = Some(Column {
                    key,
                    first: vertex,
                    low: vertex,
                    high: vertex,
                    last: vertex,
                });
            }
        }
    }

    fn flush(&mut self) {
        let Some(column) = self.column.take() else {
            return;
        };
        let mut kept = [column.first, column.low, column.high, column.last];
        kept.sort_unstable_by_key(|vertex| vertex.order);
        let mut previous = None;
        for vertex in kept {
            if previous == Some(vertex.order) {
                continue;
            }
            previous = Some(vertex.order);
            self.paths.line.push((vertex.x, vertex.y));
            if vertex.marker == Some(false) {
                self.paths.markers.push((vertex.x, vertex.y, false));
            }
        }
    }
}

/// Reduce ordered points to at most four line vertices per physical pixel
/// column at `scale` (window scale factor). `discrete` holds every segment.
/// Makes one pass with no intermediate buffers; the outputs are bounded by
/// the visible columns plus the selected markers.
pub(super) fn reduce(
    points: impl IntoIterator<Item = PlotPoint>,
    discrete: bool,
    scale: f32,
) -> PlotPaths {
    let points = points.into_iter();
    let capacity = points.size_hint().0.min(4096);
    let mut reducer = Reducer {
        scale,
        order: 0,
        column: None,
        paths: PlotPaths {
            line: Vec::with_capacity(capacity),
            markers: Vec::with_capacity(capacity),
        },
    };
    let mut held: Option<f32> = None;
    for point in points {
        if let Some(y) = held {
            reducer.push(point.x, y, None);
        }
        reducer.push(point.x, point.y, Some(point.selected));
        held = (point.step || discrete).then_some(point.y);
    }
    reducer.flush();
    reducer.paths
}

const MAX_CURVE_DEPTH: u8 = 10;
const CURVE_TOLERANCE_PX: f32 = 0.25;

/// Endpoints and curve tension of one continuous automation segment.
#[derive(Clone, Copy, Debug)]
pub(super) struct CurvedSegment {
    pub(super) x0: f32,
    pub(super) c0: f32,
    pub(super) x1: f32,
    pub(super) c1: f32,
    pub(super) tension: hex_project::CurveTension,
}

/// Viewport bounds and subdivision parameters for curved plot sampling.
#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct CurvePlotContext {
    pub(in crate::editor) vis_left: f32,
    pub(in crate::editor) vis_right: f32,
    pub(in crate::editor) scale: f32,
    pub(in crate::editor) split_canonical: Option<f32>,
}

/// Sample interior vertices strictly between `(x0, c0)` and `(x1, c1)` for a
/// segment that interpolates linearly in canonical `c` while painting through
/// a non-linear display projection `y_for(c)`.
///
/// When `split_canonical` is `Some(c_split)` (an asymmetric bipolar scale whose
/// only slope change occurs at `0.0`), only that exact interior knot is emitted.
/// Otherwise, the visible span `[vis_left, vis_right]` is adaptively subdivided
/// to keep chord error within `0.25` logical pixels (stopping at one physical
/// pixel width at `scale` or `MAX_CURVE_DEPTH`).
pub(in crate::editor) fn sample_curved_segment(
    start: (f32, f32),
    end: (f32, f32),
    ctx: CurvePlotContext,
    y_for: impl Fn(f32) -> f32,
    emit: impl FnMut(f32, f32),
) {
    sample_curved_segment_with_tension(
        CurvedSegment {
            x0: start.0,
            c0: start.1,
            x1: end.0,
            c1: end.1,
            tension: hex_project::CurveTension::LINEAR,
        },
        ctx,
        y_for,
        emit,
    );
}

/// Painting and hit testing must sample the same arc. Projecting after a
/// bend can introduce an inflection, so only straight ramps interpolate
/// the stored value before projection.
pub(super) fn projected_segment_y(
    start: f32,
    end: f32,
    interpolation: AutomationInterpolation,
    y_for: impl Fn(f32) -> f32,
) -> impl Fn(f64) -> f32 {
    let bent = interpolation.curve_tension_millis() != 0;
    let [a, b] = if bent {
        [y_for(start), y_for(end)]
    } else {
        [start, end]
    }
    .map(f64::from);
    move |t| {
        let value = interpolation.interpolate(a, b, t) as f32;
        if bent { value } else { y_for(value) }
    }
}

pub(super) fn sample_curved_segment_with_tension(
    segment: CurvedSegment,
    ctx: CurvePlotContext,
    y_for: impl Fn(f32) -> f32,
    mut emit: impl FnMut(f32, f32),
) {
    let CurvedSegment {
        x0,
        c0,
        x1,
        c1,
        tension,
    } = segment;
    let CurvePlotContext {
        vis_left,
        vis_right,
        scale,
        split_canonical,
    } = ctx;
    if !x0.is_finite()
        || !x1.is_finite()
        || !c0.is_finite()
        || !c1.is_finite()
        || x1 <= x0
        || c0 == c1
        || x1 < vis_left
        || x0 > vis_right
    {
        return;
    }
    let linear_tension = tension == hex_project::CurveTension::LINEAR;
    if linear_tension && let Some(split) = split_canonical {
        let lo = c0.min(c1);
        let hi = c0.max(c1);
        if split > lo && split < hi {
            let t = (f64::from(split) - f64::from(c0)) / (f64::from(c1) - f64::from(c0));
            let x = (f64::from(x0) + (f64::from(x1) - f64::from(x0)) * t) as f32;
            if x > x0 && x < x1 {
                emit(x, y_for(split));
            }
        }
        return;
    }
    let dx = f64::from(x1) - f64::from(x0);
    let t_start = if x0 < vis_left {
        ((f64::from(vis_left) - f64::from(x0)) / dx).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let t_end = if x1 > vis_right {
        ((f64::from(vis_right) - f64::from(x0)) / dx).clamp(0.0, 1.0)
    } else {
        1.0
    };
    if t_end <= t_start {
        return;
    }
    let y_at = projected_segment_y(c0, c1, AutomationInterpolation::Curve(tension), y_for);
    let xa = (f64::from(x0) + dx * t_start) as f32;
    let ya = y_at(t_start);
    let xb = (f64::from(x0) + dx * t_end) as f32;
    let yb = y_at(t_end);
    if t_start > 0.0 {
        emit(xa, ya);
    }
    let min_dx = (1.0 / scale.max(1.0)).max(0.25);
    #[derive(Clone, Copy)]
    struct CurveSample {
        t: f64,
        x: f32,
        y: f32,
    }
    struct CurveSubdivider<'a, Y, E> {
        min_dx: f32,
        x0: f64,
        dx: f64,
        y_at: &'a Y,
        emit: &'a mut E,
    }
    impl<Y, E> CurveSubdivider<'_, Y, E>
    where
        Y: Fn(f64) -> f32,
        E: FnMut(f32, f32),
    {
        fn subdivide(&mut self, a: CurveSample, b: CurveSample, depth: u8) {
            if depth >= MAX_CURVE_DEPTH || (b.x - a.x) <= self.min_dx {
                return;
            }
            let tm = 0.5 * (a.t + b.t);
            let xm = (self.x0 + self.dx * tm) as f32;
            let ym = (self.y_at)(tm);
            let chord = 0.5 * (a.y + b.y);
            if depth >= 2 && (ym - chord).abs() <= CURVE_TOLERANCE_PX {
                return;
            }
            let mid = CurveSample {
                t: tm,
                x: xm,
                y: ym,
            };
            self.subdivide(a, mid, depth + 1);
            (self.emit)(xm, ym);
            self.subdivide(mid, b, depth + 1);
        }
    }
    let mut subdivider = CurveSubdivider {
        min_dx,
        x0: f64::from(x0),
        dx,
        y_at: &y_at,
        emit: &mut emit,
    };
    subdivider.subdivide(
        CurveSample {
            t: t_start,
            x: xa,
            y: ya,
        },
        CurveSample {
            t: t_end,
            x: xb,
            y: yb,
        },
        0,
    );
    if t_end < 1.0 {
        emit(xb, yb);
    }
}

/// One displayed automation point with its canonical value for non-linear
/// display curves or segment curve tension.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CurvedPlotPoint {
    pub(super) x: f32,
    pub(super) canonical: f32,
    pub(super) y: f32,
    pub(super) step: bool,
    pub(super) tension: hex_project::CurveTension,
    pub(super) selected: bool,
}

/// Like [`reduce`], but subdivides continuous segments through `y_for` when
/// the lane's display scale or segment curve tension differs from linear.
pub(super) fn reduce_curved(
    points: impl IntoIterator<Item = CurvedPlotPoint>,
    discrete: bool,
    ctx: CurvePlotContext,
    y_for: impl Fn(f32) -> f32,
) -> PlotPaths {
    let points = points.into_iter();
    let capacity = points.size_hint().0.min(4096);
    let mut reducer = Reducer {
        scale: ctx.scale,
        order: 0,
        column: None,
        paths: PlotPaths {
            line: Vec::with_capacity(capacity),
            markers: Vec::with_capacity(capacity),
        },
    };
    let mut previous: Option<CurvedPlotPoint> = None;
    for point in points {
        if let Some(prev) = previous {
            if prev.step || discrete {
                reducer.push(point.x, prev.y, None);
            } else {
                sample_curved_segment_with_tension(
                    CurvedSegment {
                        x0: prev.x,
                        c0: prev.canonical,
                        x1: point.x,
                        c1: point.canonical,
                        tension: prev.tension,
                    },
                    ctx,
                    &y_for,
                    |x, y| reducer.push(x, y, None),
                );
            }
        }
        reducer.push(point.x, point.y, Some(point.selected));
        previous = Some(point);
    }
    reducer.flush();
    reducer.paths
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::{PlotPoint, recorded_knots, reduce, visible_range, visible_sections};
    use hex_project::{AutomationValue, BeatTime, DeviceAutomationTouchSpan};
    use std::{cell::Cell, collections::BTreeMap};

    /// Unreduced reference polyline: every point, with held segments drawn as
    /// a horizontal run then a vertical jump, exactly as painting did before
    /// reduction.
    fn full_line(points: &[PlotPoint], discrete: bool) -> Vec<(f32, f32)> {
        let mut line = Vec::new();
        let mut held = None;
        for point in points {
            if let Some(y) = held {
                line.push((point.x, y));
            }
            line.push((point.x, point.y));
            held = (point.step || discrete).then_some(point.y);
        }
        line
    }

    /// Vertical extent of a polyline in each physical pixel column at
    /// `scale`, including the values where segments cross column boundaries.
    fn raster(polyline: &[(f32, f32)], scale: f32) -> BTreeMap<i64, (f32, f32)> {
        let mut columns: BTreeMap<i64, (f32, f32)> = BTreeMap::new();
        let mut cover = |x: f32, y: f32| {
            let entry = columns.entry(x.floor() as i64).or_insert((y, y));
            entry.0 = entry.0.min(y);
            entry.1 = entry.1.max(y);
        };
        for pair in polyline.windows(2) {
            let [(x0, y0), (x1, y1)] = [pair[0], pair[1]];
            let (x0, x1) = (x0 * scale, x1 * scale);
            cover(x0, y0);
            let mut boundary = x0.floor() + 1.0;
            while boundary <= x1 {
                let y = y0 + (y1 - y0) * (boundary - x0) / (x1 - x0);
                // A crossing closes the left column and opens the right one.
                cover(boundary - 1.0e-3, y);
                cover(boundary, y);
                boundary += 1.0;
            }
            cover(x1, y1);
        }
        columns
    }

    fn assert_same_pixels(full: &[(f32, f32)], reduced: &[(f32, f32)], scale: f32) {
        let (full, reduced) = (raster(full, scale), raster(reduced, scale));
        assert_eq!(
            full.keys().collect::<Vec<_>>(),
            reduced.keys().collect::<Vec<_>>()
        );
        for (column, (low, high)) in &full {
            let (reduced_low, reduced_high) = reduced[column];
            assert!((low - reduced_low).abs() < 1.0e-3, "column {column}");
            assert!((high - reduced_high).abs() < 1.0e-3, "column {column}");
        }
    }

    /// 1,024 mixed linear/Step points over `width` logical pixels from `left`.
    fn dense(left: f32, width: f32) -> Vec<PlotPoint> {
        (0..1024)
            .map(|index| PlotPoint {
                x: left + index as f32 * width / 1024.0,
                y: 20.0 + 15.0 * (index as f32 * 0.37).sin() + ((index * 37) % 11) as f32,
                step: index % 3 == 0,
                selected: index == 500,
            })
            .collect()
    }

    fn span(start: u64, end: u64, knots: &[(u64, f32)]) -> DeviceAutomationTouchSpan {
        DeviceAutomationTouchSpan {
            start: BeatTime::from_raw(start),
            end: BeatTime::from_raw(end),
            steps: knots
                .iter()
                .map(|&(at, value)| hex_project::DeviceAutomationTouchStep {
                    beat: BeatTime::from_raw(at),
                    value: AutomationValue::new(value).unwrap(),
                })
                .collect(),
        }
    }

    #[test]
    fn recorded_sections_leave_exact_base_gaps_and_clip_both_edges() {
        let spans = [
            span(4, 20, &[(4, 0.25), (7, 0.5), (11, 0.75)]),
            span(30, 40, &[(30, 1.0), (34, 0.0)]),
            span(40, 50, &[(40, 0.0)]),
        ];
        let frame = |beat: BeatTime| Some(beat.raw());
        let mut sections = Vec::new();
        visible_sections(&spans, 9..34, frame, |range, span| {
            let steps = span.map(|span| {
                recorded_knots(span, range.clone(), frame)
                    .map(|(at, value)| (at, value.get()))
                    .collect::<Vec<_>>()
            });
            sections.push((range, steps));
        });
        assert_eq!(
            sections,
            [
                (9..20, Some(vec![(9, 0.5), (11, 0.75)])),
                (20..30, None),
                (30..34, Some(vec![(30, 1.0)])),
            ]
        );

        sections.clear();
        visible_sections(&spans, 39..52, frame, |range, span| {
            let steps = span.map(|span| {
                recorded_knots(span, range.clone(), frame)
                    .map(|(at, value)| (at, value.get()))
                    .collect::<Vec<_>>()
            });
            sections.push((range, steps));
        });
        assert_eq!(
            sections,
            [
                (39..40, Some(vec![(39, 0.0)])),
                (40..50, Some(vec![(40, 0.0)])),
                (50..52, None)
            ]
        );
    }

    #[test]
    fn dense_lane_is_bounded_by_width_and_keeps_its_pixel_shape() {
        const WIDTH: f32 = 200.0;
        for discrete in [false, true] {
            for (scale, left) in [(1.0_f32, 0.0_f32), (2.0, 0.37), (1.5, 13.25)] {
                let mut points = vec![PlotPoint {
                    x: left - 35.0,
                    y: 10.0,
                    step: false,
                    selected: false,
                }];
                points.extend(dense(left, WIDTH));
                points.push(PlotPoint {
                    x: left + WIDTH + 40.0,
                    y: 30.0,
                    step: true,
                    selected: false,
                });
                let full = full_line(&points, discrete);
                let paths = reduce(points.iter().copied(), discrete, scale);
                // Visible physical columns plus the two edge neighbours' own.
                let columns = (WIDTH * scale).ceil() as usize + 3;
                assert!(paths.line.len() <= 4 * columns, "{}", paths.line.len());
                assert!(paths.line.len() < full.len());
                assert_eq!(paths.line.first(), full.first());
                assert_eq!(paths.line.last(), full.last());
                assert!(paths.line.windows(2).all(|pair| pair[0].0 <= pair[1].0));
                assert_same_pixels(&full, &paths.line, scale);
                // The selected point survives reduction with its emphasis.
                let selected = points[501];
                assert!(paths.markers.contains(&(selected.x, selected.y, true)));
                assert_eq!(paths.markers.iter().filter(|marker| marker.2).count(), 1);
                assert!(paths.markers.len() <= paths.line.len() + 1);
            }
        }
    }

    #[test]
    fn mixed_step_and_linear_neighbours_keep_their_interpolation() {
        // A dropped interior point carries a Step; the retained segment after
        // it must still hold rather than becoming linear.
        let points: Vec<_> = [
            (0.1, 2.0, true),
            (0.2, 8.0, false),
            (0.3, 3.0, true),
            (0.4, 9.0, false),
            (0.5, 4.0, false),
            (3.0, 7.0, false),
        ]
        .into_iter()
        .map(|(x, y, step)| PlotPoint {
            x,
            y,
            step,
            selected: false,
        })
        .collect();
        for discrete in [false, true] {
            let full = full_line(&points, discrete);
            let paths = reduce(points.iter().copied(), discrete, 1.0);
            assert_same_pixels(&full, &paths.line, 1.0);
        }
    }

    #[test]
    fn sparse_and_degenerate_lanes_keep_every_vertex_and_marker() {
        assert_eq!(reduce([], false, 1.0), Default::default());
        let sparse: Vec<_> = [(0.5, 1.0), (10.0, 2.0), (20.5, 0.0)]
            .into_iter()
            .map(|(x, y)| PlotPoint {
                x,
                y,
                step: false,
                selected: false,
            })
            .collect();
        let paths = reduce(sparse.iter().copied(), false, 2.0);
        assert_eq!(paths.line, full_line(&sparse, false));
        assert_eq!(
            paths.markers,
            [(0.5, 1.0, false), (10.0, 2.0, false), (20.5, 0.0, false)]
        );
        let non_finite = [f32::NAN, f32::NAN, 3.0].map(|x| PlotPoint {
            x,
            y: 1.0,
            step: false,
            selected: false,
        });
        assert_eq!(reduce(non_finite, false, 1.0).line.len(), 3);
    }

    #[test]
    fn visible_range_binary_searches_and_keeps_one_edge_neighbour() {
        let frames: Vec<u64> = (0..1024).map(|index| index * 100).collect();
        let calls = Cell::new(0_usize);
        let frame = |frame: &u64| {
            calls.set(calls.get() + 1);
            Some(*frame)
        };
        // Frames 20_000..=30_000 cover points 200..=300, plus 199 and 301.
        assert_eq!(visible_range(&frames, 20_000, 30_000, frame), 199..302);
        // Two binary searches over 1,024 points, not a traversal.
        assert!(calls.get() <= 2 * 11, "{} conversions", calls.get());
        assert_eq!(visible_range(&frames, 0, 50, |frame| Some(*frame)), 0..2);
        assert_eq!(
            visible_range(&frames, 200_000, 300_000, |frame| Some(*frame)),
            1023..1024
        );
        assert_eq!(visible_range::<u64>(&[], 0, 10, |frame| Some(*frame)), 0..0);
    }

    /// Manual release profile of paint-path construction for a dense lane:
    /// `cargo test -p hex-ui --release --lib plot_geometry -- --ignored --nocapture`.
    /// "before" builds the unreduced line and one marker per point as painting
    /// did before #4097; "after" includes reduction. Excludes `paint_path`.
    #[test]
    #[ignore = "manual optimized paint-path construction profile"]
    fn dense_lane_paint_path_construction_profile() {
        use gpui::{PathBuilder, point, px};
        use std::{hint::black_box, time::Instant};
        if cfg!(debug_assertions) {
            eprintln!("timing requires --release; skipped");
            return;
        }
        let points = dense(0.0, 200.0);
        let build = |line: &[(f32, f32)], markers: &mut dyn Iterator<Item = (f32, f32, bool)>| {
            let mut path = PathBuilder::stroke(px(1.5));
            path.move_to(point(px(0.0), px(line[0].1)));
            for &(x, y) in line {
                path.line_to(point(px(x), px(y)));
            }
            black_box(path.build().ok());
            for (x, y, selected) in markers {
                let mut marker = PathBuilder::stroke(px(if selected { 3.0 } else { 2.0 }));
                marker.move_to(point(px(x - 2.0), px(y)));
                marker.line_to(point(px(x + 2.0), px(y)));
                black_box(marker.build().ok());
            }
        };
        let measure = |label: &str, run: &dyn Fn()| {
            for _ in 0..20 {
                run();
            }
            let iterations = 200;
            let started = Instant::now();
            for _ in 0..iterations {
                run();
            }
            let micros = started.elapsed().as_secs_f64() * 1.0e6 / f64::from(iterations);
            println!("{label}: {micros:.1} us/paint");
        };
        measure("before (unreduced, marker per point)", &|| {
            let line = full_line(black_box(&points), false);
            build(
                &line,
                &mut points
                    .iter()
                    .map(|point| (point.x, point.y, point.selected)),
            );
        });
        for scale in [1.0, 2.0] {
            measure(&format!("after (reduced, scale {scale})"), &|| {
                let paths = reduce(black_box(&points).iter().copied(), false, scale);
                build(&paths.line, &mut paths.markers.iter().copied());
            });
            let full = full_line(&points, false).len();
            let paths = reduce(points.iter().copied(), false, scale);
            println!(
                "scale {scale}: vertices {full} -> {}; markers {} -> {}",
                paths.line.len(),
                points.len(),
                paths.markers.len()
            );
        }
    }

    #[test]
    fn automation_positions_match_knobs_across_scale_boundaries() {
        use hex_lattice_contract::{
            AutomationScale, ParameterDescriptor, ParameterId, ParameterKind, ParameterLabel,
            ParameterNormalization, ParameterPresentation as Presentation, ParameterValue,
        };
        use hex_widgets::{NumericScale as Scale, NumericSpec};
        for (min, max, presentation, scale) in [
            (
                0.0,
                56.234_13,
                Presentation::LinearAmplitudeDecibels,
                Scale::LinearAmplitudeDecibels,
            ),
            (
                0.0,
                0.1,
                Presentation::LinearAmplitudeDecibels,
                Scale::LinearAmplitudeDecibels,
            ),
            (
                0.01,
                2.0,
                Presentation::LinearAmplitudeDecibels,
                Scale::LinearAmplitudeDecibels,
            ),
            (
                20.0,
                20_000.0,
                Presentation::Logarithmic,
                Scale::Logarithmic,
            ),
            (-36.0, 6.0, Presentation::Linear, Scale::Bipolar),
        ] {
            let default = if min < 0.0 { 0.0 } else { min };
            let spec = NumericSpec::new(
                f64::from(min),
                f64::from(max),
                f64::from(default),
                scale,
                2,
                None::<&str>,
            )
            .unwrap();
            let descriptor = ParameterDescriptor {
                id: ParameterId::from_static(1),
                label: ParameterLabel::from_static("value"),
                kind: ParameterKind::Float {
                    min,
                    max,
                    unit: None,
                },
                default: ParameterValue::Float(default),
                presentation,
            };
            for normalization in [
                ParameterNormalization::Linear,
                ParameterNormalization::PositiveLogarithmic,
            ] {
                if min <= 0.0 && normalization == ParameterNormalization::PositiveLogarithmic {
                    continue;
                }
                let projection = AutomationScale::for_parameter(descriptor, normalization);
                for step in 0..=100 {
                    let position = f64::from(step) / 100.0;
                    let value = spec.from_normalized(position).unwrap();
                    let expected = if normalization == ParameterNormalization::PositiveLogarithmic {
                        (value / spec.min()).ln() / (spec.max() / spec.min()).ln()
                    } else {
                        (value - spec.min()) / (spec.max() - spec.min())
                    };
                    assert!((projection.normalized(position) - expected).abs() < 1e-10);
                    assert!((projection.position(expected) - position).abs() < 1e-10);
                }
            }
        }
    }

    #[test]
    fn curved_gain_keeps_one_bend_across_the_visible_decibel_ramp() {
        let spec = hex_widgets::NumericSpec::new(
            0.0,
            f64::from(56.234_13_f32),
            1.0,
            hex_widgets::NumericScale::LinearAmplitudeDecibels,
            2,
            None::<&str>,
        )
        .unwrap();
        let y =
            |v: f32| 500.0 * (1.0 - spec.to_normalized(f64::from(v) * spec.max()).unwrap() as f32);
        let [a, b] = [0.0068173343, 0.09009595];
        for (start, end) in [(a, b), (b, a)] {
            for millis in [-570, 570] {
                let tension = hex_project::CurveTension::from_millis(millis).unwrap();
                let mut vertices = Vec::new();
                super::sample_curved_segment_with_tension(
                    super::CurvedSegment {
                        x0: 0.0,
                        x1: 700.0,
                        c0: start,
                        c1: end,
                        tension,
                    },
                    super::CurvePlotContext {
                        vis_left: 70.0,
                        vis_right: 630.0,
                        scale: 2.0,
                        split_canonical: None,
                    },
                    y,
                    |x, y| vertices.push((x, y)),
                );
                assert!(vertices.len() > 4);
                for (x, actual) in vertices {
                    let t = tension.shape(f64::from(x) / 700.0) as f32;
                    let expected = y(start) + (y(end) - y(start)) * t;
                    assert!(
                        (actual - expected).abs() < 0.001,
                        "at {x}: {actual} vs {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn curved_reduction_tracks_amplitude_db_and_bipolar_ramps_without_extra_markers() {
        let spec = hex_widgets::NumericSpec::new(
            0.0,
            f64::from(56.234_13_f32),
            1.0,
            hex_widgets::NumericScale::LinearAmplitudeDecibels,
            2,
            None::<&str>,
        )
        .unwrap();
        let y_for = |canonical: f32| {
            let amp = f64::from(canonical.clamp(0.0, 1.0)) * spec.max();
            let display = spec.to_normalized(amp).unwrap_or(0.0) as f32;
            4.0 + (1.0 - display) * 56.0
        };
        let unity = (1.0 / 56.234_13_f64) as f32;
        let points = [
            super::CurvedPlotPoint {
                x: 0.0,
                canonical: 0.0,
                y: y_for(0.0),
                step: false,
                tension: hex_project::CurveTension::LINEAR,
                selected: true,
            },
            super::CurvedPlotPoint {
                x: 400.0,
                canonical: unity,
                y: y_for(unity),
                step: false,
                tension: hex_project::CurveTension::LINEAR,
                selected: false,
            },
            super::CurvedPlotPoint {
                x: 800.0,
                canonical: 1.0,
                y: y_for(1.0),
                step: false,
                tension: hex_project::CurveTension::LINEAR,
                selected: false,
            },
        ];
        let paths = super::reduce_curved(
            points,
            false,
            super::CurvePlotContext {
                vis_left: 0.0,
                vis_right: 800.0,
                scale: 2.0,
                split_canonical: None,
            },
            y_for,
        );
        assert_eq!(
            paths.markers.len(),
            3,
            "curve subdivision never creates fake markers"
        );
        assert!(paths.line.len() > 10, "non-linear ramp is subdivided");
        assert!(paths.line.len() <= 800 * 2 * 4);
        // Evaluate the reduced polyline at 80 interior probe positions and verify
        // sub-pixel accuracy against the true canonical-interpolated display Y.
        for probe in 1..80 {
            let x = probe as f32 * 10.0;
            let exact_c = if x <= 400.0 {
                unity * (x / 400.0)
            } else {
                unity + (1.0 - unity) * ((x - 400.0) / 400.0)
            };
            let exact_y = y_for(exact_c);
            let segment = paths
                .line
                .windows(2)
                .find(|w| w[0].0 <= x && x <= w[1].0)
                .expect("polyline covers x");
            let t = if segment[1].0 == segment[0].0 {
                0.0
            } else {
                (x - segment[0].0) / (segment[1].0 - segment[0].0)
            };
            let painted_y = segment[0].1 + (segment[1].1 - segment[0].1) * t;
            assert!(
                (painted_y - exact_y).abs() <= 0.35,
                "x={x}: painted={painted_y} exact={exact_y}"
            );
        }

        // Asymmetric bipolar (-36..+6 dB) inserts exactly one knot at canonical 0 dB.
        let bipolar = hex_widgets::NumericSpec::new(
            -36.0,
            6.0,
            0.0,
            hex_widgets::NumericScale::Bipolar,
            2,
            None::<&str>,
        )
        .unwrap();
        let bipolar_y = |canonical: f32| {
            let value = -36.0 + f64::from(canonical) * 42.0;
            let display = bipolar.to_normalized(value).unwrap_or(0.0) as f32;
            4.0 + (1.0 - display) * 56.0
        };
        let zero_canonical = (36.0_f64 / 42.0_f64) as f32;
        let bipolar_paths = super::reduce_curved(
            [
                super::CurvedPlotPoint {
                    x: 0.0,
                    canonical: 0.0,
                    y: bipolar_y(0.0),
                    step: false,
                    tension: hex_project::CurveTension::LINEAR,
                    selected: false,
                },
                super::CurvedPlotPoint {
                    x: 420.0,
                    canonical: 1.0,
                    y: bipolar_y(1.0),
                    step: false,
                    tension: hex_project::CurveTension::LINEAR,
                    selected: false,
                },
            ],
            false,
            super::CurvePlotContext {
                vis_left: 0.0,
                vis_right: 420.0,
                scale: 1.0,
                split_canonical: Some(zero_canonical),
            },
            bipolar_y,
        );
        assert_eq!(bipolar_paths.markers.len(), 2);

        // Non-zero curve tension on a linear display scale subdivides into a smooth curve.
        let linear_y = |c: f32| 100.0 - c * 100.0;
        let tension = hex_project::CurveTension::from_millis(600).unwrap();
        let tension_paths = super::reduce_curved(
            [
                super::CurvedPlotPoint {
                    x: 0.0,
                    canonical: 0.0,
                    y: linear_y(0.0),
                    step: false,
                    tension,
                    selected: false,
                },
                super::CurvedPlotPoint {
                    x: 200.0,
                    canonical: 1.0,
                    y: linear_y(1.0),
                    step: false,
                    tension: hex_project::CurveTension::LINEAR,
                    selected: false,
                },
            ],
            false,
            super::CurvePlotContext {
                vis_left: 0.0,
                vis_right: 200.0,
                scale: 1.0,
                split_canonical: None,
            },
            linear_y,
        );
        assert!(
            tension_paths.line.len() > 8,
            "curved tension segment subdivides"
        );
        let mid = tension_paths
            .line
            .iter()
            .min_by(|a, b| (a.0 - 100.0).abs().total_cmp(&(b.0 - 100.0).abs()))
            .unwrap();
        let expected_mid_y = linear_y(tension.shape(0.5) as f32);
        assert!((mid.1 - expected_mid_y).abs() < 1.0);
        assert_eq!(bipolar_paths.line.len(), 3);
        assert!((bipolar_paths.line[1].0 - 360.0).abs() < 1e-3);
        assert!((bipolar_paths.line[1].1 - 32.0).abs() < 1e-3);
    }

    #[test]
    fn dashed_baseline_segments_clamps_overflowing_and_out_of_viewport_spans() {
        // Simulates viewport.end() == None falling back to u64::MAX (projected x > 1e12).
        let huge: Vec<_> = super::dashed_baseline_segments(-500.0, 1.0e12, 100.0, 90.0).collect();
        assert_eq!(huge.len(), 10);
        assert_eq!(huge[0], (100.0, 5.0));
        assert_eq!(huge[9], (181.0, 5.0));
        for &(x0, w) in &huge {
            assert!(x0 >= 100.0 && x0 + w <= 190.0 && w > 0.0);
        }

        // Completely left or right of the lane emits nothing.
        assert_eq!(
            super::dashed_baseline_segments(-100.0, 50.0, 100.0, 90.0).count(),
            0
        );
        assert_eq!(
            super::dashed_baseline_segments(250.0, 400.0, 100.0, 90.0).count(),
            0
        );

        // Non-finite or empty lane width emits nothing.
        assert_eq!(
            super::dashed_baseline_segments(0.0, f32::INFINITY, 100.0, 90.0).count(),
            0
        );
        assert_eq!(
            super::dashed_baseline_segments(f32::NAN, 150.0, 100.0, 90.0).count(),
            0
        );
        assert_eq!(
            super::dashed_baseline_segments(100.0, 150.0, 100.0, 0.0).count(),
            0
        );

        // Partial interior section aligns to the 9 px grid and clips at section edges.
        let partial: Vec<_> = super::dashed_baseline_segments(102.0, 115.0, 100.0, 90.0).collect();
        assert_eq!(partial, vec![(102.0, 3.0), (109.0, 5.0)]);
    }
}
