//! Pure pointer-to-envelope geometry, segment hit testing, and snap-feedback painting.
use super::super::*;
use crate::editor::viewport::Viewport;
use crate::theme;
use gpui::{Bounds, point, px, rgb, size};

pub(in crate::editor) const SNAP_HOVER_RADIUS: f32 = 12.0;

/// Paints vertical value-snap mode visuals (dashed alignment guide, hovered node
/// highlight ring, and circular snap cursor). Returns `true` when the circular
/// cursor was painted inside the lane bounds so the caller can hide the OS cursor.
pub(in crate::editor) fn paint_snap_feedback(
    bounds: Bounds<Pixels>,
    cursor: [f32; 2],
    dragged_position: Option<[f32; 2]>,
    target_position: Option<[f32; 2]>,
    window: &mut Window,
    theme: impl theme::ThemeSource,
) -> bool {
    let active_theme = theme.active_theme();
    let primary = rgb(theme::color_in(active_theme, theme::PaletteRole::Primary));
    let text = rgb(theme::color_in(active_theme, theme::PaletteRole::Text));
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    let right = left + f32::from(bounds.size.width);
    let bottom = top + f32::from(bounds.size.height);
    if let Some(target_pos) = target_position {
        if let Some(drag_pos) = dragged_position {
            let x0 = drag_pos[0].min(target_pos[0]).max(left);
            let x1 = drag_pos[0].max(target_pos[0]).min(right);
            let y = target_pos[1];
            if x1 > x0 && y >= top && y <= bottom {
                let guide = gpui::Hsla::from(primary).opacity(0.55);
                let mut dash_x = x0;
                while dash_x < x1 {
                    let dash_w = (x1 - dash_x).min(4.0);
                    window.paint_quad(gpui::fill(
                        Bounds::new(point(px(dash_x), px(y - 0.5)), size(px(dash_w), px(1.0))),
                        guide,
                    ));
                    dash_x += 7.0;
                }
            }
        }
        let target_pt = point(px(target_pos[0]), px(target_pos[1]));
        if target_pos[0] >= left - 6.0
            && target_pos[0] <= right + 6.0
            && target_pos[1] >= top - 6.0
            && target_pos[1] <= bottom + 6.0
        {
            let outer = px(6.0);
            window.paint_quad(gpui::quad(
                Bounds::new(
                    point(target_pt.x - outer, target_pt.y - outer),
                    size(outer * 2.0, outer * 2.0),
                ),
                outer,
                gpui::Hsla::from(primary).opacity(0.22),
                px(1.5),
                primary,
                gpui::BorderStyle::Solid,
            ));
            let inner = px(2.5);
            window.paint_quad(
                gpui::fill(
                    Bounds::new(
                        point(target_pt.x - inner, target_pt.y - inner),
                        size(inner * 2.0, inner * 2.0),
                    ),
                    primary,
                )
                .corner_radii(inner),
            );
        }
    }
    if !cursor.iter().all(|v| v.is_finite()) {
        return false;
    }
    if cursor[0] < left - 6.0
        || cursor[0] > right + 6.0
        || cursor[1] < top - 6.0
        || cursor[1] > bottom + 6.0
    {
        return false;
    }
    let cursor_pt = point(px(cursor[0]), px(cursor[1]));
    let radius = px(4.5);
    let cursor_color = if target_position.is_some() {
        primary
    } else {
        text
    };
    window.paint_quad(gpui::quad(
        Bounds::new(
            point(cursor_pt.x - radius, cursor_pt.y - radius),
            size(radius * 2.0, radius * 2.0),
        ),
        radius,
        gpui::transparent_black(),
        px(1.5),
        cursor_color,
        gpui::BorderStyle::Solid,
    ));
    true
}

pub(super) fn node_hit(
    project: &Project,
    entry: &Entry,
    points: &[AutomationPoint],
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<usize> {
    let range = super::super::plot_geometry::visible_range(
        points,
        viewport.start,
        viewport.start.saturating_add(viewport.length),
        |point| project.tempo_map().beat_to_frame(point.beat).ok(),
    );
    points[range.clone()]
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            let [x, y] = point_position(project, entry, viewport, rect, value)?;
            let dx = (x - pos[0]).abs();
            let dy = (y - pos[1]).abs();
            (dx <= 6.0 && dy <= 6.0).then_some((range.start + index, dx * dx + dy * dy))
        })
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(index, _)| index)
}

/// Pixel center of a painted point, or `None` outside the viewport.
pub(in super::super) fn point_position(
    project: &Project,
    entry: &Entry,
    viewport: Viewport,
    rect: [f32; 4],
    point: &AutomationPoint,
) -> Option<[f32; 2]> {
    let x = viewport.fraction(project.tempo_map().beat_to_frame(point.beat).ok()?)?;
    Some([
        rect[0] + x * rect[2],
        rect[1] + (1.0 - entry.display_position(point.value.get())) * (rect[3] - 8.0) + 4.0,
    ])
}

pub(in super::super) fn pointer_beat(
    project: &Project,
    grid: crate::editor::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    x: f32,
) -> Option<BeatTime> {
    let frame = crate::editor::seek::pointer_to_frame(x, rect[0], rect[2], viewport)?;
    grid.snap_beat(
        project,
        project.tempo_map().frame_to_beat(frame).ok()?,
        viewport,
        rect[2],
    )
}

struct SegmentSpan<'a> {
    left: &'a AutomationPoint,
    right: &'a AutomationPoint,
    lx: f32,
    rx: f32,
}

/// Closest point and squared 2D Euclidean distance from `pos` to one segment
/// `[left..right]` rendered through `entry.display_position`.
fn closest_point_on_segment(
    segment: SegmentSpan<'_>,
    entry: &Entry,
    rect: [f32; 4],
    pos: [f32; 2],
    max_dist: f32,
) -> Option<(f32, [f32; 2])> {
    let SegmentSpan {
        left,
        right,
        lx,
        rx,
    } = segment;
    let dx = rx - lx;
    if dx <= 0.0 || pos[0] < lx - max_dist || pos[0] > rx + max_dist {
        return None;
    }
    let y_of = |canonical: f32| {
        rect[1] + (1.0 - entry.display_position(canonical)) * (rect[3] - 8.0) + 4.0
    };
    let [a, b] = [left.value.get(), right.value.get()].map(|v| f64::from(y_of(v)));
    let y_at = |t| left.outgoing.interpolate(a, b, t) as f32;
    let t_lo = ((pos[0] - max_dist - lx) / dx).clamp(0.0, 1.0);
    let t_hi = ((pos[0] + max_dist - lx) / dx).clamp(0.0, 1.0);
    const SAMPLES: usize = 16;
    let mut prev = [lx + dx * t_lo, y_at(f64::from(t_lo))];
    let mut best_d2 = f32::INFINITY;
    let mut best_pt = prev;
    let mut check_chord = |a: [f32; 2], b: [f32; 2]| {
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        let len2 = abx * abx + aby * aby;
        let u = if len2 > 1e-6 {
            (((pos[0] - a[0]) * abx + (pos[1] - a[1]) * aby) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cx = a[0] + abx * u;
        let cy = a[1] + aby * u;
        let d2 = (pos[0] - cx) * (pos[0] - cx) + (pos[1] - cy) * (pos[1] - cy);
        if d2 < best_d2 {
            best_d2 = d2;
            best_pt = [cx, cy];
        }
    };
    if (t_hi - t_lo) <= 1e-6 {
        check_chord(prev, prev);
    } else {
        for step in 1..=SAMPLES {
            let frac = step as f32 / SAMPLES as f32;
            let t = t_lo + (t_hi - t_lo) * frac;
            let curr = [lx + dx * t, y_at(f64::from(t))];
            check_chord(prev, curr);
            prev = curr;
        }
    }
    (best_d2 <= max_dist * max_dist).then_some((best_d2, best_pt))
}

/// Hit-test a bendable (non-discrete, non-Step, non-flat) segment between two
/// consecutive points for Option-drag C-curve tension editing using 2D Euclidean
/// distance so steep segments remain easy to grab.
pub(in super::super) fn curve_segment_hit(
    project: &Project,
    entry: &Entry,
    points: &[AutomationPoint],
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<(usize, Point<Pixels>)> {
    const HIT_RADIUS: f32 = 10.0;
    if entry.is_discrete() || points.len() < 2 || rect[2] <= 0.0 || rect[3] <= 8.0 {
        return None;
    }
    let tempo = project.tempo_map();
    let to_frame = |beat| tempo.beat_to_frame(beat).ok();
    let x_of = |frame: u64| {
        rect[0]
            + ((frame as f64 - viewport.start as f64) / viewport.length.max(1) as f64) as f32
                * rect[2]
    };
    let frame = crate::editor::seek::pointer_to_frame(pos[0], rect[0], rect[2], viewport)?;
    let pivot = points.partition_point(|point| to_frame(point.beat).is_some_and(|f| f <= frame));
    let start_idx = pivot.saturating_sub(2);
    let end_idx = (pivot + 1).min(points.len().saturating_sub(1));
    let mut best: Option<(usize, f32, [f32; 2])> = None;
    for left_idx in start_idx..end_idx {
        let left = &points[left_idx];
        let right = &points[left_idx + 1];
        if left.beat >= right.beat
            || left.outgoing == AutomationInterpolation::Step
            || left.value == right.value
        {
            continue;
        }
        let (Some(lf), Some(rf)) = (to_frame(left.beat), to_frame(right.beat)) else {
            continue;
        };
        if let Some((d2, closest)) = closest_point_on_segment(
            SegmentSpan {
                left,
                right,
                lx: x_of(lf),
                rx: x_of(rf),
            },
            entry,
            rect,
            pos,
            HIT_RADIUS,
        ) && best.is_none_or(|(_, best_d2, _)| d2 < best_d2)
        {
            best = Some((left_idx, d2, closest));
        }
    }
    best.map(|(idx, _, [cx, cy])| (idx, point(px(cx), px(cy))))
}

pub(in super::super) fn curve_insertion(
    project: &Project,
    entry: &Entry,
    points: &[AutomationPoint],
    grid: crate::editor::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<AutomationPoint> {
    const INSERT_RADIUS: f32 = 5.0;
    let tempo = project.tempo_map();
    let to_frame = |beat| tempo.beat_to_frame(beat).ok();
    let frame = crate::editor::seek::pointer_to_frame(pos[0], rect[0], rect[2], viewport)?;
    let (at_pointer, _) = super::super::plot_geometry::value_at_frame(
        points,
        frame,
        to_frame,
        entry.is_discrete(),
        entry.base,
        entry.display_scale(),
    )?;
    let y = rect[1] + (1.0 - entry.display_position(at_pointer)) * (rect[3] - 8.0) + 4.0;
    let mut hit_curve = (y - pos[1]).abs() <= INSERT_RADIUS;
    if !hit_curve && !entry.is_discrete() && points.len() >= 2 && rect[2] > 0.0 && rect[3] > 8.0 {
        let x_of = |f: u64| {
            rect[0]
                + ((f as f64 - viewport.start as f64) / viewport.length.max(1) as f64) as f32
                    * rect[2]
        };
        let pivot =
            points.partition_point(|point| to_frame(point.beat).is_some_and(|f| f <= frame));
        let start_idx = pivot.saturating_sub(2);
        let end_idx = (pivot + 1).min(points.len().saturating_sub(1));
        for left_idx in start_idx..end_idx {
            let left = &points[left_idx];
            let right = &points[left_idx + 1];
            if left.beat < right.beat
                && left.outgoing != AutomationInterpolation::Step
                && let (Some(lf), Some(rf)) = (to_frame(left.beat), to_frame(right.beat))
                && closest_point_on_segment(
                    SegmentSpan {
                        left,
                        right,
                        lx: x_of(lf),
                        rx: x_of(rf),
                    },
                    entry,
                    rect,
                    pos,
                    INSERT_RADIUS,
                )
                .is_some()
            {
                hit_curve = true;
                break;
            }
        }
    }
    if !hit_curve {
        return None;
    }
    let beat = pointer_beat(project, grid, viewport, rect, pos[0])?;
    if points
        .binary_search_by_key(&beat, |point| point.beat)
        .is_ok()
    {
        return None;
    }
    let (value, outgoing) = super::super::plot_geometry::value_at_frame(
        points,
        to_frame(beat)?,
        to_frame,
        entry.is_discrete(),
        entry.base,
        entry.display_scale(),
    )?;
    let outgoing = if entry.is_discrete() {
        AutomationInterpolation::Step
    } else if matches!(outgoing, AutomationInterpolation::Curve(_)) {
        outgoing
    } else {
        AutomationInterpolation::Linear
    };
    Some(AutomationPoint {
        beat,
        value: AutomationValue::new(entry.quantize(value)?).ok()?,
        outgoing,
    })
}

pub(in super::super) fn pointer_value(
    project: &Project,
    entry: &Entry,
    grid: crate::editor::musical_time::SnapGrid,
    viewport: Viewport,
    rect: [f32; 4],
    pos: [f32; 2],
) -> Option<AutomationPoint> {
    if rect
        .iter()
        .chain(pos.iter())
        .any(|value| !value.is_finite())
        || rect[2] <= 0.0
        || rect[3] <= 8.0
    {
        return None;
    }
    let beat = pointer_beat(project, grid, viewport, rect, pos[0])?;
    let display = (1.0 - (pos[1] - rect[1] - 4.0) / (rect[3] - 8.0)).clamp(0.0, 1.0);
    let value = entry.quantize(entry.canonical_from_display(display)?)?;
    Some(AutomationPoint {
        beat,
        value: AutomationValue::new(value).ok()?,
        outgoing: AutomationInterpolation::Linear,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continuous_fixture() -> (Project, Entry) {
        let (project, track, device, _) = super::super::super::tests::project();
        let entry = Entry {
            target: Target {
                generation: 0,
                owner: Owner::Track(track),
                device,
                kind: DeviceAutomationTarget::HostOutputGain,
                class: NativeDeviceClass::Effect,
                provider: None,
                vst3_class: None,
                inside: None,
            },
            label: "volume".into(),
            metadata: EntryMetadata::HostGain,
            base: 0.5,
            end: None,
        };
        (project, entry)
    }

    #[test]
    fn pointer_value_rejects_non_finite_and_degenerate_rects() {
        let (project, entry) = continuous_fixture();
        let grid = crate::editor::musical_time::SnapGrid::default();
        let viewport = Viewport {
            start: 0,
            length: 48_000 * 4,
        };
        assert!(
            pointer_value(
                &project,
                &entry,
                grid,
                viewport,
                [0.0, 0.0, 0.0, 64.0],
                [10.0, 20.0]
            )
            .is_none()
        );
        assert!(
            pointer_value(
                &project,
                &entry,
                grid,
                viewport,
                [0.0, 0.0, 200.0, 8.0],
                [10.0, 20.0]
            )
            .is_none()
        );
        assert!(
            pointer_value(
                &project,
                &entry,
                grid,
                viewport,
                [0.0, 0.0, 200.0, 64.0],
                [f32::NAN, 20.0]
            )
            .is_none()
        );
    }

    #[test]
    fn curved_utility_gain_hit_and_insertion_follow_the_audible_decibel_arc() {
        let (project, track, device, parameter) = super::super::super::tests::project();
        let entry = Entry::read(
            &project,
            1,
            Owner::Track(track),
            device,
            DeviceAutomationTarget::Parameter(parameter),
        )
        .unwrap();
        for millis in [0, -1, 1, 570] {
            let tension = hex_project::CurveTension::from_millis(millis).unwrap();
            let [a, b] = [0.0068173343_f32, 0.09009595];
            let points = [
                AutomationPoint {
                    beat: BeatTime::ZERO,
                    value: AutomationValue::new(a).unwrap(),
                    outgoing: if millis == 0 {
                        AutomationInterpolation::Linear
                    } else {
                        AutomationInterpolation::Curve(tension)
                    },
                },
                AutomationPoint {
                    beat: BeatTime::from_quarters(4).unwrap(),
                    value: AutomationValue::new(b).unwrap(),
                    outgoing: AutomationInterpolation::Step,
                },
            ];
            let viewport = Viewport {
                start: 0,
                length: project.tempo_map().beat_to_frame(points[1].beat).unwrap(),
            };
            let rect = [0.0, 0.0, 700.0, 508.0];
            let expected = f64::from(a) * (f64::from(b) / f64::from(a)).powf(tension.shape(0.5));
            let pos = [
                350.0,
                4.0 + 500.0 * (1.0 - entry.display_position(expected as f32)),
            ];
            assert!(curve_segment_hit(&project, &entry, &points, viewport, rect, pos).is_some());
            let inserted = curve_insertion(
                &project,
                &entry,
                &points,
                crate::editor::musical_time::SnapGrid::default(),
                viewport,
                rect,
                pos,
            )
            .unwrap();
            assert_eq!(inserted.beat, BeatTime::from_quarters(2).unwrap());
            assert!((f64::from(inserted.value.get()) - expected).abs() < 1e-7);
            assert_eq!(inserted.outgoing, points[0].outgoing);
        }
    }

    #[test]
    fn closest_point_on_segment_hits_within_radius_and_misses_outside() {
        let (_, entry) = continuous_fixture();
        let left = AutomationPoint {
            beat: BeatTime::ZERO,
            value: AutomationValue::new(0.0).expect("value"),
            outgoing: AutomationInterpolation::Linear,
        };
        let right = AutomationPoint {
            beat: BeatTime::from_quarters(4).expect("beat"),
            value: AutomationValue::new(1.0).expect("value"),
            outgoing: AutomationInterpolation::Linear,
        };
        let rect = [0.0, 0.0, 200.0, 64.0];
        let mid_y = rect[1] + 0.5 * rect[3];
        let segment = SegmentSpan {
            left: &left,
            right: &right,
            lx: 0.0,
            rx: 200.0,
        };
        let hit = closest_point_on_segment(segment, &entry, rect, [100.0, mid_y], 5.0);
        assert!(hit.is_some());
        let miss = closest_point_on_segment(
            SegmentSpan {
                left: &left,
                right: &right,
                lx: 0.0,
                rx: 200.0,
            },
            &entry,
            rect,
            [100.0, mid_y + 20.0],
            5.0,
        );
        assert!(miss.is_none());
    }
}
