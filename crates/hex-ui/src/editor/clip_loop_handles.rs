//! Shared painted/captured loop zones in outer clip pixels. Musical projection
//! comes from project queries; ordinary trim/warp/fade policies stay with owners.
//! First-boundary handles use horizontal arrows. Outer repeat-extend has no
//! corner of its own: option-dragging either header edge repeats the clip
//! (Pulse #3796) and shows the circle cursor (`CursorStyle::Loop`, drawn from
//! `assets/cursors/loop.svg`), on hover while option is held and for the drag.
//! Edge trimming and the first-boundary loop handle live in the clip's top
//! header/move rail ([`super::edge_trim_height`]); the lower two-thirds body
//! stays free for time selection and fade handles, whose fade-out handle sits
//! in the true bottom-right corner.
use super::*;
use crate::theme;
use gpui::{CursorStyle, relative, rgb};

/// Width of the first-boundary hit box.
pub(in crate::editor) const WIDTH: f32 = 8.0;

#[derive(Clone, Copy)]
pub(in crate::editor) struct LoopControl {
    pub(in crate::editor) kind: LoopHandleKind,
    pub(in crate::editor) left: f32,
    pub(in crate::editor) top: f32,
    pub(in crate::editor) height: f32,
}
pub(in crate::editor) struct LoopControls {
    pub(in crate::editor) left: f32,
    pub(in crate::editor) top: f32,
    pub(in crate::editor) width: f32,
    pub(in crate::editor) height: f32,
    pub(in crate::editor) handles: [Option<LoopControl>; 2],
}
impl LoopControls {
    pub(in crate::editor) fn hit(&self, x: f32, y: f32) -> bool {
        let x = x - self.left;
        let y = y - self.top;
        x >= 0.0
            && x < self.width
            && y >= 0.0
            && y < self.height
            && self
                .handles
                .iter()
                .flatten()
                .any(|h| x >= h.left && x < h.left + WIDTH && y >= h.top && y < h.top + h.height)
    }
}

fn geometry(
    start: u64,
    end: u64,
    boundary: Option<u64>,
    lane: LaneBounds,
    viewport: Viewport,
) -> Option<LoopControls> {
    if viewport.length == 0
        || !lane.left.is_finite()
        || !lane.top.is_finite()
        || !lane.width.is_finite()
        || lane.width <= 0.0
        || !lane.height.is_finite()
        || lane.height <= 0.0
    {
        return None;
    }
    let a = start.max(viewport.start);
    let b = end.min(viewport.end()?);
    if a >= b {
        return None;
    }
    let left =
        lane.left + lane.width * ((a - viewport.start) as f64 / viewport.length as f64) as f32;
    let width = rendered_clip_width(lane.width, (b - a) as f64 / viewport.length as f64);
    if !left.is_finite() || !width.is_finite() {
        return None;
    }
    let rail_height = super::edge_trim_height(lane.height);
    let mut handles = [None, None];
    // The first repeat boundary lives in the top header/move rail alongside
    // the edge trim strips so the lower two-thirds body stays free for time
    // selection and fade handles.
    if width >= 24.0
        && lane.height >= 10.0
        && rail_height >= 4.0
        && let Some(frame) = boundary.filter(|frame| *frame > a && *frame < b)
    {
        handles[1] = Some(LoopControl {
            kind: LoopHandleKind::FirstBoundary,
            left: lane.width * ((frame - a) as f64 / viewport.length as f64) as f32 - WIDTH / 2.0,
            top: 0.0,
            height: rail_height,
        });
    }
    Some(LoopControls {
        left,
        top: lane.top,
        width,
        height: lane.height,
        handles,
    })
}

/// Whether option-dragging either header edge can repeat-extend this clip.
pub(in crate::editor) fn audio_repeat_available(clip: &Clip, project: &Project) -> bool {
    clip.start()
        .checked_add(clip.duration())
        .is_some_and(|end| {
            hex_project::preview_view_resize(
                clip,
                project.tempo_map(),
                hex_project::AudioViewResizeOperation::RepeatOuterEnd { project_frame: end },
            )
            .is_ok()
        })
}
/// See [`audio_repeat_available`].
pub(in crate::editor) fn midi_repeat_available(clip: &MidiClip) -> bool {
    clip.start()
        .raw()
        .checked_add(clip.length().raw())
        .is_some_and(|end| {
            clip.preview_loop_resize(hex_project::MidiViewResizeOperation::RepeatOuterEnd {
                beat: BeatTime::from_raw(end),
            })
            .is_ok()
        })
}

pub(in crate::editor) fn audio_repeats(clip: &Clip) -> bool {
    clip.repeats()
}
pub(in crate::editor) fn audio_controls(
    clip: &Clip,
    project: &Project,
    lane: LaneBounds,
    viewport: Viewport,
) -> Option<LoopControls> {
    let end = clip.start().checked_add(clip.duration())?;
    // A retained processing rebase can refuse these existing operations. Never
    // advertise an interactive handle which that canonical owner cannot edit.
    hex_project::preview_view_resize(
        clip,
        project.tempo_map(),
        hex_project::AudioViewResizeOperation::RepeatOuterEnd { project_frame: end },
    )
    .ok()?;
    // CycleEnd authors a forward base boundary. A directed finite seam has no
    // general one-to-one inverse, so retain the outer handle without exposing
    // a first-seam drag that cannot follow its pointer. Authored settings remain.
    let boundary = (audio_repeats(clip)
        && clip.audio_edit().is_none_or(|e| e.content_view.is_none()))
    .then(|| hex_project::AudioViewProjection::new(clip, project.tempo_map()).ok())
    .flatten()
    .and_then(|p| u64::try_from(p.logical_first_boundary()).ok());
    geometry(clip.start(), end, boundary, lane, viewport)
}
pub(in crate::editor) fn midi_controls(
    clip: &MidiClip,
    project: &Project,
    lane: LaneBounds,
    viewport: Viewport,
) -> Option<LoopControls> {
    let end = BeatTime::from_raw(clip.start().raw().checked_add(clip.length().raw())?);
    clip.preview_loop_resize(hex_project::MidiViewResizeOperation::RepeatOuterEnd { beat: end })
        .ok()?;
    let tempo = project.tempo_map();
    geometry(
        tempo.beat_to_frame(clip.start()).ok()?,
        tempo.beat_to_frame(end).ok()?,
        clip.content_view()
            .is_none()
            .then(|| clip.first_repeat_boundary())
            .flatten()
            .and_then(|b| tempo.beat_to_frame(b).ok()),
        lane,
        viewport,
    )
}

pub(super) fn base(
    edge: TrimEdge,
    width: f32,
    lane_height: f32,
    control: Option<LoopControl>,
    repeat_hover: bool,
    scale: f32,
) -> Div {
    let border = hex_widgets::rectangle_border_width(width);
    let left_border = if border > 0.0 {
        1.0 / scale.max(1.0)
    } else {
        0.0
    };
    let Some(control) = control else {
        let part = super::super::drag::rectangle_part(Some(edge));
        // Edge trimming is limited to the header rail, sharing its height with
        // pointer arbitration in `clip_pointer_handles`.
        return div()
            .absolute()
            .top(px(-border))
            .h(px(super::edge_trim_height(lane_height)))
            .w(px(handle_width(width)))
            .cursor(if repeat_hover {
                CursorStyle::Loop
            } else {
                part.cursor()
            })
            .when(edge == TrimEdge::Left, |d| d.left(px(-left_border)))
            .when(edge == TrimEdge::Right, |d| d.right_0());
    };
    div()
        .absolute()
        .left(px(control.left - left_border))
        .top(px(control.top - border))
        .w(px(WIDTH))
        .h(px(control.height))
        .cursor(match control.kind {
            LoopHandleKind::FirstBoundary => CursorStyle::ResizeLeftRight,
            LoopHandleKind::Outer => CursorStyle::Loop,
        })
}

pub(super) fn decorate(
    surface: Stateful<Div>,
    control: Option<LoopControl>,
    edge: TrimEdge,
    repeat_available: bool,
) -> Stateful<Div> {
    if control.is_none() {
        return surface.tooltip(move |_, cx| {
            cx.new(|_| super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control(match edge {
                    TrimEdge::Left => "clip start",
                    TrimEdge::Right => "clip end",
                }),
                description: if repeat_available {
                    shortcut!(
                        "drag: resize · shift: stretch · ",
                        option,
                        ": repeat · ",
                        cmd,
                        ": invert snapping"
                    )
                } else {
                    shortcut!("drag: resize · shift: stretch · ", cmd, ": invert snapping")
                }
                .into(),
            })
            .into()
        });
    }
    // Only the first-boundary control remains; outer repeat is option + edge.
    surface.tooltip(move |_, cx| {
        cx.new(|_| super::super::transport::MiniTooltip {
            kind: crate::tooltips::Kind::control("first repeat boundary"),
            description: shortcut!(
                "drag first repeat boundary · keep clip duration · ",
                cmd,
                ": invert snapping"
            )
            .into(),
        })
        .into()
    })
}

// Bound display work independently of a potentially enormous repeat count.
// A lower-bound search jumps directly to the visible repetitions. A marker is
// decoration, not a second hit surface or a source of playback geometry.
fn markers(
    start: u64,
    end: u64,
    count: u64,
    first: Option<u64>,
    frame: impl Fn(u64) -> Option<u64>,
    theme: impl theme::ThemeSource,
) -> Div {
    let active_theme = theme.active_theme();
    let mut layer = div()
        .debug_selector(|| "clip-loop-markers".into())
        .absolute()
        .inset_0();
    if start >= end {
        return layer;
    }
    let mut lo = 0;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match frame(mid) {
            Some(value) if value <= start => lo = mid + 1,
            _ => hi = mid,
        }
    }
    let first_visible = lo;
    hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match frame(mid) {
            Some(value) if value < end => lo = mid + 1,
            _ => hi = mid,
        }
    }
    let last_visible = lo;
    let stride = last_visible
        .saturating_sub(first_visible)
        .div_ceil(32)
        .max(1);
    for offset in 0_u64..32 {
        let index = first_visible.saturating_add(offset.saturating_mul(stride));
        if index >= last_visible {
            break;
        }
        let Some(value) = frame(index).filter(|value| *value < end) else {
            break;
        };
        let primary = Some(value) == first;
        layer = layer.child(
            div()
                .debug_selector(move || format!("clip-repeat-marker-{index}"))
                .absolute()
                .left(relative(
                    (value.saturating_sub(start) as f64 / (end - start) as f64) as f32,
                ))
                .top(px(super::super::clip_name::CLIP_NAME_HEIGHT + 1.0))
                .bottom_0()
                .w(px(if primary { 1.0 } else { 0.5 }))
                .bg(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
                .opacity(if primary { 0.85 } else { 0.3 }),
        );
    }
    layer
}

pub(in crate::editor) fn audio_markers(
    clip: &Clip,
    project: &Project,
    start: u64,
    end: u64,
    theme: impl theme::ThemeSource,
) -> Div {
    if !audio_repeats(clip) {
        return div();
    }
    let Ok(projection) = hex_project::AudioViewProjection::new(clip, project.tempo_map()) else {
        return div();
    };
    let Ok(plan) = projection.repeat_boundaries() else {
        return div();
    };
    let frame = |index| projection.frame_at_elapsed(plan?.boundary(index)?).ok();
    markers(
        start,
        end,
        plan.map_or(0, |plan| plan.count()),
        frame(0),
        frame,
        theme,
    )
}

pub(in crate::editor) fn midi_markers(
    clip: &MidiClip,
    preview: Option<MidiEdgePreview>,
    project: &Project,
    start: u64,
    end: u64,
    theme: impl theme::ThemeSource,
) -> Div {
    if !preview.map_or(clip.looping(), |p| p.looping(clip)) {
        return div();
    }
    let playback = match preview {
        Some(p) => p.source_playback(clip),
        None => clip.source_playback(),
    };
    let Ok(playback) = playback else {
        return div();
    };
    let Ok(plan) = playback.repeat_boundaries() else {
        return div();
    };
    let origin = preview.map_or(clip.start(), |p| p.start());
    let frame = |index: u64| {
        let beat = origin.raw().checked_add(plan?.boundary(index)?)?;
        project
            .tempo_map()
            .beat_to_frame(BeatTime::from_raw(beat))
            .ok()
    };
    markers(
        start,
        end,
        plan.map_or(0, |plan| plan.count()),
        frame(0),
        frame,
        theme,
    )
}

#[derive(Clone)]
pub(in crate::editor) struct MarkerPaintTarget {
    pub bounds: gpui::Bounds<gpui::Pixels>,
    pub visible: std::ops::Range<u64>,
    pub detail_opacity: f32,
}

fn paint_markers(
    target: MarkerPaintTarget,
    count: u64,
    first: Option<u64>,
    frame: impl Fn(u64) -> Option<u64>,
    window: &mut Window,
    theme: impl theme::ThemeSource,
) {
    let MarkerPaintTarget {
        bounds,
        visible,
        detail_opacity,
    } = target;
    let (start, end) = (visible.start, visible.end);
    if start >= end || bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
        return;
    }
    let marker_top = bounds.top() + px(super::super::clip_name::CLIP_NAME_HEIGHT + 1.0);
    if marker_top >= bounds.bottom() {
        return;
    }
    let marker_height = bounds.bottom() - marker_top;
    let mut lo = 0;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match frame(mid) {
            Some(value) if value <= start => lo = mid + 1,
            _ => hi = mid,
        }
    }
    let first_visible = lo;
    hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match frame(mid) {
            Some(value) if value < end => lo = mid + 1,
            _ => hi = mid,
        }
    }
    let last_visible = lo;
    let stride = last_visible
        .saturating_sub(first_visible)
        .div_ceil(32)
        .max(1);
    let base_color = gpui::Hsla::from(rgb(theme::color_in(theme, theme::PaletteRole::Text)));
    for offset in 0_u64..32 {
        let index = first_visible.saturating_add(offset.saturating_mul(stride));
        if index >= last_visible {
            break;
        }
        let Some(value) = frame(index).filter(|value| *value < end) else {
            break;
        };
        let primary = Some(value) == first;
        let frac = (value.saturating_sub(start) as f64 / (end - start) as f64) as f32;
        let x = bounds.left() + bounds.size.width * frac;
        let width = px(if primary { 1.0 } else { 0.5 });
        let rect = gpui::Bounds::new(gpui::point(x, marker_top), gpui::size(width, marker_height));
        let alpha = (if primary { 0.85 } else { 0.3 }) * detail_opacity;
        window.paint_quad(gpui::fill(rect, base_color.opacity(alpha)));
        #[cfg(feature = "ui-test-support")]
        window.record_debug_bounds(format!("clip-repeat-marker-{index}"), rect);
    }
}

pub(in crate::editor) fn paint_audio_markers(
    target: MarkerPaintTarget,
    clip: &Clip,
    project: &Project,
    window: &mut Window,
    theme: impl theme::ThemeSource,
) {
    if !audio_repeats(clip) {
        return;
    }
    let Ok(projection) = hex_project::AudioViewProjection::new(clip, project.tempo_map()) else {
        return;
    };
    let Ok(plan) = projection.repeat_boundaries() else {
        return;
    };
    let frame = |index| projection.frame_at_elapsed(plan?.boundary(index)?).ok();
    paint_markers(
        target,
        plan.map_or(0, |plan| plan.count()),
        frame(0),
        frame,
        window,
        theme,
    );
}

pub(in crate::editor) fn paint_midi_markers(
    target: MarkerPaintTarget,
    clip: &MidiClip,
    project: &Project,
    window: &mut Window,
    theme: impl theme::ThemeSource,
) {
    if !clip.looping() {
        return;
    }
    let Ok(playback) = clip.source_playback() else {
        return;
    };
    let Ok(plan) = playback.repeat_boundaries() else {
        return;
    };
    let origin = clip.start();
    let frame = |index: u64| {
        let beat = origin.raw().checked_add(plan?.boundary(index)?)?;
        project
            .tempo_map()
            .beat_to_frame(BeatTime::from_raw(beat))
            .ok()
    };
    paint_markers(
        target,
        plan.map_or(0, |plan| plan.count()),
        frame(0),
        frame,
        window,
        theme,
    );
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;

    fn sample_lane() -> LaneBounds {
        LaneBounds {
            left: 10.0,
            width: 400.0,
            top: 20.0,
            height: 60.0,
        }
    }

    #[test]
    fn first_boundary_handle_lives_in_top_rail_and_matches_hit_bounds() {
        let viewport = Viewport {
            start: 0,
            length: 400,
        };
        for (height, expected_rail) in [(60.0, 20.0), (90.0, 30.0), (22.0, 22.0)] {
            let lane = LaneBounds {
                height,
                ..sample_lane()
            };
            let controls = geometry(0, 200, Some(100), lane, viewport)
                .expect("visible clip with in-bounds repeat boundary produces controls");
            assert!(controls.handles[0].is_none());
            let handle = controls.handles[1].expect("first-boundary handle present");
            assert_eq!(handle.kind, LoopHandleKind::FirstBoundary);
            assert_eq!(handle.top, 0.0);
            assert_eq!(handle.height, expected_rail);
            assert_eq!(handle.left, 100.0 - WIDTH / 2.0);
            // Inside the top rail hits; lower body and regions outside do not.
            assert!(controls.hit(lane.left + 100.0, lane.top + 2.0));
            assert!(controls.hit(lane.left + 100.0, lane.top + expected_rail - 1.0));
            if height > expected_rail {
                assert!(!controls.hit(lane.left + 100.0, lane.top + expected_rail));
                assert!(!controls.hit(lane.left + 100.0, lane.top + height * 0.65));
            }
            assert!(!controls.hit(lane.left + 100.0 + WIDTH, lane.top + 2.0));
            assert!(!controls.hit(lane.left - 1.0, lane.top + 2.0));
        }
    }

    #[test]
    fn geometry_refuses_invalid_inputs_and_omits_handle_when_clip_is_narrow_or_unlooped() {
        let lane = sample_lane();
        let viewport = Viewport {
            start: 0,
            length: 400,
        };
        assert!(
            geometry(
                0,
                200,
                Some(100),
                lane,
                Viewport {
                    start: 0,
                    length: 0
                }
            )
            .is_none()
        );
        assert!(
            geometry(
                0,
                200,
                Some(100),
                LaneBounds {
                    width: f32::NAN,
                    ..lane
                },
                viewport
            )
            .is_none()
        );
        assert!(geometry(500, 600, Some(550), lane, viewport).is_none());

        // Narrow clips (< 24 px) and out-of-range boundaries expose no first-boundary handle.
        let narrow = geometry(0, 10, Some(5), lane, viewport).expect("narrow clip has controls");
        assert!(narrow.handles.iter().all(Option::is_none));
        let boundary_at_edge =
            geometry(0, 200, Some(200), lane, viewport).expect("visible clip has controls");
        assert!(boundary_at_edge.handles.iter().all(Option::is_none));
    }
}
